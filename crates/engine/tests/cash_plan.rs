//! The cash plan at a Paper account (Paper desk, part 6; Doc 5, 5.11; Doc 8, 8.10): the engine sends the morning's
//! USD.CAD order when the account holds less USD than Settings asks for, re-prices it once, cancels it after five
//! minutes, and books what it bought, once, against the stand-in IBKR of [`standin`]. The sizes and the windows
//! are tested on their own in `engine::cashplan`; here it is what the engine does with them through a day's
//! clock, a restart, and the checks with IBKR. Nothing here can reach IBKR.

mod standin;

use broker_ibkr::adapter::{IbkrAdapter, Options};
use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::{AccountId, BotId, Currency, Paper};
use engine::bot::Trigger;
use engine::desk::Desk;
use engine::engine::{Answer, Call, Engine, Failure, Settings};
use engine::reconciler::{Outcome, PERIOD_MS, Round};
use engine::venue::BrokerVenue;
use execution::ledger::{EntryKind, FxReason, Ledger, RateSource};
use ibapi::orders::{Action, OrderStatusKind as K, TimeInForce as IbTif};
use ops::Millis;
use ops::health::{Check, Env as HealthEnv, Status};
use risk::Limits;
use rust_decimal::Decimal;
use standin::Ibkr;
use standin::support::PAPER_ACCOUNT;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

type Adapter = IbkrAdapter<Paper, Arc<Ibkr>>;
type Venue = BrokerVenue<Paper, Arc<Adapter>>;
type Ai = Box<dyn FnMut(&Call) -> Result<Answer, Failure> + Send>;

fn d(x: &str) -> Decimal {
    x.parse().unwrap()
}

/// 8:00 in New York on Tuesday 1 December 2026: before the morning call.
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

fn settings() -> Settings<Paper> {
    Settings {
        account: AccountId::from_u128(0xA2),
        bot: BotId::from_u128(0xB2),
        starting_cad: Decimal::from(140_000),
        limits: Limits::broker_defaults(Decimal::from(140_000)),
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

struct World {
    ibkr: Arc<Ibkr>,
    adapter: Arc<Adapter>,
    engine: Engine<Ai, Venue>,
    /// Milliseconds since the start, on the monotonic clock and the wall clock alike.
    mono: Millis,
    clock: Arc<std::sync::atomic::AtomicI64>,
}

impl World {
    /// A Paper account with 100,000 USD at IBKR and books that hold nothing yet.
    async fn new() -> World {
        // No answer from the AI in these days: a call that is made fails, which the engine takes in its stride.
        World::with(Box::new(|_: &Call| {
            Err(Failure::timeout("no AI in this test"))
        }))
        .await
    }

    /// The same account with `ai` answering the engine's calls.
    async fn with(ai: Ai) -> World {
        World::make(ai, settings()).await
    }

    /// A new connection to `ibkr`: the adapter and the desk's inbox of what IBKR says.
    async fn connect(
        ibkr: &Arc<Ibkr>,
        clock: &Arc<std::sync::atomic::AtomicI64>,
    ) -> (Arc<Adapter>, mpsc::Receiver<ports::BrokerEvent>) {
        let (utx, urx) = mpsc::channel(4096);
        let (etx, erx) = mpsc::channel(4096);
        ibkr.with(|b| b.stream = Some(utx));
        let mut o = Options::new(PAPER_ACCOUNT, None, Box::new(|_, _| Ok(())));
        // IBKR's figures are stamped with the engine's own clock, which each test moves.
        let c = clock.clone();
        o.clock_ms = Box::new(move || c.load(std::sync::atomic::Ordering::SeqCst));
        let (adapter, _pump) = Adapter::start(ibkr.clone(), o, urx, etx)
            .await
            .expect("the adapter starts");
        (adapter, erx)
    }

    async fn make(ai: Ai, s: Settings<Paper>) -> World {
        let ibkr = Ibkr::new();
        let clock = Arc::new(std::sync::atomic::AtomicI64::new(t0().timestamp_millis()));
        let (adapter, erx) = World::connect(&ibkr, &clock).await;
        let desk = Desk::on(
            BrokerVenue::new(s.account, adapter.clone()),
            erx,
            s.account,
            s.bot,
            s.limits.clone(),
            Ledger::<Paper>::new(),
            t0(),
        )
        .unwrap();
        let engine = Engine::on(s, ai, t0(), 0, desk).unwrap();
        let mut w = World {
            ibkr,
            adapter,
            engine,
            mono: 0,
            clock,
        };
        w.healthy();
        w
    }

    /// The service stops and starts again: a new connection to the same IBKR, and an engine that takes the
    /// account back from what the database would hold if every step so far was saved: the books, the engine's
    /// notes and the orders not ended. Whatever IBKR said in between is lost.
    async fn restart(&mut self, ai: Ai, s: Settings<Paper>) {
        let kept = self.engine.kept();
        let ledger = self.engine.desk().ledger().clone();
        let open = standin::desk::open_orders(self.engine.desk().booked());
        let now = self.now();
        let (adapter, erx) = World::connect(&self.ibkr, &self.clock).await;
        let desk = Desk::on(
            BrokerVenue::new(s.account, adapter.clone()),
            erx,
            s.account,
            s.bot,
            s.limits.clone(),
            ledger,
            now,
        )
        .unwrap();
        self.engine = Engine::take_back(s, ai, now, self.mono, desk, &kept, open)
            .await
            .expect("the engine takes the account back");
        self.adapter = adapter;
        self.healthy();
    }

    fn now(&self) -> DateTime<Utc> {
        t0() + TimeDelta::milliseconds(self.mono as i64)
    }

    /// Everything the health board asks of this machine is fine, as tradingd reports it every few seconds.
    fn healthy(&mut self) {
        let m = self.mono;
        self.engine.report(Check::Database, Status::Healthy, m);
        self.engine.report(Check::MarketData, Status::Healthy, m);
        self.engine
            .report(Check::Gateway(HealthEnv::Paper), Status::Healthy, m);
        self.engine.report_skew(0, m);
        self.engine.report_disk(Decimal::from(50), m);
    }

    /// Lets the adapter take everything IBKR pushed so far. The two farm codes change nothing about orders: when
    /// the second one shows, all before it was taken.
    async fn sync(&mut self) {
        if !self.ibkr.with(|b| b.hearing) {
            return;
        }
        let mut h = self.adapter.health();
        for (code, up) in [(2103, false), (2104, true)] {
            self.ibkr.code(code, None);
            tokio::time::timeout(Duration::from_secs(5), h.wait_for(|h| h.data_farm_up == up))
                .await
                .expect("the adapter took the updates")
                .unwrap();
        }
    }

    /// One turn of the engine `ms` later, and the checks with IBKR it ran.
    async fn tick(&mut self, ms: Millis) -> Vec<Round> {
        self.mono += ms;
        self.clock.store(
            self.now().timestamp_millis(),
            std::sync::atomic::Ordering::SeqCst,
        );
        self.sync().await;
        let (now, mono) = (self.now(), self.mono);
        self.engine.tick(now, mono).await;
        let now = self.now();
        self.engine
            .take_rounds()
            .into_iter()
            .map(|c| {
                assert_eq!(c.at, now, "a check is dated when it ran");
                c.round
            })
            .collect()
    }

    /// A turn with every health report fresh.
    async fn turn(&mut self, ms: Millis) -> Vec<Round> {
        self.mono += ms;
        self.healthy();
        self.tick(0).await
    }

    fn actions(&self, action: &str) -> Vec<String> {
        self.engine
            .audit()
            .rows()
            .iter()
            .filter(|r| r.event.action == action)
            .map(|r| r.event.details_json.clone().unwrap_or_default())
            .collect()
    }
}

// ---- The morning ------------------------------------------------------------------------------------------------

const DAY: &str = "FX:2026-12-01";

/// A time on Tuesday 1 December 2026 in New York.
fn et(h: u32, m: u32, s: u32) -> DateTime<Utc> {
    New_York
        .from_local_datetime(
            &NaiveDate::from_ymd_opt(2026, 12, 1)
                .unwrap()
                .and_hms_opt(h, m, s)
                .unwrap(),
        )
        .unwrap()
        .with_timezone(&Utc)
}

impl World {
    /// A Paper account with USD 1,200 and CAD 100,000 at IBKR, Settings asking for USD 30,000, the first check
    /// with IBKR done at 8:00:01 and a USD.CAD quote of 1.40010 / 1.40012.
    async fn morning() -> World {
        World::morning_with("1200", "100000", "30000").await
    }

    async fn morning_with(usd: &str, cad: &str, amount: &str) -> World {
        let mut w = World::new().await;
        w.ibkr.with(|b| {
            b.usd = d(usd);
            b.cad = d(cad);
        });
        w.engine.set_cash_plan(d(amount));
        let rounds = w.turn(1_000).await;
        assert_eq!(rounds[0].outcome, Outcome::Ok, "{:?}", rounds[0]);
        assert_eq!(w.engine.desk().ledger().cash(Currency::Usd), d(usd));
        w.quote("1.40012");
        w
    }

    /// A USD.CAD quote arrives now, with this ask.
    fn quote(&mut self, ask: &str) {
        let ask = d(ask);
        self.engine.set_fx(ask - d("0.00002"), ask);
    }

    /// Turns the engine at this time of the morning, with a quote a second old.
    async fn to(&mut self, h: u32, m: u32, s: u32) -> Vec<Round> {
        let ms = (et(h, m, s) - self.now()).num_milliseconds();
        assert!(ms > 0, "the clock only goes forward");
        self.turn(ms as Millis).await
    }

    /// The conversion orders IBKR was sent: (order id, USD, limit, status).
    fn fx(&self) -> Vec<(i32, f64, Option<f64>, K)> {
        self.ibkr
            .fx_orders()
            .into_iter()
            .map(|(id, o)| (id, o.order.total_quantity, o.order.limit_price, o.status))
            .collect()
    }

    /// What the cash plan told you.
    fn said(&self) -> Vec<String> {
        self.engine
            .alerts()
            .iter()
            .filter(|a| a.starts_with("Cash plan:"))
            .cloned()
            .collect()
    }

    fn usd(&self) -> Decimal {
        self.engine.desk().ledger().cash(Currency::Usd)
    }

    /// Up to 8:30:00 with a fresh quote, when the order goes. Returns its order id.
    async fn sent(&mut self) -> i32 {
        self.to(8, 29, 59).await;
        assert!(self.fx().is_empty(), "nothing before 8:30");
        self.quote("1.40012");
        self.to(8, 30, 0).await;
        let fx = self.fx();
        assert_eq!(fx.len(), 1, "{fx:?} {:?}", self.engine.alerts());
        fx[0].0
    }
}

#[tokio::test]
async fn the_morning_conversion_goes_at_half_past_eight_and_is_booked_once() {
    let mut w = World::morning().await;
    let id = w.sent().await;
    // One Day BUY limit for the gap, at the ask rounded up to the pair's tick.
    let (_, o) = w.ibkr.fx_orders().remove(0);
    assert_eq!(o.order.action, Action::Buy);
    assert_eq!(o.order.order_type, "LMT");
    assert_eq!(o.order.tif, IbTif::Day);
    assert_eq!(o.order.total_quantity, 28_800.0);
    assert_eq!(o.order.limit_price, Some(1.40015));
    assert_eq!(o.order.order_ref, DAY);
    assert_eq!(o.order.account, PAPER_ACCOUNT);
    assert_eq!(w.ibkr.with(|b| b.tick_asked), 1);
    let sent = w.actions("FX_ORDER_SENT");
    assert_eq!(sent.len(), 1);
    for part in [
        r#""reference":"FX:2026-12-01""#,
        r#""usd":"28800""#,
        r#""limit_cad_per_usd":"1.40015""#,
        r#""ask":"1.40012""#,
        r#""tick":"0.00005""#,
        r#""usd_held":"1200""#,
        r#""cad_at_ibkr":"100000""#,
        r#""settings_usd":"30000""#,
    ] {
        assert!(sent[0].contains(part), "{part} in {}", sent[0]);
    }
    // Sent is not bought: the books don't change until the order has ended.
    assert_eq!(w.usd(), d("1200"));
    w.turn(1_000).await;
    assert_eq!(w.fx().len(), 1, "one order, not one a tick");
    assert_eq!(w.usd(), d("1200"));

    // IBKR fills it a little under the limit and charges USD 2.
    w.ibkr.fill_fx(id, 28_800.0, Some(1.40013)).unwrap();
    w.turn(1_000).await;
    let ledger = w.engine.desk().ledger();
    assert_eq!(ledger.cash(Currency::Usd), d("29998"));
    assert_eq!(ledger.cash(Currency::Cad), d("0"));
    assert_eq!(ledger.conversions().len(), 1);
    let fx = &ledger.conversions()[0];
    assert_eq!((fx.from, fx.to), (Currency::Cad, Currency::Usd));
    assert_eq!((fx.from_amount, fx.to_amount), (d("40323.744"), d("28800")));
    assert_eq!((fx.fee, fx.fee_currency), (d("2"), Currency::Usd));
    assert_eq!(
        (fx.source, fx.reason),
        (RateSource::BrokerFill, FxReason::Broker)
    );
    assert_eq!(fx.at, w.now());
    let kinds: Vec<EntryKind> = ledger.entries().iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        vec![
            EntryKind::BrokerSync,
            EntryKind::BrokerSync,
            EntryKind::FxConvert,
            EntryKind::FxConvert,
            EntryKind::FxFee
        ]
    );
    ledger.check().unwrap();
    let booked = w.actions("FX_CONVERTED");
    assert_eq!(booked.len(), 1);
    for part in [
        r#""usd":"28800""#,
        r#""cad":"40323.74400""#,
        r#""cad_per_usd":"1.40013""#,
        r#""commission":"2""#,
        r#""commission_currency":"USD""#,
        r#""commission_estimated":false"#,
        r#""fills":1"#,
    ] {
        assert!(booked[0].contains(part), "{part} in {}", booked[0]);
    }
    assert_eq!(
        w.said(),
        vec![
            "Cash plan: bought USD 28800 for CAD 40323.74 (1.40013 CAD for one USD), commission USD 2.00."
                .to_string()
        ]
    );

    // The next check with IBKR agrees: the cash matches, and the currency position IBKR now shows is no stock.
    let rounds = w.turn(PERIOD_MS).await;
    assert_eq!(rounds.len(), 1);
    assert_eq!(rounds[0].outcome, Outcome::Ok, "{:?}", rounds[0]);
    assert!(rounds[0].differences.is_empty(), "{:?}", rounds[0]);
    assert!(w.engine.bot().triggers().is_empty());
    assert_eq!(w.engine.desk().entry_cash(), Some(d("29998")));
    assert_eq!(w.ibkr.with(|b| b.usd), d("29998"));
    // Nothing more that morning or that day: one order, one conversion, one alert.
    for _ in 0..4 {
        w.quote("1.40012");
        w.turn(PERIOD_MS).await;
    }
    assert_eq!(w.fx().len(), 1);
    assert_eq!(w.engine.desk().ledger().conversions().len(), 1);
    assert_eq!(w.actions("FX_ORDER_SENT").len(), 1);
    assert_eq!(w.said().len(), 1);
    assert!(w.ibkr.with(|b| b.broken.is_empty()));
}

#[tokio::test]
async fn nothing_is_sent_without_an_amount_in_settings() {
    let mut w = World::morning_with("1200", "100000", "0").await;
    for (h, m) in [(8, 30), (8, 40), (8, 55), (9, 0)] {
        w.quote("1.40012");
        w.to(h, m, 0).await;
    }
    assert!(w.fx().is_empty());
    assert_eq!(w.ibkr.with(|b| b.tick_asked), 0);
    assert!(w.said().is_empty());
    assert!(w.actions("FX_ORDER_NOT_SENT").is_empty());
}

#[tokio::test]
async fn nothing_is_sent_when_the_account_holds_the_usd() {
    // USD 600 short of the amount: under USD 1,000, not worth an order.
    let mut w = World::morning_with("29400", "100000", "30000").await;
    for (h, m) in [(8, 30), (8, 40), (8, 55), (9, 0)] {
        w.quote("1.40012");
        w.to(h, m, 0).await;
    }
    assert!(w.fx().is_empty());
    assert!(w.said().is_empty());
    assert!(w.actions("FX_ORDER_NOT_SENT").is_empty());
}

#[tokio::test]
async fn a_small_gap_is_bought_as_idealpros_minimum_when_cad_allows() {
    let mut w = World::morning_with("20000", "100000", "30000").await;
    w.sent().await;
    assert_eq!(w.fx()[0].1, 25_000.0);
    // With CAD for the gap only, the gap.
    let mut w = World::morning_with("20000", "20000", "30000").await;
    w.sent().await;
    assert_eq!(w.fx()[0].1, 10_000.0);
}

#[tokio::test]
async fn the_usd_counted_is_the_lower_of_the_books_and_ibkrs() {
    // IBKR shows USD 20 less than the books (inside the cash tolerance): the gap is from IBKR's figure.
    let mut w = World::morning_with("1200", "100000", "30000").await;
    w.ibkr.with(|b| b.usd = d("1180"));
    w.sent().await;
    assert_eq!(w.fx()[0].1, 28_820.0);
    // IBKR shows USD 20 more than the books: USD not booked yet is not counted, so the gap is from the books.
    let mut w = World::morning_with("1200", "100000", "30000").await;
    w.ibkr.with(|b| b.usd = d("1220"));
    w.sent().await;
    assert_eq!(w.fx()[0].1, 28_800.0);
}

#[tokio::test]
async fn without_the_cad_no_order_goes_and_you_are_told_once() {
    let mut w = World::morning_with("1200", "900", "30000").await;
    w.to(8, 29, 59).await;
    w.quote("1.40012");
    w.to(8, 30, 0).await;
    assert!(w.fx().is_empty());
    assert_eq!(
        w.said(),
        vec![
            "Cash plan: the account is USD 28800 short of the USD 30000 in Settings, and the CAD 900 at IBKR \
             pays for only USD 638, so no USD.CAD order went."
                .to_string()
        ]
    );
    // CAD arriving later that morning changes nothing: the plan spoke for the day.
    w.ibkr.with(|b| b.cad = d("100000"));
    for (h, m) in [(8, 36), (8, 42), (8, 56)] {
        w.quote("1.40012");
        w.to(h, m, 0).await;
    }
    assert!(w.fx().is_empty());
    assert_eq!(w.said().len(), 1);
}

#[tokio::test]
async fn the_order_is_repriced_once_after_a_minute() {
    let mut w = World::morning().await;
    let id = w.sent().await;
    // The ask moves up. Before the minute is over the order stays.
    w.quote("1.40031");
    w.to(8, 30, 59).await;
    assert_eq!(w.fx()[0].2, Some(1.40015));
    w.quote("1.40031");
    w.to(8, 31, 0).await;
    assert_eq!(w.fx(), vec![(id, 28_800.0, Some(1.40035), K::Submitted)]);
    let repriced = w.actions("FX_ORDER_REPRICED");
    assert_eq!(repriced.len(), 1);
    assert!(
        repriced[0].contains(r#""from":"1.40015""#) && repriced[0].contains(r#""to":"1.40035""#),
        "{}",
        repriced[0]
    );
    // Once: a later move is not followed.
    w.quote("1.40090");
    w.to(8, 32, 30).await;
    w.quote("1.40090");
    w.to(8, 34, 0).await;
    assert_eq!(w.fx()[0].2, Some(1.40035));
    assert_eq!(w.actions("FX_ORDER_REPRICED").len(), 1);
    // The same order all along: IBKR saw one order changed, not two.
    assert_eq!(w.fx().len(), 1);
    assert!(w.ibkr.with(|b| b.broken.is_empty()));
    assert!(w.said().is_empty());
}

#[tokio::test]
async fn an_ask_that_has_not_moved_or_is_stale_sends_no_new_price() {
    let mut w = World::morning().await;
    w.sent().await;
    let arrived = w.ibkr.with(|b| b.arrived.len());
    // The same ask a minute on: nothing to send, and the one re-price is used up.
    w.quote("1.40012");
    w.to(8, 31, 0).await;
    assert_eq!(w.ibkr.with(|b| b.arrived.len()), arrived);
    w.quote("1.40031");
    w.to(8, 31, 30).await;
    assert_eq!(w.fx()[0].2, Some(1.40015));
    assert!(w.actions("FX_ORDER_REPRICED").is_empty());

    // No quote for over a minute: the old ask is not a price to send.
    let mut w = World::morning().await;
    w.sent().await;
    w.to(8, 31, 1).await;
    assert_eq!(w.fx()[0].2, Some(1.40015));
    w.quote("1.40031");
    w.to(8, 31, 30).await;
    assert_eq!(
        w.fx()[0].2,
        Some(1.40015),
        "the minute's one re-price has passed"
    );
}

#[tokio::test]
async fn an_order_not_filled_in_five_minutes_is_cancelled_with_an_alert() {
    let mut w = World::morning().await;
    let id = w.sent().await;
    // Part of it fills.
    w.ibkr.fill_fx(id, 10_000.0, Some(1.40014)).unwrap();
    w.quote("1.40012");
    w.to(8, 34, 59).await;
    assert_eq!(w.fx()[0].3, K::Submitted);
    assert!(w.ibkr.with(|b| b.cancel_calls.is_empty()));
    assert_eq!(w.usd(), d("1200"), "not booked while it can still fill");
    w.to(8, 35, 0).await;
    assert_eq!(w.ibkr.with(|b| b.cancel_calls.clone()), vec![id]);
    assert_eq!(w.fx()[0].3, K::Cancelled);
    assert_eq!(
        w.said(),
        vec![
            "Cash plan: the USD.CAD order didn't fill in time and was cancelled. USD 10000 of USD 28800 was \
             bought at up to 1.40015 CAD. Entries spend only the USD there is."
                .to_string()
        ]
    );
    let cancelled = w.actions("FX_ORDER_CANCELLED");
    assert_eq!(cancelled.len(), 1);
    assert!(
        cancelled[0].contains(r#""filled_usd":"10000""#),
        "{}",
        cancelled[0]
    );
    // What did fill is booked once IBKR says the order is over.
    w.turn(1_000).await;
    assert_eq!(w.usd(), d("11198"));
    assert_eq!(
        w.engine.desk().ledger().conversions()[0].to_amount,
        d("10000")
    );
    assert_eq!(w.said().len(), 2);
    assert!(
        w.said()[1].contains("bought USD 10000 for CAD 14001.40 "),
        "{:?}",
        w.said()
    );
    // The cancel is asked once and no second order follows, though USD is still short.
    for _ in 0..3 {
        w.quote("1.40012");
        w.turn(PERIOD_MS).await;
    }
    assert_eq!(w.ibkr.with(|b| b.cancel_calls.len()), 1);
    assert_eq!(w.fx().len(), 1);
    assert_eq!(w.engine.desk().ledger().conversions().len(), 1);
    w.engine.desk().ledger().check().unwrap();
}

#[tokio::test]
async fn an_order_cancelled_with_nothing_bought_books_nothing() {
    let mut w = World::morning().await;
    w.sent().await;
    w.to(8, 35, 0).await;
    w.turn(1_000).await;
    w.turn(PERIOD_MS).await;
    assert_eq!(w.usd(), d("1200"));
    assert!(w.engine.desk().ledger().conversions().is_empty());
    assert!(w.actions("FX_CONVERTED").is_empty());
    assert_eq!(w.actions("FX_ORDER_ENDED").len(), 1);
    // The cancel's alert said it; there is no second one.
    assert_eq!(w.said().len(), 1);
    assert!(w.said()[0].contains("USD 0 of USD 28800"), "{:?}", w.said());
}

#[tokio::test]
async fn the_cash_check_waits_while_a_conversion_is_on_its_way() {
    let mut w = World::morning().await;
    let id = w.sent().await;
    // Half fills at once. The books don't hold it yet, so IBKR's USD is far above them for two checks.
    w.ibkr.fill_fx(id, 14_000.0, Some(1.40014)).unwrap();
    let mut checks = Vec::new();
    for (m, s) in [(31, 0), (32, 0), (33, 0), (34, 0), (34, 59)] {
        w.quote("1.40012");
        w.engine.ask_for_check();
        checks.extend(w.to(8, m, s).await);
    }
    assert_eq!(checks.len(), 5);
    for r in &checks {
        assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
        assert!(r.differences.is_empty(), "{r:?}");
    }
    assert!(w.engine.bot().triggers().is_empty());
    // Entries may spend the lower figure meanwhile: the books', which don't have the USD yet.
    assert_eq!(w.engine.desk().entry_cash(), Some(d("1200")));
    // Cancelled at 8:35 and booked: the two agree again.
    w.to(8, 35, 0).await;
    w.turn(1_000).await;
    assert_eq!(w.usd(), d("15198"));
    w.engine.ask_for_check();
    let rounds = w.turn(1_000).await;
    assert_eq!(rounds[0].outcome, Outcome::Ok, "{:?}", rounds[0]);
    assert_eq!(w.engine.desk().entry_cash(), Some(d("15198")));
    assert!(!w.engine.bot().triggers().contains(&Trigger::Unexpected));
}

// ---- The commission ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_commission_in_cad_is_booked_in_cad() {
    let mut w = World::morning().await;
    w.ibkr.with(|b| b.fx_commission = Some((2.8, "CAD".into())));
    let id = w.sent().await;
    w.ibkr.fill_fx(id, 28_800.0, Some(1.4)).unwrap();
    w.turn(1_000).await;
    let ledger = w.engine.desk().ledger();
    assert_eq!(ledger.cash(Currency::Usd), d("30000"));
    assert_eq!(ledger.cash(Currency::Cad), d("0"));
    let fx = &ledger.conversions()[0];
    assert_eq!((fx.fee, fx.fee_currency), (d("2.8"), Currency::Cad));
    // The CAD brought in pays for the USD and the commission.
    assert_eq!(ledger.entries()[1].amount, d("40322.8"));
    ledger.check().unwrap();
    assert!(
        w.said()[0].ends_with("commission CAD 2.80."),
        "{:?}",
        w.said()
    );
    let rounds = w.turn(PERIOD_MS).await;
    assert_eq!(rounds[0].outcome, Outcome::Ok, "{:?}", rounds[0]);
}

#[tokio::test]
async fn a_late_commission_is_waited_for_a_minute() {
    let mut w = World::morning().await;
    w.ibkr.with(|b| {
        b.hold_commissions = true;
        b.fx_commission = Some((2.35, "USD".into()));
    });
    let id = w.sent().await;
    w.ibkr.fill_fx(id, 28_800.0, Some(1.4)).unwrap();
    // The report is in IBKR's lists already, where the plan looks when the order ends: it has it at once.
    w.turn(1_000).await;
    assert_eq!(w.usd(), d("29997.65"));
    assert!(
        w.said()[0].ends_with("commission USD 2.35."),
        "{:?}",
        w.said()
    );
}

#[tokio::test]
async fn a_commission_ibkr_never_reports_is_estimated_after_a_minute() {
    let mut w = World::morning().await;
    w.ibkr.with(|b| b.hold_commissions = true);
    let id = w.sent().await;
    w.ibkr.fill_fx(id, 28_800.0, Some(1.4)).unwrap();
    // Not on the stream and not in the lists either.
    w.ibkr.with(|b| b.commissions.clear());
    w.to(8, 30, 1).await;
    assert_eq!(w.usd(), d("1200"), "waiting for the commission");
    w.to(8, 31, 0).await;
    assert_eq!(w.usd(), d("1200"));
    assert!(w.said().is_empty());
    w.to(8, 31, 1).await;
    // IBKR's list price: USD 2.00 on anything up to USD 100,000.
    assert_eq!(w.usd(), d("29998"));
    assert_eq!(
        w.said(),
        vec![
            "Cash plan: bought USD 28800 for CAD 40320.00 (1.4 CAD for one USD), commission USD 2.00 \
             (estimated: IBKR hasn't reported it)."
                .to_string()
        ]
    );
    assert!(w.actions("FX_CONVERTED")[0].contains(r#""commission_estimated":true"#));
    // The report arriving afterwards books nothing more.
    w.ibkr.send_late_commissions();
    w.turn(1_000).await;
    w.turn(PERIOD_MS).await;
    assert_eq!(w.usd(), d("29998"));
    assert_eq!(w.engine.desk().ledger().conversions().len(), 1);
}

#[tokio::test]
async fn a_commission_that_comes_within_the_minute_is_ibkrs_own() {
    let mut w = World::morning().await;
    w.ibkr.with(|b| {
        b.hold_commissions = true;
        b.fx_commission = Some((2.35, "USD".into()));
    });
    let id = w.sent().await;
    w.ibkr.fill_fx(id, 28_800.0, Some(1.4)).unwrap();
    let held = w.ibkr.with(|b| std::mem::take(&mut b.commissions));
    w.to(8, 30, 20).await;
    assert_eq!(w.usd(), d("1200"));
    // It arrives on the stream 30 seconds after the fill.
    w.ibkr.with(|b| b.commissions = held);
    w.ibkr.send_late_commissions();
    w.to(8, 30, 30).await;
    assert_eq!(w.usd(), d("29997.65"));
    assert!(w.actions("FX_CONVERTED")[0].contains(r#""commission_estimated":false"#));
}

// ---- What stands in the way ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_halted_account_converts_nothing_and_says_why_at_five_to_nine() {
    let mut w = World::morning().await;
    let (now, mono) = (w.now(), w.mono);
    w.engine.halt(ops::audit::Actor::User, now, mono).await;
    for (h, m, s) in [(8, 30, 0), (8, 40, 0), (8, 55, 0)] {
        w.quote("1.40012");
        w.to(h, m, s).await;
        assert!(w.fx().is_empty());
        assert!(
            w.said().is_empty(),
            "nothing is said while it could still go"
        );
    }
    w.quote("1.40012");
    w.to(8, 55, 1).await;
    assert!(w.fx().is_empty());
    assert_eq!(
        w.said(),
        vec![
            "Cash plan: the account holds USD 1200 and Settings asks for USD 30000, but no USD.CAD order \
             went this morning: the account is halted. Entries spend only the USD there is."
                .to_string()
        ]
    );
    assert_eq!(w.actions("FX_ORDER_NOT_SENT").len(), 1);
    // Once.
    w.quote("1.40012");
    w.to(8, 58, 0).await;
    assert_eq!(w.said().len(), 1);
    assert!(w.fx().is_empty());
}

#[tokio::test]
async fn without_a_fresh_quote_no_order_goes() {
    let mut w = World::morning().await;
    // The last quote is from 8:00:01.
    w.to(8, 30, 0).await;
    w.to(8, 31, 0).await;
    assert!(w.fx().is_empty());
    // A quote arrives: the order goes at the next look, a quarter of a minute after the last try at most.
    w.quote("1.40012");
    w.to(8, 31, 15).await;
    assert_eq!(w.fx().len(), 1);
    assert!(w.said().is_empty());

    // None all morning: said once the window has passed.
    let mut w = World::morning().await;
    w.to(8, 30, 0).await;
    w.to(8, 55, 1).await;
    assert!(w.fx().is_empty());
    assert_eq!(w.said().len(), 1);
    assert!(
        w.said()[0].contains("there is no USD.CAD quote under 60 seconds old"),
        "{:?}",
        w.said()
    );
}

#[tokio::test]
async fn an_open_trigger_holds_the_conversion_back() {
    let mut w = World::morning().await;
    // Shares the bot never bought: after the second look the bot is suspended with the unexpected trigger.
    w.ibkr.with(|b| b.shares = 50.0);
    w.to(8, 10, 0).await;
    w.to(8, 20, 0).await;
    assert!(w.engine.bot().triggers().contains(&Trigger::Unexpected));
    w.quote("1.40012");
    w.to(8, 30, 0).await;
    w.quote("1.40012");
    w.to(8, 40, 0).await;
    assert!(w.fx().is_empty());
    w.quote("1.40012");
    w.to(8, 55, 1).await;
    assert_eq!(w.said().len(), 1);
    assert!(
        w.said()[0].contains("the bot is held by UNEXPECTED"),
        "{:?}",
        w.said()
    );
}

#[tokio::test]
async fn a_service_started_after_five_to_nine_sends_nothing_that_day() {
    // Settings' amount reaches the engine at 8:56 only, as it does when the service starts then.
    let mut w = World::morning_with("1200", "100000", "0").await;
    w.to(8, 55, 59).await;
    w.quote("1.40012");
    w.engine.set_cash_plan(d("30000"));
    w.to(8, 56, 0).await;
    assert!(w.fx().is_empty());
    assert_eq!(w.said().len(), 1);
    assert!(
        w.said()[0].contains("the service wasn't ready before 8:55"),
        "{:?}",
        w.said()
    );
    w.quote("1.40012");
    w.to(8, 57, 0).await;
    assert!(w.fx().is_empty());
    assert_eq!(w.said().len(), 1);
}

#[tokio::test]
async fn a_start_after_the_open_does_not_bring_the_morning_up() {
    let mut w = World::morning().await;
    w.quote("1.40012");
    w.to(9, 30, 1).await;
    w.quote("1.40012");
    w.to(9, 35, 0).await;
    assert!(w.fx().is_empty());
    assert!(w.said().is_empty());
    assert!(w.actions("FX_ORDER_NOT_SENT").is_empty());
}

#[tokio::test]
async fn a_send_that_fails_uses_the_day_up_and_says_so() {
    let mut w = World::morning().await;
    w.to(8, 29, 59).await;
    // The request doesn't arrive.
    let n = w.ibkr.with(|b| b.place_calls) + 1;
    w.ibkr.with(|b| b.place_fails = Some((n, false)));
    w.quote("1.40012");
    w.to(8, 30, 0).await;
    assert!(w.fx().is_empty(), "it never arrived");
    // The lists show no such order: it has ended with nothing bought, and it is not sent again today.
    for (m, s) in [(30, 1), (30, 20), (31, 0), (36, 0)] {
        w.quote("1.40012");
        w.to(8, m, s).await;
    }
    assert!(w.fx().is_empty());
    assert_eq!(w.said().len(), 1, "{:?}", w.said());
    assert!(
        w.said()[0].contains("ended with nothing bought")
            && w.said()[0].contains("the socket closed"),
        "{:?}",
        w.said()
    );
    assert_eq!(w.usd(), d("1200"));
}

#[tokio::test]
async fn an_order_ibkr_rejects_is_said_and_nothing_is_booked() {
    let mut w = World::morning().await;
    let id = w.sent().await;
    w.ibkr.reject(id, "insufficient CAD");
    w.turn(1_000).await;
    w.turn(1_000).await;
    assert_eq!(
        w.said(),
        vec![
            "Cash plan: the USD.CAD order ended with nothing bought (IBKR: 201: Order rejected - reason: \
             insufficient CAD). Entries spend only the USD there is."
                .to_string()
        ]
    );
    assert_eq!(w.usd(), d("1200"));
    assert!(w.engine.desk().ledger().conversions().is_empty());
    w.quote("1.40012");
    w.to(8, 40, 0).await;
    assert_eq!(w.fx().len(), 1, "not sent again");
    assert_eq!(w.said().len(), 1);
}

#[tokio::test]
async fn a_day_without_a_session_has_no_morning() {
    let mut w = World::morning().await;
    // Saturday 5 December 2026, 8:30 to 9:00 in New York.
    let saturday = (et(8, 30, 0) + TimeDelta::days(4) - w.now()).num_milliseconds();
    w.turn(saturday as Millis).await;
    for _ in 0..6 {
        w.quote("1.40012");
        w.turn(PERIOD_MS).await;
    }
    assert!(w.fx().is_empty());
    assert!(w.said().is_empty());
}

// ---- A restart --------------------------------------------------------------------------------------------------

impl World {
    /// The service restarts: the engine comes back with the books as saved, Settings' amount and a quote.
    async fn again(&mut self) {
        self.restart(
            Box::new(|_: &Call| Err(Failure::timeout("no AI in this test"))),
            settings(),
        )
        .await;
        self.engine.set_cash_plan(d("30000"));
        self.turn(1_000).await;
        self.quote("1.40012");
    }
}

#[tokio::test]
async fn a_restart_finds_the_working_order_and_sends_no_second_one() {
    let mut w = World::morning().await;
    let id = w.sent().await;
    w.to(8, 30, 30).await;
    w.again().await;
    // 8:30:31 now. The order is the day's: followed, not sent again, and not re-priced (it may have been).
    w.quote("1.40031");
    w.to(8, 32, 0).await;
    assert_eq!(w.fx(), vec![(id, 28_800.0, Some(1.40015), K::Submitted)]);
    assert!(w.actions("FX_ORDER_REPRICED").is_empty());
    // Cancelled five minutes after it was found.
    w.quote("1.40012");
    w.to(8, 35, 30).await;
    assert_eq!(w.fx()[0].3, K::Submitted);
    w.to(8, 35, 31).await;
    assert_eq!(w.fx()[0].3, K::Cancelled);
    assert_eq!(w.ibkr.with(|b| b.cancel_calls.clone()), vec![id]);
    assert_eq!(w.fx().len(), 1);
}

#[tokio::test]
async fn a_fill_while_the_service_was_down_is_booked_once_after_the_restart() {
    let mut w = World::morning().await;
    let id = w.sent().await;
    // Nobody is listening when it fills.
    w.ibkr.with(|b| b.hearing = false);
    w.ibkr.fill_fx(id, 28_800.0, Some(1.40013)).unwrap();
    w.ibkr.with(|b| b.hearing = true);
    w.again().await;
    assert_eq!(w.usd(), d("29998"));
    assert_eq!(w.engine.desk().ledger().conversions().len(), 1);
    assert_eq!(w.actions("FX_CONVERTED").len(), 1);
    // And again: the books hold it, so it is not booked a second time, nor is a second order sent.
    w.again().await;
    w.quote("1.40012");
    w.to(8, 40, 0).await;
    assert_eq!(w.usd(), d("29998"));
    assert_eq!(w.engine.desk().ledger().conversions().len(), 1);
    assert_eq!(w.fx().len(), 1);
    w.engine.desk().ledger().check().unwrap();
    let rounds = w.turn(PERIOD_MS).await;
    assert_eq!(rounds[0].outcome, Outcome::Ok, "{:?}", rounds[0]);
}

#[tokio::test]
async fn an_order_found_working_after_nine_is_cancelled_at_once() {
    let mut w = World::morning().await;
    w.to(8, 54, 59).await;
    w.quote("1.40012");
    w.to(8, 55, 0).await;
    let id = w.fx()[0].0;
    // Down from 8:55:10 until 9:00:05.
    w.to(8, 55, 10).await;
    w.mono += 295_000;
    w.again().await;
    assert_eq!(w.ibkr.with(|b| b.cancel_calls.clone()), vec![id]);
    assert_eq!(w.fx()[0].3, K::Cancelled);
}
