//! The Disk check in the service (Stage 5, B43 part 3; Doc 10, 10.5): the free space on the backups' disk every
//! interval, degraded under 15% free, down under 5% or when it can't be read, and nothing where it isn't measured.
//! The measure is a stand-in here: only Windows has the real one, which these tests can't call on Linux.

use api::types::CheckState;
use ops::disk::Space;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::watch;

const GB: u64 = 1_000_000_000;
const EVERY: Duration = Duration::from_millis(50);
/// The stand-in's free space; `u64::MAX` makes it fail as a missing drive does.
static FREE: AtomicU64 = AtomicU64::new(200 * GB);

fn measure(_: &Path) -> std::io::Result<Space> {
    match FREE.load(Ordering::SeqCst) {
        u64::MAX => Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "the device is not ready",
        )),
        free => Ok(Space {
            free,
            total: 500 * GB,
        }),
    }
}

fn unsupported(_: &Path) -> std::io::Result<Space> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "free space is measured on Windows only",
    ))
}

fn disk(m: &api::Monitor) -> (CheckState, Option<String>) {
    let row = m
        .status()
        .checks
        .into_iter()
        .find(|c| c.key == "disk")
        .unwrap();
    (row.state, row.detail)
}

async fn until(m: &api::Monitor, want: (CheckState, Option<&str>)) {
    for _ in 0..100 {
        let (s, d) = disk(m);
        if s == want.0 && d.as_deref() == want.1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the disk check is {:?}, not {want:?}", disk(m));
}

#[tokio::test]
async fn the_disk_check_follows_the_free_space_until_a_stop() {
    let m = api::Monitor::new("tradingd test");
    let (tx, rx) = watch::channel(false);
    let path = PathBuf::from(r"C:\TradingBackup");
    let task = tokio::spawn(tradingd::disk_loop(path, m.clone(), rx, measure, EVERY));
    until(&m, (CheckState::Healthy, None)).await;

    FREE.store(60 * GB, Ordering::SeqCst);
    until(
        &m,
        (
            CheckState::Degraded,
            Some("12.0% free (60.0 GB of 500.0 GB)"),
        ),
    )
    .await;
    assert!(
        m.failing_for_entries(ops::health::Env::Virtual).is_empty(),
        "low isn't blocking"
    );

    FREE.store(20 * GB, Ordering::SeqCst);
    until(
        &m,
        (CheckState::Down, Some("4.0% free (20.0 GB of 500.0 GB)")),
    )
    .await;
    assert_eq!(
        m.failing_for_entries(ops::health::Env::Virtual),
        ["Disk is down: 4.0% free (20.0 GB of 500.0 GB)"],
        "under 5% blocks new entries"
    );

    // A drive that went away is down too, with why.
    FREE.store(u64::MAX, Ordering::SeqCst);
    until(
        &m,
        (
            CheckState::Down,
            Some(
                r"the free space on C:\TradingBackup's disk can't be read: the device is not ready",
            ),
        ),
    )
    .await;

    FREE.store(200 * GB, Ordering::SeqCst);
    until(&m, (CheckState::Healthy, None)).await;

    tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("a stop ends the check")
        .unwrap();
}

#[tokio::test]
async fn where_nothing_measures_the_disk_the_check_stays_missing() {
    let m = api::Monitor::new("tradingd test");
    let (_tx, rx) = watch::channel(false);
    // It ends at once, having reported nothing.
    tokio::time::timeout(
        Duration::from_secs(1),
        tradingd::disk_loop(
            PathBuf::from("/var/backups"),
            m.clone(),
            rx,
            unsupported,
            EVERY,
        ),
    )
    .await
    .unwrap();
    assert_eq!(disk(&m), (CheckState::Missing, None));
    assert!(
        m.failing_for_entries(ops::health::Env::Virtual).is_empty(),
        "a check nothing measures isn't a failure"
    );
    // The real measure is Windows-only: here it says so the same way.
    #[cfg(not(windows))]
    {
        let (_tx, rx) = watch::channel(false);
        tokio::time::timeout(
            Duration::from_secs(1),
            tradingd::disk_loop(PathBuf::from("/"), m.clone(), rx, ops::disk::space, EVERY),
        )
        .await
        .unwrap();
        assert_eq!(disk(&m).0, CheckState::Missing);
    }
}
