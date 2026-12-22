//! The Paper and Live days' side of SQL Server ([`crate::paper::PaperStore`]), through `store` as `app_engine`.

use crate::book::SqlJournal;
use crate::broker_log::order_id_saver;
use crate::day::{AuditRow, BookError, ENGINE_VERSION, History, Reads, Setup, Watched};
use crate::day_sql::{DUPLICATE, SqlDayStore, effective, text};
use crate::paper::{DayEnv, Loaded, Marked, PaperStore};
use ai::budget::{BudgetPolicy, month_bounds};
use broker_ibkr::adapter::SaveOrderId;
use calendar::earnings::Release;
use chrono::{DateTime, NaiveDate, Utc};
use domain::Symbol;
use engine::universe::CorporateAction;
use ports::DailyBar;
use risk::Limits;
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use std::future::Future;
use store::book as rows;
use store::broker_order::Session;

pub struct SqlPaperStore<E: DayEnv = domain::Paper> {
    pool: store::Pool,
    /// The reads both days make, on this environment's rows.
    reads: SqlDayStore,
    /// For the order numbers' own connection ([`order_id_saver`]).
    database: store::Settings,
    /// IBKR's code for the Paper account and the order session's client id, from tradingd.toml.
    account_code: String,
    client_id: i32,
    env: std::marker::PhantomData<E>,
}

impl SqlPaperStore<domain::Paper> {
    pub fn new(
        pool: store::Pool,
        database: store::Settings,
        account_code: String,
        client_id: i32,
    ) -> SqlPaperStore<domain::Paper> {
        SqlPaperStore::on(pool, database, account_code, client_id)
    }
}

impl SqlPaperStore<domain::Live> {
    /// The Live day's (Stage 5, B80).
    pub fn live(
        pool: store::Pool,
        database: store::Settings,
        account_code: String,
        client_id: i32,
    ) -> SqlPaperStore<domain::Live> {
        SqlPaperStore::on(pool, database, account_code, client_id)
    }
}

impl<E: DayEnv> SqlPaperStore<E> {
    fn on(
        pool: store::Pool,
        database: store::Settings,
        account_code: String,
        client_id: i32,
    ) -> SqlPaperStore<E> {
        SqlPaperStore {
            reads: SqlDayStore::broker(pool.clone(), E::DB),
            pool,
            database,
            account_code,
            client_id,
            env: std::marker::PhantomData,
        }
    }

    async fn conn(&self) -> Result<store::Pooled<'_>, String> {
        self.pool.get().await.map_err(|e| e.to_string())
    }
}

/// A deadlock victim, a lock timeout or a lost connection can go through at the next try; anything else is the
/// database refusing the row itself.
fn book_error(e: store::StoreError) -> BookError {
    match e.code() {
        Some(1205 | 1222) | None => BookError::Away(text(e)),
        Some(_) => BookError::Refused(text(e)),
    }
}

impl<E: DayEnv> Reads for SqlPaperStore<E> {
    fn universe(
        &self,
        bot: u128,
        day: NaiveDate,
    ) -> impl Future<Output = Result<Vec<Watched>, String>> + Send {
        Reads::universe(&self.reads, bot, day)
    }
    fn held(
        &self,
        account: u128,
        bot: u128,
    ) -> impl Future<Output = Result<BTreeMap<Symbol, u128>, String>> + Send {
        Reads::held(&self.reads, account, bot)
    }
    fn limits(&self, account: u128) -> impl Future<Output = Result<Option<Limits>, String>> + Send {
        Reads::limits(&self.reads, account)
    }
    fn candidates(
        &self,
        bot: u128,
        day: NaiveDate,
    ) -> impl Future<Output = Result<crate::picks::PickList, String>> + Send {
        Reads::candidates(&self.reads, bot, day)
    }
    fn apply_verdict(
        &self,
        bot: u128,
        v: &engine::picks::Verdict,
    ) -> impl Future<Output = Result<store::scanner::AiApplied, String>> + Send {
        Reads::apply_verdict(&self.reads, bot, v)
    }
    fn sim_model(&self) -> impl Future<Output = Result<sim::model::Model, String>> + Send {
        Reads::sim_model(&self.reads)
    }
    fn earnings(
        &self,
        instruments: &[u128],
        from: NaiveDate,
    ) -> impl Future<Output = Result<BTreeMap<u128, Vec<Release>>, String>> + Send {
        Reads::earnings(&self.reads, instruments, from)
    }
    fn actions(
        &self,
        from: NaiveDate,
    ) -> impl Future<Output = Result<Vec<CorporateAction>, String>> + Send {
        Reads::actions(&self.reads, from)
    }
    fn market_funds(&self) -> impl Future<Output = Result<Vec<(Symbol, u128)>, String>> + Send {
        Reads::market_funds(&self.reads)
    }
    fn history(
        &self,
        symbol: &Symbol,
        instrument: u128,
        before: NaiveDate,
        sessions: u32,
    ) -> impl Future<Output = Result<History, String>> + Send {
        Reads::history(&self.reads, symbol, instrument, before, sessions)
    }
    fn keep_daily_bars(
        &self,
        instrument: u128,
        bars: &[DailyBar],
    ) -> impl Future<Output = Result<(), String>> + Send {
        Reads::keep_daily_bars(&self.reads, instrument, bars)
    }
    fn keep_minute_bars(
        &self,
        instrument: u128,
        bars: &[domain::Bar],
    ) -> impl Future<Output = Result<u64, String>> + Send {
        Reads::keep_minute_bars(&self.reads, instrument, bars)
    }
}

/// The shares marked as yours in the account, by symbol.
async fn yours(c: &mut store::Client, account: u128) -> Result<BTreeMap<String, Decimal>, String> {
    Ok(store::recon::holdings(c, account)
        .await
        .map_err(text)?
        .into_iter()
        .map(|h| (h.symbol, h.qty))
        .collect())
}

impl<E: DayEnv> PaperStore<E> for SqlPaperStore<E> {
    type Journal = SqlJournal;

    async fn setup(&self, now: DateTime<Utc>) -> Result<Option<Setup>, String> {
        let mut c = self.conn().await?;
        let Some(a) = store::accounts::broker_account(&mut c, E::ACCOUNTS, &self.account_code)
            .await
            .map_err(text)?
        else {
            return Ok(None);
        };
        let snapshot = store::limits::snapshot(&mut c, E::DB).await.map_err(text)?;
        // A broker account is made with its limits. Without any in effect it doesn't trade on a guess.
        let limits = effective(&snapshot, a.account_id).ok_or_else(|| {
            format!(
                "the {} account {} has no limits in effect",
                E::NAME,
                self.account_code
            )
        })?;
        let budget = match store::ai::budget_policy(&mut c, now).await.map_err(text)? {
            Some((cap, a1, a2)) => BudgetPolicy::new(cap, a1, a2).map_err(|e| format!("{e:?}"))?,
            None => BudgetPolicy::default(),
        };
        let (from, to) = month_bounds(now);
        let spent = store::ai::spent_between(&mut c, from, to)
            .await
            .map_err(text)?;
        Ok(Some(Setup {
            account_id: a.account_id,
            bot_id: a.bot_id,
            // The account stores no capital: its equity is IBKR's.
            starting_cad: Decimal::ZERO,
            limits,
            budget,
            spent_this_month_usd: spent,
        }))
    }

    async fn load(&self, account: u128) -> Result<Loaded, String> {
        let mut c = self.conn().await?;
        let saved = rows::load_in(&mut c, E::ROWS, account)
            .await
            .map_err(text)?;
        let open = rows::open_orders(&mut c, E::ROWS, account)
            .await
            .map_err(text)?;
        let numbers = store::broker_order::before(&mut c, &self.session())
            .await
            .map_err(text)?;
        let diffs = store::recon::open_diffs(&mut c, account, E::DB)
            .await
            .map_err(text)?;
        let yours = yours(&mut c, account).await?;
        Ok(Loaded {
            saved,
            open,
            numbers,
            diffs,
            yours,
        })
    }

    async fn marked(&self, account: u128) -> Result<Marked, String> {
        let mut c = self.conn().await?;
        let diffs = store::recon::open_diffs(&mut c, account, E::DB)
            .await
            .map_err(text)?;
        let yours = yours(&mut c, account).await?;
        Ok(Marked { diffs, yours })
    }

    async fn cash_plan(&self) -> Result<Decimal, String> {
        let mut c = self.conn().await?;
        store::cash_plan::usd_amount(&mut c, E::DB)
            .await
            .map_err(text)
    }

    fn journal(&self, account: u128, bot: u128) -> SqlJournal {
        SqlJournal {
            pool: self.pool.clone(),
            env: E::ROWS,
            account,
            bot,
            engine_version: ENGINE_VERSION.to_string(),
        }
    }

    fn order_ids(&self) -> SaveOrderId {
        order_id_saver(self.database.clone(), self.session())
    }

    async fn save_book(
        &self,
        account: u128,
        bot: u128,
        step: &rows::Step,
    ) -> Result<(), BookError> {
        let mut c = self.conn().await.map_err(BookError::Away)?;
        rows::save_in(&mut c, E::ROWS, account, bot, step)
            .await
            .map_err(book_error)
    }

    async fn save_run(&self, run: &store::recon::RunRow) -> Result<(), BookError> {
        let mut c = self.conn().await.map_err(BookError::Away)?;
        store::recon::save_run(&mut c, run)
            .await
            .map_err(book_error)
    }

    async fn save_shadow(&self, row: &store::shadow::ShadowRow) -> Result<(), BookError> {
        let mut c = self.conn().await.map_err(BookError::Away)?;
        store::shadow::save(&mut c, row).await.map_err(book_error)
    }

    async fn save_audit(&self, row: &AuditRow) -> Result<(), BookError> {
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
        .map_err(book_error)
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
        store::tables::record_event(&mut c, event, Some(E::DB), Some(details))
            .await
            .map_err(text)
    }

    async fn bot_status(&self, bot: u128, status: &str) -> Result<(), String> {
        let mut c = self.conn().await?;
        store::accounts::set_bot_status(&mut c, bot, status)
            .await
            .map(|_| ())
            .map_err(text)
    }

    async fn day_starts(&self, account: u128) -> Result<Vec<DateTime<Utc>>, String> {
        let mut c = self.conn().await?;
        let id = crate::day::uuid(account);
        store::tables::event_times(&mut c, &E::ev("DAY_STARTED"), E::DB, &id)
            .await
            .map_err(text)
    }
}

impl<E: DayEnv> SqlPaperStore<E> {
    fn session(&self) -> Session {
        Session {
            env: E::ROWS,
            account_code: self.account_code.clone(),
            client_id: self.client_id,
        }
    }
}
