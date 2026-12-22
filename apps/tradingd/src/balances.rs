//! The Virtual account's daily balances that were saved wrong, worked out again at a start.
//!
//! Up to December 2026 a start after the close saved the day's balance again before any price or USD.CAD rate had
//! come in: at a rate of 1, each share at what it cost, and the day's results gone. The books themselves were
//! right all along, so [`corrected`] makes each balance again from them. It does the account's history again up to
//! the day's close and values it at that day's closing prices, at the rate the day's first summary was made with.
//! The engine saves the rate and prices for its next start now, so there is nothing to correct after the first time.

use calendar::Calendar;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use domain::{Currency, Symbol, Virtual};
use engine::snapshot::{self, Snapshot};
use execution::ledger::{Ledger, Past, RateSource};
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use store::balances::{Balance, Saved};

/// A summary whose rate is further than this from the nearest fill's, in percent, was itself made without the
/// day's rate.
const RATE_WITHIN_PCT: Decimal = Decimal::from_parts(3, 0, 0, false, 0);

/// The day's close work starts this long after the close (Doc 5, 5.1).
const AFTER_CLOSE: TimeDelta = TimeDelta::minutes(5);

/// What [`corrected`] made of the balances.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Corrected {
    /// Each day whose row changes: what it said, and what it should have.
    pub days: Vec<(Balance, Snapshot)>,
    /// The last day as it should be, changed or not: what the next one is worked out from.
    pub last: Option<Snapshot>,
}

/// The rate of the fill or conversion nearest to `at`.
fn nearest_rate(past: &[Past], at: DateTime<Utc>) -> Option<Decimal> {
    past.iter()
        .filter_map(|p| match p {
            Past::Fill(f) => Some((f.at, f.usd_cad)),
            Past::Conversion(c) => Some((c.at, c.rate)),
            _ => None,
        })
        .min_by_key(|(t, _)| (*t - at).abs())
        .map(|(_, rate)| rate)
}

/// Whether a saved row says something else than `s`, to the places its columns keep.
fn differs(b: &Balance, s: &Snapshot) -> bool {
    let four = [
        (b.cash_cad, s.cash_cad),
        (b.cash_usd, s.cash_usd),
        (b.market_value_usd, s.market_value_usd),
        (b.equity_cad, s.equity_cad),
        (b.realized_trading_pnl_cad, s.realized_trading_pnl_cad),
        (b.unrealized_pnl_cad, s.unrealized_pnl_cad),
        (b.fx_pnl_cad, s.fx_pnl_cad),
        (b.fees_cad, s.fees_cad),
        (b.high_water_mark_cad, s.high_water_mark_cad),
        (b.drawdown_pct, s.drawdown_pct),
    ];
    // The last place can be rounded either way.
    four.iter()
        .any(|(x, y)| (*x - *y).abs() > Decimal::new(1, 4))
        || b.usd_cad != s.usd_cad.round_dp(8)
        || i64::from(b.open_positions) != i64::from(s.open_positions)
        || i64::from(b.trades_closed) != i64::from(s.trades_closed)
}

/// The balances in `saved` from the first one saved without its rate on, worked out again from `past`, the account's
/// own history. `last_taken` is when the last of them was taken. Nothing when none was saved without its rate.
///
/// A day that has its rate keeps it, and its shares' value; what it says of the change since the day before is made
/// again, because the day before may have been wrong. A day without one is valued at the closing prices, a stock with
/// none at what it cost, and at the rate that gives the equity of the day's first summary; when that isn't within
/// [`RATE_WITHIN_PCT`] of the nearest fill's rate, at the fill's.
pub fn corrected(
    past: &[Past],
    saved: &Saved,
    last_taken: Option<(NaiveDate, DateTime<Utc>)>,
    calendar: &Calendar,
) -> Result<Corrected, String> {
    let Some(first) = saved.days.iter().position(Balance::without_rate) else {
        return Ok(Corrected::default());
    };
    let mut out = Corrected::default();
    let mut before: Option<&Balance> = None;
    for (i, row) in saved.days.iter().enumerate() {
        let date = row.as_of;
        let taken = match last_taken {
            Some((d, at)) if d == date => at,
            _ => {
                let day = calendar.day(date).map_err(|e| format!("{date}: {e}"))?;
                let session = day
                    .session()
                    .ok_or_else(|| format!("a balance on {date}, which is no trading day"))?;
                session.close + AFTER_CLOSE
            }
        };
        let so_far = past.iter().filter(|p| p.at() <= taken).cloned();
        let mut ledger = Ledger::<Virtual>::replay(so_far).map_err(|e| format!("{date}: {e}"))?;
        let mut prices: BTreeMap<Symbol, Decimal> = ledger
            .positions()
            .iter()
            .map(|(s, p)| {
                let close = saved.closes.get(&(s.as_str().to_string(), date));
                (s.clone(), close.copied().unwrap_or(p.avg_cost))
            })
            .collect();
        let shares: Decimal = ledger
            .positions()
            .iter()
            .map(|(s, p)| p.qty * prices[s])
            .sum();
        let usd = ledger.cash(Currency::Usd) + shares;
        let rate = if !row.without_rate() {
            // Its own value for the shares: the closing prices only share it out among them.
            if shares > Decimal::ZERO {
                for p in prices.values_mut() {
                    *p = *p * row.market_value_usd / shares;
                }
            }
            row.usd_cad
        } else {
            let near = nearest_rate(past, taken).ok_or_else(|| {
                format!("{date}: USD is held, and no fill or conversion has a rate")
            })?;
            saved
                .summaries
                .get(&date)
                .filter(|_| usd > Decimal::ZERO)
                .map(|equity| ((*equity - ledger.cash(Currency::Cad)) / usd).round_dp(8))
                .filter(|r| (*r - near).abs() * Decimal::ONE_HUNDRED <= near * RATE_WITHIN_PCT)
                .unwrap_or(near)
        };
        for (s, p) in &prices {
            ledger.value_at(s, *p);
        }
        let prev = out.last.take();
        let mut snap = snapshot::take(
            &ledger,
            prev.as_ref(),
            date,
            taken,
            rate,
            RateSource::IbkrQuote,
        );
        // A peak below the day before's says a new drawdown period began (Doc 7): it starts from the equity then.
        if let (Some(p), Some(b)) = (&prev, before)
            && row.high_water_mark_cad < b.high_water_mark_cad
            && snap.flows_cad >= Decimal::ZERO
        {
            snap = snapshot::with_peak_from(snap, p.trading_equity_cad);
        }
        if i >= first && differs(row, &snap) {
            out.days.push((row.clone(), snap.clone()));
        }
        out.last = Some(snap);
        before = Some(row);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use domain::{BotId, Side};
    use execution::ledger::{EntryContext, ExitReason, Fill, FxConversion, FxReason, Why};

    fn d(x: &str) -> Decimal {
        x.parse().unwrap()
    }

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
    }

    fn utc(day: u32, h: u32, m: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, day, h, m, 0).unwrap()
    }

    fn fill(id: &str, at: DateTime<Utc>, s: &str, qty: &str, price: &str, rate: &str) -> Past {
        let (side, qty) = match qty.strip_prefix('-') {
            Some(q) => (Side::Sell, q),
            None => (Side::Buy, qty),
        };
        Past::Fill(Fill {
            exec_id: id.into(),
            intent: None,
            bot: Some(BotId::from_u128(1)),
            symbol: Symbol::new(s).unwrap(),
            side,
            qty: d(qty),
            price: d(price),
            commission: d("1"),
            at,
            session: at.date_naive(),
            usd_cad: d(rate),
            why: match side {
                Side::Buy => Why::Entry(EntryContext {
                    strategy: None,
                    strategy_version: None,
                    ai_decision: None,
                    regime: None,
                    features: None,
                    reason: "BREAKOUT".into(),
                }),
                Side::Sell => Why::Exit(ExitReason::Target),
            },
        })
    }

    fn convert(at: DateTime<Utc>, cad: &str, usd: &str, rate: &str) -> Past {
        Past::Conversion(FxConversion {
            id: 0,
            from: Currency::Cad,
            to: Currency::Usd,
            from_amount: d(cad),
            to_amount: d(usd),
            rate: d(rate),
            fee: Decimal::ZERO,
            fee_currency: Currency::Cad,
            source: RateSource::IbkrQuote,
            reason: FxReason::AutoForOrder,
            intent: None,
            at,
        })
    }

    /// Five sessions of an account that began with 1,000 CAD on the 3rd: nothing on the 7th, 10 NCLH bought on the
    /// 8th, 4 sold on the 10th.
    fn past() -> Vec<Past> {
        vec![
            Past::Deposit {
                currency: Currency::Cad,
                amount: d("1000"),
                at: utc(3, 18, 0),
            },
            convert(utc(8, 15, 0), "284", "200", "1.42"),
            fill("SIM-1", utc(8, 15, 0), "NCLH", "10", "18", "1.42"),
            fill("SIM-2", utc(10, 15, 0), "NCLH", "-4", "20", "1.43"),
        ]
    }

    /// Each day as the engine took it at 16:05, valued at `closes` and at `rate`.
    fn right(days: &[(u32, &str, &str)]) -> Vec<Snapshot> {
        let mut out: Vec<Snapshot> = Vec::new();
        for (day, close, rate) in days {
            let taken = utc(*day, 21, 5);
            let mut l = Ledger::replay(past().into_iter().filter(|p| p.at() <= taken)).unwrap();
            l.value_at(&Symbol::new("NCLH").unwrap(), d(close));
            let s = snapshot::take(
                &l,
                out.last(),
                date(*day),
                taken,
                d(rate),
                RateSource::IbkrQuote,
            );
            out.push(s);
        }
        out
    }

    fn saved_as(s: &Snapshot) -> Balance {
        Balance {
            as_of: s.as_of,
            cash_cad: s.cash_cad,
            cash_usd: s.cash_usd,
            market_value_usd: s.market_value_usd.round_dp(4),
            usd_cad: s.usd_cad,
            equity_cad: s.equity_cad.round_dp(4),
            realized_trading_pnl_cad: s.realized_trading_pnl_cad.round_dp(4),
            unrealized_pnl_cad: s.unrealized_pnl_cad.round_dp(4),
            fx_pnl_cad: s.fx_pnl_cad.round_dp(4),
            fees_cad: s.fees_cad.round_dp(4),
            high_water_mark_cad: s.high_water_mark_cad.round_dp(4),
            drawdown_pct: s.drawdown_pct,
            open_positions: s.open_positions as i32,
            trades_closed: s.trades_closed as i32,
        }
    }

    /// The day as a start after its close saved it again: at a rate of 1, the shares at what they cost, nothing done
    /// that day.
    fn spoiled(s: &Snapshot) -> Balance {
        let cost = match s.as_of {
            x if x < date(8) => Decimal::ZERO,
            x if x < date(10) => d("181"),
            _ => d("108.6"),
        };
        let zero = Decimal::ZERO;
        Balance {
            market_value_usd: cost,
            usd_cad: Decimal::ONE,
            equity_cad: s.cash_cad + s.cash_usd + cost,
            realized_trading_pnl_cad: zero,
            unrealized_pnl_cad: zero,
            fx_pnl_cad: zero,
            fees_cad: zero,
            trades_closed: 0,
            ..saved_as(s)
        }
    }

    const DAYS: [(u32, &str, &str); 5] = [
        (7, "17", "1.41"),
        (8, "18.5", "1.425"),
        (9, "19", "1.4275"),
        (10, "20.5", "1.435"),
        (11, "21", "1.436"),
    ];

    fn closes() -> BTreeMap<(String, NaiveDate), Decimal> {
        DAYS.iter()
            .map(|(day, close, _)| (("NCLH".to_string(), date(*day)), d(close)))
            .collect()
    }

    #[test]
    fn balances_saved_without_their_rate_come_back_as_they_were_first_worked_out() {
        let right = right(&DAYS);
        let saved = Saved {
            days: right.iter().map(spoiled).collect(),
            summaries: right.iter().map(|s| (s.as_of, s.equity_cad)).collect(),
            closes: closes(),
        };
        assert!(!saved.days[0].without_rate(), "no USD was held on the 7th");
        let c = corrected(&past(), &saved, None, &Calendar::nyse()).unwrap();
        assert_eq!(
            c.days.iter().map(|(b, _)| b.as_of).collect::<Vec<_>>(),
            [date(8), date(9), date(10), date(11)]
        );
        for ((before, after), want) in c.days.iter().zip(&right[1..]) {
            assert_eq!(before, &spoiled(want));
            // The rate comes back from the summary's equity, to 8 places.
            assert!((after.usd_cad - want.usd_cad).abs() < d("0.00000002"));
            assert_eq!(after.equity_cad.round_dp(4), want.equity_cad.round_dp(4));
            assert!(
                !differs(
                    &saved_as(want),
                    &Snapshot {
                        usd_cad: want.usd_cad,
                        ..after.clone()
                    }
                ),
                "{after:?}\n{want:?}"
            );
        }
        assert_eq!(c.last.as_ref(), c.days.last().map(|(_, s)| s));
    }

    #[test]
    fn a_summary_made_without_the_rate_gives_way_to_the_nearest_fills() {
        let right = right(&DAYS);
        let mut saved = Saved {
            days: right.iter().map(spoiled).collect(),
            summaries: right.iter().map(|s| (s.as_of, s.equity_cad)).collect(),
            closes: closes(),
        };
        // The 9th's summary has the spoiled equity, and the 11th has none and no closing price.
        saved.summaries.insert(date(9), saved.days[2].equity_cad);
        saved.summaries.remove(&date(11));
        saved.closes.remove(&("NCLH".to_string(), date(11)));
        let c = corrected(&past(), &saved, None, &Calendar::nyse()).unwrap();
        let on = |n: u32| &c.days.iter().find(|(b, _)| b.as_of == date(n)).unwrap().1;
        // The 9th at 21:05 is 18 hours before the 10th's sale and 30 after the 8th's buy.
        assert_eq!(on(9).usd_cad, d("1.43"));
        assert_eq!(on(9).market_value_usd, d("190"));
        assert_eq!(on(11).usd_cad, d("1.43"));
        assert_eq!(
            on(11).market_value_usd,
            d("108.6"),
            "6 shares at what they cost"
        );
        assert_eq!(
            on(10).equity_cad.round_dp(4),
            right[3].equity_cad.round_dp(4)
        );
    }

    #[test]
    fn a_day_with_its_rate_keeps_its_value_and_only_the_change_since_the_day_before_is_made_again()
    {
        let right = right(&DAYS);
        // The 9th was saved wrong. The 10th was saved once, at 20.40 a share, but from the 9th's wrong balance.
        let mut days: Vec<Balance> = right.iter().map(saved_as).collect();
        days[2] = spoiled(&right[2]);
        days[3].market_value_usd = d("122.4");
        days[3].equity_cad = right[3].cash_cad + (right[3].cash_usd + d("122.4")) * d("1.435");
        days[3].fx_pnl_cad = d("89.1");
        days.truncate(4);
        let saved = Saved {
            days,
            summaries: BTreeMap::from([(date(9), right[2].equity_cad)]),
            closes: closes(),
        };
        let taken = utc(10, 21, 5) + TimeDelta::seconds(3);
        let c = corrected(&past(), &saved, Some((date(10), taken)), &Calendar::nyse()).unwrap();
        assert_eq!(
            c.days.iter().map(|(b, _)| b.as_of).collect::<Vec<_>>(),
            [date(9), date(10)],
            "the days before the wrong one stay as they are"
        );
        let tenth = &c.days[1].1;
        assert_eq!(tenth.taken_at, taken);
        assert_eq!(tenth.usd_cad, d("1.435"));
        assert_eq!(tenth.market_value_usd.round_dp(8), d("122.4"));
        assert_eq!(
            tenth.equity_cad.round_dp(4),
            saved.days[3].equity_cad.round_dp(4)
        );
        // 20 USD of cash less a dollar of commission, and 190 USD of shares, from 1.4275 to 1.435.
        assert_eq!(tenth.fx_pnl_cad.round_dp(4), d("1.5675"));

        // With every day right there is nothing to do.
        let all = Saved {
            days: right.iter().map(saved_as).collect(),
            ..Saved::default()
        };
        assert_eq!(
            corrected(&past(), &all, None, &Calendar::nyse()).unwrap(),
            Corrected::default()
        );
    }

    #[test]
    fn a_new_drawdown_period_stays_where_you_started_it() {
        let right = right(&DAYS);
        let mut days: Vec<Balance> = right.iter().map(spoiled).collect();
        let resolved = right[3].trading_equity_cad;
        // The drawdown limit was resolved between the 10th and the 11th: the 11th's peak is the lower one.
        days[4].high_water_mark_cad = days[3].high_water_mark_cad - Decimal::ONE;
        let saved = Saved {
            days,
            summaries: right.iter().map(|s| (s.as_of, s.equity_cad)).collect(),
            closes: closes(),
        };
        let c = corrected(&past(), &saved, None, &Calendar::nyse()).unwrap();
        let last = c.last.unwrap();
        assert_eq!(
            last.high_water_mark_cad.round_dp(4),
            resolved.max(last.trading_equity_cad).round_dp(4)
        );
    }
}
