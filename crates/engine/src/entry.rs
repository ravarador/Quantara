//! The decision on one entry signal (Doc 5, 5.5 and 5.6; Doc 7): the limit price, the size, and the risk check.
//! Every environment's desk asks here, so Virtual, Paper and Live price, size and refuse an entry the same way.
//! Nothing here sends an order or touches a ledger: the desk that asked does both.

use crate::desk::{Context, MAX_COST_SHARE_PCT, MAX_ENTRY_SLIPPAGE_PCT, cent_down, five_bp};
use chrono::{DateTime, Utc};
use domain::{Env, Horizon, Quote};
use risk::sizing::{Commission, Room, Sizing, SizingInput, room, size};
use risk::{Decision, Limits};
use rust_decimal::Decimal;
use sim::costs::{Plan as PricePlan, Schedule};

/// What a desk knows when a strategy asks to enter.
pub struct Ask<'a> {
    pub env: Env,
    pub quote: &'a Quote,
    /// The close of the bar that gave the signal.
    pub bar_close: Decimal,
    pub stop: Decimal,
    pub target: Option<Decimal>,
    pub horizon: Horizon,
    pub limits: &'a Limits,
    pub settings: &'a risk::Settings,
    pub account: &'a risk::Account,
    pub stock: &'a risk::Stock,
    /// The IBKR price plan whose costs the trade must be worth.
    pub plan: PricePlan,
    pub cx: &'a Context,
    pub now: DateTime<Utc>,
}

/// What one order costs on `plan`, for sizing and the cost check: the prices Virtual's fills are charged at.
pub fn commission(plan: PricePlan) -> Commission {
    let s = Schedule::of(plan);
    Commission {
        per_share_usd: s.per_share,
        min_usd: s.min,
        max_pct_of_value: s.max_rate * Decimal::ONE_HUNDRED,
        passed_on_per_share_usd: s.exchange_per_share + s.clearing_per_share,
    }
}

/// What the account's size leaves for a stock at `price`, before a strategy has named a stop and a target: the AI
/// picks its setups by it, so that it doesn't pick one [`decide`] is bound to refuse. It goes by what the account is
/// worth and not by the cash free now, because an assignment lasts for the day and cash comes back during it.
pub fn room_at(
    account: &risk::Account,
    limits: &Limits,
    plan: PricePlan,
    price: Decimal,
    spread: Decimal,
) -> Option<Room> {
    if account.usd_cad <= Decimal::ZERO {
        return None;
    }
    room(&SizingInput {
        equity_cad: account.equity_cad,
        usd_cad: account.usd_cad,
        entry_usd: price,
        stop_usd: price,
        target_usd: None,
        spread_usd: spread.max(Decimal::ZERO),
        risk_per_trade_pct: limits.risk_per_trade_pct,
        max_position_pct: limits.max_position_pct,
        max_order_value_cad: limits.max_order_value_cad,
        available_usd: account.equity_cad / account.usd_cad,
        liquidity_cap_shares: Decimal::MAX,
        max_cost_share_of_reward_pct: MAX_COST_SHARE_PCT,
        commission: commission(plan),
    })
}

/// An entry the risk check approved, priced and sized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// What sizing asked the risk check for.
    pub requested: Decimal,
    /// What the risk check approved.
    pub qty: Decimal,
    pub limit: Decimal,
    pub stop: Decimal,
    pub target: Option<Decimal>,
    /// The planned commission for one side, at the size sizing asked for.
    pub commission: Decimal,
    pub checks_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Sizing found no size worth sending, for the reason in `why`. No risk decision is written.
    Unsized {
        rule: &'static str,
        why: String,
    },
    /// The risk check refused. Its decision is written.
    Refused {
        rule: &'static str,
        why: String,
        requested: Decimal,
        checks_json: String,
    },
    /// The risk check approved while entries are closed. It saw the same health and should have refused, so
    /// nothing is sent and no decision is written.
    Closed,
    Approved(Plan),
}

/// The entry's limit: the ask plus the larger of 1 cent and 5 basis points, and never more than
/// [`MAX_ENTRY_SLIPPAGE_PCT`] over the signal bar's close. Rounded down to the cent, so it never passes either
/// bound.
pub fn limit(quote: &Quote, bar_close: Decimal) -> Decimal {
    cent_down(
        (quote.ask + five_bp(quote.ask))
            .min(bar_close * (Decimal::ONE + MAX_ENTRY_SLIPPAGE_PCT / Decimal::ONE_HUNDRED)),
    )
}

pub fn decide(a: &Ask) -> Outcome {
    let q = a.quote;
    let limit = limit(q, a.bar_close);
    let stop = cent_down(a.stop);
    let costs = commission(a.plan);
    let sizing = size(&SizingInput {
        equity_cad: a.account.equity_cad,
        usd_cad: a.account.usd_cad,
        entry_usd: limit,
        stop_usd: stop,
        target_usd: a.target,
        spread_usd: q.spread(),
        risk_per_trade_pct: a.limits.risk_per_trade_pct,
        max_position_pct: a.limits.max_position_pct,
        max_order_value_cad: a.limits.max_order_value_cad,
        available_usd: a.account.available_usd,
        liquidity_cap_shares: (a.limits.max_participation_pct / Decimal::ONE_HUNDRED
            * a.stock.median_1m_volume)
            .floor(),
        max_cost_share_of_reward_pct: MAX_COST_SHARE_PCT,
        commission: costs,
    });
    let requested = match sizing {
        Sizing::Size { qty, .. } => qty,
        Sizing::Reject { rule, detail } => return Outcome::Unsized { rule, why: detail },
    };
    let commission = costs.one_side(requested, limit);
    let entry = risk::Entry {
        env: a.env,
        qty: requested,
        limit_usd: limit,
        stop_usd: stop,
        horizon: a.horizon,
        entry_commission_usd: commission,
    };
    let cx = a.cx;
    let session = risk::Session {
        open: cx.open,
        close: cx.close,
        hold_decision_at: cx.hold_or_exit,
        break_before_next_session: cx.break_before_next_session,
    };
    let mut limits = a.limits.clone();
    limits.entry_cutoff_minutes =
        u32::try_from((cx.close - cx.entry_cutoff).num_minutes()).unwrap_or(15);
    let decision = risk::evaluate_entry(&risk::EntryCtx {
        entry: &entry,
        account: a.account,
        stock: a.stock,
        session: Some(&session),
        limits: &limits,
        settings: a.settings,
        now: a.now,
    });
    let checks_json = decision.checks_json();
    let qty = match decision {
        Decision::Approve { qty, .. } => qty,
        Decision::Reject { rule, checks } => {
            let why = checks.iter().find(|c| c.rule == rule);
            return Outcome::Refused {
                rule,
                why: why.map(|c| c.detail.clone()).unwrap_or_default(),
                requested,
                checks_json,
            };
        }
    };
    if !cx.entries_open {
        // The risk check saw the same health and should have refused; fail closed regardless.
        return Outcome::Closed;
    }
    Outcome::Approved(Plan {
        requested,
        qty,
        limit,
        stop,
        target: a.target.map(cent_down),
        commission,
        checks_json,
    })
}
