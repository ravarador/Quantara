// A Paper account can't be given the simulator.
use domain::{AccountId, Paper};
use execution::{AccountActor, SimAdapter};

fn main() {
    let _a = AccountActor::new(AccountId::<Paper>::from_u128(2), SimAdapter::new());
}
