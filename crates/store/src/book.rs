//! The Virtual account's books (Doc 3; Stage 5, B54 part 2): what the engine decided, sent, filled and holds, saved
//! as the day runs so the Trades and Journal pages have something to show.
//!
//! The engine's day hands over one [`Step`] at a time: everything one of its steps added, saved in one transaction,
//! so the database never holds half a fill. Every row has an id made from the run and the engine's own number for
//! it, and a row that is already there is left alone: saving a step again after a lost answer changes nothing.
//!
//! At a start the engine takes the account back from these rows: [`load`] reads what it needs to do the account's
//! history again, and the notes of its own that it saved with each step (`trd.EngineState`, V002). When it can't,
//! the account begins again, and [`begin_run`] says so in the books with RESET rows.

use crate::{Client, StoreError};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use rust_decimal::Decimal;
use tiberius::{Row, Uuid};

pub const ENV: &str = "VIRTUAL";

/// Whose books: the statements below are written for Virtual, and [`Env::sql`] makes them another account's.
/// Live's are written as Paper's are: the broker's fills, in the Live account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Env {
    Virtual,
    Paper,
    Live,
}

impl Env {
    pub fn name(self) -> &'static str {
        match self {
            Env::Virtual => "VIRTUAL",
            Env::Paper => "PAPER",
            Env::Live => "LIVE",
        }
    }

    /// A fill's source, and the simulator's version for a Virtual fill (CK_Execution_Source): `model`, or
    /// [`SIM_MODEL`] when none is given. A broker's fills have none.
    fn fills_from(self, model: Option<&str>) -> (&'static str, Option<&str>) {
        match self {
            Env::Virtual => ("SIMULATED", Some(model.unwrap_or(SIM_MODEL))),
            Env::Paper | Env::Live => ("BROKER", None),
        }
    }

    /// The statement for this environment. The name comes from the two above and nowhere else.
    fn sql(self, statement: &str) -> String {
        statement.replace("'VIRTUAL'", &format!("'{}'", self.name()))
    }
}
/// `trd.Execution.SimModelVersion` for the fills of the built-in simulator, on its default settings
/// ([`sim::model::DEFAULT_VERSION`]).
pub const SIM_MODEL: &str = sim::model::DEFAULT_VERSION;

/// `trd.RiskDecision`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Risk {
    pub id: u128,
    pub symbol: String,
    pub is_entry: bool,
    pub requested: Decimal,
    /// The approved quantity; `None` for a refusal, which then names its rule.
    pub approved: Option<Decimal>,
    pub failed_rule: Option<String>,
    pub checks_json: String,
    pub engine_version: String,
    pub at: DateTime<Utc>,
}

/// `trd.OrderIntent`. Its risk decision has the same id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent {
    pub id: u128,
    pub symbol: String,
    pub purpose: &'static str,
    pub side: &'static str,
    pub qty: Decimal,
    pub order_type: &'static str,
    pub limit: Option<Decimal>,
    pub stop: Option<Decimal>,
    pub tif: &'static str,
    /// `ref.Strategy`'s code and version, when the strategy is listed there.
    pub strategy: Option<(String, i32)>,
    /// A bracket's take-profit and stop name their entry (`ParentIntentId`).
    pub parent: Option<u128>,
    pub at: DateTime<Utc>,
}

/// `trd.OrderEvent`, and through it the order's row in `trd.OrderState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderEvent {
    pub id: u128,
    pub intent: u128,
    pub event_type: &'static str,
    /// SIMULATED for what the simulator said, SYSTEM for the engine's own step.
    pub source: &'static str,
    pub filled: Decimal,
    pub remaining: Decimal,
    pub avg_fill_price: Option<Decimal>,
    pub message: Option<String>,
    pub at: DateTime<Utc>,
}

/// `trd.Execution` with its `trd.Commission`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Execution {
    pub id: u128,
    /// Unique in Virtual for good, so it carries the run.
    pub exec_ref: String,
    pub intent: u128,
    pub symbol: String,
    pub side: &'static str,
    pub qty: Decimal,
    pub price: Decimal,
    pub commission: Decimal,
    /// CAD for one USD at the fill (`UsdCadRate`, V002).
    pub usd_cad: Decimal,
    pub at: DateTime<Utc>,
}

/// `trd.FxConversion`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fx {
    pub id: u128,
    pub from: &'static str,
    pub to: &'static str,
    pub from_amount: Decimal,
    pub to_amount: Decimal,
    pub rate: Decimal,
    pub rate_source: &'static str,
    pub fee: Decimal,
    pub fee_currency: &'static str,
    pub reason: &'static str,
    pub intent: Option<u128>,
    pub at: DateTime<Utc>,
}

/// `trd.CashLedger`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cash {
    pub id: u128,
    pub currency: &'static str,
    pub amount: Decimal,
    pub entry_type: &'static str,
    pub execution: Option<u128>,
    pub fx: Option<u128>,
    /// `trd.CorporateAction`'s id, for a dividend.
    pub corporate_action: Option<u128>,
    pub note: Option<String>,
    pub at: DateTime<Utc>,
}

/// What a trade's last fill made of it: `trd.Trade`'s columns from `ClosedUtc` on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closed {
    pub at: DateTime<Utc>,
    pub avg_exit: Decimal,
    pub gross: Decimal,
    pub net: Decimal,
    pub trading_pnl_cad: Decimal,
    pub fx_at_close: Decimal,
    pub holding_minutes: i32,
    pub held_overnight: bool,
    pub exit_reason: &'static str,
    pub mae_pct: Decimal,
    pub mfe_pct: Decimal,
}

/// `trd.Trade`, as it stands now, with every execution it has so far. Saved again whenever it changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trade {
    pub id: u128,
    pub symbol: String,
    /// `ref.Strategy`'s code and version, when the strategy is listed there.
    pub strategy: Option<(String, i32)>,
    pub regime: Option<String>,
    /// The stock's and the market's figures as the entry went, as JSON. Kept with the first save only.
    pub features: Option<String>,
    pub opened_at: DateTime<Utc>,
    pub max_qty: Decimal,
    pub avg_entry: Decimal,
    pub entry_reason: String,
    pub executions: Vec<u128>,
    pub closed: Option<Closed>,
}

/// `trd.Position`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    pub symbol: String,
    pub qty: Decimal,
    pub avg_cost: Decimal,
    pub acb_cad: Decimal,
    pub trade: u128,
    pub stop: Option<Decimal>,
    pub opened_at: DateTime<Utc>,
    pub last_at: DateTime<Utc>,
}

/// `trd.DailyAccountSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub as_of: NaiveDate,
    pub cash_cad: Decimal,
    pub cash_usd: Decimal,
    pub market_value_usd: Decimal,
    pub usd_cad: Decimal,
    pub rate_source: &'static str,
    pub equity_cad: Decimal,
    pub realized_trading_pnl_cad: Decimal,
    pub unrealized_pnl_cad: Decimal,
    pub fx_pnl_cad: Decimal,
    pub fees_cad: Decimal,
    pub high_water_mark_cad: Decimal,
    pub drawdown_pct: Decimal,
    pub open_positions: i32,
    pub trades_closed: i32,
    pub calc_version: String,
}

/// `trd.Commission`, for an execution that is saved already.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commission {
    pub execution: u128,
    pub amount: Decimal,
}

/// Everything one step of the engine added, in the order the tables need it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Step {
    pub risks: Vec<Risk>,
    pub intents: Vec<Intent>,
    /// Each after its intent, oldest first.
    pub events: Vec<OrderEvent>,
    pub executions: Vec<Execution>,
    /// A broker's commission for a fill saved earlier without one: the report comes after its fill (Doc 8, 8.7).
    pub commissions: Vec<Commission>,
    pub conversions: Vec<Fx>,
    pub cash: Vec<Cash>,
    pub trades: Vec<Trade>,
    /// Every position the account holds now, when they changed; the table is made to match.
    pub positions: Option<Vec<Position>>,
    pub snapshots: Vec<Snapshot>,
    /// The engine's own notes for its next start (`trd.EngineState`), when they changed.
    pub state: Option<String>,
    /// The simulator's version its Virtual fills are of (`trd.Execution.SimModelVersion`); [`SIM_MODEL`] when not
    /// given. A broker's fills have none.
    pub sim_model: Option<String>,
}

impl Step {
    pub fn is_empty(&self) -> bool {
        self.risks.is_empty()
            && self.intents.is_empty()
            && self.events.is_empty()
            && self.executions.is_empty()
            && self.commissions.is_empty()
            && self.conversions.is_empty()
            && self.cash.is_empty()
            && self.trades.is_empty()
            && self.positions.is_none()
            && self.snapshots.is_empty()
            && self.state.is_none()
    }
}

/// The US stock listed under `symbol`. The books name stocks as the engine does, by symbol.
const INSTRUMENT: &str = "(SELECT TOP (1) InstrumentId FROM ref.Instrument
     WHERE Symbol = {s} AND SecType = 'STK' AND Currency = 'USD' ORDER BY IsActive DESC, CreatedUtc)";

fn instrument(param: &str) -> String {
    INSTRUMENT.replace("{s}", param)
}

async fn in_transaction<T>(
    c: &mut Client,
    work: impl AsyncFnOnce(&mut Client) -> Result<T, StoreError>,
) -> Result<T, StoreError> {
    c.simple_query("SET XACT_ABORT ON; BEGIN TRANSACTION;")
        .await?
        .into_results()
        .await?;
    match work(c).await {
        Ok(v) => {
            c.simple_query("COMMIT TRANSACTION;")
                .await?
                .into_results()
                .await?;
            Ok(v)
        }
        Err(e) => {
            // XACT_ABORT has rolled back already after a server error; this covers every other failure.
            if let Ok(s) = c
                .simple_query("IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION;")
                .await
            {
                let _ = s.into_results().await;
            }
            Err(e)
        }
    }
}

/// Before a run's first step. True when the account has rows from an earlier run: the engine starts it again from
/// its starting capital, so each currency is taken to zero with a RESET row and the positions it no longer holds
/// are removed, as `Ledger::reset` would. The run's own DEPOSIT follows as its first cash row. Calling it again
/// changes nothing more.
pub async fn begin_run(
    c: &mut Client,
    account: u128,
    at: DateTime<Utc>,
) -> Result<bool, StoreError> {
    let a = Uuid::from_u128(account);
    let at = at.naive_utc();
    in_transaction(c, async |c| {
        let earlier = c
            .query(
                "SELECT COUNT_BIG(*) FROM trd.CashLedger WHERE AccountId = @P1 AND Env = 'VIRTUAL';",
                &[&a],
            )
            .await?
            .into_row()
            .await?
            .and_then(|r| r.get::<i64, _>(0))
            .ok_or(StoreError::Shape("the cash rows' count"))?;
        if earlier == 0 {
            return Ok(false);
        }
        c.execute(
            "INSERT trd.CashLedger (AccountId, Env, Currency, Amount, EntryType, Note, EntryUtc)
             SELECT AccountId, Env, Currency, -SUM(Amount), 'RESET', N'tradingd started again: the Virtual account begins again', @P2
             FROM trd.CashLedger WHERE AccountId = @P1 AND Env = 'VIRTUAL'
             GROUP BY AccountId, Env, Currency HAVING SUM(Amount) <> 0;
             DELETE trd.Position WHERE AccountId = @P1 AND Env = 'VIRTUAL';",
            &[&a, &at],
        )
        .await?;
        Ok(true)
    })
    .await
}

/// Saves one step of the Virtual account, whole or not at all.
pub async fn save(c: &mut Client, account: u128, bot: u128, step: &Step) -> Result<(), StoreError> {
    save_in(c, Env::Virtual, account, bot, step).await
}

/// Saves one step of an account in `env`, whole or not at all.
pub async fn save_in(
    c: &mut Client,
    env: Env,
    account: u128,
    bot: u128,
    step: &Step,
) -> Result<(), StoreError> {
    let (a, b) = (Uuid::from_u128(account), Uuid::from_u128(bot));
    in_transaction(c, async |c| {
        for r in &step.risks {
            risk(c, env, a, b, r).await?;
        }
        for i in &step.intents {
            intent(c, env, a, b, i).await?;
        }
        for e in &step.events {
            order_event(c, env, e).await?;
        }
        for x in &step.executions {
            execution(c, env, a, x, step.sim_model.as_deref()).await?;
        }
        for k in &step.commissions {
            commission(c, env, k).await?;
        }
        for f in &step.conversions {
            conversion(c, env, a, f).await?;
        }
        for e in &step.cash {
            cash(c, env, a, e).await?;
        }
        for t in &step.trades {
            trade(c, env, a, b, t).await?;
        }
        if let Some(p) = &step.positions {
            positions(c, env, a, b, p).await?;
        }
        for s in &step.snapshots {
            snapshot(c, env, a, s).await?;
        }
        if let Some(state) = &step.state {
            c.execute(
                env.sql(
                    "MERGE trd.EngineState AS t USING (SELECT @P1 AS AccountId) AS s ON t.AccountId = s.AccountId
                 WHEN MATCHED THEN UPDATE SET StateJson = @P2, UpdatedUtc = SYSUTCDATETIME()
                 WHEN NOT MATCHED THEN INSERT (AccountId, Env, StateJson) VALUES (@P1, 'VIRTUAL', @P2);",
                ),
                &[&a, state],
            )
            .await?;
        }
        Ok(())
    })
    .await
}

/// A commission that came after its fill. One that is there already is left alone.
async fn commission(c: &mut Client, env: Env, k: &Commission) -> Result<(), StoreError> {
    c.execute(
        env.sql(
            "IF NOT EXISTS (SELECT 1 FROM trd.Commission WHERE ExecutionId = @P1)
             INSERT trd.Commission (ExecutionId, Env, Amount, Currency) VALUES (@P1, 'VIRTUAL', @P2, 'USD');",
        ),
        &[&Uuid::from_u128(k.execution), &k.amount],
    )
    .await?;
    Ok(())
}

async fn risk(c: &mut Client, env: Env, a: Uuid, b: Uuid, r: &Risk) -> Result<(), StoreError> {
    let sql = format!(
        "IF NOT EXISTS (SELECT 1 FROM trd.RiskDecision WHERE RiskDecisionId = @P1)
         INSERT trd.RiskDecision (RiskDecisionId, AccountId, Env, BotId, InstrumentId, IsEntry, Outcome, RequestedQty,
             ApprovedQty, FailedRule, ChecksJson, RiskLimitSetId, EngineVersion, DecidedUtc)
         SELECT @P1, @P2, 'VIRTUAL', @P3, {instrument}, @P5, @P6, @P7, @P8, @P9, @P10,
             (SELECT TOP (1) RiskLimitSetId FROM trd.RiskLimitSet WHERE AccountId = @P2
              ORDER BY CASE WHEN EffectiveFromUtc <= @P12 THEN 0 ELSE 1 END,
                       CASE WHEN EffectiveFromUtc <= @P12 THEN Seq END DESC, Seq),
             @P11, @P12;",
        instrument = instrument("@P4")
    );
    let outcome = if r.approved.is_some() {
        "APPROVE"
    } else {
        "REJECT"
    };
    c.execute(
        env.sql(&sql),
        &[
            &Uuid::from_u128(r.id),
            &a,
            &b,
            &r.symbol,
            &r.is_entry,
            &outcome,
            &r.requested,
            &r.approved,
            &r.failed_rule,
            &r.checks_json,
            &r.engine_version,
            &r.at.naive_utc(),
        ],
    )
    .await?;
    Ok(())
}

async fn intent(c: &mut Client, env: Env, a: Uuid, b: Uuid, i: &Intent) -> Result<(), StoreError> {
    let sql = format!(
        "IF NOT EXISTS (SELECT 1 FROM trd.OrderIntent WHERE IntentId = @P1)
         INSERT trd.OrderIntent (IntentId, AccountId, Env, BotId, InstrumentId, Purpose, Side, Qty, OrderType,
             LimitPrice, StopPrice, TimeInForce, StrategyId, RiskDecisionId, CreatedUtc, ParentIntentId)
         SELECT @P1, @P2, 'VIRTUAL', @P3, {instrument}, @P5, @P6, @P7, @P8, @P9, @P10, @P11,
             (SELECT StrategyId FROM ref.Strategy WHERE Code = @P12 AND Version = @P13), @P1, @P14, @P15;",
        instrument = instrument("@P4")
    );
    let (code, version) = match &i.strategy {
        Some((c, v)) => (Some(c.as_str()), Some(*v)),
        None => (None, None),
    };
    c.execute(
        env.sql(&sql),
        &[
            &Uuid::from_u128(i.id),
            &a,
            &b,
            &i.symbol,
            &i.purpose,
            &i.side,
            &i.qty,
            &i.order_type,
            &i.limit,
            &i.stop,
            &i.tif,
            &code,
            &version,
            &i.at.naive_utc(),
            &i.parent.map(Uuid::from_u128),
        ],
    )
    .await?;
    Ok(())
}

/// The event, once, and the order's current state made to follow it. A request to cancel changes no status.
async fn order_event(c: &mut Client, env: Env, e: &OrderEvent) -> Result<(), StoreError> {
    let status = match e.event_type {
        "SUBMIT_REQUESTED" => Some("PENDING_SUBMIT"),
        "ACKNOWLEDGED" => Some("WORKING"),
        "PARTIALLY_FILLED" => Some("PARTIALLY_FILLED"),
        "FILLED" => Some("FILLED"),
        "CANCELLED" => Some("CANCELLED"),
        "REJECTED" => Some("REJECTED"),
        _ => None,
    };
    c.execute(
        env.sql("IF NOT EXISTS (SELECT 1 FROM trd.OrderEvent WHERE OrderEventId = @P1)
         BEGIN
             INSERT trd.OrderEvent (OrderEventId, IntentId, Env, EventType, Source, FilledQty, RemainingQty,
                 AvgFillPrice, Message, EventUtc)
             VALUES (@P1, @P2, 'VIRTUAL', @P3, @P4, @P5, @P6, @P7, @P8, @P9);
             DECLARE @seq BIGINT = (SELECT Seq FROM trd.OrderEvent WHERE OrderEventId = @P1);
             MERGE trd.OrderState AS t
             USING (SELECT IntentId, Env, AccountId, InstrumentId, Qty, LimitPrice, StopPrice
                    FROM trd.OrderIntent WHERE IntentId = @P2) AS i ON t.IntentId = i.IntentId
             WHEN MATCHED THEN UPDATE SET Status = ISNULL(@P10, t.Status), FilledQty = @P5, AvgFillPrice = @P7,
                 LastEventSeq = @seq, UpdatedUtc = @P9
             WHEN NOT MATCHED THEN INSERT (IntentId, Env, AccountId, InstrumentId, Status, CurrentQty,
                 CurrentLimitPrice, CurrentStopPrice, FilledQty, AvgFillPrice, LastEventSeq, UpdatedUtc)
             VALUES (i.IntentId, i.Env, i.AccountId, i.InstrumentId, ISNULL(@P10, 'UNKNOWN'), i.Qty, i.LimitPrice,
                 i.StopPrice, @P5, @P7, @seq, @P9);
         END;"),
        &[
            &Uuid::from_u128(e.id),
            &Uuid::from_u128(e.intent),
            &e.event_type,
            &e.source,
            &e.filled,
            &e.remaining,
            &e.avg_fill_price,
            &e.message,
            &e.at.naive_utc(),
            &status,
        ],
    )
    .await?;
    Ok(())
}

/// At a start: the orders an earlier run left working ended with it, since the simulator that held them is gone.
/// Each gets a CANCELLED event that says so, and its state follows. Returns how many. Calling it again finds none.
pub async fn end_orders(
    c: &mut Client,
    account: u128,
    at: DateTime<Utc>,
) -> Result<u64, StoreError> {
    let a = Uuid::from_u128(account);
    let at = at.naive_utc();
    in_transaction(c, async |c| {
        let n = c
            .query(
                "DECLARE @ended TABLE (IntentId UNIQUEIDENTIFIER NOT NULL, Seq BIGINT NOT NULL);
                 INSERT trd.OrderEvent (IntentId, Env, EventType, Source, FilledQty, RemainingQty, AvgFillPrice,
                     Message, EventUtc)
                 OUTPUT inserted.IntentId, inserted.Seq INTO @ended
                 SELECT IntentId, Env, 'CANCELLED', 'SYSTEM', FilledQty, CurrentQty - FilledQty, AvgFillPrice,
                     N'ended with the run of tradingd that sent it', @P2
                 FROM trd.OrderState
                 WHERE AccountId = @P1 AND Env = 'VIRTUAL'
                   AND Status IN ('PENDING_SUBMIT', 'SUBMITTED', 'WORKING', 'PARTIALLY_FILLED');
                 UPDATE s SET Status = 'CANCELLED', LastEventSeq = e.Seq, UpdatedUtc = @P2
                 FROM trd.OrderState s JOIN @ended e ON e.IntentId = s.IntentId;
                 SELECT COUNT_BIG(*) FROM @ended;",
                &[&a, &at],
            )
            .await?
            .into_row()
            .await?
            .and_then(|r| r.get::<i64, _>(0))
            .ok_or(StoreError::Shape("the count of orders ended"))?;
        Ok(u64::try_from(n).unwrap_or(0))
    })
    .await
}

async fn execution(
    c: &mut Client,
    env: Env,
    a: Uuid,
    x: &Execution,
    model: Option<&str>,
) -> Result<(), StoreError> {
    // The simulator's commission comes with its fill, zero included. A broker's comes later, so a fill saved
    // before it has no commission row yet, and gets one from the step that brings it.
    let sql = format!(
        "IF NOT EXISTS (SELECT 1 FROM trd.Execution WHERE ExecutionId = @P1)
         BEGIN
             INSERT trd.Execution (ExecutionId, IntentId, AccountId, Env, InstrumentId, Side, Qty, Price, Currency,
                 Source, ExecRef, ExecUtc, SimModelVersion, UsdCadRate)
             SELECT @P1, @P2, @P3, 'VIRTUAL', {instrument}, @P5, @P6, @P7, 'USD', @P13, @P8, @P9, @P10, @P12;
             IF @P13 = 'SIMULATED' OR @P11 > 0
                 INSERT trd.Commission (ExecutionId, Env, Amount, Currency) VALUES (@P1, 'VIRTUAL', @P11, 'USD');
         END;",
        instrument = instrument("@P4")
    );
    let (source, model) = env.fills_from(model);
    c.execute(
        env.sql(&sql),
        &[
            &Uuid::from_u128(x.id),
            &Uuid::from_u128(x.intent),
            &a,
            &x.symbol,
            &x.side,
            &x.qty,
            &x.price,
            &x.exec_ref,
            &x.at.naive_utc(),
            &model,
            &x.commission,
            &x.usd_cad,
            &source,
        ],
    )
    .await?;
    Ok(())
}

async fn conversion(c: &mut Client, env: Env, a: Uuid, f: &Fx) -> Result<(), StoreError> {
    c.execute(
        env.sql("IF NOT EXISTS (SELECT 1 FROM trd.FxConversion WHERE FxConversionId = @P1)
         INSERT trd.FxConversion (FxConversionId, AccountId, Env, FromCurrency, ToCurrency, FromAmount, ToAmount, Rate,
             RateSource, FeeAmount, FeeCurrency, Reason, IntentId, ConvertedUtc)
         VALUES (@P1, @P2, 'VIRTUAL', @P3, @P4, @P5, @P6, @P7, @P8, @P9, @P10, @P11, @P12, @P13);"),
        &[
            &Uuid::from_u128(f.id),
            &a,
            &f.from,
            &f.to,
            &f.from_amount,
            &f.to_amount,
            &f.rate,
            &f.rate_source,
            &f.fee,
            &f.fee_currency,
            &f.reason,
            &f.intent.map(Uuid::from_u128),
            &f.at.naive_utc(),
        ],
    )
    .await?;
    Ok(())
}

async fn cash(c: &mut Client, env: Env, a: Uuid, e: &Cash) -> Result<(), StoreError> {
    c.execute(
        env.sql("IF NOT EXISTS (SELECT 1 FROM trd.CashLedger WHERE EntryId = @P1)
         INSERT trd.CashLedger (EntryId, AccountId, Env, Currency, Amount, EntryType, ExecutionId, FxConversionId,
             CorporateActionId, Note, EntryUtc)
         VALUES (@P1, @P2, 'VIRTUAL', @P3, @P4, @P5, @P6, @P7, @P8, @P9, @P10);"),
        &[
            &Uuid::from_u128(e.id),
            &a,
            &e.currency,
            &e.amount,
            &e.entry_type,
            &e.execution.map(Uuid::from_u128),
            &e.fx.map(Uuid::from_u128),
            &e.corporate_action.map(Uuid::from_u128),
            &e.note,
            &e.at.naive_utc(),
        ],
    )
    .await?;
    Ok(())
}

async fn trade(c: &mut Client, env: Env, a: Uuid, b: Uuid, t: &Trade) -> Result<(), StoreError> {
    let id = Uuid::from_u128(t.id);
    let sql = format!(
        "IF NOT EXISTS (SELECT 1 FROM trd.Trade WHERE TradeId = @P1)
             INSERT trd.Trade (TradeId, AccountId, Env, BotId, InstrumentId, EntryStrategyId, RegimeAtEntry, Currency,
                 OpenedUtc, MaxQty, AvgEntryPrice, EntryReason, FeaturesAtEntryJson)
             SELECT @P1, @P2, 'VIRTUAL', @P3, {instrument},
                 (SELECT StrategyId FROM ref.Strategy WHERE Code = @P5 AND Version = @P12), @P6, 'USD', @P7,
                 @P8, @P9, @P10, @P11;
         ELSE
             UPDATE trd.Trade SET MaxQty = @P8, AvgEntryPrice = @P9 WHERE TradeId = @P1 AND ClosedUtc IS NULL;",
        instrument = instrument("@P4")
    );
    let (code, version) = match &t.strategy {
        Some((c, v)) => (Some(c.as_str()), Some(*v)),
        None => (None, None),
    };
    c.execute(
        env.sql(&sql),
        &[
            &id,
            &a,
            &b,
            &t.symbol,
            &code,
            &t.regime,
            &t.opened_at.naive_utc(),
            &t.max_qty,
            &t.avg_entry,
            &t.entry_reason,
            &t.features,
            &version,
        ],
    )
    .await?;
    for x in &t.executions {
        c.execute(
            env.sql(
                "IF NOT EXISTS (SELECT 1 FROM trd.TradeExecution WHERE ExecutionId = @P2)
             INSERT trd.TradeExecution (TradeId, ExecutionId, Env) VALUES (@P1, @P2, 'VIRTUAL');",
            ),
            &[&id, &Uuid::from_u128(*x)],
        )
        .await?;
    }
    if let Some(k) = &t.closed {
        // Closed once. Only a commission that came after the close changes it again: the net result and what
        // follows from it (Doc 8, 8.7). Its fees are what the net result is below the gross one.
        c.execute(
            "UPDATE trd.Trade SET ClosedUtc = ISNULL(ClosedUtc, @P2), AvgExitPrice = @P3, GrossPnlNative = @P4, NetPnlNative = @P5,
                 FeesNative = @P13, TradingPnlCad = @P6, FxRateAtClose = @P7, HoldingMinutes = @P8, HeldOvernight = @P9, ExitReason = @P10,
                 MaePct = @P11, MfePct = @P12
             WHERE TradeId = @P1 AND (ClosedUtc IS NULL OR NetPnlNative <> @P5);",
            &[
                &id,
                &k.at.naive_utc(),
                &k.avg_exit,
                &k.gross,
                &k.net,
                &k.trading_pnl_cad,
                &k.fx_at_close,
                &k.holding_minutes,
                &k.held_overnight,
                &k.exit_reason,
                &k.mae_pct,
                &k.mfe_pct,
                &(k.gross - k.net),
            ],
        )
        .await?;
    }
    Ok(())
}

async fn positions(
    c: &mut Client,
    env: Env,
    a: Uuid,
    b: Uuid,
    held: &[Position],
) -> Result<(), StoreError> {
    c.execute(
        env.sql("DELETE trd.Position WHERE AccountId = @P1 AND Env = 'VIRTUAL';"),
        &[&a],
    )
    .await?;
    let sql = format!(
        "INSERT trd.Position (AccountId, Env, InstrumentId, OwnerBotId, Qty, AvgCost, AcbCad, Currency, TradeId,
             ProtectiveStop, OpenedUtc, LastExecutionUtc, UpdatedUtc)
         SELECT @P1, 'VIRTUAL', {instrument}, @P2, @P4, @P5, @P6, 'USD', @P7, @P8, @P9, @P10, SYSUTCDATETIME();",
        instrument = instrument("@P3")
    );
    let sql = env.sql(&sql);
    for p in held {
        c.execute(
            sql.as_str(),
            &[
                &a,
                &b,
                &p.symbol,
                &p.qty,
                &p.avg_cost,
                &p.acb_cad,
                &Uuid::from_u128(p.trade),
                &p.stop,
                &p.opened_at.naive_utc(),
                &p.last_at.naive_utc(),
            ],
        )
        .await?;
    }
    Ok(())
}

async fn snapshot(c: &mut Client, env: Env, a: Uuid, s: &Snapshot) -> Result<(), StoreError> {
    c.execute(
        env.sql("MERGE trd.DailyAccountSnapshot AS t
         USING (SELECT @P1 AS AccountId, @P2 AS AsOfDate) AS s ON t.AccountId = s.AccountId AND t.AsOfDate = s.AsOfDate
         WHEN MATCHED THEN UPDATE SET CashCad = @P3, CashUsd = @P4, MarketValueUsd = @P5, UsdCadRate = @P6,
             RateSource = @P7, EquityCad = @P8, RealizedTradingPnlCad = @P9, UnrealizedPnlCad = @P10, FxPnlCad = @P11,
             FeesCad = @P12, HighWaterMarkCad = @P13, DrawdownPct = @P14, OpenPositions = @P15, TradesClosed = @P16,
             CalcVersion = @P17, UpdatedUtc = SYSUTCDATETIME()
         WHEN NOT MATCHED THEN INSERT (AccountId, Env, AsOfDate, CashCad, CashUsd, MarketValueUsd, UsdCadRate,
             RateSource, EquityCad, RealizedTradingPnlCad, UnrealizedPnlCad, FxPnlCad, FeesCad, HighWaterMarkCad,
             DrawdownPct, OpenPositions, TradesClosed, CalcVersion)
         VALUES (@P1, 'VIRTUAL', @P2, @P3, @P4, @P5, @P6, @P7, @P8, @P9, @P10, @P11, @P12, @P13, @P14, @P15, @P16,
             @P17);"),
        &[
            &a,
            &s.as_of,
            &s.cash_cad,
            &s.cash_usd,
            &s.market_value_usd,
            &s.usd_cad,
            &s.rate_source,
            &s.equity_cad,
            &s.realized_trading_pnl_cad,
            &s.unrealized_pnl_cad,
            &s.fx_pnl_cad,
            &s.fees_cad,
            &s.high_water_mark_cad,
            &s.drawdown_pct,
            &s.open_positions,
            &s.trades_closed,
            &s.calc_version,
        ],
    )
    .await?;
    Ok(())
}

// ------------------------------------------------------------------ reading the books back at a start

/// An order the books hold as not ended: written down, with no event yet or none that ends it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOrderRow {
    pub id: u128,
    pub symbol: String,
    pub purpose: String,
    pub qty: Decimal,
    pub order_type: String,
    pub limit: Option<Decimal>,
    pub stop: Option<Decimal>,
    pub tif: String,
    pub parent: Option<u128>,
    /// `trd.OrderState.Status`, or `None` for an order written down whose first event was never saved: the
    /// service stopped between writing it down and sending it, or just after.
    pub status: Option<String>,
    pub filled: Decimal,
    pub avg_fill: Option<Decimal>,
    pub created: DateTime<Utc>,
}

/// The orders of an account in `env` that haven't ended, oldest first. A broker still has them after the service
/// stops, so a start takes them back (the Paper desk stage, part 3).
pub async fn open_orders(
    c: &mut Client,
    env: Env,
    account: u128,
) -> Result<Vec<OpenOrderRow>, StoreError> {
    let rows = c
        .query(
            env.sql(
                "SELECT i.IntentId, n.Symbol, i.Purpose, i.Qty, i.OrderType, i.LimitPrice, i.StopPrice,
                        i.TimeInForce, i.ParentIntentId, s.Status, ISNULL(s.FilledQty, 0), s.AvgFillPrice,
                        i.CreatedUtc
                 FROM trd.OrderIntent i
                 JOIN ref.Instrument n ON n.InstrumentId = i.InstrumentId
                 LEFT JOIN trd.OrderState s ON s.IntentId = i.IntentId
                 WHERE i.AccountId = @P1 AND i.Env = 'VIRTUAL'
                   AND (s.Status IS NULL
                        OR s.Status IN ('PENDING_SUBMIT', 'SUBMITTED', 'WORKING', 'PARTIALLY_FILLED', 'UNKNOWN'))
                 ORDER BY i.Seq;",
            ),
            &[&Uuid::from_u128(account)],
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| {
            Ok(OpenOrderRow {
                id: id(r, 0, "IntentId")?,
                symbol: text(r, 1, "Symbol")?,
                purpose: text(r, 2, "Purpose")?,
                qty: dec(r, 3, "Qty")?,
                order_type: text(r, 4, "OrderType")?,
                limit: r.get::<Decimal, _>(5),
                stop: r.get::<Decimal, _>(6),
                tif: text(r, 7, "TimeInForce")?,
                parent: opt_id(r, 8),
                status: r.get::<&str, _>(9).map(str::to_string),
                filled: dec(r, 10, "FilledQty")?,
                avg_fill: r.get::<Decimal, _>(11),
                created: time(r, 12, "CreatedUtc")?,
            })
        })
        .collect()
}

/// One `trd.CashLedger` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CashRow {
    pub currency: String,
    pub amount: Decimal,
    pub entry_type: String,
    pub execution: Option<u128>,
    pub fx: Option<u128>,
    pub corporate_action: Option<u128>,
    pub note: Option<String>,
    pub at: DateTime<Utc>,
}

/// One `trd.Execution` row with its commission and the trade it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionRow {
    pub id: u128,
    pub exec_ref: String,
    pub intent: u128,
    pub symbol: String,
    pub side: String,
    pub qty: Decimal,
    pub price: Decimal,
    pub commission: Decimal,
    /// `None` for a fill saved before V002.
    pub usd_cad: Option<Decimal>,
    pub at: DateTime<Utc>,
    pub trade: Option<u128>,
}

/// One `trd.FxConversion` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FxRow {
    pub id: u128,
    pub from: String,
    pub to: String,
    pub from_amount: Decimal,
    pub to_amount: Decimal,
    pub rate: Decimal,
    pub rate_source: String,
    pub fee: Decimal,
    pub fee_currency: String,
    pub reason: String,
    pub intent: Option<u128>,
    pub at: DateTime<Utc>,
}

/// What a trade's fills don't say about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TradeRow {
    pub id: u128,
    /// Its strategy's code and version.
    pub strategy: Option<(String, i32)>,
    pub regime: Option<String>,
    pub entry_reason: String,
    pub exit_reason: Option<String>,
}

/// One `trd.Position` row, to check the replay against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PositionRow {
    pub symbol: String,
    pub qty: Decimal,
    pub avg_cost: Decimal,
    pub acb_cad: Decimal,
}

/// A Virtual account's books since it last began: after its last RESET row, or all of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Saved {
    /// Oldest first.
    pub cash: Vec<CashRow>,
    pub executions: Vec<ExecutionRow>,
    pub conversions: Vec<FxRow>,
    pub trades: Vec<TradeRow>,
    pub positions: Vec<PositionRow>,
    /// `trd.vCashBalance`: every row the account ever had, summed.
    pub cad: Decimal,
    pub usd: Decimal,
    /// `trd.EngineState.StateJson`.
    pub state: Option<String>,
}

fn utc(t: NaiveDateTime) -> DateTime<Utc> {
    DateTime::from_naive_utc_and_offset(t, Utc)
}

fn text(r: &Row, i: usize, what: &'static str) -> Result<String, StoreError> {
    r.get::<&str, _>(i)
        .map(str::to_string)
        .ok_or(StoreError::Shape(what))
}

fn dec(r: &Row, i: usize, what: &'static str) -> Result<Decimal, StoreError> {
    r.get::<Decimal, _>(i).ok_or(StoreError::Shape(what))
}

fn id(r: &Row, i: usize, what: &'static str) -> Result<u128, StoreError> {
    r.get::<Uuid, _>(i)
        .map(|u| u.as_u128())
        .ok_or(StoreError::Shape(what))
}

fn opt_id(r: &Row, i: usize) -> Option<u128> {
    r.get::<Uuid, _>(i).map(|u| u.as_u128())
}

fn time(r: &Row, i: usize, what: &'static str) -> Result<DateTime<Utc>, StoreError> {
    r.get::<NaiveDateTime, _>(i)
        .map(utc)
        .ok_or(StoreError::Shape(what))
}

/// The cash rows written after the account last began.
const SINCE: &str = "l.AccountId = @P1 AND l.Env = 'VIRTUAL' AND l.Seq >
    (SELECT ISNULL(MAX(Seq), 0) FROM trd.CashLedger WHERE AccountId = @P1 AND Env = 'VIRTUAL' AND EntryType = 'RESET')";

/// Reads the Virtual account's books back, in one transaction so they are of one moment.
pub async fn load(c: &mut Client, account: u128) -> Result<Saved, StoreError> {
    load_in(c, Env::Virtual, account).await
}

/// The stocks the account's bot holds, by symbol, each with its instrument.
pub async fn held(
    c: &mut Client,
    account: u128,
    bot: u128,
) -> Result<Vec<(String, u128)>, StoreError> {
    let rows = c
        .query(
            "SELECT i.Symbol, p.InstrumentId
             FROM trd.Position p JOIN ref.Instrument i ON i.InstrumentId = p.InstrumentId
             WHERE p.AccountId = @P1 AND p.OwnerBotId = @P2 ORDER BY i.Symbol;",
            &[&Uuid::from_u128(account), &Uuid::from_u128(bot)],
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| Ok((text(r, 0, "Symbol")?, id(r, 1, "InstrumentId")?)))
        .collect()
}

/// Reads the books of an account in `env` back. A broker account never begins again, so its books are all of
/// its rows.
pub async fn load_in(c: &mut Client, env: Env, account: u128) -> Result<Saved, StoreError> {
    let a = Uuid::from_u128(account);
    let since = env.sql(SINCE);
    in_transaction(c, async |c| {
        let mut out = Saved::default();
        let rows = c
            .query(
                format!(
                    "SELECT l.Currency, l.Amount, l.EntryType, l.ExecutionId, l.FxConversionId, l.CorporateActionId,
                            l.EntryUtc, l.Note
                     FROM trd.CashLedger l WHERE {since} ORDER BY l.Seq;"
                ),
                &[&a],
            )
            .await?
            .into_first_result()
            .await?;
        for r in &rows {
            out.cash.push(CashRow {
                currency: text(r, 0, "Currency")?,
                amount: dec(r, 1, "Amount")?,
                entry_type: text(r, 2, "EntryType")?,
                execution: opt_id(r, 3),
                fx: opt_id(r, 4),
                corporate_action: opt_id(r, 5),
                note: r.get::<&str, _>(7).map(str::to_string),
                at: time(r, 6, "EntryUtc")?,
            });
        }
        let rows = c
            .query(
                format!(
                    "SELECT x.ExecutionId, x.ExecRef, x.IntentId, i.Symbol, x.Side, x.Qty, x.Price,
                            ISNULL(k.Amount, 0), x.UsdCadRate, x.ExecUtc, te.TradeId
                     FROM trd.Execution x
                     JOIN ref.Instrument i ON i.InstrumentId = x.InstrumentId
                     LEFT JOIN trd.Commission k ON k.ExecutionId = x.ExecutionId
                     LEFT JOIN trd.TradeExecution te ON te.ExecutionId = x.ExecutionId
                     WHERE x.ExecutionId IN (SELECT l.ExecutionId FROM trd.CashLedger l WHERE {since})
                     ORDER BY x.Seq;"
                ),
                &[&a],
            )
            .await?
            .into_first_result()
            .await?;
        for r in &rows {
            out.executions.push(ExecutionRow {
                id: id(r, 0, "ExecutionId")?,
                exec_ref: text(r, 1, "ExecRef")?,
                intent: id(r, 2, "IntentId")?,
                symbol: text(r, 3, "Symbol")?,
                side: text(r, 4, "Side")?,
                qty: dec(r, 5, "Qty")?,
                price: dec(r, 6, "Price")?,
                commission: dec(r, 7, "Commission")?,
                usd_cad: r.get::<Decimal, _>(8),
                at: time(r, 9, "ExecUtc")?,
                trade: opt_id(r, 10),
            });
        }
        let rows = c
            .query(
                format!(
                    "SELECT f.FxConversionId, f.FromCurrency, f.ToCurrency, f.FromAmount, f.ToAmount, f.Rate,
                            f.RateSource, f.FeeAmount, f.FeeCurrency, f.Reason, f.IntentId, f.ConvertedUtc
                     FROM trd.FxConversion f
                     WHERE f.FxConversionId IN (SELECT l.FxConversionId FROM trd.CashLedger l WHERE {since})
                     ORDER BY f.Seq;"
                ),
                &[&a],
            )
            .await?
            .into_first_result()
            .await?;
        for r in &rows {
            out.conversions.push(FxRow {
                id: id(r, 0, "FxConversionId")?,
                from: text(r, 1, "FromCurrency")?,
                to: text(r, 2, "ToCurrency")?,
                from_amount: dec(r, 3, "FromAmount")?,
                to_amount: dec(r, 4, "ToAmount")?,
                rate: dec(r, 5, "Rate")?,
                rate_source: text(r, 6, "RateSource")?,
                fee: dec(r, 7, "FeeAmount")?,
                fee_currency: text(r, 8, "FeeCurrency")?,
                reason: text(r, 9, "Reason")?,
                intent: opt_id(r, 10),
                at: time(r, 11, "ConvertedUtc")?,
            });
        }
        let rows = c
            .query(
                format!(
                    "SELECT t.TradeId, s.Code, t.RegimeAtEntry, t.EntryReason, t.ExitReason, s.Version
                     FROM trd.Trade t LEFT JOIN ref.Strategy s ON s.StrategyId = t.EntryStrategyId
                     WHERE t.TradeId IN (SELECT te.TradeId FROM trd.TradeExecution te
                         WHERE te.ExecutionId IN (SELECT l.ExecutionId FROM trd.CashLedger l WHERE {since}));"
                ),
                &[&a],
            )
            .await?
            .into_first_result()
            .await?;
        for r in &rows {
            out.trades.push(TradeRow {
                id: id(r, 0, "TradeId")?,
                strategy: r
                    .get::<&str, _>(1)
                    .map(str::to_string)
                    .zip(r.get::<i32, _>(5)),
                regime: r.get::<&str, _>(2).map(str::to_string),
                entry_reason: text(r, 3, "EntryReason")?,
                exit_reason: r.get::<&str, _>(4).map(str::to_string),
            });
        }
        let rows = c
            .query(
                env.sql(
                    "SELECT i.Symbol, p.Qty, p.AvgCost, p.AcbCad
                 FROM trd.Position p JOIN ref.Instrument i ON i.InstrumentId = p.InstrumentId
                 WHERE p.AccountId = @P1 AND p.Env = 'VIRTUAL' ORDER BY i.Symbol;",
                ),
                &[&a],
            )
            .await?
            .into_first_result()
            .await?;
        for r in &rows {
            out.positions.push(PositionRow {
                symbol: text(r, 0, "Symbol")?,
                qty: dec(r, 1, "Qty")?,
                avg_cost: dec(r, 2, "AvgCost")?,
                acb_cad: dec(r, 3, "AcbCad")?,
            });
        }
        let rows = c
            .query(
                env.sql(
                    "SELECT Currency, SUM(Amount) FROM trd.CashLedger WHERE AccountId = @P1 AND Env = 'VIRTUAL'
                 GROUP BY Currency;",
                ),
                &[&a],
            )
            .await?
            .into_first_result()
            .await?;
        for r in &rows {
            match text(r, 0, "Currency")?.as_str() {
                "CAD" => out.cad = dec(r, 1, "the CAD balance")?,
                _ => out.usd = dec(r, 1, "the USD balance")?,
            }
        }
        out.state = c
            .query(
                env.sql("SELECT StateJson FROM trd.EngineState WHERE AccountId = @P1 AND Env = 'VIRTUAL';"),
                &[&a],
            )
            .await?
            .into_row()
            .await?
            .and_then(|r| r.get::<&str, _>(0).map(str::to_string));
        Ok(out)
    })
    .await
}
