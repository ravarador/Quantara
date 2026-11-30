//! The IBKR adapter keeps the environments apart at compile time (Doc 2, ENV-1 to ENV-3), as the stand-in did in
//! `execution`'s tests: it exists for Paper and Live only, and an account takes only its own environment's
//! adapter. Each `fail_*` program must not compile, with the error in its `.stderr` file, and `pass_matching_envs`
//! must. The `.stderr` files are rustc 1.100.0's output: after a toolchain change, run
//! `TRYBUILD=overwrite cargo test -p broker-ibkr --test compile_fail` and review the diff.
#[test]
fn the_ibkr_adapter_is_for_its_own_environment_only() {
    let t = trybuild::TestCases::new();
    t.pass("tests/ui/pass_*.rs");
    t.compile_fail("tests/ui/fail_*.rs");
}
