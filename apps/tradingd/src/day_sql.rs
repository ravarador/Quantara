//! The Virtual day's side of SQL Server ([`crate::day::DayStore`]), through `store` as `app_engine`, with the
//! scanner's, the earnings job's and the market data hub's own stores beside it on the same pool.

use crate::day::BookError;
use crate::day::{DayStore, ENV, History, VOLUME_SESSIONS, Watched, previous_session};
use ai::budget::{BudgetPolicy, month_bounds};
use calendar::Calendar;
use calendar::earnings::Release;
use chrono::{DateTime, Duration as Span, NaiveDate, Utc};
use domain::{Bar, PriceLabel, Symbol};
use engine::universe::{ActionKind, Approval, CorporateAction};
use marketdata::earnings::EarningsStore;
use marketdata::hub::GapKey;
use marketdata::scanner::{Pick, ScanStore, Taken};
use marketdata::{Batch, Sink, SinkError, StoreScan, StoreSink};
use ports::{DailyBar, ScanHit};
use risk::Limits;
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use store::stocks::Interval;

/// Where each of the market's funds ([`engine::regime::FUNDS`]) is listed.
const FUND_LISTINGS: [&str; 2] = ["ARCA", "NASDAQ"];

/// SQL Server's error numbers for a duplicate key.
pub(crate) const DUPLICATE: [u32; 2] = [2627, 2601];

pub struct SqlDayStore {
    pool: store::Pool,
    scan: StoreScan,
    sink: StoreSink,
    /// Whose approvals, limits and events this store reads and writes: Virtual's, or Paper's for the Paper day
    /// ([`crate::paper_sql::SqlPaperStore`]).
    env: &'static str,
}

impl SqlDayStore {
    pub fn new(pool: store::Pool) -> SqlDayStore {
        SqlDayStore {
            scan: StoreScan::new(pool.clone()),
            sink: StoreSink::new(pool.clone()),
            pool,
            env: ENV,
        }
    }

    /// The same reads for the Paper day.
    pub fn paper(pool: store::Pool) -> SqlDayStore {
        SqlDayStore::broker(pool, crate::paper::ENV)
    }

    /// The reads of a broker environment's day: `PAPER` or `LIVE`.
    pub fn broker(pool: store::Pool, env: &'static str) -> SqlDayStore {
        SqlDayStore {
            env,
            ..SqlDayStore::new(pool)
        }
    }

    async fn conn(&self) -> Result<store::Pooled<'_>, String> {
        self.pool.get().await.map_err(|e| e.to_string())
    }
}

pub(crate) fn text(e: store::StoreError) -> String {
    e.to_string()
}

/// The limits in effect for `account` in a snapshot: its newest row whose time has come.
pub fn effective(s: &store::limits::Snapshot, account: u128) -> Option<Limits> {
    s.sets
        .iter()
        .filter(|l| l.account_id == account && l.effective_from_utc <= s.db_now)
        .max_by_key(|l| (l.effective_from_utc, l.seq))
        .map(|l| l.limits.clone())
}

/// An approval as the engine holds it, from `trd.UniverseEntry`.
pub fn approval_of(e: &store::stocks::Entry) -> Option<Watched> {
    if e.instrument.currency != "USD" {
        return None;
    }
    let symbol = Symbol::new(&e.instrument.symbol).ok()?;
    Some(Watched {
        approval: Approval {
            symbol,
            day: if e.scope == "DAY" {
                e.trading_date
            } else {
                None
            },
            can_monitor: e.can_monitor,
            can_trade: e.can_trade,
        },
        instrument_id: e.instrument.instrument_id,
    })
}

/// A corporate action as the engine holds it; a dividend without a pay date, or not in USD, is left out.
pub fn action_of(a: &store::earnings::CorporateAction) -> Option<CorporateAction> {
    let symbol = Symbol::new(&a.instrument.symbol).ok()?;
    let kind = match a.kind.as_str() {
        "SPLIT" => ActionKind::Split {
            ratio: a.split_ratio?,
        },
        "DIVIDEND" if a.currency.as_deref().is_none_or(|c| c == "USD") => ActionKind::Dividend {
            cash_per_share: a.cash_per_share?,
            pay_date: a.pay_date?,
        },
        _ => return None,
    };
    Some(CorporateAction {
        id: a.action_id,
        symbol,
        ex_date: a.ex_date,
        kind,
    })
}

/// Each session's 1-minute volumes from its open, until the first missing minute, oldest session first: at most
/// [`VOLUME_SESSIONS`] of them. Bars outside regular hours don't count: a stock watched from before the open has
/// pre-market bars, and they must not hide the session that follows them.
pub fn volumes_of(cal: &Calendar, bars: &[store::stocks::Bar]) -> Vec<Vec<Decimal>> {
    let mut by_day: BTreeMap<NaiveDate, Vec<&store::stocks::Bar>> = BTreeMap::new();
    for b in bars {
        by_day
            .entry(cal.exchange_date(b.start_utc))
            .or_default()
            .push(b);
    }
    let mut out = Vec::new();
    for (date, mut day) in by_day {
        let Some((open, close)) = cal
            .day(date)
            .ok()
            .and_then(|d| d.session())
            .map(|s| (s.open, s.close))
        else {
            continue;
        };
        day.retain(|b| b.start_utc >= open && b.start_utc < close);
        day.sort_by_key(|b| b.start_utc);
        let mut v = Vec::new();
        for b in day {
            if b.start_utc != open + Span::minutes(v.len() as i64) {
                break;
            }
            v.push(b.volume);
        }
        if !v.is_empty() {
            out.push(v);
        }
    }
    let n = out.len().saturating_sub(VOLUME_SESSIONS);
    out.split_off(n)
}

/// The most 1-minute bars one day can have, from 4:00 AM to 8:00 PM New York time: what the history's read allows
/// for each session, so that bars outside regular hours never push a session's own minutes out of it.
pub const MINUTES_A_DAY_KEPT: i64 = 16 * 60;

/// The sessions among the last [`VOLUME_SESSIONS`] before `before` that `bars` doesn't cover minute by minute from
/// the open to the close, each as its open and close, oldest first.
pub fn minutes_missing(
    cal: &Calendar,
    before: NaiveDate,
    bars: &[store::stocks::Bar],
) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    let mut have: BTreeMap<NaiveDate, BTreeSet<DateTime<Utc>>> = BTreeMap::new();
    for b in bars {
        have.entry(cal.exchange_date(b.start_utc))
            .or_default()
            .insert(b.start_utc);
    }
    let mut out = Vec::new();
    let mut date = before;
    for _ in 0..VOLUME_SESSIONS {
        let Some(d) = previous_session(cal, date) else {
            break;
        };
        date = d;
        let Some(s) = cal.day(d).ok().and_then(|x| x.session().cloned()) else {
            continue;
        };
        let wanted = (s.close - s.open).num_minutes();
        let there = have.get(&d);
        let whole =
            (0..wanted).all(|m| there.is_some_and(|t| t.contains(&(s.open + Span::minutes(m)))));
        if !whole {
            out.push((s.open, s.close));
        }
    }
    out.reverse();
    out
}

impl DayStore for SqlDayStore {
    async fn setup(&self, now: DateTime<Utc>) -> Result<Option<crate::day::Setup>, String> {
        let mut c = self.conn().await?;
        let Some(a) = store::accounts::virtual_account(&mut c)
            .await
            .map_err(text)?
        else {
            return Ok(None);
        };
        let snapshot = store::limits::snapshot(&mut c, ENV).await.map_err(text)?;
        let limits = effective(&snapshot, a.account_id)
            .unwrap_or_else(|| Limits::virtual_defaults(a.starting_cad));
        let budget = match store::ai::budget_policy(&mut c, now).await.map_err(text)? {
            Some((cap, a1, a2)) => BudgetPolicy::new(cap, a1, a2).map_err(|e| format!("{e:?}"))?,
            None => BudgetPolicy::default(),
        };
        let (from, to) = month_bounds(now);
        let spent = store::ai::spent_between(&mut c, from, to)
            .await
            .map_err(text)?;
        Ok(Some(crate::day::Setup {
            account_id: a.account_id,
            bot_id: a.bot_id,
            starting_cad: a.starting_cad,
            limits,
            budget,
            spent_this_month_usd: spent,
        }))
    }

    async fn universe(&self, bot: u128, day: NaiveDate) -> Result<Vec<Watched>, String> {
        let mut c = self.conn().await?;
        let u = store::stocks::universe(&mut c, self.env, Some(day))
            .await
            .map_err(text)?;
        Ok(u.entries
            .iter()
            .filter(|e| e.bot_id == bot)
            .filter_map(approval_of)
            .collect())
    }

    async fn held(&self, account: u128, bot: u128) -> Result<BTreeMap<Symbol, u128>, String> {
        let mut c = self.conn().await?;
        let rows = store::book::held(&mut c, account, bot)
            .await
            .map_err(text)?;
        rows.into_iter()
            .map(|(s, id)| Ok((Symbol::new(&s).map_err(|e| format!("{s}: {e}"))?, id)))
            .collect()
    }

    async fn outcomes_missing(
        &self,
        from: NaiveDate,
        before: NaiveDate,
    ) -> Result<Vec<(u128, Symbol)>, String> {
        let mut c = self.conn().await?;
        let rows = store::scanner::ai_outcomes_missing(&mut c, from, before)
            .await
            .map_err(text)?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, s)| Some((id, Symbol::new(&s).ok()?)))
            .collect())
    }

    async fn candidates(
        &self,
        bot: u128,
        day: NaiveDate,
    ) -> Result<crate::picks::PickList, String> {
        let mut c = self.conn().await?;
        crate::picks::read(&mut c, self.env, bot, day).await
    }

    async fn apply_verdict(
        &self,
        bot: u128,
        v: &engine::picks::Verdict,
    ) -> Result<store::scanner::AiApplied, String> {
        let mut c = self.conn().await?;
        crate::picks::apply(&mut c, self.env, bot, v).await
    }

    async fn limits(&self, account: u128) -> Result<Option<Limits>, String> {
        let mut c = self.conn().await?;
        let s = store::limits::snapshot(&mut c, self.env)
            .await
            .map_err(text)?;
        Ok(effective(&s, account))
    }

    async fn sim_model(&self) -> Result<sim::model::Model, String> {
        let mut c = self.conn().await?;
        store::simulator::model(&mut c).await.map_err(text)
    }

    async fn earnings(
        &self,
        instruments: &[u128],
        from: NaiveDate,
    ) -> Result<BTreeMap<u128, Vec<Release>>, String> {
        if instruments.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut c = self.conn().await?;
        let rows = store::earnings::upcoming(&mut c, from, Some(instruments))
            .await
            .map_err(text)?;
        Ok(marketdata::earnings::releases_of(&rows)
            .into_iter()
            .collect())
    }

    async fn actions(&self, from: NaiveDate) -> Result<Vec<CorporateAction>, String> {
        let mut c = self.conn().await?;
        let rows = store::earnings::actions(&mut c, Some(from))
            .await
            .map_err(text)?;
        Ok(rows.iter().filter_map(action_of).collect())
    }

    async fn market_funds(&self) -> Result<Vec<(Symbol, u128)>, String> {
        let found: Vec<store::scanner::Found<'_>> = engine::regime::FUNDS
            .into_iter()
            .zip(FUND_LISTINGS)
            .map(|(symbol, primary_exchange)| store::scanner::Found {
                symbol,
                primary_exchange,
                con_id: None,
            })
            .collect();
        let mut c = self.conn().await?;
        let rows = store::scanner::ensure_instruments(&mut c, &found, "market")
            .await
            .map_err(text)?;
        found
            .iter()
            .zip(rows)
            .map(|(f, row)| {
                let i = row.ok_or(format!(
                    "{} is stored, but not as an active stock",
                    f.symbol
                ))?;
                let symbol = Symbol::new(&i.symbol).map_err(|e| e.to_string())?;
                Ok((symbol, i.instrument_id))
            })
            .collect()
    }

    async fn history(
        &self,
        symbol: &Symbol,
        instrument: u128,
        before: NaiveDate,
        sessions: u32,
    ) -> Result<History, String> {
        let cal = Calendar::nyse();
        let mut c = self.conn().await?;
        let end = before.and_hms_opt(0, 0, 0).expect("midnight").and_utc();
        let daily = store::stocks::bars(
            &mut c,
            instrument,
            Interval::OneDay,
            end - Span::days(i64::from(sessions) * 2 + 30),
            end,
            i64::from(sessions),
        )
        .await
        .map_err(text)?;
        let daily = daily
            .into_iter()
            .map(|b| {
                let date = b.start_utc.date_naive();
                let start = cal
                    .day(date)
                    .ok()
                    .and_then(|d| d.session().map(|s| s.open))
                    .unwrap_or(b.start_utc);
                (
                    date,
                    Bar {
                        symbol: symbol.clone(),
                        start,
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
        // The minutes of the last sessions before the day, from the first of them.
        let mut first = before;
        for _ in 0..VOLUME_SESSIONS {
            match previous_session(&cal, first) {
                Some(d) => first = d,
                None => break,
            }
        }
        let from = first.and_hms_opt(0, 0, 0).expect("midnight").and_utc();
        let minutes = store::stocks::bars(
            &mut c,
            instrument,
            Interval::OneMinute,
            from,
            end,
            // Room for the minutes outside regular hours too: a stock watched live has them.
            (VOLUME_SESSIONS as i64) * MINUTES_A_DAY_KEPT,
        )
        .await
        .map_err(text)?;
        Ok(History {
            daily,
            volumes: volumes_of(&cal, &minutes),
            minutes_missing: minutes_missing(&cal, before, &minutes),
        })
    }

    async fn keep_minute_bars(&self, instrument: u128, bars: &[Bar]) -> Result<u64, String> {
        let rows: Vec<store::md::BarRow> = bars
            .iter()
            .map(|b| marketdata::sink::row(instrument, b))
            .collect();
        let mut c = self.conn().await?;
        store::md::insert_bars_1m(&mut c, &rows, store::md::Source::IbkrHist)
            .await
            .map_err(text)
    }

    async fn keep_daily_bars(&self, instrument: u128, bars: &[DailyBar]) -> Result<(), String> {
        let rows: Vec<store::scanner::DailyRow> = bars
            .iter()
            .filter(|b| b.is_consistent())
            .map(|b| store::scanner::DailyRow {
                date: b.date,
                open: b.open,
                high: b.high,
                low: b.low,
                close: b.close,
                volume: b.volume,
            })
            .collect();
        let mut c = self.conn().await?;
        store::scanner::insert_daily(&mut c, instrument, &rows)
            .await
            .map(|_| ())
            .map_err(text)
    }

    async fn save_call(&self, row: &store::ai::CallRow) -> Result<(), String> {
        let mut c = self.conn().await?;
        match store::ai::save_call(&mut c, row).await {
            Ok(()) => Ok(()),
            // Saved already, by a try whose answer was lost.
            Err(e) if e.code().is_some_and(|n| DUPLICATE.contains(&n)) => Ok(()),
            Err(e) => Err(text(e)),
        }
    }

    async fn record_event(&self, event: &str, details: &str) -> Result<(), String> {
        let mut c = self.conn().await?;
        store::tables::record_event(&mut c, event, Some(self.env), Some(details))
            .await
            .map_err(text)
    }

    async fn list_strategies(&self) -> Result<u64, String> {
        let listed: Vec<store::strategies::Listed> = strategy::catalogue()
            .iter()
            .map(|i| store::strategies::Listed {
                code: i.code.to_string(),
                version: i32::try_from(i.version).unwrap_or(i32::MAX),
                horizon: i.horizon_db(),
                description: i.description.to_string(),
                envelope_json: i.envelope_json(),
                default_params_json: i.default_params.to_string(),
                code_hash: i.code_hash,
            })
            .collect();
        let mut c = self.conn().await?;
        let changed = store::strategies::list(&mut c, &listed)
            .await
            .map_err(text)?;
        if !changed.is_empty() {
            tracing::warn!(
                event = "STRATEGY_CODE_CHANGED",
                strategies = changed.join(", "),
                "the database lists these strategy versions with other code: the change should have come with a new version"
            );
        }
        store::strategies::file_trades(&mut c, &strategy::ENTRY_REASONS)
            .await
            .map_err(text)
    }

    async fn balances(
        &self,
        account: u128,
        since: NaiveDate,
    ) -> Result<store::balances::Saved, String> {
        let mut c = self.conn().await?;
        store::balances::load(&mut c, account, since)
            .await
            .map_err(text)
    }

    async fn load_book(&self, account: u128) -> Result<store::book::Saved, String> {
        let mut c = self.conn().await?;
        store::book::load(&mut c, account).await.map_err(text)
    }

    async fn begin_book(&self, account: u128, at: DateTime<Utc>) -> Result<bool, String> {
        let mut c = self.conn().await?;
        store::book::begin_run(&mut c, account, at)
            .await
            .map_err(text)
    }

    async fn end_orders(&self, account: u128, at: DateTime<Utc>) -> Result<u64, String> {
        let mut c = self.conn().await?;
        store::book::end_orders(&mut c, account, at)
            .await
            .map_err(text)
    }

    async fn save_book(
        &self,
        account: u128,
        bot: u128,
        step: &store::book::Step,
    ) -> Result<(), BookError> {
        let mut c = self.conn().await.map_err(BookError::Away)?;
        store::book::save(&mut c, account, bot, step)
            .await
            .map_err(|e| match e.code() {
                // A deadlock victim or a lock timeout: the next try can go through.
                Some(1205 | 1222) | None => BookError::Away(text(e)),
                Some(_) => BookError::Refused(text(e)),
            })
    }

    async fn save_audit(&self, row: &crate::day::AuditRow) -> Result<(), BookError> {
        let mut c = self.conn().await.map_err(BookError::Away)?;
        store::tables::append_engine_audit(
            &mut c,
            row.actor,
            &row.action,
            row.env,
            row.entity.as_ref().map(|(k, id)| (k.as_str(), *id)),
            &row.details_json,
        )
        .await
        .map(|_| ())
        .map_err(|e| match e.code() {
            Some(1205 | 1222) | None => BookError::Away(text(e)),
            Some(_) => BookError::Refused(text(e)),
        })
    }

    async fn bot_status(&self, bot: u128, status: &str) -> Result<(), String> {
        let mut c = self.conn().await?;
        store::accounts::set_bot_status(&mut c, bot, status)
            .await
            .map(|_| ())
            .map_err(text)
    }
}

impl ScanStore for SqlDayStore {
    fn expire(&self) -> impl Future<Output = Result<u64, String>> + Send {
        self.scan.expire()
    }
    fn settings(
        &self,
        env: &'static str,
    ) -> impl Future<Output = Result<Option<String>, String>> + Send {
        self.scan.settings(env)
    }
    fn context(
        &self,
        env: &'static str,
        day: NaiveDate,
    ) -> impl Future<Output = Result<(Vec<u128>, Taken), String>> + Send {
        self.scan.context(env, day)
    }
    fn instruments(
        &self,
        hits: &[ScanHit],
    ) -> impl Future<Output = Result<Vec<Option<u128>>, String>> + Send {
        self.scan.instruments(hits)
    }
    fn keep_daily(
        &self,
        instrument: u128,
        bars: &[DailyBar],
    ) -> impl Future<Output = Result<(), String>> + Send {
        ScanStore::keep_daily(&self.scan, instrument, bars)
    }
    fn releases(
        &self,
        instruments: &[u128],
        from: NaiveDate,
    ) -> impl Future<Output = Result<HashMap<u128, Vec<Release>>, String>> + Send {
        self.scan.releases(instruments, from)
    }
    fn write(
        &self,
        env: &'static str,
        bot: u128,
        day: NaiveDate,
        picks: &[Pick],
    ) -> impl Future<Output = Result<u64, String>> + Send {
        ScanStore::write(&self.scan, env, bot, day, picks)
    }
}

impl EarningsStore for SqlDayStore {
    fn known(&self) -> impl Future<Output = Result<Vec<(String, u128)>, String>> + Send {
        self.scan.known()
    }
    fn keep(
        &self,
        rows: &[(u128, NaiveDate)],
    ) -> impl Future<Output = Result<(u64, u64), String>> + Send {
        self.scan.keep(rows)
    }
    fn failed(&self, why: &str) -> impl Future<Output = Result<(), String>> + Send {
        self.scan.failed(why)
    }
    fn fetches(&self) -> impl Future<Output = Result<Vec<(DateTime<Utc>, bool)>, String>> + Send {
        self.scan.fetches()
    }
}

impl Sink for SqlDayStore {
    fn write(&self, batch: &Batch) -> impl Future<Output = Result<(), SinkError>> + Send {
        Sink::write(&self.sink, batch)
    }
    fn backfilled(
        &self,
        key: GapKey,
        bars: &[Bar],
    ) -> impl Future<Output = Result<(), SinkError>> + Send {
        self.sink.backfilled(key, bars)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(start: DateTime<Utc>, volume: i64) -> store::stocks::Bar {
        store::stocks::Bar {
            start_utc: start,
            open: Decimal::ONE,
            high: Decimal::ONE,
            low: Decimal::ONE,
            close: Decimal::ONE,
            volume: Decimal::from(volume),
            label: "LIVE".into(),
        }
    }

    /// Bars before the open and after the close, as a stock watched live from the early morning has them, hide
    /// neither the session's volumes nor that its minutes are all there.
    #[test]
    fn bars_outside_regular_hours_dont_hide_a_session() {
        let cal = Calendar::nyse();
        let date = NaiveDate::from_ymd_opt(2026, 12, 4).unwrap();
        let s = cal.day(date).unwrap().session().unwrap().clone();
        let n = (s.close - s.open).num_minutes();
        let mut bars: Vec<store::stocks::Bar> = (0..n)
            .map(|m| bar(s.open + Span::minutes(m), 100 + m))
            .collect();
        bars.push(bar(s.open - Span::minutes(15), 7));
        bars.push(bar(s.open - Span::minutes(1), 8));
        bars.push(bar(s.close, 9));
        bars.push(bar(s.close + Span::minutes(30), 9));
        let v = volumes_of(&cal, &bars);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].len(), n as usize);
        assert_eq!(v[0][0], Decimal::from(100));
        let next = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        let missing = minutes_missing(&cal, next, &bars);
        assert_eq!(missing.len(), VOLUME_SESSIONS - 1);
        assert!(!missing.contains(&(s.open, s.close)));
        // With only the pre-market bars the session has no volumes and is wanted.
        let v = volumes_of(&cal, &bars[n as usize..]);
        assert!(v.is_empty());
        assert_eq!(
            minutes_missing(&cal, next, &bars[n as usize..]).len(),
            VOLUME_SESSIONS
        );
    }
}
