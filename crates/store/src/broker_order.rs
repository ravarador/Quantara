//! `trd.BrokerOrder` (Doc 3; Doc 8, 8.6): the order number IBKR knows an intent by, saved before the order is
//! sent, so that a start after a stop knows which numbers are used and which intents may already have left.

use crate::book::Env;
use crate::{Client, StoreError};
use tiberius::Uuid;

/// Where an order number belongs: IBKR counts them for each client id of an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub env: Env,
    /// IBKR's account code, such as `DU1234567`.
    pub account_code: String,
    pub client_id: i32,
}

/// Why a number wasn't saved.
#[derive(Debug)]
pub enum SaveError {
    /// The intent already has another number, or the number belongs to another intent. Nothing was written.
    Taken,
    Store(StoreError),
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveError::Taken => {
                write!(
                    f,
                    "the order number or the intent is already saved with another"
                )
            }
            SaveError::Store(e) => write!(f, "{e}"),
        }
    }
}

/// Saves an intent's order number. Saving the same pair again, after an answer that was lost, changes nothing.
/// The intent's own row must be there already: it is written down before the order is sent.
pub async fn save(
    c: &mut Client,
    s: &Session,
    intent: u128,
    order_id: i32,
) -> Result<(), SaveError> {
    let rows = c
        .query(
            "SET NOCOUNT ON;
             INSERT trd.BrokerOrder (IntentId, Env, BrokerAccountCode, ClientId, BrokerOrderId)
             SELECT @P1, @P2, @P3, @P4, @P5
             WHERE NOT EXISTS (SELECT 1 FROM trd.BrokerOrder WHERE IntentId = @P1)
               AND NOT EXISTS (SELECT 1 FROM trd.BrokerOrder
                               WHERE Env = @P2 AND BrokerAccountCode = @P3 AND ClientId = @P4
                                 AND BrokerOrderId = @P5);
             SELECT COUNT(*) FROM trd.BrokerOrder
             WHERE IntentId = @P1 AND Env = @P2 AND BrokerAccountCode = @P3 AND ClientId = @P4
               AND BrokerOrderId = @P5;",
            &[
                &Uuid::from_u128(intent),
                &s.env.name(),
                &s.account_code.as_str(),
                &s.client_id,
                &order_id,
            ],
        )
        .await
        .map_err(|e| SaveError::Store(e.into()))?
        .into_first_result()
        .await
        .map_err(|e| SaveError::Store(e.into()))?;
    match rows.first().and_then(|r| r.get::<i32, _>(0)) {
        Some(1) => Ok(()),
        _ => Err(SaveError::Taken),
    }
}

/// What a start needs from the numbers saved before it (8.6).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Before {
    /// The largest number saved for this session's account and client id.
    pub last: Option<i32>,
    /// The intents with a saved number whose order hasn't ended, oldest first: each may have left, so none is
    /// sent again.
    pub open: Vec<u128>,
}

pub async fn before(c: &mut Client, s: &Session) -> Result<Before, StoreError> {
    let last = c
        .query(
            "SELECT MAX(BrokerOrderId) FROM trd.BrokerOrder
             WHERE Env = @P1 AND BrokerAccountCode = @P2 AND ClientId = @P3;",
            &[&s.env.name(), &s.account_code.as_str(), &s.client_id],
        )
        .await?
        .into_first_result()
        .await?
        .first()
        .and_then(|r| r.get::<i32, _>(0));
    let rows = c
        .query(
            "SELECT b.IntentId
             FROM trd.BrokerOrder b
             LEFT JOIN trd.OrderState s ON s.IntentId = b.IntentId
             WHERE b.Env = @P1 AND b.BrokerAccountCode = @P2
               AND (s.Status IS NULL
                    OR s.Status IN ('PENDING_SUBMIT', 'SUBMITTED', 'WORKING', 'PARTIALLY_FILLED', 'UNKNOWN'))
             ORDER BY b.Seq;",
            &[&s.env.name(), &s.account_code.as_str()],
        )
        .await?
        .into_first_result()
        .await?;
    let open = rows
        .iter()
        .map(|r| {
            r.get::<Uuid, _>(0)
                .map(|u| u.as_u128())
                .ok_or(StoreError::Shape("IntentId"))
        })
        .collect::<Result<_, _>>()?;
    Ok(Before { last, open })
}
