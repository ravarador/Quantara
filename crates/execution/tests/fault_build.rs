//! A build with the `fault-injection` feature refuses to start Live (Doc 13, 13.7). Run with
//! `cargo test -p execution --features fault-injection`; the kill drills in `crash.rs` then use the feature's own
//! `AbortAt`.
#![cfg(feature = "fault-injection")]
use domain::{AccountId, Live, Paper, Virtual};
use execution::fault::{AbortAt, FaultPoint, fault_injection_build};
use execution::{AccountActor, SimAdapter, SpawnError};
use testkit::ScriptedBroker;
use tokio::sync::mpsc;

#[tokio::test]
async fn a_fault_injection_build_refuses_to_start_live() {
    assert!(fault_injection_build());
    let (_tx, rx) = mpsc::channel(8);
    let live = AccountActor::new(
        AccountId::<Live>::from_u128(3),
        ScriptedBroker::<Live>::new("U0000003"),
    );
    let err = live.spawn(rx).unwrap_err();
    assert_eq!(err, SpawnError::FaultInjectionBuild);
    assert!(err.to_string().contains("refuses to start Live"), "{err}");
}

#[tokio::test]
async fn it_still_starts_paper_and_virtual_accounts() {
    let (_tx, rx) = mpsc::channel(8);
    let paper = AccountActor::new(
        AccountId::<Paper>::from_u128(2),
        ScriptedBroker::<Paper>::new("DU0000002"),
    )
    .with_faults(AbortAt(FaultPoint::AfterHandOff));
    paper.spawn(rx).unwrap();
    let (_tx, rx) = mpsc::channel(8);
    let virt = AccountActor::new(AccountId::<Virtual>::from_u128(1), SimAdapter::new())
        .with_faults(AbortAt(FaultPoint::AfterFirstFill));
    virt.spawn(rx).unwrap();
}
