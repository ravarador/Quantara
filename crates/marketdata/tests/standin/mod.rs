//! What the scanner's and the wide search's tests share: a database in memory.

use calendar::earnings::Release;
use chrono::NaiveDate;
use domain::Symbol;
use marketdata::scanner::{Pick, ScanStore};
use ports::{DailyBar, ScanHit};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

pub fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

pub fn date(s: &str) -> NaiveDate {
    s.parse().unwrap()
}

pub fn sym(s: &str) -> Symbol {
    Symbol::new(s).unwrap()
}

#[derive(Default)]
pub struct Memory {
    pub settings: HashMap<&'static str, String>,
    pub bots: HashMap<&'static str, Vec<u128>>,
    pub approved: Vec<(u128, String)>,
    pub instruments: BTreeMap<String, u128>,
    pub daily: HashMap<u128, Vec<DailyBar>>,
    pub releases: HashMap<u128, Vec<Release>>,
    /// (env, bot, day, symbol id) -> pick
    pub suggestions: BTreeMap<(&'static str, u128, NaiveDate, u128), Pick>,
    pub expired: u64,
    /// Symbols stored under another IBKR contract.
    pub renumbered: Vec<String>,
    /// The database answers nothing about instruments.
    pub down: bool,
}

#[derive(Default)]
pub struct Store(pub Mutex<Memory>);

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
    async fn instruments(&self, hits: &[ScanHit]) -> Result<Vec<Option<u128>>, String> {
        let mut m = self.0.lock().unwrap();
        if m.down {
            return Err("the connection was lost".into());
        }
        let next = m.instruments.len() as u128 + 1;
        Ok(hits
            .iter()
            .enumerate()
            .map(|(i, h)| {
                let symbol = h.symbol.as_str().to_string();
                if m.renumbered.contains(&symbol) {
                    return None;
                }
                Some(*m.instruments.entry(symbol).or_insert(next + i as u128))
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
