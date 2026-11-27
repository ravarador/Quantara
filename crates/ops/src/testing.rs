//! Test doubles shared by the unit tests.

use crate::secrets::{Protector, SecretError};
use zeroize::Zeroizing;

/// A stand-in for DPAPI: XOR with a key standing for the account and entropy, plus a checksum, so a changed blob or
/// the wrong key fails instead of returning garbage, as DPAPI does. Key 0 refuses every call.
pub struct TestProtector(pub u8);

impl TestProtector {
    pub fn refusing() -> Self {
        TestProtector(0)
    }
}

fn checksum(data: &[u8]) -> [u8; 4] {
    let mut h: u32 = 0x811C_9DC5;
    for b in data {
        h = (h ^ u32::from(*b)).wrapping_mul(0x0100_0193);
    }
    h.to_le_bytes()
}

impl Protector for TestProtector {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, SecretError> {
        if self.0 == 0 {
            return Err(SecretError::Protect(
                "CryptProtectData: access is denied".into(),
            ));
        }
        let mut v = b"TP1".to_vec();
        v.extend(plain.iter().map(|b| b ^ self.0));
        v.extend(checksum(plain));
        Ok(v)
    }
    fn unprotect(&self, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretError> {
        if self.0 == 0 {
            return Err(SecretError::Protect(
                "CryptUnprotectData: access is denied".into(),
            ));
        }
        if blob.len() < 7 || &blob[..3] != b"TP1" {
            return Err(SecretError::Protect("not a blob".into()));
        }
        let body = &blob[3..blob.len() - 4];
        let plain = Zeroizing::new(body.iter().map(|b| b ^ self.0).collect::<Vec<u8>>());
        if checksum(&plain) != blob[blob.len() - 4..] {
            return Err(SecretError::Protect("the data is invalid".into()));
        }
        Ok(plain)
    }
}
