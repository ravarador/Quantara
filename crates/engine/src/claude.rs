//! The Messages API as the engine's [`Advisor`] (B53): the body the engine built goes as it is, and the exchange
//! comes back as an [`Answer`] to check or a [`Failure`] with its `ai.[Call]` outcome and what to book.

use crate::engine::{Advisor, Answer, Call, Failure};
use ai::client::{Billing, Claude as Client, Ended, Exchange};
use ai::request::CallSettings;
use rust_decimal::Decimal;
use std::future::Future;

/// The Messages API with the settings the engine's bodies are built with.
#[derive(Debug, Clone)]
pub struct Claude {
    client: Client,
    settings: CallSettings,
}

impl Claude {
    /// `settings` must be the engine's own (`Settings::call`), so the headers match the body.
    pub fn new(client: Client, settings: CallSettings) -> Claude {
        Claude { client, settings }
    }
}

/// What a finished exchange means to the engine. `worst_usd` is what an exchange with no `usage` books.
pub fn judge(ex: Exchange, worst_usd: Decimal) -> Result<Answer, Failure> {
    let cost = match ex.billing() {
        Billing::Usage(c) => Some(c),
        Billing::Nothing => Some(Decimal::ZERO),
        Billing::Unknown => None,
    };
    let message = match &ex.ended {
        Ended::Answer { text, .. } => {
            return Ok(Answer {
                text: text.clone(),
                cost_usd: cost.unwrap_or(worst_usd),
                exchange: Some(ex),
            });
        }
        Ended::Refusal { category } => format!(
            "the model declined (category {})",
            category.as_deref().unwrap_or("none given")
        ),
        Ended::Truncated => {
            "the answer stopped at max_tokens, so its JSON may be cut off".to_string()
        }
        Ended::Unexpected(m) | Ended::Timeout(m) => m.clone(),
        Ended::Http { message, .. } => message.clone(),
    };
    let tries = if ex.tries > 1 {
        format!(" after {} attempts", ex.tries)
    } else {
        String::new()
    };
    Err(Failure {
        outcome: ex.ended.outcome(),
        cost_usd: cost,
        message: format!("{message}{tries}"),
        exchange: Some(Box::new(ex)),
    })
}

impl Advisor for Claude {
    fn ask(&mut self, call: &Call) -> impl Future<Output = Result<Answer, Failure>> + Send {
        let client = self.client.clone();
        let settings = self.settings.clone();
        let body = call.body.clone();
        let worst = call.worst_usd;
        async move { judge(client.send(&settings, &body).await, worst) }
    }
}
