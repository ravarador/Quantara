//! Two properties over random inputs (deterministic seed, so a failure always reproduces):
//!  1. Sizing (Doc 5) and the risk check agree: whatever sizing produces, risk approves, and one share
//!     more fails one of the size rules, so sizing is neither looser nor needlessly tighter.
//!  2. On wild inputs the check never panics, and every approval holds up against an independent
//!     floating-point re-check of each limit.
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use domain::Env;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};
use risk::sizing::{Commission, Sizing, SizingInput, size};
use risk::*;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}
fn t(h: u32, m: u32, s: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, h, m, s).unwrap()
}
fn dec(units: i64, scale: u32) -> Decimal {
    Decimal::new(units, scale)
}

fn runner(cases: u32) -> TestRunner {
    TestRunner::new_with_rng(
        Config {
            cases,
            failure_persistence: None,
            ..Config::default()
        },
        TestRng::deterministic_rng(RngAlgorithm::ChaCha),
    )
}

#[derive(Debug, Clone)]
struct World {
    entry: Entry,
    account: Account,
    stock: Stock,
    session: Option<Session>,
    limits: Limits,
    now: DateTime<Utc>,
}

impl World {
    fn healthy(equity: Decimal) -> World {
        let now = t(16, 0, 0);
        World {
            entry: Entry {
                env: Env::Paper,
                qty: d("1"),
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
                equity_cad: equity,
                start_of_day_equity_cad: equity,
                day_trading_pnl_cad: d("0"),
                daily_loss_latched: false,
                trading_equity_cad: equity,
                drawdown_peak_cad: equity,
                drawdown_latched: false,
                open_positions: 0,
                working_entries: 0,
                entries_today: 0,
                actions_last_60s: 0,
                strategy_exposure_cad: d("0"),
                overnight_exposure_cad: d("0"),
                available_usd: d("0"),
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
                    bid: d("99.99"),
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
            limits: Limits::broker_defaults(equity),
            now,
        }
    }
    fn eval(&self) -> Decision {
        let settings = Settings::default();
        evaluate_entry(&EntryCtx {
            entry: &self.entry,
            account: &self.account,
            stock: &self.stock,
            session: self.session.as_ref(),
            limits: &self.limits,
            settings: &settings,
            now: self.now,
        })
    }
}

// ------------------------------------------------------------------ 1. sizing and risk agree

#[derive(Debug, Clone)]
struct SizeCase {
    equity: Decimal,
    rate: Decimal,
    risk_pct: Decimal,
    pos_pct: Decimal,
    order_cap: Decimal,
    entry: Decimal,
    stop: Decimal,
    cash: Decimal,
    vol: Decimal,
    part_pct: Decimal,
}

/// Half the cases use round numbers, where exact boundaries (and rounding mistakes) are most likely.
fn size_case() -> impl Strategy<Value = SizeCase> {
    let random = (
        500u32..500_000,
        12_000i64..15_000,
        1i64..500,
        1i64..100,
        100u32..200_000,
        500i64..100_000,
        1i64..2_000,
        0u32..200_000,
        0u32..100_000,
        1i64..2_500,
    )
        .prop_map(
            |(eq, rate, risk, pos, cap, entry_c, gap_c, cash, vol, part)| {
                let entry = dec(entry_c, 2);
                SizeCase {
                    equity: eq.into(),
                    rate: dec(rate, 4),
                    risk_pct: dec(risk, 2),
                    pos_pct: dec(pos, 0),
                    order_cap: cap.into(),
                    entry,
                    stop: entry - dec(gap_c.min(entry_c - 1), 2),
                    cash: cash.into(),
                    vol: vol.into(),
                    part_pct: dec(part, 2),
                }
            },
        );
    let round = (
        prop::sample::select(vec![10_000i64, 20_000, 50_000, 100_000, 250_000]),
        prop::sample::select(vec![(125i64, 2u32), (140, 2), (150, 2), (1, 0)]),
        prop::sample::select(vec![(25i64, 2u32), (50, 2), (1, 0), (2, 0), (5, 0)]),
        prop::sample::select(vec![10i64, 20, 25, 50, 100]),
        prop::sample::select(vec![1_000i64, 5_000, 20_000, 25_000, 1_000_000]),
        prop::sample::select(vec![
            (25i64, 0u32),
            (50, 0),
            (100, 0),
            (125, 0),
            (200, 0),
            (8, 0),
        ]),
        prop::sample::select(vec![(1i64, 0u32), (2, 0), (25, 1), (5, 0), (4, 0)]),
        prop::sample::select(vec![1_000i64, 10_000, 16_000, 20_000, 100_000]),
        prop::sample::select(vec![500i64, 1_000, 8_000, 50_000]),
        prop::sample::select(vec![(1i64, 0u32), (2, 0), (5, 0), (25, 0)]),
    )
        .prop_map(
            |(eq, (rm, rs), (km, ks), pos, cap, (em, es), (gm, gs), cash, vol, (pm, ps))| {
                let entry = dec(em, es);
                let gap = dec(gm, gs).min(entry - d("0.01"));
                SizeCase {
                    equity: eq.into(),
                    rate: dec(rm, rs),
                    risk_pct: dec(km, ks),
                    pos_pct: pos.into(),
                    order_cap: cap.into(),
                    entry,
                    stop: entry - gap,
                    cash: cash.into(),
                    vol: vol.into(),
                    part_pct: dec(pm, ps),
                }
            },
        );
    prop_oneof![random, round]
}

fn world_for(c: &SizeCase, qty: Decimal) -> World {
    let mut w = World::healthy(c.equity);
    w.account.usd_cad = c.rate;
    w.account.available_usd = c.cash;
    w.stock.median_1m_volume = c.vol;
    w.limits.risk_per_trade_pct = c.risk_pct;
    w.limits.max_position_pct = c.pos_pct;
    w.limits.max_order_value_cad = c.order_cap;
    w.limits.max_participation_pct = c.part_pct;
    // Rules sizing doesn't model are opened up, so only the five shared caps can bind.
    w.limits.max_daily_loss_pct = d("50");
    w.limits.max_strategy_share_pct = d("100");
    w.limits.min_price_usd = d("0");
    w.entry.qty = qty;
    w.entry.limit_usd = c.entry;
    w.entry.stop_usd = c.stop;
    w.entry.entry_commission_usd = Commission::ibkr_fixed_us().one_side(qty, c.entry);
    w
}

#[test]
fn sizing_and_risk_agree_on_ten_thousand_cases() {
    let (sized, binding_seen) = (Cell::new(0u32), RefCell::new(BTreeMap::<&str, u32>::new()));
    runner(10_000)
        .run(&size_case(), |c| {
            let input = SizingInput {
                equity_cad: c.equity,
                usd_cad: c.rate,
                entry_usd: c.entry,
                stop_usd: c.stop,
                target_usd: None,
                spread_usd: d("0.02"),
                risk_per_trade_pct: c.risk_pct,
                max_position_pct: c.pos_pct,
                max_order_value_cad: c.order_cap,
                available_usd: c.cash,
                liquidity_cap_shares: c.part_pct * c.vol / Decimal::ONE_HUNDRED,
                max_cost_share_of_reward_pct: d("100"),
                commission: Commission::ibkr_fixed_us(),
            };
            if let Sizing::Size { qty, binding, .. } = size(&input) {
                sized.set(sized.get() + 1);
                *binding_seen.borrow_mut().entry(binding).or_default() += 1;
                let w = world_for(&c, qty);
                let dcs = w.eval();
                prop_assert_eq!(
                    dcs.failed_rule(),
                    None,
                    "sizing gave {} shares but risk refused: {:?} for {:?}",
                    qty,
                    dcs.checks().iter().find(|k| k.outcome != Outcome::Pass),
                    c
                );
                let more = world_for(&c, qty + Decimal::ONE).eval();
                let size_rules = [
                    "R16_RISK_PER_TRADE",
                    "R17_POSITION_SIZE",
                    "R18_ORDER_VALUE",
                    "R20_CASH",
                    "R21_LIQUIDITY",
                ];
                prop_assert!(
                    more.failed_rule().is_some_and(|r| size_rules.contains(&r)),
                    "sizing stopped at {} ({}) but risk would allow one more share: {:?}",
                    qty,
                    binding,
                    c
                );
            }
            Ok(())
        })
        .unwrap();
    let seen = binding_seen.into_inner();
    println!(
        "{} of 10,000 cases sized; binding caps: {seen:?}",
        sized.get()
    );
    assert!(sized.get() > 4_000, "too few sized cases: {}", sized.get());
    for cap in [
        "risk per trade",
        "max position",
        "max order value",
        "available cash",
        "share of volume",
    ] {
        assert!(
            seen.get(cap).copied().unwrap_or(0) >= 100,
            "the {cap} cap was binding in too few cases: {seen:?}"
        );
    }
}

// ------------------------------------------------------------------ 2. wild inputs

fn wild_decimal() -> impl Strategy<Value = Decimal> {
    prop_oneof![
        8 => (0i64..10_000_000).prop_map(|c| dec(c, 2)),
        1 => Just(Decimal::ZERO),
        1 => (-1_000_000i64..0).prop_map(|c| dec(c, 2)),
        1 => (1u32..28).prop_map(|e| Decimal::from_i128_with_scale(10i128.pow(e), 0)),
        1 => Just(Decimal::MAX),
    ]
}

fn wild_world() -> impl Strategy<Value = World> {
    let flags = prop::collection::vec(prop::bool::weighted(0.97), 20);
    let money = prop::collection::vec(wild_decimal(), 12);
    let counts = prop::collection::vec(0u32..30, 4);
    let limits = (
        (
            1i64..=500,
            1i64..=100,
            1i64..=100,
            1u32..=20,
            1u32..=60,
            1u32..=60,
        ),
        (
            1i64..=50,
            1i64..=90,
            0i64..=100,
            1u32..=10,
            1u32..=1000,
            1i64..=2500,
            0u32..=120,
        ),
    );
    let timing = (
        0i64..27_000,
        -8_000i64..8_000,
        prop::bool::weighted(0.98),
        prop::bool::weighted(0.5),
        prop::bool::ANY,
    );
    (flags, money, counts, limits, timing).prop_map(|(f, m, n, (la, lb), tm)| {
        let l = (
            la.0, la.1, la.2, la.3, la.4, la.5, lb.0, lb.1, lb.2, lb.3, lb.4, lb.5, lb.6,
        );
        let mut w = World::healthy(d("100000"));
        let a = &mut w.account;
        a.env = if tm.4 { Env::Live } else { Env::Paper };
        w.entry.env = if f[14] { a.env } else { Env::Virtual };
        a.live_armed = f[13];
        a.halted = !f[0];
        a.bot_status = if f[1] {
            BotStatus::Running
        } else {
            BotStatus::Paused
        };
        a.health = Health {
            broker_connected: f[2],
            data_fresh: f[3],
            db_ok: f[4],
            clock_ok: f[5],
            reconciled: f[6],
            awake: f[7],
            disk_ok: f[8],
        };
        a.daily_loss_latched = !f[9];
        a.drawdown_latched = !f[10];
        a.equity_cad = m[0].checked_mul(d("10")).unwrap_or(Decimal::MAX);
        a.start_of_day_equity_cad = a.equity_cad;
        a.day_trading_pnl_cad = -m[1] / d("100");
        a.trading_equity_cad = a
            .equity_cad
            .checked_sub(m[2] / d("100"))
            .unwrap_or(a.equity_cad);
        a.drawdown_peak_cad = a.equity_cad;
        a.strategy_exposure_cad = m[3] / d("10");
        a.overnight_exposure_cad = m[4] / d("10");
        a.available_usd = m[5];
        a.usd_cad = (m[6] % d("2")).max(d("0.0001"));
        (
            a.open_positions,
            a.working_entries,
            a.entries_today,
            a.actions_last_60s,
        ) = (n[0] / 5, n[1] / 10, n[2] / 2, n[3]);
        w.entry.qty = (m[7] / d("1000")).floor();
        w.entry.limit_usd = m[8] / d("1000");
        w.entry.stop_usd = w
            .entry
            .limit_usd
            .checked_sub(m[9] / d("100000"))
            .unwrap_or(w.entry.limit_usd);
        w.entry.entry_commission_usd = d("1");
        w.entry.horizon = if f[11] {
            Horizon::Intraday
        } else {
            Horizon::MultiDay
        };
        w.stock.approved_today = f[12];
        (w.stock.owned_by_bot, w.stock.blocked) = (f[16], !f[17]);
        (
            w.stock.has_position,
            w.stock.has_working_entry,
            w.stock.entered_today,
        ) = (!f[18], !f[19], !f[16] && !f[17]);
        w.stock.median_1m_volume = m[10];
        w.stock.earnings_before_next_open = if tm.3 { Some(false) } else { None };
        let ask = w.entry.limit_usd;
        w.stock.quote = Some(Quote {
            bid: ask.checked_sub(m[11] / d("1000000")).unwrap_or(ask),
            ask,
            at: t(14, 30, 0),
        });
        let lim = &mut w.limits;
        (
            lim.risk_per_trade_pct,
            lim.max_position_pct,
            lim.max_strategy_share_pct,
        ) = (dec(l.0, 2), dec(l.1, 0), dec(l.2, 0));
        (
            lim.max_open_positions,
            lim.max_trades_per_day,
            lim.max_orders_per_minute,
        ) = (l.3, l.4, l.5);
        (
            lim.max_daily_loss_pct,
            lim.max_drawdown_pct,
            lim.max_overnight_exposure_pct,
        ) = (dec(l.6, 0), dec(l.7, 0), dec(l.8, 0));
        (
            lim.max_holding_days,
            lim.max_spread_bps,
            lim.max_participation_pct,
            lim.entry_cutoff_minutes,
        ) = (l.9, l.10, dec(l.11, 2), l.12);
        // Anywhere from the open to after the close; the quote is up to 8 seconds either side of now.
        w.now = t(14, 30, 0) + TimeDelta::seconds(tm.0);
        if let Some(q) = w.stock.quote.as_mut() {
            q.at = w.now - TimeDelta::milliseconds(tm.1);
        }
        if !tm.2 {
            w.session = None;
        }
        w
    })
}

/// Plausible worlds near the healthy baseline, so a good share of cases are approved and the oracle has work.
fn sane_world() -> impl Strategy<Value = World> {
    let money = (
        10_000u32..500_000,
        0u32..200_000,
        12_000i64..15_000,
        500i64..50_000,
        1i64..300,
        1u32..60,
        1_000u32..1_000_000,
        0i64..6,
    );
    let limits = (
        (10i64..=500, 5i64..=100, 20i64..=100),
        (
            3u32..=20,
            5u32..=60,
            5u32..=60,
            1i64..=10,
            5i64..=50,
            0i64..=100,
        ),
        (2u32..=10, 5u32..=200, 50i64..=2500, 0u32..=60),
    );
    let state = (
        0i64..150,
        0i64..600,
        0u32..3,
        0u32..5,
        0u32..6,
        0i64..27_000,
        -5_500i64..5_500,
        prop::bool::weighted(0.8),
        prop::bool::weighted(0.99),
    );
    (money, limits, state).prop_map(
        |(
            (eq, cash, rate, px_c, gap_bp, qty, vol, spread_c),
            ((risk, pos, share), (open, trades, orders, dl, dd, ovn), (hold, sprd, part, cutoff)),
            (pnl_bp, dd_bp, op, wk, act, secs, q_ms, intraday, sess),
        )| {
            let equity: Decimal = eq.into();
            let mut w = World::healthy(equity);
            let px = dec(px_c, 2);
            w.entry.qty = qty.into();
            w.entry.limit_usd = px;
            w.entry.stop_usd = (px - px * dec(gap_bp, 4)).round_dp(2).min(px - d("0.01"));
            w.entry.horizon = if intraday {
                Horizon::Intraday
            } else {
                Horizon::MultiDay
            };
            let a = &mut w.account;
            a.usd_cad = dec(rate, 4);
            a.available_usd = cash.into();
            a.day_trading_pnl_cad = -(equity * dec(pnl_bp, 4));
            a.trading_equity_cad = equity - equity * dec(dd_bp, 4);
            (
                a.open_positions,
                a.working_entries,
                a.entries_today,
                a.actions_last_60s,
            ) = (op, op / 2, wk, act);
            w.stock.median_1m_volume = vol.into();
            w.stock.quote = Some(Quote {
                bid: px - dec(spread_c, 2),
                ask: px,
                at: t(14, 30, 0),
            });
            let l = &mut w.limits;
            (
                l.risk_per_trade_pct,
                l.max_position_pct,
                l.max_strategy_share_pct,
            ) = (dec(risk, 2), dec(pos, 0), dec(share, 0));
            (
                l.max_open_positions,
                l.max_trades_per_day,
                l.max_orders_per_minute,
            ) = (open, trades, orders);
            (
                l.max_daily_loss_pct,
                l.max_drawdown_pct,
                l.max_overnight_exposure_pct,
            ) = (dec(dl, 0), dec(dd, 0), dec(ovn, 0));
            (
                l.max_holding_days,
                l.max_spread_bps,
                l.max_participation_pct,
                l.entry_cutoff_minutes,
            ) = (hold, sprd, dec(part, 2), cutoff);
            l.max_order_value_cad = equity;
            w.now = t(14, 30, 0) + TimeDelta::seconds(secs);
            if let Some(q) = w.stock.quote.as_mut() {
                q.at = w.now - TimeDelta::milliseconds(q_ms);
            }
            if !sess {
                w.session = None;
            }
            w
        },
    )
}

fn any_world() -> impl Strategy<Value = World> {
    prop_oneof![sane_world(), wild_world()]
}

fn f(x: Decimal) -> f64 {
    x.to_f64().unwrap_or(f64::NAN)
}
fn le(a: f64, b: f64) -> bool {
    a <= b + b.abs() * 1e-9 + 1e-9
}

/// Re-checks an approval with plain floating point, written independently of the rule code.
fn oracle_holds(w: &World) -> Result<(), String> {
    let (e, a, l, s) = (&w.entry, &w.account, &w.limits, &w.stock);
    let q = s.quote.as_ref().ok_or("approved without a quote")?;
    let sess = w.session.as_ref().ok_or("approved outside a session")?;
    let (qty, px, stop, rate, eq) = (
        f(e.qty),
        f(e.limit_usd),
        f(e.stop_usd),
        f(a.usd_cad),
        f(a.equity_cad),
    );
    let value = qty * px * rate;
    let checks: Vec<(&str, bool)> = vec![
        ("whole shares", qty >= 1.0 && qty.fract() == 0.0),
        ("long stop", stop > 0.0 && stop < px),
        (
            "healthy",
            a.health.broker_connected
                && a.health.data_fresh
                && a.health.db_ok
                && a.health.clock_ok
                && a.health.reconciled
                && a.health.awake
                && a.health.disk_ok,
        ),
        (
            "env",
            e.env == a.env && (a.env != Env::Live || a.live_armed),
        ),
        (
            "not halted",
            !a.halted
                && a.bot_status == BotStatus::Running
                && !a.daily_loss_latched
                && !a.drawdown_latched,
        ),
        (
            "drawdown",
            le(
                f(a.drawdown_peak_cad) * (1.0 - f(l.max_drawdown_pct) / 100.0),
                f(a.trading_equity_cad),
            ),
        ),
        (
            "daily loss",
            le(
                -(f(l.max_daily_loss_pct) / 100.0 * f(a.start_of_day_equity_cad)),
                f(a.day_trading_pnl_cad) - qty * (px - stop) * rate,
            ),
        ),
        (
            "session",
            w.now >= sess.open
                && w.now < sess.close - TimeDelta::minutes(l.entry_cutoff_minutes.into()),
        ),
        (
            "late entry",
            w.now < sess.hold_decision_at
                || (e.horizon == Horizon::MultiDay
                    && l.max_holding_days >= 2
                    && le(
                        f(a.overnight_exposure_cad) + value,
                        f(l.max_overnight_exposure_pct) / 100.0 * eq,
                    )),
        ),
        (
            "counts",
            a.open_positions + a.working_entries < l.max_open_positions
                && a.entries_today < l.max_trades_per_day
                && a.actions_last_60s < l.max_orders_per_minute,
        ),
        (
            "quote",
            (w.now - q.at).num_milliseconds().abs() <= 5_000 && f(q.bid) > 0.0 && q.ask >= q.bid,
        ),
        ("min price", px >= f(l.min_price_usd)),
        (
            "spread",
            le(
                (f(q.ask) - f(q.bid)) / ((f(q.ask) + f(q.bid)) / 2.0) * 10_000.0,
                l.max_spread_bps.into(),
            ),
        ),
        (
            "risk",
            le(
                qty * (px - stop) * rate,
                f(l.risk_per_trade_pct) / 100.0 * eq,
            ),
        ),
        ("position", le(value, f(l.max_position_pct) / 100.0 * eq)),
        ("order value", le(value, f(l.max_order_value_cad))),
        (
            "strategy",
            le(
                f(a.strategy_exposure_cad) + value,
                f(l.max_strategy_share_pct) / 100.0 * eq,
            ),
        ),
        (
            "cash",
            le(qty * px + f(e.entry_commission_usd), f(a.available_usd)),
        ),
        (
            "liquidity",
            le(
                qty,
                f(l.max_participation_pct) / 100.0 * f(s.median_1m_volume),
            ),
        ),
    ];
    match checks.iter().find(|(_, ok)| !ok) {
        Some((name, _)) => Err(format!("approval breaks {name}")),
        None => Ok(()),
    }
}

#[test]
fn twenty_thousand_wild_inputs_never_panic_and_every_approval_holds() {
    let approved = Cell::new(0u32);
    let failures: RefCell<BTreeMap<&'static str, u32>> = RefCell::new(BTreeMap::new());
    runner(20_000)
        .run(&any_world(), |w| {
            let dcs = w.eval();
            prop_assert_ne!(dcs.failed_rule(), Some(ENGINE_ERROR), "a rule panicked");
            prop_assert_eq!(dcs.checks().len(), ENTRY_RULES.len());
            for c in dcs.checks() {
                if c.outcome != Outcome::Pass {
                    *failures.borrow_mut().entry(c.rule).or_default() += 1;
                }
            }
            if let Decision::Approve { qty, .. } = &dcs {
                approved.set(approved.get() + 1);
                prop_assert_eq!(*qty, w.entry.qty);
                if let Err(why) = oracle_holds(&w) {
                    prop_assert!(false, "{}", why);
                }
            }
            Ok(())
        })
        .unwrap();
    let failures = failures.into_inner();
    println!(
        "{} of 20,000 approved; failures per rule: {failures:?}",
        approved.get()
    );
    assert!(
        approved.get() >= 2_000,
        "too few approvals to mean anything: {}",
        approved.get()
    );
    for (name, _) in ENTRY_RULES {
        assert!(
            failures.get(name).copied().unwrap_or(0) >= 20,
            "{name} failed in too few cases to be exercised: {failures:?}"
        );
    }
}
