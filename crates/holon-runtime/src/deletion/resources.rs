//! One-shot cleanup, deliberately outside identity completion and the retry sweep.
use crate::host::RuntimeHost;
use crate::runtime::worktree_evidence as evidence;
use crate::runtime_db::agent_deletion_cleanup::handoff;
use crate::types::{ExecutionRootEntry, WorkspaceEntry};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use holon_client::wire::{DeletionResource, RetryDeletionResource};
use rusqlite::params;
use rusqlite::OptionalExtension;
use std::time::Duration;
use tracing::warn;

impl crate::runtime_db::RuntimeDb {
    pub fn deletion_resource_counts(
        &self,
        deletion: &str,
    ) -> Result<Option<holon_domain::DeletionResourceCounts>> {
        self.deletion_resource_counts_labeled("deletion.resource_counts", "read", deletion)
    }

    pub fn deletion_resource_counts_labeled(
        &self,
        operation: &'static str,
        phase: &'static str,
        deletion: &str,
    ) -> Result<Option<holon_domain::DeletionResourceCounts>> {
        self.with_read_labeled(operation, |db| {
            Ok(db
                .query_row(
                    "SELECT count(*) FILTER(WHERE status='pending'),
                        count(*) FILTER(WHERE status='checking'),
                        count(*) FILTER(WHERE status='removed'),
                        count(*) FILTER(WHERE status='retained'),
                        count(*) FILTER(WHERE status='resolved_elsewhere')
                 FROM deletion_handoffs h LEFT JOIN deletion_resources r
                   USING(deletion_id,incarnation)
                 WHERE h.deletion_id=?1 AND handed_off_at IS NOT NULL
                 GROUP BY h.deletion_id",
                    [deletion],
                    |row| {
                        Ok(holon_domain::DeletionResourceCounts {
                            pending: row.get(0)?,
                            checking: row.get(1)?,
                            removed: row.get(2)?,
                            retained: row.get(3)?,
                            resolved_elsewhere: row.get(4)?,
                            operator_required: row.get::<_, u64>(3)? > 0,
                        })
                    },
                )
                .optional()?)
        })
        .with_context(|| holon_storage::RuntimeDbReadContext::new(operation, phase))
    }
}

fn retryable(reason: Option<&str>) -> bool {
    matches!(
        reason,
        Some(
            "dirty"
                | "locked"
                | "shared"
                | "in_use"
                | "timeout"
                | "git_failed"
                | "workspace_unknown"
        )
    )
}

fn outcome_evidence_basis(status: &str, reason: Option<&str>) -> &'static str {
    match (status, reason) {
        ("removed", _) => "worktree_removed_and_archived",
        ("resolved_elsewhere", _) => "root_already_removed_and_double_absent",
        ("retained", Some("dirty")) => "worktree_has_uncommitted_or_untracked_changes",
        ("retained", Some("locked")) => "worktree_is_git_locked",
        ("retained", Some("shared")) => "worktree_shared_with_other_holders_or_intent",
        ("retained", Some("in_use")) => "worktree_currently_occupied_or_leased",
        ("retained", Some("task_retained")) => "task_retained_for_review",
        ("retained", Some("timeout")) => "git_inspection_timed_out_before_removal_intent",
        ("retained", Some("git_failed")) => "git_inspection_failed_before_removal_intent",
        ("retained", Some("workspace_unknown")) => "workspace_entry_missing",
        ("retained", Some("path_missing")) => "checkout_path_absent_on_disk",
        ("retained", Some("generation_unproven")) => "checkout_generation_mismatch_or_unproven",
        ("retained", Some("ownership_unproven")) => "original_ownership_or_generation_unproven",
        ("retained", Some("registration_missing")) => "associated_without_root_registration",
        ("retained", Some("registration_changed")) => "registration_or_path_changed_since_handoff",
        ("retained", Some("registration_unreadable")) => "root_registration_unreadable",
        ("retained", Some("existing_intent")) => "existing_worktree_removal_intent",
        ("retained", Some("removal_unconfirmed")) => {
            "git_removal_outcome_unconfirmed_manual_verification_required"
        }
        ("retained", Some(r)) if r == handoff::REGISTRATION_CONFLICT_RETAINED_REASON => {
            "registration_conflict_isolated_by_operator"
        }
        ("retained", _) => "retained_for_independent_inspection",
        _ => "pending_post_completion_reclaim",
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct DeletionResourcesFilter<'a> {
    pub original: Option<(&'a str, u64)>,
    pub include_incomplete: bool,
    pub execution_root_id: Option<&'a str>,
}

impl RuntimeHost {
    pub fn operator_deletion_resources(
        &self,
        original: Option<(&str, u64)>,
    ) -> Result<Vec<DeletionResource>> {
        self.operator_deletion_resources_filtered(&DeletionResourcesFilter {
            original,
            include_incomplete: false,
            execution_root_id: None,
        })
    }

    pub fn operator_deletion_resources_filtered(
        &self,
        filter: &DeletionResourcesFilter<'_>,
    ) -> Result<Vec<DeletionResource>> {
        self.runtime_db().with_read(|db| {
            let mut query = db.prepare(
                "SELECT r.deletion_id,
                        r.incarnation,
                        r.execution_root_id,
                        r.status,
                        r.reason,
                        r.version,
                        r.attempt_id,
                        r.updated_at,
                        r.evidence_basis,
                        (r.registration_hash IS NOT NULL
                         AND r.generation_token IS NOT NULL
                         AND r.intent_at IS NULL) AS has_retry_evidence,
                        h.agent_id,
                        h.completed_at IS NOT NULL AS identity_completed,
                        COALESCE(
                            j.status,
                            h.identity_status,
                            CASE WHEN h.completed_at IS NOT NULL THEN 'completed' ELSE 'unknown' END
                        ) AS identity_status,
                        COALESCE(
                            j.phase,
                            h.identity_phase,
                            CASE WHEN h.completed_at IS NOT NULL THEN 'finalize' ELSE NULL END
                        ) AS identity_phase,
                        COALESCE(
                            CASE WHEN j.deletion_id IS NOT NULL AND json_valid(j.payload_json)
                                 THEN json_extract(j.payload_json, '$.last_error')
                                 ELSE NULL END,
                            h.identity_blocker
                        ) AS identity_blocker
                 FROM deletion_resources r
                 JOIN deletion_handoffs h USING(deletion_id, incarnation)
                 LEFT JOIN agent_deletion_jobs j
                   ON j.agent_id = h.agent_id AND j.deletion_id = h.deletion_id
                 WHERE h.handed_off_at IS NOT NULL
                   AND (?3 = 1 OR h.completed_at IS NOT NULL)
                   AND ((?1 IS NULL AND r.status IN ('pending','checking','retained'))
                        OR (r.deletion_id = ?1 AND r.incarnation = ?2))
                   AND (?4 IS NULL OR r.execution_root_id = ?4)
                 ORDER BY r.deletion_id, r.incarnation, r.execution_root_id",
            )?;
            let rows = query.query_map(
                params![
                    filter.original.map(|x| x.0),
                    filter.original.map(|x| x.1),
                    i64::from(filter.include_incomplete),
                    filter.execution_root_id,
                ],
                |r| {
                    let status: String = r.get(3)?;
                    let reason: Option<String> = r.get(4)?;
                    let stored_basis: Option<String> = r.get(8)?;
                    let has_retry_evidence: bool = r.get(9)?;
                    let agent_id: String = r.get(10)?;
                    let identity_completed: bool = r.get(11)?;
                    let identity_status: Option<String> = r.get(12)?;
                    let identity_phase: Option<String> = r.get(13)?;
                    let identity_blocker: Option<String> = r.get(14)?;
                    let retryable = identity_completed
                        && status == "retained"
                        && has_retry_evidence
                        && retryable(reason.as_deref());
                    let disposal_allowed = retryable;
                    let evidence_basis = stored_basis
                        .or_else(|| Some(outcome_evidence_basis(&status, reason.as_deref()).to_owned()));
                    let next_step = if !identity_completed {
                        "wait for identity deletion to complete before resource disposal"
                    } else {
                        match status.as_str() {
                            "retained" if retryable => {
                                "resolve the blocker and explicitly retry this version"
                            }
                            "retained" if reason.as_deref() == Some("task_retained") => {
                                "use the owning task's review workflow"
                            }
                            "retained"
                                if reason.as_deref()
                                    == Some(handoff::REGISTRATION_CONFLICT_RETAINED_REASON) =>
                            {
                                "registration conflict preserved untouched (no Git or disk mutation); inspect registration and checkout read-only before manual cleanup"
                            }
                            "retained" if reason.as_deref() == Some("removal_unconfirmed") => {
                                "Git removal outcome was unconfirmed; inspect checkout and `git worktree list --porcelain` read-only before manual cleanup (never blindly replay remove)"
                            }
                            "retained" => {
                                "inspect independently; do not infer ownership from the path"
                            }
                            "pending" | "checking" => "wait for this attempt",
                            _ => "none",
                        }
                    }
                    .to_owned();
                    Ok(DeletionResource {
                        deletion_id: r.get(0)?,
                        incarnation: r.get(1)?,
                        execution_root_id: r.get(2)?,
                        status,
                        reason,
                        version: r.get(5)?,
                        attempt_id: r.get(6)?,
                        updated_at: r.get(7)?,
                        retryable,
                        next_step,
                        agent_id: Some(agent_id),
                        identity_status,
                        identity_phase,
                        identity_blocker,
                        identity_completed,
                        evidence_basis,
                        disposal_allowed,
                    })
                },
            )?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    pub fn retry_deletion_resource(&self, request: &RetryDeletionResource) -> Result<bool> {
        let accepted = self.runtime_db().transaction(|tx| {
            let key = params![
                request.deletion_id,
                request.incarnation,
                request.execution_root_id,
                request.expected_version
            ];
            let candidate = tx
                .query_row(
                    "SELECT r.reason,
                            (r.registration_hash IS NOT NULL
                             AND r.generation_token IS NOT NULL
                             AND r.intent_at IS NULL)
                     FROM deletion_resources r
                     JOIN deletion_handoffs h USING(deletion_id, incarnation)
                     WHERE r.deletion_id = ?1
                       AND r.incarnation = ?2
                       AND r.execution_root_id = ?3
                       AND r.version = ?4
                       AND r.status = 'retained'
                       AND h.policy_version IN (1, 2)
                       AND h.completed_at IS NOT NULL",
                    key,
                    |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, bool>(1)?)),
                )
                .optional()?;
            let Some((reason, has_retry_evidence)) = candidate else {
                return Ok(false);
            };
            if !has_retry_evidence || !retryable(reason.as_deref()) {
                return Ok(false);
            }
            Ok(tx.execute(
                "UPDATE deletion_resources
                 SET status = 'pending',
                     reason = NULL,
                     attempt_id = NULL,
                     evidence_basis = 'operator_retry_requested',
                     updated_at = ?5,
                     version = version + 1
                 WHERE deletion_id = ?1
                   AND incarnation = ?2
                   AND execution_root_id = ?3
                   AND version = ?4
                   AND status = 'retained'
                   AND registration_hash IS NOT NULL
                   AND generation_token IS NOT NULL
                   AND intent_at IS NULL",
                params![
                    request.deletion_id,
                    request.incarnation,
                    request.execution_root_id,
                    request.expected_version,
                    Utc::now().to_rfc3339()
                ],
            )? == 1)
        })?;
        if accepted {
            self.dispatch_deletion_resources(Some(request.deletion_id.clone()));
        }
        Ok(accepted)
    }
}

struct Attempt {
    deletion: String,
    agent: String,
    incarnation: u64,
    root: String,
    registration: Option<String>,
    generation: Option<String>,
    reason: Option<String>,
    version: u64,
    attempt_id: Option<String>,
    intent: bool,
}

impl RuntimeHost {
    pub(crate) fn dispatch_deletion_resources(&self, deletion: Option<String>) {
        let host = self.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(error) = host.process_deletion_resources(deletion.as_deref()) {
                warn!(%error, "cannot enumerate deletion resources");
            }
        });
    }

    fn process_deletion_resources(&self, deletion: Option<&str>) -> Result<()> {
        let attempts = self.runtime_db().with_read(|db| {
            let mut query = db.prepare(
                "SELECT d.deletion_id,h.agent_id,d.incarnation,d.execution_root_id,d.registration_hash,
                        d.generation_token,d.reason,d.version,d.attempt_id,d.intent_at IS NOT NULL
                 FROM deletion_resources d JOIN deletion_handoffs h USING(deletion_id,incarnation)
                 WHERE h.completed_at IS NOT NULL AND h.policy_version IN (1, 2)
                   AND ((?1 IS NULL AND d.status IN ('pending','checking'))
                       OR (d.deletion_id=?1 AND d.status='pending'))
                 ORDER BY d.deletion_id,d.execution_root_id",
            )?;
            let rows = query.query_map([deletion], |r| {
                Ok(Attempt {
                    deletion: r.get(0)?,
                    agent: r.get(1)?,
                    incarnation: r.get(2)?,
                    root: r.get(3)?,
                    registration: r.get(4)?,
                    generation: r.get(5)?,
                    reason: r.get(6)?,
                    version: r.get(7)?,
                    attempt_id: r.get(8)?,
                    intent: r.get(9)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        for attempt in attempts {
            if let Err(error) = attempt.run(self) {
                warn!(%error, "deletion resource checkpoint incomplete");
            }
        }
        Ok(())
    }
}

impl Attempt {
    fn run(&self, host: &RuntimeHost) -> Result<()> {
        // Claim by version before doing any IO. A concurrent startup or
        // completion notification cannot claim a pending attempt twice.
        let id = self
            .attempt_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let claimed = host.runtime_db().transaction(|tx| {
            Ok(tx.execute(
                "UPDATE deletion_resources
                 SET status = 'checking',
                     version = version + 1,
                     attempt_id = ?5,
                     updated_at = ?6,
                     checking_owner = ?7
                 WHERE deletion_id = ?1
                   AND incarnation = ?2
                   AND execution_root_id = ?3
                   AND version = ?4
                   AND (status = 'pending'
                        OR (status = 'checking' AND attempt_id = ?5 AND checking_owner IS NOT ?7))",
                params![
                    self.deletion,
                    self.incarnation,
                    self.root,
                    self.version,
                    id,
                    Utc::now().to_rfc3339(),
                    host.inner.deletion_worker_epoch
                ],
            )? == 1)
        })?;
        if !claimed {
            return Ok(());
        }
        let lease = host.reserve_real_reference_cleanup_lease(
            &crate::host_registry::CheckoutFenceTarget::from_root_id(&self.root),
            |_| Ok(()),
        );
        let outcome = match (&self.reason, &lease) {
            (Some(reason), _) => Err(InspectError::Reason(reason.as_str())),
            (_, Err(_)) => Err(InspectError::Reason("in_use")),
            _ => evidence::with_git_budget(Duration::from_secs(30), || self.inspect(host, &id)),
        };
        let (status, reason, clear_intent, basis_override) = match outcome {
            Ok(status) => (status, None, false, None),
            Err(InspectError::RefusedIntact) => (
                "retained",
                Some("git_failed"),
                !self.intent,
                Some("git_removal_refused_checkout_verified_intact"),
            ),
            Err(InspectError::Reason(reason)) => ("retained", Some(reason), false, None),
        };
        let evidence_basis =
            basis_override.unwrap_or_else(|| outcome_evidence_basis(status, reason));
        host.runtime_db().transaction(|tx| {
            ensure!(
                tx.execute(
                    "UPDATE deletion_resources
                     SET status = ?5,
                         reason = ?6,
                         evidence_basis = COALESCE(
                             CASE WHEN ?6 = 'ownership_unproven' THEN evidence_basis ELSE NULL END,
                             ?9
                         ),
                         intent_at = CASE WHEN ?10 = 1 THEN NULL ELSE intent_at END,
                         version = version + 1,
                         updated_at = ?7,
                         checking_owner = NULL,
                         registration_hash = CASE WHEN ?5 = 'retained' THEN registration_hash END,
                         generation_token = CASE WHEN ?5 = 'retained' THEN generation_token END
                     WHERE deletion_id = ?1
                       AND incarnation = ?2
                       AND execution_root_id = ?3
                       AND attempt_id = ?4
                       AND status = 'checking'
                       AND checking_owner = ?8",
                    params![
                        self.deletion,
                        self.incarnation,
                        self.root,
                        id,
                        status,
                        reason,
                        Utc::now().to_rfc3339(),
                        host.inner.deletion_worker_epoch,
                        evidence_basis,
                        i64::from(clear_intent),
                    ]
                )? == 1,
                "cleanup attempt changed"
            );
            Ok(())
        })
    }

    fn inspect(
        &self,
        host: &RuntimeHost,
        id: &str,
    ) -> std::result::Result<&'static str, InspectError<'static>> {
        let db = host.runtime_db();
        let roots = db.execution_root_entries();
        let root = roots
            .get(&self.root)
            .map_err(|_| "registration_unreadable")?
            .ok_or("registration_missing")?;
        if Some(handoff::registration_hash(&root).map_err(|_| "registration_unreadable")?)
            != self.registration
        {
            return Err("registration_changed".into());
        }
        let tree = root.worktree.as_ref().ok_or("ownership_unproven")?;
        if tree.registered_by_agent_id.as_ref() != Some(&self.agent)
            || tree.registered_by_incarnation != Some(self.incarnation)
            || tree.provenance != holon_domain::WorktreeProvenance::RuntimeCreated
            || self.generation.is_none()
            || tree.generation.as_ref().map(|g| &g.token) != self.generation.as_ref()
        {
            return Err("ownership_unproven".into());
        }
        let workspace = db
            .workspace_entries()
            .latest_all()
            .map_err(|_| "workspace_unknown")?
            .into_iter()
            .find(|w| w.workspace_id == root.workspace_id)
            .ok_or("workspace_unknown")?;
        let path_reused_by_sibling = db
            .with_read(|conn| {
                let path = root.filesystem_path.to_str().unwrap_or_default();
                Ok(conn.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM execution_root_entries
                        WHERE execution_root_id != ?1
                          AND removed_at IS NULL
                          AND filesystem_path = ?2
                    )",
                    params![root.execution_root_id, path],
                    |r| r.get::<_, bool>(0),
                )?)
            })
            .map_err(|_| "registration_unreadable")?;
        if path_reused_by_sibling {
            return Err("registration_changed".into());
        }
        if root.removed_at.is_some() {
            evidence::require_double_absent(&workspace, &root).map_err(git_error)?;
            return Ok(if self.intent {
                "removed"
            } else {
                "resolved_elsewhere"
            });
        }
        if !tree.authorized_agent_ids.is_empty() || tree.removal_intent.is_some() {
            return Err("shared".into());
        }
        if db
            .transaction(|tx| handoff::task_retained(tx, &root))
            .map_err(|_| "in_use")?
        {
            return Err("task_retained".into());
        }
        let live_executions = host.live_execution_observations();
        db.transaction(|tx| handoff::assert_unused(tx, &root, &live_executions))
            .map_err(|_| "in_use")?;
        if !self.intent {
            verify(&workspace, &root)?;
            // The intent is scoped to this immutable registration, attempt
            // and generation. Admission reads this same row, never a path.
            db.transaction(|tx| {
                handoff::assert_unused(tx, &root, &live_executions)?;
                ensure!(
                    tx.execute(
                        "UPDATE deletion_resources SET intent_at=?5,updated_at=?5,version=version+1
                     WHERE deletion_id=?1 AND incarnation=?2 AND execution_root_id=?3
                       AND attempt_id=?4 AND status='checking' AND intent_at IS NULL
                       AND registration_hash=?6 AND generation_token=?7 AND checking_owner=?8",
                        params![
                            self.deletion,
                            self.incarnation,
                            self.root,
                            id,
                            Utc::now().to_rfc3339(),
                            self.registration,
                            self.generation,
                            host.inner.deletion_worker_epoch
                        ]
                    )? == 1,
                    "lost resource attempt"
                );
                Ok(())
            })
            .map_err(|_| "in_use")?;
            verify(&workspace, &root)?;
            let live_after_intent = host.live_execution_observations();
            db.transaction(|tx| handoff::assert_unused(tx, &root, &live_after_intent))
                .map_err(|_| "in_use")?;
            let path = root
                .filesystem_path
                .to_str()
                .ok_or("registration_changed")?;
            let git_outcome = run_worktree_remove(&workspace.workspace_anchor, path);
            match git_outcome {
                Ok(result) if result.status.success() => {}
                Ok(result) if result.status.code().is_some() => {
                    // `git worktree remove` synchronously exited with an
                    // explicit non-zero status code (not killed by a signal)
                    // after `intent_at` was committed. Verify double-absence
                    // first in case Git completed removal before reporting an
                    // error (#5602).
                    if evidence::require_double_absent(&workspace, &root).is_ok() {
                        let live_post_fail = host.live_execution_observations();
                        evidence::archive_absent_with_real_references(
                            db,
                            &workspace,
                            &root,
                            &live_post_fail,
                        )
                        .map_err(|_| "removal_unconfirmed")?;
                        host.workspace_state_git_cache()
                            .invalidate_workspace(&workspace.workspace_id);
                        return Ok("removed");
                    }
                    // Re-verify registration hash parity, absence of newly
                    // added holders or removal_intent, retirability, live
                    // checkout generation, unlocked state, and clean working
                    // tree (including submodules). Only when all remain intact
                    // do we roll back `intent_at` at settlement and classify
                    // as retryable `git_failed`.
                    let live_post_fail = host.live_execution_observations();
                    let registration_intact =
                        roots.get(&self.root).ok().flatten().is_some_and(|latest| {
                            latest.removed_at.is_none()
                                && handoff::registration_hash(&latest).ok().as_ref()
                                    == self.registration.as_ref()
                                && latest.worktree.as_ref().is_some_and(|tree| {
                                    tree.authorized_agent_ids.is_empty()
                                        && tree.removal_intent.is_none()
                                })
                                && db
                                    .transaction(|tx| {
                                        handoff::assert_unused(tx, &latest, &live_post_fail)
                                    })
                                    .is_ok()
                                && verify(&workspace, &latest).is_ok()
                        });
                    if registration_intact {
                        return Err(InspectError::RefusedIntact);
                    }
                    return Err(InspectError::Reason("removal_unconfirmed"));
                }
                Ok(_) | Err(_) => {
                    // Signal termination (`status.code().is_none()`), timeout,
                    // or process error leaves the Git outcome unknown. Settle
                    // as `removed` only if double-absent is confirmed;
                    // otherwise keep `intent_at` fenced as `removal_unconfirmed`
                    // and never blindly replay `git worktree remove` (#5602).
                    if evidence::require_double_absent(&workspace, &root).is_ok() {
                        let live_post_fail = host.live_execution_observations();
                        evidence::archive_absent_with_real_references(
                            db,
                            &workspace,
                            &root,
                            &live_post_fail,
                        )
                        .map_err(|_| "removal_unconfirmed")?;
                        host.workspace_state_git_cache()
                            .invalidate_workspace(&workspace.workspace_id);
                        return Ok("removed");
                    }
                    return Err(InspectError::Reason("removal_unconfirmed"));
                }
            }
        }
        // A pre-existing intent may only reconcile absence. Never replay remove.
        let live_for_archive = host.live_execution_observations();
        evidence::archive_absent_with_real_references(db, &workspace, &root, &live_for_archive)
            .map_err(|_| "removal_unconfirmed")?;
        host.workspace_state_git_cache()
            .invalidate_workspace(&workspace.workspace_id);
        Ok("removed")
    }
}

enum InspectError<'a> {
    Reason(&'a str),
    RefusedIntact,
}

impl<'a> From<&'a str> for InspectError<'a> {
    fn from(reason: &'a str) -> Self {
        Self::Reason(reason)
    }
}

fn run_worktree_remove(anchor: &std::path::Path, path: &str) -> Result<std::process::Output> {
    #[cfg(all(test, holon_lib_test_shard = "d"))]
    if let Some(hook) = take_worktree_remove_test_hook(std::path::Path::new(path)) {
        return hook(anchor, path);
    }
    evidence::run_git(anchor, &["worktree", "remove", "--", path])
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
type WorktreeRemoveHook =
    Box<dyn FnOnce(&std::path::Path, &str) -> Result<std::process::Output> + Send + 'static>;

#[cfg(all(test, holon_lib_test_shard = "d"))]
fn worktree_remove_test_hooks() -> &'static std::sync::Mutex<
    std::collections::BTreeMap<std::path::PathBuf, (u64, WorktreeRemoveHook)>,
> {
    static HOOKS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::BTreeMap<std::path::PathBuf, (u64, WorktreeRemoveHook)>>,
    > = std::sync::OnceLock::new();
    HOOKS.get_or_init(|| std::sync::Mutex::new(std::collections::BTreeMap::new()))
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
fn take_worktree_remove_test_hook(path: &std::path::Path) -> Option<WorktreeRemoveHook> {
    worktree_remove_test_hooks()
        .lock()
        .expect("worktree remove test hook mutex poisoned")
        .remove(path)
        .map(|(_, hook)| hook)
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
pub(crate) struct WorktreeRemoveHookGuard(std::path::PathBuf, u64);

#[cfg(all(test, holon_lib_test_shard = "d"))]
impl Drop for WorktreeRemoveHookGuard {
    fn drop(&mut self) {
        let mut hooks = worktree_remove_test_hooks()
            .lock()
            .expect("worktree remove test hook mutex poisoned");
        if hooks
            .get(&self.0)
            .is_some_and(|(token, _)| *token == self.1)
        {
            hooks.remove(&self.0);
        }
    }
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
pub(crate) fn install_worktree_remove_test_hook(
    path: std::path::PathBuf,
    hook: impl FnOnce(&std::path::Path, &str) -> Result<std::process::Output> + Send + 'static,
) -> WorktreeRemoveHookGuard {
    static NEXT_TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let token = NEXT_TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    worktree_remove_test_hooks()
        .lock()
        .expect("worktree remove test hook mutex poisoned")
        .insert(path.clone(), (token, Box::new(hook)));
    WorktreeRemoveHookGuard(path, token)
}

type Check<T = &'static str> = std::result::Result<T, &'static str>;

fn git_error(error: anyhow::Error) -> &'static str {
    if error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
    {
        "timeout"
    } else {
        "git_failed"
    }
}

fn verify(workspace: &WorkspaceEntry, root: &ExecutionRootEntry) -> Check<()> {
    if evidence::path_is_absent(root).map_err(|_| "generation_unproven")? {
        return Err("path_missing");
    }
    evidence::verify_live_generation(workspace, root).map_err(|error| {
        if git_error(error) == "timeout" {
            "timeout"
        } else {
            "generation_unproven"
        }
    })?;
    let path = &root.filesystem_path;
    let list = evidence::run_git(path, &["worktree", "list", "--porcelain"]).map_err(git_error)?;
    if !list.status.success() || !list.stderr.is_empty() {
        return Err("git_failed");
    }
    let record = crate::runtime::workspace_control::parse_git_worktree_records(
        std::str::from_utf8(&list.stdout).map_err(|_| "git_failed")?,
    )
    .map_err(|_| "git_failed")?
    .into_iter()
    .find(|r| r.path == *path)
    .ok_or("generation_unproven")?;
    if record.locked.is_some() {
        return Err("locked");
    }
    let status = evidence::run_git(
        path,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignored",
            "--ignore-submodules=none",
        ],
    )
    .map_err(git_error)?;
    if !status.status.success() || !status.stderr.is_empty() {
        return Err("git_failed");
    }
    if !status.stdout.is_empty() {
        return Err("dirty");
    }
    Ok(())
}
