// Virtual has no broker to sync with (CK_Ledger_BrokerSync): its ledger has no broker_sync.
use chrono::Utc;
use domain::{Currency, Virtual};
use execution::ledger::Ledger;
use rust_decimal::Decimal;

fn main() {
    let mut l = Ledger::<Virtual>::new();
    let _ = l.broker_sync(Currency::Usd, Decimal::ONE, "statement", Utc::now());
}
