//! The one WebSocket at `/api/v1/ws` (Doc 4, 4.5). Events are hints and REST is the truth: delivery is at most once,
//! a connection that falls 256 messages behind is closed with 1013 and the UI refetches, and quotes go only for
//! the symbols on screen, at most 4 a second each. The connection closes with 1008 when its session ends.

use crate::auth::Sessions;
use crate::types::{Env, LiveBar, LivePrice, WsClientMessage, WsMessage, WsType};
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use chrono::Utc;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::time::Instant;

/// Messages a connection may fall behind before it is closed.
pub const BUFFER: usize = 256;
/// The server pings this often; the UI shows Disconnected after 30 seconds of silence.
pub const PING_EVERY: Duration = Duration::from_secs(15);
/// At most 4 quotes a second per symbol: a newer quote waits this long after the last one sent, and only the newest
/// waiting one goes.
pub const QUOTE_EVERY: Duration = Duration::from_millis(250);
/// The most symbols one connection follows; the market data feed has 48 lines (Doc 8).
pub const MAX_SYMBOLS: usize = 100;
/// The longest message the UI may send.
pub const MAX_CLIENT_MESSAGE: usize = 4096;

/// Close codes (RFC 6455): 1001 going away, 1008 policy (the session ended), 1013 try again later.
pub const CLOSE_GOING_AWAY: u16 = 1001;
pub const CLOSE_SESSION_ENDED: u16 = 1008;
pub const CLOSE_BEHIND: u16 = 1013;

/// One event for the dashboards that are open.
#[derive(Debug, Clone)]
pub struct Event {
    pub kind: WsType,
    pub env: Option<Env>,
    /// Quotes and bars are for one symbol, and only reach the connections that follow it.
    pub symbol: Option<String>,
    pub data: serde_json::Value,
}

/// Where the service publishes events. Cloning it is cheap.
#[derive(Clone)]
pub struct Hub {
    tx: broadcast::Sender<Event>,
    /// Each symbol's newest price, for the quote route: a page that opens between two quotes still has one.
    prices: Arc<Mutex<HashMap<String, LivePrice>>>,
}

impl Default for Hub {
    fn default() -> Self {
        Hub {
            tx: broadcast::channel(BUFFER).0,
            prices: Arc::default(),
        }
    }
}

impl Hub {
    /// Sends to every open connection; nobody listening is fine.
    pub fn publish(&self, ev: Event) {
        let _ = self.tx.send(ev);
    }

    /// A symbol's newest price from the market data session: kept for the quote route and sent to the pages that
    /// follow the symbol. An older price than the one kept is dropped.
    pub fn price(&self, p: LivePrice) {
        {
            let mut prices = self.prices.lock().expect("the prices lock");
            if prices
                .get(&p.symbol)
                .is_some_and(|had| had.at_utc > p.at_utc)
            {
                return;
            }
            prices.insert(p.symbol.clone(), p.clone());
        }
        self.publish(Event {
            kind: WsType::Quote,
            env: None,
            symbol: Some(p.symbol.clone()),
            data: serde_json::to_value(&p).expect("a price serializes"),
        });
    }

    /// A complete 1-minute bar, for the pages that follow its symbol: their chart asks for its bars again.
    pub fn bar(&self, b: LiveBar) {
        self.publish(Event {
            kind: WsType::Bar,
            env: None,
            symbol: Some(b.symbol.clone()),
            data: serde_json::to_value(&b).expect("a bar serializes"),
        });
    }

    /// The newest price kept for a symbol.
    pub fn last_price(&self, symbol: &str) -> Option<LivePrice> {
        self.prices
            .lock()
            .expect("the prices lock")
            .get(symbol)
            .cloned()
    }

    /// Forgets every kept price, so the next page sees none until one comes. The browser tests start from this.
    pub fn forget_prices(&self) {
        self.prices.lock().expect("the prices lock").clear();
    }

    pub fn connections(&self) -> usize {
        self.tx.receiver_count()
    }

    fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }
}

struct Conn {
    socket: WebSocket,
    seq: u64,
}

impl Conn {
    async fn send(&mut self, kind: WsType, env: Option<Env>, data: serde_json::Value) -> bool {
        let msg = WsMessage {
            kind,
            env,
            seq: self.seq,
            ts: Utc::now(),
            data,
        };
        self.seq += 1;
        let text = serde_json::to_string(&msg).expect("a WebSocket message serializes");
        self.socket.send(Message::Text(text.into())).await.is_ok()
    }

    async fn close(mut self, code: u16, reason: &'static str) {
        let _ = self
            .socket
            .send(Message::Close(Some(CloseFrame {
                code,
                reason: reason.into(),
            })))
            .await;
    }
}

fn followed(ev: &Event) -> bool {
    matches!(ev.kind, WsType::Quote | WsType::Bar)
}

/// Runs one connection until it closes. `session` is its cookie value.
pub async fn run(socket: WebSocket, hub: Hub, sessions: Arc<Sessions>, session: String) {
    let mut rx = hub.subscribe();
    let mut ended = sessions.changes();
    let mut c = Conn { socket, seq: 0 };
    if !c
        .send(
            WsType::Hello,
            None,
            serde_json::json!({ "serverTime": Utc::now() }),
        )
        .await
    {
        return;
    }
    let mut symbols: HashSet<String> = HashSet::new();
    let mut waiting: HashMap<String, Event> = HashMap::new();
    let mut last_quote: HashMap<String, Instant> = HashMap::new();
    let start = Instant::now();
    let mut ping = tokio::time::interval_at(start + PING_EVERY, PING_EVERY);
    let mut flush = tokio::time::interval(QUOTE_EVERY / 5);
    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            changed = ended.changed() => {
                if changed.is_err() || sessions.peek(&session).is_none() {
                    return c.close(CLOSE_SESSION_ENDED, "session ended").await;
                }
            }
            ev = rx.recv() => match ev {
                Ok(ev) => {
                    if followed(&ev) {
                        let Some(sym) = ev.symbol.clone().filter(|s| symbols.contains(s)) else { continue };
                        if ev.kind == WsType::Quote {
                            let due = last_quote.get(&sym).is_none_or(|t| t.elapsed() >= QUOTE_EVERY);
                            if !due {
                                waiting.insert(sym, ev);
                                continue;
                            }
                            last_quote.insert(sym.clone(), Instant::now());
                            waiting.remove(&sym);
                        }
                    }
                    if !c.send(ev.kind, ev.env, ev.data).await { return; }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    return c.close(CLOSE_BEHIND, "fell behind; refetch and reconnect").await;
                }
                Err(broadcast::error::RecvError::Closed) => {
                    return c.close(CLOSE_GOING_AWAY, "service stopping").await;
                }
            },
            msg = c.socket.recv() => match msg {
                Some(Ok(Message::Text(t))) => {
                    let reply = if t.as_str().len() > MAX_CLIENT_MESSAGE {
                        Some((WsType::Error, serde_json::json!({ "detail": "message too long" })))
                    } else {
                        match serde_json::from_str::<WsClientMessage>(t.as_str()) {
                            Ok(WsClientMessage::Ping) => Some((WsType::Pong, serde_json::Value::Null)),
                            Ok(WsClientMessage::Subscribe { symbols: s }) => {
                                for sym in s {
                                    if symbols.len() >= MAX_SYMBOLS { break; }
                                    symbols.insert(sym);
                                }
                                None
                            }
                            Ok(WsClientMessage::Unsubscribe { symbols: s }) => {
                                for sym in &s {
                                    symbols.remove(sym);
                                    waiting.remove(sym);
                                }
                                None
                            }
                            Err(e) => Some((WsType::Error, serde_json::json!({ "detail": e.to_string() }))),
                        }
                    };
                    if let Some((kind, data)) = reply
                        && !c.send(kind, None, data).await
                    {
                        return;
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                Some(Ok(_)) => {}
            },
            _ = ping.tick() => {
                if sessions.peek(&session).is_none() {
                    return c.close(CLOSE_SESSION_ENDED, "session ended").await;
                }
                if c.socket.send(Message::Ping(Default::default())).await.is_err() { return; }
            }
            _ = flush.tick(), if !waiting.is_empty() => {
                let due: Vec<String> = waiting
                    .keys()
                    .filter(|s| last_quote.get(*s).is_none_or(|t| t.elapsed() >= QUOTE_EVERY))
                    .cloned()
                    .collect();
                for sym in due {
                    if let Some(ev) = waiting.remove(&sym) {
                        last_quote.insert(sym, Instant::now());
                        if !c.send(ev.kind, ev.env, ev.data).await { return; }
                    }
                }
            }
        }
    }
}
