//! Secrets at rest (SEC-3): the Anthropic key, the Telegram bot token and the heartbeat URL. Nothing else is secret
//! enough to need this: there is no IBKR password (you type it into Gateway) and no database password (Windows login).
//!
//! The file `C:\ProgramData\Trading\secrets.dpapi` is JSON with one DPAPI blob per secret, in base64, and when each
//! was set. A value lives in memory only inside [`Secret`], which never prints and is wiped when dropped. The service
//! reads a value when it needs it (Doc 6) and never logs it, returns it from the API, or stores it in the database.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use zeroize::Zeroizing;

/// The fixed extra entropy passed to every DPAPI call (Doc 10, 10.3). A program that only knows the file can't
/// decrypt it, even as the same account. It sits in the program, so it's a hurdle, not a secret.
pub const ENTROPY: &[u8] = b"trading-platform/dpapi/v1";

/// DPAPI's scope, set by `[secrets] dpapi_scope` in tradingd.toml. User scope ties a blob to the service's own
/// account; machine scope is the fallback if user scope fails under the virtual account (Doc 10, 10.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DpapiScope {
    #[default]
    User,
    Machine,
}

impl DpapiScope {
    pub fn as_str(self) -> &'static str {
        match self {
            DpapiScope::User => "user",
            DpapiScope::Machine => "machine",
        }
    }
}

/// The only names the store accepts, so a typo can't create a secret nobody reads.
pub const KNOWN: [&str; 4] = [
    "anthropic_api_key",
    "telegram_bot_token",
    "healthchecks_ping_url",
    "alphavantage_api_key",
];

pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

#[derive(Debug)]
pub enum SecretError {
    Io(std::io::Error),
    Format(String),
    Protect(String),
    UnknownName(String),
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretError::Io(e) => write!(f, "secrets file: {e}"),
            SecretError::Format(m) => write!(f, "secrets file is not valid: {m}"),
            SecretError::Protect(m) => write!(f, "DPAPI: {m}"),
            SecretError::UnknownName(n) => write!(f, "unknown secret name {n:?}"),
        }
    }
}

impl std::error::Error for SecretError {}

impl From<std::io::Error> for SecretError {
    fn from(e: std::io::Error) -> Self {
        SecretError::Io(e)
    }
}

/// DPAPI in production ([`dpapi::Dpapi`], Windows only); a test double in the unit tests.
pub trait Protector {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, SecretError>;
    fn unprotect(&self, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretError>;
}

#[derive(Serialize, Deserialize)]
struct FileV1 {
    version: u32,
    entries: BTreeMap<String, Entry>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    blob: String,
    set_utc: String,
}

pub struct SecretStore<P> {
    path: PathBuf,
    protector: P,
}

impl<P: Protector> SecretStore<P> {
    pub fn new(path: impl Into<PathBuf>, protector: P) -> Self {
        Self {
            path: path.into(),
            protector,
        }
    }

    fn load(&self) -> Result<FileV1, SecretError> {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                let f: FileV1 = serde_json::from_slice(&bytes)
                    .map_err(|e| SecretError::Format(e.to_string()))?;
                if f.version != 1 {
                    return Err(SecretError::Format(format!("version {}", f.version)));
                }
                Ok(f)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(FileV1 {
                version: 1,
                entries: BTreeMap::new(),
            }),
            Err(e) => Err(e.into()),
        }
    }

    pub fn get(&self, name: &str) -> Result<Option<Secret>, SecretError> {
        check_name(name)?;
        let f = self.load()?;
        let Some(e) = f.entries.get(name) else {
            return Ok(None);
        };
        let blob = STANDARD
            .decode(&e.blob)
            .map_err(|e| SecretError::Format(e.to_string()))?;
        let plain = self.protector.unprotect(&blob)?;
        let text = std::str::from_utf8(&plain)
            .map_err(|_| SecretError::Format("value is not UTF-8".into()))?;
        Ok(Some(Secret::new(text.to_string())))
    }

    /// Adds or replaces one secret. A file that can't be read is never overwritten, so one bad write can't lose
    /// the other secrets.
    pub fn set(&self, name: &str, value: &Secret, set_utc: &str) -> Result<(), SecretError> {
        check_name(name)?;
        let mut f = self.load()?;
        let blob = self.protector.protect(value.expose().as_bytes())?;
        f.entries.insert(
            name.to_string(),
            Entry {
                blob: STANDARD.encode(blob),
                set_utc: set_utc.to_string(),
            },
        );
        self.write_atomic(&f)
    }

    pub fn remove(&self, name: &str) -> Result<bool, SecretError> {
        check_name(name)?;
        let mut f = self.load()?;
        let removed = f.entries.remove(name).is_some();
        if removed {
            self.write_atomic(&f)?;
        }
        Ok(removed)
    }

    /// Names and when each was set, for the Settings page. Never the values.
    pub fn list(&self) -> Result<Vec<(String, String)>, SecretError> {
        Ok(self
            .load()?
            .entries
            .into_iter()
            .map(|(k, e)| (k, e.set_utc))
            .collect())
    }

    /// Written through [`crate::files::write_atomic`], so a crash leaves either the old file or the new one.
    fn write_atomic(&self, f: &FileV1) -> Result<(), SecretError> {
        let bytes = serde_json::to_vec_pretty(f).map_err(|e| SecretError::Format(e.to_string()))?;
        crate::files::write_atomic(&self.path, &bytes)?;
        Ok(())
    }
}

fn check_name(name: &str) -> Result<(), SecretError> {
    if KNOWN.contains(&name) {
        Ok(())
    } else {
        Err(SecretError::UnknownName(name.to_string()))
    }
}

/// Windows DPAPI. User scope (the default) ties every blob to the account the service runs as: another account on
/// the PC can't decrypt it even if it can read the file. Machine scope lets any account on this PC decrypt what it can
/// read, so it relies on the file's ACL; it is the fallback if user scope doesn't work under the service's virtual
/// account (Needs testing). Either way a copy of the file is useless on another PC.
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod dpapi {
    use super::{Protector, SecretError};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN,
        CryptProtectData, CryptUnprotectData,
    };
    use zeroize::Zeroizing;

    pub struct Dpapi {
        machine_scope: bool,
        entropy: Vec<u8>,
    }

    impl Dpapi {
        /// `entropy` is a fixed, app-specific value ([`super::ENTROPY`]); the same one must be used to decrypt.
        pub fn new(scope: super::DpapiScope, entropy: &[u8]) -> Self {
            Self {
                machine_scope: scope == super::DpapiScope::Machine,
                entropy: entropy.to_vec(),
            }
        }
        pub fn user_scope(entropy: &[u8]) -> Self {
            Self {
                machine_scope: false,
                entropy: entropy.to_vec(),
            }
        }
        pub fn machine_scope(entropy: &[u8]) -> Self {
            Self {
                machine_scope: true,
                entropy: entropy.to_vec(),
            }
        }
    }

    fn blob(data: &[u8]) -> Result<CRYPT_INTEGER_BLOB, SecretError> {
        let len = u32::try_from(data.len())
            .map_err(|_| SecretError::Protect("value too large".into()))?;
        Ok(CRYPT_INTEGER_BLOB {
            cbData: len,
            pbData: data.as_ptr().cast_mut(),
        })
    }

    /// Copies DPAPI's output, wipes DPAPI's buffer and frees it with LocalFree, as the documentation requires.
    fn take(out: CRYPT_INTEGER_BLOB) -> Zeroizing<Vec<u8>> {
        let len = out.cbData as usize;
        // SAFETY: after a successful call, pbData points to cbData bytes that DPAPI allocated with LocalAlloc.
        let copy = Zeroizing::new(unsafe { std::slice::from_raw_parts(out.pbData, len) }.to_vec());
        // SAFETY: the same buffer, wiped and then released exactly once with LocalFree.
        unsafe {
            std::ptr::write_bytes(out.pbData, 0, len);
            LocalFree(out.pbData.cast());
        }
        copy
    }

    impl Protector for Dpapi {
        fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, SecretError> {
            let input = blob(plain)?;
            let entropy = blob(&self.entropy)?;
            let flags = CRYPTPROTECT_UI_FORBIDDEN
                | if self.machine_scope {
                    CRYPTPROTECT_LOCAL_MACHINE
                } else {
                    0
                };
            let mut out = CRYPT_INTEGER_BLOB {
                cbData: 0,
                pbData: std::ptr::null_mut(),
            };
            // SAFETY: input and entropy borrow live slices for the duration of the call; out is filled by the call.
            let ok = unsafe {
                CryptProtectData(
                    &input,
                    std::ptr::null(),
                    &entropy,
                    std::ptr::null(),
                    std::ptr::null(),
                    flags,
                    &mut out,
                )
            };
            if ok == 0 {
                return Err(SecretError::Protect(format!(
                    "CryptProtectData: {}",
                    std::io::Error::last_os_error()
                )));
            }
            Ok(take(out).to_vec())
        }

        fn unprotect(&self, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretError> {
            let input = blob(sealed)?;
            let entropy = blob(&self.entropy)?;
            let mut out = CRYPT_INTEGER_BLOB {
                cbData: 0,
                pbData: std::ptr::null_mut(),
            };
            // SAFETY: as above; the description output is not requested.
            let ok = unsafe {
                CryptUnprotectData(
                    &input,
                    std::ptr::null_mut(),
                    &entropy,
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            };
            if ok == 0 {
                return Err(SecretError::Protect(format!(
                    "CryptUnprotectData: {}",
                    std::io::Error::last_os_error()
                )));
            }
            Ok(take(out))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn user_and_machine_scope_round_trip_and_need_the_same_entropy() {
            for p in [
                Dpapi::user_scope(b"trading-v1"),
                Dpapi::machine_scope(b"trading-v1"),
            ] {
                let sealed = p.protect(b"sk-ant-test").unwrap();
                assert_eq!(&p.unprotect(&sealed).unwrap()[..], b"sk-ant-test");
                assert!(Dpapi::user_scope(b"other").unprotect(&sealed).is_err());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestProtector;

    fn store(dir: &tempfile::TempDir) -> SecretStore<TestProtector> {
        SecretStore::new(dir.path().join("secrets.dpapi"), TestProtector(0x5A))
    }

    #[test]
    fn set_then_get_round_trips_and_an_absent_secret_is_none() {
        let d = tempfile::tempdir().unwrap();
        let s = store(&d);
        assert!(s.get("telegram_bot_token").unwrap().is_none());
        s.set(
            "anthropic_api_key",
            &Secret::new("sk-ant-api03-EXAMPLE".into()),
            "2026-11-26T16:00:00Z",
        )
        .unwrap();
        assert_eq!(
            s.get("anthropic_api_key").unwrap().unwrap().expose(),
            "sk-ant-api03-EXAMPLE"
        );
    }

    #[test]
    fn the_file_never_holds_the_value_in_clear() {
        let d = tempfile::tempdir().unwrap();
        let s = store(&d);
        s.set(
            "telegram_bot_token",
            &Secret::new("123456:ABC-DEF".into()),
            "t",
        )
        .unwrap();
        let raw = std::fs::read_to_string(d.path().join("secrets.dpapi")).unwrap();
        assert!(!raw.contains("123456:ABC-DEF"));
        assert!(raw.contains("telegram_bot_token"));
    }

    #[test]
    fn a_secret_never_prints_its_value() {
        let d = tempfile::tempdir().unwrap();
        let s = store(&d);
        s.set(
            "healthchecks_ping_url",
            &Secret::new("https://hc-ping.com/uuid-here".into()),
            "t",
        )
        .unwrap();
        let shown = format!(
            "{:?} {:?}",
            s.get("healthchecks_ping_url").unwrap(),
            Secret::new("x".into())
        );
        assert_eq!(shown, "Some(Secret(***)) Secret(***)");
    }

    #[test]
    fn unknown_names_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let err = store(&d)
            .set("anthropic_key", &Secret::new("x".into()), "t")
            .unwrap_err();
        assert!(matches!(err, SecretError::UnknownName(_)));
    }

    #[test]
    fn a_changed_blob_or_the_wrong_key_fails_instead_of_returning_garbage() {
        let d = tempfile::tempdir().unwrap();
        let s = store(&d);
        s.set("anthropic_api_key", &Secret::new("sk-ant-1".into()), "t")
            .unwrap();
        let other = SecretStore::new(d.path().join("secrets.dpapi"), TestProtector(0x11));
        assert!(matches!(
            other.get("anthropic_api_key"),
            Err(SecretError::Protect(_))
        ));
        let path = d.path().join("secrets.dpapi");
        let mut f: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let blob = f["entries"]["anthropic_api_key"]["blob"]
            .as_str()
            .unwrap()
            .to_string();
        let mut bytes = STANDARD.decode(blob).unwrap();
        bytes[4] ^= 0xFF;
        f["entries"]["anthropic_api_key"]["blob"] =
            serde_json::Value::String(STANDARD.encode(bytes));
        std::fs::write(&path, serde_json::to_vec(&f).unwrap()).unwrap();
        assert!(matches!(
            s.get("anthropic_api_key"),
            Err(SecretError::Protect(_))
        ));
    }

    #[test]
    fn a_damaged_file_is_never_overwritten() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("secrets.dpapi");
        std::fs::write(&path, b"{ not json").unwrap();
        let s = store(&d);
        assert!(matches!(
            s.set("anthropic_api_key", &Secret::new("x".into()), "t"),
            Err(SecretError::Format(_))
        ));
        assert_eq!(std::fs::read(&path).unwrap(), b"{ not json");
    }

    #[test]
    fn a_future_file_version_is_refused() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("secrets.dpapi"),
            br#"{"version":2,"entries":{}}"#,
        )
        .unwrap();
        assert!(matches!(store(&d).list(), Err(SecretError::Format(_))));
    }

    #[test]
    fn replacing_and_removing_keep_the_others_and_leave_no_temporary_file() {
        let d = tempfile::tempdir().unwrap();
        let s = store(&d);
        s.set("anthropic_api_key", &Secret::new("a1".into()), "t1")
            .unwrap();
        s.set("telegram_bot_token", &Secret::new("b1".into()), "t1")
            .unwrap();
        s.set("anthropic_api_key", &Secret::new("a2".into()), "t2")
            .unwrap();
        assert_eq!(s.get("anthropic_api_key").unwrap().unwrap().expose(), "a2");
        assert!(s.remove("telegram_bot_token").unwrap());
        assert!(!s.remove("telegram_bot_token").unwrap());
        assert_eq!(
            s.list().unwrap(),
            vec![("anthropic_api_key".to_string(), "t2".to_string())]
        );
        let names: Vec<String> = std::fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["secrets.dpapi".to_string()]);
    }
}
