//! The strategies this build trades with, as `ref.Strategy` lists them (Doc 3), so a trade, an order and an
//! assignment can name theirs. The service lists them at a start.

use crate::{Client, StoreError};
use tiberius::Uuid;

/// One strategy version, as its row has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub code: String,
    pub version: i32,
    /// INTRADAY or MULTIDAY.
    pub horizon: &'static str,
    pub description: String,
    pub envelope_json: String,
    pub default_params_json: String,
    /// The hash of the code it runs. A change to the code needs a new version.
    pub code_hash: [u8; 32],
}

/// Adds the versions that aren't listed yet. A version listed already stays as it is: the result names those whose
/// code isn't the code the list has, which a new version should have come with.
pub async fn list(c: &mut Client, all: &[Listed]) -> Result<Vec<String>, StoreError> {
    let mut changed = Vec::new();
    for s in all {
        let hash: &[u8] = &s.code_hash;
        let row = c
            .query(
                "INSERT ref.Strategy (Code, Version, Horizon, Description, EnvelopeJson, DefaultParamsJson, CodeHash)
                 SELECT @P1, @P2, @P3, @P4, @P5, @P6, @P7
                 WHERE NOT EXISTS (SELECT 1 FROM ref.Strategy WITH (UPDLOCK, HOLDLOCK) WHERE Code = @P1 AND Version = @P2);
                 SELECT CodeHash FROM ref.Strategy WHERE Code = @P1 AND Version = @P2;",
                &[
                    &s.code,
                    &s.version,
                    &s.horizon,
                    &s.description,
                    &s.envelope_json,
                    &s.default_params_json,
                    &hash,
                ],
            )
            .await?
            .into_row()
            .await?
            .ok_or(StoreError::Shape("the strategy just listed"))?;
        if row.get::<&[u8], _>(0) != Some(hash) {
            changed.push(format!("{} v{}", s.code, s.version));
        }
    }
    Ok(changed)
}

/// Files the trades that have no strategy under the one whose entries give their reason: `reasons` has each entry
/// reason with its strategy's code. They were saved before any strategy was listed, by its first version. Returns
/// how many trades it filed.
pub async fn file_trades(c: &mut Client, reasons: &[(&str, &str)]) -> Result<u64, StoreError> {
    let mut filed = 0;
    for (reason, code) in reasons {
        let first = c
            .query(
                "SELECT TOP (1) StrategyId FROM ref.Strategy WHERE Code = @P1 ORDER BY Version;",
                &[code],
            )
            .await?
            .into_row()
            .await?
            .and_then(|r| r.get::<Uuid, _>(0));
        let Some(id) = first else { continue };
        filed += c
            .execute(
                "UPDATE trd.Trade SET EntryStrategyId = @P1 WHERE EntryStrategyId IS NULL AND EntryReason = @P2;",
                &[&id, reason],
            )
            .await?
            .total();
    }
    Ok(filed)
}
