//! The three crash points of the kill drills (Doc 13, 13.7). The actor calls a [`Faults`] hook at each one; the normal
//! build passes [`NoFaults`], which does nothing. The `fault-injection` feature adds [`AbortAt`], which ends the
//! process with `std::process::abort()` at its point, and makes [`crate::AccountActor::spawn`] refuse Live. The
//! normal build doesn't contain that code at all.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FaultPoint {
    /// The intent is committed and nothing has been sent.
    AfterOutboxCommit,
    /// The adapter has the order; its acceptance is not yet recorded.
    AfterHandOff,
    /// The first fill since the start is committed; positions don't show it yet.
    AfterFirstFill,
}

impl FaultPoint {
    pub const ALL: [FaultPoint; 3] = [
        FaultPoint::AfterOutboxCommit,
        FaultPoint::AfterHandOff,
        FaultPoint::AfterFirstFill,
    ];

    /// The name the fault-injection build reads from `TRADING_FAULT`.
    pub const fn name(self) -> &'static str {
        match self {
            FaultPoint::AfterOutboxCommit => "after_outbox_commit",
            FaultPoint::AfterHandOff => "after_hand_off",
            FaultPoint::AfterFirstFill => "after_first_fill",
        }
    }

    pub fn from_name(name: &str) -> Option<FaultPoint> {
        FaultPoint::ALL.into_iter().find(|p| p.name() == name)
    }
}

/// Called at each crash point.
pub trait Faults: Send + Sync + 'static {
    fn at(&self, point: FaultPoint);
}

/// The normal build's hook: nothing happens.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFaults;

impl Faults for NoFaults {
    #[inline(always)]
    fn at(&self, _point: FaultPoint) {}
}

/// Ends the process at one point, as `taskkill /F` would, but at a moment chosen exactly.
#[cfg(feature = "fault-injection")]
#[derive(Debug, Clone, Copy)]
pub struct AbortAt(pub FaultPoint);

#[cfg(feature = "fault-injection")]
impl AbortAt {
    /// The point named by `TRADING_FAULT`, if any.
    pub fn from_env() -> Option<AbortAt> {
        std::env::var("TRADING_FAULT")
            .ok()
            .and_then(|n| FaultPoint::from_name(&n))
            .map(AbortAt)
    }
}

#[cfg(feature = "fault-injection")]
impl Faults for AbortAt {
    fn at(&self, point: FaultPoint) {
        if point == self.0 {
            std::process::abort();
        }
    }
}

/// True in a build with the `fault-injection` feature, which must never trade Live.
pub const fn fault_injection_build() -> bool {
    cfg!(feature = "fault-injection")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_point_has_a_name_that_reads_back() {
        for p in FaultPoint::ALL {
            assert_eq!(FaultPoint::from_name(p.name()), Some(p));
        }
        let names: Vec<&str> = FaultPoint::ALL.iter().map(|p| p.name()).collect();
        assert_eq!(
            names,
            vec!["after_outbox_commit", "after_hand_off", "after_first_fill"]
        );
        assert_eq!(FaultPoint::from_name("after_lunch"), None);
        assert_eq!(FaultPoint::from_name(""), None);
    }

    #[test]
    fn the_normal_hook_does_nothing() {
        for p in FaultPoint::ALL {
            NoFaults.at(p);
        }
        assert_eq!(fault_injection_build(), cfg!(feature = "fault-injection"));
    }
}
