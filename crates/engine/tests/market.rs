//! What a day's prices mean to the engine (Doc 5, 5.7; Doc 6, 6.3), with a scripted AI: bars from outside the
//! session reach neither the strategies nor the morning call, the market's direction, read from SPY and QQQ, goes to
//! the AI and stays with each trade, and after a start the AI is asked only once there are prices.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::{AccountId, Bar, BotId, PriceLabel, Quote, Symbol};
use engine::desk::Note;
use engine::engine::{Answer, Call, Engine, Failure, Restored, Settings};
use execution::ledger::{ExitReason, Ledger};
use ops::Millis;
use ops::health::{Check, Status};
use risk::Limits;
use rust_decimal::Decimal;
use serde_json::json;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

fn d(x: &str) -> Decimal {
    Decimal::from_str(x).unwrap()
}

fn sym(s: &str) -> Symbol {
    Symbol::new(s).unwrap()
}

fn tuesday() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
}

fn et(date: NaiveDate, h: u32, m: u32, s: u32) -> DateTime<Utc> {
    New_York
        .from_local_datetime(&date.and_hms_opt(h, m, s).unwrap())
        .unwrap()
        .with_timezone(&Utc)
}

type Ai = Box<dyn FnMut(&Call) -> Result<Answer, Failure> + Send>;

/// The AI: every approved stock gets the opening range strategy each morning, and nothing changes later. What it
/// says of a position is `action`.
fn advisor(log: Arc<Mutex<Vec<Call>>>, action: &'static str) -> Ai {
    Box::new(move |call: &Call| {
        log.lock().unwrap().push(call.clone());
        let list = |block: &str| engine::prompt::symbols_in(&call.user, block);
        let (stocks, held) = (list("stocks"), list("positions"));
        let mut answer = json!({ "summary": "Scripted." });
        if call.purpose == ai::Purpose::DailyReview {
            answer = json!({"summary": "A quiet day.", "strategy_notes": [], "suggestions": []});
            return Ok(Answer::new(answer.to_string(), d("0.02")));
        }
        let morning = call.purpose == ai::Purpose::Morning;
        if !stocks.is_empty() {
            answer["assignments"] = stocks
                .iter()
                .filter(|_| morning)
                .map(|s| {
                    json!({"symbol": s, "strategy": "ORB_V1", "params": [
                        {"name": "range_minutes", "value": 5}, {"name": "rel_volume", "value": 1.0},
                        {"name": "max_stop_pct", "value": 3.0}],
                        "confidence": 0.7, "explanation": "opening range"})
                })
                .collect();
        }
        if !held.is_empty() {
            let every = morning || call.purpose == ai::Purpose::HoldExit;
            answer["positions"] = held
                .iter()
                .filter(|_| every)
                .map(|s| json!({"symbol": s, "action": action, "confidence": 0.6, "explanation": "fine"}))
                .collect();
        }
        Ok(Answer::new(answer.to_string(), d("0.02")))
    })
}

fn settings(cad: i64) -> Settings {
    Settings {
        account: AccountId::from_u128(0xA1),
        bot: BotId::from_u128(0xB1),
        starting_cad: Decimal::from(cad),
        limits: Limits::virtual_defaults(Decimal::from(cad)),
        times: calendar::Schedule::default(),
        budget: ai::budget::BudgetPolicy::new(d("50"), 50, 80).unwrap(),
        call: ai::request::CallSettings::doc6(),
        spent_this_month_usd: Decimal::ZERO,
        strategies: ai::catalogue::Catalogue::every(),
    }
}

/// `n` sessions up to Monday 30 November, each closing `step` above the one before and at `last` on the last, with
/// 4 dollars from low to high.
fn daily(s: &str, n: usize, last: &str, step: &str) -> Vec<Bar> {
    let cal = calendar::Calendar::nyse();
    let mut dates = Vec::new();
    let mut date = tuesday();
    while dates.len() < n {
        date -= Duration::days(1);
        if cal.day(date).is_ok_and(|x| x.session().is_some()) {
            dates.push(date);
        }
    }
    dates
        .iter()
        .enumerate()
        .rev()
        .map(|(back, date)| {
            let close = d(last) - d(step) * Decimal::from(back);
            Bar {
                symbol: sym(s),
                start: et(*date, 9, 30, 0),
                seconds: 23_400,
                open: close,
                high: close + d("2"),
                low: close - d("2"),
                close,
                volume: d("3900000"),
                label: PriceLabel::Historical,
            }
        })
        .collect()
}

struct Day {
    engine: Engine<Ai>,
    calls: Arc<Mutex<Vec<Call>>>,
    t0: DateTime<Utc>,
    /// The entries the desk sent.
    entered: Vec<Symbol>,
    seen: usize,
}

impl Day {
    fn new() -> Day {
        Day::with(100_000)
    }

    /// A day at 8:00 on an account of `cad`.
    fn with(cad: i64) -> Day {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let t0 = et(tuesday(), 8, 0, 0);
        let engine = Engine::new(settings(cad), advisor(calls.clone(), "HOLD"), t0, 0).unwrap();
        Day::of(engine, calls, t0)
    }

    fn of(mut engine: Engine<Ai>, calls: Arc<Mutex<Vec<Call>>>, t0: DateTime<Utc>) -> Day {
        engine.set_fx(d("1.40"), d("1.4005"));
        Day {
            engine,
            calls,
            t0,
            entered: Vec::new(),
            seen: 0,
        }
    }

    /// The service starts at `t0` during the day, on a new account.
    fn started(t0: DateTime<Utc>) -> Day {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let engine = Engine::new(settings(100_000), advisor(calls.clone(), "HOLD"), t0, 0).unwrap();
        let mut x = Day::of(engine, calls, t0);
        x.engine.wait_for_prices();
        x
    }

    /// The service stops, and starts again at `t0` on the same account. The AI now wants every position sold.
    async fn started_again(&self, t0: DateTime<Utc>) -> Day {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let ledger = Ledger::replay(self.engine.desk().ledger().past().unwrap()).unwrap();
        let kept = self.engine.kept();
        let restored = Restored::read(&settings(100_000), t0, ledger, &kept).await;
        let ai = advisor(calls.clone(), "EXIT");
        let engine = Engine::restore(settings(100_000), ai, t0, 0, restored.unwrap()).unwrap();
        let mut x = Day::of(engine, calls, t0);
        x.engine.wait_for_prices();
        x
    }

    fn stock(&mut self, s: &str, last: &str) {
        let volumes = vec![vec![d("10000"); 390]; 10];
        self.engine
            .seed_history(&sym(s), daily(s, 60, last, "0.5"), volumes);
        self.engine.approve(&[sym(s)], self.t0);
    }

    /// The daily bars of SPY and QQQ, both rising to 600 on Monday.
    fn funds(&mut self) {
        for s in engine::regime::FUNDS {
            self.engine
                .seed_history(&sym(s), daily(s, 220, "600", "0.5"), Vec::new());
        }
    }

    /// What you were told about the market.
    fn alerts(&self) -> Vec<&str> {
        let all = self.engine.alerts().iter().map(String::as_str);
        all.filter(|a| a.starts_with("Market: ")).collect()
    }

    fn healthy(&mut self, at: DateTime<Utc>) -> Millis {
        let mono = (at - self.t0).num_milliseconds() as Millis;
        self.engine.report(Check::Database, Status::Healthy, mono);
        self.engine.report(Check::MarketData, Status::Healthy, mono);
        self.engine.report_skew(15, mono);
        self.engine.report_disk(d("48"), mono);
        mono
    }

    async fn tick(&mut self, at: DateTime<Utc>) {
        let mono = self.healthy(at);
        self.engine.tick(at, mono).await;
        self.note();
    }

    async fn quote(&mut self, s: &str, last: &str, at: DateTime<Utc>) {
        let q = Quote {
            symbol: sym(s),
            bid: d(last) - d("0.01"),
            ask: d(last) + d("0.01"),
            bid_size: d("5000"),
            ask_size: d("5000"),
            last: Some(d(last)),
            at,
            label: PriceLabel::Live,
        };
        let mono = self.healthy(at);
        self.engine.quote(&q, at, mono).await;
        self.note();
    }

    /// A 1-minute bar from `start`, published a second after it ends, with a quote at its close just before.
    async fn minute(
        &mut self,
        s: &str,
        start: DateTime<Utc>,
        open: &str,
        close: &str,
        volume: &str,
    ) {
        let (o, c) = (d(open), d(close));
        let at = start + Duration::seconds(61);
        self.quote(s, close, at).await;
        let b = Bar {
            symbol: sym(s),
            start,
            seconds: 60,
            open: o,
            high: o.max(c),
            low: o.min(c),
            close: c,
            volume: d(volume),
            label: PriceLabel::Live,
        };
        let mono = self.healthy(at);
        self.engine.bar(&b, at, mono).await;
        self.note();
    }

    fn note(&mut self) {
        let journal = self.engine.journal();
        for n in &journal[self.seen..] {
            if let Note::Entered { symbol, .. } = n {
                self.entered.push(symbol.clone());
            }
        }
        self.seen = journal.len();
    }

    /// The calls the AI got so far.
    fn asked(&self) -> Vec<&'static str> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.purpose.db_name())
            .collect()
    }

    /// The last message the AI got.
    fn told(&self) -> String {
        self.calls
            .lock()
            .unwrap()
            .last()
            .expect("a call")
            .user
            .clone()
    }

    /// One stock's figure in that message's block.
    fn figure(&self, block: &str, s: &str, column: &str) -> String {
        let told = self.told();
        let from = told.find(&format!("<{block}>\n")).expect("the block") + block.len() + 3;
        let mut rows = told[from..].lines();
        let i = rows
            .next()
            .unwrap()
            .split(',')
            .position(|c| c == column)
            .expect("the column");
        let row = rows
            .find(|r| r.split(',').next() == Some(s))
            .expect("the stock's row");
        row.split(',').nth(i).unwrap().to_string()
    }
}

/// Five minutes between 149.90 and 150.10, then a close at 150.60 on twice the volume.
async fn a_breakout(x: &mut Day, s: &str, date: NaiveDate) {
    let open = et(date, 9, 30, 0);
    for m in 0..5 {
        let (o, c) = if m % 2 == 0 {
            ("149.90", "150.10")
        } else {
            ("150.10", "149.90")
        };
        x.minute(s, open + Duration::minutes(m), o, c, "10000")
            .await;
        x.tick(open + Duration::seconds(m * 60 + 62)).await;
    }
    x.minute(s, open + Duration::minutes(5), "150.10", "150.60", "20000")
        .await;
    x.tick(open + Duration::seconds(5 * 60 + 62)).await;
}

#[tokio::test]
async fn a_bar_from_before_the_open_is_no_part_of_the_opening_range() {
    let mut x = Day::new();
    x.stock("AAPL", "150");
    let date = tuesday();
    x.tick(et(date, 9, 0, 0)).await;
    // The stock trades before the open, and the last of those minutes is published a second after 9:30.
    x.minute("AAPL", et(date, 9, 20, 0), "150", "152", "300")
        .await;
    x.tick(et(date, 9, 30, 0)).await;
    x.minute("AAPL", et(date, 9, 29, 0), "152", "151", "300")
        .await;
    a_breakout(&mut x, "AAPL", date).await;
    assert_eq!(x.entered, [sym("AAPL")]);
}

#[tokio::test]
async fn the_morning_call_gets_no_figures_from_yesterdays_minutes_or_from_before_the_open() {
    let mut x = Day::new();
    x.stock("AAPL", "150");
    let (one, two) = (tuesday(), tuesday() + Duration::days(1));
    for (h, m) in [(9, 0), (9, 30)] {
        x.tick(et(one, h, m, 0)).await;
    }
    a_breakout(&mut x, "AAPL", one).await;
    // The day ends at 151, up 0.6 from its open at 149.90.
    x.minute("AAPL", et(one, 15, 59, 0), "150.80", "151", "10000")
        .await;
    for (h, m) in [(15, 30), (15, 45), (16, 0), (16, 5)] {
        x.tick(et(one, h, m, 5)).await;
    }
    // Wednesday, before the open: a few trades up to 154.02, 2% up.
    x.minute("AAPL", et(two, 8, 50, 0), "153", "154.02", "500")
        .await;
    x.tick(et(two, 9, 0, 0)).await;
    let f = |c: &str| x.figure("stocks", "AAPL", c);
    assert_eq!(f("last"), "154.02");
    assert_eq!(
        (f("vwap_dist_pct"), f("rvol")),
        (String::new(), String::new())
    );
    assert_eq!((f("chg_pct"), f("gap_pct")), ("2.00".into(), "2.00".into()));
}

#[tokio::test]
async fn the_ai_is_told_which_way_the_market_goes_and_a_trade_keeps_what_held_at_its_entry() {
    let mut x = Day::new();
    x.stock("AAPL", "150");
    x.funds();
    let date = tuesday();
    x.tick(et(date, 8, 59, 0)).await;
    for (s, p) in [("SPY", "602"), ("QQQ", "603"), ("AAPL", "150.30")] {
        x.quote(s, p, et(date, 8, 59, 30)).await;
    }
    x.tick(et(date, 9, 0, 0)).await;
    // Before the open: up from the last close, over a rising 20-day average.
    let told = x.told();
    assert!(told.contains("\npurpose: MORNING\n"), "{told}");
    assert!(
        told.contains(
            "\nregime: TREND_UP\nbreadth: 1 of 1 approved stocks above their last close\n"
        ),
        "{told}"
    );
    let f = |s: &str, c: &str| x.figure("market", s, c);
    // 602 and 603 against 600.
    assert_eq!(
        (f("SPY", "last"), f("SPY", "chg_pct")),
        ("602.00".into(), "0.33".into())
    );
    assert_eq!(
        (f("QQQ", "chg_pct"), f("QQQ", "vwap_dist_pct")),
        ("0.50".into(), String::new())
    );
    // The call's record has the same, for the database.
    let record = x.engine.calls().last().unwrap();
    let market = record.market.as_ref().expect("the market the message told");
    assert_eq!(
        (market.regime.code(), market.at),
        ("TREND_UP", et(date, 9, 0, 0))
    );

    // The market slips under its VWAP after the open, and the stock breaks out all the same.
    x.tick(et(date, 9, 30, 0)).await;
    for m in 0..5 {
        for s in engine::regime::FUNDS {
            let (o, c) = (d("602") - Decimal::from(m), d("601") - Decimal::from(m));
            let start = et(date, 9, 30, 0) + Duration::minutes(m);
            x.minute(s, start, &o.to_string(), &c.to_string(), "50000")
                .await;
        }
    }
    a_breakout(&mut x, "AAPL", date).await;
    assert_eq!(x.entered, [sym("AAPL")]);
    x.quote("AAPL", "150.60", et(date, 9, 36, 3)).await;
    assert!(x.alerts().is_empty(), "{:?}", x.alerts());
    let ledger = x.engine.desk().ledger();
    let trade = ledger.trades().first().expect("a trade");
    assert_eq!(trade.context.regime.as_deref(), Some("RANGE"));
    let kept: serde_json::Value =
        serde_json::from_str(trade.context.features.as_deref().unwrap()).unwrap();
    assert_eq!(kept["market"]["regime"], "RANGE");
    assert_eq!(kept["market"]["SPY"]["last"], "597.00");
    assert_eq!(kept["market"]["breadth"], json!({ "above": 1, "of": 1 }));
    assert_eq!(kept["stock"]["last"], "150.60");
    assert!(
        kept["stock"]["vwap_dist_pct"]
            .as_str()
            .is_some_and(|v| v != "0.00")
    );
}

#[tokio::test]
async fn you_are_told_once_when_the_markets_direction_is_unknown_and_again_only_after_it_came_back()
{
    let mut x = Day::new();
    x.stock("AAPL", "150");
    x.funds();
    let date = tuesday();
    // Before the open the daily bars are enough.
    x.tick(et(date, 9, 0, 0)).await;
    assert!(x.alerts().is_empty(), "{:?}", x.alerts());
    x.tick(et(date, 9, 30, 0)).await;
    // A stock approved during the session asks Claude again at once.
    async fn asked(x: &mut Day, s: &str, at: DateTime<Utc>) -> String {
        x.stock(s, "100");
        x.tick(at).await;
        let told = x.told();
        assert!(engine::prompt::symbols_in(&told, "stocks").contains(&s.to_string()));
        let line = told.lines().find_map(|l| l.strip_prefix("regime: "));
        line.unwrap().to_string()
    }
    // No price of either fund has come: one alert, and none for the second call.
    assert_eq!(asked(&mut x, "KO", et(date, 10, 5, 0)).await, "UNKNOWN");
    assert_eq!(asked(&mut x, "PEP", et(date, 11, 5, 0)).await, "UNKNOWN");
    assert_eq!(
        x.alerts(),
        [
            "Market: Claude is told that the market's direction is unknown, because no price for SPY has come in. It \
          judges each stock on its own figures until the prices are back."
        ]
    );
    // The prices are back, and then they stop.
    for s in engine::regime::FUNDS {
        x.quote(s, "601", et(date, 12, 4, 0)).await;
    }
    assert_eq!(asked(&mut x, "MCD", et(date, 12, 5, 0)).await, "TREND_UP");
    assert_eq!(x.alerts().len(), 1);
    assert_eq!(asked(&mut x, "HD", et(date, 13, 5, 0)).await, "UNKNOWN");
    assert_eq!(x.alerts().len(), 2);
    assert!(
        x.alerts()[1].contains("because SPY has had no price for over 2 minutes."),
        "{:?}",
        x.alerts()
    );
}

#[tokio::test]
async fn after_a_start_during_the_day_the_ai_is_asked_once_and_not_before_the_prices_are_in() {
    let mut x = Day::new();
    x.stock("AAPL", "150");
    let date = tuesday();
    for (h, m) in [(9, 0), (9, 30)] {
        x.tick(et(date, h, m, 0)).await;
    }
    a_breakout(&mut x, "AAPL", date).await;
    x.quote("AAPL", "150.60", et(date, 9, 36, 3)).await;
    let aapl = sym("AAPL");
    assert!(x.engine.desk().held().contains_key(&aapl));

    let at = |s: i64| et(date, 10, 5, 0) + Duration::seconds(s);
    let mut x = x.started_again(at(0)).await;
    x.tick(at(0)).await;
    // The approvals and the history come in, and then the first prices, KO's last.
    x.stock("AAPL", "150");
    x.stock("KO", "100");
    x.funds();
    x.tick(at(1)).await;
    x.engine.history_read();
    x.tick(at(2)).await;
    for (s, p) in [("AAPL", "150.70"), ("SPY", "602"), ("QQQ", "603")] {
        x.quote(s, p, at(3)).await;
    }
    x.tick(at(4)).await;
    assert!(x.asked().is_empty(), "{:?}", x.asked());
    x.quote("KO", "100.50", at(5)).await;
    x.tick(at(6)).await;
    assert_eq!(x.asked(), ["MORNING"]);
    let told = x.told();
    assert_eq!(engine::prompt::symbols_in(&told, "stocks"), ["AAPL", "KO"]);
    assert!(told.contains("\nregime: TREND_UP\n"), "{told}");
    // The shares it is asked about have a price: a little up, in R.
    assert!(
        x.figure("positions", "AAPL", "unrealized_r")
            .parse::<Decimal>()
            .unwrap()
            > Decimal::ZERO
    );
    assert!(x.alerts().is_empty(), "{:?}", x.alerts());

    // The first bar closed long ago, so the exit it asked for goes at once.
    for s in 7..10 {
        x.quote("AAPL", "150.70", at(s)).await;
    }
    let trade = &x.engine.desk().ledger().trades()[0];
    assert_eq!(
        trade.closed.as_ref().expect("sold").reason,
        ExitReason::AiExit
    );
    // The approvals a start reads are not news: no other call.
    for s in [10, 60, 1_200] {
        x.tick(at(s)).await;
    }
    assert_eq!(x.asked(), ["MORNING"]);
}

#[tokio::test]
async fn a_start_waits_two_minutes_for_prices_at_most_and_the_hourly_check_waits_with_it() {
    let date = tuesday();
    let at = |s: i64| et(date, 10, 59, 0) + Duration::seconds(s);
    let mut x = Day::started(at(0));
    x.stock("AAPL", "150");
    x.funds();
    x.engine.history_read();
    // 11:00 comes in the meantime, with a stock approved since the last call.
    for s in [0, 1, 60, 61, 119] {
        x.tick(at(s)).await;
        assert!(x.asked().is_empty(), "{:?} after {s} seconds", x.asked());
    }
    x.tick(at(120)).await;
    assert_eq!(x.asked(), ["MORNING"]);
    assert!(x.told().contains("\nregime: UNKNOWN\n"), "{}", x.told());
    assert_eq!(x.alerts().len(), 1, "{:?}", x.alerts());
    x.tick(at(121)).await;
    assert_eq!(x.asked().len(), 1);

    // Past the hold-or-exit decision there is nothing left to trade, and the morning call isn't made.
    let at = |s: i64| et(date, 15, 29, 0) + Duration::seconds(s);
    let mut x = Day::started(at(0));
    x.stock("AAPL", "150");
    for s in [0, 1, 60, 120, 180] {
        x.tick(at(s)).await;
    }
    assert!(x.asked().is_empty(), "{:?}", x.asked());
}

#[tokio::test]
async fn a_small_accounts_message_says_what_target_pays_for_itself_and_leaves_out_a_pre_market_spread()
 {
    // CAD 1,000 at 1.40: an order of at most CAD 200 is USD 142.86.
    let mut x = Day::with(1_000);
    for (s, p) in [("KO", "100"), ("F", "10"), ("BKNG", "5200")] {
        x.stock(s, p);
    }
    let date = tuesday();
    x.tick(et(date, 8, 58, 0)).await;
    // KO's spread before the open is a dollar wide.
    let mut q = Quote {
        symbol: sym("KO"),
        bid: d("99.50"),
        ask: d("100.50"),
        bid_size: d("100"),
        ask_size: d("100"),
        last: Some(d("100")),
        at: et(date, 8, 59, 0),
        label: PriceLabel::Live,
    };
    let mono = x.healthy(q.at);
    x.engine.quote(&q, q.at, mono).await;
    x.tick(et(date, 9, 0, 0)).await;
    let row = |x: &Day, s: &str| {
        let f = |c: &str| x.figure("stocks", s, c);
        (f("min_target_pct"), f("widest_stop_pct"))
    };
    let own = |a: &str, b: &str| (a.to_string(), b.to_string());
    // One share of KO: USD 0.35 each way and 0.0032 passed on, 0.70 in all, is a fifth of 3.50. The risk of a trade
    // is 1% of the account, USD 7.14.
    assert_eq!(row(&x, "KO"), own("3.5", "7.1"));
    // 14 shares of F: 0.39 each way with what is passed on, 0.78 in all, is a fifth of 3.90, or 0.279 a share.
    assert_eq!(row(&x, "F"), own("2.8", "71.4"));
    assert_eq!(row(&x, "BKNG"), own("none", ""));

    // In the session the spread is a cost like the fees: 1 dollar more is a fifth of 5.
    x.tick(et(date, 9, 30, 0)).await;
    q.at = et(date, 10, 4, 59);
    let mono = x.healthy(q.at);
    x.engine.quote(&q, q.at, mono).await;
    x.stock("PEP", "100");
    x.tick(et(date, 10, 5, 0)).await;
    assert_eq!(row(&x, "KO"), own("8.5", "7.1"));
}
