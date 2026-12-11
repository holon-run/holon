fn write_test_model_config(home: &Path) {
    fs::write(
        home.join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )
    .unwrap();
}

struct ProviderConfigFixture {
    _home: tempfile::TempDir,
    _workspace: tempfile::TempDir,
    config: AppConfig,
}

#[cfg(holon_lib_test_shard = "d")]
async fn ready_observer<T, F, Fut>(mut read: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        match tokio::time::timeout_at(deadline, read())
            .await
            .expect("observer deadline")
        {
            Ok(value) => return value,
            Err(error)
                if error.is::<crate::runtime_db::RuntimeDbRetryableError>()
                    && crate::runtime_error::describe_runtime_error(&error).retryable =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("observer read failed: {error:#}"),
        }
    }
}

fn test_host() -> (tempfile::TempDir, RuntimeHost) {
    test_host_with_reply("done")
}

fn test_host_with_reply(reply: &str) -> (tempfile::TempDir, RuntimeHost) {
    test_host_with_provider(Arc::new(StubProvider::new(reply)))
}

fn test_host_with_silent_peer(peer_id: &'static str) -> (tempfile::TempDir, RuntimeHost) {
    struct SilentPeerProvider(&'static str);

    #[async_trait]
    impl AgentProvider for SilentPeerProvider {
        async fn complete_turn(
            &self,
            request: ProviderTurnRequest,
        ) -> Result<ProviderTurnResponse> {
            let agent_id = &request.prompt_frame.cache.as_ref().unwrap().agent_id;
            let reply = if agent_id == self.0 { "" } else { "done" };
            StubProvider::new(reply).complete_turn(request).await
        }
    }

    test_host_with_provider(Arc::new(SilentPeerProvider(peer_id)))
}

use crate::runtime::http_test_support::test_host_with_provider;

fn empty_test_host() -> (tempfile::TempDir, RuntimeHost) {
    let home = tempdir().unwrap();
    write_test_model_config(home.path());
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.user_home_dir = Some(home.path().to_path_buf());
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    (home, host)
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn pre_server_preparation_skips_missing_default_agent() {
    let home = tempdir().unwrap();
    write_test_model_config(home.path());
    let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    // Fresh install: no agent identities exist yet.
    RuntimeHost::prepare_runtime_storage(&config).unwrap();
    assert!(
        !config
            .agent_root_dir()
            .join(&config.default_agent_id)
            .exists(),
        "pre-server preparation must not materialize a phantom default agent"
    );
    let runtime_db =
        RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())
            .unwrap();
    assert!(
        runtime_db
            .runtime_index_outbox()
            .agent_ids_with_pending()
            .unwrap()
            .is_empty(),
        "no index work should be seeded for a missing default agent"
    );
}

use crate::runtime::http_test_support::restart_fixture_host;

fn canonical_test_host() -> (tempfile::TempDir, RuntimeHost) {
    let home = tempdir().unwrap();
    write_test_model_config(home.path());
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.user_home_dir = Some(home.path().to_path_buf());
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    host.ensure_default_agent_identity().unwrap();
    (home, host)
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn acp_assistant_round_text_is_readable_by_turn() {
    use crate::types::{TranscriptEntry, TranscriptEntryKind};

    let (_home, host) = canonical_test_host();
    let agent_id = host.config().default_agent_id.clone();
    let turn_id = "turn-acp-fixture";
    let round = TranscriptEntry::new(
        &agent_id,
        TranscriptEntryKind::AssistantRound,
        Some(1),
        None,
        serde_json::json!({
            "driver": "acp",
            "session_id": "session-1",
            "turn_id": turn_id,
            "turn_index": 4,
            "work_item_id": "work-fixture",
            "round_purpose": "agent_response",
            "visibility": "operator_visible",
            "blocks": [{"type": "text", "text": "ACP-agy-e2e ok"}],
        }),
    );
    host.runtime_db()
        .transcript_entries()
        .upsert(&round)
        .unwrap();
    // The legacy ACP round carries no turn key; it must stay invisible
    // instead of degrading the turn-scoped text read.
    host.runtime_db()
        .transcript_entries()
        .upsert(&TranscriptEntry::new(
            &agent_id,
            TranscriptEntryKind::AssistantRound,
            Some(1),
            None,
            serde_json::json!({
                "driver": "acp",
                "session_id": "session-1",
                "blocks": [{"type": "text", "text": "legacy placeholder"}],
            }),
        ))
        .unwrap();

    assert_eq!(
        host.assistant_text_for_turn(&agent_id, turn_id)
            .unwrap()
            .as_deref(),
        Some("ACP-agy-e2e ok"),
        "a settled ACP turn must yield its real text, not the placeholder path"
    );
    let entries = host
        .runtime_db()
        .transcript_entries()
        .for_turn_ids(&agent_id, &[turn_id.to_string()])
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, round.id);
}
