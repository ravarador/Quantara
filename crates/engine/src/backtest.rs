//! Backtests (BT-1 to BT-3; Doc 9, 9.6): stored market days through the same engine a Virtual day runs on, so the
//! strategy, the risk checks, the simulator, the ledger and the costs are the code that trades, not copies of it.
//!
//! * **AI off (BT-3).** No model is called. A scripted advisor gives each stock the strategy and parameters the run
//!   was asked for at the morning call, holds what the hard rules leave at the hold-or-exit decision (the engine's
//!   own default when the AI has no answer), changes nothing in between, and costs nothing.
//! * **No look-ahead (BT-2).** The engine sees each event at its own time, in order: a strategy decides on a closed
//!   bar, and its order can only fill on what comes after.
//! * **Quotes.** The simulator fills from quotes. A day that has them (a recorded or built day) is used as it is.
//!   IBKR's 1-minute history has none, so [`with_quotes`] puts one at each bar's close: the close less and plus the
//!   stock's half spread. Prices inside a bar are not used for fills.
//! * **The health checks** are reported healthy every minute, as on a day when nothing fails: a backtest asks what
//!   the strategy would have done, not what an outage would have stopped.

use crate::engine::{Answer, Call, Engine, Failure, Settings};
use crate::snapshot::Snapshot;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use domain::{AccountId, Bar, BotId, MarketEvent, PriceLabel, Quote, Symbol};
use execution::ledger::Trade;
use ops::Millis;
use ops::health::{Check, Status};
use risk::Limits;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The engine starts this long before the first open, as the service is up before the morning call.
const BEFORE_OPEN_MIN: i64 = 90;
/// And runs this long after each close, for the after-close work.
const AFTER_CLOSE_MIN: i64 = 70;
/// What a made-up quote shows on each side, as a share of its bar's volume, and at least one round lot.
const QUOTE_SIZE_SHARE: Decimal = Decimal::from_parts(1, 0, 0, false, 1);
const ROUND_LOT: Decimal = Decimal::ONE_HUNDRED;

/// A strategy for one stock: its model code, such as `ORB_V1`, and the parameters that differ from its defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    pub strategy: String,
    pub params: Vec<(String, Decimal)>,
}

/// What a backtest runs with.
#[derive(Debug, Clone)]
pub struct Plan {
    pub starting_cad: Decimal,
    pub limits: Limits,
    pub times: calendar::Schedule,
    /// Each stock to trade, with its strategy. A stock with data and no assignment is not traded.
    pub assignments: BTreeMap<Symbol, Assignment>,
}

/// One session's data.
#[derive(Debug, Clone)]
pub struct DayData {
    pub date: NaiveDate,
    /// The day's USD.CAD: the mid, and the ask a conversion pays.
    pub fx: (Decimal, Decimal),
    /// Bars and quotes in the order a feed sends them.
    pub events: Vec<MarketEvent>,
    /// The earlier sessions as they stand this morning, for the stocks that have them: the service reads them
    /// again before every session, so a run of many days must too. A stock not named keeps what it had.
    pub history: BTreeMap<Symbol, History>,
}

/// A stock's earlier sessions: daily bars, oldest first, and each session's 1-minute volumes.
#[derive(Debug, Clone, Default)]
pub struct History {
    pub daily: Vec<Bar>,
    pub volumes: Vec<Vec<Decimal>>,
}

/// What a backtest gives back.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// Every trade, open ones included, as the ledger journals them.
    pub trades: Vec<Trade>,
    /// The account after each session's close.
    pub snapshots: Vec<Snapshot>,
    /// What the engine alerted on during the run.
    pub alerts: Vec<String>,
    /// AI calls answered by the script: none of them reached a model.
    pub scripted_calls: usize,
}

/// The advisor of a backtest: the plan's assignments at the morning call, nothing else changed, nothing spent.
pub fn scripted(
    assignments: BTreeMap<Symbol, Assignment>,
) -> impl FnMut(&Call) -> Result<Answer, Failure> + Send {
    move |call: &Call| {
        let list = |block: &str| crate::prompt::symbols_in(&call.user, block);
        let (stocks, held) = (
            list("stocks"),
            crate::prompt::positions_to_decide(&call.user),
        );
        let hold: Vec<Value> = held
            .iter()
            .map(|s| json!({"symbol": s, "action": "HOLD", "confidence": 1.0, "explanation": "Backtest: AI off."}))
            .collect();
        let mut answer = json!({ "summary": "Backtest: AI off." });
        match call.purpose.db_name() {
            "MORNING" => {
                let chosen: Vec<Value> = stocks
                    .iter()
                    .map(|s| {
                        let a = Symbol::new(s).ok().and_then(|sym| assignments.get(&sym));
                        match a {
                            Some(a) => json!({
                                "symbol": s,
                                "strategy": a.strategy,
                                "params": a.params.iter().map(|(name, value)| json!({"name": name, "value": number(*value)})).collect::<Vec<_>>(),
                                "confidence": 1.0,
                                "explanation": "Backtest: the strategy the run was asked for.",
                            }),
                            None => json!({
                                "symbol": s, "strategy": "NO_TRADE", "params": [], "confidence": 1.0,
                                "explanation": "Backtest: no strategy was asked for.",
                            }),
                        }
                    })
                    .collect();
                if !stocks.is_empty() {
                    answer["assignments"] = Value::Array(chosen);
                }
                if !held.is_empty() {
                    answer["positions"] = Value::Array(hold);
                }
            }
            "HOLD_EXIT" => answer["positions"] = Value::Array(hold),
            "HOURLY" | "EVENT" => {
                if !stocks.is_empty() {
                    answer["assignments"] = json!([]);
                }
                if !held.is_empty() {
                    answer["positions"] = json!([]);
                }
            }
            _ => {
                answer = json!({"summary": "Backtest: AI off.", "strategy_notes": [], "suggestions": []});
            }
        }
        Ok(Answer::new(answer.to_string(), Decimal::ZERO))
    }
}

/// A parameter as the AI's answer carries one: a JSON number, written exactly as the decimal reads.
fn number(value: Decimal) -> Value {
    serde_json::from_str(&value.normalize().to_string()).unwrap_or(Value::Null)
}

/// The settings of a backtest's engine. The account and the bot are not rows anywhere: nothing is saved.
pub fn settings(plan: &Plan) -> Result<Settings, String> {
    Ok(Settings {
        account: AccountId::from_u128(0xBAC7_7E57_0000_0000_0000_0000_0000_0001),
        bot: BotId::from_u128(0xBAC7_7E57_0000_0000_0000_0000_0000_0002),
        starting_cad: plan.starting_cad,
        limits: plan.limits.clone(),
        times: plan.times,
        budget: ai::budget::BudgetPolicy::new(Decimal::ONE, 50, 80).map_err(|e| e.to_string())?,
        call: ai::request::CallSettings {
            model: "none (backtest)".into(),
            effort: "low".into(),
            max_tokens: 1_000,
            cache_ttl: None,
            fallback: false,
        },
        spent_this_month_usd: Decimal::ZERO,
        // A backtest may ask about any version, offered or not.
        strategies: ai::catalogue::Catalogue::every(),
    })
}

fn at(e: &MarketEvent) -> Option<DateTime<Utc>> {
    match e {
        MarketEvent::Bar(b) => Some(b.end()),
        MarketEvent::Quote(q) => Some(q.at),
        _ => None,
    }
}

/// The time a run of these days starts at, or why it can't run.
pub fn start_of(days: &[DayData], cal: &calendar::Calendar) -> Result<DateTime<Utc>, String> {
    let first = days
        .first()
        .ok_or("a backtest needs at least one session")?;
    let s = session(cal, first.date)?;
    Ok(s.open - Duration::minutes(BEFORE_OPEN_MIN))
}

fn session(cal: &calendar::Calendar, date: NaiveDate) -> Result<calendar::Session, String> {
    cal.day(date)
        .map_err(|e| e.to_string())?
        .session()
        .cloned()
        .ok_or_else(|| format!("{date} is not a trading day"))
}

/// The minutes of one session's run: from before the open to after the close, one a minute.
pub fn minutes(
    cal: &calendar::Calendar,
    date: NaiveDate,
) -> Result<impl Iterator<Item = DateTime<Utc>>, String> {
    let s = session(cal, date)?;
    let first = s.open - Duration::minutes(BEFORE_OPEN_MIN);
    let n = (s.close - s.open).num_minutes() + BEFORE_OPEN_MIN + AFTER_CLOSE_MIN;
    Ok((0..=n).map(move |i| first + Duration::minutes(i)))
}

/// Runs the days, in order, through one engine, and gives back what it traded.
pub async fn run(
    plan: &Plan,
    history: &BTreeMap<Symbol, History>,
    days: &[DayData],
) -> Result<Outcome, String> {
    let cal = calendar::Calendar::nyse();
    for pair in days.windows(2) {
        if pair[1].date <= pair[0].date {
            return Err(format!(
                "the sessions must be in order: {} comes after {}",
                pair[1].date, pair[0].date
            ));
        }
    }
    let t0 = start_of(days, &cal)?;
    let mono_at = |t: DateTime<Utc>| Millis::try_from((t - t0).num_milliseconds()).unwrap_or(0);
    let mut engine = Engine::new(settings(plan)?, scripted(plan.assignments.clone()), t0, 0)?;
    for (symbol, h) in history {
        engine.seed_history(symbol, h.daily.clone(), h.volumes.clone());
    }
    let symbols: Vec<Symbol> = plan.assignments.keys().cloned().collect();
    engine.approve(&symbols, t0);
    for day in days {
        for (symbol, h) in &day.history {
            engine.seed_history(symbol, h.daily.clone(), h.volumes.clone());
        }
        engine.set_fx(day.fx.0, day.fx.1);
        let mut events = day.events.iter().peekable();
        for t in minutes(&cal, day.date)? {
            let mono = mono_at(t);
            while let Some(e) = events.peek() {
                if at(e).is_some_and(|when| when > t) {
                    break;
                }
                healthy(&mut engine, mono);
                match events.next() {
                    Some(MarketEvent::Bar(b)) => engine.bar(b, t, mono).await,
                    Some(MarketEvent::Quote(q)) => engine.quote(q, t, mono).await,
                    _ => {}
                }
            }
            healthy(&mut engine, mono);
            engine.tick(t, mono).await;
        }
    }
    // The script's answers are checked like the AI's. One the engine refused means the plan asked for a strategy
    // or a parameter outside the catalogue's rules, and the days ran without it: that is no result.
    if let Some(c) = engine.calls().iter().find(|c| c.outcome != "OK") {
        return Err(format!(
            "the plan was refused at the {} call of {}: {}{}",
            c.purpose.db_name(),
            c.at.date_naive(),
            c.outcome,
            c.note
                .as_deref()
                .map(|n| format!(" ({n})"))
                .unwrap_or_default()
        ));
    }
    Ok(Outcome {
        trades: engine.desk().ledger().trades().to_vec(),
        snapshots: engine.snapshots().to_vec(),
        alerts: engine.alerts().to_vec(),
        scripted_calls: engine.calls().len(),
    })
}

/// Each session's 1-minute volumes from its open until the first missing minute, by the exchange's date: what the
/// relative-volume check compares a minute with. `bars` are (start, volume) of 1-minute bars in any order.
pub fn session_volumes(
    cal: &calendar::Calendar,
    bars: impl IntoIterator<Item = (DateTime<Utc>, Decimal)>,
) -> BTreeMap<NaiveDate, Vec<Decimal>> {
    let mut by_day: BTreeMap<NaiveDate, BTreeMap<DateTime<Utc>, Decimal>> = BTreeMap::new();
    for (start, volume) in bars {
        by_day
            .entry(cal.exchange_date(start))
            .or_default()
            .insert(start, volume);
    }
    let mut out = BTreeMap::new();
    for (date, day) in by_day {
        let Ok(s) = session(cal, date) else { continue };
        let mut v = Vec::new();
        let mut next = s.open;
        for (start, volume) in day.range(s.open..s.close) {
            if *start != next {
                break;
            }
            v.push(*volume);
            next += Duration::minutes(1);
        }
        if !v.is_empty() {
            out.insert(date, v);
        }
    }
    out
}

/// Every check an entry needs, reported up.
pub fn healthy<A: crate::engine::Advisor>(engine: &mut Engine<A>, mono: Millis) {
    engine.report(Check::Database, Status::Healthy, mono);
    engine.report(Check::MarketData, Status::Healthy, mono);
    engine.report_skew(15, mono);
    engine.report_disk(Decimal::from(48), mono);
}

/// Bars with a quote after each at its close, for history that has no quotes: the close less and plus the stock's
/// half spread (at least half a cent each side, and never a bid below one cent), showing a tenth of the bar's volume
/// on each side and at least one round lot. The bars come back in time order, a stock's bar before its quote.
pub fn with_quotes(
    mut bars: Vec<Bar>,
    half_spread: &BTreeMap<Symbol, Decimal>,
    default_half_spread: Decimal,
) -> Vec<MarketEvent> {
    let cent = Decimal::new(1, 2);
    let least = Decimal::new(5, 3);
    bars.sort_by(|a, b| (a.end(), &a.symbol).cmp(&(b.end(), &b.symbol)));
    let mut out = Vec::with_capacity(bars.len() * 2);
    for b in bars {
        let half = half_spread
            .get(&b.symbol)
            .copied()
            .unwrap_or(default_half_spread)
            .max(least);
        let bid = (b.close - half).max(cent);
        let size = (b.volume * QUOTE_SIZE_SHARE).floor().max(ROUND_LOT);
        let quote = Quote {
            symbol: b.symbol.clone(),
            bid,
            ask: (b.close + half).max(bid),
            bid_size: size,
            ask_size: size,
            last: Some(b.close),
            at: b.end(),
            label: PriceLabel::Historical,
        };
        out.push(MarketEvent::Bar(b));
        out.push(MarketEvent::Quote(quote));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn bar(symbol: &str, minute: i64, close: &str, volume: u32) -> Bar {
        let c = d(close);
        Bar {
            symbol: Symbol::new(symbol).unwrap(),
            start: "2026-12-01T14:30:00Z".parse::<DateTime<Utc>>().unwrap()
                + Duration::minutes(minute),
            seconds: 60,
            open: c,
            high: c,
            low: c,
            close: c,
            volume: Decimal::from(volume),
            label: PriceLabel::Historical,
        }
    }

    #[test]
    fn each_bar_gets_a_quote_at_its_close_around_its_close() {
        let mut spreads = BTreeMap::new();
        spreads.insert(Symbol::new("MSFT").unwrap(), d("0.03"));
        // Given out of order: later bar first, and MSFT before AAPL.
        let events = with_quotes(
            vec![
                bar("MSFT", 1, "400.00", 5_000),
                bar("MSFT", 0, "399.50", 80),
                bar("AAPL", 0, "150.00", 12_345),
            ],
            &spreads,
            d("0.01"),
        );
        let seen: Vec<String> = events
            .iter()
            .map(|e| match e {
                MarketEvent::Bar(b) => {
                    format!("bar {} {}", b.symbol.as_str(), b.end().format("%H:%M"))
                }
                MarketEvent::Quote(q) => format!(
                    "quote {} {} {}/{} x{} {:?}",
                    q.symbol.as_str(),
                    q.at.format("%H:%M"),
                    q.bid,
                    q.ask,
                    q.bid_size,
                    q.label
                ),
                _ => "other".into(),
            })
            .collect();
        assert_eq!(
            seen,
            [
                "bar AAPL 14:31",
                "quote AAPL 14:31 149.99/150.01 x1234 Historical",
                "bar MSFT 14:31",
                // A thin bar still shows a round lot.
                "quote MSFT 14:31 399.47/399.53 x100 Historical",
                "bar MSFT 14:32",
                "quote MSFT 14:32 399.97/400.03 x500 Historical",
            ]
        );
    }

    #[test]
    fn a_made_up_quote_is_never_crossed_or_below_a_cent() {
        let events = with_quotes(vec![bar("PENY", 0, "0.01", 100)], &BTreeMap::new(), d("0"));
        let MarketEvent::Quote(q) = &events[1] else {
            panic!("a quote follows the bar")
        };
        assert_eq!((q.bid, q.ask), (d("0.01"), d("0.015")));
        assert!(q.ask >= q.bid && q.bid > Decimal::ZERO);
    }

    #[test]
    fn the_script_gives_the_plan_at_the_morning_call_and_costs_nothing() {
        let mut plan = BTreeMap::new();
        plan.insert(
            Symbol::new("AAPL").unwrap(),
            Assignment {
                strategy: "ORB_V1".into(),
                params: vec![("range_minutes".into(), d("5"))],
            },
        );
        let mut ai = scripted(plan);
        let call = |purpose: ai::Purpose, user: &str| Call {
            purpose,
            session: NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            system: String::new(),
            user: user.into(),
            schema: json!({}),
            correction: None,
            body: ai::json::Json::Null,
            worst_usd: Decimal::ZERO,
        };
        let user = "<stocks>\nsymbol,x\nAAPL,1\nMSFT,2\n</stocks>\n\
            <positions>\nsymbol,exits_by\nNVDA,you\nKO,code\n</positions>\n";
        let a = ai(&call(ai::Purpose::Morning, user)).unwrap();
        assert_eq!(a.cost_usd, Decimal::ZERO);
        let v: Value = serde_json::from_str(&a.text).unwrap();
        assert_eq!(v["assignments"][0]["strategy"], "ORB_V1");
        assert_eq!(
            v["assignments"][0]["params"],
            json!([{"name": "range_minutes", "value": 5}])
        );
        assert_eq!(
            v["assignments"][1]["strategy"], "NO_TRADE",
            "a stock the run didn't name isn't traded"
        );
        let told: Vec<&Value> = v["positions"].as_array().unwrap().iter().collect();
        assert_eq!(
            told.len(),
            1,
            "KO's strategy does its own selling: {told:?}"
        );
        assert_eq!(
            (&told[0]["symbol"], &told[0]["action"]),
            (&json!("NVDA"), &json!("HOLD"))
        );
        let a = ai(&call(ai::Purpose::Hourly, user)).unwrap();
        let v: Value = serde_json::from_str(&a.text).unwrap();
        assert_eq!(
            (&v["assignments"], &v["positions"]),
            (&json!([]), &json!([]))
        );
    }

    #[test]
    fn session_volumes_are_each_sessions_minutes_from_its_open_until_one_is_missing() {
        let cal = calendar::Calendar::nyse();
        let open = "2026-12-01T14:30:00Z".parse::<DateTime<Utc>>().unwrap();
        let at = |day: i64, minute: i64| open + Duration::days(day) + Duration::minutes(minute);
        let bars = vec![
            // Tuesday: given out of order, with a bar before the open and one at the close, which are not its.
            (at(0, 2), d("30")),
            (at(0, 0), d("10")),
            (at(0, 1), d("20")),
            (at(0, -5), d("999")),
            (at(0, 390), d("999")),
            // Wednesday: minute 2 is missing, so minute 3 is not counted.
            (at(1, 0), d("1")),
            (at(1, 1), d("2")),
            (at(1, 3), d("4")),
            // Thursday starts late: nothing from its open, so no session. Saturday is no session at all.
            (at(2, 1), d("5")),
            (at(4, 0), d("6")),
        ];
        let v = session_volumes(&cal, bars);
        let day = |n: u32| NaiveDate::from_ymd_opt(2026, 12, n).unwrap();
        assert_eq!(v.len(), 2);
        // A whole session followed by a bar that starts at the close: 390 minutes, and the late bar is not one.
        let whole = (0..=390).map(|m| (at(6, m), d("7")));
        assert_eq!(session_volumes(&cal, whole)[&day(7)].len(), 390);
        assert_eq!(v[&day(1)], vec![d("10"), d("20"), d("30")]);
        assert_eq!(v[&day(2)], vec![d("1"), d("2")]);
    }

    #[test]
    fn a_run_needs_sessions_in_order_on_trading_days() {
        let cal = calendar::Calendar::nyse();
        assert!(
            start_of(&[], &cal)
                .unwrap_err()
                .contains("at least one session")
        );
        let saturday = DayData {
            history: BTreeMap::new(),
            date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            fx: (d("1.40"), d("1.4005")),
            events: Vec::new(),
        };
        assert!(
            start_of(&[saturday], &cal)
                .unwrap_err()
                .contains("not a trading day")
        );
        let n = minutes(&cal, NaiveDate::from_ymd_opt(2026, 12, 1).unwrap())
            .unwrap()
            .count();
        assert_eq!(n, 390 + 90 + 70 + 1);
    }
}
