//! Property tests. Prune safety is checked against its own model of a restore, written independently of the rule in
//! `plan_prune`: a moment can be restored from a regular full backup taken at or before it, followed by every log
//! backup after that full up to the first log backup at or after the moment.

use backupfiles::{
    BackupName, DAY_MS, FileInfo, Kind, Policy, civil_from_days, days_from_civil, month_of, parse,
    plan_copy, plan_prune,
};
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

const DBS: [&str; 3] = ["Trading", "master", "msdb"];

fn name(db: &str, kind: Kind, utc_ms: i64) -> String {
    let (y, m, d) = civil_from_days(utc_ms.div_euclid(DAY_MS));
    let t = utc_ms.rem_euclid(DAY_MS);
    let (k, ext) = match kind {
        Kind::Full => ("FULL", "bak"),
        Kind::Log => ("LOG", "trn"),
        Kind::Copy => ("COPY", "bak"),
    };
    format!(
        "{db}_{k}_{y:04}{m:02}{d:02}_{:02}{:02}{:02}{:03}Z.{ext}",
        t / 3_600_000,
        t / 60_000 % 60,
        t / 1000 % 60,
        t % 1000
    )
}

fn kind() -> impl Strategy<Value = Kind> {
    prop_oneof![3 => Just(Kind::Full), 5 => Just(Kind::Log), 1 => Just(Kind::Copy)]
}

fn policy() -> impl Strategy<Value = Policy> {
    prop_oneof![
        Just(backupfiles::ON_PC),
        Just(backupfiles::OFF_PC),
        (1u32..=40, 0u32..=13).prop_map(|(keep_days, monthly_firsts)| Policy {
            keep_days,
            monthly_firsts
        }),
    ]
}

fn now() -> impl Strategy<Value = i64> {
    let lo = days_from_civil(2026, 1, 1) * DAY_MS;
    let hi = days_from_civil(2028, 12, 31) * DAY_MS;
    lo..hi
}

/// Backups at random moments over 400 days, in any order and with any gaps, plus files that are not backups.
fn random_files() -> impl Strategy<Value = (i64, Policy, Vec<String>)> {
    (
        now(),
        policy(),
        prop::collection::vec((0usize..3, kind(), 0i64..400 * DAY_MS), 0..80),
        prop::collection::vec("[A-Za-z_.]{0,12}(\\.bak|\\.trn|\\.part|\\.cer)?", 0..4),
    )
        .prop_map(|(now, p, files, junk)| {
            let mut v: BTreeSet<String> = files
                .into_iter()
                .map(|(db, k, back)| name(DBS[db], k, now - back))
                .collect();
            v.extend(junk);
            (now, p, v.into_iter().collect())
        })
}

/// What the jobs actually do: a full backup every few days and logs every few hours, some of them missing, with a
/// copy-only backup now and then.
fn schedule() -> impl Strategy<Value = (i64, Policy, Vec<String>)> {
    (
        now(),
        policy(),
        1i64..=120,
        1i64..=7,
        prop::sample::select(vec![6i64, 12, 24]),
        0u32..40,
        any::<u64>(),
    )
        .prop_map(|(now, p, span_days, full_every, log_h, miss_pct, seed)| {
            let mut x = seed | 1;
            let mut rnd = move || {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x
            };
            let mut v = BTreeSet::new();
            let start = (now - span_days * DAY_MS).div_euclid(DAY_MS) * DAY_MS;
            for day in 0..=span_days {
                let d0 = start + day * DAY_MS;
                for db in DBS {
                    if day % full_every == 0
                        && rnd() % 100 >= u64::from(miss_pct)
                        && d0 + 63_000_000 <= now
                    {
                        v.insert(name(db, Kind::Full, d0 + 63_000_000));
                    }
                    if rnd() % 20 == 0 && d0 + 40_000_000 <= now {
                        v.insert(name(db, Kind::Copy, d0 + 40_000_000));
                    }
                    let mut t = d0 + 900_000;
                    while t < d0 + DAY_MS && t <= now {
                        if db == "Trading" && rnd() % 100 >= u64::from(miss_pct) {
                            v.insert(name(db, Kind::Log, t));
                        }
                        t += log_h * 3_600_000;
                    }
                }
            }
            (now, p, v.into_iter().collect())
        })
}

fn files() -> impl Strategy<Value = (i64, Policy, Vec<String>)> {
    prop_oneof![random_files(), schedule()]
}

/// One database's regular full backups and log backups, each sorted by time.
struct Chain<'a> {
    fulls: Vec<(i64, &'a String)>,
    logs: Vec<(i64, &'a String)>,
}

fn chain<'a>(db: &str, all: &[(&'a String, BackupName)]) -> Chain<'a> {
    let pick = |k: Kind| {
        let mut v: Vec<(i64, &'a String)> = all
            .iter()
            .filter(|(_, b)| b.db == db && b.kind == k)
            .map(|(n, b)| (b.utc_ms, *n))
            .collect();
        v.sort();
        v
    };
    Chain {
        fulls: pick(Kind::Full),
        logs: pick(Kind::Log),
    }
}

/// Whether the database can be restored to the moment `t` from the backups in `have`.
fn restorable(c: &Chain, t: i64, have: &BTreeSet<&String>) -> bool {
    // The newest regular full at or before t needs the fewest logs, so it is the one to try.
    let i = c.fulls.partition_point(|(ft, _)| *ft <= t);
    let Some(&(full, _)) = c.fulls[..i].iter().rev().find(|(_, n)| have.contains(n)) else {
        return false;
    };
    if full == t {
        return true;
    }
    // Every log after that full, up to the first log at or after t, which covers t.
    let reach = c.logs.partition_point(|(lt, _)| *lt < t);
    if reach == c.logs.len() {
        return false;
    }
    let from = c.logs.partition_point(|(lt, _)| *lt <= full);
    c.logs[from..=reach].iter().all(|(_, n)| have.contains(n))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    /// No input makes the parser panic, and whatever it accepts is a well-formed backup name.
    #[test]
    fn parse_never_panics(s in "\\PC*") {
        if let Some(b) = parse(&s) {
            prop_assert!(s.ends_with(".bak") || s.ends_with(".trn"));
            prop_assert_eq!(name(&b.db, b.kind, b.utc_ms), s);
        }
    }

    /// The same for strings that look almost like backup names, which reach the deeper checks.
    #[test]
    fn near_misses_never_panic(s in "[A-Za-z_é.]{0,6}_(FULL|LOG|COPY|TAIL|full)_[0-9é]{6,9}_[0-9é]{8,10}Z?\\.(bak|trn|part|BAK)") {
        if let Some(b) = parse(&s) {
            prop_assert_eq!(name(&b.db, b.kind, b.utc_ms), s);
        }
    }

    /// Every name the backup procedure can write parses back to the same database, kind and time.
    #[test]
    fn names_round_trip(
        db in "[A-Za-z0-9][A-Za-z0-9_.-]{0,12}",
        k in kind(),
        utc_ms in days_from_civil(0, 1, 1) * DAY_MS..days_from_civil(10_000, 1, 1) * DAY_MS,
    ) {
        let n = name(&db, k, utc_ms);
        let b = parse(&n).unwrap();
        prop_assert_eq!((b.db.as_str(), b.kind, b.utc_ms, b.month), (db.as_str(), k, utc_ms, month_of(utc_ms)));
    }

    /// The calendar functions are inverses and step one day at a time.
    #[test]
    fn calendar_round_trips(z in -1_000_000i64..3_000_000) {
        let (y, m, d) = civil_from_days(z);
        prop_assert!((1..=12).contains(&m) && (1..=31).contains(&d));
        prop_assert_eq!(days_from_civil(y, m, d), z);
        let (y2, m2, d2) = civil_from_days(z + 1);
        prop_assert!((y2, m2, d2) == (y, m, d + 1) || ((d2 == 1) && (y2 * 12 + i64::from(m2) == y * 12 + i64::from(m) + 1)));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1500))]

    /// Pruning deletes only old, well-named backups; every moment from the cut-off to now that could be restored before
    /// can still be restored; the monthly firsts stay; nothing outlives the restore window except those; copy-only
    /// backups go once they are old; and a second prune finds nothing to delete.
    #[test]
    fn pruning_is_safe((now, p, names) in files()) {
        let cutoff = now - i64::from(p.keep_days) * DAY_MS;
        let deleted = plan_prune(&names, now, p);
        let gone: BTreeSet<&String> = deleted.iter().collect();
        prop_assert_eq!(gone.len(), deleted.len(), "deleted twice");
        let all: Vec<(&String, BackupName)> =
            names.iter().filter_map(|n| parse(n).map(|b| (n, b))).collect();
        let by_name: BTreeMap<&String, &BackupName> = all.iter().map(|(n, b)| (*n, b)).collect();

        let mut last = i64::MIN;
        for n in &deleted {
            let b = by_name.get(n).copied();
            prop_assert!(b.is_some(), "deleted {} which is not a backup in the folder", n);
            let b = b.unwrap();
            prop_assert!(b.utc_ms < cutoff, "deleted {} which is younger than {} days", n, p.keep_days);
            prop_assert!(b.utc_ms >= last, "not oldest first");
            last = b.utc_ms;
        }

        let kept: BTreeSet<&String> = names.iter().filter(|n| !gone.contains(n)).collect();
        let every: BTreeSet<&String> = names.iter().collect();
        let mut probes: Vec<i64> = all.iter().map(|(_, b)| b.utc_ms).filter(|&t| t >= cutoff).collect();
        probes.extend([cutoff, now, cutoff + (now - cutoff) / 3, cutoff + (now - cutoff) / 2 + 1]);
        for db in DBS {
            let c = chain(db, &all);
            for &t in &probes {
                if restorable(&c, t, &every) {
                    prop_assert!(restorable(&c, t, &kept), "{} can no longer be restored to {}", db, t);
                }
            }
        }

        let now_month = month_of(now);
        let mut first: BTreeMap<(&str, i64), (i64, &String)> = BTreeMap::new();
        for (n, b) in all.iter().filter(|(_, b)| b.kind == Kind::Full) {
            let e = first.entry((b.db.as_str(), b.month)).or_insert((b.utc_ms, *n));
            if b.utc_ms < e.0 {
                *e = (b.utc_ms, *n);
            }
        }
        let monthly: BTreeSet<&String> = first
            .iter()
            .filter(|((_, m), _)| now_month - m < i64::from(p.monthly_firsts))
            .map(|(_, (_, n))| *n)
            .collect();
        for n in &monthly {
            prop_assert!(kept.contains(n), "the monthly first {} was deleted", n);
        }

        for db in DBS {
            let window = all
                .iter()
                .filter(|(_, b)| b.db == db && b.kind == Kind::Full && b.utc_ms < cutoff)
                .map(|(_, b)| b.utc_ms)
                .max();
            for (n, b) in all.iter().filter(|(n, b)| b.db == db && b.utc_ms < cutoff && kept.contains(n)) {
                let in_window = b.kind != Kind::Copy && window.is_some_and(|w| b.utc_ms >= w);
                prop_assert!(in_window || monthly.contains(n), "{} outlived the restore window", n);
            }
        }

        for (n, b) in all.iter().filter(|(_, b)| b.kind == Kind::Copy) {
            prop_assert_eq!(gone.contains(n), b.utc_ms < cutoff, "copy-only {}", n);
        }

        let kept_names: Vec<String> = kept.iter().map(|n| (*n).clone()).collect();
        prop_assert_eq!(plan_prune(&kept_names, now, p), Vec::<String>::new(), "a second prune deleted more");
    }

    /// The copy picks exactly the settled backups that are missing at the destination or differ in size there, oldest
    /// first, and after they are copied there is nothing left to copy.
    #[test]
    fn copy_picks_exactly_what_is_missing(
        (now, _p, names) in files(),
        ages in prop::collection::vec(0i64..600_000, 0..200),
        dst_state in prop::collection::vec(0u8..4, 0..200),
        settle_ms in 0i64..300_000,
    ) {
        let src: Vec<FileInfo> = names
            .iter()
            .enumerate()
            .map(|(i, n)| FileInfo {
                name: n.clone(),
                len: 100 + i as u64,
                modified_ms: now - ages.get(i).copied().unwrap_or(300_000),
            })
            .collect();
        let dst: Vec<FileInfo> = src
            .iter()
            .enumerate()
            .filter_map(|(i, f)| match dst_state.get(i).copied().unwrap_or(0) {
                0 => None,
                1 => Some(FileInfo { len: f.len + 1, ..f.clone() }),
                _ => Some(f.clone()),
            })
            .collect();
        let plan = plan_copy(&src, &dst, now, settle_ms);
        let at_dst: BTreeMap<&str, u64> = dst.iter().map(|f| (f.name.as_str(), f.len)).collect();
        let want: Vec<&FileInfo> = src
            .iter()
            .filter(|f| parse(&f.name).is_some())
            .filter(|f| now - f.modified_ms >= settle_ms)
            .filter(|f| at_dst.get(f.name.as_str()) != Some(&f.len))
            .collect();
        let planned: BTreeSet<&str> = plan.iter().map(String::as_str).collect();
        prop_assert_eq!(planned.len(), plan.len(), "planned twice");
        prop_assert_eq!(&planned, &want.iter().map(|f| f.name.as_str()).collect::<BTreeSet<_>>());
        let times: Vec<i64> = plan.iter().map(|n| parse(n).unwrap().utc_ms).collect();
        prop_assert!(times.windows(2).all(|w| w[0] <= w[1]), "not oldest first");

        let mut after: BTreeMap<String, FileInfo> = dst.into_iter().map(|f| (f.name.clone(), f)).collect();
        for f in &src {
            if planned.contains(f.name.as_str()) {
                after.insert(f.name.clone(), f.clone());
            }
        }
        let after: Vec<FileInfo> = after.into_values().collect();
        prop_assert_eq!(plan_copy(&src, &after, now, settle_ms), Vec::<String>::new());
    }
}
