//! B42's stock screens through the API, on the in-memory backend: search by symbol or name (UNI-1), watchlists that
//! never touch an order or a position (UNI-2), each environment's approvals with separate monitoring and trading
//! permissions (UNI-3), and a stock's stored bars with their moving averages (UNI-6). Every change has its audit row,
//! every refusal its code, and an environment's route never shows or changes another environment's approval (ENV-2).

mod common;
use api::Api;
use api::backend::{MemoryBackend, PriceBar, StoredBar, StoredBot, StoredEntry, StoredStock};
use api::types::{Account, Env, Interval, Order, Stock};
use axum::Router;
use axum::http::StatusCode;
use chrono::{DateTime, Duration, TimeZone, Utc};
use common::*;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use uuid::Uuid;

const AAPL: u128 = 0xA000_0000_0000_4000_8000_0000_0000_0001;
const MSFT: u128 = 0xA000_0000_0000_4000_8000_0000_0000_0002;
const SHOP_US: u128 = 0xA000_0000_0000_4000_8000_0000_0000_0003;
const SHOP_CA: u128 = 0xA000_0000_0000_4000_8000_0000_0000_0004;
const AB: u128 = 0xA000_0000_0000_4000_8000_0000_0000_0005;
const OLD: u128 = 0xA000_0000_0000_4000_8000_0000_0000_0006;
const USDCAD: u128 = 0xA000_0000_0000_4000_8000_0000_0000_0007;
const V_BOT: u128 = 0xB000_0000_0000_4000_8000_0000_0000_0001;
const V_BOT2: u128 = 0xB000_0000_0000_4000_8000_0000_0000_0002;
const P_BOT: u128 = 0xB000_0000_0000_4000_8000_0000_0000_0003;
const L_BOT: u128 = 0xB000_0000_0000_4000_8000_0000_0000_0004;

fn id(n: u128) -> String {
    Uuid::from_u128(n).to_string()
}

fn stock(n: u128, symbol: &str, exchange: &str, currency: &str, name: Option<&str>) -> StoredStock {
    StoredStock {
        stock: Stock {
            instrument_id: Uuid::from_u128(n),
            symbol: symbol.into(),
            exchange: exchange.into(),
            currency: currency.into(),
            name: name.map(str::to_string),
        },
        sec_type: "STK".into(),
        active: true,
    }
}

/// Today in New York is Friday 27 November 2026, 10 AM.
fn clock() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 27, 15, 0, 0).unwrap()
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
            m.stocks = vec![
                stock(AAPL, "AAPL", "NASDAQ", "USD", Some("Apple Inc")),
                stock(MSFT, "MSFT", "NASDAQ", "USD", Some("Microsoft Corp")),
                stock(SHOP_US, "SHOP", "NYSE", "USD", Some("Shopify Inc")),
                stock(SHOP_CA, "SHOP", "TSX", "CAD", Some("Shopify Inc")),
                stock(
                    AB,
                    "AB",
                    "NYSE",
                    "USD",
                    Some("AllianceBernstein 100% Units"),
                ),
                StoredStock {
                    active: false,
                    ..stock(OLD, "OLD", "NYSE", "USD", Some("Old Apple Farms"))
                },
                StoredStock {
                    sec_type: "CASH".into(),
                    ..stock(USDCAD, "USD.CAD", "IDEALPRO", "CAD", None)
                },
            ];
            for i in 0..25u128 {
                let symbol = format!("Z{i:02}");
                let name = format!("Zeta Corp {i}");
                m.stocks.push(stock(
                    0xC000_0000_0000_4000_8000_0000_0000_0000 + i,
                    &symbol,
                    "NYSE",
                    "USD",
                    Some(&name),
                ));
            }
            m.bots = vec![
                bot(V_BOT, Env::Virtual, "Momentum"),
                bot(V_BOT2, Env::Virtual, "Comparison"),
                bot(P_BOT, Env::Paper, "Paper momentum"),
                bot(L_BOT, Env::Live, "Live momentum"),
            ];
            let account = Uuid::from_u128(0xD000_0000_0000_4000_8000_0000_0000_0001);
            m.accounts.insert(
                account,
                Account {
                    account_id: account,
                    env: Env::Paper,
                    name: "Paper".into(),
                    base_currency: "CAD".into(),
                    broker_account_code: Some("DU1234567".into()),
                    starting_capital: None,
                    status: "ACTIVE".into(),
                    created_utc: clock(),
                },
            );
            let intent = Uuid::from_u128(0xE000_0000_0000_4000_8000_0000_0000_0001);
            m.orders.insert(
                intent,
                Order {
                    intent_id: intent,
                    account_id: account,
                    env: Env::Paper,
                    symbol: "AAPL".into(),
                    purpose: "ENTRY".into(),
                    side: "BUY".into(),
                    qty: Decimal::from(10),
                    order_type: "LMT".into(),
                    limit_price: Some("231.45".parse().unwrap()),
                    stop_price: None,
                    time_in_force: "DAY".into(),
                    reason: None,
                    created_utc: clock(),
                },
            );
        }
        let a = app(&st);
        let cookie = signed_in(&a).await;
        World { st, b, cookie }
    }

    /// Each request goes to a router of its own, with the same backend and sessions: the API takes 20 requests a
    /// second (Doc 4, 4.8).
    fn app(&self) -> Router {
        let mut fresh = Api::new(self.b.clone(), config());
        fresh.sessions = self.st.sessions.clone();
        fresh.hub = self.st.hub.clone();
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

    /// Everything a watchlist or an approval must never change: accounts, orders, trades, days and limits.
    fn trading_state(&self) -> String {
        let m = self.b.0.lock().unwrap();
        format!(
            "{:?}",
            (&m.accounts, &m.orders, &m.trades, &m.days, &m.limit_sets)
        )
    }
}

fn bot(n: u128, env: Env, name: &str) -> StoredBot {
    StoredBot {
        bot_id: Uuid::from_u128(n),
        env,
        name: name.into(),
        status: "RUNNING".into(),
    }
}

fn symbols(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| {
            format!(
                "{}/{}",
                s["symbol"].as_str().unwrap(),
                s["currency"].as_str().unwrap()
            )
        })
        .collect()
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

#[tokio::test]
async fn search_finds_the_symbol_then_symbols_that_start_with_it_then_names() {
    let w = World::new().await;
    let a = w.ok("/api/v1/instruments?q=sh").await;
    assert_eq!(
        symbols(&a.json["stocks"]),
        ["SHOP/USD", "SHOP/CAD"],
        "US dollars first"
    );
    assert_eq!(
        (a.json["q"].as_str(), a.json["more"].as_bool()),
        (Some("sh"), Some(false))
    );
    assert_eq!(a.json["stocks"][1]["exchange"], "TSX");
    assert_eq!(a.json["stocks"][1]["name"], "Shopify Inc");
    let a = w.ok("/api/v1/instruments?q=AB").await;
    assert_eq!(symbols(&a.json["stocks"]), ["AB/USD"]);
    let a = w.ok("/api/v1/instruments?q=in").await;
    assert_eq!(
        symbols(&a.json["stocks"]),
        ["AAPL/USD", "AB/USD", "SHOP/USD", "SHOP/CAD"],
        "names that contain it, by symbol"
    );
    let a = w.ok("/api/v1/instruments?q=a").await;
    assert_eq!(
        symbols(&a.json["stocks"])[..2],
        ["AAPL/USD", "AB/USD"],
        "symbols before names"
    );
    let a = w.ok("/api/v1/instruments?q=apple").await;
    assert_eq!(
        symbols(&a.json["stocks"]),
        ["AAPL/USD"],
        "never a delisted stock"
    );
    let a = w.ok("/api/v1/instruments?q=USD").await;
    assert!(symbols(&a.json["stocks"]).is_empty(), "never a currency");
    let a = w.ok("/api/v1/instruments?q=100%25").await;
    assert_eq!(symbols(&a.json["stocks"]), ["AB/USD"], "% is only itself");
    let a = w.ok("/api/v1/instruments?q=1_0").await;
    assert!(symbols(&a.json["stocks"]).is_empty(), "_ is only itself");
    let a = w.ok("/api/v1/instruments?q=zeta").await;
    assert_eq!(a.json["stocks"].as_array().unwrap().len(), 20);
    assert_eq!(a.json["more"], true);
    let a = w.ok("/api/v1/instruments?q=Z2").await;
    assert_eq!(
        symbols(&a.json["stocks"]),
        ["Z20/USD", "Z21/USD", "Z22/USD", "Z23/USD", "Z24/USD"]
    );
    assert_eq!(a.json["more"], false);
    for q in ["", "q=", "q=%20%20"] {
        let a = w.ok(&format!("/api/v1/instruments?{q}")).await;
        assert_eq!(a.json["stocks"], json!([]), "{q}");
    }
    let long = "x".repeat(51);
    let a = w
        .call("GET", &format!("/api/v1/instruments?q={long}"), "")
        .await;
    assert!(a.is(StatusCode::BAD_REQUEST, "VALIDATION"), "{}", a.text);
    assert_eq!(fields(&a), ["q"]);
    let a = send(
        &w.app(),
        browser("GET", "/api/v1/instruments?q=a", None, ""),
    )
    .await;
    assert!(
        a.is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
        "{}",
        a.text
    );
    assert!(w.actions().is_empty(), "searching writes nothing");
}

#[tokio::test]
async fn a_stock_added_by_hand_is_checked_once_and_audited() {
    let w = World::new().await;
    let body =
        r#"{"symbol":" nvda ","exchange":"nasdaq","currency":"usd","name":"  NVIDIA Corp "}"#;
    let a = w.call("POST", "/api/v1/instruments", body).await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    assert_eq!(
        (
            &a.json["symbol"],
            &a.json["exchange"],
            &a.json["currency"],
            &a.json["name"]
        ),
        (
            &json!("NVDA"),
            &json!("NASDAQ"),
            &json!("USD"),
            &json!("NVIDIA Corp")
        )
    );
    let found = w.ok("/api/v1/instruments?q=nvidia").await;
    assert_eq!(
        found.json["stocks"][0]["instrumentId"],
        a.json["instrumentId"]
    );
    let a = w.call("POST", "/api/v1/instruments", body).await;
    refused(&a, &["symbol"]);
    assert_eq!(a.json["detail"], "NVDA on NASDAQ in USD is already there.");
    let a = w
        .call(
            "POST",
            "/api/v1/instruments",
            r#"{"symbol":"SHOP","exchange":"NASDAQ","currency":"USD"}"#,
        )
        .await;
    assert_eq!(
        a.status,
        StatusCode::CREATED,
        "another listing of a symbol: {}",
        a.text
    );
    assert_eq!(a.json["name"], Value::Null);
    let a = w
        .call(
            "POST",
            "/api/v1/instruments",
            r#"{"symbol":"A_B","exchange":"N","currency":"EUR","name":"x\u0007"}"#,
        )
        .await;
    refused(&a, &["symbol", "exchange", "currency", "name"]);
    let a = w
        .call(
            "POST",
            "/api/v1/instruments",
            r#"{"symbol":"X","exchange":"NYSE","currency":"USD","conId":1}"#,
        )
        .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "unknown field: {}",
        a.text
    );
    let a = w
        .call("POST", "/api/v1/instruments", r#"{"symbol":"X"}"#)
        .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "missing fields: {}",
        a.text
    );
    let long = format!(
        r#"{{"symbol":"X","exchange":"NYSE","currency":"USD","name":"{}"}}"#,
        "n".repeat(201)
    );
    refused(
        &w.call("POST", "/api/v1/instruments", &long).await,
        &["name"],
    );
    assert_eq!(w.actions(), ["INSTRUMENT_ADDED", "INSTRUMENT_ADDED"]);
}

#[tokio::test]
async fn watchlists_take_stocks_on_and_off_and_never_touch_an_order_a_position_or_an_approval() {
    let w = World::new().await;
    // Apple is approved in Paper, and stays approved whatever its watchlists do.
    w.b.0.lock().unwrap().universe.push(StoredEntry {
        entry_id: Uuid::from_u128(0xF000_0000_0000_4000_8000_0000_0000_0001),
        bot_id: Uuid::from_u128(P_BOT),
        env: Env::Paper,
        instrument_id: Uuid::from_u128(AAPL),
        day: None,
        can_monitor: true,
        can_trade: true,
        approved_utc: clock(),
        revoked_utc: None,
        suggestion_id: None,
    });
    let before = w.trading_state();
    let approved = w.ok("/api/v1/env/paper/universe").await.json;
    assert_eq!(
        symbols(
            &approved["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["stock"].clone())
                .collect()
        ),
        ["AAPL/USD"]
    );
    let a = w
        .call("POST", "/api/v1/watchlists", r#"{"name":"  Tech  "}"#)
        .await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    assert_eq!(
        (&a.json["name"], &a.json["items"]),
        (&json!("Tech"), &json!([]))
    );
    let tech = a.json["watchlistId"].as_str().unwrap().to_string();
    let a = w
        .call("POST", "/api/v1/watchlists", r#"{"name":"tech"}"#)
        .await;
    refused(&a, &["name"]);
    assert_eq!(
        a.json["detail"],
        "There is already a watchlist called \"tech\"."
    );
    let a = w
        .call("POST", "/api/v1/watchlists", r#"{"name":"Banks"}"#)
        .await;
    let banks = a.json["watchlistId"].as_str().unwrap().to_string();
    for bad in [
        r#"{"name":"   "}"#,
        &format!(r#"{{"name":"{}"}}"#, "x".repeat(101)),
    ] {
        refused(&w.call("POST", "/api/v1/watchlists", bad).await, &["name"]);
    }
    let rename = |name: &str| format!(r#"{{"name":"{name}"}}"#);
    let a = w
        .call(
            "PUT",
            &format!("/api/v1/watchlists/{banks}"),
            &rename("TECH"),
        )
        .await;
    refused(&a, &["name"]);
    let a = w
        .call(
            "PUT",
            &format!("/api/v1/watchlists/{banks}"),
            &rename("Banks"),
        )
        .await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "unchanged: {}", a.text);
    let a = w
        .call(
            "PUT",
            &format!("/api/v1/watchlists/{banks}"),
            &rename("Canada"),
        )
        .await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    let a = w
        .call(
            "PUT",
            &format!("/api/v1/watchlists/{tech}"),
            &rename("tech"),
        )
        .await;
    assert_eq!(
        a.status,
        StatusCode::NO_CONTENT,
        "its own name in another case: {}",
        a.text
    );
    let a = w
        .call(
            "PUT",
            &format!("/api/v1/watchlists/{}", id(9)),
            &rename("X"),
        )
        .await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
    assert_eq!(a.json["title"], "No such watchlist");
    let a = w
        .call("PUT", "/api/v1/watchlists/not-an-id", &rename("X"))
        .await;
    assert!(a.is(StatusCode::BAD_REQUEST, "VALIDATION"), "{}", a.text);

    let add = |n: u128| format!(r#"{{"instrumentId":"{}"}}"#, id(n));
    for (list, n) in [
        (&tech, AAPL),
        (&tech, MSFT),
        (&tech, AAPL),
        (&banks, SHOP_CA),
    ] {
        let a = w
            .call("POST", &format!("/api/v1/watchlists/{list}/items"), &add(n))
            .await;
        assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    }
    for (n, why) in [(USDCAD, "a currency"), (9, "no such stock")] {
        let a = w
            .call("POST", &format!("/api/v1/watchlists/{tech}/items"), &add(n))
            .await;
        assert!(
            a.is(StatusCode::NOT_FOUND, "NOT_FOUND"),
            "{why}: {}",
            a.text
        );
        assert_eq!(a.json["title"], "No such stock");
    }
    let a = w
        .call(
            "POST",
            &format!("/api/v1/watchlists/{}/items", id(9)),
            &add(AAPL),
        )
        .await;
    assert_eq!(a.json["title"], "No such watchlist", "{}", a.text);
    let a = w
        .call(
            "POST",
            &format!("/api/v1/watchlists/{tech}/items"),
            r#"{"instrumentId":"AAPL"}"#,
        )
        .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );

    let a = w
        .call(
            "DELETE",
            &format!("/api/v1/watchlists/{tech}/items/{}", id(AAPL)),
            "",
        )
        .await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    let a = w
        .call(
            "DELETE",
            &format!("/api/v1/watchlists/{tech}/items/{}", id(AAPL)),
            "",
        )
        .await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "already off: {}", a.text);
    let a = w
        .call(
            "DELETE",
            &format!("/api/v1/watchlists/{}/items/{}", id(9), id(AAPL)),
            "",
        )
        .await;
    assert!(a.is(StatusCode::NOT_FOUND, "NOT_FOUND"), "{}", a.text);
    assert_eq!(
        w.trading_state(),
        before,
        "no order, position, trade or limit moved"
    );
    assert_eq!(
        w.ok("/api/v1/env/paper/universe").await.json,
        approved,
        "no approval moved"
    );

    let a = w.ok("/api/v1/watchlists").await;
    let lists: Vec<(String, Vec<String>)> = a
        .json
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            (
                l["name"].as_str().unwrap().into(),
                symbols(
                    &l["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|i| i["stock"].clone())
                        .collect(),
                ),
            )
        })
        .collect();
    assert_eq!(
        lists,
        [
            ("Canada".to_string(), vec!["SHOP/CAD".to_string()]),
            ("tech".to_string(), vec!["MSFT/USD".to_string()])
        ]
    );
    assert_eq!(
        w.actions(),
        [
            "WATCHLIST_CREATED",
            "WATCHLIST_CREATED",
            "WATCHLIST_RENAMED",
            "WATCHLIST_RENAMED",
            "WATCHLIST_ITEM_ADDED",
            "WATCHLIST_ITEM_ADDED",
            "WATCHLIST_ITEM_ADDED",
            "WATCHLIST_ITEM_REMOVED",
        ],
        "one row per change, none for a change that changed nothing"
    );
    let m = w.b.0.lock().unwrap();
    let removed = m.chain.last().unwrap();
    assert_eq!(removed.event.entity_type.as_deref(), Some("Watchlist"));
    let details: Value =
        serde_json::from_str(removed.event.details_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        details,
        json!({"symbol": "AAPL", "instrumentId": id(AAPL), "username": USER})
    );
}

fn approval(
    bot: u128,
    stock: u128,
    scope: &str,
    date: Option<&str>,
    monitor: bool,
    trade: bool,
) -> String {
    let mut v = json!({"botId": id(bot), "instrumentId": id(stock), "scope": scope, "canMonitor": monitor, "canTrade": trade});
    if let Some(d) = date {
        v["date"] = json!(d);
    }
    v.to_string()
}

#[tokio::test]
async fn approvals_belong_to_one_environment_and_trading_needs_monitoring() {
    let w = World::new().await;
    let before = w.trading_state();
    let a = w.ok("/api/v1/env/virtual/universe").await;
    assert_eq!(
        (&a.json["date"], &a.json["today"], &a.json["entries"]),
        (&json!("2026-11-27"), &json!("2026-11-27"), &json!([]))
    );
    let bots: Vec<&str> = a.json["bots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap())
        .collect();
    assert_eq!(bots, ["Comparison", "Momentum"]);

    let wr = &w;
    let post =
        |body: String| async move { wr.call("POST", "/api/v1/env/virtual/universe", &body).await };
    let a = post(approval(V_BOT, AAPL, "standing", None, true, true)).await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    assert_eq!(
        (
            &a.json["env"],
            &a.json["botName"],
            &a.json["scope"],
            &a.json["tradingDate"],
            &a.json["stock"]["symbol"]
        ),
        (
            &json!("virtual"),
            &json!("Momentum"),
            &json!("standing"),
            &Value::Null,
            &json!("AAPL")
        )
    );
    let standing = a.json["entryId"].as_str().unwrap().to_string();
    let a = post(approval(
        V_BOT,
        SHOP_CA,
        "day",
        Some("2026-11-27"),
        true,
        false,
    ))
    .await;
    assert_eq!(
        (a.status, &a.json["tradingDate"], &a.json["canTrade"]),
        (StatusCode::CREATED, &json!("2026-11-27"), &json!(false))
    );
    let a = post(approval(V_BOT, MSFT, "day", Some("2026-11-30"), true, true)).await;
    assert_eq!(a.status, StatusCode::CREATED, "Monday: {}", a.text);
    let a = post(approval(V_BOT2, AAPL, "standing", None, true, false)).await;
    assert_eq!(
        a.status,
        StatusCode::CREATED,
        "another bot may have it too: {}",
        a.text
    );

    refused(
        &post(approval(V_BOT, MSFT, "standing", None, false, true)).await,
        &["canTrade"],
    );
    refused(
        &post(approval(V_BOT, MSFT, "day", None, true, true)).await,
        &["date"],
    );
    refused(
        &post(approval(
            V_BOT,
            MSFT,
            "standing",
            Some("2026-11-27"),
            true,
            true,
        ))
        .await,
        &["date"],
    );
    let a = post(approval(V_BOT, MSFT, "day", Some("2026-11-26"), true, true)).await;
    refused(&a, &["date"]);
    assert_eq!(
        a.json["detail"],
        "2026-11-26 has already passed in New York."
    );
    let a = post(approval(V_BOT, AAPL, "standing", None, true, false)).await;
    refused(&a, &["instrumentId"]);
    assert_eq!(
        a.json["detail"],
        "This bot already has a standing approval for this stock."
    );
    refused(
        &post(approval(
            V_BOT,
            SHOP_CA,
            "day",
            Some("2026-11-27"),
            true,
            true,
        ))
        .await,
        &["instrumentId"],
    );
    let a = post(approval(P_BOT, AAPL, "standing", None, true, true)).await;
    assert!(
        a.is(StatusCode::CONFLICT, "ENV_MISMATCH"),
        "Paper's bot: {}",
        a.text
    );
    assert_eq!(
        (&a.json["title"], &a.json["detail"]),
        (
            &json!("This bot belongs to another environment"),
            &json!("It belongs to paper")
        )
    );
    let a = post(approval(9, AAPL, "standing", None, true, true)).await;
    assert!(
        a.is(StatusCode::NOT_FOUND, "NOT_FOUND") && a.json["title"] == "No such bot",
        "{}",
        a.text
    );
    for n in [OLD, USDCAD, 9] {
        let a = post(approval(V_BOT, n, "standing", None, true, true)).await;
        assert!(
            a.is(StatusCode::NOT_FOUND, "NOT_FOUND") && a.json["title"] == "No such stock",
            "{}",
            a.text
        );
    }
    let a = post(
        r#"{"botId":"x","instrumentId":"y","scope":"week","canMonitor":true,"canTrade":true}"#
            .into(),
    )
    .await;
    assert!(
        a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
        "{}",
        a.text
    );

    let shown = |a: &Answer| -> Vec<String> {
        a.json["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                format!(
                    "{}/{} {} {} {}{}",
                    e["stock"]["symbol"].as_str().unwrap(),
                    e["stock"]["currency"].as_str().unwrap(),
                    e["scope"].as_str().unwrap(),
                    e["botName"].as_str().unwrap(),
                    if e["canMonitor"] == true { "M" } else { "-" },
                    if e["canTrade"] == true { "T" } else { "-" }
                )
            })
            .collect()
    };
    let a = w.ok("/api/v1/env/virtual/universe").await;
    assert_eq!(
        shown(&a),
        [
            "AAPL/USD standing Momentum MT",
            "AAPL/USD standing Comparison M-",
            "SHOP/CAD day Momentum M-"
        ],
        "Monday's isn't in force today"
    );
    let a = w.ok("/api/v1/env/virtual/universe?date=2026-11-30").await;
    assert_eq!(a.json["date"], "2026-11-30");
    assert_eq!(
        shown(&a),
        [
            "AAPL/USD standing Momentum MT",
            "AAPL/USD standing Comparison M-",
            "MSFT/USD day Momentum MT"
        ]
    );
    let a = w
        .call("GET", "/api/v1/env/virtual/universe?date=27-11-2026", "")
        .await;
    assert!(
        a.is(StatusCode::BAD_REQUEST, "VALIDATION") && fields(&a) == ["date"],
        "{}",
        a.text
    );
    for env in ["paper", "live"] {
        let a = w.ok(&format!("/api/v1/env/{env}/universe")).await;
        assert_eq!(a.json["entries"], json!([]), "{env} has none of Virtual's");
        assert_eq!(a.json["bots"].as_array().unwrap().len(), 1, "{env}");
    }

    let perms = |m: bool, t: bool| format!(r#"{{"canMonitor":{m},"canTrade":{t}}}"#);
    let path = format!("/api/v1/env/virtual/universe/{standing}");
    let a = w.call("PUT", &path, &perms(true, false)).await;
    assert_eq!(
        (a.status, &a.json["canMonitor"], &a.json["canTrade"]),
        (StatusCode::OK, &json!(true), &json!(false)),
        "{}",
        a.text
    );
    let a = w.call("PUT", &path, &perms(true, false)).await;
    assert_eq!(a.status, StatusCode::OK, "unchanged: {}", a.text);
    refused(
        &w.call("PUT", &path, &perms(false, true)).await,
        &["canTrade"],
    );
    let a = w.call("PUT", &path, &perms(false, false)).await;
    assert_eq!(
        (a.status, &a.json["canMonitor"]),
        (StatusCode::OK, &json!(false)),
        "{}",
        a.text
    );
    let a = w
        .call(
            "PUT",
            &format!("/api/v1/env/paper/universe/{standing}"),
            &perms(true, true),
        )
        .await;
    assert!(a.is(StatusCode::CONFLICT, "ENV_MISMATCH"), "{}", a.text);
    assert_eq!(
        (&a.json["title"], &a.json["detail"]),
        (
            &json!("This approval belongs to another environment"),
            &json!("It belongs to virtual")
        )
    );
    let a = w
        .call(
            "PUT",
            &format!("/api/v1/env/virtual/universe/{}", id(9)),
            &perms(true, true),
        )
        .await;
    assert!(
        a.is(StatusCode::NOT_FOUND, "NOT_FOUND") && a.json["title"] == "No such approval",
        "{}",
        a.text
    );
    let a = w
        .call(
            "DELETE",
            &format!("/api/v1/env/live/universe/{standing}"),
            "",
        )
        .await;
    assert!(a.is(StatusCode::CONFLICT, "ENV_MISMATCH"), "{}", a.text);
    let a = w.call("DELETE", &path, "").await;
    assert_eq!(a.status, StatusCode::NO_CONTENT, "{}", a.text);
    let a = w.call("DELETE", &path, "").await;
    assert!(
        a.is(StatusCode::NOT_FOUND, "NOT_FOUND"),
        "already revoked: {}",
        a.text
    );
    let a = w.call("PUT", &path, &perms(true, true)).await;
    assert!(
        a.is(StatusCode::NOT_FOUND, "NOT_FOUND"),
        "a revoked approval can't change: {}",
        a.text
    );
    let a = w.ok("/api/v1/env/virtual/universe").await;
    assert_eq!(
        shown(&a),
        [
            "AAPL/USD standing Comparison M-",
            "SHOP/CAD day Momentum M-"
        ]
    );
    let a = post(approval(V_BOT, AAPL, "standing", None, true, true)).await;
    assert_eq!(
        a.status,
        StatusCode::CREATED,
        "approved again after the revoke: {}",
        a.text
    );
    assert_eq!(
        w.trading_state(),
        before,
        "no order, position, trade or limit moved"
    );

    let a = w
        .call(
            "POST",
            "/api/v1/env/live/universe",
            &approval(L_BOT, AAPL, "standing", None, true, true),
        )
        .await;
    assert_eq!(
        (a.status, &a.json["env"]),
        (StatusCode::CREATED, &json!("live")),
        "{}",
        a.text
    );
    assert_eq!(
        w.actions(),
        [
            "UNIVERSE_APPROVED",
            "UNIVERSE_APPROVED",
            "UNIVERSE_APPROVED",
            "UNIVERSE_APPROVED",
            "UNIVERSE_CHANGED",
            "UNIVERSE_CHANGED",
            "UNIVERSE_REVOKED",
            "UNIVERSE_APPROVED",
            "UNIVERSE_APPROVED",
        ]
    );
    let m = w.b.0.lock().unwrap();
    let envs: Vec<_> = m.chain.iter().filter_map(|r| r.event.env).collect();
    assert_eq!(envs.len(), 9);
    assert_eq!(envs.last(), Some(&ops::health::Env::Live));
    let changed = m
        .chain
        .iter()
        .find(|r| r.event.action == "UNIVERSE_CHANGED")
        .unwrap();
    let details: Value =
        serde_json::from_str(changed.event.details_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        details,
        json!({"symbol": "AAPL", "canMonitor": {"from": true, "to": true}, "canTrade": {"from": true, "to": false}, "username": USER})
    );
}

#[tokio::test]
async fn a_route_never_shows_another_environments_approval() {
    let w = World::new().await;
    let a = w
        .call(
            "POST",
            "/api/v1/env/paper/universe",
            &approval(P_BOT, AAPL, "standing", None, true, true),
        )
        .await;
    assert_eq!(a.status, StatusCode::CREATED, "{}", a.text);
    w.b.0.lock().unwrap().ignore_env = true;
    let a = w.call("GET", "/api/v1/env/virtual/universe", "").await;
    assert!(
        a.is(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL"),
        "{}",
        a.text
    );
    assert!(!a.text.contains("AAPL"), "{}", a.text);
    w.b.0.lock().unwrap().ignore_env = false;
    let a = w.ok("/api/v1/env/virtual/universe").await;
    assert_eq!(a.json["entries"], json!([]));
}

fn bar(n: i64, start: DateTime<Utc>, label: &str) -> PriceBar {
    let close = Decimal::from(100 + n);
    PriceBar {
        start_utc: start,
        open: close - Decimal::ONE,
        high: close + Decimal::ONE,
        low: close - Decimal::TWO,
        close,
        volume: Decimal::from(1000 * (n + 1)),
        label: label.into(),
    }
}

#[tokio::test]
async fn a_chart_shows_the_newest_stored_bars_with_their_moving_averages() {
    let w = World::new().await;
    // Daily bars are New York trading dates, and today is New York's even after 7 PM there.
    let today = api::review::session_date(Utc::now());
    {
        let mut m = w.b.0.lock().unwrap();
        for n in 0..300 {
            let d = today - Duration::days(299 - n);
            let start = d.and_hms_opt(0, 0, 0).unwrap().and_utc();
            m.bars.push(StoredBar {
                instrument_id: Uuid::from_u128(AAPL),
                interval: Interval::OneDay,
                bar: bar(n, start, "HISTORICAL"),
            });
        }
        let open = Utc.with_ymd_and_hms(2026, 11, 27, 14, 30, 0).unwrap();
        for n in 0..400 {
            let b = bar(n, open + Duration::minutes(n), "HISTORICAL");
            m.bars.push(StoredBar {
                instrument_id: Uuid::from_u128(AAPL),
                interval: Interval::OneMinute,
                bar: b,
            });
        }
        for n in 0..3 {
            let b = bar(n, open + Duration::seconds(5 * n), "DELAYED");
            m.bars.push(StoredBar {
                instrument_id: Uuid::from_u128(SHOP_CA),
                interval: Interval::FiveSeconds,
                bar: b,
            });
        }
    }
    let a = w.ok("/api/v1/market/aapl/bars").await;
    assert_eq!(
        (&a.json["interval"], &a.json["from"], &a.json["more"]),
        (&json!("1d"), &Value::Null, &json!(true))
    );
    assert_eq!(a.json["stock"]["symbol"], "AAPL");
    let bars = a.json["bars"].as_array().unwrap();
    assert_eq!(bars.len(), 250, "about a year");
    let last = &bars[249];
    assert_eq!(
        last["startUtc"],
        format!("{today}T00:00:00Z"),
        "today's bar is in"
    );
    assert_eq!(
        (
            &last["close"],
            &last["open"],
            &last["volume"],
            &last["label"]
        ),
        (
            &json!("399"),
            &json!("398"),
            &json!("300000"),
            &json!("HISTORICAL")
        )
    );
    // Closes 380 to 399, and 350 to 399.
    assert_eq!(
        (&last["sma20"], &last["sma50"]),
        (&json!("389.5"), &json!("374.5"))
    );
    assert_eq!(
        bars[0]["sma50"], "125.5",
        "the first bar shown has its averages from bars before it"
    );
    assert_eq!(
        (&last["change"], &last["changePct"]),
        (&json!("1"), &json!("0.25")),
        "399 from 398"
    );

    let a = w
        .ok("/api/v1/market/AAPL/bars?interval=1m&from=2026-11-27&to=2026-11-27")
        .await;
    let bars = a.json["bars"].as_array().unwrap();
    assert_eq!(
        (bars.len(), &a.json["more"]),
        (390, &json!(true)),
        "a session's worth"
    );
    assert_eq!(bars[389]["startUtc"], "2026-11-27T21:09:00Z");
    assert_eq!(
        bars[0]["startUtc"], "2026-11-27T14:40:00Z",
        "the newest 390 of the day's 400"
    );
    assert_eq!(bars[0]["sma20"], Value::Null, "bar 10 hasn't 20 before it");
    assert_eq!(bars[9]["sma20"], "109.5", "bar 19: closes 100 to 119");
    let a = w
        .ok("/api/v1/market/AAPL/bars?interval=1m&from=2026-11-26&to=2026-11-26")
        .await;
    assert_eq!(a.json["bars"], json!([]), "none that day");
    assert_eq!(bars[38]["sma50"], Value::Null, "bar 48 hasn't 50");
    assert_eq!(bars[39]["sma50"], "124.5", "bar 49: closes 100 to 149");

    let a = w
        .call("GET", "/api/v1/market/SHOP/bars?interval=5s", "")
        .await;
    refused(&a, &["exchange", "currency"]);
    assert_eq!(
        a.json["detail"],
        "SHOP is listed on NYSE in USD and TSX in CAD: choose one with exchange and currency."
    );
    let a = w
        .ok("/api/v1/market/SHOP/bars?interval=5s&currency=cad&from=2026-11-27")
        .await;
    assert_eq!(
        (
            &a.json["stock"]["exchange"],
            a.json["bars"].as_array().unwrap().len()
        ),
        (&json!("TSX"), 3)
    );
    assert_eq!(a.json["bars"][0]["label"], "DELAYED");
    let a = w.ok("/api/v1/market/SHOP/bars?exchange=NYSE").await;
    assert_eq!(
        (&a.json["stock"]["currency"], &a.json["bars"]),
        (&json!("USD"), &json!([]))
    );

    for (uri, status, field) in [
        (
            "/api/v1/market/AAPL/bars?interval=1h",
            StatusCode::BAD_REQUEST,
            Some("interval"),
        ),
        (
            "/api/v1/market/AAPL/bars?from=2026-11-27&to=2026-11-26",
            StatusCode::BAD_REQUEST,
            Some("from"),
        ),
        (
            "/api/v1/market/AAPL/bars?from=yesterday",
            StatusCode::BAD_REQUEST,
            Some("from"),
        ),
        ("/api/v1/market/A_B/bars", StatusCode::BAD_REQUEST, None),
    ] {
        let a = w.call("GET", uri, "").await;
        assert!(a.is(status, "VALIDATION"), "{uri}: {}", a.text);
        assert_eq!(fields(&a).first().map(String::as_str), field, "{uri}");
    }
    for uri in [
        "/api/v1/market/NVDA/bars",
        "/api/v1/market/OLD/bars",
        "/api/v1/market/USD.CAD/bars",
        "/api/v1/market/SHOP/bars?currency=EUR",
    ] {
        let a = w.call("GET", uri, "").await;
        assert!(
            a.is(StatusCode::NOT_FOUND, "NOT_FOUND") && a.json["title"] == "No such stock",
            "{uri}: {}",
            a.text
        );
    }

    let a = w.ok("/api/v1/market/msft/quote").await;
    assert_eq!(
        (&a.json["available"], &a.json["stock"]["symbol"]),
        (&json!(false), &json!("MSFT"))
    );
    assert_eq!(a.json["reason"], api::stocks::NO_QUOTES);
    assert_eq!(a.json["price"], json!(null));
    // Once the market data session has sent a price, the route gives the newest, with its label and time.
    let price = |bid: &str, at: &str, label: &str| api::types::LivePrice {
        symbol: "MSFT".into(),
        bid: bid.parse().unwrap(),
        ask: "410.20".parse().unwrap(),
        last: Some("410.15".parse().unwrap()),
        at_utc: at.parse().unwrap(),
        label: label.into(),
    };
    w.st.hub
        .price(price("410.10", "2026-11-27T15:00:05Z", "DELAYED"));
    w.st.hub
        .price(price("409.00", "2026-11-27T15:00:01Z", "LIVE"));
    let a = w.ok("/api/v1/market/msft/quote").await;
    assert_eq!(
        (&a.json["available"], &a.json["reason"]),
        (&json!(true), &json!(null))
    );
    assert_eq!(
        a.json["price"],
        json!({ "symbol": "MSFT", "bid": "410.10", "ask": "410.20", "last": "410.15", "atUtc": "2026-11-27T15:00:05Z", "label": "DELAYED" }),
        "an older price never replaces a newer one"
    );
    let a = w
        .ok("/api/v1/market/AAPL/quote?exchange=NASDAQ&currency=USD")
        .await;
    assert_eq!(
        a.json["available"],
        json!(false),
        "one stock's price is not another's"
    );
    let a = w.call("GET", "/api/v1/market/SHOP/quote", "").await;
    refused(&a, &["exchange", "currency"]);
    let a = send(
        &w.app(),
        browser("GET", "/api/v1/market/AAPL/bars", None, ""),
    )
    .await;
    assert!(
        a.is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
        "{}",
        a.text
    );
    assert!(w.actions().is_empty(), "charts write nothing");
}

#[tokio::test]
async fn a_database_that_went_away_is_db_unavailable_on_every_stock_route() {
    let w = World::new().await;
    w.b.0.lock().unwrap().down = Some(api::backend::BackendError::Unavailable("gone".into()));
    for (method, uri, body) in [
        ("GET", "/api/v1/instruments?q=a".to_string(), String::new()),
        (
            "POST",
            "/api/v1/instruments".into(),
            r#"{"symbol":"X","exchange":"NYSE","currency":"USD"}"#.into(),
        ),
        ("GET", "/api/v1/watchlists".into(), String::new()),
        (
            "POST",
            "/api/v1/watchlists".into(),
            r#"{"name":"X"}"#.into(),
        ),
        ("GET", "/api/v1/env/paper/universe".into(), String::new()),
        (
            "POST",
            "/api/v1/env/paper/universe".into(),
            approval(P_BOT, AAPL, "standing", None, true, true),
        ),
        (
            "DELETE",
            format!("/api/v1/env/paper/universe/{}", id(1)),
            String::new(),
        ),
        ("GET", "/api/v1/market/AAPL/bars".into(), String::new()),
    ] {
        let a = w.call(method, &uri, &body).await;
        assert!(
            a.is(StatusCode::SERVICE_UNAVAILABLE, "DB_UNAVAILABLE"),
            "{method} {uri}: {}",
            a.text
        );
    }
}
