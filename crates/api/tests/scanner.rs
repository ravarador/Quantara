//! B52's scanner list, earnings dates and corporate actions through the API, on the in-memory backend: the morning's
//! suggestions approved for their day or standing, or rejected (UNI-4); the universe cap that every way of monitoring
//! a stock counts against (UNI-5); the scanner's filters; your earnings dates, which replace the feed's; and splits
//! and dividends entered by hand. Every change has its audit row, and an environment's route never decides another
//! environment's suggestion (ENV-2).

mod common;
use api::Api;
use api::backend::{
    MemoryBackend, StoredBot, StoredEarnings, StoredEntry, StoredStock, StoredSuggestion,
};
use api::types::{EarningsTiming, Env, Stock, Suggestion};
use axum::Router;
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use common::*;
use serde_json::{Value, json};
use uuid::Uuid;

const AAPL: u128 = 0xA000_0000_0000_4000_8000_0000_0000_0001;
const MSFT: u128 = 0xA000_0000_0000_4000_8000_0000_0000_0002;
const NVDA: u128 = 0xA000_0000_0000_4000_8000_0000_0000_0003;
const OLD: u128 = 0xA000_0000_0000_4000_8000_0000_0000_0004;
const V_BOT: u128 = 0xB000_0000_0000_4000_8000_0000_0000_0001;
const V_BOT2: u128 = 0xB000_0000_0000_4000_8000_0000_0000_0002;
const P_BOT: u128 = 0xB000_0000_0000_4000_8000_0000_0000_0003;
const S_AAPL: u128 = 0x5000_0000_0000_4000_8000_0000_0000_0001;
const S_MSFT: u128 = 0x5000_0000_0000_4000_8000_0000_0000_0002;
const S_NVDA2: u128 = 0x5000_0000_0000_4000_8000_0000_0000_0003;
const S_PAPER: u128 = 0x5000_0000_0000_4000_8000_0000_0000_0004;
const S_OLD_DAY: u128 = 0x5000_0000_0000_4000_8000_0000_0000_0005;

fn id(n: u128) -> String {
    Uuid::from_u128(n).to_string()
}

fn day(s: &str) -> NaiveDate {
    s.parse().unwrap()
}

/// Monday 30 November 2026, 8:45 AM in New York: the morning's list is in.
fn clock() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 30, 13, 45, 0).unwrap()
}

fn stock(n: u128, symbol: &str) -> Stock {
    Stock {
        instrument_id: Uuid::from_u128(n),
        symbol: symbol.into(),
        exchange: "NASDAQ".into(),
        currency: "USD".into(),
        name: Some(format!("{symbol} Inc")),
    }
}

fn suggestion(
    n: u128,
    env: Env,
    bot: (u128, &str),
    s: Stock,
    rank: i32,
    date: &str,
) -> StoredSuggestion {
    StoredSuggestion {
        suggestion: Suggestion {
            suggestion_id: Uuid::from_u128(n),
            env,
            bot_id: Uuid::from_u128(bot.0),
            bot_name: bot.1.into(),
            trading_date: day(date),
            stock: s,
            scan_code: "HOT_BY_VOLUME".into(),
            rank,
            metrics: Some(json!({ "close": "231.4", "atrPct": "2.1", "earnDays": -1 })),
            reason: "Hot by volume #1; ATR 2.1%".into(),
            status: "PENDING".into(),
            decided_utc: None,
            created_utc: clock(),
            ai: None,
        },
    }
}

struct World {
    st: Api<MemoryBackend>,
    b: MemoryBackend,
    cookie: String,
}

impl World {
    async fn new() -> World {
        let (st, b) = setup();
        {
            let mut m = b.0.lock().unwrap();
            m.now = Some(clock());
            m.stocks = [(AAPL, "AAPL"), (MSFT, "MSFT"), (NVDA, "NVDA")]
                .into_iter()
                .map(|(n, s)| StoredStock {
                    stock: stock(n, s),
                    sec_type: "STK".into(),
                    active: true,
                })
                .collect();
            m.stocks.push(StoredStock {
                stock: stock(OLD, "OLD"),
                sec_type: "STK".into(),
                active: false,
            });
            m.bots = [
                (V_BOT, Env::Virtual, "Momentum"),
                (V_BOT2, Env::Virtual, "Comparison"),
                (P_BOT, Env::Paper, "Paper momentum"),
            ]
            .into_iter()
            .map(|(n, env, name)| StoredBot {
                bot_id: Uuid::from_u128(n),
                env,
                name: name.into(),
                status: "RUNNING".into(),
            })
            .collect();
            let today = "2026-11-30";
            m.suggestions = vec![
                suggestion(
                    S_MSFT,
                    Env::Virtual,
                    (V_BOT, "Momentum"),
                    stock(MSFT, "MSFT"),
                    2,
                    today,
                ),
                suggestion(
                    S_AAPL,
                    Env::Virtual,
                    (V_BOT, "Momentum"),
                    stock(AAPL, "AAPL"),
                    1,
                    today,
                ),
                suggestion(
                    S_NVDA2,
                    Env::Virtual,
                    (V_BOT2, "Comparison"),
                    stock(NVDA, "NVDA"),
                    1,
                    today,
                ),
                suggestion(
                    S_PAPER,
                    Env::Paper,
                    (P_BOT, "Paper momentum"),
                    stock(AAPL, "AAPL"),
                    1,
                    today,
                ),
                suggestion(
                    S_OLD_DAY,
                    Env::Virtual,
                    (V_BOT, "Momentum"),
                    stock(NVDA, "NVDA"),
                    1,
                    "2026-11-27",
                ),
            ];
        }
        let a = app(&st);
        let cookie = signed_in(&a).await;
        World { st, b, cookie }
    }

    fn app(&self) -> Router {
        let mut fresh = Api::new(self.b.clone(), config());
        fresh.sessions = self.st.sessions.clone();
        app(&fresh)
    }

    async fn call(&self, method: &str, uri: &str, body: &str) -> Answer {
        send(&self.app(), browser(method, uri, Some(&self.cookie), body)).await
    }

    async fn ok(&self, uri: &str) -> Answer {
        let a = self.call("GET", uri, "").await;
        assert_eq!(a.status, StatusCode::OK, "{uri}: {}", a.text);
        a
    }

    fn actions(&self) -> Vec<String> {
        self.b
            .actions()
            .into_iter()
            .filter(|a| a != "SIGN_IN")
            .collect()
    }

    fn status_of(&self, n: u128) -> String {
        let m = self.b.0.lock().unwrap();
        m.suggestions
            .iter()
            .find(|s| s.suggestion.suggestion_id == Uuid::from_u128(n))
            .unwrap()
            .suggestion
            .status
            .clone()
    }

    async fn approve(&self, env: &str, n: u128, scope: &str, monitor: bool, trade: bool) -> Answer {
        let body = json!({ "scope": scope, "canMonitor": monitor, "canTrade": trade }).to_string();
        self.call(
            "POST",
            &format!("/api/v1/env/{env}/scanner/suggestions/{}/approve", id(n)),
            &body,
        )
        .await
    }
}

fn fields(a: &Answer) -> Vec<String> {
    a.json["fields"]
        .as_array()
        .map(|f| f.iter().map(|x| x.as_str().unwrap().to_string()).collect())
        .unwrap_or_default()
}

fn refused(a: &Answer, field: &[&str]) {
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    assert_eq!(fields(a), field, "{}", a.text);
}

fn symbols_of(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| {
            format!(
                "{}:{}",
                s["botName"].as_str().unwrap(),
                s["stock"]["symbol"].as_str().unwrap()
            )
        })
        .collect()
}

#[tokio::test]
async fn the_morning_list_is_each_bots_best_first_and_only_this_environments() {
    let w = World::new().await;
    let a = w.ok("/api/v1/env/virtual/scanner/suggestions").await;
    assert_eq!(
        (&a.json["env"], &a.json["date"], &a.json["today"]),
        (
            &json!("virtual"),
            &json!("2026-11-30"),
            &json!("2026-11-30")
        )
    );
    assert_eq!(
        symbols_of(&a.json["suggestions"]),
        ["Comparison:NVDA", "Momentum:AAPL", "Momentum:MSFT"]
    );
    let first = &a.json["suggestions"][1];
    assert_eq!(
        (
            &first["status"],
            &first["rank"],
            &first["metrics"]["atrPct"],
            &first["scanCode"]
        ),
        (
            &json!("PENDING"),
            &json!(1),
            &json!("2.1"),
            &json!("HOT_BY_VOLUME")
        )
    );
    assert_eq!(
        (&a.json["universeCount"], &a.json["universeCap"]),
        (&json!(0), &json!(45))
    );
    let paper = w.ok("/api/v1/env/paper/scanner/suggestions").await;
    assert_eq!(
        symbols_of(&paper.json["suggestions"]),
        ["Paper momentum:AAPL"]
    );
    let friday = w
        .ok("/api/v1/env/virtual/scanner/suggestions?date=2026-11-27")
        .await;
    assert_eq!(symbols_of(&friday.json["suggestions"]), ["Momentum:NVDA"]);
    let bad = w
        .call(
            "GET",
            "/api/v1/env/virtual/scanner/suggestions?date=monday",
            "",
        )
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.text);

    // A backend that lost its `Env =` would show another environment's suggestion: the route refuses it.
    w.b.0.lock().unwrap().ignore_env = true;
    let a = w
        .call("GET", "/api/v1/env/paper/scanner/suggestions", "")
        .await;
    assert!(
        a.is(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL"),
        "{}",
        a.text
    );
    assert!(w.actions().is_empty(), "reading writes nothing");
}

#[tokio::test]
async fn a_suggestion_is_approved_once_for_its_day_or_standing_or_rejected() {
    let w = World::new().await;
    // Nothing is in the universe until you approve.
    let u = w.ok("/api/v1/env/virtual/universe").await;
    assert_eq!(u.json["entries"], json!([]));

    let a = w.approve("virtual", S_AAPL, "day", true, true).await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    assert_eq!(
        (
            &a.json["scope"],
            &a.json["tradingDate"],
            &a.json["canTrade"],
            &a.json["stock"]["symbol"]
        ),
        (
            &json!("day"),
            &json!("2026-11-30"),
            &json!(true),
            &json!("AAPL")
        )
    );
    assert_eq!(w.status_of(S_AAPL), "APPROVED_DAY");
    let u = w.ok("/api/v1/env/virtual/universe").await;
    assert_eq!(u.json["entries"].as_array().unwrap().len(), 1);
    let tomorrow = w.ok("/api/v1/env/virtual/universe?date=2026-12-01").await;
    assert_eq!(
        tomorrow.json["entries"],
        json!([]),
        "a day's approval is for its day"
    );

    // Standing, monitored only.
    let a = w.approve("virtual", S_MSFT, "standing", true, false).await;
    assert_eq!(
        (
            a.status,
            &a.json["scope"],
            &a.json["tradingDate"],
            &a.json["canTrade"]
        ),
        (
            StatusCode::CREATED,
            &json!("standing"),
            &Value::Null,
            &json!(false)
        )
    );
    assert_eq!(w.status_of(S_MSFT), "APPROVED_STANDING");
    let tomorrow = w.ok("/api/v1/env/virtual/universe?date=2026-12-01").await;
    assert_eq!(tomorrow.json["entries"].as_array().unwrap().len(), 1);
    // Revoked, its suggestion can be approved again.
    let entry = a.json["entryId"].as_str().unwrap().to_string();
    let r = w
        .call(
            "DELETE",
            &format!("/api/v1/env/virtual/universe/{entry}"),
            "",
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    assert_eq!(w.status_of(S_MSFT), "PENDING");
    let a = w.approve("virtual", S_MSFT, "standing", true, false).await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    assert_eq!(w.status_of(S_MSFT), "APPROVED_STANDING");

    // Once only.
    let again = w.approve("virtual", S_AAPL, "standing", true, true).await;
    assert!(
        again.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        again.text
    );
    assert!(again.text.contains("approved day"), "{}", again.text);
    // Trading needs monitoring; nothing changes.
    refused(
        &w.approve("virtual", S_NVDA2, "day", false, true).await,
        &["canTrade"],
    );
    assert_eq!(w.status_of(S_NVDA2), "PENDING");
    // Friday's list can't be approved on Monday.
    let past = w.approve("virtual", S_OLD_DAY, "day", true, true).await;
    assert!(
        past.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        past.text
    );
    assert!(past.text.contains("passed"), "{}", past.text);
    // Another environment's suggestion, and one that doesn't exist.
    let other = w.approve("virtual", S_PAPER, "day", true, true).await;
    assert!(
        other.is(StatusCode::CONFLICT, "ENV_MISMATCH"),
        "{}",
        other.text
    );
    assert_eq!(w.status_of(S_PAPER), "PENDING");
    let none = w.approve("virtual", 0x77, "day", true, true).await;
    assert!(none.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", none.text);
    let bad = w
        .call(
            "POST",
            "/api/v1/env/virtual/scanner/suggestions/x/approve",
            r#"{"scope":"day","canMonitor":true,"canTrade":true}"#,
        )
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.text);
    let unknown = w
        .call(
            "POST",
            &format!(
                "/api/v1/env/virtual/scanner/suggestions/{}/approve",
                id(S_NVDA2)
            ),
            r#"{"scope":"day","canMonitor":true,"canTrade":true,"pin":"1"}"#,
        )
        .await;
    assert_eq!(
        unknown.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        unknown.text
    );

    // Rejected: never in the universe, and can't be approved after.
    let r = w
        .call(
            "POST",
            &format!(
                "/api/v1/env/virtual/scanner/suggestions/{}/reject",
                id(S_NVDA2)
            ),
            "",
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{}", r.text);
    assert_eq!(w.status_of(S_NVDA2), "REJECTED");
    let late = w.approve("virtual", S_NVDA2, "day", true, true).await;
    assert!(late.text.contains("rejected"), "{}", late.text);
    let twice = w
        .call(
            "POST",
            &format!(
                "/api/v1/env/virtual/scanner/suggestions/{}/reject",
                id(S_NVDA2)
            ),
            "",
        )
        .await;
    assert_eq!(
        twice.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        twice.text
    );
    let cross = w
        .call(
            "POST",
            &format!(
                "/api/v1/env/virtual/scanner/suggestions/{}/reject",
                id(S_PAPER)
            ),
            "",
        )
        .await;
    assert!(
        cross.is(StatusCode::CONFLICT, "ENV_MISMATCH"),
        "{}",
        cross.text
    );

    assert_eq!(
        w.actions(),
        [
            "UNIVERSE_APPROVED",
            "UNIVERSE_APPROVED",
            "UNIVERSE_REVOKED",
            "UNIVERSE_APPROVED",
            "SCANNER_REJECTED"
        ]
    );
    let details =
        w.b.0
            .lock()
            .unwrap()
            .chain
            .iter()
            .find(|r| r.event.action == "UNIVERSE_APPROVED")
            .and_then(|r| r.event.details_json.clone())
            .unwrap();
    let details: Value = serde_json::from_str(&details).unwrap();
    assert_eq!(
        (
            &details["suggestionId"],
            &details["scope"],
            &details["username"]
        ),
        (&json!(id(S_AAPL)), &json!("DAY"), &json!("ravni")),
        "the approval names its suggestion"
    );
}

#[tokio::test]
async fn the_universe_cap_counts_every_way_of_monitoring_a_stock_across_environments() {
    let w = World::new().await;
    // A cap of 2, with Paper's standing MSFT monitored: one place is left today.
    w.b.0.lock().unwrap().universe_cap = Some(2);
    w.b.0.lock().unwrap().universe.push(StoredEntry {
        entry_id: Uuid::from_u128(0xE1),
        bot_id: Uuid::from_u128(P_BOT),
        env: Env::Paper,
        instrument_id: Uuid::from_u128(MSFT),
        day: None,
        can_monitor: true,
        can_trade: false,
        approved_utc: clock(),
        revoked_utc: None,
        suggestion_id: None,
    });
    let a = w.approve("virtual", S_AAPL, "day", true, true).await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    let aapl = a.json["entryId"].as_str().unwrap().to_string();
    let view = w.ok("/api/v1/env/virtual/scanner/suggestions").await;
    assert_eq!(
        (&view.json["universeCount"], &view.json["universeCap"]),
        (&json!(2), &json!(2))
    );

    // Full: NVDA would be a third stock.
    let full = w.approve("virtual", S_NVDA2, "day", true, false).await;
    refused(&full, &["canMonitor"]);
    assert!(full.text.contains("2 stocks"), "{}", full.text);
    assert_eq!(w.status_of(S_NVDA2), "PENDING", "a refusal changes nothing");
    let direct = w
        .call(
            "POST",
            "/api/v1/env/virtual/universe",
            &json!({ "botId": id(V_BOT2), "instrumentId": id(NVDA), "scope": "standing",
                "canMonitor": true, "canTrade": false })
            .to_string(),
        )
        .await;
    refused(&direct, &["canMonitor"]);
    // A stock already in the universe adds no line: MSFT for another bot, in another environment, fits.
    let msft = w.approve("virtual", S_MSFT, "day", true, true).await;
    assert_eq!(msft.status, StatusCode::CREATED, "{}", msft.text);
    // Approved without monitoring takes no line, but turning monitoring on then is refused.
    let quiet = w.approve("virtual", S_NVDA2, "day", false, false).await;
    assert_eq!(quiet.status, StatusCode::CREATED, "{}", quiet.text);
    let entry = quiet.json["entryId"].as_str().unwrap().to_string();
    let on = w
        .call(
            "PUT",
            &format!("/api/v1/env/virtual/universe/{entry}"),
            r#"{"canMonitor":true,"canTrade":false}"#,
        )
        .await;
    refused(&on, &["canMonitor"]);
    // Revoking Paper's MSFT frees no line, since Virtual monitors MSFT today too; revoking AAPL does.
    let gone = w
        .call(
            "DELETE",
            "/api/v1/env/paper/universe/00000000-0000-0000-0000-0000000000e1",
            "",
        )
        .await;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.text);
    let monitor_nvda = || {
        let w = &w;
        let entry = entry.clone();
        async move {
            w.call(
                "PUT",
                &format!("/api/v1/env/virtual/universe/{entry}"),
                r#"{"canMonitor":true,"canTrade":false}"#,
            )
            .await
        }
    };
    refused(&monitor_nvda().await, &["canMonitor"]);
    let gone = w
        .call(
            "DELETE",
            &format!("/api/v1/env/virtual/universe/{aapl}"),
            "",
        )
        .await;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.text);
    let a = monitor_nvda().await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["canMonitor"], json!(true));
}

fn settings_body(cap: i32, min_price: &str) -> String {
    json!({
        "scanCodes": ["hot_by_volume", "TOP_PERC_GAIN"],
        "location": "STK.US.MAJOR",
        "minPriceUsd": min_price,
        "maxPriceUsd": "300",
        "minAvgDollarVolumeUsd": "30000000",
        "minAtrPct": "2",
        "maxAtrPct": "8",
        "skipEarningsWithinDays": 3,
        "maxSuggestions": 30,
        "universeCap": cap,
    })
    .to_string()
}

#[tokio::test]
async fn the_scanners_filters_are_each_environments_and_the_cap_is_shared() {
    let w = World::new().await;
    let a = w.ok("/api/v1/env/live/scanner/settings").await;
    assert_eq!(
        a.json,
        json!({
            "scanCodes": ["HOT_BY_VOLUME", "TOP_PERC_GAIN", "MOST_ACTIVE"],
            "location": "STK.US.MAJOR",
            "minPriceUsd": "5", "maxPriceUsd": "500", "minAvgDollarVolumeUsd": "20000000",
            "minAtrPct": "1.5", "maxAtrPct": "10", "skipEarningsWithinDays": 2, "maxSuggestions": 45,
            "universeCap": 45, "aiPicks": false, "aiMaxPicks": 15,
        }),
        "the defaults"
    );
    let put = |body: String| {
        let w = &w;
        async move {
            w.call("PUT", "/api/v1/env/paper/scanner/settings", &body)
                .await
        }
    };
    let a = put(settings_body(40, "10.00")).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        (
            &a.json["scanCodes"][0],
            &a.json["minPriceUsd"],
            &a.json["universeCap"]
        ),
        (&json!("HOT_BY_VOLUME"), &json!("10"), &json!(40))
    );
    assert_eq!(
        w.actions(),
        ["SCANNER_SETTINGS_CHANGED", "UNIVERSE_CAP_CHANGED"]
    );
    // Live keeps its own filters and sees the shared cap.
    let live = w.ok("/api/v1/env/live/scanner/settings").await;
    assert_eq!(
        (&live.json["minPriceUsd"], &live.json["universeCap"]),
        (&json!("5"), &json!(40))
    );
    let sugg = w.ok("/api/v1/env/live/scanner/suggestions").await;
    assert_eq!(sugg.json["universeCap"], json!(40));
    // The same again writes nothing.
    let a = put(settings_body(40, "10")).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(w.actions().len(), 2, "{:?}", w.actions());

    // Refusals, field by field; nothing is written.
    refused(&put(settings_body(0, "10")).await, &["universeCap"]);
    refused(&put(settings_body(88, "10")).await, &["universeCap"]);
    refused(&put(settings_body(40, "400")).await, &["maxPriceUsd"]);
    let mut odd: Value = serde_json::from_str(&settings_body(40, "10")).unwrap();
    odd["scanCodes"] = json!([]);
    odd["maxSuggestions"] = json!(0);
    let a = put(odd.to_string()).await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );
    assert!(fields(&a).contains(&"scanCodes".to_string()), "{}", a.text);
    assert!(
        fields(&a).contains(&"maxSuggestions".to_string()),
        "{}",
        a.text
    );
    let mut extra: Value = serde_json::from_str(&settings_body(40, "10")).unwrap();
    extra["minPrice"] = json!("1");
    assert_eq!(
        put(extra.to_string()).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(w.actions().len(), 2, "{:?}", w.actions());
}

/// Letting Claude pick the day's stocks (V004): off by default, a switch per environment. Turning it on where a
/// broker account trades takes your PIN, as raising a limit does; Virtual, turning it off and the number of picks
/// don't.
#[tokio::test]
async fn claudes_picks_are_switched_on_per_environment_and_need_the_pin_at_a_broker() {
    let w = World::new().await;
    let body = |ai_picks: bool, max: u32, pin: Option<&str>| {
        let mut b: Value = serde_json::from_str(&settings_body(45, "10")).unwrap();
        b["aiPicks"] = json!(ai_picks);
        b["aiMaxPicks"] = json!(max);
        if let Some(p) = pin {
            b["pin"] = json!(p);
        }
        b.to_string()
    };
    let put = |env: &'static str, body: String| {
        let w = &w;
        async move {
            w.call("PUT", &format!("/api/v1/env/{env}/scanner/settings"), &body)
                .await
        }
    };
    // A body from before V004 leaves it off, with the default number.
    let a = put("virtual", settings_body(45, "10")).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        (&a.json["aiPicks"], &a.json["aiMaxPicks"]),
        (&json!(false), &json!(15))
    );

    // Virtual: on without a PIN.
    let a = put("virtual", body(true, 8, None)).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        (&a.json["aiPicks"], &a.json["aiMaxPicks"]),
        (&json!(true), &json!(8))
    );
    assert!(a.json.get("pin").is_none(), "{}", a.text);
    // The other environments keep their own switch.
    for env in ["paper", "live"] {
        let other = w.ok(&format!("/api/v1/env/{env}/scanner/settings")).await;
        assert_eq!(other.json["aiPicks"], json!(false), "{env}");
    }

    // Paper and Live: on needs the PIN, and a refusal changes nothing.
    for env in ["paper", "live"] {
        let changes = || {
            w.actions()
                .iter()
                .filter(|a| *a == "SCANNER_SETTINGS_CHANGED")
                .count()
        };
        let before = changes();
        let a = put(env, body(true, 8, None)).await;
        assert!(
            a.is(StatusCode::FORBIDDEN, "PIN_REQUIRED"),
            "{env}: {} {}",
            a.status,
            a.text
        );
        let a = put(env, body(true, 8, Some("000000"))).await;
        assert!(
            a.is(StatusCode::FORBIDDEN, "PIN_INVALID"),
            "{env}: {} {}",
            a.status,
            a.text
        );
        assert_eq!(changes(), before, "{env}: no settings written");
        let now = w.ok(&format!("/api/v1/env/{env}/scanner/settings")).await;
        assert_eq!(now.json["aiPicks"], json!(false), "{env}");
        let a = put(env, body(true, 8, Some(common::PIN))).await;
        assert_eq!(a.status, StatusCode::OK, "{env}: {}", a.text);
        assert_eq!(a.json["aiPicks"], json!(true));
        assert!(a.json.get("pin").is_none(), "{}", a.text);
        // Already on: changing the number, or anything else, needs no PIN.
        let a = put(env, body(true, 5, None)).await;
        assert_eq!(a.status, StatusCode::OK, "{env}: {}", a.text);
        assert_eq!(a.json["aiMaxPicks"], json!(5));
        // Off needs none either.
        let a = put(env, body(false, 5, None)).await;
        assert_eq!(a.status, StatusCode::OK, "{env}: {}", a.text);
        assert_eq!(a.json["aiPicks"], json!(false));
    }

    // The number of picks has the scanner's own bounds.
    refused(&put("virtual", body(true, 0, None)).await, &["aiMaxPicks"]);
    refused(&put("virtual", body(true, 88, None)).await, &["aiMaxPicks"]);
}

/// The picks report (V004): Claude's picks beside what it passed on, by each stock's move from its day's open to
/// its close, over the days asked for; a stock without its day's bar is counted and not measured.
#[tokio::test]
async fn the_picks_report_sets_claudes_picks_beside_what_it_passed_on() {
    let w = World::new().await;
    // Nothing judged yet: an empty report over the default 30 days.
    let a = w.ok("/api/v1/env/virtual/scanner/picks-report").await;
    assert_eq!(
        a.json,
        json!({
            "env": "virtual", "from": "2026-11-01", "to": "2026-11-30",
            "picked": {"count": 0, "measured": 0, "up": 0, "avgMovePct": null},
            "passed": {"count": 0, "measured": 0, "up": 0, "avgMovePct": null},
            "edgePct": null, "days": [],
        })
    );
    {
        let mut m = w.b.0.lock().unwrap();
        let verdict = |v: &str, rank: Option<i32>| api::types::AiVerdict {
            verdict: v.into(),
            rank,
            reason: "scripted".into(),
            decided_utc: clock(),
        };
        for s in m.suggestions.iter_mut() {
            let n = s.suggestion.suggestion_id.as_u128();
            s.suggestion.ai = match n {
                S_AAPL => Some(verdict("PICK", Some(1))),
                S_NVDA2 => Some(verdict("PICK", Some(1))),
                S_MSFT => Some(verdict("PASS", None)),
                S_OLD_DAY => Some(verdict("PASS", None)),
                // Paper's: its own environment's report.
                S_PAPER => Some(verdict("PICK", Some(1))),
                _ => None,
            };
            if n == S_AAPL {
                s.suggestion.status = "APPROVED_DAY".into();
            }
        }
        let d = |x: &str| x.parse::<rust_decimal::Decimal>().unwrap();
        m.daily_moves = vec![
            // Today: AAPL +2%, MSFT -1%; NVDA's bar isn't kept yet.
            (Uuid::from_u128(AAPL), day("2026-11-30"), d("200"), d("204")),
            (Uuid::from_u128(MSFT), day("2026-11-30"), d("400"), d("396")),
            // The 27th: NVDA +0.5%, passed on.
            (
                Uuid::from_u128(NVDA),
                day("2026-11-27"),
                d("100"),
                d("100.5"),
            ),
        ];
    }
    let a = w.ok("/api/v1/env/virtual/scanner/picks-report").await;
    assert_eq!(
        a.json,
        json!({
            "env": "virtual", "from": "2026-11-01", "to": "2026-11-30",
            "picked": {"count": 2, "measured": 1, "up": 1, "avgMovePct": "2.00"},
            "passed": {"count": 2, "measured": 2, "up": 1, "avgMovePct": "-0.25"},
            "edgePct": "2.25",
            "days": [
                {"date": "2026-11-30",
                 "picked": {"count": 2, "measured": 1, "up": 1, "avgMovePct": "2.00"},
                 "passed": {"count": 1, "measured": 1, "up": 0, "avgMovePct": "-1.00"},
                 "stocks": [
                    {"symbol": "AAPL", "verdict": "PICK", "rank": 1, "status": "APPROVED_DAY", "movePct": "2.00"},
                    {"symbol": "NVDA", "verdict": "PICK", "rank": 1, "status": "PENDING", "movePct": null},
                    {"symbol": "MSFT", "verdict": "PASS", "rank": null, "status": "PENDING", "movePct": "-1.00"},
                 ]},
                {"date": "2026-11-27",
                 "picked": {"count": 0, "measured": 0, "up": 0, "avgMovePct": null},
                 "passed": {"count": 1, "measured": 1, "up": 1, "avgMovePct": "0.50"},
                 "stocks": [
                    {"symbol": "NVDA", "verdict": "PASS", "rank": null, "status": "PENDING", "movePct": "0.50"},
                 ]},
            ],
        }),
        "{}",
        a.text
    );
    // One day only: the 27th is outside it.
    let a = w
        .ok("/api/v1/env/virtual/scanner/picks-report?days=1")
        .await;
    assert_eq!(
        (&a.json["from"], a.json["days"].as_array().unwrap().len()),
        (&json!("2026-11-30"), 1)
    );
    // Paper's report is Paper's: its one pick, not measured against anything.
    let a = w.ok("/api/v1/env/paper/scanner/picks-report").await;
    assert_eq!(a.json["picked"]["count"], json!(1));
    assert_eq!(a.json["passed"]["count"], json!(0));
    assert_eq!(a.json["edgePct"], Value::Null);
    // Days out of range, and a signed-out caller.
    for bad in ["0", "91", "x", "-1"] {
        let a = w
            .call(
                "GET",
                &format!("/api/v1/env/virtual/scanner/picks-report?days={bad}"),
                "",
            )
            .await;
        assert!(
            a.is(StatusCode::BAD_REQUEST, "VALIDATION"),
            "{bad}: {} {}",
            a.status,
            a.text
        );
    }
    let a = send(
        &w.app(),
        browser("GET", "/api/v1/env/virtual/scanner/picks-report", None, ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{}", a.text);
}

fn feed(n: u128, date: &str, timing: EarningsTiming) -> StoredEarnings {
    StoredEarnings {
        instrument_id: Uuid::from_u128(n),
        date: day(date),
        timing,
        source: "ALPHAVANTAGE".into(),
        retrieved_utc: clock(),
    }
}

fn dates_of(v: &Value) -> Vec<String> {
    v["dates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            format!(
                "{} {} {} {}",
                d["date"].as_str().unwrap(),
                d["stock"]["symbol"].as_str().unwrap(),
                d["timing"].as_str().unwrap(),
                d["source"].as_str().unwrap()
            )
        })
        .collect()
}

#[tokio::test]
async fn your_earnings_dates_are_entered_corrected_and_withdrawn_with_their_audit_rows() {
    let w = World::new().await;
    {
        let mut m = w.b.0.lock().unwrap();
        m.earnings = vec![
            feed(MSFT, "2027-01-27", EarningsTiming::Unknown),
            feed(AAPL, "2027-01-28", EarningsTiming::Unknown),
            feed(NVDA, "2026-11-25", EarningsTiming::Unknown),
        ];
        m.earnings_fetches = vec![(clock(), true)];
    }
    let a = w.ok("/api/v1/earnings").await;
    assert_eq!(a.json["from"], json!("2026-11-30"));
    assert_eq!(
        dates_of(&a.json),
        [
            "2027-01-27 MSFT UNKNOWN ALPHAVANTAGE",
            "2027-01-28 AAPL UNKNOWN ALPHAVANTAGE"
        ],
        "a past date isn't shown"
    );
    assert_eq!(a.json["lastFetchFailed"], json!(false));

    let enter = |body: Value| {
        let w = &w;
        async move { w.call("POST", "/api/v1/earnings", &body.to_string()).await }
    };
    let a = enter(json!({ "instrumentId": id(AAPL), "date": "2026-12-03", "timing": "AMC" })).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(
        (&a.json["source"], &a.json["timing"]),
        (&json!("MANUAL"), &json!("AMC"))
    );
    // Correcting the feed's own day makes it yours.
    let a = enter(json!({ "instrumentId": id(MSFT), "date": "2027-01-27", "timing": "BMO" })).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let aapl = w
        .ok(&format!("/api/v1/earnings?instrumentId={}", id(AAPL)))
        .await;
    assert_eq!(
        dates_of(&aapl.json),
        [
            "2026-12-03 AAPL AMC MANUAL",
            "2027-01-28 AAPL UNKNOWN ALPHAVANTAGE"
        ]
    );
    let all = w.ok("/api/v1/earnings?from=2027-01-01").await;
    assert_eq!(
        dates_of(&all.json),
        [
            "2027-01-27 MSFT BMO MANUAL",
            "2027-01-28 AAPL UNKNOWN ALPHAVANTAGE"
        ]
    );

    // Refusals.
    refused(
        &enter(json!({ "instrumentId": id(AAPL), "date": "2026-11-27", "timing": "AMC" })).await,
        &["date"],
    );
    let none =
        enter(json!({ "instrumentId": id(OLD), "date": "2026-12-03", "timing": "AMC" })).await;
    assert!(none.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", none.text);
    let bad =
        enter(json!({ "instrumentId": id(AAPL), "date": "2026-12-03", "timing": "bmo" })).await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", bad.text);
    let q = w
        .call("GET", "/api/v1/earnings?instrumentId=apple", "")
        .await;
    assert_eq!(q.status, StatusCode::BAD_REQUEST, "{}", q.text);

    // Withdrawn: the feed's dates apply again; only yours can be withdrawn.
    let gone = w
        .call(
            "DELETE",
            &format!("/api/v1/earnings/{}/2026-12-03", id(AAPL)),
            "",
        )
        .await;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.text);
    let aapl = w
        .ok(&format!("/api/v1/earnings?instrumentId={}", id(AAPL)))
        .await;
    assert_eq!(
        dates_of(&aapl.json),
        ["2027-01-28 AAPL UNKNOWN ALPHAVANTAGE"]
    );
    let feeds = w
        .call(
            "DELETE",
            &format!("/api/v1/earnings/{}/2027-01-28", id(AAPL)),
            "",
        )
        .await;
    assert!(
        feeds.is(StatusCode::NOT_FOUND, "NOT_FOUND"),
        "{}",
        feeds.text
    );
    let bad = w
        .call("DELETE", &format!("/api/v1/earnings/{}/soon", id(AAPL)), "")
        .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST, "{}", bad.text);

    assert_eq!(
        w.actions(),
        ["EARNINGS_ENTERED", "EARNINGS_ENTERED", "EARNINGS_WITHDRAWN"]
    );
    // A failed newest fetch is shown, so you know the dates may be stale.
    w.b.0
        .lock()
        .unwrap()
        .earnings_fetches
        .push((clock(), false));
    let a = w.ok("/api/v1/earnings").await;
    assert_eq!(a.json["lastFetchFailed"], json!(true));
}

#[tokio::test]
async fn splits_and_dividends_are_entered_by_hand_in_their_own_shapes() {
    let w = World::new().await;
    let record = |body: Value| {
        let w = &w;
        async move {
            w.call("POST", "/api/v1/corporate-actions", &body.to_string())
                .await
        }
    };
    let split = record(json!({
        "instrumentId": id(NVDA), "kind": "SPLIT", "exDate": "2026-12-10", "splitRatio": "4.0",
    }))
    .await;
    assert_eq!(split.status, StatusCode::CREATED, "{}", split.text);
    assert_eq!(
        (
            &split.json["splitRatio"],
            &split.json["cashPerShare"],
            &split.json["source"]
        ),
        (&json!("4"), &Value::Null, &json!("MANUAL"))
    );
    let div = record(json!({
        "instrumentId": id(AAPL), "kind": "DIVIDEND", "exDate": "2026-11-09", "payDate": "2026-11-13",
        "cashPerShare": "0.26", "currency": "usd",
    }))
    .await;
    assert_eq!(div.status, StatusCode::CREATED, "{}", div.text);
    assert_eq!(div.json["currency"], json!("USD"));

    // The wrong shapes, field by field.
    refused(
        &record(json!({ "instrumentId": id(NVDA), "kind": "SPLIT", "exDate": "2027-01-10" })).await,
        &["splitRatio"],
    );
    refused(
        &record(
            json!({ "instrumentId": id(NVDA), "kind": "SPLIT", "exDate": "2027-01-10",
            "splitRatio": "1", "cashPerShare": "1" }),
        )
        .await,
        &["splitRatio", "cashPerShare"],
    );
    refused(
        &record(
            json!({ "instrumentId": id(NVDA), "kind": "SPLIT", "exDate": "2027-01-10",
            "splitRatio": "0.123456789" }),
        )
        .await,
        &["splitRatio"],
    );
    refused(
        &record(json!({ "instrumentId": id(AAPL), "kind": "DIVIDEND", "exDate": "2027-02-09",
            "cashPerShare": "-0.26", "currency": "EUR", "payDate": "2027-02-01", "splitRatio": "2" }))
        .await,
        &["cashPerShare", "currency", "payDate", "splitRatio"],
    );
    // The same action twice, and a stock that isn't there.
    let again = record(json!({
        "instrumentId": id(NVDA), "kind": "SPLIT", "exDate": "2026-12-10", "splitRatio": "4",
    }))
    .await;
    refused(&again, &["exDate"]);
    let none = record(json!({
        "instrumentId": id(0x99), "kind": "SPLIT", "exDate": "2026-12-10", "splitRatio": "4",
    }))
    .await;
    assert!(none.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", none.text);

    let all = w.ok("/api/v1/corporate-actions").await;
    let kinds: Vec<String> = all
        .json
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            format!(
                "{} {}",
                a["exDate"].as_str().unwrap(),
                a["kind"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(kinds, ["2026-11-09 DIVIDEND", "2026-12-10 SPLIT"]);
    // From 12 November: the dividend is still to be paid, so it shows.
    let later = w.ok("/api/v1/corporate-actions?from=2026-11-12").await;
    assert_eq!(later.json.as_array().unwrap().len(), 2);
    let later = w.ok("/api/v1/corporate-actions?from=2026-11-14").await;
    assert_eq!(later.json.as_array().unwrap().len(), 1);
    assert_eq!(
        w.actions(),
        ["CORPORATE_ACTION_RECORDED", "CORPORATE_ACTION_RECORDED"]
    );
}

#[tokio::test]
async fn a_database_that_went_away_is_db_unavailable_on_every_scanner_route() {
    let w = World::new().await;
    w.b.0.lock().unwrap().down = Some(api::backend::BackendError::Unavailable("gone".into()));
    for (method, uri, body) in [
        ("GET", "/api/v1/env/virtual/scanner/suggestions".to_string(), String::new()),
        (
            "POST",
            format!("/api/v1/env/virtual/scanner/suggestions/{}/approve", id(S_AAPL)),
            r#"{"scope":"day","canMonitor":true,"canTrade":true}"#.into(),
        ),
        (
            "POST",
            format!("/api/v1/env/virtual/scanner/suggestions/{}/reject", id(S_AAPL)),
            String::new(),
        ),
        ("GET", "/api/v1/env/virtual/scanner/settings".into(), String::new()),
        ("PUT", "/api/v1/env/virtual/scanner/settings".into(), settings_body(40, "10")),
        ("GET", "/api/v1/earnings".into(), String::new()),
        (
            "POST",
            "/api/v1/earnings".into(),
            json!({ "instrumentId": id(AAPL), "date": "2026-12-03", "timing": "AMC" }).to_string(),
        ),
        ("DELETE", format!("/api/v1/earnings/{}/2026-12-03", id(AAPL)), String::new()),
        ("GET", "/api/v1/corporate-actions".into(), String::new()),
        (
            "POST",
            "/api/v1/corporate-actions".into(),
            json!({ "instrumentId": id(NVDA), "kind": "SPLIT", "exDate": "2026-12-10", "splitRatio": "4" })
                .to_string(),
        ),
    ] {
        let a = w.call(method, &uri, &body).await;
        assert!(
            a.is(StatusCode::SERVICE_UNAVAILABLE, "DB_UNAVAILABLE"),
            "{method} {uri}: {}",
            a.text
        );
    }
}

/// The overview's activity: the trades still open and each stock's newest assignment, the stocks with a strategy
/// first; each environment its own, and nothing for a signed-out caller.
#[tokio::test]
async fn the_activity_shows_open_trades_and_each_stocks_newest_assignment() {
    use api::types::{Env as E, OpenTrade, StockAssignment};
    let w = World::new().await;
    let a = w.ok("/api/v1/env/virtual/activity").await;
    assert_eq!(a.json["openTrades"], json!([]));
    assert_eq!(a.json["assignments"], json!([]));

    let now = chrono::Utc::now();
    let at = |minutes: i64| now - chrono::Duration::minutes(minutes);
    let assigned =
        |symbol: &str, strategy: &str, why: Option<&str>, minutes: i64| StockAssignment {
            symbol: symbol.into(),
            strategy: strategy.into(),
            version: (strategy != "NO_TRADE").then_some(1),
            confidence: Some(rust_decimal::Decimal::new(4, 1)),
            explanation: why.map(str::to_string),
            at_utc: at(minutes),
        };
    {
        let mut m = w.b.0.lock().unwrap();
        m.open_trades.push((
            E::Virtual,
            OpenTrade {
                trade_id: uuid::Uuid::from_u128(7),
                account_name: "Virtual".into(),
                bot_name: Some("Momentum".into()),
                symbol: "NCLH".into(),
                currency: "USD".into(),
                opened_utc: at(30),
                qty: rust_decimal::Decimal::new(5, 0),
                avg_entry_price: rust_decimal::Decimal::new(1824, 2),
                entry_reason: "TREND_PULLBACK".into(),
                stop: Some(rust_decimal::Decimal::new(1701, 2)),
                target: Some(rust_decimal::Decimal::new(2067, 2)),
            },
        ));
        m.assignments = vec![
            (E::Virtual, assigned("NCLH", "NO_TRADE", None, 90)),
            (
                E::Virtual,
                assigned("TSLA", "NO_TRADE", Some("downtrend"), 60),
            ),
            (
                E::Virtual,
                assigned("NCLH", "TREND_PULLBACK", Some("RSI2 16 pullback"), 50),
            ),
            (
                E::Virtual,
                assigned("CMCSA", "BREAKOUT_SWING", Some("near its 20-day high"), 50),
            ),
            (E::Paper, assigned("AMD", "ORB", Some("paper's"), 40)),
            // Older than the week the overview looks back over.
            (
                E::Virtual,
                assigned("OLD", "ORB", Some("long ago"), 8 * 24 * 60),
            ),
        ];
    }
    let a = w.ok("/api/v1/env/virtual/activity").await;
    assert_eq!(a.json["env"], json!("virtual"));
    let t = &a.json["openTrades"];
    assert_eq!(t.as_array().unwrap().len(), 1);
    assert_eq!(
        (
            &t[0]["symbol"],
            &t[0]["qty"],
            &t[0]["avgEntryPrice"],
            &t[0]["stop"],
            &t[0]["target"]
        ),
        (
            &json!("NCLH"),
            &json!("5"),
            &json!("18.24"),
            &json!("17.01"),
            &json!("20.67")
        )
    );
    assert_eq!(t[0]["entryReason"], json!("TREND_PULLBACK"));
    let rows: Vec<(&str, &str, Option<&str>)> = a.json["assignments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| {
            (
                x["symbol"].as_str().unwrap(),
                x["strategy"].as_str().unwrap(),
                x["explanation"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("CMCSA", "BREAKOUT_SWING", Some("near its 20-day high")),
            ("NCLH", "TREND_PULLBACK", Some("RSI2 16 pullback")),
            ("TSLA", "NO_TRADE", Some("downtrend")),
        ]
    );
    assert_eq!(a.json["assignments"][0]["confidence"], json!("0.4"));
    assert_eq!(a.json["assignments"][0]["version"], json!(1));

    let a = w.ok("/api/v1/env/paper/activity").await;
    assert_eq!(a.json["openTrades"], json!([]));
    assert_eq!(a.json["assignments"].as_array().unwrap().len(), 1);
    assert_eq!(a.json["assignments"][0]["symbol"], json!("AMD"));

    let a = send(
        &w.app(),
        browser("GET", "/api/v1/env/virtual/activity", None, ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{}", a.text);
    let a = w.call("GET", "/api/v1/env/moon/activity", "").await;
    assert!(a.is(StatusCode::BAD_REQUEST, "VALIDATION"), "{}", a.text);
}
