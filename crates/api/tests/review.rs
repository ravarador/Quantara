//! B42's journal and review screens (JRN-1 to JRN-4) through the API, on the in-memory backend: criterion 10, the
//! review's totals equal the journal's for every filter, and the export's equal both; New York session dates on both
//! sides of midnight and of the clock changes; each environment sees only its own trades; and every refusal.

mod common;
use api::Api;
use api::backend::{MemoryBackend, StoredDay, StoredTrade};
use api::types::Env;
use axum::Router;
use axum::http::{StatusCode, header};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use chrono_tz::America::New_York;
use common::*;
use rust_decimal::{Decimal, RoundingStrategy};
use serde_json::Value;
use std::str::FromStr;
use uuid::Uuid;

const VA: u128 = 0x1111_1111_1111_4111_8111_1111_1111_1111;
const VB: u128 = 0x1111_1111_1111_4111_8111_1111_1111_2222;
const P: u128 = 0x2222_2222_2222_4222_8222_2222_2222_2222;
const L: u128 = 0x3333_3333_3333_4333_8333_3333_3333_3333;

fn d(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn utc(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

fn date(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
}

/// A small generator, so the trades vary without a dependency.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

const SYMBOLS: [(&str, &str); 4] = [
    ("AAPL", "USD"),
    ("MSFT", "USD"),
    ("NVDA", "USD"),
    ("SHOP", "CAD"),
];
const STRATEGIES: [(Option<&str>, Option<i32>); 5] = [
    (Some("ORB"), Some(1)),
    (Some("ORB"), Some(2)),
    (Some("VWAP_RECLAIM"), Some(1)),
    (Some("BREAKOUT_SWING"), Some(1)),
    (None, None),
];
const REGIMES: [Option<&str>; 4] = [Some("TREND_UP"), Some("RANGE"), Some("HIGH_VOL"), None];

fn trade(
    n: u128,
    env: Env,
    account: u128,
    closed: DateTime<Utc>,
    cad: Option<Decimal>,
) -> StoredTrade {
    StoredTrade {
        trade_id: Uuid::from_u128(0xABCD_0000_0000_4000_8000_0000_0000_0000 + n),
        account_id: Uuid::from_u128(account),
        account_name: match account {
            VA => "Virtual A".into(),
            VB => "Virtual B".into(),
            P => "Paper".into(),
            _ => "Live".into(),
        },
        env,
        bot_name: Some("Bot 1".into()),
        symbol: "AAPL".into(),
        currency: "USD".into(),
        strategy: Some("ORB".into()),
        strategy_version: Some(1),
        regime: Some("TREND_UP".into()),
        opened_utc: closed - Duration::minutes(45),
        closed_utc: closed,
        max_qty: d("10"),
        avg_entry_price: d("231.45"),
        avg_exit_price: d("233.10"),
        gross_pnl: Some(d("16.5")),
        fees: d("2.0712"),
        net_pnl: d("14.4288"),
        trading_pnl_cad: cad,
        fx_rate_at_close: Some(d("1.39871234")),
        holding_minutes: Some(45),
        held_overnight: false,
        entry_reason: "Opening range breakout".into(),
        exit_reason: "TARGET".into(),
        exit_note: None,
        mae_pct: Some(d("-0.4100")),
        mfe_pct: Some(d("0.9300")),
    }
}

/// Trades on purpose at the edges: a New York midnight in winter and in summer, the day the clocks went back, a USD
/// trade with no CAD result, a CAD stock with none recorded, halves of a cent, and ties in closing time.
fn edge_trades() -> Vec<StoredTrade> {
    let mut v = vec![
        // 23:59:59.999 on 27 Nov in New York, then midnight starting the 28th
        trade(
            1,
            Env::Virtual,
            VA,
            utc("2026-11-28T04:59:59.999Z"),
            Some(d("10.005")),
        ),
        trade(
            2,
            Env::Virtual,
            VA,
            utc("2026-11-28T05:00:00Z"),
            Some(d("-10.005")),
        ),
        // 23:59:59.999 on 29 Oct, summer time
        trade(
            3,
            Env::Virtual,
            VB,
            utc("2026-10-30T03:59:59.999Z"),
            Some(d("0.004")),
        ),
        trade(
            4,
            Env::Virtual,
            VB,
            utc("2026-10-30T04:00:00Z"),
            Some(d("-0.005")),
        ),
        // 1 Nov: 01:30 in New York happens twice; this is the first, summer time
        trade(
            5,
            Env::Virtual,
            VA,
            utc("2026-11-01T05:30:00Z"),
            Some(d("7.77")),
        ),
        // no CAD result: a USD trade with no closing rate
        trade(6, Env::Virtual, VA, utc("2026-11-20T15:00:00Z"), None),
        // a CAD stock with no trading P&L recorded counts its own net P&L
        trade(7, Env::Virtual, VB, utc("2026-11-20T15:00:00Z"), None),
        // a tie in closing time with trade 6 and 7, and a flat trade
        trade(
            8,
            Env::Virtual,
            VA,
            utc("2026-11-20T15:00:00Z"),
            Some(d("0")),
        ),
    ];
    v[5].fx_rate_at_close = None;
    v[6].symbol = "SHOP".into();
    v[6].currency = "CAD".into();
    v[6].fx_rate_at_close = None;
    v[6].net_pnl = d("-3.333");
    v[4].held_overnight = true;
    v[4].opened_utc = utc("2026-10-30T13:45:00Z");
    v[4].holding_minutes = Some(3 * 24 * 60);
    v
}

/// The edges, and 160 more across Virtual's two accounts, Paper and Live, from 26 Oct to 28 Nov 2026.
fn all_trades() -> Vec<StoredTrade> {
    let mut v = edge_trades();
    let mut r = Lcg(42);
    let start = utc("2026-10-26T13:30:00Z");
    for n in 100..260 {
        let (env, account) = match r.next(10) {
            0..=5 => (Env::Virtual, if r.next(2) == 0 { VA } else { VB }),
            6 | 7 => (Env::Paper, P),
            _ => (Env::Live, L),
        };
        let closed = start
            + Duration::minutes(i64::try_from(r.next(33 * 24 * 60)).unwrap())
            + Duration::milliseconds(i64::try_from(r.next(1000)).unwrap());
        let cents = i64::try_from(r.next(20_001)).unwrap() - 9_000;
        let tail = i64::try_from(r.next(100)).unwrap();
        let cad = Decimal::new(cents * 100 + tail, 4);
        let mut t = trade(n, env, account, closed, Some(cad));
        let (sym, cur) = SYMBOLS[usize::try_from(r.next(4)).unwrap()];
        t.symbol = sym.into();
        t.currency = cur.into();
        if cur == "CAD" {
            t.fx_rate_at_close = None;
        }
        let (code, version) = STRATEGIES[usize::try_from(r.next(5)).unwrap()];
        t.strategy = code.map(str::to_string);
        t.strategy_version = version;
        t.regime = REGIMES[usize::try_from(r.next(4)).unwrap()].map(str::to_string);
        t.held_overnight = r.next(4) == 0;
        let minutes = if t.held_overnight {
            900 + r.next(5000)
        } else {
            5 + r.next(380)
        };
        t.holding_minutes = Some(i32::try_from(minutes).unwrap());
        t.opened_utc = closed - Duration::minutes(i64::try_from(minutes).unwrap());
        t.fees = Decimal::new(i64::try_from(100 + r.next(900)).unwrap(), 2);
        v.push(t);
    }
    v
}

fn days() -> Vec<StoredDay> {
    let mut v = Vec::new();
    for (i, day) in ["2026-11-24", "2026-11-25", "2026-11-26", "2026-11-27"]
        .iter()
        .enumerate()
    {
        let i = i64::try_from(i).unwrap();
        for (account, env, name) in [
            (VA, Env::Virtual, "Virtual A"),
            (VB, Env::Virtual, "Virtual B"),
            (P, Env::Paper, "Paper"),
        ] {
            v.push(StoredDay {
                account_id: Uuid::from_u128(account),
                account_name: name.into(),
                env,
                as_of: date(day),
                equity_cad: Decimal::new(2_500_000_000 + i * 1_234_567, 5),
                realized_trading_pnl_cad: Decimal::new(12_345 - i * 10_000, 4),
                unrealized_pnl_cad: d("-1.2350"),
                fx_pnl_cad: Decimal::new(-505 + i, 4),
                fees_cad: d("3.5000"),
                high_water_mark_cad: d("25100.0000"),
                drawdown_pct: d("0.4050"),
                open_positions: 1,
                trades_closed: 2,
            });
        }
    }
    v
}

struct World {
    st: Api<MemoryBackend>,
    b: MemoryBackend,
    app: Router,
    cookie: String,
}

impl World {
    async fn new(trades: Vec<StoredTrade>) -> World {
        let (st, b) = setup();
        {
            let mut m = b.0.lock().unwrap();
            m.trades = trades;
            m.days = days();
        }
        let app = app(&st);
        let cookie = signed_in(&app).await;
        World { st, b, app, cookie }
    }

    /// Each request goes to a router of its own, with the same backend and sessions: the API takes 20 requests a
    /// second (Doc 4, 4.8), and this test sends thousands.
    async fn get(&self, uri: &str) -> Answer {
        let mut fresh = Api::new(self.b.clone(), config());
        fresh.sessions = self.st.sessions.clone();
        send(&app(&fresh), browser("GET", uri, Some(&self.cookie), "")).await
    }

    async fn ok(&self, uri: &str) -> Answer {
        let a = self.get(uri).await;
        assert_eq!(a.status, StatusCode::OK, "{uri}: {}", a.text);
        a
    }
}

fn dec(v: &Value) -> Decimal {
    d(v.as_str()
        .unwrap_or_else(|| panic!("a decimal string, not {v}")))
}

fn count(v: &Value) -> u64 {
    v.as_u64().unwrap_or_else(|| panic!("a count, not {v}"))
}

/// The trades a filter should keep, worked out here from the definitions rather than by the API's code: closed
/// trades of `env` whose close falls on a New York date from `from` to `to`, of the strategy's every version and
/// the symbol, ordered by close and then id.
fn expected(
    all: &[StoredTrade],
    env: Env,
    from: Option<&str>,
    to: Option<&str>,
    strategy: Option<&str>,
    symbol: Option<&str>,
) -> Vec<String> {
    let mut v: Vec<&StoredTrade> = all
        .iter()
        .filter(|t| {
            let day = t.closed_utc.with_timezone(&New_York).date_naive();
            t.env == env
                && from.is_none_or(|f| day >= date(f))
                && to.is_none_or(|x| day <= date(x))
                && strategy
                    .is_none_or(|s| t.strategy.as_deref() == Some(s.to_ascii_uppercase().as_str()))
                && symbol.is_none_or(|s| t.symbol == s.to_ascii_uppercase())
        })
        .collect();
    v.sort_by_key(|t| (t.closed_utc, t.trade_id));
    v.into_iter().map(|t| t.trade_id.to_string()).collect()
}

/// The CSV's data rows as fields, the byte-order mark and header row checked and dropped.
fn csv_rows(text: &str) -> Vec<Vec<String>> {
    let body = text.strip_prefix('\u{feff}').expect("a byte-order mark");
    let mut rows = Vec::new();
    let (mut row, mut field, mut quoted, mut chars) =
        (Vec::new(), String::new(), false, body.chars().peekable());
    while let Some(c) = chars.next() {
        match (c, quoted) {
            ('"', true) if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            ('"', _) => quoted = !quoted,
            (',', false) => row.push(std::mem::take(&mut field)),
            ('\r', false) => {
                assert_eq!(chars.next(), Some('\n'), "CRLF line ends");
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            _ => field.push(c),
        }
    }
    assert!(
        field.is_empty() && row.is_empty(),
        "the last line ends with CRLF"
    );
    let header = rows.remove(0);
    assert_eq!(header, api::review::CSV_COLUMNS);
    rows
}

fn column(name: &str) -> usize {
    api::review::CSV_COLUMNS
        .iter()
        .position(|c| *c == name)
        .unwrap()
}

/// Criterion 10 for one set of filters: the journal's totals add up its rows, the review's totals equal the
/// journal's for each grouping, its groups and days add up to them, and the export holds the same trades with the
/// same totals.
async fn check_filters(
    w: &World,
    all: &[StoredTrade],
    env: Env,
    filters: [Option<&str>; 4],
) -> u64 {
    let [from, to, strategy, symbol] = filters;
    let mut query = Vec::new();
    for (name, v) in ["from", "to", "strategy", "symbol"].iter().zip(filters) {
        if let Some(v) = v {
            query.push(format!("{name}={v}"));
        }
    }
    let path = env.as_path();
    let q = query.join("&");
    let j = w.ok(&format!("/api/v1/env/{path}/trades?{q}")).await.json;
    let rows = j["trades"].as_array().unwrap();
    let ids: Vec<String> = rows
        .iter()
        .map(|r| r["tradeId"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        ids,
        expected(all, env, from, to, strategy, symbol),
        "{path}?{q}"
    );
    let totals = &j["totals"];
    assert_eq!(
        count(&totals["trades"]),
        u64::try_from(rows.len()).unwrap(),
        "{q}"
    );
    let priced: Vec<Decimal> = rows
        .iter()
        .filter(|r| !r["netCad"].is_null())
        .map(|r| dec(&r["netCad"]))
        .collect();
    assert_eq!(
        dec(&totals["netCad"]),
        priced.iter().sum::<Decimal>(),
        "{q}"
    );
    assert_eq!(dec(&totals["netCad"]).scale(), 2);
    let fees: Decimal = rows
        .iter()
        .filter(|r| !r["feesCad"].is_null())
        .map(|r| dec(&r["feesCad"]))
        .sum();
    assert_eq!(dec(&totals["feesCad"]), fees, "{q}");
    assert_eq!(
        count(&totals["wins"]),
        u64::try_from(
            priced
                .iter()
                .filter(|n| n.is_sign_positive() && !n.is_zero())
                .count()
        )
        .unwrap()
    );
    assert_eq!(
        count(&totals["losses"]),
        u64::try_from(
            priced
                .iter()
                .filter(|n| n.is_sign_negative() && !n.is_zero())
                .count()
        )
        .unwrap()
    );
    assert_eq!(
        count(&totals["withoutCad"]),
        u64::try_from(rows.len() - priced.len()).unwrap()
    );
    assert!(
        rows.iter().all(|r| r["simulated"] == (env == Env::Virtual)),
        "criterion 8's label"
    );

    for by in ["strategy", "stock", "regime", "weekday", "overnight"] {
        let r = w
            .ok(&format!("/api/v1/env/{path}/performance?{q}&groupBy={by}"))
            .await
            .json;
        assert_eq!(
            r["total"]["totals"], *totals,
            "criterion 10: {path} {q} by {by}"
        );
        assert_eq!(r["filters"], j["filters"]);
        assert_eq!(r["groupBy"], by);
        let groups = r["groups"].as_array().unwrap();
        let sum = |key: &str| {
            groups
                .iter()
                .map(|g| dec(&g["stats"]["totals"][key]))
                .sum::<Decimal>()
        };
        let n = |key: &str| {
            groups
                .iter()
                .map(|g| count(&g["stats"]["totals"][key]))
                .sum::<u64>()
        };
        assert_eq!(sum("netCad"), dec(&totals["netCad"]), "{q} by {by}");
        assert_eq!(sum("feesCad"), dec(&totals["feesCad"]), "{q} by {by}");
        for key in ["trades", "wins", "losses", "withoutCad"] {
            assert_eq!(n(key), count(&totals[key]), "{q} by {by}: {key}");
        }
        let daily = r["daily"].as_array().unwrap();
        assert_eq!(
            daily.iter().map(|x| dec(&x["netCad"])).sum::<Decimal>(),
            dec(&totals["netCad"])
        );
        assert_eq!(
            daily.iter().map(|x| count(&x["trades"])).sum::<u64>(),
            count(&totals["trades"])
        );
    }

    let a = w.ok(&format!("/api/v1/env/{path}/trades.csv?{q}")).await;
    let csv = csv_rows(&a.text);
    assert_eq!(
        csv.iter().map(|r| r[0].clone()).collect::<Vec<_>>(),
        ids,
        "the export's trades: {q}"
    );
    let sum = |name: &str| {
        csv.iter()
            .map(|r| &r[column(name)])
            .filter(|v| !v.is_empty())
            .map(|v| d(v))
            .sum::<Decimal>()
    };
    assert_eq!(
        sum("Net P&L (CAD)"),
        dec(&totals["netCad"]),
        "the export's total: {q}"
    );
    assert_eq!(sum("Fees (CAD)"), dec(&totals["feesCad"]), "{q}");
    count(&totals["trades"])
}

#[tokio::test]
async fn review_totals_equal_journal_totals_for_every_filter() {
    let all = all_trades();
    let w = World::new(all.clone()).await;
    let froms = [
        None,
        Some("2026-10-29"),
        Some("2026-11-01"),
        Some("2026-11-27"),
    ];
    let tos = [
        None,
        Some("2026-10-29"),
        Some("2026-11-20"),
        Some("2026-11-27"),
    ];
    let strategies = [
        None,
        Some("ORB"),
        Some("vwap_reclaim"),
        Some("BREAKOUT_SWING"),
        Some("NO_SUCH"),
    ];
    let symbols = [
        None,
        Some("AAPL"),
        Some("shop"),
        Some("MSFT"),
        Some("NVDA"),
        Some("ZZZ"),
    ];
    let (mut combos, mut seen) = (0, 0);
    for env in Env::ALL {
        for from in froms {
            for to in tos {
                if let (Some(f), Some(t)) = (from, to)
                    && f > t
                {
                    continue;
                }
                for strategy in strategies {
                    for symbol in symbols {
                        seen += check_filters(&w, &all, env, [from, to, strategy, symbol]).await;
                        combos += 1;
                    }
                }
            }
        }
    }
    assert_eq!(
        combos,
        3 * 13 * 5 * 6,
        "every filter, alone and with the others"
    );
    assert!(
        seen > 2_000,
        "not vacuous: {seen} trades counted across the filters"
    );
}

#[tokio::test]
async fn session_dates_are_new_yorks_on_both_sides_of_midnight_and_the_clock_change() {
    let w = World::new(edge_trades()).await;
    let ids = |j: &Value| -> Vec<u128> {
        j["trades"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                Uuid::parse_str(t["tradeId"].as_str().unwrap())
                    .unwrap()
                    .as_u128()
                    & 0xFF
            })
            .collect()
    };
    let j = w
        .ok("/api/v1/env/virtual/trades?from=2026-11-27&to=2026-11-27")
        .await
        .json;
    assert_eq!(
        ids(&j),
        [1],
        "23:59:59.999 is still the 27th; midnight is the 28th"
    );
    assert_eq!(j["trades"][0]["sessionDate"], "2026-11-27");
    let j = w
        .ok("/api/v1/env/virtual/trades?from=2026-11-28")
        .await
        .json;
    assert_eq!(ids(&j), [2]);
    let j = w.ok("/api/v1/env/virtual/trades?to=2026-10-29").await.json;
    assert_eq!(ids(&j), [3], "summer time: UTC-4");
    let j = w
        .ok("/api/v1/env/virtual/trades?from=2026-11-01&to=2026-11-01")
        .await
        .json;
    assert_eq!(ids(&j), [5], "the day the clocks went back");
    // the tie at 15:00 on the 20th comes out in id order, from either backend
    let j = w
        .ok("/api/v1/env/virtual/trades?from=2026-11-20&to=2026-11-20")
        .await
        .json;
    assert_eq!(ids(&j), [6, 7, 8]);
    let t = &j["trades"];
    assert_eq!(
        (t[0]["netCad"].clone(), t[0]["feesCad"].clone()),
        (Value::Null, Value::Null),
        "no closing rate"
    );
    assert_eq!(
        (t[1]["netCad"].as_str(), t[1]["feesCad"].as_str()),
        (Some("-3.33"), Some("2.07")),
        "a CAD stock"
    );
    assert_eq!(
        j["totals"],
        serde_json::json!({"trades": 3, "withoutCad": 1, "wins": 0, "losses": 1, "netCad": "-3.33", "feesCad": "4.97"})
    );
    // halves of a cent round away from zero, per trade, before they are added
    let j = w
        .ok("/api/v1/env/virtual/trades?from=2026-11-27")
        .await
        .json;
    assert_eq!(j["trades"][0]["netCad"], "10.01");
    assert_eq!(j["trades"][1]["netCad"], "-10.01");
    assert_eq!(j["totals"]["netCad"], "0.00");
    let j = w.ok("/api/v1/env/virtual/trades?to=2026-10-30").await.json;
    assert_eq!(j["trades"][0]["netCad"], "0.00");
    assert_eq!(j["trades"][1]["netCad"], "-0.01");
}

#[tokio::test]
async fn a_trade_row_shows_the_journal_and_its_labels() {
    let w = World::new(edge_trades()).await;
    let j = w
        .ok("/api/v1/env/virtual/trades?from=2026-11-27&to=2026-11-27")
        .await
        .json;
    let t = &j["trades"][0];
    assert_eq!(t["accountName"], "Virtual A");
    assert_eq!(t["botName"], "Bot 1");
    assert_eq!(t["symbol"], "AAPL");
    assert_eq!(
        (t["strategy"].as_str(), t["strategyVersion"].as_u64()),
        (Some("ORB"), Some(1))
    );
    assert_eq!(t["regime"], "TREND_UP");
    assert_eq!(t["openedUtc"], "2026-11-28T04:14:59.999Z");
    assert_eq!(t["closedUtc"], "2026-11-28T04:59:59.999Z");
    assert_eq!(t["qty"], "10");
    assert_eq!(
        (t["avgEntryPrice"].as_str(), t["avgExitPrice"].as_str()),
        (Some("231.45"), Some("233.1"))
    );
    assert_eq!(
        (
            t["grossPnl"].as_str(),
            t["fees"].as_str(),
            t["netPnl"].as_str()
        ),
        (Some("16.50"), Some("2.07"), Some("14.43"))
    );
    assert_eq!(t["fxRateAtClose"], "1.39871234");
    assert_eq!(
        t["feesCad"], "2.90",
        "2.0712 USD at 1.39871234 is 2.8970..."
    );
    assert_eq!(t["holdingMinutes"], 45);
    assert_eq!(t["heldOvernight"], false);
    assert_eq!(
        (t["entryReason"].as_str(), t["exitReason"].as_str()),
        (Some("Opening range breakout"), Some("TARGET"))
    );
    assert_eq!(
        (t["maePct"].as_str(), t["mfePct"].as_str()),
        (Some("-0.41"), Some("0.93"))
    );
    assert_eq!(
        t["simulated"], true,
        "Virtual's trades are labelled simulated (criterion 8)"
    );
    assert_eq!(
        j["filters"],
        serde_json::json!({"from": "2026-11-27", "to": "2026-11-27", "strategy": null, "symbol": null})
    );
    let w = World::new(all_trades()).await;
    let p = w.ok("/api/v1/env/paper/trades").await.json;
    assert!(
        p["trades"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["simulated"] == false && t["accountName"] == "Paper")
    );
    let l = w.ok("/api/v1/env/live/trades").await.json;
    assert!(
        l["trades"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["accountName"] == "Live")
    );
    // each environment sees only its own: the three journals hold every trade exactly once
    let v = w.ok("/api/v1/env/virtual/trades").await.json;
    let n = |j: &Value| j["trades"].as_array().unwrap().len();
    assert_eq!(n(&v) + n(&p) + n(&l), all_trades().len());
}

#[tokio::test]
async fn the_review_groups_and_figures() {
    let w = World::new(edge_trades()).await;
    let r = w.ok("/api/v1/env/virtual/performance").await.json;
    assert_eq!(r["groupBy"], "strategy", "by strategy unless asked");
    let total = &r["total"];
    // results 10.01, -10.01, 0.00, -0.01, 7.77, none, -3.33, 0.00; fees 2.90 for each USD trade with a rate, 2.07 for
    // the CAD stock
    assert_eq!(
        total["totals"],
        serde_json::json!({"trades": 8, "withoutCad": 1, "wins": 2, "losses": 3, "netCad": "4.43", "feesCad": "19.47"})
    );
    assert_eq!(total["winRatePct"], "28.6", "2 of the 7 with a CAD result");
    assert_eq!(
        (
            total["grossWinCad"].as_str(),
            total["grossLossCad"].as_str()
        ),
        (Some("17.78"), Some("-13.35"))
    );
    assert_eq!(
        (total["avgWinCad"].as_str(), total["avgLossCad"].as_str()),
        (Some("8.89"), Some("-4.45"))
    );
    assert_eq!(total["profitFactor"], "1.33");
    assert_eq!(total["expectancyCad"], "0.63");
    // in close order: 0.00, -0.01, 7.77, (none), -3.33, 0.00, 10.01, -10.01; from the high of 14.44 to 4.43
    assert_eq!(total["maxDrawdownCad"], "10.01");
    assert_eq!(total["overnight"], 1);
    assert_eq!(
        total["avgHoldingMinutes"], 579,
        "(7 x 45 + 4320) / 8 = 579.375"
    );
    let groups = r["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(
        (
            groups[0]["key"].as_str(),
            groups[0]["label"].as_str(),
            groups[0]["filter"].as_str()
        ),
        (Some("ORB v1"), Some("ORB v1"), Some("ORB"))
    );

    let r = w
        .ok("/api/v1/env/virtual/performance?groupBy=stock")
        .await
        .json;
    let labels: Vec<&str> = r["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["AAPL", "SHOP"]);
    assert_eq!(r["groups"][1]["filter"], "SHOP");
    let r = w
        .ok("/api/v1/env/virtual/performance?groupBy=overnight")
        .await
        .json;
    let g: Vec<(&str, u64)> = r["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["label"].as_str().unwrap(),
                count(&g["stats"]["totals"]["trades"]),
            )
        })
        .collect();
    assert_eq!(g, [("Intraday", 7), ("Held overnight", 1)]);
    assert_eq!(r["groups"][1]["filter"], Value::Null);
    let r = w
        .ok("/api/v1/env/virtual/performance?groupBy=weekday")
        .await
        .json;
    let g: Vec<(&str, &str)> = r["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| (g["key"].as_str().unwrap(), g["label"].as_str().unwrap()))
        .collect();
    // entries in New York: Thu 29 Oct at 23:15 (two), Fri 30 Oct (the overnight one), Fri 20 Nov (three) and Fri 27
    // Nov at 23:15 (two, one of which closed on Saturday the 28th)
    assert_eq!(
        g,
        [("4", "Entered on Thursday"), ("5", "Entered on Friday")]
    );
    let r = w
        .ok("/api/v1/env/virtual/performance?groupBy=regime")
        .await
        .json;
    assert_eq!(r["groups"][0]["label"], "TREND_UP");
    let days: Vec<(&str, u64)> = r["daily"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (x["date"].as_str().unwrap(), count(&x["trades"])))
        .collect();
    assert_eq!(
        days,
        [
            ("2026-10-29", 1),
            ("2026-10-30", 1),
            ("2026-11-01", 1),
            ("2026-11-20", 3),
            ("2026-11-27", 1),
            ("2026-11-28", 1)
        ]
    );

    // No trades: zero totals, and the figures that need a trade are null.
    let r = w.ok("/api/v1/env/live/performance").await.json;
    assert_eq!(r["total"]["totals"]["netCad"], "0.00");
    assert_eq!(r["total"]["winRatePct"], Value::Null);
    assert_eq!(r["total"]["profitFactor"], Value::Null);
    assert_eq!(r["groups"], serde_json::json!([]));
}

#[tokio::test]
async fn the_equity_curve_is_each_accounts_days_in_cad() {
    let w = World::new(Vec::new()).await;
    let e = w
        .ok("/api/v1/env/virtual/equity-curve?from=2026-11-25&to=2026-11-26")
        .await
        .json;
    assert_eq!(e["simulated"], true);
    assert_eq!(
        (e["from"].as_str(), e["to"].as_str()),
        (Some("2026-11-25"), Some("2026-11-26"))
    );
    let accounts = e["accounts"].as_array().unwrap();
    let names: Vec<&str> = accounts
        .iter()
        .map(|a| a["accountName"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["Virtual A", "Virtual B"],
        "Paper's days aren't Virtual's"
    );
    let days = accounts[0]["days"].as_array().unwrap();
    assert_eq!(
        days.iter()
            .map(|x| x["date"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["2026-11-25", "2026-11-26"]
    );
    let x = &days[0];
    assert_eq!(x["equityCad"], "25012.35", "25012.34567 to the cent");
    assert_eq!(x["tradingPnlCad"], "0.23");
    assert_eq!(
        x["unrealizedPnlCad"], "-1.24",
        "-1.235 rounds away from zero"
    );
    assert_eq!(x["fxPnlCad"], "-0.05");
    assert_eq!(
        (x["feesCad"].as_str(), x["highWaterMarkCad"].as_str()),
        (Some("3.50"), Some("25100.00"))
    );
    assert_eq!(x["drawdownPct"], "0.41");
    assert_eq!(
        (x["openPositions"].as_u64(), x["tradesClosed"].as_u64()),
        (Some(1), Some(2))
    );
    let p = w.ok("/api/v1/env/paper/equity-curve").await.json;
    assert_eq!(p["simulated"], false);
    assert_eq!(
        p["accounts"][0]["days"].as_array().unwrap().len(),
        4,
        "no dates: every day"
    );
    let l = w.ok("/api/v1/env/live/equity-curve").await.json;
    assert_eq!(l["accounts"], serde_json::json!([]));
    // the strategy and symbol filters don't apply to the whole account's equity, and aren't checked here
    w.ok("/api/v1/env/virtual/equity-curve?strategy=ORB").await;
}

#[tokio::test]
async fn the_export_is_a_csv_named_for_its_dates_with_formulas_defused() {
    let mut trades = edge_trades();
    trades[0].exit_note = Some("=cmd|' /C calc'!A0".into());
    trades[0].entry_reason = "Range, then \"break\"".into();
    let w = World::new(trades).await;
    let a = w
        .ok("/api/v1/env/virtual/trades.csv?from=2026-11-01&to=2026-11-27")
        .await;
    assert_eq!(a.headers[header::CONTENT_TYPE], "text/csv; charset=utf-8");
    assert_eq!(
        a.headers[header::CONTENT_DISPOSITION],
        "attachment; filename=\"trades-virtual-2026-11-01-to-2026-11-27.csv\""
    );
    let rows = csv_rows(&a.text);
    assert_eq!(rows.len(), 5);
    let last = rows.last().unwrap();
    assert_eq!(
        last[column("Exit note")],
        "'=cmd|' /C calc'!A0",
        "a spreadsheet won't run it"
    );
    assert_eq!(last[column("Entry reason")], "Range, then \"break\"");
    assert_eq!(last[column("Environment")], "VIRTUAL");
    assert_eq!(last[column("Simulated")], "yes");
    assert_eq!(last[column("Session date (New York)")], "2026-11-27");
    assert_eq!(last[column("Closed (UTC)")], "2026-11-28T04:59:59.999Z");
    assert_eq!(last[column("FX rate at close (CAD per USD)")], "1.39871234");
    assert_eq!(last[column("Net P&L (CAD)")], "10.01");
    assert_eq!(last[column("Fees (CAD)")], "2.90");
    let a = w.ok("/api/v1/env/paper/trades.csv").await;
    assert_eq!(
        a.headers[header::CONTENT_DISPOSITION],
        "attachment; filename=\"trades-paper-start-to-now.csv\""
    );
    assert_eq!(csv_rows(&a.text).len(), 0, "a header row only");
}

#[tokio::test]
async fn bad_filters_are_refused_and_empty_ones_ignored() {
    let w = World::new(edge_trades()).await;
    for (q, fields) in [
        ("from=2026-13-01", vec!["from"]),
        ("to=27/11/2026", vec!["to"]),
        ("from=2026-11-1", vec!["from"]),
        ("from=2026-11-28&to=2026-11-27", vec!["from", "to"]),
        ("strategy=ORB;DROP", vec!["strategy"]),
        (
            "strategy=ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456",
            vec!["strategy"],
        ),
        ("symbol=AAPL%20MSFT", vec!["symbol"]),
        ("symbol=ABCDEFGHIJKLMNOPQ", vec!["symbol"]),
    ] {
        for route in ["trades", "performance", "trades.csv"] {
            let a = w.get(&format!("/api/v1/env/virtual/{route}?{q}")).await;
            assert!(
                a.is(StatusCode::BAD_REQUEST, "VALIDATION"),
                "{route}?{q}: {}",
                a.text
            );
            assert_eq!(a.json["fields"], serde_json::json!(fields), "{route}?{q}");
        }
    }
    let a = w.get("/api/v1/env/virtual/performance?groupBy=bot").await;
    assert!(a.is(StatusCode::BAD_REQUEST, "VALIDATION"), "{}", a.text);
    assert_eq!(a.json["fields"], serde_json::json!(["groupBy"]));
    let a = w
        .get("/api/v1/env/virtual/equity-curve?from=2026-11-28&to=2026-11-27")
        .await;
    assert!(a.is(StatusCode::BAD_REQUEST, "VALIDATION"), "{}", a.text);
    // a form's empty fields mean no filter
    let all = w.ok("/api/v1/env/virtual/trades").await.json;
    let empty = w
        .ok("/api/v1/env/virtual/trades?from=&to=&strategy=&symbol=%20")
        .await
        .json;
    assert_eq!(all, empty);
    let a = w.ok("/api/v1/env/virtual/performance?groupBy=").await.json;
    assert_eq!(a["groupBy"], "strategy");
    // lower case is raised: symbols and codes are kept in capitals
    let a = w
        .ok("/api/v1/env/virtual/trades?symbol=shop&strategy=orb")
        .await
        .json;
    assert_eq!(a["filters"]["symbol"], "SHOP");
    assert_eq!(a["filters"]["strategy"], "ORB");
}

#[tokio::test]
async fn every_route_needs_a_session_and_a_real_environment() {
    let w = World::new(edge_trades()).await;
    for route in ["trades", "trades.csv", "performance", "equity-curve"] {
        let a = send(
            &w.app,
            browser("GET", &format!("/api/v1/env/virtual/{route}"), None, ""),
        )
        .await;
        assert!(
            a.is(StatusCode::UNAUTHORIZED, "AUTH_REQUIRED"),
            "{route}: {}",
            a.text
        );
        let a = w.get(&format!("/api/v1/env/VIRTUAL/{route}")).await;
        assert!(
            a.is(StatusCode::BAD_REQUEST, "VALIDATION"),
            "{route}: {}",
            a.text
        );
    }
}

#[tokio::test]
async fn rows_of_another_environment_are_refused_never_shown() {
    // A query that lost its environment would put Virtual's simulated trades on the Paper pages (criterion 8).
    let w = World::new(all_trades()).await;
    assert!(all_trades().iter().any(|t| t.env == Env::Paper));
    w.b.0.lock().unwrap().ignore_env = true;
    for env in ["virtual", "paper"] {
        for route in ["trades", "trades.csv", "performance", "equity-curve"] {
            let a = w.get(&format!("/api/v1/env/{env}/{route}")).await;
            assert!(
                a.is(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL"),
                "{env} {route}: {}",
                a.text
            );
        }
    }
    // Rows of its own environment only, through the same switch: the check refuses nothing it shouldn't.
    {
        let mut m = w.b.0.lock().unwrap();
        m.trades.retain(|t| t.env == Env::Paper);
        m.days.retain(|d| d.env == Env::Paper);
    }
    for route in ["trades", "trades.csv", "performance", "equity-curve"] {
        w.ok(&format!("/api/v1/env/paper/{route}")).await;
    }
}

#[tokio::test]
async fn more_trades_than_one_answer_covers_are_refused_not_cut() {
    let base = utc("2026-11-02T15:00:00Z");
    let many: Vec<StoredTrade> = (0..=u128::try_from(api::routes::MAX_TRADES).unwrap())
        .map(|n| {
            let minutes = i64::try_from(n).unwrap();
            trade(
                n + 1000,
                Env::Virtual,
                VA,
                base + Duration::minutes(minutes),
                Some(d("1")),
            )
        })
        .collect();
    let last_day = many
        .last()
        .unwrap()
        .closed_utc
        .with_timezone(&New_York)
        .date_naive();
    let w = World::new(many).await;
    for route in ["trades", "performance", "trades.csv"] {
        let a = w.get(&format!("/api/v1/env/virtual/{route}")).await;
        assert!(
            a.is(StatusCode::UNPROCESSABLE_ENTITY, "VALIDATION"),
            "{route}: {}",
            a.status
        );
        assert_eq!(a.json["fields"], serde_json::json!(["from", "to"]));
        assert!(
            a.text.contains("Choose a shorter range of dates"),
            "{}",
            a.text
        );
    }
    // the same trades less the last day's fit
    let to = last_day.pred_opt().unwrap();
    let j = w
        .ok(&format!("/api/v1/env/virtual/trades?to={to}"))
        .await
        .json;
    let n = count(&j["totals"]["trades"]);
    assert!(
        n <= u64::try_from(api::routes::MAX_TRADES).unwrap() && n > 15_000,
        "{n}"
    );
    assert_eq!(
        dec(&j["totals"]["netCad"]),
        Decimal::from(n).round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
    );
}
