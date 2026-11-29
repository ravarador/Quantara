//! The journal's and the review's arithmetic (JRN-2, JRN-3), in one place so their totals can't drift apart
//! (criterion 10): the journal's totals and the review's are both [`totals`] of the same rows.
//!
//! Every amount in CAD is rounded to the cent once, per trade, and totals add the rounded amounts, so a total equals
//! the sum of the rows the page shows. Wins and losses follow the promotion gates (Doc 12, 12.9): a trade wins when
//! its CAD result is above zero and loses when it is below.

use crate::backend::{StoredDay, StoredTrade};
use crate::types::{
    AccountEquity, DayPnl, Env, EquityDay, Group, GroupBy, Stats, Totals, TradeRow,
};
use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc, Weekday};
use chrono_tz::America::New_York;
use rust_decimal::{Decimal, RoundingStrategy};
use std::collections::BTreeMap;

/// The New York date a time falls on: the session date the date filters use.
pub fn session_date(t: DateTime<Utc>) -> NaiveDate {
    t.with_timezone(&New_York).date_naive()
}

/// Midnight in New York at the start of `d`, as UTC. Midnight always exists there: the clocks change at 2 AM.
pub fn day_start(d: NaiveDate) -> DateTime<Utc> {
    let midnight = d.and_hms_opt(0, 0, 0).unwrap_or_default();
    New_York
        .from_local_datetime(&midnight)
        .earliest()
        .map_or_else(|| midnight.and_utc(), |t| t.with_timezone(&Utc))
}

/// The times a close must fall in for `from` to `to`, both included: from midnight starting `from` to midnight
/// ending `to`, in New York.
pub fn bounds(
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
    (
        from.map(day_start),
        to.map(|d| day_start(d.succ_opt().unwrap_or(d))),
    )
}

/// Rounded to the cent, halves away from zero, always with two decimal places ("12.30", "-0.05").
pub fn cents(d: Decimal) -> Decimal {
    let mut r = d.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
    r.rescale(2);
    r
}

/// The trade's result in CAD: the journal's trading P&L at the closing rate (Doc 3, 3.10), or for a CAD stock its
/// own net P&L. A USD trade with neither has none yet.
fn net_cad(t: &StoredTrade) -> Option<Decimal> {
    match (t.trading_pnl_cad, t.currency.as_str()) {
        (Some(cad), _) => Some(cents(cad)),
        (None, "CAD") => Some(cents(t.net_pnl)),
        (None, _) => None,
    }
}

/// The trade's fees in CAD, at the closing rate for a USD stock.
fn fees_cad(t: &StoredTrade) -> Option<Decimal> {
    match (t.currency.as_str(), t.fx_rate_at_close) {
        ("CAD", _) => Some(cents(t.fees)),
        (_, Some(rate)) => Some(cents(t.fees * rate)),
        (_, None) => None,
    }
}

/// One trade as the journal shows it.
pub fn row(t: &StoredTrade) -> TradeRow {
    TradeRow {
        trade_id: t.trade_id,
        account_id: t.account_id,
        account_name: t.account_name.clone(),
        bot_name: t.bot_name.clone(),
        symbol: t.symbol.clone(),
        currency: t.currency.clone(),
        strategy: t.strategy.clone(),
        strategy_version: t.strategy_version.and_then(|v| u32::try_from(v).ok()),
        regime: t.regime.clone(),
        opened_utc: t.opened_utc,
        closed_utc: t.closed_utc,
        session_date: session_date(t.closed_utc),
        qty: t.max_qty.normalize(),
        avg_entry_price: t.avg_entry_price.normalize(),
        avg_exit_price: t.avg_exit_price.normalize(),
        gross_pnl: t.gross_pnl.map(cents),
        fees: cents(t.fees),
        net_pnl: cents(t.net_pnl),
        fx_rate_at_close: t.fx_rate_at_close.map(|d| d.normalize()),
        net_cad: net_cad(t),
        fees_cad: fees_cad(t),
        holding_minutes: t.holding_minutes.and_then(|m| u32::try_from(m).ok()),
        held_overnight: t.held_overnight,
        entry_reason: t.entry_reason.clone(),
        exit_reason: t.exit_reason.clone(),
        exit_note: t.exit_note.clone(),
        mae_pct: t.mae_pct.map(|d| d.normalize()),
        mfe_pct: t.mfe_pct.map(|d| d.normalize()),
        simulated: t.env == Env::Virtual,
    }
}

/// The order the journal lists trades in, and the order the drawdown walks them: by close, then by id, so ties come
/// out the same from either backend.
pub fn sort(trades: &mut [StoredTrade]) {
    trades.sort_by_key(|t| (t.closed_utc, t.trade_id));
}

/// The journal's totals for `rows`, which the review's totals equal for the same filters (criterion 10).
pub fn totals<'a>(rows: impl IntoIterator<Item = &'a TradeRow>) -> Totals {
    let mut t = Totals {
        trades: 0,
        without_cad: 0,
        wins: 0,
        losses: 0,
        net_cad: cents(Decimal::ZERO),
        fees_cad: cents(Decimal::ZERO),
    };
    for r in rows {
        t.trades = t.trades.saturating_add(1);
        match r.net_cad {
            None => t.without_cad = t.without_cad.saturating_add(1),
            Some(n) => {
                t.net_cad += n;
                if n > Decimal::ZERO {
                    t.wins = t.wins.saturating_add(1);
                } else if n < Decimal::ZERO {
                    t.losses = t.losses.saturating_add(1);
                }
            }
        }
        if let Some(f) = r.fees_cad {
            t.fees_cad += f;
        }
    }
    t
}

/// `a / b` rounded to `dp` places, halves away from zero; `None` when `b` is zero.
fn ratio(a: Decimal, b: Decimal, dp: u32) -> Option<Decimal> {
    if b.is_zero() {
        return None;
    }
    let mut r = a
        .checked_div(b)?
        .round_dp_with_strategy(dp, RoundingStrategy::MidpointAwayFromZero);
    r.rescale(dp);
    Some(r)
}

/// The review's figures for `rows`, which must be in [`sort`] order.
pub fn stats(rows: &[&TradeRow]) -> Stats {
    let totals = totals(rows.iter().copied());
    let (mut win, mut loss) = (cents(Decimal::ZERO), cents(Decimal::ZERO));
    let (mut running, mut peak, mut deepest) = (Decimal::ZERO, Decimal::ZERO, cents(Decimal::ZERO));
    let (mut minutes, mut timed) = (0_u64, 0_u64);
    let mut overnight = 0_u32;
    for r in rows {
        if let Some(n) = r.net_cad {
            if n > Decimal::ZERO {
                win += n;
            } else {
                loss += n;
            }
            running += n;
            peak = peak.max(running);
            deepest = deepest.max(peak - running);
        }
        if let Some(m) = r.holding_minutes {
            minutes += u64::from(m);
            timed += 1;
        }
        if r.held_overnight {
            overnight = overnight.saturating_add(1);
        }
    }
    let priced = Decimal::from(totals.trades - totals.without_cad);
    let avg_holding_minutes =
        (timed > 0).then(|| u32::try_from((minutes + timed / 2) / timed).unwrap_or(u32::MAX));
    Stats {
        win_rate_pct: ratio(Decimal::from(totals.wins) * Decimal::ONE_HUNDRED, priced, 1),
        avg_win_cad: ratio(win, Decimal::from(totals.wins), 2),
        avg_loss_cad: ratio(loss, Decimal::from(totals.losses), 2),
        profit_factor: ratio(win, -loss, 2),
        expectancy_cad: ratio(totals.net_cad, priced, 2),
        gross_win_cad: win,
        gross_loss_cad: loss,
        max_drawdown_cad: deepest,
        avg_holding_minutes,
        overnight,
        totals,
    }
}

const WEEKDAYS: [Weekday; 7] = [
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
    Weekday::Sat,
    Weekday::Sun,
];

fn weekday_name(d: Weekday) -> &'static str {
    match d {
        Weekday::Mon => "Monday",
        Weekday::Tue => "Tuesday",
        Weekday::Wed => "Wednesday",
        Weekday::Thu => "Thursday",
        Weekday::Fri => "Friday",
        Weekday::Sat => "Saturday",
        Weekday::Sun => "Sunday",
    }
}

/// Where a trade goes: the order its group comes in, its key, its label and the journal filter that shows it.
fn place(r: &TradeRow, by: GroupBy) -> (u8, String, String, Option<String>) {
    match by {
        GroupBy::Strategy => match (&r.strategy, r.strategy_version) {
            (Some(code), Some(v)) => (
                0,
                format!("{code} v{v}"),
                format!("{code} v{v}"),
                Some(code.clone()),
            ),
            (Some(code), None) => (0, code.clone(), code.clone(), Some(code.clone())),
            (None, _) => (1, String::new(), "No strategy".into(), None),
        },
        GroupBy::Stock => (
            0,
            r.symbol.clone(),
            r.symbol.clone(),
            Some(r.symbol.clone()),
        ),
        GroupBy::Regime => match &r.regime {
            Some(code) => (0, code.clone(), code.clone(), None),
            None => (1, String::new(), "Not recorded".into(), None),
        },
        GroupBy::Weekday => {
            let day = r.opened_utc.with_timezone(&New_York).weekday();
            let n = WEEKDAYS.iter().position(|w| *w == day).unwrap_or(0);
            (
                u8::try_from(n).unwrap_or(0),
                format!("{}", n + 1),
                format!("Entered on {}", weekday_name(day)),
                None,
            )
        }
        GroupBy::Overnight => {
            if r.held_overnight {
                (1, "overnight".into(), "Held overnight".into(), None)
            } else {
                (0, "intraday".into(), "Intraday".into(), None)
            }
        }
    }
}

/// A group's label, its journal filter and its trades.
type Members<'a> = (String, Option<String>, Vec<&'a TradeRow>);

/// The review of `rows`, which must be in [`sort`] order: the figures for them all, for each group, and each day's.
pub fn review(rows: &[TradeRow], by: GroupBy) -> (Stats, Vec<Group>, Vec<DayPnl>) {
    let all: Vec<&TradeRow> = rows.iter().collect();
    let mut groups: BTreeMap<(u8, String), Members> = BTreeMap::new();
    let mut days: BTreeMap<NaiveDate, Vec<&TradeRow>> = BTreeMap::new();
    for r in rows {
        let (order, key, label, filter) = place(r, by);
        groups
            .entry((order, key))
            .or_insert_with(|| (label, filter, Vec::new()))
            .2
            .push(r);
        days.entry(r.session_date).or_default().push(r);
    }
    let groups = groups
        .into_iter()
        .map(|((_, key), (label, filter, members))| Group {
            key,
            label,
            filter,
            stats: stats(&members),
        })
        .collect();
    let daily = days
        .into_iter()
        .map(|(date, members)| {
            let t = totals(members);
            DayPnl {
                date,
                trades: t.trades,
                net_cad: t.net_cad,
            }
        })
        .collect();
    (stats(&all), groups, daily)
}

/// Each account's days, in the order the backend gave them (oldest first), to the cent.
pub fn equity(days: &[StoredDay]) -> Vec<AccountEquity> {
    let mut accounts: Vec<AccountEquity> = Vec::new();
    for d in days {
        let day = EquityDay {
            date: d.as_of,
            equity_cad: cents(d.equity_cad),
            trading_pnl_cad: cents(d.realized_trading_pnl_cad),
            unrealized_pnl_cad: cents(d.unrealized_pnl_cad),
            fx_pnl_cad: cents(d.fx_pnl_cad),
            fees_cad: cents(d.fees_cad),
            high_water_mark_cad: cents(d.high_water_mark_cad),
            drawdown_pct: cents(d.drawdown_pct),
            open_positions: u32::try_from(d.open_positions).unwrap_or(0),
            trades_closed: u32::try_from(d.trades_closed).unwrap_or(0),
        };
        match accounts.iter_mut().find(|a| a.account_id == d.account_id) {
            Some(a) => a.days.push(day),
            None => accounts.push(AccountEquity {
                account_id: d.account_id,
                account_name: d.account_name.clone(),
                days: vec![day],
            }),
        }
    }
    accounts
}

/// The CSV export's columns (JRN-4): the trade, its fees and its FX rate, with its CAD amounts.
pub const CSV_COLUMNS: [&str; 27] = [
    "Trade",
    "Environment",
    "Account",
    "Bot",
    "Symbol",
    "Currency",
    "Strategy",
    "Strategy version",
    "Regime at entry",
    "Opened (UTC)",
    "Closed (UTC)",
    "Session date (New York)",
    "Quantity",
    "Average entry price",
    "Average exit price",
    "Gross P&L",
    "Fees",
    "Net P&L",
    "FX rate at close (CAD per USD)",
    "Fees (CAD)",
    "Net P&L (CAD)",
    "Holding minutes",
    "Held overnight",
    "Exit reason",
    "Entry reason",
    "Exit note",
    "Simulated",
];

/// A text field as the CSV holds it: quoted when it has a comma, a quote or a line break, and with a leading `'`
/// when a spreadsheet would read it as a formula (`=`, `+`, `-`, `@`, a tab or a carriage return).
fn text_field(s: &str) -> String {
    let s = if s.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{s}")
    } else {
        s.to_string()
    };
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

fn num(d: Option<Decimal>) -> String {
    d.map(|d| d.to_string()).unwrap_or_default()
}

/// The export: a byte-order mark so Excel reads it as UTF-8, a header row, then one row per trade, CRLF line ends.
pub fn csv(env: Env, rows: &[TradeRow]) -> String {
    let mut out = String::from("\u{feff}");
    out.push_str(&CSV_COLUMNS.join(","));
    out.push_str("\r\n");
    let env_name = match env {
        Env::Virtual => "VIRTUAL",
        Env::Paper => "PAPER",
        Env::Live => "LIVE",
    };
    for r in rows {
        let fields = [
            r.trade_id.to_string(),
            env_name.to_string(),
            text_field(&r.account_name),
            text_field(r.bot_name.as_deref().unwrap_or("")),
            text_field(&r.symbol),
            r.currency.clone(),
            text_field(r.strategy.as_deref().unwrap_or("")),
            r.strategy_version
                .map(|v| v.to_string())
                .unwrap_or_default(),
            text_field(r.regime.as_deref().unwrap_or("")),
            r.opened_utc.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
            r.closed_utc.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
            r.session_date.to_string(),
            r.qty.to_string(),
            r.avg_entry_price.to_string(),
            r.avg_exit_price.to_string(),
            num(r.gross_pnl),
            r.fees.to_string(),
            r.net_pnl.to_string(),
            num(r.fx_rate_at_close),
            num(r.fees_cad),
            num(r.net_cad),
            r.holding_minutes.map(|m| m.to_string()).unwrap_or_default(),
            if r.held_overnight { "yes" } else { "no" }.to_string(),
            text_field(&r.exit_reason),
            text_field(&r.entry_reason),
            text_field(r.exit_note.as_deref().unwrap_or("")),
            if r.simulated { "yes" } else { "no" }.to_string(),
        ];
        out.push_str(&fields.join(","));
        out.push_str("\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::prelude::ToPrimitive;
    use std::str::FromStr;
    use uuid::Uuid;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn trade(n: u128, closed: &str, cad: Option<&str>) -> StoredTrade {
        StoredTrade {
            trade_id: Uuid::from_u128(n),
            account_id: Uuid::from_u128(1),
            account_name: "Virtual".into(),
            env: Env::Virtual,
            bot_name: None,
            symbol: "AAPL".into(),
            currency: "USD".into(),
            strategy: Some("ORB".into()),
            strategy_version: Some(1),
            regime: None,
            opened_utc: utc(closed) - chrono::Duration::minutes(30),
            closed_utc: utc(closed),
            max_qty: d("10"),
            avg_entry_price: d("100"),
            avg_exit_price: d("101"),
            gross_pnl: Some(d("10")),
            fees: d("2"),
            net_pnl: d("8"),
            trading_pnl_cad: cad.map(d),
            fx_rate_at_close: Some(d("1.4")),
            holding_minutes: Some(30),
            held_overnight: false,
            entry_reason: "test".into(),
            exit_reason: "TARGET".into(),
            exit_note: None,
            mae_pct: None,
            mfe_pct: None,
        }
    }

    #[test]
    fn session_dates_are_new_yorks_on_both_sides_of_the_clock_changes() {
        // 23:59 in New York is the next day in UTC, in winter (UTC-5) and in summer (UTC-4).
        assert_eq!(
            session_date(utc("2026-11-28T04:59:59Z")),
            date("2026-11-27")
        );
        assert_eq!(
            session_date(utc("2026-11-28T05:00:00Z")),
            date("2026-11-28")
        );
        assert_eq!(
            session_date(utc("2026-07-01T03:59:59Z")),
            date("2026-06-30")
        );
        assert_eq!(
            session_date(utc("2026-07-01T04:00:00Z")),
            date("2026-07-01")
        );
        // The days the clocks change: 8 March and 1 November 2026.
        assert_eq!(day_start(date("2026-03-08")), utc("2026-03-08T05:00:00Z"));
        assert_eq!(day_start(date("2026-03-09")), utc("2026-03-09T04:00:00Z"));
        assert_eq!(day_start(date("2026-11-01")), utc("2026-11-01T04:00:00Z"));
        assert_eq!(day_start(date("2026-11-02")), utc("2026-11-02T05:00:00Z"));
        assert_eq!(
            bounds(Some(date("2026-11-27")), Some(date("2026-11-27"))),
            (
                Some(utc("2026-11-27T05:00:00Z")),
                Some(utc("2026-11-28T05:00:00Z"))
            )
        );
        assert_eq!(bounds(None, None), (None, None));
    }

    #[test]
    fn cents_round_halves_away_from_zero_and_keep_two_places() {
        for (x, want) in [
            ("1.005", "1.01"),
            ("-1.005", "-1.01"),
            ("1.0049", "1.00"),
            ("2", "2.00"),
            ("0", "0.00"),
            ("-0.0049", "0.00"),
            ("12.3", "12.30"),
        ] {
            assert_eq!(cents(d(x)).to_string(), want, "{x}");
        }
    }

    #[test]
    fn cad_amounts_come_from_the_trading_pnl_or_a_cad_stocks_own() {
        let t = trade(1, "2026-11-27T15:00:00Z", Some("11.2049"));
        let r = row(&t);
        assert_eq!(r.net_cad, Some(d("11.20")));
        assert_eq!(r.fees_cad, Some(d("2.80")), "2 USD at 1.4");
        let mut cad = trade(2, "2026-11-27T15:00:00Z", None);
        cad.currency = "CAD".into();
        cad.fx_rate_at_close = None;
        let r = row(&cad);
        assert_eq!((r.net_cad, r.fees_cad), (Some(d("8.00")), Some(d("2.00"))));
        let mut none = trade(3, "2026-11-27T15:00:00Z", None);
        none.fx_rate_at_close = None;
        let r = row(&none);
        assert_eq!((r.net_cad, r.fees_cad), (None, None));
        assert!(r.simulated);
    }

    #[test]
    fn the_figures_for_a_known_set_of_trades() {
        // +30, -10, +20, -25, 0, and one with no CAD result, closing in that order.
        let mut ts = [
            trade(1, "2026-11-23T15:00:00Z", Some("30")),
            trade(2, "2026-11-23T16:00:00Z", Some("-10")),
            trade(3, "2026-11-24T15:00:00Z", Some("20")),
            trade(4, "2026-11-24T16:00:00Z", Some("-25")),
            trade(5, "2026-11-25T15:00:00Z", Some("0")),
            trade(6, "2026-11-25T16:00:00Z", None),
        ];
        ts[5].fx_rate_at_close = None;
        ts[1].holding_minutes = Some(91);
        ts[2].held_overnight = true;
        let rows: Vec<TradeRow> = ts.iter().map(row).collect();
        let s = stats(&rows.iter().collect::<Vec<_>>());
        assert_eq!(
            s.totals,
            Totals {
                trades: 6,
                without_cad: 1,
                wins: 2,
                losses: 2,
                net_cad: d("15.00"),
                fees_cad: d("14.00"),
            }
        );
        assert_eq!(s.win_rate_pct, Some(d("40.0")), "2 of the 5 with a result");
        assert_eq!(
            (s.gross_win_cad, s.gross_loss_cad),
            (d("50.00"), d("-35.00"))
        );
        assert_eq!(
            (s.avg_win_cad, s.avg_loss_cad),
            (Some(d("25.00")), Some(d("-17.50")))
        );
        assert_eq!(s.profit_factor, Some(d("1.43")), "50 / 35 = 1.428...");
        assert_eq!(s.expectancy_cad, Some(d("3.00")), "15 over 5");
        // running total 30, 20, 40, 15, 15: the deepest fall is from 40 to 15
        assert_eq!(s.max_drawdown_cad, d("25.00"));
        assert_eq!(s.avg_holding_minutes, Some(40), "(5 x 30 + 91) / 6 = 40.2");
        assert_eq!(s.overnight, 1);

        let empty = stats(&[]);
        assert_eq!(empty.totals.trades, 0);
        assert_eq!(empty.totals.net_cad.to_string(), "0.00");
        assert_eq!(
            (
                empty.win_rate_pct,
                empty.profit_factor,
                empty.expectancy_cad,
                empty.avg_holding_minutes
            ),
            (None, None, None, None)
        );
        let wins_only = stats(&[&rows[0]]);
        assert_eq!(wins_only.profit_factor, None, "no losing trade");
        assert_eq!(wins_only.avg_loss_cad, None);
        assert_eq!(wins_only.max_drawdown_cad.to_string(), "0.00");
    }

    #[test]
    fn a_drawdown_that_starts_with_losses_counts_from_zero() {
        let ts = [
            trade(1, "2026-11-23T15:00:00Z", Some("-10")),
            trade(2, "2026-11-23T16:00:00Z", Some("-5")),
            trade(3, "2026-11-24T15:00:00Z", Some("12")),
        ];
        let rows: Vec<TradeRow> = ts.iter().map(row).collect();
        assert_eq!(
            stats(&rows.iter().collect::<Vec<_>>()).max_drawdown_cad,
            d("15.00")
        );
    }

    #[test]
    fn the_figures_agree_with_the_promotion_gates() {
        // Doc 12, 12.9: the review and the gates count wins, losses and totals the same way.
        let values = [
            "30.10", "-10.05", "0", "20.004", "-25.555", "7.5", "-0.004", "1000",
        ];
        let ts: Vec<StoredTrade> = values
            .iter()
            .enumerate()
            .map(|(i, v)| {
                trade(
                    u128::try_from(i).unwrap() + 1,
                    "2026-11-23T15:00:00Z",
                    Some(v),
                )
            })
            .collect();
        let rows: Vec<TradeRow> = ts.iter().map(row).collect();
        let s = stats(&rows.iter().collect::<Vec<_>>());
        let trips: Vec<gates::RoundTrip> = rows
            .iter()
            .map(|r| gates::RoundTrip {
                net_cad_cents: (r.net_cad.unwrap() * Decimal::ONE_HUNDRED)
                    .to_i64()
                    .unwrap(),
                shares: 0,
                usdcad_micros: 0,
                overnight: r.held_overnight,
                exit: gates::Exit::Target,
            })
            .collect();
        let m = gates::metrics(&trips);
        assert_eq!(s.totals.trades, m.trips);
        assert_eq!(s.totals.wins, m.wins);
        let in_cents = |d: Decimal| i128::from((d * Decimal::ONE_HUNDRED).to_i64().unwrap());
        assert_eq!(in_cents(s.totals.net_cad), m.net_cents);
        assert_eq!(in_cents(s.gross_win_cad), m.gross_win_cents);
        assert_eq!(in_cents(-s.gross_loss_cad), m.gross_loss_cents);
    }

    #[test]
    fn groups_and_days_add_up_to_the_whole() {
        let mut ts = [
            trade(1, "2026-11-23T15:00:00Z", Some("30")),
            trade(2, "2026-11-24T04:30:00Z", Some("-10")),
            trade(3, "2026-11-24T15:00:00Z", Some("20")),
            trade(4, "2026-11-25T16:00:00Z", None),
        ];
        ts[1].strategy = None;
        ts[1].regime = Some("RANGE".into());
        ts[2].symbol = "MSFT".into();
        ts[2].strategy_version = Some(2);
        ts[2].held_overnight = true;
        ts[3].fx_rate_at_close = None;
        let rows: Vec<TradeRow> = ts.iter().map(row).collect();
        for by in [
            GroupBy::Strategy,
            GroupBy::Stock,
            GroupBy::Regime,
            GroupBy::Weekday,
            GroupBy::Overnight,
        ] {
            let (total, groups, daily) = review(&rows, by);
            assert_eq!(total.totals, totals(&rows), "{by:?}");
            let sum = |f: fn(&Totals) -> Decimal| {
                groups.iter().map(|g| f(&g.stats.totals)).sum::<Decimal>()
            };
            assert_eq!(sum(|t| t.net_cad), total.totals.net_cad, "{by:?}");
            assert_eq!(sum(|t| t.fees_cad), total.totals.fees_cad, "{by:?}");
            assert_eq!(
                groups.iter().map(|g| g.stats.totals.trades).sum::<u32>(),
                4,
                "{by:?}"
            );
            assert_eq!(
                daily.iter().map(|d| d.net_cad).sum::<Decimal>(),
                total.totals.net_cad
            );
            assert_eq!(daily.iter().map(|d| d.trades).sum::<u32>(), 4);
        }
        let (_, groups, daily) = review(&rows, GroupBy::Strategy);
        let labels: Vec<_> = groups
            .iter()
            .map(|g| (g.label.as_str(), g.filter.as_deref()))
            .collect();
        assert_eq!(
            labels,
            [
                ("ORB v1", Some("ORB")),
                ("ORB v2", Some("ORB")),
                ("No strategy", None)
            ]
        );
        // 04:30 UTC on the 24th is 23:30 on the 23rd in New York
        let days: Vec<_> = daily
            .iter()
            .map(|d| (d.date.to_string(), d.trades))
            .collect();
        assert_eq!(
            days,
            [
                ("2026-11-23".into(), 2),
                ("2026-11-24".into(), 1),
                ("2026-11-25".into(), 1)
            ]
        );
        let (_, groups, _) = review(&rows, GroupBy::Weekday);
        let labels: Vec<_> = groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Entered on Monday",
                "Entered on Tuesday",
                "Entered on Wednesday"
            ]
        );
        let (_, groups, _) = review(&rows, GroupBy::Overnight);
        let labels: Vec<_> = groups
            .iter()
            .map(|g| (g.label.as_str(), g.stats.totals.trades))
            .collect();
        assert_eq!(labels, [("Intraday", 3), ("Held overnight", 1)]);
        let (_, groups, _) = review(&rows, GroupBy::Regime);
        let labels: Vec<_> = groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(labels, ["RANGE", "Not recorded"]);
    }

    #[test]
    fn the_csv_quotes_what_it_must_and_defuses_formulas() {
        let mut t = trade(1, "2026-11-27T15:00:00Z", Some("-11.2"));
        t.account_name = "=HYPERLINK(\"x\")".into();
        t.exit_note = Some("stop hit, then \"gap\"\nnext line".into());
        t.bot_name = Some("@bot".into());
        let out = csv(Env::Virtual, &[row(&t)]);
        assert!(out.starts_with('\u{feff}'));
        let lines: Vec<&str> = out.trim_start_matches('\u{feff}').split("\r\n").collect();
        assert_eq!(lines[0], CSV_COLUMNS.join(","));
        assert!(
            lines[1].contains(",\"'=HYPERLINK(\"\"x\"\")\",'@bot,AAPL,"),
            "{}",
            lines[1]
        );
        assert!(
            lines[1].contains(",-11.20,"),
            "a negative amount stays a number: {}",
            lines[1]
        );
        assert!(
            lines[1].ends_with("\"stop hit, then \"\"gap\"\"\nnext line\",yes"),
            "{}",
            lines[1]
        );
        assert_eq!(lines.last(), Some(&""), "ends with CRLF");
    }
}
