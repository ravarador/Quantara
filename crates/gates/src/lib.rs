//! The promotion gates (Doc 12, 12.9).
//!
//! `check` is a pure function from the evidence the database holds to a verdict that lists every item, passed or
//! not. tradingd serves it at `GET /api/v1/promotions/check` (Doc 4) and runs it again inside
//! `POST /api/v1/promotions`, which refuses unless every hard item passes and stores `to_json()` in
//! `trd.Promotion.GateResultsJson` (Doc 3). Shown items are measured and stored but never block.
//!
//! Money is in CAD cents, as integers, so no rounding can flip a verdict.

/// The two promotions the schema allows (`CK_Promotion_Path` in V001).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    VirtualToPaper,
    PaperToLive,
}

impl Step {
    pub fn code(self) -> &'static str {
        match self {
            Step::VirtualToPaper => "VIRTUAL_TO_PAPER",
            Step::PaperToLive => "PAPER_TO_LIVE",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Must pass before the promotion can be recorded.
    Hard,
    /// Measured, shown and stored, never blocking.
    Shown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: &'static str,
    pub kind: Kind,
    pub passed: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub step: Step,
    pub items: Vec<Item>,
}

impl Verdict {
    /// True only when every hard item passed.
    pub fn allowed(&self) -> bool {
        self.items.iter().all(|i| i.kind == Kind::Shown || i.passed)
    }

    /// Every hard item that failed, in order, so the page can show all the reasons at once.
    pub fn blocking(&self) -> Vec<&Item> {
        self.items
            .iter()
            .filter(|i| i.kind == Kind::Hard && !i.passed)
            .collect()
    }

    pub fn to_json(&self) -> String {
        let items: Vec<String> = self
            .items
            .iter()
            .map(|i| {
                format!(
                    "{{\"id\":{},\"kind\":{},\"passed\":{},\"detail\":{}}}",
                    json_str(i.id),
                    json_str(match i.kind {
                        Kind::Hard => "hard",
                        Kind::Shown => "shown",
                    }),
                    i.passed,
                    json_str(&i.detail)
                )
            })
            .collect();
        format!(
            "{{\"version\":1,\"step\":{},\"allowed\":{},\"items\":[{}]}}",
            json_str(self.step.code()),
            self.allowed(),
            items.join(",")
        )
    }
}

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// How a round trip ended (Doc 5, 5.8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Target,
    Stop,
    Time,
    Ai,
    Manual,
}

/// One closed round trip of the bot being promoted. The query that builds the list keeps only the bot's current
/// strategy versions and, in Virtual, the current simulator version since the last reset (Doc 9, 9.7 and 9.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoundTrip {
    /// After commission, regulatory fees and FX cost, in CAD cents.
    pub net_cad_cents: i64,
    /// Shares bought plus shares sold.
    pub shares: i64,
    /// The trade's USD.CAD rate times 1,000,000.
    pub usdcad_micros: i64,
    pub overnight: bool,
    pub exit: Exit,
}

/// The platform's state when the check runs. `None` means never happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ops {
    pub audit_checked_min_ago: Option<u32>,
    pub audit_bad_rows: u32,
    /// In the source environment.
    pub open_recon_diffs: u32,
    pub open_critical_alerts: u32,
    /// NFR-1: cash or positions that differ from the ledger and executions.
    pub ledger_mismatches: u32,
    pub log_backup_min_ago: Option<u32>,
    pub full_backup_hours_ago: Option<u32>,
    pub drill_ok_days_ago: Option<u32>,
    /// `SERVERPROPERTY('Edition')`.
    pub sql_edition: String,
}

/// What the bot did in the source environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    /// Sessions in which the bot was Running for the whole regular session.
    pub sessions_running: u32,
    pub trips: Vec<RoundTrip>,
    /// Daily-loss or drawdown halts in the last 10 sessions (Doc 7, 7.4).
    pub loss_halts_last_10_sessions: u32,
}

/// One run of a Paper test (Doc 8, 8.14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanResult {
    pub test: u8,
    /// Days since 1970-01-01, Eastern Time.
    pub day: i32,
    pub passed: bool,
}

/// Paper's extra evidence, needed only to promote to Live.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PaperEvidence {
    /// Doc 8, 8.14: every recorded run of a test. The latest run of each test counts; on the same day a failure
    /// counts over a pass.
    pub plan_results: Vec<PlanResult>,
    /// Acceptance criterion 5: entries, and how many had a confirmed broker-side stop within 10 seconds.
    pub entries: u32,
    pub entries_stopped_in_10s: u32,
    /// Acceptance criterion 2: kills mid-submission, and how many left no duplicate and a reconciled state.
    pub kills: u32,
    pub kills_clean: u32,
    /// Acceptance criterion 11: the measured flatten-all time.
    pub flatten_ms: Option<u32>,
    /// Doc 11, 11.12: checks passed, of 16.
    pub pc_checks_passed: u32,
    /// Your recorded answers to the open questions that must be settled before Live.
    pub market_data_ok_for_ai: bool,
    pub day_trading_rule_confirmed: bool,
    pub live_account_confirmed: bool,
}

/// The adjustable thresholds. Raising one is free; lowering one needs the PIN and the 15-minute wait, like a limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thresholds {
    pub vp_sessions: u32,
    pub vp_trips: u32,
    pub pl_sessions: u32,
    pub pl_trips: u32,
    /// Minimum profit factor after costs, times 1,000.
    pub pl_profit_factor_milli: u32,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds {
            vp_sessions: 10,
            vp_trips: 20,
            pl_sessions: 20,
            pl_trips: 40,
            pl_profit_factor_milli: 1200,
        }
    }
}

impl Thresholds {
    pub fn validate(&self) -> Result<(), String> {
        let ranges: [(&str, u32, u32, u32); 5] = [
            ("vp_sessions", self.vp_sessions, 5, 120),
            ("vp_trips", self.vp_trips, 10, 1000),
            ("pl_sessions", self.pl_sessions, 10, 250),
            ("pl_trips", self.pl_trips, 20, 2000),
            (
                "pl_profit_factor_milli",
                self.pl_profit_factor_milli,
                1000,
                3000,
            ),
        ];
        for (name, v, lo, hi) in ranges {
            if v < lo || v > hi {
                return Err(format!("{name} must be from {lo} to {hi}, got {v}"));
            }
        }
        Ok(())
    }
}

/// Fixed by Doc 1's acceptance criteria, Doc 8 and Doc 11; not settings. Doc 8's Paper test plan has
/// 21 tests since the Stage 4 review added three.
pub const PLAN_TESTS: u8 = 21;
pub const PLAN_MIN_DAYS: i32 = 14;
pub const MIN_ENTRIES: u32 = 50;
pub const MIN_KILLS: u32 = 20;
pub const MAX_FLATTEN_MS: u32 = 5000;
pub const PC_CHECKS: u32 = 16;
pub const MAX_AUDIT_AGE_MIN: u32 = 60;
pub const MAX_LOG_BACKUP_MIN: u32 = 35;
pub const MAX_FULL_BACKUP_HOURS: u32 = 26;
pub const MAX_DRILL_DAYS: u32 = 8;

/// The figures the review screens and the gates share, computed once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metrics {
    pub trips: u32,
    pub net_cents: i128,
    pub gross_win_cents: i128,
    pub gross_loss_cents: i128,
    /// Net after making every fill one US cent worse (Doc 9, 9.9), rounded against us.
    pub one_tick_worse_cents: i128,
    pub wins: u32,
    pub overnight: u32,
    pub stop_exits: u32,
}

pub fn metrics(trips: &[RoundTrip]) -> Metrics {
    let mut m = Metrics {
        trips: 0,
        net_cents: 0,
        gross_win_cents: 0,
        gross_loss_cents: 0,
        one_tick_worse_cents: 0,
        wins: 0,
        overnight: 0,
        stop_exits: 0,
    };
    let mut tick_cost: i128 = 0;
    for t in trips {
        m.trips = m.trips.saturating_add(1);
        let net = i128::from(t.net_cad_cents);
        m.net_cents = m.net_cents.saturating_add(net);
        if net > 0 {
            m.gross_win_cents = m.gross_win_cents.saturating_add(net);
            m.wins = m.wins.saturating_add(1);
        } else if net < 0 {
            m.gross_loss_cents = m.gross_loss_cents.saturating_sub(net);
        }
        if t.overnight {
            m.overnight = m.overnight.saturating_add(1);
        }
        if t.exit == Exit::Stop {
            m.stop_exits = m.stop_exits.saturating_add(1);
        }
        // one US cent per share on every fill, converted to CAD cents and rounded up
        let usd_cents = i128::from(t.shares.max(0));
        let micros = i128::from(t.usdcad_micros.max(0));
        tick_cost = tick_cost
            .saturating_add(usd_cents.saturating_mul(micros).saturating_add(999_999) / 1_000_000);
    }
    m.one_tick_worse_cents = m.net_cents.saturating_sub(tick_cost);
    m
}

/// Profit factor at least `milli` / 1000. No losses at all passes only if there was a gain.
fn profit_factor_at_least(m: &Metrics, milli: u32) -> bool {
    if m.gross_loss_cents == 0 {
        return m.gross_win_cents > 0;
    }
    m.gross_win_cents.saturating_mul(1000) >= m.gross_loss_cents.saturating_mul(i128::from(milli))
}

fn profit_factor_text(m: &Metrics) -> String {
    if m.gross_loss_cents == 0 {
        return if m.gross_win_cents > 0 {
            "no losing trips".into()
        } else {
            "no trips with a result".into()
        };
    }
    let pf_milli = m.gross_win_cents.saturating_mul(1000) / m.gross_loss_cents;
    format!("{}.{:03}", pf_milli / 1000, pf_milli % 1000)
}

fn cad(cents: i128) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let a = cents.unsigned_abs();
    format!("{sign}CAD {}.{:02}", a / 100, a % 100)
}

fn age(v: Option<u32>, unit: &str) -> String {
    match v {
        Some(n) => format!("{n} {unit} ago"),
        None => "never".into(),
    }
}

fn within(v: Option<u32>, max: u32) -> bool {
    matches!(v, Some(n) if n <= max)
}

fn hard(id: &'static str, passed: bool, detail: String) -> Item {
    Item {
        id,
        kind: Kind::Hard,
        passed,
        detail,
    }
}

fn shown(id: &'static str, passed: bool, detail: String) -> Item {
    Item {
        id,
        kind: Kind::Shown,
        passed,
        detail,
    }
}

/// The checks shared by both steps, about the platform rather than the bot.
fn common(ops: &Ops) -> Vec<Item> {
    let backups_ok = within(ops.log_backup_min_ago, MAX_LOG_BACKUP_MIN)
        && within(ops.full_backup_hours_ago, MAX_FULL_BACKUP_HOURS)
        && within(ops.drill_ok_days_ago, MAX_DRILL_DAYS);
    vec![
        hard(
            "C1",
            within(ops.audit_checked_min_ago, MAX_AUDIT_AGE_MIN) && ops.audit_bad_rows == 0,
            format!(
                "Audit chain checked {}, {} bad rows (needs a check within {MAX_AUDIT_AGE_MIN} minutes and none)",
                age(ops.audit_checked_min_ago, "minutes"),
                ops.audit_bad_rows
            ),
        ),
        hard(
            "C2",
            ops.open_recon_diffs == 0,
            format!(
                "{} open reconciliation differences (needs none)",
                ops.open_recon_diffs
            ),
        ),
        hard(
            "C3",
            ops.open_critical_alerts == 0,
            format!(
                "{} open Critical alerts (needs none)",
                ops.open_critical_alerts
            ),
        ),
        hard(
            "C4",
            ops.ledger_mismatches == 0,
            format!(
                "{} ledger mismatches (NFR-1, needs none)",
                ops.ledger_mismatches
            ),
        ),
        hard(
            "C5",
            backups_ok,
            format!(
                "Log backup {}, full backup {}, restore drill passed {} (needs at most {MAX_LOG_BACKUP_MIN} minutes, {MAX_FULL_BACKUP_HOURS} hours and {MAX_DRILL_DAYS} days)",
                age(ops.log_backup_min_ago, "minutes"),
                age(ops.full_backup_hours_ago, "hours"),
                age(ops.drill_ok_days_ago, "days")
            ),
        ),
        hard(
            "C6",
            // Your decision of 2 Dec 2026: the platform stays on SQL Server Developer, so the edition only has
            // to be readable. The blueprint asked for a Standard licence here (Doc 11, 11.5).
            !ops.sql_edition.trim().is_empty(),
            format!(
                "SQL Server edition: {} (any edition passes; it only has to be readable)",
                ops.sql_edition.trim()
            ),
        ),
    ]
}

/// The figures shown on both steps.
fn shown_figures(m: &Metrics, th: &Thresholds) -> Vec<Item> {
    let live_bar = m.net_cents > 0
        && profit_factor_at_least(m, th.pl_profit_factor_milli)
        && m.one_tick_worse_cents > 0;
    let win_rate = if m.trips == 0 {
        0
    } else {
        u64::from(m.wins) * 1000 / u64::from(m.trips)
    };
    vec![
        shown(
            "F1",
            true,
            format!(
                "{} round trips, {} wins ({}.{}%), {} held overnight, {} ended at the stop",
                m.trips,
                m.wins,
                win_rate / 10,
                win_rate % 10,
                m.overnight,
                m.stop_exits
            ),
        ),
        shown(
            "F2",
            live_bar,
            format!(
                "Net after costs {}, profit factor {}, one tick worse {}: {} the bar for Live",
                cad(m.net_cents),
                profit_factor_text(m),
                cad(m.one_tick_worse_cents),
                if live_bar { "meets" } else { "below" }
            ),
        ),
    ]
}

pub fn check(
    step: Step,
    ops: &Ops,
    ev: &Evidence,
    paper: &PaperEvidence,
    th: &Thresholds,
) -> Verdict {
    let m = metrics(&ev.trips);
    let mut items = common(ops);
    match step {
        Step::VirtualToPaper => {
            items.push(hard(
                "V1",
                ev.sessions_running >= th.vp_sessions && m.trips >= th.vp_trips,
                format!(
                    "{} sessions running and {} round trips in Virtual (needs {} and {})",
                    ev.sessions_running, m.trips, th.vp_sessions, th.vp_trips
                ),
            ));
            items.extend(shown_figures(&m, th));
        }
        Step::PaperToLive => {
            // the latest run of each test, and whether it passed; on the same day a failure wins
            let mut last: [Option<(i32, bool)>; PLAN_TESTS as usize] = [None; PLAN_TESTS as usize];
            for r in &paper.plan_results {
                if (1..=PLAN_TESTS).contains(&r.test) {
                    let slot = &mut last[usize::from(r.test - 1)];
                    let newer = match *slot {
                        None => true,
                        Some((day, passed)) => r.day > day || (r.day == day && passed && !r.passed),
                    };
                    if newer {
                        *slot = Some((r.day, r.passed));
                    }
                }
            }
            let missing: Vec<String> = (1..=PLAN_TESTS)
                .filter(|n| !matches!(last[usize::from(n - 1)], Some((_, true))))
                .map(|n| n.to_string())
                .collect();
            let days: Vec<i32> = last.iter().flatten().map(|&(d, _)| d).collect();
            let span = match (days.iter().min(), days.iter().max()) {
                (Some(a), Some(b)) => i64::from(*b) - i64::from(*a),
                _ => 0,
            };
            items.push(hard(
                "L1",
                missing.is_empty() && span >= i64::from(PLAN_MIN_DAYS),
                if missing.is_empty() {
                    format!("All {PLAN_TESTS} Paper tests passed, over {span} days (needs at least {PLAN_MIN_DAYS})")
                } else {
                    format!(
                        "Paper tests not passed in their latest run: {} (Doc 8, 8.14)",
                        missing.join(", ")
                    )
                },
            ));
            items.push(hard(
                "L2",
                paper.entries >= MIN_ENTRIES && paper.entries_stopped_in_10s == paper.entries,
                format!(
                    "{} of {} Paper entries had a confirmed stop within 10 seconds (needs at least {MIN_ENTRIES}, all of them)",
                    paper.entries_stopped_in_10s, paper.entries
                ),
            ));
            items.push(hard(
                "L3",
                paper.kills >= MIN_KILLS && paper.kills_clean == paper.kills,
                format!(
                    "{} of {} kills mid-submission left no duplicate and a reconciled state (needs at least {MIN_KILLS}, all of them)",
                    paper.kills_clean, paper.kills
                ),
            ));
            items.push(hard(
                "L4",
                within(paper.flatten_ms, MAX_FLATTEN_MS),
                match paper.flatten_ms {
                    Some(ms) => format!(
                        "Flatten-all sent every exit in {ms} ms (needs at most {MAX_FLATTEN_MS})"
                    ),
                    None => "Flatten-all not yet measured on Paper".into(),
                },
            ));
            items.push(hard(
                "L5",
                paper.pc_checks_passed == PC_CHECKS,
                format!(
                    "{} of {PC_CHECKS} checks on the PC passed (Doc 11, 11.12)",
                    paper.pc_checks_passed
                ),
            ));
            items.push(hard(
                "L6",
                ev.sessions_running >= th.pl_sessions && m.trips >= th.pl_trips,
                format!(
                    "{} sessions running and {} round trips in Paper (needs {} and {})",
                    ev.sessions_running, m.trips, th.pl_sessions, th.pl_trips
                ),
            ));
            items.push(hard(
                "L7",
                m.net_cents > 0,
                format!(
                    "Net after costs {} (needs more than zero)",
                    cad(m.net_cents)
                ),
            ));
            items.push(hard(
                "L8",
                profit_factor_at_least(&m, th.pl_profit_factor_milli),
                format!(
                    "Profit factor after costs {} (needs at least {}.{:03})",
                    profit_factor_text(&m),
                    th.pl_profit_factor_milli / 1000,
                    th.pl_profit_factor_milli % 1000
                ),
            ));
            items.push(hard(
                "L9",
                m.one_tick_worse_cents > 0,
                format!(
                    "Net with every fill one cent worse {} (needs more than zero)",
                    cad(m.one_tick_worse_cents)
                ),
            ));
            items.push(hard(
                "L10",
                ev.loss_halts_last_10_sessions == 0,
                format!(
                    "{} daily-loss or drawdown halts in the last 10 sessions (needs none)",
                    ev.loss_halts_last_10_sessions
                ),
            ));
            let open: Vec<&str> = [
                (
                    paper.market_data_ok_for_ai,
                    "market data terms for the AI (Doc 6)",
                ),
                (
                    paper.day_trading_rule_confirmed,
                    "the day-trading rule with IBKR (Doc 7, 7.8)",
                ),
                (
                    paper.live_account_confirmed,
                    "the live account code and base currency (Doc 8)",
                ),
            ]
            .iter()
            .filter(|(ok, _)| !ok)
            .map(|(_, q)| *q)
            .collect();
            items.push(hard(
                "L11",
                open.is_empty(),
                if open.is_empty() {
                    "Every question for Live is answered".into()
                } else {
                    format!("Still to answer: {}", open.join("; "))
                },
            ));
            items.extend(shown_figures(&m, th));
        }
    }
    Verdict { step, items }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn good_ops() -> Ops {
        Ops {
            audit_checked_min_ago: Some(5),
            audit_bad_rows: 0,
            open_recon_diffs: 0,
            open_critical_alerts: 0,
            ledger_mismatches: 0,
            log_backup_min_ago: Some(10),
            full_backup_hours_ago: Some(3),
            drill_ok_days_ago: Some(2),
            sql_edition: "Standard Edition (64-bit)".into(),
        }
    }

    fn trip(net: i64) -> RoundTrip {
        RoundTrip {
            net_cad_cents: net,
            shares: 20,
            usdcad_micros: 1_391_200,
            overnight: false,
            exit: Exit::Target,
        }
    }

    /// Every test passed once, test n on days[n - 1].
    fn plan(days: &[i32; 21]) -> Vec<PlanResult> {
        (1..=21)
            .zip(days)
            .map(|(test, &day)| PlanResult {
                test,
                day,
                passed: true,
            })
            .collect()
    }

    fn run(test: u8, day: i32, passed: bool) -> PlanResult {
        PlanResult { test, day, passed }
    }

    fn good_paper() -> PaperEvidence {
        PaperEvidence {
            plan_results: plan(&[
                20_401, 20_402, 20_403, 20_404, 20_405, 20_406, 20_407, 20_408, 20_409, 20_410,
                20_411, 20_412, 20_413, 20_414, 20_415, 20_416, 20_417, 20_418, 20_419, 20_420,
                20_421,
            ]),
            entries: 50,
            entries_stopped_in_10s: 50,
            kills: 20,
            kills_clean: 20,
            flatten_ms: Some(1800),
            pc_checks_passed: 16,
            market_data_ok_for_ai: true,
            day_trading_rule_confirmed: true,
            live_account_confirmed: true,
        }
    }

    /// 40 trips: 24 wins of CAD 30 and 16 losses of CAD 25, so the profit factor is 720 / 400 = 1.8.
    fn good_evidence() -> Evidence {
        let mut trips: Vec<RoundTrip> = (0..24).map(|_| trip(3000)).collect();
        trips.extend((0..16).map(|_| trip(-2500)));
        Evidence {
            sessions_running: 20,
            trips,
            loss_halts_last_10_sessions: 0,
        }
    }

    fn failing(v: &Verdict) -> Vec<&'static str> {
        v.blocking().iter().map(|i| i.id).collect()
    }

    #[test]
    fn good_evidence_passes_both_steps() {
        let th = Thresholds::default();
        for step in [Step::VirtualToPaper, Step::PaperToLive] {
            let v = check(step, &good_ops(), &good_evidence(), &good_paper(), &th);
            assert!(v.allowed(), "{step:?}: {:?}", failing(&v));
        }
    }

    #[test]
    fn virtual_to_paper_never_looks_at_paper_evidence_or_performance() {
        let ev = Evidence {
            sessions_running: 10,
            trips: (0..20).map(|_| trip(-100)).collect(),
            loss_halts_last_10_sessions: 3,
        };
        let v = check(
            Step::VirtualToPaper,
            &good_ops(),
            &ev,
            &PaperEvidence::default(),
            &Thresholds::default(),
        );
        assert!(v.allowed(), "{:?}", failing(&v));
        assert!(v.items.iter().all(|i| !i.id.starts_with('L')));
        let f2 = v.items.iter().find(|i| i.id == "F2").unwrap();
        assert!(!f2.passed && f2.kind == Kind::Shown, "{f2:?}");
        assert!(
            f2.detail.ends_with("below the bar for Live"),
            "{}",
            f2.detail
        );
        let good = check(
            Step::VirtualToPaper,
            &good_ops(),
            &good_evidence(),
            &PaperEvidence::default(),
            &Thresholds::default(),
        );
        let f2 = good.items.iter().find(|i| i.id == "F2").unwrap();
        assert!(
            f2.passed && f2.detail.ends_with("meets the bar for Live"),
            "{}",
            f2.detail
        );
    }

    #[test]
    fn every_threshold_is_tested_on_both_sides() {
        let th = Thresholds::default();
        let ops = good_ops();
        let base = good_evidence();
        let paper = good_paper();
        let pl = |ops: &Ops, ev: &Evidence, p: &PaperEvidence| {
            failing(&check(Step::PaperToLive, ops, ev, p, &th))
        };
        let vp =
            |ops: &Ops, ev: &Evidence| failing(&check(Step::VirtualToPaper, ops, ev, &paper, &th));

        // C1: a check 60 minutes ago passes, 61 fails, never fails, a bad row fails
        let mut o = ops.clone();
        o.audit_checked_min_ago = Some(60);
        assert!(pl(&o, &base, &paper).is_empty());
        o.audit_checked_min_ago = Some(61);
        assert_eq!(pl(&o, &base, &paper), ["C1"]);
        o.audit_checked_min_ago = None;
        assert_eq!(pl(&o, &base, &paper), ["C1"]);
        let mut o = ops.clone();
        o.audit_bad_rows = 1;
        assert_eq!(pl(&o, &base, &paper), ["C1"]);
        // C2, C3, C4: zero passes, one fails
        let mut o = ops.clone();
        o.open_recon_diffs = 1;
        assert_eq!(vp(&o, &base), ["C2"]);
        let mut o = ops.clone();
        o.open_critical_alerts = 1;
        assert_eq!(vp(&o, &base), ["C3"]);
        let mut o = ops.clone();
        o.ledger_mismatches = 1;
        assert_eq!(vp(&o, &base), ["C4"]);
        // C5: each age at its limit passes, one over fails, never fails
        for (set, limit) in [
            (0usize, MAX_LOG_BACKUP_MIN),
            (1, MAX_FULL_BACKUP_HOURS),
            (2, MAX_DRILL_DAYS),
        ] {
            for (value, ok) in [(Some(limit), true), (Some(limit + 1), false), (None, false)] {
                let mut o = ops.clone();
                match set {
                    0 => o.log_backup_min_ago = value,
                    1 => o.full_backup_hours_ago = value,
                    _ => o.drill_ok_days_ago = value,
                }
                let f = vp(&o, &base);
                assert_eq!(f.is_empty(), ok, "backup {set} at {value:?}: {f:?}");
                if !ok {
                    assert_eq!(f, ["C5"]);
                }
            }
        }
        // C6: every edition passes, Developer included (your decision); one that can't be read fails
        for (edition, ok) in [
            ("Standard Edition (64-bit)", true),
            ("Standard Developer Edition (64-bit)", true),
            ("Enterprise Developer Edition (64-bit)", true),
            ("Developer Edition (64-bit)", true),
            ("", false),
            ("  ", false),
        ] {
            let mut o = ops.clone();
            o.sql_edition = edition.into();
            assert_eq!(vp(&o, &base).is_empty(), ok, "{edition}");
        }
        // V1: 10 sessions and 20 trips pass; 9 or 19 fail
        let ev = |s: u32, n: usize| Evidence {
            sessions_running: s,
            trips: base.trips.iter().copied().take(n).collect(),
            loss_halts_last_10_sessions: 0,
        };
        assert!(vp(&ops, &ev(10, 20)).is_empty());
        assert_eq!(vp(&ops, &ev(9, 20)), ["V1"]);
        assert_eq!(vp(&ops, &ev(10, 19)), ["V1"]);
        // L6: 20 sessions and 40 trips pass; 19 or 39 fail
        assert!(pl(&ops, &ev(20, 40), &paper).is_empty());
        assert_eq!(pl(&ops, &ev(19, 40), &paper), ["L6"]);
        let mut short = ev(20, 40);
        short.trips.pop();
        assert_eq!(pl(&ops, &short, &paper), ["L6"]);
    }

    #[test]
    fn paper_items_on_both_sides() {
        let th = Thresholds::default();
        let ops = good_ops();
        let ev = good_evidence();
        let pl = |p: &PaperEvidence| failing(&check(Step::PaperToLive, &ops, &ev, p, &th));

        // L1: a missing test, an unknown number, and the 14-day span
        let mut p = good_paper();
        p.plan_results.retain(|r| r.test != 7);
        assert_eq!(pl(&p), ["L1"]);
        let detail = check(Step::PaperToLive, &ops, &ev, &p, &th)
            .items
            .into_iter()
            .find(|i| i.id == "L1")
            .unwrap();
        assert!(detail.detail.contains(": 7 "), "{}", detail.detail);
        p.plan_results.push(run(22, 20_500, true));
        p.plan_results.push(run(0, 20_500, true));
        assert_eq!(pl(&p), ["L1"]);
        let mut p = good_paper();
        p.plan_results = plan(&[20_400; 21]);
        p.plan_results[20].day = 20_414;
        assert!(pl(&p).is_empty(), "14 days apart passes");
        p.plan_results[20].day = 20_413;
        assert_eq!(pl(&p), ["L1"], "13 days apart fails");
        // a later re-run counts, an earlier one listed afterwards doesn't
        p.plan_results.push(run(21, 20_414, true));
        assert!(pl(&p).is_empty());
        p.plan_results.push(run(21, 20_401, true));
        assert!(pl(&p).is_empty(), "the latest run is the one on 20_414");
        // the latest run failed: blocked, even after an earlier pass
        let mut p = good_paper();
        p.plan_results.push(run(5, 20_430, false));
        assert_eq!(pl(&p), ["L1"]);
        // fixed later: passes again
        p.plan_results.push(run(5, 20_431, true));
        assert!(pl(&p).is_empty());
        // a pass and a failure on the same day: the failure counts, in either order
        for order in [[true, false], [false, true]] {
            let mut p = good_paper();
            for passed in order {
                p.plan_results.push(run(9, 20_440, passed));
            }
            assert_eq!(pl(&p), ["L1"], "{order:?}");
        }
        // an early failure followed by a pass is fine
        let mut p = good_paper();
        p.plan_results.insert(0, run(3, 20_390, false));
        assert!(pl(&p).is_empty());
        // L2: 50 of 50 passes, 49 of 49 and 50 of 51 fail
        for (n, ok, pass) in [
            (50, 50, true),
            (49, 49, false),
            (51, 50, false),
            (60, 60, true),
        ] {
            let mut p = good_paper();
            p.entries = n;
            p.entries_stopped_in_10s = ok;
            assert_eq!(pl(&p).is_empty(), pass, "{ok} of {n}");
        }
        // L3: 20 of 20 passes, 19 of 19 and 19 of 20 fail
        for (n, ok, pass) in [(20, 20, true), (19, 19, false), (20, 19, false)] {
            let mut p = good_paper();
            p.kills = n;
            p.kills_clean = ok;
            assert_eq!(pl(&p).is_empty(), pass, "{ok} of {n}");
        }
        // L4: 5000 ms passes, 5001 and unmeasured fail
        for (ms, pass) in [(Some(5000), true), (Some(5001), false), (None, false)] {
            let mut p = good_paper();
            p.flatten_ms = ms;
            assert_eq!(pl(&p).is_empty(), pass, "{ms:?}");
        }
        // L5: 16 passes, 15 fails
        let mut p = good_paper();
        p.pc_checks_passed = 15;
        assert_eq!(pl(&p), ["L5"]);
        // L11: each answer on its own
        for k in 0..3 {
            let mut p = good_paper();
            match k {
                0 => p.market_data_ok_for_ai = false,
                1 => p.day_trading_rule_confirmed = false,
                _ => p.live_account_confirmed = false,
            }
            assert_eq!(pl(&p), ["L11"]);
        }
    }

    #[test]
    fn performance_items_on_both_sides() {
        let th = Thresholds::default();
        let ops = good_ops();
        let paper = good_paper();
        let with = |trips: Vec<RoundTrip>| {
            failing(&check(
                Step::PaperToLive,
                &ops,
                &Evidence {
                    sessions_running: 20,
                    trips,
                    loss_halts_last_10_sessions: 0,
                },
                &paper,
                &th,
            ))
        };
        // profit factor exactly 1.200 passes: 20 wins of 60.00 against 20 losses of 50.00; one cent less of wins fails
        let mut t: Vec<RoundTrip> = (0..20).map(|_| trip(6000)).collect();
        t.extend((0..20).map(|_| trip(-5000)));
        assert!(with(t.clone()).is_empty());
        t[0].net_cad_cents -= 1;
        assert_eq!(with(t.clone()), ["L8"]);
        // net exactly zero fails L7 and L8 and L9; one cent more passes L7 only
        let mut z: Vec<RoundTrip> = (0..20).map(|_| trip(5000)).collect();
        z.extend((0..20).map(|_| trip(-5000)));
        assert_eq!(with(z.clone()), ["L7", "L8", "L9"]);
        // one tick worse: 40 trips of 20 shares at 1.3912 cost 40 x ceil(27.824) = 1120 cents
        let mut w: Vec<RoundTrip> = (0..40).map(|_| trip(0)).collect();
        w[0].net_cad_cents = 1120;
        assert_eq!(with(w.clone()), ["L9"], "one tick worse exactly zero fails");
        w[0].net_cad_cents = 1121;
        assert!(
            with(w.clone()).is_empty(),
            "no losses and a gain: profit factor passes"
        );
        // L10: one halt fails
        let v = check(
            Step::PaperToLive,
            &ops,
            &Evidence {
                sessions_running: 20,
                trips: good_evidence().trips,
                loss_halts_last_10_sessions: 1,
            },
            &paper,
            &th,
        );
        assert_eq!(failing(&v), ["L10"]);
    }

    #[test]
    fn metrics_round_against_us_and_never_overflow() {
        let m = metrics(&[RoundTrip {
            net_cad_cents: 0,
            shares: 1,
            usdcad_micros: 1_000_001,
            overnight: true,
            exit: Exit::Stop,
        }]);
        assert_eq!(m.one_tick_worse_cents, -2, "1.000001 cents rounds up to 2");
        assert_eq!((m.overnight, m.stop_exits), (1, 1));
        let huge = RoundTrip {
            net_cad_cents: i64::MAX,
            shares: i64::MAX,
            usdcad_micros: i64::MAX,
            overnight: false,
            exit: Exit::Ai,
        };
        let m = metrics(&[
            huge,
            huge,
            RoundTrip {
                net_cad_cents: i64::MIN,
                ..huge
            },
        ]);
        assert_eq!(m.net_cents, i128::from(i64::MAX) * 2 + i128::from(i64::MIN));
        assert!(m.one_tick_worse_cents < 0);
        let neg = metrics(&[RoundTrip {
            net_cad_cents: 5,
            shares: -3,
            usdcad_micros: -1,
            overnight: false,
            exit: Exit::Manual,
        }]);
        assert_eq!(
            neg.one_tick_worse_cents, 5,
            "negative inputs cost nothing rather than paying us"
        );
    }

    #[test]
    fn thresholds_validate_on_both_sides_of_each_range() {
        assert!(Thresholds::default().validate().is_ok());
        type Setter = fn(&mut Thresholds, u32);
        let cases: [(Setter, u32, u32); 5] = [
            (|t, v| t.vp_sessions = v, 5, 120),
            (|t, v| t.vp_trips = v, 10, 1000),
            (|t, v| t.pl_sessions = v, 10, 250),
            (|t, v| t.pl_trips = v, 20, 2000),
            (|t, v| t.pl_profit_factor_milli = v, 1000, 3000),
        ];
        for (set, lo, hi) in cases {
            for (v, ok) in [(lo - 1, false), (lo, true), (hi, true), (hi + 1, false)] {
                let mut t = Thresholds::default();
                set(&mut t, v);
                assert_eq!(t.validate().is_ok(), ok, "{v}");
            }
        }
    }

    #[test]
    fn json_is_valid_and_says_what_the_verdict_says() {
        let mut ops = good_ops();
        ops.sql_edition =
            "Standard Developer \"quoted\" \\ edition\n\u{1}\u{b}\u{c}\u{1f}\t\r".into();
        let v = check(
            Step::PaperToLive,
            &ops,
            &good_evidence(),
            &PaperEvidence::default(),
            &Thresholds::default(),
        );
        let j: serde_json::Value = serde_json::from_str(&v.to_json()).unwrap();
        assert_eq!(j["step"], "PAPER_TO_LIVE");
        assert_eq!(j["allowed"], false);
        assert_eq!(j["items"].as_array().unwrap().len(), v.items.len());
        assert!(
            j["items"][5]["detail"]
                .as_str()
                .unwrap()
                .contains("\"quoted\" \\ edition")
        );
        let blocked: Vec<&str> = j["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["kind"] == "hard" && i["passed"] == false)
            .map(|i| i["id"].as_str().unwrap())
            .collect();
        assert_eq!(blocked, failing(&v));
        assert_eq!(blocked, ["L1", "L2", "L3", "L4", "L5", "L11"]);
    }

    #[test]
    fn counts_wins_overnight_and_stops() {
        let exits = [Exit::Target, Exit::Stop, Exit::Time, Exit::Ai, Exit::Manual];
        let trips: Vec<RoundTrip> = exits
            .iter()
            .zip([500, 0, -300, 0, 700])
            .enumerate()
            .map(|(k, (&exit, net))| RoundTrip {
                net_cad_cents: net,
                shares: 0,
                usdcad_micros: 0,
                overnight: k % 2 == 0,
                exit,
            })
            .collect();
        let m = metrics(&trips);
        assert_eq!((m.trips, m.wins, m.overnight, m.stop_exits), (5, 2, 3, 1));
        assert_eq!(
            (m.gross_win_cents, m.gross_loss_cents, m.net_cents),
            (1200, 300, 900)
        );
        let f1 = &shown_figures(&m, &Thresholds::default())[0];
        assert_eq!(
            f1.detail,
            "5 round trips, 2 wins (40.0%), 3 held overnight, 1 ended at the stop"
        );
    }

    #[test]
    fn text_formats() {
        assert_eq!(cad(-5), "-CAD 0.05");
        assert_eq!(cad(123_456), "CAD 1234.56");
        assert_eq!(cad(0), "CAD 0.00");
        let m = metrics(&[trip(1200), trip(-1000)]);
        assert_eq!(profit_factor_text(&m), "1.200");
        assert_eq!(profit_factor_text(&metrics(&[])), "no trips with a result");
        assert_eq!(profit_factor_text(&metrics(&[trip(1)])), "no losing trips");
    }
}
