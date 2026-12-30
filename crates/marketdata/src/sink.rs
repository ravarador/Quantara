//! [`Sink`] on SQL Server, through `store` as `app_engine` (Doc 3): bars into `md.Bar5s` and `md.Bar1m`, gaps into
//! `md.DataGap`, each gap under its own new id, and the backfill's bars with the gap marked, in one transaction.
//!
//! Instruments are found by symbol in `ref.Instrument` (a US stock in US dollars, or the currency pair) and kept;
//! one the database doesn't know is skipped and counted, so a missing row never stops the other writes.

use crate::hub::GapKey;
use crate::run::{Batch, Sink, SinkError};
use domain::{Bar, PriceLabel, Symbol};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use store::md::{self, BarRow, Source};

/// The store's side of the hub.
pub struct StoreSink {
    pool: store::Pool,
    ids: tokio::sync::Mutex<HashMap<Symbol, u128>>,
    gaps: Mutex<HashMap<GapKey, u128>>,
    /// Bars of instruments `ref.Instrument` doesn't have.
    pub unknown: AtomicU64,
}

impl StoreSink {
    pub fn new(pool: store::Pool) -> Self {
        StoreSink {
            pool,
            ids: tokio::sync::Mutex::new(HashMap::new()),
            gaps: Mutex::new(HashMap::new()),
            unknown: AtomicU64::new(0),
        }
    }

    /// The gap's row id; made once per gap, so a retried write finds the same row.
    pub fn gap_id(&self, key: GapKey) -> u128 {
        *self
            .gaps
            .lock()
            .unwrap()
            .entry(key)
            .or_insert_with(|| uuid::Uuid::new_v4().as_u128())
    }

    async fn client(&self) -> Result<store::Pooled<'_>, SinkError> {
        self.pool.get().await.map_err(|e| SinkError(e.to_string()))
    }

    /// The ids of `symbols`, from the cache or the database.
    async fn ids(
        &self,
        c: &mut store::Client,
        symbols: impl Iterator<Item = &Symbol>,
    ) -> Result<HashMap<Symbol, u128>, SinkError> {
        let mut known = self.ids.lock().await;
        let missing: Vec<&str> = symbols
            .filter(|s| !known.contains_key(*s))
            .map(Symbol::as_str)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if !missing.is_empty() {
            for (s, id) in md::instrument_ids(c, &missing).await.map_err(err)? {
                if let Ok(s) = Symbol::new(&s) {
                    known.insert(s, id);
                }
            }
        }
        Ok(known.clone())
    }

    fn rows(&self, ids: &HashMap<Symbol, u128>, bars: &[Bar]) -> Vec<BarRow> {
        let mut out = Vec::with_capacity(bars.len());
        for b in bars {
            match ids.get(&b.symbol) {
                Some(id) => out.push(row(*id, b)),
                None => {
                    self.unknown.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        out
    }
}

fn err(e: store::StoreError) -> SinkError {
    SinkError(e.to_string())
}

/// A bar as `md` stores it.
pub fn row(instrument_id: u128, b: &Bar) -> BarRow {
    BarRow {
        instrument_id,
        start: b.start,
        open: b.open,
        high: b.high,
        low: b.low,
        close: b.close,
        volume: b.volume,
        label: match b.label {
            PriceLabel::Live => "LIVE",
            PriceLabel::Delayed => "DELAYED",
            // Simulated prices never come from the feed; the table refuses the label if one ever did.
            PriceLabel::Historical | PriceLabel::Simulated => "HISTORICAL",
        },
    }
}

impl Sink for StoreSink {
    async fn write(&self, batch: &Batch) -> Result<(), SinkError> {
        let mut c = self.client().await?;
        let symbols = batch
            .bars_5s
            .iter()
            .chain(&batch.bars_1m)
            .map(|b| &b.symbol)
            .chain(batch.gaps.iter().map(|g| &g.symbol));
        let ids = self.ids(&mut c, symbols).await?;
        // Gaps first: they matter most, and the backfill looks for them.
        for g in &batch.gaps {
            let instrument = ids.get(&g.symbol).copied();
            if instrument.is_none() {
                self.unknown.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            md::open_gap(
                &mut c,
                self.gap_id(g.key),
                instrument,
                g.from,
                Some(g.to),
                g.reason.db_name(),
            )
            .await
            .map_err(err)?;
        }
        md::insert_bars_1m(&mut c, &self.rows(&ids, &batch.bars_1m), Source::Rt5sAgg)
            .await
            .map_err(err)?;
        md::insert_bars_5s(&mut c, &self.rows(&ids, &batch.bars_5s))
            .await
            .map_err(err)?;
        Ok(())
    }

    async fn backfilled(&self, key: GapKey, bars: &[Bar]) -> Result<(), SinkError> {
        let mut c = self.client().await?;
        let ids = self.ids(&mut c, bars.iter().map(|b| &b.symbol)).await?;
        md::backfilled(&mut c, self.gap_id(key), &self.rows(&ids, bars))
            .await
            .map_err(err)?;
        Ok(())
    }
}

/// [`crate::scanner::ScanStore`] on SQL Server, through `store` as `app_engine`.
pub struct StoreScan {
    pool: store::Pool,
}

impl StoreScan {
    pub fn new(pool: store::Pool) -> Self {
        StoreScan { pool }
    }

    pub(crate) async fn pooled(&self) -> Result<store::Pooled<'_>, String> {
        self.pool.get().await.map_err(|e| e.to_string())
    }
}

fn text_err(e: store::StoreError) -> String {
    e.to_string()
}

impl crate::scanner::ScanStore for StoreScan {
    async fn expire(&self) -> Result<u64, String> {
        let mut c = self.pooled().await?;
        store::scanner::expire_suggestions(&mut c)
            .await
            .map_err(text_err)
    }

    async fn settings(&self, env: &'static str) -> Result<Option<String>, String> {
        let mut c = self.pooled().await?;
        store::scanner::settings_part(&mut c, env, "$.scanner")
            .await
            .map_err(text_err)
    }

    async fn context(
        &self,
        env: &'static str,
        day: chrono::NaiveDate,
    ) -> Result<(Vec<u128>, Vec<(u128, String)>), String> {
        let mut c = self.pooled().await?;
        let x = store::scanner::scan_context(&mut c, env, day)
            .await
            .map_err(text_err)?;
        Ok((x.bots.into_iter().map(|(b, _)| b).collect(), x.taken))
    }

    async fn instruments(&self, hits: &[ports::ScanHit]) -> Result<Vec<Option<u128>>, String> {
        let mut c = self.pooled().await?;
        let found: Vec<store::scanner::Found<'_>> = hits
            .iter()
            .map(|h| store::scanner::Found {
                symbol: h.symbol.as_str(),
                primary_exchange: &h.primary_exchange,
                con_id: h.con_id,
            })
            .collect();
        let rows = store::scanner::ensure_instruments(&mut c, &found, "scanner")
            .await
            .map_err(text_err)?;
        Ok(rows
            .into_iter()
            .map(|i| i.map(|i| i.instrument_id))
            .collect())
    }

    async fn keep_daily(&self, instrument: u128, bars: &[ports::DailyBar]) -> Result<(), String> {
        let mut c = self.pooled().await?;
        let rows: Vec<store::scanner::DailyRow> = bars
            .iter()
            .map(|b| store::scanner::DailyRow {
                date: b.date,
                open: b.open,
                high: b.high,
                low: b.low,
                close: b.close,
                volume: b.volume,
            })
            .collect();
        store::scanner::insert_daily(&mut c, instrument, &rows)
            .await
            .map(|_| ())
            .map_err(text_err)
    }

    async fn releases(
        &self,
        instruments: &[u128],
        from: chrono::NaiveDate,
    ) -> Result<HashMap<u128, Vec<calendar::earnings::Release>>, String> {
        let mut c = self.pooled().await?;
        let rows = store::earnings::upcoming(&mut c, from, Some(instruments))
            .await
            .map_err(text_err)?;
        Ok(crate::earnings::releases_of(&rows))
    }

    async fn write(
        &self,
        env: &'static str,
        bot: u128,
        day: chrono::NaiveDate,
        picks: &[crate::scanner::Pick],
    ) -> Result<u64, String> {
        let mut c = self.pooled().await?;
        let rows: Vec<store::scanner::NewSuggestion> = picks
            .iter()
            .map(|p| store::scanner::NewSuggestion {
                instrument_id: p.instrument_id,
                scan_code: p.scan_code.clone(),
                rank: p.rank,
                metrics_json: p.metrics_json.clone(),
                reason: p.reason.clone(),
            })
            .collect();
        store::scanner::write_suggestions(&mut c, env, bot, day, &rows)
            .await
            .map_err(text_err)
    }
}
