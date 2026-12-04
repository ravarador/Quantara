//! The AI contract (Doc 6): the catalogue the model chooses from, the JSON schemas sent as `output_config.format`,
//! the validator every answer must pass before anything is applied (AI-3), the request body and how a reply is
//! read, the cost of a call, and the monthly spend cap (AI-6). Pure functions, no network and no clock, apart from
//! [`client`]: plain HTTPS to the Messages API (B53).
//!
//! The AI proposes and code decides: nothing here places an order or changes an assignment. A validated
//! [`validate::Decision`] holds only stocks from today's list and strategies and parameters inside the strategies'
//! own envelopes (Doc 5, 5.7); the engine applies it after its own checks.

pub mod budget;
pub mod catalogue;
pub mod client;
pub mod cost;
pub mod json;
pub mod request;
pub mod schema;
pub mod validate;

/// What a call is for (`ai.[Call].Purpose`; Doc 6, 6.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Purpose {
    Morning,
    Hourly,
    Event,
    HoldExit,
    DailyReview,
    /// 8:45: Claude picks the day's stocks from the scanner's list, where the environment's Settings turn it on.
    Picks,
}

impl Purpose {
    pub const ALL: [Purpose; 6] = [
        Purpose::Morning,
        Purpose::Hourly,
        Purpose::Event,
        Purpose::HoldExit,
        Purpose::DailyReview,
        Purpose::Picks,
    ];

    /// The text `CK_AiCall_Purpose` takes.
    pub const fn db_name(self) -> &'static str {
        match self {
            Purpose::Morning => "MORNING",
            Purpose::Hourly => "HOURLY",
            Purpose::Event => "EVENT",
            Purpose::HoldExit => "HOLD_EXIT",
            Purpose::DailyReview => "DAILY_REVIEW",
            Purpose::Picks => "PICKS",
        }
    }
}
