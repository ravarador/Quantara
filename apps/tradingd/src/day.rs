//! The Virtual trading day in the service (Doc 5, 5.1; Stage 5, B54): everything around the engine that makes a day
//! run by itself, from the 8:00 earnings fetch to the after-close review, and through the Gateway's and the
//! database's outages.
//!
//! * **The account.** At its start the day reads the Virtual account, its bot and its limits, the AI's monthly cap
//!   and what this month's `ai.[Call]` rows already cost, so the spend counter starts where it was. Until
//!   `tradingctl account add-virtual` has made the account it waits, and says so once an hour.
//! * **The engine** runs in [`engine::driver`]'s loop: the halts first, then prices, health and the database's news,
//!   and the clock every second. After every step the day takes what the step added: each AI call's row is saved in
//!   `ai.[Call]` once its answer has been checked, the engine's alerts go to the dashboard and Telegram, and the
//!   after-close review is saved as a system event and sent as the day's summary.
//! * **Prices** come from the Gateway's market data session (client id 12 on the paper Gateway, Doc 8, 8.2) through
//!   the market data hub, which stores the bars and backfills the gaps. ibapi repairs a dropped link itself, and the
//!   feed resubscribes; when ibapi gives up, or the Gateway isn't there at all, the day connects again with a
//!   back-off, from 1 to 30 seconds. Meanwhile the MarketData check is down, so no entry goes, and stops and
//!   targets keep working in the simulator. USD.CAD's quotes give the engine its rate, and until the first one
//!   comes the MarketData check stays down, so nothing is sized at a made-up rate. The clock's skew against IBKR's
//!   is measured every minute (RISK-3).
//! * **The database's news**, every 15 seconds: your approvals (UNI-3, UNI-4) and the stocks held, each with the
//!   lines it needs on the feed, and the limits in effect (Doc 7, 7.7); and every 15 minutes the earnings dates and
//!   corporate actions. A stock held is followed until it is sold, whether or not an approval still covers it. A
//!   stock's history (60 sessions of daily bars and 10 sessions of 1-minute volumes) is loaded each session from
//!   `md.BarDaily` and `md.Bar1m`; daily bars the database lacks come from IBKR and are kept.
//! * **The morning jobs** on every trading day: Alpha Vantage's earnings calendar at 8:00 (Doc 8, 8.11), then the wide
//!   search that ranks the most traded stocks for the strategy that buys only strong ones ([`strength`]), and the
//!   scanner's list for your approval at 8:30 (UNI-4), all from the scanner's time so they move with the calendar. On
//!   a late start the list comes first and the wide search after it.
//! * **Health.** The service's own heartbeat says whether the database works, and its Disk check how full the disk
//!   is; the day passes both on to the engine, and reports the MarketData and Clock checks to the health page.
//!
//! The day owns no clock: it is given the time ([`Now`]) and measures intervals on Tokio's clock, so a test can run
//! a whole day, outages included, in a few seconds with Tokio's time paused.

use crate::ai_calls::call_row;
use crate::book::Books;
use crate::picks::PickList;
use ai::budget::BudgetPolicy;
use ai::request::CallSettings;
use api::recon::{Ask, DeskLink, DeskState};
use calendar::earnings::Release;
use calendar::{Calendar, Session};
use chrono::{DateTime, Duration as Span, NaiveDate, Utc};
use domain::{AccountId, Bar, BotId, Symbol};
use engine::bot::State;
use engine::bot::Trigger;
use engine::driver::{self, Input, Shown};
use engine::engine::{Advisor, Answer, Call, CallRecord, DayReport, Engine, Failure, Restored};
use engine::picks::{Picked, Verdict};
use engine::universe::{Approval, CorporateAction};
use marketdata::earnings::EarningsStore;
use marketdata::scanner::ScanStore;
use marketdata::{HubEvent, Sink, strength};
use ops::Millis;
use ops::halts::HaltSet;
use ops::health::{Check, Env as HealthEnv, Status};
use ports::{DailyBar, DailyHistory, EarningsSource, HistorySource, MarketDataFeed, ScannerSource};
use risk::Limits;
use rust_decimal::Decimal;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use store::scanner::AiApplied;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tracing::{error, info, warn};

/// The environment the day trades in, as the database names it.
pub const ENV: &str = "VIRTUAL";
/// The currency pair whose quotes give the engine its rate (Doc 8, 8.10).
pub const FX: &str = "USD.CAD";
/// `trd.RiskDecision.EngineVersion` for this build.
pub const ENGINE_VERSION: &str = concat!("tradingd ", env!("CARGO_PKG_VERSION"));

/// How often the approvals and the limits are read.
pub const POLL_EVERY: Duration = Duration::from_secs(15);
/// How often the earnings dates and corporate actions are read again.
pub const SLOW_POLL_EVERY: Duration = Duration::from_secs(15 * 60);
/// How often the morning jobs look whether one is due.
pub const JOBS_EVERY: Duration = Duration::from_secs(20);
/// How often the clock's skew against IBKR's is measured.
pub const SKEW_EVERY: Duration = Duration::from_secs(60);

/// A measurement of the clock's skew still on its way ([`Gateway::skew_ms`]).
type Measuring<'a> = Pin<Box<dyn Future<Output = Result<u64, String>> + Send + 'a>>;
/// How often the database's and the disk's health are passed on to the engine.
pub const HEALTH_EVERY: Duration = Duration::from_secs(2);
/// How long a heartbeat's result counts: the Database check's time to live (Doc 10, 10.5).
pub const DATABASE_FRESH: Duration = Duration::from_secs(30);
/// How long a disk measurement counts: the Disk check's time to live.
pub const DISK_FRESH: Duration = Duration::from_secs(660);
/// How often a write that failed is tried again.
pub const RETRY_EVERY: Duration = Duration::from_secs(5);
/// How long a stop waits for the last rows to be saved.
pub const STOP_GRACE: Duration = Duration::from_secs(5);
/// The engine's input queue. An AI call can hold the engine for half a minute while quotes keep coming.
pub const INPUT_QUEUE: usize = 1 << 16;
/// Daily bars a stock's history holds: enough for the 50-day average (Doc 5, 5.7).
pub const DAILY_SESSIONS: u32 = 60;
/// Fewer daily bars than this, or none from the last session, and they are fetched from IBKR.
pub const MIN_DAILY: usize = 50;
/// The same two for the market's funds: enough for the 200-day average.
pub const FUND_SESSIONS: u32 = 220;
pub const FUND_MIN_DAILY: usize = 200;
/// Sessions of 1-minute volumes a stock's history holds: what relative volume averages over.
pub const VOLUME_SESSIONS: usize = strategy::indicators::REL_VOLUME_SESSIONS;
/// How often a stock whose daily bars couldn't be fetched is tried again.
pub const HISTORY_RETRY: Duration = Duration::from_secs(5 * 60);
/// How many stocks' missing 1-minute sessions IBKR is asked for in one pass of the poll: each takes up to
/// [`VOLUME_SESSIONS`] requests, half a second apart.
pub const MINUTE_FETCHES_A_PASS: usize = 2;
/// The earnings fetch runs this long before the scanner: 8:00 ET (Doc 8, 8.11).
pub const EARNINGS_BEFORE_SCANNER: Span = Span::minutes(30);
/// How long the wide search may ask IBKR for more. It is over a little later, once the last answers are in.
pub const SEARCH_FOR: Duration = Duration::from_secs(12 * 60);
/// The time the wide search needs before the scanner's: the two never run together.
const SEARCH_BEFORE_SCANNER: Span = Span::minutes(15);
/// How often a day the wide search is tried until it works, and how long after a try the next one comes.
pub const SEARCH_TRIES: u32 = 4;
pub const SEARCH_AGAIN: Span = Span::minutes(10);
/// The longest back-off between two attempts to connect to the Gateway.
pub const CONNECT_BACKOFF_MAX: Duration = Duration::from_secs(30);
/// How often an outage that goes on is logged again.
pub const LOG_AGAIN: Duration = Duration::from_secs(10 * 60);

/// The time: UTC, from the PC's clock in the service and from the test's in the tests.
pub type Now = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// What the day reads at its start.
#[derive(Debug, Clone, PartialEq)]
pub struct Setup {
    pub account_id: u128,
    pub bot_id: u128,
    pub starting_cad: Decimal,
    pub limits: Limits,
    /// The cap in force, or the default when none was ever saved.
    pub budget: BudgetPolicy,
    /// What this month's `ai.[Call]` rows cost, in USD.
    pub spent_this_month_usd: Decimal,
}

/// One approval in force, with the instrument it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watched {
    pub approval: Approval,
    pub instrument_id: u128,
}

/// A stock's earlier sessions, from the database.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct History {
    /// Daily bars before the day, oldest first, each with its trading date.
    pub daily: Vec<(NaiveDate, Bar)>,
    /// Each earlier session's 1-minute volumes from the open, oldest session first.
    pub volumes: Vec<Vec<Decimal>>,
    /// The sessions among the last [`VOLUME_SESSIONS`] whose 1-minute bars the database lacks or has only in part,
    /// each from its open to its close, oldest first: what IBKR's history is asked for, so that a stock approved
    /// today has its relative volume today.
    pub minutes_missing: Vec<(DateTime<Utc>, DateTime<Utc>)>,
}

/// The day's side of the database: SQL Server through `store` in the service ([`crate::day_sql::SqlDayStore`]),
/// memory in the tests. Errors are text, for the log.
pub trait DayStore: Send + Sync + 'static {
    /// The Virtual account, its bot and limits, the AI cap and this month's spend; `None` before the account exists.
    fn setup(
        &self,
        now: DateTime<Utc>,
    ) -> impl Future<Output = Result<Option<Setup>, String>> + Send;
    /// The bot's approvals in force on `day`.
    fn universe(
        &self,
        bot: u128,
        day: NaiveDate,
    ) -> impl Future<Output = Result<Vec<Watched>, String>> + Send;
    /// The stocks the account's bot holds, with their instruments. Each keeps its prices, its history and its
    /// earnings dates until it is sold, whether or not an approval still covers it.
    fn held(
        &self,
        account: u128,
        bot: u128,
    ) -> impl Future<Output = Result<BTreeMap<Symbol, u128>, String>> + Send;
    /// The account's limits in effect now; `None` when it has none.
    fn limits(&self, account: u128) -> impl Future<Output = Result<Option<Limits>, String>> + Send;
    /// Virtual's simulator settings saved now: the defaults ("sim-2") while none are saved.
    fn sim_model(&self) -> impl Future<Output = Result<sim::model::Model, String>> + Send {
        async { Ok(sim::model::Model::default()) }
    }
    /// The earnings dates in force from `from` on, by instrument.
    fn earnings(
        &self,
        instruments: &[u128],
        from: NaiveDate,
    ) -> impl Future<Output = Result<BTreeMap<u128, Vec<Release>>, String>> + Send;
    /// The corporate actions with an ex-date or pay date from `from` on.
    fn actions(
        &self,
        from: NaiveDate,
    ) -> impl Future<Output = Result<Vec<CorporateAction>, String>> + Send;
    /// The funds the market's label is read from (Doc 6, 6.3) with their instruments, added the first time. A store
    /// that keeps none has none, and the label stays unknown.
    fn market_funds(&self) -> impl Future<Output = Result<Vec<(Symbol, u128)>, String>> + Send {
        async { Ok(Vec::new()) }
    }
    /// A stock's sessions before `before`: the last `sessions` daily bars and [`VOLUME_SESSIONS`] of volumes.
    fn history(
        &self,
        symbol: &Symbol,
        instrument: u128,
        before: NaiveDate,
        sessions: u32,
    ) -> impl Future<Output = Result<History, String>> + Send;
    /// Keeps daily bars fetched from IBKR.
    fn keep_daily_bars(
        &self,
        instrument: u128,
        bars: &[DailyBar],
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// Keeps 1-minute bars fetched from IBKR's history; returns how many were new. A store that keeps none says 0.
    fn keep_minute_bars(
        &self,
        _instrument: u128,
        _bars: &[Bar],
    ) -> impl Future<Output = Result<u64, String>> + Send {
        async { Ok(0) }
    }
    /// The scanner's suggestions Claude may judge for the bot on `day`, and the Settings for it (V004): off where
    /// a store keeps none.
    fn candidates(
        &self,
        _bot: u128,
        _day: NaiveDate,
    ) -> impl Future<Output = Result<PickList, String>> + Send {
        async { Ok(PickList::default()) }
    }
    /// Keeps one of Claude's verdicts, and approves a pick for its day (`store::scanner::apply_ai_verdict`).
    fn apply_verdict(
        &self,
        _bot: u128,
        _v: &Verdict,
    ) -> impl Future<Output = Result<AiApplied, String>> + Send {
        async { Err("this store keeps no verdicts".to_string()) }
    }
    /// The stocks Claude judged on a day from `from` up to, not including, `before`, whose daily bar for that day
    /// isn't kept yet: the picks report needs them (`store::scanner::ai_outcomes_missing`).
    fn outcomes_missing(
        &self,
        _from: NaiveDate,
        _before: NaiveDate,
    ) -> impl Future<Output = Result<Vec<(u128, Symbol)>, String>> + Send {
        async { Ok(Vec::new()) }
    }
    /// Saves one AI call's row. Saving the same call again changes nothing.
    fn save_call(
        &self,
        row: &store::ai::CallRow,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// One `ops.SystemEvent` row for Virtual.
    fn record_event(
        &self,
        event: &str,
        details: &str,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// At a start: the strategies this build trades with are listed in `ref.Strategy`, and the trades saved before
    /// they were are filed under theirs (`store::strategies`). Returns how many trades were.
    fn list_strategies(&self) -> impl Future<Output = Result<u64, String>> + Send {
        async { Ok(0) }
    }
    /// At a start: the account's daily balances from `since` on, to check ([`crate::balances`]).
    fn balances(
        &self,
        _account: u128,
        _since: NaiveDate,
    ) -> impl Future<Output = Result<store::balances::Saved, String>> + Send {
        async { Ok(store::balances::Saved::default()) }
    }
    /// At a start: the account's books since it last began, for the engine to take the account back from
    /// (`store::book::load`).
    fn load_book(
        &self,
        account: u128,
    ) -> impl Future<Output = Result<store::book::Saved, String>> + Send;
    /// Before a run's first [`DayStore::save_book`]: true when the account has rows from an earlier run, which
    /// are closed off with RESET rows because the engine starts the account again (`store::book::begin_run`).
    fn begin_book(
        &self,
        account: u128,
        at: DateTime<Utc>,
    ) -> impl Future<Output = Result<bool, String>> + Send;
    /// At a start, before the run's first [`DayStore::save_book`]: the orders an earlier run left working are
    /// closed off in the books (`store::book::end_orders`). Returns how many.
    fn end_orders(
        &self,
        account: u128,
        at: DateTime<Utc>,
    ) -> impl Future<Output = Result<u64, String>> + Send;
    /// Saves what one of the engine's steps added to the account's books, whole or not at all. Saving the same
    /// step again changes nothing.
    fn save_book(
        &self,
        account: u128,
        bot: u128,
        step: &store::book::Step,
    ) -> impl Future<Output = Result<(), BookError>> + Send;
    /// One row of the engine's audit chain for `ops.AuditLog`. Saving the same row again changes nothing.
    fn save_audit(&self, row: &AuditRow) -> impl Future<Output = Result<(), BookError>> + Send;
    /// The bot's state, as the dashboard shows it (`trd.Bot.Status`).
    fn bot_status(
        &self,
        bot: u128,
        status: &str,
    ) -> impl Future<Output = Result<(), String>> + Send;
}

/// What a bot's poll of the database reads, whichever environment its account is in: [`DayStore`] has all of it
/// for Virtual, and the Paper day's store ([`crate::paper::PaperStore`]) for Paper.
pub trait Reads: Send + Sync + 'static {
    /// The bot's approvals in force on `day`.
    fn universe(
        &self,
        bot: u128,
        day: NaiveDate,
    ) -> impl Future<Output = Result<Vec<Watched>, String>> + Send;
    /// The stocks the account's bot holds, with their instruments. Each keeps its prices, its history and its
    /// earnings dates until it is sold, whether or not an approval still covers it.
    fn held(
        &self,
        account: u128,
        bot: u128,
    ) -> impl Future<Output = Result<BTreeMap<Symbol, u128>, String>> + Send;
    /// The account's limits in effect now; `None` when it has none.
    fn limits(&self, account: u128) -> impl Future<Output = Result<Option<Limits>, String>> + Send;
    /// Virtual's simulator settings saved now: Virtual's fills and a broker account's shadow both use them.
    fn sim_model(&self) -> impl Future<Output = Result<sim::model::Model, String>> + Send {
        async { Ok(sim::model::Model::default()) }
    }
    fn earnings(
        &self,
        instruments: &[u128],
        from: NaiveDate,
    ) -> impl Future<Output = Result<BTreeMap<u128, Vec<Release>>, String>> + Send;
    fn actions(
        &self,
        from: NaiveDate,
    ) -> impl Future<Output = Result<Vec<CorporateAction>, String>> + Send;
    fn market_funds(&self) -> impl Future<Output = Result<Vec<(Symbol, u128)>, String>> + Send {
        async { Ok(Vec::new()) }
    }
    fn history(
        &self,
        symbol: &Symbol,
        instrument: u128,
        before: NaiveDate,
        sessions: u32,
    ) -> impl Future<Output = Result<History, String>> + Send;
    fn keep_daily_bars(
        &self,
        instrument: u128,
        bars: &[DailyBar],
    ) -> impl Future<Output = Result<(), String>> + Send;
    fn keep_minute_bars(
        &self,
        _instrument: u128,
        _bars: &[Bar],
    ) -> impl Future<Output = Result<u64, String>> + Send {
        async { Ok(0) }
    }
    /// The scanner's suggestions Claude may judge for the bot on `day`, and the Settings for it (V004).
    fn candidates(
        &self,
        _bot: u128,
        _day: NaiveDate,
    ) -> impl Future<Output = Result<PickList, String>> + Send {
        async { Ok(PickList::default()) }
    }
    /// Keeps one of Claude's verdicts, and approves a pick for its day: the one thing here that writes, beside
    /// the daily bars.
    fn apply_verdict(
        &self,
        _bot: u128,
        _v: &Verdict,
    ) -> impl Future<Output = Result<AiApplied, String>> + Send {
        async { Err("this store keeps no verdicts".to_string()) }
    }
}

impl<T: DayStore> Reads for T {
    fn candidates(
        &self,
        bot: u128,
        day: NaiveDate,
    ) -> impl Future<Output = Result<PickList, String>> + Send {
        DayStore::candidates(self, bot, day)
    }
    fn apply_verdict(
        &self,
        bot: u128,
        v: &Verdict,
    ) -> impl Future<Output = Result<AiApplied, String>> + Send {
        DayStore::apply_verdict(self, bot, v)
    }
    fn universe(
        &self,
        bot: u128,
        day: NaiveDate,
    ) -> impl Future<Output = Result<Vec<Watched>, String>> + Send {
        DayStore::universe(self, bot, day)
    }
    fn held(
        &self,
        account: u128,
        bot: u128,
    ) -> impl Future<Output = Result<BTreeMap<Symbol, u128>, String>> + Send {
        DayStore::held(self, account, bot)
    }
    fn limits(&self, account: u128) -> impl Future<Output = Result<Option<Limits>, String>> + Send {
        DayStore::limits(self, account)
    }
    fn sim_model(&self) -> impl Future<Output = Result<sim::model::Model, String>> + Send {
        DayStore::sim_model(self)
    }
    fn earnings(
        &self,
        instruments: &[u128],
        from: NaiveDate,
    ) -> impl Future<Output = Result<BTreeMap<u128, Vec<Release>>, String>> + Send {
        DayStore::earnings(self, instruments, from)
    }
    fn actions(
        &self,
        from: NaiveDate,
    ) -> impl Future<Output = Result<Vec<CorporateAction>, String>> + Send {
        DayStore::actions(self, from)
    }
    fn market_funds(&self) -> impl Future<Output = Result<Vec<(Symbol, u128)>, String>> + Send {
        DayStore::market_funds(self)
    }
    fn history(
        &self,
        symbol: &Symbol,
        instrument: u128,
        before: NaiveDate,
        sessions: u32,
    ) -> impl Future<Output = Result<History, String>> + Send {
        DayStore::history(self, symbol, instrument, before, sessions)
    }
    fn keep_daily_bars(
        &self,
        instrument: u128,
        bars: &[DailyBar],
    ) -> impl Future<Output = Result<(), String>> + Send {
        DayStore::keep_daily_bars(self, instrument, bars)
    }
    fn keep_minute_bars(
        &self,
        instrument: u128,
        bars: &[Bar],
    ) -> impl Future<Output = Result<u64, String>> + Send {
        DayStore::keep_minute_bars(self, instrument, bars)
    }
}

/// Why a step of the books wasn't saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BookError {
    /// The database is away or busy: the same step is tried again.
    Away(String),
    /// The database refused the rows themselves, and would again. The step is dropped with an alert, so the day's
    /// other rows aren't held up behind it.
    Refused(String),
}

/// Everything the day keeps in the database: its own rows, the scanner's and the earnings job's, and the market data
/// hub's bars.
pub trait Store: DayStore + ScanStore + EarningsStore + Sink {}
impl<T: DayStore + ScanStore + EarningsStore + Sink> Store for T {}

/// The Gateway's market data session: IBKR's in the service ([`crate::day_ibkr::IbkrGateway`]), scripted in the
/// tests.
pub trait Gateway: Send + Sync + 'static {
    type Feed: MarketDataFeed + HistorySource + ScannerSource + DailyHistory;
    /// Opens a connection and checks it; why not, in words.
    fn connect(&self) -> impl Future<Output = Result<Arc<Self::Feed>, String>> + Send;
    /// Resolves once the connection is gone for good, with why: ibapi gave up reconnecting.
    fn ended(&self, feed: &Arc<Self::Feed>) -> impl Future<Output = String> + Send;
    /// This PC's clock against IBKR's, in milliseconds.
    fn skew_ms(&self, feed: &Arc<Self::Feed>) -> impl Future<Output = Result<u64, String>> + Send;
}

/// Where the earnings calendar comes from: Alpha Vantage with the key stored in Settings, in the service.
pub trait Earnings: Send + Sync + 'static {
    type Source: EarningsSource;
    /// The source, or why there is none today (no key stored).
    fn source(&self) -> impl Future<Output = Result<Self::Source, String>> + Send;
}

/// The dashboard's alerts and health page.
pub trait Notifier: Send + Sync + 'static {
    /// Something that happened once (Doc 10, 10.9): `trading.virtual`, `ai_budget.virtual` or `summary.virtual`.
    fn event(&self, key: &str, message: &str);
    /// The same for an account in another environment: `trading.paper`, say.
    fn event_for(&self, env: HealthEnv, key: &str, message: &str) {
        let _ = env;
        self.event(key, message);
    }
    /// A health check's state (Doc 10, 10.5).
    fn health(&self, check: Check, status: Status);
    /// A stock's quote as the market data hub passed it on, for the dashboard's open pages to show.
    fn quote(&self, quote: &domain::Quote) {
        let _ = quote;
    }
    /// A stock's complete 1-minute bar, for the same pages.
    fn bar(&self, bar: &Bar) {
        let _ = bar;
    }
}

/// What the service's own checks last found, for the engine: the heartbeat's Database result and the Disk check's
/// free space, each with when it was measured. The service's loops write them; the day reads them.
#[derive(Clone)]
pub struct Taps {
    pub database: watch::Sender<Option<(Status, Instant)>>,
    pub disk: watch::Sender<Option<(Decimal, Instant)>>,
}

impl Default for Taps {
    fn default() -> Self {
        Taps::new()
    }
}

impl Taps {
    pub fn new() -> Taps {
        Taps {
            database: watch::channel(None).0,
            disk: watch::channel(None).0,
        }
    }

    pub fn database(&self, s: Status) {
        self.database.send_replace(Some((s, Instant::now())));
    }

    /// The free space, in percent.
    pub fn disk(&self, free_pct: Decimal) {
        self.disk.send_replace(Some((free_pct, Instant::now())));
    }
}

/// The free space of a disk measurement, in percent to one decimal.
pub fn free_pct(s: ops::disk::Space) -> Option<Decimal> {
    if s.total == 0 {
        return None;
    }
    let tenths = u128::from(s.free) * 1000 / u128::from(s.total);
    Some(Decimal::new(i64::try_from(tenths).ok()?, 1))
}

/// How the day runs.
#[derive(Debug, Clone)]
pub struct DaySettings {
    /// The AI calls' model and effort (Doc 6).
    pub call: CallSettings,
    pub times: calendar::Schedule,
    pub hub: marketdata::Settings,
    /// Abort the process after [`engine::supervisor::WATCHDOG_LIMIT`] without a beat from the engine's loop
    /// (Doc 10, 10.6). Off in the tests, whose time is Tokio's.
    pub watchdog: bool,
}

impl Default for DaySettings {
    fn default() -> Self {
        DaySettings {
            call: CallSettings::doc6(),
            times: calendar::Schedule::default(),
            hub: marketdata::Settings::default(),
            watchdog: false,
        }
    }
}

/// What the day is given.
pub struct Deps<S, G, E, N> {
    pub store: Arc<S>,
    pub gateway: Arc<G>,
    pub earnings: Arc<E>,
    pub notify: Arc<N>,
    /// The service's halts (RISK-4).
    pub halts: watch::Receiver<HaltSet>,
    pub taps: Taps,
    pub now: Now,
    pub settings: DaySettings,
    /// Virtual's link to the dashboard's hold panel.
    pub desk: DeskLink,
}

/// The engine's clock in the loop: the time it is given, and Tokio's monotonic clock.
#[derive(Clone)]
pub struct DayClock {
    now: Now,
    start: Instant,
}

impl DayClock {
    pub fn new(now: Now) -> DayClock {
        DayClock {
            now,
            start: Instant::now(),
        }
    }
}

impl driver::Clock for DayClock {
    fn now(&self) -> DateTime<Utc> {
        (self.now)()
    }
    fn mono(&self) -> Millis {
        Millis::try_from(self.start.elapsed().as_millis()).unwrap_or(Millis::MAX)
    }
}

/// The advisor, beating the watchdog while a call is out: an AI call is bounded by its own timeout (Doc 6), so the
/// loop waiting on it isn't hung.
pub struct Beating<A> {
    inner: A,
    beat: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl<A: Advisor> Advisor for Beating<A> {
    fn ask(&mut self, call: &Call) -> impl Future<Output = Result<Answer, Failure>> + Send {
        let beat = self.beat.clone();
        let asked = self.inner.ask(call);
        async move {
            let ticker = beat.map(|b| {
                tokio::spawn(async move {
                    loop {
                        b();
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    }
                })
            });
            let r = asked.await;
            if let Some(t) = ticker {
                t.abort();
            }
            r
        }
    }
}

impl<A> Beating<A> {
    pub(crate) fn new(inner: A, beat: Option<Arc<dyn Fn() + Send + Sync>>) -> Beating<A> {
        Beating { inner, beat }
    }

    pub fn inner(&self) -> &A {
        &self.inner
    }
}

/// One row of the engine's audit chain on its way to `ops.AuditLog`. The database gives the row its own place in
/// its chain and its own time, so the details carry the engine's: `engine.at`, and `engine.row`, which names the
/// run and the row and keeps a second try from appending it twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRow {
    pub actor: &'static str,
    pub action: String,
    pub env: Option<&'static str>,
    pub entity: Option<(String, u128)>,
    pub details_json: String,
}

/// What the engine and the AI did. What you did, such as approving a stock, is in `ops.AuditLog` already, written
/// where you did it; the engine's chain notes it again each time it reads it, and that copy isn't saved.
pub(crate) fn engines_own(r: &ops::audit::Row) -> bool {
    matches!(
        r.event.actor,
        ops::audit::Actor::System | ops::audit::Actor::Ai
    )
}

pub(crate) fn audit_row(r: &ops::audit::Row, started: DateTime<Utc>) -> AuditRow {
    let mark = json!({
        "at": r.at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "row": format!("{:x}-{}", started.timestamp_millis(), r.seq),
    });
    let parsed = r
        .event
        .details_json
        .as_deref()
        .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok());
    let details = match parsed {
        Some(serde_json::Value::Object(mut o)) => {
            o.insert("engine".into(), mark);
            serde_json::Value::Object(o)
        }
        Some(other) => json!({ "details": other, "engine": mark }),
        None => json!({ "engine": mark }),
    };
    AuditRow {
        actor: r.event.actor.db_name(),
        action: r.event.action.clone(),
        env: r.event.env.map(|e| e.db_name()),
        entity: r.event.entity_type.clone().zip(r.event.entity_id),
        details_json: details.to_string(),
    }
}

/// Where the inputs every engine needs go: the market's prices, the rate, and the health of what the engines
/// share (the database, the disk, the market data session and the clock). The Virtual engine is the first; a
/// Paper engine beside it gets a copy of each.
///
/// The Virtual engine's queue is waited for, as before. The other's is never waited for, so a Paper engine that
/// has stopped taking its inputs can't hold up Virtual: what doesn't fit is dropped and counted. A delayed price
/// never goes to it: only Virtual may trade on those.
#[derive(Clone)]
pub struct Fan {
    first: mpsc::Sender<Input>,
    also: Vec<mpsc::Sender<Input>>,
    dropped: Arc<std::sync::atomic::AtomicU64>,
}

impl Fan {
    pub fn new(first: mpsc::Sender<Input>, also: Option<mpsc::Sender<Input>>) -> Fan {
        Fan::to_all(first, also.into_iter().collect())
    }

    /// The first engine and every broker day beside it.
    pub fn to_all(first: mpsc::Sender<Input>, also: Vec<mpsc::Sender<Input>>) -> Fan {
        Fan {
            first,
            also,
            dropped: Arc::default(),
        }
    }

    /// How many inputs the other engines' full queues didn't take.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// An error when the first engine's loop has ended: nobody takes inputs any more.
    pub async fn send(&self, i: Input) -> Result<(), Closed> {
        let delayed = match &i {
            Input::Bar(b) => b.label == domain::PriceLabel::Delayed,
            Input::Quote(q) => q.label == domain::PriceLabel::Delayed,
            _ => false,
        };
        for also in &self.also {
            if !delayed && let Err(mpsc::error::TrySendError::Full(_)) = also.try_send(i.clone()) {
                let n = self
                    .dropped
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if n.is_multiple_of(10_000) {
                    error!(
                        event = "PAPER_INPUTS_DROPPED",
                        dropped = n + 1,
                        "a broker day's engine isn't taking its inputs: prices and health reports are being dropped"
                    );
                }
            }
        }
        self.first.send(i).await.map_err(|_| Closed)
    }
}

/// The engine's loop has ended, so its queue takes nothing more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Closed;

/// The day of the last wide search, and where it ranked each stock's six-month gain among a hundred.
pub type Ranking = Option<(NaiveDate, BTreeMap<Symbol, Decimal>)>;

/// What the Virtual day shares with a Paper day beside it.
pub struct Shared<F> {
    /// The inputs both engines get, as [`Fan`] copies them.
    pub inputs: mpsc::Receiver<Input>,
    /// For the Paper day's own inputs: its approvals, limits and history, and its Gateway's health.
    pub own: mpsc::Sender<Input>,
    /// The stocks the Paper bot's approvals need prices for.
    pub lines: watch::Sender<Vec<Symbol>>,
    /// The market data session while it is connected, for daily bars the database lacks.
    pub feed: watch::Receiver<Option<Arc<F>>>,
    /// What the morning's wide search found. It stays here for an engine that starts later in the day.
    pub ranking: watch::Receiver<Ranking>,
    pub stop: watch::Receiver<bool>,
}

/// Starts the Paper day on what the Virtual day shares with it.
pub type PaperStart<F> = Box<dyn FnOnce(Shared<F>) -> tokio::task::JoinHandle<()> + Send>;

/// The lines both bots need: one list, each stock once.
async fn both_lines(
    mut a: watch::Receiver<Vec<Symbol>>,
    mut b: watch::Receiver<Vec<Symbol>>,
    out: watch::Sender<Vec<Symbol>>,
) {
    let (mut a_open, mut b_open) = (true, true);
    loop {
        let mut all: Vec<Symbol> = a.borrow_and_update().clone();
        all.extend(b.borrow_and_update().iter().cloned());
        all.sort();
        all.dedup();
        out.send_if_modified(|l| {
            let changed = *l != all;
            if changed {
                *l = all;
            }
            changed
        });
        tokio::select! {
            r = a.changed(), if a_open => a_open = r.is_ok(),
            r = b.changed(), if b_open => b_open = r.is_ok(),
            else => return,
        }
    }
}

/// What a step added, for the writer.
#[derive(Debug, Clone)]
enum Output {
    Call(CallRecord),
    /// Claude's verdicts on the scanner's list, to keep and apply (V004).
    Picks(Picked),
    Alert(String),
    Report(DayReport),
    /// The bot's state, and what holds its entries when something does.
    Status(State, Vec<String>),
    Audit(Box<AuditRow>),
    /// What a step added to the account's books.
    Book(Box<store::book::Step>),
}

/// The session on `date`, if the exchange has one and the calendar covers the date.
fn session_on(cal: &Calendar, date: NaiveDate) -> Option<Session> {
    cal.day(date).ok().and_then(|d| d.session().cloned())
}

/// The holds raised now that the dashboard's panel clears, by their codes, in the engine's order.
pub fn holds(triggers: &BTreeSet<Trigger>) -> Vec<String> {
    triggers
        .iter()
        .filter(|t| t.cleared_on_dashboard())
        .map(|t| t.code().to_string())
        .collect()
}

/// What the panel's clear asks of the engine: none for a code that isn't one of its holds, which the API has
/// already refused.
pub fn hold_input(code: &str, by: String) -> Option<Input> {
    match Trigger::from_code(code) {
        Some(t) if t.cleared_on_dashboard() => Some(Input::ClearHold(t, by)),
        _ => {
            warn!(event = "HOLD_UNKNOWN", hold = %code, "the hold panel asked to clear something that isn't one of its holds");
            None
        }
    }
}

/// Passes on the hold panel's clears to the engine until the day stops. Virtual takes no other ask.
async fn hold_asks(
    mut asks: tokio::sync::broadcast::Receiver<Ask>,
    inputs: mpsc::Sender<Input>,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        let ask = tokio::select! {
            biased;
            _ = stop.wait_for(|s| *s) => return,
            a = asks.recv() => match a {
                Ok(a) => a,
                // A clear that was missed is pressed again: the panel still shows the hold.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            },
        };
        if let Ask::ClearHold { trigger, by } = ask {
            info!(event = "HOLD_CLEAR_ASKED", hold = %trigger, by = %by, "the hold panel asked Virtual to clear a hold");
            if let Some(i) = hold_input(&trigger, by)
                && inputs.send(i).await.is_err()
            {
                return;
            }
        }
    }
}

/// The session before `date`.
pub fn previous_session(cal: &Calendar, date: NaiveDate) -> Option<NaiveDate> {
    cal.previous_session(date).ok().map(|s| s.date)
}

/// Whether `now` is in the hours the day watches the Gateway closely: from the earnings fetch to an hour after the
/// after-close work starts, on a trading day. Outside them a Gateway that's away (its nightly restart, a weekend)
/// is only a warning on the dashboard, never a Telegram alert.
pub fn watched_hours(cal: &Calendar, times: &calendar::Schedule, now: DateTime<Utc>) -> bool {
    let Some(s) = session_on(cal, cal.exchange_date(now)) else {
        return false;
    };
    let p = s.plan(times);
    now >= p.scanner - EARNINGS_BEFORE_SCANNER && now < p.after_close + Span::hours(1)
}

/// Resolves once a stop is asked for, or once nobody can ask any more.
pub(crate) async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

/// Waits `d`, or less if asked to stop. True when asked to stop.
pub(crate) async fn pause(stop: &mut watch::Receiver<bool>, d: Duration) -> bool {
    tokio::select! {
        biased;
        () = stopped(stop) => true,
        () = tokio::time::sleep(d) => false,
    }
}

/// A log line for something that goes on, at most every [`LOG_AGAIN`].
#[derive(Default)]
pub(crate) struct Quiet(Option<Instant>);

impl Quiet {
    pub(crate) fn due(&mut self) -> bool {
        if self.0.is_none_or(|t| t.elapsed() >= LOG_AGAIN) {
            self.0 = Some(Instant::now());
            true
        } else {
            false
        }
    }

    pub(crate) fn reset(&mut self) {
        self.0 = None;
    }
}

/// A log line for a failure that goes on: at once when its reason is new, else at most every [`LOG_AGAIN`].
#[derive(Default)]
struct Reasons {
    quiet: Quiet,
    last: Option<String>,
}

impl Reasons {
    fn due(&mut self, why: &str) -> bool {
        if self.last.as_deref() != Some(why) {
            self.last = Some(why.to_string());
            self.quiet.reset();
        }
        self.quiet.due()
    }

    fn reset(&mut self) {
        self.quiet.reset();
        self.last = None;
    }
}

/// Runs the Virtual day until `stop`, and gives the engine back at the end, or `None` if it never started.
pub async fn run<S, G, E, N, A>(
    deps: Deps<S, G, E, N>,
    advisor: A,
    stop: watch::Receiver<bool>,
) -> Option<Engine<Beating<A>>>
where
    S: Store,
    G: Gateway,
    E: Earnings,
    N: Notifier,
    A: Advisor + 'static,
{
    run_with(deps, advisor, Vec::new(), stop).await
}

/// [`run`], with a broker day beside the Virtual one for each of `brokers` ([`crate::paper`]): Paper's, Live's or
/// both. They share the market data session, its prices and the service's own health checks; each has its own
/// engine, account, books and approvals.
pub async fn run_with<S, G, E, N, A>(
    deps: Deps<S, G, E, N>,
    advisor: A,
    brokers: Vec<PaperStart<G::Feed>>,
    mut stop: watch::Receiver<bool>,
) -> Option<Engine<Beating<A>>>
where
    S: Store,
    G: Gateway,
    E: Earnings,
    N: Notifier,
    A: Advisor + 'static,
{
    let now = deps.now.clone();
    let setup = wait_for_setup(deps.store.as_ref(), &now, &mut stop).await?;
    info!(
        event = "VIRTUAL_DAY_STARTED",
        account = %uuid(setup.account_id),
        bot = %uuid(setup.bot_id),
        starting_cad = %setup.starting_cad,
        spent_this_month_usd = %setup.spent_this_month_usd,
        "the Virtual day is running"
    );
    let _ = deps
        .store
        .record_event(
            "VIRTUAL_DAY_STARTED",
            &json!({
                "account": uuid(setup.account_id),
                "bot": uuid(setup.bot_id),
                "spentThisMonthUsd": setup.spent_this_month_usd.to_string(),
            })
            .to_string(),
        )
        .await;

    // The watchdog (Doc 10, 10.6) on the PC's monotonic clock, beaten after every step and while an AI call is out.
    let origin = std::time::Instant::now();
    let mono = move || Millis::try_from(origin.elapsed().as_millis()).unwrap_or(Millis::MAX);
    let supervisor: Arc<Mutex<Option<engine::supervisor::Supervisor>>> =
        Arc::new(Mutex::new(deps.settings.watchdog.then(|| {
            engine::supervisor::Supervisor::start(
                mono,
                engine::supervisor::WATCHDOG_LIMIT,
                engine::supervisor::WATCHDOG_POLL,
                |age| {
                    error!(
                        event = "WATCHDOG_ABORT",
                        silent_ms = age,
                        "the engine's loop hasn't gone round for over 60 s: aborting, so the service restarts"
                    );
                    std::process::abort();
                },
            )
        })));
    // The account's actor is the engine itself, so its check on the health page (Doc 10, 10.5) is the engine's
    // loop going round: what it last found, for as long as it keeps saying so.
    let (account_tx, account_rx) = watch::channel::<Option<(Status, Instant)>>(None);
    let beat: Option<Arc<dyn Fn() + Send + Sync>> = Some({
        let s = supervisor.clone();
        let account = account_tx.clone();
        let f: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(s) = s.lock().unwrap().as_ref() {
                s.beat(mono());
            }
            // Still alive while an AI call is out: what the actor last found stands.
            account.send_modify(|a| {
                if let Some((_, at)) = a {
                    *at = Instant::now();
                }
            });
        });
        f
    });

    let clock = DayClock::new(now.clone());
    let settings = engine::engine::Settings {
        account: AccountId::from_u128(setup.account_id),
        bot: BotId::from_u128(setup.bot_id),
        starting_cad: setup.starting_cad,
        limits: setup.limits.clone(),
        times: deps.settings.times,
        budget: setup.budget,
        call: deps.settings.call.clone(),
        spent_this_month_usd: setup.spent_this_month_usd,
        strategies: ai::catalogue::Catalogue::offered(domain::Env::Virtual),
    };
    let advisor = Beating {
        inner: advisor,
        beat: beat.clone(),
    };
    // An account with books is taken back from them. One whose books can't be read back whole begins again.
    let started = now();
    let saved = read_books(deps.store.as_ref(), setup.account_id, &mut stop).await?;
    let mut taken_back = None;
    let mut corrected = Vec::new();
    if !saved.cash.is_empty() {
        let mut rebuilt = crate::book::rebuild(&saved, setup.bot_id);
        if let Ok(r) = &mut rebuilt {
            match check_balances(deps.store.as_ref(), &setup, &saved, r).await {
                Ok(days) => corrected = days,
                Err(e) => warn!(
                    event = "BALANCES_UNCHECKED",
                    detail = %e,
                    "the saved daily balances couldn't be checked; the next start tries again"
                ),
            }
        }
        let rebuilt = match rebuilt {
            Ok(r) => match Restored::read(&settings, started, r.ledger.clone(), &r.kept).await {
                Ok(restored) => Ok((r, restored)),
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        };
        match rebuilt {
            Ok(pair) => taken_back = Some(pair),
            Err(m) => {
                error!(
                    event = "VIRTUAL_RESTORE_FAILED",
                    detail = %m,
                    "the Virtual account's books couldn't be taken back: it begins again from its starting capital"
                );
                deps.notify.event(
                    "trading.virtual",
                    &format!(
                        "Virtual: the account couldn't be picked up where it stopped, so it begins again from its \
                         starting capital. Its earlier trades stay in the Journal. Detail: {m}"
                    ),
                );
            }
        }
    }
    let mono_now = driver::Clock::mono(&clock);
    let (made, mut books, book_begun) = match taken_back {
        Some((rebuilt, restored)) => {
            let mut made = Engine::restore(settings, advisor, started, mono_now, restored);
            let mut books = made
                .as_ref()
                .ok()
                .map(|e| Books::resumed(setup.bot_id, started, ENGINE_VERSION, e, &rebuilt));
            if let (Ok(e), Some(b)) = (&mut made, &mut books) {
                let days: Vec<_> = corrected
                    .iter()
                    .map(|(was, is)| (was.as_of, was.equity_cad, is.equity_cad))
                    .collect();
                e.balances_corrected(&days);
                b.correct(corrected.into_iter().map(|(_, is)| is));
            }
            if let Ok(e) = &made {
                let ledger = e.desk().ledger();
                let held: Vec<String> = ledger
                    .positions()
                    .iter()
                    .map(|(s, p)| format!("{} {s}", p.qty.normalize()))
                    .collect();
                info!(
                    event = "VIRTUAL_ACCOUNT_RESTORED",
                    cad = %ledger.cash(domain::Currency::Cad),
                    usd = %ledger.cash(domain::Currency::Usd),
                    positions = %held.join(", "),
                    trades = ledger.trades().len(),
                    "the Virtual account carries on where it stopped; each position's target and stop are placed again"
                );
            }
            (made, books, true)
        }
        None => (
            Engine::new(settings, advisor, started, mono_now),
            Some(Books::new(setup.bot_id, started, ENGINE_VERSION)),
            false,
        ),
    };
    let mut engine = match made {
        Ok(e) => e,
        Err(m) => {
            error!(event = "VIRTUAL_DAY_FAILED", detail = %m, "the Virtual engine didn't start");
            deps.notify.event(
                "trading.virtual",
                &format!("The Virtual engine didn't start: {m}"),
            );
            let _ = stop.wait_for(|s| *s).await;
            return None;
        }
    };
    engine.wait_for_prices();
    // The engine's own health checks start healthy where nothing else reports them: the account's actor is the
    // engine itself.
    engine.report(
        Check::Database,
        Status::Healthy,
        driver::Clock::mono(&clock),
    );

    let (in_tx, in_rx) = mpsc::channel::<Input>(INPUT_QUEUE);
    let (shown_tx, shown_rx) = watch::channel(Shown {
        entries_open: false,
        halted: false,
        state: State::Created,
    });
    let (out_tx, out_rx) = mpsc::unbounded_channel::<Output>();
    let (lines_tx, lines_rx) = watch::channel::<Vec<Symbol>>(fx_only());
    let (feed_tx, feed_rx) = watch::channel::<Option<Arc<G::Feed>>>(None);
    let (ranking_tx, ranking) = watch::channel::<Ranking>(None);
    // Each broker day beside this one gets a copy of the shared inputs, and its lines are followed with
    // Virtual's.
    let mut lines_rx = lines_rx;
    let mut senders = Vec::new();
    let mut paper = Vec::new();
    for start in brokers {
        let (p_tx, p_rx) = mpsc::channel::<Input>(INPUT_QUEUE);
        let (p_lines_tx, p_lines_rx) = watch::channel::<Vec<Symbol>>(Vec::new());
        let (all_tx, all_rx) = watch::channel::<Vec<Symbol>>(fx_only());
        tokio::spawn(both_lines(lines_rx, p_lines_rx, all_tx));
        lines_rx = all_rx;
        paper.push(start(Shared {
            inputs: p_rx,
            own: p_tx.clone(),
            lines: p_lines_tx,
            feed: feed_rx.clone(),
            ranking: ranking.clone(),
            stop: stop.clone(),
        }));
        senders.push(p_tx);
    }
    let fan = Fan::to_all(in_tx.clone(), senders);

    // The hold panel's asks. The panel counts the day as running from the first look on, and only while this
    // listens, so it knows the day is over once the stop ends it.
    let panel = tokio::spawn(hold_asks(deps.desk.listen(), in_tx.clone(), stop.clone()));

    let observer = {
        let desk = deps.desk.clone();
        let out = out_tx.clone();
        let (mut calls, mut alerts, mut reports) = (0usize, 0usize, 0usize);
        let mut picked = 0usize;
        let mut state = None;
        let beat = beat.clone();
        let mut books = books.take().expect("made with the engine");
        let notify = deps.notify.clone();
        let mut reconciled_at = None;
        let mut audited = 0usize;
        move |e: &mut Engine<Beating<A>>| {
            for r in e.audit().rows()[audited..]
                .iter()
                .filter(|r| engines_own(r))
            {
                let _ = out.send(Output::Audit(Box::new(audit_row(r, started))));
            }
            audited = e.audit().len();
            if let Some(b) = &beat {
                b();
            }
            desk.publish(DeskState {
                running: true,
                holds: holds(e.bot().triggers()),
                ..DeskState::default()
            });
            if let Some((status, _)) = e.health_of(Check::Account(HealthEnv::Virtual)) {
                let _ = account_tx.send(Some((status, Instant::now())));
            }
            // Each reconciliation once, when it is made: between two of them the page's own time to live counts.
            if let Some((status, at)) = e.health_of(Check::Reconciled(HealthEnv::Virtual))
                && reconciled_at != Some(at)
            {
                reconciled_at = Some(at);
                notify.health(Check::Reconciled(HealthEnv::Virtual), status);
            }
            for c in &e.calls()[calls..] {
                let _ = out.send(Output::Call(c.clone()));
            }
            calls = e.calls().len();
            for p in &e.picked()[picked..] {
                let _ = out.send(Output::Picks(p.clone()));
            }
            picked = e.picked().len();
            // Today's events that were due before the day started are one alert, not one each: a restart in the
            // evening would otherwise send a dozen.
            let mut missed = Vec::new();
            for a in &e.alerts()[alerts..] {
                match missed_before(a, started) {
                    Some(m) => missed.push(m),
                    None => {
                        let _ = out.send(Output::Alert(a.clone()));
                    }
                }
            }
            if !missed.is_empty() {
                let _ = out.send(Output::Alert(started_late(started, &missed)));
            }
            alerts = e.alerts().len();
            for r in &e.reports()[reports..] {
                let _ = out.send(Output::Report(r.clone()));
            }
            reports = e.reports().len();
            let step = books.step(e);
            if !step.is_empty() {
                let _ = out.send(Output::Book(Box::new(step)));
            }
            // Again when what holds the entries changes, so the log names each cause as it comes and goes.
            let s = (e.bot().state(), e.bot().triggers().clone());
            if state.as_ref() != Some(&s) {
                let _ = out.send(Output::Status(s.0, e.held_by()));
                state = Some(s);
            }
        }
    };
    let driver = tokio::spawn(driver::run_observed(
        engine,
        deps.halts.clone(),
        in_rx,
        clock.clone(),
        shown_tx,
        observer,
    ));
    let writer = tokio::spawn(writer(
        deps.store.clone(),
        deps.notify.clone(),
        Ids {
            account: setup.account_id,
            bot: setup.bot_id,
            started,
            book_begun,
            orders_ended: false,
            refusal_told: false,
        },
        out_rx,
    ));
    let entries = tokio::spawn(watch_entries(shown_rx));
    let account = tokio::spawn(account_health(
        deps.notify.clone(),
        account_rx,
        stop.clone(),
    ));
    let market = tokio::spawn(market_data(
        deps.gateway.clone(),
        deps.store.clone(),
        deps.notify.clone(),
        deps.settings.clone(),
        now.clone(),
        fan.clone(),
        lines_rx,
        feed_tx,
        stop.clone(),
    ));
    let poll = tokio::spawn(database_poll(
        deps.store.clone(),
        "VIRTUAL",
        setup.clone(),
        now.clone(),
        in_tx.clone(),
        lines_tx,
        feed_rx.clone(),
        stop.clone(),
    ));
    let jobs = tokio::spawn(morning_jobs(
        deps.store.clone(),
        deps.earnings.clone(),
        deps.notify.clone(),
        deps.settings.times,
        now.clone(),
        in_tx.clone(),
        ranking_tx,
        feed_rx,
        stop.clone(),
    ));
    let health = tokio::spawn(pass_health(deps.taps.clone(), fan.clone(), stop.clone()));
    drop(fan);
    drop(in_tx);
    drop(out_tx);

    let _ = stop.wait_for(|s| *s).await;
    info!(
        event = "VIRTUAL_DAY_STOPPING",
        "the Virtual day is stopping"
    );
    // The watchdog first, so the time the stop takes is never mistaken for a hang.
    drop(supervisor.lock().unwrap().take());
    for t in [&poll, &jobs, &health, &panel] {
        t.abort();
    }
    let _ = tokio::time::timeout(STOP_GRACE, market).await;
    let (_, _, _, _) = (poll.await, jobs.await, health.await, panel.await);
    // Every sender of the engine's inputs is gone now, so its loop ends and gives the engine back.
    let mut engine = match driver.await {
        Ok(e) => e,
        Err(e) => {
            error!(event = "VIRTUAL_DAY_FAILED", detail = %e, "the engine's loop ended with a fault");
            return None;
        }
    };
    // The observer saw every step; the stop itself comes after its last look.
    let audited = engine.audit().len();
    engine.shutdown(now());
    entries.abort();
    account.abort();
    if tokio::time::timeout(STOP_GRACE, writer).await.is_err() {
        warn!(
            event = "VIRTUAL_DAY_UNSAVED",
            "some of the day's rows weren't saved before the stop"
        );
    }
    for r in engine.audit().rows()[audited..]
        .iter()
        .filter(|r| engines_own(r))
    {
        let row = audit_row(r, started);
        let _ = tokio::time::timeout(STOP_GRACE, deps.store.save_audit(&row)).await;
    }
    let _ = tokio::time::timeout(
        STOP_GRACE,
        deps.store
            .bot_status(setup.bot_id, engine.bot().state().db_name()),
    )
    .await;
    for p in paper {
        if tokio::time::timeout(STOP_GRACE * 3, p).await.is_err() {
            warn!(
                event = "PAPER_DAY_STOP_SLOW",
                "a broker day didn't stop in time"
            );
        }
    }
    info!(event = "VIRTUAL_DAY_STOPPED", "the Virtual day stopped");
    Some(engine)
}

/// An engine alert about one of today's events that was due before `started` (the schedule's catch-up on a late
/// start): the event's code and what happened to it, such as `MORNING ran late`. `None` for any other alert.
pub fn missed_before(alert: &str, started: DateTime<Utc>) -> Option<String> {
    let (code, rest, what) = if let Some((code, rest)) = alert.split_once(" ran late: due at ") {
        (code, rest.split_once(", run at ")?.0, "ran late")
    } else {
        let (code, rest) = alert.split_once(" due at ")?;
        (
            code,
            rest.strip_suffix(" was skipped: too late to run")?,
            "skipped",
        )
    };
    if code.is_empty()
        || !code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        return None;
    }
    let due = chrono::NaiveDateTime::parse_from_str(rest, "%Y-%m-%d %H:%M:%S%.f UTC")
        .ok()?
        .and_utc();
    (due < started).then(|| format!("{code} {what}"))
}

/// The one alert for today's events missed before a start.
pub(crate) fn started_late(started: DateTime<Utc>, missed: &[String]) -> String {
    let at = started.with_timezone(&chrono_tz::America::New_York);
    format!(
        "the engine started at {} New York time, after {} of today's events were due: {}",
        at.format("%-I:%M %p"),
        missed.len(),
        missed.join(", ")
    )
}

pub(crate) fn uuid(id: u128) -> String {
    uuid::Uuid::from_u128(id).to_string()
}

fn fx_only() -> Vec<Symbol> {
    vec![Symbol::new(FX).expect("USD.CAD is a symbol")]
}

/// Reads the account until it is there. `None` when asked to stop first.
async fn wait_for_setup<S: DayStore>(
    store: &S,
    now: &Now,
    stop: &mut watch::Receiver<bool>,
) -> Option<Setup> {
    let mut missing = Quiet::default();
    let mut failing = Quiet::default();
    let mut backoff = Duration::from_secs(1);
    loop {
        match store.setup(now()).await {
            Ok(Some(s)) => return Some(s),
            Ok(None) => {
                if missing.due() {
                    warn!(
                        event = "VIRTUAL_NOT_SET_UP",
                        "there is no Virtual account yet: run tradingctl account add-virtual"
                    );
                }
                backoff = Duration::from_secs(60);
            }
            Err(e) => {
                if failing.due() {
                    warn!(event = "VIRTUAL_SETUP_UNREADABLE", detail = %e, "can't read the Virtual account yet");
                }
                backoff = (backoff * 2).min(CONNECT_BACKOFF_MAX);
            }
        }
        if pause(stop, backoff).await {
            return None;
        }
    }
}

/// How long the engine's loop may say nothing before the account's check stops being reported.
const ACCOUNT_QUIET: Duration = Duration::from_secs(10);

/// Reports the Virtual account's check to the health page every 2 seconds, as the engine's loop last found it. A
/// loop that has said nothing for 10 seconds is not vouched for: the reports stop and the page shows the check as
/// stale.
async fn account_health<N: Notifier>(
    notify: Arc<N>,
    account: watch::Receiver<Option<(Status, Instant)>>,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        let last = account.borrow().clone();
        if let Some((status, at)) = last
            && at.elapsed() <= ACCOUNT_QUIET
        {
            notify.health(Check::Account(HealthEnv::Virtual), status);
        }
        if pause(&mut stop, Duration::from_secs(2)).await {
            return;
        }
    }
}

/// The account's saved daily balances against its books: the ones that were saved wrong, each with what it should
/// say ([`crate::balances`]). The engine's notes in `books` get the last of them, which the next day is worked out
/// from.
pub async fn check_balances<S: DayStore>(
    store: &S,
    setup: &Setup,
    saved: &store::book::Saved,
    books: &mut crate::book::Rebuilt,
) -> Result<Vec<(store::balances::Balance, engine::snapshot::Snapshot)>, String> {
    let calendar = Calendar::nyse();
    let Some(first) = saved.cash.first() else {
        return Ok(Vec::new());
    };
    let since = calendar.exchange_date(first.at);
    let days = store.balances(setup.account_id, since).await?;
    let mut kept: serde_json::Value =
        serde_json::from_str(&books.kept).map_err(|e| format!("the engine's notes: {e}"))?;
    let last = kept
        .get("snapshot")
        .filter(|s| !s.is_null())
        .map(engine::snapshot::from_kept)
        .transpose()?;
    let past = crate::book::past(saved, setup.bot_id)?;
    let taken = last.as_ref().map(|s| (s.as_of, s.taken_at));
    let c = crate::balances::corrected(&past, &days, taken, &calendar)?;
    if let (Some(now), Some(before)) = (&c.last, &last)
        && now.as_of == before.as_of
        && now != before
    {
        kept["snapshot"] = engine::snapshot::to_kept(now);
        books.kept = kept.to_string();
    }
    Ok(c.days)
}

/// The account's books at a start, tried again while the database is away. `None` when the service stops first.
async fn read_books<S: DayStore>(
    store: &S,
    account: u128,
    stop: &mut watch::Receiver<bool>,
) -> Option<store::book::Saved> {
    let mut failing = Quiet::default();
    let mut backoff = Duration::from_secs(1);
    loop {
        match store.list_strategies().await {
            Ok(0) => {}
            Ok(n) => info!(
                event = "TRADES_FILED",
                trades = n,
                "trades saved without their strategy are filed under it"
            ),
            Err(e) => {
                warn!(event = "STRATEGIES_NOT_LISTED", detail = %e, "the strategies couldn't be listed in the database")
            }
        }
        match store.load_book(account).await {
            Ok(saved) => return Some(saved),
            Err(e) => {
                if failing.due() {
                    warn!(event = "VIRTUAL_BOOKS_UNREADABLE", detail = %e, "can't read the Virtual account's books yet");
                }
                backoff = (backoff * 2).min(CONNECT_BACKOFF_MAX);
            }
        }
        if pause(stop, backoff).await {
            return None;
        }
    }
}

/// Whose rows the writer saves, and whether this run's books have been begun in the database.
struct Ids {
    account: u128,
    bot: u128,
    started: DateTime<Utc>,
    book_begun: bool,
    /// The orders an earlier run left working have been closed off in the books.
    orders_ended: bool,
    /// The alert about a refused step went out; one a run is enough.
    refusal_told: bool,
}

/// Saves what the engine's steps added, in order, trying again while the database is away; and passes the alerts
/// and the summary on at once. Ends once the engine's loop has ended and everything is saved.
async fn writer<S: Store, N: Notifier>(
    store: Arc<S>,
    notify: Arc<N>,
    ids: Ids,
    mut rx: mpsc::UnboundedReceiver<Output>,
) {
    let mut ids = ids;
    let mut pending: VecDeque<Output> = VecDeque::new();
    let mut open = true;
    let mut failing = Quiet::default();
    loop {
        if open {
            let next = if pending.is_empty() {
                rx.recv().await
            } else {
                tokio::select! {
                    o = rx.recv() => o,
                    () = tokio::time::sleep(RETRY_EVERY) => {
                        flush(&store, notify.as_ref(), &mut ids, &mut pending, &mut failing).await;
                        continue;
                    }
                }
            };
            match next {
                Some(o) => {
                    tell(notify.as_ref(), &o);
                    pending.push_back(o);
                }
                None => open = false,
            }
        }
        flush(
            &store,
            notify.as_ref(),
            &mut ids,
            &mut pending,
            &mut failing,
        )
        .await;
        if !open {
            if pending.is_empty() {
                return;
            }
            tokio::time::sleep(RETRY_EVERY).await;
        }
    }
}

/// An assignment as one log line: which strategy a stock was given, how sure the model was and why. Other audit
/// rows have their own lines already or are in the database only.
pub(crate) fn log_assignment(env: &str, row: &AuditRow) {
    if row.action != "ASSIGNMENT" {
        return;
    }
    let d: serde_json::Value = serde_json::from_str(&row.details_json).unwrap_or_default();
    let text = |k: &str| d.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    info!(
        event = "ASSIGNMENT",
        env,
        symbol = %text("symbol"),
        strategy = %text("strategy"),
        version = d.get("version").and_then(serde_json::Value::as_u64),
        confidence = %text("confidence"),
        why = %text("explanation"),
        "a stock's strategy changed"
    );
}

/// The alerts and the summary, the moment a step adds them.
fn tell<N: Notifier>(notify: &N, o: &Output) {
    match o {
        Output::Alert(text) => {
            warn!(event = "TRADING_ALERT", detail = %text, "the Virtual engine's alert");
            let key = if text.starts_with("ai_budget:") {
                "ai_budget.virtual"
            } else {
                "trading.virtual"
            };
            notify.event(key, &format!("Virtual: {text}"));
        }
        Output::Report(r) => {
            info!(event = "DAY_REVIEWED", session = %r.session, differences = r.differences.len(), "after-close review");
            notify.event("summary.virtual", &r.summary);
            if !r.differences.is_empty() {
                notify.event(
                    "trading.virtual",
                    &format!(
                        "Virtual's reconciliation after the close found differences: {}",
                        r.differences.join("; ")
                    ),
                );
            }
        }
        Output::Status(s, held_by) => {
            info!(
                event = "BOT_STATE",
                state = s.db_name(),
                held_by = %held_by.join(" | "),
                "the Virtual bot's state"
            );
        }
        Output::Audit(row) => log_assignment("VIRTUAL", row),
        Output::Book(_) | Output::Picks(_) => {}
        Output::Call(c) => {
            info!(
                event = "AI_CALL",
                purpose = c.purpose.db_name(),
                outcome = c.outcome,
                cost_usd = %c.cost_usd,
                attempt = c.attempt,
                "an AI call ended"
            );
        }
    }
}

/// Saves the pending rows in order, stopping at the first failure so nothing is saved out of order.
async fn flush<S: Store, N: Notifier>(
    store: &Arc<S>,
    notify: &N,
    ids: &mut Ids,
    pending: &mut VecDeque<Output>,
    failing: &mut Quiet,
) {
    let bot_id = ids.bot;
    while let Some(o) = pending.front() {
        let r = match o {
            Output::Call(c) => {
                let id = call_id(c, bot_id);
                store.save_call(&call_row(c, id, bot_id, ENV)).await
            }
            Output::Picks(p) => {
                match crate::picks::keep(store.as_ref(), "virtual", bot_id, p).await {
                    Ok(k) => {
                        notify.event("trading.virtual", &k.words("Virtual"));
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            }
            Output::Report(r) => {
                let details = json!({
                    "session": r.session.to_string(),
                    "differences": r.differences,
                    "equityCad": r.snapshot.equity_cad.round_dp(2).to_string(),
                    "summary": r.summary,
                    "auditAnchor": { "seq": r.anchor.0, "hash": r.anchor.1 },
                });
                store
                    .record_event("DAY_REVIEWED", &details.to_string())
                    .await
            }
            Output::Status(s, _) => store.bot_status(bot_id, s.db_name()).await,
            Output::Alert(_) => Ok(()),
            Output::Audit(row) => match store.save_audit(row).await {
                Ok(()) => Ok(()),
                Err(BookError::Away(e)) => Err(e),
                Err(BookError::Refused(e)) => {
                    error!(
                        event = "AUDIT_REFUSED",
                        action = %row.action,
                        detail = %e,
                        "the database refused a row of the engine's audit chain; it is not saved"
                    );
                    Ok(())
                }
            },
            Output::Book(step) => {
                // First, once: what an earlier run left working ended with it.
                let ended = match ids.orders_ended {
                    true => Ok(()),
                    false => store.end_orders(ids.account, ids.started).await.map(|n| {
                        ids.orders_ended = true;
                        if n > 0 {
                            info!(
                                event = "VIRTUAL_ORDERS_ENDED",
                                orders = n,
                                "orders an earlier run left working are closed off in the books"
                            );
                        }
                    }),
                };
                let begun = match (ended, ids.book_begun) {
                    (Err(e), _) => Err(e),
                    (Ok(()), true) => Ok(()),
                    (Ok(()), false) => store
                        .begin_book(ids.account, ids.started)
                        .await
                        .map(|earlier| {
                            ids.book_begun = true;
                            if earlier {
                                warn!(
                                    event = "VIRTUAL_ACCOUNT_BEGINS_AGAIN",
                                    "the Virtual account has rows from an earlier run: its cash is reset in the \
                                     books and it starts again from its starting capital"
                                );
                            }
                        }),
                };
                match begun {
                    Ok(()) => match store.save_book(ids.account, ids.bot, step).await {
                        Ok(()) => Ok(()),
                        Err(BookError::Away(e)) => Err(e),
                        Err(BookError::Refused(e)) => {
                            error!(
                                event = "BOOK_REFUSED",
                                detail = %e,
                                "the database refused a step of the Virtual account's books; it is not saved"
                            );
                            if !ids.refusal_told {
                                ids.refusal_told = true;
                                notify.event(
                                    "trading.virtual",
                                    &format!(
                                        "Virtual: the database refused part of the account's books, so the Trades \
                                         and Journal pages will miss rows. The trading itself goes on. Detail: {e}"
                                    ),
                                );
                            }
                            Ok(())
                        }
                    },
                    Err(e) => Err(e),
                }
            }
        };
        match r {
            Ok(()) => {
                failing.reset();
                pending.pop_front();
            }
            Err(e) => {
                if failing.due() {
                    warn!(
                        event = "DAY_SAVE_FAILED",
                        detail = %e,
                        waiting = pending.len(),
                        "the Virtual day's rows wait for the database"
                    );
                }
                return;
            }
        }
    }
}

/// A call's row id, the same every time the same call is saved, so a retry after a lost answer changes nothing:
/// from the bot, the purpose, the start and the attempt.
pub fn call_id(c: &CallRecord, bot_id: u128) -> u128 {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(bot_id.to_be_bytes());
    h.update(c.purpose.db_name().as_bytes());
    h.update(c.at.timestamp_micros().to_be_bytes());
    h.update([c.attempt]);
    h.update(c.request_hash);
    let d = h.finalize();
    let mut b = [0u8; 16];
    b.copy_from_slice(&d[..16]);
    // A version-4 shape, so it reads as a GUID like the others.
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    u128::from_be_bytes(b)
}

/// Logs each change of whether Virtual's entries are open.
async fn watch_entries(mut shown: watch::Receiver<Shown>) {
    let mut last: Option<(bool, bool)> = None;
    while shown.changed().await.is_ok() {
        let s = *shown.borrow_and_update();
        let now = (s.entries_open, s.halted);
        if last != Some(now) {
            last = Some(now);
            info!(
                event = "VIRTUAL_ENTRIES",
                open = s.entries_open,
                halted = s.halted,
                state = s.state.db_name(),
                "Virtual's entries"
            );
        }
    }
}

/// The hub's clock: the time, and whether the exchange is in regular hours.
fn hub_clock(now: Now) -> marketdata::Clock {
    let cal = Calendar::nyse();
    Arc::new(move || {
        let t = now();
        let open =
            session_on(&cal, cal.exchange_date(t)).is_some_and(|s| t >= s.open && t < s.close);
        (t.timestamp_millis(), open)
    })
}

/// The skew as the Clock check reports it (RISK-3): degraded over 1 s, down over 2 s.
pub fn skew_status(ms: u64) -> Status {
    if ms > 2_000 {
        Status::Down(format!("{ms} ms of skew against IBKR's clock"))
    } else if ms > 1_000 {
        Status::Degraded(format!("{ms} ms of skew against IBKR's clock"))
    } else {
        Status::Healthy
    }
}

/// What the engine gets for one of the hub's events. USD.CAD's quotes are the rate; the hub's health stays down
/// until the first one, so nothing is sized at a rate nobody knows.
struct Bridge {
    fx_seen: bool,
}

impl Bridge {
    fn input(&mut self, e: HubEvent) -> Option<Input> {
        match e {
            HubEvent::Quote(q) if q.symbol.as_str() == FX => {
                if q.bid <= Decimal::ZERO || q.ask < q.bid {
                    return None;
                }
                self.fx_seen = true;
                Some(Input::Fx {
                    mid: (q.bid + q.ask) / Decimal::TWO,
                    ask: q.ask,
                })
            }
            HubEvent::Quote(q) => Some(Input::Quote(q)),
            HubEvent::Bar(b) if b.symbol.as_str() == FX => None,
            HubEvent::Bar(b) => Some(Input::Bar(b)),
            HubEvent::Stale(s) if s.as_str() == FX => None,
            HubEvent::Stale(s) => Some(Input::Stale(s)),
            HubEvent::Health(Status::Healthy) if !self.fx_seen => Some(Input::Report(
                Check::MarketData,
                Status::Down(
                    "no USD.CAD quote yet, so there is no rate to size entries with".into(),
                ),
            )),
            HubEvent::Health(s) => Some(Input::Report(Check::MarketData, s)),
        }
    }
}

/// The Gateway's market data session, connected again whenever it ends, with the hub on it.
#[allow(clippy::too_many_arguments)]
async fn market_data<G: Gateway, S: Store, N: Notifier>(
    gateway: Arc<G>,
    store: Arc<S>,
    notify: Arc<N>,
    settings: DaySettings,
    now: Now,
    inputs: Fan,
    mut lines: watch::Receiver<Vec<Symbol>>,
    feed_tx: watch::Sender<Option<Arc<G::Feed>>>,
    mut stop: watch::Receiver<bool>,
) {
    let cal = Calendar::nyse();
    let mut bridge = Bridge { fx_seen: false };
    let mut backoff = Duration::from_secs(1);
    let mut refused = Reasons::default();
    // Reports the Gateway away: down for the engine; for the health page, down in the watched hours and a warning
    // outside them.
    let away = |why: &str| {
        let t = now();
        let text = format!("IB Gateway's market data session isn't connected: {why}");
        let page = if watched_hours(&cal, &settings.times, t) {
            Status::Down(text.clone())
        } else {
            Status::Degraded(format!("{text} (outside market hours)"))
        };
        notify.health(Check::MarketData, page);
        notify.health(
            Check::Clock,
            Status::Degraded("not measured: IB Gateway isn't connected".into()),
        );
        Input::Report(Check::MarketData, Status::Down(text))
    };
    loop {
        if *stop.borrow() {
            return;
        }
        let connected = tokio::select! {
            biased;
            () = stopped(&mut stop) => return,
            c = gateway.connect() => c,
        };
        let feed = match connected {
            Ok(f) => f,
            Err(e) => {
                if refused.due(&e) {
                    warn!(event = "GATEWAY_UNAVAILABLE", detail = %e, "can't open the market data session; trying again");
                }
                let _ = inputs.send(away(&e)).await;
                // Down is said again every couple of seconds while waiting, so the checks stay current.
                let until = Instant::now() + backoff;
                while Instant::now() < until {
                    let left = until
                        .saturating_duration_since(Instant::now())
                        .min(HEALTH_EVERY);
                    if pause(&mut stop, left).await {
                        return;
                    }
                    let _ = inputs.send(away(&e)).await;
                }
                backoff = (backoff * 2).min(CONNECT_BACKOFF_MAX);
                continue;
            }
        };
        backoff = Duration::from_secs(1);
        refused.reset();
        info!(
            event = "GATEWAY_CONNECTED",
            "the market data session is open"
        );
        feed_tx.send_replace(Some(feed.clone()));
        let (hub_tx, mut hub_rx) = mpsc::channel(8192);
        let (handle, hub) = marketdata::start(
            feed.clone(),
            feed.clone(),
            store.clone(),
            settings.hub,
            hub_clock(now.clone()),
            hub_tx,
        );
        let first = lines.borrow_and_update().clone();
        follow(&handle, first, notify.as_ref()).await;
        let mut skew = tokio::time::interval(SKEW_EVERY);
        skew.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let ended = gateway.ended(&feed);
        tokio::pin!(ended);
        let mut measuring: Option<Measuring<'_>> = None;
        let why = loop {
            tokio::select! {
                biased;
                () = stopped(&mut stop) => break None,
                why = &mut ended => break Some(why),
                changed = lines.changed() => {
                    if changed.is_err() {
                        break None;
                    }
                    let l = lines.borrow_and_update().clone();
                    follow(&handle, l, notify.as_ref()).await;
                }
                e = hub_rx.recv() => {
                    let Some(e) = e else { break Some("the market data hub stopped".into()) };
                    if let HubEvent::Health(s) = &e {
                        let page = match s {
                            Status::Down(m) if !watched_hours(&cal, &settings.times, now()) => {
                                Status::Degraded(format!("{m} (outside market hours)"))
                            }
                            other => other.clone(),
                        };
                        notify.health(Check::MarketData, page);
                    }
                    // The dashboard's open pages see each stock's prices as they come. The engine's input below
                    // is untouched by it.
                    match &e {
                        HubEvent::Quote(q) if q.symbol.as_str() != FX => notify.quote(q),
                        HubEvent::Bar(b) if b.symbol.as_str() != FX => notify.bar(b),
                        _ => {}
                    }
                    if let Some(i) = bridge.input(e)
                        && inputs.send(i).await.is_err()
                    {
                        break None;
                    }
                }
                // The measurement takes about a second (several readings of IBKR's clock), so it runs beside the
                // prices instead of holding them up; a tick that comes while one still runs is left out.
                _ = skew.tick() => {
                    if measuring.is_none() {
                        measuring = Some(Box::pin(gateway.skew_ms(&feed)));
                    }
                }
                measured = async { measuring.as_mut().expect("checked").await }, if measuring.is_some() => {
                    measuring = None;
                    match measured {
                        Ok(ms) => {
                            notify.health(Check::Clock, skew_status(ms));
                            let _ = inputs.send(Input::Skew(ms)).await;
                        }
                        Err(e) => {
                            warn!(event = "CLOCK_UNMEASURED", detail = %e, "can't read IBKR's clock");
                            notify.health(Check::Clock, Status::Degraded(format!("not measured: {e}")));
                        }
                    }
                }
            }
        };
        feed_tx.send_replace(None);
        drop(handle);
        if tokio::time::timeout(STOP_GRACE, hub).await.is_err() {
            warn!(
                event = "HUB_STOP_SLOW",
                "the market data hub didn't stop in time"
            );
        }
        let Some(why) = why else { return };
        warn!(event = "GATEWAY_LOST", detail = %why, "the market data session ended; connecting again");
        let _ = inputs.send(away(&why)).await;
        if pause(&mut stop, backoff).await {
            return;
        }
    }
}

/// Tells the hub the lines the approvals need, with the market's funds aside: the stocks never wait for a fund's
/// prices, and the funds give way where the hub hasn't the lines for all.
async fn follow<N: Notifier>(handle: &marketdata::Handle, symbols: Vec<Symbol>, notify: &N) {
    let funds = engine::regime::FUNDS.map(|f| Symbol::new(f).expect("a fund's symbol"));
    let mut followed = handle.universe_and(symbols.clone(), funds.to_vec()).await;
    if followed.is_err() {
        followed = handle.universe(symbols).await;
    }
    match followed {
        Ok(f) => {
            if !(f.added.is_empty() && f.removed.is_empty() && f.refused.is_empty()) {
                info!(
                    event = "LINES_CHANGED",
                    added = ?f.added.iter().map(Symbol::as_str).collect::<Vec<_>>(),
                    removed = ?f.removed.iter().map(Symbol::as_str).collect::<Vec<_>>(),
                    refused = ?f.refused,
                    "the market data lines follow the approvals"
                );
            }
            for (s, why) in f.refused {
                notify.event(
                    "trading.virtual",
                    &format!("IB Gateway refused {s}'s prices: {why}"),
                );
            }
        }
        Err(e) => {
            warn!(event = "TOO_MANY_LINES", detail = %e, "the approvals need more lines than the hub allows");
            notify.event("trading.virtual", &format!("Too many approved stocks: {e}"));
        }
    }
}

/// A stock whose history the day needs, and how much of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Wanted {
    instrument: u128,
    /// Daily bars to load, and the fewest that do.
    sessions: u32,
    least: usize,
    /// Its last sessions' minutes too, which relative volume is measured against.
    minutes: bool,
}

/// The stocks followed, and the market's funds: those need a longer history, and no minutes unless they are followed
/// too.
fn wanted(followed: &BTreeMap<Symbol, u128>, funds: &[(Symbol, u128)]) -> BTreeMap<Symbol, Wanted> {
    let mut all: BTreeMap<Symbol, Wanted> = followed
        .iter()
        .map(|(s, id)| {
            let w = Wanted {
                instrument: *id,
                sessions: DAILY_SESSIONS,
                least: MIN_DAILY,
                minutes: true,
            };
            (s.clone(), w)
        })
        .collect();
    for (s, id) in funds {
        let w = Wanted {
            instrument: *id,
            sessions: FUND_SESSIONS,
            least: FUND_MIN_DAILY,
            minutes: followed.contains_key(s),
        };
        all.insert(s.clone(), w);
    }
    all
}

/// Each stock's history, loaded once a session.
struct Loaded {
    session: NaiveDate,
    /// Whether the daily bars reach the last session; false while they wait for IBKR.
    complete: bool,
    /// Whether every one of the last sessions' 1-minute bars is there, or IBKR has been asked for the rest this
    /// session: it is asked once, since a minute nobody traded in never comes.
    minutes: bool,
    /// How many sessions of volumes the engine was last given.
    volumes: usize,
    last_try: Option<Instant>,
    /// When IBKR was last asked for the minutes and couldn't give them.
    minutes_try: Option<Instant>,
}

/// The day's view of the database: approvals, the stocks held and limits every [`POLL_EVERY`], earnings dates and
/// corporate actions every [`SLOW_POLL_EVERY`] and when the approvals or the stocks held change, and the history of
/// each stock followed and of the market's funds once a session.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn database_poll<S: Reads, F: DailyHistory + HistorySource>(
    store: Arc<S>,
    who: &'static str,
    setup: Setup,
    now: Now,
    inputs: mpsc::Sender<Input>,
    lines: watch::Sender<Vec<Symbol>>,
    feed: watch::Receiver<Option<Arc<F>>>,
    mut stop: watch::Receiver<bool>,
) {
    let cal = Calendar::nyse();
    let mut approvals: Option<Vec<Watched>> = None;
    let mut held: Option<BTreeMap<Symbol, u128>> = None;
    let mut limits: Option<Limits> = Some(setup.limits.clone());
    let mut sim: Option<sim::model::Model> = None;
    let mut loaded: BTreeMap<Symbol, Loaded> = BTreeMap::new();
    let mut funds: Option<Vec<(Symbol, u128)>> = None;
    let mut slow_at: Option<Instant> = None;
    let mut failing = Quiet::default();
    let mut candidates = None;
    let mut all_read = false;
    loop {
        let t = now();
        let today = cal.exchange_date(t);
        // The session the engine works on: today's, else the next one.
        let day = if session_on(&cal, today).is_some() {
            today
        } else {
            cal.next_session(today).map_or(today, |s| s.date)
        };
        let mut problems = Vec::new();
        let mut changed = false;
        match store.universe(setup.bot_id, day).await {
            Ok(list) => {
                if approvals.as_ref() != Some(&list) {
                    changed = true;
                    let a: Vec<Approval> = list.iter().map(|w| w.approval.clone()).collect();
                    info!(
                        event = "UNIVERSE_READ",
                        env = who,
                        approvals = a.len(),
                        "the bot's approvals in force"
                    );
                    if inputs.send(Input::Universe(a)).await.is_err() {
                        return;
                    }
                    approvals = Some(list);
                }
            }
            Err(e) => problems.push(format!("approvals: {e}")),
        }
        match store.held(setup.account_id, setup.bot_id).await {
            Ok(h) => {
                if held.as_ref() != Some(&h) {
                    changed = true;
                    held = Some(h);
                }
            }
            Err(e) => problems.push(format!("the stocks held: {e}")),
        }
        let w = followed(
            approvals.as_deref().unwrap_or_default(),
            held.as_ref().unwrap_or(&BTreeMap::new()),
            day,
        );
        if changed {
            let mut l: Vec<Symbol> = w.keys().cloned().collect();
            l.extend(fx_only());
            lines.send_if_modified(|was| {
                let differ = *was != l;
                if differ {
                    *was = l;
                }
                differ
            });
        }
        match store.limits(setup.account_id).await {
            Ok(Some(l)) if limits.as_ref() != Some(&l) => {
                info!(
                    event = "LIMITS_READ",
                    env = who,
                    "the account's limits in effect changed"
                );
                limits = Some(l.clone());
                if inputs.send(Input::Limits(l)).await.is_err() {
                    return;
                }
            }
            Ok(_) => {}
            Err(e) => problems.push(format!("limits: {e}")),
        }
        match store.sim_model().await {
            Ok(m) if sim.as_ref() != Some(&m) => {
                info!(
                    event = "SIM_SETTINGS_READ",
                    env = who,
                    version = %m.version(),
                    "the simulator's settings saved now"
                );
                sim = Some(m.clone());
                if inputs.send(Input::SimModel(m)).await.is_err() {
                    return;
                }
            }
            Ok(_) => {}
            Err(e) => problems.push(format!("simulator settings: {e}")),
        }
        if !crate::picks::poll(
            store.as_ref(),
            who,
            setup.bot_id,
            day,
            &inputs,
            &mut candidates,
            &mut problems,
        )
        .await
        {
            return;
        }
        if changed || slow_at.is_none_or(|s| s.elapsed() >= SLOW_POLL_EVERY) {
            let ids: Vec<u128> = w.values().copied().collect();
            let mut ok = true;
            match store.earnings(&ids, day).await {
                Ok(by) => {
                    for (s, id) in &w {
                        let r = by.get(id).cloned().unwrap_or_default();
                        if inputs.send(Input::Earnings(s.clone(), r)).await.is_err() {
                            return;
                        }
                    }
                }
                Err(e) => {
                    ok = false;
                    problems.push(format!("earnings dates: {e}"));
                }
            }
            match store.actions(day - Span::days(30)).await {
                Ok(a) => {
                    if inputs.send(Input::Actions(a)).await.is_err() {
                        return;
                    }
                }
                Err(e) => {
                    ok = false;
                    problems.push(format!("corporate actions: {e}"));
                }
            }
            if ok {
                slow_at = Some(Instant::now());
            }
        }
        if funds.is_none() {
            match store.market_funds().await {
                Ok(f) => funds = Some(f),
                Err(e) => problems.push(format!("the market's funds: {e}")),
            }
        }
        let w = wanted(&w, funds.as_deref().unwrap_or_default());
        let current = feed.borrow().clone();
        // IBKR is asked for the minutes of a few stocks a pass, so that a long list never holds the poll up.
        let mut minute_fetches = MINUTE_FETCHES_A_PASS;
        for (s, want) in &w {
            let due = match loaded.get(s) {
                None => true,
                Some(l) if l.session != day => true,
                Some(l) => {
                    let again = |t: Option<Instant>| t.is_none_or(|t| t.elapsed() >= HISTORY_RETRY);
                    current.is_some()
                        && ((!l.complete && again(l.last_try))
                            || (want.minutes && !l.minutes && again(l.minutes_try)))
                }
            };
            if !due {
                continue;
            }
            let minutes_done = loaded.get(s).is_some_and(|l| l.session == day && l.minutes);
            let ask_minutes = want.minutes && !minutes_done && minute_fetches > 0;
            match load_history(
                store.as_ref(),
                current.as_deref(),
                &cal,
                s,
                *want,
                day,
                ask_minutes,
            )
            .await
            {
                Ok(Fetched {
                    history: h,
                    complete,
                    tried,
                    minutes,
                    minutes_asked,
                }) => {
                    if minutes_asked {
                        minute_fetches -= 1;
                    }
                    let minutes = minutes_done || minutes;
                    let volumes = h.volumes.len();
                    let was = loaded.get(s).map(|l| (l.session, l.complete, l.volumes));
                    if was != Some((day, complete, volumes)) {
                        let daily = h.daily.into_iter().map(|(_, b)| b).collect();
                        if inputs
                            .send(Input::History {
                                symbol: s.clone(),
                                daily,
                                volumes: h.volumes,
                            })
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    let last_try = if tried {
                        Some(Instant::now())
                    } else {
                        loaded.get(s).and_then(|l| l.last_try)
                    };
                    // Minutes that wait for a later pass are asked for on the next one; minutes IBKR couldn't
                    // give are asked for again after [`HISTORY_RETRY`].
                    let minutes_try = if minutes_asked && !minutes {
                        Some(Instant::now())
                    } else {
                        loaded
                            .get(s)
                            .filter(|l| l.session == day)
                            .and_then(|l| l.minutes_try)
                    };
                    loaded.insert(
                        s.clone(),
                        Loaded {
                            session: day,
                            complete,
                            minutes,
                            volumes,
                            last_try,
                            minutes_try,
                        },
                    );
                }
                Err(e) => problems.push(format!("{s}'s history: {e}")),
            }
        }
        loaded.retain(|s, _| w.contains_key(s));
        // Said once: Claude's first calls wait for it. A stock whose bars aren't all in the database counts once
        // IBKR has been asked for them.
        if !all_read
            && approvals.is_some()
            && held.is_some()
            && funds.is_some()
            && w.keys().all(|s| {
                loaded
                    .get(s)
                    .is_some_and(|l| l.complete || l.last_try.is_some())
            })
        {
            all_read = true;
            if inputs.send(Input::HistoryRead).await.is_err() {
                return;
            }
        }
        if problems.is_empty() {
            failing.reset();
        } else if failing.due() {
            warn!(event = "DAY_READ_FAILED", env = who, detail = %problems.join("; "), "the day couldn't read everything");
        }
        if pause(&mut stop, POLL_EVERY).await {
            return;
        }
    }
}

/// The stocks whose prices, history and dates the bot needs, with their instruments: the ones an approval in force
/// on `day` lets it watch, and the ones it holds. An approval can be for one day only, as Claude's picks are, while
/// a multi-day trade is held for days after it.
fn followed(
    list: &[Watched],
    held: &BTreeMap<Symbol, u128>,
    day: NaiveDate,
) -> BTreeMap<Symbol, u128> {
    list.iter()
        .filter(|w| w.approval.in_force(day) && w.approval.can_monitor)
        .map(|w| (w.approval.symbol.clone(), w.instrument_id))
        .chain(held.iter().map(|(s, id)| (s.clone(), *id)))
        .collect()
}

/// What [`load_history`] read and fetched.
struct Fetched {
    history: History,
    /// The daily bars reach the last session.
    complete: bool,
    /// IBKR was asked for daily bars.
    tried: bool,
    /// No session's minutes are wanted any more: none was missing, or IBKR answered for each one that was.
    minutes: bool,
    /// IBKR was asked for minutes.
    minutes_asked: bool,
}

/// A stock's history for `day`, with what the database lacks fetched from IBKR: daily bars, and, when
/// `ask_minutes`, the 1-minute bars of the last sessions, which relative volume is measured against. Without them
/// a stock approved today would have no relative volume for its first [`VOLUME_SESSIONS`] sessions, and the
/// strategies that need it could never enter.
async fn load_history<S: Reads, F: DailyHistory + HistorySource>(
    store: &S,
    feed: Option<&F>,
    cal: &Calendar,
    s: &Symbol,
    want: Wanted,
    day: NaiveDate,
    ask_minutes: bool,
) -> Result<Fetched, String> {
    let last = previous_session(cal, day);
    let enough =
        |h: &History| h.daily.len() >= want.least && h.daily.last().map(|(d, _)| *d) >= last;
    let id = want.instrument;
    let mut h = store.history(s, id, day, want.sessions).await?;
    let (mut complete, mut tried) = (enough(&h), false);
    if !complete && let Some(feed) = feed {
        tried = true;
        match feed.daily_bars(s, want.sessions).await {
            Ok(bars) => {
                let bars: Vec<DailyBar> = bars.into_iter().filter(|b| b.date < day).collect();
                Reads::keep_daily_bars(store, id, &bars).await?;
                h = store.history(s, id, day, want.sessions).await?;
                complete = enough(&h);
                info!(
                    event = "HISTORY_FETCHED",
                    symbol = s.as_str(),
                    daily = h.daily.len(),
                    complete,
                    "daily bars from IBKR"
                );
            }
            Err(e) => {
                warn!(event = "HISTORY_UNAVAILABLE", symbol = s.as_str(), detail = %e, "no daily bars from IBKR yet");
            }
        }
    }
    let mut minutes = h.minutes_missing.is_empty();
    let mut minutes_asked = false;
    if !minutes
        && ask_minutes
        && let Some(feed) = feed
    {
        minutes_asked = true;
        let wanted = h.minutes_missing.clone();
        let (mut kept, mut failed) = (0u64, None);
        for (from, to) in &wanted {
            match feed.minute_bars(s, *from, *to).await {
                Ok(bars) => kept += Reads::keep_minute_bars(store, id, &bars).await?,
                Err(e) => {
                    failed = Some(e.to_string());
                    break;
                }
            }
        }
        if kept > 0 {
            h = store.history(s, id, day, want.sessions).await?;
        }
        match failed {
            None => {
                // Asked once: a session still short has minutes nobody traded in, and asking again won't fill it.
                minutes = true;
                info!(
                    event = "MINUTES_FETCHED",
                    symbol = s.as_str(),
                    sessions = wanted.len(),
                    bars = kept,
                    volumes = h.volumes.len(),
                    still_short = h.minutes_missing.len(),
                    "1-minute bars from IBKR, for relative volume"
                );
            }
            Some(e) => {
                warn!(event = "MINUTES_UNAVAILABLE", symbol = s.as_str(), bars = kept, detail = %e, "no 1-minute bars from IBKR yet");
            }
        }
    }
    Ok(Fetched {
        history: h,
        complete,
        tried,
        minutes,
        minutes_asked,
    })
}

/// The 8:00 earnings fetch, the wide search after it and the 8:30 scanner, once each trading day.
#[allow(clippy::too_many_arguments)]
async fn morning_jobs<S: Store, E: Earnings, N: Notifier, F: ScannerSource + DailyHistory>(
    store: Arc<S>,
    earnings: Arc<E>,
    notify: Arc<N>,
    times: calendar::Schedule,
    now: Now,
    engine: mpsc::Sender<Input>,
    ranking: watch::Sender<Ranking>,
    feed: watch::Receiver<Option<Arc<F>>>,
    mut stop: watch::Receiver<bool>,
) {
    let cal = Calendar::nyse();
    let mut fetched: Option<NaiveDate> = None;
    let mut scanned: Option<NaiveDate> = None;
    let mut warned: Option<NaiveDate> = None;
    let mut measured: Option<NaiveDate> = None;
    let mut wide = WideSearch::default();
    loop {
        let t = now();
        let day = cal.exchange_date(t);
        if let Some(session) = session_on(&cal, day) {
            let p = session.plan(&times);
            // The picks report's bars, an hour into the session, when the morning's own history is long loaded.
            if measured != Some(day) && t >= p.open + OUTCOMES_AFTER_OPEN && t < p.close {
                let current = feed.borrow().clone();
                if let Some(f) = current {
                    measured = Some(day);
                    let (kept, failed) = keep_outcomes(store.as_ref(), f.as_ref(), day).await;
                    if kept + failed > 0 {
                        info!(
                            event = "AI_OUTCOMES_KEPT",
                            kept, failed, "daily bars for the stocks Claude judged"
                        );
                    }
                }
            }
            if fetched != Some(day) && t >= p.scanner - EARNINGS_BEFORE_SCANNER && t < p.close {
                fetched = Some(day);
                match earnings.source().await {
                    Ok(src) => {
                        let f = marketdata::earnings::fetch(store.as_ref(), &src).await;
                        match &f.error {
                            None => info!(
                                event = "EARNINGS_FETCHED",
                                rows = f.rows,
                                kept = f.kept,
                                new = f.new,
                                "the earnings calendar"
                            ),
                            Some(e) => {
                                warn!(event = "EARNINGS_FETCH_FAILED", detail = %e, "the earnings calendar")
                            }
                        }
                        if f.alert {
                            notify.event(
                                "trading.virtual",
                                "The earnings calendar couldn't be fetched two days running, so held stocks may have \
                                 stale dates. Enter them by hand on the Scanner page.",
                            );
                        }
                    }
                    Err(why) => {
                        info!(event = "EARNINGS_SKIPPED", detail = %why, "no earnings fetch today")
                    }
                }
            }
            if scanned != Some(day) && t >= p.scanner && t < p.hold_or_exit {
                let current = feed.borrow().clone();
                match current {
                    Some(f) => {
                        let r = marketdata::scanner::run(
                            store.as_ref(),
                            f.as_ref(),
                            f.as_ref(),
                            &cal,
                            day,
                        )
                        .await;
                        info!(
                            event = "SCANNER_RAN",
                            summary = %r.summary(),
                            errors = ?r.errors,
                            "the morning's list for your approval"
                        );
                        if r.no_list() {
                            if t >= p.morning_evaluation && warned != Some(day) {
                                warned = Some(day);
                                notify.event(
                                    "trading.virtual",
                                    &format!("No scanner list today: {}", r.summary()),
                                );
                            }
                        } else {
                            scanned = Some(day);
                        }
                    }
                    None => {
                        if t >= p.morning_evaluation && warned != Some(day) {
                            warned = Some(day);
                            notify.event(
                                "trading.virtual",
                                "No scanner list yet today: IB Gateway's market data session isn't connected. \
                                 Standing approvals still trade.",
                            );
                        }
                    }
                }
            }
            // After the list: on a late start both are due at once, and your list doesn't wait for the search.
            if wide.due(t, day, &p, scanned == Some(day)) {
                let current = feed.borrow().clone();
                if let Some(f) = current {
                    let found =
                        search_market(store.as_ref(), f.as_ref(), &engine, &ranking, &cal, day)
                            .await;
                    let given_up = wide.tried(found.is_ok(), now());
                    if let Err(why) = found
                        && given_up
                    {
                        notify.event(
                            "trading.virtual",
                            &format!(
                                "The morning's search for strong stocks didn't work, so Trend Pullback buys \
                                 nothing new today: {why}. Everything else goes on as usual."
                            ),
                        );
                    }
                }
            }
        }
        if pause(&mut stop, JOBS_EVERY).await {
            return;
        }
    }
}

/// When the wide search runs, and how often it has been tried that day.
#[derive(Default)]
struct WideSearch {
    day: Option<NaiveDate>,
    tries: u32,
    /// When it may be tried next: never, once it has worked or failed for the last time.
    next: Option<DateTime<Utc>>,
}

impl WideSearch {
    /// Whether it may start at `t`: after the earnings fetch, with time enough before the scanner's list is due; or
    /// once that list is made, or given up on at the morning evaluation. Never when no strategy asks for it.
    fn due(
        &mut self,
        t: DateTime<Utc>,
        day: NaiveDate,
        p: &calendar::DayPlan,
        listed: bool,
    ) -> bool {
        if self.day != Some(day) {
            *self = WideSearch {
                day: Some(day),
                tries: 0,
                next: (!strength::envs().is_empty()).then(|| p.scanner - EARNINGS_BEFORE_SCANNER),
            };
        }
        self.next.is_some_and(|next| t >= next)
            && (t + SEARCH_BEFORE_SCANNER <= p.scanner
                || ((listed || t >= p.morning_evaluation) && t < p.hold_or_exit))
    }

    /// Notes a try that ended at `t`. True when it was the day's last and it failed too.
    fn tried(&mut self, worked: bool, t: DateTime<Utc>) -> bool {
        self.tries += 1;
        self.next = (!worked && self.tries < SEARCH_TRIES).then(|| t + SEARCH_AGAIN);
        !worked && self.next.is_none()
    }
}

/// The day's wide search: what it ranked goes to Virtual's engine and to the days beside it, and the strong stocks in
/// a pullback to the day's suggestions. An error when it found too few stocks to rank, with what it did find.
async fn search_market<S: DayStore + ScanStore, F: ScannerSource + DailyHistory>(
    store: &S,
    feed: &F,
    engine: &mpsc::Sender<Input>,
    ranking: &watch::Sender<Ranking>,
    cal: &Calendar,
    day: NaiveDate,
) -> Result<(), String> {
    let last = previous_session(cal, day).ok_or("the calendar has no session before today")?;
    let found = strength::search(feed, feed, last, Instant::now() + SEARCH_FOR).await;
    let (summary, failed) = (found.summary(), found.errors.len());
    if found.ranked.is_empty() {
        warn!(event = "WIDE_SEARCH_FAILED", %summary, failed, first = ?found.errors.first(), "too few stocks to rank by strength");
        return Err(summary);
    }
    ranking.send_replace(Some((day, found.strengths())));
    let _ = engine.send(Input::Strengths(day, found.strengths())).await;
    let market_up = market_up(store, day, last).await;
    let s = strength::suggest(store, cal, day, &found.ranked, market_up).await;
    info!(
        event = "WIDE_SEARCH_RAN",
        %summary,
        failed,
        first = ?found.errors.first(),
        market_up,
        in_pullback = s.in_pullback,
        suggested = s.written.values().sum::<u64>(),
        dropped = ?s.dropped,
        errors = ?s.errors,
        "how strong the most traded stocks are, and the strong ones in a pullback"
    );
    Ok(())
}

/// Whether the S&P 500 last closed above its 200-day average, by the bars and the rule the engine goes by.
async fn market_up<S: DayStore>(
    store: &S,
    day: NaiveDate,
    last_session: NaiveDate,
) -> Option<bool> {
    let funds = store.market_funds().await.ok()?;
    let (spy, id) = funds
        .iter()
        .find(|(s, _)| s.as_str() == engine::regime::FUNDS[0])?;
    let h = store.history(spy, *id, day, FUND_SESSIONS).await.ok()?;
    let daily: Vec<Bar> = h.daily.into_iter().map(|(_, b)| b).collect();
    engine::regime::long_run_up(&daily, Some(last_session))
}

/// How long after the open the picks report's bars are fetched.
pub const OUTCOMES_AFTER_OPEN: Span = Span::hours(1);
/// How far back the picks report's bars are fetched, in calendar days.
pub const OUTCOMES_DAYS_BACK: i64 = 14;
/// The daily bars asked of IBKR for each: enough to reach the oldest day wanted.
pub const OUTCOMES_SESSIONS: u32 = 12;

/// Fetches and keeps the daily bars of the stocks Claude judged on an earlier day that the database lacks for
/// that day: how many stocks were kept, and how many couldn't be. A stock that fails is asked again tomorrow,
/// while its day is still within reach.
async fn keep_outcomes<S: DayStore, F: DailyHistory>(
    store: &S,
    feed: &F,
    day: NaiveDate,
) -> (usize, usize) {
    let missing = match store
        .outcomes_missing(day - Span::days(OUTCOMES_DAYS_BACK), day)
        .await
    {
        Ok(m) => m,
        Err(e) => {
            warn!(event = "AI_OUTCOMES_FAILED", detail = %e, "the stocks Claude judged couldn't be read");
            return (0, 0);
        }
    };
    let (mut kept, mut failed) = (0, 0);
    for (instrument, symbol) in missing {
        let bars = match feed.daily_bars(&symbol, OUTCOMES_SESSIONS).await {
            Ok(b) => b,
            Err(e) => {
                warn!(event = "AI_OUTCOME_UNAVAILABLE", symbol = symbol.as_str(), detail = %e, "no daily bars from IBKR");
                failed += 1;
                continue;
            }
        };
        let bars: Vec<DailyBar> = bars.into_iter().filter(|b| b.date < day).collect();
        match DayStore::keep_daily_bars(store, instrument, &bars).await {
            Ok(()) => kept += 1,
            Err(e) => {
                warn!(event = "AI_OUTCOME_UNAVAILABLE", symbol = symbol.as_str(), detail = %e, "its daily bars weren't kept");
                failed += 1;
            }
        }
    }
    (kept, failed)
}

/// The service's Database and Disk checks, passed on to the engine while they are fresh.
async fn pass_health(taps: Taps, inputs: Fan, mut stop: watch::Receiver<bool>) {
    let (db, disk) = (taps.database.subscribe(), taps.disk.subscribe());
    loop {
        let d = db.borrow().clone();
        if let Some((s, at)) = d
            && at.elapsed() < DATABASE_FRESH
            && inputs
                .send(Input::Report(Check::Database, s))
                .await
                .is_err()
        {
            return;
        }
        let k = *disk.borrow();
        if let Some((pct, at)) = k
            && at.elapsed() < DISK_FRESH
            && inputs.send(Input::Disk(pct)).await.is_err()
        {
            return;
        }
        if pause(&mut stop, HEALTH_EVERY).await {
            return;
        }
    }
}

/// The stocks whose prices the approvals need, for the logs.
pub fn line_names(lines: &[Symbol]) -> BTreeSet<String> {
    lines.iter().map(|s| s.as_str().to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use chrono_tz::America::New_York;

    fn et(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
        New_York
            .with_ymd_and_hms(y, m, d, h, min, 0)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[tokio::test(start_paused = true)]
    async fn a_gateway_failure_is_logged_at_once_when_its_reason_changes_and_else_every_ten_minutes()
     {
        let mut r = Reasons::default();
        assert!(r.due("connection refused"));
        tokio::time::advance(Duration::from_secs(60)).await;
        assert!(!r.due("connection refused"));
        // The Gateway came up but turned the connection away for another reason: said at once.
        assert!(r.due("refused: logged in to DU999"));
        assert!(!r.due("refused: logged in to DU999"));
        tokio::time::advance(LOG_AGAIN).await;
        assert!(r.due("refused: logged in to DU999"));
        r.reset();
        assert!(r.due("refused: logged in to DU999"));
    }

    #[test]
    fn the_wide_search_runs_before_the_list_is_due_or_after_it_until_it_has_worked_or_failed_four_times()
     {
        let cal = Calendar::nyse();
        let plan = |day: NaiveDate| {
            let session = session_on(&cal, day).expect("a session");
            session.plan(&calendar::Schedule::default())
        };
        let tuesday = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let (p, at) = (plan(tuesday), |h, m| et(2026, 12, 1, h, m));
        let due =
            |t: DateTime<Utc>, listed: bool| WideSearch::default().due(t, tuesday, &p, listed);
        // From 8:00, with 15 minutes for it before 8:30.
        assert!(!due(at(7, 59), false));
        assert!(due(at(8, 0), false) && due(at(8, 15), false));
        assert!(!due(at(8, 16), false) && !due(at(8, 30), false));
        // Once the list is made, or at 9:00 whether it is or not, until the 3:30 call.
        assert!(due(at(8, 31), true) && !due(at(8, 59), false));
        assert!(due(at(9, 0), false) && due(at(15, 29), false));
        assert!(!due(at(15, 30), true));
        // Three tries that fail are each followed by another ten minutes later, and the fourth isn't.
        let mut w = WideSearch::default();
        for minute in [0, 11, 22] {
            assert!(w.due(at(10, minute), tuesday, &p, true));
            assert!(!w.tried(false, at(10, minute + 1)));
            assert!(!w.due(at(10, minute + 10), tuesday, &p, true));
        }
        assert!(w.due(at(10, 33), tuesday, &p, true));
        assert!(w.tried(false, at(10, 34)), "the last of the day");
        assert!(!w.due(at(12, 0), tuesday, &p, true));
        // The next day starts over, and a try that works is the only one.
        let wednesday = tuesday.succ_opt().unwrap();
        let next = plan(wednesday);
        let at = |h, m| et(2026, 12, 2, h, m);
        assert!(!w.due(at(7, 59), wednesday, &next, false));
        assert!(w.due(at(8, 0), wednesday, &next, false));
        assert!(!w.tried(true, at(8, 6)));
        assert!(!w.due(at(12, 0), wednesday, &next, true));
    }

    #[test]
    fn a_stock_is_followed_while_an_approval_lets_the_bot_watch_it_and_while_it_is_held() {
        let sym = |s: &str| Symbol::new(s).unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
        let on = |s: &str, day: Option<NaiveDate>, can_monitor: bool, id: u128| Watched {
            approval: Approval {
                symbol: sym(s),
                day,
                can_monitor,
                can_trade: can_monitor,
            },
            instrument_id: id,
        };
        let list = [
            on("AAPL", None, true, 1),
            on("MSFT", Some(day), true, 2),
            on("NVDA", day.pred_opt(), true, 3),
            on("AMD", day.pred_opt(), true, 4),
            on("SHOP", None, false, 5),
        ];
        let names = |held: &[(&str, u128)]| -> Vec<(String, u128)> {
            let held = held.iter().map(|(s, id)| (sym(s), *id)).collect();
            followed(&list, &held, day)
                .into_iter()
                .map(|(s, id)| (s.as_str().to_string(), id))
                .collect()
        };
        let is = |want: &[(&str, u128)]| -> Vec<(String, u128)> {
            want.iter().map(|(s, id)| (s.to_string(), *id)).collect()
        };
        assert_eq!(names(&[]), is(&[("AAPL", 1), ("MSFT", 2)]));
        // Bought yesterday on yesterday's approval, and one never approved here at all.
        assert_eq!(
            names(&[("AAPL", 1), ("NVDA", 3), ("TSLA", 6)]),
            is(&[("AAPL", 1), ("MSFT", 2), ("NVDA", 3), ("TSLA", 6)])
        );
    }

    #[test]
    fn the_events_missed_before_a_start_are_told_apart_from_the_day_s_other_alerts() {
        let started = Utc.with_ymd_and_hms(2026, 12, 2, 0, 23, 44).unwrap();
        assert_eq!(
            missed_before(
                "SCANNER due at 2026-12-01 13:30:00 UTC was skipped: too late to run",
                started
            )
            .as_deref(),
            Some("SCANNER skipped")
        );
        assert_eq!(
            missed_before(
                "AFTER_CLOSE ran late: due at 2026-12-01 21:05:00 UTC, run at 2026-12-02 00:23:44.888939327 UTC",
                started
            )
            .as_deref(),
            Some("AFTER_CLOSE ran late")
        );
        // Due after the start: the PC slept or the loop stalled while running, which is worth its own alert.
        assert_eq!(
            missed_before(
                "HOURLY_2 due at 2026-12-02 15:00:00 UTC was skipped: too late to run",
                started
            ),
            None
        );
        for other in [
            "ai: the DAILY_REVIEW call failed (HTTP_ERROR): not sent",
            "ai_budget: 50% of the cap, USD 15 of 30",
            "due at 2026-12-01 13:30:00 UTC was skipped: too late to run",
            "SCANNER due at yesterday was skipped: too late to run",
        ] {
            assert_eq!(missed_before(other, started), None, "{other}");
        }
        assert_eq!(
            started_late(
                started,
                &["SCANNER skipped".into(), "CLOSE ran late".into()]
            ),
            "the engine started at 7:23 PM New York time, after 2 of today's events were due: SCANNER skipped, CLOSE ran late"
        );
    }

    #[test]
    fn the_watched_hours_run_from_the_earnings_fetch_to_an_hour_after_the_close_work() {
        let cal = Calendar::nyse();
        let t = calendar::Schedule::default();
        assert!(!watched_hours(&cal, &t, et(2026, 12, 1, 7, 59)));
        assert!(watched_hours(&cal, &t, et(2026, 12, 1, 8, 0)));
        assert!(watched_hours(&cal, &t, et(2026, 12, 1, 17, 4)));
        assert!(!watched_hours(&cal, &t, et(2026, 12, 1, 17, 5)));
        assert!(
            !watched_hours(&cal, &t, et(2026, 12, 5, 10, 0)),
            "a Saturday"
        );
        // 24 December closes at 1:00 PM: the after-close work at 1:05, watched until 2:05.
        assert!(watched_hours(&cal, &t, et(2026, 12, 24, 14, 4)));
        assert!(!watched_hours(&cal, &t, et(2026, 12, 24, 14, 5)));
        assert!(
            !watched_hours(&cal, &t, et(2026, 12, 25, 10, 0)),
            "Christmas"
        );
    }

    #[test]
    fn the_session_before_skips_weekends_and_holidays() {
        let cal = Calendar::nyse();
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();
        assert_eq!(previous_session(&cal, d(12, 1)), Some(d(11, 30)));
        assert_eq!(previous_session(&cal, d(11, 30)), Some(d(11, 27)));
        assert_eq!(previous_session(&cal, d(12, 28)), Some(d(12, 24)));
    }

    #[test]
    fn skew_is_degraded_over_a_second_and_down_over_two() {
        assert_eq!(skew_status(1_000), Status::Healthy);
        assert!(matches!(skew_status(1_001), Status::Degraded(_)));
        assert!(matches!(skew_status(2_000), Status::Degraded(_)));
        assert!(matches!(skew_status(2_001), Status::Down(_)));
    }

    #[test]
    fn free_space_in_percent_to_a_tenth() {
        let s = |free, total| ops::disk::Space { free, total };
        assert_eq!(free_pct(s(48, 100)), Some(Decimal::new(480, 1)));
        assert_eq!(free_pct(s(1, 3)), Some(Decimal::new(333, 1)));
        assert_eq!(free_pct(s(0, 0)), None);
    }

    #[test]
    fn usd_cad_is_the_rate_and_the_feed_waits_for_it() {
        let mut b = Bridge { fx_seen: false };
        let q = |s: &str, bid: &str, ask: &str| domain::Quote {
            symbol: Symbol::new(s).unwrap(),
            bid: bid.parse().unwrap(),
            ask: ask.parse().unwrap(),
            bid_size: Decimal::ONE,
            ask_size: Decimal::ONE,
            last: None,
            at: et(2026, 12, 1, 9, 0),
            label: domain::PriceLabel::Live,
        };
        assert!(matches!(
            b.input(HubEvent::Health(Status::Healthy)),
            Some(Input::Report(Check::MarketData, Status::Down(_)))
        ));
        assert!(
            b.input(HubEvent::Quote(q(FX, "0", "1.40"))).is_none(),
            "no bid is no rate"
        );
        match b.input(HubEvent::Quote(q(FX, "1.3998", "1.4002"))) {
            Some(Input::Fx { mid, ask }) => {
                assert_eq!(
                    (mid, ask),
                    ("1.4000".parse().unwrap(), "1.4002".parse().unwrap())
                );
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            b.input(HubEvent::Health(Status::Healthy)),
            Some(Input::Report(Check::MarketData, Status::Healthy))
        ));
        assert!(matches!(
            b.input(HubEvent::Quote(q("AAPL", "190", "190.02"))),
            Some(Input::Quote(_))
        ));
        assert!(b.input(HubEvent::Stale(Symbol::new(FX).unwrap())).is_none());
    }

    #[test]
    fn a_call_s_row_id_is_the_same_every_time_and_differs_between_calls() {
        let at = et(2026, 12, 1, 9, 0);
        let rec = |attempt: u8| CallRecord {
            purpose: ai::Purpose::Morning,
            at,
            finished: Some(at),
            attempt,
            outcome: "OK",
            cost_usd: Decimal::ZERO,
            trigger: String::new(),
            model_requested: "claude-opus-5-5".into(),
            effort: "medium".into(),
            request_hash: [1; 32],
            request_json: None,
            exchange: None,
            note: None,
            market: None,
        };
        assert_eq!(call_id(&rec(1), 9), call_id(&rec(1), 9));
        assert_ne!(call_id(&rec(1), 9), call_id(&rec(2), 9));
        assert_ne!(call_id(&rec(1), 9), call_id(&rec(1), 10));
        let u = uuid::Uuid::from_u128(call_id(&rec(1), 9));
        assert_eq!(u.get_version_num(), 4);
    }
}
