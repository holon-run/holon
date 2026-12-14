#[path = "support/runtime_waiting.rs"]
mod runtime_waiting;

mod support;

macro_rules! runtime_async_tests {
    ($($name:ident),* $(,)?) => {
        $(
            #[tokio::test]
            async fn $name() -> anyhow::Result<()> {
                runtime_waiting::$name().await
            }
        )*
    };
}

macro_rules! http_async_tests {
    ($($name:ident),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $name() -> anyhow::Result<()> {
                support::http_callback::$name().await
            }
        )+
    };
}

macro_rules! operator_ingress_async_tests {
    ($($name:ident),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $name() -> anyhow::Result<()> {
                support::http_operator_ingress::$name().await
            }
        )+
    };
}

runtime_async_tests!(
    timer_tick_wakes_sleeping_session,
    stopped_agent_ignores_wake_hint,
    notify_operator_records_default_public_and_private_child_targets,
    notify_operator_is_not_in_model_facing_registry,
    notify_operator_prefers_reply_route_for_delivery,
    notify_operator_ignores_reply_route_when_binding_no_longer_matches,
    notify_operator_falls_back_to_default_route_without_reply_route,
    default_external_ingress_register_and_revoke_state,
    stopped_agent_cannot_recreate_default_external_ingress,
    timer_wait_surfaces_waiting_reason,
);

// This test spawns a background runtime task via tokio::spawn; use a
// multi-threaded runtime so the background task is not starved by the
// test's own polling loop on a single-threaded runtime.
#[tokio::test(flavor = "multi_thread")]
async fn wake_hint_coalesces_while_running_and_reenters_once() -> anyhow::Result<()> {
    runtime_waiting::wake_hint_coalesces_while_running_and_reenters_once().await
}

http_async_tests!(
    callback_enqueue_message_repeats_until_cancelled,
    callback_wake_hint_routes_through_wake_hint,
    callback_capability_routes_only_to_owning_agent,
    callback_wake_hint_rejects_stopped_public_agent_without_side_effects,
    unknown_callback_token_is_rejected,
    callback_wake_alias_accepts_inbox_webhook_tokens_directly,
    wake_callback_without_content_type_accepts_binary_body,
    callback_enqueue_rejects_stopped_public_agent_after_restart,
    callback_wake_alias_rejects_token_revoked_during_body_upload,
    callback_wake_alias_isolates_operator_legacy_callback_webhook_and_preserves_revocation,
);

operator_ingress_async_tests!(
    operator_ingress_records_remote_operator_provenance,
    operator_ingress_defaults_provider_provenance_from_binding,
    operator_ingress_requires_control_auth,
    operator_transport_binding_validates_delivery_auth_and_redacts_audit,
    operator_ingress_validates_binding_and_actor,
    operator_ingress_rejects_stopped_agent_without_queueing,
    operator_notification_delivery_callback_records_acceptance,
    operator_notification_delivery_callback_records_failed_submit,
);
