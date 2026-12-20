use super::*;
use chrono::TimeZone;

fn connection() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE usage_attempts (
                   attempt_id TEXT PRIMARY KEY,
                   agent_id TEXT NOT NULL,
                   turn_id TEXT,
                   work_item_id TEXT,
                   task_id TEXT,
                   round_index INTEGER,
                   attempt_index INTEGER NOT NULL,
                   started_at TEXT NOT NULL,
                   day TEXT NOT NULL,
                   provider TEXT NOT NULL,
                   endpoint TEXT NOT NULL,
                   model_id TEXT NOT NULL,
                   model_ref TEXT NOT NULL,
                   transport TEXT,
                   service_tier TEXT,
                   outcome TEXT NOT NULL,
                   failure_category TEXT,
                   uncached_input_tokens INTEGER,
                   cache_read_tokens INTEGER,
                   cache_write_tokens INTEGER,
                   output_tokens INTEGER,
                   reasoning_tokens INTEGER,
                   token_usage_source TEXT NOT NULL,
                   trace_id TEXT,
                   span_id TEXT
                 );",
        )
        .unwrap();
    connection
}

fn record(attempt_id: &str, endpoint: &str, usage: Option<UsageTokenCounts>) -> UsageAttemptRecord {
    UsageAttemptRecord {
        attempt_id: attempt_id.into(),
        agent_id: "agent-1".into(),
        turn_id: Some("turn-1".into()),
        work_item_id: None,
        task_id: None,
        round_index: Some(1),
        attempt_index: 1,
        started_at: Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap(),
        provider: "opencode-go".into(),
        endpoint: endpoint.into(),
        model_id: "kimi-k2".into(),
        model_ref: format!("opencode-go@{endpoint}/kimi-k2"),
        transport: Some("openai_chat".into()),
        service_tier: None,
        outcome: UsageAttemptOutcome::Success,
        failure_category: None,
        token_usage: usage,
        trace_id: None,
        span_id: None,
    }
}

#[test]
fn missing_usage_rows_stay_distinct_from_zero_usage() {
    let connection = connection();
    let reported = UsageTokenCounts {
        uncached_input_tokens: 100,
        cache_read_tokens: 10,
        cache_write_tokens: 5,
        output_tokens: 20,
        reasoning_tokens: None,
    };
    append_usage_attempts(
        &connection,
        &[
            record("a", "default", Some(reported)),
            record("b", "default", None),
        ],
    )
    .unwrap();

    let day = NaiveDate::from_ymd_opt(2026, 1, 2).unwrap();
    let totals = usage_daily_totals(&connection, None, day, day).unwrap();
    assert_eq!(totals.len(), 1);
    assert_eq!(totals[0].attempts, 2);
    assert_eq!(totals[0].reported_attempts, 1);
    assert_eq!(totals[0].missing_attempts, 1);
    assert_eq!(totals[0].uncached_input_tokens, 100);
    assert_eq!(totals[0].output_tokens, 20);
}

#[test]
fn repeated_attempt_id_does_not_duplicate() {
    let connection = connection();
    let usage = UsageTokenCounts {
        uncached_input_tokens: 1,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 1,
        reasoning_tokens: None,
    };
    let record = record("a", "default", Some(usage));
    append_usage_attempts(&connection, std::slice::from_ref(&record)).unwrap();
    append_usage_attempts(&connection, &[record]).unwrap();
    assert_eq!(usage_attempt_count(&connection, None).unwrap(), 1);
}

#[test]
fn endpoints_stay_separate() {
    let connection = connection();
    append_usage_attempts(
        &connection,
        &[record("a", "default", None), record("b", "messages", None)],
    )
    .unwrap();
    let endpoints: Vec<String> = connection
        .prepare("SELECT endpoint FROM usage_attempts ORDER BY attempt_id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        endpoints,
        vec!["default".to_string(), "messages".to_string()]
    );
}
