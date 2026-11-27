//! The user commands, run in-process with a scripted person in place of the console (Stage 5, B12).
//!
//! The first tests need no database: they cover how the username, password and PIN are asked for. The tests marked
//! `needs SQL Server` make their own database, with V001, and drop it at the end; see common/mod.rs.

mod common;

use common::{TestDb, random_password, random_pin};
use ops::passwords;
use ops::secrets::Secret;
use std::collections::VecDeque;
use std::io;
use store::tables;
use tradingctl::terminal::Terminal;
use tradingctl::user;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Visible,
    Hidden,
}

use Shown::{Hidden, Visible};

/// A person who types the scripted answers in order. A hidden answer asked for with a visible prompt, a visible one
/// asked for with a hidden prompt, or a question after the last answer fails the test.
struct Script {
    answers: VecDeque<(Shown, String)>,
    /// What the command showed, in order: each prompt, each visible answer as it was typed, and each line it said.
    screen: Vec<String>,
}

impl Script {
    fn new(answers: &[(Shown, &str)]) -> Script {
        Script {
            answers: answers.iter().map(|(s, a)| (*s, a.to_string())).collect(),
            screen: Vec::new(),
        }
    }

    fn screen(&self) -> String {
        self.screen.join("\n")
    }

    fn finished(&self) {
        assert!(
            self.answers.is_empty(),
            "{} answers were never asked for",
            self.answers.len()
        );
    }

    /// None of `secrets` was ever shown.
    fn never_showed(&self, secrets: &[&str]) {
        let screen = self.screen();
        for (i, s) in secrets.iter().enumerate() {
            assert!(
                !screen.contains(s),
                "secret {i} appeared on the screen (not printed here)"
            );
        }
    }
}

impl Terminal for Script {
    fn visible(&mut self, prompt: &str) -> io::Result<String> {
        self.screen.push(prompt.to_string());
        match self.answers.pop_front() {
            Some((Visible, a)) => {
                self.screen.push(a.clone());
                Ok(a)
            }
            Some((Hidden, _)) => {
                panic!("a hidden answer was asked for with a visible prompt: {prompt:?}")
            }
            None => panic!("{prompt:?} was asked after the last answer"),
        }
    }

    fn hidden(&mut self, prompt: &str) -> io::Result<Secret> {
        self.screen.push(prompt.to_string());
        match self.answers.pop_front() {
            Some((Hidden, a)) => Ok(Secret::new(a)),
            Some((Visible, _)) => {
                panic!("a visible answer was asked for with a hidden prompt: {prompt:?}")
            }
            None => panic!("{prompt:?} was asked after the last answer"),
        }
    }

    fn say(&mut self, text: &str) {
        self.screen.push(text.to_string());
    }
}

#[test]
fn the_username_is_trimmed_and_checked_and_three_refusals_change_nothing() {
    let mut t = Script::new(&[(Visible, "  trader \t")]);
    assert_eq!(user::ask_username(&mut t).unwrap(), "trader");
    assert!(
        t.screen[0].starts_with("Username (3 to 32 letters, digits, dots, dashes or underscores"),
        "{}",
        t.screen()
    );
    t.finished();

    let mut t = Script::new(&[(Visible, "ab"), (Visible, "1trader"), (Visible, "trader")]);
    assert_eq!(user::ask_username(&mut t).unwrap(), "trader");
    let s = t.screen();
    assert!(
        s.contains("The username needs 3 to 32 characters; it has 2."),
        "{s}"
    );
    assert!(s.contains("The username must start with a letter."), "{s}");
    t.finished();

    let mut t = Script::new(&[(Visible, "ab"), (Visible, "day trader"), (Visible, "_x_")]);
    let e = user::ask_username(&mut t).unwrap_err().to_string();
    assert_eq!(e, "nothing was changed: 3 usernames were refused");
    t.finished();
}

#[test]
fn the_password_is_typed_twice_never_shown_and_both_must_match() {
    let (pw, other) = (random_password(), random_password());
    let mut t = Script::new(&[(Hidden, &pw), (Hidden, &pw)]);
    assert_eq!(user::ask_password(&mut t).unwrap().expose(), pw);
    assert_eq!(
        t.screen,
        [
            "New password, 12 to 128 characters (not shown as you type): ",
            "The same password again: "
        ]
    );
    t.finished();

    let mut t = Script::new(&[
        (Hidden, "too short"),
        (Hidden, &pw),
        (Hidden, &other),
        (Hidden, &pw),
        (Hidden, &pw),
    ]);
    assert_eq!(user::ask_password(&mut t).unwrap().expose(), pw);
    let s = t.screen();
    assert!(
        s.contains("The password needs at least 12 characters; it has 9."),
        "{s}"
    );
    assert!(s.contains("The two passwords don't match."), "{s}");
    t.never_showed(&[&pw, &other, "too short"]);
    t.finished();
}

#[test]
fn three_tries_without_a_usable_password_change_nothing() {
    let (pw, other) = (random_password(), random_password());
    let mut t = Script::new(&[
        (Hidden, "too short"),
        (Hidden, &pw),
        (Hidden, &other),
        (Hidden, "aaaaaaaaaaaaaaaa"),
    ]);
    let e = user::ask_password(&mut t).unwrap_err().to_string();
    assert_eq!(
        e,
        "nothing was changed: 3 tries without a password that could be used"
    );
    assert!(
        t.screen()
            .contains("The password can't be one character repeated."),
        "{}",
        t.screen()
    );
    t.never_showed(&[&pw, &other, "too short", "aaaaaaaaaaaaaaaa"]);
    t.finished();
}

#[test]
fn the_pin_follows_its_rules_and_differs_from_the_password() {
    // Twelve digits make a valid password and a valid PIN, so only the last rule can refuse it.
    let password = random_pin(12);
    let (pin, other) = (random_pin(8), random_pin(7));
    let pw = Secret::new(password.clone());
    let mut t = Script::new(&[
        (Hidden, "123456"),
        (Hidden, &password),
        (Hidden, &pin),
        (Hidden, &pin),
    ]);
    let got = user::ask_pin(&mut t, |p| passwords::check_pin_differs(&pw, p)).unwrap();
    assert_eq!(got.expose(), pin);
    let s = t.screen();
    assert!(
        s.starts_with("New PIN, 6 to 12 digits (not shown as you type): "),
        "{s}"
    );
    assert!(
        s.contains("The PIN can't be a run of digits such as 123456."),
        "{s}"
    );
    assert!(
        s.contains("The PIN must be different from the password."),
        "{s}"
    );
    t.never_showed(&[&password, &pin]);
    t.finished();

    let mut t = Script::new(&[
        (Hidden, &pin),
        (Hidden, &other),
        (Hidden, &pin),
        (Hidden, &pin),
    ]);
    let got = user::ask_pin(&mut t, |p| passwords::check_pin_differs(&pw, p)).unwrap();
    assert_eq!(got.expose(), pin);
    assert!(
        t.screen().contains("The two PINs don't match."),
        "{}",
        t.screen()
    );
    t.never_showed(&[&password, &pin, &other]);
    t.finished();
}

#[test]
fn the_new_pin_must_differ_from_the_new_password_and_each_gets_its_own_hash() {
    // Twelve digits make a valid password and a valid PIN, so only that rule can refuse it as the PIN.
    let (pw, pin) = (random_pin(12), random_pin(8));
    let mut t = Script::new(&[
        (Hidden, &pw),
        (Hidden, &pw),
        (Hidden, &pw),
        (Hidden, &pin),
        (Hidden, &pin),
    ]);
    let (password_hash, pin_hash) = user::ask_password_and_pin(&mut t).unwrap();
    t.finished();
    assert!(
        t.screen()
            .contains("The PIN must be different from the password."),
        "{}",
        t.screen()
    );
    t.never_showed(&[&pw, &pin]);
    assert!(password_hash.starts_with(ARGON2ID) && pin_hash.starts_with(ARGON2ID));
    assert!(passwords::verify(&Secret::new(pw.clone()), &password_hash));
    assert!(passwords::verify(&Secret::new(pin.clone()), &pin_hash));
    assert!(!passwords::verify(&Secret::new(pin), &password_hash));
    assert!(!passwords::verify(&Secret::new(pw), &pin_hash));
}

/// Creates the one user through `user::create`, as a person would.
async fn create(c: &mut store::Client, username: &str, pw: &str, pin: &str) -> Script {
    let mut t = Script::new(&[
        (Visible, username),
        (Hidden, pw),
        (Hidden, pw),
        (Hidden, pin),
        (Hidden, pin),
    ]);
    assert_eq!(user::create(c, &mut t).await.unwrap(), username);
    t.finished();
    t
}

async fn only_user(c: &mut store::Client) -> tables::User {
    let mut all = tables::users(c).await.unwrap();
    assert_eq!(all.len(), 1, "one user");
    all.remove(0)
}

/// Every row the user commands write to, as one JSON text: the audit log, the system events and the user itself.
async fn written(c: &mut store::Client) -> String {
    let row = c
        .simple_query(
            "SELECT (SELECT * FROM ops.AuditLog FOR JSON PATH), (SELECT * FROM ops.SystemEvent FOR JSON PATH),
                    (SELECT Username, FailedLoginCount, FailedPinCount, PinLockedUntilUtc, LastLoginUtc
                     FROM ops.AppUser FOR JSON PATH);",
        )
        .await
        .unwrap()
        .into_row()
        .await
        .unwrap()
        .unwrap();
    (0..3)
        .map(|i| row.get::<&str, _>(i).unwrap_or("").to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

async fn audit_actions(c: &mut store::Client) -> Vec<(String, String)> {
    c.simple_query("SELECT Action, DetailsJson FROM ops.AuditLog ORDER BY Seq;")
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap()
        .iter()
        .map(|r| {
            (
                r.get::<&str, _>(0).unwrap().to_string(),
                r.get::<&str, _>(1).unwrap_or("").to_string(),
            )
        })
        .collect()
}

const ARGON2ID: &str = "$argon2id$v=19$m=19456,t=2,p=1$";

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn create_makes_the_one_user_and_only_hashes_reach_the_database() {
    let db = TestDb::create("create").await;
    let mut c = db.admin().await;
    let (pw, pin) = (random_password(), random_pin(8));
    let t = create(&mut c, "trader", &pw, &pin).await;
    assert!(
        t.screen().ends_with(
            "Created the user trader. Only Argon2id hashes of the password and the PIN are kept."
        ),
        "{}",
        t.screen()
    );
    t.never_showed(&[&pw, &pin]);

    let u = only_user(&mut c).await;
    assert_eq!(u.username, "trader");
    assert!(u.password_hash.starts_with(ARGON2ID), "{}", u.password_hash);
    assert!(u.pin_hash.starts_with(ARGON2ID), "{}", u.pin_hash);
    assert!(passwords::verify(
        &Secret::new(pw.clone()),
        &u.password_hash
    ));
    assert!(passwords::verify(&Secret::new(pin.clone()), &u.pin_hash));
    assert!(
        !passwords::verify(&Secret::new(random_password()), &u.password_hash),
        "a wrong password fails"
    );
    assert!(
        !passwords::verify(&Secret::new(random_pin(8)), &u.pin_hash),
        "a wrong PIN fails"
    );
    assert!(!passwords::verify(
        &Secret::new(pin.clone()),
        &u.password_hash
    ));
    assert!(!passwords::verify(&Secret::new(pw.clone()), &u.pin_hash));
    assert_eq!(
        (u.failed_logins, u.failed_pins, u.pin_locked),
        (0, 0, false)
    );

    assert_eq!(
        audit_actions(&mut c).await,
        [(
            "USER_CREATED".to_string(),
            r#"{"username":"trader","via":"tradingctl"}"#.to_string()
        )]
    );
    let w = written(&mut c).await;
    for (i, s) in [&pw, &pin, &u.password_hash, &u.pin_hash]
        .iter()
        .enumerate()
    {
        assert!(
            !w.contains(s.as_str()),
            "value {i} was written outside the hashes"
        );
    }
    assert_eq!(tables::verify_audit_chain(&mut c).await.unwrap(), (None, 1));
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn a_second_create_is_refused_before_anything_is_asked() {
    let db = TestDb::create("again").await;
    let mut c = db.admin().await;
    create(&mut c, "trader", &random_password(), &random_pin(8)).await;
    let mut t = Script::new(&[]);
    let e = user::create(&mut c, &mut t).await.unwrap_err().to_string();
    assert_eq!(
        e,
        "a user exists already (trader): use tradingctl user reset to set a new password and PIN"
    );
    assert!(t.screen.is_empty(), "{}", t.screen());
    assert_eq!(audit_actions(&mut c).await.len(), 1);
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn reset_sets_a_new_password_and_pin_and_clears_the_failures_and_the_lockout() {
    let db = TestDb::create("reset").await;
    let mut c = db.admin().await;
    let (pw, pin) = (random_password(), random_pin(8));
    create(&mut c, "trader", &pw, &pin).await;
    c.simple_query(
        "UPDATE ops.AppUser SET FailedLoginCount = 4, FailedPinCount = 5,
             PinLockedUntilUtc = DATEADD(MINUTE, 15, SYSUTCDATETIME());",
    )
    .await
    .unwrap()
    .into_results()
    .await
    .unwrap();
    assert!(only_user(&mut c).await.pin_locked);

    let (pw2, pin2) = (random_password(), random_pin(9));
    let mut t = Script::new(&[
        (Hidden, &pw2),
        (Hidden, &pw2),
        (Hidden, &pin2),
        (Hidden, &pin2),
    ]);
    assert_eq!(user::reset(&mut c, &mut t).await.unwrap(), "trader");
    t.finished();
    let s = t.screen();
    assert!(s.starts_with("A new password and PIN for trader.\n"), "{s}");
    assert!(
        s.ends_with(
            "Set a new password and PIN for trader, and cleared its failed sign-ins and PIN lockout."
        ),
        "{s}"
    );
    t.never_showed(&[&pw, &pin, &pw2, &pin2]);

    let u = only_user(&mut c).await;
    assert!(passwords::verify(&Secret::new(pw2), &u.password_hash));
    assert!(passwords::verify(&Secret::new(pin2), &u.pin_hash));
    assert!(
        !passwords::verify(&Secret::new(pw), &u.password_hash),
        "the old password fails"
    );
    assert!(
        !passwords::verify(&Secret::new(pin), &u.pin_hash),
        "the old PIN fails"
    );
    assert_eq!(
        (u.failed_logins, u.failed_pins, u.pin_locked),
        (0, 0, false)
    );
    let actions: Vec<String> = audit_actions(&mut c)
        .await
        .into_iter()
        .map(|a| a.0)
        .collect();
    assert_eq!(actions, ["USER_CREATED", "USER_RESET"]);
    assert_eq!(tables::verify_audit_chain(&mut c).await.unwrap(), (None, 2));
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn set_pin_changes_only_the_pin_and_never_takes_the_password() {
    let db = TestDb::create("setpin").await;
    let mut c = db.admin().await;
    // A password of twelve digits, which the PIN rules alone would accept as a PIN.
    let (pw, pin) = (random_pin(12), random_pin(8));
    create(&mut c, "trader", &pw, &pin).await;
    c.simple_query(
        "UPDATE ops.AppUser SET FailedLoginCount = 3, FailedPinCount = 5,
             PinLockedUntilUtc = DATEADD(MINUTE, 15, SYSUTCDATETIME());",
    )
    .await
    .unwrap()
    .into_results()
    .await
    .unwrap();
    let before = only_user(&mut c).await;

    let pin2 = random_pin(10);
    let mut t = Script::new(&[(Hidden, &pw), (Hidden, &pin2), (Hidden, &pin2)]);
    assert_eq!(user::set_pin(&mut c, &mut t).await.unwrap(), "trader");
    t.finished();
    let s = t.screen();
    assert!(s.starts_with("A new PIN for trader.\n"), "{s}");
    assert!(
        s.contains("The PIN must be different from the password."),
        "{s}"
    );
    assert!(
        s.ends_with("Set a new PIN for trader, and cleared its PIN lockout."),
        "{s}"
    );
    t.never_showed(&[&pw, &pin, &pin2]);

    let u = only_user(&mut c).await;
    assert_eq!(
        u.password_hash, before.password_hash,
        "the password is unchanged"
    );
    assert!(passwords::verify(&Secret::new(pin2), &u.pin_hash));
    assert!(
        !passwords::verify(&Secret::new(pin), &u.pin_hash),
        "the old PIN fails"
    );
    assert_eq!((u.failed_pins, u.pin_locked), (0, false));
    assert_eq!(
        u.failed_logins, 3,
        "sign-in failures are a reset's to clear"
    );
    let actions: Vec<String> = audit_actions(&mut c)
        .await
        .into_iter()
        .map(|a| a.0)
        .collect();
    assert_eq!(actions, ["USER_CREATED", "PIN_SET"]);
}

#[tokio::test]
#[ignore = "needs SQL Server: set TRADING_TEST_SQL_LOGIN"]
async fn reset_and_set_pin_need_a_user_first() {
    let db = TestDb::create("nouser").await;
    let mut c = db.admin().await;
    for e in [
        user::reset(&mut c, &mut Script::new(&[]))
            .await
            .unwrap_err(),
        user::set_pin(&mut c, &mut Script::new(&[]))
            .await
            .unwrap_err(),
    ] {
        assert_eq!(
            e.to_string(),
            "there is no user yet: run tradingctl user create"
        );
    }
    assert!(audit_actions(&mut c).await.is_empty());
}
