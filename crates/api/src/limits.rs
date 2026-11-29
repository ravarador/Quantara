//! The risk limits on the Settings page (Doc 7, 7.7; RISK-5). Lowering a limit applies at once and needs no PIN,
//! so it still works while PIN actions are locked. Raising one in Paper or Live needs the PIN and waits 15 minutes
//! and 5 seconds by the database's clock; Virtual never waits. A change that lowers some limits and raises others in
//! Paper or Live is saved as two sets: the lowerings now, the whole change when the wait ends. Any new change replaces
//! a set that is still waiting, so a change saved while one waits also writes a set that starts now.
//!
//! [`SPECS`] describes each limit once: its name in the API and in the database, what the page shows, its range
//! (the database's own, which `risk::Limits::validate` also keeps) and which way is looser.

use crate::types::{Env, LimitField, LimitKind, LimitValues, Looser};
use risk::Limits;
use rust_decimal::Decimal;
use serde_json::{Map, Value as Json};

/// One limit's value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value {
    Dec(Decimal),
    Count(u32),
    Flag(bool),
}

impl Value {
    /// As the API spells it: a decimal string, a number or a boolean.
    pub fn json(self) -> Json {
        match self {
            Value::Dec(d) => Json::String(d.normalize().to_string()),
            Value::Count(n) => Json::from(n),
            Value::Flag(b) => Json::Bool(b),
        }
    }
}

/// One limit.
pub struct Spec {
    /// The name in [`LimitValues`].
    pub key: &'static str,
    /// The column of `trd.RiskLimitSet`, as `risk::Limits::loosened_by` names it.
    pub column: &'static str,
    pub label: &'static str,
    pub unit: Option<&'static str>,
    pub note: Option<&'static str>,
    pub kind: LimitKind,
    pub min: i64,
    pub min_exclusive: bool,
    pub max: i64,
    pub decimals: u32,
    pub looser: Looser,
    pub get: fn(&Limits) -> Value,
    pub set: fn(&mut Limits, Value),
}

macro_rules! kind {
    (dec) => {
        LimitKind::Decimal
    };
    (count) => {
        LimitKind::Count
    };
    (flag) => {
        LimitKind::Flag
    };
}

macro_rules! wrap {
    (dec, $e:expr) => {
        Value::Dec($e)
    };
    (count, $e:expr) => {
        Value::Count($e)
    };
    (flag, $e:expr) => {
        Value::Flag($e)
    };
}

macro_rules! unwrap {
    (dec, $v:expr) => {
        match $v {
            Value::Dec(x) => Some(x),
            _ => None,
        }
    };
    (count, $v:expr) => {
        match $v {
            Value::Count(x) => Some(x),
            _ => None,
        }
    };
    (flag, $v:expr) => {
        match $v {
            Value::Flag(x) => Some(x),
            _ => None,
        }
    };
}

macro_rules! spec {
    ($kind:ident $field:ident, $key:literal, $column:literal, $label:literal, $unit:expr, $note:expr,
     $min:expr, $excl:expr, $max:expr, $dp:expr, $looser:ident) => {
        Spec {
            key: $key,
            column: $column,
            label: $label,
            unit: $unit,
            note: $note,
            kind: kind!($kind),
            min: $min,
            min_exclusive: $excl,
            max: $max,
            decimals: $dp,
            looser: Looser::$looser,
            get: |l| wrap!($kind, l.$field),
            set: |l, v| {
                if let Some(x) = unwrap!($kind, v) {
                    l.$field = x;
                }
            },
        }
    };
}

/// The 17 limits in the order of [`LimitValues`] and of Doc 7, 7.2, with the database's ranges (Doc 3, 3.9).
pub static SPECS: [Spec; 17] = [
    spec!(dec risk_per_trade_pct, "riskPerTradePct", "RiskPerTradePct", "Risk per trade", Some("% of equity"),
        Some("The loss if the stop fills at its price"), 0, true, 5, 2, Higher),
    spec!(dec max_position_pct, "maxPositionPct", "MaxPositionPct", "Max position", Some("% of equity"),
        None, 0, true, 100, 2, Higher),
    spec!(dec max_strategy_share_pct, "maxStrategySharePct", "MaxStrategySharePct", "Max share of one strategy",
        Some("% of equity"), Some("Positions plus working entries"), 0, true, 100, 2, Higher),
    spec!(count max_open_positions, "maxOpenPositions", "MaxOpenPositions", "Max open positions", None,
        Some("Positions plus working entries"), 1, false, 100, 0, Higher),
    spec!(count max_trades_per_day, "maxTradesPerDay", "MaxTradesPerDay", "Max entries a day", None,
        Some("Entries with a fill, plus working ones"), 1, false, 500, 0, Higher),
    spec!(count max_orders_per_minute, "maxOrdersPerMinute", "MaxOrdersPerMinute", "Max order actions a minute",
        None, Some("A bracket counts once; this stops runaway loops"), 1, false, 60, 0, Higher),
    spec!(dec max_daily_loss_pct, "maxDailyLossPct", "MaxDailyLossPct", "Max daily loss",
        Some("% of start-of-day equity"), Some("Trading P&L only, including this trade's stop"), 0, true, 50, 2,
        Higher),
    spec!(dec max_drawdown_pct, "maxDrawdownPct", "MaxDrawdownPct", "Max drawdown", Some("% below the peak"),
        Some("Trading equity; reaching it suspends the account"), 0, true, 90, 2, Higher),
    spec!(dec max_overnight_exposure_pct, "maxOvernightExposurePct", "MaxOvernightExposurePct",
        "Max overnight exposure", Some("% of equity"), Some("Applied at the hold-or-exit time and to late entries"),
        0, false, 100, 2, Higher),
    spec!(dec max_order_value_cad, "maxOrderValueCad", "MaxOrderValueCad", "Max order value", Some("CAD"),
        Some("A backstop against a sizing bug"), 0, true, 999_999_999_999_999, 4, Higher),
    spec!(count max_holding_days, "maxHoldingDays", "MaxHoldingDays", "Max holding days", Some("sessions"),
        Some("The entry day is day 1; 1 means never overnight"), 1, false, 60, 0, Higher),
    spec!(dec min_price_usd, "minPriceUsd", "MinPrice", "Min share price", Some("USD"), None, 0, false,
        999_999_999_999, 6, Lower),
    spec!(count max_spread_bps, "maxSpreadBps", "MaxSpreadBps", "Max spread", Some("basis points of the mid"),
        None, 1, false, 1000, 0, Higher),
    spec!(dec max_participation_pct, "maxParticipationPct", "MaxParticipationPct", "Max share of volume",
        Some("%"), Some("Of the median 1-minute volume over the last 20 bars"), 0, true, 25, 2, Higher),
    spec!(flag allow_weekend_holds, "allowWeekendHolds", "AllowWeekendHolds", "Weekend holds", None,
        Some("The overnight cap still applies"), 0, false, 1, 0, Higher),
    spec!(flag hold_through_earnings, "holdThroughEarnings", "HoldThroughEarnings", "Hold through earnings", None,
        Some("An earnings gap can jump straight past a stop"), 0, false, 1, 0, Higher),
    spec!(count entry_cutoff_minutes, "entryCutoffMinutes", "EntryCutoffMinutes", "Entry cutoff",
        Some("minutes before the close"), Some("Shifts with early closes"), 0, false, 120, 0, Lower),
];

pub fn spec(key: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|s| s.key == key)
}

fn by_column(column: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|s| s.column == column)
}

/// The fields as the Settings page gets them.
pub fn fields() -> Vec<LimitField> {
    SPECS
        .iter()
        .map(|s| LimitField {
            key: s.key.into(),
            label: s.label.into(),
            unit: s.unit.map(str::to_string),
            note: s.note.map(str::to_string),
            kind: s.kind,
            min: (s.kind != LimitKind::Flag).then(|| s.min.to_string()),
            min_exclusive: s.min_exclusive,
            max: (s.kind != LimitKind::Flag).then(|| s.max.to_string()),
            decimals: s.decimals,
            looser: s.looser,
        })
        .collect()
}

impl From<&Limits> for LimitValues {
    /// Decimals without trailing zeros, so the page shows `0.5`, not the database's `0.50`.
    fn from(l: &Limits) -> LimitValues {
        LimitValues {
            risk_per_trade_pct: l.risk_per_trade_pct.normalize(),
            max_position_pct: l.max_position_pct.normalize(),
            max_strategy_share_pct: l.max_strategy_share_pct.normalize(),
            max_open_positions: l.max_open_positions,
            max_trades_per_day: l.max_trades_per_day,
            max_orders_per_minute: l.max_orders_per_minute,
            max_daily_loss_pct: l.max_daily_loss_pct.normalize(),
            max_drawdown_pct: l.max_drawdown_pct.normalize(),
            max_overnight_exposure_pct: l.max_overnight_exposure_pct.normalize(),
            max_order_value_cad: l.max_order_value_cad.normalize(),
            max_holding_days: l.max_holding_days,
            min_price_usd: l.min_price_usd.normalize(),
            max_spread_bps: l.max_spread_bps,
            max_participation_pct: l.max_participation_pct.normalize(),
            allow_weekend_holds: l.allow_weekend_holds,
            hold_through_earnings: l.hold_through_earnings,
            entry_cutoff_minutes: l.entry_cutoff_minutes,
        }
    }
}

/// Doc 7, 7.2's defaults for an account with this starting capital: Virtual's looser ones, or Paper and Live's.
pub fn defaults(env: Env, starting_capital: Option<Decimal>) -> Option<LimitValues> {
    let capital = starting_capital.filter(|c| *c > Decimal::ZERO)?;
    let l = match env {
        Env::Virtual => Limits::virtual_defaults(capital),
        Env::Paper | Env::Live => Limits::broker_defaults(capital),
    };
    Some(LimitValues::from(&l))
}

/// Why an edit was refused: a sentence per problem, and the keys of the limits at fault.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Refusal {
    pub problems: Vec<String>,
    pub fields: Vec<String>,
}

impl Refusal {
    fn add(&mut self, key: &str, problem: String) {
        self.problems.push(problem);
        if !self.fields.iter().any(|f| f == key) {
            self.fields.push(key.to_string());
        }
    }
}

/// A plain decimal: digits, with an optional point and more digits. No sign, exponent or spaces.
fn plain_decimal(text: &str) -> Option<Decimal> {
    let (whole, frac) = text.split_once('.').unwrap_or((text, "0"));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole) || !digits(frac) {
        return None;
    }
    text.parse::<Decimal>().ok()
}

fn parse(s: &Spec, v: &Json) -> Result<Value, String> {
    match s.kind {
        LimitKind::Decimal => v
            .as_str()
            .and_then(plain_decimal)
            .map(Value::Dec)
            .ok_or_else(|| {
                format!(
                    "{} must be a number written as a string, such as \"0.5\"",
                    s.label
                )
            }),
        LimitKind::Count => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Value::Count)
            .ok_or_else(|| format!("{} must be a whole number", s.label)),
        LimitKind::Flag => v
            .as_bool()
            .map(Value::Flag)
            .ok_or_else(|| format!("{} must be true or false", s.label)),
    }
}

/// Whether `v` is inside the database's range for `s`, with no more decimal places than it keeps.
fn check(s: &Spec, v: Value) -> Option<String> {
    let (lo, hi) = (Decimal::from(s.min), Decimal::from(s.max));
    let d = match v {
        Value::Flag(_) => return None,
        Value::Count(n) => Decimal::from(n),
        Value::Dec(d) => d,
    };
    let above = if s.min_exclusive { d > lo } else { d >= lo };
    let range = if s.min_exclusive {
        format!("more than {lo} and at most {hi}")
    } else {
        format!("from {lo} to {hi}")
    };
    if !above || d > hi {
        return Some(match s.kind {
            LimitKind::Count => format!("{} must be a whole number {range}", s.label),
            _ => format!("{} must be {range}", s.label),
        });
    }
    if d.normalize().scale() > s.decimals {
        return Some(format!(
            "{} can have at most {} decimal places",
            s.label, s.decimals
        ));
    }
    None
}

/// `changes` on top of `base`, the set in effect. With no set in effect, `changes` must name every limit.
pub fn apply(base: Option<&Limits>, changes: &Map<String, Json>) -> Result<Limits, Refusal> {
    let mut refusal = Refusal::default();
    // Overwritten in full below when there is no base: every limit must be in `changes` then.
    let mut new = base
        .cloned()
        .unwrap_or_else(|| Limits::broker_defaults(Decimal::ZERO));
    for (key, v) in changes {
        let Some(s) = spec(key) else {
            refusal.add(key, format!("{key:?} isn't a limit"));
            continue;
        };
        match parse(s, v) {
            Ok(value) => match check(s, value) {
                None => (s.set)(&mut new, value),
                Some(p) => refusal.add(key, p),
            },
            Err(p) => refusal.add(key, p),
        }
    }
    if base.is_none() {
        let missing: Vec<&Spec> = SPECS
            .iter()
            .filter(|s| !changes.contains_key(s.key))
            .collect();
        if !missing.is_empty() {
            let names: Vec<&str> = missing.iter().map(|s| s.label).collect();
            refusal.problems.push(format!(
                "This account has no limits yet, so the first set needs all 17. Missing: {}",
                names.join(", ")
            ));
            refusal
                .fields
                .extend(missing.iter().map(|s| s.key.to_string()));
        }
    }
    if refusal.problems.is_empty() {
        Ok(new)
    } else {
        Err(refusal)
    }
}

/// How a change is saved.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// The set that starts now: the whole change, or only its lowerings when the rest waits.
    pub now: Option<Limits>,
    /// The whole change, starting when the wait ends.
    pub later: Option<Limits>,
    /// Keys, in [`SPECS`] order.
    pub tightened: Vec<&'static str>,
    pub loosened: Vec<&'static str>,
    /// Each changed limit's key, with its value before and after.
    pub changes: Vec<(&'static str, Value, Value)>,
    pub needs_pin: bool,
    /// The account's first set.
    pub first: bool,
}

/// The change is what is in effect already, and nothing waits that it would replace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NothingToChange;

/// Works out the sets for a change from `base` (in effect) to `new`. `waiting` says a set is waiting, which any new
/// change replaces.
pub fn plan(
    env: Env,
    base: Option<&Limits>,
    new: Limits,
    waiting: bool,
) -> Result<Plan, NothingToChange> {
    let broker = env != Env::Virtual;
    let Some(base) = base else {
        // A first set lets the engine trade, so in Paper and Live it takes the PIN. The database has nothing to
        // compare it with, so it starts at once.
        return Ok(Plan {
            now: Some(new),
            later: None,
            tightened: Vec::new(),
            loosened: Vec::new(),
            changes: Vec::new(),
            needs_pin: broker,
            first: true,
        });
    };
    let loose_columns = base.loosened_by(&new);
    let mut tightened = Vec::new();
    let mut loosened = Vec::new();
    let mut changes = Vec::new();
    for s in &SPECS {
        let (was, is) = ((s.get)(base), (s.get)(&new));
        if was == is {
            continue;
        }
        changes.push((s.key, was, is));
        if loose_columns.contains(&s.column) {
            loosened.push(s.key);
        } else {
            tightened.push(s.key);
        }
    }
    debug_assert!(loose_columns.iter().all(|c| by_column(c).is_some()));
    if changes.is_empty() && !waiting {
        return Err(NothingToChange);
    }
    let waits = broker && !loosened.is_empty();
    let (now, later) = if !waits {
        (Some(new), None)
    } else if tightened.is_empty() && !waiting {
        (None, Some(new))
    } else {
        // The lowerings start now, which also replaces a set that was waiting; the whole change waits.
        let mut now = base.clone();
        for key in &tightened {
            let s = spec(key).expect("a key from SPECS");
            (s.set)(&mut now, (s.get)(&new));
        }
        (Some(now), Some(new))
    };
    Ok(Plan {
        now,
        later,
        tightened,
        loosened,
        changes,
        needs_pin: waits,
        first: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Limits {
        Limits::broker_defaults(Decimal::from(100_000))
    }

    fn changes(json: serde_json::Value) -> Map<String, Json> {
        json.as_object().unwrap().clone()
    }

    #[test]
    fn the_keys_are_limit_values_names_in_its_order() {
        let v = serde_json::to_value(LimitValues::from(&base())).unwrap();
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        let mut specs: Vec<&str> = SPECS.iter().map(|s| s.key).collect();
        // serde_json keeps keys sorted without its preserve_order feature, so compare as sets, then the order by
        // the struct's own field order through the serialized string.
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        specs.sort_unstable();
        assert_eq!(sorted, specs);
        let text = serde_json::to_string(&LimitValues::from(&base())).unwrap();
        let at: Vec<usize> = SPECS
            .iter()
            .map(|s| text.find(&format!("\"{}\"", s.key)).unwrap())
            .collect();
        assert!(at.windows(2).all(|w| w[0] < w[1]), "{text}");
    }

    /// Each limit's getter and setter reach its own field, its column is the one `loosened_by` names, and its
    /// looser side is the database's.
    #[test]
    fn each_limit_reaches_its_own_field_and_loosens_the_way_the_database_says() {
        for s in &SPECS {
            let b = base();
            let mut up = b.clone();
            let looser = match (s.get)(&b) {
                Value::Dec(d) => Value::Dec(match s.looser {
                    Looser::Higher => d + Decimal::new(1, s.decimals),
                    Looser::Lower => d - Decimal::new(1, s.decimals),
                }),
                Value::Count(n) => Value::Count(match s.looser {
                    Looser::Higher => n + 1,
                    Looser::Lower => n - 1,
                }),
                Value::Flag(_) => Value::Flag(true),
            };
            if (s.get)(&b) == looser {
                // Weekend holds are on by default: start from off.
                (s.set)(&mut up, Value::Flag(false));
                let off = up.clone();
                (s.set)(&mut up, looser);
                assert_eq!(off.loosened_by(&up), vec![s.column], "{}", s.key);
                continue;
            }
            (s.set)(&mut up, looser);
            assert_eq!(b.loosened_by(&up), vec![s.column], "{}", s.key);
            assert_eq!(up.loosened_by(&b), Vec::<&str>::new(), "{}", s.key);
            let changed: Vec<&str> = SPECS
                .iter()
                .filter(|o| (o.get)(&b) != (o.get)(&up))
                .map(|o| o.key)
                .collect();
            assert_eq!(changed, vec![s.key]);
        }
    }

    /// The table's ranges refuse exactly what `risk::Limits::validate` refuses, on both sides of each edge.
    #[test]
    fn the_ranges_agree_with_the_risk_crate_on_both_sides_of_every_edge() {
        for s in &SPECS {
            if s.kind == LimitKind::Flag {
                continue;
            }
            let step = Decimal::new(1, s.decimals);
            let (lo, hi) = (Decimal::from(s.min), Decimal::from(s.max));
            let mut cases = vec![(hi, true), (hi + step, false), (lo - step, false)];
            cases.push((lo, !s.min_exclusive));
            if s.min_exclusive {
                cases.push((lo + step, true));
            }
            if s.kind == LimitKind::Decimal {
                cases.push((lo + step / Decimal::TEN + step, false)); // one place too many
            }
            for (d, ok) in cases {
                let v = match s.kind {
                    LimitKind::Count => match u32::try_from(d.mantissa()) {
                        Ok(n) => Value::Count(n),
                        Err(_) => continue, // below 0: not a u32, refused when parsed
                    },
                    _ => Value::Dec(d),
                };
                let mut l = base();
                (s.set)(&mut l, v);
                assert_eq!(check(s, v).is_none(), ok, "{} {d}", s.key);
                assert_eq!(l.validate().is_ok(), ok, "risk::validate, {} {d}", s.key);
            }
        }
    }

    #[test]
    fn decimals_must_be_plain_strings_and_counts_whole_numbers() {
        let b = base();
        for bad in [
            serde_json::json!({"riskPerTradePct": 0.5}),
            serde_json::json!({"riskPerTradePct": "1e0"}),
            serde_json::json!({"riskPerTradePct": " 1"}),
            serde_json::json!({"riskPerTradePct": "-1"}),
            serde_json::json!({"riskPerTradePct": ".5"}),
            serde_json::json!({"riskPerTradePct": ""}),
            serde_json::json!({"maxOpenPositions": "5"}),
            serde_json::json!({"maxOpenPositions": 5.5}),
            serde_json::json!({"maxOpenPositions": -1}),
            serde_json::json!({"allowWeekendHolds": 1}),
        ] {
            let r = apply(Some(&b), &changes(bad.clone())).unwrap_err();
            assert_eq!(r.fields.len(), 1, "{bad}: {r:?}");
        }
        let l = apply(
            Some(&b),
            &changes(serde_json::json!({"riskPerTradePct": "0.25", "maxOpenPositions": 3})),
        )
        .unwrap();
        assert_eq!(l.risk_per_trade_pct, Decimal::new(25, 2));
        assert_eq!(l.max_open_positions, 3);
    }

    #[test]
    fn unknown_limits_and_a_short_first_set_are_refused_by_name() {
        let r = apply(
            Some(&base()),
            &changes(serde_json::json!({"maxLeverage": "2"})),
        )
        .unwrap_err();
        assert_eq!(r.fields, ["maxLeverage"]);
        let r = apply(None, &changes(serde_json::json!({"maxOpenPositions": 3}))).unwrap_err();
        assert_eq!(r.fields.len(), 16, "{r:?}");
        assert!(!r.fields.contains(&"maxOpenPositions".to_string()));
        let all = serde_json::to_value(LimitValues::from(&base())).unwrap();
        assert_eq!(apply(None, &changes(all)).unwrap(), base());
    }

    #[test]
    fn a_mixed_change_in_paper_lowers_now_and_raises_later() {
        let b = base();
        let mut new = b.clone();
        new.max_open_positions = 3; // lower
        new.max_trades_per_day = 20; // higher
        new.min_price_usd = Decimal::from(2); // lower price: looser
        let p = plan(Env::Paper, Some(&b), new.clone(), false).unwrap();
        assert_eq!(p.tightened, ["maxOpenPositions"]);
        assert_eq!(p.loosened, ["maxTradesPerDay", "minPriceUsd"]);
        assert!(p.needs_pin);
        let now = p.now.unwrap();
        assert_eq!(now.max_open_positions, 3);
        assert_eq!(now.max_trades_per_day, b.max_trades_per_day);
        assert_eq!(now.min_price_usd, b.min_price_usd);
        assert!(b.loosened_by(&now).is_empty());
        assert_eq!(p.later, Some(new));
    }

    #[test]
    fn virtual_never_waits_and_lowering_never_takes_the_pin() {
        let b = Limits::virtual_defaults(Decimal::from(25_000));
        let mut new = b.clone();
        new.max_trades_per_day += 1;
        let p = plan(Env::Virtual, Some(&b), new.clone(), false).unwrap();
        assert_eq!((p.now, p.later, p.needs_pin), (Some(new), None, false));
        let mut lower = base();
        lower.max_trades_per_day -= 1;
        for env in [Env::Paper, Env::Live] {
            let p = plan(env, Some(&base()), lower.clone(), false).unwrap();
            assert_eq!(
                (p.now.clone(), p.later, p.needs_pin),
                (Some(lower.clone()), None, false)
            );
        }
    }

    #[test]
    fn a_raise_alone_waits_and_a_change_while_one_waits_replaces_it_now() {
        let b = base();
        let mut up = b.clone();
        up.max_trades_per_day += 1;
        let p = plan(Env::Live, Some(&b), up.clone(), false).unwrap();
        assert_eq!((p.now, p.later.clone()), (None, Some(up.clone())));
        let p = plan(Env::Live, Some(&b), up.clone(), true).unwrap();
        assert_eq!((p.now, p.later), (Some(b.clone()), Some(up)));
        // Saving the limits in effect while a raise waits cancels the raise.
        let p = plan(Env::Live, Some(&b), b.clone(), true).unwrap();
        assert_eq!(
            (p.now, p.later, p.needs_pin),
            (Some(b.clone()), None, false)
        );
        assert_eq!(
            plan(Env::Live, Some(&b), b.clone(), false),
            Err(NothingToChange)
        );
    }

    #[test]
    fn a_first_set_starts_at_once_and_takes_the_pin_outside_virtual() {
        for (env, pin) in [(Env::Virtual, false), (Env::Paper, true), (Env::Live, true)] {
            let p = plan(env, None, base(), false).unwrap();
            assert_eq!(
                (p.now, p.later, p.needs_pin, p.first),
                (Some(base()), None, pin, true)
            );
        }
    }
}
