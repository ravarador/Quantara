//! The Virtual day's outside world in the service: IB Gateway's market data session, Claude and Alpha Vantage with
//! the keys stored in Settings → Secrets, and the dashboard's alerts and health page.

use crate::day::{Earnings, Gateway, Notifier};
use api::alerts::Vault;
use broker_ibkr::connect::check_hello;
use broker_ibkr::feed::{IbkrFeed, wall_clock};
use broker_ibkr::live_gateway::rate_limiter;
use domain::{Live, Paper};
use engine::engine::{Advisor, Answer, Call, Failure};
use ops::health::{Check, Env, Status};
use ops::secrets::Secret;
use std::sync::Arc;

/// The secret the AI's calls use (Doc 6, 6.8).
pub const ANTHROPIC_KEY: &str = "anthropic_api_key";
/// The secret the earnings calendar uses (Doc 8, 8.11).
pub const ALPHAVANTAGE_KEY: &str = "alphavantage_api_key";

/// Which Gateway's login supplies prices (`[market_data] session`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session {
    Paper,
    Live,
}

/// IB Gateway's market data session (Doc 8, 8.2): client id 12 on the paper Gateway. Every connection is checked
/// before it is used: a Gateway new enough, logged in to the account tradingd.toml names, of the right kind.
#[derive(Debug, Clone)]
pub struct IbkrGateway {
    pub address: String,
    pub client_id: i32,
    pub account: String,
    pub session: Session,
    /// `[virtual] delayed_prices`: ask for delayed prices where the account has no live ones, and take them,
    /// labelled delayed.
    pub delayed_prices: bool,
}

impl Gateway for IbkrGateway {
    type Feed = IbkrFeed;

    async fn connect(&self) -> Result<Arc<IbkrFeed>, String> {
        let feed =
            IbkrFeed::connect_to(&self.address, self.client_id, rate_limiter(), wall_clock())
                .await
                .map_err(|e| format!("client {} at {}: {e}", self.client_id, self.address))?;
        let hello = feed.hello().await;
        let checked = match self.session {
            Session::Paper => check_hello::<Paper>(&self.account, &hello),
            Session::Live => check_hello::<Live>(&self.account, &hello),
        };
        checked.map_err(|r| format!("refused: {r}"))?;
        Ok(Arc::new(feed.with_delayed_prices(self.delayed_prices)))
    }

    async fn ended(&self, feed: &Arc<IbkrFeed>) -> String {
        feed.ended().await
    }

    async fn skew_ms(&self, feed: &Arc<IbkrFeed>) -> Result<u64, String> {
        feed.clock_skew_ms().await.map_err(|e| e.to_string())
    }
}

/// Reads one secret on Tokio's blocking pool: the file and DPAPI both block.
async fn secret(vault: &Option<Arc<dyn Vault>>, name: &'static str) -> Result<Secret, String> {
    let Some(v) = vault.clone() else {
        return Err("this service has no secrets file".into());
    };
    match tokio::task::spawn_blocking(move || v.get(name)).await {
        Ok(Ok(Some(s))) if !s.expose().trim().is_empty() => Ok(s),
        Ok(Ok(_)) => Err(format!("no {name} is stored in Settings → Secrets")),
        Ok(Err(e)) => Err(format!("the secrets file can't be read: {e}")),
        Err(e) => Err(format!("reading the secrets file failed: {e}")),
    }
}

/// Claude with the key stored in Settings, read at each call, so a key stored or changed during the day is used
/// from the next call. Without a key the call fails at once, costing nothing, and the engine keeps its defaults.
pub struct VaultClaude {
    pub vault: Option<Arc<dyn Vault>>,
    pub settings: ai::request::CallSettings,
    /// The tests' own server; `None` is the Messages API.
    pub base: Option<String>,
}

impl Advisor for VaultClaude {
    fn ask(
        &mut self,
        call: &Call,
    ) -> impl std::future::Future<Output = Result<Answer, Failure>> + Send {
        let vault = self.vault.clone();
        let settings = self.settings.clone();
        let base = self.base.clone();
        let call = call.clone();
        async move {
            let key = secret(&vault, ANTHROPIC_KEY).await.map_err(|m| Failure {
                outcome: "HTTP_ERROR",
                cost_usd: Some(rust_decimal::Decimal::ZERO),
                message: format!("not sent: {m}"),
                exchange: None,
            })?;
            let client = match &base {
                Some(b) => ai::client::Claude::at(
                    b,
                    key,
                    ai::client::TIMEOUT,
                    ai::client::Retry::default(),
                ),
                None => ai::client::Claude::new(key),
            }
            .map_err(|e| Failure {
                outcome: "HTTP_ERROR",
                cost_usd: Some(rust_decimal::Decimal::ZERO),
                message: format!("not sent: {e}"),
                exchange: None,
            })?;
            engine::claude::Claude::new(client, settings)
                .ask(&call)
                .await
        }
    }
}

/// Alpha Vantage with the key stored in Settings, read each morning.
pub struct VaultEarnings {
    pub vault: Option<Arc<dyn Vault>>,
}

impl Earnings for VaultEarnings {
    type Source = fx::alphavantage::AlphaVantage;

    async fn source(&self) -> Result<fx::alphavantage::AlphaVantage, String> {
        let key = secret(&self.vault, ALPHAVANTAGE_KEY).await?;
        fx::alphavantage::AlphaVantage::new(key).map_err(|e| e.to_string())
    }
}

/// The dashboard: its alert list, which saves each alert and sends it on to Telegram by Doc 10, 10.9's rules, and
/// its health board.
pub struct ApiNotifier {
    pub alerts: notify::Center,
    pub monitor: api::Monitor,
    /// The dashboard's open pages, which show the prices as they come.
    pub hub: api::ws::Hub,
}

impl Notifier for ApiNotifier {
    fn event(&self, key: &str, message: &str) {
        self.alerts.event(key, Some(Env::Virtual), message);
    }

    fn event_for(&self, env: Env, key: &str, message: &str) {
        self.alerts.event(key, Some(env), message);
    }

    fn health(&self, check: Check, status: Status) {
        self.monitor.report(check, status);
    }

    fn quote(&self, q: &domain::Quote) {
        self.hub.price(api::types::LivePrice {
            symbol: q.symbol.as_str().to_owned(),
            bid: q.bid.normalize(),
            ask: q.ask.normalize(),
            last: q.last.map(|l| l.normalize()),
            at_utc: q.at,
            label: label_text(q.label).to_owned(),
        });
    }

    fn bar(&self, b: &domain::Bar) {
        self.hub.bar(api::types::LiveBar {
            symbol: b.symbol.as_str().to_owned(),
            start_utc: b.start,
            label: label_text(b.label).to_owned(),
        });
    }
}

/// A price's label as the dashboard and the stored bars spell it.
fn label_text(l: domain::PriceLabel) -> &'static str {
    match l {
        domain::PriceLabel::Live => "LIVE",
        domain::PriceLabel::Delayed => "DELAYED",
        domain::PriceLabel::Historical => "HISTORICAL",
        domain::PriceLabel::Simulated => "SIMULATED",
    }
}
