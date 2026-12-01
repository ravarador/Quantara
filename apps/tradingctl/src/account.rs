//! `tradingctl account add-virtual` (Stage 5, before B54): the Virtual account, its bot and its first limits.
//!
//! Nothing else makes them: the dashboard and the API only read accounts. The account starts with the capital you
//! give, in CAD, and Doc 7, 7.2's Virtual defaults, which you can change on the dashboard's Settings page. Paper and
//! Live come later, with the IBKR account code checked against the environment and the limits from the broker's
//! equity.

use anyhow::{Result, bail};
use rust_decimal::Decimal;
use store::Client;
use store::accounts::{self, Created, NewVirtual};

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
    let cad: Decimal = capital.trim().replace(',', "").parse().map_err(|_| {
        anyhow::anyhow!("--capital must be an amount in CAD, such as 25000, not {capital:?}")
    })?;
    if cad <= Decimal::ZERO || cad > Decimal::from(MAX_STARTING_CAD) || cad.scale() > 2 {
        bail!(
            "--capital must be more than 0 and at most {MAX_STARTING_CAD} CAD, to the cent, not {cad}"
        );
    }
    Ok(Virtual {
        name: name.to_string(),
        starting_cad: cad.normalize(),
        bot_name: bot_name.to_string(),
    })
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
