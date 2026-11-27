//! Environment isolation is checked by the compiler (Doc 2, ENV-1 to ENV-3; criterion 1's compile-time part). Each
//! `fail_*` program must not compile, with the error in its `.stderr` file, and `pass_matching_envs` must.
//!
//! `testkit::ScriptedBroker<E: BrokerEnv>` stands in for the IBKR adapter, which has the same bounds; Stage 5's B50
//! adds the same cases for the real adapter. The `.stderr` files are rustc 1.100.0's output: after a toolchain
//! change, run `TRYBUILD=overwrite cargo test -p execution --test compile_fail` and review the diff.
#[test]
fn environments_are_kept_apart_at_compile_time() {
    let t = trybuild::TestCases::new();
    t.pass("tests/ui/pass_*.rs");
    t.compile_fail("tests/ui/fail_*.rs");
}
