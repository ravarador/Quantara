//! The daily account snapshot (`trd.DailyAccountSnapshot`, Doc 3), taken after the close, and the same figures
//! during the day for the daily loss and drawdown limits.
//!
//! Everything comes from the ledger's own rows since the previous snapshot, so the parts always add up:
//!
//! * flows: deposits, withdrawals and resets, at today's rate when they are in USD;
//! * trading P&L: what the trades did in USD, at today's rate, less the conversions' fees. It splits into the
//!   day's realized P&L, the change in unrealized P&L against each trade's average buy price before commissions,
//!   and the fees (commissions at today's rate, and conversion fees);
//! * FX P&L: the rest of the change in equity, which is exactly what the move in USD.CAD did to the USD held at
//!   the previous snapshot, plus each conversion's USD at today's rate against the CAD it cost
//!   (`U0 × (r1 − r0) + Σ (r1 × X − CAD)`); [`fx_from_rates`] works that out on its own for the tests.
//!
//! Drawdown is on trading equity, the running sum of flows and trading P&L, so a currency move is not a trading
//! loss. Values are exact here; the database's columns round them to 4 places when they are written.

use chrono::{DateTime, NaiveDate, Utc};
use domain::{Currency, EnvKind};
use execution::ledger::{CashEntry, EntryKind, Ledger, RateSource};
use rust_decimal::Decimal;

/// `trd.DailyAccountSnapshot.CalcVersion`.
pub const CALC_VERSION: &str = "snapshot-v1";

#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub as_of: NaiveDate,
    pub taken_at: DateTime<Utc>,
    pub cash_cad: Decimal,
    pub cash_usd: Decimal,
    pub market_value_usd: Decimal,
    pub usd_cad: Decimal,
    pub rate_source: RateSource,
    pub equity_cad: Decimal,
    pub flows_cad: Decimal,
    /// The day's trading P&L: realized, plus the change in unrealized, less fees.
    pub trading_pnl_cad: Decimal,
    pub realized_trading_pnl_cad: Decimal,
    /// The open positions' unrealized P&L now, at today's rate.
    pub unrealized_pnl_cad: Decimal,
    pub fx_pnl_cad: Decimal,
    pub fees_cad: Decimal,
    pub trading_equity_cad: Decimal,
    pub high_water_mark_cad: Decimal,
    pub drawdown_pct: Decimal,
    pub open_positions: u32,
    pub trades_closed: u32,
    /// Kept for the next snapshot: the unrealized P&L in USD.
    pub unrealized_usd: Decimal,
}

impl Snapshot {
    /// The USD held: cash and the positions' market value.
    pub fn usd_held(&self) -> Decimal {
        self.cash_usd + self.market_value_usd
    }

    /// Equity less the trading equity's high-water mark, for the dashboard.
    pub fn below_peak_cad(&self) -> Decimal {
        self.high_water_mark_cad - self.trading_equity_cad
    }
}

/// A snapshot as the engine keeps it for its next start: every figure, the working ones too, which
/// `trd.DailyAccountSnapshot` doesn't hold.
pub fn to_kept(s: &Snapshot) -> serde_json::Value {
    serde_json::json!({
        "as_of": s.as_of.to_string(),
        "taken_at": s.taken_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        "rate_source": s.rate_source.db_name(),
        "open_positions": s.open_positions,
        "trades_closed": s.trades_closed,
        "cash_cad": s.cash_cad.to_string(),
        "cash_usd": s.cash_usd.to_string(),
        "market_value_usd": s.market_value_usd.to_string(),
        "usd_cad": s.usd_cad.to_string(),
        "equity_cad": s.equity_cad.to_string(),
        "flows_cad": s.flows_cad.to_string(),
        "trading_pnl_cad": s.trading_pnl_cad.to_string(),
        "realized_trading_pnl_cad": s.realized_trading_pnl_cad.to_string(),
        "unrealized_pnl_cad": s.unrealized_pnl_cad.to_string(),
        "fx_pnl_cad": s.fx_pnl_cad.to_string(),
        "fees_cad": s.fees_cad.to_string(),
        "trading_equity_cad": s.trading_equity_cad.to_string(),
        "high_water_mark_cad": s.high_water_mark_cad.to_string(),
        "drawdown_pct": s.drawdown_pct.to_string(),
        "unrealized_usd": s.unrealized_usd.to_string(),
    })
}

/// The snapshot [`to_kept`] wrote.
pub fn from_kept(v: &serde_json::Value) -> Result<Snapshot, String> {
    let text = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .ok_or_else(|| format!("the kept snapshot has no {k}"))
    };
    let dec = |k: &str| {
        text(k)?
            .parse::<Decimal>()
            .map_err(|e| format!("the kept snapshot's {k}: {e}"))
    };
    let count = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| format!("the kept snapshot has no {k}"))
    };
    Ok(Snapshot {
        as_of: text("as_of")?
            .parse()
            .map_err(|e| format!("the kept snapshot's date: {e}"))?,
        taken_at: DateTime::parse_from_rfc3339(text("taken_at")?)
            .map_err(|e| format!("the kept snapshot's time: {e}"))?
            .with_timezone(&Utc),
        rate_source: match text("rate_source")? {
            "IBKR_QUOTE" => RateSource::IbkrQuote,
            "BOC_DAILY" => RateSource::BocDaily,
            "BROKER_FILL" => RateSource::BrokerFill,
            other => return Err(format!("the kept snapshot's rate source {other}")),
        },
        open_positions: count("open_positions")?,
        trades_closed: count("trades_closed")?,
        cash_cad: dec("cash_cad")?,
        cash_usd: dec("cash_usd")?,
        market_value_usd: dec("market_value_usd")?,
        usd_cad: dec("usd_cad")?,
        equity_cad: dec("equity_cad")?,
        flows_cad: dec("flows_cad")?,
        trading_pnl_cad: dec("trading_pnl_cad")?,
        realized_trading_pnl_cad: dec("realized_trading_pnl_cad")?,
        unrealized_pnl_cad: dec("unrealized_pnl_cad")?,
        fx_pnl_cad: dec("fx_pnl_cad")?,
        fees_cad: dec("fees_cad")?,
        trading_equity_cad: dec("trading_equity_cad")?,
        high_water_mark_cad: dec("high_water_mark_cad")?,
        drawdown_pct: dec("drawdown_pct")?,
        unrealized_usd: dec("unrealized_usd")?,
    })
}

fn is_flow(kind: EntryKind) -> bool {
    matches!(
        kind,
        EntryKind::Deposit
            | EntryKind::Withdrawal
            | EntryKind::Reset
            | EntryKind::Adjustment
            | EntryKind::BrokerSync
    )
}

/// The rows written after the previous snapshot, up to `now`.
fn window<'a, E: EnvKind>(
    ledger: &'a Ledger<E>,
    prev: Option<&Snapshot>,
    now: DateTime<Utc>,
) -> impl Iterator<Item = &'a CashEntry> {
    let after = prev.map(|p| p.taken_at);
    ledger
        .entries()
        .iter()
        .filter(move |e| after.is_none_or(|a| e.at > a) && e.at <= now)
}

/// The open positions' unrealized P&L in USD, against each trade's average buy price before commissions, each
/// position's cost rounded to 4 places.
fn unrealized_usd<E: EnvKind>(ledger: &Ledger<E>) -> Decimal {
    let trades = ledger.trades();
    let cost: Decimal = ledger
        .positions()
        .values()
        .map(|p| {
            let t = &trades[p.trade];
            if t.bought_qty.is_zero() {
                Decimal::ZERO
            } else {
                (p.qty * t.bought_usd / t.bought_qty).round_dp(4)
            }
        })
        .sum();
    ledger.market_value_usd() - cost
}

/// How far below its peak trading equity is, in percent to 4 places.
fn drawdown_pct(hwm: Decimal, te: Decimal) -> Decimal {
    if hwm > Decimal::ZERO {
        ((hwm - te) / hwm * Decimal::ONE_HUNDRED)
            .round_dp(4)
            .max(Decimal::ZERO)
    } else {
        Decimal::ZERO
    }
}

/// The same snapshot in a new drawdown period (Doc 7): `base` is the period's starting peak before the flows since
/// the previous snapshot, so the peak still moves with deposits and withdrawals.
pub fn with_peak_from(mut s: Snapshot, base: Decimal) -> Snapshot {
    s.high_water_mark_cad = (base + s.flows_cad)
        .max(s.trading_equity_cad)
        .max(Decimal::ZERO);
    s.drawdown_pct = drawdown_pct(s.high_water_mark_cad, s.trading_equity_cad);
    s
}

/// The snapshot at `now`, with the ledger marked at its latest prices and `usd_cad` as today's rate.
pub fn take<E: EnvKind>(
    ledger: &Ledger<E>,
    prev: Option<&Snapshot>,
    as_of: NaiveDate,
    now: DateTime<Utc>,
    usd_cad: Decimal,
    rate_source: RateSource,
) -> Snapshot {
    let r1 = usd_cad;
    let (mut flows_cad, mut flows_usd) = (Decimal::ZERO, Decimal::ZERO);
    let (mut converted_usd, mut fx_fees_cad, mut fx_fees_usd) =
        (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
    let mut commissions_usd = Decimal::ZERO;
    for e in window(ledger, prev, now) {
        match (e.kind, e.currency) {
            (k, Currency::Cad) if is_flow(k) => flows_cad += e.amount,
            (k, Currency::Usd) if is_flow(k) => flows_usd += e.amount,
            (EntryKind::FxConvert, Currency::Usd) => converted_usd += e.amount,
            (EntryKind::FxFee, Currency::Cad) => fx_fees_cad -= e.amount,
            (EntryKind::FxFee, Currency::Usd) => fx_fees_usd -= e.amount,
            (EntryKind::Commission, Currency::Usd) => commissions_usd -= e.amount,
            _ => {}
        }
    }
    let cash_cad = ledger.cash(Currency::Cad);
    let cash_usd = ledger.cash(Currency::Usd);
    let mv = ledger.market_value_usd();
    let equity = cash_cad + (cash_usd + mv) * r1;
    let u0 = prev.map_or(Decimal::ZERO, Snapshot::usd_held);
    let unr0 = prev.map_or(Decimal::ZERO, |p| p.unrealized_usd);
    let e0 = prev.map_or(Decimal::ZERO, |p| p.equity_cad);
    // What the trades did in USD: the change in USD held that no flow, conversion or conversion fee explains.
    let traded_usd = (cash_usd + mv) - u0 - flows_usd - converted_usd + fx_fees_usd;
    let unr1 = unrealized_usd(ledger);
    let fees_cad = commissions_usd * r1 + fx_fees_cad + fx_fees_usd * r1;
    let realized_usd = traded_usd + commissions_usd - (unr1 - unr0);
    let flows = flows_cad + flows_usd * r1;
    let trading = realized_usd * r1 + (unr1 - unr0) * r1 - fees_cad;
    let fx = equity - e0 - flows - trading;
    let te = prev.map_or(Decimal::ZERO, |p| p.trading_equity_cad) + flows + trading;
    // The peak moves with deposits and withdrawals, so money put in or taken out is never a gain or a drawdown,
    // and the starting capital is the first peak: a loss on the first day is a drawdown too.
    let hwm = (prev.map_or(Decimal::ZERO, |p| p.high_water_mark_cad) + flows)
        .max(te)
        .max(Decimal::ZERO);
    let drawdown_pct = drawdown_pct(hwm, te);
    let after = prev.map(|p| p.taken_at);
    let trades_closed = ledger
        .trades()
        .iter()
        .filter(|t| {
            t.closed
                .as_ref()
                .is_some_and(|c| after.is_none_or(|a| c.at > a) && c.at <= now)
        })
        .count() as u32;
    Snapshot {
        as_of,
        taken_at: now,
        cash_cad,
        cash_usd,
        market_value_usd: mv,
        usd_cad: r1,
        rate_source,
        equity_cad: equity,
        flows_cad: flows,
        trading_pnl_cad: trading,
        realized_trading_pnl_cad: realized_usd * r1,
        unrealized_pnl_cad: unr1 * r1,
        fx_pnl_cad: fx,
        fees_cad,
        trading_equity_cad: te,
        high_water_mark_cad: hwm,
        drawdown_pct,
        open_positions: ledger.positions().len() as u32,
        trades_closed,
        unrealized_usd: unr1,
    }
}

/// FX P&L from the rates alone: the USD held at the previous snapshot moved from its rate to today's, and each
/// conversion since got today's rate for its USD instead of what it paid.
pub fn fx_from_rates<E: EnvKind>(
    ledger: &Ledger<E>,
    prev: Option<&Snapshot>,
    snap: &Snapshot,
) -> Decimal {
    let r1 = snap.usd_cad;
    let held = prev.map_or(Decimal::ZERO, |p| p.usd_held() * (r1 - p.usd_cad));
    let conversions: Decimal = window(ledger, prev, snap.taken_at)
        .filter(|e| e.kind == EntryKind::FxConvert)
        .map(|e| match e.currency {
            Currency::Usd => e.amount * r1,
            Currency::Cad => e.amount,
        })
        .sum();
    held + conversions
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use domain::{BotId, Side, Symbol, Virtual};
    use execution::ledger::{Budget, EntryContext, ExitReason, Fill, FxQuote, Why};
    use std::str::FromStr;

    fn d(x: &str) -> Decimal {
        Decimal::from_str(x).unwrap()
    }

    fn t(day: u32, h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, day, h, 0, 0).unwrap()
    }

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
    }

    fn fill(id: &str, side: Side, qty: &str, price: &str, at: DateTime<Utc>, rate: &str) -> Fill {
        Fill {
            exec_id: id.into(),
            intent: None,
            bot: Some(BotId::from_u128(1)),
            symbol: Symbol::new("AAPL").unwrap(),
            side,
            qty: d(qty),
            price: d(price),
            commission: d("1.00"),
            at,
            session: at.date_naive(),
            usd_cad: d(rate),
            why: match side {
                Side::Buy => Why::Entry(EntryContext {
                    strategy: Some("ORB".into()),
                    strategy_version: Some(1),
                    ai_decision: None,
                    regime: None,
                    features: None,
                    reason: "test".into(),
                }),
                Side::Sell => Why::Exit(ExitReason::Target),
            },
        }
    }

    fn convert(l: &mut Ledger<Virtual>, usd: &str, ask: &str, at: DateTime<Utc>) {
        let budget = Budget {
            equity_cad: l.equity_cad(d(ask)),
            usd_cad: d(ask),
        };
        let quote = FxQuote { ask: d(ask), at };
        l.reserve_entry(
            domain::IntentId::from_u128(at.timestamp() as u128),
            execution::ledger::Reservation::new(
                Some(BotId::from_u128(1)),
                d(usd),
                Decimal::ONE,
                Decimal::ZERO,
            ),
            budget,
            quote,
            execution::ledger::DEFAULT_FX_FEE_RATE,
            at,
        )
        .unwrap();
        l.release(domain::IntentId::from_u128(at.timestamp() as u128));
    }

    #[test]
    fn three_days_add_up_and_the_currency_move_is_fx_not_trading() {
        let mut l: Ledger<Virtual> = Ledger::new();
        l.set_allocation(BotId::from_u128(1), Decimal::ONE_HUNDRED)
            .unwrap();
        l.deposit(Currency::Cad, d("100000"), t(1, 12)).unwrap();
        // Day 1: convert for a buy at 1.40, buy 100 at 50, mark at 51.
        convert(&mut l, "5001", "1.40", t(1, 14));
        assert!(l.cash(Currency::Usd) >= d("5001"));
        l.record_fill(fill("A", Side::Buy, "100", "50", t(1, 15), "1.40"))
            .unwrap();
        l.mark(&Symbol::new("AAPL").unwrap(), d("51"));
        let s1 = take(
            &l,
            None,
            date(1),
            t(1, 21),
            d("1.40"),
            RateSource::IbkrQuote,
        );
        assert_eq!(s1.flows_cad, d("100000"));
        assert_eq!(s1.unrealized_usd, d("100"));
        assert_eq!(s1.realized_trading_pnl_cad, Decimal::ZERO);
        assert_eq!(s1.open_positions, 1);
        let fx1 = fx_from_rates(&l, None, &s1);
        assert_eq!(s1.fx_pnl_cad, fx1);
        assert_eq!(
            s1.equity_cad,
            s1.flows_cad + s1.trading_pnl_cad + s1.fx_pnl_cad
        );

        // Day 2: nothing trades, the price is unchanged, USD.CAD rises to 1.45: all of the change is FX.
        let s2 = take(
            &l,
            Some(&s1),
            date(2),
            t(2, 21),
            d("1.45"),
            RateSource::IbkrQuote,
        );
        assert_eq!(s2.trading_pnl_cad, Decimal::ZERO);
        assert_eq!(s2.fx_pnl_cad, s1.usd_held() * d("0.05"));
        assert_eq!(s2.fx_pnl_cad, fx_from_rates(&l, Some(&s1), &s2));
        assert!(s2.fx_pnl_cad > Decimal::ZERO);
        assert_eq!(
            s2.trading_equity_cad, s1.trading_equity_cad,
            "a currency move is not trading"
        );

        // Day 3: sell at 53 with USD.CAD back at 1.40.
        l.record_fill(fill("B", Side::Sell, "100", "53", t(3, 15), "1.40"))
            .unwrap();
        let s3 = take(
            &l,
            Some(&s2),
            date(3),
            t(3, 21),
            d("1.40"),
            RateSource::IbkrQuote,
        );
        assert_eq!(s3.open_positions, 0);
        assert_eq!(s3.trades_closed, 1);
        assert_eq!(s3.unrealized_usd, Decimal::ZERO);
        // 300 realized in USD; 100 of it was day 1's unrealized: 200 more today, less a 1.00 commission.
        assert_eq!(s3.realized_trading_pnl_cad, d("300") * d("1.40"));
        assert_eq!(s3.fees_cad, d("1.40"));
        assert_eq!(
            s3.trading_pnl_cad,
            (d("300") - d("100") - d("1")) * d("1.40")
        );
        assert_eq!(s3.fx_pnl_cad, fx_from_rates(&l, Some(&s2), &s3));
        assert_eq!(
            s3.equity_cad - s2.equity_cad,
            s3.flows_cad + s3.trading_pnl_cad + s3.fx_pnl_cad
        );
        assert_eq!(s3.drawdown_pct, Decimal::ZERO);
    }

    #[test]
    fn drawdown_is_from_the_trading_high_water_mark() {
        let mut l: Ledger<Virtual> = Ledger::new();
        l.set_allocation(BotId::from_u128(1), Decimal::ONE_HUNDRED)
            .unwrap();
        l.deposit(Currency::Usd, d("10000"), t(1, 12)).unwrap();
        l.record_fill(fill("A", Side::Buy, "100", "50", t(1, 15), "1.00"))
            .unwrap();
        l.mark(&Symbol::new("AAPL").unwrap(), d("60"));
        let s1 = take(
            &l,
            None,
            date(1),
            t(1, 21),
            Decimal::ONE,
            RateSource::IbkrQuote,
        );
        assert_eq!(s1.flows_cad, d("10000"));
        assert_eq!(s1.high_water_mark_cad, d("10999"));
        l.mark(&Symbol::new("AAPL").unwrap(), d("40"));
        let s2 = take(
            &l,
            Some(&s1),
            date(2),
            t(2, 21),
            Decimal::ONE,
            RateSource::IbkrQuote,
        );
        assert_eq!(s2.high_water_mark_cad, d("10999"));
        assert_eq!(s2.trading_equity_cad, d("8999"));
        // 2000 below a peak of 10999: 18.1835%.
        assert_eq!(s2.drawdown_pct, d("18.1835"));
        assert_eq!(s2.below_peak_cad(), d("2000"));
    }

    #[test]
    fn the_starting_capital_is_the_first_peak_and_a_withdrawal_is_no_drawdown() {
        let mut l: Ledger<Virtual> = Ledger::new();
        l.set_allocation(BotId::from_u128(1), Decimal::ONE_HUNDRED)
            .unwrap();
        l.deposit(Currency::Usd, d("10000"), t(1, 12)).unwrap();
        l.record_fill(fill("A", Side::Buy, "100", "50", t(1, 15), "1.00"))
            .unwrap();
        l.mark(&Symbol::new("AAPL").unwrap(), d("45"));
        // The first day loses 501 (500 on the price, 1 of commission): 5.01% below the 10000 put in.
        let s1 = take(
            &l,
            None,
            date(1),
            t(1, 21),
            Decimal::ONE,
            RateSource::IbkrQuote,
        );
        assert_eq!(s1.trading_equity_cad, d("9499"));
        assert_eq!(s1.high_water_mark_cad, d("10000"));
        assert_eq!(s1.drawdown_pct, d("5.01"));
        // Taking 1000 out lowers the peak with it: still 501 below, now of 9000.
        l.withdraw(Currency::Usd, d("1000"), t(2, 12)).unwrap();
        let s2 = take(
            &l,
            Some(&s1),
            date(2),
            t(2, 21),
            Decimal::ONE,
            RateSource::IbkrQuote,
        );
        assert_eq!(s2.flows_cad, d("-1000"));
        assert_eq!(s2.high_water_mark_cad, d("9000"));
        assert_eq!(s2.below_peak_cad(), d("501"));
        assert_eq!(s2.drawdown_pct, d("5.5667"));
    }
}
