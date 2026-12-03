//! `trd.SimShadow` (Doc 9, 9.10; Stage 5, B64): for a Paper or Live order, what the shadow simulator predicted
//! next to what IBKR did, and the reads the calibration report is made from.
//!
//! A row is written once, when the order has ended, and never changed (the table is append-only).

use crate::{Client, StoreError};
use chrono::{DateTime, NaiveDateTime, Utc};
use rust_decimal::Decimal;
use tiberius::{Row, Uuid};

/// One side of a row: the first fill, the shares filled in all and their average price.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Filled {
    pub first_fill_utc: DateTime<Utc>,
    pub qty: Decimal,
    pub avg_price: Decimal,
}

/// One order's row to save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowRow {
    pub intent: u128,
    /// `PAPER` or `LIVE`: the order's own environment.
    pub env: String,
    /// The simulator version that made the prediction.
    pub version: String,
    /// The predicted fill with the rule that made it (`Marketable`, `PriceCame`, `TradeThrough`, `Queue` or
    /// `Stop`); `None`: the simulator predicted no fill.
    pub predicted: Option<(Filled, String)>,
    /// `None`: IBKR filled nothing.
    pub actual: Option<Filled>,
    /// When IBKR said the order had ended.
    pub ended_utc: DateTime<Utc>,
}

/// Saves an order's row. Saving it again, after an answer that was lost, changes nothing: the first row stays.
pub async fn save(c: &mut Client, r: &ShadowRow) -> Result<(), StoreError> {
    let p = r.predicted.as_ref();
    c.execute(
        "SET NOCOUNT ON;
         INSERT trd.SimShadow (IntentId, Env, SimModelVersion, PredictedFirstFillUtc, PredictedQty, PredictedAvgPrice,
                               PredictedBasis, ActualFirstFillUtc, ActualQty, ActualAvgPrice, CreatedUtc)
         SELECT @P1, @P2, @P3, @P4, @P5, @P6, @P7, @P8, @P9, @P10, @P11
         WHERE NOT EXISTS (SELECT 1 FROM trd.SimShadow WHERE IntentId = @P1);",
        &[
            &Uuid::from_u128(r.intent),
            &r.env.as_str(),
            &r.version.as_str(),
            &p.map(|(f, _)| f.first_fill_utc.naive_utc()),
            &p.map_or(Decimal::ZERO, |(f, _)| f.qty),
            &p.map(|(f, _)| f.avg_price),
            &p.map(|(_, basis)| basis.as_str()),
            &r.actual.map(|f| f.first_fill_utc.naive_utc()),
            &r.actual.map_or(Decimal::ZERO, |f| f.qty),
            &r.actual.map(|f| f.avg_price),
            &r.ended_utc.naive_utc(),
        ],
    )
    .await?;
    Ok(())
}

/// One order's row as the report reads it, with the order's side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compared {
    pub intent: u128,
    pub version: String,
    pub buy: bool,
    pub predicted: Option<(Filled, String)>,
    pub actual: Option<Filled>,
}

fn filled(r: &Row, at: usize, qty: usize, price: usize) -> Result<Option<Filled>, StoreError> {
    let q = crate::journal::dec(r, qty, "Qty")?;
    if q <= Decimal::ZERO {
        return Ok(None);
    }
    Ok(Some(Filled {
        first_fill_utc: r
            .get::<NaiveDateTime, _>(at)
            .ok_or(StoreError::Shape("FirstFillUtc"))?
            .and_utc(),
        qty: q,
        avg_price: crate::journal::dec(r, price, "AvgPrice")?,
    }))
}

/// The environment's rows of orders that ended from `from` up to, not including, `to`, oldest first.
pub async fn compared(
    c: &mut Client,
    env: &str,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<Compared>, StoreError> {
    let rows = c
        .query(
            "SELECT s.IntentId, s.SimModelVersion, i.Side, s.PredictedFirstFillUtc, s.PredictedQty, s.PredictedAvgPrice,
                    s.PredictedBasis, s.ActualFirstFillUtc, s.ActualQty, s.ActualAvgPrice
             FROM trd.SimShadow AS s
             JOIN trd.OrderIntent AS i ON i.IntentId = s.IntentId AND i.Env = s.Env
             WHERE s.Env = @P1 AND s.CreatedUtc >= @P2 AND s.CreatedUtc < @P3
             ORDER BY s.CreatedUtc, s.Seq;",
            &[&env, &from.naive_utc(), &to.naive_utc()],
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| {
            let predicted = match filled(r, 3, 4, 5)? {
                Some(f) => Some((
                    f,
                    r.get::<&str, _>(6)
                        .ok_or(StoreError::Shape("PredictedBasis"))?
                        .to_string(),
                )),
                None => None,
            };
            Ok(Compared {
                intent: r
                    .get::<Uuid, _>(0)
                    .map(|u| u.as_u128())
                    .ok_or(StoreError::Shape("IntentId"))?,
                version: r.get::<&str, _>(1).unwrap_or_default().to_string(),
                buy: r.get::<&str, _>(2) == Some("BUY"),
                predicted,
                actual: filled(r, 7, 8, 9)?,
            })
        })
        .collect()
}

/// For each of the environment's orders sent from `from` up to, not including, `to` and acknowledged by IBKR:
/// the milliseconds from the send (its first `SUBMIT_REQUESTED`, or `SUBMITTED` if it has none) to IBKR's first
/// `ACKNOWLEDGED`, oldest order first. An order IBKR never acknowledged has no time and is left out.
pub async fn ack_ms(
    c: &mut Client,
    env: &str,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<i64>, StoreError> {
    let rows = c
        .query(
            "WITH o AS (
                 SELECT e.IntentId,
                        COALESCE(MIN(CASE WHEN e.EventType = 'SUBMIT_REQUESTED' THEN e.EventUtc END),
                                 MIN(CASE WHEN e.EventType = 'SUBMITTED' THEN e.EventUtc END)) AS Sent,
                        MIN(CASE WHEN e.EventType = 'ACKNOWLEDGED' AND e.Source = 'BROKER' THEN e.EventUtc END) AS Acked
                 FROM trd.OrderEvent AS e
                 WHERE e.Env = @P1
                 GROUP BY e.IntentId)
             SELECT DATEDIFF_BIG(MILLISECOND, o.Sent, o.Acked)
             FROM o
             WHERE o.Sent >= @P2 AND o.Sent < @P3 AND o.Acked IS NOT NULL
             ORDER BY o.Sent, o.IntentId;",
            &[&env, &from.naive_utc(), &to.naive_utc()],
        )
        .await?
        .into_first_result()
        .await?;
    rows.iter()
        .map(|r| r.get::<i64, _>(0).ok_or(StoreError::Shape("ack ms")))
        .collect()
}
