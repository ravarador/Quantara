//! A whole Virtual trading day through the service's day runner (Stage 5, B54; Doc 5, 5.1), on Tuesday 1 December
//! 2026, with Tokio's time paused so the day takes seconds. Everything outside is scripted in memory: the database,
//! IB Gateway's market data session, Alpha Vantage, the dashboard and a Claude that takes 30 seconds to answer.
//!
//! The day starts at 7:50 in New York before the Gateway is up, and it has to manage alone:
//!
//! * the Gateway comes up at 8:05, and its session ends for good at 11:00 (ibapi gave up) until 11:02;
//! * the database fails from 11:30 to 11:36, while the heartbeat says so;
//! * the earnings calendar at 8:00, the wide search of 210 other stocks once the Gateway is up, the scanner at 8:30,
//!   and an approval of one of its picks at 9:05, whose line and history (fetched from IBKR, the database having too
//!   little) arrive mid-morning;
//! * the AI's calls, trading and the after-close review, and a stop at 5:30. The day's one trade closes on its
//!   stop before noon, so nothing is held at 3:30 and there is no hold-or-exit call; the engine's five-day test
//!   covers that call.

use chrono::{DateTime, Duration as Span, NaiveDate, TimeZone, Utc};
use chrono_tz::America::New_York;
use domain::{Bar, MarketEvent, PriceLabel, Quote, Symbol};
use engine::engine::{Advisor, Answer, Call, Failure};
use engine::universe::{Approval, CorporateAction};
use marketdata::hub::GapKey;
use marketdata::scanner::{Pick, ScanStore, Taken};
use marketdata::{Batch, Sink, SinkError};
use ops::halts::HaltSet;
use ops::health::{Check, Status};
use ports::{
    DailyBar, DailyHistory, EarningsSource, FeedError, HistorySource, MarketDataFeed, ScanHit,
    ScanRequest, ScannerSource,
};
use risk::Limits;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch};
use tradingd::day::{self, DayStore, Deps, Earnings, Gateway, History, Notifier, Setup, Watched};

/// What the feed was asked, with when.
type Log = Arc<Mutex<Vec<(DateTime<Utc>, String)>>>;
/// Each AI call: when, and its purpose.
type Asked = (DateTime<Utc>, &'static str);

const ACCOUNT: u128 = 0xA1;
const BOT: u128 = 0xB1;
const IDS: [(&str, u128); 7] = [
    ("AAPL", 1),
    ("MSFT", 2),
    ("NVDA", 3),
    ("AMD", 4),
    ("NOMIN", 5),
    ("SPY", 6),
    ("QQQ", 7),
];

fn d(x: &str) -> Decimal {
    Decimal::from_str(x).unwrap()
}

fn sym(s: &str) -> Symbol {
    Symbol::new(s).unwrap()
}

fn id_of(s: &str) -> u128 {
    IDS.iter().find(|(n, _)| *n == s).unwrap().1
}

fn date() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
}

fn et(h: u32, m: u32) -> DateTime<Utc> {
    New_York
        .from_local_datetime(&date().and_hms_opt(h, m, 0).unwrap())
        .unwrap()
        .with_timezone(&Utc)
}

fn at_et(day: NaiveDate, h: u32, m: u32) -> DateTime<Utc> {
    New_York
        .from_local_datetime(&day.and_hms_opt(h, m, 0).unwrap())
        .unwrap()
        .with_timezone(&Utc)
}

/// The sessions before the day, oldest first.
fn sessions_before(n: usize) -> Vec<NaiveDate> {
    let cal = calendar::Calendar::nyse();
    let mut out = Vec::new();
    let mut day = date();
    while out.len() < n {
        day = day::previous_session(&cal, day).unwrap();
        out.push(day);
    }
    out.reverse();
    out
}

/// Sixty sessions of an orderly uptrend, as the engine's five-day test has them, so the swing strategy has its
/// averages and its 20-day high.
fn trend(base: Decimal, high: Decimal, low: Decimal) -> Vec<DailyBar> {
    trend_of(60, base, high, low)
}

fn trend_of(sessions: usize, base: Decimal, high: Decimal, low: Decimal) -> Vec<DailyBar> {
    sessions_before(sessions)
        .into_iter()
        .enumerate()
        .map(|(i, date)| {
            let close = base * (Decimal::ONE - Decimal::new((sessions - i) as i64, 3));
            DailyBar {
                date,
                open: close - d("0.20"),
                high: close + high,
                low: close - low,
                close,
                volume: Decimal::from(3_900_000),
            }
        })
        .collect()
}

/// The time an event happens.
fn time_of(e: &MarketEvent) -> DateTime<Utc> {
    match e {
        MarketEvent::Bar(b) => b.end(),
        MarketEvent::Quote(q) => q.at,
        MarketEvent::Gap { to, .. } => *to,
        _ => panic!("not scripted"),
    }
}

fn quote(symbol: &Symbol, mid: Decimal, half_spread: Decimal, at: DateTime<Utc>) -> MarketEvent {
    MarketEvent::Quote(Quote {
        symbol: symbol.clone(),
        bid: mid - half_spread,
        ask: mid + half_spread,
        bid_size: Decimal::from(100),
        ask_size: Decimal::from(100),
        last: Some(mid),
        at,
        label: PriceLabel::Live,
    })
}

/// Everything IB Gateway sends on the day: each stock's 1-minute bars with a quote every 2 seconds between them, and
/// USD.CAD quoted all day.
struct Script {
    events: HashMap<Symbol, Vec<MarketEvent>>,
    /// IBKR's daily bars, by symbol.
    daily: HashMap<String, Vec<DailyBar>>,
    /// What the scans find.
    scans: Vec<&'static str>,
    /// The most traded US stocks, each with the dollars it trades a day: what the wide search's scans look among.
    market: Vec<(Symbol, u64)>,
}

/// The daily bars of the market's stock `W<i>`: up `i` tenths of a percent over six months, 3 dollars a day wide.
fn riser(i: u64) -> Vec<DailyBar> {
    (sessions_before(127).into_iter().zip(0..))
        .map(|(date, n)| {
            let close = d("100") + Decimal::from(i * n) / Decimal::from(1260);
            DailyBar {
                date,
                open: close,
                high: close + d("1.5"),
                low: close - d("1.5"),
                close,
                volume: Decimal::from(2_000_000),
            }
        })
        .collect()
}

fn script() -> Script {
    let cal = calendar::Calendar::nyse();
    let s = cal.day(date()).unwrap().session().unwrap().clone();
    let specs = [
        ("AAPL", 14_940, 12),
        ("MSFT", 39_840, 12),
        ("NVDA", 11_950, 4),
        ("SPY", 60_000, 2),
        ("QQQ", 50_000, 2),
    ]
    .map(|(name, open, vol)| {
        let mut spec = testkit::SymbolSpec::new(name, open);
        spec.volatility_bp = vol;
        spec
    })
    .to_vec();
    let built = testkit::DaySpec {
        open: s.open,
        close: s.close,
        bar_seconds: 60,
        seed: 7,
        symbols: specs,
    }
    .build();
    let mut events: HashMap<Symbol, Vec<MarketEvent>> = HashMap::new();
    for b in built.bars() {
        let b = Bar {
            label: PriceLabel::Live,
            ..b.clone()
        };
        let list = events.entry(b.symbol.clone()).or_default();
        for k in 1..30 {
            let mid =
                (b.open + (b.close - b.open) * Decimal::from(k) / Decimal::from(30)).round_dp(2);
            list.push(quote(
                &b.symbol,
                mid,
                d("0.01"),
                b.start + Span::seconds(2 * k),
            ));
        }
        list.push(MarketEvent::Bar(b.clone()));
        list.push(quote(&b.symbol, b.close, d("0.01"), b.end()));
    }
    let fx = sym(day::FX);
    let mut t = et(7, 45);
    let mut fx_events = Vec::new();
    while t < et(17, 45) {
        fx_events.push(quote(&fx, d("1.3950"), d("0.0005"), t));
        t += if t >= s.open - Span::minutes(1) && t < s.close + Span::minutes(1) {
            Span::seconds(2)
        } else {
            Span::seconds(30)
        };
    }
    events.insert(fx, fx_events);
    // Ranges wide enough for the scanner's ATR filter (1.5% to 10%), with NVDA's highs close under its open.
    Script {
        events,
        daily: HashMap::from([
            ("NVDA".to_string(), trend(d("120"), d("0.30"), d("2.00"))),
            ("AMD".to_string(), trend(d("140"), d("2.00"), d("2.00"))),
            ("SPY".to_string(), trend_of(225, d("600"), d("3"), d("3"))),
            ("QQQ".to_string(), trend_of(225, d("500"), d("3"), d("3"))),
        ]),
        scans: vec!["NVDA", "AMD"],
        market: (0..210)
            .map(|i| (sym(&format!("W{i}")), 30_000_000 + 5_000_000 * i))
            .collect(),
    }
}

/// One connection to the scripted Gateway. Its subscriptions play the script from the moment they are made; once
/// the connection ends, nothing more comes.
struct Feed {
    script: Arc<Script>,
    now: day::Now,
    /// When ibapi gives up on this connection, if it does.
    ends_at: Option<DateTime<Utc>>,
    dead: Arc<AtomicBool>,
    tasks: Mutex<HashMap<Symbol, tokio::task::JoinHandle<()>>>,
    log: Log,
}

impl Drop for Feed {
    fn drop(&mut self) {
        for (_, t) in self.tasks.lock().unwrap().drain() {
            t.abort();
        }
    }
}

impl MarketDataFeed for Feed {
    async fn subscribe(&self, symbol: &Symbol) -> Result<mpsc::Receiver<MarketEvent>, FeedError> {
        let now = (self.now)();
        self.log
            .lock()
            .unwrap()
            .push((now, format!("subscribe {symbol}")));
        let Some(all) = self.script.events.get(symbol) else {
            return Err(FeedError(format!("no security definition for {symbol}")));
        };
        let events: Vec<MarketEvent> = all.iter().filter(|e| time_of(e) >= now).cloned().collect();
        let (tx, rx) = mpsc::channel(1024);
        let (clock, dead) = (self.now.clone(), self.dead.clone());
        let task = tokio::spawn(async move {
            for e in events {
                let wait = time_of(&e) - clock();
                if wait > Span::zero() {
                    tokio::time::sleep(wait.to_std().unwrap()).await;
                }
                if dead.load(Ordering::SeqCst) || tx.send(e).await.is_err() {
                    return;
                }
            }
            // The line stays open, quiet, as IBKR's does after the close.
            std::future::pending::<()>().await;
        });
        if let Some(old) = self.tasks.lock().unwrap().insert(symbol.clone(), task) {
            old.abort();
        }
        Ok(rx)
    }

    async fn unsubscribe(&self, symbol: &Symbol) {
        if let Some(t) = self.tasks.lock().unwrap().remove(symbol) {
            t.abort();
        }
    }
}

impl HistorySource for Feed {
    /// One bar for the first minute asked for, except for a stock the script has no history for.
    async fn minute_bars(
        &self,
        symbol: &Symbol,
        from: DateTime<Utc>,
        _to: DateTime<Utc>,
    ) -> Result<Vec<Bar>, FeedError> {
        self.log.lock().unwrap().push((
            (self.now)(),
            format!("minutes {symbol} {}", from.format("%Y-%m-%d %H:%M")),
        ));
        if symbol.as_str() == "NOMIN" {
            return Err(FeedError(format!("no minutes for {symbol}")));
        }
        Ok(vec![Bar {
            symbol: symbol.clone(),
            start: from,
            seconds: 60,
            open: d("100"),
            high: d("100"),
            low: d("100"),
            close: d("100"),
            volume: d("5000"),
            label: PriceLabel::Historical,
        }])
    }
}

impl ScannerSource for Feed {
    async fn scan(&self, request: &ScanRequest) -> Result<Vec<ScanHit>, FeedError> {
        let rows: Vec<Symbol> = match request.above_usd_volume.zip(request.below_usd_volume) {
            Some((low, high)) => (self.script.market.iter())
                .filter(|(_, usd)| (low..=high).contains(usd))
                .map(|(s, _)| s.clone())
                .take(50)
                .collect(),
            None => self.script.scans.iter().map(|s| sym(s)).collect(),
        };
        Ok((rows.into_iter().zip(0..))
            .map(|(symbol, rank)| ScanHit {
                scan_code: request.scan_code.clone(),
                rank,
                symbol,
                primary_exchange: "NASDAQ".into(),
                currency: "USD".into(),
                con_id: None,
            })
            .collect())
    }
}

impl DailyHistory for Feed {
    async fn daily_bars(&self, symbol: &Symbol, sessions: u32) -> Result<Vec<DailyBar>, FeedError> {
        self.log
            .lock()
            .unwrap()
            .push(((self.now)(), format!("daily {symbol} {sessions}")));
        let one_of_many = symbol.as_str().strip_prefix('W').map(|i| i.parse());
        let all = match (self.script.daily.get(symbol.as_str()), one_of_many) {
            (Some(bars), _) => bars.clone(),
            (None, Some(Ok(i))) => riser(i),
            _ => return Err(FeedError(format!("no history for {symbol}"))),
        };
        Ok(all[all.len().saturating_sub(sessions as usize)..].to_vec())
    }
}

/// The scripted Gateway: up from 8:05; its session ends at 11:00 and connections are refused until 11:02.
struct ScriptGateway {
    script: Arc<Script>,
    now: day::Now,
    up_from: DateTime<Utc>,
    lost: (DateTime<Utc>, DateTime<Utc>),
    /// Each connection tried: when, and whether it opened.
    connects: Mutex<Vec<(DateTime<Utc>, bool)>>,
    log: Log,
}

impl Gateway for ScriptGateway {
    type Feed = Feed;

    async fn connect(&self) -> Result<Arc<Feed>, String> {
        let t = (self.now)();
        let up = t >= self.up_from && !(t >= self.lost.0 && t < self.lost.1);
        self.connects.lock().unwrap().push((t, up));
        if !up {
            return Err("connection refused".into());
        }
        Ok(Arc::new(Feed {
            script: self.script.clone(),
            now: self.now.clone(),
            ends_at: (t < self.lost.0).then_some(self.lost.0),
            dead: Arc::new(AtomicBool::new(false)),
            tasks: Mutex::new(HashMap::new()),
            log: self.log.clone(),
        }))
    }

    async fn ended(&self, feed: &Arc<Feed>) -> String {
        match feed.ends_at {
            Some(end) => {
                let wait = end - (self.now)();
                if wait > Span::zero() {
                    tokio::time::sleep(wait.to_std().unwrap()).await;
                }
                feed.dead.store(true, Ordering::SeqCst);
                "ibapi gave up reconnecting after 20 attempts".into()
            }
            None => std::future::pending().await,
        }
    }

    async fn skew_ms(&self, _feed: &Arc<Feed>) -> Result<u64, String> {
        Ok(15)
    }
}

/// Alpha Vantage's calendar, with a date for a stock the database knows.
struct Calendar;

impl EarningsSource for Calendar {
    async fn calendar(&self) -> Result<String, FeedError> {
        Ok(
            "symbol,name,reportDate,fiscalDateEnding,estimate,currency\r\n\
            AAPL,Apple Inc,2027-01-28,2026-12-31,2.35,USD\r\n\
            ZZZZ,Unknown Corp,2027-01-29,2026-12-31,,USD\r\n"
                .into(),
        )
    }
}

struct Key;

impl Earnings for Key {
    type Source = Calendar;
    async fn source(&self) -> Result<Calendar, String> {
        Ok(Calendar)
    }
}

/// The dashboard: every event and health report, with its time.
struct Board {
    now: day::Now,
    events: Mutex<Vec<(DateTime<Utc>, String, String)>>,
    health: Mutex<Vec<(DateTime<Utc>, Check, Status)>>,
    /// The symbols of the quotes and complete bars passed on for the dashboard's pages to show.
    shown: Mutex<(Vec<Symbol>, Vec<Symbol>)>,
}

impl Notifier for Board {
    fn quote(&self, q: &domain::Quote) {
        self.shown.lock().unwrap().0.push(q.symbol.clone());
    }

    fn bar(&self, b: &domain::Bar) {
        self.shown.lock().unwrap().1.push(b.symbol.clone());
    }

    fn event(&self, key: &str, message: &str) {
        self.events
            .lock()
            .unwrap()
            .push(((self.now)(), key.into(), message.into()));
    }

    fn health(&self, check: Check, status: Status) {
        self.health
            .lock()
            .unwrap()
            .push(((self.now)(), check, status));
    }
}

/// The database in memory. Between `outage.0` and `outage.1` every write and read fails, as SQL Server's would.
#[derive(Default)]
struct Rows {
    universe: Vec<Watched>,
    daily: HashMap<u128, Vec<DailyBar>>,
    calls: BTreeMap<u128, store::ai::CallRow>,
    events: Vec<(DateTime<Utc>, String, String)>,
    statuses: Vec<(DateTime<Utc>, String)>,
    books_begun: usize,
    orders_ended: usize,
    book: Vec<store::book::Step>,
    audit: Vec<day::AuditRow>,
    suggestions: Vec<(u128, NaiveDate, Pick)>,
    earnings: Vec<(u128, NaiveDate)>,
    batches: usize,
    /// Failed writes: (what, when).
    refused: Vec<(&'static str, DateTime<Utc>)>,
    /// The limits in Settings, when a test changes them; Virtual's defaults otherwise.
    limits: Option<Limits>,
    /// The simulator's settings, when a test saves some; the defaults otherwise.
    sim: Option<sim::model::Model>,
    /// Settings let Claude pick, and at most this many (V004); off when `None`.
    ai_picks: Option<u32>,
    /// Claude's verdicts as kept, each with when.
    verdicts: Vec<(DateTime<Utc>, engine::picks::Verdict)>,
    /// Stocks Claude judged on an earlier day whose bar for that day is still wanted, until bars are kept for them.
    outcomes_wanted: Vec<&'static str>,
    /// Stocks whose last sessions' 1-minute bars the database lacks: each has only this many sessions of volumes
    /// until minute bars are kept for it.
    minutes_short: HashMap<u128, usize>,
    /// The 1-minute bars kept, by instrument.
    minutes_kept: HashMap<u128, usize>,
    /// The saved daily balances, when a test reads them back; none otherwise.
    balances: store::balances::Saved,
    /// Earnings dates, by instrument.
    releases: HashMap<u128, Vec<calendar::earnings::Release>>,
}

struct Memory {
    now: day::Now,
    outage: (DateTime<Utc>, DateTime<Utc>),
    rows: Mutex<Rows>,
}

impl Memory {
    fn up(&self, what: &'static str) -> Result<std::sync::MutexGuard<'_, Rows>, String> {
        let t = (self.now)();
        let mut rows = self.rows.lock().unwrap();
        if t >= self.outage.0 && t < self.outage.1 {
            rows.refused.push((what, t));
            return Err("TCP: the connection was forcibly closed".into());
        }
        Ok(rows)
    }

    fn keep(rows: &mut Rows, instrument: u128, bars: &[DailyBar]) {
        let have = rows.daily.entry(instrument).or_default();
        for b in bars {
            have.retain(|x| x.date != b.date);
            have.push(b.clone());
        }
        have.sort_by_key(|b| b.date);
    }
}

impl DayStore for Memory {
    async fn outcomes_missing(
        &self,
        _from: NaiveDate,
        _before: NaiveDate,
    ) -> Result<Vec<(u128, Symbol)>, String> {
        let rows = self.up("outcomes")?;
        Ok(rows
            .outcomes_wanted
            .iter()
            .map(|s| (id_of(s), sym(s)))
            .collect())
    }

    async fn candidates(
        &self,
        bot: u128,
        day: NaiveDate,
    ) -> Result<tradingd::picks::PickList, String> {
        let rows = self.up("candidates")?;
        let Some(max_picks) = rows.ai_picks else {
            return Ok(tradingd::picks::PickList::default());
        };
        let waiting = rows
            .suggestions
            .iter()
            .filter(|(b, d, p)| {
                *b == bot
                    && *d == day
                    && !rows
                        .verdicts
                        .iter()
                        .any(|(_, v)| v.suggestion_id == p.instrument_id)
            })
            .map(|(_, _, p)| tradingd::picks::Waiting {
                suggestion_id: p.instrument_id,
                symbol: p.symbol.clone(),
                instrument_id: p.instrument_id,
                why: p.reason.clone(),
            })
            .collect();
        Ok(tradingd::picks::PickList {
            enabled: true,
            max_picks,
            judged: !rows.verdicts.is_empty(),
            waiting,
        })
    }

    async fn apply_verdict(
        &self,
        _bot: u128,
        v: &engine::picks::Verdict,
    ) -> Result<store::scanner::AiApplied, String> {
        let t = (self.now)();
        let mut rows = self.up("a verdict")?;
        let name = v.symbol.as_str().to_string();
        if rows
            .verdicts
            .iter()
            .any(|(_, x)| x.suggestion_id == v.suggestion_id)
        {
            return Ok(store::scanner::AiApplied::Already(name));
        }
        rows.verdicts.push((t, v.clone()));
        if !v.pick {
            return Ok(store::scanner::AiApplied::Kept(name));
        }
        rows.universe.push(Watched {
            approval: Approval {
                day: Some(date()),
                ..Approval::standing(v.symbol.clone())
            },
            instrument_id: v.suggestion_id,
        });
        Ok(store::scanner::AiApplied::Approved(name))
    }

    async fn setup(&self, _now: DateTime<Utc>) -> Result<Option<Setup>, String> {
        drop(self.up("setup")?);
        Ok(Some(Setup {
            account_id: ACCOUNT,
            bot_id: BOT,
            starting_cad: Decimal::from(100_000),
            limits: Limits::virtual_defaults(Decimal::from(100_000)),
            budget: ai::budget::BudgetPolicy::new(d("50"), 50, 80).unwrap(),
            spent_this_month_usd: d("1.25"),
        }))
    }

    async fn universe(&self, _bot: u128, _day: NaiveDate) -> Result<Vec<Watched>, String> {
        Ok(self.up("universe")?.universe.clone())
    }

    /// The positions of the last step that saved them.
    async fn held(&self, _account: u128, _bot: u128) -> Result<BTreeMap<Symbol, u128>, String> {
        let rows = self.up("held")?;
        let last = rows.book.iter().rev().find_map(|s| s.positions.as_ref());
        Ok(last
            .into_iter()
            .flatten()
            .map(|p| (sym(&p.symbol), id_of(&p.symbol)))
            .collect())
    }

    async fn sim_model(&self) -> Result<sim::model::Model, String> {
        Ok(self
            .up("simulator settings")?
            .sim
            .clone()
            .unwrap_or_default())
    }

    async fn limits(&self, _account: u128) -> Result<Option<Limits>, String> {
        let rows = self.up("limits")?;
        Ok(Some(rows.limits.clone().unwrap_or_else(|| {
            Limits::virtual_defaults(Decimal::from(100_000))
        })))
    }

    async fn earnings(
        &self,
        instruments: &[u128],
        _from: NaiveDate,
    ) -> Result<BTreeMap<u128, Vec<calendar::earnings::Release>>, String> {
        let rows = self.up("earnings")?;
        Ok(rows
            .releases
            .iter()
            .filter(|(id, _)| instruments.contains(id))
            .map(|(id, r)| (*id, r.clone()))
            .collect())
    }

    async fn market_funds(&self) -> Result<Vec<(Symbol, u128)>, String> {
        drop(self.up("market_funds")?);
        Ok(engine::regime::FUNDS.map(|f| (sym(f), id_of(f))).to_vec())
    }

    async fn actions(&self, _from: NaiveDate) -> Result<Vec<CorporateAction>, String> {
        drop(self.up("actions")?);
        Ok(Vec::new())
    }

    async fn history(
        &self,
        symbol: &Symbol,
        instrument: u128,
        before: NaiveDate,
        sessions: u32,
    ) -> Result<History, String> {
        let rows = self.up("history")?;
        let bars: Vec<&DailyBar> = rows
            .daily
            .get(&instrument)
            .map(|v| v.iter().filter(|b| b.date < before).collect())
            .unwrap_or_default();
        let daily = bars[bars.len().saturating_sub(sessions as usize)..]
            .iter()
            .map(|b| {
                (
                    b.date,
                    Bar {
                        symbol: symbol.clone(),
                        start: at_et(b.date, 9, 30),
                        seconds: 23_400,
                        open: b.open,
                        high: b.high,
                        low: b.low,
                        close: b.close,
                        volume: b.volume,
                        label: PriceLabel::Historical,
                    },
                )
            })
            .collect();
        // A stock short of minutes has too few sessions of volumes, and wants the last two sessions' minutes.
        let short = rows.minutes_short.get(&instrument).copied();
        Ok(History {
            daily,
            volumes: vec![vec![Decimal::from(10_000); 390]; short.unwrap_or(day::VOLUME_SESSIONS)],
            minutes_missing: match short {
                Some(_) => vec![
                    (
                        at_et(before - Span::days(2), 9, 30),
                        at_et(before - Span::days(2), 16, 0),
                    ),
                    (
                        at_et(before - Span::days(1), 9, 30),
                        at_et(before - Span::days(1), 16, 0),
                    ),
                ],
                None => Vec::new(),
            },
        })
    }

    async fn keep_minute_bars(&self, instrument: u128, bars: &[Bar]) -> Result<u64, String> {
        let mut rows = self.up("minute bars")?;
        *rows.minutes_kept.entry(instrument).or_default() += bars.len();
        if !bars.is_empty() {
            rows.minutes_short.remove(&instrument);
        }
        Ok(bars.len() as u64)
    }

    async fn keep_daily_bars(&self, instrument: u128, bars: &[DailyBar]) -> Result<(), String> {
        let mut rows = self.up("daily bars")?;
        Memory::keep(&mut rows, instrument, bars);
        rows.outcomes_wanted.retain(|s| id_of(s) != instrument);
        Ok(())
    }

    async fn save_call(&self, row: &store::ai::CallRow) -> Result<(), String> {
        self.up("ai call")?.calls.insert(row.call_id, row.clone());
        Ok(())
    }

    async fn record_event(&self, event: &str, details: &str) -> Result<(), String> {
        let t = (self.now)();
        self.up("event")?
            .events
            .push((t, event.into(), details.into()));
        Ok(())
    }

    /// The books as the database would give them back: the rows of every step saved so far.
    async fn load_book(&self, _account: u128) -> Result<store::book::Saved, String> {
        use store::book::{CashRow, ExecutionRow, FxRow, PositionRow, Saved, TradeRow};
        let rows = self.up("load book")?;
        let mut out = Saved::default();
        let mut trades: Vec<&store::book::Trade> = Vec::new();
        for step in &rows.book {
            for t in &step.trades {
                trades.retain(|x| x.id != t.id);
                trades.push(t);
            }
        }
        for step in &rows.book {
            for c in &step.cash {
                match c.currency {
                    "CAD" => out.cad += c.amount,
                    _ => out.usd += c.amount,
                }
                out.cash.push(CashRow {
                    currency: c.currency.into(),
                    amount: c.amount,
                    entry_type: c.entry_type.into(),
                    execution: c.execution,
                    fx: c.fx,
                    corporate_action: c.corporate_action,
                    note: c.note.clone(),
                    at: c.at,
                });
            }
            for x in &step.executions {
                out.executions.push(ExecutionRow {
                    id: x.id,
                    exec_ref: x.exec_ref.clone(),
                    intent: x.intent,
                    symbol: x.symbol.clone(),
                    side: x.side.into(),
                    qty: x.qty,
                    price: x.price,
                    commission: x.commission,
                    usd_cad: Some(x.usd_cad),
                    at: x.at,
                    trade: trades
                        .iter()
                        .find(|t| t.executions.contains(&x.id))
                        .map(|t| t.id),
                });
            }
            for f in &step.conversions {
                out.conversions.push(FxRow {
                    id: f.id,
                    from: f.from.into(),
                    to: f.to.into(),
                    from_amount: f.from_amount,
                    to_amount: f.to_amount,
                    rate: f.rate,
                    rate_source: f.rate_source.into(),
                    fee: f.fee,
                    fee_currency: f.fee_currency.into(),
                    reason: f.reason.into(),
                    intent: f.intent,
                    at: f.at,
                });
            }
            if let Some(p) = &step.positions {
                out.positions = p
                    .iter()
                    .map(|p| PositionRow {
                        symbol: p.symbol.clone(),
                        qty: p.qty,
                        avg_cost: p.avg_cost,
                        acb_cad: p.acb_cad,
                    })
                    .collect();
            }
            if let Some(state) = &step.state {
                out.state = Some(state.clone());
            }
        }
        out.trades = trades
            .iter()
            .map(|t| TradeRow {
                id: t.id,
                strategy: t.strategy.clone(),
                regime: t.regime.clone(),
                entry_reason: t.entry_reason.clone(),
                exit_reason: t.closed.as_ref().map(|c| c.exit_reason.to_string()),
            })
            .collect();
        Ok(out)
    }

    async fn balances(
        &self,
        _account: u128,
        _since: NaiveDate,
    ) -> Result<store::balances::Saved, String> {
        Ok(self.up("balances")?.balances.clone())
    }

    async fn begin_book(&self, _account: u128, _at: DateTime<Utc>) -> Result<bool, String> {
        let mut rows = self.up("begin book")?;
        rows.books_begun += 1;
        Ok(false)
    }

    async fn end_orders(&self, _account: u128, _at: DateTime<Utc>) -> Result<u64, String> {
        let mut rows = self.up("end orders")?;
        rows.orders_ended += 1;
        Ok(0)
    }

    async fn save_book(
        &self,
        _account: u128,
        _bot: u128,
        step: &store::book::Step,
    ) -> Result<(), day::BookError> {
        self.up("book")
            .map_err(day::BookError::Away)?
            .book
            .push(step.clone());
        Ok(())
    }

    async fn save_audit(&self, row: &day::AuditRow) -> Result<(), day::BookError> {
        self.up("audit")
            .map_err(day::BookError::Away)?
            .audit
            .push(row.clone());
        Ok(())
    }

    async fn bot_status(&self, _bot: u128, status: &str) -> Result<(), String> {
        let t = (self.now)();
        self.up("bot status")?.statuses.push((t, status.into()));
        Ok(())
    }
}

impl ScanStore for Memory {
    async fn expire(&self) -> Result<u64, String> {
        drop(self.up("expire")?);
        Ok(0)
    }

    async fn settings(&self, _env: &'static str) -> Result<Option<String>, String> {
        drop(self.up("scanner settings")?);
        Ok(None)
    }

    async fn context(
        &self,
        env: &'static str,
        _day: NaiveDate,
    ) -> Result<(Vec<u128>, Taken), String> {
        let rows = self.up("scanner context")?;
        let bots = if env == day::ENV {
            vec![BOT]
        } else {
            Vec::new()
        };
        let approved = rows.universe.iter().map(|w| &w.approval.symbol);
        let taken = approved
            .chain(rows.suggestions.iter().map(|(_, _, p)| &p.symbol))
            .map(|s| (BOT, s.as_str().to_string()))
            .collect();
        Ok((bots, taken))
    }

    async fn instruments(&self, hits: &[ScanHit]) -> Result<Vec<Option<u128>>, String> {
        drop(self.up("instruments")?);
        Ok(hits
            .iter()
            .map(|h| Some(id_of(h.symbol.as_str())))
            .collect())
    }

    async fn keep_daily(&self, instrument: u128, bars: &[DailyBar]) -> Result<(), String> {
        let mut rows = self.up("scanner daily bars")?;
        Memory::keep(&mut rows, instrument, bars);
        Ok(())
    }

    async fn releases(
        &self,
        _instruments: &[u128],
        _from: NaiveDate,
    ) -> Result<HashMap<u128, Vec<calendar::earnings::Release>>, String> {
        drop(self.up("releases")?);
        Ok(HashMap::new())
    }

    async fn write(
        &self,
        _env: &'static str,
        bot: u128,
        day: NaiveDate,
        picks: &[Pick],
    ) -> Result<u64, String> {
        let mut rows = self.up("suggestions")?;
        for p in picks {
            rows.suggestions.push((bot, day, p.clone()));
        }
        Ok(picks.len() as u64)
    }
}

impl marketdata::earnings::EarningsStore for Memory {
    async fn known(&self) -> Result<Vec<(String, u128)>, String> {
        drop(self.up("known")?);
        Ok(IDS.iter().map(|(s, i)| (s.to_string(), *i)).collect())
    }

    async fn keep(&self, rows: &[(u128, NaiveDate)]) -> Result<(u64, u64), String> {
        let mut r = self.up("earnings rows")?;
        r.earnings.extend_from_slice(rows);
        Ok((rows.len() as u64, rows.len() as u64))
    }

    async fn failed(&self, _why: &str) -> Result<(), String> {
        Ok(())
    }

    async fn fetches(&self) -> Result<Vec<(DateTime<Utc>, bool)>, String> {
        Ok(Vec::new())
    }
}

impl Sink for Memory {
    async fn write(&self, _batch: &Batch) -> Result<(), SinkError> {
        self.up("bars").map_err(SinkError)?.batches += 1;
        Ok(())
    }

    async fn backfilled(&self, _key: GapKey, _bars: &[Bar]) -> Result<(), SinkError> {
        drop(self.up("backfill").map_err(SinkError)?);
        Ok(())
    }
}

/// Claude, scripted as in the engine's five-day test, taking 30 seconds to answer each call.
struct SlowClaude {
    log: Arc<Mutex<Vec<Asked>>>,
    now: day::Now,
}

impl Advisor for SlowClaude {
    fn ask(
        &mut self,
        call: &Call,
    ) -> impl std::future::Future<Output = Result<Answer, Failure>> + Send {
        let list = |block: &str| engine::prompt::symbols_in(&call.user, block);
        let (stocks, held) = (list("stocks"), list("positions"));
        let purpose = call.purpose.db_name();
        self.log.lock().unwrap().push(((self.now)(), purpose));
        // The service offers Virtual's strategies: the longer hold, and not the two it took the place of.
        for (strategy, offered) in [
            ("ORB_V1", true),
            ("TREND_PULLBACK_V2", true),
            ("TREND_PULLBACK_V1", false),
            ("BREAKOUT_SWING_V1", false),
        ] {
            assert_eq!(call.system.contains(strategy), offered, "{strategy}");
        }
        let positions = |action: &str| -> Value {
            held.iter()
                .map(|s| json!({"symbol": s, "action": action, "confidence": 0.6, "explanation": "trend intact"}))
                .collect()
        };
        let mut answer = json!({ "summary": "Scripted answer." });
        match purpose {
            // The morning's call, and the one an approval during the day brings, give each stock a strategy.
            "MORNING" | "EVENT" => {
                let assignments: Vec<Value> = stocks
                    .iter()
                    .map(|s| match s.as_str() {
                        "AAPL" => json!({"symbol": s, "strategy": "ORB_V1", "params": [
                            {"name": "range_minutes", "value": 5}, {"name": "rel_volume", "value": 1.0},
                            {"name": "deadline_minute", "value": 270}, {"name": "max_stop_pct", "value": 3.0}],
                            "confidence": 0.7, "explanation": "opening range on volume"}),
                        "MSFT" => json!({"symbol": s, "strategy": "VWAP_RECLAIM_V1", "params": [
                            {"name": "min_minutes_below", "value": 5}, {"name": "rel_volume", "value": 1.0},
                            {"name": "max_stop_pct", "value": 3.0}],
                            "confidence": 0.6, "explanation": "back above VWAP"}),
                        _ => json!({"symbol": s, "strategy": "TREND_PULLBACK_V2", "params": [],
                            "confidence": 0.65, "explanation": "a strong stock's pullback"}),
                    })
                    .collect();
                if !stocks.is_empty() {
                    answer["assignments"] = Value::Array(assignments);
                }
                if !held.is_empty() {
                    answer["positions"] = positions("HOLD");
                }
            }
            "HOURLY" => {
                if !stocks.is_empty() {
                    answer["assignments"] = json!([]);
                }
                if !held.is_empty() {
                    answer["positions"] = json!([]);
                }
            }
            "HOLD_EXIT" => answer["positions"] = positions("HOLD"),
            // Claude's picks: NVDA, and a pass on everything else.
            "PICKS" => {
                let picks: Vec<Value> = stocks
                    .iter()
                    .filter(|s| *s == "NVDA")
                    .map(|s| json!({"symbol": s, "verdict": "PICK", "explanation": "near the 20-day high on volume"}))
                    .chain(stocks.iter().filter(|s| *s != "NVDA").map(
                        |s| json!({"symbol": s, "verdict": "PASS", "explanation": "nothing sets it apart today"}),
                    ))
                    .collect();
                answer = json!({"summary": "One leader worth watching.", "picks": picks});
            }
            _ => {
                answer = json!({"summary": "A scripted review.", "strategy_notes": [], "suggestions": []});
            }
        }
        let text = answer.to_string();
        async move {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            Ok(Answer::new(text, d("0.10")))
        }
    }
}

fn standing(s: &str) -> Watched {
    Watched {
        approval: Approval::standing(sym(s)),
        instrument_id: id_of(s),
    }
}

/// How long `f` held between two times.
fn during<T>(list: &[(DateTime<Utc>, T)], from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<&T> {
    list.iter()
        .filter(|(t, _)| *t >= from && *t < to)
        .map(|(_, x)| x)
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_whole_virtual_day_runs_by_itself_through_a_gateway_loss_and_a_database_outage() {
    if std::env::var("DAY_LOG").is_ok() {
        let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    }
    let start = tokio::time::Instant::now();
    let t0 = et(7, 50);
    let now: day::Now =
        Arc::new(move || t0 + Span::from_std(tokio::time::Instant::now() - start).unwrap());
    let script = Arc::new(script());
    let feed_log = Arc::new(Mutex::new(Vec::new()));
    let gateway = Arc::new(ScriptGateway {
        script: script.clone(),
        now: now.clone(),
        up_from: et(8, 5),
        lost: (et(11, 0), et(11, 2)),
        connects: Mutex::new(Vec::new()),
        log: feed_log.clone(),
    });
    let outage = (et(11, 30), et(11, 36));
    let memory = Arc::new(Memory {
        now: now.clone(),
        outage,
        rows: Mutex::new(Rows {
            universe: vec![standing("AAPL"), standing("MSFT")],
            daily: HashMap::from([
                (id_of("AAPL"), trend(d("150"), d("0.50"), d("1.00"))),
                (id_of("MSFT"), trend(d("400"), d("0.50"), d("1.00"))),
            ]),
            ..Rows::default()
        }),
    });
    let board = Arc::new(Board {
        now: now.clone(),
        events: Mutex::new(Vec::new()),
        health: Mutex::new(Vec::new()),
        shown: Mutex::default(),
    });
    let taps = day::Taps::new();
    let (_halts_tx, halts) = watch::channel(HaltSet::new());
    let (stop_tx, stop) = watch::channel(false);
    let calls = Arc::new(Mutex::new(Vec::new()));

    // The service's heartbeat every 10 seconds, failing while the database is down, and its Disk check.
    let heartbeat = {
        let (taps, now) = (taps.clone(), now.clone());
        tokio::spawn(async move {
            loop {
                let t = now();
                taps.database(if t >= outage.0 && t < outage.1 {
                    Status::Down("the heartbeat's write failed".into())
                } else {
                    Status::Healthy
                });
                taps.disk(d("48.0"));
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
        })
    };
    // At 9:05 you approve NVDA from the scanner's list, for the day.
    let approve = {
        let (memory, now) = (memory.clone(), now.clone());
        tokio::spawn(async move {
            tokio::time::sleep((et(9, 5) - now()).to_std().unwrap()).await;
            memory.rows.lock().unwrap().universe.push(Watched {
                approval: Approval {
                    symbol: sym("NVDA"),
                    day: Some(date()),
                    can_monitor: true,
                    can_trade: true,
                },
                instrument_id: id_of("NVDA"),
            });
        })
    };

    let desk = api::recon::DeskLink::default();
    let deps = Deps {
        store: memory.clone(),
        gateway: gateway.clone(),
        earnings: Arc::new(Key),
        notify: board.clone(),
        halts,
        taps,
        now: now.clone(),
        settings: day::DaySettings::default(),
        desk: desk.clone(),
    };
    let advisor = SlowClaude {
        log: calls.clone(),
        now: now.clone(),
    };
    let day = tokio::spawn(day::run(deps, advisor, stop));
    // At 9:20 the hold panel shows the day running with nothing held, and a clear of a hold that isn't raised
    // reaches the engine, which refuses it.
    tokio::time::sleep((et(9, 20) - now()).to_std().unwrap()).await;
    let panel = desk.state();
    assert!(panel.running);
    assert_eq!(panel.holds, Vec::<String>::new());
    assert!(desk.ask(api::recon::Ask::ClearHold {
        trigger: "ACTOR_FAULT".into(),
        by: "ravni".into(),
    }));
    // At noon, with the session's orders booked, you save new simulator settings: they wait for the next open.
    tokio::time::sleep((et(12, 0) - now()).to_std().unwrap()).await;
    let saved = sim::model::Model {
        params: sim::engine::Params::top_of_book(),
        ..Default::default()
    };
    memory.rows.lock().unwrap().sim = Some(saved.clone());
    tokio::time::sleep((et(17, 30) - now()).to_std().unwrap()).await;
    let asked_to_stop = now();
    stop_tx.send(true).unwrap();
    let engine = day.await.unwrap().expect("the day ran");
    let stopped_in = now() - asked_to_stop;
    heartbeat.abort();
    approve.abort();
    // The day's fills are all of the version in force at the open, and the new settings wait.
    assert_eq!(engine.sim_version(), "sim-2");
    let waiting: Vec<Value> = engine
        .audit()
        .rows()
        .iter()
        .filter(|r| r.event.action.starts_with("SIM_MODEL_"))
        .map(|r| {
            json!([
                r.event.action,
                serde_json::from_str::<Value>(r.event.details_json.as_deref().unwrap()).unwrap()
            ])
        })
        .collect();
    assert_eq!(
        waiting,
        [json!(["SIM_MODEL_WAITING", { "version": saved.version(), "in_force": "sim-2" }])]
    );
    {
        let rows = memory.rows.lock().unwrap();
        let with_fills: Vec<_> = rows
            .book
            .iter()
            .filter(|s| !s.executions.is_empty())
            .collect();
        assert!(!with_fills.is_empty());
        assert!(
            with_fills
                .iter()
                .all(|s| s.sim_model.as_deref() == Some("sim-2"))
        );
    }
    assert!(!desk.state().running, "the panel knows the day is over");
    let refused: Vec<Value> = engine
        .audit()
        .rows()
        .iter()
        .filter(|r| r.event.action == "HOLD_CLEAR_REFUSED")
        .map(|r| serde_json::from_str(r.event.details_json.as_deref().unwrap()).unwrap())
        .collect();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0]["trigger"], "ACTOR_FAULT");
    assert_eq!(refused[0]["by"], "ravni");

    let rows = memory.rows.lock().unwrap();
    let events = board.events.lock().unwrap().clone();
    let health = board.health.lock().unwrap().clone();
    let connects = gateway.connects.lock().unwrap().clone();
    let trades = engine.desk().ledger().trades();
    println!(
        "{} trades, {} AI calls, {} audit rows, {} bar batches, {} writes refused, stopped in {}s",
        trades.len(),
        engine.calls().len(),
        engine.audit().len(),
        rows.batches,
        rows.refused.len(),
        stopped_in.num_seconds()
    );
    for c in engine.calls() {
        println!(
            "call {} {} {} {}",
            c.at,
            c.purpose.db_name(),
            c.outcome,
            c.cost_usd
        );
    }
    for (t, k, m) in &events {
        println!("event {t} {k}: {m}");
    }
    if std::env::var("DAY_AUDIT").is_ok() {
        for r in engine.audit().rows() {
            println!(
                "audit {} {} {}",
                r.at,
                r.event.action,
                r.event.details_json.as_deref().unwrap_or("")
            );
        }
        for n in engine.journal() {
            println!("journal {n:?}");
        }
    }
    for t in trades {
        println!(
            "trade {} {} {} bought {} sold {}",
            t.symbol,
            t.context.strategy.as_deref().unwrap_or("-"),
            t.opened_at,
            t.bought_qty,
            t.sold_qty
        );
    }

    // 1. The Gateway: refused until 8:05, then open; lost at 11:00, refused until 11:02, then open again, with the
    //    back-off between tries never over 30 seconds.
    let opened: Vec<DateTime<Utc>> = connects
        .iter()
        .filter(|(_, ok)| *ok)
        .map(|(t, _)| *t)
        .collect();
    assert_eq!(opened.len(), 2, "{connects:?}");
    assert!(
        opened[0] >= et(8, 5) && opened[0] <= et(8, 5) + Span::seconds(31),
        "{opened:?}"
    );
    assert!(
        opened[1] >= et(11, 2) && opened[1] <= et(11, 2) + Span::seconds(31),
        "{opened:?}"
    );
    assert!(
        connects.iter().any(|(t, ok)| !ok && *t >= et(11, 0)),
        "it tried during the loss"
    );
    // After a refusal the next try comes within the back-off's 30 seconds.
    for w in connects.windows(2).filter(|w| !w[0].1) {
        assert!(w[1].0 - w[0].0 <= Span::seconds(31), "{w:?}");
    }
    assert!(
        connects[0].0 < et(7, 51),
        "it tried from the start: {connects:?}"
    );
    // The health page's Account and Reconciliation rows for Virtual (Doc 10, 10.5): the account's check comes
    // well inside its 5 seconds all day, AI calls included, and each reconciliation is reported, well inside its
    // 11 minutes while the market is open, the after-close one too.
    let virt = ops::health::Env::Virtual;
    let account: Vec<&(DateTime<Utc>, Check, Status)> = health
        .iter()
        .filter(|(_, c, _)| *c == Check::Account(virt))
        .collect();
    assert!(account.len() > 10_000 && account.iter().all(|(_, _, s)| *s == Status::Healthy));
    let widest = account.windows(2).map(|w| w[1].0 - w[0].0).max().unwrap();
    assert!(widest <= Span::seconds(3), "{widest}");
    let reconciled: Vec<&(DateTime<Utc>, Check, Status)> = health
        .iter()
        .filter(|(_, c, _)| *c == Check::Reconciled(virt))
        .collect();
    assert!(reconciled.iter().all(|(_, _, s)| *s == Status::Healthy));
    let in_session: Vec<DateTime<Utc>> = reconciled
        .iter()
        .map(|r| r.0)
        .filter(|t| *t >= et(9, 30) && *t <= et(16, 0))
        .collect();
    assert!(
        in_session.len() >= 70,
        "{} reconciliations",
        in_session.len()
    );
    assert!(
        in_session
            .windows(2)
            .all(|w| w[1] - w[0] <= Span::minutes(6))
    );
    assert!(reconciled.iter().any(|r| r.0 > et(16, 0)));

    // MarketData down on the health page while the session was lost, healthy again once prices came back.
    let md = |from, to| -> Vec<Status> {
        health
            .iter()
            .filter(|(t, c, _)| *c == Check::MarketData && *t >= from && *t < to)
            .map(|(_, _, s)| s.clone())
            .collect()
    };
    assert!(
        md(et(11, 0), et(11, 2))
            .iter()
            .all(|s| matches!(s, Status::Down(_))),
        "{:?}",
        md(et(11, 0), et(11, 2))
    );
    assert!(!md(et(11, 0), et(11, 2)).is_empty());
    assert!(md(et(11, 5), et(11, 10)).contains(&Status::Healthy));
    assert!(
        md(et(10, 0), et(10, 59))
            .iter()
            .all(|s| *s == Status::Healthy)
    );
    // Before the Gateway came up: down for the engine, a warning only on the page before 8:00.
    assert!(
        md(t0, et(8, 0))
            .iter()
            .all(|s| matches!(s, Status::Degraded(_)))
    );
    assert!(
        md(et(8, 0), et(8, 5))
            .iter()
            .all(|s| matches!(s, Status::Down(_)))
    );

    // 2. The morning jobs: the earnings calendar kept AAPL's date; the scanner wrote NVDA and AMD for approval.
    assert_eq!(
        rows.earnings,
        [(id_of("AAPL"), NaiveDate::from_ymd_opt(2027, 1, 28).unwrap())]
    );
    let picked: Vec<&str> = rows
        .suggestions
        .iter()
        .map(|(_, _, p)| p.symbol.as_str())
        .collect();
    assert!(
        picked.contains(&"NVDA") && picked.contains(&"AMD"),
        "{picked:?}"
    );
    assert!(
        rows.suggestions
            .iter()
            .all(|(b, day, _)| *b == BOT && *day == date())
    );

    // 3. NVDA, approved at 9:05: its line was added within a poll, and its daily bars, too few in the database,
    //    came from IBKR and were kept.
    let log = feed_log.lock().unwrap().clone();
    let nvda = log
        .iter()
        .find(|(_, l)| l == "subscribe NVDA")
        .map(|(t, _)| *t)
        .expect("NVDA's line was added");
    assert!(
        nvda >= et(9, 5) && nvda <= et(9, 5) + Span::seconds(16),
        "{nvda}"
    );
    assert!(
        log.iter()
            .any(|(t, l)| l == "daily NVDA 60" && *t >= et(9, 5)),
        "{log:?}"
    );
    assert!(rows.daily[&id_of("NVDA")].len() >= day::MIN_DAILY);
    // The market's funds are followed from the start, with daily bars enough for their 200-day averages, which came
    // from IBKR and were kept, and no minutes of earlier days.
    for f in engine::regime::FUNDS {
        let of = |what: &str| -> Vec<DateTime<Utc>> {
            let asked = log.iter().filter(|(_, l)| l.starts_with(what));
            asked.map(|(t, _)| *t).collect()
        };
        let lines = of(&format!("subscribe {f}"));
        assert_eq!(lines.len(), 2, "{f}: {lines:?}");
        assert!(lines[0] < et(8, 6), "{f}: {lines:?}");
        assert_eq!(of(&format!("daily {f} 220")).len(), 1, "{f}");
        assert_eq!(rows.daily[&id_of(f)].len(), 220, "{f}");
        assert!(of(&format!("minutes {f} 2026-11")).is_empty(), "{f}");
    }
    // Each line again after the reconnect.
    assert_eq!(
        log.iter().filter(|(_, l)| l == "subscribe AAPL").count(),
        2,
        "{log:?}"
    );

    // 4. The AI: the morning call, the call NVDA's approval brought, and the review, each answered after 30 seconds;
    //    and every call's row saved once.
    let purposes: Vec<&str> = engine.calls().iter().map(|c| c.purpose.db_name()).collect();
    assert_eq!(purposes, ["MORNING", "EVENT", "DAILY_REVIEW"]);
    assert_eq!(engine.calls()[0].at, et(9, 0));
    assert_eq!(calls.lock().unwrap().len(), 3);
    assert_eq!(rows.calls.len(), engine.calls().len());
    for c in engine.calls() {
        let row = &rows.calls[&day::call_id(c, BOT)];
        assert_eq!(row.purpose, c.purpose.db_name());
        assert_eq!(row.env, "VIRTUAL");
        assert_eq!(row.cost_usd, c.cost_usd);
        // The market it told, with SPY's figures: an uptrend before the open.
        let told = row.snapshot.as_ref().map(|s| s.regime.as_str());
        match row.purpose.as_str() {
            "MORNING" => assert_eq!(told, Some("TREND_UP")),
            "EVENT" => assert!(told.is_some_and(|r| r != "UNKNOWN"), "{told:?}"),
            _ => assert_eq!(told, None),
        }
        if let Some(s) = &row.snapshot {
            let f: Value = serde_json::from_str(&s.features_json).unwrap();
            assert!(f["SPY"]["ma200_dist_pct"].is_string(), "{f}");
        }
    }

    // 5. The database outage: writes were refused, and everything waiting was saved once it came back.
    assert!(
        during(
            &rows
                .refused
                .iter()
                .map(|(w, t)| (*t, *w))
                .collect::<Vec<_>>(),
            outage.0,
            outage.1
        )
        .contains(&&"bars")
    );
    assert!(
        rows.refused
            .iter()
            .all(|(_, t)| *t >= outage.0 && *t < outage.1)
    );
    // The bot went Suspended as the database failed; that row waited, and was saved, in order, once it came back.
    let suspended = rows
        .statuses
        .iter()
        .find(|(t, s)| s == "SUSPENDED" && *t >= outage.0)
        .expect("the Suspended state was saved");
    assert!(
        suspended.0 >= outage.1 && suspended.0 <= outage.1 + Span::seconds(6),
        "{suspended:?}"
    );
    let audit: Vec<(&str, String)> = engine
        .audit()
        .rows()
        .iter()
        .map(|r| {
            (
                r.event.action.as_str(),
                r.event.details_json.clone().unwrap_or_default(),
            )
        })
        .collect();
    assert!(
        audit
            .iter()
            .any(|(a, j)| *a == "ENTRIES_SUSPENDED" && j.contains("Database")),
        "the engine stopped entries while the database was down"
    );

    // Every row of the engine's chain reached the store, in order and once, each with the engine's own time and
    // mark, although the database refused writes for six minutes.
    // Your own approvals are not among them: the page where you approve writes those.
    let own: Vec<&ops::audit::Row> = engine
        .audit()
        .rows()
        .iter()
        .filter(|r| r.event.actor != ops::audit::Actor::User)
        .collect();
    assert_eq!(
        rows.audit
            .iter()
            .map(|r| r.action.as_str())
            .collect::<Vec<_>>(),
        own.iter()
            .map(|r| r.event.action.as_str())
            .collect::<Vec<_>>()
    );
    assert!(own.len() >= 15 && own.len() < audit.len());
    for (saved, row) in rows.audit.iter().zip(own) {
        let d: serde_json::Value = serde_json::from_str(&saved.details_json).unwrap();
        assert_eq!(
            d["engine"]["at"],
            row.at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        );
        assert!(
            d["engine"]["row"]
                .as_str()
                .unwrap()
                .ends_with(&format!("-{}", row.seq))
        );
        assert_eq!(
            (saved.actor, saved.env.is_some()),
            (row.event.actor.db_name(), row.event.env.is_some())
        );
    }
    assert!(
        rows.audit
            .iter()
            .any(|r| r.action == "RECONCILED" && r.details_json.contains("\"differences\":[]"))
    );

    // 6. Trading happened, and nothing was sold that wasn't bought.
    assert!(!trades.is_empty(), "no trades");
    for t in trades {
        assert!(t.sold_qty <= t.bought_qty);
    }

    // 7. The after-close review: clean, saved as a system event and sent as the day's summary.
    assert_eq!(engine.reports().len(), 1);
    let report = &engine.reports()[0];
    assert_eq!(report.session, date());
    assert!(report.differences.is_empty(), "{:?}", report.differences);
    let reviewed: Vec<&(DateTime<Utc>, String, String)> = rows
        .events
        .iter()
        .filter(|(_, e, _)| e == "DAY_REVIEWED")
        .collect();
    assert_eq!(reviewed.len(), 1);
    let details: Value = serde_json::from_str(&reviewed[0].2).unwrap();
    assert_eq!(details["session"], "2026-12-01");
    assert!(
        events
            .iter()
            .any(|(_, k, m)| k == "summary.virtual" && *m == report.summary)
    );
    assert_eq!(rows.events[0].1, "VIRTUAL_DAY_STARTED");

    // 8. Unattended: no alert but the session loss's, the bot ran, and the stop left it Stopped, quickly.
    for (_, k, m) in &events {
        assert!(k == "summary.virtual" || k == "trading.virtual", "{k}: {m}");
        assert!(!m.contains("Market: "), "{m}");
    }
    // The account's books (part 2): begun once, then every row of the day's one trade, in the tables' order, each
    // once, although the database refused writes for six minutes in between.
    assert_eq!(rows.books_begun, 1);
    let book = &rows.book;
    let cash: Vec<(&str, &str)> = book
        .iter()
        .flat_map(|s| &s.cash)
        .map(|c| (c.entry_type, c.currency))
        .collect();
    assert_eq!(cash[0], ("DEPOSIT", "CAD"));
    assert_eq!(
        cash.iter().filter(|c| c.0 == "BUY").count()
            + cash.iter().filter(|c| c.0 == "SELL").count(),
        book.iter().map(|s| s.executions.len()).sum::<usize>()
    );
    let ids =
        |f: fn(&store::book::Step) -> Vec<u128>| -> Vec<u128> { book.iter().flat_map(f).collect() };
    let (risks, intents) = (
        ids(|s| s.risks.iter().map(|r| r.id).collect()),
        ids(|s| s.intents.iter().map(|i| i.id).collect()),
    );
    let unique = |v: &[u128]| v.iter().collect::<BTreeSet<_>>().len() == v.len();
    assert!(unique(&risks) && unique(&intents));
    // Every intent has its decision, saved no later than it; every fill and conversion names a saved intent.
    assert!(!intents.is_empty() && intents.iter().all(|i| risks.contains(i)));
    assert!(
        book.iter()
            .flat_map(|s| &s.executions)
            .all(|x| intents.contains(&x.intent))
    );
    assert!(
        book.iter()
            .flat_map(|s| &s.conversions)
            .all(|f| f.intent.is_some_and(|i| intents.contains(&i)))
    );
    let entry = book.iter().flat_map(|s| &s.intents).next().unwrap();
    assert_eq!(
        (
            entry.symbol.as_str(),
            entry.purpose,
            entry.order_type,
            entry.tif
        ),
        ("AAPL", "ENTRY", "LMT", "DAY")
    );
    assert_eq!(entry.strategy, Some(("ORB".to_string(), 1)));
    let refs: Vec<&str> = book
        .iter()
        .flat_map(|s| &s.executions)
        .map(|x| x.exec_ref.as_str())
        .collect();
    assert!(
        refs.iter().all(|r| r.starts_with("SIM-") && r.len() == 23),
        "{refs:?}"
    );
    // Each order's history: the entry and the stop filled, the target cancelled when the stop closed the trade,
    // every event after its intent, and earlier runs' orders closed off once, before the first step.
    assert_eq!(rows.orders_ended, 1);
    let mut seen = BTreeSet::new();
    let mut last_event: HashMap<u128, &str> = HashMap::new();
    for step in book {
        seen.extend(step.intents.iter().map(|i| i.id));
        for e in &step.events {
            assert!(seen.contains(&e.intent), "an event before its intent");
            last_event.insert(e.intent, e.event_type);
        }
    }
    let purpose: HashMap<u128, &str> = book
        .iter()
        .flat_map(|s| &s.intents)
        .map(|i| (i.id, i.purpose))
        .collect();
    let mut ends: Vec<(&str, &str)> = last_event.iter().map(|(i, e)| (purpose[i], *e)).collect();
    ends.sort();
    assert_eq!(
        ends,
        [
            ("ENTRY", "FILLED"),
            ("STOP", "FILLED"),
            ("TARGET", "CANCELLED")
        ]
    );
    let events: Vec<&store::book::OrderEvent> = book.iter().flat_map(|s| &s.events).collect();
    assert_eq!(
        events.iter().map(|e| e.id).collect::<BTreeSet<_>>().len(),
        events.len()
    );
    assert!(
        events
            .iter()
            .any(|e| e.event_type == "CANCEL_REQUESTED" && e.source == "SYSTEM")
    );
    assert!(
        events
            .iter()
            .any(|e| e.event_type == "ACKNOWLEDGED" && e.source == "SIMULATED")
    );

    // The trade is saved open with its position and stop, then closed by the stop with no position left.
    let trades: Vec<&store::book::Trade> = book.iter().flat_map(|s| &s.trades).collect();
    assert!(trades.len() >= 2 && trades.iter().all(|t| t.id == trades[0].id));
    assert!(trades[0].closed.is_none());
    let last = trades.last().unwrap();
    let closed = last.closed.as_ref().unwrap();
    assert_eq!((last.symbol.as_str(), closed.exit_reason), ("AAPL", "STOP"));
    assert!(last.regime.as_deref().is_some_and(|r| r != "UNKNOWN"));
    assert_eq!(last.executions.len(), refs.len());
    let held: Vec<&Vec<store::book::Position>> =
        book.iter().filter_map(|s| s.positions.as_ref()).collect();
    assert_eq!(held[0].len(), 1);
    assert!(held[0][0].stop.is_some() && held[0][0].trade == last.id);
    assert!(held.last().unwrap().is_empty());
    // The cash rows add up to what the after-close snapshot holds.
    let sum = |ccy: &str| -> Decimal {
        book.iter()
            .flat_map(|s| &s.cash)
            .filter(|c| c.currency == ccy)
            .map(|c| c.amount)
            .sum()
    };
    let snaps: Vec<&store::book::Snapshot> = book.iter().flat_map(|s| &s.snapshots).collect();
    assert_eq!(snaps.len(), 1);
    assert_eq!(
        (snaps[0].cash_cad, snaps[0].cash_usd),
        (sum("CAD"), sum("USD"))
    );
    assert_eq!((snaps[0].open_positions, snaps[0].trades_closed), (0, 1));
    assert!(
        rows.refused
            .iter()
            .any(|(what, _)| *what == "book" || *what == "begin book")
            || true
    );
    let statuses: Vec<&str> = rows.statuses.iter().map(|(_, s)| s.as_str()).collect();
    assert!(statuses.contains(&"RUNNING"), "{statuses:?}");
    assert_eq!(statuses.last(), Some(&"STOPPED"));
    assert_eq!(engine.bot().state(), engine::bot::State::Stopped);
    assert!(stopped_in <= Span::seconds(30), "{stopped_in}");
    assert!(engine.audit().verify().is_whole());
    // The dashboard's pages were shown the stocks' quotes and minute bars as they came, and never the currency
    // pair's, which is the engine's rate and no stock.
    let shown = board.shown.lock().unwrap();
    let fx = sym(day::FX);
    assert!(
        shown.0.len() > 100 && shown.1.len() > 100,
        "{} quotes, {} bars",
        shown.0.len(),
        shown.1.len()
    );
    assert!(shown.0.contains(&sym("AAPL")) && shown.1.contains(&sym("AAPL")));
    assert!(!shown.0.contains(&fx) && !shown.1.contains(&fx));
}

/// Stage 5, B54 part 2: the service stops at 10:00 with AAPL held and starts again a minute later. The account
/// carries on from its books: the same position, its stop placed again, and the stop closes the same trade.
#[tokio::test(start_paused = true)]
async fn a_restart_with_a_position_open_carries_the_account_on_from_its_books() {
    let start = tokio::time::Instant::now();
    let t0 = et(7, 50);
    let now: day::Now =
        Arc::new(move || t0 + Span::from_std(tokio::time::Instant::now() - start).unwrap());
    let script = Arc::new(script());
    let never = (et(23, 0), et(23, 0));
    let gateway = Arc::new(ScriptGateway {
        script: script.clone(),
        now: now.clone(),
        up_from: et(8, 5),
        lost: never,
        connects: Mutex::new(Vec::new()),
        log: Arc::new(Mutex::new(Vec::new())),
    });
    let memory = Arc::new(Memory {
        now: now.clone(),
        outage: never,
        rows: Mutex::new(Rows {
            universe: vec![standing("AAPL"), standing("MSFT")],
            daily: HashMap::from([
                (id_of("AAPL"), trend(d("150"), d("0.50"), d("1.00"))),
                (id_of("MSFT"), trend(d("400"), d("0.50"), d("1.00"))),
            ]),
            ..Rows::default()
        }),
    });
    let board = Arc::new(Board {
        now: now.clone(),
        events: Mutex::new(Vec::new()),
        health: Mutex::new(Vec::new()),
        shown: Mutex::default(),
    });
    let taps = day::Taps::new();
    let (_halts_tx, halts) = watch::channel(HaltSet::new());
    let heartbeat = {
        let taps = taps.clone();
        tokio::spawn(async move {
            loop {
                taps.database(Status::Healthy);
                taps.disk(d("48.0"));
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
        })
    };
    let deps = || Deps {
        store: memory.clone(),
        gateway: gateway.clone(),
        earnings: Arc::new(Key),
        notify: board.clone(),
        halts: halts.clone(),
        taps: taps.clone(),
        now: now.clone(),
        settings: day::DaySettings::default(),
        desk: api::recon::DeskLink::default(),
    };
    let advisor = || SlowClaude {
        log: Arc::new(Mutex::new(Vec::new())),
        now: now.clone(),
    };

    // The first run, until 10:00.
    let (stop_tx, stop) = watch::channel(false);
    let day = tokio::spawn(day::run(deps(), advisor(), stop));
    tokio::time::sleep((et(10, 0) - now()).to_std().unwrap()).await;
    stop_tx.send(true).unwrap();
    let first = day.await.unwrap().expect("the first run ran");
    let aapl = sym("AAPL");
    let held = first
        .desk()
        .ledger()
        .position(&aapl)
        .expect("AAPL is held at 10:00")
        .clone();
    let stop_price = first.desk().held()[&aapl].stop;
    let cash_before = (
        first.desk().ledger().cash(domain::Currency::Cad),
        first.desk().ledger().cash(domain::Currency::Usd),
    );
    let saved_before = memory.rows.lock().unwrap().book.len();
    drop(first);

    // The second, from 10:01 to after the close.
    tokio::time::sleep((et(10, 1) - now()).to_std().unwrap()).await;
    let (stop_tx, stop) = watch::channel(false);
    let day = tokio::spawn(day::run(deps(), advisor(), stop));
    tokio::time::sleep(std::time::Duration::from_secs(20)).await;
    {
        // Taken back as it was, before the stop is reached.
        let rows = memory.rows.lock().unwrap();
        let new: Vec<&store::book::Step> = rows.book[saved_before..].iter().collect();
        assert!(
            new.iter().all(|s| s.cash.is_empty()),
            "no money moved at the start"
        );
        let legs: Vec<(&str, Option<Decimal>)> = new
            .iter()
            .flat_map(|s| &s.intents)
            .map(|i| (i.purpose, i.stop))
            .collect();
        assert_eq!(
            legs,
            [("TARGET", None), ("STOP", Some(stop_price))],
            "the target and the stop are placed again, the stop last"
        );
    }
    tokio::time::sleep((et(17, 30) - now()).to_std().unwrap()).await;
    stop_tx.send(true).unwrap();
    let engine = day.await.unwrap().expect("the second run ran");
    heartbeat.abort();

    let events = board.events.lock().unwrap().clone();
    assert!(
        !events.iter().any(|(_, _, m)| m.contains("begins again")),
        "{events:?}"
    );
    let rows = memory.rows.lock().unwrap();
    assert_eq!(rows.books_begun, 1, "only the first run began the books");

    // The engine: the one trade, opened by the first run and closed by the second run's stop.
    let ledger = engine.desk().ledger();
    assert_eq!(ledger.trades().len(), 1);
    let trade = &ledger.trades()[0];
    let closed = trade.closed.as_ref().expect("closed");
    assert_eq!(closed.reason, execution::ledger::ExitReason::Stop);
    assert_eq!((trade.bought_qty, trade.sold_qty), (held.qty, held.qty));
    assert_eq!(trade.opened_at, held.opened_at);
    assert!(ledger.positions().is_empty() && ledger.check().is_ok());
    assert!(engine.desk().ledger().cash(domain::Currency::Usd) != cash_before.1);

    // The books: one trade id from the first run's open row to the second run's close, every fill once.
    let book = &rows.book;
    let trades: Vec<&store::book::Trade> = book.iter().flat_map(|s| &s.trades).collect();
    assert!(
        trades.iter().all(|t| t.id == trades[0].id),
        "one trade, one id"
    );
    let last = trades.last().unwrap();
    assert_eq!(last.closed.as_ref().unwrap().exit_reason, "STOP");
    let fills: Vec<u128> = book
        .iter()
        .flat_map(|s| &s.executions)
        .map(|x| x.id)
        .collect();
    assert_eq!(fills.iter().collect::<BTreeSet<_>>().len(), fills.len());
    assert_eq!(last.executions.len(), fills.len());
    assert!(last.executions.iter().all(|x| fills.contains(x)));
    let refs: Vec<&str> = book
        .iter()
        .flat_map(|s| &s.executions)
        .map(|x| x.exec_ref.as_str())
        .collect();
    assert_eq!(refs.iter().collect::<BTreeSet<_>>().len(), refs.len());
    let positions: Vec<&Vec<store::book::Position>> =
        book.iter().filter_map(|s| s.positions.as_ref()).collect();
    assert!(positions.last().unwrap().is_empty());
    // The cash rows of both runs add up to the engine's cash and to the after-close snapshot.
    let sum = |ccy: &str| -> Decimal {
        book.iter()
            .flat_map(|s| &s.cash)
            .filter(|c| c.currency == ccy)
            .map(|c| c.amount)
            .sum()
    };
    assert_eq!(
        (sum("CAD"), sum("USD")),
        (
            ledger.cash(domain::Currency::Cad),
            ledger.cash(domain::Currency::Usd)
        )
    );
    assert_eq!(
        book.iter()
            .flat_map(|s| &s.cash)
            .filter(|c| c.entry_type == "DEPOSIT")
            .count(),
        1,
        "the starting capital is deposited once"
    );
    let snaps: Vec<&store::book::Snapshot> = book.iter().flat_map(|s| &s.snapshots).collect();
    assert_eq!(snaps.len(), 1);
    assert_eq!(
        (snaps[0].cash_cad, snaps[0].cash_usd),
        (sum("CAD"), sum("USD"))
    );
    assert_eq!((snaps[0].open_positions, snaps[0].trades_closed), (0, 1));
    // What the next start would read is the state after the close.
    let state = book
        .iter()
        .filter_map(|s| s.state.as_ref())
        .next_back()
        .unwrap();
    let state: serde_json::Value = serde_json::from_str(state).unwrap();
    assert_eq!(state["desk"]["held"], serde_json::json!({}));
    assert_eq!(state["snapshot"]["as_of"], date().to_string());
    // The after-close reconciliation counts the shares the start took back, and finds nothing.
    let reviewed = rows
        .events
        .iter()
        .find(|(_, kind, _)| kind == "DAY_REVIEWED")
        .expect("the day was reviewed");
    assert!(reviewed.2.contains("\"differences\":[]"), "{}", reviewed.2);
    assert!(engine.audit().verify().is_whole());
}

/// Claude's picks and the approvals you give for one day end with that day, while a multi-day trade is held for days
/// after it. A stock that is held keeps its prices, its history and its earnings dates until it is sold: here AAPL's
/// approval ends at 10:00 with the position open, the service starts again without it, and the stop closes the trade.
#[tokio::test(start_paused = true)]
async fn a_held_stock_is_followed_until_it_is_sold_though_its_approval_has_ended() {
    let start = tokio::time::Instant::now();
    let t0 = et(7, 50);
    let now: day::Now =
        Arc::new(move || t0 + Span::from_std(tokio::time::Instant::now() - start).unwrap());
    let never = (et(23, 0), et(23, 0));
    let gateway = Arc::new(ScriptGateway {
        script: Arc::new(script()),
        now: now.clone(),
        up_from: et(8, 5),
        lost: never,
        connects: Mutex::new(Vec::new()),
        log: Arc::new(Mutex::new(Vec::new())),
    });
    let release = calendar::earnings::Release {
        date: at_et(date(), 12, 0).date_naive() + Span::days(1),
        timing: calendar::earnings::Timing::Unknown,
        source: calendar::earnings::Source::AlphaVantage,
    };
    let memory = Arc::new(Memory {
        now: now.clone(),
        outage: never,
        rows: Mutex::new(Rows {
            universe: vec![standing("AAPL"), standing("MSFT")],
            daily: HashMap::from([
                (id_of("AAPL"), trend(d("150"), d("0.50"), d("1.00"))),
                (id_of("MSFT"), trend(d("400"), d("0.50"), d("1.00"))),
            ]),
            ..Rows::default()
        }),
    });
    let board = Arc::new(Board {
        now: now.clone(),
        events: Mutex::new(Vec::new()),
        health: Mutex::new(Vec::new()),
        shown: Mutex::default(),
    });
    let taps = day::Taps::new();
    let (_halts_tx, halts) = watch::channel(HaltSet::new());
    let heartbeat = {
        let taps = taps.clone();
        tokio::spawn(async move {
            loop {
                taps.database(Status::Healthy);
                taps.disk(d("48.0"));
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
        })
    };
    let run = |stop| {
        let deps = Deps {
            store: memory.clone(),
            gateway: gateway.clone(),
            earnings: Arc::new(Key),
            notify: board.clone(),
            halts: halts.clone(),
            taps: taps.clone(),
            now: now.clone(),
            settings: day::DaySettings::default(),
            desk: api::recon::DeskLink::default(),
        };
        let advisor = SlowClaude {
            log: Arc::new(Mutex::new(Vec::new())),
            now: now.clone(),
        };
        tokio::spawn(day::run(deps, advisor, stop))
    };
    let aapl = sym("AAPL");

    // The first run, until 10:00: AAPL is bought.
    let (stop_tx, stop) = watch::channel(false);
    let day = run(stop);
    tokio::time::sleep((et(10, 0) - now()).to_std().unwrap()).await;
    stop_tx.send(true).unwrap();
    let first = day.await.unwrap().expect("the first run ran");
    assert!(first.desk().ledger().position(&aapl).is_some());
    drop(first);

    // Its approval was for that day only, so the next start doesn't find it. Its earnings date is known by now.
    {
        let mut rows = memory.rows.lock().unwrap();
        rows.universe = vec![standing("MSFT")];
        rows.releases = HashMap::from([(id_of("AAPL"), vec![release])]);
    }
    tokio::time::sleep((et(10, 1) - now()).to_std().unwrap()).await;
    let from = now();
    let (stop_tx, stop) = watch::channel(false);
    let day = run(stop);
    tokio::time::sleep((et(17, 30) - now()).to_std().unwrap()).await;
    stop_tx.send(true).unwrap();
    let engine = day.await.unwrap().expect("the second run ran");
    heartbeat.abort();

    let log = gateway.log.lock().unwrap().clone();
    let asked: Vec<&str> = log
        .iter()
        .filter(|(t, _)| *t >= from)
        .map(|(_, l)| l.as_str())
        .collect();
    assert!(asked.contains(&"subscribe AAPL"), "{asked:?}");
    assert!(engine.earn_days(&aapl) >= 0, "its earnings date is known");
    let ledger = engine.desk().ledger();
    let closed = ledger.trades()[0].closed.as_ref().expect("closed");
    assert_eq!(closed.reason, execution::ledger::ExitReason::Stop);
    assert!(ledger.positions().is_empty());
    // It is only held, not approved: nothing buys it again.
    assert!(!engine.approved().contains(&aapl));
    assert_eq!(ledger.trades().len(), 1);
}

/// Up to December 2026 a start after the close saved the day's balance again without its rate. The next start puts it
/// right from the books, in the row and in what the next day is worked out from, and says so once.
#[tokio::test(start_paused = true)]
async fn a_start_puts_a_balance_saved_without_its_rate_right_and_says_so_once() {
    let start = tokio::time::Instant::now();
    let t0 = et(7, 50);
    let now: day::Now =
        Arc::new(move || t0 + Span::from_std(tokio::time::Instant::now() - start).unwrap());
    let never = (et(23, 0), et(23, 0));
    let gateway = Arc::new(ScriptGateway {
        script: Arc::new(script()),
        now: now.clone(),
        up_from: et(8, 5),
        lost: never,
        connects: Mutex::new(Vec::new()),
        log: Arc::new(Mutex::new(Vec::new())),
    });
    let memory = Arc::new(Memory {
        now: now.clone(),
        outage: never,
        rows: Mutex::new(Rows {
            universe: vec![standing("AAPL")],
            daily: HashMap::from([(id_of("AAPL"), trend(d("150"), d("0.50"), d("1.00")))]),
            ..Rows::default()
        }),
    });
    let board = Arc::new(Board {
        now: now.clone(),
        events: Mutex::new(Vec::new()),
        health: Mutex::new(Vec::new()),
        shown: Mutex::default(),
    });
    let taps = day::Taps::new();
    let (_halts_tx, halts) = watch::channel(HaltSet::new());
    let heartbeat = {
        let taps = taps.clone();
        tokio::spawn(async move {
            loop {
                taps.database(Status::Healthy);
                taps.disk(d("48.0"));
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
        })
    };
    let run_until = async |at: DateTime<Utc>| {
        let deps = Deps {
            store: memory.clone(),
            gateway: gateway.clone(),
            earnings: Arc::new(Key),
            notify: board.clone(),
            halts: halts.clone(),
            taps: taps.clone(),
            now: now.clone(),
            settings: day::DaySettings::default(),
            desk: api::recon::DeskLink::default(),
        };
        let advisor = SlowClaude {
            log: Arc::new(Mutex::new(Vec::new())),
            now: now.clone(),
        };
        let (stop_tx, stop) = watch::channel(false);
        let day = tokio::spawn(day::run(deps, advisor, stop));
        tokio::time::sleep((at - now()).to_std().unwrap()).await;
        stop_tx.send(true).unwrap();
        day.await.unwrap().expect("the run ran")
    };
    let snapshots = |rows: &Rows| -> Vec<store::book::Snapshot> {
        rows.book.iter().flat_map(|s| s.snapshots.clone()).collect()
    };
    let corrections = |rows: &Rows| -> Vec<Value> {
        rows.audit
            .iter()
            .filter(|r| r.action == "BALANCES_CORRECTED")
            .map(|r| {
                let mut details: Value = serde_json::from_str(&r.details_json).unwrap();
                details.as_object_mut().unwrap().remove("engine");
                details
            })
            .collect()
    };

    // The day, with its one trade closed on its stop, and the balance after the close.
    drop(run_until(et(17, 30)).await);
    let right = {
        let rows = memory.rows.lock().unwrap();
        let all = snapshots(&rows);
        assert_eq!(all.len(), 1);
        assert!(corrections(&rows).is_empty());
        all[0].clone()
    };
    assert!(right.cash_usd > Decimal::ZERO && right.usd_cad > Decimal::ONE);
    let kept_right = {
        let rows = memory.rows.lock().unwrap();
        let state = rows.book.iter().filter_map(|s| s.state.clone()).next_back();
        serde_json::from_str::<Value>(&state.unwrap()).unwrap()
    };

    // As the earlier version left it: the row and the engine's notes at a rate of 1, with none of the day's results.
    let wrong = store::balances::Balance {
        as_of: right.as_of,
        cash_cad: right.cash_cad,
        cash_usd: right.cash_usd,
        market_value_usd: Decimal::ZERO,
        usd_cad: Decimal::ONE,
        equity_cad: right.cash_cad + right.cash_usd,
        realized_trading_pnl_cad: Decimal::ZERO,
        unrealized_pnl_cad: Decimal::ZERO,
        fx_pnl_cad: Decimal::ZERO,
        fees_cad: Decimal::ZERO,
        high_water_mark_cad: right.high_water_mark_cad,
        drawdown_pct: right.drawdown_pct,
        open_positions: 0,
        trades_closed: 0,
    };
    {
        let mut rows = memory.rows.lock().unwrap();
        let mut kept = kept_right.clone();
        kept["snapshot"]["usd_cad"] = json!("1");
        kept["snapshot"]["equity_cad"] = json!(wrong.equity_cad.to_string());
        rows.book.push(store::book::Step {
            state: Some(kept.to_string()),
            ..Default::default()
        });
        rows.balances = store::balances::Saved {
            days: vec![wrong.clone()],
            summaries: BTreeMap::from([(right.as_of, right.equity_cad.round_dp(4))]),
            closes: BTreeMap::new(),
        };
    }

    // The next start: the row is as it first was, and so is what the next day is worked out from.
    drop(run_until(et(17, 40)).await);
    let four = |x: Decimal| x.round_dp(4);
    {
        let mut rows = memory.rows.lock().unwrap();
        let all = snapshots(&rows);
        assert_eq!(all.len(), 2, "the day's balance isn't taken again");
        let is = &all[1];
        assert_eq!(
            (is.as_of, is.cash_cad, is.cash_usd),
            (right.as_of, right.cash_cad, right.cash_usd)
        );
        assert!(
            (is.usd_cad - right.usd_cad).abs() < d("0.0000001"),
            "{}",
            is.usd_cad
        );
        assert_eq!(four(is.equity_cad), four(right.equity_cad));
        assert_eq!(
            four(is.realized_trading_pnl_cad),
            four(right.realized_trading_pnl_cad)
        );
        assert_eq!(four(is.fees_cad), four(right.fees_cad));
        assert_eq!(is.trades_closed, 1);
        let state = rows.book.iter().filter_map(|s| s.state.clone()).next_back();
        let kept: Value = serde_json::from_str(&state.unwrap()).unwrap();
        let equity: Decimal = d(kept["snapshot"]["equity_cad"].as_str().unwrap());
        assert_eq!(four(equity), four(right.equity_cad));
        assert_eq!(
            corrections(&rows),
            [json!({
                "why": "saved again after the close without the exchange rate or the closing prices",
                "equity_cad": { "2026-12-01": {
                    "from": four(wrong.equity_cad).to_string(),
                    "to": four(right.equity_cad).to_string(),
                } },
            })]
        );
        let told: Vec<String> = board
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, _, m)| m.contains("Balances:"))
            .map(|(_, _, m)| m.clone())
            .collect();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(
            told[0].contains(&format!(
                "2026-12-01 is CAD {:.2}, not {:.2}",
                right.equity_cad.round_dp(2),
                wrong.equity_cad.round_dp(2)
            )),
            "{told:?}"
        );
        // The database has the right row from here on.
        rows.balances.days[0] = store::balances::Balance {
            usd_cad: is.usd_cad,
            equity_cad: is.equity_cad,
            realized_trading_pnl_cad: is.realized_trading_pnl_cad,
            fees_cad: is.fees_cad,
            fx_pnl_cad: is.fx_pnl_cad,
            trades_closed: 1,
            ..wrong
        };
    }

    // The start after that has nothing to put right.
    drop(run_until(et(17, 50)).await);
    heartbeat.abort();
    let rows = memory.rows.lock().unwrap();
    assert_eq!((snapshots(&rows).len(), corrections(&rows).len()), (2, 1));
}

/// The Paper desk stage, part 4b: a Paper day beside the Virtual one gets a copy of everything both engines
/// need, its stocks get lines on the one market data session, and it is waited for at the stop.
#[tokio::test(start_paused = true)]
async fn a_paper_day_beside_it_shares_the_prices_and_the_health_of_the_one_session() {
    use engine::driver::Input;
    let start = tokio::time::Instant::now();
    let t0 = et(7, 50);
    let now: day::Now =
        Arc::new(move || t0 + Span::from_std(tokio::time::Instant::now() - start).unwrap());
    let script = Arc::new(script());
    let never = (et(23, 0), et(23, 0));
    let feed_log: Log = Arc::new(Mutex::new(Vec::new()));
    let gateway = Arc::new(ScriptGateway {
        script: script.clone(),
        now: now.clone(),
        up_from: et(8, 5),
        lost: never,
        connects: Mutex::new(Vec::new()),
        log: feed_log.clone(),
    });
    let memory = Arc::new(Memory {
        now: now.clone(),
        outage: never,
        rows: Mutex::new(Rows {
            universe: vec![standing("AAPL")],
            daily: HashMap::from([(id_of("AAPL"), trend(d("150"), d("0.50"), d("1.00")))]),
            ..Rows::default()
        }),
    });
    let board = Arc::new(Board {
        now: now.clone(),
        events: Mutex::new(Vec::new()),
        health: Mutex::new(Vec::new()),
        shown: Mutex::default(),
    });
    let taps = day::Taps::new();
    let (_halts_tx, halts) = watch::channel(HaltSet::new());
    let heartbeat = {
        let taps = taps.clone();
        tokio::spawn(async move {
            loop {
                taps.database(Status::Healthy);
                taps.disk(d("48.0"));
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
        })
    };
    let deps = Deps {
        store: memory.clone(),
        gateway: gateway.clone(),
        earnings: Arc::new(Key),
        notify: board.clone(),
        halts,
        taps,
        now: now.clone(),
        settings: day::DaySettings::default(),
        desk: api::recon::DeskLink::default(),
    };
    let advisor = SlowClaude {
        log: Arc::new(Mutex::new(Vec::new())),
        now: now.clone(),
    };

    // The Paper day's part: its bot's one stock is MSFT, which Virtual doesn't watch. It notes what it is given
    // and whether the market data session was there for it.
    let got: Arc<Mutex<Vec<String>>> = Arc::default();
    let ended = Arc::new(AtomicBool::new(false));
    let paper: day::PaperStart<Feed> = {
        let (got, ended) = (got.clone(), ended.clone());
        Box::new(move |shared: day::Shared<Feed>| {
            tokio::spawn(async move {
                let day::Shared {
                    mut inputs,
                    own: _own,
                    lines,
                    feed,
                    ranking,
                    mut stop,
                } = shared;
                lines.send_replace(vec![sym("MSFT")]);
                loop {
                    tokio::select! {
                        _ = stop.wait_for(|s| *s) => break,
                        i = inputs.recv() => {
                            let Some(i) = i else { break };
                            let what = match i {
                                Input::Bar(b) => format!("bar {} {:?}", b.symbol, b.label),
                                Input::Quote(q) => format!("quote {} {:?}", q.symbol, q.label),
                                Input::Report(c, s) => format!("report {c:?} {s:?}"),
                                Input::Fx { .. } => "fx".into(),
                                Input::Skew(_) => "skew".into(),
                                Input::Disk(_) => "disk".into(),
                                Input::Stale(s) => format!("stale {s}"),
                                _ => "virtual's own".into(),
                            };
                            let mut got = got.lock().unwrap();
                            if !got.contains(&what) {
                                got.push(what);
                            }
                            if feed.borrow().is_some() && !got.iter().any(|g| g == "feed") {
                                got.push("feed".into());
                            }
                        }
                    }
                }
                if let Some((day, ranks)) = ranking.borrow().as_ref() {
                    let mut got = got.lock().unwrap();
                    got.push(format!("{} stocks ranked for {day}", ranks.len()));
                }
                // A stop takes the Paper day a moment, and the service waits for it.
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                ended.store(true, Ordering::SeqCst);
            })
        })
    };

    let (stop_tx, stop) = watch::channel(false);
    let day = tokio::spawn(day::run_with(deps, advisor, vec![paper], stop));
    tokio::time::sleep((et(9, 45) - now()).to_std().unwrap()).await;
    stop_tx.send(true).unwrap();
    let engine = day.await.unwrap().expect("the Virtual day ran");
    heartbeat.abort();
    assert!(ended.load(Ordering::SeqCst), "the Paper day was waited for");

    let got = got.lock().unwrap().clone();
    let has = |what: &str| got.iter().any(|g| g == what);
    // The prices of both bots' stocks, live, and the rate.
    for what in [
        "bar AAPL Live",
        "quote AAPL Live",
        "bar MSFT Live",
        "quote MSFT Live",
        "fx",
        "skew",
        "disk",
        "feed",
        // What the wide search found: the 210 stocks of the market.
        "210 stocks ranked for 2026-12-01",
    ] {
        assert!(has(what), "{what} is missing from {got:?}");
    }
    assert!(
        has(&format!(
            "report {:?} {:?}",
            Check::Database,
            Status::Healthy
        )),
        "{got:?}"
    );
    assert!(
        has(&format!(
            "report {:?} {:?}",
            Check::MarketData,
            Status::Healthy
        )),
        "{got:?}"
    );
    // Nothing that is only Virtual's: its approvals, limits, history and earnings dates stay with it.
    assert!(!has("virtual's own"), "{got:?}");
    // One session, with a line for each bot's stocks.
    let subscribed: BTreeSet<String> = feed_log
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, l)| l.starts_with("subscribe"))
        .map(|(_, l)| l.clone())
        .collect();
    assert!(subscribed.contains("subscribe AAPL") && subscribed.contains("subscribe MSFT"));
    assert_eq!(
        gateway
            .connects
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.1)
            .count(),
        1
    );
    // Virtual saw Paper's stock go by and did nothing with it: it isn't approved for Virtual.
    assert!(engine.desk().booked().iter().all(|b| match b {
        engine::desk::Booked::Intent(i) => i.intent.symbol == sym("AAPL"),
        _ => true,
    }));
    assert!(engine.desk().ledger().position(&sym("MSFT")).is_none());
    assert!(engine.audit().verify().is_whole());
}

/// Each broker day beside Virtual gets its own copy of the shared inputs: Paper's and Live's alike (Stage 5, B80).
#[tokio::test]
async fn the_shared_inputs_reach_every_broker_day_beside_virtual() {
    use engine::driver::Input;
    let (v_tx, mut v_rx) = mpsc::channel(8);
    let (p_tx, mut p_rx) = mpsc::channel(8);
    let (l_tx, mut l_rx) = mpsc::channel(8);
    let fan = day::Fan::to_all(v_tx, vec![p_tx, l_tx]);
    fan.send(Input::Skew(15)).await.unwrap();
    fan.send(Input::Skew(16)).await.unwrap();
    for (name, rx) in [
        ("Virtual", &mut v_rx),
        ("Paper", &mut p_rx),
        ("Live", &mut l_rx),
    ] {
        for want in [15, 16] {
            match rx.try_recv() {
                Ok(Input::Skew(ms)) => assert_eq!(ms, want, "{name}"),
                other => panic!("{name} got {other:?}"),
            }
        }
    }
    assert_eq!(fan.dropped(), 0);
}

/// The hold panel shows only its own holds, in the engine's order, and passes on a clear only for one of them.
#[test]
fn the_panel_shows_and_clears_only_its_own_holds() {
    use engine::bot::Trigger;
    use engine::driver::Input;
    let raised: BTreeSet<Trigger> = [
        Trigger::Halt,
        Trigger::ActorFault,
        Trigger::Gateway,
        Trigger::Drawdown,
        Trigger::ReconMismatch,
        Trigger::StopUnconfirmed,
    ]
    .into();
    assert_eq!(
        day::holds(&raised),
        ["DRAWDOWN", "STOP_UNCONFIRMED", "ACTOR_FAULT"]
    );
    assert!(day::holds(&BTreeSet::new()).is_empty());
    assert!(matches!(
        day::hold_input("DRAWDOWN", "ravni".into()),
        Some(Input::ClearHold(Trigger::Drawdown, by)) if by == "ravni"
    ));
    for code in ["HALT", "RECON_MISMATCH", "drawdown", ""] {
        assert!(day::hold_input(code, "ravni".into()).is_none(), "{code}");
    }
}

/// The hold panel on a Virtual day: a drawdown limit of 0% holds the bot at once, the panel shows it, and once the
/// limit is back a clear from the panel runs the bot again and drops the hold from the panel.
#[tokio::test(start_paused = true)]
async fn the_hold_panel_clears_the_virtual_days_drawdown_hold() {
    let start = tokio::time::Instant::now();
    let t0 = et(7, 50);
    let now: day::Now =
        Arc::new(move || t0 + Span::from_std(tokio::time::Instant::now() - start).unwrap());
    let script = Arc::new(script());
    let never = (et(23, 0), et(23, 0));
    let gateway = Arc::new(ScriptGateway {
        script: script.clone(),
        now: now.clone(),
        up_from: et(8, 5),
        lost: never,
        connects: Mutex::new(Vec::new()),
        log: Arc::new(Mutex::new(Vec::new())),
    });
    let memory = Arc::new(Memory {
        now: now.clone(),
        outage: never,
        rows: Mutex::new(Rows {
            universe: vec![standing("AAPL"), standing("MSFT")],
            daily: HashMap::from([
                (id_of("AAPL"), trend(d("150"), d("0.50"), d("1.00"))),
                (id_of("MSFT"), trend(d("400"), d("0.50"), d("1.00"))),
            ]),
            ..Rows::default()
        }),
    });
    let board = Arc::new(Board {
        now: now.clone(),
        events: Mutex::new(Vec::new()),
        health: Mutex::new(Vec::new()),
        shown: Mutex::default(),
    });
    let taps = day::Taps::new();
    let (_halts_tx, halts) = watch::channel(HaltSet::new());
    let heartbeat = {
        let taps = taps.clone();
        tokio::spawn(async move {
            loop {
                taps.database(Status::Healthy);
                taps.disk(d("48.0"));
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
        })
    };
    let desk = api::recon::DeskLink::default();
    let deps = Deps {
        store: memory.clone(),
        gateway: gateway.clone(),
        earnings: Arc::new(Key),
        notify: board.clone(),
        halts,
        taps,
        now: now.clone(),
        settings: day::DaySettings::default(),
        desk: desk.clone(),
    };
    let advisor = SlowClaude {
        log: Arc::new(Mutex::new(Vec::new())),
        now: now.clone(),
    };
    let (stop_tx, stop) = watch::channel(false);
    let day = tokio::spawn(day::run(deps, advisor, stop));
    tokio::time::sleep((et(8, 30) - now()).to_std().unwrap()).await;
    assert!(desk.state().running);
    assert!(desk.state().holds.is_empty());

    let defaults = Limits::virtual_defaults(Decimal::from(100_000));
    let mut none_allowed = defaults.clone();
    none_allowed.max_drawdown_pct = Decimal::ZERO;
    memory.rows.lock().unwrap().limits = Some(none_allowed);
    tokio::time::sleep(std::time::Duration::from_secs(40)).await;
    assert_eq!(desk.state().holds, ["DRAWDOWN"]);

    // The limit is back as it was: the hold stays until you clear it.
    memory.rows.lock().unwrap().limits = Some(defaults);
    tokio::time::sleep(std::time::Duration::from_secs(40)).await;
    assert_eq!(desk.state().holds, ["DRAWDOWN"], "it waits for you");
    assert!(desk.ask(api::recon::Ask::ClearHold {
        trigger: "DRAWDOWN".into(),
        by: "ravni".into(),
    }));
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    assert!(desk.state().holds.is_empty(), "{:?}", desk.state());
    stop_tx.send(true).unwrap();
    let engine = day.await.unwrap().expect("the day ran");
    heartbeat.abort();
    assert!(!desk.state().running);
    let actions: Vec<&str> = engine
        .audit()
        .rows()
        .iter()
        .map(|r| r.event.action.as_str())
        .filter(|a| ["TRIGGER_RESOLVED", "DRAWDOWN_PERIOD_RESET", "RESUME"].contains(a))
        .collect();
    assert_eq!(
        actions,
        ["TRIGGER_RESOLVED", "DRAWDOWN_PERIOD_RESET", "RESUME"]
    );
    assert!(engine.audit().verify().is_whole());
}

/// Simulator settings saved before the day starts are in force from its start: the first poll reads them, and
/// the engine, outside a session, uses them at once. The day's fills are written down under their version.
#[tokio::test(start_paused = true)]
async fn the_simulator_settings_saved_before_the_start_are_in_force_all_day() {
    let start = tokio::time::Instant::now();
    let t0 = et(7, 50);
    let now: day::Now =
        Arc::new(move || t0 + Span::from_std(tokio::time::Instant::now() - start).unwrap());
    let script = Arc::new(script());
    let never = (et(23, 0), et(23, 0));
    let gateway = Arc::new(ScriptGateway {
        script: script.clone(),
        now: now.clone(),
        up_from: et(8, 5),
        lost: never,
        connects: Mutex::new(Vec::new()),
        log: Arc::new(Mutex::new(Vec::new())),
    });
    let mut saved = sim::model::Model {
        params: sim::engine::Params::top_of_book(),
        ..Default::default()
    };
    saved.reg.taf_per_share = d("0.000195");
    saved.reg.taf_max = Some(d("9.79"));
    let memory = Arc::new(Memory {
        now: now.clone(),
        outage: never,
        rows: Mutex::new(Rows {
            universe: vec![standing("AAPL"), standing("MSFT")],
            daily: HashMap::from([
                (id_of("AAPL"), trend(d("150"), d("0.50"), d("1.00"))),
                (id_of("MSFT"), trend(d("400"), d("0.50"), d("1.00"))),
            ]),
            sim: Some(saved.clone()),
            ..Rows::default()
        }),
    });
    let board = Arc::new(Board {
        now: now.clone(),
        events: Mutex::new(Vec::new()),
        health: Mutex::new(Vec::new()),
        shown: Mutex::default(),
    });
    let taps = day::Taps::new();
    let (_halts_tx, halts) = watch::channel(HaltSet::new());
    let heartbeat = {
        let taps = taps.clone();
        tokio::spawn(async move {
            loop {
                taps.database(Status::Healthy);
                taps.disk(d("48.0"));
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
        })
    };
    let deps = Deps {
        store: memory.clone(),
        gateway: gateway.clone(),
        earnings: Arc::new(Key),
        notify: board.clone(),
        halts,
        taps,
        now: now.clone(),
        settings: day::DaySettings::default(),
        desk: api::recon::DeskLink::default(),
    };
    let advisor = SlowClaude {
        log: Arc::new(Mutex::new(Vec::new())),
        now: now.clone(),
    };
    let (stop_tx, stop) = watch::channel(false);
    let day = tokio::spawn(day::run(deps, advisor, stop));
    tokio::time::sleep((et(17, 30) - now()).to_std().unwrap()).await;
    stop_tx.send(true).unwrap();
    let engine = day.await.unwrap().expect("the day ran");
    heartbeat.abort();
    assert_eq!(engine.sim_version(), saved.version());
    let rows: Vec<Value> = engine
        .audit()
        .rows()
        .iter()
        .filter(|r| r.event.action.starts_with("SIM_MODEL_"))
        .map(|r| serde_json::from_str(r.event.details_json.as_deref().unwrap()).unwrap())
        .collect();
    assert_eq!(
        rows,
        [json!({ "version": saved.version(), "was": "sim-2", "when": "outside a session" })]
    );
    let rows = memory.rows.lock().unwrap();
    let with_fills: Vec<_> = rows
        .book
        .iter()
        .filter(|s| !s.executions.is_empty())
        .collect();
    assert!(!with_fills.is_empty(), "the day traded");
    assert!(
        with_fills
            .iter()
            .all(|s| s.sim_model.as_deref() == Some(saved.version().as_str()))
    );
    assert!(engine.audit().verify().is_whole());
}

/// Claude's picks through the whole service (V004): with Settings on, the 8:30 list is judged at 8:45, the pick is
/// approved for the day without anyone, its prices are subscribed, and the 9:00 call gives it a strategy. With
/// Settings off, the same morning asks nothing and the list waits.
#[tokio::test(start_paused = true)]
async fn claudes_picks_are_approved_before_the_morning_call_only_where_settings_let_it() {
    for ai_picks in [Some(1u32), None] {
        let start = tokio::time::Instant::now();
        let t0 = et(7, 50);
        let now: day::Now =
            Arc::new(move || t0 + Span::from_std(tokio::time::Instant::now() - start).unwrap());
        let script = Arc::new(script());
        let never = (et(23, 0), et(23, 0));
        let feed_log = Arc::new(Mutex::new(Vec::new()));
        let gateway = Arc::new(ScriptGateway {
            script: script.clone(),
            now: now.clone(),
            up_from: et(8, 5),
            lost: never,
            connects: Mutex::new(Vec::new()),
            log: feed_log.clone(),
        });
        let memory = Arc::new(Memory {
            now: now.clone(),
            outage: never,
            rows: Mutex::new(Rows {
                universe: vec![standing("AAPL"), standing("MSFT")],
                daily: HashMap::from([
                    (id_of("AAPL"), trend(d("150"), d("0.50"), d("1.00"))),
                    (id_of("MSFT"), trend(d("400"), d("0.50"), d("1.00"))),
                ]),
                ai_picks,
                outcomes_wanted: vec!["AMD", "MSFT"],
                ..Rows::default()
            }),
        });
        let board = Arc::new(Board {
            now: now.clone(),
            events: Mutex::new(Vec::new()),
            health: Mutex::new(Vec::new()),
            shown: Mutex::default(),
        });
        let taps = day::Taps::new();
        let (_halts_tx, halts) = watch::channel(HaltSet::new());
        let heartbeat = {
            let taps = taps.clone();
            tokio::spawn(async move {
                loop {
                    taps.database(Status::Healthy);
                    taps.disk(d("48.0"));
                    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                }
            })
        };
        let deps = Deps {
            store: memory.clone(),
            gateway: gateway.clone(),
            earnings: Arc::new(Key),
            notify: board.clone(),
            halts,
            taps,
            now: now.clone(),
            settings: day::DaySettings::default(),
            desk: api::recon::DeskLink::default(),
        };
        let asked = Arc::new(Mutex::new(Vec::new()));
        let advisor = SlowClaude {
            log: asked.clone(),
            now: now.clone(),
        };
        let (stop_tx, stop) = watch::channel(false);
        let day = tokio::spawn(day::run(deps, advisor, stop));
        tokio::time::sleep((et(10, 32) - now()).to_std().unwrap()).await;
        stop_tx.send(true).unwrap();
        let engine = day.await.unwrap().expect("the day ran");
        heartbeat.abort();
        let asked: Vec<_> = asked
            .lock()
            .unwrap()
            .iter()
            .filter(|a| a.0 <= et(9, 20))
            .cloned()
            .collect();
        let rows = memory.rows.lock().unwrap();
        // The picks report's bars, whatever the switch says: an hour into the session, the bars of the stocks Claude
        // judged on an earlier day are fetched once. AMD's are kept; IBKR has none for MSFT, so it stays wanted
        // for tomorrow. AAPL isn't wanted, so it isn't asked for.
        let log = feed_log.lock().unwrap().clone();
        for symbol in ["AMD", "MSFT"] {
            let line = format!("daily {symbol} 12");
            let fetched: Vec<_> = log.iter().filter(|(_, l)| *l == line).collect();
            assert_eq!(fetched.len(), 1, "{log:?}");
            assert!(
                fetched[0].0 >= et(10, 30) && fetched[0].0 < et(10, 31),
                "{fetched:?}"
            );
        }
        assert_eq!(rows.outcomes_wanted, ["MSFT"]);
        assert!(!log.iter().any(|(_, l)| l == "daily AAPL 12"));
        let events = board.events.lock().unwrap().clone();
        let suggested: Vec<&str> = rows
            .suggestions
            .iter()
            .map(|(_, _, p)| p.symbol.as_str())
            .collect();
        assert!(
            suggested.contains(&"NVDA") && suggested.contains(&"AMD"),
            "{suggested:?}"
        );
        let Some(_) = ai_picks else {
            // Off: nothing asked before the morning call, nothing approved, the list still waits.
            assert_eq!(asked.iter().map(|a| a.1).collect::<Vec<_>>(), ["MORNING"]);
            assert!(rows.verdicts.is_empty());
            assert_eq!(rows.universe.len(), 2);
            assert!(engine.picked().is_empty());
            assert!(!events.iter().any(|(_, _, m)| m.contains("Claude picked")));
            continue;
        };
        // On: the picks call at 8:45, then the morning call at 9:00.
        assert_eq!(
            asked.iter().map(|a| a.1).collect::<Vec<_>>(),
            ["PICKS", "MORNING"]
        );
        assert_eq!((asked[0].0, asked[1].0), (et(8, 45), et(9, 0)));
        // Every verdict kept, the pick first, within moments of the answer (which took 30 seconds).
        let kept: Vec<(&str, bool, Option<i32>)> = rows
            .verdicts
            .iter()
            .map(|(_, v)| (v.symbol.as_str(), v.pick, v.rank))
            .collect();
        assert_eq!(kept[0], ("NVDA", true, Some(1)));
        assert_eq!(kept.len(), suggested.len());
        assert!(
            kept[1..]
                .iter()
                .all(|(_, pick, rank)| !pick && rank.is_none())
        );
        assert!(
            rows.verdicts
                .iter()
                .all(|(t, _)| *t >= et(8, 45) && *t <= et(8, 46)),
            "{:?}",
            rows.verdicts
        );
        // NVDA is approved for today, and nothing else was.
        let approved: Vec<(&str, Option<NaiveDate>)> = rows
            .universe
            .iter()
            .map(|w| (w.approval.symbol.as_str(), w.approval.day))
            .collect();
        assert_eq!(
            approved,
            [("AAPL", None), ("MSFT", None), ("NVDA", Some(date()))]
        );
        // Its prices were subscribed before the morning call, and that call gave it a strategy.
        let line = log
            .iter()
            .find(|(_, l)| l == "subscribe NVDA")
            .map(|(t, _)| *t)
            .expect("NVDA's line");
        assert!(line >= et(8, 45) && line < et(9, 0), "{line}");
        assert_eq!(
            engine.desk().assignment(&sym("NVDA")),
            Some(("TREND_PULLBACK", 2))
        );
        assert_eq!(engine.desk().assignment(&sym("AMD")), None);
        // You were told, once, and the call's row is saved with the others.
        let told: Vec<&str> = events
            .iter()
            .filter(|(_, _, m)| m.contains("Claude picked"))
            .map(|(_, _, m)| m.as_str())
            .collect();
        assert_eq!(
            told,
            [format!(
                "Claude picked 1 stock for Virtual today: NVDA, and passed on {}.",
                suggested.len() - 1
            )
            .as_str()]
        );
        assert!(
            rows.calls
                .values()
                .any(|c| c.purpose == "PICKS" && c.outcome == "OK")
        );
        assert_eq!(engine.picked().len(), 1);
        assert!(engine.audit().verify().is_whole());
    }
}

/// A stock approved with too few sessions of 1-minute bars in the database gets them from IBKR's history, once, so
/// that its relative volume is there on its first day. A stock that has them isn't asked for, and one IBKR can't
/// answer for is tried again only after [`day::HISTORY_RETRY`].
#[tokio::test(start_paused = true)]
async fn a_newly_approved_stocks_minutes_come_from_ibkr_once() {
    let start = tokio::time::Instant::now();
    let t0 = et(7, 50);
    let now: day::Now =
        Arc::new(move || t0 + Span::from_std(tokio::time::Instant::now() - start).unwrap());
    let script = Arc::new(script());
    let never = (et(23, 0), et(23, 0));
    let feed_log = Arc::new(Mutex::new(Vec::new()));
    let gateway = Arc::new(ScriptGateway {
        script: script.clone(),
        now: now.clone(),
        up_from: et(8, 5),
        lost: never,
        connects: Mutex::new(Vec::new()),
        log: feed_log.clone(),
    });
    let memory = Arc::new(Memory {
        now: now.clone(),
        outage: never,
        rows: Mutex::new(Rows {
            universe: vec![standing("AAPL"), standing("MSFT"), standing("NOMIN")],
            daily: HashMap::from([
                (id_of("AAPL"), trend(d("150"), d("0.50"), d("1.00"))),
                (id_of("MSFT"), trend(d("400"), d("0.50"), d("1.00"))),
                (id_of("NOMIN"), trend(d("50"), d("0.50"), d("1.00"))),
            ]),
            minutes_short: HashMap::from([(id_of("AAPL"), 3), (id_of("NOMIN"), 0)]),
            ..Rows::default()
        }),
    });
    let board = Arc::new(Board {
        now: now.clone(),
        events: Mutex::new(Vec::new()),
        health: Mutex::new(Vec::new()),
        shown: Mutex::default(),
    });
    let taps = day::Taps::new();
    let (_halts_tx, halts) = watch::channel(HaltSet::new());
    let heartbeat = {
        let taps = taps.clone();
        tokio::spawn(async move {
            loop {
                taps.database(Status::Healthy);
                taps.disk(d("48.0"));
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            }
        })
    };
    let deps = Deps {
        store: memory.clone(),
        gateway: gateway.clone(),
        earnings: Arc::new(Key),
        notify: board.clone(),
        halts,
        taps,
        now: now.clone(),
        settings: day::DaySettings::default(),
        desk: api::recon::DeskLink::default(),
    };
    let advisor = SlowClaude {
        log: Arc::new(Mutex::new(Vec::new())),
        now: now.clone(),
    };
    let (stop_tx, stop) = watch::channel(false);
    let day = tokio::spawn(day::run(deps, advisor, stop));
    tokio::time::sleep((et(8, 20) - now()).to_std().unwrap()).await;
    stop_tx.send(true).unwrap();
    day.await.unwrap().expect("the day ran");
    heartbeat.abort();

    let log = feed_log.lock().unwrap().clone();
    let asked = |symbol: &str| -> Vec<(DateTime<Utc>, String)> {
        log.iter()
            .filter(|(_, l)| l.starts_with(&format!("minutes {symbol} ")))
            .cloned()
            .collect()
    };
    // AAPL: each of its two missing sessions once, after the Gateway came up, and never again.
    let aapl = asked("AAPL");
    assert_eq!(
        aapl.iter().map(|(_, l)| l.as_str()).collect::<Vec<_>>(),
        [
            "minutes AAPL 2026-11-29 14:30",
            "minutes AAPL 2026-11-30 14:30"
        ],
        "{log:?}"
    );
    assert!(aapl[0].0 >= et(8, 5) && aapl[0].0 < et(8, 6), "{aapl:?}");
    // MSFT has its minutes: IBKR isn't asked.
    assert!(asked("MSFT").is_empty(), "{log:?}");
    // NOMIN: IBKR fails on the first session, so the second isn't asked for, and the next try waits five minutes.
    let nomin = asked("NOMIN");
    assert!(nomin.len() >= 2 && nomin.len() <= 4, "{nomin:?}");
    assert!(
        nomin
            .iter()
            .all(|(_, l)| l == "minutes NOMIN 2026-11-29 14:30"),
        "{nomin:?}"
    );
    for pair in nomin.windows(2) {
        assert!(
            pair[1].0 - pair[0].0 >= Span::from_std(day::HISTORY_RETRY).unwrap(),
            "{nomin:?}"
        );
    }
    let rows = memory.rows.lock().unwrap();
    assert_eq!(rows.minutes_kept.get(&id_of("AAPL")), Some(&2));
    assert_eq!(rows.minutes_kept.get(&id_of("NOMIN")), None);
    assert!(!rows.minutes_short.contains_key(&id_of("AAPL")));
}

/// What a morning of its own needs: a script, the database's rows, and an approval of NVDA for the day at 8:50. The
/// service starts at `from` and stops at `until`, and the Gateway is up from 8:05.
struct Morning {
    memory: Arc<Memory>,
    board: Arc<Board>,
    feed_log: Log,
    engine: engine::engine::Engine<day::Beating<SlowClaude>>,
}

async fn morning(script: Script, from: DateTime<Utc>, until: DateTime<Utc>) -> Morning {
    let start = tokio::time::Instant::now();
    let now: day::Now =
        Arc::new(move || from + Span::from_std(tokio::time::Instant::now() - start).unwrap());
    let never = (et(23, 0), et(23, 0));
    let feed_log = Arc::new(Mutex::new(Vec::new()));
    let gateway = Arc::new(ScriptGateway {
        script: Arc::new(script),
        now: now.clone(),
        up_from: et(8, 5),
        lost: never,
        connects: Mutex::new(Vec::new()),
        log: feed_log.clone(),
    });
    let memory = Arc::new(Memory {
        now: now.clone(),
        outage: never,
        rows: Mutex::default(),
    });
    let board = Arc::new(Board {
        now: now.clone(),
        events: Mutex::new(Vec::new()),
        health: Mutex::new(Vec::new()),
        shown: Mutex::default(),
    });
    let taps = day::Taps::new();
    let (_halts_tx, halts) = watch::channel(HaltSet::new());
    let deps = Deps {
        store: memory.clone(),
        gateway,
        earnings: Arc::new(Key),
        notify: board.clone(),
        halts,
        taps: taps.clone(),
        now: now.clone(),
        settings: day::DaySettings::default(),
        desk: api::recon::DeskLink::default(),
    };
    let advisor = SlowClaude {
        log: Arc::default(),
        now: now.clone(),
    };
    let (stop_tx, stop) = watch::channel(false);
    let day = tokio::spawn(day::run(deps, advisor, stop));
    let mut approved = false;
    while now() < until {
        taps.database(Status::Healthy);
        taps.disk(d("48.0"));
        if !approved && now() >= et(8, 50) {
            approved = true;
            memory.rows.lock().unwrap().universe.push(Watched {
                approval: Approval {
                    day: Some(date()),
                    ..Approval::standing(sym("NVDA"))
                },
                instrument_id: id_of("NVDA"),
            });
        }
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    }
    stop_tx.send(true).unwrap();
    Morning {
        engine: day.await.unwrap().expect("the day ran"),
        memory,
        board,
        feed_log,
    }
}

/// NVDA over 127 sessions: half a dollar up a session from 57 to 119, then 117.50 and 115.50, each day 4 dollars wide.
fn pulled_back() -> Vec<DailyBar> {
    let closes = (0..125)
        .map(|n| d("57") + Decimal::from(n) * d("0.5"))
        .chain([d("117.5"), d("115.5")]);
    (sessions_before(127).into_iter().zip(closes))
        .map(|(date, close)| DailyBar {
            date,
            open: close,
            high: close + d("2"),
            low: close - d("2"),
            close,
            volume: Decimal::from(3_900_000),
        })
        .collect()
}

/// The wide search through the whole service. Once the Gateway is up it ranks the market, in which NVDA gained the
/// most and has just had two days down. NVDA is suggested with its figures, and not again by the 8:30 list. You
/// approve it at 8:50, the 9:00 call gives it the version that asks for a strength, and after 10:00 it is bought, its
/// stop three daily ATRs down.
#[tokio::test(start_paused = true)]
async fn a_strong_stock_in_a_pullback_is_suggested_before_the_list_and_bought_once_approved() {
    let mut script = script();
    script.market.push((sym("NVDA"), 468_000_000));
    script.daily.insert("NVDA".into(), pulled_back());
    let m = morning(script, et(7, 50), et(12, 0)).await;
    let rows = m.memory.rows.lock().unwrap();
    let list: Vec<(&str, &str, i32)> = (rows.suggestions.iter())
        .map(|(_, _, p)| (p.symbol.as_str(), p.scan_code.as_str(), p.rank))
        .collect();
    assert_eq!(
        list,
        [("NVDA", "STRONG_PULLBACK", 1), ("AMD", "HOT_BY_VOLUME", 1)]
    );
    let why = &rows.suggestions[0].2.reason;
    assert!(
        why.starts_with(
            "Strong stock in a pullback, for Trend Pullback: +102.6% in six months, strength 100 of 100; RSI(2) 8.3; \
             closed USD 115.5 (-1.70%); ATR 3.46% of price;"
        ),
        "{why}"
    );
    assert_eq!(rows.daily[&id_of("NVDA")].len(), 127, "its bars are kept");
    // It ran once, before the list, and the engine has every ranked stock's strength for the day: 211 of them.
    let log = m.feed_log.lock().unwrap();
    let asked: Vec<DateTime<Utc>> = (log.iter())
        .filter(|(_, l)| l == "daily W0 127")
        .map(|(t, _)| *t)
        .collect();
    assert_eq!(asked.len(), 1);
    assert!(asked[0] >= et(8, 5) && asked[0] < et(8, 6), "{asked:?}");
    let desk = m.engine.desk();
    let strength = |s: &str| desk.strength(&sym(s), date());
    assert_eq!(strength("NVDA"), Some(d("100")));
    assert_eq!(strength("W0"), Some(d("100") / d("211")));
    assert_eq!(strength("AMD"), None, "its 60 bars are no six months");
    // Bought at the first close over VWAP after 10:00. The ATR is 4 dollars, so the stop is 12 under that close.
    let held = &desk.held()[&sym("NVDA")];
    assert_eq!(
        (held.strategy, held.version, held.target),
        ("TREND_PULLBACK", 2, None)
    );
    let trade = &desk.ledger().trades()[0];
    assert!(trade.opened_at > et(10, 0), "{}", trade.opened_at);
    let bars = desk.history(&sym("NVDA")).unwrap().today;
    let signal = (bars.iter().rfind(|b| b.end() <= trade.opened_at)).unwrap();
    assert_eq!(held.stop, signal.close - d("12"));
    let saved = rows.book.iter().flat_map(|s| &s.trades).next().unwrap();
    assert_eq!(saved.strategy, Some(("TREND_PULLBACK".to_string(), 2)));
    assert_eq!(*m.board.events.lock().unwrap(), []);
}

/// When the service starts late, the list for your approval comes at once, as it did before there was a wide search,
/// and the strong stocks minutes later.
#[tokio::test(start_paused = true)]
async fn on_a_late_start_the_list_doesnt_wait_for_the_wide_search() {
    let mut script = script();
    script.market.push((sym("AAPL"), 468_000_000));
    script.daily.insert("AAPL".into(), pulled_back());
    let m = morning(script, et(9, 10), et(9, 40)).await;
    let rows = m.memory.rows.lock().unwrap();
    let list: Vec<(&str, &str)> = (rows.suggestions.iter())
        .map(|(_, _, p)| (p.symbol.as_str(), p.scan_code.as_str()))
        .collect();
    assert_eq!(
        list,
        [("AMD", "HOT_BY_VOLUME"), ("AAPL", "STRONG_PULLBACK")]
    );
}

/// Where the scans find too few stocks to rank, the search is tried again, but never while the 8:30 list is due: once
/// the Gateway is up, once the list is made, and twice more ten minutes apart. You are told once. No stock has a
/// strength, so the one in a pullback isn't bought.
#[tokio::test(start_paused = true)]
async fn a_search_that_finds_too_few_stocks_is_tried_four_times_and_told_once() {
    let mut script = script();
    script.market.clear();
    script.daily.insert("NVDA".into(), pulled_back());
    let m = morning(script, et(7, 50), et(12, 0)).await;
    let log = m.feed_log.lock().unwrap();
    let tried: Vec<String> = (log.iter())
        .filter(|(_, l)| l == "daily NVDA 127")
        .map(|(t, _)| t.with_timezone(&New_York).format("%H:%M").to_string())
        .collect();
    assert_eq!(tried, ["08:05", "08:30", "08:40", "08:50"]);
    let events = m.board.events.lock().unwrap();
    let told: Vec<(&str, &str)> = (events.iter())
        .map(|(_, key, text)| (key.as_str(), text.as_str()))
        .collect();
    assert_eq!(
        told,
        [(
            "trading.virtual",
            "The morning's search for strong stocks didn't work, so Trend Pullback buys nothing new today: 2 stocks \
             found in 11 scans, some of them by price, 0 ranked; 1 have less than six months of history. Everything \
             else goes on as usual."
        )]
    );
    let desk = m.engine.desk();
    let nvda = sym("NVDA");
    assert_eq!(desk.assignment(&nvda), Some(("TREND_PULLBACK", 2)));
    assert_eq!(desk.strength(&nvda, date()), None);
    assert!(desk.held().is_empty());
}
