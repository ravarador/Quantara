// Each environment with its own adapter builds.
use domain::{AccountId, Live, Paper, Virtual};
use execution::{AccountActor, SimAdapter};
use testkit::ScriptedBroker;

fn main() {
    let _v = AccountActor::new(AccountId::<Virtual>::from_u128(1), SimAdapter::new());
    let _p = AccountActor::new(AccountId::<Paper>::from_u128(2), ScriptedBroker::<Paper>::new("DU0000000"));
    let _l = AccountActor::new(AccountId::<Live>::from_u128(3), ScriptedBroker::<Live>::new("U0000000"));
}
