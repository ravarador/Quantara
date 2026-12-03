//! Where a desk's orders go: the simulator for Virtual, IBKR for Paper and Live (Doc 2, ENV-1 to ENV-3).
//!
//! The desk is the same for every environment. What differs between them is here: who fills the orders, what a
//! fill costs and when that is known, and how the money for an entry is set aside.

use chrono::{DateTime, Utc};
use domain::{AccountId, Env, EnvKind, IntentId, Side, Symbol, Virtual};
use execution::ledger::{Budget, DEFAULT_FX_FEE_RATE, FxQuote, Ledger, LedgerError, Reservation};
use execution::{AccountActor, SimAdapter};
use ports::{BrokerEvent, ExecutionAdapter};
use rust_decimal::{Decimal, RoundingStrategy};
use sim::costs::{Fixed, RegFees, Segment, reg_fees};
use sim::engine::Input;
use std::collections::HashMap;
use std::future::Future;
use tokio::sync::mpsc;

pub trait Venue: Send + 'static {
    type Env: EnvKind;
    type Adapter: ExecutionAdapter<Self::Env>;
    const ENV: Env;

    /// The account's single sender of orders.
    fn actor(&self) -> &AccountActor<Self::Env, Self::Adapter>;
    fn actor_mut(&mut self) -> &mut AccountActor<Self::Env, Self::Adapter>;

    /// A quote, a print, the open or the close, as the desk saw it. The simulator fills from it.
    fn market(
        &mut self,
        symbol: &Symbol,
        input: Input,
    ) -> impl Future<Output = Result<(), String>> + Send;

    /// What a fill cost, where the venue knows it with the fill. A broker reports it afterwards, so its venue
    /// answers zero and the commission is booked when it arrives.
    fn cost(&mut self, intent: IntentId, side: Side, qty: Decimal, price: Decimal) -> Decimal;

    /// Sets the money for an entry aside, all or nothing.
    fn reserve(
        ledger: &mut Ledger<Self::Env>,
        intent: IntentId,
        r: Reservation,
        budget: Budget,
        fx: FxQuote,
        now: DateTime<Utc>,
    ) -> Result<(), LedgerError>;
}

/// The simulator: every order is a single order, filled from the market data the desk feeds it, at Virtual's
/// costs (Doc 9).
pub struct SimVenue {
    pub(crate) actor: AccountActor<Virtual, SimAdapter>,
    segments: HashMap<IntentId, Segment>,
    fixed: Fixed,
    reg: RegFees,
}

impl SimVenue {
    /// A simulator of its own for `account`, reporting to `events`.
    pub fn new(account: AccountId<Virtual>, events: mpsc::Sender<BrokerEvent>) -> SimVenue {
        SimVenue {
            actor: AccountActor::new(account, SimAdapter::with_events(events)),
            segments: HashMap::new(),
            fixed: Fixed::default(),
            reg: RegFees::default(),
        }
    }
}

impl Venue for SimVenue {
    type Env = Virtual;
    type Adapter = SimAdapter;
    const ENV: Env = Env::Virtual;

    fn actor(&self) -> &AccountActor<Virtual, SimAdapter> {
        &self.actor
    }

    fn actor_mut(&mut self) -> &mut AccountActor<Virtual, SimAdapter> {
        &mut self.actor
    }

    async fn market(&mut self, symbol: &Symbol, input: Input) -> Result<(), String> {
        self.actor
            .adapter()
            .market(symbol, input)
            .await
            .map_err(|e| format!("the simulator refused market data: {e}"))
    }

    fn cost(&mut self, intent: IntentId, side: Side, qty: Decimal, price: Decimal) -> Decimal {
        let seg = self.segments.entry(intent).or_default();
        let sim_side = match side {
            Side::Buy => sim::engine::Side::Buy,
            Side::Sell => sim::engine::Side::Sell,
        };
        (seg.execution(&self.fixed, qty, price) + reg_fees(&self.reg, sim_side, qty, price))
            .round_dp_with_strategy(4, RoundingStrategy::ToPositiveInfinity)
    }

    /// Buys the USD the entry lacks with CAD at the live ask, fee included, and then reserves it (Doc 9, 9.7).
    fn reserve(
        ledger: &mut Ledger<Virtual>,
        intent: IntentId,
        r: Reservation,
        budget: Budget,
        fx: FxQuote,
        now: DateTime<Utc>,
    ) -> Result<(), LedgerError> {
        ledger
            .reserve_entry(intent, r, budget, fx, DEFAULT_FX_FEE_RATE, now)
            .map(drop)
    }
}
