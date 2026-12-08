//! The backend on the database, through the service's own login (`app_engine`).

use crate::backend::{
    ActionRecorded, ActionWrite, ApprovalWrite, Approved, ArmingWrite, Backend, BackendError,
    ChainCheck, Changed, Decided, Decision, EarningsChange, EarningsSnapshot, HaltRecord,
    HaltWrite, HoldingMarked, IdKind, Judge, LimitsSnapshot, LimitsWrite, ListChange, PriceBar,
    Promoted, PromotionParties, PromotionWrite, ReconSnapshot, Res, ShadowSnapshot, StockWrite,
    StoredDay, StoredSet, StoredTrade, SuggestionSnapshot, TelegramChat, TelegramStatus,
    TradeQuery, UniverseSnapshot, UserRecord, WrittenSet,
};
use crate::types::{
    Account, ActionKind, AuditEntry, BotRef, CorporateAction, EarningsDate, EarningsTiming, Env,
    Interval, Order, Scope, Stock, Suggestion, UniverseEntry, WatchItem, Watchlist,
};
use chrono::{DateTime, NaiveDate, Utc};
use store::{
    Pool, StoreError, activity, alerts, earnings, halts, journal, limits, promotion, recon,
    scanner, shadow, stocks, tables, views,
};
use uuid::Uuid;

pub struct SqlBackend {
    pool: Pool,
}

impl SqlBackend {
    pub fn new(pool: Pool) -> SqlBackend {
        SqlBackend { pool }
    }
}

/// A connection or a timeout is the database being away; anything SQL Server itself refused is a bug.
fn err(e: StoreError) -> BackendError {
    match e {
        StoreError::Db(ref d) if d.code().is_some() => BackendError::Failed(e.to_string()),
        StoreError::Db(_) | StoreError::Io(_) | StoreError::Timeout(_) => {
            BackendError::Unavailable(e.to_string())
        }
        _ => BackendError::Failed(e.to_string()),
    }
}

fn env_from_db(text: &str) -> Res<Env> {
    domain::Env::from_db(text)
        .map(Env::from_domain)
        .ok_or_else(|| {
            BackendError::Failed(format!("unknown environment {text:?} in the database"))
        })
}

fn stock_from(i: stocks::Instrument) -> Stock {
    Stock {
        instrument_id: Uuid::from_u128(i.instrument_id),
        symbol: i.symbol,
        exchange: i.exchange,
        currency: i.currency,
        name: i.name,
    }
}

fn entry_from(e: stocks::Entry) -> Res<UniverseEntry> {
    let scope = match e.scope.as_str() {
        "DAY" => Scope::Day,
        "STANDING" => Scope::Standing,
        other => {
            return Err(BackendError::Failed(format!(
                "unknown approval scope {other:?} in the database"
            )));
        }
    };
    Ok(UniverseEntry {
        entry_id: Uuid::from_u128(e.entry_id),
        env: env_from_db(&e.env)?,
        bot_id: Uuid::from_u128(e.bot_id),
        bot_name: e.bot_name,
        stock: stock_from(e.instrument),
        scope,
        trading_date: e.trading_date,
        can_monitor: e.can_monitor,
        can_trade: e.can_trade,
        approved_utc: e.approved_utc,
    })
}

fn account_from(a: views::Account) -> Res<Account> {
    Ok(Account {
        account_id: Uuid::from_u128(a.account_id),
        env: env_from_db(&a.env)?,
        name: a.name,
        base_currency: a.base_currency,
        broker_account_code: a.broker_account_code,
        starting_capital: a.starting_capital,
        status: a.status,
        created_utc: a.created_utc,
    })
}

fn suggestion_from(s: scanner::Suggestion) -> Res<Suggestion> {
    let metrics = s
        .metrics_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|e| BackendError::Failed(format!("a suggestion's MetricsJson: {e}")))?;
    Ok(Suggestion {
        suggestion_id: Uuid::from_u128(s.suggestion_id),
        env: env_from_db(&s.env)?,
        bot_id: Uuid::from_u128(s.bot_id),
        bot_name: s.bot_name,
        trading_date: s.trading_date,
        stock: stock_from(s.instrument),
        scan_code: s.scan_code,
        rank: s.rank,
        metrics,
        reason: s.reason,
        status: s.status,
        decided_utc: s.decided_utc,
        created_utc: s.created_utc,
        ai: s.ai.map(|a| crate::types::AiVerdict {
            verdict: if a.pick { "PICK" } else { "PASS" }.into(),
            rank: a.rank,
            reason: a.reason,
            decided_utc: a.decided_utc,
        }),
    })
}

fn earnings_from(e: earnings::Earnings) -> Res<EarningsDate> {
    Ok(EarningsDate {
        timing: EarningsTiming::from_db(&e.timing).ok_or_else(|| {
            BackendError::Failed(format!(
                "unknown earnings timing {:?} in the database",
                e.timing
            ))
        })?,
        stock: stock_from(e.instrument),
        date: e.date,
        source: e.source,
        retrieved_utc: e.retrieved_utc,
    })
}

fn entered_from(r: earnings::Entered) -> Res<EarningsChange> {
    Ok(match r {
        earnings::Entered::Done(e) => EarningsChange::Done(Box::new(earnings_from(*e)?)),
        earnings::Entered::NoSuchStock => EarningsChange::NoSuchStock,
        earnings::Entered::NoSuchDate => EarningsChange::NoSuchDate,
    })
}

fn action_from(a: earnings::CorporateAction) -> Res<CorporateAction> {
    Ok(CorporateAction {
        action_id: Uuid::from_u128(a.action_id),
        kind: ActionKind::from_db(&a.kind).ok_or_else(|| {
            BackendError::Failed(format!(
                "unknown corporate action {:?} in the database",
                a.kind
            ))
        })?,
        stock: stock_from(a.instrument),
        ex_date: a.ex_date,
        pay_date: a.pay_date,
        split_ratio: a.split_ratio.map(|d| d.normalize()),
        cash_per_share: a.cash_per_share.map(|d| d.normalize()),
        currency: a.currency,
        source: a.source,
        recorded_utc: a.recorded_utc,
    })
}

macro_rules! with_conn {
    ($self:ident, $c:ident => $body:expr) => {{
        let mut conn = $self.pool.get().await.map_err(|e| err(e.into()))?;
        let $c: &mut store::Client = &mut conn;
        $body.await.map_err(err)
    }};
}

impl Backend for SqlBackend {
    async fn user(&self) -> Res<Option<UserRecord>> {
        let u = with_conn!(self, c => tables::service_user(c))?;
        Ok(u.map(|u| UserRecord {
            username: u.username,
            password_hash: u.password_hash,
            pin_hash: u.pin_hash,
            pin_locked_until: u.pin_locked_until,
            db_now: u.db_now,
        }))
    }

    async fn sign_in_succeeded(&self, username: &str) -> Res<()> {
        with_conn!(self, c => tables::sign_in_succeeded(c, username))
    }

    async fn sign_in_failed(&self, username: Option<&str>, slowed: bool) -> Res<()> {
        match username {
            Some(u) => with_conn!(self, c => tables::sign_in_failed(c, u, slowed)),
            None => with_conn!(self, c => tables::sign_in_unknown(c, slowed)),
        }
    }

    async fn pin_wrong(
        &self,
        username: &str,
        lock_after: i32,
        lock_minutes: i32,
    ) -> Res<Option<DateTime<Utc>>> {
        with_conn!(self, c => tables::pin_wrong(c, username, lock_after, lock_minutes))
    }

    async fn pin_right(&self, username: &str) -> Res<()> {
        with_conn!(self, c => tables::pin_right(c, username))
    }

    async fn change_password(&self, username: &str, hash: &str) -> Res<()> {
        with_conn!(self, c => tables::change_password(c, username, hash))
    }

    async fn change_pin(&self, username: &str, hash: &str) -> Res<()> {
        with_conn!(self, c => tables::change_pin(c, username, hash))
    }

    async fn latest_reset(&self) -> Res<Option<i64>> {
        with_conn!(self, c => tables::latest_audit_seq(c, "USER_RESET"))
    }

    async fn accounts(&self, env: Env) -> Res<Vec<Account>> {
        let rows = with_conn!(self, c => views::accounts(c, env.domain().as_str()))?;
        rows.into_iter().map(account_from).collect()
    }

    async fn account(&self, env: Env, id: Uuid) -> Res<Option<Account>> {
        let row = with_conn!(self, c => views::account(c, env.domain().as_str(), id.as_u128()))?;
        row.map(account_from).transpose()
    }

    async fn order(&self, env: Env, id: Uuid) -> Res<Option<Order>> {
        let row = with_conn!(self, c => views::intent(c, env.domain().as_str(), id.as_u128()))?;
        row.map(|i| {
            Ok(Order {
                intent_id: Uuid::from_u128(i.intent_id),
                account_id: Uuid::from_u128(i.account_id),
                env: env_from_db(&i.env)?,
                symbol: i.symbol,
                purpose: i.purpose,
                side: i.side,
                qty: i.qty,
                order_type: i.order_type,
                limit_price: i.limit_price,
                stop_price: i.stop_price,
                time_in_force: i.time_in_force,
                reason: i.reason,
                created_utc: i.created_utc,
            })
        })
        .transpose()
    }

    async fn owner(&self, kind: IdKind, id: Uuid) -> Res<Option<Env>> {
        let k = match kind {
            IdKind::Account => views::Kind::Account,
            IdKind::Intent => views::Kind::Intent,
            IdKind::Bot => views::Kind::Bot,
            IdKind::UniverseEntry => views::Kind::UniverseEntry,
            IdKind::Suggestion => views::Kind::Suggestion,
        };
        let env = with_conn!(self, c => views::owner(c, k, id.as_u128()))?;
        env.as_deref().map(env_from_db).transpose()
    }

    async fn audit_page(&self, before: Option<i64>, limit: i64) -> Res<Vec<AuditEntry>> {
        let rows = with_conn!(self, c => views::audit_page(c, before, limit))?;
        rows.into_iter()
            .map(|r| {
                Ok(AuditEntry {
                    seq: r.seq,
                    audit_id: Uuid::from_u128(r.audit_id),
                    occurred_utc: r.occurred_utc,
                    actor: r.actor,
                    action: r.action,
                    env: r.env.as_deref().map(env_from_db).transpose()?,
                    entity_type: r.entity_type,
                    entity_id: r.entity_id.map(Uuid::from_u128),
                    details: r.details_json,
                    row_hash: ops::audit::hex(&r.row_hash),
                })
            })
            .collect()
    }

    async fn limits(&self, env: Env) -> Res<LimitsSnapshot> {
        let snap = with_conn!(self, c => limits::snapshot(c, env.domain().as_str()))?;
        let sets = snap
            .sets
            .into_iter()
            .map(|s| {
                Ok(StoredSet {
                    seq: s.seq,
                    limit_set_id: Uuid::from_u128(s.limit_set_id),
                    account_id: Uuid::from_u128(s.account_id),
                    env: env_from_db(&s.env)?,
                    limits: s.limits,
                    effective_from_utc: s.effective_from_utc,
                    created_utc: s.created_utc,
                    created_by: s.created_by,
                    reason: s.reason,
                })
            })
            .collect::<Res<Vec<_>>>()?;
        Ok(LimitsSnapshot {
            db_now: snap.db_now,
            sets,
        })
    }

    async fn save_limits(&self, w: &LimitsWrite) -> Res<Option<Vec<WrittenSet>>> {
        let details = serde_json::Value::Object(w.details.clone()).to_string();
        let change = limits::Change {
            username: &w.username,
            account_id: w.account_id.as_u128(),
            env: w.env.domain().as_str(),
            expected_effective: w.expected_effective,
            expected_latest: w.expected_latest,
            now: w.now.as_ref(),
            later: w.later.as_ref(),
            reason: w.reason.as_deref(),
            details_json: &details,
        };
        let saved = with_conn!(self, c => limits::save(c, &change))?;
        Ok(saved.map(|rows| {
            rows.into_iter()
                .map(|r| WrittenSet {
                    seq: r.seq,
                    limit_set_id: Uuid::from_u128(r.limit_set_id),
                    effective_from_utc: r.effective_from_utc,
                    created_utc: r.created_utc,
                    waits: r.waits,
                })
                .collect()
        }))
    }

    async fn backup_reading(&self, database: &str) -> Res<store::backups::Reading> {
        with_conn!(self, c => store::backups::monitor(c, database))
    }

    async fn audit_check(&self) -> Res<ChainCheck> {
        let (first_bad, rows_checked, last_hash) = with_conn!(self, c => tables::audit_check(c))?;
        Ok(ChainCheck {
            first_bad,
            rows_checked,
            last_hash,
        })
    }

    async fn open_trades(&self, env: Env) -> Res<Vec<crate::types::OpenTrade>> {
        let rows = with_conn!(self, c => activity::open_trades(c, env.domain().as_str()))?;
        Ok(rows
            .into_iter()
            .map(|t| crate::types::OpenTrade {
                trade_id: Uuid::from_u128(t.trade_id),
                account_name: t.account_name,
                bot_name: t.bot_name,
                symbol: t.symbol,
                currency: t.currency,
                opened_utc: t.opened_utc,
                qty: t.qty,
                avg_entry_price: t.avg_entry_price,
                entry_reason: t.entry_reason,
                stop: t.stop,
                target: t.target,
            })
            .collect())
    }

    async fn assignments(
        &self,
        env: Env,
        since: DateTime<Utc>,
    ) -> Res<Vec<crate::types::StockAssignment>> {
        let rows = with_conn!(self, c => activity::assignments(c, env.domain().as_str(), since))?;
        Ok(rows
            .into_iter()
            .map(|a| crate::types::StockAssignment {
                symbol: a.symbol,
                strategy: a.strategy,
                version: a.version.and_then(|v| u32::try_from(v).ok()),
                confidence: a.confidence,
                explanation: a.explanation,
                at_utc: a.at,
            })
            .collect())
    }

    async fn trades(&self, env: Env, q: &TradeQuery) -> Res<Vec<StoredTrade>> {
        let rows = with_conn!(self, c => journal::trades(c, env.domain().as_str(), q))?;
        rows.into_iter()
            .map(|t| {
                Ok(StoredTrade {
                    trade_id: Uuid::from_u128(t.trade_id),
                    account_id: Uuid::from_u128(t.account_id),
                    account_name: t.account_name,
                    env: env_from_db(&t.env)?,
                    bot_name: t.bot_name,
                    symbol: t.symbol,
                    currency: t.currency,
                    strategy: t.strategy,
                    strategy_version: t.strategy_version,
                    regime: t.regime,
                    opened_utc: t.opened_utc,
                    closed_utc: t.closed_utc,
                    max_qty: t.max_qty,
                    avg_entry_price: t.avg_entry_price,
                    avg_exit_price: t.avg_exit_price,
                    gross_pnl: t.gross_pnl,
                    fees: t.fees,
                    net_pnl: t.net_pnl,
                    trading_pnl_cad: t.trading_pnl_cad,
                    fx_rate_at_close: t.fx_rate_at_close,
                    holding_minutes: t.holding_minutes,
                    held_overnight: t.held_overnight,
                    entry_reason: t.entry_reason,
                    exit_reason: t.exit_reason,
                    exit_note: t.exit_note,
                    mae_pct: t.mae_pct,
                    mfe_pct: t.mfe_pct,
                })
            })
            .collect()
    }

    async fn days(
        &self,
        env: Env,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
    ) -> Res<Vec<StoredDay>> {
        let rows = with_conn!(self, c => journal::days(c, env.domain().as_str(), from, to))?;
        rows.into_iter()
            .map(|d| {
                Ok(StoredDay {
                    account_id: Uuid::from_u128(d.account_id),
                    account_name: d.account_name,
                    env: env_from_db(&d.env)?,
                    as_of: d.as_of,
                    equity_cad: d.equity_cad,
                    realized_trading_pnl_cad: d.realized_trading_pnl_cad,
                    unrealized_pnl_cad: d.unrealized_pnl_cad,
                    fx_pnl_cad: d.fx_pnl_cad,
                    fees_cad: d.fees_cad,
                    high_water_mark_cad: d.high_water_mark_cad,
                    drawdown_pct: d.drawdown_pct,
                    open_positions: d.open_positions,
                    trades_closed: d.trades_closed,
                })
            })
            .collect()
    }

    async fn search_stocks(&self, q: &str, limit: i64) -> Res<Vec<Stock>> {
        let rows = with_conn!(self, c => stocks::search(c, q, limit))?;
        Ok(rows.into_iter().map(stock_from).collect())
    }

    async fn listings(&self, symbol: &str) -> Res<Vec<Stock>> {
        let rows = with_conn!(self, c => stocks::listings(c, symbol))?;
        Ok(rows.into_iter().map(stock_from).collect())
    }

    async fn add_stock(&self, w: &StockWrite) -> Res<Option<Stock>> {
        let n = stocks::NewInstrument {
            username: &w.username,
            symbol: &w.symbol,
            exchange: &w.exchange,
            currency: &w.currency,
            name: w.name.as_deref(),
        };
        let row = with_conn!(self, c => stocks::add_instrument(c, &n))?;
        Ok(row.map(stock_from))
    }

    async fn watchlists(&self) -> Res<Vec<Watchlist>> {
        let rows = with_conn!(self, c => stocks::watchlists(c))?;
        Ok(rows
            .into_iter()
            .map(|w| Watchlist {
                watchlist_id: Uuid::from_u128(w.watchlist_id),
                name: w.name,
                created_utc: w.created_utc,
                items: w
                    .items
                    .into_iter()
                    .map(|i| WatchItem {
                        stock: stock_from(i.instrument),
                        added_utc: i.added_utc,
                    })
                    .collect(),
            })
            .collect())
    }

    async fn create_watchlist(&self, username: &str, name: &str) -> Res<Option<Uuid>> {
        let id = with_conn!(self, c => stocks::create_watchlist(c, username, name))?;
        Ok(id.map(Uuid::from_u128))
    }

    async fn rename_watchlist(&self, username: &str, list: Uuid, name: &str) -> Res<ListChange> {
        with_conn!(self, c => stocks::rename_watchlist(c, username, list.as_u128(), name))
    }

    async fn add_to_watchlist(
        &self,
        username: &str,
        list: Uuid,
        instrument: Uuid,
    ) -> Res<ListChange> {
        with_conn!(self, c => stocks::add_to_watchlist(c, username, list.as_u128(), instrument.as_u128()))
    }

    async fn remove_from_watchlist(
        &self,
        username: &str,
        list: Uuid,
        instrument: Uuid,
    ) -> Res<ListChange> {
        with_conn!(self, c => stocks::remove_from_watchlist(c, username, list.as_u128(), instrument.as_u128()))
    }

    async fn universe(&self, env: Env, date: Option<NaiveDate>) -> Res<UniverseSnapshot> {
        let u = with_conn!(self, c => stocks::universe(c, env.domain().as_str(), date))?;
        Ok(UniverseSnapshot {
            date: u.day,
            today: u.today,
            bots: u
                .bots
                .into_iter()
                .map(|b| BotRef {
                    bot_id: Uuid::from_u128(b.bot_id),
                    name: b.name,
                    status: b.status,
                })
                .collect(),
            entries: u
                .entries
                .into_iter()
                .map(entry_from)
                .collect::<Res<Vec<_>>>()?,
        })
    }

    async fn approve(&self, a: &ApprovalWrite) -> Res<Approved> {
        let w = stocks::Approval {
            username: &a.username,
            env: a.env.domain().as_str(),
            bot_id: a.bot_id.as_u128(),
            instrument_id: a.instrument_id.as_u128(),
            day: a.day,
            can_monitor: a.can_monitor,
            can_trade: a.can_trade,
        };
        Ok(match with_conn!(self, c => stocks::approve(c, &w))? {
            stocks::Approved::Done(e) => Approved::Done(Box::new(entry_from(*e)?)),
            stocks::Approved::Already => Approved::Already,
            stocks::Approved::NoSuchBot => Approved::NoSuchBot,
            stocks::Approved::NoSuchStock => Approved::NoSuchStock,
            stocks::Approved::PastDay => Approved::PastDay,
            stocks::Approved::Full(cap) => Approved::Full(cap),
        })
    }

    async fn set_permissions(
        &self,
        username: &str,
        env: Env,
        entry: Uuid,
        can_monitor: bool,
        can_trade: bool,
    ) -> Res<Changed> {
        let e = with_conn!(self, c => stocks::set_permissions(
            c, username, env.domain().as_str(), entry.as_u128(), can_monitor, can_trade))?;
        Ok(match e {
            stocks::Changed::Done(e) => Changed::Done(Box::new(entry_from(*e)?)),
            stocks::Changed::NoSuchEntry => Changed::NoSuchEntry,
            stocks::Changed::Full(cap) => Changed::Full(cap),
        })
    }

    async fn revoke(&self, username: &str, env: Env, entry: Uuid) -> Res<bool> {
        with_conn!(self, c => stocks::revoke(c, username, env.domain().as_str(), entry.as_u128()))
    }

    async fn bars(
        &self,
        instrument: Uuid,
        interval: Interval,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        limit: i64,
    ) -> Res<Vec<PriceBar>> {
        let i = match interval {
            Interval::FiveSeconds => stocks::Interval::FiveSeconds,
            Interval::OneMinute => stocks::Interval::OneMinute,
            Interval::OneDay => stocks::Interval::OneDay,
        };
        let rows =
            with_conn!(self, c => stocks::bars(c, instrument.as_u128(), i, from, to, limit))?;
        Ok(rows
            .into_iter()
            .map(|b| PriceBar {
                start_utc: b.start_utc,
                open: b.open,
                high: b.high,
                low: b.low,
                close: b.close,
                volume: b.volume,
                label: b.label,
            })
            .collect())
    }

    async fn shadow(&self, env: Env, to: Option<NaiveDate>) -> Res<ShadowSnapshot> {
        let today = crate::calibration::today(Utc::now());
        let to = to.unwrap_or(today);
        let (_, start, end) = crate::calibration::week(to);
        let scope = env.domain().as_str();
        let rows = with_conn!(self, c => shadow::compared(c, scope, start, end))?;
        let acks_ms = with_conn!(self, c => shadow::ack_ms(c, scope, start, end))?;
        let fill = |f: shadow::Filled| sim::calibration::Fill {
            first_fill_ms: f.first_fill_utc.timestamp_millis(),
            qty: f.qty,
            avg_price: f.avg_price,
        };
        let samples = rows
            .into_iter()
            .map(|r| {
                let predicted = match r.predicted {
                    Some((f, name)) => {
                        let basis = sim::calibration::basis_of(&name).ok_or_else(|| {
                            BackendError::Failed(format!(
                                "shadow row of intent {} has the basis {name:?}, which the live simulator doesn't have",
                                Uuid::from_u128(r.intent)
                            ))
                        })?;
                        Some((fill(f), basis))
                    }
                    None => None,
                };
                Ok(sim::calibration::Sample {
                    version: r.version,
                    buy: r.buy,
                    predicted,
                    actual: r.actual.map(fill),
                })
            })
            .collect::<Res<Vec<_>>>()?;
        Ok(ShadowSnapshot {
            to,
            today,
            samples,
            acks_ms,
        })
    }

    async fn pick_outcomes(&self, env: Env, days: u32) -> Res<crate::backend::OutcomeSnapshot> {
        let to = with_conn!(self, c => scanner::today(c))?;
        let from = to - chrono::Duration::days(i64::from(days.max(1)) - 1);
        let rows = with_conn!(self, c => scanner::ai_outcomes(c, env.domain().as_str(), from, to))?;
        Ok(crate::backend::OutcomeSnapshot {
            from,
            to,
            rows: rows
                .into_iter()
                .map(|o| crate::backend::StoredOutcome {
                    trading_date: o.trading_date,
                    symbol: o.symbol,
                    pick: o.pick,
                    rank: o.rank,
                    status: o.status,
                    open: o.open,
                    close: o.close,
                })
                .collect(),
        })
    }

    async fn suggestions(&self, env: Env, date: Option<NaiveDate>) -> Res<SuggestionSnapshot> {
        let (day, today, list) =
            with_conn!(self, c => scanner::suggestions(c, env.domain().as_str(), date))?;
        let (count, cap) = with_conn!(self, c => scanner::universe_size(c, Some(day)))?;
        Ok(SuggestionSnapshot {
            date: day,
            today,
            suggestions: list
                .into_iter()
                .map(suggestion_from)
                .collect::<Res<Vec<_>>>()?,
            universe_count: count,
            universe_cap: cap,
        })
    }

    async fn decide(&self, d: &Decision) -> Res<Decided> {
        let env = d.env.domain().as_str();
        let id = d.suggestion_id.as_u128();
        let r = match d.approve {
            Some((standing, can_monitor, can_trade)) => {
                with_conn!(self, c => scanner::approve_suggestion(
                c, &d.username, env, id, standing, can_monitor, can_trade))?
            }
            None => with_conn!(self, c => scanner::reject_suggestion(c, &d.username, env, id))?,
        };
        Ok(match r {
            scanner::Decided::Approved(e) => Decided::Approved(Box::new(entry_from(*e)?)),
            scanner::Decided::Rejected => Decided::Rejected,
            scanner::Decided::NoSuchSuggestion => Decided::NoSuchSuggestion,
            scanner::Decided::NotPending(s) => Decided::NotPending(s),
            scanner::Decided::PastDay => Decided::PastDay,
            scanner::Decided::Already => Decided::Already,
            scanner::Decided::Full(cap) => Decided::Full(cap),
        })
    }

    async fn earnings(
        &self,
        from: Option<NaiveDate>,
        instrument: Option<Uuid>,
    ) -> Res<EarningsSnapshot> {
        let from = from.unwrap_or_else(|| crate::review::session_date(Utc::now()));
        let ids = instrument.map(|i| vec![i.as_u128()]);
        let rows = with_conn!(self, c => earnings::upcoming(c, from, ids.as_deref()))?;
        let fetches = with_conn!(self, c => earnings::fetches(c, 1))?;
        Ok(EarningsSnapshot {
            from,
            dates: rows
                .into_iter()
                .map(earnings_from)
                .collect::<Res<Vec<_>>>()?,
            last_fetch: fetches.first().copied(),
        })
    }

    async fn enter_earnings(
        &self,
        username: &str,
        instrument: Uuid,
        date: NaiveDate,
        timing: EarningsTiming,
    ) -> Res<EarningsChange> {
        if date < crate::review::session_date(Utc::now()) {
            return Ok(EarningsChange::PastDay);
        }
        let r = with_conn!(self, c => earnings::enter(
            c, username, instrument.as_u128(), date, timing.db_name()))?;
        entered_from(r)
    }

    async fn withdraw_earnings(
        &self,
        username: &str,
        instrument: Uuid,
        date: NaiveDate,
    ) -> Res<EarningsChange> {
        let r = with_conn!(self, c => earnings::withdraw(c, username, instrument.as_u128(), date))?;
        entered_from(r)
    }

    async fn corporate_actions(&self, from: Option<NaiveDate>) -> Res<Vec<CorporateAction>> {
        let rows = with_conn!(self, c => earnings::actions(c, from))?;
        rows.into_iter().map(action_from).collect()
    }

    async fn record_action(&self, w: &ActionWrite) -> Res<ActionRecorded> {
        let a = earnings::NewAction {
            username: &w.username,
            instrument_id: w.instrument_id.as_u128(),
            kind: w.kind.db_name(),
            ex_date: w.ex_date,
            pay_date: w.pay_date,
            split_ratio: w.split_ratio,
            cash_per_share: w.cash_per_share,
            currency: w.currency.as_deref(),
        };
        Ok(
            match with_conn!(self, c => earnings::record_action(c, &a))? {
                earnings::Recorded::Done(a) => ActionRecorded::Done(Box::new(action_from(*a)?)),
                earnings::Recorded::Already => ActionRecorded::Already,
                earnings::Recorded::NoSuchStock => ActionRecorded::NoSuchStock,
            },
        )
    }

    async fn settings_part(&self, scope: &str, path: &str) -> Res<Option<String>> {
        with_conn!(self, c => scanner::settings_part(c, scope, path))
    }

    async fn save_settings_part(
        &self,
        username: &str,
        scope: &str,
        path: &str,
        json: &str,
        action: &str,
    ) -> Res<()> {
        with_conn!(self, c => scanner::save_settings_part(c, username, scope, path, json, action))
    }

    async fn latest_pin_set(&self) -> Res<Option<i64>> {
        with_conn!(self, c => tables::latest_audit_seq(c, "PIN_SET"))
    }

    async fn secret_changed(&self, username: &str, name: &str, stored: bool) -> Res<()> {
        with_conn!(self, c => alerts::secret_changed(c, username, name, stored))
    }

    async fn save_alert(&self, a: &notify::Alert) -> Res<()> {
        let row = alert_row(a);
        with_conn!(self, c => alerts::save_alert(c, &row))
    }

    async fn acknowledge_alert(&self, id: Uuid, at: DateTime<Utc>) -> Res<()> {
        with_conn!(self, c => alerts::acknowledge_alert(c, id.as_u128(), at))
    }

    async fn recent_alerts(&self, limit: i64) -> Res<Vec<notify::Alert>> {
        let rows = with_conn!(self, c => alerts::recent_alerts(c, limit))?;
        rows.into_iter().map(alert_from).collect()
    }

    async fn alert_telegram(&self, id: Uuid, status: TelegramStatus) -> Res<()> {
        with_conn!(self, c => halts::alert_telegram(c, id.as_u128(), status.db_name()))
    }

    async fn halts(&self) -> Res<Vec<HaltRecord>> {
        let rows = with_conn!(self, c => halts::latest_halts(c))?;
        rows.into_iter()
            .map(|r| {
                let bad = |what: &str| BackendError::Failed(format!("ops.vTradingHalt has {what}"));
                Ok(HaltRecord {
                    scope: ops::halts::Scope::from_db(&r.scope)
                        .ok_or_else(|| bad("an unknown scope"))?,
                    action: ops::halts::Action::from_db(&r.action)
                        .ok_or_else(|| bad("an unknown action"))?,
                    actor: ops::audit::Actor::from_db(&r.actor)
                        .ok_or_else(|| bad("an unknown actor"))?,
                    reason: r.reason,
                    at: r.created_utc,
                })
            })
            .collect()
    }

    async fn record_halt(&self, w: &HaltWrite) -> Res<DateTime<Utc>> {
        let row = halts::HaltWrite {
            scope: w.scope.db_name().into(),
            action: w.action.db_name().into(),
            actor: w.actor.db_name().into(),
            reason: w.reason.clone(),
            details_json: w.details().to_string(),
        };
        with_conn!(self, c => halts::record_halt(c, &row))
    }

    async fn record_arming(&self, w: &ArmingWrite) -> Res<()> {
        let details = w.details().to_string();
        with_conn!(self, c => halts::record_arming(c, w.actor.db_name(), w.action(), &details))
    }

    async fn telegram_chat(&self) -> Res<Option<TelegramChat>> {
        let row = with_conn!(self, c => halts::telegram_chat(c))?;
        Ok(row.map(|r| TelegramChat {
            chat_id: r.chat_id,
            name: r.name,
            connected_utc: r.connected_utc,
        }))
    }

    async fn set_telegram_chat(&self, username: &str, chat: Option<&TelegramChat>) -> Res<()> {
        let row = chat.map(|ch| halts::ChatRow {
            chat_id: ch.chat_id,
            name: ch.name.clone(),
            connected_utc: ch.connected_utc,
        });
        with_conn!(self, c => halts::set_telegram_chat(c, username, row.as_ref()))
    }

    async fn reconciliation(&self, env: Env, checks: i64) -> Res<Option<ReconSnapshot>> {
        let mut conn = self.pool.get().await.map_err(|e| err(e.into()))?;
        let c: &mut store::Client = &mut conn;
        let db = env.domain().as_str();
        let Some(account) = recon::screen_account(c, db).await.map_err(err)? else {
            return Ok(None);
        };
        let id = account.account_id;
        Ok(Some(ReconSnapshot {
            runs: recon::recent_runs(c, id, db, checks).await.map_err(err)?,
            open: recon::open_diffs(c, id, db).await.map_err(err)?,
            holdings: recon::holdings(c, id).await.map_err(err)?,
            account,
        }))
    }

    async fn resolve_difference(
        &self,
        env: Env,
        diff: Uuid,
        resolution: &str,
        username: &str,
    ) -> Res<bool> {
        with_conn!(self, c => recon::resolve(c, env.domain().as_str(), diff.as_u128(), resolution, username))
    }

    async fn mark_holding(
        &self,
        env: Env,
        symbol: &str,
        qty: rust_decimal::Decimal,
        note: Option<&str>,
        username: &str,
    ) -> Res<HoldingMarked> {
        let mut conn = self.pool.get().await.map_err(|e| err(e.into()))?;
        let c: &mut store::Client = &mut conn;
        let db = env.domain().as_str();
        let Some(account) = recon::screen_account(c, db).await.map_err(err)? else {
            return Ok(HoldingMarked::NoAccount);
        };
        let done = recon::mark_holding(c, account.account_id, db, symbol, qty, note, username)
            .await
            .map_err(err)?;
        Ok(if done {
            HoldingMarked::Done
        } else {
            HoldingMarked::NoStock
        })
    }

    async fn recon_action(
        &self,
        env: Env,
        action: &'static str,
        username: &str,
        symbol: Option<&str>,
    ) -> Res<()> {
        let details = crate::backend::recon_details(username, symbol).to_string();
        with_conn!(self, c => recon::audit_action(c, env.domain().as_str(), action, &details))
    }

    async fn hold_cleared(&self, env: Env, username: &str, hold: &str) -> Res<()> {
        let details = crate::backend::hold_details(username, hold).to_string();
        with_conn!(self, c => recon::audit_hold(c, env.domain().as_str(), &details))
    }

    async fn promotion_parties(&self, from: Env) -> Res<PromotionParties> {
        let Some(to) = crate::backend::next_env(from) else {
            return Ok(PromotionParties::default());
        };
        let mut conn = self.pool.get().await.map_err(|e| err(e.into()))?;
        let c: &mut store::Client = &mut conn;
        Ok(PromotionParties {
            bots: promotion::bots(c, from.domain().as_str())
                .await
                .map_err(err)?,
            target_accounts: promotion::accounts(c, to.domain().as_str())
                .await
                .map_err(err)?,
            target_bots: promotion::bots(c, to.domain().as_str())
                .await
                .map_err(err)?,
        })
    }

    async fn promotion_facts(&self, from: Env, bot: Uuid, account: Uuid) -> Res<promotion::Facts> {
        with_conn!(self, c => promotion::facts(c, from.domain().as_str(), bot.as_u128(), account.as_u128()))
    }

    async fn promote(&self, w: &PromotionWrite, judge: Judge<'_>) -> Res<Promoted> {
        let mut conn = self.pool.get().await.map_err(|e| err(e.into()))?;
        let c: &mut store::Client = &mut conn;
        let r = promote_in_tx(c, w, judge).await;
        // Whatever happened, the connection goes back to the pool with no transaction open.
        let ended = match &r {
            Ok(Promoted::Done { .. }) => promotion::commit(c).await,
            _ => promotion::rollback(c).await,
        };
        match (r, ended) {
            (Ok(Promoted::Done { .. }), Err(e)) => Err(err(e)),
            (r, _) => r,
        }
    }
}

async fn promote_in_tx(
    c: &mut store::Client,
    w: &PromotionWrite,
    judge: Judge<'_>,
) -> Res<Promoted> {
    match promotion::begin(c).await {
        Ok(()) => {}
        Err(e) if e.code() == Some(promotion::ANOTHER_PROMOTION) => return Ok(Promoted::Busy),
        Err(e) => return Err(err(e)),
    }
    let from = w.from.domain().as_str();
    let facts = promotion::facts(c, from, w.bot_id.as_u128(), w.account_id.as_u128())
        .await
        .map_err(err)?;
    let Some(gate_json) = judge(&facts) else {
        return Ok(Promoted::Blocked(Box::new(facts)));
    };
    let n = promotion::NewPromotion {
        from_bot: w.bot_id.as_u128(),
        from_env: from,
        to_env: w.to.domain().as_str(),
        to_account: w.to_account_id.as_u128(),
        bot_name: &w.bot_name,
        gate_json: &gate_json,
        decided_by: &w.username,
        note: w.note.as_deref(),
    };
    match promotion::write(c, &n).await {
        Ok(d) => Ok(Promoted::Done {
            bot_id: Uuid::from_u128(d.bot_id),
            promotion_id: Uuid::from_u128(d.promotion_id),
            assignments: d.assignments,
            universe_entries: d.universe_entries,
        }),
        Err(e) => match e.code() {
            Some(promotion::ALREADY_PROMOTED) => Ok(Promoted::AlreadyPromoted),
            Some(promotion::NO_TARGET_ACCOUNT) => Ok(Promoted::NoTargetAccount),
            Some(promotion::NO_SOURCE_BOT) => Ok(Promoted::NoSourceBot),
            // The row's own count (CK_Promotion_NoOpenDiffs) or the trigger's (V003).
            Some(promotion::OPEN_DIFFERENCE) => Ok(Promoted::OpenDifference),
            Some(547) if e.to_string().contains("CK_Promotion_NoOpenDiffs") => {
                Ok(Promoted::OpenDifference)
            }
            _ => Err(err(e)),
        },
    }
}

fn severity_to_db(s: ops::alerts::Severity) -> &'static str {
    match s {
        ops::alerts::Severity::Info => "INFO",
        ops::alerts::Severity::Warning => "WARN",
        ops::alerts::Severity::Critical => "CRITICAL",
    }
}

fn health_env_to_db(e: ops::health::Env) -> &'static str {
    match e {
        ops::health::Env::Virtual => "VIRTUAL",
        ops::health::Env::Paper => "PAPER",
        ops::health::Env::Live => "LIVE",
    }
}

fn alert_row(a: &notify::Alert) -> alerts::AlertRow {
    alerts::AlertRow {
        alert_id: a.id.as_u128(),
        severity: severity_to_db(a.severity).into(),
        category: a.category().into(),
        env: a.env.map(|e| health_env_to_db(e).into()),
        message: a.message.clone(),
        dedup_key: Some(a.key.clone()),
        created_utc: a.raised_utc,
        acknowledged_utc: a.acknowledged_utc,
    }
}

fn alert_from(r: alerts::AlertRow) -> Res<notify::Alert> {
    let severity = match r.severity.as_str() {
        "INFO" => ops::alerts::Severity::Info,
        "WARN" => ops::alerts::Severity::Warning,
        "CRITICAL" => ops::alerts::Severity::Critical,
        other => {
            return Err(BackendError::Failed(format!(
                "unknown alert severity {other:?} in the database"
            )));
        }
    };
    let env = match r.env.as_deref() {
        None => None,
        Some(text) => Some(match env_from_db(text)? {
            Env::Virtual => ops::health::Env::Virtual,
            Env::Paper => ops::health::Env::Paper,
            Env::Live => ops::health::Env::Live,
        }),
    };
    let key = r.dedup_key.unwrap_or(r.category);
    Ok(notify::Alert {
        id: Uuid::from_u128(r.alert_id),
        kind: notify::kind_of(&key),
        key,
        severity,
        env,
        message: r.message,
        raised_utc: r.created_utc,
        cleared_utc: None,
        acknowledged_utc: r.acknowledged_utc,
        earlier: false,
    })
}
