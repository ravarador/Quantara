//! Promotion: the gate check over the evidence, and the record (ENV-6; Doc 12, 12.9; Stage 5, B63).
//!
//! `GET /api/v1/promotions/check?from=virtual` shows the verdict: every item, passed or not, with its reason.
//! `POST /api/v1/promotions` takes the PIN, runs the same check again inside the transaction that writes the
//! promoted bot and `trd.Promotion`, and refuses unless every hard item passed. The record keeps the verdict that
//! allowed it. The database refuses on its own account too: any path but Virtual to Paper to Live, and any
//! promotion while a reconciliation difference is open in the source account (V001, V003).
//!
//! [`evidence`] turns what the database holds into what `gates::check` judges. It has no clock and no database, so
//! the same rows always give the same verdict.

use crate::backend::{Backend, Promoted, PromotionWrite, next_env};
use crate::problem::ApiError;
use crate::routes::{Authed, Body, require_pin};
use crate::server::Api;
use crate::types::{
    Env, GateItem, PromotionBot, PromotionCheck, PromotionDone, PromotionRequest, PromotionTarget,
};
use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::Deserialize;
use store::promotion::{BotRow, Facts};
use uuid::Uuid;

/// The longest name a bot can have (`trd.Bot.Name`), and the longest note (`trd.Promotion.Note`).
const NAME_MAX: usize = 100;
const NOTE_MAX: usize = 400;
/// Doc 11, 11.12: the checks on the PC.
const PC_CHECKS: i32 = 16;

/// What the check needs besides the database's rows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Outside {
    /// The audit chain check run for this verdict: how many rows it found bad.
    pub audit_bad_rows: u32,
    /// The Critical alerts the Alerts page lists as needing you now: conditions that still hold and events not yet
    /// acknowledged. `ops.AlertLog` can't say this: it keeps no record of a condition clearing, so a Gateway that
    /// was down once would block every promotion after it.
    pub open_critical_alerts: u32,
    /// The backup monitor's last reading, as minutes ago now; `None` when there is no backup or no monitor.
    pub log_backup_min_ago: Option<u32>,
    pub full_backup_min_ago: Option<u32>,
    /// Your recorded answers to the questions that must be settled before Live (L11).
    pub market_data_ok_for_ai: bool,
    pub day_trading_rule_confirmed: bool,
    pub live_account_confirmed: bool,
}

/// The step out of `from`.
pub const fn step_of(from: Env) -> Option<gates::Step> {
    match from {
        Env::Virtual => Some(gates::Step::VirtualToPaper),
        Env::Paper => Some(gates::Step::PaperToLive),
        Env::Live => None,
    }
}

fn exit_of(reason: &str) -> gates::Exit {
    // The gates count only the exits at the stop; the rest are told apart for the record.
    match reason {
        "TARGET" => gates::Exit::Target,
        "STOP" => gates::Exit::Stop,
        "AI_EXIT" => gates::Exit::Ai,
        "MANUAL" | "FLATTEN" | "RISK" => gates::Exit::Manual,
        _ => gates::Exit::Time,
    }
}

fn up(n: i64) -> u32 {
    u32::try_from(n.max(0)).unwrap_or(u32::MAX)
}

/// Whether a halt of the platform or of this environment was in force at any moment from `open` to `close`.
fn halted_during(f: &Facts, open: DateTime<Utc>, close: DateTime<Utc>) -> bool {
    let mut scopes: Vec<&str> = f.halts.iter().map(|h| h.scope.as_str()).collect();
    scopes.sort_unstable();
    scopes.dedup();
    scopes.into_iter().any(|scope| {
        let mut since: Option<DateTime<Utc>> = None;
        for h in f.halts.iter().filter(|h| h.scope == scope) {
            match (h.halt, since) {
                (true, None) => since = Some(h.at),
                (false, Some(start)) => {
                    if start < close && h.at > open {
                        return true;
                    }
                    since = None;
                }
                _ => {}
            }
        }
        since.is_some_and(|start| start < close)
    })
}

/// The sessions the bot ran from the open to the close: the account has that day's snapshot, the service didn't
/// start during the session, and no halt was in force during it. A day the calendar doesn't know doesn't count.
pub fn whole_sessions(f: &Facts, cal: &calendar::Calendar) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    f.snapshot_days
        .iter()
        .filter_map(|d| match cal.day(*d) {
            Ok(calendar::Day::Open(s)) => Some((s.open, s.close)),
            _ => None,
        })
        .filter(|(open, close)| {
            *open >= f.counted_from
                && !f.service_starts.iter().any(|t| open < t && t < close)
                && !halted_during(f, *open, *close)
        })
        .collect()
}

/// What `gates::check` judges, from the database's rows. `Err` names a row the check can't be trusted on.
pub fn evidence(
    from: Env,
    f: &Facts,
    out: &Outside,
    now: DateTime<Utc>,
    cal: &calendar::Calendar,
) -> Result<(gates::Ops, gates::Evidence, gates::PaperEvidence), String> {
    let source = from.domain().as_str();
    let ops = gates::Ops {
        audit_checked_min_ago: Some(0),
        audit_bad_rows: out.audit_bad_rows,
        open_recon_diffs: up(i64::from(f.open_recon_diffs)),
        open_critical_alerts: out.open_critical_alerts,
        ledger_mismatches: up(i64::from(f.ledger_mismatches)),
        log_backup_min_ago: out.log_backup_min_ago,
        // A part of an hour or of a day counts as a whole one, so an age is never shown younger than it is.
        full_backup_hours_ago: out.full_backup_min_ago.map(|m| m.div_ceil(60)),
        drill_ok_days_ago: f
            .drill_ok_utc
            .map(|t| up((now - t).num_minutes()).div_ceil(24 * 60)),
        sql_edition: f.sql_edition.clone(),
    };
    let trips = f
        .trips
        .iter()
        .map(|t| {
            let net = t.net_cad.ok_or("a closed trade has no figure in CAD")?;
            let rate = t
                .fx_rate_at_close
                .ok_or("a closed trade has no USD.CAD rate")?;
            Ok(gates::RoundTrip {
                net_cad_cents: (net * Decimal::ONE_HUNDRED)
                    .round()
                    .to_i64()
                    .ok_or("a trade's result is out of range")?,
                shares: (t.max_qty * Decimal::TWO)
                    .round()
                    .to_i64()
                    .ok_or("a trade's shares are out of range")?,
                usdcad_micros: (rate * Decimal::from(1_000_000))
                    .round()
                    .to_i64()
                    .ok_or("a trade's rate is out of range")?,
                overnight: t.held_overnight,
                exit: exit_of(&t.exit_reason),
            })
        })
        .collect::<Result<Vec<_>, &str>>()
        .map_err(str::to_string)?;
    let sessions = whole_sessions(f, cal);
    // The last 10 sessions the account has a snapshot for, whole or not.
    let last_ten_from = f
        .snapshot_days
        .iter()
        .rev()
        .take(10)
        .next_back()
        .and_then(|d| match cal.day(*d) {
            Ok(calendar::Day::Open(s)) => Some(s.open),
            _ => None,
        })
        .unwrap_or(f.counted_from);
    let ev = gates::Evidence {
        sessions_running: up(i64::try_from(sessions.len()).unwrap_or(i64::MAX)),
        trips,
        loss_halts_last_10_sessions: up(i64::try_from(
            f.loss_halts.iter().filter(|t| **t >= last_ten_from).count(),
        )
        .unwrap_or(i64::MAX)),
    };
    let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1).ok_or("no epoch")?;
    let plan_results = f
        .test_runs
        .iter()
        .filter(|r| r.kind == "PAPER_PLAN" && r.env == source)
        .filter_map(|r| {
            Some(gates::PlanResult {
                test: u8::try_from(r.test_no).ok()?,
                day: i32::try_from((cal.exchange_date(r.run_utc) - epoch).num_days()).ok()?,
                passed: r.passed,
            })
        })
        .collect();
    let kills = f
        .test_runs
        .iter()
        .filter(|r| r.kind == "KILL_DRILL" && r.env == source);
    let mut pc_passed = 0;
    for n in 1..=PC_CHECKS {
        if f.test_runs
            .iter()
            .rev()
            .find(|r| r.kind == "PC_CHECK" && r.test_no == n)
            .is_some_and(|r| r.passed)
        {
            pc_passed += 1;
        }
    }
    let paper = gates::PaperEvidence {
        plan_results,
        entries: up(i64::from(f.entries)),
        entries_stopped_in_10s: up(i64::from(f.entries_stopped_in_10s)),
        kills: up(i64::try_from(kills.clone().count()).unwrap_or(i64::MAX)),
        kills_clean: up(i64::try_from(kills.filter(|r| r.passed).count()).unwrap_or(i64::MAX)),
        flatten_ms: f
            .test_runs
            .iter()
            .rev()
            .find_map(|r| r.flatten_ms)
            .and_then(|ms| u32::try_from(ms).ok()),
        pc_checks_passed: pc_passed,
        market_data_ok_for_ai: out.market_data_ok_for_ai,
        day_trading_rule_confirmed: out.day_trading_rule_confirmed,
        live_account_confirmed: out.live_account_confirmed,
    };
    Ok((ops, ev, paper))
}

/// The verdict on the database's rows, or the row it can't be trusted on.
pub fn verdict(
    from: Env,
    f: &Facts,
    out: &Outside,
    now: DateTime<Utc>,
    cal: &calendar::Calendar,
) -> Result<gates::Verdict, String> {
    let step = step_of(from).ok_or("nothing comes after Live")?;
    let (ops, ev, paper) = evidence(from, f, out, now, cal)?;
    Ok(gates::check(
        step,
        &ops,
        &ev,
        &paper,
        &gates::Thresholds::default(),
    ))
}

#[derive(Debug, Default, Deserialize)]
pub struct CheckQuery {
    from: Option<String>,
    #[serde(rename = "botId")]
    bot_id: Option<String>,
    #[serde(rename = "toAccountId")]
    to_account_id: Option<String>,
}

fn from_of(text: Option<&str>) -> Result<(Env, Env), ApiError> {
    let from = match text.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => Env::parse(t).ok_or_else(|| {
            ApiError::validation(
                StatusCode::BAD_REQUEST,
                format!("unknown environment {t:?}: use from=virtual or from=paper"),
            )
        })?,
        None => {
            return Err(ApiError::validation(
                StatusCode::BAD_REQUEST,
                "say where the promotion starts: from=virtual or from=paper",
            ));
        }
    };
    let to = next_env(from).ok_or_else(|| {
        ApiError::validation(
            StatusCode::BAD_REQUEST,
            "Nothing comes after Live: a promotion goes from Virtual to Paper or from Paper to Live.",
        )
    })?;
    Ok((from, to))
}

fn bot_view(b: &BotRow) -> PromotionBot {
    PromotionBot {
        bot_id: Uuid::from_u128(b.bot_id),
        name: b.name.clone(),
        status: b.status.clone(),
        account_id: Uuid::from_u128(b.account_id),
        account_name: b.account_name.clone(),
    }
}

fn word(e: Env) -> &'static str {
    match e {
        Env::Virtual => "Virtual",
        Env::Paper => "Paper",
        Env::Live => "Live",
    }
}

/// What the check reads outside the promotion's own rows: the audit chain, checked now, the backup monitor's last
/// reading and your answers.
async fn outside<B: Backend>(st: &Api<B>, now: DateTime<Utc>) -> Result<Outside, ApiError> {
    let chain = st.backend.audit_check().await?;
    if let Some(seq) = chain.first_bad {
        tracing::error!(
            event = "AUDIT_CHAIN_BROKEN",
            first_bad_seq = seq,
            rows_checked = chain.rows_checked,
            "the audit chain check for a promotion found a row whose hashes don't match"
        );
    }
    let view = st.backups.monitor_view();
    let since = view
        .as_ref()
        .and_then(|v| v.checked_utc)
        .map(|t| (now - t).num_minutes().max(0));
    let age = |minutes: Option<i32>| match (minutes, since) {
        (Some(m), Some(s)) => Some(up(i64::from(m) + s)),
        _ => None,
    };
    let answers = st
        .backend
        .settings_part("GLOBAL", "$.liveAnswers")
        .await?
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    let yes = |key: &str| {
        answers
            .as_ref()
            .and_then(|a| a.get(key))
            .and_then(serde_json::Value::as_bool)
            == Some(true)
    };
    let open_critical_alerts = st
        .alerts
        .active()
        .iter()
        .filter(|a| a.severity == ops::alerts::Severity::Critical)
        .count();
    Ok(Outside {
        audit_bad_rows: u32::from(chain.first_bad.is_some()),
        open_critical_alerts: u32::try_from(open_critical_alerts).unwrap_or(u32::MAX),
        log_backup_min_ago: age(view.as_ref().and_then(|v| v.log_minutes_ago)),
        full_backup_min_ago: age(view.as_ref().and_then(|v| v.full_minutes_ago)),
        market_data_ok_for_ai: yes("marketDataOkForAi"),
        day_trading_rule_confirmed: yes("dayTradingRuleConfirmed"),
        live_account_confirmed: yes("liveAccountConfirmed"),
    })
}

/// A check as it stands, and what a promotion would be between when nothing outside the gates is in its way.
struct Checked {
    view: PromotionCheck,
    outside: Outside,
    source: Option<BotRow>,
    target: Option<Uuid>,
}

fn items_of(v: &gates::Verdict) -> Vec<GateItem> {
    v.items
        .iter()
        .map(|i| GateItem {
            id: i.id.to_string(),
            hard: i.kind == gates::Kind::Hard,
            passed: i.passed,
            detail: i.detail.clone(),
        })
        .collect()
}

async fn check_now<B: Backend>(
    st: &Api<B>,
    from: Env,
    to: Env,
    bot_id: Option<Uuid>,
    to_account: Option<Uuid>,
    seen: Option<Facts>,
) -> Result<Checked, ApiError> {
    let now = Utc::now();
    let parties = st.backend.promotion_parties(from).await?;
    let mut problems = Vec::new();
    let source = match bot_id {
        Some(id) => {
            let b = parties.bots.iter().find(|b| b.bot_id == id.as_u128());
            if b.is_none() {
                problems.push(format!("That bot isn't one of {}'s.", word(from)));
            }
            b.cloned()
        }
        None => match parties.bots.as_slice() {
            [] => {
                problems.push(format!("There is no bot in {} to promote.", word(from)));
                None
            }
            [one] => Some(one.clone()),
            _ => {
                problems.push(format!(
                    "{} has more than one bot: choose which one to promote.",
                    word(from)
                ));
                None
            }
        },
    };
    let active: Vec<_> = parties
        .target_accounts
        .iter()
        .filter(|a| a.status == "ACTIVE")
        .collect();
    let target = match to_account {
        Some(id) => {
            let found = active.iter().any(|a| a.account_id == id.as_u128());
            if !found {
                problems.push(format!(
                    "That account isn't an active {} account.",
                    word(to)
                ));
            }
            found.then_some(id)
        }
        None => match active.as_slice() {
            [] => {
                problems.push(match to {
                    Env::Paper => {
                        "There is no Paper account yet: run tradingctl account add-paper first."
                            .to_string()
                    }
                    _ => format!("There is no {} account yet.", word(to)),
                });
                None
            }
            [one] => Some(Uuid::from_u128(one.account_id)),
            _ => {
                problems.push(format!(
                    "{} has more than one account: choose which one the bot goes to.",
                    word(to)
                ));
                None
            }
        },
    };
    if let Some(b) = &source
        && parties
            .target_bots
            .iter()
            .any(|t| t.promoted_from == Some(b.bot_id))
    {
        problems.push(format!("This bot was promoted to {} already.", word(to)));
    }
    let outside = outside(st, now).await?;
    let (items, counted_from_utc, allowed) = match &source {
        Some(b) => {
            let facts = match seen {
                Some(f) => f,
                None => {
                    st.backend
                        .promotion_facts(
                            from,
                            Uuid::from_u128(b.bot_id),
                            Uuid::from_u128(b.account_id),
                        )
                        .await?
                }
            };
            let cal = calendar::Calendar::nyse();
            match verdict(from, &facts, &outside, now, &cal) {
                Ok(v) => (items_of(&v), Some(facts.counted_from), v.allowed()),
                Err(why) => {
                    problems.push(format!("The evidence can't be read: {why}."));
                    (Vec::new(), Some(facts.counted_from), false)
                }
            }
        }
        None => (Vec::new(), None, false),
    };
    let view = PromotionCheck {
        from,
        to,
        bot: source.as_ref().map(bot_view),
        bots: parties.bots.iter().map(bot_view).collect(),
        targets: active
            .iter()
            .map(|a| PromotionTarget {
                account_id: Uuid::from_u128(a.account_id),
                name: a.name.clone(),
            })
            .collect(),
        allowed: allowed && problems.is_empty(),
        problems,
        items,
        counted_from_utc,
        checked_utc: now,
    };
    Ok(Checked {
        view,
        outside,
        source,
        target,
    })
}

/// `GET /api/v1/promotions/check?from=virtual`: the verdict for promoting the bot one step (Doc 4; Doc 12, 12.9).
/// `botId` chooses the bot when the environment has more than one, and `toAccountId` the account it goes to when
/// the next environment has more than one. It changes nothing.
pub async fn check<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    q: Result<Query<CheckQuery>, QueryRejection>,
) -> Result<Json<PromotionCheck>, ApiError> {
    let Query(q) = q.map_err(|e| ApiError::validation(StatusCode::BAD_REQUEST, e.body_text()))?;
    let (from, to) = from_of(q.from.as_deref())?;
    let bot = match q.bot_id.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => Some(crate::routes::id_of(t)?),
        None => None,
    };
    let account = match q
        .to_account_id
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        Some(t) => Some(crate::routes::id_of(t)?),
        None => None,
    };
    Ok(Json(
        check_now(&st, from, to, bot, account, None).await?.view,
    ))
}

fn refused(view: PromotionCheck) -> Response {
    (StatusCode::CONFLICT, Json(view)).into_response()
}

/// `POST /api/v1/promotions`: promotes the bot one step, with your PIN. 201 with the new bot when every hard item
/// passed inside the transaction that wrote it; 409 with the whole verdict and every reason when anything blocks.
/// It copies the bot's strategy assignments and its universe, never limits or money: the new bot starts flat.
pub async fn promote<B: Backend>(
    State(st): State<Api<B>>,
    a: Authed,
    Body(req): Body<PromotionRequest>,
) -> Result<Response, ApiError> {
    let (from, to) = from_of(Some(&req.from))?;
    let note = req
        .note
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    if note.as_ref().is_some_and(|n| n.chars().count() > NOTE_MAX) {
        return Err(ApiError::fields(
            format!("The note can be at most {NOTE_MAX} characters."),
            vec!["note".into()],
        ));
    }
    let named = req
        .bot_name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    if named.as_ref().is_some_and(|n| n.chars().count() > NAME_MAX) {
        return Err(ApiError::fields(
            format!("The bot's name can be at most {NAME_MAX} characters."),
            vec!["botName".into()],
        ));
    }
    // What blocks is told before the PIN is asked: a refusal needs no step-up.
    let checked = check_now(&st, from, to, req.bot_id, req.to_account_id, None).await?;
    let (Some(source), Some(target), true) =
        (checked.source.clone(), checked.target, checked.view.allowed)
    else {
        return Ok(refused(checked.view));
    };
    let user = require_pin(&st, &a, req.pin).await?;
    let bot_name = named.unwrap_or_else(|| {
        let base: String = source.name.chars().take(NAME_MAX - 10).collect();
        format!("{base} ({})", word(to))
    });
    let write = PromotionWrite {
        username: user.username.clone(),
        from,
        to,
        bot_id: Uuid::from_u128(source.bot_id),
        account_id: Uuid::from_u128(source.account_id),
        to_account_id: target,
        bot_name: bot_name.clone(),
        note,
    };
    let outside = checked.outside.clone();
    let cal = calendar::Calendar::nyse();
    let now = Utc::now();
    let judge = move |f: &Facts| match verdict(from, f, &outside, now, &cal) {
        Ok(v) if v.allowed() => Some(v.to_json()),
        _ => None,
    };
    let again = |problem: String, seen: Option<Facts>| async {
        let mut c = check_now(&st, from, to, req.bot_id, req.to_account_id, seen).await?;
        if !c.view.problems.contains(&problem) {
            c.view.problems.push(problem);
        }
        c.view.allowed = false;
        Ok::<Response, ApiError>(refused(c.view))
    };
    match st.backend.promote(&write, &judge).await? {
        Promoted::Done {
            bot_id,
            promotion_id,
            assignments,
            universe_entries,
        } => {
            tracing::info!(event = "BOT_PROMOTED", from = from.as_path(), to = to.as_path(), bot = %bot_id,
                promotion = %promotion_id, assignments, universe_entries, "a bot was promoted");
            let done = PromotionDone {
                promotion_id,
                bot_id,
                bot_name,
                from,
                to,
                to_account_id: target,
                assignments,
                universe_entries,
            };
            Ok((StatusCode::CREATED, Json(done)).into_response())
        }
        // The verdict on the evidence the transaction read, which is what refused it.
        Promoted::Blocked(facts) => {
            again(
                "The evidence changed while the promotion was being saved.".into(),
                Some(*facts),
            )
            .await
        }
        Promoted::OpenDifference => {
            again(
                format!(
                    "A reconciliation difference opened in {} while the promotion was being saved.",
                    word(from)
                ),
                None,
            )
            .await
        }
        Promoted::AlreadyPromoted => {
            again(
                format!("This bot was promoted to {} already.", word(to)),
                None,
            )
            .await
        }
        Promoted::NoTargetAccount => {
            again(
                format!("That account isn't an active {} account.", word(to)),
                None,
            )
            .await
        }
        Promoted::NoSourceBot => {
            again(format!("That bot isn't one of {}'s.", word(from)), None).await
        }
        Promoted::Busy => {
            again(
                "Another promotion is being saved: try again in a moment.".into(),
                None,
            )
            .await
        }
    }
}
