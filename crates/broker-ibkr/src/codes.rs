//! What the adapter does with each IBKR message code.
//!
//! Meanings are from IBKR's TWS API message-code table (read 26 Nov 2026), except 10147 and
//! 10167, which that table does not list (10167 is described in ibapi 5.8.0's source as
//! "Requested market data is not subscribed. Displaying delayed market data."; 10147 is an
//! assumption). 10089 ("Requested market data requires additional subscription for API ...
//! Delayed market data is available.") and 10197 ("No market data during competing live
//! session") are as the paper Gateway sent them on 1 Dec 2026; 10090 and 10091 are the same
//! missing subscription for part of a request, as ibapi 5.8.0 lists them. The negative codes are ones ibapi 5.8.0 adds itself. The 2100-2199 band is
//! treated as warnings, as ibapi does, because IBKR keeps adding codes there.

/// The adapter's response. Every response is also logged with the code and IBKR's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Response {
    /// Informational, such as a farm that is idle but available on demand.
    Ignore,
    /// A warning: log it, alert once a day per code. Nothing changes state.
    Warning,
    /// IBKR's servers are unreachable from Gateway: mark the broker disconnected, so R01 stops
    /// entries. Stops and targets keep working at IBKR.
    LinkDown,
    /// Back, but every market data request was dropped: resubscribe all, mark the gap,
    /// backfill, then reconcile orders.
    ResubscribeAll,
    /// Back with data kept: clear the flag and reconcile orders.
    LinkRestored,
    /// The socket was reset or reopened: reconnect, resubscribe, reconcile.
    Reconnect,
    /// A market data farm is down: quotes are stale until a farm-OK message.
    DataFarmDown,
    DataFarmUp,
    /// A historical data farm is down: backfills wait until it is connected again.
    HistoryFarmDown,
    HistoryFarmUp,
    /// Too many messages a second: slow down. IBKR ends the session after three.
    SlowDown,
    /// Historical-data pacing: hold that request type for ten minutes.
    HistoryBackoff,
    /// Other historical-data errors: log; the gap stays marked.
    HistoryError,
    /// No live data for this stock (not subscribed, delayed only, or another session has it):
    /// the stock is stale, so R13 and R01 stop its entries; alert.
    DataUnavailable,
    /// Market data lines used up: the line budget is wrong; alert.
    LineBudgetExceeded,
    /// IBKR knows no such contract: block the stock and alert.
    UnknownContract,
    /// IBKR rejected the order: record the rejection and alert.
    OrderRejected,
    /// The order changed state at IBKR (cancelled, or a cancel that found nothing to cancel):
    /// fetch its status and reconcile.
    ReconcileOrder,
    /// Our order was malformed (duplicate id, a modification that does not match, off-tick
    /// price, a sell that would open a short): a bug. Stop new entries for the account and alert.
    OrderBug,
    /// Client id taken: retry while reconnecting; fatal at first connect.
    ClientIdInUse,
    /// Not connected, or the connection was refused: retry with backoff, alert after 2 minutes.
    ConnectRetry,
    /// ibapi's order or notice stream fell behind: state is unknown, reconcile everything.
    ResyncAll,
    /// Anything else: log with the text and alert once a day per code.
    Unknown,
}

/// ibapi 5.8.0's own codes, asserted against its constants in the tests.
pub const IBAPI_SUBSCRIPTION_LAG: i32 = -6;
pub const IBAPI_NOTICE_STREAM_LAG: i32 = -7;
pub const IBAPI_TRANSPORT_RECONNECT: i32 = -8;

pub fn classify(code: i32, text: &str) -> Response {
    use Response::*;
    match code {
        // Data farm and connection status.
        2103 => DataFarmDown,
        2104 => DataFarmUp,
        2105 => HistoryFarmDown,
        2106 => HistoryFarmUp,
        2107 | 2108 | 2119 | 2158 => Ignore,
        1100 | 2110 => LinkDown,
        1101 => ResubscribeAll,
        1102 => LinkRestored,
        1300 | IBAPI_TRANSPORT_RECONNECT => Reconnect,
        IBAPI_SUBSCRIPTION_LAG | IBAPI_NOTICE_STREAM_LAG => ResyncAll,
        502 | 504 => ConnectRetry,
        326 => ClientIdInUse,
        // Rates and pacing.
        100 => SlowDown,
        162 if text.to_ascii_lowercase().contains("pacing violation") => HistoryBackoff,
        162 | 366 => HistoryError,
        // Market data.
        101 => LineBudgetExceeded,
        354 | 10089 | 10090 | 10091 | 10167 | 10197 => DataUnavailable,
        200 => UnknownContract,
        // Orders.
        201 => OrderRejected,
        202 | 135 | 161 | 10147 | 10148 => ReconcileOrder,
        103 | 105 | 110 | 404 => OrderBug,
        399 if is_warning_text(text) => Warning,
        399 => OrderRejected,
        // Everything else in the 21xx band (2109 outside-hours attribute ignored, 2137 cross
        // side, 2157 sec-def farm broken, ...) and code 0, a frame without a code.
        0 | 2100..=2199 => Warning,
        _ => Unknown,
    }
}

/// Code 399 is a warning when one of its lines starts with "Warning:", as ibapi reads it.
fn is_warning_text(text: &str) -> bool {
    text.lines().any(|l| l.trim_start().starts_with("Warning:"))
}

#[cfg(test)]
mod tests {
    use super::Response::*;
    use super::*;

    #[test]
    fn every_listed_code_has_its_response() {
        let table: &[(i32, Response)] = &[
            (2103, DataFarmDown),
            (2104, DataFarmUp),
            (2105, HistoryFarmDown),
            (2106, HistoryFarmUp),
            (2107, Ignore),
            (2108, Ignore),
            (2119, Ignore),
            (2158, Ignore),
            (2157, Warning),
            (1100, LinkDown),
            (2110, LinkDown),
            (1101, ResubscribeAll),
            (1102, LinkRestored),
            (1300, Reconnect),
            (-8, Reconnect),
            (-6, ResyncAll),
            (-7, ResyncAll),
            (502, ConnectRetry),
            (504, ConnectRetry),
            (326, ClientIdInUse),
            (100, SlowDown),
            (366, HistoryError),
            (101, LineBudgetExceeded),
            (354, DataUnavailable),
            (10089, DataUnavailable),
            (10090, DataUnavailable),
            (10091, DataUnavailable),
            (10167, DataUnavailable),
            (10197, DataUnavailable),
            (200, UnknownContract),
            (201, OrderRejected),
            (202, ReconcileOrder),
            (135, ReconcileOrder),
            (161, ReconcileOrder),
            (10147, ReconcileOrder),
            (10148, ReconcileOrder),
            (103, OrderBug),
            (105, OrderBug),
            (110, OrderBug),
            (404, OrderBug),
            (2109, Warning),
            (2137, Warning),
            (2176, Warning),
            (0, Warning),
            (399, OrderRejected),
            (99_999, Unknown),
        ];
        for (code, want) in table {
            assert_eq!(classify(*code, ""), *want, "code {code}");
        }
    }

    #[test]
    fn historical_pacing_is_told_apart_by_its_text() {
        assert_eq!(
            classify(
                162,
                "Historical Market Data Service error message:Historical data request pacing violation"
            ),
            HistoryBackoff
        );
        assert_eq!(
            classify(
                162,
                "Historical Market Data Service error message:HMDS query returned no data"
            ),
            HistoryError
        );
        assert_eq!(
            classify(162, "HISTORICAL DATA REQUEST PACING VIOLATION"),
            HistoryBackoff,
            "the exact wording is not documented, so case is ignored"
        );
    }

    #[test]
    fn code_399_is_a_warning_only_when_it_says_so() {
        assert_eq!(
            classify(
                399,
                "Order Message:\nWarning: your order will not be placed at the exchange until 2026-11-27 09:30:00 US/Eastern"
            ),
            Warning
        );
        assert_eq!(
            classify(399, "Order Message:\nBUY 37 AAPL NASDAQ.NMS"),
            OrderRejected
        );
    }

    #[test]
    fn ibapi_codes_match_its_constants() {
        assert_eq!(ibapi::SUBSCRIPTION_LAG_CODE, IBAPI_SUBSCRIPTION_LAG);
        assert_eq!(ibapi::NOTICE_STREAM_LAG_CODE, IBAPI_NOTICE_STREAM_LAG);
        assert_eq!(ibapi::TRANSPORT_RECONNECT_CODE, IBAPI_TRANSPORT_RECONNECT);
        assert_eq!(ibapi::ORDER_CANCELLED_CODE, 202);
        assert_eq!(ibapi::SYSTEM_MESSAGE_CODES, [1100, 1101, 1102, 1300]);
        for code in [10089, 10090, 10091, 10167] {
            assert!(ibapi::DATA_ADVISORY_CODES.contains(&code), "{code}");
        }
        assert_eq!(ibapi::WARNING_CODE_RANGE, 2100..=2199);
    }
}
