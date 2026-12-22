//! `POST /api/v1/backtests` (BT-1 to BT-4; Stage 5, B65): the stored bars of a range of sessions through the engine
//! with AI off. The route's result is checked against the engine's own runner fed by this file's separate reading
//! of the same bars, so a wrong window, a session's history read wrong or a trade mapped wrong shows.

mod common;
use api::backend::{MemoryBackend, StoredTrade};
use api::types::{Env, Interval};
use axum::Router;
use axum::http::StatusCode;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use common::market::*;
use common::*;
use domain::{Bar, PriceLabel, Symbol};
use engine::backtest::{self, Assignment, DayData, History, Plan};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

/// This file's own reading of the market for the engine's runner: what the service would have each morning.
fn direct(m: &Market, symbols: &[&str], days: &[NaiveDate], half: Decimal) -> (Plan, Vec<DayData>) {
    let data = days
        .iter()
        .map(|day| {
            let (open, close) = session(*day).unwrap();
            let mut bars = Vec::new();
            let mut history = BTreeMap::new();
            for s in symbols {
                let all = &m.minutes[s];
                bars.extend(
                    all.iter()
                        .filter(|b| b.start >= open && b.start < close)
                        .cloned(),
                );
                let daily: Vec<Bar> = before(*day, 60)
                    .iter()
                    .filter_map(|e| {
                        let b = m.daily[s].get(e)?;
                        Some(Bar {
                            symbol: Symbol::new(s).unwrap(),
                            start: session(*e).unwrap().0,
                            seconds: 23_400,
                            open: b.open,
                            high: b.high,
                            low: b.low,
                            close: b.close,
                            volume: b.volume,
                            label: PriceLabel::Historical,
                        })
                    })
                    .collect();
                let volumes: Vec<Vec<Decimal>> = before(*day, 10)
                    .iter()
                    .map(|e| {
                        let (o, c) = session(*e).unwrap();
                        all.iter()
                            .filter(|b| b.start >= o && b.start < c)
                            .map(|b| b.volume)
                            .collect()
                    })
                    .collect();
                history.insert(Symbol::new(s).unwrap(), History { daily, volumes });
            }
            DayData {
                date: *day,
                fx: (d("1.4000"), d("1.4000")),
                events: backtest::with_quotes(bars, &BTreeMap::new(), half),
                history,
            }
        })
        .collect();
    let plan = Plan {
        starting_cad: Decimal::from(100_000),
        limits: risk::Limits::virtual_defaults(Decimal::from(100_000)),
        times: calendar::Schedule::default(),
        assignments: symbols
            .iter()
            .map(|s| {
                let (code, params) = chosen(s);
                (
                    Symbol::new(s).unwrap(),
                    Assignment {
                        strategy: format!("{code}_V1"),
                        params: params
                            .into_iter()
                            .map(|(n, v)| (n.to_string(), d(v)))
                            .collect(),
                    },
                )
            })
            .collect(),
    };
    (plan, data)
}

struct World {
    app: Router,
    b: MemoryBackend,
    cookie: String,
    market: Market,
}

async fn world() -> World {
    let (st, b) = setup();
    let app = app(&st);
    let cookie = signed_in(&app).await;
    let market = market();
    store(&b, &market);
    World {
        app,
        b,
        cookie,
        market,
    }
}

impl World {
    async fn post(&self, body: &Value) -> Answer {
        send(
            &self.app,
            browser(
                "POST",
                "/api/v1/backtests",
                Some(&self.cookie),
                &body.to_string(),
            ),
        )
        .await
    }
}

fn dec(v: &Value) -> Decimal {
    d(v.as_str()
        .unwrap_or_else(|| panic!("not a decimal string: {v}")))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backtest_gives_the_engines_trades_for_the_stored_bars() {
    let w = world().await;
    let days = run_dates();
    let a = w.post(&request(&SYMBOLS, days[0], days[4])).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);

    let (plan, data) = direct(&w.market, &SYMBOLS, &days, d("0.01"));
    let want = backtest::run(&plan, &BTreeMap::new(), &data).await.unwrap();
    let closed: Vec<_> = want.trades.iter().filter(|t| t.closed.is_some()).collect();
    assert!(
        closed.len() >= 3,
        "the built sessions must trade: {}",
        closed.len()
    );
    let open = want.trades.len() - closed.len();

    let got = a.json["trades"].as_array().unwrap();
    assert_eq!(got.len(), closed.len());
    assert_eq!(a.json["openTrades"], json!(open));
    assert_eq!(a.json["sessions"], json!(5));
    let mut sorted = closed.clone();
    sorted.sort_by_key(|t| t.closed.as_ref().unwrap().at);
    let mut net = Decimal::ZERO;
    for (row, t) in got.iter().zip(&sorted) {
        let c = t.closed.as_ref().unwrap();
        assert_eq!(row["symbol"], json!(t.symbol.as_str()));
        let (code, _) = chosen(t.symbol.as_str());
        assert_eq!(
            (&row["strategy"], &row["strategyVersion"]),
            (&json!(code), &json!(1))
        );
        assert_eq!(row["closedUtc"], json!(c.at));
        assert_eq!(row["openedUtc"], json!(t.opened_at));
        assert_eq!(dec(&row["qty"]), t.max_qty);
        assert_eq!(dec(&row["avgEntryPrice"]), c.avg_entry);
        assert_eq!(dec(&row["avgExitPrice"]), c.avg_exit);
        assert_eq!(dec(&row["netPnl"]), c.net_usd.round_dp(2));
        assert_eq!(dec(&row["fees"]), t.fees_usd.round_dp(2));
        assert_eq!(dec(&row["netCad"]), c.trading_pnl_cad.round_dp(2));
        assert_eq!(dec(&row["fxRateAtClose"]), d("1.4"));
        assert_eq!(row["exitReason"], json!(c.reason.db_name()));
        assert_eq!(row["heldOvernight"], json!(c.held_overnight));
        assert_eq!(row["regime"], Value::Null, "a run has no market to read");
        assert_eq!(
            (&row["accountName"], &row["simulated"]),
            (&json!("Backtest"), &json!(true))
        );
        net += dec(&row["netCad"]);
    }
    // The figures are the journal's own arithmetic over those rows.
    assert_eq!(a.json["stats"]["totals"]["trades"], json!(closed.len()));
    assert_eq!(dec(&a.json["stats"]["totals"]["netCad"]), net);
    // The account after each session, and where it ended.
    let shown = a.json["days"].as_array().unwrap();
    assert_eq!(shown.len(), want.snapshots.len());
    for (row, s) in shown.iter().zip(&want.snapshots) {
        assert_eq!(row["date"], json!(s.as_of));
        assert_eq!(dec(&row["equityCad"]), s.equity_cad.round_dp(2));
        assert_eq!(row["openPositions"], json!(s.open_positions));
    }
    assert_eq!(
        dec(&a.json["endingEquityCad"]),
        want.snapshots.last().unwrap().equity_cad.round_dp(2)
    );
    assert_ne!(a.json["endingEquityCad"], a.json["startingCapitalCad"]);
    // What the data covered.
    for s in a.json["stocks"].as_array().unwrap() {
        assert_eq!(
            (&s["bars"], &s["dailyBars"]),
            (&json!(1950), &json!(60)),
            "{s}"
        );
        assert_eq!(s["missingSessions"], json!([]));
    }
    // Nothing is stored and nothing is random: the same request gives the same answer.
    let again = w.post(&request(&SYMBOLS, days[0], days[4])).await;
    assert_eq!(again.json, a.json);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_session_sees_the_sessions_before_it_and_never_a_later_one() {
    let w = world().await;
    let days = run_dates();
    let whole = w.post(&request(&SYMBOLS, days[0], days[4])).await;
    assert_eq!(whole.status, StatusCode::OK, "{}", whole.text);
    // The first three sessions alone: the same trades closed in them, so nothing of the last two was seen.
    let part = w.post(&request(&SYMBOLS, days[0], days[2])).await;
    assert_eq!(part.status, StatusCode::OK, "{}", part.text);
    let cut = whole.json["days"][2]["date"].clone();
    assert_eq!(cut, json!(days[2]));
    let early: Vec<&Value> = whole.json["trades"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["sessionDate"].as_str().unwrap() <= cut.as_str().unwrap())
        .collect();
    let got: Vec<&Value> = part.json["trades"].as_array().unwrap().iter().collect();
    assert!(!early.is_empty());
    let facts = |t: &Value| {
        (
            t["symbol"].clone(),
            t["openedUtc"].clone(),
            t["closedUtc"].clone(),
            t["netCad"].clone(),
        )
    };
    assert_eq!(
        got.iter().map(|t| facts(t)).collect::<Vec<_>>(),
        early.iter().map(|t| facts(t)).collect::<Vec<_>>()
    );
    assert_eq!(
        part.json["days"],
        json!(whole.json["days"].as_array().unwrap()[..3])
    );

    // A run that starts on the third session reads the first two as history: the same as this file's own reading.
    let late = w.post(&request(&SYMBOLS, days[2], days[4])).await;
    assert_eq!(late.status, StatusCode::OK, "{}", late.text);
    let (plan, data) = direct(&w.market, &SYMBOLS, &days[2..], d("0.01"));
    let want = backtest::run(&plan, &BTreeMap::new(), &data).await.unwrap();
    let closed = want.trades.iter().filter(|t| t.closed.is_some()).count();
    assert_eq!(late.json["trades"].as_array().unwrap().len(), closed);
    assert_eq!(
        dec(&late.json["endingEquityCad"]),
        want.snapshots.last().unwrap().equity_cad.round_dp(2)
    );
}

#[tokio::test]
async fn the_half_spread_is_the_requests_and_costs_what_it_should() {
    let w = world().await;
    let days = run_dates();
    let mut body = request(&SYMBOLS, days[0], days[4]);
    let narrow = w.post(&body).await;
    body["halfSpread"] = json!("0.05");
    let wide = w.post(&body).await;
    assert_eq!(wide.status, StatusCode::OK, "{}", wide.text);
    assert_eq!(
        (&narrow.json["halfSpread"], &wide.json["halfSpread"]),
        (&json!("0.01"), &json!("0.05"))
    );
    let (plan, data) = direct(&w.market, &SYMBOLS, &days, d("0.05"));
    let want = backtest::run(&plan, &BTreeMap::new(), &data).await.unwrap();
    assert_eq!(
        dec(&wide.json["endingEquityCad"]),
        want.snapshots.last().unwrap().equity_cad.round_dp(2)
    );
    assert_ne!(wide.json["endingEquityCad"], narrow.json["endingEquityCad"]);
    assert!(
        wide.json["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("less and plus 0.05 USD")),
        "{}",
        wide.json["notes"]
    );
}

fn journal_trade(
    n: u128,
    env: Env,
    strategy: &str,
    version: i32,
    cad: &str,
    closed: DateTime<Utc>,
) -> StoredTrade {
    StoredTrade {
        trade_id: Uuid::from_u128(0xABCD_0000_0000_4000_8000_0000_0000_0000 + n),
        account_id: Uuid::from_u128(7),
        account_name: "An account".into(),
        env,
        bot_name: None,
        symbol: "AAPL".into(),
        currency: "USD".into(),
        strategy: Some(strategy.into()),
        strategy_version: Some(version),
        regime: None,
        opened_utc: closed - Duration::minutes(30),
        closed_utc: closed,
        max_qty: d("10"),
        avg_entry_price: d("100"),
        avg_exit_price: d("101"),
        gross_pnl: Some(d("10")),
        fees: d("1"),
        net_pnl: d("9"),
        trading_pnl_cad: Some(d(cad)),
        fx_rate_at_close: Some(d("1.4")),
        holding_minutes: Some(30),
        held_overnight: false,
        entry_reason: "Entry".into(),
        exit_reason: "TARGET".into(),
        exit_note: None,
        mae_pct: None,
        mfe_pct: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_comparison_is_each_strategy_version_in_the_backtest_virtual_and_paper() {
    let w = world().await;
    let at = |day: u32| session(date(10, day)).unwrap().1;
    {
        let mut m = w.b.0.lock().unwrap();
        m.trades = vec![
            journal_trade(1, Env::Virtual, "ORB", 1, "12.00", at(5)),
            journal_trade(2, Env::Virtual, "ORB", 1, "-4.50", at(7)),
            // Another version, another strategy and another environment's trades are not this version's.
            journal_trade(3, Env::Virtual, "ORB", 2, "1000.00", at(6)),
            journal_trade(4, Env::Virtual, "TREND_PULLBACK", 1, "2000.00", at(6)),
            journal_trade(5, Env::Paper, "ORB", 1, "30.25", at(8)),
            journal_trade(6, Env::Live, "ORB", 1, "4000.00", at(8)),
            journal_trade(7, Env::Paper, "VWAP_RECLAIM", 1, "-7.00", at(9)),
        ];
    }
    let days = run_dates();
    let a = w.post(&request(&["AAPL", "MSFT"], days[0], days[4])).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let c = a.json["comparison"].as_array().unwrap();
    assert_eq!(c.len(), 2, "one row for each strategy version run");
    let orb = &c[0];
    assert_eq!(
        (&orb["strategy"], &orb["version"]),
        (&json!("ORB"), &json!(1))
    );
    assert_eq!(orb["virtual"]["stats"]["totals"]["trades"], json!(2));
    assert_eq!(orb["virtual"]["stats"]["totals"]["netCad"], json!("7.50"));
    assert_eq!(
        (&orb["virtual"]["first"], &orb["virtual"]["last"]),
        (&json!("2026-10-05"), &json!("2026-10-07"))
    );
    assert_eq!(orb["paper"]["stats"]["totals"]["trades"], json!(1));
    assert_eq!(orb["paper"]["stats"]["totals"]["netCad"], json!("30.25"));
    let vwap = &c[1];
    assert_eq!(vwap["strategy"], json!("VWAP_RECLAIM"));
    assert_eq!(vwap["virtual"]["stats"]["totals"]["trades"], json!(0));
    assert_eq!(
        (&vwap["virtual"]["first"], &vwap["virtual"]["last"]),
        (&Value::Null, &Value::Null)
    );
    assert_eq!(vwap["paper"]["stats"]["totals"]["netCad"], json!("-7.00"));
    // The backtest's side is its own trades of that strategy, and the sides add up to the whole.
    let trades = a.json["trades"].as_array().unwrap();
    let of = |code: &str| {
        trades
            .iter()
            .filter(|t| t["strategy"] == json!(code))
            .count()
    };
    assert_eq!(
        orb["backtest"]["stats"]["totals"]["trades"],
        json!(of("ORB"))
    );
    assert_eq!(
        vwap["backtest"]["stats"]["totals"]["trades"],
        json!(of("VWAP_RECLAIM"))
    );
    assert_eq!(of("ORB") + of("VWAP_RECLAIM"), trades.len());
    assert!(
        of("ORB") > 0 && of("VWAP_RECLAIM") > 0,
        "both must trade for this test to mean anything"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_result_says_what_a_backtest_cannot_know() {
    let w = world().await;
    let days = run_dates();
    // NVDA loses its bars of the second session, and MSFT all of its daily bars but twenty.
    {
        let (open, close) = session(days[1]).unwrap();
        let mut m = w.b.0.lock().unwrap();
        m.bars.retain(|b| {
            let nvda_gap = b.instrument_id == id_of("NVDA")
                && b.interval == Interval::OneMinute
                && b.bar.start_utc >= open
                && b.bar.start_utc < close;
            !nvda_gap
        });
        let keep_from = midnight(before(days[0], 20)[0]);
        m.bars.retain(|b| {
            !(b.instrument_id == id_of("MSFT")
                && b.interval == Interval::OneDay
                && b.bar.start_utc < keep_from)
        });
    }
    let a = w.post(&request(&SYMBOLS, days[0], days[4])).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let stocks = a.json["stocks"].as_array().unwrap();
    assert_eq!(stocks[2]["symbol"], json!("NVDA"));
    assert_eq!(
        (&stocks[2]["bars"], &stocks[2]["missingSessions"]),
        (&json!(1560), &json!([days[1]]))
    );
    assert_eq!(
        (&stocks[1]["symbol"], &stocks[1]["dailyBars"]),
        (&json!("MSFT"), &json!(20))
    );
    let notes: Vec<&str> = a.json["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap())
        .collect();
    for part in [
        "AI is off",
        "made-up",
        "Survivorship: only stocks in today's stock list",
        "One USD.CAD rate, 1.4,",
        "automatic CAD to USD conversions",
        "NVDA has no 1-minute bars on 1 of the 5 sessions",
        "MSFT has 20 of the 60 daily bars",
    ] {
        assert!(
            notes.iter().any(|n| n.contains(part)),
            "no note with {part:?}: {notes:#?}"
        );
    }
    assert!(
        !notes.iter().any(|n| n.starts_with("AAPL has")),
        "{notes:#?}"
    );
    let open = a.json["openTrades"].as_u64().unwrap();
    assert_eq!(
        notes
            .iter()
            .any(|n| n.contains("still open after the last session")),
        open > 0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_that_cannot_run_is_refused_with_its_reason() {
    let w = world().await;
    let days = run_dates();
    let good = || request(&["AAPL"], days[0], days[4]);
    // A stock listed only in Toronto, in CAD: the platform trades US stocks.
    w.b.0
        .lock()
        .unwrap()
        .stocks
        .push(api::backend::StoredStock {
            stock: api::types::Stock {
                instrument_id: Uuid::from_u128(0xCAD),
                symbol: "SHOP".into(),
                exchange: "TSX".into(),
                currency: "CAD".into(),
                name: None,
            },
            sec_type: "STK".into(),
            active: true,
        });
    let today = api::review::session_date(Utc::now());
    let cases: Vec<(&str, Value, &str)> = vec![
        (
            "from after to",
            {
                let mut b = good();
                b["from"] = json!(days[4]);
                b["to"] = json!(days[0]);
                b
            },
            "is after to",
        ),
        (
            "today",
            {
                let mut b = good();
                b["to"] = json!(today);
                b["from"] = json!(today - Duration::days(3));
                b
            },
            "must be before today",
        ),
        (
            "a weekend",
            {
                let mut b = good();
                b["from"] = json!(date(11, 14));
                b["to"] = json!(date(11, 15));
                b
            },
            "no trading session",
        ),
        (
            "too many sessions",
            {
                let mut b = good();
                b["from"] = json!(date(8, 3));
                b
            },
            "at most 60 sessions, and 2026-08-03 to 2026-11-20 has 79",
        ),
        (
            "years",
            {
                let mut b = good();
                b["from"] = json!(NaiveDate::from_ymd_opt(1900, 1, 1).unwrap());
                b
            },
            "at most 60 sessions",
        ),
        (
            "small capital",
            {
                let mut b = good();
                b["startingCapitalCad"] = json!("999.99");
                b
            },
            "starting capital",
        ),
        (
            "huge capital",
            {
                let mut b = good();
                b["startingCapitalCad"] = json!("10000000.01");
                b
            },
            "starting capital",
        ),
        (
            "rate low",
            {
                let mut b = good();
                b["usdCad"] = json!("0.49");
                b
            },
            "USD.CAD",
        ),
        (
            "rate high",
            {
                let mut b = good();
                b["usdCad"] = json!("3.01");
                b
            },
            "USD.CAD",
        ),
        (
            "spread negative",
            {
                let mut b = good();
                b["halfSpread"] = json!("-0.01");
                b
            },
            "half spread",
        ),
        (
            "spread wide",
            {
                let mut b = good();
                b["halfSpread"] = json!("1.01");
                b
            },
            "half spread",
        ),
        (
            "no stocks",
            {
                let mut b = good();
                b["stocks"] = json!([]);
                b
            },
            "1 to 10 stocks",
        ),
        (
            "eleven stocks",
            {
                let mut b = good();
                b["stocks"] = (0..11)
                    .map(|i| json!({"symbol": format!("S{i}"), "strategy": "ORB"}))
                    .collect();
                b
            },
            "1 to 10 stocks",
        ),
        (
            "twice",
            {
                let mut b = good();
                b["stocks"] = json!([{"symbol": "AAPL", "strategy": "ORB"}, {"symbol": "aapl", "strategy": "ORB"}]);
                b
            },
            "AAPL is listed twice",
        ),
        (
            "bad symbol",
            {
                let mut b = good();
                b["stocks"][0]["symbol"] = json!("A B");
                b
            },
            "not a stock symbol",
        ),
        (
            "unknown strategy",
            {
                let mut b = good();
                b["stocks"][0]["strategy"] = json!("MARTINGALE");
                b
            },
            "not a strategy that trades. Choose one of ORB, VWAP_RECLAIM, TREND_PULLBACK, BREAKOUT_SWING.",
        ),
        (
            "no trade",
            {
                let mut b = good();
                b["stocks"][0]["strategy"] = json!("NO_TRADE");
                b
            },
            "not a strategy that trades",
        ),
        (
            "unknown parameter",
            {
                let mut b = good();
                b["stocks"][0]["params"] = json!({"leverage": "5"});
                b
            },
            "ORB has no parameter \"leverage\"",
        ),
        (
            "out of range",
            {
                let mut b = good();
                b["stocks"][0]["params"] = json!({"range_minutes": "500"});
                b
            },
            "range_minutes = 500 is outside ORB's range",
        ),
        (
            "listed in CAD only",
            {
                let mut b = good();
                b["stocks"][0]["symbol"] = json!("SHOP");
                b
            },
            "SHOP isn't a US stock in the stock list",
        ),
        (
            "not listed",
            {
                let mut b = good();
                b["stocks"][0]["symbol"] = json!("TSLA");
                b
            },
            "TSLA isn't a US stock in the stock list",
        ),
        (
            "no bars",
            {
                let mut b = good();
                b["from"] = json!(date(9, 14));
                b["to"] = json!(date(9, 18));
                b
            },
            "No stock has stored 1-minute bars from 2026-09-14 to 2026-09-18",
        ),
    ];
    for (name, body, part) in cases {
        let a = w.post(&body).await;
        assert!(
            a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
            "{name}: {} {}",
            a.status,
            a.text
        );
        let detail = a.json["detail"].as_str().unwrap_or("");
        assert!(detail.contains(part), "{name}: {detail}");
        assert!(!a.json["fields"].as_array().unwrap().is_empty(), "{name}");
    }
    // A body that isn't the request's shape, and an unknown field.
    let a = w.post(&json!({"from": "yesterday"})).await;
    assert!(
        a.status.is_client_error() && a.code() == "VALIDATION",
        "{}",
        a.text
    );
    let mut b = good();
    b["leverage"] = json!(3);
    let a = w.post(&b).await;
    assert!(
        a.status.is_client_error() && a.code() == "VALIDATION",
        "{}",
        a.text
    );
    // Lower case and spaces are yours to type.
    let mut b = good();
    b["stocks"][0]["symbol"] = json!(" aapl ");
    b["stocks"][0]["strategy"] = json!("orb");
    let a = w.post(&b).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    assert_eq!(a.json["stocks"][0]["symbol"], json!("AAPL"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backtest_needs_a_session_and_the_browsers_own_page_and_changes_nothing() {
    let w = world().await;
    let days = run_dates();
    let body = request(&["AAPL"], days[0], days[1]).to_string();
    let a = send(&w.app, browser("POST", "/api/v1/backtests", None, &body)).await;
    assert!(
        a.is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
        "{}",
        a.text
    );
    let a = send(
        &w.app,
        req(
            "POST",
            "/api/v1/backtests",
            HOST,
            Some("https://evil.example"),
            Some("cross-site"),
            Some(&w.cookie),
            &body,
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::FORBIDDEN, "{}", a.text);
    let before = {
        let m = w.b.0.lock().unwrap();
        (m.trades.len(), m.bars.len(), m.audit.len())
    };
    let a = send(
        &w.app,
        browser("POST", "/api/v1/backtests", Some(&w.cookie), &body),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let after = {
        let m = w.b.0.lock().unwrap();
        (m.trades.len(), m.bars.len(), m.audit.len())
    };
    assert_eq!(before, after, "a backtest reads and writes nothing");
}

#[tokio::test]
async fn the_choices_are_the_strategies_that_trade_with_their_ranges() {
    let w = world().await;
    let a = send(
        &w.app,
        browser("GET", "/api/v1/backtests/strategies", None, ""),
    )
    .await;
    assert!(
        a.is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
        "{}",
        a.text
    );
    let a = send(
        &w.app,
        browser("GET", "/api/v1/backtests/strategies", Some(&w.cookie), ""),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    let list = a.json["strategies"].as_array().unwrap();
    let codes: Vec<&str> = list.iter().map(|s| s["code"].as_str().unwrap()).collect();
    assert_eq!(
        codes,
        ["ORB", "VWAP_RECLAIM", "TREND_PULLBACK", "BREAKOUT_SWING"],
        "NO_TRADE trades nothing"
    );
    assert_eq!(
        (
            &a.json["maxStocks"],
            &a.json["maxSessions"],
            &a.json["defaultHalfSpread"]
        ),
        (&json!(10), &json!(60), &json!("0.01"))
    );
    // Every range is the catalogue's own, and a value the list allows is one the run accepts.
    let named: Vec<String> = list
        .iter()
        .map(|s| format!("{} v{}", s["code"].as_str().unwrap(), s["version"]))
        .collect();
    assert_eq!(
        named,
        [
            "ORB v1",
            "VWAP_RECLAIM v1",
            "TREND_PULLBACK v1",
            "BREAKOUT_SWING v1"
        ],
        "Trend Pullback's second version asks for the day's ranking, which a backtest doesn't have"
    );
    let catalogue = strategy::catalogue();
    for s in list {
        let info = catalogue
            .iter()
            .find(|i| i.code == s["code"] && json!(i.version) == s["version"])
            .unwrap();
        let params = s["params"].as_array().unwrap();
        assert_eq!(params.len(), info.envelope.len());
        for (p, range) in params.iter().zip(&info.envelope) {
            assert_eq!(p["name"], json!(range.name));
            assert_eq!(
                (
                    dec(&p["min"]),
                    dec(&p["max"]),
                    dec(&p["step"]),
                    dec(&p["default"])
                ),
                (range.min, range.max, range.step, range.default)
            );
            assert_eq!(p["zeroMeansOff"], json!(range.zero_means_off));
        }
    }
}
