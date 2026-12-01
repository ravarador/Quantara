//! Earnings dates (`ref.EarningsEvent`; Doc 8, 8.11; Stage 5, B52) and corporate actions entered by hand
//! (`trd.CorporateAction`; Doc 9, 9.7), read and written as `app_engine`.
//!
//! * **The feed's dates** are Alpha Vantage's calendar at 8:00 ET, timing UNKNOWN, source ALPHAVANTAGE. A fetch
//!   writes all its rows and an `EARNINGS_FETCHED` system event in one batch, and stamps every row it saw with that
//!   fetch's time. A date the feed has dropped since (a company moved its date) is no longer in force, because only
//!   rows the newest fetch saw count; nothing is deleted, as `app_engine` can't delete these rows.
//! * **Your dates** (source MANUAL) are entered in Settings with their timing, and win: the feed never changes one.
//!   Withdrawing one marks it WITHDRAWN, with its audit row.
//! * **Corporate actions** are splits and dividends, entered once each (one per stock, kind and ex-date).

use crate::stocks::{
    Instrument, NO_SUCH_STOCK, STOCK, code, id, is_duplicate, one, stock, text, time,
};
use crate::{Client, StoreError};
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use tiberius::{Row, ToSql, Uuid};

/// No manual date to withdraw.
pub const NO_SUCH_DATE: u32 = 51250;

/// One row of the feed to keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedRow {
    pub instrument_id: u128,
    pub date: NaiveDate,
}

/// What a fetch wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stored {
    /// Rows the fetch saw.
    pub seen: u64,
    /// Of those, new dates.
    pub new: u64,
}

/// Keeps one fetch of the calendar, already filtered to the stocks we know, with its `EARNINGS_FETCHED` event.
/// Your dates are never changed by it.
pub async fn store_feed(c: &mut Client, rows: &[FeedRow]) -> Result<Stored, StoreError> {
    let json = serde_json::Value::Array(
        rows.iter()
            .map(|r| {
                serde_json::json!({
                    "i": Uuid::from_u128(r.instrument_id).to_string(),
                    "d": r.date.to_string(),
                })
            })
            .collect(),
    )
    .to_string();
    let r = one(
        c,
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @now DATETIME2(3) = CAST(SYSUTCDATETIME() AS DATETIME2(3));
         DECLARE @rows TABLE (InstrumentId UNIQUEIDENTIFIER NOT NULL, EventDate DATE NOT NULL,
             PRIMARY KEY (InstrumentId, EventDate));
         INSERT @rows (InstrumentId, EventDate)
         SELECT DISTINCT i, d FROM OPENJSON(@P1) WITH (i UNIQUEIDENTIFIER '$.i', d DATE '$.d');
         UPDATE e SET RetrievedUtc = @now FROM ref.EarningsEvent e
         JOIN @rows r ON r.InstrumentId = e.InstrumentId AND r.EventDate = e.EventDate
         WHERE e.Source = 'ALPHAVANTAGE';
         INSERT ref.EarningsEvent (InstrumentId, EventDate, Timing, Source, RetrievedUtc)
         SELECT r.InstrumentId, r.EventDate, 'UNKNOWN', 'ALPHAVANTAGE', @now FROM @rows r
         WHERE NOT EXISTS (SELECT 1 FROM ref.EarningsEvent e WHERE e.InstrumentId = r.InstrumentId
             AND e.EventDate = r.EventDate);
         DECLARE @new BIGINT = @@ROWCOUNT;
         DECLARE @seen BIGINT = (SELECT COUNT_BIG(*) FROM @rows);
         DECLARE @d NVARCHAR(MAX) = (SELECT @seen AS seen, @new AS new, 'ALPHAVANTAGE' AS source
             FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
         INSERT ops.SystemEvent (EventType, DetailsJson, OccurredUtc) VALUES ('EARNINGS_FETCHED', @d, @now);
         COMMIT TRANSACTION;
         SELECT @seen, @new;",
        &[&json],
    )
    .await?
    .ok_or(StoreError::Shape("the stored fetch"))?;
    Ok(Stored {
        seen: r
            .get::<i64, _>(0)
            .and_then(|n| u64::try_from(n).ok())
            .ok_or(StoreError::Shape("seen"))?,
        new: r
            .get::<i64, _>(1)
            .and_then(|n| u64::try_from(n).ok())
            .ok_or(StoreError::Shape("new"))?,
    })
}

/// Records a fetch that failed (`EARNINGS_FETCH_FAILED`), with what went wrong; never the key.
pub async fn fetch_failed(c: &mut Client, why: &str) -> Result<(), StoreError> {
    let d = serde_json::json!({ "error": why, "source": "ALPHAVANTAGE" }).to_string();
    c.execute(
        "INSERT ops.SystemEvent (EventType, DetailsJson) VALUES ('EARNINGS_FETCH_FAILED', @P1);",
        &[&d],
    )
    .await?;
    Ok(())
}

/// The latest fetches, newest first: when each ran and whether it worked.
pub async fn fetches(c: &mut Client, n: i64) -> Result<Vec<(DateTime<Utc>, bool)>, StoreError> {
    let rows = c
        .query(
            "SELECT TOP (@P1) OccurredUtc, CASE WHEN EventType = 'EARNINGS_FETCHED' THEN 1 ELSE 0 END
             FROM ops.SystemEvent WHERE EventType IN ('EARNINGS_FETCHED', 'EARNINGS_FETCH_FAILED')
             ORDER BY Seq DESC;",
            &[&n],
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| {
            Ok((
                time(r, 0, "OccurredUtc")?,
                r.get::<i32, _>(1).ok_or(StoreError::Shape("ok"))? == 1,
            ))
        })
        .collect()
}

/// A date in force.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Earnings {
    pub instrument: Instrument,
    pub date: NaiveDate,
    /// BMO, AMC or UNKNOWN.
    pub timing: String,
    /// ALPHAVANTAGE or MANUAL.
    pub source: String,
    pub retrieved_utc: DateTime<Utc>,
}

/// Rows in force: yours, and the feed's that the newest successful fetch saw.
const IN_FORCE: &str = "(e.Source = 'MANUAL' OR (e.Source = 'ALPHAVANTAGE' AND e.RetrievedUtc >=
    ISNULL((SELECT MAX(OccurredUtc) FROM ops.SystemEvent WHERE EventType = 'EARNINGS_FETCHED'), '9999-12-31')))";

fn earnings_row(r: &Row) -> Result<Earnings, StoreError> {
    Ok(Earnings {
        date: r
            .get::<NaiveDate, _>(0)
            .ok_or(StoreError::Shape("EventDate"))?,
        timing: text(r, 1, "Timing")?,
        source: text(r, 2, "Source")?,
        retrieved_utc: time(r, 3, "RetrievedUtc")?,
        instrument: stock(r, 4)?,
    })
}

/// Dates in force from `from` on, for every stock or for the ones given, by date then symbol.
pub async fn upcoming(
    c: &mut Client,
    from: NaiveDate,
    instruments: Option<&[u128]>,
) -> Result<Vec<Earnings>, StoreError> {
    let ids = instruments.map(|ids| {
        serde_json::Value::Array(
            ids.iter()
                .map(|i| serde_json::Value::String(Uuid::from_u128(*i).to_string()))
                .collect(),
        )
        .to_string()
    });
    let sql = format!(
        "SELECT e.EventDate, e.Timing, e.Source, e.RetrievedUtc, {STOCK}
         FROM ref.EarningsEvent e JOIN ref.Instrument i ON i.InstrumentId = e.InstrumentId
         WHERE e.EventDate >= @P1 AND {IN_FORCE}
           AND (@P2 IS NULL OR e.InstrumentId IN (SELECT TRY_CAST(value AS UNIQUEIDENTIFIER) FROM OPENJSON(@P2)))
         ORDER BY e.EventDate, i.Symbol, e.Source DESC;"
    );
    let rows = c
        .query(sql, &[&from, &ids])
        .await?
        .into_first_result()
        .await?;
    rows.iter().map(earnings_row).collect()
}

/// What entering or withdrawing a date did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entered {
    Done(Box<Earnings>),
    NoSuchStock,
    /// No date of yours on that day to withdraw.
    NoSuchDate,
}

/// Enters or corrects a date with its timing (source MANUAL), with its `EARNINGS_ENTERED` audit row. A feed's row
/// for the same day becomes yours.
pub async fn enter(
    c: &mut Client,
    username: &str,
    instrument_id: u128,
    date: NaiveDate,
    timing: &str,
) -> Result<Entered, StoreError> {
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @symbol VARCHAR(16) = (SELECT Symbol FROM ref.Instrument
             WHERE InstrumentId = @P2 AND SecType = 'STK' AND IsActive = 1);
         IF @symbol IS NULL THROW {NO_SUCH_STOCK}, 'No such stock.', 1;
         DECLARE @was VARCHAR(8), @wasSource VARCHAR(16);
         SELECT @was = Timing, @wasSource = Source FROM ref.EarningsEvent WITH (UPDLOCK, HOLDLOCK)
         WHERE InstrumentId = @P2 AND EventDate = @P3;
         IF @wasSource IS NULL
             INSERT ref.EarningsEvent (InstrumentId, EventDate, Timing, Source) VALUES (@P2, @P3, @P4, 'MANUAL');
         ELSE
             UPDATE ref.EarningsEvent SET Timing = @P4, Source = 'MANUAL', RetrievedUtc = SYSUTCDATETIME()
             WHERE InstrumentId = @P2 AND EventDate = @P3;
         DECLARE @d NVARCHAR(MAX) = (SELECT @symbol AS symbol, @P3 AS date, @was AS [timing.from], @P4 AS [timing.to],
             @wasSource AS [source.from], @P1 AS username FOR JSON PATH, WITHOUT_ARRAY_WRAPPER, INCLUDE_NULL_VALUES);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'EARNINGS_ENTERED', @EntityType = 'EarningsEvent',
             @EntityId = @P2, @DetailsJson = @d;
         COMMIT TRANSACTION;
         SELECT e.EventDate, e.Timing, e.Source, e.RetrievedUtc, {STOCK}
         FROM ref.EarningsEvent e JOIN ref.Instrument i ON i.InstrumentId = e.InstrumentId
         WHERE e.InstrumentId = @P2 AND e.EventDate = @P3;"
    );
    let inst = Uuid::from_u128(instrument_id);
    let p: [&dyn ToSql; 4] = [&username, &inst, &date, &timing];
    match one(c, &sql, &p).await {
        Ok(Some(r)) => Ok(Entered::Done(Box::new(earnings_row(&r)?))),
        Ok(None) => Err(StoreError::Shape("the entered date")),
        Err(e) if code(&e) == Some(NO_SUCH_STOCK) => Ok(Entered::NoSuchStock),
        Err(e) => Err(e),
    }
}

/// Withdraws one of your dates (it becomes WITHDRAWN, so the feed's dates apply again), with its
/// `EARNINGS_WITHDRAWN` audit row.
pub async fn withdraw(
    c: &mut Client,
    username: &str,
    instrument_id: u128,
    date: NaiveDate,
) -> Result<Entered, StoreError> {
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @symbol VARCHAR(16) = (SELECT i.Symbol FROM ref.EarningsEvent e WITH (UPDLOCK)
             JOIN ref.Instrument i ON i.InstrumentId = e.InstrumentId
             WHERE e.InstrumentId = @P2 AND e.EventDate = @P3 AND e.Source = 'MANUAL');
         IF @symbol IS NULL THROW {NO_SUCH_DATE}, 'No date of yours on that day.', 1;
         UPDATE ref.EarningsEvent SET Source = 'WITHDRAWN', RetrievedUtc = SYSUTCDATETIME()
         WHERE InstrumentId = @P2 AND EventDate = @P3;
         DECLARE @d NVARCHAR(MAX) = (SELECT @symbol AS symbol, @P3 AS date, @P1 AS username
             FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'EARNINGS_WITHDRAWN', @EntityType = 'EarningsEvent',
             @EntityId = @P2, @DetailsJson = @d;
         COMMIT TRANSACTION;
         SELECT e.EventDate, e.Timing, e.Source, e.RetrievedUtc, {STOCK}
         FROM ref.EarningsEvent e JOIN ref.Instrument i ON i.InstrumentId = e.InstrumentId
         WHERE e.InstrumentId = @P2 AND e.EventDate = @P3;"
    );
    let inst = Uuid::from_u128(instrument_id);
    let p: [&dyn ToSql; 3] = [&username, &inst, &date];
    match one(c, &sql, &p).await {
        Ok(Some(r)) => Ok(Entered::Done(Box::new(earnings_row(&r)?))),
        Ok(None) => Err(StoreError::Shape("the withdrawn date")),
        Err(e) if code(&e) == Some(NO_SUCH_DATE) => Ok(Entered::NoSuchDate),
        Err(e) => Err(e),
    }
}

/// Every active US-dollar stock we know, by symbol: what the feed's calendar is filtered to.
pub async fn known_symbols(c: &mut Client) -> Result<Vec<(String, u128)>, StoreError> {
    let rows = c
        .simple_query(
            "SELECT Symbol, InstrumentId FROM ref.Instrument
             WHERE SecType = 'STK' AND IsActive = 1 AND Currency = 'USD' ORDER BY Symbol, PrimaryExchange;",
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| Ok((text(r, 0, "Symbol")?, id(r, 1, "InstrumentId")?)))
        .collect()
}

// ------------------------------------------------------------------ corporate actions (Doc 9, 9.7)

/// A split or a dividend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorporateAction {
    pub action_id: u128,
    pub instrument: Instrument,
    /// SPLIT or DIVIDEND.
    pub kind: String,
    pub ex_date: NaiveDate,
    pub pay_date: Option<NaiveDate>,
    /// New shares per old share, for a split.
    pub split_ratio: Option<Decimal>,
    /// For a dividend.
    pub cash_per_share: Option<Decimal>,
    pub currency: Option<String>,
    pub source: String,
    pub recorded_utc: DateTime<Utc>,
}

/// One to enter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAction<'a> {
    pub username: &'a str,
    pub instrument_id: u128,
    pub kind: &'a str,
    pub ex_date: NaiveDate,
    pub pay_date: Option<NaiveDate>,
    pub split_ratio: Option<Decimal>,
    pub cash_per_share: Option<Decimal>,
    pub currency: Option<&'a str>,
}

/// What entering one did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recorded {
    Done(Box<CorporateAction>),
    /// The same kind of action on the same ex-date is already there.
    Already,
    NoSuchStock,
}

const ACTION: &str =
    "a.CorporateActionId, a.ActionType, a.ExDate, a.PayDate, a.SplitRatio, a.CashPerShare,
    a.Currency, a.Source, a.RecordedUtc";

fn action(r: &Row) -> Result<CorporateAction, StoreError> {
    Ok(CorporateAction {
        action_id: id(r, 0, "CorporateActionId")?,
        kind: text(r, 1, "ActionType")?,
        ex_date: r
            .get::<NaiveDate, _>(2)
            .ok_or(StoreError::Shape("ExDate"))?,
        pay_date: r.get::<NaiveDate, _>(3),
        split_ratio: r.get::<Decimal, _>(4),
        cash_per_share: r.get::<Decimal, _>(5),
        currency: r.get::<&str, _>(6).map(str::to_string),
        source: text(r, 7, "Source")?,
        recorded_utc: time(r, 8, "RecordedUtc")?,
        instrument: stock(r, 9)?,
    })
}

/// Enters a split or a dividend by hand (source MANUAL) with its `CORPORATE_ACTION_RECORDED` audit row. The
/// database's check holds the shape: a split has a ratio and no cash, a dividend cash and a currency.
pub async fn record_action(c: &mut Client, a: &NewAction<'_>) -> Result<Recorded, StoreError> {
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @symbol VARCHAR(16) = (SELECT Symbol FROM ref.Instrument
             WHERE InstrumentId = @P2 AND SecType = 'STK');
         IF @symbol IS NULL THROW {NO_SUCH_STOCK}, 'No such stock.', 1;
         DECLARE @id UNIQUEIDENTIFIER = NEWID();
         INSERT trd.CorporateAction (CorporateActionId, InstrumentId, ActionType, ExDate, PayDate, SplitRatio,
             CashPerShare, Currency, Source)
         VALUES (@id, @P2, @P3, @P4, @P5, @P6, @P7, @P8, 'MANUAL');
         DECLARE @d NVARCHAR(MAX) = (SELECT @symbol AS symbol, @P3 AS kind, @P4 AS exDate, @P5 AS payDate,
             @P6 AS splitRatio, @P7 AS cashPerShare, @P8 AS currency, @P1 AS username
             FOR JSON PATH, WITHOUT_ARRAY_WRAPPER, INCLUDE_NULL_VALUES);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'CORPORATE_ACTION_RECORDED',
             @EntityType = 'CorporateAction', @EntityId = @id, @DetailsJson = @d;
         COMMIT TRANSACTION;
         SELECT {ACTION}, {STOCK} FROM trd.CorporateAction a JOIN ref.Instrument i ON i.InstrumentId = a.InstrumentId
         WHERE a.CorporateActionId = @id;"
    );
    let inst = Uuid::from_u128(a.instrument_id);
    let p: [&dyn ToSql; 8] = [
        &a.username,
        &inst,
        &a.kind,
        &a.ex_date,
        &a.pay_date,
        &a.split_ratio,
        &a.cash_per_share,
        &a.currency,
    ];
    match one(c, &sql, &p).await {
        Ok(Some(r)) => Ok(Recorded::Done(Box::new(action(&r)?))),
        Ok(None) => Err(StoreError::Shape("the recorded action")),
        Err(e) if is_duplicate(&e) => Ok(Recorded::Already),
        Err(e) if code(&e) == Some(NO_SUCH_STOCK) => Ok(Recorded::NoSuchStock),
        Err(e) => Err(e),
    }
}

/// Corporate actions with an ex-date or pay date from `from` on (every one when `None`), by ex-date then symbol.
pub async fn actions(
    c: &mut Client,
    from: Option<NaiveDate>,
) -> Result<Vec<CorporateAction>, StoreError> {
    let sql = format!(
        "SELECT {ACTION}, {STOCK} FROM trd.CorporateAction a JOIN ref.Instrument i ON i.InstrumentId = a.InstrumentId
         WHERE @P1 IS NULL OR a.ExDate >= @P1 OR a.PayDate >= @P1
         ORDER BY a.ExDate, i.Symbol, a.ActionType;"
    );
    let rows = c.query(sql, &[&from]).await?.into_first_result().await?;
    rows.iter().map(action).collect()
}
