// A Virtual account can't be given the IBKR adapter.
use broker_ibkr::adapter::IbkrAdapter;
use broker_ibkr::live_gateway::IbapiGateway;
use domain::{AccountId, Paper, Virtual};
use execution::AccountActor;
use std::sync::Arc;

fn wire(a: Arc<IbkrAdapter<Paper, IbapiGateway>>) {
    let _actor = AccountActor::new(AccountId::<Virtual>::from_u128(1), a);
}

fn main() {}
