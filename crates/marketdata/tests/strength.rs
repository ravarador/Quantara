//! The wide search before the 8:30 list: the ranking worked by hand, the scans on a made-up market of 1,800 stocks
//! whose most traded ones must all be found, a Gateway that refuses, ignores or stops answering, the deadline, and the
//! suggestions, which go only to the environment whose AI may choose the strategy.

mod standin;

use calendar::Calendar;
use calendar::earnings::{Release, Source, Timing};
use chrono::Duration as Days;
use domain::Symbol;
use marketdata::strength::{self, Ranked, Stock};
use ports::{DailyBar, DailyHistory, FeedError, ScanHit, ScanRequest, ScannerSource};
use rust_decimal::Decimal;
use standin::{Store, d, date, sym};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::Duration;
use tokio::time::Instant;

/// The session before Tuesday 1 December 2026.
const LAST: &str = "2026-11-30";

fn listing(s: &str) -> ScanHit {
    ScanHit {
        scan_code: "MOST_ACTIVE".into(),
        rank: 0,
        symbol: sym(s),
        primary_exchange: "NASDAQ".into(),
        currency: "USD".into(),
        con_id: None,
    }
}

/// A daily bar for each close, the last on [`LAST`], each `range` wide around its close.
fn bars(closes: &[Decimal], range: Decimal, volume: Decimal) -> Vec<DailyBar> {
    let first = date(LAST) - Days::days(closes.len() as i64 - 1);
    (closes.iter().zip(first.iter_days()))
        .map(|(close, date)| DailyBar {
            date,
            open: *close,
            high: close + range / Decimal::TWO,
            low: close - range / Decimal::TWO,
            close: *close,
            volume,
        })
        .collect()
}

/// `n` closes at `close`, but the first at `first`.
fn flat(n: usize, first: &str, close: &str) -> Vec<Decimal> {
    let mut c = vec![d(close); n];
    c[0] = d(first);
    c
}

// ---- One stock, and its place -------------------------------------------------------------------------------------

#[test]
fn a_gain_is_over_126_sessions_and_only_a_stock_like_the_tested_ones_is_ranked() {
    let of = |closes: &[Decimal], range: &str, volume: &str| {
        strength::measure(
            listing("ABC"),
            bars(closes, d(range), d(volume)),
            date(LAST),
        )
    };
    // 80 on the first of 127 closes and 100 on the last: +25%.
    let s = of(&flat(127, "80", "100"), "3", "1000000").unwrap();
    assert_eq!(s.gain_pct, d("25"));
    assert_eq!(s.metrics.avg_dollar_volume_usd, d("100000000"));
    // With one more bar before them the first of the 127 still counts, not the first there is.
    let mut longer = vec![d("50")];
    longer.extend(flat(127, "80", "100"));
    assert_eq!(of(&longer, "3", "1000000").unwrap().gain_pct, d("25"));
    assert_eq!(
        of(&flat(126, "80", "100"), "3", "1000000"),
        Err("have less than six months of history")
    );
    let old = bars(&flat(127, "80", "100"), d("3"), d("1000000"));
    assert_eq!(
        strength::measure(listing("ABC"), old, date("2026-12-01")),
        Err("have no bar for the last session"),
        "halted, or IBKR is a day behind"
    );
    // The edges of the limits, each on both sides: USD 5, USD 20 million a day, an ATR of 1.5% and of 10%.
    let why = |close: &str, range: &str, volume: &str| {
        of(&flat(127, close, close), range, volume).map(|_| ())
    };
    assert_eq!(why("5", "0.1", "9000000"), Ok(()));
    assert_eq!(why("4.99", "0.1", "9000000"), Err("cost under USD 5"));
    assert_eq!(why("100", "3", "200000"), Ok(()));
    assert_eq!(why("100", "3", "199999"), Err("trade under USD 20M a day"));
    let moves = Err("move under 1.5% or over 10% a day");
    assert_eq!(why("100", "1.5", "1000000"), Ok(()));
    assert_eq!(why("100", "1.49", "1000000"), moves);
    assert_eq!(why("100", "10", "1000000"), Ok(()));
    assert_eq!(why("100", "10.01", "1000000"), moves);
    // The highest price of the 8:30 list isn't one of them: a stock at USD 900 is ranked.
    assert_eq!(why("900", "20", "1000000"), Ok(()));
}

/// A stock that gained `gain` percent and trades `millions` of USD a day.
fn stock(symbol: &str, gain: &str, millions: u32) -> Stock {
    let first = d("100") * d("100") / (d("100") + d(gain));
    let mut closes = flat(127, "100", "100");
    closes[0] = first;
    let volume = Decimal::from(millions) * d("10000");
    let mut s = strength::measure(listing(symbol), bars(&closes, d("3"), volume), date(LAST))
        .expect("a stock to rank");
    s.gain_pct = d(gain);
    s
}

#[test]
fn strength_is_the_share_of_the_most_traded_that_gained_no_more() {
    let places = |stocks: Vec<Stock>| -> Vec<(String, Decimal)> {
        strength::rank(stocks)
            .into_iter()
            .map(|r| (r.stock.listing.symbol.to_string(), r.strength))
            .collect()
    };
    // Four stocks: places 1 to 4 of 4, and the two with the same gain share places 2 and 3.
    assert_eq!(
        places(vec![
            stock("WEAK", "-10", 50),
            stock("SAME1", "20", 60),
            stock("BEST", "80", 40),
            stock("SAME2", "20", 90),
        ]),
        [
            ("BEST".to_string(), d("100")),
            ("SAME2".to_string(), d("62.5")),
            ("SAME1".to_string(), d("62.5")),
            ("WEAK".to_string(), d("25")),
        ]
    );
    // 501 stocks, the one that trades least with by far the highest gain: it isn't among the 500 ranked.
    let mut many: Vec<Stock> = (0..500u32)
        .map(|i| stock(&format!("S{i}"), &i.to_string(), 30 + i))
        .collect();
    many.push(stock("SMALL", "900", 29));
    let p = places(many);
    assert_eq!(p.len(), 500);
    assert_eq!(p[0], ("S499".to_string(), d("100")));
    assert_eq!(p[99], ("S400".to_string(), d("80.2")));
    assert_eq!(p[100], ("S399".to_string(), d("80")), "not over 80");
    assert_eq!(p[499], ("S0".to_string(), d("0.2")));
}

// ---- The search ---------------------------------------------------------------------------------------------------

/// One stock of the made-up market.
#[derive(Debug, Clone)]
struct Made {
    symbol: Symbol,
    /// The dollars it trades a day by IBKR's average, which the ranges go by, and by its last 20 sessions.
    ibkr_usd: u64,
    usd: u64,
    price: Decimal,
    gain: Decimal,
    /// Shares traded today, which IBKR's scan is sorted by.
    today: u64,
}

/// 1,800 stocks from USD 40 billion a day down to 22 million, with prices, gains and today's volumes that go their
/// own ways, and IBKR's average up to a fifth off the last 20 sessions'.
fn market() -> Vec<Made> {
    (0..1800u64)
        .map(|i| {
            let usd = 40_000_000_000 / (i + 1);
            Made {
                symbol: sym(&format!("S{i}")),
                ibkr_usd: usd,
                usd: usd * (80 + i * 37 % 41) / 100,
                price: Decimal::from(6 + i * 7919 % 700),
                gain: Decimal::from(i * 7919 % 1801) / d("10") - d("60"),
                today: i * 104_729 % 1_000_003,
            }
        })
        .collect()
}

/// How the scripted scanner treats a range of dollars a day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ranges {
    Used,
    /// An error, as for a filter it doesn't know.
    Refused,
    /// Taken without a word, and not gone by.
    Ignored,
}

struct Scanner {
    market: Vec<Made>,
    ranges: Ranges,
    /// These scans, counted from 0, fail.
    fails: BTreeSet<usize>,
    asked: Mutex<Vec<ScanRequest>>,
}

impl Scanner {
    fn new(ranges: Ranges) -> Scanner {
        Scanner {
            market: market(),
            ranges,
            fails: BTreeSet::new(),
            asked: Mutex::default(),
        }
    }
}

impl ScannerSource for Scanner {
    async fn scan(&self, r: &ScanRequest) -> Result<Vec<ScanHit>, FeedError> {
        let n = {
            let mut asked = self.asked.lock().unwrap();
            asked.push(r.clone());
            asked.len() - 1
        };
        let ranged = r.above_usd_volume.is_some() || r.below_usd_volume.is_some();
        if self.fails.contains(&n) || (ranged && self.ranges == Ranges::Refused) {
            return Err(FeedError(format!("scan {}: refused", r.scan_code)));
        }
        let usd = match self.ranges {
            Ranges::Ignored => (0, u64::MAX),
            _ => (
                r.above_usd_volume.unwrap_or(0),
                r.below_usd_volume.unwrap_or(u64::MAX),
            ),
        };
        let mut rows: Vec<&Made> = self
            .market
            .iter()
            .filter(|m| (usd.0..=usd.1).contains(&m.ibkr_usd))
            .filter(|m| r.above_price.is_none_or(|p| m.price >= p))
            .filter(|m| r.below_price.is_none_or(|p| m.price <= p))
            .collect();
        rows.sort_by_key(|m| std::cmp::Reverse(m.today));
        Ok((rows.iter().take(r.rows as usize).zip(0..))
            .map(|(m, rank)| ScanHit {
                rank,
                ..listing(m.symbol.as_str())
            })
            .collect())
    }
}

struct History {
    market: HashMap<Symbol, Made>,
    /// How many it answers before it stops, and how long each takes. Of those, every `gaps`th has no bars.
    answers: usize,
    gaps: usize,
    takes: Duration,
    asked: Mutex<Vec<Symbol>>,
}

impl History {
    fn new() -> History {
        History {
            market: (market().into_iter())
                .map(|m| (m.symbol.clone(), m))
                .collect(),
            answers: usize::MAX,
            gaps: usize::MAX,
            takes: Duration::ZERO,
            asked: Mutex::default(),
        }
    }
}

impl DailyHistory for History {
    async fn daily_bars(&self, s: &Symbol, sessions: u32) -> Result<Vec<DailyBar>, FeedError> {
        assert_eq!(sessions, 127, "126 sessions back from the last close");
        let n = {
            let mut asked = self.asked.lock().unwrap();
            asked.push(s.clone());
            asked.len()
        };
        tokio::time::sleep(self.takes).await;
        if n > self.answers || n.is_multiple_of(self.gaps) {
            return Err(FeedError(format!("daily bars for {s}: no answer in time")));
        }
        let m = &self.market[s];
        let mut closes = vec![m.price; 127];
        closes[0] = m.price * d("100") / (d("100") + m.gain);
        let volume = Decimal::from(m.usd) / m.price;
        Ok(bars(&closes, m.price * d("0.03"), volume))
    }
}

fn later() -> Instant {
    Instant::now() + Duration::from_secs(720)
}

#[tokio::test]
async fn the_most_traded_stocks_are_all_found_and_the_500_most_traded_ranked() {
    let (scanner, history) = (Scanner::new(Ranges::Used), History::new());
    let out = strength::search(&scanner, &history, date(LAST), later()).await;

    // Exactly the most traded by IBKR's average: none of them is missing, though every scan shows only 50.
    let found: BTreeSet<Symbol> = history.asked.lock().unwrap().iter().cloned().collect();
    assert_eq!(found.len(), out.found);
    assert!((650..700).contains(&out.found), "{}", out.found);
    let most_traded: BTreeSet<Symbol> = (scanner.market.iter().take(out.found))
        .map(|m| m.symbol.clone())
        .collect();
    assert_eq!(found, most_traded);
    assert!(out.scans < 50 && !out.by_price, "{}", out.summary());
    assert!(out.errors.is_empty(), "{:?}", out.errors);
    let asked = scanner.asked.lock().unwrap();
    assert!(asked.iter().all(|r| {
        (r.scan_code.as_str(), r.location.as_str(), r.rows) == ("MOST_ACTIVE", "STK.US.MAJOR", 50)
            && (r.above_price, r.below_price) == (Some(d("5")), None)
    }));
    assert_eq!(
        (asked[0].above_usd_volume, asked[0].below_usd_volume),
        (Some(20_000_000), Some(100_000_000_000))
    );

    // Ranked by the test's own sums: of those found, the 500 that traded most over 20 sessions, by their gain.
    let mut want: Vec<&Made> = scanner.market.iter().take(out.found).collect();
    want.sort_by_key(|m| std::cmp::Reverse(m.usd));
    want.truncate(500);
    want.sort_by_key(|m| m.gain);
    let want: BTreeMap<Symbol, Decimal> = (want.iter().zip(1..))
        .map(|(m, place)| (m.symbol.clone(), Decimal::from(place) / d("5")))
        .collect();
    assert_eq!(out.strengths(), want);
    assert_eq!(out.ranked[0].strength, d("100"), "the strongest first");
    assert_eq!(
        out.summary(),
        format!(
            "{} stocks found in {} scans, 500 ranked; {} trade less than the ranked ones",
            out.found,
            out.scans,
            out.found - 500
        )
    );
}

#[tokio::test(start_paused = true)]
async fn a_scan_that_fails_is_tried_again_and_a_range_that_fails_twice_is_passed_over() {
    let whole = Scanner::new(Ranges::Used);
    let all = strength::search(&whole, &History::new(), date(LAST), later()).await;
    // The first scan fails once: the search is the same but for one more request.
    let once = Scanner {
        fails: [0].into(),
        ..Scanner::new(Ranges::Used)
    };
    let out = strength::search(&once, &History::new(), date(LAST), later()).await;
    assert_eq!(out, all);
    // The fourth range asked for fails both times: the rest is still found.
    let twice = Scanner {
        fails: [3, 4].into(),
        ..Scanner::new(Ranges::Used)
    };
    let out = strength::search(&twice, &History::new(), date(LAST), later()).await;
    assert_eq!(out.errors, ["scan MOST_ACTIVE: refused"]);
    assert!(out.found >= 650 && !out.by_price, "{}", out.summary());
    assert_eq!(out.ranked.len(), 500);
}

#[tokio::test(start_paused = true)]
async fn where_ibkr_doesnt_go_by_dollars_the_scans_go_by_price() {
    for (ranges, most_scans) in [(Ranges::Refused, 11), (Ranges::Ignored, 110)] {
        let (scanner, history) = (Scanner::new(ranges), History::new());
        let out = strength::search(&scanner, &history, date(LAST), later()).await;
        assert!(out.by_price, "{ranges:?}");
        assert_eq!(out.scans, most_scans, "{ranges:?}");
        // The ten ranges of prices the history test used, each asked for its 50 most active.
        let asked = scanner.asked.lock().unwrap();
        let prices: Vec<(String, String)> = asked[asked.len() - 10..]
            .iter()
            .map(|r| {
                assert_eq!((r.above_usd_volume, r.below_usd_volume), (None, None));
                let text = |p: Option<Decimal>| p.unwrap().to_string();
                (text(r.above_price), text(r.below_price))
            })
            .collect();
        let edges = [
            "5", "10", "15", "20", "30", "40", "50", "70", "100", "150", "500",
        ];
        let want: Vec<_> = (edges.windows(2))
            .map(|w| (w[0].to_string(), w[1].to_string()))
            .collect();
        assert_eq!(prices, want, "{ranges:?}");
        // A stock can be in two of them, at the price where they meet, and is asked for once.
        let asked = history.asked.lock().unwrap();
        let distinct: BTreeSet<&Symbol> = asked.iter().collect();
        assert_eq!((asked.len(), distinct.len()), (out.found, out.found));
        assert!(out.ranked.len() >= 200, "{ranges:?}: {}", out.summary());
        assert!(out.summary().contains(", some of them by price, "));
    }
}

#[tokio::test(start_paused = true)]
async fn a_gateway_that_answers_no_scan_is_soon_left_alone() {
    let scanner = Scanner {
        fails: (0..1000).collect(),
        ..Scanner::new(Ranges::Used)
    };
    let history = History::new();
    let out = strength::search(&scanner, &history, date(LAST), later()).await;
    // The whole range by dollars, then three ranges of prices, each tried twice.
    assert_eq!(scanner.asked.lock().unwrap().len(), 8);
    assert_eq!((out.found, out.ranked.len()), (0, 0));
    assert_eq!(out.errors.len(), 4);
    assert!(out.strengths().is_empty());
    assert!(history.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn bars_that_stop_coming_end_the_search_and_enough_of_them_are_still_ranked() {
    for (answers, ranked) in [(300, 300), (199, 0)] {
        let history = History {
            answers,
            ..History::new()
        };
        let out =
            strength::search(&Scanner::new(Ranges::Used), &history, date(LAST), later()).await;
        let asked = history.asked.lock().unwrap().len();
        // Ten in a row without an answer, and the few already on their way.
        assert!((answers + 10..answers + 14).contains(&asked), "{asked}");
        assert_eq!(out.ranked.len(), ranked, "{}", out.summary());
        assert_eq!(out.left_out["have no daily bars"], asked - answers);
        assert_eq!(out.errors.len(), asked - answers);
    }
}

#[tokio::test]
async fn stocks_without_bars_among_the_others_dont_end_the_search() {
    let history = History {
        gaps: 5,
        ..History::new()
    };
    let out = strength::search(&Scanner::new(Ranges::Used), &history, date(LAST), later()).await;
    let asked = history.asked.lock().unwrap().len();
    assert_eq!(asked, out.found, "every stock found was asked for");
    assert_eq!(out.left_out["have no daily bars"], asked / 5);
    assert_eq!(out.ranked.len(), 500);
}

#[tokio::test(start_paused = true)]
async fn at_the_deadline_what_is_known_is_ranked() {
    // Each stock's bars take 2 seconds and four are asked for at once, so 120 seconds are enough for 240 stocks.
    for (seconds, asked) in [(120, 240), (60, 120)] {
        let history = History {
            takes: Duration::from_secs(2),
            ..History::new()
        };
        let start = Instant::now();
        let until = start + Duration::from_secs(seconds);
        let out = strength::search(&Scanner::new(Ranges::Used), &history, date(LAST), until).await;
        assert_eq!(history.asked.lock().unwrap().len(), asked);
        assert_eq!(start.elapsed(), Duration::from_secs(seconds));
        // The most traded come first, so it is the least traded that are missing.
        let ranked = if asked >= 200 { asked } else { 0 };
        assert_eq!(out.ranked.len(), ranked, "{}", out.summary());
    }
    // No scan is asked for past it either.
    let scanner = Scanner::new(Ranges::Used);
    let out = strength::search(&scanner, &History::new(), date(LAST), Instant::now()).await;
    assert_eq!((out.scans, out.found), (0, 0));
    assert!(scanner.asked.lock().unwrap().is_empty());
}

// ---- The suggestions ----------------------------------------------------------------------------------------------

/// Half a dollar up a session from 100 to 162, then two days down: 160.50 and 158.50, times `scale`. After the rise
/// the RSI's average gain is 0.5 and its loss 0; the two days make them 0.125 and 1.375, so RSI(2) is 8.3.
fn pulled_back(scale: &str) -> Vec<Decimal> {
    let mut closes: Vec<Decimal> = (0..125)
        .map(|i| d("100") + Decimal::from(i) * d("0.5"))
        .collect();
    closes.extend([d("160.5"), d("158.5")]);
    closes.iter().map(|c| c * d(scale)).collect()
}

fn ranked(symbol: &str, strength: &str, closes: &[Decimal], scale: &str) -> Ranked {
    let bars = bars(closes, d("4") * d(scale), d("1000000"));
    Ranked {
        stock: strength::measure(listing(symbol), bars, date(LAST)).unwrap(),
        strength: d(strength),
    }
}

/// Bots 1 and 2 in Virtual, 3 in Paper and 9 in Live.
fn store() -> Store {
    let store = Store::default();
    let mut m = store.0.lock().unwrap();
    m.bots.insert("VIRTUAL", vec![1, 2]);
    m.bots.insert("PAPER", vec![3]);
    m.bots.insert("LIVE", vec![9]);
    drop(m);
    store
}

#[tokio::test]
async fn the_strongest_in_a_pullback_are_suggested_where_the_strategy_may_be_chosen() {
    let store = store();
    // A report on Monday 7 December is four trading days after Tuesday the 1st, and one on the 8th is five.
    for (symbol, id, day) in [("SOON", 100, "2026-12-07"), ("AGED", 101, "2026-12-08")] {
        let mut m = store.0.lock().unwrap();
        m.instruments.insert(symbol.into(), id);
        m.releases.insert(
            id,
            vec![Release {
                date: date(day),
                timing: Timing::Unknown,
                source: Source::AlphaVantage,
            }],
        );
    }
    // Bot 2 already has AGED.
    store.0.lock().unwrap().approved.push((2, "AGED".into()));
    store.0.lock().unwrap().renumbered.push("OTHER".into());
    let rising: Vec<Decimal> = (0..127).map(|i| Decimal::from(100 + i)).collect();
    let list = [
        ranked("COSTLY", "99", &pulled_back("4"), "4"),
        ranked("RISES", "97.4", &rising, "1"),
        ranked("SOON", "95", &pulled_back("1"), "1"),
        ranked("AGED", "93.2", &pulled_back("1"), "1"),
        ranked("OTHER", "93", &pulled_back("1"), "1"),
        ranked("NEXT", "80.2", &pulled_back("1"), "1"),
        ranked("AT80", "80", &pulled_back("1"), "1"),
    ];
    let cal = Calendar::nyse();
    let today = date("2026-12-01");

    // Not while the S&P 500 is under its 200-day average, nor while that isn't known.
    for market_up in [Some(false), None] {
        let out = strength::suggest(&store, &cal, today, &list, market_up).await;
        assert_eq!(out, strength::Suggested::default());
    }
    assert_eq!(store.0.lock().unwrap().instruments.len(), 2);

    let out = strength::suggest(&store, &cal, today, &list, Some(true)).await;
    assert_eq!(
        out.errors,
        ["OTHER left out: IBKR's contract for it isn't the one stored under that symbol"]
    );
    assert_eq!(out.in_pullback, 5, "not RISES, and not AT80");
    let dropped = vec![
        (sym("COSTLY"), "closed at USD 634.0, above USD 500".into()),
        (sym("SOON"), "reports earnings in 4 trading days".into()),
    ];
    assert_eq!(
        out.dropped,
        BTreeMap::from([("VIRTUAL", dropped.clone()), ("PAPER", dropped)])
    );
    assert_eq!(
        out.written,
        BTreeMap::from([(("VIRTUAL", 1), 2), (("VIRTUAL", 2), 1), (("PAPER", 3), 2)]),
        "nothing for Live, whose AI isn't offered the strategy"
    );
    let m = store.0.lock().unwrap();
    let of = |bot: u128, symbol: &str| {
        m.suggestions
            .get(&("VIRTUAL", bot, today, m.instruments[symbol]))
            .cloned()
    };
    let aged = of(1, "AGED").unwrap();
    assert_eq!((aged.scan_code.as_str(), aged.rank), ("STRONG_PULLBACK", 1));
    assert_eq!(
        aged.reason,
        "Strong stock in a pullback, for Trend Pullback: +58.5% in six months, strength 93.2 of 100; RSI(2) 8.3; \
         closed USD 158.5 (-1.25%); ATR 2.52% of price; USD 158M traded a day; earnings in 5 trading days"
    );
    let j: serde_json::Value = serde_json::from_str(&aged.metrics_json).unwrap();
    assert_eq!(
        (&j["lastClose"], &j["earnDays"], &j["sessions"]),
        (&"158.5".into(), &5.into(), &127.into())
    );
    assert_eq!(
        (&j["gainPct"], &j["strength"], &j["rsi2"]),
        (&"58.5".into(), &"93.2".into(), &"8.3".into())
    );
    assert_eq!(of(1, "NEXT").unwrap().rank, 2);
    assert!(of(2, "AGED").is_none(), "bot 2 has it already");
    assert_eq!(of(2, "NEXT").unwrap().rank, 1);
    assert_eq!(
        m.daily[&m.instruments["NEXT"]].len(),
        127,
        "kept, so that Claude and the chart have them"
    );
}

#[tokio::test]
async fn at_most_twenty_are_suggested_and_a_second_search_the_same_day_adds_none_twice() {
    let store = store();
    let list: Vec<Ranked> = (0..25)
        .map(|i| {
            let strength = Decimal::from(99 - i % 19).to_string();
            ranked(&format!("P{i}"), &strength, &pulled_back("1"), "1")
        })
        .collect();
    let (cal, today) = (Calendar::nyse(), date("2026-12-01"));
    let out = strength::suggest(&store, &cal, today, &list, Some(true)).await;
    assert_eq!(out.in_pullback, 25);
    assert_eq!(out.written[&("VIRTUAL", 1)], 20);
    let places = |store: &Store| -> Vec<(i32, String)> {
        let m = store.0.lock().unwrap();
        let mut v: Vec<(i32, String)> = (m.suggestions.iter())
            .filter(|((_, bot, ..), _)| *bot == 1)
            .map(|(_, p)| (p.rank, p.symbol.to_string()))
            .collect();
        v.sort();
        v
    };
    let want: Vec<_> = (0..20).map(|i| (i + 1, format!("P{i}"))).collect();
    assert_eq!(places(&store), want, "in the order of the ranking");
    let again = strength::suggest(&store, &cal, today, &list[..20], Some(true)).await;
    assert_eq!(again.written[&("VIRTUAL", 1)], 0);
    assert_eq!(places(&store), want);
}

/// The day's strengths go to the engines of these environments alone, and their bots get the suggestions.
#[test]
fn virtuals_and_papers_ai_are_offered_a_strategy_that_asks_for_a_strength() {
    assert_eq!(strength::envs(), ["VIRTUAL", "PAPER"]);
}
