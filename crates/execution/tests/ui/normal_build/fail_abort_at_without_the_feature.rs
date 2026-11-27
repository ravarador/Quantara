// The normal build has no code that aborts at a crash point (Doc 13, 13.7): `AbortAt` exists only with the
// fault-injection feature.
use execution::fault::{AbortAt, FaultPoint};

fn main() {
    let _a = AbortAt(FaultPoint::AfterHandOff);
}
