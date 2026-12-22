//! IBKR's market scanner and daily bars on the market data connection (Doc 2: the scanner runs IBKR's scanners
//! before 9:00; Doc 8, 8.5: daily bars before 9:00 for the scanner and the ATR). Stage 5, B52.
//!
//! * **A scan** is one scanner subscription: the first batch of rows IBKR sends is the answer, and the subscription
//!   is cancelled straight after it (ibapi sends the cancel when the subscription is dropped). US stocks only, in
//!   USD; any other row is left out.
//! * **Daily bars** are TRADES bars of one day, regular hours, through the same [`HistoryBudget`] as the backfill,
//!   so the login's history requests stay inside IBKR's limits (8.5). A bar for today or later is never returned:
//!   before 9:00 today's session hasn't started, and an unfinished day would look like a quiet one.
//!
//! Like the rest of the feed, nothing here can place, modify or cancel an order.

use crate::feed::IbkrFeed;
use crate::pacing::{Request, Size, What};
use crate::stream;
use chrono::{NaiveDate, Utc};
use chrono_tz::America::New_York;
use domain::Symbol;
use futures_util::StreamExt;
use ibapi::contracts::{Contract, SecurityType, TagValue};
use ibapi::market_data::TradingHours;
use ibapi::market_data::historical::{BarSize, BarTimestamp, Duration as IbDuration, WhatToShow};
use ibapi::scanner::{ScannerData, ScannerSubscription};
use ibapi::subscriptions::SubscriptionItem;
use ports::{DailyBar, DailyHistory, FeedError, ScanHit, ScanRequest, ScannerSource};
use rust_decimal::prelude::ToPrimitive;
use std::time::Duration;

/// How long a scan may take to give its first rows.
pub const SCAN_TIMEOUT: Duration = Duration::from_secs(30);

/// The most rows one IBKR scan gives.
pub const MAX_ROWS: u32 = 50;

/// The scanner subscription a [`ScanRequest`] sends: US stocks, the request's location, code and filters.
pub fn subscription_for(r: &ScanRequest) -> ScannerSubscription {
    ScannerSubscription {
        number_of_rows: i32::try_from(r.rows.clamp(1, MAX_ROWS)).unwrap_or(50),
        instrument: Some("STK".into()),
        location_code: Some(r.location.clone()),
        scan_code: Some(r.scan_code.clone()),
        above_price: r.above_price.and_then(|p| p.to_f64()),
        below_price: r.below_price.and_then(|p| p.to_f64()),
        above_volume: r.above_volume.and_then(|v| i32::try_from(v).ok()),
        // Common stock only: no ETFs, funds or ADRs among the candidates.
        stock_type_filter: Some("CORP".into()),
        ..ScannerSubscription::default()
    }
}

/// The filters a [`ScanRequest`] sends beside its subscription, by IBKR's names for them.
pub fn filters_for(r: &ScanRequest) -> Vec<TagValue> {
    [
        ("avgUsdVolumeAbove", r.above_usd_volume),
        ("avgUsdVolumeBelow", r.below_usd_volume),
    ]
    .into_iter()
    .filter_map(|(tag, limit)| {
        limit.map(|usd| TagValue {
            tag: tag.into(),
            value: usd.to_string(),
        })
    })
    .collect()
}

/// The scan's rows as ours: US stocks in USD with a symbol we can keep, best first, each listing once.
pub fn hits_of(scan_code: &str, rows: &[ScannerData]) -> Vec<ScanHit> {
    let mut out: Vec<ScanHit> = Vec::with_capacity(rows.len());
    let mut sorted: Vec<&ScannerData> = rows.iter().collect();
    sorted.sort_by_key(|r| r.rank);
    for r in sorted {
        let c = &r.contract_details.contract;
        let Ok(rank) = u32::try_from(r.rank) else {
            continue;
        };
        if c.security_type != SecurityType::Stock || c.currency != "USD" {
            continue;
        }
        let Ok(symbol) = Symbol::new(&c.symbol.to_string()) else {
            continue;
        };
        if out.iter().any(|h| h.symbol == symbol) {
            continue;
        }
        let primary = match c.primary_exchange.to_string() {
            p if p.is_empty() => c.exchange.to_string(),
            p => p,
        };
        out.push(ScanHit {
            scan_code: scan_code.to_string(),
            rank,
            symbol,
            primary_exchange: if primary == "SMART" {
                String::new()
            } else {
                primary
            },
            currency: "USD".into(),
            con_id: (c.contract_id > 0).then_some(i64::from(c.contract_id)),
        });
    }
    out
}

/// How many calendar days of history cover `sessions` trading sessions, with room for holidays.
pub fn calendar_days_for(sessions: u32) -> i32 {
    let s = i32::try_from(sessions.max(1)).unwrap_or(i32::MAX / 2);
    s.saturating_mul(7) / 5 + 10
}

/// IBKR's daily bars as ours: complete sessions before `today`, consistent prices, the last `sessions` of them,
/// oldest first.
pub fn daily_of(
    bars: &[ibapi::market_data::historical::Bar],
    today: NaiveDate,
    sessions: u32,
) -> Result<Vec<DailyBar>, String> {
    let mut out = Vec::with_capacity(bars.len());
    for b in bars {
        let date = match b.date {
            BarTimestamp::Date(d) => {
                let Some(m) = chrono::Month::try_from(u8::from(d.month()))
                    .ok()
                    .map(|m| m.number_from_month())
                else {
                    continue;
                };
                match NaiveDate::from_ymd_opt(d.year(), m, u32::from(d.day())) {
                    Some(d) => d,
                    None => continue,
                }
            }
            // A daily bar stamped with a time: its New York date.
            BarTimestamp::DateTime(t) => stream::at(t.unix_timestamp() * 1_000)
                .with_timezone(&New_York)
                .date_naive(),
        };
        if date >= today {
            continue;
        }
        let num = |x: f64, what: &str| {
            stream::decimal(x).ok_or_else(|| format!("the {date} bar's {what} isn't a number"))
        };
        let bar = DailyBar {
            date,
            open: num(b.open, "open")?,
            high: num(b.high, "high")?,
            low: num(b.low, "low")?,
            close: num(b.close, "close")?,
            volume: num(b.volume, "volume")?,
        };
        if !bar.is_consistent() {
            return Err(format!("the {date} bar doesn't add up"));
        }
        out.push(bar);
    }
    out.sort_by_key(|b| b.date);
    out.dedup_by_key(|b| b.date);
    let keep = usize::try_from(sessions).unwrap_or(usize::MAX);
    if out.len() > keep {
        out.drain(..out.len() - keep);
    }
    Ok(out)
}

impl ScannerSource for IbkrFeed {
    async fn scan(&self, request: &ScanRequest) -> Result<Vec<ScanHit>, FeedError> {
        let code = &request.scan_code;
        let sub = subscription_for(request);
        let mut s = self
            .client()
            .scanner_subscription(&sub, &filters_for(request))
            .await
            .map_err(|e| FeedError(format!("scan {code}: {e}")))?;
        let first = tokio::time::timeout(SCAN_TIMEOUT, async {
            loop {
                match s.next().await {
                    Some(Ok(SubscriptionItem::Data(rows))) => return Ok(rows),
                    // Warnings on the way (a farm connecting, for example) aren't the answer.
                    Some(Ok(SubscriptionItem::Notice(_))) => continue,
                    Some(Err(e)) => return Err(format!("{e}")),
                    None => return Err("the scan ended without rows".to_string()),
                }
            }
        })
        .await;
        // Dropping the subscription cancels it at Gateway; cancel now too, so it ends before this returns.
        s.cancel().await;
        match first {
            Ok(Ok(rows)) => Ok(hits_of(code, &rows)),
            Ok(Err(e)) => Err(FeedError(format!("scan {code}: {e}"))),
            Err(_) => Err(FeedError(format!("scan {code}: no answer in time"))),
        }
    }
}

impl DailyHistory for IbkrFeed {
    async fn daily_bars(&self, symbol: &Symbol, sessions: u32) -> Result<Vec<DailyBar>, FeedError> {
        if sessions == 0 {
            return Ok(Vec::new());
        }
        let _open = self.open_history().await?;
        let request = Request {
            contract_id: 0,
            exchange: "SMART".into(),
            what: What::Trades,
            params: format!("{symbol} daily {sessions} RTH"),
            size: Size::Large,
        };
        self.wait_for_budget(request).await;
        let contract: Contract = crate::feed::contract_for(symbol);
        let fetch = self
            .client()
            .historical_data(&contract, BarSize::Day)
            .what_to_show(WhatToShow::Trades)
            .trading_hours(TradingHours::Regular)
            .duration(IbDuration::days(calendar_days_for(sessions)))
            .fetch();
        let data = tokio::time::timeout(self.history_timeout(), fetch)
            .await
            .map_err(|_| FeedError(format!("daily bars for {symbol}: no answer in time")))?
            .map_err(|e| FeedError(format!("daily bars for {symbol}: {e}")))?;
        let now = self.now_ms();
        let today = stream::at(now).with_timezone(&New_York).date_naive();
        daily_of(&data.bars, today, sessions)
            .map_err(|e| FeedError(format!("daily bars for {symbol}: {e}")))
    }
}

/// Today's date in New York, from the PC's clock.
pub fn ny_today() -> NaiveDate {
    Utc::now().with_timezone(&New_York).date_naive()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ibapi::contracts::ContractDetails;
    use ibapi::market_data::historical::Bar as IbBar;
    use rust_decimal::Decimal;

    fn row(rank: i32, symbol: &str, sec: SecurityType, ccy: &str, primary: &str) -> ScannerData {
        let mut c = Contract::stock(symbol).build();
        c.security_type = sec;
        c.currency = ccy.into();
        c.primary_exchange = primary.into();
        c.contract_id = 100 + rank;
        ScannerData {
            rank,
            contract_details: ContractDetails {
                contract: c,
                ..ContractDetails::default()
            },
            leg: String::new(),
        }
    }

    #[test]
    fn a_request_asks_for_us_common_stock_with_its_filters() {
        let s = subscription_for(&ScanRequest {
            scan_code: "HOT_BY_VOLUME".into(),
            location: "STK.US.MAJOR".into(),
            rows: 80,
            above_price: Some(Decimal::new(5, 0)),
            below_price: Some(Decimal::new(500, 0)),
            above_volume: Some(200_000),
            above_usd_volume: None,
            below_usd_volume: None,
        });
        assert_eq!(s.number_of_rows, 50, "IBKR gives 50 at most");
        assert_eq!(s.instrument.as_deref(), Some("STK"));
        assert_eq!(s.location_code.as_deref(), Some("STK.US.MAJOR"));
        assert_eq!(s.scan_code.as_deref(), Some("HOT_BY_VOLUME"));
        assert_eq!((s.above_price, s.below_price), (Some(5.0), Some(500.0)));
        assert_eq!(s.above_volume, Some(200_000));
        assert_eq!(s.stock_type_filter.as_deref(), Some("CORP"));
        let none = subscription_for(&ScanRequest {
            scan_code: "TOP_PERC_GAIN".into(),
            location: "STK.US.MAJOR".into(),
            rows: 0,
            above_price: None,
            below_price: None,
            above_volume: None,
            above_usd_volume: None,
            below_usd_volume: None,
        });
        assert_eq!(none.number_of_rows, 1);
        assert_eq!((none.above_price, none.above_volume), (None, None));
    }

    #[test]
    fn only_us_stocks_in_usd_come_back_best_first_and_once() {
        let rows = vec![
            row(2, "MSFT", SecurityType::Stock, "USD", "NASDAQ"),
            row(0, "AAPL", SecurityType::Stock, "USD", "NASDAQ"),
            row(1, "SHOP", SecurityType::Stock, "CAD", "TSE"),
            row(3, "ES", SecurityType::Future, "USD", "CME"),
            row(4, "AAPL", SecurityType::Stock, "USD", "NASDAQ"),
            row(5, "BRK B", SecurityType::Stock, "USD", "NYSE"),
            row(-1, "BAD", SecurityType::Stock, "USD", "NYSE"),
            row(6, "IBM", SecurityType::Stock, "USD", ""),
        ];
        let h = hits_of("HOT_BY_VOLUME", &rows);
        let got: Vec<_> = h
            .iter()
            .map(|h| (h.rank, h.symbol.as_str(), h.primary_exchange.as_str()))
            .collect();
        assert_eq!(
            got,
            [(0, "AAPL", "NASDAQ"), (2, "MSFT", "NASDAQ"), (6, "IBM", "")]
        );
        assert!(h.iter().all(|h| h.scan_code == "HOT_BY_VOLUME"));
        assert_eq!(h[0].con_id, Some(100));
    }

    fn ib(date: (i32, u8, u8), o: f64, hi: f64, lo: f64, c: f64, v: f64) -> IbBar {
        let d =
            time::Date::from_calendar_date(date.0, time::Month::try_from(date.1).unwrap(), date.2)
                .unwrap();
        IbBar {
            date: BarTimestamp::Date(d),
            open: o,
            high: hi,
            low: lo,
            close: c,
            volume: v,
            wap: 0.0,
            count: 1,
        }
    }

    #[test]
    fn daily_bars_stop_before_today_and_keep_the_last_ones() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let bars = vec![
            ib((2026, 11, 30), 10.0, 11.0, 9.0, 10.5, 1000.0),
            ib((2026, 11, 25), 10.0, 11.0, 9.0, 10.5, 900.0),
            ib((2026, 11, 27), 10.0, 11.0, 9.0, 10.5, 800.0),
            ib((2026, 12, 1), 10.0, 11.0, 9.0, 10.5, 5.0),
        ];
        let d = daily_of(&bars, today, 2).unwrap();
        let dates: Vec<_> = d.iter().map(|b| b.date.to_string()).collect();
        assert_eq!(dates, ["2026-11-27", "2026-11-30"]);
        assert_eq!(d[1].volume, Decimal::new(1000, 0));
        assert!(
            daily_of(&[ib((2026, 11, 30), 10.0, 9.0, 9.5, 10.5, 1.0)], today, 5).is_err(),
            "high below low"
        );
        assert!(
            daily_of(
                &[ib((2026, 11, 30), f64::NAN, 11.0, 9.0, 10.5, 1.0)],
                today,
                5
            )
            .is_err()
        );
        assert!(daily_of(&bars, today, 0).unwrap().is_empty());
    }

    #[test]
    fn history_covers_the_sessions_with_room_for_holidays() {
        assert_eq!(calendar_days_for(20), 38);
        assert_eq!(calendar_days_for(1), 11);
        assert!(calendar_days_for(u32::MAX) > 0);
    }
}
