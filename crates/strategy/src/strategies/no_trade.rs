//! No trade: never enters. Open positions keep their entry strategy's exits (STR-3).

use domain::{Bar, Features, Horizon, ParamError, ParamRange, PositionView, Signal, Strategy};
use serde::{Deserialize, Serialize};

pub struct NoTrade;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoTradeParams {}

impl Strategy for NoTrade {
    type Params = NoTradeParams;
    type State = ();
    const CODE: &'static str = "NO_TRADE";
    const VERSION: u32 = 1;
    const HORIZON: Horizon = Horizon::Intraday;
    const DESCRIPTION: &'static str =
        "No trade: never enters. Open positions keep their entry strategy's exits.";

    fn envelope() -> Vec<ParamRange> {
        Vec::new()
    }

    fn default_params() -> NoTradeParams {
        NoTradeParams {}
    }

    fn validate(_: &NoTradeParams) -> Result<(), ParamError> {
        Ok(())
    }

    fn on_bar(
        _: &NoTradeParams,
        _: &(),
        _: &Bar,
        _: &Features,
        _: Option<&PositionView>,
    ) -> ((), Vec<Signal>) {
        ((), Vec::new())
    }
}
