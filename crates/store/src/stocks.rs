//! The stocks the dashboard finds (`ref.Instrument`, UNI-1), your watchlists (`ref.Watchlist`, `ref.WatchlistItem`,
//! UNI-2), each environment's approved stocks with their monitoring and trading permissions (`trd.UniverseEntry`,
//! UNI-3), and the stored bars its charts draw (`md.Bar5s`, `md.Bar1m`, `md.BarDaily`, UNI-6), read and written as
//! `app_engine`.
//!
//! Every change writes its audit row in the same transaction. Nothing here touches an order or a position: taking a
//! stock off a list, or revoking its approval, never sells it (UNI-2), and an open position is still managed to its
//! exit (Doc 4, 4.4).

use crate::{Client, StoreError};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use rust_decimal::Decimal;
use tiberius::{Row, ToSql, Uuid};

/// Error numbers the changes here raise themselves, so the API can say which thing was missing.
pub const NO_SUCH_LIST: u32 = 51230;
pub const NO_SUCH_STOCK: u32 = 51231;
pub const NO_SUCH_BOT: u32 = 51232;
pub const PAST_DAY: u32 = 51233;
pub const NO_SUCH_ENTRY: u32 = 51234;
/// The day's universe already has the configured number of stocks (UNI-5).
pub const UNIVERSE_FULL: u32 = 51235;
/// SQL Server's duplicate key in a unique constraint (2627) or a unique index (2601).
const DUPLICATE: [u32; 2] = [2627, 2601];

/// A stock as the dashboard shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instrument {
    pub instrument_id: u128,
    pub symbol: String,
    pub exchange: String,
    pub currency: String,
    pub name: Option<String>,
}

pub(crate) const STOCK: &str = "i.InstrumentId, i.Symbol, i.PrimaryExchange, i.Currency, i.Name";

pub(crate) fn stock(r: &Row, at: usize) -> Result<Instrument, StoreError> {
    Ok(Instrument {
        instrument_id: id(r, at, "InstrumentId")?,
        symbol: text(r, at + 1, "Symbol")?,
        exchange: text(r, at + 2, "PrimaryExchange")?,
        currency: text(r, at + 3, "Currency")?,
        name: r.get::<&str, _>(at + 4).map(str::to_string),
    })
}

/// `q` for a LIKE pattern with `\` as its escape: `%`, `_` and `[` match only themselves.
pub fn like_text(q: &str) -> String {
    let mut out = String::with_capacity(q.len());
    for c in q.chars() {
        if matches!(c, '\\' | '%' | '_' | '[') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Active stocks whose symbol starts with `q` or whose name contains it, ignoring case: the symbol itself first, then
/// other symbols that start with it, then names, each by symbol with US dollars first, as [`listings`] orders them.
pub async fn search(c: &mut Client, q: &str, limit: i64) -> Result<Vec<Instrument>, StoreError> {
    let pattern = like_text(q);
    let sql = format!(
        "SELECT TOP (@P3) {STOCK} FROM ref.Instrument i
         WHERE i.SecType = 'STK' AND i.IsActive = 1
           AND (i.Symbol LIKE @P1 + '%' ESCAPE '\\' OR i.Name LIKE '%' + @P1 + '%' ESCAPE '\\')
         ORDER BY CASE WHEN i.Symbol = @P2 THEN 0 WHEN i.Symbol LIKE @P1 + '%' ESCAPE '\\' THEN 1 ELSE 2 END,
                  i.Symbol, i.Currency DESC, i.PrimaryExchange"
    );
    let rows = c
        .query(sql, &[&pattern, &q, &limit])
        .await?
        .into_first_result()
        .await?;
    rows.iter().map(|r| stock(r, 0)).collect()
}

/// The active listings of one symbol: more than one when it trades on two exchanges or in two currencies.
pub async fn listings(c: &mut Client, symbol: &str) -> Result<Vec<Instrument>, StoreError> {
    let sql = format!(
        "SELECT {STOCK} FROM ref.Instrument i
         WHERE i.SecType = 'STK' AND i.IsActive = 1 AND i.Symbol = @P1
         ORDER BY i.Currency DESC, i.PrimaryExchange"
    );
    let rows = c.query(sql, &[&symbol]).await?.into_first_result().await?;
    rows.iter().map(|r| stock(r, 0)).collect()
}

/// A stock entered by hand, until IBKR's contract search fills them in (Phase 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewInstrument<'a> {
    pub username: &'a str,
    pub symbol: &'a str,
    pub exchange: &'a str,
    pub currency: &'a str,
    pub name: Option<&'a str>,
}

/// Adds the stock with its `INSTRUMENT_ADDED` audit row; `None` when that listing is already there.
pub async fn add_instrument(
    c: &mut Client,
    n: &NewInstrument<'_>,
) -> Result<Option<Instrument>, StoreError> {
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @id UNIQUEIDENTIFIER = NEWID();
         INSERT ref.Instrument (InstrumentId, Symbol, PrimaryExchange, Currency, SecType, Name)
         VALUES (@id, @P2, @P3, @P4, 'STK', @P5);
         DECLARE @d NVARCHAR(MAX) = (SELECT @P2 AS symbol, @P3 AS exchange, @P4 AS currency, @P5 AS name,
             @P1 AS username FOR JSON PATH, WITHOUT_ARRAY_WRAPPER, INCLUDE_NULL_VALUES);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'INSTRUMENT_ADDED', @EntityType = 'Instrument',
             @EntityId = @id, @DetailsJson = @d;
         COMMIT TRANSACTION;
         SELECT {STOCK} FROM ref.Instrument i WHERE i.InstrumentId = @id;"
    );
    let p: [&dyn ToSql; 5] = [&n.username, &n.symbol, &n.exchange, &n.currency, &n.name];
    match one(c, &sql, &p).await {
        Ok(Some(r)) => Ok(Some(stock(&r, 0)?)),
        Ok(None) => Err(StoreError::Shape("the added instrument")),
        Err(e) if is_duplicate(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// A watchlist and its stocks, oldest addition first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watchlist {
    pub watchlist_id: u128,
    pub name: String,
    pub created_utc: DateTime<Utc>,
    pub items: Vec<WatchItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchItem {
    pub instrument: Instrument,
    pub added_utc: DateTime<Utc>,
}

/// Every watchlist by name, each with its stocks.
pub async fn watchlists(c: &mut Client) -> Result<Vec<Watchlist>, StoreError> {
    let sql = format!(
        "SELECT w.WatchlistId, w.Name, w.CreatedUtc FROM ref.Watchlist w ORDER BY w.Name, w.WatchlistId;
         SELECT wi.WatchlistId, wi.AddedUtc, {STOCK}
         FROM ref.WatchlistItem wi JOIN ref.Instrument i ON i.InstrumentId = wi.InstrumentId
         ORDER BY wi.AddedUtc, i.Symbol, i.InstrumentId;"
    );
    let mut sets = c.simple_query(sql).await?.into_results().await?;
    let items = sets.pop().unwrap_or_default();
    let lists = sets.pop().unwrap_or_default();
    let mut out = lists
        .iter()
        .map(|r| {
            Ok(Watchlist {
                watchlist_id: id(r, 0, "WatchlistId")?,
                name: text(r, 1, "Name")?,
                created_utc: time(r, 2, "CreatedUtc")?,
                items: Vec::new(),
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    for r in &items {
        let list = id(r, 0, "WatchlistId")?;
        let item = WatchItem {
            added_utc: time(r, 1, "AddedUtc")?,
            instrument: stock(r, 2)?,
        };
        if let Some(w) = out.iter_mut().find(|w| w.watchlist_id == list) {
            w.items.push(item);
        }
    }
    Ok(out)
}

/// What a change to a watchlist did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListChange {
    Done,
    /// Nothing to do: the stock was already on the list, or wasn't on it.
    Unchanged,
    NameTaken,
    NoSuchList,
    NoSuchStock,
}

/// Creates a watchlist with its `WATCHLIST_CREATED` audit row; its id, or `None` when the name is taken.
pub async fn create_watchlist(
    c: &mut Client,
    username: &str,
    name: &str,
) -> Result<Option<u128>, StoreError> {
    let sql = "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @id UNIQUEIDENTIFIER = NEWID();
         INSERT ref.Watchlist (WatchlistId, Name) VALUES (@id, @P2);
         DECLARE @d NVARCHAR(MAX) = (SELECT @P2 AS name, @P1 AS username FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'WATCHLIST_CREATED', @EntityType = 'Watchlist',
             @EntityId = @id, @DetailsJson = @d;
         COMMIT TRANSACTION;
         SELECT @id;";
    match one(c, sql, &[&username, &name]).await {
        Ok(Some(r)) => Ok(Some(id(&r, 0, "WatchlistId")?)),
        Ok(None) => Err(StoreError::Shape("the new watchlist's id")),
        Err(e) if is_duplicate(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Renames a watchlist, with its `WATCHLIST_RENAMED` audit row.
pub async fn rename_watchlist(
    c: &mut Client,
    username: &str,
    list: u128,
    name: &str,
) -> Result<ListChange, StoreError> {
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @was NVARCHAR(100) = (SELECT Name FROM ref.Watchlist WITH (UPDLOCK) WHERE WatchlistId = @P2);
         IF @was IS NULL THROW {NO_SUCH_LIST}, 'No such watchlist.', 1;
         IF @was = @P3 COLLATE Latin1_General_100_BIN2 BEGIN COMMIT TRANSACTION; SELECT 0; RETURN; END;
         UPDATE ref.Watchlist SET Name = @P3 WHERE WatchlistId = @P2;
         DECLARE @d NVARCHAR(MAX) = (SELECT @was AS [from], @P3 AS [to], @P1 AS username
             FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'WATCHLIST_RENAMED', @EntityType = 'Watchlist',
             @EntityId = @P2, @DetailsJson = @d;
         COMMIT TRANSACTION;
         SELECT 1;"
    );
    let list = Uuid::from_u128(list);
    list_change(c, &sql, &[&username, &list, &name]).await
}

/// Puts a stock on a watchlist, with its `WATCHLIST_ITEM_ADDED` audit row.
pub async fn add_to_watchlist(
    c: &mut Client,
    username: &str,
    list: u128,
    instrument: u128,
) -> Result<ListChange, StoreError> {
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         IF NOT EXISTS (SELECT 1 FROM ref.Watchlist WITH (UPDLOCK) WHERE WatchlistId = @P2)
             THROW {NO_SUCH_LIST}, 'No such watchlist.', 1;
         DECLARE @symbol VARCHAR(16) = (SELECT Symbol FROM ref.Instrument WHERE InstrumentId = @P3 AND SecType = 'STK');
         IF @symbol IS NULL THROW {NO_SUCH_STOCK}, 'No such stock.', 1;
         IF EXISTS (SELECT 1 FROM ref.WatchlistItem WHERE WatchlistId = @P2 AND InstrumentId = @P3)
             BEGIN COMMIT TRANSACTION; SELECT 0; RETURN; END;
         INSERT ref.WatchlistItem (WatchlistId, InstrumentId) VALUES (@P2, @P3);
         DECLARE @d NVARCHAR(MAX) = (SELECT @symbol AS symbol, LOWER(CONVERT(NCHAR(36), @P3)) AS instrumentId, @P1 AS username
             FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'WATCHLIST_ITEM_ADDED', @EntityType = 'Watchlist',
             @EntityId = @P2, @DetailsJson = @d;
         COMMIT TRANSACTION;
         SELECT 1;"
    );
    let (list, instrument) = (Uuid::from_u128(list), Uuid::from_u128(instrument));
    list_change(c, &sql, &[&username, &list, &instrument]).await
}

/// Takes a stock off a watchlist, with its `WATCHLIST_ITEM_REMOVED` audit row. Positions and orders stay as they are.
pub async fn remove_from_watchlist(
    c: &mut Client,
    username: &str,
    list: u128,
    instrument: u128,
) -> Result<ListChange, StoreError> {
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         IF NOT EXISTS (SELECT 1 FROM ref.Watchlist WITH (UPDLOCK) WHERE WatchlistId = @P2)
             THROW {NO_SUCH_LIST}, 'No such watchlist.', 1;
         DECLARE @symbol VARCHAR(16) = (SELECT i.Symbol FROM ref.WatchlistItem wi
             JOIN ref.Instrument i ON i.InstrumentId = wi.InstrumentId
             WHERE wi.WatchlistId = @P2 AND wi.InstrumentId = @P3);
         IF @symbol IS NULL BEGIN COMMIT TRANSACTION; SELECT 0; RETURN; END;
         DELETE ref.WatchlistItem WHERE WatchlistId = @P2 AND InstrumentId = @P3;
         DECLARE @d NVARCHAR(MAX) = (SELECT @symbol AS symbol, LOWER(CONVERT(NCHAR(36), @P3)) AS instrumentId, @P1 AS username
             FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'WATCHLIST_ITEM_REMOVED', @EntityType = 'Watchlist',
             @EntityId = @P2, @DetailsJson = @d;
         COMMIT TRANSACTION;
         SELECT 1;"
    );
    let (list, instrument) = (Uuid::from_u128(list), Uuid::from_u128(instrument));
    list_change(c, &sql, &[&username, &list, &instrument]).await
}

async fn list_change(
    c: &mut Client,
    sql: &str,
    p: &[&dyn ToSql],
) -> Result<ListChange, StoreError> {
    match one(c, sql, p).await {
        Ok(Some(r)) if r.get::<i32, _>(0) == Some(1) => Ok(ListChange::Done),
        Ok(_) => Ok(ListChange::Unchanged),
        Err(e) if is_duplicate(&e) => Ok(ListChange::NameTaken),
        Err(e) if code(&e) == Some(NO_SUCH_LIST) => Ok(ListChange::NoSuchList),
        Err(e) if code(&e) == Some(NO_SUCH_STOCK) => Ok(ListChange::NoSuchStock),
        Err(e) => Err(e),
    }
}

/// An environment's bot, which an approval belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bot {
    pub bot_id: u128,
    pub name: String,
    pub status: String,
}

/// One approved stock (`trd.UniverseEntry`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub entry_id: u128,
    pub bot_id: u128,
    pub bot_name: String,
    pub env: String,
    pub instrument: Instrument,
    /// `DAY` or `STANDING`.
    pub scope: String,
    /// The New York trading date of a `DAY` approval.
    pub trading_date: Option<NaiveDate>,
    pub can_monitor: bool,
    pub can_trade: bool,
    pub approved_utc: DateTime<Utc>,
    pub revoked_utc: Option<DateTime<Utc>>,
}

pub(crate) const ENTRY: &str =
    "u.UniverseEntryId, u.BotId, b.Name, u.Env, u.Scope, u.TradingDate, u.CanMonitor, u.CanTrade,
    u.ApprovedUtc, u.RevokedUtc, i.InstrumentId, i.Symbol, i.PrimaryExchange, i.Currency, i.Name";

pub(crate) const ENTRY_FROM: &str =
    "trd.UniverseEntry u JOIN trd.Bot b ON b.BotId = u.BotId AND b.Env = u.Env
    JOIN ref.Instrument i ON i.InstrumentId = u.InstrumentId";

/// The New York date of a UTC `DATETIME2` expression, as the database works it out ('Eastern Standard Time' is
/// Windows' name for New York's zone, summer time included).
pub fn ny_date(utc: &str) -> String {
    format!("CAST({utc} AT TIME ZONE 'UTC' AT TIME ZONE 'Eastern Standard Time' AS DATE)")
}

/// The database's New York date today.
pub(crate) fn today() -> String {
    ny_date("SYSUTCDATETIME()")
}

pub(crate) fn entry(r: &Row) -> Result<Entry, StoreError> {
    Ok(Entry {
        entry_id: id(r, 0, "UniverseEntryId")?,
        bot_id: id(r, 1, "BotId")?,
        bot_name: text(r, 2, "Bot.Name")?,
        env: text(r, 3, "Env")?,
        scope: text(r, 4, "Scope")?,
        trading_date: r.get::<NaiveDate, _>(5),
        can_monitor: r.get::<bool, _>(6).ok_or(StoreError::Shape("CanMonitor"))?,
        can_trade: r.get::<bool, _>(7).ok_or(StoreError::Shape("CanTrade"))?,
        approved_utc: time(r, 8, "ApprovedUtc")?,
        revoked_utc: r
            .get::<NaiveDateTime, _>(9)
            .map(|t| DateTime::from_naive_utc_and_offset(t, Utc)),
        instrument: stock(r, 10)?,
    })
}

/// [`universe`]: the day it read, New York's date today by the database's clock, the bots and the approvals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Universe {
    pub day: NaiveDate,
    pub today: NaiveDate,
    pub bots: Vec<Bot>,
    pub entries: Vec<Entry>,
}

/// The environment's bots by name, and its approvals in force on `date` (today in New York when `None`): standing
/// ones, and those for that day, not revoked.
pub async fn universe(
    c: &mut Client,
    env: &str,
    date: Option<NaiveDate>,
) -> Result<Universe, StoreError> {
    let today = today();
    let sql = format!(
        "SET NOCOUNT ON;
         DECLARE @today DATE = {today};
         DECLARE @day DATE = ISNULL(@P2, @today);
         SELECT @day, @today;
         SELECT b.BotId, b.Name, b.Status FROM trd.Bot b WHERE b.Env = @P1 ORDER BY b.Name, b.BotId;
         SELECT {ENTRY} FROM {ENTRY_FROM}
         WHERE u.Env = @P1 AND u.RevokedUtc IS NULL
           AND (u.Scope = 'STANDING' OR u.TradingDate = @day)
         ORDER BY i.Symbol, i.Currency DESC, u.Scope, u.ApprovedUtc;"
    );
    let mut sets = c.query(sql, &[&env, &date]).await?.into_results().await?;
    let entries = sets.pop().unwrap_or_default();
    let bots = sets.pop().unwrap_or_default();
    let days = sets.pop().unwrap_or_default();
    let day = |i: usize| {
        days.first()
            .and_then(|r| r.get::<NaiveDate, _>(i))
            .ok_or(StoreError::Shape("the day"))
    };
    let (day, today) = (day(0)?, day(1)?);
    let bots = bots
        .iter()
        .map(|r| {
            Ok(Bot {
                bot_id: id(r, 0, "BotId")?,
                name: text(r, 1, "Name")?,
                status: text(r, 2, "Status")?,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    let entries = entries.iter().map(entry).collect::<Result<Vec<_>, _>>()?;
    Ok(Universe {
        day,
        today,
        bots,
        entries,
    })
}

/// One approval, revoked or not, in any environment: the API checks its environment itself.
pub async fn entry_by_id(c: &mut Client, entry_id: u128) -> Result<Option<Entry>, StoreError> {
    let sql = format!("SELECT {ENTRY} FROM {ENTRY_FROM} WHERE u.UniverseEntryId = @P1");
    let e = Uuid::from_u128(entry_id);
    match one(c, &sql, &[&e]).await? {
        Some(r) => Ok(Some(entry(&r)?)),
        None => Ok(None),
    }
}

/// An approval to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval<'a> {
    pub username: &'a str,
    pub env: &'a str,
    pub bot_id: u128,
    pub instrument_id: u128,
    /// `None` for a standing approval; the New York trading date for one day.
    pub day: Option<NaiveDate>,
    pub can_monitor: bool,
    pub can_trade: bool,
}

/// What an approval did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Approved {
    Done(Box<Entry>),
    /// That stock already has an approval in force for the same bot, scope and day.
    Already,
    NoSuchBot,
    NoSuchStock,
    /// The day is before today in New York.
    PastDay,
    /// The day's universe already has this many stocks (UNI-5).
    Full(i32),
}

/// Writes an approval with its `UNIVERSE_APPROVED` audit row.
pub async fn approve(c: &mut Client, a: &Approval<'_>) -> Result<Approved, StoreError> {
    let today = today();
    let cap = cap_check("@P4", &format!("ISNULL(@P5, {today})"), "@P6");
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         IF NOT EXISTS (SELECT 1 FROM trd.Bot WHERE BotId = @P3 AND Env = @P2) THROW {NO_SUCH_BOT}, 'No such bot.', 1;
         DECLARE @symbol VARCHAR(16) = (SELECT Symbol FROM ref.Instrument
             WHERE InstrumentId = @P4 AND SecType = 'STK' AND IsActive = 1);
         IF @symbol IS NULL THROW {NO_SUCH_STOCK}, 'No such stock.', 1;
         IF @P5 IS NOT NULL AND @P5 < {today} THROW {PAST_DAY}, 'That day has passed.', 1;
         {cap}
         DECLARE @id UNIQUEIDENTIFIER = NEWID();
         INSERT trd.UniverseEntry (UniverseEntryId, BotId, Env, InstrumentId, Scope, TradingDate, CanMonitor, CanTrade)
         VALUES (@id, @P3, @P2, @P4, CASE WHEN @P5 IS NULL THEN 'STANDING' ELSE 'DAY' END, @P5, @P6, @P7);
         DECLARE @d NVARCHAR(MAX) = (SELECT @symbol AS symbol, LOWER(CONVERT(NCHAR(36), @P4)) AS instrumentId, LOWER(CONVERT(NCHAR(36), @P3)) AS botId,
             CASE WHEN @P5 IS NULL THEN 'STANDING' ELSE 'DAY' END AS scope, @P5 AS tradingDate,
             CAST(@P6 AS BIT) AS canMonitor, CAST(@P7 AS BIT) AS canTrade, @P1 AS username
             FOR JSON PATH, WITHOUT_ARRAY_WRAPPER, INCLUDE_NULL_VALUES);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'UNIVERSE_APPROVED', @Env = @P2,
             @EntityType = 'UniverseEntry', @EntityId = @id, @DetailsJson = @d;
         COMMIT TRANSACTION;
         SELECT {ENTRY} FROM {ENTRY_FROM} WHERE u.UniverseEntryId = @id;"
    );
    let (bot, stock_id) = (Uuid::from_u128(a.bot_id), Uuid::from_u128(a.instrument_id));
    let p: [&dyn ToSql; 7] = [
        &a.username,
        &a.env,
        &bot,
        &stock_id,
        &a.day,
        &a.can_monitor,
        &a.can_trade,
    ];
    match one(c, &sql, &p).await {
        Ok(Some(r)) => Ok(Approved::Done(Box::new(entry(&r)?))),
        Ok(None) => Err(StoreError::Shape("the new approval")),
        Err(e) if is_duplicate(&e) => Ok(Approved::Already),
        Err(e) if code(&e) == Some(NO_SUCH_BOT) => Ok(Approved::NoSuchBot),
        Err(e) if code(&e) == Some(NO_SUCH_STOCK) => Ok(Approved::NoSuchStock),
        Err(e) if code(&e) == Some(PAST_DAY) => Ok(Approved::PastDay),
        Err(e) if code(&e) == Some(UNIVERSE_FULL) => Ok(Approved::Full(full_cap(&e))),
        Err(e) => Err(e),
    }
}

/// The universe cap (UNI-5) when nothing in Settings sets it: 45 stocks, plus SPY, QQQ and USD.CAD, on 48 of the
/// 100 market data lines (Doc 8, 8.4).
pub const DEFAULT_UNIVERSE_CAP: i32 = 45;

/// The cap in force: `universe.cap` in the newest GLOBAL settings, else [`DEFAULT_UNIVERSE_CAP`].
pub(crate) fn cap_sql() -> String {
    format!(
        "ISNULL((SELECT TOP (1) TRY_CAST(JSON_VALUE(SettingsJson, '$.universe.cap') AS INT) FROM ops.SettingsVersion
            WHERE Scope = 'GLOBAL' AND EffectiveFromUtc <= CAST(SYSUTCDATETIME() AS DATETIME2(3)) ORDER BY Seq DESC),
            {DEFAULT_UNIVERSE_CAP})"
    )
}

/// SQL that refuses, with [`UNIVERSE_FULL`], a monitored approval of `instrument` on `day` that would take the day's
/// universe past the cap. The universe is every stock monitored that day in any environment, standing or for the
/// day, because all three share one market data session (Doc 8, 8.4). A stock already in it adds no line.
pub(crate) fn cap_check(instrument: &str, day: &str, can_monitor: &str) -> String {
    let cap = cap_sql();
    format!(
        "DECLARE @cap INT = {cap};
         IF {can_monitor} = 1 AND NOT EXISTS (SELECT 1 FROM trd.UniverseEntry WITH (UPDLOCK, HOLDLOCK)
                WHERE InstrumentId = {instrument} AND RevokedUtc IS NULL AND CanMonitor = 1
                  AND (Scope = 'STANDING' OR TradingDate = {day}))
            AND (SELECT COUNT(DISTINCT InstrumentId) FROM trd.UniverseEntry WITH (UPDLOCK, HOLDLOCK)
                 WHERE RevokedUtc IS NULL AND CanMonitor = 1 AND (Scope = 'STANDING' OR TradingDate = {day})) >= @cap
         BEGIN
             DECLARE @full NVARCHAR(200) = CONCAT('The universe is full: ', @cap, ' stocks.');
             THROW {UNIVERSE_FULL}, @full, 1;
         END;"
    )
}

/// The cap a [`UNIVERSE_FULL`] refusal names.
pub(crate) fn full_cap(e: &StoreError) -> i32 {
    e.server_message()
        .and_then(|m| m.split(": ").nth(1))
        .and_then(|m| m.split(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(DEFAULT_UNIVERSE_CAP)
}

/// What [`set_permissions`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Changed {
    Done(Box<Entry>),
    /// No such approval in force in that environment.
    NoSuchEntry,
    /// Monitoring it again would take the day's universe past this many stocks (UNI-5).
    Full(i32),
}

/// Sets an approval's two permissions (UNI-3), with its `UNIVERSE_CHANGED` audit row when either changes.
pub async fn set_permissions(
    c: &mut Client,
    username: &str,
    env: &str,
    entry_id: u128,
    can_monitor: bool,
    can_trade: bool,
) -> Result<Changed, StoreError> {
    let today = today();
    let cap = cap_check("@inst", "@day", "@on");
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @m BIT, @t BIT, @symbol VARCHAR(16), @inst UNIQUEIDENTIFIER, @day DATE;
         SELECT @m = u.CanMonitor, @t = u.CanTrade, @symbol = i.Symbol, @inst = u.InstrumentId,
             @day = ISNULL(u.TradingDate, {today})
         FROM trd.UniverseEntry u WITH (UPDLOCK) JOIN ref.Instrument i ON i.InstrumentId = u.InstrumentId
         WHERE u.UniverseEntryId = @P3 AND u.Env = @P2 AND u.RevokedUtc IS NULL;
         IF @symbol IS NULL THROW {NO_SUCH_ENTRY}, 'No such approval in force.', 1;
         DECLARE @on BIT = CASE WHEN @m = 0 AND @P4 = 1 THEN 1 ELSE 0 END;
         {cap}
         IF @m <> @P4 OR @t <> @P5
         BEGIN
             UPDATE trd.UniverseEntry SET CanMonitor = @P4, CanTrade = @P5 WHERE UniverseEntryId = @P3;
             DECLARE @d NVARCHAR(MAX) = (SELECT @symbol AS symbol,
                 @m AS [canMonitor.from], CAST(@P4 AS BIT) AS [canMonitor.to],
                 @t AS [canTrade.from], CAST(@P5 AS BIT) AS [canTrade.to], @P1 AS username
                 FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
             EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'UNIVERSE_CHANGED', @Env = @P2,
                 @EntityType = 'UniverseEntry', @EntityId = @P3, @DetailsJson = @d;
         END;
         COMMIT TRANSACTION;
         SELECT {ENTRY} FROM {ENTRY_FROM} WHERE u.UniverseEntryId = @P3;"
    );
    let e = Uuid::from_u128(entry_id);
    let p: [&dyn ToSql; 5] = [&username, &env, &e, &can_monitor, &can_trade];
    match one(c, &sql, &p).await {
        Ok(Some(r)) => Ok(Changed::Done(Box::new(entry(&r)?))),
        Ok(None) => Err(StoreError::Shape("the changed approval")),
        Err(e) if code(&e) == Some(NO_SUCH_ENTRY) => Ok(Changed::NoSuchEntry),
        Err(e) if code(&e) == Some(UNIVERSE_FULL) => Ok(Changed::Full(full_cap(&e))),
        Err(e) => Err(e),
    }
}

/// Revokes an approval, with its `UNIVERSE_REVOKED` audit row; `false` when there is no such approval in force in
/// `env`. An open position in the stock is still managed to its exit: nothing here sells it. The scanner's
/// suggestion it came from goes back to PENDING while its day lasts, so it can be approved again.
pub async fn revoke(
    c: &mut Client,
    username: &str,
    env: &str,
    entry_id: u128,
) -> Result<bool, StoreError> {
    let today = today();
    let sql = format!(
        "SET NOCOUNT ON; SET XACT_ABORT ON; BEGIN TRANSACTION;
         DECLARE @symbol VARCHAR(16) = (SELECT i.Symbol FROM trd.UniverseEntry u WITH (UPDLOCK)
             JOIN ref.Instrument i ON i.InstrumentId = u.InstrumentId
             WHERE u.UniverseEntryId = @P3 AND u.Env = @P2 AND u.RevokedUtc IS NULL);
         IF @symbol IS NULL THROW {NO_SUCH_ENTRY}, 'No such approval in force.', 1;
         UPDATE trd.UniverseEntry SET RevokedUtc = SYSUTCDATETIME() WHERE UniverseEntryId = @P3;
         -- The scanner's suggestion it came from, if that day hasn't passed, can be approved again.
         UPDATE s SET Status = 'PENDING', DecidedUtc = NULL
         FROM trd.ScannerSuggestion s JOIN trd.UniverseEntry u ON u.SuggestionId = s.SuggestionId
         WHERE u.UniverseEntryId = @P3 AND s.Status IN ('APPROVED_DAY', 'APPROVED_STANDING') AND s.TradingDate >= {today};
         DECLARE @d NVARCHAR(MAX) = (SELECT @symbol AS symbol, @P1 AS username FOR JSON PATH, WITHOUT_ARRAY_WRAPPER);
         EXEC ops.usp_AppendAudit @Actor = 'USER', @Action = 'UNIVERSE_REVOKED', @Env = @P2,
             @EntityType = 'UniverseEntry', @EntityId = @P3, @DetailsJson = @d;
         COMMIT TRANSACTION;
         SELECT 1;"
    );
    let e = Uuid::from_u128(entry_id);
    match one(c, &sql, &[&username, &env, &e]).await {
        Ok(_) => Ok(true),
        Err(e) if code(&e) == Some(NO_SUCH_ENTRY) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Which stored bars a chart asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interval {
    /// `md.Bar5s`, kept 90 days.
    FiveSeconds,
    /// `md.Bar1m`.
    OneMinute,
    /// `md.BarDaily`.
    OneDay,
}

/// One stored bar. A daily bar starts at midnight UTC of its trading date and is labelled `HISTORICAL`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bar {
    pub start_utc: DateTime<Utc>,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
    /// `LIVE`, `DELAYED` or `HISTORICAL`.
    pub label: String,
}

/// The stock's bars that start from `from` to before `to`, oldest first, at most `limit` of the newest ones.
pub async fn bars(
    c: &mut Client,
    instrument: u128,
    interval: Interval,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<Bar>, StoreError> {
    let (table, start, label) = match interval {
        Interval::FiveSeconds => ("md.Bar5s", "BarStartUtc", "PriceLabel"),
        Interval::OneMinute => ("md.Bar1m", "BarStartUtc", "PriceLabel"),
        Interval::OneDay => (
            "md.BarDaily",
            "CAST(TradingDate AS DATETIME2(0))",
            "'HISTORICAL'",
        ),
    };
    let sql = format!(
        "SELECT s, [Open], High, Low, [Close], Volume, Label FROM (
             SELECT TOP (@P4) {start} AS s, [Open], High, Low, [Close], Volume, {label} AS Label
             FROM {table} WHERE InstrumentId = @P1 AND {start} >= @P2 AND {start} < @P3
             ORDER BY {start} DESC) newest
         ORDER BY s"
    );
    let (i, from, to) = (
        Uuid::from_u128(instrument),
        from.naive_utc(),
        to.naive_utc(),
    );
    let rows = c
        .query(sql, &[&i, &from, &to, &limit])
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| {
            Ok(Bar {
                start_utc: time(r, 0, "BarStartUtc")?,
                open: dec(r, 1, "Open")?,
                high: dec(r, 2, "High")?,
                low: dec(r, 3, "Low")?,
                close: dec(r, 4, "Close")?,
                volume: dec(r, 5, "Volume")?,
                label: text(r, 6, "PriceLabel")?,
            })
        })
        .collect()
}

/// Runs a batch and returns the first row of its last result, if any.
pub(crate) async fn one(
    c: &mut Client,
    sql: &str,
    p: &[&dyn ToSql],
) -> Result<Option<Row>, StoreError> {
    let mut sets = c.query(sql, p).await?.into_results().await?;
    Ok(sets.pop().and_then(|rows| rows.into_iter().next()))
}

pub(crate) fn code(e: &StoreError) -> Option<u32> {
    match e {
        StoreError::Db(e) => e.code(),
        _ => None,
    }
}

pub(crate) fn is_duplicate(e: &StoreError) -> bool {
    code(e).is_some_and(|c| DUPLICATE.contains(&c))
}

pub(crate) fn text(r: &Row, i: usize, what: &'static str) -> Result<String, StoreError> {
    r.get::<&str, _>(i)
        .map(str::to_string)
        .ok_or(StoreError::Shape(what))
}

pub(crate) fn dec(r: &Row, i: usize, what: &'static str) -> Result<Decimal, StoreError> {
    r.get::<Decimal, _>(i).ok_or(StoreError::Shape(what))
}

pub(crate) fn id(r: &Row, i: usize, what: &'static str) -> Result<u128, StoreError> {
    r.get::<Uuid, _>(i)
        .map(|u| u.as_u128())
        .ok_or(StoreError::Shape(what))
}

pub(crate) fn time(r: &Row, i: usize, what: &'static str) -> Result<DateTime<Utc>, StoreError> {
    r.get::<NaiveDateTime, _>(i)
        .map(|t| DateTime::from_naive_utc_and_offset(t, Utc))
        .ok_or(StoreError::Shape(what))
}

#[cfg(test)]
mod tests {
    use super::like_text;

    #[test]
    fn like_wildcards_match_only_themselves() {
        assert_eq!(like_text("AAPL"), "AAPL");
        assert_eq!(like_text("50%_[x]\\"), "50\\%\\_\\[x]\\\\");
    }
}
