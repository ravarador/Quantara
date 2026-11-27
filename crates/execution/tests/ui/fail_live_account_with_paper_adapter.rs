// A Live account can't be given the Paper adapter.
use domain::{AccountId, Live, Paper};
use execution::AccountActor;
use testkit::ScriptedBroker;

fn main() {
    let _a = AccountActor::new(AccountId::<Live>::from_u128(3), ScriptedBroker::<Paper>::new("DU0000000"));
}
