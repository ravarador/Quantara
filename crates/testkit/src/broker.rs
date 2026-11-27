use domain::{BrokerEnv, OrderIntent};
use ports::{AdapterError, ExecutionAdapter, SubmitAck};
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
/// panics, because that is a mistake in the test. Fills, partial fills, cancels and Gateway messages such as 1100
/// and 10197 come with the adapter's event stream in Stage 5's B26.
#[derive(Debug)]
pub struct ScriptedBroker<E: BrokerEnv> {
    account_code: String,
    replies: Mutex<VecDeque<Reply>>,
    sent: Mutex<Vec<OrderIntent<E>>>,
}

impl<E: BrokerEnv> ScriptedBroker<E> {
    pub fn new(account_code: impl Into<String>) -> Self {
        ScriptedBroker {
            account_code: account_code.into(),
            replies: Mutex::new(VecDeque::new()),
            sent: Mutex::new(Vec::new()),
        }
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
            Some(Reply::Ack) => Ok(SubmitAck {
                env: E::ENV,
                intent: intent.id,
            }),
            Some(Reply::Reject { code, message }) => Err(AdapterError::Rejected { code, message }),
            Some(Reply::Unavailable(why)) => Err(AdapterError::Unavailable(why)),
            Some(Reply::Hang) => std::future::pending().await,
            None => panic!("ScriptedBroker: no reply scripted for intent {}", intent.id),
        }
    }
}
