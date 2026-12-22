//! Claude picks the day's stocks from the scanner's list (V004): what the service gives the engine, the message
//! the picks call sends, and what the engine hands back for the database.
//!
//! Off unless the environment's scanner Settings turn it on. At 8:45 the engine sends the day's suggestions that
//! still wait, with the same features the morning call uses, and asks for a verdict on each: PICK or PASS. The
//! answer is checked like every other (`ai::validate::validate_picks`): only today's candidates, each once, at most
//! the Settings' number of picks. The service then keeps each verdict and approves the picks for the day
//! (`store::scanner::apply_ai_verdict`), inside the universe cap; a pass still waits for you. The engine itself
//! approves nothing: a pick reaches it like any approval, when the service reads `trd.UniverseEntry` again.
//!
//! One try a day. If the call fails or its answer is refused twice, the list waits for you as it always did.

use chrono::NaiveDate;
use domain::{Bar, Symbol};
use std::fmt::Write;

/// One suggestion Claude may judge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// `trd.ScannerSuggestion.SuggestionId`.
    pub suggestion_id: u128,
    pub symbol: Symbol,
    /// Why the scanner suggested it, in its own words.
    pub why: String,
    /// Earlier sessions' daily bars, oldest first, as far as the database has them.
    pub daily: Vec<Bar>,
}

/// The day's candidates and the Settings that govern the picks, as the service read them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Candidates {
    /// The New York trading day the suggestions are for; `None` before any were read.
    pub day: Option<NaiveDate>,
    /// The environment's Settings let Claude pick.
    pub enabled: bool,
    /// The most picks a day.
    pub max_picks: u32,
    /// Claude has already judged some of this day's suggestions: the day's picks were made, by this run or an
    /// earlier one.
    pub judged: bool,
    /// The suggestions still waiting, best first.
    pub list: Vec<Candidate>,
}

/// Claude's verdict on one candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub suggestion_id: u128,
    pub symbol: Symbol,
    pub pick: bool,
    /// Among the picks, 1 is the most wanted; `None` for a pass.
    pub rank: Option<i32>,
    pub reason: String,
}

/// One checked picks answer, for the service to keep and apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked {
    pub day: NaiveDate,
    pub summary: String,
    /// The picks first, most wanted first, then the passes.
    pub verdicts: Vec<Verdict>,
}

/// What follows the day's facts in the picks call's message: why each candidate was suggested, what is approved
/// already, and the task itself.
pub fn task(
    candidates: &[Candidate],
    approved: &[String],
    held: &[String],
    max_picks: u32,
) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "<scanner>\nsymbol,why_suggested");
    for c in candidates {
        let why = c.why.replace('"', "'").replace(['\n', '\r'], " ");
        let _ = writeln!(s, "{},\"{}\"", c.symbol.as_str(), why);
    }
    let _ = writeln!(s, "</scanner>");
    let list = |v: &[String]| {
        if v.is_empty() {
            "none".to_string()
        } else {
            v.join(", ")
        }
    };
    let _ = writeln!(
        s,
        "<already>\napproved: {}\nheld: {}\n</already>",
        list(approved),
        list(held)
    );
    let _ = writeln!(
        s,
        "<task>\n\
         The stocks above are this morning's scanner candidates. None is approved yet, so none can be traded. Choose \
         the ones worth approving for today: at most {max_picks}. The bot will watch each pick, and at the morning \
         evaluation you will give each a strategy from the catalogue, or NO_TRADE.\n\
         - PICK a stock whose numbers fit one of the catalogue's strategies today. PASS on the rest.\n\
         - PASS when the data is thin, conflicting or stale, when earnings are due within two trading days \
         (earn_days 0 to 2), or when the stock adds little to what is approved or held already.\n\
         - PASS when min_target_pct is none, or more than the stock can plausibly gain while a strategy holds it.\n\
         - A few good picks beat many weak ones. Picking none is acceptable.\n\
         - Give every candidate exactly one verdict. List the picks first, most wanted first, then the passes.\n\
         - Before the open there is no VWAP, relative volume, gap or spread: blank columns are unknown, not zero. \
         The current column is NO_TRADE for every candidate.\n\
         </task>"
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_task_names_every_candidate_and_the_limit() {
        let c = |n: u128, s: &str, why: &str| Candidate {
            suggestion_id: n,
            symbol: Symbol::new(s).unwrap(),
            why: why.into(),
            daily: vec![],
        };
        let t = task(
            &[
                c(1, "NVDA", "Hot by volume #1, \"up\" 3%"),
                c(2, "SHOP", "Top gainer\n#4"),
            ],
            &["AAPL".into()],
            &[],
            7,
        );
        assert!(t.contains("NVDA,\"Hot by volume #1, 'up' 3%\"\n"));
        assert!(t.contains("SHOP,\"Top gainer #4\"\n"));
        assert!(t.contains("approved: AAPL\nheld: none\n"));
        assert!(t.contains("at most 7."));
    }
}
