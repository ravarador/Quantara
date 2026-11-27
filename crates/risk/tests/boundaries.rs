//! PRD acceptance: every rule has passing tests at both sides of its boundary, and a rule that errors rejects.
//! Each case starts from one healthy Paper entry that passes everything, moves one input exactly onto the
//! rule's edge (must pass), then one smallest step past it (must fail with that rule's name).
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use domain::Env;
use risk::*;
use rust_decimal::Decimal;

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}
fn t(h: u32, m: u32, s: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, h, m, s).unwrap()
}

#[derive(Clone)]
struct F {
    entry: Entry,
    account: Account,
    stock: Stock,
    session: Option<Session>,
    limits: Limits,
    settings: Settings,
    now: DateTime<Utc>,
}

impl F {
    /// Tuesday 1 Dec 2026, 11:00 ET. Equity CAD 100,000 at 1.40; 10 shares at USD 100 with a stop at 98.
    fn new() -> F {
        let now = t(16, 0, 0);
        F {
            entry: Entry {
                env: Env::Paper,
                qty: d("10"),
                limit_usd: d("100"),
                stop_usd: d("98"),
                horizon: Horizon::Intraday,
                entry_commission_usd: d("1"),
            },
            account: Account {
                env: Env::Paper,
                live_armed: false,
                halted: false,
                bot_status: BotStatus::Running,
                health: Health::all_ok(),
                equity_cad: d("100000"),
                start_of_day_equity_cad: d("100000"),
                day_trading_pnl_cad: d("0"),
                daily_loss_latched: false,
                trading_equity_cad: d("100000"),
                drawdown_peak_cad: d("100000"),
                drawdown_latched: false,
                open_positions: 0,
                working_entries: 0,
                entries_today: 0,
                actions_last_60s: 0,
                strategy_exposure_cad: d("0"),
                overnight_exposure_cad: d("0"),
                available_usd: d("50000"),
                usd_cad: d("1.40"),
            },
            stock: Stock {
                approved_today: true,
                owned_by_bot: true,
                blocked: false,
                has_position: false,
                has_working_entry: false,
                entered_today: false,
                earnings_before_next_open: Some(false),
                median_1m_volume: d("50000"),
                quote: Some(Quote {
                    bid: d("99.98"),
                    ask: d("100.00"),
                    at: now - TimeDelta::seconds(1),
                }),
            },
            session: Some(Session {
                open: t(14, 30, 0),
                close: t(21, 0, 0),
                hold_decision_at: t(20, 30, 0),
                break_before_next_session: false,
            }),
            limits: Limits::broker_defaults(d("100000")),
            settings: Settings::default(),
            now,
        }
    }
    /// Moves the clock and keeps the quote one second old.
    fn at(&mut self, now: DateTime<Utc>) {
        self.now = now;
        if let Some(q) = self.stock.quote.as_mut() {
            q.at = now - TimeDelta::seconds(1);
        }
    }
    fn eval(&self) -> Decision {
        evaluate_entry(&EntryCtx {
            entry: &self.entry,
            account: &self.account,
            stock: &self.stock,
            session: self.session.as_ref(),
            limits: &self.limits,
            settings: &self.settings,
            now: self.now,
        })
    }
}

type Edit = fn(&mut F);

/// (rule, setup shared by both sides, edge that must pass, one step past that must fail with `rule`)
const CASES: &[(&str, Edit, Edit, Edit)] = &[
    (
        "R00_INPUT",
        |_| {},
        |f| f.entry.qty = d("1"),
        |f| f.entry.qty = d("0"),
    ),
    (
        "R00_INPUT",
        |_| {},
        |f| f.entry.qty = d("2"),
        |f| f.entry.qty = d("1.5"),
    ),
    (
        "R00_INPUT",
        |_| {},
        |f| f.entry.stop_usd = d("99.99"),
        |f| f.entry.stop_usd = d("100"),
    ),
    (
        "R00_INPUT",
        |_| {},
        |f| f.entry.env = Env::Paper,
        |f| f.entry.env = Env::Live,
    ),
    (
        "R01_SYSTEM_HEALTHY",
        |_| {},
        |_| {},
        |f| f.account.health.broker_connected = false,
    ),
    (
        "R01_SYSTEM_HEALTHY",
        |_| {},
        |_| {},
        |f| f.account.health.data_fresh = false,
    ),
    (
        "R01_SYSTEM_HEALTHY",
        |_| {},
        |_| {},
        |f| f.account.health.db_ok = false,
    ),
    (
        "R01_SYSTEM_HEALTHY",
        |_| {},
        |_| {},
        |f| f.account.health.clock_ok = false,
    ),
    (
        "R01_SYSTEM_HEALTHY",
        |_| {},
        |_| {},
        |f| f.account.health.reconciled = false,
    ),
    (
        "R01_SYSTEM_HEALTHY",
        |_| {},
        |_| {},
        |f| f.account.health.awake = false,
    ),
    (
        "R01_SYSTEM_HEALTHY",
        |_| {},
        |_| {},
        |f| f.account.health.disk_ok = false,
    ),
    (
        "R02_LIVE_ARMED",
        |f| {
            f.account.env = Env::Live;
            f.entry.env = Env::Live;
        },
        |f| f.account.live_armed = true,
        |f| f.account.live_armed = false,
    ),
    (
        "R03_NOT_HALTED",
        |_| {},
        |_| {},
        |f| f.account.halted = true,
    ),
    (
        "R03_NOT_HALTED",
        |_| {},
        |_| {},
        |f| f.account.bot_status = BotStatus::Paused,
    ),
    (
        "R03_NOT_HALTED",
        |_| {},
        |_| {},
        |f| f.account.bot_status = BotStatus::Suspended,
    ),
    (
        "R04_DRAWDOWN",
        |_| {},
        |f| f.account.trading_equity_cad = d("90000"),
        |f| f.account.trading_equity_cad = d("89999.99"),
    ),
    (
        "R04_DRAWDOWN",
        |_| {},
        |_| {},
        |f| f.account.drawdown_latched = true,
    ),
    // Planned loss is 10 x 2 x 1.40 = CAD 28, so -1,972 today reaches exactly -2% of 100,000.
    (
        "R05_DAILY_LOSS",
        |_| {},
        |f| f.account.day_trading_pnl_cad = d("-1972"),
        |f| f.account.day_trading_pnl_cad = d("-1972.01"),
    ),
    (
        "R05_DAILY_LOSS",
        |_| {},
        |_| {},
        |f| f.account.daily_loss_latched = true,
    ),
    (
        "R06_SESSION",
        |_| {},
        |f| f.at(t(14, 30, 0)),
        |f| f.at(t(14, 29, 59)),
    ),
    // Cutoff is 15 minutes before the 21:00 UTC close; multi-day so the late-entry rule doesn't fire first.
    (
        "R06_SESSION",
        |f| f.entry.horizon = Horizon::MultiDay,
        |f| f.at(t(20, 44, 59)),
        |f| f.at(t(20, 45, 0)),
    ),
    ("R06_SESSION", |_| {}, |_| {}, |f| f.session = None),
    (
        "R07_LATE_ENTRY",
        |_| {},
        |f| f.at(t(20, 29, 59)),
        |f| f.at(t(20, 30, 0)),
    ),
    // After the decision a multi-day entry must fit the overnight cap: 48,600 + 1,400 = 50% of 100,000.
    (
        "R07_LATE_ENTRY",
        |f| {
            f.entry.horizon = Horizon::MultiDay;
            f.at(t(20, 30, 0));
        },
        |f| f.account.overnight_exposure_cad = d("48600"),
        |f| f.account.overnight_exposure_cad = d("48600.01"),
    ),
    (
        "R07_LATE_ENTRY",
        |f| {
            f.entry.horizon = Horizon::MultiDay;
            f.at(t(20, 30, 0));
        },
        |f| f.limits.max_holding_days = 2,
        |f| f.limits.max_holding_days = 1,
    ),
    (
        "R07_LATE_ENTRY",
        |f| {
            f.entry.horizon = Horizon::MultiDay;
            f.at(t(20, 30, 0));
            f.session.as_mut().unwrap().break_before_next_session = true;
        },
        |f| f.limits.allow_weekend_holds = true,
        |f| f.limits.allow_weekend_holds = false,
    ),
    (
        "R07_LATE_ENTRY",
        |f| {
            f.entry.horizon = Horizon::MultiDay;
            f.at(t(20, 30, 0));
        },
        |f| f.stock.earnings_before_next_open = None,
        |f| f.stock.earnings_before_next_open = Some(true),
    ),
    (
        "R08_STOCK_ALLOWED",
        |_| {},
        |_| {},
        |f| f.stock.approved_today = false,
    ),
    (
        "R08_STOCK_ALLOWED",
        |_| {},
        |_| {},
        |f| f.stock.owned_by_bot = false,
    ),
    (
        "R08_STOCK_ALLOWED",
        |_| {},
        |_| {},
        |f| f.stock.blocked = true,
    ),
    (
        "R09_ONE_ENTRY",
        |_| {},
        |_| {},
        |f| f.stock.has_position = true,
    ),
    (
        "R09_ONE_ENTRY",
        |_| {},
        |_| {},
        |f| f.stock.has_working_entry = true,
    ),
    (
        "R09_ONE_ENTRY",
        |_| {},
        |_| {},
        |f| f.stock.entered_today = true,
    ),
    (
        "R10_OPEN_POSITIONS",
        |_| {},
        |f| f.account.open_positions = 4,
        |f| {
            f.account.open_positions = 4;
            f.account.working_entries = 1;
        },
    ),
    (
        "R11_TRADES_PER_DAY",
        |_| {},
        |f| f.account.entries_today = 9,
        |f| f.account.entries_today = 10,
    ),
    (
        "R12_ORDER_RATE",
        |_| {},
        |f| f.account.actions_last_60s = 19,
        |f| f.account.actions_last_60s = 20,
    ),
    (
        "R13_QUOTE",
        |_| {},
        |f| {
            let n = f.now;
            f.stock.quote.as_mut().unwrap().at = n - TimeDelta::seconds(5);
        },
        |f| {
            let n = f.now;
            f.stock.quote.as_mut().unwrap().at = n - TimeDelta::milliseconds(5001);
        },
    ),
    (
        "R13_QUOTE",
        |_| {},
        |f| {
            let n = f.now;
            f.stock.quote.as_mut().unwrap().at = n + TimeDelta::seconds(5);
        },
        |f| {
            let n = f.now;
            f.stock.quote.as_mut().unwrap().at = n + TimeDelta::milliseconds(5001);
        },
    ),
    // An empty bid side: the ask is moved down too, so the spread rule stays out of the way.
    (
        "R13_QUOTE",
        |f| f.stock.quote.as_mut().unwrap().ask = d("0.01"),
        |f| f.stock.quote.as_mut().unwrap().bid = d("0.01"),
        |f| f.stock.quote.as_mut().unwrap().bid = d("0"),
    ),
    (
        "R13_QUOTE",
        |_| {},
        |f| f.stock.quote.as_mut().unwrap().ask = d("99.98"),
        |f| f.stock.quote.as_mut().unwrap().ask = d("99.97"),
    ),
    ("R13_QUOTE", |_| {}, |_| {}, |f| f.stock.quote = None),
    (
        "R14_MIN_PRICE",
        |f| f.entry.stop_usd = d("4.90"),
        |f| f.entry.limit_usd = d("5.00"),
        |f| f.entry.limit_usd = d("4.99"),
    ),
    // 1,997 by 2,003 is exactly 30 bps of the mid.
    (
        "R15_SPREAD",
        |f| {
            f.entry.qty = d("1");
            f.entry.limit_usd = d("2003");
            f.entry.stop_usd = d("1990");
            f.stock.quote.as_mut().unwrap().ask = d("2003");
        },
        |f| f.stock.quote.as_mut().unwrap().bid = d("1997"),
        |f| f.stock.quote.as_mut().unwrap().bid = d("1996.99"),
    ),
    // At 1.25, 10 shares x USD 40 of risk is exactly CAD 500 = 0.5% of 100,000.
    (
        "R16_RISK_PER_TRADE",
        |f| {
            f.account.usd_cad = d("1.25");
            f.entry.limit_usd = d("100");
        },
        |f| f.entry.stop_usd = d("60"),
        |f| f.entry.stop_usd = d("59.99"),
    ),
    // 160 x 100 x 1.25 = CAD 20,000 = 20% of equity; the order cap is lifted so only the position rule binds.
    (
        "R17_POSITION_SIZE",
        |f| {
            f.account.usd_cad = d("1.25");
            f.limits.max_order_value_cad = d("50000");
        },
        |f| f.entry.qty = d("160"),
        |f| f.entry.qty = d("161"),
    ),
    (
        "R18_ORDER_VALUE",
        |f| {
            f.account.usd_cad = d("1.25");
            f.limits.max_position_pct = d("100");
        },
        |f| f.entry.qty = d("160"),
        |f| f.entry.qty = d("161"),
    ),
    (
        "R19_STRATEGY_SHARE",
        |_| {},
        |f| f.account.strategy_exposure_cad = d("48600"),
        |f| f.account.strategy_exposure_cad = d("48600.01"),
    ),
    (
        "R20_CASH",
        |_| {},
        |f| f.account.available_usd = d("1001"),
        |f| f.account.available_usd = d("1000.99"),
    ),
    // 10 shares is exactly 2% of a 500-share median minute.
    (
        "R21_LIQUIDITY",
        |_| {},
        |f| f.stock.median_1m_volume = d("500"),
        |f| f.stock.median_1m_volume = d("499"),
    ),
];

#[test]
fn the_baseline_passes_every_rule() {
    let dcs = F::new().eval();
    assert!(
        matches!(dcs, Decision::Approve { qty, .. } if qty == d("10")),
        "{dcs:?}"
    );
    assert_eq!(dcs.checks().len(), ENTRY_RULES.len());
    assert!(dcs.checks().iter().all(|c| c.outcome == Outcome::Pass));
}

#[test]
fn every_entry_rule_on_both_sides_of_its_boundary() {
    let mut covered = std::collections::BTreeSet::new();
    for (i, (rule, setup, edge, past)) in CASES.iter().enumerate() {
        let mut f = F::new();
        setup(&mut f);
        let mut a = f.clone();
        edge(&mut a);
        let at_edge = a.eval();
        assert_eq!(
            at_edge.failed_rule(),
            None,
            "case {i} {rule}: the edge value must pass, got {:?}",
            at_edge.checks().iter().find(|c| c.outcome != Outcome::Pass)
        );
        let mut b = f.clone();
        past(&mut b);
        let beyond = b.eval();
        assert_eq!(
            beyond.failed_rule(),
            Some(*rule),
            "case {i} {rule}: one step past must fail on this rule, got {:?}",
            beyond.checks().iter().find(|c| c.outcome != Outcome::Pass)
        );
        covered.insert(*rule);
    }
    for (name, _) in ENTRY_RULES {
        assert!(covered.contains(name), "{name} has no boundary test");
    }
    println!(
        "{} boundary cases cover all {} entry rules",
        CASES.len(),
        ENTRY_RULES.len()
    );
}

#[test]
fn live_needs_arming_but_paper_does_not() {
    let f = F::new();
    assert!(!f.account.live_armed);
    assert_eq!(f.eval().failed_rule(), None, "Paper ignores arming");
}

#[test]
fn no_exchange_rate_or_equity_is_an_error_that_rejects() {
    // Without them every money rule would compare zeros and pass, so the input rule must stop the order.
    for (rate, equity) in [
        ("0", "100000"),
        ("-1.40", "100000"),
        ("1.40", "0"),
        ("1.40", "-1"),
    ] {
        let mut f = F::new();
        f.account.usd_cad = d(rate);
        f.account.equity_cad = d(equity);
        let dcs = f.eval();
        assert_eq!(
            dcs.failed_rule(),
            Some("R00_INPUT"),
            "rate {rate}, equity {equity}"
        );
        assert_eq!(
            dcs.checks()[0].outcome,
            Outcome::Error,
            "rate {rate}, equity {equity}"
        );
    }
}

#[test]
fn a_rule_that_cannot_be_evaluated_rejects() {
    let mut f = F::new();
    f.stock.quote = None;
    let dcs = f.eval();
    assert_eq!(dcs.failed_rule(), Some("R13_QUOTE"));
    let errors: Vec<_> = dcs
        .checks()
        .iter()
        .filter(|c| c.outcome == Outcome::Error)
        .map(|c| c.rule)
        .collect();
    assert_eq!(
        errors,
        vec!["R13_QUOTE", "R15_SPREAD"],
        "both quote rules record an error"
    );
}

#[test]
fn an_overflow_is_an_error_not_a_crash() {
    let mut f = F::new();
    f.entry.qty = Decimal::MAX;
    let dcs = f.eval();
    assert_ne!(
        dcs.failed_rule(),
        Some(ENGINE_ERROR),
        "no panic reached the guard"
    );
    assert!(dcs.failed_rule().is_some());
    assert!(
        dcs.checks()
            .iter()
            .any(|c| c.outcome == Outcome::Error && c.detail.contains("overflow"))
    );
}

#[test]
fn every_rule_is_recorded_even_after_a_failure() {
    let mut f = F::new();
    f.account.halted = true;
    f.account.entries_today = 10;
    let dcs = f.eval();
    assert_eq!(
        dcs.failed_rule(),
        Some("R03_NOT_HALTED"),
        "the first failure in order is reported"
    );
    let failed: Vec<_> = dcs
        .checks()
        .iter()
        .filter(|c| c.outcome == Outcome::Fail)
        .map(|c| c.rule)
        .collect();
    assert_eq!(failed, vec!["R03_NOT_HALTED", "R11_TRADES_PER_DAY"]);
    let json: serde_json::Value = serde_json::from_str(&dcs.checks_json()).unwrap();
    assert_eq!(json.as_array().unwrap().len(), ENTRY_RULES.len());
}

// ------------------------------------------------------------------ exits

fn troubled_account() -> Account {
    // Everything that blocks entries is wrong at once; exits must still go through.
    let mut a = F::new().account;
    a.env = Env::Live;
    a.live_armed = false;
    a.halted = true;
    a.bot_status = BotStatus::Suspended;
    a.health = Health {
        broker_connected: false,
        data_fresh: false,
        db_ok: true,
        clock_ok: false,
        reconciled: false,
        awake: false,
        disk_ok: false,
    };
    a.daily_loss_latched = true;
    a.drawdown_latched = true;
    a
}

fn exit() -> Exit {
    Exit {
        env: Env::Live,
        qty: d("100"),
        position_qty: d("100"),
        other_working_sells: d("0"),
        stop_change: None,
    }
}

fn eval_exit(x: &Exit) -> Decision {
    evaluate_exit(&ExitCtx {
        exit: x,
        account: &troubled_account(),
    })
}

#[test]
fn exits_ignore_halts_limits_and_health() {
    assert_eq!(eval_exit(&exit()).failed_rule(), None);
}

#[test]
fn every_exit_rule_on_both_sides_of_its_boundary() {
    type XEdit = fn(&mut Exit);
    let cases: &[(&str, XEdit, XEdit)] = &[
        ("X00_INPUT", |x| x.qty = d("1"), |x| x.qty = d("0")),
        ("X00_INPUT", |x| x.qty = d("2"), |x| x.qty = d("2.5")),
        ("X00_INPUT", |x| x.env = Env::Live, |x| x.env = Env::Paper),
        (
            "X01_NO_OVERSELL",
            |x| x.qty = d("100"),
            |x| x.qty = d("101"),
        ),
        (
            "X01_NO_OVERSELL",
            |x| {
                x.qty = d("60");
                x.other_working_sells = d("40");
            },
            |x| {
                x.qty = d("60");
                x.other_working_sells = d("41");
            },
        ),
        (
            "X02_STOP_ONLY_UP",
            |x| x.stop_change = Some((d("98"), d("98"))),
            |x| x.stop_change = Some((d("98"), d("97.99"))),
        ),
        (
            "X02_STOP_ONLY_UP",
            |x| x.stop_change = Some((d("98"), d("98.01"))),
            |x| x.stop_change = Some((d("98"), d("0"))),
        ),
    ];
    let mut covered = std::collections::BTreeSet::new();
    for (i, (rule, edge, past)) in cases.iter().enumerate() {
        let mut a = exit();
        edge(&mut a);
        assert_eq!(
            eval_exit(&a).failed_rule(),
            None,
            "exit case {i} {rule}: edge must pass"
        );
        let mut b = exit();
        past(&mut b);
        assert_eq!(
            eval_exit(&b).failed_rule(),
            Some(*rule),
            "exit case {i} {rule}: past the edge must fail"
        );
        covered.insert(*rule);
    }
    for (name, _) in EXIT_RULES {
        assert!(covered.contains(name), "{name} has no boundary test");
    }
}
