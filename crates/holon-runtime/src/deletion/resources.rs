//! One-shot cleanup, deliberately outside identity completion and the retry sweep.
use crate::host::RuntimeHost;
use crate::runtime::worktree_evidence as evidence;
use crate::runtime_db::agent_deletion_cleanup::handoff;
use crate::types::{ExecutionRootEntry, WorkspaceEntry};
use anyhow::{ensure, Result};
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
        self.with_read(|db|Ok(db.query_row(
            "SELECT count(*) FILTER(WHERE status='pending'),count(*) FILTER(WHERE status='checking'),
                    count(*) FILTER(WHERE status='removed'),count(*) FILTER(WHERE status='retained'),
                    count(*) FILTER(WHERE status='resolved_elsewhere')
             FROM deletion_handoffs h LEFT JOIN deletion_resources r USING(deletion_id,incarnation)
             WHERE h.deletion_id=?1 AND handed_off_at IS NOT NULL GROUP BY h.deletion_id",
            [deletion],|row|Ok(holon_domain::DeletionResourceCounts{
                pending:row.get(0)?,checking:row.get(1)?,removed:row.get(2)?,retained:row.get(3)?,
                resolved_elsewhere:row.get(4)?,operator_required:row.get::<_,u64>(3)?>0,
            })).optional()?))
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

impl RuntimeHost {
    pub fn operator_deletion_resources(
        &self,
        original: Option<(&str, u64)>,
    ) -> Result<Vec<DeletionResource>> {
        self.runtime_db().with_read(|db|{
            let mut query=db.prepare(
                "SELECT deletion_id,incarnation,execution_root_id,status,reason,version,attempt_id,updated_at
                 FROM deletion_resources JOIN deletion_handoffs USING(deletion_id,incarnation)
                 WHERE completed_at IS NOT NULL AND ((?1 IS NULL AND status IN ('pending','checking','retained'))
                    OR (deletion_id=?1 AND incarnation=?2))
                 ORDER BY deletion_id,incarnation,execution_root_id")?;
            let rows=query.query_map(params![original.map(|x|x.0),original.map(|x|x.1)],|r|{
                let status:String=r.get(3)?;
                let reason:Option<String>=r.get(4)?;
                let retryable=status=="retained" && retryable(reason.as_deref());
                let next_step=match status.as_str(){
                    "retained" if retryable=>"resolve the blocker and explicitly retry this version",
                    "retained" if reason.as_deref()==Some("task_retained")=>"use the owning task's review workflow",
                    "retained" if reason.as_deref()==Some(handoff::REGISTRATION_CONFLICT_RETAINED_REASON)=>
                        "registration conflict preserved untouched (no Git or disk mutation); inspect registration and checkout read-only before manual cleanup",
                    "retained"=>"inspect independently; do not infer ownership from the path",
                    "pending"|"checking"=>"wait for this attempt",
                    _=>"none",
                }.to_owned();
                Ok(DeletionResource{deletion_id:r.get(0)?,incarnation:r.get(1)?,execution_root_id:r.get(2)?,
                    status,reason,version:r.get(5)?,attempt_id:r.get(6)?,updated_at:r.get(7)?,retryable,next_step})
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    pub fn retry_deletion_resource(&self, request: &RetryDeletionResource) -> Result<bool> {
        let accepted=self.runtime_db().transaction(|tx|{
            let key=params![request.deletion_id,request.incarnation,request.execution_root_id,request.expected_version];
            let reason=tx.query_row(
                "SELECT reason FROM deletion_resources JOIN deletion_handoffs USING(deletion_id,incarnation)
                 WHERE deletion_id=?1 AND incarnation=?2 AND execution_root_id=?3 AND version=?4
                     AND status='retained' AND policy_version=1 AND completed_at IS NOT NULL",
                key,|r|r.get::<_,String>(0)).optional()?;
            if !retryable(reason.as_deref()) {return Ok(false)}
            Ok(tx.execute(
                "UPDATE deletion_resources SET status='pending',reason=NULL,attempt_id=NULL,intent_at=NULL,
                    updated_at=?5,version=version+1
                 WHERE deletion_id=?1 AND incarnation=?2 AND execution_root_id=?3 AND version=?4 AND status='retained'",
                params![request.deletion_id,request.incarnation,request.execution_root_id,request.expected_version,
                    Utc::now().to_rfc3339()])?==1)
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
                 WHERE h.completed_at IS NOT NULL AND h.policy_version=1
                   AND ((?1 IS NULL AND d.status IN ('pending','checking'))
                       OR (d.deletion_id=?1 AND d.status='pending'))
                 ORDER BY d.deletion_id,d.execution_root_id")?;
            let rows=query.query_map([deletion],|r|Ok(Attempt {
                deletion:r.get(0)?,agent:r.get(1)?,incarnation:r.get(2)?,root:r.get(3)?,
                registration:r.get(4)?,generation:r.get(5)?,reason:r.get(6)?,version:r.get(7)?,
                attempt_id:r.get(8)?,intent:r.get(9)?,
            }))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        for attempt in attempts {
            if let Err(error) = attempt.run(self) {
                warn!(%error,"deletion resource checkpoint incomplete");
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
        let claimed = host.runtime_db().transaction(|tx| Ok(tx.execute(
            "UPDATE deletion_resources SET status='checking',version=version+1,attempt_id=?5,updated_at=?6,
                 checking_owner=?7
             WHERE deletion_id=?1 AND incarnation=?2 AND execution_root_id=?3 AND version=?4
               AND (status='pending' OR (status='checking' AND attempt_id=?5 AND checking_owner IS NOT ?7))",
            params![self.deletion,self.incarnation,self.root,self.version,id,Utc::now().to_rfc3339(),
                host.inner.deletion_worker_epoch])?==1))?;
        if !claimed {
            return Ok(());
        }
        let lease = host.acquire_workspace_cleanup_lease(&self.root);
        let outcome = match (&self.reason, &lease) {
            (Some(reason), _) => Err(reason.as_str()),
            (_, Err(_)) => Err("in_use"),
            _ => evidence::with_git_budget(Duration::from_secs(30), || self.inspect(host, &id)),
        };
        let (status, reason) = match outcome {
            Ok(status) => (status, None),
            Err(reason) => ("retained", Some(reason)),
        };
        host.runtime_db().transaction(|tx| {
            ensure!(tx.execute(
                "UPDATE deletion_resources SET status=?5,reason=?6,version=version+1,updated_at=?7,checking_owner=NULL,
                    registration_hash=CASE WHEN ?5='retained' THEN registration_hash END,
                    generation_token=CASE WHEN ?5='retained' THEN generation_token END
                 WHERE deletion_id=?1 AND incarnation=?2 AND execution_root_id=?3
                   AND attempt_id=?4 AND status='checking' AND checking_owner=?8",
                params![self.deletion,self.incarnation,self.root,id,status,reason,Utc::now().to_rfc3339(),
                    host.inner.deletion_worker_epoch])?==1,
                "cleanup attempt changed");
            Ok(())
        })
    }

    fn inspect(&self, host: &RuntimeHost, id: &str) -> Check {
        let db = host.runtime_db();
        let roots = db.execution_root_entries();
        let root = roots
            .get(&self.root)
            .map_err(|_| "registration_unreadable")?
            .ok_or("registration_missing")?;
        if Some(handoff::registration_hash(&root).map_err(|_| "registration_unreadable")?)
            != self.registration
        {
            return Err("registration_changed");
        }
        let tree = root.worktree.as_ref().ok_or("ownership_unproven")?;
        if tree.registered_by_agent_id.as_ref() != Some(&self.agent)
            || tree.registered_by_incarnation != Some(self.incarnation)
            || tree.provenance != holon_domain::WorktreeProvenance::RuntimeCreated
            || self.generation.is_none()
            || tree.generation.as_ref().map(|g| &g.token) != self.generation.as_ref()
        {
            return Err("ownership_unproven");
        }
        let workspace = db
            .workspace_entries()
            .latest_all()
            .map_err(|_| "workspace_unknown")?
            .into_iter()
            .find(|w| w.workspace_id == root.workspace_id)
            .ok_or("workspace_unknown")?;
        if root.removed_at.is_some() {
            evidence::require_double_absent(&workspace, &root).map_err(git_error)?;
            return Ok(if self.intent {
                "removed"
            } else {
                "resolved_elsewhere"
            });
        }
        if !tree.authorized_agent_ids.is_empty() || tree.removal_intent.is_some() {
            return Err("shared");
        }
        if db
            .transaction(|tx| handoff::task_retained(tx, &root))
            .map_err(|_| "in_use")?
        {
            return Err("task_retained");
        }
        roots
            .check_worktree_retirable(&root)
            .map_err(|_| "in_use")?;
        if !self.intent {
            verify(&workspace, &root)?;
            // The intent is scoped to this immutable registration, attempt
            // and generation. Admission reads this same row, never a path.
            db.transaction(|tx| {
                handoff::assert_unused(tx, &root)?;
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
            db.transaction(|tx| handoff::assert_unused(tx, &root))
                .map_err(|_| "in_use")?;
            let path = root
                .filesystem_path
                .to_str()
                .ok_or("registration_changed")?;
            let result = evidence::run_git(
                &workspace.workspace_anchor,
                &["worktree", "remove", "--", path],
            )
            .map_err(git_error)?;
            if !result.status.success() {
                return Err("git_failed");
            }
        }
        // A pre-existing intent may only reconcile absence. Never replay remove.
        evidence::archive_absent(db, &workspace, &root).map_err(|_| "removal_unconfirmed")?;
        Ok("removed")
    }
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
