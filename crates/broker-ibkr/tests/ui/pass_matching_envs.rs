// Paper and Live accounts each take their own IBKR adapter.
use broker_ibkr::adapter::IbkrAdapter;
use broker_ibkr::live_gateway::IbapiGateway;
use domain::{AccountId, Live, Paper};
use execution::AccountActor;
use std::sync::Arc;

#[allow(dead_code)]
fn wire(p: Arc<IbkrAdapter<Paper, IbapiGateway>>, l: Arc<IbkrAdapter<Live, IbapiGateway>>) {
    let _p = AccountActor::new(AccountId::<Paper>::from_u128(2), p);
    let _l = AccountActor::new(AccountId::<Live>::from_u128(3), l);
}

fn main() {}
