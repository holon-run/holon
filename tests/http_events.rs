mod support;

macro_rules! http_async_tests {
    ($($name:ident),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $name() -> anyhow::Result<()> {
                support::http_events::$name().await
            }
        )+
    };
}

http_async_tests!(
    events_route_supports_cursor_pagination,
    events_route_reads_raw_history_without_original_writer,
    events_route_supports_cursor_replay,
    events_stream_supports_cursor_and_rfc3339_ts,
    events_stream_receives_live_events_without_polling_replay,
    global_events_stream_receives_roster_hints_without_event_payloads,
    events_stream_closes_on_lag_and_recovers_from_contiguous_cursor,
    global_events_stream_closes_on_lag_and_recovers_per_agent,
    events_route_keeps_correlation_facts_in_payload,
    events_route_payload_includes_full_fields,
    events_route_keeps_all_display_levels_with_bounded_pages,
    events_stream_includes_tool_payload,
    tool_execution_route_returns_canonical_output,
    tool_execution_artifact_route_reads_scoped_content,
    tool_execution_artifact_route_rejects_outside_data_dir,
    events_stream_includes_assistant_round_payload,
    events_stream_preserves_raw_payload_with_control_auth,
    events_page_cursor_seq_seeds_stream_resume,
    state_snapshot_bounds_large_projection_fields,
    events_stream_requires_control_auth_when_configured,
    events_stream_with_missing_cursor_returns_not_found,
    events_page_and_stream_emit_matching_projection_effects,
    unsafe_event_blocks_replay_without_disabling_projection_effect_after_reopen,
    filtered_event_page_does_not_claim_raw_continuity,
);
