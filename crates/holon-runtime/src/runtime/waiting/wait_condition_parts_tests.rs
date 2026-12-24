use super::*;

#[test]
fn wait_condition_parts_maps_timer_and_system_wake_kinds() {
    let wake_at = Utc::now() + chrono::Duration::seconds(30);
    for (case, wake, resource, deadline, expected_kind, expected_ref, expected_sources) in [
        (
            "timer",
            WaitForWakeKind::Timer,
            Some("timer-1".into()),
            Some(wake_at),
            WaitConditionKind::Timer,
            Some("timer-1"),
            vec![WakeSource::Timer { wake_at }],
        ),
        (
            "system",
            WaitForWakeKind::System,
            None,
            None,
            WaitConditionKind::System,
            None,
            vec![WakeSource::SystemTick],
        ),
    ] {
        let (kind, subject_ref, wake_sources) =
            wait_condition_parts(wake, resource, deadline, None)
                .unwrap_or_else(|err| panic!("case={case}: unexpected error: {err}"));
        assert_eq!(kind, expected_kind, "case={case}");
        assert_eq!(subject_ref.as_deref(), expected_ref, "case={case}");
        assert_eq!(wake_sources, expected_sources, "case={case}");
    }
}
