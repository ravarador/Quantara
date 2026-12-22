//! The strategy catalogue the model chooses from (Doc 5, 5.7; Doc 6, 6.5).
//!
//! Built from the strategy crate's own catalogue, so the schema, the prompt text and the validator check exactly
//! the envelopes the strategies themselves enforce: the same names, ranges, steps and defaults. Only the plain-words
//! meaning of each parameter, for the prompt, is kept here, and a test checks that every parameter has one.

use domain::{Horizon, ParamRange};
use rust_decimal::Decimal;
use std::fmt;

/// The model's code for "no new entries in this stock today". Always allowed, never takes parameters.
pub const NO_TRADE: &str = "NO_TRADE";

/// What each parameter means, in the prompt's words. Every parameter of every strategy has exactly one line, which its
/// versions share.
const MEANINGS: &[(&str, &str, &str)] = &[
    (
        "ORB",
        "range_minutes",
        "length of the opening range in minutes",
    ),
    (
        "ORB",
        "rel_volume",
        "minimum volume against the same minutes over the last 10 sessions",
    ),
    (
        "ORB",
        "deadline_minute",
        "no new entry after this many minutes from the open (30 is 10:00, 120 is 11:30)",
    ),
    (
        "ORB",
        "stop_at_mid",
        "0 puts the stop at the range's low, 1 at its midpoint",
    ),
    (
        "ORB",
        "max_stop_pct",
        "skip the trade if the stop is more than this % below the entry",
    ),
    ("ORB", "target_r", "target as a multiple of the risk (R)"),
    (
        "VWAP_RECLAIM",
        "min_minutes_below",
        "minutes in a row the stock must have closed below VWAP first",
    ),
    (
        "VWAP_RECLAIM",
        "rel_volume",
        "minimum volume against the same minutes over the last 10 sessions",
    ),
    (
        "VWAP_RECLAIM",
        "lookback_bars",
        "1-minute bars searched for the lowest low, which is the stop",
    ),
    (
        "VWAP_RECLAIM",
        "max_stop_pct",
        "skip the trade if the stop is more than this % below the entry",
    ),
    (
        "VWAP_RECLAIM",
        "target_r",
        "target as a multiple of the risk (R)",
    ),
    (
        "VWAP_RECLAIM",
        "deadline_minute",
        "no new entry after this many minutes from the open (90 is 11:00, 300 is 14:30)",
    ),
    (
        "TREND_PULLBACK",
        "rsi2_max",
        "buy only when RSI(2) is below this",
    ),
    (
        "TREND_PULLBACK",
        "strength_min",
        "buy only when the stock's strength is above this",
    ),
    (
        "TREND_PULLBACK",
        "atr_mult",
        "stop distance in multiples of the 14-day ATR",
    ),
    (
        "TREND_PULLBACK",
        "trail_atr",
        "trailing stop distance under the highest daily close in multiples of the 14-day ATR, once 1R is reached",
    ),
    (
        "TREND_PULLBACK",
        "target_r",
        "target as a multiple of the risk (R)",
    ),
    (
        "TREND_PULLBACK",
        "breakeven_r",
        "move the stop up to the cost after this many R; 0 is off",
    ),
    (
        "TREND_PULLBACK",
        "max_days",
        "exit at the hold-or-exit time on this trading day, the entry day being day 1",
    ),
    (
        "BREAKOUT_SWING",
        "near_high_pct",
        "how close to the 20-day high, in %, yesterday's close must be",
    ),
    (
        "BREAKOUT_SWING",
        "rel_volume",
        "minimum volume against the same minutes over the last 10 sessions",
    ),
    (
        "BREAKOUT_SWING",
        "atr_mult",
        "initial stop distance below the 20-day high in multiples of the 14-day ATR",
    ),
    (
        "BREAKOUT_SWING",
        "trail_atr",
        "trailing stop distance under the highest close in multiples of the 14-day ATR, once 1R is reached",
    ),
    (
        "BREAKOUT_SWING",
        "target_r",
        "target as a multiple of the risk (R); 0 is no target, trail only",
    ),
    (
        "BREAKOUT_SWING",
        "max_days",
        "exit at the hold-or-exit time on this trading day, the entry day being day 1",
    ),
    (
        "BREAKOUT_SWING",
        "deadline_minute",
        "no new entry after this many minutes from the open (330 is 15:00)",
    ),
];

/// One parameter as the model sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    /// The strategy's own range: name, minimum, maximum, step, default, and whether 0 means off.
    pub range: ParamRange,
    /// A whole number: its step and both ends are whole, so a value must be exact (Doc 6, A08). Otherwise it is
    /// rounded to 2 places before it is checked.
    pub whole: bool,
    pub meaning: &'static str,
}

impl Param {
    pub fn name(&self) -> &'static str {
        self.range.name
    }
}

/// One strategy version as the model sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Spec {
    /// The strategy crate's code, for example "ORB".
    pub code: &'static str,
    pub version: u32,
    /// The code and version as the model writes them, for example "ORB_V1".
    pub model_code: String,
    pub horizon: Horizon,
    pub summary: &'static str,
    /// Its own stop and last day do all its selling, so the model isn't asked about its positions.
    pub own_exits: bool,
    pub params: Vec<Param>,
}

impl Spec {
    pub fn param(&self, name: &str) -> Option<&Param> {
        self.params.iter().find(|p| p.range.name == name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueError(pub String);

impl fmt::Display for CatalogueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CatalogueError {}

/// The strategies the model may assign, besides NO_TRADE.
#[derive(Debug, Clone, PartialEq)]
pub struct Catalogue {
    specs: Vec<Spec>,
}

/// A meaning whose parameter no version has, such as a misspelled one: `infos` is every version there is.
pub fn check_meanings(infos: &[strategy::Info]) -> Result<(), CatalogueError> {
    for (code, name, _) in MEANINGS {
        let known = infos
            .iter()
            .any(|i| i.code == *code && i.envelope.iter().any(|r| r.name == *name));
        if !known {
            return Err(CatalogueError(format!(
                "a meaning for {code}.{name}, which isn't a parameter"
            )));
        }
    }
    Ok(())
}

impl Catalogue {
    /// The versions the model may choose from in `env` ([`strategy::offered`]).
    pub fn offered(env: domain::Env) -> Catalogue {
        Catalogue::from_strategies(&strategy::offered(env)).expect("what is offered is consistent")
    }

    /// Every version the strategy crate has, offered or not: a backtest may run any of them.
    pub fn every() -> Catalogue {
        let infos = strategy::catalogue();
        check_meanings(&infos).expect("every meaning has its parameter");
        Catalogue::from_strategies(&infos).expect("the whole catalogue is consistent")
    }

    /// Builds the model's catalogue from the strategies, and refuses one it couldn't describe or check: a
    /// parameter without a meaning, a step finer than a cent, a strategy code the model couldn't write exactly, or
    /// a NO_TRADE with parameters.
    pub fn from_strategies(infos: &[strategy::Info]) -> Result<Catalogue, CatalogueError> {
        let wrong = |why: String| Err(CatalogueError(why));
        let mut specs = Vec::new();
        for info in infos {
            if info.code == NO_TRADE {
                if !info.envelope.is_empty() {
                    return wrong(format!("{NO_TRADE} has parameters"));
                }
                continue;
            }
            let model_code = format!("{}_V{}", info.code, info.version);
            if !model_code
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            {
                return wrong(format!(
                    "{model_code}: codes are upper case, digits and _ only"
                ));
            }
            let mut params = Vec::new();
            for r in &info.envelope {
                if !r
                    .name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                {
                    return wrong(format!(
                        "{model_code}.{}: names are lower case, digits and _ only",
                        r.name
                    ));
                }
                let meaning = MEANINGS
                    .iter()
                    .find(|(c, n, _)| *c == info.code && *n == r.name)
                    .map(|(_, _, m)| *m);
                let Some(meaning) = meaning else {
                    return wrong(format!("{model_code}.{} has no meaning", r.name));
                };
                let cent = Decimal::new(1, 2);
                if r.step < cent || !(r.step % cent).is_zero() {
                    return wrong(format!(
                        "{model_code}.{}: a step of {} can't survive rounding to the cent",
                        r.name, r.step
                    ));
                }
                let whole = [r.step, r.min, r.max].iter().all(|x| x.fract().is_zero());
                params.push(Param {
                    range: r.clone(),
                    whole,
                    meaning,
                });
            }
            specs.push(Spec {
                code: info.code,
                version: info.version,
                model_code,
                horizon: info.horizon,
                summary: info.description,
                own_exits: info.own_exits,
                params,
            });
        }
        Ok(Catalogue { specs })
    }

    pub fn specs(&self) -> &[Spec] {
        &self.specs
    }

    /// The strategy the model named, by its exact model code.
    pub fn find(&self, model_code: &str) -> Option<&Spec> {
        self.specs.iter().find(|s| s.model_code == model_code)
    }

    /// Every model code, then NO_TRADE: the schema's strategy enum.
    pub fn codes(&self) -> Vec<&str> {
        let mut codes: Vec<&str> = self.specs.iter().map(|s| s.model_code.as_str()).collect();
        codes.push(NO_TRADE);
        codes
    }

    /// Every parameter name, sorted and without repeats: the schema's name enum.
    pub fn param_names(&self) -> Vec<&'static str> {
        let mut names: Vec<&'static str> = self
            .specs
            .iter()
            .flat_map(|s| s.params.iter().map(Param::name))
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// The catalogue as prompt text, from the same table the validator uses.
    pub fn prompt_text(&self) -> String {
        let mut s = String::from("Strategy catalogue. Use each code exactly as written.\n");
        for st in &self.specs {
            let horizon = match st.horizon {
                Horizon::Intraday => {
                    "intraday, closed before the session ends unless you say HOLD at the hold-or-exit check"
                }
                Horizon::MultiDay => "multi-day, may be held overnight",
            };
            let exits = if st.own_exits {
                "Code does all its selling, by its stop, its last day and before the company's next report: you aren't asked about its positions. Choose it for a stock worth holding for weeks, and prefer one whose earn_days is 10 or more.\n"
            } else {
                ""
            };
            s.push_str(&format!(
                "\n{} ({horizon})\n{}\n{exits}Parameters (name: range in steps, default; meaning):\n",
                st.model_code, st.summary
            ));
            for p in &st.params {
                let r = &p.range;
                let off = if r.zero_means_off { " or 0" } else { "" };
                let kind = if p.whole { ", whole number" } else { "" };
                s.push_str(&format!(
                    "- {}: {} to {} in steps of {}{off}{kind}, default {}; {}\n",
                    r.name, r.min, r.max, r.step, r.default, p.meaning
                ));
            }
        }
        s.push_str(&format!(
            "\n{NO_TRADE}: no new entries in this stock today. Always allowed, with no parameters.\n"
        ));
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_whole_catalogue_is_the_strategy_crates() {
        let cat = Catalogue::every();
        assert_eq!(
            cat.codes(),
            [
                "ORB_V1",
                "VWAP_RECLAIM_V1",
                "TREND_PULLBACK_V1",
                "TREND_PULLBACK_V2",
                "BREAKOUT_SWING_V1",
                "NO_TRADE"
            ]
        );
        for info in strategy::catalogue() {
            if info.code == NO_TRADE {
                continue;
            }
            let spec = cat
                .specs()
                .iter()
                .find(|s| s.code == info.code && s.version == info.version)
                .unwrap();
            let ranges: Vec<&ParamRange> = spec.params.iter().map(|p| &p.range).collect();
            assert_eq!(ranges, info.envelope.iter().collect::<Vec<_>>());
            assert_eq!(spec.summary, info.description);
            assert_eq!(spec.horizon, info.horizon);
            assert_eq!(spec.own_exits, info.own_exits);
        }
        assert_eq!(MEANINGS.len(), 26);
        assert_eq!(cat.param_names().len(), 15);
    }

    #[test]
    fn the_model_is_offered_what_its_environment_offers() {
        use domain::Env;
        let virtual_list = Catalogue::offered(Env::Virtual);
        assert_eq!(
            virtual_list.codes(),
            ["ORB_V1", "VWAP_RECLAIM_V1", "TREND_PULLBACK_V2", "NO_TRADE"]
        );
        // What isn't offered can't be named, and none of its parameters either.
        assert!(virtual_list.find("TREND_PULLBACK_V1").is_none());
        assert!(virtual_list.find("BREAKOUT_SWING_V1").is_none());
        assert!(!virtual_list.param_names().contains(&"near_high_pct"));
        assert!(!virtual_list.prompt_text().contains("BREAKOUT_SWING"));
        for env in [Env::Paper, Env::Live] {
            assert_eq!(
                Catalogue::offered(env).codes(),
                [
                    "ORB_V1",
                    "VWAP_RECLAIM_V1",
                    "TREND_PULLBACK_V1",
                    "BREAKOUT_SWING_V1",
                    "NO_TRADE"
                ]
            );
        }
    }

    #[test]
    fn whole_numbers_are_the_whole_steps() {
        let cat = Catalogue::every();
        let whole = |code: &str, name: &str| cat.find(code).unwrap().param(name).unwrap().whole;
        assert!(whole("ORB_V1", "range_minutes"));
        assert!(whole("ORB_V1", "stop_at_mid"));
        assert!(!whole("ORB_V1", "target_r"), "steps of 0.5");
        assert!(whole("BREAKOUT_SWING_V1", "target_r"), "steps of 1");
        assert!(!whole("TREND_PULLBACK_V1", "atr_mult"));
        assert!(whole("TREND_PULLBACK_V2", "strength_min"), "steps of 5");
    }

    #[test]
    fn a_catalogue_it_couldnt_describe_or_check_is_refused() {
        let base = strategy::catalogue();
        let with = |f: &dyn Fn(&mut Vec<strategy::Info>)| {
            let mut infos = base.clone();
            f(&mut infos);
            Catalogue::from_strategies(&infos).unwrap_err().0
        };
        let e = with(&|i| i[0].envelope[0].name = "new_param");
        assert!(e.contains("ORB_V1.new_param has no meaning"), "{e}");
        let mut less = base.clone();
        less[0].envelope.remove(1);
        let e = check_meanings(&less).unwrap_err().0;
        assert!(e.contains("a meaning for ORB.rel_volume"), "{e}");
        assert_eq!(check_meanings(&base), Ok(()));
        let e = with(&|i| i[0].envelope[1].step = Decimal::new(5, 3));
        assert!(e.contains("can't survive rounding"), "{e}");
        let e = with(&|i| i[0].code = "Orb");
        assert!(e.contains("upper case"), "{e}");
        let e = with(&|i| {
            let first = i[0].envelope[0].clone();
            i.last_mut().unwrap().envelope.push(first);
        });
        assert!(e.contains("NO_TRADE has parameters"), "{e}");
    }

    #[test]
    fn the_prompt_text_comes_from_the_same_table() {
        let text = Catalogue::every().prompt_text();
        assert!(text.contains("\nORB_V1 (intraday,"), "{text}");
        assert!(text.contains(
            "- breakeven_r: 0.5 to 2 in steps of 0.5 or 0, default 1; move the stop up to the cost after this many R; 0 is off\n"
        ), "{text}");
        assert!(
            text.contains("- rsi2_max: 2 to 30 in steps of 1, whole number, default 10;"),
            "{text}"
        );
        assert!(text.contains("BREAKOUT_SWING_V1 (multi-day, may be held overnight)"));
        // One line a version: the longer hold's selling is code's.
        assert_eq!(text.matches("Code does all its selling").count(), 1);
        let v2 = &text[text.find("\nTREND_PULLBACK_V2 (multi-day").unwrap()..];
        assert!(v2.find("Code does all its selling").unwrap() < v2.find("Parameters").unwrap());
        assert!(
            v2.contains("- strength_min: 70 to 90 in steps of 5, whole number, default 80; buy only when the stock's strength is above this\n"),
            "{v2}"
        );
        assert!(text.ends_with("Always allowed, with no parameters.\n"));
    }
}
