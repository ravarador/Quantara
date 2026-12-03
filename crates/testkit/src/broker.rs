use domain::{BrokerEnv, IntentId, OrderIntent};
use ports::{
    AdapterError, BracketAdapter, BrokerOrder, BrokerStatus, Execution, ExecutionAdapter, SubmitAck,
};
use rust_decimal::Decimal;
use std::collections::VecDeque;
use std::sync::Mutex;

/// One scripted answer to an order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Ack,
    Reject {
        code: i32,
        message: String,
    },
    Unavailable(String),
    /// Never answers, like a Gateway that hangs (Doc 13, 13.5).
    Hang,
}

/// A stand-in for the IBKR adapter. Like it, it exists for Paper and Live only (`E: BrokerEnv`), so it can't
/// stand in for the simulator.
///
/// It answers each order with the next scripted reply and keeps every order it was sent. Running out of replies
/// panics, because that is a mistake in the test. Cancels are logged and confirmed. For a restart it reports
/// every order it accepted, as working unless cancelled, and the executions the test gave it with
/// [`ScriptedBroker::executed`]; the fills themselves reach the actor as events the test sends.
#[derive(Debug)]
pub struct ScriptedBroker<E: BrokerEnv> {
    account_code: String,
    replies: Mutex<VecDeque<Reply>>,
    sent: Mutex<Vec<OrderIntent<E>>>,
    accepted: Mutex<Vec<IntentId>>,
    cancels: Mutex<Vec<IntentId>>,
    executions: Mutex<Vec<Execution>>,
    changes: Mutex<Vec<(IntentId, Change)>>,
}

/// A change to a working order the broker was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Stop(Decimal),
    Limit(Decimal),
    Qty(Decimal),
}

impl<E: BrokerEnv> ScriptedBroker<E> {
    pub fn new(account_code: impl Into<String>) -> Self {
        ScriptedBroker {
            account_code: account_code.into(),
            replies: Mutex::new(VecDeque::new()),
            sent: Mutex::new(Vec::new()),
            accepted: Mutex::new(Vec::new()),
            cancels: Mutex::new(Vec::new()),
            executions: Mutex::new(Vec::new()),
            changes: Mutex::new(Vec::new()),
        }
    }

    /// Records a fill the broker made, for [`ExecutionAdapter::executions`] to report.
    pub fn executed(&self, e: Execution) -> &Self {
        self.executions.lock().unwrap().push(e);
        self
    }

    /// Every change to a working order it was asked for, in order.
    pub fn changes(&self) -> Vec<(IntentId, Change)> {
        self.changes.lock().unwrap().clone()
    }

    /// Every cancel it was asked for, in order.
    pub fn cancels(&self) -> Vec<IntentId> {
        self.cancels.lock().unwrap().clone()
    }

    /// Queues the answer to the next order.
    pub fn reply(&self, reply: Reply) -> &Self {
        self.replies.lock().unwrap().push_back(reply);
        self
    }

    /// The account code the adapter would check at the Gateway (Doc 8).
    pub fn account_code(&self) -> &str {
        &self.account_code
    }

    /// Every order it was sent, answered or not, in order.
    pub fn sent(&self) -> Vec<OrderIntent<E>> {
        self.sent.lock().unwrap().clone()
    }
}

impl<E: BrokerEnv> ExecutionAdapter<E> for ScriptedBroker<E> {
    async fn submit(&self, intent: &OrderIntent<E>) -> Result<SubmitAck, AdapterError> {
        self.sent.lock().unwrap().push(intent.clone());
        let reply = self.replies.lock().unwrap().pop_front();
        match reply {
            Some(Reply::Ack) => {
                self.accepted.lock().unwrap().push(intent.id);
                Ok(SubmitAck {
                    env: E::ENV,
                    intent: intent.id,
                })
            }
            Some(Reply::Reject { code, message }) => Err(AdapterError::Rejected { code, message }),
            Some(Reply::Unavailable(why)) => Err(AdapterError::Unavailable(why)),
            Some(Reply::Hang) => std::future::pending().await,
            None => panic!("ScriptedBroker: no reply scripted for intent {}", intent.id),
        }
    }

    async fn cancel(&self, intent: IntentId) -> Result<(), AdapterError> {
        self.cancels.lock().unwrap().push(intent);
        Ok(())
    }

    async fn orders(&self) -> Result<Vec<BrokerOrder>, AdapterError> {
        let cancels = self.cancels.lock().unwrap().clone();
        Ok(self
            .accepted
            .lock()
            .unwrap()
            .iter()
            .map(|&intent| BrokerOrder {
                intent,
                status: if cancels.contains(&intent) {
                    BrokerStatus::Cancelled
                } else {
                    BrokerStatus::Working
                },
            })
            .collect())
    }

    async fn executions(&self) -> Result<Vec<Execution>, AdapterError> {
        Ok(self.executions.lock().unwrap().clone())
    }
}

/// A bracket takes one scripted reply for its three legs. Changes are logged and accepted.
impl<E: BrokerEnv> BracketAdapter<E> for ScriptedBroker<E> {
    async fn submit_bracket(
        &self,
        entry: &OrderIntent<E>,
        target: &OrderIntent<E>,
        stop: &OrderIntent<E>,
    ) -> Result<[SubmitAck; 3], AdapterError> {
        let legs = [entry, target, stop];
        self.sent
            .lock()
            .unwrap()
            .extend(legs.iter().map(|i| (*i).clone()));
        let reply = self.replies.lock().unwrap().pop_front();
        match reply {
            Some(Reply::Ack) => {
                self.accepted
                    .lock()
                    .unwrap()
                    .extend(legs.iter().map(|i| i.id));
                Ok(legs.map(|i| SubmitAck {
                    env: E::ENV,
                    intent: i.id,
                }))
            }
            Some(Reply::Reject { code, message }) => Err(AdapterError::Rejected { code, message }),
            Some(Reply::Unavailable(why)) => Err(AdapterError::Unavailable(why)),
            Some(Reply::Hang) => std::future::pending().await,
            None => panic!(
                "ScriptedBroker: no reply scripted for the bracket of intent {}",
                entry.id
            ),
        }
    }

    async fn raise_stop(&self, intent: IntentId, new_stop: Decimal) -> Result<(), AdapterError> {
        self.changes
            .lock()
            .unwrap()
            .push((intent, Change::Stop(new_stop)));
        Ok(())
    }

    async fn reprice_target(
        &self,
        intent: IntentId,
        new_limit: Decimal,
    ) -> Result<(), AdapterError> {
        self.changes
            .lock()
            .unwrap()
            .push((intent, Change::Limit(new_limit)));
        Ok(())
    }

    async fn resize(&self, intent: IntentId, new_qty: Decimal) -> Result<(), AdapterError> {
        self.changes
            .lock()
            .unwrap()
            .push((intent, Change::Qty(new_qty)));
        Ok(())
    }
}
