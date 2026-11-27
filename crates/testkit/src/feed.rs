use crate::days::BuiltDay;
use domain::{MarketEvent, Symbol};
use ports::{FeedError, MarketDataFeed};
use std::collections::HashMap;
use std::sync::Mutex;
use tokio::sync::mpsc;

/// What the code under test asked the feed for, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedCall {
    Subscribe(Symbol),
    Unsubscribe(Symbol),
}

/// A price feed that plays back scripted events. Each subscription gets its symbol's events in the order given,
/// then the channel closes, which is how a replay knows the day is over. A symbol with nothing scripted is refused,
/// as IBKR refuses one it doesn't know.
#[derive(Debug, Default)]
pub struct ScriptedFeed {
    scripts: HashMap<Symbol, Vec<MarketEvent>>,
    calls: Mutex<Vec<FeedCall>>,
}

impl ScriptedFeed {
    pub fn new(events: impl IntoIterator<Item = MarketEvent>) -> Self {
        let mut scripts: HashMap<Symbol, Vec<MarketEvent>> = HashMap::new();
        for e in events {
            scripts.entry(e.symbol().clone()).or_default().push(e);
        }
        ScriptedFeed {
            scripts,
            calls: Mutex::new(Vec::new()),
        }
    }

    pub fn from_day(day: &BuiltDay) -> Self {
        ScriptedFeed::new(day.events.iter().cloned())
    }

    pub fn calls(&self) -> Vec<FeedCall> {
        self.calls.lock().unwrap().clone()
    }
}

impl MarketDataFeed for ScriptedFeed {
    async fn subscribe(&self, symbol: &Symbol) -> Result<mpsc::Receiver<MarketEvent>, FeedError> {
        self.calls
            .lock()
            .unwrap()
            .push(FeedCall::Subscribe(symbol.clone()));
        let events = self
            .scripts
            .get(symbol)
            .ok_or_else(|| FeedError(format!("no prices scripted for {symbol}")))?;
        let (tx, rx) = mpsc::channel(events.len().max(1));
        for e in events {
            tx.try_send(e.clone())
                .expect("the channel holds every scripted event");
        }
        Ok(rx)
    }

    async fn unsubscribe(&self, symbol: &Symbol) {
        self.calls
            .lock()
            .unwrap()
            .push(FeedCall::Unsubscribe(symbol.clone()));
    }
}
