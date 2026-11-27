//! Your dashboard username, password and PIN (Doc 4; Doc 10, 10.2). Only the Argon2id hashes of the password and PIN
//! are kept, in `ops.AppUser`, as PHC strings (`$argon2id$v=19$m=19456,t=2,p=1$<salt>$<hash>`), which V001's
//! `CK_AppUser_Hashes` check accepts. Hashing takes about a fifth of a second on purpose; the service runs it on
//! Tokio's blocking pool (Doc 2).

use crate::secrets::Secret;
use argon2::{Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version};
use std::fmt;

/// The shortest password accepted. [Recommendation: long enough to resist guessing at 5 attempts a minute for years,
/// short enough to type]
pub const MIN_PASSWORD_CHARS: usize = 12;
/// The longest password accepted, which bounds the work an Argon2 call can be asked to do.
pub const MAX_PASSWORD_CHARS: usize = 128;
/// The PIN is digits only, typed for every action that raises risk (Doc 4, 4.3).
pub const MIN_PIN_DIGITS: usize = 6;
pub const MAX_PIN_DIGITS: usize = 12;
/// The username is typed at the sign-in page. [Recommendation: short, and plain enough to type the same way every
/// time; `ops.AppUser.Username` holds up to 64]
pub const MIN_USERNAME_CHARS: usize = 3;
pub const MAX_USERNAME_CHARS: usize = 32;

const PIN_SAME_AS_PASSWORD: &str = "The PIN must be different from the password.";

/// OWASP's recommended minimum for Argon2id: 19 MiB of memory, 2 passes, 1 lane. Written out, rather than taken from
/// `Argon2::default()`, so an upgrade of the crate can't change them silently.
const M_COST_KIB: u32 = 19 * 1024;
const T_COST: u32 = 2;
const P_COST: u32 = 1;

#[derive(Debug, PartialEq, Eq)]
pub enum PasswordError {
    /// The value breaks a rule; the message says which, and never contains the value.
    Rule(String),
    /// Argon2 itself failed, for example when the system's random source is unavailable.
    Hash(String),
}

impl fmt::Display for PasswordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PasswordError::Rule(m) => f.write_str(m),
            PasswordError::Hash(m) => write!(f, "Argon2id: {m}"),
        }
    }
}

impl std::error::Error for PasswordError {}

fn argon2() -> Argon2<'static> {
    let params =
        Params::new(M_COST_KIB, T_COST, P_COST, None).expect("fixed, valid Argon2 parameters");
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
}

/// The password rules: 12 to 128 characters, not all the same character, and no line breaks, which a terminal could
/// turn into an early Enter.
pub fn check_password(password: &Secret) -> Result<(), PasswordError> {
    let p = password.expose();
    let n = p.chars().count();
    if n < MIN_PASSWORD_CHARS {
        return Err(PasswordError::Rule(format!(
            "The password needs at least {MIN_PASSWORD_CHARS} characters; it has {n}."
        )));
    }
    if n > MAX_PASSWORD_CHARS {
        return Err(PasswordError::Rule(format!(
            "The password can have at most {MAX_PASSWORD_CHARS} characters; it has {n}."
        )));
    }
    if p.contains(['\r', '\n']) {
        return Err(PasswordError::Rule(
            "The password can't contain a line break.".into(),
        ));
    }
    let mut chars = p.chars();
    let first = chars.next();
    if chars.all(|c| Some(c) == first) {
        return Err(PasswordError::Rule(
            "The password can't be one character repeated.".into(),
        ));
    }
    Ok(())
}

/// The PIN rules: 6 to 12 digits, not all the same digit, and not a run such as 123456 or 987654.
pub fn check_pin(pin: &Secret) -> Result<(), PasswordError> {
    let p = pin.expose();
    if !p.chars().all(|c| c.is_ascii_digit()) {
        return Err(PasswordError::Rule(
            "The PIN can only contain the digits 0 to 9.".into(),
        ));
    }
    let n = p.len();
    if !(MIN_PIN_DIGITS..=MAX_PIN_DIGITS).contains(&n) {
        return Err(PasswordError::Rule(format!(
            "The PIN needs {MIN_PIN_DIGITS} to {MAX_PIN_DIGITS} digits; it has {n}."
        )));
    }
    let d: Vec<i16> = p.bytes().map(|b| i16::from(b - b'0')).collect();
    let steps: Vec<i16> = d.windows(2).map(|w| w[1] - w[0]).collect();
    if steps.iter().all(|&s| s == 0) {
        return Err(PasswordError::Rule(
            "The PIN can't be one digit repeated.".into(),
        ));
    }
    if steps.iter().all(|&s| s == 1) || steps.iter().all(|&s| s == -1) {
        return Err(PasswordError::Rule(
            "The PIN can't be a run of digits such as 123456.".into(),
        ));
    }
    Ok(())
}

/// The PIN must differ from the password, so seeing one doesn't give away the other.
pub fn check_pin_differs(password: &Secret, pin: &Secret) -> Result<(), PasswordError> {
    if password.expose() == pin.expose() {
        return Err(PasswordError::Rule(PIN_SAME_AS_PASSWORD.into()));
    }
    Ok(())
}

/// The same rule when only the password's hash is known, as in `tradingctl user set-pin`.
pub fn check_pin_differs_from_hash(pin: &Secret, password_hash: &str) -> Result<(), PasswordError> {
    if verify(pin, password_hash) {
        return Err(PasswordError::Rule(PIN_SAME_AS_PASSWORD.into()));
    }
    Ok(())
}

/// The username rules: 3 to 32 characters, only the letters A to Z in either case, digits, `.`, `_` and `-`, and a
/// letter first. No spaces or look-alike letters, so it is typed the same way every time.
pub fn check_username(name: &str) -> Result<(), PasswordError> {
    let n = name.chars().count();
    if !(MIN_USERNAME_CHARS..=MAX_USERNAME_CHARS).contains(&n) {
        return Err(PasswordError::Rule(format!(
            "The username needs {MIN_USERNAME_CHARS} to {MAX_USERNAME_CHARS} characters; it has {n}."
        )));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(PasswordError::Rule(
            "The username can only contain the letters A to Z, the digits 0 to 9, dots, dashes and underscores."
                .into(),
        ));
    }
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return Err(PasswordError::Rule(
            "The username must start with a letter.".into(),
        ));
    }
    Ok(())
}

/// The Argon2id PHC string for `secret`, with a fresh random 16-byte salt.
pub fn hash(secret: &Secret) -> Result<String, PasswordError> {
    argon2()
        .hash_password(secret.expose().as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| PasswordError::Hash(e.to_string()))
}

/// True only when `secret` matches `phc`. A malformed or non-Argon2id string never matches. The parameters come from
/// the string itself, so a hash made with other parameters still verifies.
pub fn verify(secret: &Secret, phc: &str) -> bool {
    if !is_argon2id(phc) {
        return false;
    }
    match PasswordHash::new(phc) {
        Ok(h) => argon2()
            .verify_password(secret.expose().as_bytes(), &h)
            .is_ok(),
        Err(_) => false,
    }
}

/// What V001's check on `ops.AppUser` requires of both hashes.
pub fn is_argon2id(phc: &str) -> bool {
    phc.starts_with("$argon2id$")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> Secret {
        Secret::new(v.to_string())
    }

    #[test]
    fn a_hash_is_argon2id_with_the_written_parameters_and_verifies() {
        let h = hash(&s("correct horse battery")).unwrap();
        assert!(h.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"), "{h}");
        assert!(is_argon2id(&h));
        assert!(!is_argon2id(&h.replacen("$argon2id$", "$argon2i$", 1)));
        assert!(!is_argon2id(&h.replacen("$argon2id$", "$argon2d$", 1)));
        assert!(
            h.len() <= 255,
            "fits ops.AppUser.PasswordHash VARCHAR(255): {}",
            h.len()
        );
        assert!(verify(&s("correct horse battery"), &h));
        assert!(!verify(&s("correct horse batterz"), &h));
        assert!(!verify(&s(""), &h));
    }

    #[test]
    fn two_hashes_of_the_same_value_differ_because_each_gets_its_own_salt() {
        let (a, b) = (hash(&s("482916")).unwrap(), hash(&s("482916")).unwrap());
        assert_ne!(a, b);
        assert!(verify(&s("482916"), &a) && verify(&s("482916"), &b));
    }

    #[test]
    fn malformed_or_other_algorithm_strings_never_verify() {
        let h = hash(&s("correct horse battery")).unwrap();
        let argon2i = h.replacen("$argon2id$", "$argon2i$", 1);
        for bad in [
            "",
            "plain text",
            "$argon2id$",
            "$argon2id$v=19$m=19456,t=2,p=1$",
            &argon2i,
            &h[..h.len() - 3],
        ] {
            assert!(!verify(&s("correct horse battery"), bad), "{bad:?}");
        }
    }

    #[test]
    fn a_hash_made_with_other_parameters_still_verifies() {
        let other = Argon2::new(
            Algorithm::Argon2id,
            Version::V0x13,
            Params::new(8 * 1024, 3, 1, None).unwrap(),
        );
        let h = other
            .hash_password(b"correct horse battery")
            .unwrap()
            .to_string();
        assert!(h.contains("m=8192,t=3,p=1"));
        assert!(verify(&s("correct horse battery"), &h));
    }

    #[test]
    fn password_rules() {
        assert!(check_password(&s("correct horse")).is_ok());
        assert!(check_password(&s("a1b2c3d4e5f6")).is_ok(), "exactly 12");
        assert!(check_password(&s("a1b2c3d4e5f")).is_err(), "11");
        assert!(check_password(&s(&"ab".repeat(64))).is_ok(), "exactly 128");
        assert!(
            check_password(&s(&format!("{}a", "ab".repeat(64)))).is_err(),
            "129"
        );
        assert!(
            check_password(&s("Ünïcödé-pässwörd")).is_ok(),
            "counted in characters, not bytes"
        );
        assert!(check_password(&s(&"x".repeat(128).replacen('x', "y", 1))).is_ok());
        for (bad, why) in [
            ("short pass", "at least 12"),
            ("aaaaaaaaaaaaaaaa", "repeated"),
            ("correct horse\nbattery", "line break"),
            ("correct horse\rbattery", "line break"),
        ] {
            let e = check_password(&s(bad)).unwrap_err().to_string();
            assert!(e.contains(why), "{bad:?}: {e}");
            assert!(!e.contains(bad), "the message never repeats the value: {e}");
        }
        assert!(
            check_password(&s(&"ab".repeat(65)))
                .unwrap_err()
                .to_string()
                .contains("at most 128")
        );
    }

    #[test]
    fn pin_rules() {
        for good in ["482916", "000001", "13579246", "102938475610", "4829165"] {
            assert!(check_pin(&s(good)).is_ok(), "{good}");
        }
        for (bad, why) in [
            ("48291", "6 to 12"),
            ("1234567890123", "6 to 12"),
            ("48291a", "digits"),
            ("４８２９１６", "digits"),
            ("482 916", "digits"),
            ("", "6 to 12"),
            ("777777", "repeated"),
            ("123456", "run"),
            ("987654", "run"),
            ("3456789", "run"),
        ] {
            let e = check_pin(&s(bad)).unwrap_err().to_string();
            assert!(e.contains(why), "{bad:?}: {e}");
        }
    }

    #[test]
    fn the_pin_must_differ_from_the_password() {
        assert!(check_pin_differs(&s("482916482916"), &s("482916482916")).is_err());
        assert!(check_pin_differs(&s("correct horse"), &s("482916")).is_ok());
    }

    #[test]
    fn the_pin_must_differ_from_the_password_known_only_by_its_hash() {
        let h = hash(&s("482916482916")).unwrap();
        let e = check_pin_differs_from_hash(&s("482916482916"), &h).unwrap_err();
        assert_eq!(
            e.to_string(),
            "The PIN must be different from the password."
        );
        assert!(check_pin_differs_from_hash(&s("4829164829"), &h).is_ok());
        assert!(check_pin_differs_from_hash(&s("482916482917"), &h).is_ok());
    }

    #[test]
    fn username_rules() {
        for good in [
            "trader",
            "abc",
            "Trader-2.day_one",
            "a1234567890123456789012345678901",
        ] {
            assert!(check_username(good).is_ok(), "{good:?}");
        }
        assert_eq!(MAX_USERNAME_CHARS, 32);
        for (bad, why) in [
            ("", "3 to 32"),
            ("ab", "3 to 32"),
            ("a12345678901234567890123456789012", "3 to 32"),
            ("day trader", "only contain"),
            ("trader\n", "only contain"),
            ("träder", "only contain"),
            ("trader@home", "only contain"),
            ("1trader", "start with a letter"),
            ("_trader", "start with a letter"),
            ("-trader", "start with a letter"),
        ] {
            let e = check_username(bad).unwrap_err().to_string();
            assert!(e.contains(why), "{bad:?}: {e}");
        }
    }
}
