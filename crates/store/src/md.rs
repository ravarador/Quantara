//! What the market data hub writes (Doc 3; Doc 8, 8.4), as `app_engine`: complete bars into `md.Bar5s` and
//! `md.Bar1m`, every incomplete period into `md.DataGap`, and the backfill's IBKR history bars with the gap marked
//! backfilled.
//!
//! The engine can only insert bars, never change one (Doc 3), so every insert skips a bar that is already there:
//! writing the same bar twice, after a retry or a resubscription, leaves the first one as it was.

use crate::{Client, StoreError};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap};
use tiberius::{ToSql, Uuid};

/// SQL Server takes at most 2,100 parameters in one statement; a bar row uses 8.
const ROWS_PER_INSERT: usize = 200;

/// One bar, ready to store. Prices are as the feed built them; SQL Server keeps 6 decimals (DECIMAL(18,6)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BarRow {
    pub instrument_id: u128,
    pub start: DateTime<Utc>,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
    /// `LIVE` or `DELAYED`; `HISTORICAL` for the backfill's 1-minute bars.
    pub label: &'static str,
}

/// Where a 1-minute bar came from (`md.Bar1m.Source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Built here from twelve 5-second bars.
    Rt5sAgg,
    /// IBKR's own 1-minute TRADES bar, from the backfill.
    IbkrHist,
}

impl Source {
    pub fn db_name(self) -> &'static str {
        match self {
            Source::Rt5sAgg => "RT5S_AGG",
            Source::IbkrHist => "IBKR_HIST",
        }
    }
}

/// The active instruments the feed can subscribe to, by symbol: US stocks in US dollars, and currency pairs.
pub async fn instrument_ids(
    c: &mut Client,
    symbols: &[&str],
) -> Result<HashMap<String, u128>, StoreError> {
    let mut out = HashMap::new();
    for chunk in symbols.chunks(ROWS_PER_INSERT) {
        let marks: Vec<String> = (1..=chunk.len()).map(|i| format!("@P{i}")).collect();
        let sql = format!(
            "SELECT Symbol, InstrumentId FROM ref.Instrument
             WHERE IsActive = 1 AND ((SecType = 'STK' AND Currency = 'USD') OR SecType = 'CASH')
               AND Symbol IN ({})",
            marks.join(", ")
        );
        let p: Vec<&dyn ToSql> = chunk.iter().map(|s| s as &dyn ToSql).collect();
        let rows = c.query(sql, &p).await?.into_first_result().await?;
        for r in rows {
            let symbol = r.get::<&str, _>(0).ok_or(StoreError::Shape("Symbol"))?;
            let id = r
                .get::<Uuid, _>(1)
                .ok_or(StoreError::Shape("InstrumentId"))?;
            out.insert(symbol.to_string(), id.as_u128());
        }
    }
    Ok(out)
}

/// Stores 5-second bars; returns how many were new.
pub async fn insert_bars_5s(c: &mut Client, rows: &[BarRow]) -> Result<u64, StoreError> {
    insert(c, "md.Bar5s", None, rows).await
}

/// Stores 1-minute bars from `source`; returns how many were new.
pub async fn insert_bars_1m(
    c: &mut Client,
    rows: &[BarRow],
    source: Source,
) -> Result<u64, StoreError> {
    insert(c, "md.Bar1m", Some(source), rows).await
}

/// Records a gap. Recording the same gap again changes nothing, so a write that is retried is harmless.
pub async fn open_gap(
    c: &mut Client,
    gap_id: u128,
    instrument_id: Option<u128>,
    from: DateTime<Utc>,
    to: Option<DateTime<Utc>>,
    reason: &str,
) -> Result<(), StoreError> {
    let sql = "IF NOT EXISTS (SELECT 1 FROM md.DataGap WHERE GapId = @P1)
               INSERT md.DataGap (GapId, InstrumentId, FromUtc, ToUtc, Reason) VALUES (@P1, @P2, @P3, @P4, @P5);";
    let (g, i) = (Uuid::from_u128(gap_id), instrument_id.map(Uuid::from_u128));
    let (f, t) = (from.naive_utc(), to.map(|t| t.naive_utc()));
    c.execute(sql, &[&g, &i, &f, &t, &reason]).await?;
    Ok(())
}

/// Stores the backfill's IBKR bars for a gap and marks it backfilled, in one transaction; returns how many bars
/// were new. A gap already marked keeps its first time.
pub async fn backfilled(c: &mut Client, gap_id: u128, rows: &[BarRow]) -> Result<u64, StoreError> {
    c.simple_query("SET XACT_ABORT ON; BEGIN TRANSACTION;")
        .await?
        .into_results()
        .await?;
    let done = async {
        let n = insert(c, "md.Bar1m", Some(Source::IbkrHist), rows).await?;
        let g = Uuid::from_u128(gap_id);
        c.execute(
            "UPDATE md.DataGap SET BackfilledUtc = SYSUTCDATETIME() WHERE GapId = @P1 AND BackfilledUtc IS NULL;",
            &[&g],
        )
        .await?;
        Ok::<u64, StoreError>(n)
    }
    .await;
    match done {
        Ok(n) => {
            c.simple_query("COMMIT TRANSACTION;")
                .await?
                .into_results()
                .await?;
            Ok(n)
        }
        Err(e) => {
            // XACT_ABORT has rolled back on a server error; this covers the rest.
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

/// A gap as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gap {
    pub gap_id: u128,
    pub instrument_id: Option<u128>,
    pub from: DateTime<Utc>,
    pub to: Option<DateTime<Utc>>,
    pub reason: String,
    pub backfilled: bool,
}

/// The gaps that touch `[from, to)`, oldest first; for the Paper checks and the dashboard.
pub async fn gaps(
    c: &mut Client,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<Gap>, StoreError> {
    let sql = "SELECT GapId, InstrumentId, FromUtc, ToUtc, Reason, CASE WHEN BackfilledUtc IS NULL THEN 0 ELSE 1 END
               FROM md.DataGap WHERE FromUtc < @P2 AND (ToUtc IS NULL OR ToUtc > @P1) ORDER BY FromUtc, GapId";
    let (f, t) = (from.naive_utc(), to.naive_utc());
    let rows = c.query(sql, &[&f, &t]).await?.into_first_result().await?;
    rows.iter()
        .map(|r| {
            Ok(Gap {
                gap_id: r
                    .get::<Uuid, _>(0)
                    .ok_or(StoreError::Shape("GapId"))?
                    .as_u128(),
                instrument_id: r.get::<Uuid, _>(1).map(|u| u.as_u128()),
                from: utc(r.get::<chrono::NaiveDateTime, _>(2))
                    .ok_or(StoreError::Shape("FromUtc"))?,
                to: utc(r.get::<chrono::NaiveDateTime, _>(3)),
                reason: r
                    .get::<&str, _>(4)
                    .ok_or(StoreError::Shape("Reason"))?
                    .to_string(),
                backfilled: r.get::<i32, _>(5).ok_or(StoreError::Shape("Backfilled"))? == 1,
            })
        })
        .collect()
}

fn utc(t: Option<chrono::NaiveDateTime>) -> Option<DateTime<Utc>> {
    t.map(|t| DateTime::from_naive_utc_and_offset(t, Utc))
}

/// Inserts the rows that aren't there yet, by (instrument, start): a repeat inside `rows` counts once.
async fn insert(
    c: &mut Client,
    table: &str,
    source: Option<Source>,
    rows: &[BarRow],
) -> Result<u64, StoreError> {
    let unique: Vec<&BarRow> = rows
        .iter()
        .map(|r| ((r.instrument_id, r.start), r))
        .collect::<BTreeMap<_, _>>()
        .into_values()
        .collect();
    let mut inserted = 0;
    for chunk in unique.chunks(ROWS_PER_INSERT) {
        let ids: Vec<Uuid> = chunk
            .iter()
            .map(|r| Uuid::from_u128(r.instrument_id))
            .collect();
        let starts: Vec<chrono::NaiveDateTime> =
            chunk.iter().map(|r| r.start.naive_utc()).collect();
        let mut p: Vec<&dyn ToSql> = Vec::with_capacity(chunk.len() * 8);
        let mut values = Vec::with_capacity(chunk.len());
        for (k, r) in chunk.iter().enumerate() {
            let n = k * 8;
            values.push(format!(
                "(@P{}, @P{}, @P{}, @P{}, @P{}, @P{}, @P{}, @P{})",
                n + 1,
                n + 2,
                n + 3,
                n + 4,
                n + 5,
                n + 6,
                n + 7,
                n + 8
            ));
            p.extend_from_slice(&[
                &ids[k] as &dyn ToSql,
                &starts[k],
                &r.open,
                &r.high,
                &r.low,
                &r.close,
                &r.volume,
                &r.label,
            ]);
        }
        let (columns, extra) = match source {
            Some(s) => (", Source", format!(", '{}'", s.db_name())),
            None => ("", String::new()),
        };
        let sql = format!(
            "INSERT {table} (InstrumentId, BarStartUtc, [Open], High, Low, [Close], Volume, PriceLabel{columns})
             SELECT v.i, v.s, v.o, v.h, v.l, v.c, v.vol, v.lbl{extra}
             FROM (VALUES {}) v (i, s, o, h, l, c, vol, lbl)
             WHERE NOT EXISTS (SELECT 1 FROM {table} b WITH (UPDLOCK, HOLDLOCK)
                               WHERE b.InstrumentId = v.i AND b.BarStartUtc = v.s);",
            values.join(", ")
        );
        let r = c.execute(sql, &p).await?;
        inserted += r.total();
    }
    Ok(inserted)
}
