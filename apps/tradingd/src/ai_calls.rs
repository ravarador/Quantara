//! The engine's AI call records as `ai.[Call]` rows (B53). The service saves each one when its call ends, and seeds
//! the spend counter from what this month's rows cost (B54 wires both into the day).

use engine::engine::CallRecord;
use store::ai::{CallRow, SnapshotRow};

/// The row for one call. `call_id` is new for each call; `env` is `VIRTUAL`, `PAPER` or `LIVE`.
pub fn call_row(rec: &CallRecord, call_id: u128, bot_id: u128, env: &str) -> CallRow {
    let ex = rec.exchange.as_ref();
    CallRow {
        call_id,
        bot_id,
        env: env.to_string(),
        purpose: rec.purpose.db_name().to_string(),
        trigger_note: (!rec.trigger.is_empty()).then(|| rec.trigger.clone()),
        snapshot: rec.market.as_ref().map(|m| SnapshotRow {
            at: m.at,
            regime: m.regime.code().to_string(),
            features_json: m.to_json().to_string(),
            classifier: engine::regime::VERSION.to_string(),
        }),
        model_requested: rec.model_requested.clone(),
        model_returned: ex.and_then(|x| x.model_returned.clone()),
        effort: rec.effort.clone(),
        request_hash: rec.request_hash,
        input_tokens: ex.and_then(|x| x.input_tokens()),
        output_tokens: ex.and_then(|x| x.output_tokens()),
        cache_read_tokens: ex.and_then(|x| x.cache_read_tokens()),
        cache_write_tokens: ex.and_then(|x| x.cache_write_tokens()),
        cost_usd: rec.cost_usd,
        http_status: ex.and_then(|x| x.http_status),
        stop_reason: ex.and_then(|x| x.stop_reason.clone()),
        provider_request_id: ex.and_then(|x| x.request_id.clone()),
        outcome: rec.outcome.to_string(),
        request_json: rec.request_json.clone(),
        response_json: ex.and_then(|x| x.response_json.clone()),
        started_utc: rec.at,
        // The engine's clock stands still during its step, so a call that took 30 seconds would end when it began:
        // it ended no earlier than its start plus the time its exchange took.
        finished_utc: rec.finished.map(|f| {
            let took = ex
                .and_then(|x| chrono::Duration::from_std(x.elapsed).ok())
                .unwrap_or_default();
            f.max(rec.at + took)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai::client::{Ended, Exchange};
    use chrono::{TimeZone, Utc};

    fn record(exchange: Option<Exchange>, outcome: &'static str) -> CallRecord {
        let at = Utc.with_ymd_and_hms(2026, 12, 1, 14, 0, 0).unwrap();
        CallRecord {
            purpose: ai::Purpose::Morning,
            at,
            finished: exchange
                .as_ref()
                .map(|_| at + chrono::Duration::seconds(40)),
            attempt: 1,
            outcome,
            cost_usd: "0.21".parse().unwrap(),
            trigger: "the morning evaluation: 45 approved, 0 held".into(),
            model_requested: "claude-opus-5-5".into(),
            effort: "medium".into(),
            request_hash: [3; 32],
            request_json: exchange.as_ref().map(|_| "{}".to_string()),
            exchange,
            note: None,
            market: None,
        }
    }

    #[test]
    fn a_sent_call_keeps_its_tokens_status_and_request_id_and_a_skipped_one_has_none() {
        let usage: ai::cost::Usage = serde_json::from_str(
            r#"{"input_tokens": 9000, "output_tokens": 4000, "cache_read_input_tokens": 1, "cache_creation_input_tokens": 2}"#,
        )
        .unwrap();
        let ex = Exchange {
            ended: Ended::Answer {
                text: "{}".into(),
                model: "claude-opus-5-5".into(),
                served_by_fallback: false,
            },
            http_status: Some(200),
            stop_reason: Some("end_turn".into()),
            model_returned: Some("claude-opus-5-5".into()),
            usage: Some(usage),
            cost: None,
            request_id: Some("req_1".into()),
            response_json: Some("{\"id\":\"msg\"}".into()),
            tries: 1,
            elapsed: std::time::Duration::from_secs(40),
        };
        let r = call_row(&record(Some(ex.clone()), "OK"), 7, 9, "VIRTUAL");
        assert_eq!((r.call_id, r.bot_id, r.env.as_str()), (7, 9, "VIRTUAL"));
        assert_eq!((r.purpose.as_str(), r.outcome.as_str()), ("MORNING", "OK"));
        assert_eq!(
            (
                r.input_tokens,
                r.output_tokens,
                r.cache_read_tokens,
                r.cache_write_tokens
            ),
            (Some(9000), Some(4000), Some(1), Some(2))
        );
        assert_eq!(r.http_status, Some(200));
        assert_eq!(r.provider_request_id.as_deref(), Some("req_1"));
        assert_eq!(r.model_returned.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(r.stop_reason.as_deref(), Some("end_turn"));
        assert_eq!(r.response_json.as_deref(), Some("{\"id\":\"msg\"}"));
        assert_eq!(r.request_json.as_deref(), Some("{}"));
        assert_eq!(r.request_hash, [3; 32]);
        assert_eq!(
            r.finished_utc,
            Some(Utc.with_ymd_and_hms(2026, 12, 1, 14, 0, 40).unwrap())
        );
        // Ended at its start by the engine's clock: its exchange's 40 seconds still show.
        let mut still = record(Some(ex), "OK");
        still.finished = Some(still.at);
        assert_eq!(
            call_row(&still, 7, 9, "VIRTUAL").finished_utc,
            Some(still.at + chrono::Duration::seconds(40))
        );

        let s = call_row(&record(None, "SKIPPED_BUDGET"), 8, 9, "VIRTUAL");
        assert_eq!(s.outcome, "SKIPPED_BUDGET");
        assert_eq!(
            (
                s.input_tokens,
                s.http_status,
                s.provider_request_id,
                s.request_json,
                s.finished_utc
            ),
            (None, None, None, None, None)
        );
        assert_eq!(
            s.trigger_note.as_deref(),
            Some("the morning evaluation: 45 approved, 0 held")
        );

        // A call with no trigger note has none in its row, not an empty one.
        let mut blank = record(None, "SKIPPED_BUDGET");
        blank.trigger.clear();
        let row = call_row(&blank, 9, 9, "VIRTUAL");
        assert_eq!((row.trigger_note, row.snapshot), (None, None));
    }

    #[test]
    fn a_calls_row_has_the_market_its_message_told() {
        use engine::regime::{Breadth, Fund, read};
        let mut rec = record(None, "SKIPPED_BUDGET");
        let (fund, nobody) = (Fund::default(), Breadth { above: 0, of: 0 });
        let market = read(rec.at, false, None, &fund, &fund, nobody);
        rec.market = Some(Box::new(market));
        let s = call_row(&rec, 10, 9, "VIRTUAL")
            .snapshot
            .expect("a snapshot");
        assert_eq!(
            (s.at, s.regime.as_str(), s.classifier.as_str()),
            (rec.at, "UNKNOWN", "regime-v1")
        );
        assert!(
            s.features_json
                .contains("\"missing\":\"SPY has 0 daily bars"),
            "{}",
            s.features_json
        );
    }
}
