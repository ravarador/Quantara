// The IBKR adapter can't be named for Virtual: Virtual orders go to the simulator only.
use broker_ibkr::adapter::IbkrAdapter;
use broker_ibkr::live_gateway::IbapiGateway;
use domain::Virtual;

fn takes(_a: IbkrAdapter<Virtual, IbapiGateway>) {}

fn main() {}
