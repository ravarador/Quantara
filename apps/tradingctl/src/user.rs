//! `tradingctl user create`, `user reset` and `user set-pin` (Doc 10, 10.2; Stage 5, B12).
//!
//! They work on the database directly, under your Windows login. The password and PIN are asked for twice, never
//! shown, checked against the rules in `ops::passwords`, and kept only as Argon2id hashes. Each change writes its
//! audit row in the same transaction (`store::tables`), with the username and never a hash. Ending the dashboard's
//! sessions and sending the security alert after a reset belong to the service, once it has them (Stage 5, B40 and
//! B43): they start from that audit row.

use crate::terminal::Terminal;
use anyhow::{Context, Result, bail};
use ops::passwords::{
    self, MAX_PASSWORD_CHARS, MAX_PIN_DIGITS, MAX_USERNAME_CHARS, MIN_PASSWORD_CHARS,
    MIN_PIN_DIGITS, MIN_USERNAME_CHARS, PasswordError,
};
use ops::secrets::Secret;
use store::{Client, tables};

/// How many times a value is asked for before the command stops, changing nothing.
pub const TRIES: usize = 3;

/// Creates the dashboard's one user. Refused before anything is asked when a user exists already.
pub async fn create(c: &mut Client, t: &mut dyn Terminal) -> Result<String> {
    if let Some(u) = tables::users(c).await?.first() {
        bail!(
            "a user exists already ({}): use tradingctl user reset to set a new password and PIN",
            u.username
        );
    }
    let username = ask_username(t)?;
    let (password_hash, pin_hash) = ask_password_and_pin(t)?;
    tables::create_user(c, &username, &password_hash, &pin_hash).await?;
    t.say(&format!(
        "Created the user {username}. Only Argon2id hashes of the password and the PIN are kept."
    ));
    Ok(username)
}

/// A new password and PIN for the one user, with the failed sign-ins and the PIN lockout cleared.
pub async fn reset(c: &mut Client, t: &mut dyn Terminal) -> Result<String> {
    let user = only_user(c).await?;
    t.say(&format!("A new password and PIN for {}.", user.username));
    let (password_hash, pin_hash) = ask_password_and_pin(t)?;
    let username = tables::reset_user(c, &password_hash, &pin_hash).await?;
    t.say(&format!(
        "Set a new password and PIN for {username}, and cleared its failed sign-ins and PIN lockout."
    ));
    Ok(username)
}

/// A new PIN only, with the PIN lockout cleared. The PIN still has to differ from the password, which is checked
/// against the password's hash.
pub async fn set_pin(c: &mut Client, t: &mut dyn Terminal) -> Result<String> {
    let user = only_user(c).await?;
    t.say(&format!("A new PIN for {}.", user.username));
    let pin = ask_pin(t, |pin| {
        passwords::check_pin_differs_from_hash(pin, &user.password_hash)
    })?;
    let pin_hash = passwords::hash(&pin)?;
    let username = tables::set_pin(c, &pin_hash).await?;
    t.say(&format!(
        "Set a new PIN for {username}, and cleared its PIN lockout."
    ));
    Ok(username)
}

/// A new password and a new PIN that differs from it, as their Argon2id hashes (password, PIN). The values themselves
/// are wiped from memory when this returns.
pub fn ask_password_and_pin(t: &mut dyn Terminal) -> Result<(String, String)> {
    let password = ask_password(t)?;
    let pin = ask_pin(t, |pin| passwords::check_pin_differs(&password, pin))?;
    Ok((passwords::hash(&password)?, passwords::hash(&pin)?))
}

/// The one user, before anything is asked, so you don't type a password only to be refused.
async fn only_user(c: &mut Client) -> Result<tables::User> {
    let mut all = tables::users(c).await?;
    match all.len() {
        1 => Ok(all.remove(0)),
        0 => bail!("there is no user yet: run tradingctl user create"),
        n => bail!("there are {n} users, and the dashboard has one"),
    }
}

/// The username, shown as you type it, with spaces around it removed.
pub fn ask_username(t: &mut dyn Terminal) -> Result<String> {
    let prompt = format!(
        "Username ({MIN_USERNAME_CHARS} to {MAX_USERNAME_CHARS} letters, digits, dots, dashes or underscores, \
         starting with a letter): "
    );
    for _ in 0..TRIES {
        let typed = t.visible(&prompt).context("reading the username")?;
        let name = typed.trim();
        match passwords::check_username(name) {
            Ok(()) => return Ok(name.to_string()),
            Err(e) => t.say(&e.to_string()),
        }
    }
    bail!("nothing was changed: {TRIES} usernames were refused")
}

/// A new password, typed twice and never shown.
pub fn ask_password(t: &mut dyn Terminal) -> Result<Secret> {
    ask_twice(
        t,
        "password",
        &format!("{MIN_PASSWORD_CHARS} to {MAX_PASSWORD_CHARS} characters"),
        passwords::check_password,
    )
}

/// A new PIN, typed twice and never shown, that passes the PIN rules and `differs`.
pub fn ask_pin(
    t: &mut dyn Terminal,
    differs: impl Fn(&Secret) -> Result<(), PasswordError>,
) -> Result<Secret> {
    ask_twice(
        t,
        "PIN",
        &format!("{MIN_PIN_DIGITS} to {MAX_PIN_DIGITS} digits"),
        |pin| {
            passwords::check_pin(pin)?;
            differs(pin)
        },
    )
}

/// Asks for a new value without showing it, checks it, and asks for it again, until both match. A refusal says
/// which rule, never the value.
pub(crate) fn ask_twice(
    t: &mut dyn Terminal,
    what: &str,
    rule: &str,
    check: impl Fn(&Secret) -> Result<(), PasswordError>,
) -> Result<Secret> {
    for _ in 0..TRIES {
        let first = t
            .hidden(&format!("New {what}, {rule} (not shown as you type): "))
            .with_context(|| format!("reading the {what}"))?;
        if let Err(e) = check(&first) {
            t.say(&e.to_string());
            continue;
        }
        let again = t
            .hidden(&format!("The same {what} again: "))
            .with_context(|| format!("reading the {what}"))?;
        if again.expose() != first.expose() {
            t.say(&format!("The two {what}s don't match."));
            continue;
        }
        return Ok(first);
    }
    bail!("nothing was changed: {TRIES} tries without a {what} that could be used")
}
