//! The market data feed on IB Gateway (Doc 8, 8.2 and 8.4): [`ports::MarketDataFeed`] and [`ports::HistorySource`]
//! on its own connection, client id 12 on the paper Gateway, which places no orders.
//!
//! * **One request per instrument**, streaming, with generic tick 375 (RT Trade Volume) for stocks. Each runs in its
//!   own task, which folds ibapi's ticks into our events with [`SymbolStream`] and moves the bars on every second.
//! * **Losses** come from Gateway's codes, read once for the whole connection and passed to every instrument
//!   ([`codes::classify`]): 1100 and 2110 (link lost), 2103 (farm down) and ibapi's own reconnect each make every
//!   instrument stale at once and leave its bars incomplete; 1101 (restored, data lost) also resubmits every request,
//!   because Gateway dropped them (8.4). A request whose connection was lost is opened again once ibapi has
//!   reconnected.
//! * **Per instrument**, 10167, 10089 to 10091, 354 and 10197 mean no live prices for it: it is labelled delayed and stale.
//! * **History** for the backfill: 1-minute TRADES bars, regular hours, through one [`HistoryBudget`] for the login
//!   (500 ms apart, at most 10 open, 8.5).
//!
//! Nothing here can place, modify or cancel an order: the connection only asks for prices and history.

use crate::codes::{self, Response};
use crate::connect::Hello;
use crate::env::IbkrEnv;
use crate::gateway::GatewayError;
use crate::pacing::{self, HistoryBudget, Request, Size, What};
use crate::stream::{self, Kind, RT_TRADE_VOLUME, StreamStats, SymbolStream};
use chrono::{DateTime, Utc};
use domain::{Bar, GapReason, MarketEvent, PriceLabel, Symbol};
use futures_util::StreamExt;
use ibapi::contracts::Contract;
use ibapi::market_data::historical::{BarSize, BarTimestamp, WhatToShow};
use ibapi::market_data::realtime::TickTypes;
use ibapi::market_data::{MarketDataType, TradingHours};
use ibapi::subscriptions::SubscriptionItem;
use ibapi::{Client, RateLimiter};
use ports::{FeedError, HistorySource, MarketDataFeed};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Semaphore, broadcast, mpsc, oneshot};

/// Events waiting for the hub, per instrument. A full queue holds the instrument's reader back; nothing is dropped.
pub const EVENT_QUEUE: usize = 4096;

/// How long a refused request waits before it is sent again.
pub const RETRY: Duration = Duration::from_secs(5);

/// IBKR's notice that it is sending delayed prices because the account has no live ones for this instrument.
pub const DELAYED_INSTEAD: i32 = 10167;

/// How long a history request may take.
pub const HISTORY_TIMEOUT: Duration = Duration::from_secs(60);

/// The PC's clock in Unix milliseconds; the tests move it themselves.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// The PC's wall clock.
pub fn wall_clock() -> Clock {
    Arc::new(|| Utc::now().timestamp_millis())
}

/// What happened to the whole connection, for every instrument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    /// Data was lost: every instrument is stale and its bars incomplete.
    Lost(GapReason),
    /// Gateway dropped every request (1101): send them again.
    Resubscribe,
}

/// What Gateway's code means for the feed, if anything.
pub fn link_for(code: i32, text: &str) -> Option<Link> {
    match codes::classify(code, text) {
        Response::LinkDown => Some(Link::Lost(GapReason::LinkLost)),
        Response::ResubscribeAll => Some(Link::Resubscribe),
        Response::Reconnect => Some(Link::Lost(GapReason::Reconnected)),
        Response::DataFarmDown => Some(Link::Lost(GapReason::FarmDown)),
        _ => None,
    }
}

/// The contract IBKR knows the instrument by: a US stock routed SMART in USD, or the USD.CAD pair on IDEALPRO.
pub fn contract_for(symbol: &Symbol) -> Contract {
    match Kind::of(symbol) {
        Kind::Fx => Contract::forex("USD", "CAD").build(),
        Kind::Stock => Contract::stock(symbol.as_str()).build(),
    }
}

struct Running {
    stop: oneshot::Sender<()>,
}

/// The feed on one Gateway connection.
pub struct IbkrFeed {
    client: Arc<Client>,
    links: broadcast::Sender<Link>,
    running: Mutex<HashMap<Symbol, Running>>,
    stats: Arc<Mutex<HashMap<Symbol, StreamStats>>>,
    clock: Clock,
    budget: Arc<Mutex<HistoryBudget>>,
    history_open: Arc<Semaphore>,
    history_timeout: Duration,
    /// Ask IBKR for delayed prices where it has no live ones, and take them as prices, labelled delayed.
    delayed: bool,
}

impl IbkrFeed {
    /// Connects to environment `E`'s Gateway on this PC on its market data client id (12 on Paper, 8.2).
    pub async fn connect<E: IbkrEnv>(limiter: RateLimiter) -> Result<Self, GatewayError> {
        let id = E::DATA_CLIENT_ID.ok_or_else(|| {
            GatewayError("this environment's Gateway has no market data client id".into())
        })?;
        Self::connect_to(&format!("127.0.0.1:{}", E::PORT), id, limiter, wall_clock()).await
    }

    /// Connects to a Gateway at `address`. The tests point it at a stand-in.
    pub async fn connect_to(
        address: &str,
        client_id: i32,
        limiter: RateLimiter,
        clock: Clock,
    ) -> Result<Self, GatewayError> {
        let (client, mut notices) = Client::builder()
            .address(address)
            .client_id(client_id)
            .rate_limiter(limiter)
            .one_shot_timeout(HISTORY_TIMEOUT)
            .connect_with_notice_stream()
            .await
            .map_err(|e| GatewayError(e.to_string()))?;
        let (links, _) = broadcast::channel(256);
        let tx = links.clone();
        tokio::spawn(async move {
            while let Some(n) = notices.next().await {
                if let Some(l) = link_for(n.code, &n.message) {
                    // No instrument subscribed yet is not an error.
                    let _ = tx.send(l);
                }
            }
        });
        Ok(IbkrFeed {
            client: Arc::new(client),
            links,
            running: Mutex::new(HashMap::new()),
            stats: Arc::new(Mutex::new(HashMap::new())),
            clock,
            budget: Arc::new(Mutex::new(HistoryBudget::new())),
            history_open: Arc::new(Semaphore::new(pacing::MAX_OPEN_LARGE)),
            history_timeout: HISTORY_TIMEOUT,
            delayed: false,
        })
    }

    /// What Gateway said when the connection opened, for the checks at connect (8.3, Doc 8's test 1).
    pub async fn hello(&self) -> Hello {
        let accounts = match self.client.managed_accounts().await {
            Ok(list) => list,
            Err(_) => self.client.handshake_managed_accounts().to_vec(),
        };
        Hello {
            server_version: self.client.server_version(),
            accounts,
            next_order_id: self.client.next_order_id(),
        }
    }

    /// Gateway's own settings (8.3).
    pub async fn config(&self) -> Result<ibapi::config::Config, GatewayError> {
        self.client
            .config()
            .await
            .map_err(|e| GatewayError(e.to_string()))
    }

    /// How many instruments are subscribed: one market data line each (8.4).
    pub fn lines(&self) -> usize {
        self.running.lock().unwrap().len()
    }

    /// Each instrument's counts so far, for the logs and the Paper checks (8.14 #2).
    pub fn stats(&self) -> HashMap<Symbol, StreamStats> {
        self.stats.lock().unwrap().clone()
    }

    /// The client, for the Paper checks that ask IBKR for its own bars (8.14 #3 and #4).
    pub fn client(&self) -> &Arc<Client> {
        &self.client
    }

    /// Whether the connection is still usable: false once ibapi gave up reconnecting, or was shut down.
    pub fn is_connected(&self) -> bool {
        self.client.is_connected()
    }

    /// Resolves once ibapi has given up reconnecting this connection, or it was shut down: from then on every request
    /// fails, so the service opens a new one (Doc 8, 8.9). A drop that ibapi repairs on its own never resolves it.
    pub async fn ended(&self) -> String {
        loop {
            match self.client.wait_connected().await {
                Err(e) => return e.to_string(),
                Ok(()) => {
                    // Connected: look again in a second, as ibapi has no signal for a connection that drops.
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }

    /// How far this PC's clock is from IBKR's server time, in milliseconds (RISK-3's Clock check, Doc 10, 10.5).
    ///
    /// IB Gateway's answer can be up to about a second old: it moves on about once a second, so one reading taken
    /// at a bad moment makes a PC that is right look a second ahead. So this asks [`SKEW_READINGS`] times,
    /// [`SKEW_READING_GAP`] apart, and keeps the freshest answer ([`freshest_offset_ms`]). A reading that fails
    /// after the first is left out; the first failing is the error.
    pub async fn clock_skew_ms(&self) -> Result<u64, GatewayError> {
        let mut offsets = Vec::with_capacity(SKEW_READINGS);
        for n in 0..SKEW_READINGS {
            if n > 0 {
                tokio::time::sleep(SKEW_READING_GAP).await;
            }
            match self.clock_offset_ms().await {
                Ok(o) => offsets.push(o),
                Err(e) if offsets.is_empty() => return Err(e),
                Err(_) => break,
            }
        }
        Ok(freshest_offset_ms(&offsets).unsigned_abs())
    }

    /// One reading of IBKR's time against this PC's ([`offset_ms`]).
    async fn clock_offset_ms(&self) -> Result<i64, GatewayError> {
        let sent = (self.clock)();
        let server =
            tokio::time::timeout(Duration::from_secs(10), self.client.server_time_millis())
                .await
                .map_err(|_| GatewayError("IBKR's time: no answer in 10 s".into()))?
                .map_err(|e| GatewayError(format!("IBKR's time: {e}")))?;
        let received = (self.clock)();
        let server_ms = i64::try_from(server.unix_timestamp_nanos() / 1_000_000)
            .map_err(|_| GatewayError("IBKR's time is out of range".into()))?;
        Ok(offset_ms(sent, server_ms, received))
    }

    /// The same feed asking IBKR for delayed prices where the account has no live ones, and taking them as prices,
    /// labelled delayed (`[virtual] delayed_prices`): for the Virtual account alone. A stock's bars then come from
    /// its last-price and day-volume ticks.
    pub fn with_delayed_prices(mut self, on: bool) -> Self {
        self.delayed = on;
        self
    }

    /// The same feed with another limit on history requests; the tests shorten it.
    pub fn with_history_timeout(mut self, t: Duration) -> Self {
        self.history_timeout = t;
        self
    }
}

impl MarketDataFeed for IbkrFeed {
    async fn subscribe(&self, symbol: &Symbol) -> Result<mpsc::Receiver<MarketEvent>, FeedError> {
        let (tx, rx) = mpsc::channel(EVENT_QUEUE);
        let (stop, stopped) = oneshot::channel();
        let task = Task {
            client: self.client.clone(),
            contract: contract_for(symbol),
            stream: if self.delayed {
                SymbolStream::new(symbol.clone()).accepting_delayed()
            } else {
                SymbolStream::new(symbol.clone())
            },
            delayed: self.delayed,
            tx,
            links: self.links.subscribe(),
            clock: self.clock.clone(),
            stats: self.stats.clone(),
            refused: None,
        };
        // A second subscription replaces the first, whose task stops and cancels its request.
        let old = self
            .running
            .lock()
            .unwrap()
            .insert(symbol.clone(), Running { stop });
        if let Some(old) = old {
            let _ = old.stop.send(());
        }
        tokio::spawn(task.run(stopped));
        Ok(rx)
    }

    async fn unsubscribe(&self, symbol: &Symbol) {
        if let Some(r) = self.running.lock().unwrap().remove(symbol) {
            let _ = r.stop.send(());
        }
        self.stats.lock().unwrap().remove(symbol);
    }
}

struct Task {
    client: Arc<Client>,
    contract: Contract,
    stream: SymbolStream,
    tx: mpsc::Sender<MarketEvent>,
    links: broadcast::Receiver<Link>,
    clock: Clock,
    stats: Arc<Mutex<HashMap<Symbol, StreamStats>>>,
    /// The last refusal of live prices logged, so a repeat isn't.
    refused: Option<String>,
    /// Delayed prices are asked for and taken.
    delayed: bool,
}

/// Why one subscription's reading stopped.
enum Next {
    /// Open the request again.
    Reopen,
    /// The hub is gone, or the instrument was unsubscribed.
    Stop,
}

impl Task {
    async fn run(mut self, mut stopped: oneshot::Receiver<()>) {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let opened = {
                if self.delayed {
                    // Type 3: live prices where the account has them, delayed ones where it doesn't. Sent before
                    // every request, so it holds after a reconnect too; a failure shows in the request itself.
                    let _ = self
                        .client
                        .switch_market_data_type(MarketDataType::Delayed)
                        .await;
                }
                let b = self.client.market_data(&self.contract);
                let b = match self.stream.kind() {
                    // Delayed data has no RT Trade Volume: the bars come from the last-price and volume ticks.
                    Kind::Stock if !self.delayed => b.generic_ticks(&[RT_TRADE_VOLUME]),
                    Kind::Stock | Kind::Fx => b,
                };
                tokio::select! {
                    biased;
                    _ = &mut stopped => return,
                    r = b.subscribe() => r,
                }
            };
            let next = match opened {
                Ok(sub) => self.read(sub, &mut tick, &mut stopped).await,
                Err(e) if e.is_connection_lost() => {
                    if !self.wait_connected(&mut stopped).await {
                        return;
                    }
                    Next::Reopen
                }
                Err(_) => {
                    let ev = self.stream.on_lost(GapReason::Incomplete, self.now());
                    if !self.send(ev).await {
                        return;
                    }
                    tokio::select! {
                        biased;
                        _ = &mut stopped => return,
                        _ = tokio::time::sleep(RETRY) => Next::Reopen,
                    }
                }
            };
            if matches!(next, Next::Stop) {
                return;
            }
        }
    }

    async fn read(
        &mut self,
        mut sub: ibapi::subscriptions::Subscription<TickTypes>,
        tick: &mut tokio::time::Interval,
        stopped: &mut oneshot::Receiver<()>,
    ) -> Next {
        loop {
            let (events, next) = tokio::select! {
                biased;
                _ = &mut *stopped => return Next::Stop,
                l = self.links.recv() => match l {
                    Ok(Link::Lost(reason)) => (self.stream.on_lost(reason, self.now()), None),
                    Ok(Link::Resubscribe) => {
                        // Gateway dropped the request (1101); dropping ours sends a harmless cancel.
                        (self.stream.on_lost(GapReason::LinkLost, self.now()), Some(Next::Reopen))
                    }
                    // Missed some: data may have been lost meanwhile.
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        (self.stream.on_lost(GapReason::Incomplete, self.now()), None)
                    }
                    Err(broadcast::error::RecvError::Closed) => (Vec::new(), None),
                },
                _ = tick.tick() => {
                    self.publish_stats();
                    (self.stream.on_clock(self.now()), None)
                }
                item = sub.next() => match item {
                    Some(Ok(SubscriptionItem::Data(t))) => (self.stream.on_tick(&t, self.now()), None),
                    Some(Ok(SubscriptionItem::Notice(n))) => match codes::classify(n.code, &n.message) {
                        // 10167, "displaying delayed market data", is what was asked for: the ticks that follow
                        // carry the delayed label themselves.
                        Response::DataUnavailable if self.delayed && n.code == DELAYED_INSTEAD => {
                            (Vec::new(), None)
                        }
                        Response::DataUnavailable | Response::UnknownContract => {
                            self.log_refusal(format!("{}: {}", n.code, n.message));
                            (self.stream.on_no_live_data(self.now()), None)
                        }
                        // ibapi's in-band notice after its own reconnect.
                        Response::Reconnect => (self.stream.on_lost(GapReason::Reconnected, self.now()), None),
                        _ => (Vec::new(), None),
                    },
                    Some(Err(e)) if e.is_connection_lost() => {
                        let ev = self.stream.on_lost(GapReason::Reconnected, self.now());
                        if !self.send(ev).await || !self.wait_connected(stopped).await {
                            return Next::Stop;
                        }
                        return Next::Reopen;
                    }
                    // Another error ends this request (10197 while a live session elsewhere holds the data, say);
                    // it is sent again after a pause, so the prices come back by themselves once it ends.
                    Some(Err(e)) => {
                        self.log_refusal(e.to_string());
                        let ev = self.stream.on_lost(GapReason::Incomplete, self.now());
                        if !self.send(ev).await {
                            return Next::Stop;
                        }
                        tokio::select! {
                            biased;
                            _ = &mut *stopped => return Next::Stop,
                            _ = tokio::time::sleep(RETRY) => return Next::Reopen,
                        }
                    }
                    None => {
                        let ev = self.stream.on_lost(GapReason::Incomplete, self.now());
                        if !self.send(ev).await {
                            return Next::Stop;
                        }
                        tokio::select! {
                            biased;
                            _ = &mut *stopped => return Next::Stop,
                            _ = tokio::time::sleep(RETRY) => return Next::Reopen,
                        }
                    }
                },
            };
            if !self.send(events).await {
                return Next::Stop;
            }
            if let Some(n) = next {
                return n;
            }
        }
    }

    /// Logs why IB Gateway refused or ended this stock's prices, once in a row for the same reason.
    fn log_refusal(&mut self, why: String) {
        if first_refusal(&mut self.refused, &why) {
            tracing::warn!(
                event = "IBKR_NO_LIVE_DATA",
                symbol = %self.stream.symbol(),
                detail = %why,
                "IB Gateway refused this stock's live prices"
            );
        }
    }

    /// Waits for ibapi to reconnect; `false` if it gave up or the instrument was unsubscribed.
    async fn wait_connected(&mut self, stopped: &mut oneshot::Receiver<()>) -> bool {
        tokio::select! {
            biased;
            _ = &mut *stopped => false,
            r = self.client.wait_connected() => r.is_ok(),
        }
    }

    async fn send(&mut self, events: Vec<MarketEvent>) -> bool {
        for e in events {
            if self.tx.send(e).await.is_err() {
                return false;
            }
        }
        true
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    fn publish_stats(&self) {
        self.stats
            .lock()
            .unwrap()
            .insert(self.stream.symbol().clone(), self.stream.stats.clone());
    }
}

impl IbkrFeed {
    /// One of the history requests that may be open at once (at most 10, 8.5).
    pub(crate) async fn open_history(&self) -> Result<tokio::sync::SemaphorePermit<'_>, FeedError> {
        self.history_open
            .acquire()
            .await
            .map_err(|_| FeedError("the history requests were shut down".into()))
    }

    /// Waits until the login's budget lets `request` go, and counts it.
    pub(crate) async fn wait_for_budget(&self, request: Request) {
        loop {
            let now = (self.clock)();
            let wait = self.budget.lock().unwrap().try_send(now, request.clone());
            match wait {
                Ok(()) => return,
                Err(w) => {
                    let ms = u64::try_from(w.until_ms - now).unwrap_or(0).max(1);
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                }
            }
        }
    }

    pub(crate) fn history_timeout(&self) -> Duration {
        self.history_timeout
    }

    /// The feed's clock, in Unix milliseconds.
    pub(crate) fn now_ms(&self) -> i64 {
        (self.clock)()
    }
}

impl HistorySource for IbkrFeed {
    async fn minute_bars(
        &self,
        symbol: &Symbol,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<Bar>, FeedError> {
        if to <= from {
            return Ok(Vec::new());
        }
        let _open = self.open_history().await?;
        // Spaced by the login's budget: requests for 1-minute bars go at least 500 ms apart (8.5).
        let request = Request {
            contract_id: 0,
            exchange: "SMART".into(),
            what: What::Trades,
            params: format!("{symbol} {from} {to} 1 min RTH"),
            size: Size::Large,
        };
        self.wait_for_budget(request).await;
        let contract = contract_for(symbol);
        let (start, end) = (odt(from)?, odt(to)?);
        let fetch = self
            .client
            .historical_data(&contract, BarSize::Min)
            .what_to_show(WhatToShow::Trades)
            .trading_hours(TradingHours::Regular)
            .between(start, end)
            .fetch();
        let data = tokio::time::timeout(self.history_timeout, fetch)
            .await
            .map_err(|_| FeedError(format!("history for {symbol}: no answer in time")))?
            .map_err(|e| FeedError(format!("history for {symbol}: {e}")))?;
        let mut out = Vec::with_capacity(data.bars.len());
        for b in &data.bars {
            let start = match b.date {
                BarTimestamp::DateTime(t) => stream::at(t.unix_timestamp() * 1_000),
                BarTimestamp::Date(_) => continue,
            };
            if start < from || start >= to {
                continue;
            }
            let bar = historical_bar(symbol, start, b).ok_or_else(|| {
                FeedError(format!(
                    "history for {symbol}: a bar at {start} doesn't add up"
                ))
            })?;
            out.push(bar);
        }
        out.sort_by_key(|b| b.start);
        Ok(out)
    }
}

/// Whether a refusal of live prices for reason `why` is new for this stream: each reason is logged once in a row,
/// so a stock refused every time it is opened again doesn't fill the log.
pub fn first_refusal(last: &mut Option<String>, why: &str) -> bool {
    let new = last.as_deref() != Some(why);
    *last = Some(why.to_string());
    new
}

/// How many times [`IbkrFeed::clock_skew_ms`] asks IBKR for its time, and how long it waits between two. Five
/// readings over a second catch IB Gateway's time soon after it moved on, wherever in its second the first fell.
pub const SKEW_READINGS: usize = 5;
pub const SKEW_READING_GAP: Duration = Duration::from_millis(250);

/// How far IBKR's clock is ahead of this PC's (behind, when negative), from one request sent at `sent` and
/// answered at `received` (both this PC's Unix milliseconds) with IBKR's time `server`. IBKR read its clock
/// somewhere in between, so the offset is how far IBKR's time falls outside the request: a slow answer never looks
/// like skew.
///
/// IB Gateway may answer with a time cut to the whole second, so a time with no milliseconds stands for anywhere in
/// that second: a PC that is right would otherwise look up to a second ahead.
pub fn offset_ms(sent: i64, server: i64, received: i64) -> i64 {
    let (sent, received) = (sent.min(received), sent.max(received));
    let (low, high) = if server.rem_euclid(1_000) == 0 {
        (server, server + 999)
    } else {
        (server, server)
    };
    if high < sent {
        high - sent
    } else if low > received {
        low - received
    } else {
        0
    }
}

/// [`offset_ms`] without its direction: the skew of one reading.
pub fn skew_ms(sent: i64, server: i64, received: i64) -> u64 {
    offset_ms(sent, server, received).unsigned_abs()
}

/// The offset to believe of several readings ([`offset_ms`]): the largest. The time IBKR gives is never newer
/// than its clock, only older, by anything up to about a second. An older answer makes IBKR look further behind
/// than it is (or less far ahead), so the reading that puts IBKR furthest ahead is the one least out of date.
/// Zero when there are none.
pub fn freshest_offset_ms(offsets: &[i64]) -> i64 {
    offsets.iter().copied().max().unwrap_or(0)
}

/// One of IBKR's 1-minute TRADES bars as ours, labelled historical; `None` if its prices don't fit together.
pub fn historical_bar(
    symbol: &Symbol,
    start: DateTime<Utc>,
    b: &ibapi::market_data::historical::Bar,
) -> Option<Bar> {
    let bar = Bar {
        symbol: symbol.clone(),
        start,
        seconds: 60,
        open: stream::decimal(b.open)?,
        high: stream::decimal(b.high)?,
        low: stream::decimal(b.low)?,
        close: stream::decimal(b.close)?,
        volume: stream::decimal(b.volume)?,
        label: PriceLabel::Historical,
    };
    bar.is_consistent().then_some(bar)
}

fn odt(t: DateTime<Utc>) -> Result<time::OffsetDateTime, FeedError> {
    time::OffsetDateTime::from_unix_timestamp(t.timestamp())
        .map_err(|e| FeedError(format!("time {t}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_codes_reach_every_instrument() {
        assert_eq!(link_for(1100, ""), Some(Link::Lost(GapReason::LinkLost)));
        assert_eq!(link_for(2110, ""), Some(Link::Lost(GapReason::LinkLost)));
        assert_eq!(link_for(1101, ""), Some(Link::Resubscribe));
        assert_eq!(link_for(1300, ""), Some(Link::Lost(GapReason::Reconnected)));
        assert_eq!(link_for(-8, ""), Some(Link::Lost(GapReason::Reconnected)));
        assert_eq!(link_for(2103, ""), Some(Link::Lost(GapReason::FarmDown)));
        // Data kept, a farm back, history farms, warnings: nothing for the feed to do.
        for code in [1102, 2104, 2105, 2106, 2158, 2119, 399, 201] {
            assert_eq!(link_for(code, ""), None, "{code}");
        }
    }

    #[test]
    fn a_refusal_of_live_prices_is_logged_once_per_reason_in_a_row() {
        let mut last = None;
        let (sub, live) = (
            "10089: needs a subscription",
            "10197: competing live session",
        );
        assert!(first_refusal(&mut last, sub));
        assert!(!first_refusal(&mut last, sub), "again: not logged");
        assert!(first_refusal(&mut last, live), "another reason");
        assert!(first_refusal(&mut last, sub), "back to the first");
    }

    #[test]
    fn skew_is_how_far_ibkr_s_time_falls_outside_the_request() {
        // IBKR's clock agrees: no skew, however slow the answer.
        assert_eq!(skew_ms(1_001, 1_501, 2_001), 0);
        assert_eq!(skew_ms(1_001, 1_001, 2_001), 0, "read at the very start");
        // 2.5 s ahead, on a 100 ms round trip: 2.45 s at least.
        assert_eq!(skew_ms(10_000, 12_550, 10_100), 2_450);
        // Behind, the same.
        assert_eq!(skew_ms(10_000, 7_550, 10_100), 2_450);
        // A clock that went backwards in between still gives a number.
        assert_eq!(skew_ms(10_100, 12_550, 10_000), 2_450);
    }

    #[test]
    fn of_several_readings_the_freshest_answer_is_believed() {
        // Ravni's PC on 9 Dec: 231 ms ahead of true time, and IB Gateway's time anything up to a second old. One
        // reading a minute gave 1,020 to 1,256 ms now and then, and the Clock check went to Degraded and back all
        // day. Five readings 250 ms apart: the PC's clock at each, IBKR's true clock 231 ms behind it, and the
        // answer that much older again.
        let at = 1_764_590_400_137_i64;
        let reading = |n: i64, age: i64| {
            let pc = at + n * 250;
            offset_ms(pc, pc - 231 - age, pc + 3)
        };
        let seen = [
            reading(0, 870),
            reading(1, 120),
            reading(2, 370),
            reading(3, 620),
            reading(4, 870),
        ];
        assert_eq!(seen, [-1_101, -351, -601, -851, -1_101]);
        assert_eq!(freshest_offset_ms(&seen).unsigned_abs(), 351, "not 1,101");
        // A PC that really is 2.5 s ahead is still seen as that, whatever the answers' age.
        let ahead = [-3_400, -2_650, -2_900, -3_150, -3_400];
        assert_eq!(freshest_offset_ms(&ahead).unsigned_abs(), 2_650);
        // And one 2.5 s behind: old answers make IBKR look less far ahead, and the freshest shows the most.
        let behind = [1_600, 2_350, 2_100, 1_850, 1_600];
        assert_eq!(freshest_offset_ms(&behind).unsigned_abs(), 2_350);
        // Readings on both sides of the request are a clock that agrees.
        assert_eq!(freshest_offset_ms(&[-400, 0, -150]), 0);
        assert_eq!(freshest_offset_ms(&[-7]), -7);
        assert_eq!(freshest_offset_ms(&[]), 0);
    }

    #[test]
    fn the_offset_says_which_way_and_the_skew_how_far() {
        assert_eq!(offset_ms(10_000, 12_550, 10_100), 2_450, "IBKR ahead");
        assert_eq!(offset_ms(10_000, 7_550, 10_100), -2_450, "IBKR behind");
        assert_eq!(offset_ms(1_001, 1_501, 2_001), 0);
        assert_eq!(skew_ms(10_000, 7_550, 10_100), 2_450);
    }

    #[test]
    fn a_time_cut_to_the_second_stands_for_the_whole_second() {
        // What Ravni's PC saw: right to 54 ms, the request sent at 12:00:00.970 and answered at 12:00:01.010, and
        // IBKR's time cut to 12:00:00. Read as exact, that is about a second behind; it is no skew at all.
        let noon = 1_764_590_400_000; // a whole second
        assert_eq!(skew_ms(noon + 970, noon, noon + 1_010), 0);
        assert_eq!(
            skew_ms(noon + 1_016, noon, noon + 1_020),
            17,
            "only past the end of the second"
        );
        // A real skew still shows: 2.5 s behind is still more than 1.5 s, past Degraded.
        assert_eq!(skew_ms(noon + 2_500, noon, noon + 2_500), 1_501);
        // Ahead, the second starts where it says.
        assert_eq!(skew_ms(noon - 1_500, noon, noon - 1_400), 1_400);
    }

    #[test]
    fn stocks_go_smart_in_usd_and_the_pair_to_idealpro() {
        let c = contract_for(&Symbol::new("AAPL").unwrap());
        assert_eq!(
            (
                c.symbol.to_string(),
                c.exchange.to_string(),
                c.currency.to_string()
            ),
            ("AAPL".into(), "SMART".into(), "USD".into())
        );
        let fx = contract_for(&Symbol::new("USD.CAD").unwrap());
        assert_eq!(
            (
                fx.symbol.to_string(),
                fx.exchange.to_string(),
                fx.currency.to_string()
            ),
            ("USD".into(), "IDEALPRO".into(), "CAD".into())
        );
    }

    #[test]
    fn a_history_bar_that_does_not_add_up_is_refused() {
        use ibapi::market_data::historical::Bar as IbBar;
        let s = Symbol::new("AAPL").unwrap();
        let t = stream::at(1_796_000_040_000);
        let mk = |o, h, l, c, v| IbBar {
            date: BarTimestamp::DateTime(time::OffsetDateTime::UNIX_EPOCH),
            open: o,
            high: h,
            low: l,
            close: c,
            volume: v,
            wap: 0.0,
            count: 1,
        };
        let ok = historical_bar(&s, t, &mk(10.0, 10.5, 9.9, 10.2, 1200.0)).unwrap();
        assert_eq!(ok.label, PriceLabel::Historical);
        assert_eq!((ok.seconds, ok.volume), (60, "1200".parse().unwrap()));
        assert!(
            historical_bar(&s, t, &mk(10.0, 9.0, 9.9, 10.2, 1.0)).is_none(),
            "high below low"
        );
        assert!(
            historical_bar(&s, t, &mk(10.0, 10.5, 0.0, 10.2, 1.0)).is_none(),
            "zero low"
        );
        assert!(
            historical_bar(&s, t, &mk(10.0, 10.5, 9.9, 10.2, -1.0)).is_none(),
            "negative volume"
        );
        assert!(historical_bar(&s, t, &mk(f64::NAN, 10.5, 9.9, 10.2, 1.0)).is_none());
    }
}
