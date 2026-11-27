//! The DPAPI self-test (Stage 5, S5.6; Doc 13, 13.8): does DPAPI work for the account the service runs as, across a
//! service restart and a Windows restart? The real secrets depend on it, so it runs at every start, before anything
//! else, with the same protector and entropy as the secrets file.
//!
//! The first start makes a random 32-byte value, protects it, and saves the protected value with the SHA-256 of the
//! original in `dpapi-selftest.json` in the data folder ([`Outcome::Created`]). Every later start unprotects it and
//! compares the hashes ([`Outcome::Ok`] or [`Outcome::Fail`]). A failure never changes the file, so the evidence stays.

use crate::secrets::{DpapiScope, Protector};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "dpapi-selftest.json";
const VALUE_BYTES: usize = 32;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileV1 {
    version: u32,
    scope: DpapiScope,
    created_utc: String,
    blob: String,
    sha256: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The first start: the test value was made and saved. `note` says why, when it wasn't simply the first start.
    Created { note: Option<String> },
    /// The saved value came back with the same hash.
    Ok { created_utc: String },
    /// DPAPI refused, the value came back different, or the file can't be used. The reason never holds the value.
    Fail { reason: String },
}

impl Outcome {
    /// The event name for the log and `ops.SystemEvent` (VARCHAR(24)).
    pub fn event(&self) -> &'static str {
        match self {
            Outcome::Created { .. } => "DPAPI_SELFTEST_CREATED",
            Outcome::Ok { .. } => "DPAPI_SELFTEST_OK",
            Outcome::Fail { .. } => "DPAPI_SELFTEST_FAIL",
        }
    }

    /// The details, in words, for the log.
    pub fn detail(&self) -> String {
        match self {
            Outcome::Created { note: None } => "made and saved a new test value".into(),
            Outcome::Created { note: Some(n) } => format!("made and saved a new test value: {n}"),
            Outcome::Ok { created_utc } => {
                format!("the test value saved at {created_utc} came back unchanged")
            }
            Outcome::Fail { reason } => reason.clone(),
        }
    }
}

pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE_NAME)
}

/// Runs the self-test in `data_dir` with `protector`, which must use `scope`. `now_utc` is recorded when a value is
/// made. `random` fills a buffer from the system's secure random source ([`fill_random`] in production).
pub fn run<P: Protector>(
    data_dir: &Path,
    protector: &P,
    scope: DpapiScope,
    now_utc: &str,
    random: impl FnOnce(&mut [u8]) -> Result<(), String>,
) -> Outcome {
    let file = path(data_dir);
    let bytes = match std::fs::read(&file) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return create(&file, protector, scope, now_utc, random, None);
        }
        Err(e) => return fail(format!("can't read {}: {e}", file.display())),
    };
    let saved: FileV1 = match serde_json::from_slice(&bytes) {
        Ok(f) => f,
        Err(e) => {
            return fail(format!(
                "{} is damaged ({e}); it was left as it is",
                file.display()
            ));
        }
    };
    if saved.version != 1 {
        return fail(format!(
            "{} has version {}, which this build doesn't know",
            file.display(),
            saved.version
        ));
    }
    if saved.scope != scope {
        // The setting moved to the other scope (Doc 10, 10.3's fallback): keep the old file and start a new test.
        let kept = data_dir.join(format!("{FILE_NAME}.{}-scope.old", saved.scope.as_str()));
        if let Err(e) = std::fs::rename(&file, &kept) {
            return fail(format!(
                "the scope changed, but {} couldn't be set aside: {e}",
                file.display()
            ));
        }
        let note = format!(
            "the scope changed from {} to {}; the old test was kept as {}",
            saved.scope.as_str(),
            scope.as_str(),
            kept.display()
        );
        return create(&file, protector, scope, now_utc, random, Some(note));
    }
    let blob = match STANDARD.decode(saved.blob.as_bytes()) {
        Ok(b) => b,
        Err(e) => {
            return fail(format!(
                "{} is damaged (the blob isn't base64: {e})",
                file.display()
            ));
        }
    };
    let plain = match protector.unprotect(&blob) {
        Ok(p) => p,
        Err(e) => return fail(format!("the saved test value couldn't be unprotected: {e}")),
    };
    if hex(&Sha256::digest(&plain[..])) == saved.sha256 {
        Outcome::Ok {
            created_utc: saved.created_utc,
        }
    } else {
        fail("the saved test value came back different: its SHA-256 doesn't match".into())
    }
}

fn create<P: Protector>(
    file: &Path,
    protector: &P,
    scope: DpapiScope,
    now_utc: &str,
    random: impl FnOnce(&mut [u8]) -> Result<(), String>,
    note: Option<String>,
) -> Outcome {
    let mut value = zeroize::Zeroizing::new([0u8; VALUE_BYTES]);
    if let Err(e) = random(&mut value[..]) {
        return fail(format!("the system's random source failed: {e}"));
    }
    let blob = match protector.protect(&value[..]) {
        Ok(b) => b,
        Err(e) => return fail(format!("the test value couldn't be protected: {e}")),
    };
    let f = FileV1 {
        version: 1,
        scope,
        created_utc: now_utc.to_string(),
        blob: STANDARD.encode(blob),
        sha256: hex(&Sha256::digest(&value[..])),
    };
    let bytes = serde_json::to_vec_pretty(&f).expect("a plain struct serializes");
    match crate::files::write_atomic(file, &bytes) {
        Ok(()) => Outcome::Created { note },
        Err(e) => fail(format!("{} couldn't be written: {e}", file.display())),
    }
}

fn fail(reason: String) -> Outcome {
    Outcome::Fail { reason }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The system's secure random source (`ProcessPrng` on Windows).
pub fn fill_random(buf: &mut [u8]) -> Result<(), String> {
    getrandom::fill(buf).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestProtector;

    const NOW: &str = "2026-11-27T05:00:00Z";

    fn first(d: &tempfile::TempDir, p: &TestProtector) -> Outcome {
        run(d.path(), p, DpapiScope::User, NOW, fill_random)
    }

    fn again(d: &tempfile::TempDir, p: &TestProtector) -> Outcome {
        run(d.path(), p, DpapiScope::User, "later", |_| {
            panic!("no new value on a later start")
        })
    }

    fn file_json(d: &tempfile::TempDir) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(path(d.path())).unwrap()).unwrap()
    }

    #[test]
    fn created_on_the_first_start_then_ok_on_every_later_one() {
        let d = tempfile::tempdir().unwrap();
        let p = TestProtector(0x5A);
        let o = first(&d, &p);
        assert_eq!(o, Outcome::Created { note: None });
        assert_eq!(o.event(), "DPAPI_SELFTEST_CREATED");
        for _ in 0..3 {
            let o = again(&d, &p);
            assert_eq!(
                o,
                Outcome::Ok {
                    created_utc: NOW.into()
                }
            );
            assert_eq!(o.event(), "DPAPI_SELFTEST_OK");
        }
        let f = file_json(&d);
        assert_eq!(f["version"], 1);
        assert_eq!(f["scope"], "user");
        assert_eq!(f["sha256"].as_str().unwrap().len(), 64);
        assert!(STANDARD.decode(f["blob"].as_str().unwrap()).unwrap().len() > VALUE_BYTES);
    }

    #[test]
    fn the_value_is_random_and_only_its_hash_is_saved_in_clear() {
        let (d1, d2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let p = TestProtector(0x5A);
        let mut seen = Vec::new();
        for d in [&d1, &d2] {
            run(d.path(), &p, DpapiScope::User, NOW, |b| {
                fill_random(b)?;
                seen.push(b.to_vec());
                Ok(())
            });
        }
        assert_ne!(seen[0], seen[1]);
        let raw = std::fs::read_to_string(path(d1.path())).unwrap();
        assert!(
            !raw.contains(&hex(&seen[0])),
            "the value itself is never written"
        );
        assert!(raw.contains(&hex(&Sha256::digest(&seen[0]))));
    }

    #[test]
    fn another_account_or_entropy_fails_and_leaves_the_file() {
        let d = tempfile::tempdir().unwrap();
        first(&d, &TestProtector(0x5A));
        let before = std::fs::read(path(d.path())).unwrap();
        let o = again(&d, &TestProtector(0x11));
        assert_eq!(o.event(), "DPAPI_SELFTEST_FAIL");
        assert!(
            o.detail().contains("couldn't be unprotected"),
            "{}",
            o.detail()
        );
        assert_eq!(std::fs::read(path(d.path())).unwrap(), before);
    }

    #[test]
    fn a_changed_hash_or_blob_fails() {
        let d = tempfile::tempdir().unwrap();
        let p = TestProtector(0x5A);
        first(&d, &p);
        let good = std::fs::read(path(d.path())).unwrap();

        let mut f = file_json(&d);
        f["sha256"] = serde_json::Value::String("0".repeat(64));
        std::fs::write(path(d.path()), serde_json::to_vec(&f).unwrap()).unwrap();
        let o = again(&d, &p);
        assert!(o.detail().contains("came back different"), "{}", o.detail());

        std::fs::write(path(d.path()), &good).unwrap();
        let mut f = file_json(&d);
        let mut blob = STANDARD.decode(f["blob"].as_str().unwrap()).unwrap();
        blob[5] ^= 0x01;
        f["blob"] = serde_json::Value::String(STANDARD.encode(blob));
        std::fs::write(path(d.path()), serde_json::to_vec(&f).unwrap()).unwrap();
        assert_eq!(again(&d, &p).event(), "DPAPI_SELFTEST_FAIL");
    }

    #[test]
    fn a_damaged_or_future_file_fails_and_is_never_overwritten() {
        let d = tempfile::tempdir().unwrap();
        let p = TestProtector(0x5A);
        for bad in [
            &b"{ not json"[..],
            br#"{"version":2,"scope":"user","created_utc":"t","blob":"","sha256":""}"#,
        ] {
            std::fs::write(path(d.path()), bad).unwrap();
            let o = run(d.path(), &p, DpapiScope::User, NOW, fill_random);
            assert_eq!(o.event(), "DPAPI_SELFTEST_FAIL", "{}", o.detail());
            assert_eq!(std::fs::read(path(d.path())).unwrap(), bad);
        }
        // A good test file from a newer build: refused for its version, not for its content.
        std::fs::remove_file(path(d.path())).unwrap();
        first(&d, &p);
        let mut f = file_json(&d);
        f["version"] = serde_json::json!(2);
        let newer = serde_json::to_vec(&f).unwrap();
        std::fs::write(path(d.path()), &newer).unwrap();
        let o = again(&d, &p);
        assert!(o.detail().contains("has version 2"), "{}", o.detail());
        assert_eq!(std::fs::read(path(d.path())).unwrap(), newer);
    }

    #[test]
    fn a_change_to_machine_scope_keeps_the_old_test_and_starts_a_new_one() {
        let d = tempfile::tempdir().unwrap();
        let p = TestProtector(0x5A);
        first(&d, &p);
        let old = std::fs::read(path(d.path())).unwrap();
        let o = run(d.path(), &p, DpapiScope::Machine, NOW, fill_random);
        assert_eq!(o.event(), "DPAPI_SELFTEST_CREATED");
        assert!(
            o.detail().contains("from user to machine"),
            "{}",
            o.detail()
        );
        assert_eq!(
            std::fs::read(d.path().join("dpapi-selftest.json.user-scope.old")).unwrap(),
            old
        );
        assert_eq!(file_json(&d)["scope"], "machine");
        let o = run(d.path(), &p, DpapiScope::Machine, NOW, |_| {
            panic!("no new value")
        });
        assert_eq!(o.event(), "DPAPI_SELFTEST_OK");
    }

    #[test]
    fn a_protector_or_random_source_that_fails_writes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let o = run(
            d.path(),
            &TestProtector::refusing(),
            DpapiScope::User,
            NOW,
            fill_random,
        );
        assert!(
            o.detail().contains("couldn't be protected"),
            "{}",
            o.detail()
        );
        let o = run(
            d.path(),
            &TestProtector(0x5A),
            DpapiScope::User,
            NOW,
            |_| Err("no entropy".into()),
        );
        assert!(
            o.detail().contains("random source failed: no entropy"),
            "{}",
            o.detail()
        );
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_missing_data_folder_fails_without_creating_it() {
        let d = tempfile::tempdir().unwrap();
        let missing = d.path().join("nope");
        let o = run(
            &missing,
            &TestProtector(0x5A),
            DpapiScope::User,
            NOW,
            fill_random,
        );
        assert!(o.detail().contains("couldn't be written"), "{}", o.detail());
        assert!(!missing.exists());
    }
}
