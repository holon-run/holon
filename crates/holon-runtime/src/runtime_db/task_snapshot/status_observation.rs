//! Bounded TaskStatus metadata from canonical control and delegation rows.
use super::*;
use crate::types::{TaskKind, TaskRecord, TaskStatus};
use serde_json::Value;

pub(super) fn child_id(task: &TaskRecord) -> Option<&str> {
    let detail = task.detail.as_ref()?;
    let id = detail.get("child_agent_id")?.as_str()?;
    (task.kind.is_child_agent()
        || (task.kind == TaskKind::ActorInvocation
            && detail.get("created_new_subagent").and_then(Value::as_bool) == Some(true)))
    .then_some(id)
}

pub(in crate::runtime_db) fn observe_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    selected: &[Arc<QualifiedTaskFact>],
) -> Result<TaskStatusProjectionCoverage> {
    observe_with_reused_heads_tx(tx, scope, selected, None)
}

pub(super) fn observe_with_reused_heads_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    selected: &[Arc<QualifiedTaskFact>],
    mut previous: Option<&mut TaskStatusProjectionCoverage>,
) -> Result<TaskStatusProjectionCoverage> {
    let mut coverage = TaskStatusProjectionCoverage::default();
    for record in selected {
        let CanonicalTaskFact::Task(task) = &record.fact else {
            continue;
        };
        ensure!(
            record.locator.scope == *scope && task.agent_id == scope.agent_id,
            "TaskStatus observation crossed its selected Task scope"
        );
        // With no cleanup artifact or child relation the projection is a pure
        // function of this exact Task version. Move its head instead of cloning.
        let inert = child_id(task).is_none()
            && (!matches!(
                task.status,
                TaskStatus::Completed
                    | TaskStatus::Failed
                    | TaskStatus::Cancelled
                    | TaskStatus::Interrupted
            ) || !task
                .detail
                .as_ref()
                .and_then(|v| v.get("worktree"))
                .is_some_and(Value::is_object));
        if let Some(old) = previous.as_deref_mut().filter(|_| inert) {
            let reusable = old.heads.get(&task.id).is_some_and(|head|
                head.task == record.locator
                && matches!(&head.worktree, TaskWorktreeObservation::Observed { fields } if fields.is_empty())
                && matches!(&head.delegation, TaskDelegationObservation::Observed { latest: None }));
            if reusable {
                let (key, head) = old
                    .heads
                    .remove_entry(&task.id)
                    .expect("checked original head");
                ensure!(
                    coverage.heads.insert(key, head).is_none(),
                    "duplicate selected TaskStatus observation"
                );
                continue;
            }
        }
        let worktree = observe_worktree(tx, scope, task)?;
        let delegation = observe_delegation(tx, task)?;
        ensure!(
            coverage
                .heads
                .insert(
                    task.id.clone(),
                    TaskStatusProjectionObservation {
                        task: record.locator.clone(),
                        worktree,
                        delegation,
                    }
                )
                .is_none(),
            "duplicate selected TaskStatus observation"
        );
    }
    Ok(coverage)
}

// Project only the cleanup fields. SQLite keeps unrelated evidence bodies out
// of the Rust decode path.
const CONTROL_CLEANUP_SCOPE: &str = "
    FROM control_cancellation_obligations c
    WHERE c.agent_id=?1 AND c.identity_incarnation=?2 AND c.target_identity=?3
      AND c.target_kind='worktree' AND c.state='completed'";

const CONTROL_CLEANUP_FIELDS: &str = "
    FROM json_each(c.completion_evidence_json,'$.detail.worktree') e
    WHERE e.key IN ('cleanup_status','cleanup_reason','cleanup_error','auto_cleaned_up',
        'changed_files','retained_for_review','actual_branch','branch_cleanup_status',
        'branch_cleanup_error')";

fn observe_worktree(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    task: &TaskRecord,
) -> Result<TaskWorktreeObservation> {
    let artifact = task.detail.as_ref().and_then(|v| v.get("worktree"));
    if !matches!(
        task.status,
        TaskStatus::Completed
            | TaskStatus::Failed
            | TaskStatus::Cancelled
            | TaskStatus::Interrupted
    ) || !artifact.is_some_and(Value::is_object)
    {
        return Ok(TaskWorktreeObservation::Observed {
            fields: BTreeMap::new(),
        });
    }
    let created_at = serde_json::to_value(task.created_at)?;
    let mut query = tx.prepare(&format!(
        "SELECT c.target_generation_json,
            COALESCE((SELECT json_group_object(e.key, CASE e.type
                WHEN 'object' THEN json(e.value) WHEN 'array' THEN json(e.value)
                WHEN 'true' THEN json('true') WHEN 'false' THEN json('false')
                WHEN 'null' THEN json('null') ELSE e.value END)
                {CONTROL_CLEANUP_FIELDS}), '{{}}')
         {CONTROL_CLEANUP_SCOPE}
         ORDER BY c.updated_at ASC,c.command_id ASC,c.obligation_id ASC"
    ))?;
    let mut rows = query.query(params![scope.agent_id, scope.identity_incarnation, task.id])?;
    let mut fields = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let generation: Value = serde_json::from_str(&row.get::<_, String>(0)?)?;
        let saved: BTreeMap<String, Value> = serde_json::from_str(&row.get::<_, String>(1)?)?;
        ensure!(
            saved
                .keys()
                .all(|name| TASK_WORKTREE_CLEANUP_FIELDS.contains(&name.as_str())),
            "TaskStatus source contains non-cleanup metadata"
        );
        if generation.get("created_at") == Some(&created_at)
            && rejoin_matches(&generation, task)
            && generation.get("artifact") == artifact
        {
            fields.extend(saved);
        }
    }
    Ok(TaskWorktreeObservation::Observed { fields })
}

/// New targets bind the planned terminal shape; old exact receipts stay immutable.
fn rejoin_matches(generation: &Value, task: &TaskRecord) -> bool {
    crate::runtime::task_generation::control_terminal_rejoin_matches(task, generation)
}

fn observe_delegation(
    tx: &Transaction<'_>,
    task: &TaskRecord,
) -> Result<TaskDelegationObservation> {
    let Some(child) = child_id(task) else {
        return Ok(TaskDelegationObservation::Observed { latest: None });
    };
    let latest: Option<TaskDelegationMetadata> = tx
        .query_row(
            "SELECT child_agent_id,parent_work_item_id,child_work_item_id,delegation_id
             FROM work_item_delegations WHERE child_agent_id=?1
             ORDER BY updated_at DESC,created_at DESC,delegation_id ASC LIMIT 1",
            [child],
            |row| {
                Ok(TaskDelegationMetadata {
                    child_agent_id: row.get(0)?,
                    parent_work_item_id: row.get(1)?,
                    child_work_item_id: row.get(2)?,
                    delegation_id: row.get(3)?,
                })
            },
        )
        .optional()?;
    if let Some(ref latest) = latest {
        ensure!(
            latest.child_agent_id == child,
            "TaskStatus delegation source crossed original child"
        );
    }
    Ok(TaskDelegationObservation::Observed { latest })
}

/// Other parents can change a selected child's latest delegation without
/// changing this owner's Task lane. Recheck the admitted head, not its body.
pub(super) fn delegation_heads_match_tx(
    tx: &Transaction<'_>,
    selected: &[Arc<QualifiedTaskFact>],
    coverage: &TaskStatusProjectionCoverage,
) -> Result<bool> {
    for record in selected {
        let CanonicalTaskFact::Task(task) = &record.fact else {
            continue;
        };
        let Some(child) = child_id(task) else {
            continue;
        };
        let head = coverage
            .heads
            .get(&task.id)
            .context("selected Task lacks its status observation")?;
        let latest = match &head.delegation {
            TaskDelegationObservation::Observed { latest } => latest.as_ref(),
            TaskDelegationObservation::Unavailable => return Ok(false),
        };
        // Compare inside SQLite: a replacement's strings need not be loaded
        // or admitted to the reader's material budget on the writer.
        let matches: Option<bool> = tx
            .query_row(
                "SELECT parent_work_item_id IS ?2 AND child_work_item_id IS ?3 AND delegation_id IS ?4
                 FROM work_item_delegations WHERE child_agent_id=?1
                 ORDER BY updated_at DESC,created_at DESC,delegation_id ASC LIMIT 1",
                params![
                    child,
                    latest.map(|value| value.parent_work_item_id.as_str()),
                    latest.map(|value| value.child_work_item_id.as_str()),
                    latest.map(|value| value.delegation_id.as_str()),
                ],
                |row| row.get(0),
            )
            .optional()?;
        if matches != latest.map(|_| true) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Discovery only. The canonical publication and current owner still authorize actors.
pub(in crate::runtime_db) fn sync_child_observers_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    selected: &[Arc<QualifiedTaskFact>],
) -> Result<()> {
    tx.execute(
        "DELETE FROM task_status_child_observers WHERE agent_id=?1 AND identity_incarnation=?2",
        params![scope.agent_id, scope.identity_incarnation],
    )?;
    for record in selected {
        let CanonicalTaskFact::Task(task) = &record.fact else {
            continue;
        };
        let Some(child) = child_id(task) else {
            continue;
        };
        ensure!(
            record.locator.scope == *scope && task.agent_id == scope.agent_id,
            "TaskStatus observer index crossed scope"
        );
        ensure!(
            publication(tx, scope, &record.locator.key)?
                == Some(TaskPublication {
                    revision: record.locator.revision,
                    availability: TaskAvailability::Present,
                }),
            "TaskStatus child observer lacks its original Task publication"
        );
        tx.execute(
            "INSERT INTO task_status_child_observers(agent_id,identity_incarnation,task_id,child_agent_id,task_revision,content_digest,projection_digest)
             VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![scope.agent_id,scope.identity_incarnation,task.id,child,record.locator.revision,record.locator.content_digest,record.locator.projection_digest],
        )?;
    }
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{WorkItemDelegationRecord, WorkItemDelegationState};

    fn selected(tx: &Transaction<'_>) -> Result<Arc<QualifiedTaskFact>> {
        let scope = super::super::tests::scope();
        let mut task = super::super::tests::task("selected-status", TaskStatus::Cancelled);
        task.kind = TaskKind::WorktreeSubagentTask;
        task.detail = Some(
            serde_json::json!({"child_agent_id":"shared-child","worktree":{"path":"/original","branch":"original"}}),
        );
        let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]);
        let proof = prepare_task_write_tx(tx, &scope, &keys)?;
        repositories::upsert_task_tx(tx, &task)?;
        let facts = register_task_writes_tx(
            tx,
            &proof,
            &keys,
            &AgentState::new(&scope.agent_id),
            &super::super::tests::request(),
        )?;
        Ok(facts
            .delta
            .records
            .into_iter()
            .find(|r| r.locator.key.id == task.id)
            .unwrap())
    }

    fn seed_control(
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        task: &TaskRecord,
        command: &str,
        fields: Value,
    ) -> Result<()> {
        let at = repositories::timestamp(task.updated_at);
        let generation = serde_json::json!({"created_at":task.created_at,
            "rejoin":task.rejoin_fence().ok(),"artifact":task.detail.as_ref().unwrap()["worktree"]});
        let evidence = serde_json::json!({
            "detail":{"worktree":fields,"irrelevant":"unused".repeat(4096)},
        });
        tx.execute(
            "INSERT INTO control_command_receipts VALUES(?1,?2,?3,1,'stop','invocation','command',?4,'{}','{}')",
            params![scope.agent_id, scope.identity_incarnation, command, at],
        )?;
        tx.execute(
            "INSERT INTO control_cancellation_obligations VALUES(?1,?2,?3,'worktree','worktree',?4,?5,?6,'completed',?6,'{}',?7)",
            params![scope.agent_id, scope.identity_incarnation, command, task.id, generation.to_string(), at, evidence.to_string()],
        )?;
        Ok(())
    }

    #[test]
    fn selected_status_reads_canonical_cleanup_and_global_delegation_without_shadows() -> Result<()>
    {
        let (_home, db) = super::super::tests::fresh()?;
        let scope = super::super::tests::scope();
        let task = db.transaction(selected)?;
        let CanonicalTaskFact::Task(body) = &task.fact else {
            unreachable!()
        };
        db.transaction(|tx| {
            tx.execute_batch(
                "DROP TABLE IF EXISTS task_status_control_sources;
                 DROP TABLE IF EXISTS task_status_delegation_sources;
                 DROP TABLE IF EXISTS task_status_source_inventory;",
            )?;
            seed_control(tx, &scope, body, "first", serde_json::json!({
                "cleanup_status":"retained","changed_files":["original.rs"],"auto_cleaned_up":false
            }))?;
            seed_control(tx, &scope, body, "later", serde_json::json!({
                "cleanup_reason":"original reason","unrelated_large_field":"unused".repeat(4096)
            }))?;
            Ok(())
        })?;
        for id in ["z-latest", "a-latest"] {
            let record = WorkItemDelegationRecord {
                delegation_id: id.into(),
                parent_agent_id: "another-parent".into(),
                parent_work_item_id: id.into(),
                child_agent_id: "shared-child".into(),
                child_work_item_id: "child-work".into(),
                state: WorkItemDelegationState::Open,
                result_summary: Some("not a status header".repeat(4096)),
                created_at: body.created_at,
                updated_at: body.updated_at,
            };
            db.work_item_delegations().upsert(&record)?;
        }
        let coverage = db.transaction(|tx| {
            let coverage = observe_tx(tx, &scope, std::slice::from_ref(&task))?;
            assert!(delegation_heads_match_tx(
                tx,
                std::slice::from_ref(&task),
                &coverage
            )?);
            sync_child_observers_tx(tx, &scope, std::slice::from_ref(&task))?;
            Ok(coverage)
        })?;
        let head = &coverage.heads[&body.id];
        let observed = head.overlay(&task)?;
        assert_eq!(
            observed.detail.as_ref().unwrap()["worktree"],
            serde_json::json!({"path":"/original","branch":"original","cleanup_status":"retained","changed_files":["original.rs"],"cleanup_reason":"original reason","auto_cleaned_up":false})
        );
        assert_eq!(
            head.child_supervision(&task)?
                .unwrap()
                .parent_work_item_id
                .as_deref(),
            Some("a-latest")
        );
        Ok(())
    }

    #[test]
    fn borrowed_rejoin_comparison_preserves_null_exact_fields_and_long_parent_contract() {
        let mut task = super::super::tests::task("borrowed-fence", TaskStatus::Cancelled);
        assert!(rejoin_matches(&serde_json::json!({"rejoin":null}), &task));
        assert!(!rejoin_matches(&serde_json::json!({}), &task));
        task.detail = Some(
            serde_json::json!({"rejoin_obligation_id":task.id,"rejoin_generation":7,"parent_turn_id":"parent".repeat(16_384)}),
        );
        let mut generation = serde_json::json!({"rejoin":task.rejoin_fence().ok()});
        assert!(rejoin_matches(&generation, &task));
        generation["rejoin"]["unrelated"] = serde_json::json!(true);
        assert!(!rejoin_matches(&generation, &task));
        generation["rejoin"]
            .as_object_mut()
            .unwrap()
            .remove("unrelated");
        generation["rejoin"]["generation"] = serde_json::json!(8);
        assert!(!rejoin_matches(&generation, &task));
        task.detail.as_mut().unwrap()["rejoin_generation"] = serde_json::json!(0);
        assert!(
            !rejoin_matches(&serde_json::json!({"rejoin":null}), &task),
            "an invalid marker is not a legacy unbound metadata authority"
        );
    }
    #[test]
    fn inert_status_head_moves_its_owned_strings_but_dynamic_heads_are_reobserved() -> Result<()> {
        let (_home, db) = super::super::tests::fresh()?;
        let scope = super::super::tests::scope();
        db.transaction(|tx| {
            let task = super::super::tests::task("inert-status", TaskStatus::Completed);
            let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]);
            let proof = prepare_task_write_tx(tx, &scope, &keys)?;
            repositories::upsert_task_tx(tx, &task)?;
            let facts = register_task_writes_tx(
                tx,
                &proof,
                &keys,
                &AgentState::new(&scope.agent_id),
                &super::super::tests::request(),
            )?;
            let records = facts.delta.records;
            let mut old = observe_tx(tx, &scope, &records)?;
            let expected = old.clone();
            let pointer = old.heads[&task.id].task.key.id.as_ptr();
            let next = observe_with_reused_heads_tx(tx, &scope, &records, Some(&mut old))?;
            assert!(old.heads.is_empty());
            assert_eq!(next, expected);
            assert_eq!(next.heads[&task.id].task.key.id.as_ptr(), pointer);
            let dynamic = selected(tx)?;
            let mut old = observe_tx(tx, &scope, std::slice::from_ref(&dynamic))?;
            let expected = old.clone();
            let next = observe_with_reused_heads_tx(
                tx,
                &scope,
                std::slice::from_ref(&dynamic),
                Some(&mut old),
            )?;
            assert_eq!(next, expected);
            assert_eq!(old, expected);
            Ok(())
        })
    }
}
