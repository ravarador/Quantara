// Pretend money exists only in Virtual (CK_Ledger_FakeMoney): a Paper ledger has no deposit.
use chrono::Utc;
use domain::{Currency, Paper};
use execution::ledger::Ledger;
use rust_decimal::Decimal;

fn main() {
    let mut l = Ledger::<Paper>::new();
    let _ = l.deposit(Currency::Cad, Decimal::ONE, Utc::now());
}
