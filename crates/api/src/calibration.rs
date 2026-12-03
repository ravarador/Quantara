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
use sim::calibration::{self, MIN_SAMPLES, Report, Spread, Tuning, basis_name};
use std::collections::HashMap;

/// The days a report covers.
pub const DAYS: u64 = 7;

/// The report's week ending on `to`: its first day, and its start and end as UTC (the end is not in it).
pub fn week(to: NaiveDate) -> (NaiveDate, DateTime<Utc>, DateTime<Utc>) {
    let from = to.checked_sub_days(Days::new(DAYS - 1)).unwrap_or(to);
    let after = to.checked_add_days(Days::new(1)).unwrap_or(to);
    (from, day_start(from), day_start(after))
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
    // The settings saved now: the report's suggestions start from them, and its current version is theirs.
    let model = crate::simulator::current(&st).await?;
    let current = model.version();
    let r = calibration::report(&s.samples, &s.acks_ms, &current, &model.params);
    Ok(Json(view(env, from, s.to, s.today, &current, &r)))
}

/// Today in New York, for a backend's default week.
pub fn today(now: DateTime<Utc>) -> NaiveDate {
    session_date(now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use sim::engine::Params;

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
    fn each_count_goes_to_its_own_field() {
        use sim::calibration::{Fill, Sample};
        use sim::engine::Basis;
        let f = |qty: i64| Fill {
            first_fill_ms: 0,
            qty: rust_decimal::Decimal::from(qty),
            avg_price: rust_decimal::Decimal::TEN,
        };
        let s = |predicted: Option<Fill>, actual: Option<Fill>| Sample {
            version: "sim-0".into(),
            buy: true,
            predicted: predicted.map(|p| (p, Basis::Queue)),
            actual,
        };
        // Four the simulator only, three IBKR only, two neither, one both.
        let mut rows = vec![s(Some(f(7)), Some(f(5)))];
        rows.extend((0..4).map(|_| s(Some(f(1)), None)));
        rows.extend((0..3).map(|_| s(None, Some(f(1)))));
        rows.extend((0..2).map(|_| s(None, None)));
        let r = calibration::report(&rows, &[], "sim-1", &Params::default());
        let d = |s: &str| s.parse::<NaiveDate>().unwrap();
        let v = view(
            Env::Live,
            d("2026-11-28"),
            d("2026-12-04"),
            d("2026-12-05"),
            "sim-1",
            &r,
        );
        assert_eq!(
            (v.env, v.from, v.to, v.today),
            (Env::Live, d("2026-11-28"), d("2026-12-04"), d("2026-12-05"))
        );
        assert_eq!(v.sim_model_version, "sim-1");
        let one = &v.versions[0];
        assert!(!one.current);
        assert_eq!(
            (
                one.orders,
                one.both,
                one.sim_only,
                one.broker_only,
                one.neither
            ),
            (10, 1, 4, 3, 2)
        );
        assert_eq!(one.predicted_shares.to_string(), "11");
        assert_eq!(one.actual_shares.to_string(), "8");
        assert_eq!((one.by_basis[0].predicted, one.by_basis[0].both), (5, 1));
        assert_eq!(one.by_basis[0].basis, "Queue");
    }

    #[test]
    fn a_time_too_large_for_the_json_number_is_capped() {
        assert_eq!(ms(250), 250);
        assert_eq!(ms(i64::MAX), i32::MAX);
        assert_eq!(ms(i64::MIN), i32::MIN);
    }
}
