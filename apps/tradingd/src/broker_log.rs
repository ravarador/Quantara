//! What a broker account's day leaves in the database beside its books (the Paper desk stage, part 3): the
//! order number IBKR knows each order by (`trd.BrokerOrder`, Doc 8, 8.6), every check of the account with IBKR
//! and the differences it found (`trd.ReconciliationRun`, `trd.ReconciliationDiff`, 8.8), and the shadow
//! simulator's comparison rows (`trd.SimShadow`, Doc 9, 9.10).

use broker_ibkr::adapter::SaveOrderId;
use chrono::{DateTime, TimeDelta, Utc};
use engine::engine::Checked;
use engine::reconciler::Difference;
use engine::shadow::{self, Seen, basis_name};
use sha2::{Digest, Sha256};
use std::sync::mpsc;
use std::time::Duration;
use store::book as rows;
use store::broker_order::{self, Session};
use store::recon::{DiffRow, OpenDiff, RunRow};
use store::shadow::{Filled, ShadowRow};

/// How long an order waits for its number to be saved. After that it isn't sent.
pub const SAVE_WAIT: Duration = Duration::from_secs(10);

type Ask = (u128, i32, mpsc::Sender<Result<(), String>>);

/// The adapter's hook that saves an order's number before the order is sent. The hook isn't async, so a thread
/// of its own, with its own connection, does the writing and the order waits for its answer, at most
/// [`SAVE_WAIT`]. Any error stops the order: a number that isn't saved is never used.
///
/// A save that fails drops the connection; the next one connects again.
pub fn order_id_saver(settings: store::Settings, session: Session) -> SaveOrderId {
    let (tx, rx) = mpsc::channel::<Ask>();
    std::thread::Builder::new()
        .name("order-ids".into())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                // Without a runtime every ask is answered by its sender going away: no order is sent.
                return;
            };
            let mut conn: Option<store::Client> = None;
            for (intent, order_id, answer) in rx {
                let saved = rt.block_on(async {
                    if conn.is_none() {
                        conn = Some(
                            store::connect(&settings)
                                .await
                                .map_err(|e| format!("the database: {e}"))?,
                        );
                    }
                    let Some(c) = conn.as_mut() else {
                        return Err("no database connection".to_string());
                    };
                    broker_order::save(c, &session, intent, order_id)
                        .await
                        .map_err(|e| e.to_string())
                });
                if saved.is_err() {
                    conn = None;
                }
                // The order gave up waiting: nothing to tell.
                let _ = answer.send(saved);
            }
        })
        .ok();
    let tx = std::sync::Mutex::new(tx);
    Box::new(move |intent, order_id| {
        let (answer, saved) = mpsc::channel();
        tx.lock()
            .map_err(|_| "the order number writer stopped".to_string())?
            .send((intent.as_u128(), order_id, answer))
            .map_err(|_| "the order number writer stopped".to_string())?;
        saved
            .recv_timeout(SAVE_WAIT)
            .map_err(|_| "the order number wasn't saved in time".to_string())?
    })
}

fn id_of(parts: &[&[u8]]) -> u128 {
    let mut h = Sha256::new();
    for p in parts {
        h.update(u64::try_from(p.len()).unwrap_or(u64::MAX).to_be_bytes());
        h.update(p);
    }
    let mut first = [0u8; 16];
    first.copy_from_slice(&h.finalize()[..16]);
    u128::from_be_bytes(first)
}

type Key = (String, Option<String>, String, String);

/// Turns a broker account's checks into the rows to save, one run per check.
///
/// A difference stays open until you resolve it, and the next check finds it again. It is saved once: a
/// difference with the same kind, stock and texts as an open one is not written a second time, so a run's
/// `DiffCount` is the number of differences that are new with it. [`RunLog::seed`] tells it which are open, at a
/// start and after one is resolved.
pub struct RunLog {
    account: u128,
    env: rows::Env,
    started: DateTime<Utc>,
    count: u64,
    open: Vec<Key>,
}

impl RunLog {
    /// `started`: when this run of the service started, which makes its run ids its own.
    pub fn new(account: u128, env: rows::Env, started: DateTime<Utc>, open: &[OpenDiff]) -> RunLog {
        let mut log = RunLog {
            account,
            env,
            started,
            count: 0,
            open: Vec::new(),
        };
        log.seed(open);
        log
    }

    /// The differences the database holds as open ([`store::recon::open_diffs`]).
    pub fn seed(&mut self, open: &[OpenDiff]) {
        self.open = open
            .iter()
            .map(|d| {
                (
                    d.kind.clone(),
                    d.symbol.clone(),
                    d.expected.clone(),
                    d.actual.clone(),
                )
            })
            .collect();
    }

    pub fn rows(&mut self, checked: &[Checked]) -> Vec<RunRow> {
        checked.iter().map(|c| self.row(c)).collect()
    }

    fn row(&mut self, c: &Checked) -> RunRow {
        self.count += 1;
        let run_id = id_of(&[
            b"recon-run",
            &self.account.to_be_bytes(),
            &self.started.timestamp_millis().to_be_bytes(),
            &self.count.to_be_bytes(),
        ]);
        let mut diffs = Vec::new();
        for d in &c.round.differences {
            let key = key_of(d);
            if self.open.contains(&key) {
                continue;
            }
            diffs.push(DiffRow {
                diff_id: id_of(&[
                    b"recon-diff",
                    &run_id.to_be_bytes(),
                    &u64::try_from(diffs.len()).unwrap_or(u64::MAX).to_be_bytes(),
                ]),
                kind: key.0.clone(),
                symbol: key.1.clone(),
                expected: key.2.clone(),
                actual: key.3.clone(),
            });
            self.open.push(key);
        }
        RunRow {
            run_id,
            account_id: self.account,
            env: self.env.name().into(),
            trigger: c.round.why.db_name().into(),
            started_utc: c.at,
            finished_utc: c.at,
            result: c.round.outcome.db_name().into(),
            diffs,
        }
    }
}

/// As the table keeps a difference: texts cut to its 400 characters.
fn key_of(d: &Difference) -> Key {
    let cut = |s: &str| s.chars().take(400).collect::<String>();
    (
        d.kind.db_name().to_string(),
        d.symbol.clone(),
        cut(&d.expected),
        cut(&d.actual),
    )
}

/// The shadow simulator's rows as the table keeps them. `epoch`: the desk's ([`engine::desk::Desk::epoch`]),
/// which the rows' times count from.
pub fn shadow_rows(env: rows::Env, epoch: DateTime<Utc>, taken: &[shadow::Row]) -> Vec<ShadowRow> {
    let at = |ms: i64| epoch + TimeDelta::milliseconds(ms);
    let filled = |s: &Seen| Filled {
        first_fill_utc: at(s.first_fill_ms),
        qty: s.qty,
        avg_price: s.avg_price,
    };
    taken
        .iter()
        .map(|r| ShadowRow {
            intent: r.intent.as_u128(),
            env: env.name().into(),
            version: rows::SIM_MODEL.into(),
            // The simulator names the rule of every fill it predicts, so the two come together.
            predicted: r
                .predicted
                .as_ref()
                .zip(r.basis)
                .map(|(p, b)| (filled(p), basis_name(b).to_string())),
            actual: r.actual.as_ref().map(filled),
            ended_utc: at(r.ended_ms),
        })
        .collect()
}
