//! The user message of each AI call (Doc 6, 6.3): a short context block, one CSV row a stock with the features the
//! system prompt defines, one a position, and each strategy's recent results in this environment. CSV keeps the
//! morning call's 45 stocks near 10,000 input tokens, where JSON would double them.
//!
//! Every feature is from closed bars and the last quote, as the prompt says. A field left blank isn't known yet:
//! before the open there is no VWAP, relative volume or today's open, and a new stock may lack 50 days of history.
//! The market's label and figures come from [`crate::regime`].

use crate::regime::{FUND_COLUMNS, FUNDS, Market};
use chrono::{DateTime, Utc};
use chrono_tz::America::New_York;
use domain::{Bar, Quote};
use risk::sizing::Room;
use rust_decimal::{Decimal, RoundingStrategy};
use std::collections::BTreeMap;
use std::fmt::Write;
use strategy::indicators::{REL_VOLUME_SESSIONS, atr, highest_high, rsi, sma};

pub const STOCK_COLUMNS: &str = "symbol,last,chg_pct,gap_pct,rvol,atr_pct,rsi2,rsi14,vwap_dist_pct,ma20_dist_pct,ma50_dist_pct,high20_dist_pct,strength,earn_days,spread_bps,min_target_pct,widest_stop_pct,current";
/// A stock's min_target_pct when one share of it costs more than the bot may spend on a position.
const TOO_DEAR: &str = "none";
pub const POSITION_COLUMNS: &str =
    "symbol,strategy,days_held,unrealized_r,stop_dist_pct,target_dist_pct,pct_of_equity,exits_by";
/// Who sells a position: the AI decides on it, or its strategy's own code does all its selling.
const EXITS_BY_YOU: &str = "you";
const EXITS_BY_CODE: &str = "code";
pub const PERFORMANCE_COLUMNS: &str = "strategy,trades,win_pct,avg_return_pct";
/// How many closed trades a strategy's results cover.
pub const PERFORMANCE_WINDOW: usize = 20;

/// One stock's facts.
#[derive(Debug, Clone, Default)]
pub struct StockFacts<'a> {
    pub symbol: &'a str,
    /// Earlier sessions' daily bars, oldest first.
    pub daily: &'a [Bar],
    /// Today's closed 1-minute bars, oldest first.
    pub today: &'a [Bar],
    /// Earlier sessions' 1-minute volumes, oldest first.
    pub volumes: &'a [Vec<Decimal>],
    pub quote: Option<&'a Quote>,
    /// Where the day's wide search ranked its six-month gain, in percent.
    pub strength: Option<Decimal>,
    /// Trading days to the next earnings date, -1 if unknown.
    pub earn_days: i64,
    /// What the account's size leaves for it; None when it leaves no share, or when there is no price to tell by.
    pub room: Option<Room>,
    /// The model code of the strategy assigned now, such as ORB_V1, or NO_TRADE.
    pub current: String,
}

/// One open position.
#[derive(Debug, Clone)]
pub struct PositionFacts<'a> {
    pub symbol: &'a str,
    /// Its strategy's model code.
    pub strategy: String,
    pub days_held: u32,
    pub qty: Decimal,
    pub avg_cost: Decimal,
    pub last: Option<Decimal>,
    pub stop: Decimal,
    pub target: Option<Decimal>,
    /// The price distance of 1R.
    pub one_r: Decimal,
    /// The position's value as a percent of equity.
    pub pct_of_equity: Option<Decimal>,
    /// Its strategy does all its own selling: it is shown, and the AI isn't asked about it.
    pub own_exits: bool,
}

/// One closed trade, for the results block.
#[derive(Debug, Clone)]
pub struct ClosedTrade {
    pub strategy: String,
    pub closed_at: DateTime<Utc>,
    pub net_usd: Decimal,
    pub cost_usd: Decimal,
}

/// The whole message.
#[derive(Debug, Clone)]
pub struct Facts<'a> {
    pub purpose: &'static str,
    pub now: DateTime<Utc>,
    pub environment: &'static str,
    pub max_positions: u32,
    /// Every one there is, also those the message doesn't list.
    pub open_positions: u32,
    pub entries_left_today: u32,
    pub max_holding_days: u32,
    pub max_overnight_exposure_pct: Decimal,
    pub market: &'a Market,
    pub stocks: Vec<StockFacts<'a>>,
    pub positions: Vec<PositionFacts<'a>>,
    pub closed: Vec<ClosedTrade>,
}

fn pct(part: Decimal, whole: Decimal) -> Option<Decimal> {
    (!whole.is_zero()).then(|| (part - whole) / whole * Decimal::ONE_HUNDRED)
}

/// A number to `dp` places, or blank.
fn num(v: Option<Decimal>, dp: u32) -> String {
    match v {
        Some(v) => {
            let r = v.round_dp_with_strategy(dp, RoundingStrategy::MidpointAwayFromZero);
            let r = if r.is_zero() { Decimal::ZERO } else { r };
            format!("{r:.prec$}", prec = dp as usize)
        }
        None => String::new(),
    }
}

/// One figure of a row: its column, its value when it is known, and the places it is written to.
pub type Figure = (&'static str, Option<Decimal>, u32);

/// A row's figures as the AI's CSV has them.
fn csv(figures: &[Figure]) -> String {
    let v: Vec<String> = figures.iter().map(|(_, v, dp)| num(*v, *dp)).collect();
    v.join(",")
}

/// A row's figures as the database keeps them: the same text the AI gets, null where one isn't known.
pub(crate) fn figures_json(figures: &[Figure]) -> serde_json::Value {
    let one = |v: &Option<Decimal>, dp: u32| v.map(|v| num(Some(v), dp));
    figures
        .iter()
        .map(|(name, v, dp)| (name.to_string(), serde_json::json!(one(v, *dp))))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// A text field as CSV keeps it: symbols and codes never need quotes, anything else with a comma or quote does.
fn field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// The figures of one stock row, before formatting; each None when it isn't known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StockRow {
    pub last: Option<Decimal>,
    pub chg_pct: Option<Decimal>,
    pub gap_pct: Option<Decimal>,
    pub rvol: Option<Decimal>,
    pub atr_pct: Option<Decimal>,
    pub rsi2: Option<Decimal>,
    pub rsi14: Option<Decimal>,
    pub vwap_dist_pct: Option<Decimal>,
    pub ma20_dist_pct: Option<Decimal>,
    pub ma50_dist_pct: Option<Decimal>,
    pub high20_dist_pct: Option<Decimal>,
    pub strength: Option<Decimal>,
    pub spread_bps: Option<Decimal>,
}

impl StockRow {
    /// Its figures, for a trade's features at entry (`trd.Trade.FeaturesAtEntryJson`).
    pub fn to_json(&self) -> serde_json::Value {
        figures_json(&[
            ("last", self.last, 2),
            ("chg_pct", self.chg_pct, 2),
            ("gap_pct", self.gap_pct, 2),
            ("rvol", self.rvol, 2),
            ("atr_pct", self.atr_pct, 2),
            ("rsi2", self.rsi2, 1),
            ("rsi14", self.rsi14, 1),
            ("vwap_dist_pct", self.vwap_dist_pct, 2),
            ("ma20_dist_pct", self.ma20_dist_pct, 2),
            ("ma50_dist_pct", self.ma50_dist_pct, 2),
            ("high20_dist_pct", self.high20_dist_pct, 2),
            ("strength", self.strength, 1),
            ("spread_bps", self.spread_bps, 1),
        ])
    }
}

/// A quote's mid, when both sides are there and the market isn't crossed.
fn mid(q: &Quote) -> Option<Decimal> {
    (q.bid > Decimal::ZERO && q.ask >= q.bid).then(|| (q.bid + q.ask) / Decimal::TWO)
}

/// What a quote says a stock trades at: its last trade, or the middle of the two sides.
fn quote_price(q: Option<&Quote>) -> Option<Decimal> {
    q.and_then(|q| q.last.or_else(|| mid(q)))
}

impl StockFacts<'_> {
    /// The price today: the last closed minute's; before the open, the pre-market price. None with neither.
    pub fn live(&self) -> Option<Decimal> {
        let closed = self.today.last().map(|b| b.close);
        closed.or_else(|| quote_price(self.quote))
    }

    /// [`StockFacts::live`], or the last daily close.
    pub fn price(&self) -> Option<Decimal> {
        self.live().or(self.daily.last().map(|b| b.close))
    }
}

/// The prompt's stock features, from closed bars and the last quote.
pub fn stock_row(f: &StockFacts) -> StockRow {
    let closes: Vec<Decimal> = f.daily.iter().map(|b| b.close).collect();
    let prev_close = closes.last().copied();
    // With no price today the last is the last daily close, and the change is unknown rather than 0.
    let (live, last, quote_price) = (f.live(), f.price(), quote_price(f.quote));
    let open = f.today.first().map(|b| b.open).or(quote_price);
    let vwap = {
        let (pv, v) = f
            .today
            .iter()
            .fold((Decimal::ZERO, Decimal::ZERO), |(pv, v), b| {
                let typical = (b.high + b.low + b.close) / Decimal::from(3);
                (pv + typical * b.volume, v + b.volume)
            });
        (!v.is_zero()).then(|| pv / v)
    };
    // Today's volume so far against the same minutes over the last 10 sessions.
    let rvol = {
        let k = f.today.len();
        let n = f.volumes.len();
        if k == 0 || n < REL_VOLUME_SESSIONS {
            None
        } else {
            let now: Decimal = f.today.iter().map(|b| b.volume).sum();
            let then: Option<Vec<Decimal>> = f.volumes[n - REL_VOLUME_SESSIONS..]
                .iter()
                .map(|s| (s.len() >= k).then(|| s[..k].iter().copied().sum()))
                .collect();
            then.and_then(|t| sma(&t, REL_VOLUME_SESSIONS))
                .filter(|avg| !avg.is_zero())
                .map(|avg| now / avg)
        }
    };
    let dist = |level: Option<Decimal>| match (last, level) {
        (Some(l), Some(x)) => pct(l, x),
        _ => None,
    };
    let spread_bps = f.quote.and_then(|q| {
        mid(q)
            .filter(|m| !m.is_zero())
            .map(|m| (q.ask - q.bid) / m * Decimal::from(10_000))
    });
    StockRow {
        last,
        chg_pct: live.zip(prev_close).and_then(|(l, p)| pct(l, p)),
        gap_pct: match (open, prev_close) {
            (Some(o), Some(p)) => pct(o, p),
            _ => None,
        },
        rvol,
        atr_pct: match (atr(f.daily, 14), last) {
            (Some(a), Some(l)) if !l.is_zero() => Some(a / l * Decimal::ONE_HUNDRED),
            _ => None,
        },
        rsi2: rsi(&closes, 2),
        rsi14: rsi(&closes, 14),
        vwap_dist_pct: dist(vwap),
        ma20_dist_pct: dist(sma(&closes, 20)),
        ma50_dist_pct: dist(sma(&closes, 50)),
        high20_dist_pct: dist(highest_high(f.daily, 20)),
        strength: f.strength,
        spread_bps,
    }
}

/// The message itself.
pub fn user_message(f: &Facts) -> String {
    let mut s = String::new();
    let et = f.now.with_timezone(&New_York);
    let _ = writeln!(s, "<context>");
    let _ = writeln!(s, "purpose: {}", f.purpose);
    let _ = writeln!(s, "time_et: {}", et.format("%Y-%m-%d %H:%M"));
    let _ = writeln!(s, "environment: {}", f.environment);
    let _ = writeln!(s, "regime: {}", f.market.regime.code());
    let b = f.market.breadth;
    if b.of > 0 {
        let _ = writeln!(
            s,
            "breadth: {} of {} approved stocks above {}",
            b.above,
            b.of,
            if f.market.open {
                "VWAP"
            } else {
                "their last close"
            }
        );
    }
    let _ = writeln!(
        s,
        "limits: max_positions {}, open_positions {}, entries_left_today {}, max_holding_days {}, max_overnight_exposure_pct {}",
        f.max_positions,
        f.open_positions,
        f.entries_left_today,
        f.max_holding_days,
        num(Some(f.max_overnight_exposure_pct), 1)
    );
    let _ = writeln!(s, "</context>");
    let _ = writeln!(s, "<market>\n{FUND_COLUMNS}");
    for (name, r) in FUNDS.iter().zip([&f.market.spy, &f.market.qqq]) {
        let _ = writeln!(s, "{name},{}", csv(&r.figures()));
    }
    let _ = writeln!(s, "</market>");
    if !f.stocks.is_empty() {
        let _ = writeln!(s, "<stocks>\n{STOCK_COLUMNS}");
        for st in &f.stocks {
            let r = stock_row(st);
            let _ = writeln!(
                s,
                "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                field(st.symbol),
                num(r.last, 2),
                num(r.chg_pct, 2),
                num(r.gap_pct, 2),
                num(r.rvol, 2),
                num(r.atr_pct, 2),
                num(r.rsi2, 1),
                num(r.rsi14, 1),
                num(r.vwap_dist_pct, 2),
                num(r.ma20_dist_pct, 2),
                num(r.ma50_dist_pct, 2),
                num(r.high20_dist_pct, 2),
                num(r.strength, 1),
                st.earn_days,
                num(r.spread_bps, 1),
                if st.room.is_none() && r.last.is_some() {
                    TOO_DEAR.to_string()
                } else {
                    num(st.room.map(|r| r.min_target_pct), 1)
                },
                num(st.room.map(|r| r.widest_stop_pct), 1),
                field(&st.current),
            );
        }
        let _ = writeln!(s, "</stocks>");
    }
    if !f.positions.is_empty() {
        let _ = writeln!(s, "<positions>\n{POSITION_COLUMNS}");
        for p in &f.positions {
            let unrealized_r = match p.last {
                Some(l) if !p.one_r.is_zero() => Some((l - p.avg_cost) / p.one_r.abs()),
                _ => None,
            };
            let to = |level: Option<Decimal>| match (p.last, level) {
                (Some(l), Some(x)) => pct(x, l),
                _ => None,
            };
            let _ = writeln!(
                s,
                "{},{},{},{},{},{},{},{}",
                field(p.symbol),
                field(&p.strategy),
                p.days_held,
                num(unrealized_r, 2),
                num(to(Some(p.stop)), 2),
                num(to(p.target), 2),
                num(p.pct_of_equity, 1),
                if p.own_exits {
                    EXITS_BY_CODE
                } else {
                    EXITS_BY_YOU
                },
            );
        }
        let _ = writeln!(s, "</positions>");
    }
    let _ = writeln!(
        s,
        "<performance window=\"last {PERFORMANCE_WINDOW} closed trades per strategy in this environment\">\n{PERFORMANCE_COLUMNS}"
    );
    let mut by: BTreeMap<&str, Vec<&ClosedTrade>> = BTreeMap::new();
    let mut closed: Vec<&ClosedTrade> = f.closed.iter().collect();
    closed.sort_by_key(|t| t.closed_at);
    for t in closed.iter().rev() {
        let v = by.entry(t.strategy.as_str()).or_default();
        if v.len() < PERFORMANCE_WINDOW {
            v.push(t);
        }
    }
    for (strategy, trades) in &by {
        let n = Decimal::from(trades.len());
        let wins = trades.iter().filter(|t| t.net_usd > Decimal::ZERO).count();
        let returns: Vec<Decimal> = trades
            .iter()
            .filter(|t| !t.cost_usd.is_zero())
            .map(|t| t.net_usd / t.cost_usd * Decimal::ONE_HUNDRED)
            .collect();
        let avg = (!returns.is_empty())
            .then(|| returns.iter().copied().sum::<Decimal>() / Decimal::from(returns.len()));
        let _ = writeln!(
            s,
            "{},{},{},{}",
            field(strategy),
            trades.len(),
            num(Some(Decimal::from(wins) / n * Decimal::ONE_HUNDRED), 0),
            num(avg, 2)
        );
    }
    let _ = writeln!(s, "</performance>");
    s
}

/// The symbols in the first column of a block, `stocks` or `positions`, of a message [`user_message`] made: for
/// scripted advisors and replays.
pub fn symbols_in(message: &str, block: &str) -> Vec<String> {
    rows_in(message, block)
        .iter()
        .filter_map(|l| l.split(',').next())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// The positions a message asks the AI about: not those whose strategy does all its own selling.
pub fn positions_to_decide(message: &str) -> Vec<String> {
    rows_in(message, "positions")
        .iter()
        .filter(|l| l.rsplit(',').next() == Some(EXITS_BY_YOU))
        .filter_map(|l| l.split(',').next())
        .map(str::to_string)
        .collect()
}

/// The rows of a block, without its header.
fn rows_in<'a>(message: &'a str, block: &str) -> Vec<&'a str> {
    let open = format!("<{block}>\n");
    let Some(start) = message.find(&open) else {
        return Vec::new();
    };
    let rest = &message[start + open.len()..];
    let end = rest.find(&format!("</{block}>")).unwrap_or(rest.len());
    rest[..end].lines().skip(1).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regime::{Breadth, FundRow, Regime};
    use chrono::{Duration, TimeZone};
    use domain::{PriceLabel, Symbol};

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn bar(day: i64, o: &str, h: &str, l: &str, c: &str, v: &str) -> Bar {
        Bar {
            symbol: Symbol::new("AAPL").unwrap(),
            start: Utc.with_ymd_and_hms(2026, 10, 1, 14, 30, 0).unwrap() + Duration::days(day),
            seconds: 86_400,
            open: d(o),
            high: d(h),
            low: d(l),
            close: d(c),
            volume: d(v),
            label: PriceLabel::Historical,
        }
    }

    fn minute(m: i64, o: &str, h: &str, l: &str, c: &str, v: &str) -> Bar {
        Bar {
            start: Utc.with_ymd_and_hms(2026, 12, 1, 14, 30, 0).unwrap() + Duration::minutes(m),
            seconds: 60,
            ..bar(0, o, h, l, c, v)
        }
    }

    fn quote(bid: &str, ask: &str, last: Option<&str>) -> Quote {
        Quote {
            symbol: Symbol::new("AAPL").unwrap(),
            bid: d(bid),
            ask: d(ask),
            bid_size: d("100"),
            ask_size: d("100"),
            last: last.map(d),
            at: Utc.with_ymd_and_hms(2026, 12, 1, 14, 0, 0).unwrap(),
            label: PriceLabel::Delayed,
        }
    }

    /// A look at the market with nothing known but its label and breadth.
    fn market(regime: Regime, open: bool, above: usize, of: usize) -> Market {
        Market {
            at: Utc.with_ymd_and_hms(2026, 12, 1, 14, 0, 0).unwrap(),
            regime,
            missing: None,
            open,
            spy: FundRow::default(),
            qqq: FundRow::default(),
            breadth: Breadth { above, of },
        }
    }

    /// 60 daily bars closing 100, 101, ... 159, each with a 2-dollar range around its close.
    fn history() -> Vec<Bar> {
        (0..60)
            .map(|i| {
                let c = Decimal::from(100 + i);
                let s = |x: Decimal| x.to_string();
                bar(
                    i,
                    &s(c - Decimal::ONE),
                    &s(c + Decimal::ONE),
                    &s(c - Decimal::ONE),
                    &s(c),
                    "1000000",
                )
            })
            .collect()
    }

    #[test]
    fn before_the_open_the_session_features_are_blank_and_the_rest_are_from_daily_bars() {
        let daily = history();
        let q = quote("160.90", "161.10", None);
        let f = StockFacts {
            symbol: "AAPL",
            daily: &daily,
            quote: Some(&q),
            earn_days: 12,
            current: "NO_TRADE".into(),
            ..Default::default()
        };
        let r = stock_row(&f);
        // The pre-market mid, 161, against the last close of 159.
        assert_eq!(r.last, Some(d("161")));
        assert_eq!(r.chg_pct.map(|x| x.round_dp(4)), Some(d("1.2579")));
        assert_eq!(
            r.gap_pct, r.chg_pct,
            "before the open the gap is the pre-market move"
        );
        assert_eq!((r.rvol, r.vwap_dist_pct), (None, None));
        // Every true range is 2 (a 2-dollar bar, 1 above the previous close): ATR 2 on 161.
        assert_eq!(r.atr_pct.map(|x| x.round_dp(4)), Some(d("1.2422")));
        assert_eq!(r.rsi2, Some(d("100")), "only gains");
        assert_eq!(r.rsi14, Some(d("100")));
        // SMA20 of 140..159 is 149.5; SMA50 of 110..159 is 134.5; the 20-day high is 160.
        assert_eq!(r.ma20_dist_pct.map(|x| x.round_dp(4)), Some(d("7.6923")));
        assert_eq!(r.ma50_dist_pct.map(|x| x.round_dp(4)), Some(d("19.7026")));
        assert_eq!(r.high20_dist_pct.map(|x| x.round_dp(4)), Some(d("0.6250")));
        // 0.20 on a 161 mid is 12.4 basis points.
        assert_eq!(r.spread_bps.map(|x| x.round_dp(1)), Some(d("12.4")));
    }

    #[test]
    fn after_the_open_gap_vwap_and_relative_volume_come_from_todays_bars() {
        let daily = history();
        let today = vec![
            minute(0, "162", "163", "161", "162", "3000"),
            minute(1, "162", "165", "162", "164", "1000"),
        ];
        // Ten earlier sessions with 1,000 and 1,000 in their first two minutes: 4,000 against 2,000 is 2.
        let volumes: Vec<Vec<Decimal>> = (0..12).map(|_| vec![d("1000"); 390]).collect();
        let f = StockFacts {
            symbol: "AAPL",
            daily: &daily,
            today: &today,
            volumes: &volumes,
            earn_days: -1,
            current: "ORB_V1".into(),
            ..Default::default()
        };
        let r = stock_row(&f);
        assert_eq!(r.last, Some(d("164")));
        // Open 162 against 159.
        assert_eq!(r.gap_pct.map(|x| x.round_dp(4)), Some(d("1.8868")));
        assert_eq!(r.rvol, Some(d("2")));
        // VWAP: (162 x 3,000 + 163.6667 x 1,000) / 4,000 = 162.4167; 164 is 0.97% above.
        assert_eq!(r.vwap_dist_pct.map(|x| x.round_dp(2)), Some(d("0.97")));
        assert_eq!(r.spread_bps, None, "no quote, no spread");
        // Fewer than 10 sessions of volumes: no relative volume.
        let short = &volumes[..9];
        assert_eq!(
            stock_row(&StockFacts {
                volumes: short,
                ..f.clone()
            })
            .rvol,
            None
        );
        // An early close in the window that lacks today's minutes: none either.
        let mut early = volumes.clone();
        early[5].truncate(1);
        assert_eq!(
            stock_row(&StockFacts {
                volumes: &early,
                ..f.clone()
            })
            .rvol,
            None
        );
    }

    #[test]
    fn a_new_stock_with_no_history_has_blanks_not_zeros() {
        let f = StockFacts {
            symbol: "NEWCO",
            earn_days: -1,
            current: "NO_TRADE".into(),
            ..Default::default()
        };
        assert_eq!(stock_row(&f), StockRow::default());
        let m = user_message(&Facts {
            purpose: "MORNING",
            now: Utc.with_ymd_and_hms(2026, 12, 1, 14, 0, 0).unwrap(),
            environment: "VIRTUAL",
            max_positions: 10,
            open_positions: 0,
            entries_left_today: 40,
            max_holding_days: 5,
            max_overnight_exposure_pct: d("100"),
            market: &market(Regime::Unknown, false, 0, 0),
            stocks: vec![f],
            positions: vec![],
            closed: vec![],
        });
        assert!(m.contains("\nNEWCO,,,,,,,,,,,,,-1,,,,NO_TRADE\n"), "{m}");
        // So has the market: the label says so, and no stock has a price to count.
        assert!(
            m.contains("\nregime: UNKNOWN\nlimits: ")
                && m.contains("\nSPY,,,,,,,,,\nQQQ,,,,,,,,,\n"),
            "{m}"
        );
        // History but no price today: the last close, and no change.
        let daily = history();
        let r = stock_row(&StockFacts {
            symbol: "AAPL",
            daily: &daily,
            ..Default::default()
        });
        assert_eq!((r.last, r.chg_pct, r.gap_pct), (Some(d("159")), None, None));
        assert!(r.atr_pct.is_some());
    }

    #[test]
    fn the_message_has_its_blocks_in_order() {
        let daily = history();
        let t = |h: u32| Utc.with_ymd_and_hms(2026, 11, 20, h, 0, 0).unwrap();
        let closed = vec![
            // Break-even: a trade, but not a win.
            ClosedTrade {
                strategy: "ORB_V1".into(),
                closed_at: t(14),
                net_usd: d("0"),
                cost_usd: d("1000"),
            },
            ClosedTrade {
                strategy: "ORB_V1".into(),
                closed_at: t(15),
                net_usd: d("50"),
                cost_usd: d("1000"),
            },
            ClosedTrade {
                strategy: "ORB_V1".into(),
                closed_at: t(16),
                net_usd: d("-10"),
                cost_usd: d("1000"),
            },
            ClosedTrade {
                strategy: "TREND_PULLBACK_V1".into(),
                closed_at: t(17),
                net_usd: d("30"),
                cost_usd: d("2000"),
            },
        ];
        let m = user_message(&Facts {
            purpose: "HOLD_EXIT",
            now: Utc.with_ymd_and_hms(2026, 12, 1, 20, 30, 0).unwrap(),
            environment: "VIRTUAL",
            max_positions: 10,
            open_positions: 3,
            entries_left_today: 37,
            max_holding_days: 5,
            max_overnight_exposure_pct: d("100"),
            market: &Market {
                spy: FundRow {
                    last: Some(d("689.5")),
                    chg_pct: Some(d("-0.426")),
                    vwap_dist_pct: Some(d("-0.1")),
                    ma20_dist_pct: Some(d("1.2")),
                    ma20_slope_pct: Some(d("0.55")),
                    ma50_dist_pct: Some(d("2.5")),
                    ma200_dist_pct: Some(d("9.01")),
                    vol30_pct: Some(d("11.26")),
                    range_x: Some(d("0.9")),
                },
                qqq: FundRow {
                    last: Some(d("610")),
                    ..FundRow::default()
                },
                ..market(Regime::Range, true, 3, 11)
            },
            stocks: vec![],
            positions: vec![
                PositionFacts {
                    symbol: "AAPL",
                    strategy: "TREND_PULLBACK_V1".into(),
                    days_held: 2,
                    qty: d("10"),
                    avg_cost: d("150"),
                    last: Some(d("156")),
                    stop: d("146"),
                    target: None,
                    one_r: d("4"),
                    pct_of_equity: Some(d("1.56")),
                    own_exits: false,
                },
                PositionFacts {
                    symbol: "NVDA",
                    strategy: "TREND_PULLBACK_V2".into(),
                    days_held: 17,
                    qty: d("1"),
                    avg_cost: d("100"),
                    last: Some(d("112")),
                    stop: d("103.6"),
                    target: None,
                    one_r: d("8"),
                    pct_of_equity: Some(d("15.54")),
                    own_exits: true,
                },
            ],
            closed,
        });
        let expected = "<context>
purpose: HOLD_EXIT
time_et: 2026-12-01 15:30
environment: VIRTUAL
regime: RANGE
breadth: 3 of 11 approved stocks above VWAP
limits: max_positions 10, open_positions 3, entries_left_today 37, max_holding_days 5, max_overnight_exposure_pct 100.0
</context>
<market>
symbol,last,chg_pct,vwap_dist_pct,ma20_dist_pct,ma20_slope_pct,ma50_dist_pct,ma200_dist_pct,vol30_pct,range_x
SPY,689.50,-0.43,-0.10,1.20,0.55,2.50,9.01,11.3,0.90
QQQ,610.00,,,,,,,,
</market>
<positions>
symbol,strategy,days_held,unrealized_r,stop_dist_pct,target_dist_pct,pct_of_equity,exits_by
AAPL,TREND_PULLBACK_V1,2,1.50,-6.41,,1.6,you
NVDA,TREND_PULLBACK_V2,17,1.50,-7.50,,15.5,code
</positions>
<performance window=\"last 20 closed trades per strategy in this environment\">
strategy,trades,win_pct,avg_return_pct
ORB_V1,3,33,1.33
TREND_PULLBACK_V1,1,100,1.50
</performance>
";
        assert_eq!(m, expected);
        assert_eq!(symbols_in(&m, "positions"), ["AAPL", "NVDA"]);
        assert_eq!(positions_to_decide(&m), ["AAPL"]);
        assert!(symbols_in(&m, "stocks").is_empty());
        drop(daily);
    }

    #[test]
    fn results_cover_the_last_20_closed_trades_of_each_strategy() {
        let closed: Vec<ClosedTrade> = (0..25)
            .map(|i| ClosedTrade {
                strategy: "ORB_V1".into(),
                closed_at: Utc.with_ymd_and_hms(2026, 11, 1, 15, 0, 0).unwrap() + Duration::days(i),
                // The 5 oldest lose, the 20 newest win.
                net_usd: if i < 5 { d("-10") } else { d("10") },
                cost_usd: d("1000"),
            })
            .collect();
        let m = user_message(&Facts {
            purpose: "MORNING",
            now: Utc.with_ymd_and_hms(2026, 12, 1, 14, 0, 0).unwrap(),
            environment: "VIRTUAL",
            max_positions: 10,
            open_positions: 0,
            entries_left_today: 40,
            max_holding_days: 5,
            max_overnight_exposure_pct: d("100"),
            market: &market(Regime::Range, false, 7, 9),
            stocks: vec![],
            positions: vec![],
            closed,
        });
        assert!(m.contains("\nORB_V1,20,100,1.00\n"), "{m}");
        assert!(
            m.contains("\nbreadth: 7 of 9 approved stocks above their last close\n"),
            "{m}"
        );
    }

    #[test]
    fn a_stock_the_account_is_too_small_for_says_none_and_the_others_their_smallest_target() {
        let stock = |symbol: &'static str, room: Option<Room>| StockFacts {
            symbol,
            earn_days: 9,
            room,
            current: "NO_TRADE".into(),
            ..Default::default()
        };
        let (q, dear) = (
            quote("99.99", "100.01", Some("100")),
            quote("5199", "5201", Some("5200")),
        );
        let fits = Room {
            min_target_pct: d("3.6"),
            widest_stop_pct: d("7.1"),
        };
        let m = user_message(&Facts {
            purpose: "MORNING",
            now: Utc.with_ymd_and_hms(2026, 12, 1, 14, 0, 0).unwrap(),
            environment: "VIRTUAL",
            max_positions: 10,
            open_positions: 0,
            entries_left_today: 40,
            max_holding_days: 5,
            max_overnight_exposure_pct: d("100"),
            market: &market(Regime::Range, false, 0, 0),
            stocks: vec![
                StockFacts {
                    quote: Some(&q),
                    strength: Some(d("93.24")),
                    ..stock("KO", Some(fits))
                },
                StockFacts {
                    quote: Some(&dear),
                    ..stock("BKNG", None)
                },
            ],
            positions: vec![],
            closed: vec![],
        });
        let rows: Vec<&str> = m
            .lines()
            .filter(|l| {
                l.starts_with("symbol,last,chg_pct,gap")
                    || l.starts_with("KO,")
                    || l.starts_with("BKNG,")
            })
            .collect();
        assert_eq!(
            rows,
            [
                STOCK_COLUMNS,
                "KO,100.00,,,,,,,,,,,93.2,9,2.0,3.6,7.1,NO_TRADE",
                "BKNG,5200.00,,,,,,,,,,,,9,3.8,none,,NO_TRADE",
            ]
        );
    }

    #[test]
    fn numbers_round_half_away_from_zero_and_never_show_minus_zero() {
        assert_eq!(num(Some(d("1.005")), 2), "1.01");
        assert_eq!(num(Some(d("-1.005")), 2), "-1.01");
        assert_eq!(num(Some(d("-0.001")), 2), "0.00");
        assert_eq!(num(Some(d("7")), 1), "7.0");
        assert_eq!(num(None, 2), "");
        assert_eq!(field("A,B"), "\"A,B\"");
        assert_eq!(field("BRK.B"), "BRK.B");
    }
}
