//! The market data hub in front of the engine (Stage 5, B51: "a stale feed stops entries"): the hub's events, as the
//! service passes them on, close entries while the whole feed is out and keep them closed until prices, bars and
//! backfills are back; a stock with a gap stays blocked on its own until two fresh bars after its backfill.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::{AccountId, Bar, BotId, GapReason, MarketEvent, PriceLabel, Quote, Symbol};
use engine::bot::State;
use engine::desk::Block;
use engine::driver::{self, Clock, Input, Shown};
use engine::engine::{Answer, Call, Engine, Failure, Settings};
use marketdata::hub::Out;
use marketdata::{Hub, HubEvent};
use ops::Millis;
use ops::halts::HaltSet;
use ops::health::{Check, Status};
use risk::Limits;
use rust_decimal::Decimal;
use std::str::FromStr;
use tokio::sync::{mpsc, watch};

type Ai = Box<dyn FnMut(&Call) -> Result<Answer, Failure> + Send>;

fn d(x: &str) -> Decimal {
    Decimal::from_str(x).unwrap()
}

/// 8:00 ET on a trading day, before the morning evaluation, so no AI call is due; the hub is told it is in regular
/// hours, so its staleness rule applies.
fn t0() -> DateTime<Utc> {
    New_York
        .from_local_datetime(
            &NaiveDate::from_ymd_opt(2026, 12, 1)
                .unwrap()
                .and_hms_opt(8, 0, 0)
                .unwrap(),
        )
        .unwrap()
        .with_timezone(&Utc)
}

fn ms(t: DateTime<Utc>) -> i64 {
    t.timestamp_millis()
}

fn settings() -> Settings {
    Settings {
        account: AccountId::from_u128(0xA1),
        bot: BotId::from_u128(0xB1),
        starting_cad: Decimal::from(100_000),
        limits: Limits::virtual_defaults(Decimal::from(100_000)),
        times: calendar::Schedule::default(),
        budget: ai::budget::BudgetPolicy::new(d("50"), 50, 80).unwrap(),
        call: ai::request::CallSettings {
            model: "claude-opus-5-5".into(),
            effort: "medium".into(),
            max_tokens: 4_000,
            cache_ttl: None,
            fallback: false,
        },
        spent_this_month_usd: d("0"),
        strategies: ai::catalogue::Catalogue::every(),
    }
}

fn silent() -> Ai {
    Box::new(|c: &Call| panic!("no call expected, got {}", c.purpose.db_name()))
}

fn sym(s: &str) -> Symbol {
    Symbol::new(s).unwrap()
}

fn quote(s: &str, at: DateTime<Utc>) -> MarketEvent {
    MarketEvent::Quote(Quote {
        symbol: sym(s),
        bid: d("189.10"),
        ask: d("189.12"),
        bid_size: Decimal::ONE,
        ask_size: Decimal::ONE,
        last: None,
        at,
        label: PriceLabel::Live,
    })
}

fn minute(s: &str, start: DateTime<Utc>) -> MarketEvent {
    MarketEvent::Bar(Bar {
        symbol: sym(s),
        start,
        seconds: 60,
        open: d("189.00"),
        high: d("189.20"),
        low: d("188.90"),
        close: d("189.11"),
        volume: Decimal::from(12_000),
        label: PriceLabel::Live,
    })
}

/// What the service hands the engine for one of the hub's events.
fn input(e: HubEvent) -> Input {
    match e {
        HubEvent::Quote(q) => Input::Quote(q),
        HubEvent::Bar(b) => Input::Bar(b),
        HubEvent::Stale(s) => Input::Stale(s),
        HubEvent::Health(s) => Input::Report(Check::MarketData, s),
    }
}

/// The hub's events for the engine, after the service's other checks, which stay healthy here.
fn inputs(outs: Vec<Out>) -> Vec<Input> {
    let mut v = vec![
        Input::Report(Check::Database, Status::Healthy),
        Input::Skew(15),
        Input::Disk(d("48")),
    ];
    v.extend(outs.into_iter().filter_map(|o| match o {
        Out::Event(e) => Some(input(e)),
        _ => None,
    }));
    v
}

/// The engine's clock in the loop: always the hub's time, which the test sets.
#[derive(Clone)]
struct At(watch::Receiver<i64>);

impl Clock for At {
    fn now(&self) -> DateTime<Utc> {
        Utc.timestamp_millis_opt(*self.0.borrow()).unwrap()
    }
    fn mono(&self) -> Millis {
        u64::try_from(*self.0.borrow() - ms(t0())).unwrap()
    }
}

async fn wait(shown: &mut watch::Receiver<Shown>, f: fn(&Shown) -> bool) -> Shown {
    *tokio::time::timeout(std::time::Duration::from_secs(5), shown.wait_for(f))
        .await
        .expect("in time")
        .unwrap()
}

async fn ready_engine() -> Engine<Ai> {
    let mut e = Engine::new(settings(), silent(), t0(), 0).unwrap();
    e.report(Check::Database, Status::Healthy, 0);
    e.report(Check::MarketData, Status::Healthy, 0);
    e.report_skew(15, 0);
    e.report_disk(d("48"), 0);
    e.tick(t0(), 0).await;
    assert_eq!(e.bot().state(), State::Running);
    assert!(e.entries_open());
    e
}

#[tokio::test]
async fn a_stale_feed_stops_entries_until_prices_bars_and_backfills_are_back() {
    let (time, at) = watch::channel(ms(t0()));
    let (tx, rx) = mpsc::channel(64);
    let (out, mut shown) = watch::channel(Shown {
        entries_open: false,
        halted: false,
        state: State::Created,
    });
    let (_halts, line) = watch::channel(HaltSet::new());
    let task = tokio::spawn(driver::run(ready_engine().await, line, rx, At(at), out));

    let mut hub = Hub::new(marketdata::Settings::default());
    for s in ["AAPL", "MSFT"] {
        hub.subscribe(&sym(s), ms(t0())).unwrap();
    }
    let step = async |hub_outs: Vec<Out>, now: i64| {
        time.send(now).unwrap();
        for i in inputs(hub_outs) {
            tx.send(i).await.unwrap();
        }
    };

    // Both quoting: healthy, entries open.
    let t = t0();
    for s in ["AAPL", "MSFT"] {
        step(hub.on_event(quote(s, t), ms(t)), ms(t)).await;
    }
    step(hub.on_clock(ms(t) + 1_000, true), ms(t) + 1_000).await;
    assert!(wait(&mut shown, |s| s.entries_open).await.entries_open);

    // IB Gateway goes quiet: ten seconds later every instrument is stale, the feed is Down and entries stop.
    let quiet = ms(t) + 11_000;
    let outs = hub.on_clock(quiet, true);
    assert!(outs.contains(&Out::Event(HubEvent::Health(Status::Down(
        "every instrument is stale: no prices from IB Gateway".into()
    )))));
    step(outs, quiet).await;
    // FEED_STALE suspends the bot, and clears by itself (Doc 5, 5.3).
    let s = wait(&mut shown, |s| {
        !s.entries_open && s.state == State::Suspended
    })
    .await;
    assert!(!s.halted);

    // The link comes back with a gap for each stock: quotes alone don't reopen entries.
    let back = t + Duration::minutes(3);
    let mut keys = Vec::new();
    for s in ["AAPL", "MSFT"] {
        let outs = hub.on_event(
            MarketEvent::Gap {
                symbol: sym(s),
                from: t,
                to: back,
                reason: GapReason::LinkLost,
            },
            ms(back),
        );
        keys.extend(outs.iter().filter_map(|o| match o {
            Out::Backfill(b) => Some(b.key),
            _ => None,
        }));
        step(outs, ms(back)).await;
        step(hub.on_event(quote(s, back), ms(back)), ms(back)).await;
    }
    let outs = hub.on_clock(ms(back) + 1_000, true);
    assert!(outs.iter().any(
        |o| matches!(o, Out::Event(HubEvent::Health(Status::Down(m))) if m.starts_with("prices are back"))
    ));
    step(outs, ms(back) + 1_000).await;
    tokio::task::yield_now().await;
    assert!(!shown.borrow().entries_open, "still catching up");

    // A live bar for each and both backfills: Healthy, and entries open again.
    let next = back + Duration::minutes(1);
    for s in ["AAPL", "MSFT"] {
        step(hub.on_event(quote(s, next), ms(next)), ms(next)).await;
        step(hub.on_event(minute(s, back), ms(next)), ms(next)).await;
    }
    for k in keys {
        hub.backfilled(k, true, ms(next));
    }
    let outs = hub.on_clock(ms(next) + 1_000, true);
    assert!(outs.contains(&Out::Event(HubEvent::Health(Status::Healthy))));
    step(outs, ms(next) + 1_000).await;
    let s = wait(&mut shown, |s| s.entries_open).await;
    assert_eq!(s.state, State::Running, "back where it was, by itself");

    drop(tx);
    let e = task.await.unwrap();
    assert!(e.entries_open());
    // The hub's stale marks reached the engine through the loop: each stock waits for its two fresh bars.
    for s in ["AAPL", "MSFT"] {
        assert!(e.desk().blocks(&sym(s)).contains(&Block::Stale), "{s}");
    }
}

#[tokio::test]
async fn a_stock_with_a_gap_is_blocked_until_two_fresh_bars_after_its_backfill() {
    let mut e = ready_engine().await;
    let mut hub = Hub::new(marketdata::Settings::default());
    for s in ["AAPL", "MSFT"] {
        hub.subscribe(&sym(s), ms(t0())).unwrap();
    }
    let aapl = sym("AAPL");
    let feed = async |e: &mut Engine<Ai>, outs: Vec<Out>, now: DateTime<Utc>| {
        let mono = u64::try_from(ms(now) - ms(t0())).unwrap();
        for i in inputs(outs) {
            match i {
                Input::Quote(q) => e.quote(&q, now, mono).await,
                Input::Bar(b) => e.bar(&b, now, mono).await,
                Input::Stale(s) => e.stale(&s),
                Input::Report(c, s) => e.report(c, s, mono),
                Input::Skew(ms) => e.report_skew(ms, mono),
                Input::Disk(free) => e.report_disk(free, mono),
                // The database's inputs never come from the hub.
                _ => unreachable!("the hub sends prices and health only"),
            }
        }
    };
    let bar_at = |hub: &mut Hub, m: i64| {
        let start = t0() + Duration::minutes(m);
        let end = start + Duration::minutes(1);
        // Quotes, the hub's check of that second, then the bars that closed.
        let mut outs = hub.on_event(quote("AAPL", end), ms(end));
        outs.extend(hub.on_event(quote("MSFT", end), ms(end)));
        outs.extend(hub.on_clock(ms(end), true));
        outs.extend(hub.on_event(minute("AAPL", start), ms(end)));
        outs.extend(hub.on_event(minute("MSFT", start), ms(end)));
        (outs, end)
    };

    // A first bar for each, then a gap for AAPL alone.
    let (outs, now) = bar_at(&mut hub, 0);
    feed(&mut e, outs, now).await;
    assert!(e.desk().blocks(&aapl).is_empty());
    let outs = hub.on_event(
        MarketEvent::Gap {
            symbol: aapl.clone(),
            from: t0(),
            to: now,
            reason: GapReason::FarmDown,
        },
        ms(now),
    );
    let key = outs
        .iter()
        .find_map(|o| match o {
            Out::Backfill(b) => Some(b.key),
            _ => None,
        })
        .unwrap();
    feed(&mut e, outs, now).await;
    assert!(e.desk().blocks(&aapl).contains(&Block::Stale));

    // Three fresh bars while the backfill hasn't come: still blocked, as each bar comes with a stale mark.
    for m in 1..4 {
        let (outs, now) = bar_at(&mut hub, m);
        feed(&mut e, outs, now).await;
        assert!(e.desk().blocks(&aapl).contains(&Block::Stale), "minute {m}");
        assert!(e.desk().blocks(&sym("MSFT")).is_empty());
    }
    let s = hub.health();
    assert!(
        matches!(&s, Status::Degraded(m) if m.contains("AAPL") && !m.contains("MSFT")),
        "{s:?}"
    );
    // Only this stock is blocked: the engine's entries stay open.
    let (outs, now) = bar_at(&mut hub, 4);
    feed(&mut e, outs, now).await;
    assert!(e.entries_open());

    // Backfilled: the next bar is the first fresh one, the one after clears the block.
    hub.backfilled(key, true, ms(now));
    let (outs, now) = bar_at(&mut hub, 5);
    feed(&mut e, outs, now).await;
    assert!(
        e.desk().blocks(&aapl).contains(&Block::Stale),
        "one fresh bar isn't enough"
    );
    let (outs, now) = bar_at(&mut hub, 6);
    feed(&mut e, outs, now).await;
    assert!(e.desk().blocks(&aapl).is_empty(), "two fresh bars in a row");
}

#[tokio::test]
async fn a_minute_bar_that_arrives_after_later_quotes_is_no_fault() {
    // What Ravni's PC saw at the first live minute: a 1-minute bar is published about a second after it ends, and
    // by then quotes from that second have gone by. The simulator takes its inputs in time order, so the bar's
    // print, dated at the bar's end, was refused, and the account faulted (ACTOR_FAULT) on every start.
    let mut e = ready_engine().await;
    let start = t0() + Duration::minutes(1);
    let late = start + Duration::milliseconds(60_200);
    let MarketEvent::Quote(q) = quote("AAPL", late) else {
        unreachable!()
    };
    let MarketEvent::Bar(b) = minute("AAPL", start) else {
        unreachable!()
    };
    let now = late + Duration::milliseconds(800);
    let mono = u64::try_from(ms(now) - ms(t0())).unwrap();
    e.report(Check::Database, Status::Healthy, mono);
    e.report(Check::MarketData, Status::Healthy, mono);
    e.quote(&q, now, mono).await;
    e.bar(&b, now, mono).await;
    // A quote from another stock, dated before the last thing the simulator saw, is none either.
    let MarketEvent::Quote(q) = quote("MSFT", late - Duration::milliseconds(50)) else {
        unreachable!()
    };
    e.quote(&q, now, mono).await;
    e.tick(now, mono).await;
    assert!(e.bot().triggers().is_empty(), "{:?}", e.held_by());
    assert_eq!(e.bot().state(), State::Running);
}
