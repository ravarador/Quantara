//! `tradingctl account add-virtual` (Stage 5, before B54): the Virtual account, its bot and its first limits, and
//! `tradingctl account add-paper` (B63): the Paper account a promotion puts its bot in, and `add-live` (B80): the
//! Live account a promotion from Paper puts its bot in.
//!
//! Nothing else makes them: the dashboard and the API only read accounts. The Virtual account starts with the
//! capital you give, in CAD, and Doc 7, 7.2's Virtual defaults, which you can change on the dashboard's Settings
//! page. The Paper account takes IBKR's paper code (DU, an optional letter, digits) and the broker defaults, with the order cap
//! worked out from the equity you give; it gets no bot, because a Paper bot comes only from a promotion. The Live
//! account is the same with IBKR's live code (U and digits) and the same limits, so Paper rehearsed them.

use anyhow::{Result, bail};
use rust_decimal::Decimal;
use store::Client;
use store::accounts::{self, Created, NewPaper, NewVirtual};

/// The most a Virtual account may start with, in CAD: a typo guard, well above any real account here.
pub const MAX_STARTING_CAD: u32 = 10_000_000;

/// What `add-virtual` was asked for, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Virtual {
    pub name: String,
    pub starting_cad: Decimal,
    pub bot_name: String,
}

/// Checks the account's name, its capital and the bot's name.
pub fn check(name: &str, capital: &str, bot_name: &str) -> Result<Virtual> {
    let name = name.trim();
    let bot_name = bot_name.trim();
    for (what, v) in [("account name", name), ("bot name", bot_name)] {
        if v.is_empty() || v.chars().count() > 100 || v.chars().any(char::is_control) {
            bail!("the {what} must be 1 to 100 characters, with no control characters");
        }
    }
    let cad = cad_amount("--capital", "25000", capital)?;
    Ok(Virtual {
        name: name.to_string(),
        starting_cad: cad,
        bot_name: bot_name.to_string(),
    })
}

/// An amount in CAD given to `option`: more than 0, at most [`MAX_STARTING_CAD`], to the cent. Thousands commas
/// are allowed.
fn cad_amount(option: &str, example: &str, text: &str) -> Result<Decimal> {
    let cad: Decimal = text.trim().replace(',', "").parse().map_err(|_| {
        anyhow::anyhow!("{option} must be an amount in CAD, such as {example}, not {text:?}")
    })?;
    if cad <= Decimal::ZERO || cad > Decimal::from(MAX_STARTING_CAD) || cad.scale() > 2 {
        bail!(
            "{option} must be more than 0 and at most {MAX_STARTING_CAD} CAD, to the cent, not {cad}"
        );
    }
    Ok(cad.normalize())
}

/// Who is running tradingctl, for the limits' CreatedBy and the audit row.
pub fn who() -> String {
    let name = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "tradingctl".into());
    name.chars().take(64).collect()
}

/// Makes the account, its bot and its limits, and says what it made.
pub async fn add_virtual(c: &mut Client, v: &Virtual, created_by: &str) -> Result<Created> {
    let limits = risk::Limits::virtual_defaults(v.starting_cad);
    if let Err(bad) = limits.validate() {
        bail!(
            "the Virtual defaults don't pass the limit checks for this capital: {}",
            bad.join("; ")
        );
    }
    let made = accounts::create_virtual(
        c,
        &NewVirtual {
            name: &v.name,
            starting_cad: v.starting_cad,
            bot_name: &v.bot_name,
            limits: &limits,
            created_by,
        },
    )
    .await?;
    Ok(made)
}

/// What `add-paper` was asked for, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paper {
    pub name: String,
    pub broker_code: String,
    pub equity_cad: Decimal,
}

/// Checks the account's name, IBKR's paper code and the equity the order cap is worked out from.
pub fn check_paper(name: &str, code: &str, equity: &str) -> Result<Paper> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        bail!("the account name must be 1 to 100 characters, with no control characters");
    }
    let code = code.trim().to_ascii_uppercase();
    // DU, then at most one capital letter, then digits: DU1234567, or DUR406999 as newer paper accounts are
    // numbered. The same rule as the IBKR adapter's (broker-ibkr's env.rs), which checks the Gateway's login.
    let rest = code.strip_prefix("DU").unwrap_or("");
    let digits = rest
        .strip_prefix(|c: char| c.is_ascii_uppercase())
        .unwrap_or(rest);
    if digits.is_empty() || code.len() > 16 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        bail!(
            "--code must be IBKR's paper account code, DU and digits such as DU1234567 or DUR406999, not \
             {code:?}. A code that starts with U is a live account, and this command never adds one"
        );
    }
    let cad = cad_amount("--equity", "100000", equity)?;
    Ok(Paper {
        name: name.to_string(),
        broker_code: code,
        equity_cad: cad,
    })
}

/// Makes the Paper account and its limits, and gives its id.
pub async fn add_paper(c: &mut Client, v: &Paper, created_by: &str) -> Result<u128> {
    let limits = risk::Limits::broker_defaults(v.equity_cad);
    if let Err(bad) = limits.validate() {
        bail!(
            "the Paper defaults don't pass the limit checks for this equity: {}",
            bad.join("; ")
        );
    }
    let made = accounts::create_paper(
        c,
        &NewPaper {
            name: &v.name,
            broker_code: &v.broker_code,
            equity_cad: v.equity_cad,
            limits: &limits,
            created_by,
        },
    )
    .await?;
    Ok(made)
}

/// Checks the account's name, IBKR's live code (`U` and digits) and the equity the order cap is worked out from.
pub fn check_live(name: &str, code: &str, equity: &str) -> Result<Paper> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        bail!("the account name must be 1 to 100 characters, with no control characters");
    }
    let code = code.trim().to_ascii_uppercase();
    let digits = code.strip_prefix('U').unwrap_or("");
    if digits.is_empty() || code.len() > 16 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        bail!(
            "--code must be IBKR's live account code, U and digits such as U1234567, not {code:?}. A code that \
             starts with DU is a paper account: use add-paper for it"
        );
    }
    let cad = cad_amount("--equity", "25000", equity)?;
    Ok(Paper {
        name: name.to_string(),
        broker_code: code,
        equity_cad: cad,
    })
}

/// Makes the Live account and its limits, and gives its id.
pub async fn add_live(c: &mut Client, v: &Paper, created_by: &str) -> Result<u128> {
    let limits = risk::Limits::broker_defaults(v.equity_cad);
    if let Err(bad) = limits.validate() {
        bail!(
            "the Live defaults don't pass the limit checks for this equity: {}",
            bad.join("; ")
        );
    }
    let made = accounts::create_live(
        c,
        &NewPaper {
            name: &v.name,
            broker_code: &v.broker_code,
            equity_cad: v.equity_cad,
            limits: &limits,
            created_by,
        },
    )
    .await?;
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paper_codes_take_an_optional_letter_after_du() {
        for good in ["DU1234567", "DUR406999", " dur406999 "] {
            let p = check_paper("Paper", good, "100000").expect(good);
            assert_eq!(p.broker_code, good.trim().to_ascii_uppercase());
        }
        for bad in [
            "DU",
            "DUR",
            "DURR406999",
            "DUR40699X",
            "DU12a4",
            "U1234567",
            "DF1234567",
            "DU12345678901234567",
        ] {
            let e = check_paper("Paper", bad, "100000")
                .expect_err(bad)
                .to_string();
            assert!(e.contains("IBKR's paper account code"), "{bad}: {e}");
        }
    }
}
