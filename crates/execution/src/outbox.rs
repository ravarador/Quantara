//! The outbox (Doc 2, "save before acting"): an order intent is committed before any adapter sees it, and an
//! execution is committed before positions change. In production it is SQL Server's `trd.OrderIntent` and
//! `trd.Execution`, in one transaction with the risk result, the reservation and the audit row (Doc 3); here it is a
//! trait, with an in-memory store for Virtual tests and the actor's own tests.

use domain::{EnvKind, IntentId, OrderIntent};
use ports::Execution;
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex};

/// Where an intent stands, as the outbox records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntentState {
    /// Committed; not yet known to be at the broker.
    Saved,
    /// The adapter accepted it.
    Sent,
    /// The adapter refused it.
    Rejected,
    /// Found after a restart, saved but unknown to the broker. An entry is never sent again (Stage 4, S4.5).
    NeverSent,
    Cancelled,
    Filled,
}

impl IntentState {
    /// Still able to fill.
    pub fn working(self) -> bool {
        matches!(self, IntentState::Saved | IntentState::Sent)
    }
}

/// What the outbox holds, read back at a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved<E: EnvKind> {
    /// In the order they were saved.
    pub intents: Vec<(OrderIntent<E>, IntentState)>,
    /// Each exec id once, in the order they were recorded.
    pub executions: Vec<Execution>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxError(pub String);

impl fmt::Display for OutboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the outbox failed: {}", self.0)
    }
}

impl std::error::Error for OutboxError {}

pub trait Outbox<E: EnvKind>: Send + 'static {
    /// Commits a new intent as [`IntentState::Saved`]. Saving an id twice is an error.
    fn save(
        &mut self,
        intent: &OrderIntent<E>,
    ) -> impl Future<Output = Result<(), OutboxError>> + Send;

    fn set_state(
        &mut self,
        id: IntentId,
        state: IntentState,
    ) -> impl Future<Output = Result<(), OutboxError>> + Send;

    /// Commits an execution. False when its exec id is already stored, so a fill reported twice is applied once.
    fn record_execution(
        &mut self,
        e: &Execution,
    ) -> impl Future<Output = Result<bool, OutboxError>> + Send;

    fn load(&mut self) -> impl Future<Output = Result<Saved<E>, OutboxError>> + Send;
}

#[derive(Debug)]
struct Memory<E: EnvKind> {
    order: Vec<IntentId>,
    intents: BTreeMap<IntentId, (OrderIntent<E>, IntentState)>,
    executions: Vec<Execution>,
}

/// An outbox in memory. Clones share it, so a test can read it after the actor has taken its copy, and a new
/// actor built on a clone sees what the last one committed, as after a restart.
#[derive(Debug, Clone)]
pub struct MemOutbox<E: EnvKind>(Arc<Mutex<Memory<E>>>);

impl<E: EnvKind> Default for MemOutbox<E> {
    fn default() -> Self {
        MemOutbox(Arc::new(Mutex::new(Memory {
            order: Vec::new(),
            intents: BTreeMap::new(),
            executions: Vec::new(),
        })))
    }
}

impl<E: EnvKind> MemOutbox<E> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self, id: IntentId) -> Option<IntentState> {
        self.0.lock().unwrap().intents.get(&id).map(|(_, s)| *s)
    }

    pub fn executions(&self) -> Vec<Execution> {
        self.0.lock().unwrap().executions.clone()
    }
}

impl<E: EnvKind> Outbox<E> for MemOutbox<E> {
    async fn save(&mut self, intent: &OrderIntent<E>) -> Result<(), OutboxError> {
        let mut m = self.0.lock().unwrap();
        if m.intents.contains_key(&intent.id) {
            return Err(OutboxError(format!(
                "intent {} is already saved",
                intent.id
            )));
        }
        m.order.push(intent.id);
        m.intents
            .insert(intent.id, (intent.clone(), IntentState::Saved));
        Ok(())
    }

    async fn set_state(&mut self, id: IntentId, state: IntentState) -> Result<(), OutboxError> {
        let mut m = self.0.lock().unwrap();
        match m.intents.get_mut(&id) {
            Some((_, s)) => {
                *s = state;
                Ok(())
            }
            None => Err(OutboxError(format!("intent {id} was never saved"))),
        }
    }

    async fn record_execution(&mut self, e: &Execution) -> Result<bool, OutboxError> {
        let mut m = self.0.lock().unwrap();
        if m.executions.iter().any(|x| x.exec_id == e.exec_id) {
            return Ok(false);
        }
        m.executions.push(e.clone());
        Ok(true)
    }

    async fn load(&mut self) -> Result<Saved<E>, OutboxError> {
        let m = self.0.lock().unwrap();
        Ok(Saved {
            intents: m.order.iter().map(|id| m.intents[id].clone()).collect(),
            executions: m.executions.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::{
        AccountId, OrderSpec, OrderType, Paper, Purpose, RiskDecisionId, Symbol, TimeInForce,
    };
    use rust_decimal::Decimal;

    fn intent(n: u128) -> OrderIntent<Paper> {
        OrderIntent {
            id: IntentId::from_u128(n),
            account: AccountId::from_u128(1),
            bot: None,
            symbol: Symbol::new("AAPL").unwrap(),
            spec: OrderSpec::new(
                Purpose::Entry,
                Decimal::from(10),
                OrderType::Limit {
                    limit: Decimal::from(190),
                },
                TimeInForce::Day,
            )
            .unwrap(),
            risk_decision: RiskDecisionId::from_u128(n + 1000),
        }
    }

    fn exec(id: &str) -> Execution {
        Execution {
            exec_id: id.to_string(),
            intent: IntentId::from_u128(3),
            qty: Decimal::from(10),
            price: Decimal::from(190),
        }
    }

    #[tokio::test]
    async fn an_intent_is_saved_once_and_read_back_in_the_order_saved() {
        let mut o = MemOutbox::<Paper>::new();
        for n in [3, 1, 2] {
            o.save(&intent(n)).await.unwrap();
        }
        assert_eq!(
            o.save(&intent(1)).await,
            Err(OutboxError(format!(
                "intent {} is already saved",
                IntentId::from_u128(1)
            )))
        );
        o.set_state(IntentId::from_u128(1), IntentState::Sent)
            .await
            .unwrap();
        let saved = o.load().await.unwrap();
        let order: Vec<(u128, IntentState)> = saved
            .intents
            .iter()
            .map(|(i, s)| (i.id.as_u128(), *s))
            .collect();
        assert_eq!(
            order,
            vec![
                (3, IntentState::Saved),
                (1, IntentState::Sent),
                (2, IntentState::Saved)
            ]
        );
    }

    #[tokio::test]
    async fn a_state_for_an_intent_never_saved_is_an_error() {
        let mut o = MemOutbox::<Paper>::new();
        let err = o
            .set_state(IntentId::from_u128(9), IntentState::Sent)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("was never saved"), "{err}");
        assert_eq!(o.state(IntentId::from_u128(9)), None);
    }

    #[tokio::test]
    async fn an_execution_is_recorded_once_and_clones_share_the_store() {
        let mut o = MemOutbox::<Paper>::new();
        let reader = o.clone();
        assert_eq!(o.record_execution(&exec("E-1")).await, Ok(true));
        assert_eq!(o.record_execution(&exec("E-2")).await, Ok(true));
        assert_eq!(o.record_execution(&exec("E-1")).await, Ok(false));
        assert_eq!(reader.executions(), vec![exec("E-1"), exec("E-2")]);
        assert_eq!(o.load().await.unwrap().executions, reader.executions());
    }

    #[test]
    fn only_saved_and_sent_intents_can_still_fill() {
        use IntentState::*;
        let working: Vec<IntentState> = [Saved, Sent, Rejected, NeverSent, Cancelled, Filled]
            .into_iter()
            .filter(|s| s.working())
            .collect();
        assert_eq!(working, vec![Saved, Sent]);
    }
}
