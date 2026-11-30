//! Telegram (Stage 5, B43 part 2; NOT-1; Doc 10, 10.9) against a stand-in for the Bot API on 127.0.0.1, so the
//! service's own client, loops and routes run as on the PC: connecting your chat with the PIN and a code, `/status`
//! and `/halt` from that chat alone, alerts at most one a second, a refused token, and another program polling. The
//! token's absence from the logs is `telegram_logs.rs`.
mod common;

use api::Api;
use api::backend::{BackendError, MemoryBackend, TelegramStatus};
use api::telegram::{self, CHAT_KEY, CONFLICT_KEY, REFUSED_KEY};
use axum::http::StatusCode;
use common::service::*;
use common::telegram::BOT_USERNAME;
use common::*;
use ops::audit::Actor;
use ops::halts::{Action, Scope};
use ops::health::Env;
use serde_json::Value;
use std::time::Duration;

fn to(s: &Service, chat: i64) -> Vec<String> {
    s.tg.sent()
        .into_iter()
        .filter(|(c, _)| *c == chat)
        .map(|(_, t)| t)
        .collect()
}

fn active_keys(st: &Api<MemoryBackend>) -> Vec<String> {
    st.alerts.active().into_iter().map(|a| a.key).collect()
}

#[tokio::test]
async fn your_chat_connects_with_the_pin_and_the_code_sent_from_it_and_no_other() {
    let s = service(true, false).await;
    let cookie = signed_in(&s.app).await;
    let card = ready(&s, &cookie).await;
    assert_eq!(card["tokenStored"], true);
    assert_eq!(card["bot"], format!("@{BOT_USERNAME}"));
    assert!(card["chat"].is_null());
    assert!(card["pairing"].is_null());

    let uri = "/api/v1/telegram/connect";
    assert!(
        send(&s.app, browser("POST", uri, Some(&cookie), &pin(None)))
            .await
            .is(StatusCode::FORBIDDEN, "PIN_REQUIRED")
    );
    assert!(
        send(
            &s.app,
            browser("POST", uri, Some(&cookie), &pin(Some("111111")))
        )
        .await
        .is(StatusCode::FORBIDDEN, "PIN_INVALID")
    );
    assert!(
        send(&s.app, browser("POST", uri, None, &pin(Some(PIN))))
            .await
            .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED")
    );
    let a = send(&s.app, browser("POST", uri, Some(&cookie), &pin(Some(PIN)))).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let code = a.json["pairing"]["code"].as_str().unwrap().to_string();
    assert_eq!(code.len(), telegram::CODE_LEN);
    assert_eq!(
        a.json["pairing"]["link"],
        format!("https://t.me/{BOT_USERNAME}?start={code}")
    );
    let expires: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(a.json["pairing"]["expiresUtc"].clone()).unwrap();
    let left = expires - chrono::Utc::now();
    assert!(
        left > chrono::Duration::minutes(9) && left <= chrono::Duration::minutes(10),
        "{left}"
    );

    // A group can't be the chat, nor can a private chat with the wrong code.
    s.tg.says_in_group(GROUP, &format!("/start {code}"));
    s.tg.says(SOMEONE, "someone", "/start ABCD2345");
    s.tg.says(SOMEONE, "someone", "/halt");
    s.tg.wait_confirmed(5).await;
    assert!(s.b.0.lock().unwrap().telegram_chat.is_none());
    assert!(s.st.halts.current().is_empty());
    assert!(s.tg.sent().is_empty(), "{:?}", s.tg.sent());

    // The code from your chat connects it, says so there, and is a security alert.
    s.tg.says(ME, "trader", &format!("/start {}", code.to_lowercase()));
    let hello = s.tg.wait_sent(ME, "Connected.", 5).await;
    assert!(
        hello.contains("/status") && hello.contains("/halt"),
        "{hello}"
    );
    let saved = s.b.0.lock().unwrap().telegram_chat.clone().unwrap();
    assert_eq!((saved.chat_id, saved.name.as_str()), (ME, "@trader"));
    assert!(
        s.b.audit()
            .contains(&("TELEGRAM_CONNECTED".into(), Some(USER.into())))
    );
    eventually(5, "the security alert", || {
        active_keys(&s.st).contains(&CHAT_KEY.to_string())
    })
    .await;
    // Security alerts go to Telegram at once, and the chat is now where they go.
    s.tg.wait_sent(ME, "Telegram alerts now go to @trader", 5)
        .await;
    let card = send(
        &s.app,
        browser("GET", "/api/v1/telegram", Some(&cookie), ""),
    )
    .await;
    assert_eq!(card.json["chat"]["name"], "@trader");
    assert!(card.json["pairing"].is_null());

    // The code worked once: another chat sending it again is ignored.
    s.tg.says(SOMEONE, "someone", &format!("/start {code}"));
    s.tg.wait_confirmed(5).await;
    assert_eq!(
        s.b.0
            .lock()
            .unwrap()
            .telegram_chat
            .as_ref()
            .unwrap()
            .chat_id,
        ME
    );
    assert!(to(&s, SOMEONE).is_empty());

    // Disconnecting takes the PIN; then the chat's commands go unanswered, and alerts stay on the dashboard.
    let d = "/api/v1/telegram";
    assert!(
        send(&s.app, browser("DELETE", d, Some(&cookie), &pin(None)))
            .await
            .is(StatusCode::FORBIDDEN, "PIN_REQUIRED")
    );
    let a = send(&s.app, browser("DELETE", d, Some(&cookie), &pin(Some(PIN)))).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert!(a.json["chat"].is_null());
    assert!(s.b.0.lock().unwrap().telegram_chat.is_none());
    assert!(
        s.b.audit()
            .contains(&("TELEGRAM_DISCONNECTED".into(), Some(USER.into())))
    );
    let gone =
        s.st.alerts
            .recent()
            .into_iter()
            .find(|a| a.message.starts_with("Telegram was disconnected"))
            .expect("the disconnect's alert");
    eventually(5, "the disconnect's alert skipped", || {
        s.b.0.lock().unwrap().telegram_status.get(&gone.id) == Some(&TelegramStatus::Skipped)
    })
    .await;
    let before = s.tg.sent().len();
    s.tg.says(ME, "trader", "/status");
    s.tg.wait_confirmed(5).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(s.tg.sent().len(), before, "{:?}", s.tg.sent());
    assert!(
        send(&s.app, browser("DELETE", d, Some(&cookie), &pin(Some(PIN))))
            .await
            .is(StatusCode::NOT_FOUND, "NOT_FOUND")
    );
}

#[tokio::test]
async fn connecting_needs_the_token_first() {
    let s = service(false, false).await;
    let cookie = signed_in(&s.app).await;
    let a = send(
        &s.app,
        browser(
            "POST",
            "/api/v1/telegram/connect",
            Some(&cookie),
            &pin(Some(PIN)),
        ),
    )
    .await;
    assert!(a.is(StatusCode::CONFLICT, "VALIDATION"), "{}", a.text);
    assert!(
        a.text
            .contains("Store the Telegram bot token in Secrets first."),
        "{}",
        a.text
    );
    let card = send(
        &s.app,
        browser("GET", "/api/v1/telegram", Some(&cookie), ""),
    )
    .await;
    assert_eq!(card.json["tokenStored"], false);
    assert!(card.json["bot"].is_null());
    // Nothing calls Telegram without a token.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(s.tg.polls().is_empty());
}

#[tokio::test]
async fn halt_and_status_answer_your_chat_alone_and_each_command_is_handled_once() {
    let s = service(true, true).await;
    let cookie = signed_in(&s.app).await;
    ready(&s, &cookie).await;

    // Someone else, and a group, are ignored: nothing halts, nobody gets an answer.
    s.tg.says(SOMEONE, "someone", "/halt");
    s.tg.says_in_group(GROUP, "/halt");
    s.tg.says(SOMEONE, "someone", "/status");
    s.tg.wait_confirmed(5).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(s.st.halts.current().is_empty());
    assert!(s.tg.sent().is_empty(), "{:?}", s.tg.sent());

    s.tg.says(ME, "trader", "/status");
    let status = s.tg.wait_sent(ME, "Checks down:", 5).await;
    for line in ["Virtual: entries", "Paper: entries", "Live: entries"] {
        assert!(status.contains(line), "{status}");
    }
    assert!(!status.contains('$'), "{status}");

    s.tg.says(ME, "trader", "/halt paper");
    let halted = s.tg.wait_sent(ME, "Halted Paper", 5).await;
    assert!(
        halted.contains("Resume from the dashboard with your PIN"),
        "{halted}"
    );
    let h = s.st.halts.current();
    let paper = h.get(Scope::Env(Env::Paper)).expect("Paper halted");
    assert_eq!(paper.actor, Actor::Telegram);
    assert!(h.get(Scope::Env(Env::Virtual)).is_none());
    // Saved, with its audit row, by Telegram, naming the chat.
    let (row, audit) = {
        let m = s.b.0.lock().unwrap();
        (
            m.halts.last().cloned().unwrap(),
            m.chain.last().cloned().unwrap(),
        )
    };
    assert_eq!(
        (row.scope, row.action, row.actor),
        (Scope::Env(Env::Paper), Action::Halt, Actor::Telegram)
    );
    assert_eq!(row.reason, "/halt from Telegram");
    assert_eq!(audit.event.action, "HALT");
    assert_eq!(audit.event.actor, Actor::Telegram);
    assert_eq!(audit.event.env, Some(Env::Paper));
    let details: Value =
        serde_json::from_str(audit.event.details_json.as_deref().unwrap()).unwrap();
    assert_eq!(details["chat"], "@trader");
    assert_eq!(details["via"], "telegram");

    s.tg.says(ME, "trader", "/halt");
    s.tg.wait_sent(ME, "Halted every environment", 5).await;
    s.tg.says(ME, "trader", "/HALT@QuantaraTestBot");
    s.tg.wait_sent(ME, "Every environment was halted already", 5)
        .await;
    s.tg.says(ME, "trader", "/halt everything");
    s.tg.wait_sent(ME, "/halt stops new entries everywhere", 5)
        .await;
    s.tg.says(ME, "trader", "/resume");
    s.tg.wait_sent(ME, "I only know /status and /halt.", 5)
        .await;
    s.tg.says(ME, "trader", "/status");
    s.tg.wait_sent(
        ME,
        "Paper: halted, with every environment, with /halt on Telegram",
        5,
    )
    .await;

    // The dashboard sees it, as a halt by Telegram.
    let a = send(&s.app, browser("GET", "/api/v1/halts", Some(&cookie), "")).await;
    let scopes: Vec<(&str, &str)> = a.json["halts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| (h["scope"].as_str().unwrap(), h["actor"].as_str().unwrap()))
        .collect();
    assert_eq!(scopes, [("all", "telegram"), ("paper", "telegram")]);

    // Each message was answered once, and the offsets only went forward.
    s.tg.wait_confirmed(5).await;
    let mine = to(&s, ME);
    assert_eq!(
        mine.iter()
            .filter(|t| t.starts_with("Halted Paper"))
            .count(),
        1,
        "{mine:?}"
    );
    assert_eq!(mine.len(), 7, "{mine:?}");
    let polls = s.tg.polls();
    assert!(polls.windows(2).all(|w| w[0] <= w[1]), "{polls:?}");
    assert_eq!(
        s.b.0.lock().unwrap().halts.len(),
        2,
        "the halt that was in force already wrote nothing"
    );
}

#[tokio::test]
async fn a_halt_from_telegram_applies_with_the_database_away_and_is_saved_once_it_answers() {
    let s = service(true, true).await;
    let cookie = signed_in(&s.app).await;
    ready(&s, &cookie).await;
    s.b.0.lock().unwrap().down = Some(BackendError::Unavailable("gone".into()));
    s.tg.says(ME, "trader", "/halt virtual");
    let r = s.tg.wait_sent(ME, "Halted Virtual", 5).await;
    assert!(r.contains("The database isn't answering"), "{r}");
    assert!(s.st.halts.current().halted(Env::Virtual));
    assert!(!s.st.halts.saved());
    assert!(s.b.0.lock().unwrap().halts.is_empty());

    s.b.0.lock().unwrap().down = None;
    api::halts::flush(&s.st).await;
    assert!(s.st.halts.saved());
    let rows = s.b.0.lock().unwrap().halts.clone();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].scope, rows[0].actor),
        (Scope::Env(Env::Virtual), Actor::Telegram)
    );
}

#[tokio::test]
async fn alerts_go_out_at_most_one_a_second_merged_masked_and_their_status_saved() {
    let s = service(true, true).await;
    let cookie = signed_in(&s.app).await;
    ready(&s, &cookie).await;

    let first =
        s.st.alerts
            .event("security.secret", None, "first: DU1234567 logged in");
    s.tg.wait_sent(ME, "first", 5).await;
    let more: Vec<_> = ["second", "third", "fourth"]
        .iter()
        .map(|m| s.st.alerts.event("security.pin_locked", None, m))
        .collect();
    let merged = s.tg.wait_sent(ME, "second", 5).await;
    assert_eq!(
        merged,
        "🟠 Warning · All environments\nsecond\n\n🟠 Warning · All environments\nthird\n\n🟠 Warning · All environments\nfourth"
    );
    let sent = s.tg.sent();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(
        sent[0].1,
        "🟠 Warning · All environments\nfirst: DU****567 logged in"
    );
    let at = s.tg.sent_at();
    assert!(
        at[1] - at[0] >= Duration::from_secs(1),
        "{:?}",
        at[1] - at[0]
    );

    eventually(5, "every status saved", || {
        let m = s.b.0.lock().unwrap();
        std::iter::once(&first)
            .chain(&more)
            .all(|a| m.telegram_status.get(&a.id) == Some(&TelegramStatus::Sent))
    })
    .await;

    // A chat that blocked the bot: the alert is marked failed, and isn't tried again.
    s.tg.chat_gone(true);
    let refused = s.st.alerts.event("security.secret", None, "refused");
    eventually(5, "the refused alert marked", || {
        s.b.0.lock().unwrap().telegram_status.get(&refused.id) == Some(&TelegramStatus::Failed)
    })
    .await;
    s.tg.chat_gone(false);
    let after = s.st.alerts.event("security.secret", None, "after");
    s.tg.wait_sent(ME, "after", 5).await;
    assert!(!s.tg.sent().iter().any(|(_, t)| t.contains("refused")));
    eventually(5, "the next one sent", || {
        s.b.0.lock().unwrap().telegram_status.get(&after.id) == Some(&TelegramStatus::Sent)
    })
    .await;
}

#[tokio::test]
async fn without_a_chat_alerts_stay_on_the_dashboard_and_count_as_skipped() {
    let s = service(true, false).await;
    let cookie = signed_in(&s.app).await;
    ready(&s, &cookie).await;
    let a = s.st.alerts.event("security.secret", None, "nobody to tell");
    eventually(5, "skipped", || {
        s.b.0.lock().unwrap().telegram_status.get(&a.id) == Some(&TelegramStatus::Skipped)
    })
    .await;
    assert!(s.tg.sent().is_empty());
    let t = send(
        &s.app,
        browser("POST", "/api/v1/telegram/test", Some(&cookie), ""),
    )
    .await;
    assert!(t.is(StatusCode::CONFLICT, "VALIDATION"), "{}", t.text);
}

#[tokio::test]
async fn the_test_message_reaches_your_chat() {
    let s = service(true, true).await;
    let cookie = signed_in(&s.app).await;
    ready(&s, &cookie).await;
    assert!(
        send(&s.app, browser("POST", "/api/v1/telegram/test", None, ""))
            .await
            .is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED")
    );
    let t = send(
        &s.app,
        browser("POST", "/api/v1/telegram/test", Some(&cookie), ""),
    )
    .await;
    assert_eq!(t.status, StatusCode::OK, "{}", t.text);
    assert_eq!(
        to(&s, ME),
        ["A test from the trading service: alerts reach this chat."]
    );
    s.tg.chat_gone(true);
    let t = send(
        &s.app,
        browser("POST", "/api/v1/telegram/test", Some(&cookie), ""),
    )
    .await;
    assert!(
        t.is(StatusCode::BAD_GATEWAY, "TELEGRAM_FAILED"),
        "{}",
        t.text
    );
    assert!(t.text.contains("chat not found"), "{}", t.text);
}

#[tokio::test]
async fn a_refused_token_is_an_alert_on_the_dashboard_until_a_good_one_answers() {
    let s = service(true, true).await;
    s.tg.refuse_token(true);
    let cookie = signed_in(&s.app).await;
    eventually(5, "the refused-token alert", || {
        active_keys(&s.st).contains(&REFUSED_KEY.to_string())
    })
    .await;
    let card = send(
        &s.app,
        browser("GET", "/api/v1/telegram", Some(&cookie), ""),
    )
    .await;
    assert_eq!(card.json["tokenStored"], true);
    assert!(
        card.json["problem"]
            .as_str()
            .unwrap()
            .contains("Telegram refused the bot token"),
        "{}",
        card.text
    );
    // Telegram can't carry its own alert.
    assert!(s.tg.sent().is_empty());

    // A token that works (here: Telegram taking it again), and storing it wakes the loop at once.
    s.tg.refuse_token(false);
    s.st.telegram.token_changed();
    eventually(5, "the alert cleared", || {
        !active_keys(&s.st).contains(&REFUSED_KEY.to_string())
    })
    .await;
    let card = ready(&s, &cookie).await;
    assert!(card["problem"].is_null(), "{card}");
}

#[tokio::test]
async fn one_conflict_is_a_restart_but_two_close_together_are_a_security_alert_raised_once() {
    let s = service(true, true).await;
    let cookie = signed_in(&s.app).await;
    ready(&s, &cookie).await;

    // One 409, as Telegram ends this service's own last poll after a restart: nothing raised.
    s.tg.conflict(true);
    eventually(5, "one 409", || s.tg.conflicts() >= 1).await;
    s.tg.conflict(false);
    s.tg.says(ME, "trader", "/status");
    s.tg.wait_sent(ME, "Checks down:", 10).await;
    assert!(!active_keys(&s.st).contains(&CONFLICT_KEY.to_string()));

    // Another program polling: 409 after 409.
    s.tg.conflict(true);
    eventually(10, "the conflict alert", || {
        active_keys(&s.st).contains(&CONFLICT_KEY.to_string())
    })
    .await;
    let n = s.tg.conflicts();
    eventually(15, "more 409s", || s.tg.conflicts() >= n + 2).await;
    let raised =
        s.st.alerts
            .recent()
            .into_iter()
            .filter(|a| a.key == CONFLICT_KEY)
            .count();
    assert_eq!(raised, 1);
    let card = send(
        &s.app,
        browser("GET", "/api/v1/telegram", Some(&cookie), ""),
    )
    .await;
    assert!(
        card.json["problem"].as_str().unwrap().contains("409"),
        "{}",
        card.text
    );
    s.tg.wait_sent(ME, "Another program is reading your bot's messages", 5)
        .await;
    s.tg.conflict(false);
}
