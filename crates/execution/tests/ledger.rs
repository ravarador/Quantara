//! The account's money (Docs 3 and 5): worked examples of the cash rows, positions, conversions, reservations and
//! the journal, and the rules each row shares with the database.
use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone, Utc};
use domain::{BotId, Currency, Env, EnvKind, IntentId, Paper, Side, Symbol, Virtual};
use execution::ledger::{
    BrokerConversion, BrokerPast, Budget, DEFAULT_FX_FEE_RATE, EntryContext, EntryKind, ExitReason,
    Fill, FxConversion, FxQuote, FxReason, Ledger, LedgerError, Link, RateSource, Reservation, Why,
};
use rust_decimal::Decimal;

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn t(h: u32, m: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, h, m, 0).unwrap()
}

fn day(n: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, n).unwrap()
}

fn aapl() -> Symbol {
    Symbol::new("AAPL").unwrap()
}

fn entry() -> Why {
    Why::Entry(EntryContext {
        strategy: Some("ORB".into()),
        strategy_version: Some(1),
        ai_decision: Some(7),
        regime: Some("TREND_UP".into()),
        features: None,
        reason: "opening range broke out".into(),
    })
}

#[allow(clippy::too_many_arguments)]
fn fill(
    id: &str,
    side: Side,
    qty: &str,
    price: &str,
    commission: &str,
    at: DateTime<Utc>,
    usd_cad: &str,
    why: Why,
) -> Fill {
    Fill {
        exec_id: id.into(),
        intent: Some(IntentId::from_u128(1)),
        bot: Some(BotId::from_u128(9)),
        symbol: aapl(),
        side,
        qty: d(qty),
        price: d(price),
        commission: d(commission),
        at,
        session: day(1),
        usd_cad: d(usd_cad),
        why,
    }
}

fn rows<E: EnvKind>(l: &Ledger<E>) -> Vec<(&'static str, Currency, Decimal)> {
    l.entries()
        .iter()
        .map(|e| (e.kind.db_name(), e.currency, e.amount))
        .collect()
}

#[test]
fn a_virtual_round_trip_from_deposit_to_journal() {
    let mut l = Ledger::<Virtual>::new();
    l.deposit(Currency::Cad, d("100000"), t(13, 0)).unwrap();
    let bot = BotId::from_u128(9);
    l.set_allocation(bot, d("50")).unwrap();
    let budget = Budget {
        equity_cad: l.equity_cad(d("1.3845")),
        usd_cad: d("1.3845"),
    };
    // 10 shares at a 190.25 limit with USD 1.00 of costs: USD 1,903.50, none of it held yet.
    let r = Reservation::new(Some(bot), d("10"), d("190.25"), d("1.00"));
    let quote = FxQuote {
        ask: d("1.3850"),
        at: t(14, 29) + TimeDelta::seconds(50),
    };
    let fx = l
        .reserve_entry(
            IntentId::from_u128(1),
            r,
            budget,
            quote,
            DEFAULT_FX_FEE_RATE,
            t(14, 30),
        )
        .unwrap();
    assert_eq!(fx, Some(1));
    // CAD = 1,903.50 x 1.3850 = 2,636.3475, up to 2,636.35; the fee 0.03% of that, up to 0.80 (Doc 9, 9.5).
    assert_eq!(
        rows(&l)[1..],
        [
            ("FX_CONVERT", Currency::Cad, d("-2636.35")),
            ("FX_CONVERT", Currency::Usd, d("1903.50")),
            ("FX_FEE", Currency::Cad, d("-0.80")),
        ]
    );
    let c = &l.conversions()[0];
    assert_eq!(
        (c.source, c.reason, c.intent),
        (
            RateSource::IbkrQuote,
            FxReason::AutoForOrder,
            Some(IntentId::from_u128(1))
        )
    );
    assert_eq!(c.rate, (d("1903.50") / d("2636.35")).round_dp(8));
    assert_eq!(l.cash(Currency::Cad), d("97362.85"));
    assert_eq!(l.reserved_usd(), d("1903.50"));

    // It fills at 190.10 for USD 1.00: the reservation ends, and USD 1.50 is left over, staying USD.
    assert!(
        l.record_fill(fill(
            "E-1",
            Side::Buy,
            "10",
            "190.10",
            "1.00",
            t(14, 31),
            "1.3845",
            entry()
        ))
        .unwrap()
    );
    assert!(l.reservations().is_empty());
    assert_eq!(l.cash(Currency::Usd), d("1.50"));
    let p = &l.positions()[&aapl()];
    assert_eq!((p.qty, p.avg_cost), (d("10"), d("190.20")));
    assert_eq!(p.acb_cad, d("1902") * d("1.3845"));
    l.mark(&aapl(), d("195.00"));
    l.mark(&aapl(), d("189.15"));

    // Sold at 192.00 at the target, USD 1.004 with the SEC fee.
    l.record_fill(fill(
        "E-2",
        Side::Sell,
        "10",
        "192.00",
        "1.004",
        t(15, 46),
        "1.3840",
        Why::Exit(ExitReason::Target),
    ))
    .unwrap();
    assert!(l.positions().is_empty());
    assert_eq!(l.cash(Currency::Usd), d("1920.496"));
    assert_eq!(
        rows(&l)[4..],
        [
            ("BUY", Currency::Usd, d("-1901.00")),
            ("COMMISSION", Currency::Usd, d("-1.00")),
            ("SELL", Currency::Usd, d("1920.00")),
            ("COMMISSION", Currency::Usd, d("-1.004")),
        ]
    );
    let trade = &l.trades()[0];
    let closed = trade.closed.as_ref().unwrap();
    assert_eq!(trade.context.strategy.as_deref(), Some("ORB"));
    assert_eq!(trade.executions, ["E-1", "E-2"]);
    assert_eq!(
        (
            closed.avg_entry,
            closed.avg_exit,
            closed.gross_usd,
            closed.net_usd
        ),
        (d("190.10"), d("192.00"), d("19.00"), d("16.996"))
    );
    // 16.996 x 1.3840 = 23.522464.
    assert_eq!(closed.trading_pnl_cad, d("23.5225"));
    assert_eq!(closed.holding_minutes, 75);
    assert!(!closed.held_overnight);
    assert_eq!(closed.reason, ExitReason::Target);
    // From 190.10: 189.15 is -0.4997%, 195.00 is +2.5776%.
    assert_eq!(
        (closed.mae_pct, closed.mfe_pct),
        (d("-0.4997"), d("2.5776"))
    );
    l.check().unwrap();
}

#[test]
fn a_second_buy_averages_the_cost_and_a_part_sale_keeps_it() {
    let mut l = Ledger::<Virtual>::new();
    l.deposit(Currency::Usd, d("10000"), t(13, 0)).unwrap();
    l.record_fill(fill(
        "E-1",
        Side::Buy,
        "10",
        "100",
        "1",
        t(14, 31),
        "1.30",
        entry(),
    ))
    .unwrap();
    l.record_fill(fill(
        "E-2",
        Side::Buy,
        "10",
        "110",
        "1",
        t(14, 41),
        "1.35",
        entry(),
    ))
    .unwrap();
    let p = &l.positions()[&aapl()];
    assert_eq!((p.qty, p.avg_cost), (d("20"), d("105.10")));
    assert_eq!(p.acb_cad, d("1001") * d("1.30") + d("1101") * d("1.35"));
    l.record_fill(fill(
        "E-3",
        Side::Sell,
        "5",
        "120",
        "1",
        t(15, 0),
        "1.33",
        Why::Exit(ExitReason::Signal),
    ))
    .unwrap();
    let p = &l.positions()[&aapl()];
    assert_eq!((p.qty, p.avg_cost), (d("15"), d("105.10")));
    assert_eq!(p.acb_cad, d("2787.65") * d("15") / d("20"));
    assert!(l.trades()[0].closed.is_none());
    l.record_fill(fill(
        "E-4",
        Side::Sell,
        "15",
        "100",
        "1",
        t(15, 30),
        "1.33",
        Why::Exit(ExitReason::Stop),
    ))
    .unwrap();
    let closed = l.trades()[0].closed.clone().unwrap();
    assert_eq!(l.trades().len(), 1);
    assert_eq!(l.trades()[0].max_qty, d("20"));
    assert_eq!((closed.gross_usd, closed.net_usd), (d("0"), d("-4")));
    assert_eq!(l.cash(Currency::Usd), d("9996"));
    l.check().unwrap();
    // A new buy opens a new trade.
    l.record_fill(fill(
        "E-5",
        Side::Buy,
        "1",
        "100",
        "1",
        t(15, 40),
        "1.33",
        entry(),
    ))
    .unwrap();
    assert_eq!(l.trades().len(), 2);
    assert_eq!(l.positions()[&aapl()].trade, 1);
}

#[test]
fn a_trade_closed_on_a_later_session_was_held_overnight() {
    let mut l = Ledger::<Virtual>::new();
    l.deposit(Currency::Usd, d("10000"), t(13, 0)).unwrap();
    l.record_fill(fill(
        "E-1",
        Side::Buy,
        "10",
        "100",
        "1",
        t(20, 0),
        "1.30",
        entry(),
    ))
    .unwrap();
    let mut sell = fill(
        "E-2",
        Side::Sell,
        "10",
        "101",
        "1",
        t(20, 0) + TimeDelta::hours(18),
        "1.30",
        Why::Exit(ExitReason::MaxHold),
    );
    sell.session = day(2);
    l.record_fill(sell).unwrap();
    let c = l.trades()[0].closed.clone().unwrap();
    assert!(c.held_overnight);
    assert_eq!(c.holding_minutes, 18 * 60);
}

#[test]
fn a_refused_fill_writes_nothing_and_a_repeated_one_counts_once() {
    let mut l = Ledger::<Virtual>::new();
    l.deposit(Currency::Usd, d("10000"), t(13, 0)).unwrap();
    let buy = fill(
        "E-1",
        Side::Buy,
        "10",
        "100",
        "1",
        t(14, 31),
        "1.30",
        entry(),
    );
    assert_eq!(l.record_fill(buy.clone()), Ok(true));
    let before = l.entries().to_vec();
    assert_eq!(l.record_fill(buy), Ok(false));

    let oversold = l.record_fill(fill(
        "E-2",
        Side::Sell,
        "11",
        "100",
        "1",
        t(14, 40),
        "1.30",
        Why::Exit(ExitReason::Manual),
    ));
    assert_eq!(
        oversold,
        Err(LedgerError::Oversold {
            symbol: aapl(),
            held: d("10"),
            sold: d("11")
        })
    );
    let wrong = l.record_fill(fill(
        "E-3",
        Side::Sell,
        "1",
        "100",
        "1",
        t(14, 41),
        "1.30",
        entry(),
    ));
    assert!(matches!(wrong, Err(LedgerError::WrongWhy(_))), "{wrong:?}");
    // A buy with an exit reason, adding to the position.
    let wrong = l.record_fill(fill(
        "E-3",
        Side::Buy,
        "1",
        "100",
        "1",
        t(14, 41),
        "1.30",
        Why::Exit(ExitReason::Signal),
    ));
    assert!(matches!(wrong, Err(LedgerError::WrongWhy(_))), "{wrong:?}");
    let zero = l.record_fill(fill(
        "E-4",
        Side::Buy,
        "0",
        "100",
        "1",
        t(14, 42),
        "1.30",
        entry(),
    ));
    assert!(matches!(zero, Err(LedgerError::Rule(_))), "{zero:?}");
    let negative = l.record_fill(fill(
        "E-5",
        Side::Buy,
        "1",
        "100",
        "-1",
        t(14, 43),
        "1.30",
        entry(),
    ));
    assert!(
        matches!(negative, Err(LedgerError::Rule(_))),
        "{negative:?}"
    );
    assert_eq!(l.entries(), &before[..]);
    assert_eq!(l.executions().len(), 1);
    assert_eq!(l.position(&aapl()).unwrap().qty, d("10"));
    // And one opening a trade.
    let mut fresh = Ledger::<Virtual>::new();
    fresh.deposit(Currency::Usd, d("1000"), t(13, 0)).unwrap();
    let wrong = fresh.record_fill(fill(
        "E-9",
        Side::Buy,
        "1",
        "100",
        "1",
        t(14, 41),
        "1.30",
        Why::Exit(ExitReason::Signal),
    ));
    assert!(matches!(wrong, Err(LedgerError::WrongWhy(_))), "{wrong:?}");
    assert!(fresh.trades().is_empty() && fresh.executions().is_empty());
    // A refused id can be used once it is right.
    l.record_fill(fill(
        "E-2",
        Side::Sell,
        "10",
        "100",
        "0",
        t(14, 45),
        "1.30",
        Why::Exit(ExitReason::Manual),
    ))
    .unwrap();
    // No commission, no COMMISSION row.
    assert_eq!(l.entries().last().unwrap().kind, EntryKind::Sell);
    l.check().unwrap();
}

#[test]
fn bots_spend_only_their_own_share_and_reservations_are_all_or_nothing() {
    let mut l = Ledger::<Virtual>::new();
    l.deposit(Currency::Usd, d("10000"), t(13, 0)).unwrap();
    let (a, b) = (BotId::from_u128(1), BotId::from_u128(2));
    l.set_allocation(a, d("60")).unwrap();
    l.set_allocation(b, d("40")).unwrap();
    assert!(matches!(
        l.set_allocation(BotId::from_u128(3), d("1")),
        Err(LedgerError::Allocation(_))
    ));
    assert!(matches!(
        l.set_allocation(a, d("0")),
        Err(LedgerError::Allocation(_))
    ));
    // Changing a bot's own share counts only the others.
    l.set_allocation(a, d("60")).unwrap();
    let budget = Budget {
        equity_cad: l.equity_cad(d("1.25")),
        usd_cad: d("1.25"),
    };
    // A has USD 6,000 and B USD 4,000.
    assert_eq!(l.available_usd(Some(a), budget, None), d("6000"));
    let id = IntentId::from_u128;
    let r = |bot, qty: &str| Reservation::new(Some(bot), d(qty), d("100"), d("0"));
    l.reserve(id(1), r(a, "50"), budget).unwrap();
    assert_eq!(
        l.reserve(id(2), r(a, "15"), budget),
        Err(LedgerError::OverBudget {
            bot: Some(a),
            available: d("1000"),
            need: d("1500")
        })
    );
    assert!(!l.reservations().contains_key(&id(2)));
    l.reserve(id(3), r(b, "40"), budget).unwrap();
    assert!(l.reserve(id(4), r(b, "0.01"), budget).is_err());
    assert_eq!(
        l.reserve(id(1), r(a, "1"), budget),
        Err(LedgerError::AlreadyReserved(id(1)))
    );
    assert_eq!(l.spendable_usd(None), d("1000"));
    // A part fill uses part of the reservation; the shares bought count against the bot instead.
    let mut part = fill(
        "E-1",
        Side::Buy,
        "25",
        "99",
        "0",
        t(14, 31),
        "1.25",
        entry(),
    );
    part.intent = Some(id(1));
    part.bot = Some(a);
    l.record_fill(part).unwrap();
    assert_eq!(l.reservations()[&id(1)].usd(), d("2500"));
    assert_eq!(l.committed_usd(a), d("2500") + d("2475"));
    // Released when the rest is cancelled.
    assert_eq!(l.release(id(1)).unwrap().filled, d("25"));
    assert_eq!(l.committed_usd(a), d("2475"));
    assert_eq!(
        l.available_usd(Some(a), budget, None),
        d("6000") - d("2475")
    );
}

#[test]
fn a_reserved_bot_without_an_allocation_has_nothing_to_spend() {
    let mut l = Ledger::<Virtual>::new();
    l.deposit(Currency::Usd, d("10000"), t(13, 0)).unwrap();
    let budget = Budget {
        equity_cad: d("12500"),
        usd_cad: d("1.25"),
    };
    assert_eq!(
        l.available_usd(Some(BotId::from_u128(5)), budget, None),
        d("0")
    );
    assert_eq!(l.available_usd(None, budget, None), d("10000"));
}

#[test]
fn a_bot_spends_no_more_than_the_account_holds() {
    let mut l = Ledger::<Virtual>::new();
    l.deposit(Currency::Usd, d("1000"), t(13, 0)).unwrap();
    let a = BotId::from_u128(1);
    l.set_allocation(a, d("50")).unwrap();
    // USD 600 of stock bought by hand, outside any bot: equity stays CAD 1,000 but only USD 400 is cash.
    l.record_fill(Fill {
        bot: None,
        intent: None,
        ..fill(
            "E-1",
            Side::Buy,
            "6",
            "100",
            "0",
            t(14, 31),
            "1.00",
            entry(),
        )
    })
    .unwrap();
    let budget = Budget {
        equity_cad: l.equity_cad(d("1")),
        usd_cad: d("1"),
    };
    assert_eq!(budget.equity_cad, d("1000"));
    // The bot's share is USD 500, but the account has USD 400 to spend.
    assert_eq!(l.available_usd(Some(a), budget, None), d("400"));
    let r = Reservation::new(Some(a), d("4"), d("110"), d("0"));
    assert_eq!(
        l.reserve(IntentId::from_u128(2), r, budget),
        Err(LedgerError::OverBudget {
            bot: Some(a),
            available: d("400"),
            need: d("440")
        })
    );
    assert!(l.reservations().is_empty());
}

#[test]
fn cad_buys_usd_after_the_conversion_fee() {
    let mut l = Ledger::<Virtual>::new();
    l.deposit(Currency::Cad, d("1000"), t(13, 0)).unwrap();
    let quote = FxQuote {
        ask: d("1.25"),
        at: t(14, 0),
    };
    let fx = Some((quote, DEFAULT_FX_FEE_RATE));
    // CAD 1,000 buys USD 800 before the fee and USD 799.76 after it.
    let spendable = l.spendable_usd(fx);
    assert_eq!(spendable, d("1000") / (d("1.25") * d("1.0003")));
    assert_eq!(spendable.round_dp(2), d("799.76"));
    let budget = Budget {
        equity_cad: d("1000"),
        usd_cad: d("1.25"),
    };
    // USD 799.90 is more than that: refused before any conversion.
    let r = Reservation::new(None, d("1"), d("799.90"), d("0"));
    let err = l
        .reserve_entry(
            IntentId::from_u128(1),
            r,
            budget,
            quote,
            DEFAULT_FX_FEE_RATE,
            t(14, 0),
        )
        .unwrap_err();
    assert!(
        matches!(err, LedgerError::OverBudget { bot: None, need, .. } if need == d("799.90")),
        "{err:?}"
    );
    assert_eq!(l.entries().len(), 1);
}

#[test]
fn no_conversion_on_a_stale_rate_or_without_the_cad() {
    let mut l = Ledger::<Virtual>::new();
    l.deposit(Currency::Cad, d("1000"), t(13, 0)).unwrap();
    let budget = Budget {
        equity_cad: d("1000"),
        usd_cad: d("1.38"),
    };
    let r = || Reservation::new(None, d("5"), d("100"), d("1"));
    let now = t(14, 30);
    let old = FxQuote {
        ask: d("1.385"),
        at: now - TimeDelta::seconds(61),
    };
    let err = l
        .reserve_entry(
            IntentId::from_u128(1),
            r(),
            budget,
            old,
            DEFAULT_FX_FEE_RATE,
            now,
        )
        .unwrap_err();
    assert!(matches!(err, LedgerError::StaleRate(_)), "{err:?}");
    assert!(err.to_string().contains("61 seconds old"), "{err}");
    let no_ask = FxQuote {
        ask: d("0"),
        at: now,
    };
    assert!(matches!(
        l.reserve_entry(
            IntentId::from_u128(1),
            r(),
            budget,
            no_ask,
            DEFAULT_FX_FEE_RATE,
            now
        ),
        Err(LedgerError::StaleRate(_))
    ));
    // At 60 seconds the quote still counts. CAD 1,000 buys about USD 721.8, short of USD 501 x 2.
    let fresh = FxQuote {
        ask: d("1.385"),
        at: now - TimeDelta::seconds(60),
    };
    let big = Reservation::new(None, d("10"), d("100"), d("2"));
    assert!(matches!(
        l.reserve_entry(
            IntentId::from_u128(1),
            big,
            budget,
            fresh,
            DEFAULT_FX_FEE_RATE,
            now
        ),
        Err(LedgerError::OverBudget { .. })
    ));
    assert_eq!(l.entries().len(), 1);
    assert!(l.conversions().is_empty());
    l.reserve_entry(
        IntentId::from_u128(1),
        r(),
        budget,
        fresh,
        DEFAULT_FX_FEE_RATE,
        now,
    )
    .unwrap();
    assert_eq!(l.cash(Currency::Usd), d("501"));
    l.check().unwrap();
}

#[test]
fn usd_already_held_is_used_before_any_conversion() {
    let mut l = Ledger::<Virtual>::new();
    l.deposit(Currency::Cad, d("10000"), t(13, 0)).unwrap();
    l.deposit(Currency::Usd, d("300"), t(13, 0)).unwrap();
    let budget = Budget {
        equity_cad: d("10414"),
        usd_cad: d("1.38"),
    };
    let quote = FxQuote {
        ask: d("1.40"),
        at: t(14, 30),
    };
    // USD 200 is covered: no conversion.
    let small = Reservation::new(None, d("2"), d("100"), d("0"));
    let fx = l
        .reserve_entry(
            IntentId::from_u128(1),
            small,
            budget,
            quote,
            DEFAULT_FX_FEE_RATE,
            t(14, 30),
        )
        .unwrap();
    assert_eq!(fx, None);
    // USD 250 more, with 100 free: only the USD 150 short is bought.
    let more = Reservation::new(None, d("2.5"), d("100"), d("0"));
    l.reserve_entry(
        IntentId::from_u128(2),
        more,
        budget,
        quote,
        DEFAULT_FX_FEE_RATE,
        t(14, 30),
    )
    .unwrap();
    assert_eq!(l.conversions()[0].to_amount, d("150"));
    assert_eq!(l.conversions()[0].from_amount, d("210.00"));
    assert_eq!(l.conversions()[0].fee, d("0.07"));
    assert_eq!(l.cash(Currency::Usd), d("450"));
    assert_eq!(l.reserved_usd(), d("450"));
}

#[test]
fn a_reset_needs_a_flat_account_and_takes_each_currency_to_zero() {
    let mut l = Ledger::<Virtual>::new();
    l.deposit(Currency::Cad, d("100000"), t(13, 0)).unwrap();
    l.deposit(Currency::Usd, d("5000"), t(13, 0)).unwrap();
    l.record_fill(fill(
        "E-1",
        Side::Buy,
        "10",
        "100",
        "1",
        t(14, 31),
        "1.30",
        entry(),
    ))
    .unwrap();
    assert_eq!(l.reset(d("50000"), t(15, 0)), Err(LedgerError::NotFlat));
    // Nor with an entry working and no position.
    let mut working = Ledger::<Virtual>::new();
    working.deposit(Currency::Usd, d("5000"), t(13, 0)).unwrap();
    working
        .reserve(
            IntentId::from_u128(4),
            Reservation::new(None, d("10"), d("100"), d("1")),
            Budget {
                equity_cad: d("6500"),
                usd_cad: d("1.30"),
            },
        )
        .unwrap();
    assert_eq!(
        working.reset(d("50000"), t(15, 0)),
        Err(LedgerError::NotFlat)
    );
    assert_eq!(working.entries().len(), 1);
    l.record_fill(fill(
        "E-2",
        Side::Sell,
        "10",
        "100",
        "1",
        t(15, 1),
        "1.30",
        Why::Exit(ExitReason::Flatten),
    ))
    .unwrap();
    let before = l.entries().len();
    l.reset(d("50000"), t(15, 2)).unwrap();
    assert_eq!(
        rows(&l)[before..],
        [
            ("RESET", Currency::Cad, d("-100000")),
            ("RESET", Currency::Usd, d("-4998")),
            ("DEPOSIT", Currency::Cad, d("50000")),
        ]
    );
    assert_eq!(
        (l.cash(Currency::Cad), l.cash(Currency::Usd)),
        (d("50000"), d("0"))
    );
    // History stays.
    assert_eq!(l.trades().len(), 1);
    assert_eq!(l.executions().len(), 2);
    l.check().unwrap();
}

#[test]
fn a_withdrawal_takes_only_free_money() {
    let mut l = Ledger::<Virtual>::new();
    l.deposit(Currency::Usd, d("1000"), t(13, 0)).unwrap();
    let budget = Budget {
        equity_cad: d("1300"),
        usd_cad: d("1.30"),
    };
    l.reserve(
        IntentId::from_u128(1),
        Reservation::new(None, d("6"), d("100"), d("0")),
        budget,
    )
    .unwrap();
    assert_eq!(
        l.withdraw(Currency::Usd, d("401"), t(14, 0)),
        Err(LedgerError::NotEnoughCash {
            currency: Currency::Usd,
            have: d("400"),
            need: d("401")
        })
    );
    l.withdraw(Currency::Usd, d("400"), t(14, 0)).unwrap();
    assert_eq!(l.entries().last().unwrap().amount, d("-400"));
    assert!(l.withdraw(Currency::Cad, d("0.01"), t(14, 0)).is_err());
    assert!(matches!(
        l.deposit(Currency::Cad, d("0"), t(14, 0)),
        Err(LedgerError::Rule(_))
    ));
}

#[test]
fn paper_and_live_take_broker_syncs_and_conversions_but_no_pretend_money() {
    let mut l = Ledger::<Paper>::new();
    l.broker_sync(
        Currency::Usd,
        d("2500"),
        "opening balance from the statement",
        t(13, 0),
    )
    .unwrap();
    l.broker_sync(Currency::Cad, d("-3.10"), "interest charged", t(13, 0))
        .unwrap();
    assert_eq!(
        l.entries()[0].note.as_deref(),
        Some("opening balance from the statement")
    );
    let err = l
        .record_conversion(FxConversion {
            id: 0,
            from: Currency::Usd,
            to: Currency::Cad,
            from_amount: d("2600"),
            to_amount: d("3500"),
            rate: d("1.35"),
            fee: d("0"),
            fee_currency: Currency::Usd,
            source: RateSource::BrokerFill,
            reason: FxReason::Broker,
            intent: None,
            at: t(14, 0),
        })
        .unwrap_err();
    assert_eq!(
        err,
        LedgerError::NotEnoughCash {
            currency: Currency::Usd,
            have: d("2500"),
            need: d("2600")
        }
    );
    l.record_conversion(FxConversion {
        id: 0,
        from: Currency::Usd,
        to: Currency::Cad,
        from_amount: d("2000"),
        to_amount: d("2700"),
        rate: d("1.35"),
        fee: d("2"),
        fee_currency: Currency::Usd,
        source: RateSource::BrokerFill,
        reason: FxReason::Broker,
        intent: None,
        at: t(14, 0),
    })
    .unwrap();
    assert_eq!(l.cash(Currency::Usd), d("498"));
    assert_eq!(l.cash(Currency::Cad), d("2696.90"));
    assert!(l.entries()[2..].iter().all(|e| e.link == Link::Fx(1)));
    l.check().unwrap();
    // Pretend money doesn't compile here: see tests/ui/fail_deposit_into_paper.rs.
    assert_eq!(Paper::ENV, Env::Paper);
}

#[test]
fn rows_are_rounded_the_way_the_database_rounds_them() {
    let mut l = Ledger::<Virtual>::new();
    // DECIMAL(19,4): half away from zero, in and out.
    l.deposit(Currency::Usd, d("10.00005"), t(13, 0)).unwrap();
    l.deposit(Currency::Usd, d("1.23454"), t(13, 0)).unwrap();
    l.withdraw(Currency::Usd, d("0.00005"), t(13, 0)).unwrap();
    assert_eq!(
        rows(&l),
        [
            ("DEPOSIT", Currency::Usd, d("10.0001")),
            ("DEPOSIT", Currency::Usd, d("1.2345")),
            ("WITHDRAWAL", Currency::Usd, d("-0.0001")),
        ]
    );
    assert_eq!(l.cash(Currency::Usd), d("11.2345"));
    // A fill's value too: 3 shares at 0.33335 is USD 1.00005, so 1.0001 out.
    l.record_fill(fill(
        "E-1",
        Side::Buy,
        "3",
        "0.33335",
        "0",
        t(14, 31),
        "1.30",
        entry(),
    ))
    .unwrap();
    assert_eq!(l.entries().last().unwrap().amount, d("-1.0001"));
    assert_eq!(l.cash(Currency::Usd), d("10.2344"));
    // A row that rounds to nothing is refused, and nothing is written.
    assert!(matches!(
        l.deposit(Currency::Usd, d("0.00004"), t(13, 0)),
        Err(LedgerError::Rule(_))
    ));
    assert_eq!(l.entries().len(), 4);
    l.check().unwrap();
}

#[test]
fn a_conversion_is_written_whole_or_not_at_all() {
    let mut l = Ledger::<Virtual>::new();
    l.deposit(Currency::Cad, d("100"), t(13, 0)).unwrap();
    let fx = |to_amount: &str, fee: &str| FxConversion {
        id: 0,
        from: Currency::Cad,
        to: Currency::Usd,
        from_amount: d("10"),
        to_amount: d(to_amount),
        rate: d("0.72"),
        fee: d(fee),
        fee_currency: Currency::Cad,
        source: RateSource::IbkrQuote,
        reason: FxReason::Manual,
        intent: None,
        at: t(14, 0),
    };
    // USD that rounds to nothing: refused before the CAD leaves.
    assert!(matches!(
        l.record_conversion(fx("0.00004", "0")),
        Err(LedgerError::Rule(_))
    ));
    assert_eq!(l.entries().len(), 1);
    assert!(l.conversions().is_empty());
    // A fee that rounds to nothing is no fee: two rows, and the conversion keeps the rounded amounts.
    assert_eq!(l.record_conversion(fx("7.20004", "0.00004")), Ok(1));
    assert_eq!(
        rows(&l)[1..],
        [
            ("FX_CONVERT", Currency::Cad, d("-10")),
            ("FX_CONVERT", Currency::Usd, d("7.2000")),
        ]
    );
    assert_eq!(
        (l.conversions()[0].to_amount, l.conversions()[0].fee),
        (d("7.2000"), d("0"))
    );
    // The CAD it needs includes a CAD fee.
    assert_eq!(
        l.record_conversion(FxConversion {
            from_amount: d("89.99"),
            ..fx("64.79", "0.02")
        }),
        Err(LedgerError::NotEnoughCash {
            currency: Currency::Cad,
            have: d("90"),
            need: d("90.01")
        })
    );
    assert_eq!(l.entries().len(), 3);
    l.check().unwrap();
}

#[test]
fn a_reset_to_nothing_writes_nothing() {
    let mut l = Ledger::<Virtual>::new();
    l.deposit(Currency::Cad, d("1000"), t(13, 0)).unwrap();
    assert!(matches!(
        l.reset(d("0"), t(14, 0)),
        Err(LedgerError::Rule(_))
    ));
    assert_eq!(rows(&l), [("DEPOSIT", Currency::Cad, d("1000"))]);
}

#[test]
fn a_dividend_names_its_corporate_action() {
    let mut l = Ledger::<Virtual>::new();
    l.record_dividend(42, Currency::Usd, d("2.40"), t(13, 0))
        .unwrap();
    assert_eq!(l.entries()[0].link, Link::CorporateAction(42));
    assert!(matches!(
        l.record_dividend(42, Currency::Usd, d("-2.40"), t(13, 0)),
        Err(LedgerError::Rule(_))
    ));
}

#[test]
fn equity_counts_positions_at_their_mark_or_at_cost() {
    let mut l = Ledger::<Virtual>::new();
    l.deposit(Currency::Cad, d("1000"), t(13, 0)).unwrap();
    l.deposit(Currency::Usd, d("2000"), t(13, 0)).unwrap();
    l.record_fill(fill(
        "E-1",
        Side::Buy,
        "10",
        "100",
        "1",
        t(14, 31),
        "1.30",
        entry(),
    ))
    .unwrap();
    // Not marked yet: at cost, 100.10 a share.
    assert_eq!(l.equity_cad(d("1.30")), d("1000") + d("2000") * d("1.30"));
    l.mark(&aapl(), d("110"));
    assert_eq!(l.market_value_usd(), d("1100"));
    assert_eq!(
        l.equity_cad(d("1.30")),
        d("1000") + (d("999") + d("1100")) * d("1.30")
    );
}

/// The rules of `CK_Ledger_Type`, `CK_Ledger_Signs`, `CK_Ledger_Links`, `CK_Ledger_FakeMoney` and
/// `CK_Ledger_BrokerSync`, read from the migration itself, so the ledger and the database can't drift apart.
#[test]
fn each_entry_type_follows_the_databases_rules() {
    let sql = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../db/V001__baseline.sql"),
    )
    .unwrap();
    let constraint = |name: &str| -> String {
        let start = sql.find(&format!("CONSTRAINT {name} CHECK")).unwrap();
        let rest = &sql[start + name.len() + 11..];
        let end = rest.find("CONSTRAINT ").unwrap_or(rest.len());
        rest[..end].to_string()
    };
    // Every `IN ('A','B')` list of a constraint, in order.
    let lists = |text: &str| -> Vec<Vec<String>> {
        text.split("IN (")
            .skip(1)
            .map(|part| {
                part[..part.find(')').unwrap()]
                    .split(',')
                    .map(|s| s.trim().trim_matches('\'').to_string())
                    .collect()
            })
            .collect()
    };
    let names: Vec<String> = EntryKind::ALL
        .iter()
        .map(|k| k.db_name().to_string())
        .collect();
    let mut types = lists(&constraint("CK_Ledger_Type")).remove(0);
    let mut ours = names.clone();
    types.sort();
    ours.sort();
    assert_eq!(types, ours);

    let kind = |name: &str| *EntryKind::ALL.iter().find(|k| k.db_name() == name).unwrap();
    let signs = lists(&constraint("CK_Ledger_Signs"));
    let (one, ten) = (Decimal::ONE, Decimal::TEN);
    for name in &signs[0] {
        let k = kind(name);
        assert!(
            k.sign_allows(-one) && !k.sign_allows(one),
            "{name} takes money out"
        );
    }
    for name in &signs[1] {
        let k = kind(name);
        assert!(
            k.sign_allows(one) && !k.sign_allows(-one),
            "{name} brings money in"
        );
    }
    for name in &signs[2] {
        let k = kind(name);
        assert!(
            k.sign_allows(ten) && k.sign_allows(-ten),
            "{name} goes either way"
        );
    }
    assert_eq!(signs.iter().map(Vec::len).sum::<usize>(), names.len());
    for k in EntryKind::ALL {
        assert!(
            !k.sign_allows(Decimal::ZERO),
            "CK_Ledger_Amount: {} of zero",
            k.db_name()
        );
    }

    let text = constraint("CK_Ledger_Links");
    let links = lists(&text);
    let any = [
        Link::None,
        Link::Execution("E".into()),
        Link::Fx(1),
        Link::CorporateAction(1),
    ];
    // The execution rows, the FX rows, then the dividend (written `= 'DIVIDEND'`), then the free ones.
    let needs = [
        (links[0].clone(), Link::Execution("E".into())),
        (links[1].clone(), Link::Fx(1)),
        (vec!["DIVIDEND".to_string()], Link::CorporateAction(1)),
    ];
    assert!(text.contains("EntryType = 'DIVIDEND' AND CorporateActionId IS NOT NULL"));
    for (names, link) in &needs {
        for name in names {
            let k = kind(name);
            for l in &any {
                assert_eq!(k.link_allows(l), l == link, "{name} with {l:?}");
            }
        }
    }
    for name in &links[2] {
        assert!(
            any.iter().all(|l| kind(name).link_allows(l)),
            "{name} needs no link"
        );
    }
    assert_eq!(
        links[0].len() + links[1].len() + 1 + links[2].len(),
        names.len()
    );

    let fake = lists(&constraint("CK_Ledger_FakeMoney")).remove(0);
    for k in EntryKind::ALL {
        let virtual_only = fake.iter().any(|n| n == k.db_name());
        let sync = k == EntryKind::BrokerSync;
        assert_eq!(k.env_allows(Env::Virtual), !sync, "{}", k.db_name());
        for env in [Env::Paper, Env::Live] {
            assert_eq!(
                k.env_allows(env),
                !virtual_only,
                "{} in {env:?}",
                k.db_name()
            );
        }
    }
    assert!(
        constraint("CK_Ledger_BrokerSync")
            .contains("EntryType <> 'BROKER_SYNC' OR Env IN ('PAPER','LIVE')")
    );
}

#[test]
fn every_exit_reason_is_one_the_database_takes() {
    let sql = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../db/V001__baseline.sql"),
    )
    .unwrap();
    let line = sql
        .lines()
        .find(|l| l.contains("CONSTRAINT CK_Trade_ExitReason"))
        .unwrap();
    let list = &line[line.find("IN (").unwrap() + 4..line.rfind(')').unwrap()];
    let mut theirs: Vec<&str> = list
        .trim_end_matches(')')
        .split(',')
        .map(|s| s.trim_matches('\''))
        .collect();
    let mut ours: Vec<&str> = [
        ExitReason::Target,
        ExitReason::Stop,
        ExitReason::Signal,
        ExitReason::AiExit,
        ExitReason::MaxHold,
        ExitReason::Cutoff,
        ExitReason::Manual,
        ExitReason::Flatten,
        ExitReason::Risk,
    ]
    .iter()
    .map(|r| r.db_name())
    .collect();
    theirs.sort();
    ours.sort();
    assert_eq!(theirs, ours);
    for (s, r) in [
        ("IBKR_QUOTE", RateSource::IbkrQuote),
        ("BOC_DAILY", RateSource::BocDaily),
        ("BROKER_FILL", RateSource::BrokerFill),
    ] {
        assert_eq!(r.db_name(), s);
        assert!(sql.contains(&format!("'{s}'")));
    }
    for (s, r) in [
        ("AUTO_FOR_ORDER", FxReason::AutoForOrder),
        ("MANUAL", FxReason::Manual),
        ("SWEEP", FxReason::Sweep),
        ("BROKER", FxReason::Broker),
    ] {
        assert_eq!(r.db_name(), s);
        assert!(sql.contains(&format!("'{s}'")));
    }
}

/// A Paper account's books as they stand before a conversion: USD from IBKR's balance, no CAD.
fn paper_books() -> Ledger<Paper> {
    let mut l = Ledger::<Paper>::new();
    l.broker_sync(Currency::Usd, d("1200"), "IBKR's USD balance", t(13, 0))
        .unwrap();
    l
}

fn conversion(fee: &str, fee_currency: Currency) -> BrokerConversion {
    BrokerConversion {
        usd: d("25000"),
        cad: d("35030.50"),
        fee: d(fee),
        fee_currency,
        at: t(13, 31),
    }
}

/// The rows a ledger wrote after its first `skip`: (currency, amount, kind, link).
fn rows_after(l: &Ledger<Paper>, skip: usize) -> Vec<(Currency, Decimal, EntryKind, Link)> {
    l.entries()[skip..]
        .iter()
        .map(|e| (e.currency, e.amount, e.kind, e.link.clone()))
        .collect()
}

#[test]
fn the_cash_plans_conversion_brings_its_cad_in_and_turns_it_into_usd() {
    let mut l = paper_books();
    let id = l
        .record_broker_conversion(conversion("2.80", Currency::Cad))
        .unwrap();
    assert_eq!(id, 1);
    // The CAD it spent, commission included, comes in from IBKR; the conversion takes all of it out again.
    assert_eq!(
        rows_after(&l, 1),
        vec![
            (
                Currency::Cad,
                d("35033.30"),
                EntryKind::BrokerSync,
                Link::None
            ),
            (
                Currency::Cad,
                d("-35030.50"),
                EntryKind::FxConvert,
                Link::Fx(1)
            ),
            (Currency::Usd, d("25000"), EntryKind::FxConvert, Link::Fx(1)),
            (Currency::Cad, d("-2.80"), EntryKind::FxFee, Link::Fx(1)),
        ]
    );
    assert_eq!(
        l.entries()[1].note.as_deref(),
        Some("CAD the cash plan's conversion spent at IBKR")
    );
    assert!(l.entries()[1..].iter().all(|e| e.at == t(13, 31)));
    assert_eq!(l.cash(Currency::Cad), d("0"));
    assert_eq!(l.cash(Currency::Usd), d("26200"));
    let fx = &l.conversions()[0];
    assert_eq!((fx.from, fx.to), (Currency::Cad, Currency::Usd));
    assert_eq!((fx.from_amount, fx.to_amount), (d("35030.50"), d("25000")));
    // `to` for one `from`, as the column says: USD for one CAD, to 8 places.
    assert_eq!(fx.rate, d("0.71366381"));
    assert_eq!((fx.fee, fx.fee_currency), (d("2.80"), Currency::Cad));
    assert_eq!(fx.source, RateSource::BrokerFill);
    assert_eq!(fx.reason, FxReason::Broker);
    assert_eq!(fx.intent, None);
    assert_eq!(fx.at, t(13, 31));
    l.check().unwrap();
}

#[test]
fn a_commission_in_usd_comes_out_of_the_usd_bought() {
    let mut l = paper_books();
    l.record_broker_conversion(conversion("2", Currency::Usd))
        .unwrap();
    assert_eq!(
        rows_after(&l, 1),
        vec![
            (
                Currency::Cad,
                d("35030.50"),
                EntryKind::BrokerSync,
                Link::None
            ),
            (
                Currency::Cad,
                d("-35030.50"),
                EntryKind::FxConvert,
                Link::Fx(1)
            ),
            (Currency::Usd, d("25000"), EntryKind::FxConvert, Link::Fx(1)),
            (Currency::Usd, d("-2"), EntryKind::FxFee, Link::Fx(1)),
        ]
    );
    assert_eq!(l.cash(Currency::Cad), d("0"));
    assert_eq!(l.cash(Currency::Usd), d("26198"));
    l.check().unwrap();

    // No commission, no fee row.
    let mut l = paper_books();
    l.record_broker_conversion(conversion("0", Currency::Usd))
        .unwrap();
    assert_eq!(l.entries().len(), 4);
    assert_eq!(l.cash(Currency::Usd), d("26200"));
    l.check().unwrap();
}

#[test]
fn a_conversion_that_cant_be_booked_writes_no_row_at_all() {
    let bad = [
        BrokerConversion {
            usd: d("0"),
            ..conversion("2", Currency::Usd)
        },
        BrokerConversion {
            usd: d("-25000"),
            ..conversion("2", Currency::Usd)
        },
        BrokerConversion {
            cad: d("0"),
            ..conversion("2", Currency::Usd)
        },
        BrokerConversion {
            cad: d("-1"),
            ..conversion("2", Currency::Usd)
        },
        conversion("-0.01", Currency::Cad),
        // Amounts that round to nothing at 4 places.
        BrokerConversion {
            usd: d("0.00004"),
            ..conversion("2", Currency::Usd)
        },
        // No rate at 8 places: far too little USD for the CAD.
        BrokerConversion {
            usd: d("0.0001"),
            cad: d("100000000"),
            ..conversion("0", Currency::Usd)
        },
    ];
    for c in bad {
        let mut l = paper_books();
        assert!(
            matches!(
                l.record_broker_conversion(c.clone()),
                Err(LedgerError::Rule(_))
            ),
            "{c:?}"
        );
        assert_eq!(l.entries().len(), 1, "{c:?}");
        assert!(l.conversions().is_empty());
        assert_eq!(l.cash(Currency::Cad), d("0"));
    }
}

#[test]
fn a_restart_does_a_broker_conversion_again_from_its_rows() {
    let mut l = paper_books();
    l.record_broker_conversion(conversion("2.80", Currency::Cad))
        .unwrap();
    // As the day reads the rows back: the CAD row, then the conversion once for its three rows.
    let sync = |n: usize| {
        let e = &l.entries()[n];
        BrokerPast::Sync {
            currency: e.currency,
            amount: e.amount,
            note: e.note.clone().unwrap_or_default(),
            at: e.at,
        }
    };
    let again = Ledger::<Paper>::replay_broker(vec![
        sync(0),
        sync(1),
        BrokerPast::Conversion(FxConversion {
            id: 0,
            ..l.conversions()[0].clone()
        }),
    ])
    .unwrap();
    assert_eq!(again.entries(), l.entries());
    assert_eq!(again.conversions(), l.conversions());
    assert_eq!(again.cash(Currency::Usd), d("26200"));
    assert_eq!(again.cash(Currency::Cad), d("0"));
    again.check().unwrap();
    // Without its CAD row first the conversion has nothing to spend: the rows are done again in their order.
    assert!(matches!(
        Ledger::<Paper>::replay_broker(vec![
            sync(0),
            BrokerPast::Conversion(l.conversions()[0].clone()),
        ]),
        Err(LedgerError::NotEnoughCash { .. })
    ));
}
