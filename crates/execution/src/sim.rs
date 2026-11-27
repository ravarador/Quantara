use domain::{Env, OrderIntent, Virtual};
use ports::{AdapterError, ExecutionAdapter, SubmitAck};
use std::sync::Mutex;

/// The simulator's adapter, for Virtual accounts only: there is no `ExecutionAdapter<Paper>` or
/// `ExecutionAdapter<Live>` for it, so a Paper or Live account can't be given it.
///
/// It accepts every order and keeps it. Fills come from the simulator in Stage 5's B24, through the actor's event
/// stream in B26.
#[derive(Debug, Default)]
pub struct SimAdapter {
    sent: Mutex<Vec<OrderIntent<Virtual>>>,
}

impl SimAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every order it accepted, in order.
    pub fn sent(&self) -> Vec<OrderIntent<Virtual>> {
        self.sent.lock().unwrap().clone()
    }
}

impl ExecutionAdapter<Virtual> for SimAdapter {
    async fn submit(&self, intent: &OrderIntent<Virtual>) -> Result<SubmitAck, AdapterError> {
        self.sent.lock().unwrap().push(intent.clone());
        Ok(SubmitAck {
            env: Env::Virtual,
            intent: intent.id,
        })
    }
}
