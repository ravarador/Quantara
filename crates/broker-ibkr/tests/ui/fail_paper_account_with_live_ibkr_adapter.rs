// A Paper account can't be given the Live adapter, which talks to the live Gateway.
use broker_ibkr::adapter::IbkrAdapter;
use broker_ibkr::live_gateway::IbapiGateway;
use domain::{AccountId, Live, Paper};
use execution::AccountActor;
use std::sync::Arc;

fn wire(a: Arc<IbkrAdapter<Live, IbapiGateway>>) {
    let _actor = AccountActor::new(AccountId::<Paper>::from_u128(2), a);
}

fn main() {}
