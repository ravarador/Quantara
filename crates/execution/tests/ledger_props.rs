//! The ledger property (Doc 13; NFR-1): after any sequence of deposits, conversions, fills, fees, marks,
//! reservations and dividends, cash in each currency is the sum of its rows, each position is the sum of its
//! executions, closed trades made what their rows say, every row keeps the database's rules, and nothing written
//! is ever changed.
use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone, Utc};
use domain::{BotId, Currency, IntentId, Side, Symbol, Virtual};
use execution::ledger::{
    Budget, EntryContext, EntryKind, ExitReason, Fill, FxConversion, FxQuote, FxReason, Ledger,
    LedgerError, Link, RateSource, Reservation, Why,
};
use proptest::prelude::*;
use rust_decimal::Decimal;
use std::collections::BTreeMap;

const STOCKS: [&str; 3] = ["AAPL", "MSFT", "NVDA"];

#[derive(Debug, Clone)]
enum Op {
    Deposit {
        cad: u32,
    },
    Convert {
        usd_cents: u32,
        ask_bp: u32,
    },
    Back {
        usd_cents: u32,
    },
    Buy {
        stock: usize,
        qty: u32,
        price_cents: u32,
        fee_mils: u32,
        bot: u8,
    },
    Sell {
        stock: usize,
        pct: u32,
        price_cents: u32,
        fee_mils: u32,
    },
    /// The last fill reported again.
    Repeat,
    Mark {
        stock: usize,
        price_cents: u32,
    },
    Reserve {
        qty: u32,
        price_cents: u32,
        bot: u8,
        quote_age_s: i64,
    },
    Release {
        which: usize,
    },
    Dividend {
        cents: u32,
    },
    NextDay,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        1 => (1u32..50_000).prop_map(|cad| Op::Deposit { cad }),
        2 => (1u32..2_000_000, 12_000u32..15_000).prop_map(|(usd_cents, ask_bp)| Op::Convert { usd_cents, ask_bp }),
        1 => (1u32..500_000).prop_map(|usd_cents| Op::Back { usd_cents }),
        6 => (0usize..3, 1u32..300, 100u32..60_000, 0u32..80_000, 0u8..3)
            .prop_map(|(stock, qty, price_cents, fee_mils, bot)| Op::Buy { stock, qty, price_cents, fee_mils, bot }),
        5 => (0usize..3, 1u32..=100, 100u32..60_000, 0u32..80_000)
            .prop_map(|(stock, pct, price_cents, fee_mils)| Op::Sell { stock, pct, price_cents, fee_mils }),
        1 => Just(Op::Repeat),
        2 => (0usize..3, 100u32..60_000).prop_map(|(stock, price_cents)| Op::Mark { stock, price_cents }),
        2 => (1u32..200, 100u32..60_000, 0u8..3, 0i64..90)
            .prop_map(|(qty, price_cents, bot, quote_age_s)| Op::Reserve { qty, price_cents, bot, quote_age_s }),
        1 => (0usize..8).prop_map(|which| Op::Release { which }),
        1 => (1u32..10_000).prop_map(|cents| Op::Dividend { cents }),
        1 => Just(Op::NextDay),
    ]
}

fn stock(i: usize) -> Symbol {
    Symbol::new(STOCKS[i]).unwrap()
}

fn bot(b: u8) -> Option<BotId> {
    (b > 0).then(|| BotId::from_u128(u128::from(b)))
}

struct Run {
    l: Ledger<Virtual>,
    now: DateTime<Utc>,
    session: NaiveDate,
    next_exec: u32,
    next_intent: u128,
    last_fill: Option<Fill>,
    exits: usize,
}

impl Run {
    fn new() -> Run {
        let mut l = Ledger::new();
        l.set_allocation(BotId::from_u128(1), Decimal::from(30))
            .unwrap();
        l.set_allocation(BotId::from_u128(2), Decimal::from(30))
            .unwrap();
        Run {
            l,
            now: Utc.with_ymd_and_hms(2026, 12, 1, 14, 30, 0).unwrap(),
            session: NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            next_exec: 0,
            next_intent: 0,
            last_fill: None,
            exits: 0,
        }
    }

    fn usd_cad(&self) -> Decimal {
        Decimal::new(13_850, 4)
    }

    fn fill(
        &mut self,
        symbol: Symbol,
        side: Side,
        qty: Decimal,
        price: Decimal,
        fee: Decimal,
        b: Option<BotId>,
    ) -> Fill {
        self.next_exec += 1;
        let why = match side {
            Side::Buy => Why::Entry(EntryContext {
                reason: "random".into(),
                ..EntryContext::default()
            }),
            Side::Sell => {
                self.exits += 1;
                let reasons = [
                    ExitReason::Target,
                    ExitReason::Stop,
                    ExitReason::Signal,
                    ExitReason::Flatten,
                ];
                Why::Exit(reasons[self.exits % reasons.len()])
            }
        };
        Fill {
            exec_id: format!("SIM-{:010}", self.next_exec),
            intent: None,
            bot: b,
            symbol,
            side,
            qty,
            price,
            commission: fee,
            at: self.now,
            session: self.session,
            usd_cad: self.usd_cad(),
            why,
        }
    }

    fn step(&mut self, op: &Op) -> Result<(), LedgerError> {
        self.now += TimeDelta::seconds(37);
        let cents = |c: u32| Decimal::new(i64::from(c), 2);
        match *op {
            Op::Deposit { cad } => self.l.deposit(Currency::Cad, Decimal::from(cad), self.now),
            Op::Convert { usd_cents, ask_bp } => {
                let usd = cents(usd_cents);
                let ask = Decimal::new(i64::from(ask_bp), 4);
                let buy = sim::costs::buy_usd(usd, ask, Decimal::new(3, 4));
                self.l
                    .record_conversion(FxConversion {
                        id: 0,
                        from: Currency::Cad,
                        to: Currency::Usd,
                        from_amount: buy.cad,
                        to_amount: usd,
                        rate: (usd / buy.cad).round_dp(8),
                        fee: buy.fee_cad,
                        fee_currency: Currency::Cad,
                        source: RateSource::IbkrQuote,
                        reason: FxReason::Manual,
                        intent: None,
                        at: self.now,
                    })
                    .map(|_| ())
            }
            Op::Back { usd_cents } => {
                let usd = cents(usd_cents);
                self.l
                    .record_conversion(FxConversion {
                        id: 0,
                        from: Currency::Usd,
                        to: Currency::Cad,
                        from_amount: usd,
                        to_amount: (usd * Decimal::new(138, 2)).round_dp(2),
                        rate: Decimal::new(138, 2),
                        fee: Decimal::ZERO,
                        fee_currency: Currency::Usd,
                        source: RateSource::IbkrQuote,
                        reason: FxReason::Sweep,
                        intent: None,
                        at: self.now,
                    })
                    .map(|_| ())
            }
            Op::Buy {
                stock: s,
                qty,
                price_cents,
                fee_mils,
                bot: b,
            } => {
                let f = self.fill(
                    stock(s),
                    Side::Buy,
                    Decimal::from(qty),
                    cents(price_cents),
                    Decimal::new(i64::from(fee_mils), 4),
                    bot(b),
                );
                self.last_fill = Some(f.clone());
                self.l.record_fill(f).map(|_| ())
            }
            Op::Sell {
                stock: s,
                pct,
                price_cents,
                fee_mils,
            } => {
                let held = self.l.position(&stock(s)).map_or(Decimal::ZERO, |p| p.qty);
                if held.is_zero() {
                    return Ok(());
                }
                let qty = (held * Decimal::from(pct) / Decimal::ONE_HUNDRED)
                    .ceil()
                    .min(held);
                let f = self.fill(
                    stock(s),
                    Side::Sell,
                    qty,
                    cents(price_cents),
                    Decimal::new(i64::from(fee_mils), 4),
                    None,
                );
                self.last_fill = Some(f.clone());
                self.l.record_fill(f).map(|_| ())
            }
            Op::Repeat => match self.last_fill.clone() {
                Some(f) => {
                    let before = self.l.entries().len();
                    let r = self.l.record_fill(f);
                    // Either the first time was refused and this one is too, or it counts once.
                    if r == Ok(true) {
                        panic!("a fill reported twice was recorded twice");
                    }
                    assert_eq!(self.l.entries().len(), before);
                    Ok(())
                }
                None => Ok(()),
            },
            Op::Mark {
                stock: s,
                price_cents,
            } => {
                self.l.mark(&stock(s), cents(price_cents));
                Ok(())
            }
            Op::Reserve {
                qty,
                price_cents,
                bot: b,
                quote_age_s,
            } => {
                self.next_intent += 1;
                let r =
                    Reservation::new(bot(b), Decimal::from(qty), cents(price_cents), Decimal::ONE);
                let budget = Budget {
                    equity_cad: self.l.equity_cad(self.usd_cad()),
                    usd_cad: self.usd_cad(),
                };
                let quote = FxQuote {
                    ask: Decimal::new(13_860, 4),
                    at: self.now - TimeDelta::seconds(quote_age_s),
                };
                let before_cash = (self.l.cash(Currency::Cad), self.l.cash(Currency::Usd));
                let before_reserved = self.l.reserved_usd();
                let id = IntentId::from_u128(self.next_intent);
                let r2 = r.clone();
                match self
                    .l
                    .reserve_entry(id, r, budget, quote, Decimal::new(3, 4), self.now)
                {
                    Ok(_) => {
                        assert_eq!(self.l.reservations()[&id], r2);
                        // A bot never holds more than its share (CAP-2).
                        if let Some(b) = r2.bot {
                            let capital = budget.equity_cad * Decimal::from(30)
                                / Decimal::ONE_HUNDRED
                                / budget.usd_cad;
                            assert!(
                                self.l.committed_usd(b) <= capital + Decimal::new(1, 6),
                                "bot over its capital"
                            );
                        }
                        // What is reserved is there in USD.
                        assert!(
                            self.l.reserved_usd() <= self.l.cash(Currency::Usd),
                            "reserved more USD than held"
                        );
                        Ok(())
                    }
                    Err(e) => {
                        // All or nothing.
                        assert_eq!(
                            (self.l.cash(Currency::Cad), self.l.cash(Currency::Usd)),
                            before_cash
                        );
                        assert_eq!(self.l.reserved_usd(), before_reserved);
                        Err(e)
                    }
                }
            }
            Op::Release { which } => {
                if let Some(id) = self.l.reservations().keys().nth(which).copied() {
                    self.l.release(id);
                }
                Ok(())
            }
            Op::Dividend { cents: c } => {
                self.l.record_dividend(7, Currency::Usd, cents(c), self.now)
            }
            Op::NextDay => {
                self.now += TimeDelta::hours(18);
                self.session = self.session.succ_opt().unwrap();
                Ok(())
            }
        }
    }
}

/// Everything the property says, checked from the rows and executions directly.
fn holds(l: &Ledger<Virtual>) {
    for c in [Currency::Cad, Currency::Usd] {
        let sum: Decimal = l
            .entries()
            .iter()
            .filter(|e| e.currency == c)
            .map(|e| e.amount)
            .sum();
        assert_eq!(l.cash(c), sum, "{c} cash is not the sum of its rows");
    }
    let mut held: BTreeMap<Symbol, Decimal> = BTreeMap::new();
    for f in l.executions() {
        let q = held.entry(f.symbol.clone()).or_default();
        match f.side {
            Side::Buy => *q += f.qty,
            Side::Sell => *q -= f.qty,
        }
    }
    held.retain(|_, q| !q.is_zero());
    let positions: BTreeMap<Symbol, Decimal> = l
        .positions()
        .iter()
        .map(|(s, p)| (s.clone(), p.qty))
        .collect();
    assert_eq!(
        positions, held,
        "positions are not the sum of their executions"
    );
    for p in l.positions().values() {
        assert!(
            p.qty > Decimal::ZERO && p.avg_cost > Decimal::ZERO && p.acb_cad > Decimal::ZERO,
            "CK_Position_LongOnly: {p:?}"
        );
        let t = &l.trades()[p.trade];
        assert!(t.closed.is_none());
        assert_eq!(t.bought_qty - t.sold_qty, p.qty);
    }
    let rows_of = |ids: &[String]| -> Decimal {
        l.entries()
            .iter()
            .filter(|e| matches!(&e.link, Link::Execution(x) if ids.contains(x)))
            .map(|e| e.amount)
            .sum()
    };
    let mut fees = Decimal::ZERO;
    for t in l.trades() {
        fees += t.fees_usd;
        if let Some(c) = &t.closed {
            assert_eq!(
                c.net_usd,
                rows_of(&t.executions),
                "a closed trade's net is not its rows"
            );
            assert_eq!(t.bought_qty, t.sold_qty);
            assert!(c.mae_pct <= Decimal::ZERO && c.mfe_pct >= Decimal::ZERO);
        }
    }
    let commissions: Decimal = l
        .entries()
        .iter()
        .filter(|e| e.kind == EntryKind::Commission)
        .map(|e| e.amount)
        .sum();
    assert_eq!(
        fees, -commissions,
        "the journal's fees are not the COMMISSION rows"
    );
    let mut ids: Vec<&str> = l.executions().iter().map(|f| f.exec_id.as_str()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), l.executions().len(), "an exec id recorded twice");
    for r in l.reservations().values() {
        assert!(r.usd() >= Decimal::ZERO);
        assert!(r.filled < r.qty, "a filled reservation was kept");
    }
    l.check().unwrap();
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 400, ..ProptestConfig::default() })]

    #[test]
    fn the_ledger_property_holds_for_any_sequence(ops in prop::collection::vec(op(), 1..80)) {
        let mut run = Run::new();
        run.l.deposit(Currency::Cad, Decimal::from(100_000), run.now).unwrap();
        for op in &ops {
            let before = run.l.entries().to_vec();
            let fills = run.l.executions().len();
            let refused = run.step(op).is_err();
            // Append-only: what was written stays as it was, and a refusal writes nothing.
            prop_assert_eq!(&run.l.entries()[..before.len()], &before[..]);
            if refused {
                prop_assert_eq!(run.l.entries().len(), before.len());
                prop_assert_eq!(run.l.executions().len(), fills);
            }
            holds(&run.l);
        }
    }
}

#[test]
fn the_property_is_not_vacuous() {
    // One fixed sequence that reaches every branch the property checks: a conversion, buys by two bots, a part
    // sale, a full sale, a repeat, a reservation with a conversion, a refused one, a dividend and an overnight.
    let ops = [
        Op::Convert {
            usd_cents: 500_000,
            ask_bp: 13_850,
        },
        Op::Buy {
            stock: 0,
            qty: 10,
            price_cents: 19_000,
            fee_mils: 10_000,
            bot: 1,
        },
        Op::Buy {
            stock: 1,
            qty: 5,
            price_cents: 40_000,
            fee_mils: 10_000,
            bot: 2,
        },
        Op::Mark {
            stock: 0,
            price_cents: 19_500,
        },
        Op::Sell {
            stock: 0,
            pct: 40,
            price_cents: 19_400,
            fee_mils: 10_200,
        },
        Op::Repeat,
        Op::NextDay,
        Op::Sell {
            stock: 0,
            pct: 100,
            price_cents: 18_900,
            fee_mils: 10_100,
        },
        Op::Reserve {
            qty: 100,
            price_cents: 20_000,
            bot: 0,
            quote_age_s: 5,
        },
        Op::Reserve {
            qty: 10_000,
            price_cents: 50_000,
            bot: 1,
            quote_age_s: 5,
        },
        Op::Reserve {
            qty: 1,
            price_cents: 100,
            bot: 0,
            quote_age_s: 61,
        },
        Op::Dividend { cents: 250 },
        Op::Back { usd_cents: 10_000 },
    ];
    let mut run = Run::new();
    run.l
        .deposit(Currency::Cad, Decimal::from(100_000), run.now)
        .unwrap();
    let results: Vec<bool> = ops.iter().map(|op| run.step(op).is_ok()).collect();
    assert_eq!(
        results,
        [
            true, true, true, true, true, true, true, true, true, false, false, true, true
        ]
    );
    holds(&run.l);
    let closed: Vec<_> = run
        .l
        .trades()
        .iter()
        .filter_map(|t| t.closed.as_ref())
        .collect();
    assert_eq!(closed.len(), 1);
    assert!(closed[0].held_overnight);
    assert_eq!(run.l.positions().len(), 1);
    assert_eq!(run.l.conversions().len(), 3);
    assert_eq!(run.l.reservations().len(), 1);
}
