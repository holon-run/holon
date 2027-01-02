use super::*;

use std::{process::Command, sync::Arc};

use holon_memory_index::REGISTRY_WORKSPACE_PROFILE_KIND;

use crate::{
    config::AppConfig,
    host::RuntimeHost,
    provider::StubProvider,
    runtime::RuntimeHandle,
    system::{WorkspaceAccessMode, WorkspaceProjectionKind},
    types::{
        AgentState, AuthorityClass, MessageBody, MessageKind, MessageOrigin, Priority,
        WorkItemState,
    },
};
use tempfile::{tempdir, TempDir};

struct WorkspaceFixture {
    _home: TempDir,
    _host: RuntimeHost,
    runtime: RuntimeHandle,
    a: WorkspaceEntry,
    b: WorkspaceEntry,
    worktree: PathBuf,
}

fn git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

impl WorkspaceFixture {
    async fn new() -> Self {
        let home = tempdir().unwrap();
        fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )
        .unwrap();
        let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
        config.user_home_dir = None;
        config.default_agent_id = "default".into();
        config.default_agent_explicitly_configured = false;
        let host =
            RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused"))).unwrap();
        let runtime = host
            .default_runtime_bootstrapped_observed(None)
            .await
            .unwrap();
        let a_path = home.path().join("project-a");
        let b_path = home.path().join("project-b");
        fs::create_dir_all(&a_path).unwrap();
        fs::create_dir_all(&b_path).unwrap();
        git(&a_path, &["init", "--quiet", "-b", "main"]);
        git(
            &a_path,
            &[
                "-c",
                "user.name=Holon Test",
                "-c",
                "user.email=holon-test@example.com",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "fixture",
            ],
        );
        let worktree = home.path().join("existing-worktree");
        git(
            &a_path,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "index-fixture",
                worktree.to_str().unwrap(),
            ],
        );
        let a = WorkspaceEntry::new(
            "ws-index-a",
            a_path.canonicalize().unwrap(),
            Some("activationprofile alpha".into()),
        );
        let b = WorkspaceEntry::new(
            "ws-index-b",
            b_path.canonicalize().unwrap(),
            Some("activationprofile beta".into()),
        );
        runtime.attach_workspace(&a).await.unwrap();
        runtime.attach_workspace(&b).await.unwrap();
        Self {
            _home: home,
            _host: host,
            runtime,
            a,
            b,
            worktree,
        }
    }

    async fn activate(&self, step: usize) {
        match step % 8 {
            0 | 1 | 2 => {
                self.runtime
                    .enter_workspace(
                        if step % 8 == 2 { &self.b } else { &self.a },
                        WorkspaceProjectionKind::CanonicalRoot,
                        WorkspaceAccessMode::SharedRead,
                        None,
                        None,
                    )
                    .await
                    .unwrap();
            }
            3 | 7 => self
                .runtime
                .activate_agent_home(WorkspaceAccessMode::SharedRead, None)
                .await
                .unwrap(),
            4 | 5 => self
                .runtime
                .enter_existing_git_worktree(
                    &self.a,
                    self.worktree.clone(),
                    WorkspaceAccessMode::SharedRead,
                    None,
                )
                .await
                .unwrap(),
            6 => self.runtime.exit_workspace().await.unwrap(),
            _ => unreachable!(),
        }
    }
}

fn assert_no_self_heal(storage: &AppStorage) {
    let agent_id = storage_agent_id(storage);
    assert!(!memory_index_is_dirty(storage));
    assert!(
        memory_index_agent_ids_needing_backfill(storage, std::slice::from_ref(&agent_id))
            .unwrap()
            .is_empty()
    );
    let index = MemoryIndex::open(storage).unwrap();
    assert!(index.store.rebuild_job(&agent_id).unwrap().is_none());
    assert!(index
        .store
        .rebuild_intents_for_agent(&agent_id)
        .unwrap()
        .is_empty());
}

fn drain_incremental(storage: &AppStorage) -> MemorySearchIndexStatus {
    for _ in 0..64 {
        let status = refresh_memory_index_bounded(storage, None, 64).unwrap();
        assert!(status.rebuild_phase.is_none());
        assert!(status.cursor <= status.high_watermark);
        if status.freshness == "fresh" {
            assert_eq!(status.cursor, status.high_watermark);
            assert_eq!(status.pending_count, 0);
            return status;
        }
    }
    panic!("small fixture did not drain");
}

fn index_status_now(storage: &AppStorage) -> MemorySearchIndexStatus {
    MemoryIndex::open(storage)
        .unwrap()
        .index_status(storage, &storage_agent_id(storage))
        .unwrap()
}

fn finish_generation(storage: &AppStorage, generation: &str) -> MemorySearchIndexStatus {
    let agent_id = storage_agent_id(storage);
    for _ in 0..128 {
        let job = MemoryIndex::open(storage)
            .unwrap()
            .store
            .rebuild_job(&agent_id)
            .unwrap()
            .unwrap();
        assert_eq!(job.generation, generation);
        let status = refresh_memory_index_bounded(storage, None, 4).unwrap();
        if status.rebuild_phase.is_none() {
            return status;
        }
    }
    panic!("small fixture generation did not finish");
}

#[tokio::test]
async fn fresh_workspace_activation_does_not_enqueue_self_heal() {
    check_workspace_activation(8).await;
}

mod extended_tests {
    #[tokio::test]
    async fn repeated_workspace_activation_keeps_the_same_watermark() {
        super::check_workspace_activation(16).await;
    }
}

async fn check_workspace_activation(steps: usize) {
    let fixture = WorkspaceFixture::new().await;
    let storage = fixture.runtime.storage();
    rebuild_memory_index(storage, None).unwrap();

    for step in 0..steps {
        fixture.activate(step).await;
        assert_no_self_heal(storage);
        let snapshot = fixture.runtime.execution_snapshot().await.unwrap();
        let results = search_memory(
            storage,
            "activationprofile",
            10,
            snapshot.workspace_id.as_deref(),
            false,
        )
        .unwrap();
        assert!(results
            .iter()
            .all(|result| result.kind != REGISTRY_WORKSPACE_PROFILE_KIND));
    }
    drain_incremental(storage);
    let drained = index_status_now(storage);
    assert_eq!(drained.freshness, "fresh");
    assert_eq!(drained.pending_count, 0);

    // A second pass must not enqueue redundant index work either.
    for step in steps..2 * steps {
        fixture.activate(step).await;
        assert_no_self_heal(storage);
    }
    let repeated = index_status_now(storage);
    assert_eq!(repeated.pending_count, 0);
    assert_eq!(repeated.high_watermark, drained.high_watermark);
    assert_eq!(repeated.freshness, "fresh");
    assert_no_self_heal(storage);
}

#[test]
fn legacy_registry_projection_is_hidden_even_with_an_existing_copy() {
    let home = tempdir().unwrap();
    let storage = AppStorage::new_for_test(home.path()).unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    crate::agent_template::ensure_agent_home_layout(home.path()).unwrap();
    let entry = WorkspaceEntry::new("ws-legacy", home.path().join("project"), None);
    storage.append_workspace_entry(&entry).unwrap();
    let initial_storage = storage;
    let storage = &initial_storage;
    rebuild_memory_index(storage, None).unwrap();
    let active = Some(entry.workspace_id.as_str());
    let legacy_kind = REGISTRY_WORKSPACE_PROFILE_KIND;
    let agent_id = storage_agent_id(storage);
    let source_ref = format!("{legacy_kind}:{}", entry.workspace_id);
    let key = document_key_for(&agent_id, &source_ref);
    let index = MemoryIndex::open(storage).unwrap();
    index
        .store
        .apply_outbox_change(
            "synthetic-old-index",
            &agent_id,
            &PendingSource {
                document_key: key.clone(),
                source_ref: source_ref.clone(),
                source_kind: legacy_kind.into(),
                source_id: entry.workspace_id.clone(),
                operation: "upsert".into(),
            },
            &PreparedPendingSource::Upsert(MemoryDocument {
                source_ref: source_ref.clone(),
                source_kind: legacy_kind.into(),
                scope_kind: "workspace".into(),
                workspace_id: Some(entry.workspace_id.clone()),
                agent_id: agent_id.clone(),
                source_path: None,
                title: "legacyregistrysentinel".into(),
                body: "legacyregistrysentinel".into(),
                sanitized_excerpt: "legacyregistrysentinel".into(),
                metadata: Value::Null,
                updated_at: Utc::now(),
            }),
            1,
        )
        .unwrap();
    index
        .store
        .test_connection()
        .execute(
            "UPDATE memory_index_source_state SET projection_version = -1 WHERE document_key = ?1",
            [&key],
        )
        .unwrap();
    // A legacy delivery can still be present on upgrade. Acknowledging it
    // must not read the registry or update, remove, or retry the old copy.
    let mut index = index;
    index
        .enqueue_upsert(&agent_id, legacy_kind, &entry.workspace_id, &source_ref)
        .unwrap();
    drop(index);
    let assert_hidden = |storage: &AppStorage| {
        assert!(
            search_memory(storage, "legacyregistrysentinel", 1, active, false)
                .unwrap()
                .is_empty()
        );
        assert!(search_memory_query_for_agent_storages(
            storage,
            "legacyregistrysentinel",
            1,
            None,
            true,
            &[agent_id.clone(), "other-agent".into()],
            &[legacy_kind.into()],
            &[],
        )
        .unwrap()
        .results
        .is_empty());
        assert!(get_memory(storage, &source_ref, None, active)
            .unwrap()
            .is_none());
    };
    assert_hidden(storage);
    drain_incremental(storage);
    let index = MemoryIndex::open(storage).unwrap();
    let old_copy: i64 = index
        .store
        .test_connection()
        .query_row(
            "SELECT projection_version FROM memory_index_source_state WHERE document_key = ?1",
            [&key],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(old_copy, -1);
    drop(index);
    assert_hidden(storage);
    assert_no_self_heal(storage);
    drop(initial_storage);

    // Reopen both databases without discarding the old derived documents.
    let restarted = AppStorage::new_for_test(home.path()).unwrap();
    assert_hidden(&restarted);
    assert_no_self_heal(&restarted);
    rebuild_memory_index(&restarted, active).unwrap();
    assert_hidden(&restarted);
    assert_no_self_heal(&restarted);
}

#[test]
fn workspace_search_keeps_scoped_records_and_agent_wide_messages() {
    let home = tempdir().unwrap();
    let storage = AppStorage::new_for_test(home.path()).unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    crate::agent_template::ensure_agent_home_layout(home.path()).unwrap();
    let mut scoped = Vec::new();
    let mut messages = Vec::new();
    for workspace in ["ws-alpha", "ws-beta"] {
        storage
            .append_workspace_entry(&WorkspaceEntry::new(
                workspace,
                home.path().join(workspace),
                None,
            ))
            .unwrap();
        let mut item = WorkItemRecord::new(
            "default",
            "workspacevisibilitymarker",
            WorkItemState::Completed,
        );
        item.workspace_id = workspace.into();
        storage.append_work_item(&item).unwrap();
        let mut message = MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("operator:test".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "workspacevisibilitymarker".into(),
            },
        );
        message.work_item_id = Some(item.id.clone());
        storage.append_message(&message).unwrap();
        messages.push(format!("message:{}", message.id));

        let mut brief = BriefRecord::new(
            "default",
            BriefKind::Result,
            "workspacevisibilitymarker",
            Some(message.id),
            None,
        );
        brief.workspace_id = workspace.into();
        storage.append_brief(&brief).unwrap();
        scoped.push((
            workspace,
            [
                format!("brief:{}", brief.id),
                format!("work_item:{}", item.id),
            ],
        ));
    }

    rebuild_memory_index(&storage, None).unwrap();
    for (workspace, own_refs) in scoped {
        let results = search_memory(
            &storage,
            "workspacevisibilitymarker",
            10,
            Some(workspace),
            false,
        )
        .unwrap();
        let mut actual: Vec<_> = results
            .iter()
            .map(|result| result.source_ref.clone())
            .collect();
        actual.sort();
        // Message projections are agent-scoped even when linked to a work item.
        // Preserve that visibility while excluding the other workspace's records.
        let mut expected = messages.clone();
        expected.extend(own_refs);
        expected.sort();
        assert_eq!(actual, expected);
    }
}

#[test]
fn workspace_registration_is_visible_without_an_index_consumer_or_delivery() {
    let home = tempdir().unwrap();
    let global = AppStorage::new_global_for_test(home.path()).unwrap();
    let db = global.runtime_db().unwrap().unwrap();
    let agent = AppStorage::new_for_agent(home.path().join("owner"), "owner", db.clone()).unwrap();
    let high_watermark = db.runtime_index_outbox().high_watermark().unwrap();

    for (id, owner) in [("ws-global", None), ("ws-owned", Some("owner".to_string()))] {
        let mut entry = WorkspaceEntry::new(id, home.path().join(id), Some("initial".into()));
        entry.owner_agent_id = owner;
        // Exercise both public storage contexts, including registry writes
        // made in a global storage context on behalf of an owner.
        global.append_workspace_entry(&entry).unwrap();
        entry.repo_name = Some("updated".into());
        entry.updated_at += chrono::TimeDelta::seconds(1);
        if entry.owner_agent_id.is_some() {
            agent.append_workspace_entry(&entry).unwrap();
        } else {
            global.append_workspace_entry(&entry).unwrap();
        }
    }

    let listed = global.read_recent_workspace_entries(10).unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed
        .iter()
        .all(|entry| entry.repo_name.as_deref() == Some("updated")));
    assert_eq!(
        db.runtime_index_outbox().high_watermark().unwrap(),
        high_watermark
    );
    assert!(!memory_index_is_dirty(&agent));
    assert!(!memory_index_path(&agent).exists());
}

#[tokio::test]
async fn workspace_activation_during_rebuild_does_not_requeue_generation() {
    let fixture = WorkspaceFixture::new().await;
    let storage = fixture.runtime.storage();
    // Untouched seeds are not indexed. Keep two real rows for a sliced scan.
    std::fs::write(
        agent_memory_self_path(storage.data_dir()),
        "## One\nfirst\n## Two\nsecond\n",
    )
    .unwrap();
    rebuild_memory_index(storage, None).unwrap();
    storage.mark_memory_index_dirty().unwrap();
    request_memory_index_rebuild(storage, None, "explicit_fixture").unwrap();
    let first = refresh_memory_index_bounded(storage, None, 1).unwrap();
    assert_eq!(first.rebuild_phase.as_deref(), Some("scan"));
    assert!(!memory_index_is_dirty(storage));
    let agent_id = storage_agent_id(storage);
    let job = MemoryIndex::open(storage)
        .unwrap()
        .store
        .rebuild_job(&agent_id)
        .unwrap()
        .unwrap();

    for step in 0..16 {
        fixture.activate(step).await;
        assert!(!memory_index_is_dirty(storage));
    }
    let mut updated = fixture.b.clone();
    updated.repo_name = Some("postsnapshotprofile".into());
    updated.updated_at = Utc::now();
    fixture.runtime.attach_workspace(&updated).await.unwrap();
    let completed = finish_generation(storage, &job.generation);
    assert_eq!(completed.cursor, job.runtime_high_watermark);
    assert_eq!(completed.pending_count, 0);
    assert_eq!(completed.cursor, completed.high_watermark);
    assert_no_self_heal(storage);

    drain_incremental(storage);
    assert!(search_memory(
        storage,
        "postsnapshotprofile",
        10,
        Some("ws-index-b"),
        false
    )
    .unwrap()
    .is_empty());
    let drained = index_status_now(storage);
    assert_eq!(drained.freshness, "fresh");
    assert_eq!(drained.pending_count, 0);
    assert_no_self_heal(storage);
}

#[tokio::test]
async fn real_dirty_during_workspace_rebuild_still_requires_self_heal() {
    let fixture = WorkspaceFixture::new().await;
    let storage = fixture.runtime.storage();
    rebuild_memory_index(storage, None).unwrap();
    request_memory_index_rebuild(storage, None, "explicit_fixture").unwrap();
    refresh_memory_index_bounded(storage, None, 1).unwrap();
    let agent_id = storage_agent_id(storage);
    let first_job = MemoryIndex::open(storage)
        .unwrap()
        .store
        .rebuild_job(&agent_id)
        .unwrap()
        .unwrap();

    fs::write(
        agent_memory_self_path(storage.data_dir()),
        "genuinedirtysentinel",
    )
    .unwrap();
    storage.mark_memory_index_dirty().unwrap();
    for step in 0..16 {
        fixture.activate(step).await;
        assert!(memory_index_is_dirty(storage));
    }
    finish_generation(storage, &first_job.generation);
    assert!(memory_index_is_dirty(storage));
    assert_eq!(
        memory_index_agent_ids_needing_backfill(storage, std::slice::from_ref(&agent_id)).unwrap(),
        vec![agent_id.clone()]
    );

    request_memory_index_rebuild(storage, None, "self_heal").unwrap();
    refresh_memory_index_bounded(storage, None, 1).unwrap();
    let recovery_job = MemoryIndex::open(storage)
        .unwrap()
        .store
        .rebuild_job(&agent_id)
        .unwrap()
        .unwrap();
    assert_ne!(recovery_job.generation, first_job.generation);
    finish_generation(storage, &recovery_job.generation);
    drain_incremental(storage);
    assert_no_self_heal(storage);
    assert!(
        search_memory(storage, "genuinedirtysentinel", 10, None, false)
            .unwrap()
            .iter()
            .any(|result| result.source_ref == "agent_memory:self:body")
    );
}
