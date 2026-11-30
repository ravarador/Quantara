// A Live account can't be given the Paper adapter, which talks to the paper Gateway.
use broker_ibkr::adapter::IbkrAdapter;
use broker_ibkr::live_gateway::IbapiGateway;
use domain::{AccountId, Live, Paper};
use execution::AccountActor;
use std::sync::Arc;

fn wire(a: Arc<IbkrAdapter<Paper, IbapiGateway>>) {
    let _actor = AccountActor::new(AccountId::<Live>::from_u128(3), a);
}

fn main() {}
