//! The 8:30 scanner list (UNI-4; Doc 2's Scanner; Doc 5, 5.1; Stage 5, B52): IBKR's scanners before 9:00, filtered
//! by your Settings, stored as suggestions for your approval.
//!
//! 1. Last session's suggestions you didn't decide on expire.
//! 2. Each environment's scan codes run once, at IBKR, US stocks on the major exchanges.
//! 3. Every stock found gets its daily bars (Doc 8, 8.5): the last close, the day's change, the 14-day ATR and what
//!    it trades a day. They are kept in `md.BarDaily` too, for its chart.
//! 4. Each environment's filters ([`Settings`]) keep or drop each stock, with the reason, and the ones kept are
//!    ranked: found by more scans first, then higher in IBKR's ranking, then more traded. A stock a bot already has
//!    approved, or was already suggested today, isn't suggested to it again.
//! 5. The best, at most [`Settings::max_suggestions`] (45 by default, UNI-5's cap), are written for each bot as
//!    PENDING, each with its reason and the numbers behind it.
//!
//! Nothing here approves anything: a suggestion is only a suggestion until you approve it, or, where the
//! environment's [`Settings::ai_picks`] is on, until Claude picks it at 8:45 (the engine's picks call). An
//! unapproved stock is never traded (risk R03, Doc 7). [`plan`] and [`metrics`] are pure; [`run`] does the I/O through the
//! [`ScanStore`], [`ports::ScannerSource`] and [`ports::DailyHistory`] it is given.

use calendar::Calendar;
use calendar::earnings::{self, Release};
use chrono::NaiveDate;
use domain::Symbol;
use ports::{DailyBar, DailyHistory, ScanHit, ScanRequest, ScannerSource};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;

/// The environments the scanner writes suggestions for.
pub const ENVS: [&str; 3] = ["VIRTUAL", "PAPER", "LIVE"];

/// Daily bars asked for each stock: 20 sessions for the averages, so 14 true ranges always fit.
pub const SESSIONS: u32 = 20;
/// The fewest sessions a stock needs before the scanner can judge it.
pub const MIN_SESSIONS: usize = 15;
/// The ATR's length (Doc 6's atr_pct is the 14-day ATR).
pub const ATR_DAYS: usize = 14;
/// The most suggestions a day: 90 lines less SPY, QQQ and USD.CAD (Doc 8, 8.4).
pub const MAX_SUGGESTIONS: u32 = 87;

/// The scanner's filters for one environment (`$.scanner` in its settings). Missing fields take their defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Settings {
    /// IBKR scan codes, run in this order.
    pub scan_codes: Vec<String>,
    /// IBKR's location code.
    pub location: String,
    #[serde(with = "rust_decimal::serde::str")]
    pub min_price_usd: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub max_price_usd: Decimal,
    /// The 20-day average of close times volume.
    #[serde(with = "rust_decimal::serde::str")]
    pub min_avg_dollar_volume_usd: Decimal,
    /// The 14-day ATR as a percent of the last close.
    #[serde(with = "rust_decimal::serde::str")]
    pub min_atr_pct: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub max_atr_pct: Decimal,
    /// A stock reporting within this many trading days is left out (0 is today). The AI would answer NO_TRADE for
    /// it anyway (Doc 6: earn_days 0 to 2).
    pub skip_earnings_within_days: u32,
    pub max_suggestions: u32,
    /// Claude picks the day's stocks from the suggestions itself and they are approved for the day without you
    /// (V004). Off unless you turn it on for the environment.
    pub ai_picks: bool,
    /// The most stocks Claude may pick a day.
    pub ai_max_picks: u32,
}

/// The most stocks Claude picks a day unless Settings say otherwise.
pub const DEFAULT_AI_MAX_PICKS: u32 = 15;

impl Default for Settings {
    fn default() -> Self {
        Settings {
            scan_codes: vec![
                "HOT_BY_VOLUME".into(),
                "TOP_PERC_GAIN".into(),
                "MOST_ACTIVE".into(),
            ],
            location: "STK.US.MAJOR".into(),
            min_price_usd: Decimal::new(5, 0),
            max_price_usd: Decimal::new(500, 0),
            min_avg_dollar_volume_usd: Decimal::new(20_000_000, 0),
            min_atr_pct: Decimal::new(15, 1),
            max_atr_pct: Decimal::new(10, 0),
            skip_earnings_within_days: 2,
            max_suggestions: 45,
            ai_picks: false,
            ai_max_picks: DEFAULT_AI_MAX_PICKS,
        }
    }
}

fn code_ok(c: &str, extra: char) -> bool {
    !c.is_empty()
        && c.len() <= 40
        && c.chars()
            .all(|x| x.is_ascii_uppercase() || x.is_ascii_digit() || x == '_' || x == extra)
}

impl Settings {
    /// What is wrong with these settings, field by field (empty when they are fine).
    pub fn problems(&self) -> Vec<(&'static str, String)> {
        let mut p = Vec::new();
        if self.scan_codes.is_empty() || self.scan_codes.len() > 10 {
            p.push(("scanCodes", "between 1 and 10 scan codes".to_string()));
        }
        if let Some(bad) = self.scan_codes.iter().find(|c| !code_ok(c, '_')) {
            p.push((
                "scanCodes",
                format!("{bad:?} isn't an IBKR scan code (capitals, digits and _)"),
            ));
        }
        let mut seen = BTreeSet::new();
        if let Some(dup) = self.scan_codes.iter().find(|c| !seen.insert(c.as_str())) {
            p.push(("scanCodes", format!("{dup} is there twice")));
        }
        if !code_ok(&self.location, '.') {
            p.push((
                "location",
                format!("{:?} isn't an IBKR location code", self.location),
            ));
        }
        if self.min_price_usd <= Decimal::ZERO {
            p.push(("minPriceUsd", "the lowest price must be above 0".into()));
        }
        if self.max_price_usd <= self.min_price_usd {
            p.push((
                "maxPriceUsd",
                "the highest price must be above the lowest".into(),
            ));
        }
        if self.min_avg_dollar_volume_usd < Decimal::ZERO {
            p.push(("minAvgDollarVolumeUsd", "can't be below 0".into()));
        }
        if self.min_atr_pct < Decimal::ZERO {
            p.push(("minAtrPct", "can't be below 0".into()));
        }
        if self.max_atr_pct <= self.min_atr_pct || self.max_atr_pct > Decimal::ONE_HUNDRED {
            p.push((
                "maxAtrPct",
                "must be above the lowest ATR and at most 100".into(),
            ));
        }
        if self.skip_earnings_within_days > 10 {
            p.push(("skipEarningsWithinDays", "at most 10 trading days".into()));
        }
        if self.max_suggestions == 0 || self.max_suggestions > MAX_SUGGESTIONS {
            p.push(("maxSuggestions", format!("between 1 and {MAX_SUGGESTIONS}")));
        }
        if self.ai_max_picks == 0 || self.ai_max_picks > MAX_SUGGESTIONS {
            p.push(("aiMaxPicks", format!("between 1 and {MAX_SUGGESTIONS}")));
        }
        p
    }

    /// The settings from their JSON text, `None` meaning all defaults.
    pub fn from_json(text: Option<&str>) -> Result<Settings, String> {
        match text {
            None => Ok(Settings::default()),
            Some(t) => serde_json::from_str(t).map_err(|e| format!("scanner settings: {e}")),
        }
    }
}

/// What a stock's daily bars say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Metrics {
    #[serde(with = "rust_decimal::serde::str")]
    pub last_close: Decimal,
    /// The last session's close against the one before, in percent.
    #[serde(with = "rust_decimal::serde::str")]
    pub change_pct: Decimal,
    /// The 14-day ATR as a percent of the last close.
    #[serde(with = "rust_decimal::serde::str")]
    pub atr_pct: Decimal,
    /// The average of close times volume over the last 20 sessions, in USD.
    #[serde(with = "rust_decimal::serde::str")]
    pub avg_dollar_volume_usd: Decimal,
    /// Shares a day over the same sessions.
    #[serde(with = "rust_decimal::serde::str")]
    pub avg_volume: Decimal,
    pub sessions: usize,
    /// The last session's date.
    pub last_session: NaiveDate,
}

fn pct(x: Decimal) -> Decimal {
    (x * Decimal::ONE_HUNDRED).round_dp(2)
}

/// The metrics of a stock's daily bars, oldest first; `None` with fewer than [`MIN_SESSIONS`].
pub fn metrics(bars: &[DailyBar]) -> Option<Metrics> {
    if bars.len() < MIN_SESSIONS {
        return None;
    }
    let last = bars.last()?;
    let prev = &bars[bars.len() - 2];
    if last.close <= Decimal::ZERO || prev.close <= Decimal::ZERO {
        return None;
    }
    let trs: Vec<Decimal> = bars
        .windows(2)
        .map(|w| {
            let (p, b) = (&w[0], &w[1]);
            (b.high - b.low)
                .max((b.high - p.close).abs())
                .max((b.low - p.close).abs())
        })
        .collect();
    let recent = &trs[trs.len().saturating_sub(ATR_DAYS)..];
    let atr = recent.iter().copied().sum::<Decimal>() / Decimal::from(recent.len());
    let window = &bars[bars.len().saturating_sub(SESSIONS as usize)..];
    let n = Decimal::from(window.len());
    let avg_dollar = window.iter().map(|b| b.close * b.volume).sum::<Decimal>() / n;
    let avg_volume = window.iter().map(|b| b.volume).sum::<Decimal>() / n;
    Some(Metrics {
        last_close: last.close,
        change_pct: pct(last.close / prev.close - Decimal::ONE),
        atr_pct: pct(atr / last.close),
        avg_dollar_volume_usd: avg_dollar.round(),
        avg_volume: avg_volume.round(),
        sessions: bars.len(),
        last_session: last.date,
    })
}

/// One stock the scans found, with what the scanner knows about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub symbol: Symbol,
    pub instrument_id: u128,
    /// Each scan that found it, with its rank there (0 is the top), in scan order.
    pub hits: Vec<(String, u32)>,
    /// The metrics, or why there are none.
    pub metrics: Result<Metrics, String>,
    /// Trading days to its next earnings release, `None` when no date is known.
    pub earn_days: Option<u32>,
}

/// A suggestion to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub symbol: Symbol,
    pub instrument_id: u128,
    /// The scan it ranked best in.
    pub scan_code: String,
    /// 1 is the top of the list.
    pub rank: i32,
    pub metrics_json: String,
    pub reason: String,
}

/// Whole US dollars in millions, such as "USD 85M", or thousands under a million.
fn usd_size(x: Decimal) -> String {
    let m = Decimal::new(1_000_000, 0);
    if x >= m {
        format!("USD {}M", (x / m).round())
    } else {
        format!("USD {}K", (x / Decimal::new(1000, 0)).round())
    }
}

/// Why a candidate is left out under `s`, if it is.
pub fn dropped(c: &Candidate, s: &Settings) -> Option<String> {
    let m = match &c.metrics {
        Ok(m) => m,
        Err(why) => return Some(why.clone()),
    };
    if m.last_close < s.min_price_usd {
        return Some(format!(
            "closed at USD {}, below USD {}",
            m.last_close, s.min_price_usd
        ));
    }
    if m.last_close > s.max_price_usd {
        return Some(format!(
            "closed at USD {}, above USD {}",
            m.last_close, s.max_price_usd
        ));
    }
    if m.avg_dollar_volume_usd < s.min_avg_dollar_volume_usd {
        return Some(format!(
            "trades {} a day, under {}",
            usd_size(m.avg_dollar_volume_usd),
            usd_size(s.min_avg_dollar_volume_usd)
        ));
    }
    if m.atr_pct < s.min_atr_pct {
        return Some(format!(
            "moves {}% a day (ATR), under {}%",
            m.atr_pct, s.min_atr_pct
        ));
    }
    if m.atr_pct > s.max_atr_pct {
        return Some(format!(
            "moves {}% a day (ATR), over {}%",
            m.atr_pct, s.max_atr_pct
        ));
    }
    if let Some(d) = c.earn_days
        && d <= s.skip_earnings_within_days
    {
        return Some(match d {
            0 => "reports earnings today".to_string(),
            1 => "reports earnings on the next trading day".to_string(),
            d => format!("reports earnings in {d} trading days"),
        });
    }
    None
}

/// The reason shown with a suggestion: which scans found it, and the numbers the filters looked at.
pub fn reason(c: &Candidate, m: &Metrics) -> String {
    let scans = c
        .hits
        .iter()
        .map(|(code, rank)| format!("{code} #{}", rank + 1))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{scans}; {}", facts(m, c.earn_days))
}

/// The numbers the filters looked at, in words.
pub(crate) fn facts(m: &Metrics, earn_days: Option<u32>) -> String {
    let sign = if m.change_pct > Decimal::ZERO {
        "+"
    } else {
        ""
    };
    let earnings = match earn_days {
        Some(d) => format!("earnings in {d} trading days"),
        None => "no earnings date known".to_string(),
    };
    format!(
        "closed USD {} ({sign}{}%); ATR {}% of price; {} traded a day; {earnings}",
        m.last_close.round_dp(2),
        m.change_pct,
        m.atr_pct,
        usd_size(m.avg_dollar_volume_usd),
    )
}

/// The numbers behind a suggestion, for the database.
pub(crate) fn json(m: &Metrics, earn_days: Option<u32>) -> serde_json::Value {
    let mut j = serde_json::to_value(m).unwrap_or_default();
    j["earnDays"] = earn_days.map_or(serde_json::json!(-1), |d| serde_json::json!(d));
    j
}

/// The day's list for one bot under `s`: the candidates the filters keep, best first, at most
/// `s.max_suggestions`, leaving out the symbols in `taken`; and every candidate left out by a filter, with why.
pub fn plan(
    candidates: &[Candidate],
    s: &Settings,
    taken: &BTreeSet<String>,
) -> (Vec<Pick>, Vec<(Symbol, String)>) {
    let mut kept: Vec<(&Candidate, &Metrics)> = Vec::new();
    let mut left = Vec::new();
    for c in candidates {
        if taken.contains(c.symbol.as_str()) {
            continue;
        }
        // Only the scans this environment runs count for it.
        let mine: Vec<(String, u32)> = c
            .hits
            .iter()
            .filter(|(code, _)| s.scan_codes.contains(code))
            .cloned()
            .collect();
        if mine.is_empty() {
            continue;
        }
        match dropped(c, s) {
            Some(why) => left.push((c.symbol.clone(), why)),
            None => {
                if let Ok(m) = &c.metrics {
                    kept.push((c, m));
                }
            }
        }
    }
    let order = |c: &Candidate| {
        let mine: Vec<&(String, u32)> = c
            .hits
            .iter()
            .filter(|(code, _)| s.scan_codes.contains(code))
            .collect();
        let best = mine.iter().map(|(_, r)| *r).min().unwrap_or(u32::MAX);
        (std::cmp::Reverse(mine.len()), best)
    };
    kept.sort_by(|(a, am), (b, bm)| {
        order(a)
            .cmp(&order(b))
            .then(bm.avg_dollar_volume_usd.cmp(&am.avg_dollar_volume_usd))
            .then(a.symbol.cmp(&b.symbol))
    });
    let picks = kept
        .into_iter()
        .take(s.max_suggestions as usize)
        .enumerate()
        .map(|(i, (c, m))| {
            let mine: Vec<(String, u32)> = c
                .hits
                .iter()
                .filter(|(code, _)| s.scan_codes.contains(code))
                .cloned()
                .collect();
            let shown = Candidate {
                hits: mine.clone(),
                ..c.clone()
            };
            let best = mine
                .iter()
                .min_by_key(|(_, r)| *r)
                .map(|(code, _)| code.clone())
                .unwrap_or_default();
            let mut j = json(m, c.earn_days);
            j["scans"] = serde_json::Value::Array(
                mine.iter()
                    .map(|(code, r)| serde_json::json!({ "code": code, "rank": r + 1 }))
                    .collect(),
            );
            Pick {
                symbol: c.symbol.clone(),
                instrument_id: c.instrument_id,
                scan_code: best,
                rank: i32::try_from(i + 1).unwrap_or(i32::MAX),
                metrics_json: j.to_string(),
                reason: reason(&shown, m),
            }
        })
        .collect();
    (picks, left)
}

/// The scans to run for these settings: each code once, in the order the environments list them, with the loosest
/// price filters any environment uses, so IBKR never leaves out a stock one of them wants.
pub fn requests(all: &[&Settings]) -> Vec<ScanRequest> {
    let mut out: Vec<ScanRequest> = Vec::new();
    for s in all {
        for code in &s.scan_codes {
            match out
                .iter_mut()
                .find(|r| &r.scan_code == code && r.location == s.location)
            {
                Some(r) => {
                    r.above_price = r.above_price.min(Some(s.min_price_usd));
                    r.below_price = r.below_price.max(Some(s.max_price_usd));
                }
                None => out.push(ScanRequest {
                    scan_code: code.clone(),
                    location: s.location.clone(),
                    rows: 50,
                    above_price: Some(s.min_price_usd),
                    below_price: Some(s.max_price_usd),
                    above_volume: None,
                    above_usd_volume: None,
                    below_usd_volume: None,
                }),
            }
        }
    }
    out
}

/// The (bot, symbol) pairs already approved or suggested on a day.
pub type Taken = Vec<(u128, String)>;

/// The scanner's side of the database, as `app_engine`: SQL Server through `store` in production
/// ([`crate::sink::StoreScan`]), memory in the tests. Errors are text, for the report.
pub trait ScanStore: Send + Sync {
    /// Marks last sessions' undecided suggestions EXPIRED.
    fn expire(&self) -> impl Future<Output = Result<u64, String>> + Send;
    /// The environment's scanner settings, `None` when Settings has none.
    fn settings(
        &self,
        env: &'static str,
    ) -> impl Future<Output = Result<Option<String>, String>> + Send;
    /// The environment's bots, and the (bot, symbol) pairs already approved or suggested on `day`.
    fn context(
        &self,
        env: &'static str,
        day: NaiveDate,
    ) -> impl Future<Output = Result<(Vec<u128>, Taken), String>> + Send;
    /// The instrument id of each listing found, in order, adding the new ones. `None` for one that the database can't
    /// tell apart from another stock with its symbol.
    fn instruments(
        &self,
        hits: &[ScanHit],
    ) -> impl Future<Output = Result<Vec<Option<u128>>, String>> + Send;
    /// Keeps a stock's daily bars.
    fn keep_daily(
        &self,
        instrument: u128,
        bars: &[DailyBar],
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// The earnings dates known for these stocks, from `from` on.
    fn releases(
        &self,
        instruments: &[u128],
        from: NaiveDate,
    ) -> impl Future<Output = Result<HashMap<u128, Vec<Release>>, String>> + Send;
    /// Writes one bot's suggestions for the day; how many were new.
    fn write(
        &self,
        env: &'static str,
        bot: u128,
        day: NaiveDate,
        picks: &[Pick],
    ) -> impl Future<Output = Result<u64, String>> + Send;
}

/// The instrument id of each listing found, in order. One without an id is left out of the day's list, which `errors`
/// says, and the others go on. `None` when the store couldn't be asked.
pub(crate) async fn instrument_ids<S: ScanStore>(
    store: &S,
    hits: &[ScanHit],
    errors: &mut Vec<String>,
) -> Option<Vec<Option<u128>>> {
    let ids = match store.instruments(hits).await {
        Ok(ids) if ids.len() == hits.len() => ids,
        Ok(_) => {
            errors.push("instruments: the store answered for the wrong number of stocks".into());
            return None;
        }
        Err(e) => {
            errors.push(format!("instruments: {e}"));
            return None;
        }
    };
    for (h, _) in hits.iter().zip(&ids).filter(|(_, id)| id.is_none()) {
        errors.push(format!(
            "{} left out: IBKR's contract for it isn't the one stored under that symbol",
            h.symbol
        ));
    }
    Some(ids)
}

/// An environment with a bot, as a list for it needs it.
pub(crate) struct Listing {
    pub env: &'static str,
    pub settings: Settings,
    pub bots: Vec<u128>,
    taken: Taken,
}

impl Listing {
    /// The stocks this bot already has approved or suggested.
    pub fn taken_by(&self, bot: u128) -> BTreeSet<String> {
        self.taken
            .iter()
            .filter(|(b, _)| *b == bot)
            .map(|(_, symbol)| symbol.clone())
            .collect()
    }
}

/// Those of `envs` that have a bot. One that can't be read, or whose settings are wrong, gets no list, and `errors`
/// says why.
pub(crate) async fn listings<S: ScanStore>(
    store: &S,
    envs: impl IntoIterator<Item = &'static str>,
    day: NaiveDate,
    errors: &mut Vec<String>,
) -> Vec<Listing> {
    let mut out = Vec::new();
    for env in envs {
        let (bots, taken) = match store.context(env, day).await {
            Ok(x) => x,
            Err(e) => {
                errors.push(format!("{env}: {e}"));
                continue;
            }
        };
        if bots.is_empty() {
            continue;
        }
        let settings = match store.settings(env).await {
            Ok(t) => Settings::from_json(t.as_deref()),
            Err(e) => Err(e),
        };
        match settings {
            Ok(settings) if settings.problems().is_empty() => out.push(Listing {
                env,
                settings,
                bots,
                taken,
            }),
            Ok(s) => errors.push(format!(
                "{env}: the scanner settings are wrong, so it has no list: {:?}",
                s.problems()
            )),
            Err(e) => errors.push(format!("{env}: {e}")),
        }
    }
    out
}

/// What one morning's scan did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub day: Option<NaiveDate>,
    pub expired: u64,
    /// Each scan code that failed, with why.
    pub failed_scans: Vec<(String, String)>,
    /// Distinct stocks the scans found.
    pub found: usize,
    /// The database couldn't be asked about the stocks found, so none could be suggested.
    pub unsaved: bool,
    /// Per environment and bot: suggestions written.
    pub written: BTreeMap<(&'static str, u128), u64>,
    /// Per environment: the stocks a filter left out, with why.
    pub dropped: BTreeMap<&'static str, Vec<(Symbol, String)>>,
    /// Database or data errors that didn't stop the scan.
    pub errors: Vec<String>,
}

impl Report {
    /// True when no scan ran at all, or the database didn't take what they found, so there is no list yet: it is
    /// tried again, and the alert's case.
    pub fn no_list(&self) -> bool {
        self.unsaved || (self.found == 0 && !self.failed_scans.is_empty())
    }

    /// One line for the log and the alert.
    pub fn summary(&self) -> String {
        let written: u64 = self.written.values().sum();
        let mut s = format!(
            "scanner {}: {} stocks found, {} suggestions written",
            self.day.map(|d| d.to_string()).unwrap_or_default(),
            self.found,
            written
        );
        if !self.failed_scans.is_empty() {
            let codes: Vec<&str> = self.failed_scans.iter().map(|(c, _)| c.as_str()).collect();
            s.push_str(&format!("; scans failed: {}", codes.join(", ")));
        }
        if self.unsaved {
            s.push_str("; the database didn't take them");
        }
        if !self.errors.is_empty() {
            s.push_str(&format!("; {} errors", self.errors.len()));
        }
        s
    }
}

/// The morning's scan for session `day` (Doc 5, 5.1: 8:30), for every environment with a bot.
pub async fn run<S, Src, H>(
    store: &S,
    source: &Src,
    history: &H,
    cal: &Calendar,
    day: NaiveDate,
) -> Report
where
    S: ScanStore,
    Src: ScannerSource,
    H: DailyHistory,
{
    let mut report = Report {
        day: Some(day),
        ..Report::default()
    };
    match store.expire().await {
        Ok(n) => report.expired = n,
        Err(e) => report.errors.push(format!("expiring: {e}")),
    }
    let envs = listings(store, ENVS, day, &mut report.errors).await;
    if envs.is_empty() {
        return report;
    }
    // The scans, once each.
    let all: Vec<&Settings> = envs.iter().map(|l| &l.settings).collect();
    let mut hits: Vec<ScanHit> = Vec::new();
    for r in requests(&all) {
        match source.scan(&r).await {
            Ok(h) => hits.extend(h),
            Err(e) => report
                .failed_scans
                .push((r.scan_code.clone(), e.to_string())),
        }
    }
    // One candidate per symbol, its scans in order.
    let mut order: Vec<ScanHit> = Vec::new();
    let mut by_symbol: BTreeMap<Symbol, Vec<(String, u32)>> = BTreeMap::new();
    for h in hits {
        let e = by_symbol.entry(h.symbol.clone()).or_default();
        if e.is_empty() {
            order.push(h.clone());
        }
        if !e.iter().any(|(c, _)| c == &h.scan_code) {
            e.push((h.scan_code.clone(), h.rank));
        }
    }
    report.found = order.len();
    if order.is_empty() {
        return report;
    }
    let Some(ids) = instrument_ids(store, &order, &mut report.errors).await else {
        report.unsaved = true;
        return report;
    };
    let known: Vec<u128> = ids.iter().copied().flatten().collect();
    let releases = match store.releases(&known, day).await {
        Ok(r) => r,
        Err(e) => {
            report.errors.push(format!("earnings dates: {e}"));
            HashMap::new()
        }
    };
    let mut candidates = Vec::with_capacity(known.len());
    for (h, id) in order.iter().zip(ids) {
        let Some(id) = id else { continue };
        let metrics = match history.daily_bars(&h.symbol, SESSIONS + 1).await {
            Ok(bars) => {
                if let Err(e) = store.keep_daily(id, &bars).await {
                    report
                        .errors
                        .push(format!("daily bars for {}: {e}", h.symbol));
                }
                metrics(&bars).ok_or_else(|| {
                    format!(
                        "only {} sessions of history, fewer than {MIN_SESSIONS}",
                        bars.len()
                    )
                })
            }
            Err(e) => Err(format!("no daily bars: {}", e.0)),
        };
        let earn_days = releases
            .get(&id)
            .and_then(|r| earnings::trading_days_to(cal, day, r));
        candidates.push(Candidate {
            symbol: h.symbol.clone(),
            instrument_id: id,
            hits: by_symbol.remove(&h.symbol).unwrap_or_default(),
            metrics,
            earn_days,
        });
    }
    for l in &envs {
        for bot in &l.bots {
            let (picks, left) = plan(&candidates, &l.settings, &l.taken_by(*bot));
            report.dropped.entry(l.env).or_insert(left);
            match store.write(l.env, *bot, day, &picks).await {
                Ok(n) => {
                    report.written.insert((l.env, *bot), n);
                }
                Err(e) => report
                    .errors
                    .push(format!("{}: writing the list: {e}", l.env)),
            }
        }
    }
    report
}
