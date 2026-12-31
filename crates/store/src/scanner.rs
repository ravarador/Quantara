//! The 8:30 scanner's side of the database (UNI-4, UNI-5; Doc 3's `trd.ScannerSuggestion`; Stage 5, B52): the
//! scanner's settings per environment, the stocks it finds (`ref.Instrument`), their daily bars (`md.BarDaily`),
//! the day's suggestions for each bot, and your decision on each: approved for the day, approved as standing, or
//! rejected. Read and written as `app_engine`.
//!
//! * **An approval is one transaction**: the suggestion's status, the `trd.UniverseEntry` that names it, and the
//!   `UNIVERSE_APPROVED` audit row, so a suggestion is never approved without its entry or the other way round.
//! * **A suggestion waits** for you, unless the environment's Settings let Claude pick (V004, off by default):
//!   then [`apply_ai_verdict`] keeps Claude's verdict on each suggestion and approves its picks for their day, with
//!   an AI audit row. One not decided by the end of its day is EXPIRED at the next scan, and an expired one can't
//!   be approved.
//! * **The universe cap** (UNI-5) holds here too: an approval that would take the day past it is refused.

use crate::stocks::{
    self, Entry, Instrument, NO_SUCH_BOT, PAST_DAY, STOCK, UNIVERSE_FULL, code, entry, full_cap,
    id, is_duplicate, one, stock, text, time,
};
use crate::{Client, StoreError};
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use tiberius::{Row, ToSql, Uuid};

/// Error numbers raised here.
pub const NO_SUCH_SUGGESTION: u32 = 51240;
pub const NOT_PENDING: u32 = 51241;

/// A settings scope: `GLOBAL`, `VIRTUAL`, `PAPER` or `LIVE` (`CK_Settings_Scope`).
fn scope_ok(scope: &str) -> Result<(), StoreError> {
    match scope {
        "GLOBAL" | "VIRTUAL" | "PAPER" | "LIVE" => Ok(()),
        _ => Err(StoreError::Refused(format!("no settings scope {scope}"))),
    }
}

/// One part of the newest settings in force for `scope`, such as `$.scanner`, as JSON text; `None` when it isn't set.
pub async fn settings_part(
    c: &mut Client,
    scope: &str,
    path: &str,
) -> Result<Option<String>, StoreError> {
    scope_ok(scope)?;
    let rows = c
        .query(
            "SELECT TOP (1) JSON_QUERY(SettingsJson, @P2) FROM ops.SettingsVersion
             WHERE Scope = @P1 AND EffectiveFromUtc <= CAST(SYSUTCDATETIME() AS DATETIME2(3))
             ORDER BY Seq DESC;",
            &[&scope, &path],
        )
        .await?
        .into_first_result()
        .await?;
    Ok(rows
        .first()
        .and_then(|r| r.get::<&str, _>(0))
        .map(str::to_string))
}

/// Saves one part of `scope`'s settings as a new version in force at once, with its audit row (`action`, with the
/// old and new values) in the same transaction. The other parts of the settings stay as they were.
pub async fn save_settings_part(
    c: &mut Client,
    username: &str,
    scope: &str,
    path: &str,
    json: &str,
    action: &str,
) -> Result<(), StoreError> {
    scope_ok(scope)?;
    c.execute(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @now DATETIME2(3) = CAST(SYSUTCDATETIME() AS DATETIME2(3));
         DECLARE @old NVARCHAR(MAX) = (SELECT TOP (1) SettingsJson FROM ops.SettingsVersion WITH (UPDLOCK, HOLDLOCK)
             WHERE Scope = @P2 AND EffectiveFromUtc <= @now ORDER BY Seq DESC);
         DECLARE @was NVARCHAR(MAX) = JSON_QUERY(@old, @P3);
         DECLARE @new NVARCHAR(MAX) = JSON_MODIFY(ISNULL(@old, N'{}'), @P3, JSON_QUERY(@P4));
         INSERT ops.SettingsVersion (Scope, SettingsJson, EffectiveFromUtc, CreatedBy, Reason)
         VALUES (@P2, @new, @now, @P1, @P5);
         DECLARE @env VARCHAR(7) = CASE WHEN @P2 = 'GLOBAL' THEN NULL ELSE @P2 END;
         DECLARE @d NVARCHAR(MAX) = (SELECT @P3 AS [path], JSON_QUERY(@was) AS [from], JSON_QUERY(@P4) AS [to],
             @P1 AS username FOR JSON PATH, WITHOUT_ARRAY_WRAPPER, INCLUDE_NULL_VALUES);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = @P5, @Env = @env, @EntityType = 'SettingsVersion',
             @DetailsJson = @d;
         COMMIT TRANSACTION;",
        &[&username, &scope, &path, &json, &action],
    )
    .await?;
    Ok(())
}

/// The universe cap in force (UNI-5): `universe.cap` in the GLOBAL settings, else 45.
pub async fn universe_cap(c: &mut Client) -> Result<i32, StoreError> {
    let sql = format!("SELECT {};", stocks::cap_sql());
    let rows = c.simple_query(sql).await?.into_first_result().await?;
    rows.first()
        .and_then(|r| r.get::<i32, _>(0))
        .ok_or(StoreError::Shape("the universe cap"))
}

/// The day's universe (UNI-5): how many stocks are monitored on `day` (today in New York when `None`) across every
/// environment, standing or for that day, and the cap.
pub async fn universe_size(
    c: &mut Client,
    day: Option<NaiveDate>,
) -> Result<(i32, i32), StoreError> {
    let today = stocks::today();
    let sql = format!(
        "DECLARE @day DATE = ISNULL(@P1, {today});
         SELECT (SELECT COUNT(DISTINCT InstrumentId) FROM trd.UniverseEntry
                 WHERE RevokedUtc IS NULL AND CanMonitor = 1 AND (Scope = 'STANDING' OR TradingDate = @day)),
                {cap};",
        cap = stocks::cap_sql()
    );
    let r = one(c, &sql, &[&day])
        .await?
        .ok_or(StoreError::Shape("the universe's size"))?;
    let n = |i: usize| {
        r.get::<i32, _>(i)
            .ok_or(StoreError::Shape("the universe's size"))
    };
    Ok((n(0)?, n(1)?))
}

/// A listing the scanner found, or one the service needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found<'a> {
    pub symbol: &'a str,
    /// Empty when IBKR didn't name it.
    pub primary_exchange: &'a str,
    pub con_id: Option<i64>,
}

/// The `ref.Instrument` row for each listing, adding the ones not there yet (`INSTRUMENT_ADDED`, by the system, with
/// `via` for what needed it, such as `scanner`). A listing is the same stock when it has the same IBKR contract id,
/// or, with no contract id known, the one active US-dollar stock with that symbol. A listing IBKR names no exchange
/// for goes in as `SMART`.
///
/// `None` for a listing that can't be told apart from another stock's row: the same symbol on the same exchange, kept
/// under another contract id, or no longer active. IBKR gives a stock a new contract id after a reverse split, say, so
/// the bars kept under the old one don't go with it. Nothing is written for that listing, and the others go on.
pub async fn ensure_instruments(
    c: &mut Client,
    found: &[Found<'_>],
    via: &str,
) -> Result<Vec<Option<Instrument>>, StoreError> {
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @id UNIQUEIDENTIFIER = (SELECT InstrumentId FROM ref.Instrument WITH (UPDLOCK, HOLDLOCK)
             WHERE IbkrConId = @P3);
         IF @id IS NULL
             SELECT @id = MIN(CAST(InstrumentId AS BINARY(16))) FROM ref.Instrument WITH (UPDLOCK, HOLDLOCK)
             WHERE Symbol = @P1 AND Currency = 'USD' AND SecType = 'STK' AND IsActive = 1
               AND (IbkrConId IS NULL OR @P3 IS NULL)
             HAVING COUNT(*) = 1;
         IF @id IS NULL AND NOT EXISTS (SELECT 1 FROM ref.Instrument WITH (UPDLOCK, HOLDLOCK)
             WHERE Symbol = @P1 AND PrimaryExchange = @P2 AND Currency = 'USD' AND SecType = 'STK')
         BEGIN
             SET @id = NEWID();
             INSERT ref.Instrument (InstrumentId, Symbol, PrimaryExchange, Currency, SecType, IbkrConId)
             VALUES (@id, @P1, @P2, 'USD', 'STK', @P3);
             DECLARE @d NVARCHAR(MAX) = (SELECT @P1 AS symbol, @P2 AS exchange, 'USD' AS currency, @P3 AS conId,
                 @P4 AS via FOR JSON PATH, WITHOUT_ARRAY_WRAPPER, INCLUDE_NULL_VALUES);
             EXEC ops.usp_AppendAudit @Actor = 'SYSTEM', @Action = 'INSTRUMENT_ADDED', @EntityType = 'Instrument',
                 @EntityId = @id, @DetailsJson = @d;
         END
         ELSE IF @P3 IS NOT NULL
             UPDATE ref.Instrument SET IbkrConId = @P3 WHERE InstrumentId = @id AND IbkrConId IS NULL;
         COMMIT TRANSACTION;
         SELECT {STOCK} FROM ref.Instrument i WHERE i.InstrumentId = @id;"
    );
    let mut out = Vec::with_capacity(found.len());
    for f in found {
        let exchange = if f.primary_exchange.is_empty() {
            "SMART"
        } else {
            f.primary_exchange
        };
        let p: [&dyn ToSql; 4] = [&f.symbol, &exchange, &f.con_id, &via];
        let row = one(c, &sql, &p).await?;
        out.push(row.map(|r| stock(&r, 0)).transpose()?);
    }
    Ok(out)
}

/// One daily bar to keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyRow {
    pub date: NaiveDate,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
}

/// Keeps IBKR's daily bars in `md.BarDaily` (source IBKR_HIST), each session once: a day already stored stays as it
/// is, because bars are only ever inserted (Doc 3). Returns how many were new.
pub async fn insert_daily(
    c: &mut Client,
    instrument_id: u128,
    rows: &[DailyRow],
) -> Result<u64, StoreError> {
    let inst = Uuid::from_u128(instrument_id);
    let mut n = 0;
    for r in rows {
        let res = c
            .execute(
                "INSERT md.BarDaily (InstrumentId, TradingDate, [Open], High, Low, [Close], Volume, Source)
                 SELECT @P1, @P2, @P3, @P4, @P5, @P6, @P7, 'IBKR_HIST'
                 WHERE NOT EXISTS (SELECT 1 FROM md.BarDaily WHERE InstrumentId = @P1 AND TradingDate = @P2);",
                &[&inst, &r.date, &r.open, &r.high, &r.low, &r.close, &r.volume],
            )
            .await?;
        n += res.total();
    }
    Ok(n)
}

/// One suggestion to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSuggestion {
    pub instrument_id: u128,
    pub scan_code: String,
    /// 1 is the top of the list.
    pub rank: i32,
    pub metrics_json: String,
    pub reason: String,
}

/// Where the 8:30 list's suggestions have IBKR's scan code, the wide search's strong stocks in a pullback have this.
pub const STRONG_PULLBACK: &str = "STRONG_PULLBACK";

/// Writes the day's suggestions for one bot, PENDING, each stock once a day: a stock already suggested to that bot
/// that day keeps its first suggestion and your decision on it. Returns how many were new.
pub async fn write_suggestions(
    c: &mut Client,
    env: &str,
    bot_id: u128,
    day: NaiveDate,
    rows: &[NewSuggestion],
) -> Result<u64, StoreError> {
    let bot = Uuid::from_u128(bot_id);
    let mut n = 0;
    for r in rows {
        let inst = Uuid::from_u128(r.instrument_id);
        let res = c
            .execute(
                "INSERT trd.ScannerSuggestion (BotId, Env, TradingDate, InstrumentId, ScanCode, ScanRank, MetricsJson, Reason)
                 SELECT @P1, @P2, @P3, @P4, @P5, @P6, @P7, @P8
                 WHERE NOT EXISTS (SELECT 1 FROM trd.ScannerSuggestion
                     WHERE BotId = @P1 AND TradingDate = @P3 AND InstrumentId = @P4);",
                &[
                    &bot,
                    &env,
                    &day,
                    &inst,
                    &r.scan_code.as_str(),
                    &r.rank,
                    &r.metrics_json.as_str(),
                    &r.reason.as_str(),
                ],
            )
            .await?;
        n += res.total();
    }
    Ok(n)
}

/// Marks every suggestion still PENDING from a day before `today` in New York EXPIRED. Returns how many.
pub async fn expire_suggestions(c: &mut Client) -> Result<u64, StoreError> {
    let today = stocks::today();
    let sql = format!(
        "UPDATE trd.ScannerSuggestion SET Status = 'EXPIRED', DecidedUtc = SYSUTCDATETIME()
         WHERE Status = 'PENDING' AND TradingDate < {today};"
    );
    Ok(c.execute(sql, &[]).await?.total())
}

/// A suggestion, with the bot and stock it is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub suggestion_id: u128,
    pub bot_id: u128,
    pub bot_name: String,
    pub env: String,
    pub trading_date: NaiveDate,
    pub instrument: Instrument,
    pub scan_code: String,
    pub rank: i32,
    pub metrics_json: Option<String>,
    pub reason: String,
    /// PENDING, APPROVED_DAY, APPROVED_STANDING, REJECTED or EXPIRED.
    pub status: String,
    pub decided_utc: Option<DateTime<Utc>>,
    pub created_utc: DateTime<Utc>,
    /// Claude's verdict, when it judged this suggestion (V004).
    pub ai: Option<AiJudged>,
}

/// Claude's verdict on a suggestion, as kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiJudged {
    /// True for PICK, false for PASS.
    pub pick: bool,
    /// Among the picks, 1 is the most wanted; `None` for a pass.
    pub rank: Option<i32>,
    pub reason: String,
    pub decided_utc: DateTime<Utc>,
}

const SUGGESTION: &str = "s.SuggestionId, s.BotId, b.Name, s.Env, s.TradingDate, s.ScanCode, s.ScanRank,
    s.MetricsJson, s.Reason, s.Status, s.DecidedUtc, s.CreatedUtc, i.InstrumentId, i.Symbol, i.PrimaryExchange,
    i.Currency, i.Name, s.AiVerdict, s.AiRank, s.AiReason, s.AiDecidedUtc";

const SUGGESTION_FROM: &str =
    "trd.ScannerSuggestion s JOIN trd.Bot b ON b.BotId = s.BotId AND b.Env = s.Env
    JOIN ref.Instrument i ON i.InstrumentId = s.InstrumentId";

fn suggestion(r: &Row) -> Result<Suggestion, StoreError> {
    Ok(Suggestion {
        suggestion_id: id(r, 0, "SuggestionId")?,
        bot_id: id(r, 1, "BotId")?,
        bot_name: text(r, 2, "Bot.Name")?,
        env: text(r, 3, "Env")?,
        trading_date: r
            .get::<NaiveDate, _>(4)
            .ok_or(StoreError::Shape("TradingDate"))?,
        scan_code: text(r, 5, "ScanCode")?,
        rank: r.get::<i32, _>(6).ok_or(StoreError::Shape("ScanRank"))?,
        metrics_json: r.get::<&str, _>(7).map(str::to_string),
        reason: text(r, 8, "Reason")?,
        status: text(r, 9, "Status")?,
        decided_utc: r
            .get::<chrono::NaiveDateTime, _>(10)
            .map(|t| DateTime::from_naive_utc_and_offset(t, Utc)),
        created_utc: time(r, 11, "CreatedUtc")?,
        instrument: stock(r, 12)?,
        ai: match r.get::<&str, _>(17) {
            Some(v) => Some(AiJudged {
                pick: v == "PICK",
                rank: r.get::<i32, _>(18),
                reason: text(r, 19, "AiReason")?,
                decided_utc: time(r, 20, "AiDecidedUtc")?,
            }),
            None => None,
        },
    })
}

/// The day's suggestions in `env` (today in New York when `date` is `None`), and the day it read with New York's date
/// today. Each bot's strong stocks in a pullback come first and its 8:30 list after them, each list best first: they
/// were ranked apart.
pub async fn suggestions(
    c: &mut Client,
    env: &str,
    date: Option<NaiveDate>,
) -> Result<(NaiveDate, NaiveDate, Vec<Suggestion>), StoreError> {
    let today = stocks::today();
    let sql = format!(
        "SET NOCOUNT ON;
         DECLARE @today DATE = {today};
         DECLARE @day DATE = ISNULL(@P2, @today);
         SELECT @day, @today;
         SELECT {SUGGESTION} FROM {SUGGESTION_FROM}
         WHERE s.Env = @P1 AND s.TradingDate = @day
         ORDER BY b.Name, s.BotId, CASE s.ScanCode WHEN '{STRONG_PULLBACK}' THEN 0 ELSE 1 END, s.ScanRank, i.Symbol;"
    );
    let mut sets = c.query(sql, &[&env, &date]).await?.into_results().await?;
    let rows = sets.pop().unwrap_or_default();
    let days = sets.pop().unwrap_or_default();
    let day = |i: usize| {
        days.first()
            .and_then(|r| r.get::<NaiveDate, _>(i))
            .ok_or(StoreError::Shape("the day"))
    };
    let list = rows.iter().map(suggestion).collect::<Result<Vec<_>, _>>()?;
    Ok((day(0)?, day(1)?, list))
}

/// One suggestion in any environment: the API checks its environment itself.
pub async fn suggestion_by_id(
    c: &mut Client,
    suggestion_id: u128,
) -> Result<Option<Suggestion>, StoreError> {
    let sql = format!("SELECT {SUGGESTION} FROM {SUGGESTION_FROM} WHERE s.SuggestionId = @P1");
    let s = Uuid::from_u128(suggestion_id);
    match one(c, &sql, &[&s]).await? {
        Some(r) => Ok(Some(suggestion(&r)?)),
        None => Ok(None),
    }
}

/// What a decision on a suggestion did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decided {
    /// Approved: the new approval in force.
    Approved(Box<Entry>),
    Rejected,
    /// No such suggestion in that environment.
    NoSuchSuggestion,
    /// It was already decided, or it expired: its status.
    NotPending(String),
    /// Its day has passed in New York.
    PastDay,
    /// The bot already has that stock approved for the same scope.
    Already,
    /// The day's universe already has this many stocks (UNI-5).
    Full(i32),
}

/// Approves a suggestion for its own day (`standing` false) or as standing, with Monitor and Trade as given: the
/// suggestion's status, its `trd.UniverseEntry` and the `UNIVERSE_APPROVED` audit row, in one transaction.
pub async fn approve_suggestion(
    c: &mut Client,
    username: &str,
    env: &str,
    suggestion_id: u128,
    standing: bool,
    can_monitor: bool,
    can_trade: bool,
) -> Result<Decided, StoreError> {
    let today = stocks::today();
    let cap = stocks::cap_check("@inst", "@capday", "@P5");
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @status VARCHAR(18), @inst UNIQUEIDENTIFIER, @bot UNIQUEIDENTIFIER, @day DATE, @symbol VARCHAR(16);
         SELECT @status = s.Status, @inst = s.InstrumentId, @bot = s.BotId, @day = s.TradingDate, @symbol = i.Symbol
         FROM trd.ScannerSuggestion s WITH (UPDLOCK) JOIN ref.Instrument i ON i.InstrumentId = s.InstrumentId
         WHERE s.SuggestionId = @P3 AND s.Env = @P2;
         IF @status IS NULL THROW {NO_SUCH_SUGGESTION}, 'No such suggestion.', 1;
         IF @status <> 'PENDING' THROW {NOT_PENDING}, @status, 1;
         IF @day < {today} THROW {PAST_DAY}, 'That day has passed.', 1;
         IF NOT EXISTS (SELECT 1 FROM trd.Bot WHERE BotId = @bot AND Env = @P2) THROW {NO_SUCH_BOT}, 'No such bot.', 1;
         DECLARE @capday DATE = @day;
         {cap}
         DECLARE @id UNIQUEIDENTIFIER = NEWID();
         DECLARE @scope VARCHAR(8) = CASE WHEN @P4 = 1 THEN 'STANDING' ELSE 'DAY' END;
         INSERT trd.UniverseEntry (UniverseEntryId, BotId, Env, InstrumentId, Scope, TradingDate, CanMonitor, CanTrade,
             SuggestionId)
         VALUES (@id, @bot, @P2, @inst, @scope, CASE WHEN @P4 = 1 THEN NULL ELSE @day END, @P5, @P6, @P3);
         UPDATE trd.ScannerSuggestion
         SET Status = CASE WHEN @P4 = 1 THEN 'APPROVED_STANDING' ELSE 'APPROVED_DAY' END, DecidedUtc = SYSUTCDATETIME()
         WHERE SuggestionId = @P3;
         DECLARE @d NVARCHAR(MAX) = (SELECT @symbol AS symbol, LOWER(CONVERT(NCHAR(36), @inst)) AS instrumentId,
             LOWER(CONVERT(NCHAR(36), @bot)) AS botId, @scope AS scope,
             CASE WHEN @P4 = 1 THEN NULL ELSE @day END AS tradingDate,
             CAST(@P5 AS BIT) AS canMonitor, CAST(@P6 AS BIT) AS canTrade,
             LOWER(CONVERT(NCHAR(36), @P3)) AS suggestionId, @P1 AS username
             FOR JSON PATH, WITHOUT_ARRAY_WRAPPER, INCLUDE_NULL_VALUES);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'UNIVERSE_APPROVED', @Env = @P2,
             @EntityType = 'UniverseEntry', @EntityId = @id, @DetailsJson = @d;
         COMMIT TRANSACTION;
         SELECT {entry_cols} FROM {entry_from} WHERE u.UniverseEntryId = @id;",
        entry_cols = stocks::ENTRY,
        entry_from = stocks::ENTRY_FROM,
    );
    let s = Uuid::from_u128(suggestion_id);
    let p: [&dyn ToSql; 6] = [&username, &env, &s, &standing, &can_monitor, &can_trade];
    decided(one(c, &sql, &p).await, |r| {
        Ok(Decided::Approved(Box::new(entry(&r)?)))
    })
}

/// The suggestions Claude may judge for `bot_id` on `day`, best first: the ones still PENDING that it hasn't
/// judged. With them, how many of that day's suggestions it has already judged.
pub async fn ai_candidates(
    c: &mut Client,
    bot_id: u128,
    day: NaiveDate,
) -> Result<(Vec<Suggestion>, i32), StoreError> {
    let sql = format!(
        "SET NOCOUNT ON;
         SELECT COUNT(*) FROM trd.ScannerSuggestion WHERE BotId = @P1 AND TradingDate = @P2 AND AiVerdict IS NOT NULL;
         SELECT {SUGGESTION} FROM {SUGGESTION_FROM}
         WHERE s.BotId = @P1 AND s.TradingDate = @P2 AND s.Status = 'PENDING' AND s.AiVerdict IS NULL
         ORDER BY s.ScanRank, i.Symbol;"
    );
    let b = Uuid::from_u128(bot_id);
    let mut sets = c.query(sql, &[&b, &day]).await?.into_results().await?;
    let rows = sets.pop().unwrap_or_default();
    let judged = sets
        .pop()
        .unwrap_or_default()
        .first()
        .and_then(|r| r.get::<i32, _>(0))
        .ok_or(StoreError::Shape("the judged count"))?;
    let list = rows.iter().map(suggestion).collect::<Result<Vec<_>, _>>()?;
    Ok((list, judged))
}

/// What [`apply_ai_verdict`] did with one verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiApplied {
    /// A pick, approved for its day: the stock.
    Approved(String),
    /// The verdict is kept and nothing else changed: a pass, or a pick you had already decided on.
    Kept(String),
    /// A pick the bot already has approved; the verdict is kept.
    Have(String),
    /// A pick the day's universe has no room for (UNI-5): the verdict is kept and the suggestion still waits.
    Full(String, i32),
    /// Claude had already judged this suggestion: nothing changed.
    Already(String),
    /// A pick whose day has passed; the verdict is kept.
    PastDay(String),
    NoSuchSuggestion,
}

/// Keeps Claude's verdict on one of `bot_id`'s suggestions and, for a pick that is still PENDING, approves it for
/// its own day to monitor and trade: the verdict, the suggestion's status, its `trd.UniverseEntry` and an
/// `UNIVERSE_APPROVED` audit row whose actor is AI, in one transaction. `rank` is 1 for the most wanted pick and
/// `None` for a pass. Applying the same verdict again changes nothing.
pub async fn apply_ai_verdict(
    c: &mut Client,
    env: &str,
    bot_id: u128,
    suggestion_id: u128,
    pick: bool,
    rank: Option<i32>,
    reason: &str,
) -> Result<AiApplied, StoreError> {
    let today = stocks::today();
    let cap = stocks::cap_sql();
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @status VARCHAR(18), @inst UNIQUEIDENTIFIER, @day DATE, @symbol VARCHAR(16), @had VARCHAR(4);
         DECLARE @result VARCHAR(12) = 'KEPT', @cap INT = {cap};
         SELECT @status = s.Status, @inst = s.InstrumentId, @day = s.TradingDate, @symbol = i.Symbol,
                @had = s.AiVerdict
         FROM trd.ScannerSuggestion s WITH (UPDLOCK) JOIN ref.Instrument i ON i.InstrumentId = s.InstrumentId
         WHERE s.SuggestionId = @P3 AND s.Env = @P1 AND s.BotId = @P2;
         IF @status IS NULL SET @result = 'NONE';
         ELSE IF @had IS NOT NULL SET @result = 'ALREADY';
         ELSE
         BEGIN
             UPDATE trd.ScannerSuggestion
             SET AiVerdict = @P4, AiRank = @P5, AiReason = @P6, AiDecidedUtc = SYSUTCDATETIME()
             WHERE SuggestionId = @P3;
             IF @P4 = 'PICK' AND @status = 'PENDING'
             BEGIN
                 IF @day < {today} SET @result = 'PAST';
                 ELSE IF EXISTS (SELECT 1 FROM trd.UniverseEntry WITH (UPDLOCK, HOLDLOCK)
                        WHERE BotId = @P2 AND InstrumentId = @inst AND RevokedUtc IS NULL
                          AND (Scope = 'STANDING' OR TradingDate = @day)) SET @result = 'HAVE';
                 ELSE IF NOT EXISTS (SELECT 1 FROM trd.UniverseEntry WITH (UPDLOCK, HOLDLOCK)
                        WHERE InstrumentId = @inst AND RevokedUtc IS NULL AND CanMonitor = 1
                          AND (Scope = 'STANDING' OR TradingDate = @day))
                    AND (SELECT COUNT(DISTINCT InstrumentId) FROM trd.UniverseEntry WITH (UPDLOCK, HOLDLOCK)
                         WHERE RevokedUtc IS NULL AND CanMonitor = 1 AND (Scope = 'STANDING' OR TradingDate = @day))
                        >= @cap SET @result = 'FULL';
                 ELSE
                 BEGIN
                     DECLARE @id UNIQUEIDENTIFIER = NEWID();
                     INSERT trd.UniverseEntry (UniverseEntryId, BotId, Env, InstrumentId, Scope, TradingDate,
                         CanMonitor, CanTrade, SuggestionId)
                     VALUES (@id, @P2, @P1, @inst, 'DAY', @day, 1, 1, @P3);
                     UPDATE trd.ScannerSuggestion SET Status = 'APPROVED_DAY', DecidedUtc = SYSUTCDATETIME()
                     WHERE SuggestionId = @P3;
                     DECLARE @d NVARCHAR(MAX) = (SELECT @symbol AS symbol,
                         LOWER(CONVERT(NCHAR(36), @inst)) AS instrumentId, LOWER(CONVERT(NCHAR(36), @P2)) AS botId,
                         'DAY' AS scope, @day AS tradingDate, CAST(1 AS BIT) AS canMonitor, CAST(1 AS BIT) AS canTrade,
                         LOWER(CONVERT(NCHAR(36), @P3)) AS suggestionId, @P5 AS aiRank, @P6 AS aiReason
                         FOR JSON PATH, WITHOUT_ARRAY_WRAPPER, INCLUDE_NULL_VALUES);
                     EXEC ops.usp_AppendAudit @Actor = 'AI', @Action = 'UNIVERSE_APPROVED', @Env = @P1,
                         @EntityType = 'UniverseEntry', @EntityId = @id, @DetailsJson = @d;
                     SET @result = 'APPROVED';
                 END;
             END;
         END;
         COMMIT TRANSACTION;
         SELECT @result, @symbol, @cap;"
    );
    let (b, s) = (Uuid::from_u128(bot_id), Uuid::from_u128(suggestion_id));
    let verdict = if pick { "PICK" } else { "PASS" };
    let rank = if pick { rank } else { None };
    let p: [&dyn ToSql; 6] = [&env, &b, &s, &verdict, &rank, &reason];
    let r = one(c, &sql, &p)
        .await?
        .ok_or(StoreError::Shape("the verdict's result"))?;
    let symbol = r.get::<&str, _>(1).unwrap_or_default().to_string();
    Ok(match r.get::<&str, _>(0) {
        Some("APPROVED") => AiApplied::Approved(symbol),
        Some("KEPT") => AiApplied::Kept(symbol),
        Some("HAVE") => AiApplied::Have(symbol),
        Some("FULL") => AiApplied::Full(symbol, r.get::<i32, _>(2).unwrap_or_default()),
        Some("ALREADY") => AiApplied::Already(symbol),
        Some("PAST") => AiApplied::PastDay(symbol),
        Some("NONE") => AiApplied::NoSuchSuggestion,
        _ => return Err(StoreError::Shape("the verdict's result")),
    })
}

/// New York's date now, by the database's clock: the day the report's window ends on.
pub async fn today(c: &mut Client) -> Result<NaiveDate, StoreError> {
    let sql = format!("SELECT {};", stocks::today());
    let rows = c.simple_query(sql).await?.into_first_result().await?;
    rows.first()
        .and_then(|r| r.get::<NaiveDate, _>(0))
        .ok_or(StoreError::Shape("today"))
}

/// How one stock Claude judged did on its day: for the report that sets its picks beside what it passed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiOutcome {
    pub trading_date: NaiveDate,
    pub symbol: String,
    pub pick: bool,
    pub rank: Option<i32>,
    /// The suggestion's status now: a pick that wasn't approved (no room, or you had decided) still shows here.
    pub status: String,
    /// That day's open and close (`md.BarDaily`), once the bar is kept.
    pub open: Option<Decimal>,
    pub close: Option<Decimal>,
}

/// Every suggestion Claude judged in `env` from `from` to `to`, oldest day first, the picks in their order, each
/// with its day's open and close when `md.BarDaily` has that day.
pub async fn ai_outcomes(
    c: &mut Client,
    env: &str,
    from: NaiveDate,
    to: NaiveDate,
) -> Result<Vec<AiOutcome>, StoreError> {
    let rows = c
        .query(
            "SELECT s.TradingDate, i.Symbol, s.AiVerdict, s.AiRank, s.Status, d.[Open], d.[Close]
             FROM trd.ScannerSuggestion s
             JOIN ref.Instrument i ON i.InstrumentId = s.InstrumentId
             LEFT JOIN md.BarDaily d ON d.InstrumentId = s.InstrumentId AND d.TradingDate = s.TradingDate
             WHERE s.Env = @P1 AND s.AiVerdict IS NOT NULL AND s.TradingDate BETWEEN @P2 AND @P3
             ORDER BY s.TradingDate, CASE WHEN s.AiVerdict = 'PICK' THEN 0 ELSE 1 END, s.AiRank, i.Symbol;",
            &[&env, &from, &to],
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| {
            Ok(AiOutcome {
                trading_date: r
                    .get::<NaiveDate, _>(0)
                    .ok_or(StoreError::Shape("TradingDate"))?,
                symbol: text(r, 1, "Symbol")?,
                pick: r.get::<&str, _>(2) == Some("PICK"),
                rank: r.get::<i32, _>(3),
                status: text(r, 4, "Status")?,
                open: r.get::<Decimal, _>(5),
                close: r.get::<Decimal, _>(6),
            })
        })
        .collect()
}

/// The stocks Claude judged on a day from `from` up to, not including, `before`, in any environment, whose daily
/// bar for that day isn't kept yet: the ones the report still needs from IBKR.
pub async fn ai_outcomes_missing(
    c: &mut Client,
    from: NaiveDate,
    before: NaiveDate,
) -> Result<Vec<(u128, String)>, StoreError> {
    let rows = c
        .query(
            "SELECT DISTINCT s.InstrumentId, i.Symbol
             FROM trd.ScannerSuggestion s
             JOIN ref.Instrument i ON i.InstrumentId = s.InstrumentId
             WHERE s.AiVerdict IS NOT NULL AND s.TradingDate >= @P1 AND s.TradingDate < @P2
               AND NOT EXISTS (SELECT 1 FROM md.BarDaily d
                               WHERE d.InstrumentId = s.InstrumentId AND d.TradingDate = s.TradingDate)
             ORDER BY i.Symbol;",
            &[&from, &before],
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| Ok((id(r, 0, "InstrumentId")?, text(r, 1, "Symbol")?)))
        .collect()
}

/// Rejects a suggestion, with its `SCANNER_REJECTED` audit row.
pub async fn reject_suggestion(
    c: &mut Client,
    username: &str,
    env: &str,
    suggestion_id: u128,
) -> Result<Decided, StoreError> {
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @status VARCHAR(18), @symbol VARCHAR(16), @bot UNIQUEIDENTIFIER, @day DATE;
         SELECT @status = s.Status, @symbol = i.Symbol, @bot = s.BotId, @day = s.TradingDate
         FROM trd.ScannerSuggestion s WITH (UPDLOCK) JOIN ref.Instrument i ON i.InstrumentId = s.InstrumentId
         WHERE s.SuggestionId = @P3 AND s.Env = @P2;
         IF @status IS NULL THROW {NO_SUCH_SUGGESTION}, 'No such suggestion.', 1;
         IF @status <> 'PENDING' THROW {NOT_PENDING}, @status, 1;
         UPDATE trd.ScannerSuggestion SET Status = 'REJECTED', DecidedUtc = SYSUTCDATETIME() WHERE SuggestionId = @P3;
         DECLARE @d NVARCHAR(MAX) = (SELECT @symbol AS symbol, LOWER(CONVERT(NCHAR(36), @bot)) AS botId,
             @day AS tradingDate, @P1 AS username FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'SCANNER_REJECTED', @Env = @P2,
             @EntityType = 'ScannerSuggestion', @EntityId = @P3, @DetailsJson = @d;
         COMMIT TRANSACTION;
         SELECT 1;"
    );
    let s = Uuid::from_u128(suggestion_id);
    decided(one(c, &sql, &[&username, &env, &s]).await, |_| {
        Ok(Decided::Rejected)
    })
}

fn decided(
    r: Result<Option<Row>, StoreError>,
    done: impl FnOnce(Row) -> Result<Decided, StoreError>,
) -> Result<Decided, StoreError> {
    match r {
        Ok(Some(r)) => done(r),
        Ok(None) => Err(StoreError::Shape("the decided suggestion")),
        Err(e) if code(&e) == Some(NO_SUCH_SUGGESTION) => Ok(Decided::NoSuchSuggestion),
        Err(e) if code(&e) == Some(NOT_PENDING) => Ok(Decided::NotPending(
            e.server_message().unwrap_or("decided").to_string(),
        )),
        Err(e) if code(&e) == Some(PAST_DAY) => Ok(Decided::PastDay),
        Err(e) if code(&e) == Some(NO_SUCH_BOT) => Ok(Decided::NoSuchSuggestion),
        Err(e) if code(&e) == Some(UNIVERSE_FULL) => Ok(Decided::Full(full_cap(&e))),
        Err(e) if is_duplicate(&e) => Ok(Decided::Already),
        Err(e) => Err(e),
    }
}

/// The scanner's view of one environment on `day`: its bots, and for each bot the stocks it already has in force
/// (standing or for that day) or was already suggested that day, which the scanner doesn't suggest again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanContext {
    pub bots: Vec<(u128, String)>,
    /// (bot, symbol) pairs already approved or suggested.
    pub taken: Vec<(u128, String)>,
}

pub async fn scan_context(
    c: &mut Client,
    env: &str,
    day: NaiveDate,
) -> Result<ScanContext, StoreError> {
    let mut sets = c
        .query(
            "SET NOCOUNT ON;
             SELECT BotId, Name FROM trd.Bot
             WHERE Env = @P1 AND Status NOT IN ('STOPPED', 'SUSPENDED') ORDER BY Name, BotId;
             SELECT u.BotId, i.Symbol FROM trd.UniverseEntry u JOIN ref.Instrument i ON i.InstrumentId = u.InstrumentId
             WHERE u.Env = @P1 AND u.RevokedUtc IS NULL AND (u.Scope = 'STANDING' OR u.TradingDate = @P2)
             UNION
             SELECT s.BotId, i.Symbol FROM trd.ScannerSuggestion s JOIN ref.Instrument i ON i.InstrumentId = s.InstrumentId
             WHERE s.Env = @P1 AND s.TradingDate = @P2;",
            &[&env, &day],
        )
        .await?
        .into_results()
        .await?;
    let taken = sets.pop().unwrap_or_default();
    let bots = sets.pop().unwrap_or_default();
    Ok(ScanContext {
        bots: bots
            .iter()
            .map(|r| Ok((id(r, 0, "BotId")?, text(r, 1, "Name")?)))
            .collect::<Result<_, StoreError>>()?,
        taken: taken
            .iter()
            .map(|r| Ok((id(r, 0, "BotId")?, text(r, 1, "Symbol")?)))
            .collect::<Result<_, StoreError>>()?,
    })
}
