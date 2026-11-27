// A Virtual account can't be given a broker adapter.
use domain::{AccountId, Paper, Virtual};
use execution::AccountActor;
use testkit::ScriptedBroker;

fn main() {
    let _a = AccountActor::new(AccountId::<Virtual>::from_u128(1), ScriptedBroker::<Paper>::new("DU0000000"));
}
