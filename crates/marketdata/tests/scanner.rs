//! The 8:30 scanner list (B52; UNI-4): the metrics from daily bars worked by hand, each filter and its reason, the
//! ranking, the cap on the list, and a whole morning's run on a scripted IBKR scanner, scripted daily bars and a
//! store in memory, in which nothing is ever approved.

use calendar::Calendar;
use calendar::earnings::{Release, Source, Timing};
use chrono::{Duration, NaiveDate};
use domain::Symbol;
use marketdata::scanner::{self, Candidate, Metrics, Pick, ScanStore, Settings};
use ports::{DailyBar, DailyHistory, FeedError, ScanHit, ScanRequest, ScannerSource};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn date(s: &str) -> NaiveDate {
    s.parse().unwrap()
}

fn sym(s: &str) -> Symbol {
    Symbol::new(s).unwrap()
}

/// `n` daily bars ending the day before `today`, each closing at `close`, with a range of `range` around it and
/// `volume` shares.
fn bars(n: usize, close: &str, range: &str, volume: &str) -> Vec<DailyBar> {
    let (c, r) = (d(close), d(range));
    let end = date("2026-11-30");
    (0..n)
        .map(|i| DailyBar {
            date: end - Duration::days((n - 1 - i) as i64),
            open: c,
            high: c + r / Decimal::TWO,
            low: c - r / Decimal::TWO,
            close: c,
            volume: d(volume),
        })
        .collect()
}

#[test]
fn metrics_worked_by_hand() {
    // 20 flat sessions at 100 with a range of 3: the true range is 3 every day, so the ATR is 3% of the price.
    let mut b = bars(20, "100", "3", "1000000");
    // The last session closes at 102, inside a 101 to 104 day: its true range is 104 - 100 = 4.
    let last = b.last_mut().unwrap();
    (last.open, last.high, last.low, last.close) = (d("101"), d("104"), d("101"), d("102"));
    let m = scanner::metrics(&b).unwrap();
    assert_eq!(m.last_close, d("102"));
    assert_eq!(m.change_pct, d("2.00"));
    // 13 ranges of 3 and one of 4 over 14 days: 43 / 14 = 3.0714..., as a percent of 102.
    assert_eq!(m.atr_pct, d("3.01"));
    // 19 days of 100 x 1,000,000 and one of 102 x 1,000,000, over 20.
    assert_eq!(m.avg_dollar_volume_usd, d("100100000"));
    assert_eq!(m.avg_volume, d("1000000"));
    assert_eq!((m.sessions, m.last_session), (20, date("2026-11-30")));
    // A gap counts in the true range: a close of 100 then a day from 110 to 111 is a range of 11.
    let mut g = bars(15, "100", "2", "1000");
    let last = g.last_mut().unwrap();
    (last.open, last.high, last.low, last.close) = (d("110"), d("111"), d("110"), d("110"));
    let m = scanner::metrics(&g).unwrap();
    // 13 ranges of 2 and one of 11 over 14, as a percent of 110: 37 / 14 / 110.
    assert_eq!(m.atr_pct, d("2.40"));
    assert!(
        scanner::metrics(&bars(14, "100", "2", "1000")).is_none(),
        "fewer than 15 sessions"
    );
}

fn candidate(
    s: &str,
    hits: &[(&str, u32)],
    m: Result<Metrics, String>,
    earn: Option<u32>,
) -> Candidate {
    Candidate {
        symbol: sym(s),
        instrument_id: s.bytes().fold(0u128, |a, b| a * 256 + b as u128),
        hits: hits.iter().map(|(c, r)| (c.to_string(), *r)).collect(),
        metrics: m,
        earn_days: earn,
    }
}

fn m(close: &str, atr: &str, dollars: &str) -> Metrics {
    Metrics {
        last_close: d(close),
        change_pct: d("1.50"),
        atr_pct: d(atr),
        avg_dollar_volume_usd: d(dollars),
        avg_volume: d("1000000"),
        sessions: 20,
        last_session: date("2026-11-30"),
    }
}

#[test]
fn each_filter_says_why_it_left_a_stock_out() {
    let s = Settings::default();
    let why = |c: Candidate| scanner::dropped(&c, &s);
    let ok = m("100", "3", "50000000");
    assert_eq!(
        why(candidate(
            "A",
            &[("HOT_BY_VOLUME", 0)],
            Ok(ok.clone()),
            Some(10)
        )),
        None
    );
    assert_eq!(
        why(candidate(
            "A",
            &[("HOT_BY_VOLUME", 0)],
            Ok(m("4.99", "3", "50000000")),
            None
        ))
        .unwrap(),
        "closed at USD 4.99, below USD 5"
    );
    assert_eq!(
        why(candidate("A", &[], Ok(m("5", "3", "50000000")), None)),
        None,
        "USD 5 itself is in"
    );
    assert_eq!(
        why(candidate("A", &[], Ok(m("500.01", "3", "50000000")), None)).unwrap(),
        "closed at USD 500.01, above USD 500"
    );
    assert_eq!(
        why(candidate("A", &[], Ok(m("100", "3", "19999999")), None)).unwrap(),
        "trades USD 20M a day, under USD 20M"
    );
    assert_eq!(
        why(candidate("A", &[], Ok(m("100", "3", "20000000")), None)),
        None
    );
    assert_eq!(
        why(candidate("A", &[], Ok(m("100", "1.49", "50000000")), None)).unwrap(),
        "moves 1.49% a day (ATR), under 1.5%"
    );
    assert_eq!(
        why(candidate("A", &[], Ok(m("100", "10.01", "50000000")), None)).unwrap(),
        "moves 10.01% a day (ATR), over 10%"
    );
    assert_eq!(
        why(candidate("A", &[], Ok(ok.clone()), Some(0))).unwrap(),
        "reports earnings today"
    );
    assert_eq!(
        why(candidate("A", &[], Ok(ok.clone()), Some(2))).unwrap(),
        "reports earnings in 2 trading days"
    );
    assert_eq!(why(candidate("A", &[], Ok(ok.clone()), Some(3))), None);
    assert_eq!(
        why(candidate("A", &[], Ok(ok), None)),
        None,
        "an unknown date doesn't drop it"
    );
    assert_eq!(
        why(candidate("A", &[], Err("no daily bars".into()), None)).unwrap(),
        "no daily bars"
    );
}

#[test]
fn the_list_ranks_by_scans_then_rank_then_dollar_volume_and_stops_at_the_cap() {
    let ok = |dollars: &str| Ok(m("100", "3", dollars));
    let cands = vec![
        candidate("LOW", &[("HOT_BY_VOLUME", 9)], ok("90000000"), None),
        candidate(
            "BOTH",
            &[("HOT_BY_VOLUME", 20), ("TOP_PERC_GAIN", 30)],
            ok("30000000"),
            None,
        ),
        candidate("TOP", &[("TOP_PERC_GAIN", 0)], ok("40000000"), None),
        candidate("TIE1", &[("MOST_ACTIVE", 5)], ok("50000000"), None),
        candidate("TIE2", &[("MOST_ACTIVE", 5)], ok("60000000"), None),
        candidate(
            "CHEAP",
            &[("HOT_BY_VOLUME", 1)],
            Ok(m("2", "3", "90000000")),
            None,
        ),
        candidate("MINE", &[("HOT_BY_VOLUME", 0)], ok("90000000"), None),
        candidate("OTHER", &[("TOP_TRADE_COUNT", 0)], ok("90000000"), None),
    ];
    let s = Settings::default();
    let taken: BTreeSet<String> = ["MINE".to_string()].into();
    let (picks, left) = scanner::plan(&cands, &s, &taken);
    let order: Vec<_> = picks.iter().map(|p| (p.symbol.as_str(), p.rank)).collect();
    assert_eq!(
        order,
        [
            ("BOTH", 1),
            ("TOP", 2),
            ("TIE2", 3),
            ("TIE1", 4),
            ("LOW", 5)
        ],
        "two scans first; then IBKR's rank; then more traded; never one you have; never another environment's scan"
    );
    assert_eq!(
        left,
        vec![(sym("CHEAP"), "closed at USD 2, below USD 5".to_string())]
    );
    assert_eq!(
        picks[0].scan_code, "HOT_BY_VOLUME",
        "the scan it ranked best in"
    );
    assert!(
        picks[0].reason.starts_with("HOT_BY_VOLUME #21, TOP_PERC_GAIN #31; closed USD 100 (+1.50%); ATR 3% of price; USD 30M traded a day; no earnings date known"),
        "{}",
        picks[0].reason
    );
    let j: serde_json::Value = serde_json::from_str(&picks[0].metrics_json).unwrap();
    assert_eq!(j["lastClose"], "100");
    assert_eq!(j["earnDays"], -1);
    assert_eq!(j["scans"][1]["code"], "TOP_PERC_GAIN");
    assert_eq!(j["scans"][1]["rank"], 31);
    // The cap on the list.
    let small = Settings {
        max_suggestions: 2,
        ..Settings::default()
    };
    assert_eq!(scanner::plan(&cands, &small, &taken).0.len(), 2);
    // An environment that runs one scan only sees what that scan found.
    let one = Settings {
        scan_codes: vec!["MOST_ACTIVE".into()],
        ..Settings::default()
    };
    let (p, _) = scanner::plan(&cands, &one, &BTreeSet::new());
    assert_eq!(
        p.iter().map(|p| p.symbol.as_str()).collect::<Vec<_>>(),
        ["TIE2", "TIE1"]
    );
}

#[test]
fn settings_default_check_and_read() {
    let s = Settings::default();
    assert!(s.problems().is_empty());
    assert_eq!(s.max_suggestions, 45, "UNI-5's 45");
    assert_eq!(Settings::from_json(None).unwrap(), s);
    let some = Settings::from_json(Some(r#"{"minPriceUsd":"7","maxSuggestions":20}"#)).unwrap();
    assert_eq!((some.min_price_usd, some.max_suggestions), (d("7"), 20));
    assert_eq!(some.scan_codes, s.scan_codes, "the rest are defaults");
    assert!(
        Settings::from_json(Some(r#"{"minPrice":"7"}"#)).is_err(),
        "an unknown field"
    );
    let bad = Settings {
        scan_codes: vec!["hot".into(), "HOT".into(), "HOT".into()],
        location: "stk us".into(),
        min_price_usd: d("0"),
        max_price_usd: d("0"),
        min_avg_dollar_volume_usd: d("-1"),
        min_atr_pct: d("-1"),
        max_atr_pct: d("101"),
        skip_earnings_within_days: 11,
        max_suggestions: 88,
        ai_picks: true,
        ai_max_picks: 0,
    };
    let fields: Vec<&str> = bad.problems().iter().map(|(f, _)| *f).collect();
    assert_eq!(
        fields,
        [
            "scanCodes",
            "scanCodes",
            "location",
            "minPriceUsd",
            "maxPriceUsd",
            "minAvgDollarVolumeUsd",
            "minAtrPct",
            "maxAtrPct",
            "skipEarningsWithinDays",
            "maxSuggestions",
            "aiMaxPicks"
        ]
    );
    assert!(
        Settings {
            scan_codes: vec![],
            ..Settings::default()
        }
        .problems()
        .len()
            == 1
    );
}

#[test]
fn each_scan_runs_once_with_the_loosest_prices() {
    let a = Settings::default();
    let b = Settings {
        scan_codes: vec!["TOP_PERC_GAIN".into(), "HIGH_OPEN_GAP".into()],
        min_price_usd: d("2"),
        max_price_usd: d("1000"),
        ..Settings::default()
    };
    let r = scanner::requests(&[&a, &b]);
    let codes: Vec<_> = r.iter().map(|x| x.scan_code.as_str()).collect();
    assert_eq!(
        codes,
        [
            "HOT_BY_VOLUME",
            "TOP_PERC_GAIN",
            "MOST_ACTIVE",
            "HIGH_OPEN_GAP"
        ]
    );
    assert_eq!(
        (r[0].above_price, r[0].below_price),
        (Some(d("5")), Some(d("500")))
    );
    assert_eq!(
        (r[1].above_price, r[1].below_price),
        (Some(d("2")), Some(d("1000")))
    );
    assert!(
        r.iter()
            .all(|x| x.location == "STK.US.MAJOR" && x.rows == 50)
    );
}

// ---- A morning's run ----------------------------------------------------------------------------------------------

#[derive(Default)]
struct Memory {
    settings: HashMap<&'static str, String>,
    bots: HashMap<&'static str, Vec<u128>>,
    approved: Vec<(u128, String)>,
    instruments: BTreeMap<String, u128>,
    daily: HashMap<u128, Vec<DailyBar>>,
    releases: HashMap<u128, Vec<Release>>,
    /// (env, bot, day, symbol id) -> pick
    suggestions: BTreeMap<(&'static str, u128, NaiveDate, u128), Pick>,
    expired: u64,
}

#[derive(Default)]
struct Store(Mutex<Memory>);

impl ScanStore for Store {
    async fn expire(&self) -> Result<u64, String> {
        Ok(self.0.lock().unwrap().expired)
    }
    async fn settings(&self, env: &'static str) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap().settings.get(env).cloned())
    }
    async fn context(
        &self,
        env: &'static str,
        day: NaiveDate,
    ) -> Result<(Vec<u128>, Vec<(u128, String)>), String> {
        let m = self.0.lock().unwrap();
        let bots = m.bots.get(env).cloned().unwrap_or_default();
        let mut taken = m.approved.clone();
        for (e, bot, d, inst) in m.suggestions.keys() {
            if *e == env && *d == day {
                let s = m
                    .instruments
                    .iter()
                    .find(|(_, i)| *i == inst)
                    .unwrap()
                    .0
                    .clone();
                taken.push((*bot, s));
            }
        }
        Ok((bots, taken))
    }
    async fn instruments(&self, hits: &[ScanHit]) -> Result<Vec<u128>, String> {
        let mut m = self.0.lock().unwrap();
        let next = m.instruments.len() as u128 + 1;
        Ok(hits
            .iter()
            .enumerate()
            .map(|(i, h)| {
                *m.instruments
                    .entry(h.symbol.as_str().to_string())
                    .or_insert(next + i as u128)
            })
            .collect())
    }
    async fn keep_daily(&self, instrument: u128, bars: &[DailyBar]) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .daily
            .insert(instrument, bars.to_vec());
        Ok(())
    }
    async fn releases(
        &self,
        instruments: &[u128],
        _from: NaiveDate,
    ) -> Result<HashMap<u128, Vec<Release>>, String> {
        let m = self.0.lock().unwrap();
        Ok(instruments
            .iter()
            .filter_map(|i| m.releases.get(i).map(|r| (*i, r.clone())))
            .collect())
    }
    async fn write(
        &self,
        env: &'static str,
        bot: u128,
        day: NaiveDate,
        picks: &[Pick],
    ) -> Result<u64, String> {
        let mut m = self.0.lock().unwrap();
        let mut n = 0;
        for p in picks {
            if m.suggestions
                .insert((env, bot, day, p.instrument_id), p.clone())
                .is_none()
            {
                n += 1;
            }
        }
        Ok(n)
    }
}

/// A scripted IBKR scanner: the rows for each scan code, or an error.
struct Scans(
    HashMap<String, Result<Vec<&'static str>, String>>,
    Mutex<Vec<ScanRequest>>,
);

impl ScannerSource for Scans {
    async fn scan(&self, r: &ScanRequest) -> Result<Vec<ScanHit>, FeedError> {
        self.1.lock().unwrap().push(r.clone());
        match self.0.get(&r.scan_code) {
            Some(Ok(rows)) => Ok(rows
                .iter()
                .enumerate()
                .map(|(i, s)| ScanHit {
                    scan_code: r.scan_code.clone(),
                    rank: i as u32,
                    symbol: sym(s),
                    primary_exchange: "NASDAQ".into(),
                    currency: "USD".into(),
                    con_id: None,
                })
                .collect()),
            Some(Err(e)) => Err(FeedError(e.clone())),
            None => Ok(Vec::new()),
        }
    }
}

struct History(HashMap<String, Vec<DailyBar>>);

impl DailyHistory for History {
    async fn daily_bars(&self, s: &Symbol, sessions: u32) -> Result<Vec<DailyBar>, FeedError> {
        assert_eq!(sessions, 21);
        self.0
            .get(s.as_str())
            .cloned()
            .ok_or_else(|| FeedError(format!("no history for {s}")))
    }
}

#[tokio::test]
async fn a_morning_writes_each_bot_its_list_and_approves_nothing() {
    let today = date("2026-12-01");
    let store = Store::default();
    {
        let mut m = store.0.lock().unwrap();
        m.bots.insert("VIRTUAL", vec![1, 2]);
        m.bots.insert("PAPER", vec![]);
        m.bots.insert("LIVE", vec![9]);
        // Live looks only at stocks of USD 50 and up.
        m.settings.insert("LIVE", r#"{"minPriceUsd":"50"}"#.into());
        // Bot 2 already has AAPL standing.
        m.approved.push((2, "AAPL".into()));
        m.expired = 3;
    }
    let mut scans = HashMap::new();
    scans.insert(
        "HOT_BY_VOLUME".to_string(),
        Ok(vec!["AAPL", "PENNY", "NODATA", "SOON"]),
    );
    scans.insert("TOP_PERC_GAIN".to_string(), Ok(vec!["MID", "AAPL"]));
    scans.insert(
        "MOST_ACTIVE".to_string(),
        Err("Gateway: scanner subscription refused".to_string()),
    );
    let source = Scans(scans, Mutex::new(Vec::new()));
    let mut h = HashMap::new();
    h.insert("AAPL".to_string(), bars(21, "230", "6", "50000000"));
    h.insert("PENNY".to_string(), bars(21, "3", "0.2", "90000000"));
    h.insert("SOON".to_string(), bars(21, "120", "4", "5000000"));
    h.insert("MID".to_string(), bars(21, "40", "1.2", "2000000"));
    let history = History(h);
    // SOON reports tomorrow.
    store
        .0
        .lock()
        .unwrap()
        .instruments
        .insert("SOON".into(), 100);
    store.0.lock().unwrap().releases.insert(
        100,
        vec![Release {
            date: date("2026-12-02"),
            timing: Timing::Unknown,
            source: Source::AlphaVantage,
        }],
    );
    let cal = Calendar::nyse();

    let r = scanner::run(&store, &source, &history, &cal, today).await;
    assert_eq!(r.expired, 3);
    assert_eq!(r.found, 5);
    assert_eq!(r.failed_scans.len(), 1);
    assert_eq!(r.failed_scans[0].0, "MOST_ACTIVE");
    assert!(!r.no_list());
    // Bot 1 gets AAPL (two scans) and MID; bot 2 only MID; Live only AAPL (MID is under USD 50).
    {
        let m = store.0.lock().unwrap();
        let list = |env: &str, bot: u128| -> Vec<(String, i32)> {
            let mut v: Vec<_> = m
                .suggestions
                .iter()
                .filter(|((e, b, d, _), _)| *e == env && *b == bot && *d == today)
                .map(|(_, p)| (p.symbol.as_str().to_string(), p.rank))
                .collect();
            v.sort_by_key(|x| x.1);
            v
        };
        assert_eq!(
            list("VIRTUAL", 1),
            [("AAPL".to_string(), 1), ("MID".to_string(), 2)]
        );
        assert_eq!(list("VIRTUAL", 2), [("MID".to_string(), 1)]);
        assert_eq!(list("LIVE", 9), [("AAPL".to_string(), 1)]);
        assert_eq!(r.written[&("VIRTUAL", 1)], 2);
        assert_eq!(
            r.written.get(&("PAPER", 0)),
            None,
            "no bot in Paper, no list"
        );
        let why: BTreeMap<String, String> = r.dropped["VIRTUAL"]
            .iter()
            .map(|(s, w)| (s.as_str().to_string(), w.clone()))
            .collect();
        assert_eq!(why["PENNY"], "closed at USD 3, below USD 5");
        assert_eq!(why["NODATA"], "no daily bars: no history for NODATA");
        assert_eq!(why["SOON"], "reports earnings on the next trading day");
        assert_eq!(
            m.daily[&m.instruments["AAPL"]].len(),
            21,
            "the daily bars are kept for the chart"
        );
        // Each scan once, with the loosest price any environment uses.
        let sent = source.1.lock().unwrap().clone();
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[0].above_price, Some(d("5")));
    }

    // Run again the same morning: nothing new, nothing twice.
    let again = scanner::run(&store, &source, &history, &cal, today).await;
    assert_eq!(again.written.values().sum::<u64>(), 0);
    assert_eq!(store.0.lock().unwrap().suggestions.len(), 4);
    assert!(
        r.summary()
            .contains("5 stocks found, 4 suggestions written; scans failed: MOST_ACTIVE"),
        "{}",
        r.summary()
    );
}

#[tokio::test]
async fn no_scan_at_all_is_no_list_and_bad_settings_are_reported() {
    let store = Store::default();
    store.0.lock().unwrap().bots.insert("VIRTUAL", vec![1]);
    store.0.lock().unwrap().bots.insert("PAPER", vec![2]);
    store
        .0
        .lock()
        .unwrap()
        .settings
        .insert("PAPER", r#"{"maxSuggestions":0}"#.into());
    let mut scans = HashMap::new();
    for c in ["HOT_BY_VOLUME", "TOP_PERC_GAIN", "MOST_ACTIVE"] {
        scans.insert(c.to_string(), Err("not connected".to_string()));
    }
    let r = scanner::run(
        &store,
        &Scans(scans, Mutex::new(Vec::new())),
        &History(HashMap::new()),
        &Calendar::nyse(),
        date("2026-12-01"),
    )
    .await;
    assert!(r.no_list());
    assert_eq!(r.failed_scans.len(), 3);
    assert!(
        r.errors
            .iter()
            .any(|e| e.starts_with("PAPER: the scanner settings are wrong")),
        "{:?}",
        r.errors
    );
    assert!(store.0.lock().unwrap().suggestions.is_empty());
}
