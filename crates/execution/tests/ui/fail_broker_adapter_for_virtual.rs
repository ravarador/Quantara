// A broker adapter can't be built for Virtual.
use domain::Virtual;
use testkit::ScriptedBroker;

fn main() {
    let _a = ScriptedBroker::<Virtual>::new("DU0000000");
}
