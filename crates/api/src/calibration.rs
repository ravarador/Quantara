//! The calibration report (Doc 9, 9.10; Stage 5, B64): for a Paper or Live week, what the shadow simulator
//! predicted next to what IBKR did, and what the measurements say about `arrival_ms` and `stop_ms`.
//!
//! The figures are [`sim::calibration::report`]'s; this module chooses the week, reads the rows and gives the
//! report its JSON. It reads only: a setting changes when you change it (9.10).
//!
//! Choices of mine, where the blueprint is silent: the week is the seven New York days ending on `to` (today
//! unless asked); an order counts in the week it ended in, and an acknowledgement time in the week the order
//! was sent in; Virtual has no report, because there the simulator's fill is the fill.

use crate::backend::Backend;
use crate::problem::ApiError;
use crate::review::{day_start, session_date};
use crate::routes::{Authed, date_of, env_of};
use crate::server::Api;
use crate::stocks::params;
use crate::types::{
    CalibrationBasis, CalibrationTuning, CalibrationVersion, CalibrationView, Env, SpreadView,
};
use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use chrono::{DateTime, Days, NaiveDate, Utc};
use sim::calibration::{self, MIN_SAMPLES, Report, Spread, Tuning};
use sim::engine::{Basis, Params};
use std::collections::HashMap;

/// The days a report covers.
pub const DAYS: u64 = 7;

/// The report's week ending on `to`: its first day, and its start and end as UTC (the end is not in it).
pub fn week(to: NaiveDate) -> (NaiveDate, DateTime<Utc>, DateTime<Utc>) {
    let from = to.checked_sub_days(Days::new(DAYS - 1)).unwrap_or(to);
    let after = to.checked_add_days(Days::new(1)).unwrap_or(to);
    (from, day_start(from), day_start(after))
}

/// The name of a fill rule, as `trd.SimShadow.PredictedBasis` keeps it.
pub fn basis_name(b: Basis) -> &'static str {
    match b {
        Basis::Marketable => "Marketable",
        Basis::PriceCame => "PriceCame",
        Basis::TradeThrough => "TradeThrough",
        Basis::Queue => "Queue",
        Basis::Stop => "Stop",
    }
}

/// The rule a stored name stands for; `None` for one the live simulator doesn't have.
pub fn basis_of(name: &str) -> Option<Basis> {
    calibration::BASES
        .into_iter()
        .find(|b| basis_name(*b) == name)
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn ms(n: i64) -> i32 {
    i32::try_from(n).unwrap_or(if n < 0 { i32::MIN } else { i32::MAX })
}

fn spread(s: Option<Spread>) -> Option<SpreadView> {
    s.map(|s| SpreadView {
        count: count(s.count),
        median: s.median.normalize(),
        min: s.min.normalize(),
        max: s.max.normalize(),
    })
}

fn tuning(t: &Tuning) -> CalibrationTuning {
    CalibrationTuning {
        setting: t.setting.to_string(),
        now_ms: ms(t.now),
        measured: spread(t.measured),
        suggested_ms: t.suggested.map(ms),
        needed: count(MIN_SAMPLES),
    }
}

/// The report as the API gives it.
pub fn view(
    env: Env,
    from: NaiveDate,
    to: NaiveDate,
    today: NaiveDate,
    current: &str,
    r: &Report,
) -> CalibrationView {
    CalibrationView {
        env,
        from,
        to,
        today,
        sim_model_version: current.to_string(),
        versions: r
            .versions
            .iter()
            .map(|v| CalibrationVersion {
                version: v.version.clone(),
                current: v.version == current,
                orders: count(v.orders),
                both: count(v.both),
                sim_only: count(v.sim_only),
                broker_only: count(v.broker_only),
                neither: count(v.neither),
                late_ms: spread(v.late_ms),
                worse_per_share: spread(v.worse_per_share),
                worse_usd: v.worse_usd.round_dp(2),
                predicted_shares: v.predicted_shares.normalize(),
                actual_shares: v.actual_shares.normalize(),
                by_basis: v
                    .by_basis
                    .iter()
                    .map(|l| CalibrationBasis {
                        basis: basis_name(l.basis).to_string(),
                        predicted: count(l.predicted),
                        both: count(l.both),
                        late_ms: spread(l.late_ms),
                        worse_per_share: spread(l.worse_per_share),
                    })
                    .collect(),
            })
            .collect(),
        arrival: tuning(&r.arrival),
        stop: tuning(&r.stop),
    }
}

/// `GET /api/v1/env/{env}/calibration?to=`: the report for the seven New York days ending on `to` (today unless
/// asked). Paper and Live only.
pub async fn report<B: Backend>(
    State(st): State<Api<B>>,
    _a: Authed,
    Path(env): Path<String>,
    q: Result<Query<HashMap<String, String>>, QueryRejection>,
) -> Result<Json<CalibrationView>, ApiError> {
    let env = env_of(&env)?;
    let to = date_of("to", params(q)?.get("to"))?;
    if env == Env::Virtual {
        return Err(ApiError::validation(
            StatusCode::BAD_REQUEST,
            "Virtual has no calibration report: there the simulator's fill is the fill. Use paper or live.",
        ));
    }
    let s = st.backend.shadow(env, to).await?;
    let (from, _, _) = week(s.to);
    let current = store::book::SIM_MODEL;
    let r = calibration::report(&s.samples, &s.acks_ms, current, &Params::default());
    Ok(Json(view(env, from, s.to, s.today, current, &r)))
}

/// Today in New York, for a backend's default week.
pub fn today(now: DateTime<Utc>) -> NaiveDate {
    session_date(now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn the_week_is_seven_new_york_days_ending_on_the_day_asked() {
        let d = |s: &str| s.parse::<NaiveDate>().unwrap();
        // Winter: New York is 5 hours behind UTC.
        let (from, start, end) = week(d("2026-12-04"));
        assert_eq!(from, d("2026-11-28"));
        assert_eq!(start, Utc.with_ymd_and_hms(2026, 11, 28, 5, 0, 0).unwrap());
        assert_eq!(end, Utc.with_ymd_and_hms(2026, 12, 5, 5, 0, 0).unwrap());
        // Across the clocks going back on 1 November 2026: 4 hours behind at the start, 5 at the end.
        let (from, start, end) = week(d("2026-11-03"));
        assert_eq!(from, d("2026-10-28"));
        assert_eq!(start, Utc.with_ymd_and_hms(2026, 10, 28, 4, 0, 0).unwrap());
        assert_eq!(end, Utc.with_ymd_and_hms(2026, 11, 4, 5, 0, 0).unwrap());
    }

    #[test]
    fn every_rule_has_the_name_the_table_keeps_and_reads_back() {
        for b in calibration::BASES {
            assert_eq!(basis_of(basis_name(b)), Some(b));
        }
        assert_eq!(basis_of("Stop"), Some(Basis::Stop));
        assert_eq!(basis_of("BarReplay"), None);
        assert_eq!(basis_of("stop"), None);
    }

    #[test]
    fn a_time_too_large_for_the_json_number_is_capped() {
        assert_eq!(ms(250), 250);
        assert_eq!(ms(i64::MAX), i32::MAX);
        assert_eq!(ms(i64::MIN), i32::MIN);
    }
}
