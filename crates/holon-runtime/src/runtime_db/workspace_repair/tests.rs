use super::*;
use crate::system::{WorkspaceAccessMode, WorkspaceProjectionKind};
use crate::types::ActiveWorkspaceEntry;
use chrono::{Duration, Utc};
use rusqlite::params;

const OLD: &str = "legacy-workspace-id";
const DEFAULT_AGENT: &str = "repair-fixture";

struct Fixture {
    home: tempfile::TempDir,
    db: RuntimeDb,
    entry: WorkspaceEntry,
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let db = RuntimeDb::open_and_migrate(
            home.path().join("runtime.sqlite"),
            home.path().join("runtime.lock"),
        )
        .unwrap();
        let entry = WorkspaceEntry::new(OLD, home.path().join("repo"), Some("repo".into()));
        let fixture = Self { home, db, entry };
        fixture.put(&fixture.entry);
        fixture
    }

    fn put(&self, entry: &WorkspaceEntry) {
        self.db
            .transaction(|tx| {
                holon_storage::evidence::upsert_workspace_entry_tx(tx, entry)?;
                Ok(())
            })
            .unwrap();
    }

    fn sql(&self, sql: &str, values: impl rusqlite::Params + Clone) {
        self.db
            .transaction(|tx| {
                tx.execute(sql, values.clone())?;
                Ok(())
            })
            .unwrap();
    }

    fn entries(&self) -> Vec<Vec<rusqlite::types::Value>> {
        let conn = self.db.connection().unwrap();
        let mut stmt = conn
            .prepare("SELECT * FROM workspace_entries ORDER BY workspace_id")
            .unwrap();
        let columns = stmt.column_count();
        stmt.query_map([], |row| (0..columns).map(|i| row.get(i)).collect())
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn repair(&self, path: &Path) -> WorkspaceRepairResponse {
        repair_workspace(&self.db, self.home.path(), DEFAULT_AGENT, path).unwrap()
    }

    fn assert_blocked_at(&self, path: &Path, reason: &str) -> WorkspaceRepairResponse {
        let before = self.entries();
        let result = self.repair(path);
        assert_eq!(result.status, Status::Blocked);
        assert_eq!(result.changed_rows, 0);
        assert_eq!(result.reason.as_deref(), Some(reason));
        assert!(result.operator_hint.unwrap().contains("operator"));
        assert_eq!(self.entries(), before);
        WorkspaceRepairResponse {
            operator_hint: None,
            ..result
        }
    }

    fn assert_blocked(&self, reason: &str) {
        self.assert_blocked_at(&self.entry.workspace_anchor, reason);
    }

    fn set_state(&self, state: &AgentState) {
        self.db
            .transaction(|tx| super::super::evidence::upsert_agent_state_tx(tx, state))
            .unwrap();
    }

    fn put_work_item(&self, item: &WorkItemRecord) {
        self.sql(
            "INSERT INTO work_items
                (work_item_id, agent_id, state, objective, revision, created_at, updated_at, payload_json)
             VALUES (?1, ?2, 'open', ?3, 1, ?4, ?4, ?5)",
            params![
                item.id,
                item.agent_id,
                item.objective,
                item.created_at.to_rfc3339(),
                serde_json::to_string(item).unwrap(),
            ],
        );
    }
}

#[test]
fn repaired_id_replaces_published_legacy_id_before_any_further_write() {
    let f = Fixture::new();
    f.db.prepare_workspace_context().unwrap();
    f.db.with_workspace_context(|context| {
        assert_eq!(
            context.entry(OLD)?.unwrap().workspace_anchor,
            f.entry.workspace_anchor
        );
        Ok(())
    })
    .unwrap();

    let repaired = f.repair(&f.entry.workspace_anchor);
    assert_eq!(repaired.status, Status::Repaired);
    f.db.with_workspace_context(|context| {
        assert!(context.entry(OLD)?.is_none());
        let current = context.entry(&repaired.expected_workspace_id)?.unwrap();
        assert_eq!(current.workspace_anchor, f.entry.workspace_anchor);
        assert_eq!(current.created_at, f.entry.created_at);
        Ok(())
    })
    .unwrap();
}

#[test]
fn json_only_work_item_workspace_references_block() {
    use crate::types::{WorkItemPlanArtifact, WorkItemRef, WorkItemRefStatus, WorkItemState};

    for location in ["item", "plan", "ref"] {
        let f = Fixture::new();
        let mut item = WorkItemRecord::new("an-agent", "repair fixture", WorkItemState::Open);
        match location {
            "item" => item.workspace_id = OLD.into(),
            "plan" => {
                item.plan_artifact = Some(WorkItemPlanArtifact {
                    owner_agent_id: item.agent_id.clone(),
                    workspace_id: OLD.into(),
                    workspace_alias: None,
                    relative_path: "plan.md".into(),
                    path: f.entry.workspace_anchor.join("plan.md"),
                    hash: "fixture".into(),
                    bytes: 0,
                    updated_at: item.updated_at,
                    preview: String::new(),
                    preview_complete: true,
                })
            }
            _ => item.work_refs.push(WorkItemRef {
                kind: WorkItemRefKind::Workspace,
                ref_id: format!("workspace:{OLD}"),
                title: None,
                reason: "repair fixture".into(),
                status: WorkItemRefStatus::Archived,
                last_seen_at: item.updated_at,
                source_ref: None,
                metadata: Default::default(),
            }),
        }
        f.put_work_item(&item);
        f.assert_blocked("work_item_reference");
    }
}

#[test]
fn json_only_brief_workspace_reference_blocks_but_plain_text_does_not() {
    let f = Fixture::new();
    let mut brief = BriefRecord::new("an-agent", crate::types::BriefKind::Result, OLD, None, None);
    let put =
        |brief: &BriefRecord| {
            f.sql(
            "INSERT OR REPLACE INTO briefs (evidence_id, agent_id, created_at, kind, payload_json)
             VALUES (?1, ?2, ?3, 'result', ?4)",
            params![
                brief.id, brief.agent_id, brief.created_at.to_rfc3339(),
                serde_json::to_string(brief).unwrap(),
            ],
        );
        };
    let original_workspace_id = std::mem::replace(&mut brief.workspace_id, OLD.into());
    put(&brief);
    f.assert_blocked("brief_reference");
    brief.workspace_id = original_workspace_id;
    put(&brief);
    assert_eq!(f.repair(&f.entry.workspace_anchor).status, Status::Repaired);
}

#[test]
fn undecodable_json_only_reference_snapshot_blocks() {
    let f = Fixture::new();
    let item = WorkItemRecord::new(
        "an-agent",
        "repair fixture",
        crate::types::WorkItemState::Open,
    );
    f.put_work_item(&item);
    f.sql("UPDATE work_items SET payload_json = '{invalid'", []);
    f.assert_blocked("unverifiable_workspace_references");
}

#[test]
fn non_current_binding_blocks_even_when_no_agent_selects_the_workspace() {
    let f = Fixture::new();
    let mut state = AgentState::new("an-agent");
    state.attached_workspaces.push(OLD.into());
    f.set_state(&state);
    f.assert_blocked("agent_workspace_reference");
}

#[test]
fn selected_workspace_blocks_even_if_not_in_attached_set() {
    let f = Fixture::new();
    let root = f.entry.workspace_anchor.clone();
    let mut state = AgentState::new("an-agent");
    state.active_workspace_entry = Some(ActiveWorkspaceEntry {
        workspace_id: OLD.into(),
        workspace_anchor: root.clone(),
        execution_root_id: "root".into(),
        execution_root: root.clone(),
        projection_kind: WorkspaceProjectionKind::CanonicalRoot,
        access_mode: WorkspaceAccessMode::ExclusiveWrite,
        cwd: root,
        occupancy_id: None,
        projection_metadata: None,
    });
    f.set_state(&state);
    f.assert_blocked("agent_workspace_reference");
}

#[test]
fn removed_execution_root_blocks() {
    let f = Fixture::new();
    let now = Utc::now();
    let root = ExecutionRootEntry {
        execution_root_id: "retained-root".into(),
        workspace_id: OLD.into(),
        filesystem_path: f.entry.workspace_anchor.clone(),
        root_kind: WorkspaceProjectionKind::CanonicalRoot,
        worktree: None,
        created_at: now,
        removed_at: Some(now),
    };
    f.db.transaction(|tx| {
        holon_storage::evidence::upsert_execution_root_entry_tx(tx, &root)?;
        Ok(())
    })
    .unwrap();
    f.assert_blocked("execution_root_reference");
}

#[test]
fn occupancy_blocks_even_after_release() {
    for released_at in [None, Some(Utc::now())] {
        let f = Fixture::new();
        let occupancy = WorkspaceOccupancyRecord {
            occupancy_id: "retained-occupancy".into(),
            execution_root_id: "root".into(),
            workspace_id: OLD.into(),
            holder_agent_id: "an-agent".into(),
            access_mode: WorkspaceAccessMode::ExclusiveWrite,
            acquired_at: Utc::now() - Duration::seconds(1),
            released_at,
        };
        f.db.transaction(|tx| {
            holon_storage::evidence::upsert_workspace_occupancy_tx(tx, &occupancy)?;
            Ok(())
        })
        .unwrap();
        f.assert_blocked("workspace_occupancy_reference");
    }
}

#[test]
fn episode_anchor_blocks_but_free_text_does_not_count_as_a_reference() {
    let now = Utc::now().to_rfc3339();
    for id in [OLD, "unrelated-workspace"] {
        let f = Fixture::new();
        let payload = serde_json::json!({
            "id": "episode",
            "agent_id": "an-agent",
            "workspace_id": id,
            "created_at": now,
            "finalized_at": now,
            "start_turn_index": 1,
            "end_turn_index": 2,
            "boundary_reason": "wait_boundary",
            "objective": OLD
        });
        f.sql(
            "INSERT INTO context_episode_anchors
              (episode_id, agent_id, workspace_id, boundary_reason, start_turn_index,
               end_turn_index, started_at, ended_at, payload_json)
             VALUES ('episode', 'an-agent', ?1, 'wait_boundary', 1, 2, ?2, ?2, ?3)",
            params![id, now, payload.to_string()],
        );
        if id == OLD {
            f.assert_blocked("episode_anchor_reference");
        } else {
            assert_eq!(f.repair(&f.entry.workspace_anchor).status, Status::Repaired);
        }
    }
}

#[test]
fn updated_registration_and_duplicate_anchor_block() {
    let f = Fixture::new();
    f.put(&WorkspaceEntry {
        updated_at: f.entry.created_at + Duration::seconds(1),
        ..f.entry.clone()
    });
    f.assert_blocked("workspace_was_updated");

    let f = Fixture::new();
    f.put(&WorkspaceEntry::new(
        "duplicate",
        f.entry.workspace_anchor.clone(),
        None,
    ));
    f.assert_blocked("ambiguous_workspace_path");
}

#[test]
fn target_id_collision_blocks() {
    let f = Fixture::new();
    let expected = deterministic_workspace_id(&f.entry.workspace_anchor);
    f.put(&WorkspaceEntry::new(
        &expected,
        f.home.path().join("other"),
        None,
    ));
    let result = f.assert_blocked_at(&f.entry.workspace_anchor, "expected_id_occupied");
    assert_eq!(result.expected_workspace_id, expected);
    assert_eq!(result.old_workspace_id.as_deref(), Some(OLD));
}

#[test]
fn agent_home_is_protected_even_without_kind_metadata() {
    let f = Fixture::new();
    let path = f.home.path().join("agents").join(DEFAULT_AGENT);
    f.put(&WorkspaceEntry::new("legacy-home-id", path.clone(), None));
    let result = f.assert_blocked_at(&path, "protected_workspace");
    assert_eq!(
        result.expected_workspace_id,
        agent_home_workspace_id(DEFAULT_AGENT)
    );
}

#[test]
fn invalid_and_inconsistent_registration_payloads_block() {
    let f = Fixture::new();
    f.sql("UPDATE workspace_entries SET repo_name = 'unmatched'", []);
    f.assert_blocked("unverifiable_workspace_entry");
    f.sql("UPDATE workspace_entries SET payload_json = '{invalid'", []);
    f.assert_blocked("unverifiable_workspace_entry");
}

#[test]
fn undecodable_reference_snapshot_blocks() {
    let f = Fixture::new();
    f.set_state(&AgentState::new("an-agent"));
    f.sql("UPDATE agent_states SET payload_json = '{invalid'", []);
    f.assert_blocked("unverifiable_workspace_references");
}

#[test]
fn missing_path_does_not_create_a_registration() {
    let f = Fixture::new();
    let before = f.entries();
    let result = f.repair(&f.home.path().join("not-registered"));
    assert_eq!(result.status, Status::Unchanged);
    assert_eq!(result.changed_rows, 0);
    assert_eq!(result.reason.as_deref(), Some("not_registered"));
    assert_eq!(f.entries(), before);
}

#[test]
fn failed_update_rolls_back_the_already_executed_row_change() {
    let f = Fixture::new();
    f.sql(
        "CREATE TRIGGER fail_workspace_repair AFTER UPDATE OF workspace_id ON workspace_entries
         BEGIN SELECT RAISE(FAIL, 'test failure after updating the row'); END",
        [],
    );
    let result = f.assert_blocked_at(&f.entry.workspace_anchor, "transaction_failed");
    assert_eq!(result.old_workspace_id.as_deref(), Some(OLD));
}

#[test]
fn concurrent_repairs_change_exactly_one_row_in_total() {
    let f = Fixture::new();
    let gate = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let repair = || {
            gate.wait();
            f.repair(&f.entry.workspace_anchor)
        };
        let first = scope.spawn(repair);
        let other = scope.spawn(repair);
        let statuses = [first.join().unwrap(), other.join().unwrap()];
        assert!(statuses
            .iter()
            .any(|r| r.status == Status::Repaired && r.changed_rows == 1));
        assert!(statuses
            .iter()
            .any(|r| r.status == Status::Unchanged && r.changed_rows == 0));
    });
    let rows = f.entries();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0][0],
        rusqlite::types::Value::Text(deterministic_workspace_id(&f.entry.workspace_anchor))
    );
}
