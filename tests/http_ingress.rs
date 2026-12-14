mod support;

macro_rules! http_async_tests {
    ($($name:ident),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $name() -> anyhow::Result<()> {
                support::http_ingress::$name().await
            }
        )+
    };
}

http_async_tests!(
    public_channel_enqueue_rejects_stopped_agent_without_queueing,
    public_enqueue_rejects_privileged_origin_and_trust_override,
    authenticated_webhook_disposition_keeps_low_authority_and_hides_isolated_source,
);
