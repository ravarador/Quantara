//! Claude's picks from the scanner's list, on the service's side (V004): reading the day's candidates and the
//! Settings for the engine, and keeping the verdicts the engine hands back.
//!
//! * **Read** every poll: whether the environment's scanner Settings let Claude pick, how many, and the day's
//!   suggestions that still wait. The engine hears of them when they change, each candidate with the daily bars
//!   the database has for it (the scanner kept them), so the picks call sees the same features as the morning's.
//! * **Kept** once the engine has a checked answer: each verdict goes to `trd.ScannerSuggestion`, and a pick is
//!   approved for the day in the same transaction (`store::scanner::apply_ai_verdict`). The universe cap holds: a
//!   pick with no room stays a suggestion. Keeping the same answer again changes nothing.

use crate::day::Reads;
use chrono::NaiveDate;
use domain::Symbol;
use engine::driver::Input;
use engine::picks::{Candidate, Candidates, Picked, Verdict};
use store::scanner::AiApplied;
use tokio::sync::mpsc;
use tracing::{info, warn};

/// One suggestion that still waits, as the database has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub suggestion_id: u128,
    pub symbol: Symbol,
    pub instrument_id: u128,
    /// Why the scanner suggested it.
    pub why: String,
}

/// What a poll reads for the picks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PickList {
    /// The environment's scanner Settings let Claude pick.
    pub enabled: bool,
    pub max_picks: u32,
    /// Claude has already judged some of the day's suggestions.
    pub judged: bool,
    /// The suggestions still waiting that Claude hasn't judged, best first.
    pub waiting: Vec<Waiting>,
}

/// The poll's side: reads the day's list and tells the engine when it differs from `last`. False when the engine
/// is gone.
pub(crate) async fn poll<S: Reads>(
    store: &S,
    who: &'static str,
    bot: u128,
    day: NaiveDate,
    inputs: &mpsc::Sender<Input>,
    last: &mut Option<(NaiveDate, PickList)>,
    problems: &mut Vec<String>,
) -> bool {
    let list = match store.candidates(bot, day).await {
        Ok(l) => l,
        Err(e) => {
            problems.push(format!("Claude's candidates: {e}"));
            return true;
        }
    };
    if last.as_ref().is_some_and(|(d, l)| *d == day && *l == list) {
        return true;
    }
    // The bars only when they will be used: the call is made once, on a list that still waits.
    let wanted = list.enabled && !list.judged;
    let mut out = Vec::new();
    if wanted {
        let ids: Vec<u128> = list.waiting.iter().map(|w| w.instrument_id).collect();
        match store.earnings(&ids, day).await {
            Ok(by) => {
                for w in &list.waiting {
                    let r = by.get(&w.instrument_id).cloned().unwrap_or_default();
                    if inputs
                        .send(Input::Earnings(w.symbol.clone(), r))
                        .await
                        .is_err()
                    {
                        return false;
                    }
                }
            }
            Err(e) => {
                problems.push(format!("the candidates' earnings dates: {e}"));
                return true;
            }
        }
        for w in &list.waiting {
            match store
                .history(&w.symbol, w.instrument_id, day, crate::day::DAILY_SESSIONS)
                .await
            {
                Ok(h) => out.push(Candidate {
                    suggestion_id: w.suggestion_id,
                    symbol: w.symbol.clone(),
                    why: w.why.clone(),
                    daily: h.daily.into_iter().map(|(_, b)| b).collect(),
                }),
                Err(e) => {
                    problems.push(format!("{}'s history: {e}", w.symbol));
                    return true;
                }
            }
        }
    }
    info!(
        event = "AI_CANDIDATES_READ",
        env = who,
        enabled = list.enabled,
        judged = list.judged,
        waiting = list.waiting.len(),
        max_picks = list.max_picks,
        "the suggestions Claude may judge"
    );
    let c = Candidates {
        day: Some(day),
        enabled: list.enabled,
        max_picks: list.max_picks,
        judged: list.judged,
        list: out,
    };
    if inputs.send(Input::Candidates(c)).await.is_err() {
        return false;
    }
    *last = Some((day, list));
    true
}

/// What keeping one answer did, for the log and the message to you.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Kept {
    pub approved: Vec<String>,
    /// Picks that weren't approved, each with why.
    pub not_approved: Vec<(String, String)>,
    pub passed: usize,
}

impl Kept {
    /// One line for you: what Claude picked, and what it couldn't have.
    pub fn words(&self, env: &str) -> String {
        let mut s = if self.approved.is_empty() {
            format!("Claude picked no stocks for {env} today")
        } else {
            format!(
                "Claude picked {} for {env} today: {}",
                if self.approved.len() == 1 {
                    "1 stock".to_string()
                } else {
                    format!("{} stocks", self.approved.len())
                },
                self.approved.join(", ")
            )
        };
        s.push_str(&format!(", and passed on {}.", self.passed));
        if !self.not_approved.is_empty() {
            let list: Vec<String> = self
                .not_approved
                .iter()
                .map(|(sym, why)| format!("{sym} ({why})"))
                .collect();
            s.push_str(&format!(" Not approved: {}.", list.join(", ")));
        }
        s
    }
}

/// Keeps every verdict of one answer, the picks in their order. An error stops it; trying again later is safe.
pub(crate) async fn keep<S: Reads>(
    store: &S,
    who: &'static str,
    bot: u128,
    p: &Picked,
) -> Result<Kept, String> {
    let mut k = Kept::default();
    for v in &p.verdicts {
        let applied = store.apply_verdict(bot, v).await?;
        let name = v.symbol.as_str().to_string();
        match applied {
            AiApplied::Approved(_) => k.approved.push(name),
            AiApplied::Kept(_) if !v.pick => k.passed += 1,
            AiApplied::Kept(_) => k
                .not_approved
                .push((name, "you had already decided".into())),
            AiApplied::Have(_) => k.not_approved.push((name, "already approved".into())),
            AiApplied::Full(_, cap) => k
                .not_approved
                .push((name, format!("the universe is full at {cap} stocks"))),
            AiApplied::PastDay(_) => k.not_approved.push((name, "its day has passed".into())),
            // Kept by an earlier try of this same answer: nothing to say twice.
            AiApplied::Already(_) => {}
            AiApplied::NoSuchSuggestion => {
                warn!(event = "AI_VERDICT_LOST", env = who, symbol = %v.symbol, "no such suggestion for Claude's verdict");
            }
        }
    }
    info!(
        event = "AI_PICKS_KEPT",
        env = who,
        session = %p.day,
        approved = ?k.approved,
        not_approved = ?k.not_approved,
        passed = k.passed,
        "Claude's verdicts on the scanner's list"
    );
    Ok(k)
}

/// The store's side of [`Reads::candidates`], shared by every environment's SQL store.
pub(crate) async fn read(
    c: &mut store::Client,
    env: &str,
    bot: u128,
    day: NaiveDate,
) -> Result<PickList, String> {
    let text = |e: store::StoreError| e.to_string();
    let json = store::scanner::settings_part(c, env, "$.scanner")
        .await
        .map_err(text)?;
    let s = marketdata::scanner::Settings::from_json(json.as_deref())?;
    if !s.ai_picks {
        return Ok(PickList {
            max_picks: s.ai_max_picks,
            ..PickList::default()
        });
    }
    let (list, judged) = store::scanner::ai_candidates(c, bot, day)
        .await
        .map_err(text)?;
    let waiting = list
        .into_iter()
        .filter_map(|x| {
            Some(Waiting {
                suggestion_id: x.suggestion_id,
                symbol: Symbol::new(&x.instrument.symbol).ok()?,
                instrument_id: x.instrument.instrument_id,
                why: x.reason,
            })
        })
        .collect();
    Ok(PickList {
        enabled: true,
        max_picks: s.ai_max_picks,
        judged: judged > 0,
        waiting,
    })
}

/// The store's side of [`Reads::apply_verdict`].
pub(crate) async fn apply(
    c: &mut store::Client,
    env: &str,
    bot: u128,
    v: &Verdict,
) -> Result<AiApplied, String> {
    store::scanner::apply_ai_verdict(c, env, bot, v.suggestion_id, v.pick, v.rank, &v.reason)
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_says_what_was_picked_and_what_wasnt_approved() {
        let k = Kept {
            approved: vec!["NVDA".into(), "SHOP".into()],
            not_approved: vec![("XYZ".into(), "the universe is full at 45 stocks".into())],
            passed: 40,
        };
        assert_eq!(
            k.words("Virtual"),
            "Claude picked 2 stocks for Virtual today: NVDA, SHOP, and passed on 40. Not approved: XYZ (the universe is full at 45 stocks)."
        );
        let none = Kept {
            passed: 3,
            ..Kept::default()
        };
        assert_eq!(
            none.words("Paper"),
            "Claude picked no stocks for Paper today, and passed on 3."
        );
    }
}
