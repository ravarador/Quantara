//! End to end on real folders: copy, run again, a damaged copy, an unplugged drive, and prune. The command line is
//! tested through the programs that carry it: tradingctl's tests/backup_files.rs and tradingtask's tests/cli.rs.

use backupfiles::{DAY_MS, ON_PC, days_from_civil, list, plan_prune, run_copy, run_prune};
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

fn write(dir: &Path, name: &str, bytes: &[u8], age: Duration) {
    let p = dir.join(name);
    fs::write(&p, bytes).unwrap();
    let f = fs::File::options().write(true).open(&p).unwrap();
    f.set_modified(SystemTime::now() - age).unwrap();
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

const OLD: Duration = Duration::from_secs(600);

#[test]
fn copies_settled_backups_once_skips_the_rest_and_repairs_a_damaged_copy() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write(
        src.path(),
        "Trading_FULL_20261126_173000000Z.bak",
        &[7u8; 200_000],
        OLD,
    );
    write(
        src.path(),
        "Trading_LOG_20261126_174500000Z.trn",
        b"log one",
        OLD,
    );
    write(
        src.path(),
        "Trading_LOG_20261126_180000000Z.trn",
        b"still being written",
        Duration::ZERO,
    );
    write(src.path(), "notes.txt", b"not a backup", OLD);

    let r = run_copy(src.path(), dst.path(), now_ms(), 120_000).unwrap();
    assert_eq!(r.errors, Vec::<String>::new());
    assert_eq!(
        r.copied,
        vec![
            ("Trading_FULL_20261126_173000000Z.bak".to_string(), 200_000),
            ("Trading_LOG_20261126_174500000Z.trn".to_string(), 7)
        ]
    );
    assert_eq!(
        names(dst.path()),
        vec![
            "Trading_FULL_20261126_173000000Z.bak",
            "Trading_LOG_20261126_174500000Z.trn"
        ]
    );
    assert_eq!(
        fs::read(dst.path().join("Trading_FULL_20261126_173000000Z.bak")).unwrap(),
        vec![7u8; 200_000]
    );

    let again = run_copy(src.path(), dst.path(), now_ms(), 120_000).unwrap();
    assert!(again.copied.is_empty() && again.errors.is_empty());

    fs::write(
        dst.path().join("Trading_FULL_20261126_173000000Z.bak"),
        b"cut short",
    )
    .unwrap();
    let repaired = run_copy(src.path(), dst.path(), now_ms(), 120_000).unwrap();
    assert_eq!(repaired.copied.len(), 1);
    assert_eq!(
        fs::read(dst.path().join("Trading_FULL_20261126_173000000Z.bak")).unwrap(),
        vec![7u8; 200_000]
    );
    assert!(names(dst.path()).iter().all(|n| !n.ends_with(".part")));
}

#[test]
fn one_file_that_cannot_be_copied_is_reported_and_the_others_still_go() {
    let (src, dst) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write(
        src.path(),
        "Trading_LOG_20261126_173000000Z.trn",
        b"one",
        OLD,
    );
    write(
        src.path(),
        "Trading_LOG_20261126_174500000Z.trn",
        b"two",
        OLD,
    );
    // A folder where the temporary file has to go makes that one copy fail.
    fs::create_dir(dst.path().join(".Trading_LOG_20261126_173000000Z.trn.part")).unwrap();
    let r = run_copy(src.path(), dst.path(), now_ms(), 120_000).unwrap();
    assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
    assert!(r.errors[0].starts_with("Trading_LOG_20261126_173000000Z.trn: "));
    assert_eq!(
        r.copied,
        vec![("Trading_LOG_20261126_174500000Z.trn".to_string(), 3)]
    );
}

#[test]
fn an_unplugged_drive_fails_the_whole_run() {
    let src = tempfile::tempdir().unwrap();
    write(src.path(), "Trading_LOG_20261126_174500000Z.trn", b"x", OLD);
    assert!(run_copy(src.path(), &src.path().join("no-such-drive"), now_ms(), 0).is_err());
}

#[test]
fn prune_deletes_exactly_the_plan_and_a_dry_run_deletes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    for n in [
        "Trading_FULL_20261110_173000000Z.bak",
        "Trading_LOG_20261110_174500000Z.trn",
        "Trading_FULL_20261112_173000000Z.bak",
        "Trading_LOG_20261112_181500000Z.trn",
        "Trading_FULL_20261126_173000000Z.bak",
        "TradingBackupCert.cer",
        ".Trading_LOG_20261110_174500000Z.trn.part",
    ] {
        write(dir.path(), n, b"x", OLD);
    }
    // A folder that happens to have a backup's name is not a backup.
    fs::create_dir(dir.path().join("Trading_LOG_20200101_000000000Z.trn")).unwrap();
    let now = days_from_civil(2026, 11, 26) * DAY_MS + 18 * 3_600_000;
    let before = names(dir.path());
    let files =
        |d: &Path| -> Vec<String> { list(d).unwrap().into_iter().map(|f| f.name).collect() };
    let planned = plan_prune(&files(dir.path()), now, ON_PC);
    assert_eq!(
        planned,
        vec![
            "Trading_FULL_20261110_173000000Z.bak",
            "Trading_LOG_20261110_174500000Z.trn"
        ]
    );

    let dry = run_prune(dir.path(), now, ON_PC, true).unwrap();
    assert_eq!(dry.deleted, planned);
    assert_eq!(names(dir.path()), before);

    let real = run_prune(dir.path(), now, ON_PC, false).unwrap();
    assert_eq!(real.deleted, planned);
    assert_eq!(real.errors, Vec::<String>::new());
    let after = names(dir.path());
    assert_eq!(after.len(), before.len() - 2);
    assert!(after.contains(&"TradingBackupCert.cer".to_string()));
    assert!(after.contains(&".Trading_LOG_20261110_174500000Z.trn.part".to_string()));
    assert!(
        dir.path()
            .join("Trading_LOG_20200101_000000000Z.trn")
            .is_dir()
    );
    assert!(plan_prune(&files(dir.path()), now, ON_PC).is_empty());
}
