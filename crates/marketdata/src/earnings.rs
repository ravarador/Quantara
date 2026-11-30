//! The earnings calendar at 8:00 ET (Doc 8, 8.11; Stage 5, B52): one request a trading day for Alpha Vantage's
//! 3-month EARNINGS_CALENDAR, filtered to the stocks we know and kept in `ref.EarningsEvent` with timing UNKNOWN.
//!
//! * The CSV has symbol, name, reportDate, fiscalDateEnding, estimate and currency, and no time of day.
//! * Alpha Vantage answers a refused or rate-limited request with a JSON note and HTTP 200, so anything that isn't
//!   the calendar's header is a failed fetch, never an empty calendar that would look like "no earnings".
//! * A failed fetch is recorded; when fetches have failed on two days running, you get an alert, because a held stock
//!   then has dates that may be stale (8.11's fallback: enter them by hand).

use calendar::earnings::{Release, Source, Timing};
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::America::New_York;
use ports::EarningsSource;
use std::collections::{BTreeSet, HashMap};
use std::future::Future;

/// The calendar's header, as Alpha Vantage sends it.
pub const HEADER: [&str; 6] = [
    "symbol",
    "name",
    "reportDate",
    "fiscalDateEnding",
    "estimate",
    "currency",
];

/// One row of the calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub symbol: String,
    pub report_date: NaiveDate,
}

/// One CSV line's fields, with double quotes around a field that has a comma, and `""` for a quote inside one.
fn fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, quoted) {
            ('"', true) if chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            ('"', _) => quoted = !quoted,
            (',', false) => out.push(std::mem::take(&mut cur)),
            (c, _) => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// The calendar's rows. Anything but the calendar (Alpha Vantage's notes on a bad key or the daily limit) is an
/// error with the start of what came, so you can see why; a row with a date that isn't one is skipped.
pub fn parse(csv: &str) -> Result<Vec<Row>, String> {
    let text = csv.trim_start_matches('\u{feff}');
    let mut lines = text.lines().map(|l| l.trim_end_matches('\r'));
    let head = lines.next().unwrap_or_default();
    let cols = fields(head);
    if cols.len() < 3 || cols[0] != HEADER[0] || cols[2] != HEADER[2] {
        let start: String = text.chars().take(200).collect();
        return Err(format!("not the earnings calendar: {}", start.trim()));
    }
    let mut out = Vec::new();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let f = fields(line);
        let (Some(symbol), Some(date)) = (f.first(), f.get(2)) else {
            continue;
        };
        let Ok(report_date) = NaiveDate::parse_from_str(date.trim(), "%Y-%m-%d") else {
            continue;
        };
        let symbol = symbol.trim().to_ascii_uppercase();
        if symbol.is_empty() {
            continue;
        }
        out.push(Row {
            symbol,
            report_date,
        });
    }
    Ok(out)
}

/// The rows for stocks we know, as (instrument, date), each once. A symbol with two US listings gets both.
pub fn filtered(rows: &[Row], known: &[(String, u128)]) -> Vec<(u128, NaiveDate)> {
    let mut by_symbol: HashMap<&str, Vec<u128>> = HashMap::new();
    for (s, id) in known {
        by_symbol.entry(s.as_str()).or_default().push(*id);
    }
    let mut out = BTreeSet::new();
    for r in rows {
        for id in by_symbol.get(r.symbol.as_str()).into_iter().flatten() {
            out.insert((*id, r.report_date));
        }
    }
    out.into_iter().collect()
}

/// Whether fetches have failed on two New York days running, with no fetch that worked since: `fetches` newest
/// first.
pub fn alert_due(fetches: &[(DateTime<Utc>, bool)]) -> bool {
    let mut days = BTreeSet::new();
    for (at, ok) in fetches {
        if *ok {
            break;
        }
        days.insert(at.with_timezone(&New_York).date_naive());
    }
    days.len() >= 2
}

/// `store`'s dates as the calendar crate's releases, per instrument. A row with a source or timing the rules
/// don't know (a withdrawn date) is left out.
pub fn releases_of(rows: &[store::earnings::Earnings]) -> HashMap<u128, Vec<Release>> {
    let mut out: HashMap<u128, Vec<Release>> = HashMap::new();
    for r in rows {
        let (Some(timing), Some(source)) = (Timing::from_db(&r.timing), Source::from_db(&r.source))
        else {
            continue;
        };
        out.entry(r.instrument.instrument_id)
            .or_default()
            .push(Release {
                date: r.date,
                timing,
                source,
            });
    }
    out
}

/// The earnings job's side of the database.
pub trait EarningsStore: Send + Sync {
    /// Every active US-dollar stock, by symbol.
    fn known(&self) -> impl Future<Output = Result<Vec<(String, u128)>, String>> + Send;
    /// Keeps one fetch's rows; (seen, new).
    fn keep(
        &self,
        rows: &[(u128, NaiveDate)],
    ) -> impl Future<Output = Result<(u64, u64), String>> + Send;
    fn failed(&self, why: &str) -> impl Future<Output = Result<(), String>> + Send;
    /// The latest fetches, newest first.
    fn fetches(&self) -> impl Future<Output = Result<Vec<(DateTime<Utc>, bool)>, String>> + Send;
}

/// What a fetch did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fetched {
    /// Rows in the calendar, and how many were for stocks we know.
    pub rows: usize,
    pub kept: u64,
    pub new: u64,
    pub error: Option<String>,
    /// Fetches have failed on two days running: alert.
    pub alert: bool,
}

/// The 8:00 fetch.
pub async fn fetch<S: EarningsStore, E: EarningsSource>(store: &S, source: &E) -> Fetched {
    let mut out = Fetched::default();
    let result = async {
        let csv = source.calendar().await.map_err(|e| e.0)?;
        let rows = parse(&csv)?;
        let known = store.known().await?;
        let keep = filtered(&rows, &known);
        let (seen, new) = store.keep(&keep).await?;
        Ok::<_, String>((rows.len(), seen, new))
    }
    .await;
    match result {
        Ok((rows, seen, new)) => {
            out.rows = rows;
            out.kept = seen;
            out.new = new;
        }
        Err(e) => {
            if let Err(db) = store.failed(&e).await {
                out.error = Some(format!("{e}; recording it failed too: {db}"));
            } else {
                out.error = Some(e);
            }
            out.alert = match store.fetches().await {
                Ok(f) => alert_due(&f),
                // Can't tell: say so, as a held stock may have stale dates.
                Err(_) => true,
            };
        }
    }
    out
}

impl EarningsStore for crate::sink::StoreScan {
    async fn known(&self) -> Result<Vec<(String, u128)>, String> {
        let mut c = self.pooled().await?;
        store::earnings::known_symbols(&mut c)
            .await
            .map_err(|e| e.to_string())
    }

    async fn keep(&self, rows: &[(u128, NaiveDate)]) -> Result<(u64, u64), String> {
        let mut c = self.pooled().await?;
        let rows: Vec<store::earnings::FeedRow> = rows
            .iter()
            .map(|(i, d)| store::earnings::FeedRow {
                instrument_id: *i,
                date: *d,
            })
            .collect();
        let s = store::earnings::store_feed(&mut c, &rows)
            .await
            .map_err(|e| e.to_string())?;
        Ok((s.seen, s.new))
    }

    async fn failed(&self, why: &str) -> Result<(), String> {
        let mut c = self.pooled().await?;
        store::earnings::fetch_failed(&mut c, why)
            .await
            .map_err(|e| e.to_string())
    }

    async fn fetches(&self) -> Result<Vec<(DateTime<Utc>, bool)>, String> {
        let mut c = self.pooled().await?;
        store::earnings::fetches(&mut c, 10)
            .await
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    const CSV: &str = "symbol,name,reportDate,fiscalDateEnding,estimate,currency\r\n\
AAPL,Apple Inc,2027-01-28,2026-12-31,2.35,USD\r\n\
BRK-B,\"Berkshire Hathaway, Inc. \"\"B\"\"\",2027-02-21,2026-12-31,,USD\r\n\
msft,Microsoft Corp,2027-01-26,2026-12-31,3.1,USD\r\n\
BAD,No date,soon,2026-12-31,,USD\r\n\
\r\n";

    #[test]
    fn the_calendar_s_rows_with_quoted_names() {
        let rows = parse(CSV).unwrap();
        let got: Vec<_> = rows
            .iter()
            .map(|r| (r.symbol.as_str(), r.report_date.to_string()))
            .collect();
        assert_eq!(
            got,
            [
                ("AAPL", "2027-01-28".to_string()),
                ("BRK-B", "2027-02-21".to_string()),
                ("MSFT", "2027-01-26".to_string()),
            ]
        );
        assert_eq!(fields("a,\"b, \"\"c\"\"\",d"), ["a", "b, \"c\"", "d"]);
    }

    #[test]
    fn a_note_instead_of_the_calendar_is_a_failure() {
        let note = "{\n \"Information\": \"Thank you for using Alpha Vantage! Our standard API rate limit is 25 requests per day.\"\n}";
        let e = parse(note).unwrap_err();
        assert!(e.contains("rate limit"), "{e}");
        assert!(
            parse("").is_err(),
            "an empty answer isn't an empty calendar"
        );
        assert!(
            parse("symbol,name,reportDate\n").unwrap().is_empty(),
            "just the header is"
        );
        assert!(
            parse("\u{feff}symbol,name,reportDate,x\nAAPL,A,2027-01-28,x")
                .unwrap()
                .len()
                == 1
        );
    }

    #[test]
    fn only_stocks_we_know_each_date_once() {
        let rows = parse(CSV).unwrap();
        let known = vec![
            ("AAPL".to_string(), 1),
            ("MSFT".to_string(), 2),
            ("MSFT".to_string(), 3),
        ];
        let mut doubled = rows.clone();
        doubled.push(rows[0].clone());
        let f = filtered(&doubled, &known);
        let d = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        assert_eq!(
            f,
            vec![
                (1, d("2027-01-28")),
                (2, d("2027-01-26")),
                (3, d("2027-01-26"))
            ]
        );
    }

    #[test]
    fn an_alert_after_failures_on_two_days_running() {
        let at = |d: u32, h: u32| Utc.with_ymd_and_hms(2026, 12, d, h, 0, 0).unwrap();
        // 13:00 UTC is 8:00 in New York.
        assert!(!alert_due(&[(at(1, 13), false)]), "one day");
        assert!(
            !alert_due(&[(at(1, 14), false), (at(1, 13), false)]),
            "twice the same day"
        );
        assert!(alert_due(&[(at(2, 13), false), (at(1, 13), false)]));
        assert!(
            !alert_due(&[(at(2, 13), false), (at(1, 14), true), (at(1, 13), false)]),
            "it worked in between"
        );
        assert!(!alert_due(&[(at(2, 13), true), (at(1, 13), false)]));
        // 03:00 UTC on the 2nd is still the 1st in New York.
        assert!(!alert_due(&[(at(2, 3), false), (at(1, 13), false)]));
        assert!(!alert_due(&[]));
    }
}
