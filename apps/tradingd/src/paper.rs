//! The Paper day (the Paper desk stage, part 4): the engine trading a Paper account through IB Gateway's order
//! session, beside the Virtual day.
//!
//! It runs only once the Paper account named in tradingd.toml has a bot, which a promotion makes (Doc 4), and
//! never on delayed prices. The market's prices, the rate and the health of what both engines share come from the
//! Virtual day ([`crate::day::Shared`]); the Paper day has its own engine, its own approvals, limits and books,
//! and its own connection to IBKR for orders.
//!
//! * **At a start** the account's books are read from the database and made again. A Paper account can't begin
//!   again as a Virtual one does, because IBKR still holds its shares and orders: if its books can't be made
//!   again, the day doesn't trade and says why.
//! * **Every order** is written down before it is sent, and so is the number IBKR knows it by.
//! * **What is saved**: the books' steps, every check with IBKR and its differences, the shadow simulator's
//!   rows, the engine's audit rows and its AI calls.
//! * **Health**: the Paper Gateway, the Paper account and its reconciliation each report to the health page.
//! * **An order session gone for good** (IB Gateway down longer than ibapi keeps trying, as its nightly restart
//!   can be) ends that session's engine with everything saved. The day connects again and the next engine takes
//!   the account back, as at a start. What IBKR holds meanwhile, stops included, stays in place.

use crate::ai_calls::call_row;
use crate::book::{Books, open_order, rebuild_broker};
use crate::broker_log::{RunLog, shadow_rows};
use crate::day::{
    AuditRow, Beating, BookError, CONNECT_BACKOFF_MAX, DayClock, DaySettings, ENGINE_VERSION,
    HEALTH_EVERY, Notifier, Now, POLL_EVERY, Quiet, RETRY_EVERY, Reads, STOP_GRACE, Setup, Shared,
    audit_row, call_id, database_poll, engines_own, missed_before, pause, started_late, stopped,
    uuid, watched_hours,
};
use api::recon::{Ask, DeskLink, DeskState};
use broker_ibkr::adapter::{ConnectError, IbkrAdapter, Options, SaveOrderId};
use broker_ibkr::env::IbkrEnv;
use broker_ibkr::gateway::{Gateway, Update};
use broker_ibkr::health::Health;
use calendar::Calendar;
use chrono::{DateTime, Utc};
use domain::Symbol;
use domain::{AccountId, BotId, IntentId, Live, Paper};
use engine::bot::State;
use engine::bot::Trigger;
use engine::desk::Desk;
use engine::driver::{self, Input, Shown};
use engine::engine::{Advisor, CallRecord, DayReport, Engine};
use engine::venue::{BrokerVenue, Journal};
use execution::ledger::Ledger;
use ops::Millis;
use ops::halts::HaltSet;
use ops::health::{Check, Env as HealthEnv, Status};
use ports::DailyHistory;
use rust_decimal::Decimal;
use serde_json::json;
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use store::book as rows;
use store::broker_order::Before;
use store::recon::{OpenDiff, RunRow};
use store::shadow::ShadowRow;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::Instant;
use tracing::{error, info, warn};

pub const ENV: &str = "PAPER";

/// The broker environments a day runs on: Paper, and Live (Stage 5, B80). Everything that differs between the two
/// days is here; the rest is the same code, as Doc 2 asks.
pub trait DayEnv: IbkrEnv + Send + Sync + 'static {
    /// The database's name for it.
    const DB: &'static str;
    /// Its name in alerts and logs.
    const NAME: &'static str;
    /// The end of its alert keys: `trading.paper`.
    const KEY: &'static str;
    const HEALTH: HealthEnv;
    const ROWS: rows::Env;
    const ACCOUNTS: store::accounts::BrokerEnv;

    /// A log event's name: `PAPER_DAY_STARTED`.
    fn ev(what: &str) -> String {
        format!("{}_{what}", Self::DB)
    }

    /// An alert key: `trading.paper`.
    fn key(what: &str) -> String {
        format!("{what}.{}", Self::KEY)
    }
}

impl DayEnv for Paper {
    const DB: &'static str = "PAPER";
    const NAME: &'static str = "Paper";
    const KEY: &'static str = "paper";
    const HEALTH: HealthEnv = HealthEnv::Paper;
    const ROWS: rows::Env = rows::Env::Paper;
    const ACCOUNTS: store::accounts::BrokerEnv = store::accounts::BrokerEnv::Paper;
}

impl DayEnv for Live {
    const DB: &'static str = "LIVE";
    const NAME: &'static str = "Live";
    const KEY: &'static str = "live";
    const HEALTH: HealthEnv = HealthEnv::Live;
    const ROWS: rows::Env = rows::Env::Live;
    const ACCOUNTS: store::accounts::BrokerEnv = store::accounts::BrokerEnv::Live;
}

/// IB Gateway's order session for the Paper account (Doc 8, 8.2): the real Gateway in the service, a stand-in in
/// the tests.
pub trait OrderGateway: Send + Sync + 'static {
    type Gw: Gateway + Clone;
    /// A new connection on the order client id, with everything IBKR says on it.
    fn connect(
        &self,
    ) -> impl Future<Output = Result<(Self::Gw, mpsc::Receiver<Update>), String>> + Send;
    /// Resolves once this connection is gone for good, with why: ibapi gave up reconnecting it, as it does when
    /// IB Gateway stays down for minutes. A drop that is repaired on the same connection never resolves it.
    fn ended(&self, gw: &Self::Gw) -> impl Future<Output = String> + Send;
}

/// What a start reads about the account.
#[derive(Debug, Clone)]
pub struct Loaded {
    /// The account's books ([`store::book::load_in`]).
    pub saved: rows::Saved,
    /// Its orders that haven't ended ([`store::book::open_orders`]).
    pub open: Vec<rows::OpenOrderRow>,
    /// The order numbers saved before ([`store::broker_order::before`]).
    pub numbers: Before,
    /// Its differences nobody has resolved ([`store::recon::open_diffs`]).
    pub diffs: Vec<OpenDiff>,
    /// The shares you marked as yours in it ([`store::recon::holdings`]), by symbol.
    pub yours: BTreeMap<String, Decimal>,
}

/// What the reconciliation screen can change in the database while the day runs.
#[derive(Debug, Clone, Default)]
pub struct Marked {
    pub diffs: Vec<OpenDiff>,
    pub yours: BTreeMap<String, Decimal>,
}

/// The Paper day's side of the database: SQL Server in the service ([`crate::paper_sql::SqlPaperStore`]), memory
/// in the tests. Errors are text, for the log.
pub trait PaperStore<E: DayEnv = Paper>: Reads {
    type Journal: Journal<E>;
    /// The Paper account, its bot and limits, the AI cap and this month's spend; `None` until the account has a
    /// bot. `starting_cad` is zero: a Paper account's equity is the broker's.
    fn setup(
        &self,
        now: DateTime<Utc>,
    ) -> impl Future<Output = Result<Option<Setup>, String>> + Send;
    fn load(&self, account: u128) -> impl Future<Output = Result<Loaded, String>> + Send;
    /// The open differences and your shares again, after the reconciliation screen changed one.
    fn marked(&self, account: u128) -> impl Future<Output = Result<Marked, String>> + Send;
    /// The cash plan's Settings amount in force for Paper ([`store::cash_plan`]): 0 when none was set.
    fn cash_plan(&self) -> impl Future<Output = Result<Decimal, String>> + Send;
    /// Writes an order down before it is sent ([`crate::book::SqlJournal`]).
    fn journal(&self, account: u128, bot: u128) -> Self::Journal;
    /// Saves an order's number before the order is sent ([`crate::broker_log::order_id_saver`]).
    fn order_ids(&self) -> SaveOrderId;
    fn save_book(
        &self,
        account: u128,
        bot: u128,
        step: &rows::Step,
    ) -> impl Future<Output = Result<(), BookError>> + Send;
    fn save_run(&self, run: &RunRow) -> impl Future<Output = Result<(), BookError>> + Send;
    fn save_shadow(&self, row: &ShadowRow) -> impl Future<Output = Result<(), BookError>> + Send;
    fn save_audit(&self, row: &AuditRow) -> impl Future<Output = Result<(), BookError>> + Send;
    fn save_call(
        &self,
        row: &store::ai::CallRow,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// One `ops.SystemEvent` row for Paper.
    fn record_event(
        &self,
        event: &str,
        details: &str,
    ) -> impl Future<Output = Result<(), String>> + Send;
    fn bot_status(
        &self,
        bot: u128,
        status: &str,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// When the day started on this account before, oldest first (its `<ENV>_DAY_STARTED` events): Live counts
    /// its sessions behind it from them ([`sessions_behind`]).
    fn day_starts(
        &self,
        _account: u128,
    ) -> impl Future<Output = Result<Vec<DateTime<Utc>>, String>> + Send {
        async { Ok(Vec::new()) }
    }
}

/// The trading sessions behind an account: the NYSE days before today, New York time, on which its day started.
pub fn sessions_behind(cal: &Calendar, starts: &[DateTime<Utc>], now: DateTime<Utc>) -> u32 {
    let today = cal.exchange_date(now);
    let days: std::collections::BTreeSet<chrono::NaiveDate> = starts
        .iter()
        .map(|t| cal.exchange_date(*t))
        .filter(|d| *d < today && cal.day(*d).is_ok_and(|x| x.session().is_some()))
        .collect();
    u32::try_from(days.len()).unwrap_or(u32::MAX)
}

/// What the Paper day is given.
pub struct Deps<P, O, N> {
    pub store: Arc<P>,
    pub orders: Arc<O>,
    pub notify: Arc<N>,
    /// The service's halts (RISK-4).
    pub halts: watch::Receiver<HaltSet>,
    pub now: Now,
    pub settings: DaySettings,
    /// IBKR's code for the Paper account, as tradingd.toml names it.
    pub account_code: String,
    /// The reconciliation screen's link to this day ([`api::recon`]).
    pub desk: DeskLink,
    /// Live's arming (ENV-5), from the API's: a Live day without it never enters. Paper has none.
    pub arming: Option<watch::Receiver<ops::arming::Arming>>,
}

type Adapter<G, E = Paper> = IbkrAdapter<E, G>;
type Venue<G, E = Paper> = BrokerVenue<E, Arc<Adapter<G, E>>>;
/// The Paper engine as the day runs it.
pub type PaperEngine<A, G, E = Paper> = Engine<Beating<Kept<A>>, Venue<G, E>>;

/// The AI's client, kept by the day while its engines come and go: a new order session means a new engine, and
/// the same client answers it.
pub struct Kept<A>(Arc<tokio::sync::Mutex<A>>);

impl<A> Kept<A> {
    fn new(advisor: A) -> Kept<A> {
        Kept(Arc::new(tokio::sync::Mutex::new(advisor)))
    }
}

impl<A> Clone for Kept<A> {
    fn clone(&self) -> Self {
        Kept(self.0.clone())
    }
}

impl<A: Advisor + 'static> Advisor for Kept<A> {
    fn ask(
        &mut self,
        call: &engine::engine::Call,
    ) -> impl Future<Output = Result<engine::engine::Answer, engine::engine::Failure>> + Send {
        let (advisor, call) = (self.0.clone(), call.clone());
        async move { advisor.lock().await.ask(&call).await }
    }
}

/// How one order session's run ended.
enum End<A: Advisor + 'static, G: Gateway, E: DayEnv> {
    /// The service is stopping, or the day found something it must not trade through and waited for the stop.
    Stopped(Option<Box<PaperEngine<A, G, E>>>),
    /// The order session is gone for good. Everything was saved; the shared inputs come back for the next one.
    Lost(mpsc::Receiver<Input>),
}

/// What a step added, for the writer.
#[derive(Debug, Clone)]
enum Output {
    Call(CallRecord),
    /// Claude's verdicts on the scanner's list, to keep and apply (V004).
    Picks(engine::picks::Picked),
    Alert(String),
    Report(DayReport),
    Status(State, Vec<String>),
    Audit(Box<AuditRow>),
    Book(Box<rows::Step>),
    Run(Box<RunRow>),
    Shadow(Box<ShadowRow>),
}

/// The Gateway check as the engine and the health page take it: down when nothing can go, a warning when only
/// entries can't (the adapter itself refuses those), healthy otherwise.
pub fn gateway_status(h: &Health) -> Status {
    if let Some(why) = h.why_no_exits() {
        Status::Down(why)
    } else if let Some(why) = h.why_no_entries() {
        Status::Degraded(why)
    } else {
        Status::Healthy
    }
}

/// Waits `d`, throwing away the shared inputs that come meanwhile: there is no engine yet to take them, and a
/// full queue would be reported as one that is stuck. True when asked to stop.
async fn idle(
    inputs: &mut mpsc::Receiver<Input>,
    stop: &mut watch::Receiver<bool>,
    d: Duration,
) -> bool {
    let until = Instant::now() + d;
    loop {
        tokio::select! {
            biased;
            () = stopped(stop) => return true,
            () = tokio::time::sleep_until(until) => return false,
            i = inputs.recv() => {
                if i.is_none() {
                    return pause(stop, until.saturating_duration_since(Instant::now())).await;
                }
            }
        }
    }
}

/// Idles until the service stops: the day found something it must not trade through.
async fn stand_down(inputs: &mut mpsc::Receiver<Input>, stop: &mut watch::Receiver<bool>) {
    while !idle(inputs, stop, Duration::from_secs(3600)).await {}
}

fn tell<E: DayEnv, N: Notifier>(notify: &N, key: &str, text: &str) {
    notify.event_for(E::HEALTH, key, text);
}

/// The Paper day. Returns the engine when the service stops, or `None` when no engine ever ran.
pub async fn run<E, P, O, N, A, F>(
    deps: Deps<P, O, N>,
    advisor: A,
    shared: Shared<F>,
) -> Option<PaperEngine<A, O::Gw, E>>
where
    E: DayEnv,
    P: PaperStore<E>,
    O: OrderGateway,
    N: Notifier,
    A: Advisor + 'static,
    F: DailyHistory + ports::HistorySource + Send + Sync + 'static,
{
    let Shared {
        mut inputs,
        own,
        lines,
        feed,
        ranking,
        mut stop,
    } = shared;
    let now = deps.now.clone();

    // Only Virtual may trade on delayed prices.
    if deps.settings.hub.allow_delayed {
        warn!(
            event = %E::ev("DAY_OFF"),
            "[virtual] delayed_prices is on, so the {} day doesn't run: it trades on live prices only", E::NAME
        );
        stand_down(&mut inputs, &mut stop).await;
        return None;
    }

    // Until the Paper account has a bot there is nothing to run.
    let mut failing = Quiet::default();
    let setup = loop {
        match deps.store.setup(now()).await {
            Ok(Some(s)) => break s,
            Ok(None) => failing.reset(),
            Err(e) => {
                if failing.due() {
                    warn!(event = %E::ev("SETUP_UNREADABLE"), detail = %e, "can't read the {} account yet", E::NAME);
                }
            }
        }
        if idle(&mut inputs, &mut stop, POLL_EVERY).await {
            return None;
        }
    };
    info!(
        event = %E::ev("DAY_STARTING"),
        account = %uuid(setup.account_id),
        bot = %uuid(setup.bot_id),
        code = %deps.account_code,
        "the {} account has a bot: its day is starting", E::NAME
    );

    // One engine for each order session. A session that is gone for good ends its engine, with everything
    // saved, and the next one takes the account back from the database and from IBKR, as a start does.
    let advisor = Kept::new(advisor);
    loop {
        let shared = Shared {
            inputs,
            own: own.clone(),
            lines: lines.clone(),
            feed: feed.clone(),
            ranking: ranking.clone(),
            stop: stop.clone(),
        };
        match session::<E, _, _, _, _, _>(&deps, &setup, advisor.clone(), shared).await {
            End::Stopped(engine) => return engine.map(|e| *e),
            End::Lost(back) => inputs = back,
        }
    }
}

/// One order session: connects, takes the account as the database and IBKR have it, and trades until the service
/// stops or the session is gone for good.
async fn session<E, P, O, N, A, F>(
    deps: &Deps<P, O, N>,
    setup: &Setup,
    advisor: Kept<A>,
    shared: Shared<F>,
) -> End<A, O::Gw, E>
where
    E: DayEnv,
    P: PaperStore<E>,
    O: OrderGateway,
    N: Notifier,
    A: Advisor + 'static,
    F: DailyHistory + ports::HistorySource + Send + Sync + 'static,
{
    let Shared {
        mut inputs,
        own,
        lines,
        feed,
        ranking,
        mut stop,
    } = shared;
    let now = deps.now.clone();
    let cal = Calendar::nyse();

    // The order session. Away is said to the health page while it is tried again.
    let mut backoff = Duration::from_secs(1);
    let mut failing = Quiet::default();
    let (gw, updates) = loop {
        match deps.orders.connect().await {
            Ok(c) => break c,
            Err(e) => {
                if failing.due() {
                    warn!(event = %E::ev("GATEWAY_UNAVAILABLE"), detail = %e, "can't open the {} order session; trying again", E::NAME);
                }
                let text = format!(
                    "IB Gateway's {} order session isn't connected: {e}",
                    E::NAME
                );
                let page = if watched_hours(&cal, &deps.settings.times, now()) {
                    Status::Down(text)
                } else {
                    Status::Degraded(format!("{text} (outside market hours)"))
                };
                deps.notify.health(Check::Gateway(E::HEALTH), page);
            }
        }
        if idle(&mut inputs, &mut stop, backoff).await {
            return End::Stopped(None);
        }
        backoff = (backoff * 2).min(CONNECT_BACKOFF_MAX);
    };

    // What the database holds of the account.
    let mut failing = Quiet::default();
    let loaded = loop {
        match deps.store.load(setup.account_id).await {
            Ok(l) => break l,
            Err(e) => {
                if failing.due() {
                    warn!(event = %E::ev("BOOKS_UNREADABLE"), detail = %e, "can't read the {} account's books yet", E::NAME);
                }
            }
        }
        if idle(&mut inputs, &mut stop, RETRY_EVERY).await {
            return End::Stopped(None);
        }
    };

    let refuse = |what: &str, detail: &str| {
        error!(event = %E::ev("DAY_REFUSED"), detail = %detail, "{what}");
        tell::<E, N>(
            deps.notify.as_ref(),
            &E::key("trading"),
            &format!(
                "{0}: {what}, so {0} is not trading. Detail: {detail}",
                E::NAME
            ),
        );
        deps.notify.health(
            Check::Account(E::HEALTH),
            Status::Down(format!("{what}: {detail}")),
        );
    };

    // The adapter: it checks the login and the settings, and learns what IBKR holds.
    let mut options = Options::new(
        deps.account_code.clone(),
        loaded.numbers.last,
        deps.store.order_ids(),
    );
    options.sent_before = loaded
        .numbers
        .open
        .iter()
        .map(|i| IntentId::from_u128(*i))
        .collect();
    let wall = now.clone();
    options.clock_ms = Box::new(move || wall().timestamp_millis());
    let (events_tx, events_rx) = mpsc::channel(4096);
    let adapter = match Adapter::<O::Gw, E>::start(gw.clone(), options, updates, events_tx).await {
        Ok((a, _pump)) => a,
        Err(e) => {
            let what = match e {
                ConnectError::Refused(_) => format!(
                    "IB Gateway's {} login isn't the one this service is set up for",
                    E::NAME
                ),
                ConnectError::Gateway(_) => format!(
                    "IB Gateway's {} order session couldn't be read at the start",
                    E::NAME
                ),
            };
            refuse(&what, &e.to_string());
            stand_down(&mut inputs, &mut stop).await;
            return End::Stopped(None);
        }
    };

    // The watchdog (Doc 10, 10.6), as the Virtual day has it, on this engine's own loop.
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
                        env = E::DB,
                        silent_ms = age,
                        "the {} engine's loop hasn't gone round for over 60 s: aborting, so the service restarts", E::NAME
                    );
                    std::process::abort();
                },
            )
        })));
    let (account_tx, account_rx) = watch::channel::<Option<(Status, Instant)>>(None);
    let beat: Arc<dyn Fn() + Send + Sync> = {
        let s = supervisor.clone();
        let account = account_tx.clone();
        Arc::new(move || {
            if let Some(s) = s.lock().unwrap().as_ref() {
                s.beat(mono());
            }
            account.send_modify(|a| {
                if let Some((_, at)) = a {
                    *at = Instant::now();
                }
            });
        })
    };

    let clock = DayClock::new(now.clone());
    let settings = engine::engine::Settings::<E> {
        account: AccountId::from_u128(setup.account_id),
        bot: BotId::from_u128(setup.bot_id),
        starting_cad: setup.starting_cad,
        limits: setup.limits.clone(),
        times: deps.settings.times,
        budget: setup.budget,
        call: deps.settings.call.clone(),
        spent_this_month_usd: setup.spent_this_month_usd,
        strategies: ai::catalogue::Catalogue::offered(E::ENV),
    };
    let advisor = Beating::new(advisor, Some(beat.clone()));
    let started = now();
    let mono_now = driver::Clock::mono(&clock);
    let venue = BrokerVenue::new(settings.account, adapter.clone())
        .with_journal(deps.store.journal(setup.account_id, setup.bot_id));
    let desk_on = |ledger: Ledger<E>| {
        Desk::on(
            venue,
            events_rx,
            settings.account,
            settings.bot,
            settings.limits.clone(),
            ledger,
            started,
        )
        .map_err(|e| e.to_string())
    };
    // An account with books is taken back from them and from what IBKR still holds. One without starts from
    // IBKR's own balance at its first check.
    let made = if loaded.saved.cash.is_empty() {
        match desk_on(Ledger::<E>::new()) {
            Ok(desk) => Engine::on(settings, advisor, started, mono_now, desk)
                .map(|e| (e, Books::new(setup.bot_id, started, ENGINE_VERSION))),
            Err(e) => Err(e),
        }
    } else {
        let open = loaded
            .open
            .iter()
            .map(|r| open_order::<E>(r, settings.account, setup.bot_id))
            .collect::<Result<Vec<_>, String>>();
        match (rebuild_broker::<E>(&loaded.saved, setup.bot_id), open) {
            (Ok(rebuilt), Ok(open)) => match desk_on(rebuilt.ledger.clone()) {
                Ok(desk) => Engine::take_back(
                    settings,
                    advisor,
                    started,
                    mono_now,
                    desk,
                    &rebuilt.kept,
                    open,
                )
                .await
                .map(|e| {
                    let books = Books::resumed(setup.bot_id, started, ENGINE_VERSION, &e, &rebuilt);
                    (e, books)
                }),
                Err(e) => Err(e),
            },
            (Err(e), _) | (_, Err(e)) => Err(e),
        }
    };
    let (mut engine, books) = match made {
        Ok(pair) => pair,
        Err(m) => {
            refuse(
                &format!(
                    "the {} account's books couldn't be taken back from the database",
                    E::NAME
                ),
                &m,
            );
            stand_down(&mut inputs, &mut stop).await;
            return End::Stopped(None);
        }
    };
    {
        let ledger = engine.desk().ledger();
        let held: Vec<String> = ledger
            .positions()
            .iter()
            .map(|(s, p)| format!("{} {s}", p.qty.normalize()))
            .collect();
        info!(
            event = %E::ev("DAY_STARTED"),
            usd = %ledger.cash(domain::Currency::Usd),
            positions = %held.join(", "),
            open_orders = loaded.open.len(),
            "the {} day is running", E::NAME
        );
    }
    // Live's arming and its sessions so far, from before this start: today's isn't behind it yet.
    if let Some(a) = &deps.arming {
        engine.set_arming(a.clone());
    }
    if E::ENV == domain::Env::Live {
        let behind = match deps.store.day_starts(setup.account_id).await {
            Ok(starts) => sessions_behind(&cal, &starts, started),
            Err(e) => {
                // Unknown: the cap holds, as it does on a first session.
                warn!(event = %E::ev("SESSIONS_UNREADABLE"), detail = %e, "can't read the {} sessions behind the account; the first sessions' cap holds", E::NAME);
                0
            }
        };
        engine.set_sessions_behind(behind, started);
    }
    let _ = deps
        .store
        .record_event(
            &E::ev("DAY_STARTED"),
            &json!({ "account": uuid(setup.account_id), "bot": uuid(setup.bot_id) }).to_string(),
        )
        .await;
    engine.wait_for_prices();
    engine.report(Check::Database, Status::Healthy, mono_now);
    engine.set_yours(symbols(&loaded.yours));

    let (out_tx, out_rx) = mpsc::unbounded_channel::<Output>();
    let (shown_tx, _shown_rx) = watch::channel(Shown {
        entries_open: false,
        halted: false,
        state: State::Created,
    });
    let seen = Arc::new(Mutex::new(Seen {
        books,
        runs: RunLog::new(setup.account_id, E::ROWS, started, &loaded.diffs),
        started,
        audited: 0,
        calls: 0,
        picked: 0,
        alerts: 0,
        reports: 0,
        state: None,
        reconciled_at: None,
    }));
    let observer = {
        let (seen, out, beat, notify) = (
            seen.clone(),
            out_tx.clone(),
            beat.clone(),
            deps.notify.clone(),
        );
        let desk = deps.desk.clone();
        move |e: &mut PaperEngine<A, O::Gw, E>| {
            beat();
            if let Some((status, _)) = e.health_of(Check::Account(E::HEALTH)) {
                let _ = account_tx.send(Some((status, Instant::now())));
            }
            seen.lock().unwrap().look(e, &out, notify.as_ref(), false);
            desk.publish(desk_state(e));
        }
    };
    // The reconciliation screen: what it asks from now on, and, once this session is over, that nothing runs.
    let asks = deps.desk.listen();
    let _running = Running(deps.desk.clone());
    // The session's own end: the service stopping, or the order session gone for good.
    let (over_tx, over) = watch::channel(false);
    // The loop's inputs: the shared ones and the day's own, until the session is over. The shared queue comes
    // back for the next session.
    let (in_tx, in_rx) = mpsc::channel::<Input>(crate::day::INPUT_QUEUE);
    let in_tx_plan = in_tx.clone();
    let screen = tokio::spawn(screen(
        deps.store.clone(),
        setup.account_id,
        asks,
        in_tx.clone(),
        seen.clone(),
        over.clone(),
    ));
    let forward = {
        let mut over = over.clone();
        // Each session's copy hasn't seen the ranking yet, so an engine made after the search gets it as well.
        let mut ranking = ranking;
        let mut asks_strength = marketdata::strength::envs().contains(&E::DB);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    () = stopped(&mut over) => return inputs,
                    r = ranking.changed(), if asks_strength => {
                        asks_strength = r.is_ok();
                        let found = ranking.borrow_and_update().clone();
                        if let Some((day, strengths)) = found
                            && r.is_ok()
                            && in_tx.send(Input::Strengths(day, strengths)).await.is_err()
                        {
                            return inputs;
                        }
                    }
                    i = inputs.recv() => match i {
                        Some(i) => {
                            if in_tx.send(i).await.is_err() {
                                return inputs;
                            }
                        }
                        None => return inputs,
                    },
                }
            }
        })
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
        setup.account_id,
        setup.bot_id,
        out_rx,
    ));
    let poll = tokio::spawn(database_poll(
        deps.store.clone(),
        E::DB,
        setup.clone(),
        now.clone(),
        own.clone(),
        lines,
        feed,
        over.clone(),
    ));
    let gateway = tokio::spawn(gateway_health(
        adapter.clone(),
        deps.notify.clone(),
        own,
        over.clone(),
    ));
    let account = tokio::spawn(account_health::<E, N>(
        deps.notify.clone(),
        account_rx,
        over.clone(),
    ));
    let plan = tokio::spawn(cash_plan_poll(deps.store.clone(), in_tx_plan, over.clone()));

    let lost = tokio::select! {
        biased;
        () = stopped(&mut stop) => None,
        why = deps.orders.ended(&gw) => Some(why),
    };
    let _ = over_tx.send(true);
    match &lost {
        None => info!(event = %E::ev("DAY_STOPPING"), "the {} day is stopping", E::NAME),
        Some(why) => warn!(
            event = %E::ev("SESSION_LOST"),
            detail = %why,
            "IB Gateway's {} order session is gone for good: saving, then connecting again", E::NAME
        ),
    }
    drop(supervisor.lock().unwrap().take());
    for t in [&poll, &gateway, &account, &screen, &plan] {
        t.abort();
    }
    let _ = (
        poll.await,
        gateway.await,
        account.await,
        screen.await,
        plan.await,
    );
    let inputs = forward.await.ok();
    let mut engine = match driver.await {
        Ok(e) => e,
        Err(e) => {
            error!(event = %E::ev("DAY_FAILED"), detail = %e, "the {} engine's loop ended with a fault", E::NAME);
            return End::Stopped(None);
        }
    };
    if lost.is_some() {
        // No order can be sent or cancelled on this session any more; what IBKR holds stays there, stops
        // included. The engine isn't stopped, it is made again: first everything it did is saved, because the
        // next one reads the account back from the database.
        seen.lock()
            .unwrap()
            .look(&mut engine, &out_tx, deps.notify.as_ref(), false);
        drop(out_tx);
        tell::<E, N>(
            deps.notify.as_ref(),
            &E::key("trading"),
            &format!(
                "{0}: IB Gateway's order session ended and didn't come back by itself. The orders IBKR holds, \
                 stops included, stay in place. {0} connects again and takes the account back as IBKR has it.",
                E::NAME
            ),
        );
        tokio::select! {
            biased;
            () = stopped(&mut stop) => return End::Stopped(Some(Box::new(engine))),
            _ = writer => {}
        }
        drop(engine);
        return match inputs {
            Some(inputs) => End::Lost(inputs),
            None => End::Stopped(None),
        };
    }
    // The stop itself comes after the observer's last look: its rows, and every ended order's comparison row.
    engine.shutdown(now());
    seen.lock()
        .unwrap()
        .look(&mut engine, &out_tx, deps.notify.as_ref(), true);
    drop(out_tx);
    if tokio::time::timeout(STOP_GRACE, writer).await.is_err() {
        warn!(
            event = %E::ev("DAY_UNSAVED"),
            "some of the {} day's rows weren't saved before the stop", E::NAME
        );
    }
    let _ = tokio::time::timeout(
        STOP_GRACE,
        deps.store
            .bot_status(setup.bot_id, engine.bot().state().db_name()),
    )
    .await;
    info!(event = %E::ev("DAY_STOPPED"), "the {} day stopped", E::NAME);
    End::Stopped(Some(Box::new(engine)))
}

fn symbols(yours: &BTreeMap<String, Decimal>) -> BTreeMap<Symbol, Decimal> {
    yours
        .iter()
        .filter_map(|(s, q)| Symbol::new(s).ok().map(|s| (s, *q)))
        .collect()
}

/// What the reconciliation screen shows of the engine.
fn desk_state<A: Advisor + 'static, G: Gateway, E: DayEnv>(e: &PaperEngine<A, G, E>) -> DeskState {
    let triggers = e.bot().triggers();
    DeskState {
        running: true,
        blocked_by_your_orders: e
            .blocked_by_your_orders()
            .iter()
            .map(|s| s.to_string())
            .collect(),
        mismatch: triggers.contains(&Trigger::ReconMismatch),
        unexpected: triggers.contains(&Trigger::Unexpected),
        holds: crate::day::holds(triggers),
    }
}

/// Says that no Paper day runs once the session that holds it is over, however it ends.
struct Running(DeskLink);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.publish(DeskState::default());
    }
}

/// Passes on to the engine what you do on the reconciliation screen, until the session is over.
async fn screen<E: DayEnv, P: PaperStore<E>>(
    store: Arc<P>,
    account: u128,
    mut asks: broadcast::Receiver<Ask>,
    inputs: mpsc::Sender<Input>,
    seen: Arc<Mutex<Seen>>,
    mut over: watch::Receiver<bool>,
) {
    loop {
        let ask = tokio::select! {
            biased;
            () = stopped(&mut over) => return,
            a = asks.recv() => match a {
                Ok(a) => a,
                // Too many at once to keep: read everything again, which covers what was missed.
                Err(broadcast::error::RecvError::Lagged(_)) => Ask::Reload,
                Err(broadcast::error::RecvError::Closed) => return,
            },
        };
        let pass: Vec<Input> = match ask {
            Ask::Check => vec![Input::AskCheck],
            Ask::Reload => match store.marked(account).await {
                Ok(m) => {
                    // A difference you resolved that IBKR still shows is a new one, with a row of its own.
                    seen.lock().unwrap().runs.seed(&m.diffs);
                    vec![Input::Yours(symbols(&m.yours)), Input::AskCheck]
                }
                Err(e) => {
                    warn!(event = %E::ev("SCREEN_UNREADABLE"), detail = %e, "can't read what the reconciliation screen changed; the next change or restart reads it");
                    vec![Input::AskCheck]
                }
            },
            Ask::TakeCash { by } => vec![Input::TakeCash(by)],
            Ask::ClearOrderBlock { symbol, by } => match Symbol::new(&symbol) {
                Ok(s) => vec![Input::ClearOrderBlock(s, by)],
                Err(_) => vec![],
            },
            Ask::Resume { by } => {
                info!(event = %E::ev("RESUME_ASKED"), by = %by, "the reconciliation screen asked {} to run again", E::NAME);
                vec![Input::ResumeReconciled]
            }
            Ask::ClearHold { trigger, by } => {
                crate::day::hold_input(&trigger, by).into_iter().collect()
            }
        };
        for i in pass {
            if inputs.send(i).await.is_err() {
                return;
            }
        }
    }
}

/// What the day has already passed on of the engine, so each thing goes to the writer once.
struct Seen {
    books: Books,
    runs: RunLog,
    started: DateTime<Utc>,
    audited: usize,
    calls: usize,
    picked: usize,
    alerts: usize,
    reports: usize,
    state: Option<(State, std::collections::BTreeSet<engine::bot::Trigger>)>,
    reconciled_at: Option<Millis>,
}

impl Seen {
    /// Passes on what the engine's last step added. `last`: the service is stopping, so every ended order's
    /// comparison row goes now.
    fn look<A: Advisor + 'static, G: Gateway, E: DayEnv, N: Notifier>(
        &mut self,
        e: &mut PaperEngine<A, G, E>,
        out: &mpsc::UnboundedSender<Output>,
        notify: &N,
        last: bool,
    ) {
        for r in e.audit().rows()[self.audited..]
            .iter()
            .filter(|r| engines_own(r))
        {
            let _ = out.send(Output::Audit(Box::new(audit_row(r, self.started))));
        }
        self.audited = e.audit().len();
        // Each reconciliation once, when it is made: between two of them the page's own time to live counts.
        if let Some((status, at)) = e.health_of(Check::Reconciled(E::HEALTH))
            && self.reconciled_at != Some(at)
        {
            self.reconciled_at = Some(at);
            notify.health(Check::Reconciled(E::HEALTH), status);
        }
        for c in &e.calls()[self.calls..] {
            let _ = out.send(Output::Call(c.clone()));
        }
        self.calls = e.calls().len();
        for p in &e.picked()[self.picked..] {
            let _ = out.send(Output::Picks(p.clone()));
        }
        self.picked = e.picked().len();
        let mut missed = Vec::new();
        for a in &e.alerts()[self.alerts..] {
            match missed_before(a, self.started) {
                Some(m) => missed.push(m),
                None => {
                    let _ = out.send(Output::Alert(a.clone()));
                }
            }
        }
        if !missed.is_empty() {
            let _ = out.send(Output::Alert(started_late(self.started, &missed)));
        }
        self.alerts = e.alerts().len();
        for r in &e.reports()[self.reports..] {
            let _ = out.send(Output::Report(r.clone()));
        }
        self.reports = e.reports().len();
        // The books first: a comparison row points at its order's own rows.
        let step = self.books.step(e);
        if !step.is_empty() {
            let _ = out.send(Output::Book(Box::new(step)));
        }
        for run in self.runs.rows(&e.take_rounds()) {
            let _ = out.send(Output::Run(Box::new(run)));
        }
        let epoch = e.desk().epoch();
        for row in shadow_rows(E::ROWS, epoch, &e.take_shadow(last)) {
            let _ = out.send(Output::Shadow(Box::new(row)));
        }
        let s = (e.bot().state(), e.bot().triggers().clone());
        if self.state.as_ref() != Some(&s) {
            let _ = out.send(Output::Status(s.0, e.held_by()));
            self.state = Some(s);
        }
    }
}

/// Tells the engine and the health page how the Paper Gateway's order session is, every 2 seconds.
async fn gateway_health<E: DayEnv, G: Gateway, N: Notifier>(
    adapter: Arc<Adapter<G, E>>,
    notify: Arc<N>,
    inputs: mpsc::Sender<Input>,
    mut stop: watch::Receiver<bool>,
) {
    let health = adapter.health();
    loop {
        let status = gateway_status(&health.borrow());
        notify.health(Check::Gateway(E::HEALTH), status.clone());
        if inputs
            .send(Input::Report(Check::Gateway(E::HEALTH), status))
            .await
            .is_err()
        {
            return;
        }
        if pause(&mut stop, HEALTH_EVERY).await {
            return;
        }
    }
}

/// How long the engine's loop may say nothing before the account's check stops being reported.
const ACCOUNT_QUIET: Duration = Duration::from_secs(10);

/// Passes the cash plan's Settings amount to the engine (Doc 8, 8.10): at once, then each time it changes, read
/// every 15 seconds. An amount that can't be read leaves the engine with the last one it had, and is said once
/// until it can be read again.
async fn cash_plan_poll<E: DayEnv, P: PaperStore<E>>(
    store: Arc<P>,
    inputs: mpsc::Sender<Input>,
    mut stop: watch::Receiver<bool>,
) {
    let mut last: Option<Decimal> = None;
    let mut failing = Quiet::default();
    loop {
        match store.cash_plan().await {
            Ok(usd) => {
                failing.reset();
                if last != Some(usd) {
                    info!(event = "CASH_PLAN_READ", usd = %usd, "the cash plan's amount in force");
                    if inputs.send(Input::CashPlan(usd)).await.is_err() {
                        return;
                    }
                    last = Some(usd);
                }
            }
            Err(e) => {
                if failing.due() {
                    warn!(event = "CASH_PLAN_UNREADABLE", detail = %e, "can't read the cash plan's amount; the last one read stays");
                }
            }
        }
        if pause(&mut stop, POLL_EVERY).await {
            return;
        }
    }
}

/// Reports the Paper account's check to the health page every 2 seconds, as the engine's loop last found it.
async fn account_health<E: DayEnv, N: Notifier>(
    notify: Arc<N>,
    account: watch::Receiver<Option<(Status, Instant)>>,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        let last = account.borrow().clone();
        if let Some((status, at)) = last
            && at.elapsed() <= ACCOUNT_QUIET
        {
            notify.health(Check::Account(E::HEALTH), status);
        }
        if pause(&mut stop, HEALTH_EVERY).await {
            return;
        }
    }
}

/// Saves what the engine's steps added, in order, trying again while the database is away; and passes the alerts
/// and the summary on at once. Ends once the engine's loop has ended and everything is saved.
async fn writer<E: DayEnv, P: PaperStore<E>, N: Notifier>(
    store: Arc<P>,
    notify: Arc<N>,
    account: u128,
    bot: u128,
    mut rx: mpsc::UnboundedReceiver<Output>,
) {
    let mut pending: VecDeque<Output> = VecDeque::new();
    let mut open = true;
    let mut failing = Quiet::default();
    let mut refusal_told = false;
    loop {
        if open {
            let next = if pending.is_empty() {
                rx.recv().await
            } else {
                tokio::select! {
                    o = rx.recv() => o,
                    () = tokio::time::sleep(RETRY_EVERY) => {
                        flush::<E, P, N>(&store, notify.as_ref(), account, bot, &mut pending, &mut failing, &mut refusal_told).await;
                        continue;
                    }
                }
            };
            match next {
                Some(o) => {
                    said::<E, N>(notify.as_ref(), &o);
                    pending.push_back(o);
                }
                None => open = false,
            }
        }
        flush::<E, P, N>(
            &store,
            notify.as_ref(),
            account,
            bot,
            &mut pending,
            &mut failing,
            &mut refusal_told,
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

/// The alerts and the summary, the moment a step adds them.
fn said<E: DayEnv, N: Notifier>(notify: &N, o: &Output) {
    match o {
        Output::Alert(text) => {
            warn!(event = "TRADING_ALERT", env = E::DB, detail = %text, "the {} engine's alert", E::NAME);
            let key = if text.starts_with("ai_budget:") {
                E::key("ai_budget")
            } else {
                E::key("trading")
            };
            tell::<E, N>(notify, &key, &format!("{}: {text}", E::NAME));
        }
        Output::Report(r) => {
            info!(event = "DAY_REVIEWED", env = E::DB, session = %r.session, differences = r.differences.len(), "after-close review");
            tell::<E, N>(notify, &E::key("summary"), &r.summary);
        }
        Output::Status(s, held_by) => {
            info!(
                event = "BOT_STATE",
                env = E::DB,
                state = s.db_name(),
                held_by = %held_by.join(" | "),
                "the {} bot's state", E::NAME
            );
        }
        Output::Call(c) => {
            info!(
                event = "AI_CALL",
                env = E::DB,
                purpose = c.purpose.db_name(),
                outcome = c.outcome,
                cost_usd = %c.cost_usd,
                attempt = c.attempt,
                "an AI call ended"
            );
        }
        Output::Audit(row) => crate::day::log_assignment(E::DB, row),
        Output::Book(_) | Output::Run(_) | Output::Shadow(_) | Output::Picks(_) => {}
    }
}

/// Saves the pending rows in order, stopping at the first one the database is away for, so nothing is saved out
/// of order. A row the database refuses for itself is dropped with an error, and told once.
async fn flush<E: DayEnv, P: PaperStore<E>, N: Notifier>(
    store: &Arc<P>,
    notify: &N,
    account: u128,
    bot: u128,
    pending: &mut VecDeque<Output>,
    failing: &mut Quiet,
    refusal_told: &mut bool,
) {
    while let Some(o) = pending.front() {
        let (what, r) = match o {
            Output::Call(c) => {
                let id = call_id(c, bot);
                (
                    "an AI call",
                    store
                        .save_call(&call_row(c, id, bot, E::DB))
                        .await
                        .map_err(BookError::Away),
                )
            }
            Output::Picks(p) => (
                "Claude's picks",
                match crate::picks::keep(store.as_ref(), E::DB, bot, p).await {
                    Ok(k) => {
                        tell::<E, N>(notify, &E::key("trading"), &k.words(E::NAME));
                        Ok(())
                    }
                    Err(e) => Err(BookError::Away(e)),
                },
            ),
            Output::Report(r) => {
                let details = json!({
                    "session": r.session.to_string(),
                    "differences": r.differences,
                    "equityCad": r.snapshot.equity_cad.round_dp(2).to_string(),
                    "summary": r.summary,
                    "auditAnchor": { "seq": r.anchor.0, "hash": r.anchor.1 },
                });
                (
                    "the day's review",
                    store
                        .record_event("DAY_REVIEWED", &details.to_string())
                        .await
                        .map_err(BookError::Away),
                )
            }
            Output::Status(s, _) => (
                "the bot's state",
                store
                    .bot_status(bot, s.db_name())
                    .await
                    .map_err(BookError::Away),
            ),
            Output::Alert(_) => ("an alert", Ok(())),
            Output::Audit(row) => ("an audit row", store.save_audit(row).await),
            Output::Book(step) => (
                "a step of the account's books",
                store.save_book(account, bot, step).await,
            ),
            Output::Run(run) => ("a check with IBKR", store.save_run(run).await),
            Output::Shadow(row) => ("a simulator comparison row", store.save_shadow(row).await),
        };
        match r {
            Ok(()) => {
                failing.reset();
                pending.pop_front();
            }
            Err(BookError::Refused(e)) => {
                error!(event = %E::ev("ROW_REFUSED"), what, detail = %e, "the database refused a row of the {} day; it is not saved", E::NAME);
                if !*refusal_told {
                    *refusal_told = true;
                    tell::<E, N>(
                        notify,
                        &E::key("trading"),
                        &format!(
                            "{}: the database refused {what}, so the pages will miss rows. The trading itself \
                             goes on. Detail: {e}",
                            E::NAME
                        ),
                    );
                }
                pending.pop_front();
            }
            Err(BookError::Away(e)) => {
                if failing.due() {
                    warn!(
                        event = "DAY_SAVE_FAILED",
                        env = E::DB,
                        detail = %e,
                        waiting = pending.len(),
                        "the {} day's rows wait for the database", E::NAME
                    );
                }
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gateway_check_is_down_only_when_not_even_an_exit_can_go() {
        let mut h = Health::connected(Vec::new());
        assert_eq!(gateway_status(&h), Status::Healthy);
        // Entries can't go, exits can: a warning, and the adapter itself refuses the entries.
        h.order_bugs.push(110);
        assert!(matches!(gateway_status(&h), Status::Degraded(m) if m.contains("malformed")));
        h.link_up = false;
        assert!(matches!(gateway_status(&h), Status::Down(m) if m.contains("not connected")));
    }
}
