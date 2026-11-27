// A Virtual order can't be placed through a Paper account.
use domain::{AccountId, IntentId, OrderIntent, OrderSpec, OrderType, Paper, Purpose, RiskDecisionId, Symbol, TimeInForce, Virtual};
use execution::AccountActor;
use testkit::ScriptedBroker;

async fn go() {
    let paper = AccountActor::new(AccountId::<Paper>::from_u128(2), ScriptedBroker::<Paper>::new("DU0000000"));
    let virtual_order = OrderIntent {
        id: IntentId::from_u128(7),
        account: AccountId::<Virtual>::from_u128(1),
        bot: None,
        symbol: Symbol::new("AAPL").unwrap(),
        spec: OrderSpec::new(Purpose::Exit, 1.into(), OrderType::Market, TimeInForce::Day).unwrap(),
        risk_decision: RiskDecisionId::from_u128(8),
    };
    let _ = paper.place(&virtual_order).await;
}

fn main() {
    let _ = go();
}
