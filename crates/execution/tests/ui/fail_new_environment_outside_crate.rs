// No crate but domain can add an environment. Staging has every other trait EnvKind needs, so the only error is
// the sealed one.
use domain::{Env, EnvKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Staging;

impl EnvKind for Staging {
    const ENV: Env = Env::Live;
}

fn main() {}
