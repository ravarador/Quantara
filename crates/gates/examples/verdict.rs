//! Prints the gate JSON for one Paper-to-Live case: everything passes except one entry whose stop was confirmed late.
//! Doc 12 quotes this output. Run with `cargo run -p gates --example verdict`.

use gates::*;

fn main() {
    let ops = Ops {
        audit_checked_min_ago: Some(5),
        audit_bad_rows: 0,
        open_recon_diffs: 0,
        open_critical_alerts: 0,
        ledger_mismatches: 0,
        log_backup_min_ago: Some(10),
        full_backup_hours_ago: Some(3),
        drill_ok_days_ago: Some(2),
        sql_edition: "Standard Edition (64-bit)".into(),
    };
    // 24 wins of CAD 30.00 and 16 losses of CAD 25.00, 20 shares each way at USD.CAD 1.3912
    let trip = |net| RoundTrip {
        net_cad_cents: net,
        shares: 20,
        usdcad_micros: 1_391_200,
        overnight: false,
        exit: Exit::Target,
    };
    let mut trips: Vec<RoundTrip> = (0..24).map(|_| trip(3000)).collect();
    trips.extend((0..16).map(|_| trip(-2500)));
    let ev = Evidence {
        sessions_running: 20,
        trips,
        loss_halts_last_10_sessions: 0,
    };
    let paper = PaperEvidence {
        plan_results: (1..=21)
            .map(|test| PlanResult {
                test,
                day: 20_400 + i32::from(test),
                passed: true,
            })
            .collect(),
        entries: 50,
        entries_stopped_in_10s: 49,
        kills: 20,
        kills_clean: 20,
        flatten_ms: Some(1800),
        pc_checks_passed: 16,
        market_data_ok_for_ai: true,
        day_trading_rule_confirmed: true,
        live_account_confirmed: true,
    };
    let v = check(Step::PaperToLive, &ops, &ev, &paper, &Thresholds::default());
    // one item per line, so the doc can quote an excerpt
    println!(
        "{}",
        v.to_json()
            .replace("},{", "},\n {")
            .replace("\"items\":[{", "\"items\":[\n {")
    );
}
