//! Off-PC copies and retention for the SQL Server backup files (Doc 10, 10.8; Doc 11, 11.9), from the backupfiles
//! spike. `tradingctl backup copy` and `tradingctl backup prune` run them by hand, and `tradingtask copy` and
//! `tradingtask prune` from the Windows scheduled tasks; both go through [`cli`].
//!
//! Names come from `master.dbo.usp_TradingBackup`: `<db>_<FULL|LOG|COPY>_<yyyymmdd>_<hhmmssfff>Z.<bak|trn>`, carrying
//! the UTC time of the backup. Retention goes by that time, not by file dates, which a copy can change. A file with
//! any other name is never copied and never deleted.

pub mod cli;

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Full,
    Log,
    /// A copy-only full backup, taken before a migration. It is not part of the log chain.
    Copy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupName {
    pub db: String,
    pub kind: Kind,
    /// Milliseconds since 1970-01-01 UTC.
    pub utc_ms: i64,
    /// Months since the start of year 0 (year * 12 + month - 1), for "the first full backup of each month".
    pub month: i64,
}

pub const DAY_MS: i64 = 86_400_000;

/// Days from 1970-01-01 to a date in the proleptic Gregorian calendar (H. Hinnant's `days_from_civil`).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The inverse of [`days_from_civil`]: (year, month, day).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The month index (year * 12 + month - 1) of a UTC time.
pub fn month_of(utc_ms: i64) -> i64 {
    let (y, m, _) = civil_from_days(utc_ms.div_euclid(DAY_MS));
    y * 12 + i64::from(m) - 1
}

/// A UTC time as `2026-11-26T17:30:00.123Z`.
pub fn iso_utc(utc_ms: i64) -> String {
    let (y, m, d) = civil_from_days(utc_ms.div_euclid(DAY_MS));
    let ms = utc_ms.rem_euclid(DAY_MS);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

/// Parses a backup file name. Anything else, including a name with non-ASCII characters where the digits belong,
/// gives `None`.
pub fn parse(file_name: &str) -> Option<BackupName> {
    let (stem, ext) = file_name.rsplit_once('.')?;
    let stem = stem.strip_suffix('Z')?;
    let mut parts = stem.rsplitn(3, '_');
    let (time, date, rest) = (parts.next()?, parts.next()?, parts.next()?);
    let (db, kind) = rest.rsplit_once('_')?;
    let kind = match (kind, ext) {
        ("FULL", "bak") => Kind::Full,
        ("COPY", "bak") => Kind::Copy,
        ("LOG", "trn") => Kind::Log,
        _ => return None,
    };
    let all_digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if db.is_empty() || date.len() != 8 || time.len() != 9 || !all_digits(date) || !all_digits(time)
    {
        return None;
    }
    // Every byte is an ASCII digit, so slicing by byte position is safe.
    let n = |s: &str| s.parse::<u32>().ok();
    let (y, mo, d) = (i64::from(n(&date[..4])?), n(&date[4..6])?, n(&date[6..])?);
    let (h, mi, s, ms) = (
        n(&time[..2])?,
        n(&time[2..4])?,
        n(&time[4..6])?,
        n(&time[6..])?,
    );
    if !(1..=12).contains(&mo) || d == 0 || d > days_in_month(y, mo) || h > 23 || mi > 59 || s > 59
    {
        return None;
    }
    let utc_ms = days_from_civil(y, mo, d) * DAY_MS
        + i64::from(h * 3600 + mi * 60 + s) * 1000
        + i64::from(ms);
    Some(BackupName {
        db: db.to_string(),
        kind,
        utc_ms,
        month: y * 12 + i64::from(mo) - 1,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    /// Every file younger than this is kept.
    pub keep_days: u32,
    /// Also keep the first full backup of each database in each of this many most recent calendar months, the
    /// current month included. 0 keeps none.
    pub monthly_firsts: u32,
}

/// The backup folder on the PC.
pub const ON_PC: Policy = Policy {
    keep_days: 14,
    monthly_firsts: 0,
};
/// OneDrive or the USB drive.
pub const OFF_PC: Policy = Policy {
    keep_days: 35,
    monthly_firsts: 12,
};

/// Which files to delete, oldest first. For each database the restore window starts at the last full backup taken
/// before the cut-off, so every moment from the cut-off to now can still be restored; that full backup and every full
/// and log backup after it are kept. If backups stopped weeks ago, that is the newest full backup and its logs. Also
/// never deleted: a name that doesn't parse, anything younger than `keep_days`, and the monthly firsts the policy
/// keeps. A copy-only backup is kept only while it is young.
pub fn plan_prune(names: &[String], now_ms: i64, p: Policy) -> Vec<String> {
    let parsed: Vec<(&String, BackupName)> = names
        .iter()
        .filter_map(|n| parse(n).map(|b| (n, b)))
        .collect();
    let cutoff = now_ms - i64::from(p.keep_days) * DAY_MS;
    let mut window_start: BTreeMap<&str, i64> = BTreeMap::new();
    let mut first_in_month: BTreeMap<(&str, i64), i64> = BTreeMap::new();
    for (_, b) in &parsed {
        if b.kind == Kind::Full {
            if b.utc_ms < cutoff {
                let e = window_start.entry(b.db.as_str()).or_insert(b.utc_ms);
                *e = (*e).max(b.utc_ms);
            }
            let f = first_in_month
                .entry((b.db.as_str(), b.month))
                .or_insert(b.utc_ms);
            *f = (*f).min(b.utc_ms);
        }
    }
    let now_month = month_of(now_ms);
    let mut out: Vec<(i64, String)> = parsed
        .iter()
        .filter(|(_, b)| {
            let young = b.utc_ms >= cutoff;
            let in_window = b.kind != Kind::Copy
                && window_start
                    .get(b.db.as_str())
                    .is_some_and(|&ws| b.utc_ms >= ws);
            let monthly = b.kind == Kind::Full
                && now_month - b.month < i64::from(p.monthly_firsts)
                && first_in_month.get(&(b.db.as_str(), b.month)) == Some(&b.utc_ms);
            !(young || in_window || monthly)
        })
        .map(|(n, b)| (b.utc_ms, (*n).clone()))
        .collect();
    out.sort();
    out.into_iter().map(|(_, n)| n).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfo {
    pub name: String,
    pub len: u64,
    pub modified_ms: i64,
}

/// Which files to copy, oldest backup first: backup files that haven't changed for `settle_ms` (SQL Server may still
/// be writing a newer one) and that are missing at the destination or have a different size there. Never plans a
/// deletion.
pub fn plan_copy(src: &[FileInfo], dst: &[FileInfo], now_ms: i64, settle_ms: i64) -> Vec<String> {
    let have: BTreeMap<&str, u64> = dst.iter().map(|f| (f.name.as_str(), f.len)).collect();
    let mut v: Vec<(i64, String)> = src
        .iter()
        .filter_map(|f| parse(&f.name).map(|b| (b.utc_ms, f)))
        .filter(|(_, f)| now_ms - f.modified_ms >= settle_ms)
        .filter(|(_, f)| have.get(f.name.as_str()) != Some(&f.len))
        .map(|(t, f)| (t, f.name.clone()))
        .collect();
    v.sort();
    v.into_iter().map(|(_, n)| n).collect()
}

/// Regular files in `dir` whose names are valid UTF-8.
pub fn list(dir: &Path) -> io::Result<Vec<FileInfo>> {
    let mut v = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let md = e.metadata()?;
        if !md.is_file() {
            continue;
        }
        let Ok(name) = e.file_name().into_string() else {
            continue;
        };
        let modified_ms = md
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        v.push(FileInfo {
            name,
            len: md.len(),
            modified_ms,
        });
    }
    Ok(v)
}

fn same_content(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut fa, mut fb) = (fs::File::open(a)?, fs::File::open(b)?);
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(false);
    }
    let (mut ba, mut bb) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    loop {
        let n = fa.read(&mut ba)?;
        if n == 0 {
            return Ok(fb.read(&mut bb[..1])? == 0);
        }
        fb.read_exact(&mut bb[..n])?;
        if ba[..n] != bb[..n] {
            return Ok(false);
        }
    }
}

/// Copies one file to a temporary name in `dst_dir`, flushes it, compares it byte for byte with the source and only
/// then renames it into place, so the destination never holds half a backup under the real name.
pub fn copy_one(src_dir: &Path, dst_dir: &Path, name: &str) -> io::Result<u64> {
    let (src, part, dst) = (
        src_dir.join(name),
        dst_dir.join(format!(".{name}.part")),
        dst_dir.join(name),
    );
    {
        let mut r = fs::File::open(&src)?;
        let mut w = fs::File::create(&part)?;
        io::copy(&mut r, &mut w)?;
        w.sync_all()?;
    }
    if !same_content(&src, &part)? {
        let _ = fs::remove_file(&part);
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{name}: the copy differs from the source"),
        ));
    }
    fs::rename(&part, &dst)?;
    Ok(fs::metadata(&dst)?.len())
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub copied: Vec<(String, u64)>,
    pub deleted: Vec<String>,
    pub errors: Vec<String>,
}

/// Copies what [`plan_copy`] picks. A failure on one file is reported and the rest still go; a folder that can't be
/// listed, such as an unplugged USB drive, fails the whole run.
pub fn run_copy(src_dir: &Path, dst_dir: &Path, now_ms: i64, settle_ms: i64) -> io::Result<Report> {
    let (src, dst) = (list(src_dir)?, list(dst_dir)?);
    let mut r = Report::default();
    for name in plan_copy(&src, &dst, now_ms, settle_ms) {
        match copy_one(src_dir, dst_dir, &name) {
            Ok(n) => r.copied.push((name, n)),
            Err(e) => r.errors.push(format!("{name}: {e}")),
        }
    }
    Ok(r)
}

/// Deletes what [`plan_prune`] picks, or only reports it with `dry_run`.
pub fn run_prune(dir: &Path, now_ms: i64, p: Policy, dry_run: bool) -> io::Result<Report> {
    let names: Vec<String> = list(dir)?.into_iter().map(|f| f.name).collect();
    let mut r = Report::default();
    for name in plan_prune(&names, now_ms, p) {
        if dry_run {
            r.deleted.push(name);
            continue;
        }
        match fs::remove_file(dir.join(&name)) {
            Ok(()) => r.deleted.push(name),
            Err(e) => r.errors.push(format!("{name}: {e}")),
        }
    }
    Ok(r)
}

fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// The status file tradingd reads, so it can raise a `backup` alert when the copy off the PC stops working.
pub fn status_json(finished_utc_ms: i64, copied: usize, errors: &[String]) -> String {
    let errs: Vec<String> = errors.iter().map(|e| json_str(e)).collect();
    format!(
        "{{\"version\":1,\"finishedUtc\":{},\"ok\":{},\"copied\":{},\"errors\":[{}]}}\n",
        json_str(&iso_utc(finished_utc_ms)),
        errors.is_empty(),
        copied,
        errs.join(",")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(y: i64, m: u32, d: u32, h: i64, mi: i64) -> i64 {
        days_from_civil(y, m, d) * DAY_MS + (h * 60 + mi) * 60_000
    }
    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_the_names_the_procedure_writes() {
        let b = parse("Trading_FULL_20261126_173000123Z.bak").unwrap();
        assert_eq!((b.db.as_str(), b.kind), ("Trading", Kind::Full));
        assert_eq!(b.utc_ms, t(2026, 11, 26, 17, 30) + 123);
        assert_eq!(iso_utc(b.utc_ms), "2026-11-26T17:30:00.123Z");
        assert_eq!(
            parse("TradingTest_LOG_20261126_170959946Z.trn")
                .unwrap()
                .kind,
            Kind::Log
        );
        assert_eq!(
            parse("Trading_COPY_20260101_000000000Z.bak").unwrap().kind,
            Kind::Copy
        );
        assert_eq!(
            parse("My_Db_LOG_20240229_235959999Z.trn").unwrap().db,
            "My_Db"
        );
        assert_eq!(
            parse("Trading_FULL_20000229_000000000Z.bak").unwrap().month,
            2000 * 12 + 1
        );
    }

    #[test]
    fn same_content_compares_every_byte() {
        let d = std::env::temp_dir().join(format!("backupfiles-same-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let w = |n: &str, b: &[u8]| {
            fs::write(d.join(n), b).unwrap();
            d.join(n)
        };
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let mut late = big.clone();
        late[199_999] ^= 1;
        let (a, b, c, e) = (w("a", &big), w("b", &big), w("c", &late), w("e", b""));
        assert!(same_content(&a, &b).unwrap());
        assert!(!same_content(&a, &c).unwrap());
        assert!(!same_content(&a, &w("short", &big[..199_999])).unwrap());
        assert!(same_content(&e, &w("e2", b"")).unwrap());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn refuses_anything_else() {
        for n in [
            "Trading_FULL_20261126_173000123Z.trn",
            "Trading_LOG_20261126_173000123Z.bak",
            "Trading_COPY_20261126_173000123Z.trn",
            "Trading_FULL_20261126_173000123.bak",
            "Trading_FULL_20261131_173000123Z.bak",
            "Trading_FULL_20230229_173000123Z.bak",
            "Trading_FULL_20261126_243000123Z.bak",
            "Trading_FULL_2026112_1730001234Z.bak",
            "_FULL_20261126_173000123Z.bak",
            "Trading_TAIL_20261126_173000123Z.trn",
            ".Trading_FULL_20261126_173000123Z.bak.part",
            "TradingBackupCert.pvk",
            "Trading_FULL_2026é126_173000123Z.bak",
            "Trading_FULL_202é126_173000123Z.bak",
            "Trading_FULL_+0261126_173000123Z.bak",
            "Trading_FULL_20261126_+73000123Z.bak",
            "Trading_FULL_21000229_000000000Z.bak",
            "",
        ] {
            assert_eq!(parse(n), None, "{n}");
        }
    }

    #[test]
    fn on_the_pc_the_last_14_days_stay_restorable_and_older_files_go() {
        let now = t(2026, 11, 26, 18, 0);
        let v = names(&[
            "Trading_FULL_20261110_173000000Z.bak",
            "Trading_LOG_20261110_174500000Z.trn",
            "Trading_FULL_20261112_173000000Z.bak",
            "Trading_LOG_20261112_181500000Z.trn",
            "Trading_FULL_20261126_173000000Z.bak",
            "Trading_LOG_20261126_174500000Z.trn",
        ]);
        assert_eq!(
            plan_prune(&v, now, ON_PC),
            names(&[
                "Trading_FULL_20261110_173000000Z.bak",
                "Trading_LOG_20261110_174500000Z.trn"
            ])
        );
    }

    #[test]
    fn exactly_at_the_cutoff_is_kept_and_one_ms_older_goes() {
        let now = t(2026, 11, 26, 17, 30);
        let v = names(&[
            "Trading_LOG_20261112_173000000Z.trn",
            "Trading_LOG_20261112_172959999Z.trn",
            "Trading_FULL_20261126_173000000Z.bak",
        ]);
        assert_eq!(
            plan_prune(&v, now, ON_PC),
            names(&["Trading_LOG_20261112_172959999Z.trn"])
        );
    }

    #[test]
    fn when_backups_stopped_the_last_full_and_its_logs_survive() {
        let now = t(2026, 11, 26, 18, 0);
        let v = names(&[
            "Trading_FULL_20260901_173000000Z.bak",
            "Trading_LOG_20260901_171500000Z.trn",
            "Trading_FULL_20260902_173000000Z.bak",
            "Trading_LOG_20260902_174500000Z.trn",
            "Trading_LOG_20260903_090000000Z.trn",
            "master_FULL_20260902_173000000Z.bak",
        ]);
        assert_eq!(
            plan_prune(&v, now, ON_PC),
            names(&[
                "Trading_LOG_20260901_171500000Z.trn",
                "Trading_FULL_20260901_173000000Z.bak"
            ])
        );
    }

    #[test]
    fn off_the_pc_the_first_full_of_each_of_12_months_stays() {
        let now = t(2026, 11, 26, 18, 0);
        let v = names(&[
            "Trading_FULL_20251130_173000000Z.bak",
            "Trading_FULL_20251201_173000000Z.bak",
            "Trading_FULL_20251202_173000000Z.bak",
            "Trading_LOG_20251201_174500000Z.trn",
            "Trading_COPY_20251201_120000000Z.bak",
            "msdb_FULL_20251215_173000000Z.bak",
            "Trading_FULL_20261001_173000000Z.bak",
            "Trading_FULL_20261126_173000000Z.bak",
        ]);
        assert_eq!(
            plan_prune(&v, now, OFF_PC),
            names(&[
                "Trading_FULL_20251130_173000000Z.bak",
                "Trading_COPY_20251201_120000000Z.bak",
                "Trading_LOG_20251201_174500000Z.trn",
                "Trading_FULL_20251202_173000000Z.bak"
            ])
        );
    }

    #[test]
    fn copies_settled_new_or_different_files_oldest_first_and_nothing_else() {
        let now = 10_000_000;
        let f = |n: &str, len, age| FileInfo {
            name: n.into(),
            len,
            modified_ms: now - age,
        };
        let src = vec![
            f("Trading_LOG_20261126_174500000Z.trn", 10, 200_000),
            f("Trading_LOG_20261126_173000000Z.trn", 10, 300_000),
            f("Trading_LOG_20261126_180000000Z.trn", 10, 5_000),
            f("Trading_FULL_20261126_173000000Z.bak", 99, 300_000),
            f("notes.txt", 1, 300_000),
        ];
        let dst = vec![
            f("Trading_LOG_20261126_173000000Z.trn", 10, 0),
            f("Trading_FULL_20261126_173000000Z.bak", 50, 0),
            f("Trading_LOG_20260101_000000000Z.trn", 10, 0),
        ];
        assert_eq!(
            plan_copy(&src, &dst, now, 120_000),
            names(&[
                "Trading_FULL_20261126_173000000Z.bak",
                "Trading_LOG_20261126_174500000Z.trn"
            ])
        );
    }

    #[test]
    fn the_status_file_is_json_even_with_awkward_paths() {
        let s = status_json(
            t(2026, 11, 26, 17, 31),
            2,
            &["E:\\TradingBackup\\x \"y\"\n: access denied".to_string()],
        );
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v["finishedUtc"], "2026-11-26T17:31:00.000Z");
        assert_eq!(v["ok"], false);
        assert_eq!(v["copied"], 2);
        assert_eq!(
            v["errors"][0],
            "E:\\TradingBackup\\x \"y\"\n: access denied"
        );
    }
}
