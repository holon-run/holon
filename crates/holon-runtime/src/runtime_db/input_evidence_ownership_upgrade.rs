//! v130-only handoff. No current runtime path should use these proofs.
use anyhow::{ensure, Result};
use holon_storage::episode_continuity::{bytes_digest, UPGRADE_BOUNDARY_KEY};
use rusqlite::{params, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[path = "input_evidence_ownership_progress.rs"]
mod progress;
use super::{EvidencePass, ScopeChecks};
use progress::{Phase, Progress};

use crate::{
    runtime::resident_input_evidence::{InputEvidenceFamily as Family, InputEvidenceKey as Key},
    types::{AgentIdentityRecord, AgentRegistryStatus},
};

pub(super) const TABLES: [(Family, &str, &str); 8] = [
    (Family::Message, "messages", "evidence_id"),
    (Family::Turn, "turn_records", "turn_id"),
    (Family::ToolExecution, "tool_executions", "evidence_id"),
    (Family::Brief, "briefs", "evidence_id"),
    (Family::Transcript, "transcript_entries", "evidence_id"),
    (Family::Attempt, "execution_protocol_attempts", "attempt_id"),
    (Family::Outcome, "execution_protocol_outcomes", "outcome_id"),
    (
        Family::WorkExecution,
        "execution_protocol_work_items",
        "work_item_id",
    ),
];

const AUDIT_KEY: &str = "canonical_input_evidence_ownership";

#[derive(Default, Serialize)]
struct Counts {
    tombstones: usize,
    current: usize,
    bound_drift: usize,
    degraded_records: usize,
    recovered_outcomes: usize,
    fixed: usize,
    recovered: usize,
    preserved_births: usize,
    skipped_records: usize,
    skipped_captures: usize,
    skipped_seeds: usize,
}

/// Only bad historical values are skippable. SQLite prepare, step, write, and
/// I/O failures must still abort the enclosing migration transaction.
fn historical<T>(value: Result<T>, skipped: &mut usize) -> Result<Option<T>> {
    match value {
        Ok(value) => Ok(Some(value)),
        Err(error) if historical_error(&error) => {
            *skipped += 1;
            tracing::debug!(error = %error, "skipping historical InputEvidence record");
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub(super) fn historical_error(error: &anyhow::Error) -> bool {
    error.downcast_ref::<rusqlite::Error>().is_none_or(|error| {
        matches!(
            error,
            rusqlite::Error::QueryReturnedNoRows
                | rusqlite::Error::InvalidColumnType(..)
                | rusqlite::Error::FromSqlConversionFailure(..)
                | rusqlite::Error::IntegralValueOutOfRange(..)
                | rusqlite::Error::Utf8Error(..)
        )
    })
}

pub(super) fn backfill_tx(tx: &Transaction<'_>, pass: &mut EvidencePass) -> Result<()> {
    let mut counts = Counts::default();
    Phase::Tombstone.run(|progress| backfill_tombstones(tx, &mut counts, progress))?;
    // Keep the allocation floor even if the last allocated record (or all
    // members) was removed. This does not qualify any canonical row.
    tx.execute(
        "INSERT INTO runtime_sequences (domain, scope_key, last_value)
         SELECT 'input_evidence_birth', CAST(identity_incarnation AS TEXT)||':'||agent_id, high_water
         FROM input_query_birth_cursors
         WHERE typeof(agent_id)='text'
           AND typeof(identity_incarnation)='integer' AND identity_incarnation>0
           AND typeof(high_water)='integer' AND high_water>=0
         ON CONFLICT(domain, scope_key) DO UPDATE SET
           last_value=MAX(runtime_sequences.last_value, excluded.last_value)",
        [],
    )?;
    // Some historical fixture baselines have no identities table. They cannot
    // prove a current incarnation and must not infer one from evidence alone.
    let registry: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='agent_identities')",
        [],
        |r| r.get(0),
    )?;
    if registry {
        Phase::Scope.run(|progress| backfill_scopes(tx, &mut counts, progress, pass))?;
        Phase::RecoveryOutcome
            .run(|progress| backfill_recovery_outcomes(tx, &mut counts, progress))?;
    }

    if counts.skipped_records + counts.skipped_captures + counts.skipped_seeds > 0 {
        tracing::warn!(
            schema_version = 130,
            skipped_records = counts.skipped_records,
            skipped_captures = counts.skipped_captures,
            skipped_seeds = counts.skipped_seeds,
            "skipped missing or invalid historical InputEvidence"
        );
    }
    if counts.bound_drift + counts.degraded_records + counts.recovered_outcomes > 0 {
        tracing::warn!(
            schema_version = 130,
            bound_drift = counts.bound_drift,
            degraded_records = counts.degraded_records,
            recovered_outcomes = counts.recovered_outcomes,
            "degraded drifted historical InputEvidence to canonical ownership"
        );
    }
    let now = chrono::Utc::now().to_rfc3339();
    tx.execute(
        "INSERT INTO runtime_metadata (key,value,created_at,updated_at) VALUES (?1,?2,?3,?3)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
        params![AUDIT_KEY, serde_json::to_string(&counts)?, now],
    )?;
    Ok(())
}

fn backfill_tombstones(
    tx: &Transaction<'_>,
    counts: &mut Counts,
    progress: &Progress,
) -> Result<()> {
    let mut statement = tx.prepare(
        "SELECT agent_id,identity_incarnation,family,record_id,revision
         FROM input_evidence_current WHERE availability='pruned'",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let address = (|| -> Result<_> {
            let agent = row.get_ref(0)?.as_str()?;
            let inc: i64 = row.get(1)?;
            let family = Family::from_str(row.get_ref(2)?.as_str()?)?;
            let id = row.get_ref(3)?.as_str()?;
            let revision: i64 = row.get(4)?;
            ensure!(!agent.is_empty() && inc > 0 && !id.is_empty() && revision > 0);
            Ok((agent, inc, family, id, revision))
        })();
        if let Some((agent, inc, family, id, revision)) =
            historical(address, &mut counts.skipped_records)?
        {
            counts.tombstones += tx
                .prepare_cached(
                    "INSERT INTO input_evidence_prune_tombstones
                 (agent_id,identity_incarnation,family,record_id,prune_revision)
                 VALUES (?1,?2,?3,?4,?5)",
                )?
                .execute(params![agent, inc, family.as_str(), id, revision])?;
        }
        progress.row_processed();
    }
    Ok(())
}

struct Scope<'a> {
    agent: &'a str,
    incarnation: i64,
}

fn backfill_scopes(
    tx: &Transaction<'_>,
    counts: &mut Counts,
    progress: &Progress,
    pass: &mut EvidencePass,
) -> Result<()> {
    let boundary = historical(
        tx.query_row(
            "SELECT value FROM runtime_metadata WHERE key=?1",
            [UPGRADE_BOUNDARY_KEY],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(Into::into),
        &mut counts.skipped_seeds,
    )?
    .flatten();
    let mut statement = tx.prepare(
        "SELECT b.agent_id,b.identity_incarnation,b.mode,b.seed_id,i.payload_json,
                s.agent_id,s.identity_incarnation,s.source_kind,s.boundary_id,s.import_required
         FROM agent_episode_continuity b
         JOIN agent_identities i ON i.agent_id=b.agent_id
         LEFT JOIN episode_continuity_seeds s ON s.seed_id=b.seed_id AND s.policy_version=1
         WHERE b.policy_version=1 AND i.status IN ('active','deleting')",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let scoped = (|| -> Result<_> {
            let scope = Scope {
                agent: row.get_ref(0)?.as_str()?,
                incarnation: row.get(1)?,
            };
            let identity: AgentIdentityRecord = serde_json::from_str(row.get_ref(4)?.as_str()?)?;
            ensure!(identity.agent_id == scope.agent && scope.incarnation > 0);
            Ok((scope, identity, row.get::<_, Option<String>>(3)?))
        })();
        let Some((scope, identity, bound_seed_id)) = historical(scoped, &mut counts.skipped_seeds)?
        else {
            continue;
        };
        if identity.incarnation != u64::try_from(scope.incarnation)?
            || !matches!(
                identity.status,
                AgentRegistryStatus::Active | AgentRegistryStatus::Deleting
            )
        {
            continue;
        }
        let seed = historical(
            validate_seed(tx, row, &scope, boundary.as_deref()),
            &mut counts.skipped_seeds,
        )?
        .flatten();
        let mut checks = ScopeChecks {
            incarnation: scope.incarnation,
            seed: bound_seed_id.clone(),
            ..Default::default()
        };
        let captures = seed
            .as_ref()
            .map(|seed| capture_phases(tx, seed, counts, &mut checks))
            .transpose()?;
        // A committed writer does not depend on seed proofs, even if its
        // generation once adopted a now-damaged fixed seed.
        checks.current_complete = backfill_current(
            tx,
            &scope,
            bound_seed_id.as_deref(),
            seed.as_ref().zip(captures.as_ref()),
            counts,
            progress,
        )?;
        if let Some((seed, captures)) = seed.as_ref().zip(captures.as_ref()) {
            checks.cold_complete =
                backfill_seed_members(tx, &scope, seed, captures, counts, progress)?;
        }
        pass.remember(scope.agent, checks);
        progress.scope_processed();
    }
    Ok(())
}

struct Seed<'a> {
    id: &'a str,
    source: &'a str,
    boundary: &'a str,
    imported: bool,
}

fn validate_seed<'a>(
    tx: &Transaction<'_>,
    row: &'a Row<'_>,
    scope: &Scope<'_>,
    upgrade_boundary: Option<&str>,
) -> Result<Option<Seed<'a>>> {
    let mode = row.get_ref(2)?.as_str()?;
    let seed: Option<String> = row.get(3)?;
    if mode == "fresh_empty" {
        ensure!(seed.is_none());
        return Ok(None);
    }
    ensure!(mode == "legacy_adopted" && seed.is_some());
    let id = row.get_ref(3)?.as_str()?;
    let source = row.get_ref(7)?.as_str()?;
    let boundary = row.get_ref(8)?.as_str()?;
    let seed_incarnation: Option<i64> = row.get(6)?;
    ensure!(row.get_ref(5)?.as_str()? == scope.agent && !id.is_empty());
    match source {
        "upgrade_identity" | "legacy_identity_import" => {
            ensure!(seed_incarnation == Some(scope.incarnation));
        }
        "upgrade_unbound" | "legacy_state_import" => ensure!(seed_incarnation.is_none()),
        _ => anyhow::bail!("unknown InputEvidence seed source"),
    }
    ensure!(Some(boundary) == upgrade_boundary);
    let import_digest: Option<String> = tx
        .prepare_cached(
            "SELECT checkpoint_digest FROM episode_continuity_imports WHERE seed_id=?1",
        )?
        .query_row([id], |r| r.get(0))
        .optional()?;
    ensure!(!row.get::<_, bool>(9)? || import_digest.is_some());
    ensure!(import_digest.as_deref().is_none_or(is_digest));
    Ok(Some(Seed {
        id,
        source,
        boundary,
        imported: import_digest.is_some(),
    }))
}

type CapturePhases = std::collections::BTreeSet<String>;

fn capture_phases(
    tx: &Transaction<'_>,
    seed: &Seed<'_>,
    counts: &mut Counts,
    checks: &mut ScopeChecks,
) -> Result<CapturePhases> {
    let mut statement = tx.prepare_cached(
        "SELECT capture_phase,policy_version,includes_tails,metadata_digest
         FROM input_evidence_captures WHERE seed_id=?1",
    )?;
    let mut rows = statement.query([seed.id])?;
    let mut phases = CapturePhases::new();
    let mut found = false;
    while let Some(row) = rows.next()? {
        found = true;
        let checkpoint = (|| -> Result<_> {
            let phase = row.get_ref(0)?.as_str()?;
            let tails: bool = row.get(2)?;
            ensure!(
                row.get::<_, i64>(1)? == 1
                    && matches!(phase, "upgrade" | "legacy_import" | "first_import")
            );
            ensure!(if phase == "first_import" {
                seed.imported && !tails
            } else {
                tails
            });
            let digest = row.get_ref(3)?.as_str()?;
            ensure!(is_digest(digest));
            let valid = capture_digest_matches_tx(tx, seed.id, phase, digest)?;
            checks.seals.insert(phase.to_owned(), valid);
            ensure!(valid, "historical capture digest differs");
            Ok(phase.to_owned())
        })();
        if let Some(phase) = historical(checkpoint, &mut counts.skipped_captures)? {
            phases.insert(phase);
        }
    }
    if !found {
        counts.skipped_seeds += 1;
    }
    Ok(phases)
}

fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// The historical JSON seal sorts by Rust enum order, not the spelling of
// the family. Range scans on the eligibility primary key avoid a global sort.
pub(super) fn capture_digest_matches_tx(
    tx: &Transaction<'_>,
    seed: &str,
    phase: &str,
    expected: &str,
) -> Result<bool> {
    let mut statement = tx.prepare_cached(
        "SELECT e.record_id,e.fingerprint_json,a.proof_json
         FROM input_evidence_eligibility e
         LEFT JOIN input_evidence_seed_attempt_turns a ON a.seed_id=e.seed_id
           AND a.capture_phase=e.capture_phase AND e.family='attempt' AND a.attempt_id=e.record_id
         WHERE e.seed_id=?1 AND e.capture_phase=?2 AND e.family=?3 ORDER BY e.record_id",
    )?;
    let mut manifest = Sha256::new();
    manifest.update(b"[[");
    let mut legacy: Option<Sha256> = None;
    let mut first = true;
    for (family, _, _) in TABLES {
        let mut rows = statement.query(params![seed, phase, family.as_str()])?;
        while let Some(row) = rows.next()? {
            let key = Key::new(family, row.get_ref(0)?.as_str()?);
            let fingerprint = row.get_ref(1)?.as_str()?;
            let proof: Option<String> = row.get(2)?;
            if !first {
                manifest.update(b",");
                if let Some(hash) = &mut legacy {
                    hash.update(b",");
                }
            }
            first = false;
            // Older seals omitted Attempt/Turn proofs. Fork only at the
            // first difference; neither hash retains any previous records.
            if proof.is_some() && legacy.is_none() {
                legacy = Some(manifest.clone());
            }
            serde_json::to_writer(&mut manifest, &(&key, fingerprint, &proof))?;
            if let Some(hash) = &mut legacy {
                serde_json::to_writer(hash, &(&key, fingerprint, None::<String>))?;
            }
        }
    }
    let matches = |source: &str, work: &str| {
        let suffix = format!("],\"{source}\",\"{work}\"]");
        std::iter::once(&manifest)
            .chain(legacy.as_ref())
            .any(|hash| {
                format!(
                    "{:x}",
                    hash.clone().chain_update(suffix.as_bytes()).finalize()
                ) == expected
            })
    };
    let source = capture_pairs_digest(
        tx,
        seed,
        phase,
        "SELECT source_message_id,content_digest FROM input_evidence_execution_seed_sources
         WHERE seed_id=?1 AND capture_phase=?2 ORDER BY source_message_id",
    )?;
    let work = capture_pairs_digest(
        tx,
        seed,
        phase,
        "SELECT work_item_id,presence FROM input_evidence_execution_seed_work
         WHERE seed_id=?1 AND capture_phase=?2 ORDER BY work_item_id",
    )?;
    if matches(&source, &work) {
        return Ok(true);
    }
    // first_import can reuse observations recorded under a previous phase.
    if phase == "first_import" {
        let (source, work) = first_import_observations(tx, seed)?;
        return Ok(matches(&source, &work));
    }
    Ok(false)
}

fn first_import_observations(tx: &Transaction<'_>, seed: &str) -> Result<(String, String)> {
    let source = capture_pairs_digest(
        tx,
        seed,
        "first_import",
        "WITH selected AS (
           SELECT e.record_id AS id
           FROM input_evidence_eligibility e
           WHERE e.seed_id=?1 AND e.capture_phase=?2 AND e.mandatory=1 AND e.family='message'
           UNION
           SELECT json_extract(CASE WHEN json_valid(a.payload_json) THEN a.payload_json END,'$.source_message_id')
           FROM input_evidence_eligibility e
           JOIN episode_continuity_seeds s ON s.seed_id=e.seed_id
           JOIN execution_protocol_attempts a ON a.agent_id=s.agent_id AND a.attempt_id=e.record_id
           WHERE e.seed_id=?1 AND e.capture_phase=?2 AND e.mandatory=1 AND e.family='attempt'
         )
         SELECT o.source_message_id,o.content_digest
         FROM input_evidence_execution_seed_sources o JOIN selected ON selected.id=o.source_message_id
         WHERE o.seed_id=?1 ORDER BY o.source_message_id",
    )?;
    let work = capture_pairs_digest(
        tx,
        seed,
        "first_import",
        "WITH selected AS (
           SELECT j.value AS id
           FROM episode_continuity_imports i JOIN json_each(
             CASE WHEN json_valid(i.roots_json) THEN i.roots_json END,'$.work_item_ids'
           ) j WHERE i.seed_id=?1 AND j.type='text'
           UNION
           SELECT e.record_id
           FROM input_evidence_eligibility e
           WHERE e.seed_id=?1 AND e.capture_phase=?2 AND e.mandatory=1 AND e.family='work_execution'
           UNION
           SELECT json_extract(CASE WHEN json_valid(m.payload_json) THEN m.payload_json END,'$.work_item_id')
           FROM input_evidence_eligibility e
           JOIN episode_continuity_seeds s ON s.seed_id=e.seed_id
           JOIN messages m ON m.agent_id=s.agent_id AND m.message_id=e.record_id
           WHERE e.seed_id=?1 AND e.capture_phase=?2 AND e.mandatory=1 AND e.family='message'
         )
         SELECT o.work_item_id,o.presence
         FROM input_evidence_execution_seed_work o JOIN selected ON selected.id=o.work_item_id
         WHERE o.seed_id=?1 ORDER BY o.work_item_id",
    )?;
    Ok((source, work))
}

fn capture_pairs_digest(
    tx: &Transaction<'_>,
    seed: &str,
    phase: &str,
    sql: &str,
) -> Result<String> {
    let mut statement = tx.prepare_cached(sql)?;
    let mut rows = statement.query(params![seed, phase])?;
    let mut hash = Sha256::new();
    hash.update(b"[");
    let mut first = true;
    while let Some(row) = rows.next()? {
        if !first {
            hash.update(b",");
        }
        first = false;
        serde_json::to_writer(
            &mut hash,
            &(row.get_ref(0)?.as_str()?, row.get_ref(1)?.as_str()?),
        )?;
    }
    hash.update(b"]");
    Ok(format!("{:x}", hash.finalize()))
}

fn backfill_current(
    tx: &Transaction<'_>,
    scope: &Scope<'_>,
    bound_seed_id: Option<&str>,
    seed: Option<(&Seed<'_>, &CapturePhases)>,
    counts: &mut Counts,
    progress: &Progress,
) -> Result<bool> {
    let mut complete = true;
    let mut statement = tx.prepare_cached(
        "SELECT family,record_id,revision,content_digest,fingerprint_json,qualification,seed_id
         FROM input_evidence_current
         WHERE agent_id=?1 AND identity_incarnation=?2 AND availability='present'",
    )?;
    let mut rows = statement.query(params![scope.agent, scope.incarnation])?;
    while let Some(row) = rows.next()? {
        let candidate = (|| -> Result<_> {
            let family = Family::from_str(row.get_ref(0)?.as_str()?)?;
            let id = row.get_ref(1)?.as_str()?.to_owned();
            let revision: i64 = row.get(2)?;
            let digest: String = row.get(3)?;
            let frozen: Fingerprint = serde_json::from_str(row.get_ref(4)?.as_str()?)?;
            let qualification = row.get_ref(5)?.as_str()?.to_owned();
            let stored_seed: Option<String> = row.get(6)?;
            ensure!(!id.is_empty() && revision > 0);
            match qualification.as_str() {
                "committed_writer" => {
                    // Legacy-adopted writers carried the binding seed ID too.
                    ensure!(stored_seed.as_deref() == bound_seed_id);
                }
                "legacy_prepared" => {
                    let (seed, captures) =
                        seed.ok_or_else(|| anyhow::anyhow!("missing prepared seed"))?;
                    ensure!(stored_seed.as_deref() == Some(seed.id));
                    ensure!(!captures.is_empty());
                    let recovered: bool = tx
                        .prepare_cached(
                            "SELECT EXISTS(SELECT 1 FROM input_evidence_seed_recovery_current
                         WHERE seed_id=?1 AND family=?2 AND record_id=?3)",
                        )?
                        .query_row(params![seed.id, family.as_str(), id], |r| r.get(0))?;
                    if recovered {
                        validate_recovery_origin(tx, scope.agent, seed, captures, family, &id)?;
                    } else {
                        ensure!(has_fixed_member(tx, seed.id, family, &id, captures)?);
                    }
                }
                _ => anyhow::bail!("unknown InputEvidence current qualification"),
            }
            Ok((family, id, revision, frozen, digest, qualification))
        })();
        let Some((family, id, revision, frozen, digest, qualification)) =
            historical(candidate, &mut counts.skipped_records)?
        else {
            complete = false;
            progress.row_processed();
            continue;
        };
        if let Err(error) = validate_canonical(tx, scope.agent, family, &id, &frozen, Some(&digest))
        {
            if !historical_error(&error) {
                return Err(error);
            }
            // #4926 made byte equality with the canonical row a binding
            // prerequisite. A committed writer's row may legitimately change
            // after its evidence snapshot was frozen (Turn terminalization,
            // scheduler recovery, work-item re-arm). Canonical tables are
            // authoritative, so ownership stays provable and is rebound with
            // an auditable drift record. An unprovable legacy seed proof or a
            // missing canonical row cannot be rebound: mark the evidence
            // pruned and retain an auditable tombstone instead of leaving a
            // present-but-unowned row that poisons bootstrap reads.
            let rebound = qualification == "committed_writer"
                && canonical_row_exists(tx, scope.agent, family, &id)?
                && canonical_payload_changed(tx, scope.agent, family, &id, &frozen)?;
            if rebound {
                record_ownership_audit(
                    tx,
                    scope,
                    family,
                    &id,
                    revision,
                    "bound_drift",
                    &format!("{error:#}"),
                )?;
                counts.bound_drift += 1;
            } else {
                degrade_present(tx, scope, family, &id, revision)?;
                record_ownership_audit(
                    tx,
                    scope,
                    family,
                    &id,
                    revision,
                    "degraded",
                    &format!("{error:#}"),
                )?;
                counts.degraded_records += 1;
                counts.skipped_records += 1;
                progress.row_processed();
                continue;
            }
        } else {
            progress.row_validated();
        }
        let updated = bind(tx, scope, family, &id, revision, counts)?;
        complete &= updated == 1;
        counts.current += updated;
        progress.row_processed();
    }
    Ok(complete)
}

fn canonical_row_exists(
    tx: &Transaction<'_>,
    agent: &str,
    family: Family,
    id: &str,
) -> Result<bool> {
    let (table, key) = table(family);
    Ok(tx.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE agent_id=?1 AND {key}=?2)"),
        params![agent, id],
        |row| row.get(0),
    )?)
}

/// A committed writer's canonical payload can legitimately change after its
/// evidence was frozen: offline scheduler recovery rewrites Attempt,
/// WorkExecution, and terminal Outcome rows. A digest mismatch alone cannot
/// distinguish that drift from a proof that never matched. Payload shape
/// separates them: when the frozen metadata still describes the canonical
/// payload, a differing digest is an invalid proof, not drift.
fn canonical_payload_changed(
    tx: &Transaction<'_>,
    agent: &str,
    family: Family,
    id: &str,
    frozen: &Fingerprint,
) -> Result<bool> {
    let (table, key) = table(family);
    let hash = match family {
        Family::Message | Family::Transcript | Family::ToolExecution | Family::Brief => {
            "r.content_hash"
        }
        _ => "NULL",
    };
    let marker = if family == Family::WorkExecution {
        "r.source_revision||':'||r.generation"
    } else {
        "NULL"
    };
    let (bytes, content_hash, marker): (i64, Option<String>, Option<String>) = tx.query_row(
        &format!(
            "SELECT length(CAST(r.payload_json AS BLOB)),{hash},{marker}
             FROM {table} r WHERE r.agent_id=?1 AND r.{key}=?2"
        ),
        params![agent, id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if usize::try_from(bytes)? != frozen.payload_bytes {
        return Ok(true);
    }
    if frozen.content_hash.is_some() && frozen.content_hash != content_hash {
        return Ok(true);
    }
    if let Some(actual) = marker {
        if let Some(frozen_prefix) = frozen
            .revision_marker
            .rsplit_once(':')
            .map(|(prefix, _)| prefix)
        {
            if frozen_prefix != actual {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// `scheduler-recovery --apply` runs before v130 installs canonical
/// InputEvidence ownership. It can create terminal Outcome rows but cannot
/// publish their ownership on the old schema. The bound Attempt that names
/// the outcome is the original writer proof; bind the outcome it points at so
/// bootstrap can replay the interrupted activation.
fn backfill_recovery_outcomes(
    tx: &Transaction<'_>,
    counts: &mut Counts,
    progress: &Progress,
) -> Result<()> {
    // Drive the cursor from immutable attempts. Each (agent, terminal
    // outcome) is unique, so binding an outcome cannot affect a later key.
    let mut statement = tx.prepare(
        "SELECT a.agent_id,a.identity_incarnation,o.outcome_id
             FROM execution_protocol_attempts a
             CROSS JOIN execution_protocol_outcomes o
               ON o.agent_id=a.agent_id AND o.outcome_id=a.terminal_outcome_id
              AND o.attempt_id=a.attempt_id
             WHERE a.identity_incarnation IS NOT NULL
               AND a.input_evidence_revision IS NOT NULL
               AND o.identity_incarnation IS NULL
               AND o.input_evidence_revision IS NULL
               AND NOT EXISTS(SELECT 1 FROM input_evidence_prune_tombstones t
                 WHERE t.agent_id=o.agent_id AND t.family='outcome'
                   AND t.record_id=o.outcome_id)
               AND NOT EXISTS(SELECT 1 FROM input_evidence_current c
                 WHERE c.agent_id=o.agent_id AND c.family='outcome'
                   AND c.record_id=o.outcome_id)
             ORDER BY a.agent_id,a.terminal_outcome_id",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let agent = row.get_ref(0)?.as_str()?;
        let incarnation = row.get(1)?;
        let outcome_id = row.get_ref(2)?.as_str()?;
        let updated = tx.execute(
            "UPDATE execution_protocol_outcomes
             SET identity_incarnation=?3,input_evidence_revision=1
             WHERE agent_id=?1 AND outcome_id=?2
               AND identity_incarnation IS NULL AND input_evidence_revision IS NULL",
            params![agent, outcome_id, incarnation],
        )?;
        ensure!(updated == 1, "recovery outcome ownership disappeared");
        let scope = Scope { agent, incarnation };
        record_ownership_audit(
            tx,
            &scope,
            Family::Outcome,
            outcome_id,
            1,
            "recovered",
            "canonical outcome created before v130 installed ownership",
        )?;
        counts.recovered_outcomes += 1;
        progress.row_processed();
    }
    Ok(())
}

fn record_ownership_audit(
    tx: &Transaction<'_>,
    scope: &Scope<'_>,
    family: Family,
    id: &str,
    revision: i64,
    disposition: &str,
    reason: &str,
) -> Result<()> {
    let reason: String = reason.chars().take(1024).collect();
    let observed_at = chrono::Utc::now().to_rfc3339();
    tx.execute(
        "INSERT INTO input_evidence_ownership_audit
         (agent_id,identity_incarnation,family,record_id,evidence_revision,
          disposition,reason,observed_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
         ON CONFLICT(agent_id,identity_incarnation,family,record_id) DO UPDATE SET
           evidence_revision=excluded.evidence_revision,
           disposition=excluded.disposition,
           reason=excluded.reason,
           observed_at=excluded.observed_at",
        params![
            scope.agent,
            scope.incarnation,
            family.as_str(),
            id,
            revision,
            disposition,
            reason,
            observed_at
        ],
    )?;
    Ok(())
}

fn degrade_present(
    tx: &Transaction<'_>,
    scope: &Scope<'_>,
    family: Family,
    id: &str,
    revision: i64,
) -> Result<()> {
    let updated = tx.execute(
        "UPDATE input_evidence_current SET availability='pruned'
         WHERE agent_id=?1 AND identity_incarnation=?2 AND family=?3 AND record_id=?4
           AND availability='present'",
        params![scope.agent, scope.incarnation, family.as_str(), id],
    )?;
    ensure!(updated == 1, "degraded InputEvidence row disappeared");
    tx.execute(
        "INSERT INTO input_evidence_prune_tombstones
         (agent_id,identity_incarnation,family,record_id,prune_revision)
         VALUES (?1,?2,?3,?4,?5)
         ON CONFLICT(agent_id,identity_incarnation,family,record_id) DO UPDATE SET
           prune_revision=MAX(input_evidence_prune_tombstones.prune_revision,
                              excluded.prune_revision)",
        params![
            scope.agent,
            scope.incarnation,
            family.as_str(),
            id,
            revision
        ],
    )?;
    Ok(())
}

fn backfill_seed_members(
    tx: &Transaction<'_>,
    scope: &Scope<'_>,
    seed: &Seed<'_>,
    captures: &CapturePhases,
    counts: &mut Counts,
    progress: &Progress,
) -> Result<bool> {
    if captures.is_empty() {
        return Ok(false);
    }
    let mut complete = true;
    // Both anti-joins run for each seed member. Probe by record key rather
    // than rescanning the agent's rows when the record has no matching evidence.
    let mut statement =
        tx.prepare_cached(super::input_evidence_ownership_repair::COLD_RECLAIM_QUERY)?;
    let mut rows = statement.query(params![seed.id, scope.agent, scope.incarnation])?;
    while let Some(row) = rows.next()? {
        let candidate = (|| -> Result<_> {
            let family = Family::from_str(row.get_ref(0)?.as_str()?)?;
            let id = row.get_ref(1)?.as_str()?;
            let frozen = serde_json::from_str(row.get_ref(2)?.as_str()?)?;
            let phase = row.get_ref(3)?.as_str()?;
            let revision: i64 = row.get(4)?;
            ensure!(!id.is_empty() && revision > 0);
            let recovered = phase == "startup_recovery";
            if recovered {
                validate_recovery_origin(tx, scope.agent, seed, captures, family, id)?;
            } else {
                ensure!(captures.contains(phase), "missing historical capture phase");
            }
            validate_canonical(tx, scope.agent, family, id, &frozen, None)?;
            progress.row_validated();
            Ok((family, id, revision, recovered))
        })();
        if let Some((family, id, revision, recovered)) =
            historical(candidate, &mut counts.skipped_records)?
        {
            let updated = bind(tx, scope, family, id, revision, counts)?;
            complete &= updated == 1;
            if recovered {
                counts.recovered += updated;
            } else {
                counts.fixed += updated;
            }
        } else {
            complete = false;
        }
        progress.row_processed();
    }
    Ok(complete)
}

fn has_fixed_member(
    tx: &Transaction<'_>,
    seed: &str,
    family: Family,
    id: &str,
    captures: &CapturePhases,
) -> Result<bool> {
    let mut statement = tx.prepare_cached(
        "SELECT capture_phase FROM input_evidence_eligibility
         WHERE seed_id=?1 AND family=?2 AND record_id=?3",
    )?;
    let mut rows = statement.query(params![seed, family.as_str(), id])?;
    while let Some(row) = rows.next()? {
        if captures.contains(row.get_ref(0)?.as_str()?) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Deserialize)]
struct MaintenanceOrigin {
    seed_id: String,
    key: Key,
    boundary_id: String,
    source_kind: String,
    fixed_roots: Vec<Key>,
    recovery_message_id: String,
    predecessor: Option<MaintenancePredecessor>,
}

#[derive(Deserialize)]
struct MaintenancePredecessor {
    attempt_id: String,
    source_message_id: Option<String>,
}

fn validate_recovery_origin(
    tx: &Transaction<'_>,
    agent: &str,
    seed: &Seed<'_>,
    captures: &CapturePhases,
    family: Family,
    id: &str,
) -> Result<()> {
    let mut statement = tx.prepare_cached(
        "SELECT origin_kind,origin_attempt_id,command_kind,command_identity,command_hash,maintenance_proof_json
         FROM input_evidence_seed_recovery_current WHERE seed_id=?1 AND family=?2 AND record_id=?3",
    )?;
    let mut rows = statement.query(params![seed.id, family.as_str(), id])?;
    let row = rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    let fixed = has_fixed_member(tx, seed.id, family, id, captures)?;
    match row.get_ref(0)?.as_str()? {
        "fixed_member" => ensure!(fixed, "recovery overlay lost its fixed membership"),
        "recovery_created" => {
            ensure!(!fixed && family == Family::Outcome);
            let attempt = row.get_ref(1)?.as_str()?;
            ensure!(has_fixed_member(
                tx,
                seed.id,
                Family::Attempt,
                attempt,
                captures
            )?);
            let witnessed: bool = tx.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM execution_protocol_command_results
                               WHERE agent_id=?1 AND command_kind=?2 AND command_identity=?3 AND payload_hash=?4)
                    AND EXISTS(SELECT 1 FROM execution_protocol_outcomes WHERE agent_id=?1 AND outcome_id=?5 AND attempt_id=?6)",
            )?.query_row(
                params![agent, row.get_ref(2)?.as_str()?, row.get_ref(3)?.as_str()?, row.get_ref(4)?.as_str()?, id, attempt],
                |r| r.get(0),
            )?;
            ensure!(witnessed, "historical Outcome recovery witness differs");
        }
        "maintenance_created" => {
            ensure!(!fixed);
            let origin: MaintenanceOrigin = serde_json::from_str(row.get_ref(5)?.as_str()?)?;
            ensure!(
                origin.seed_id == seed.id
                    && origin.boundary_id == seed.boundary
                    && origin.source_kind == seed.source
                    && origin.key.family == family
                    && origin.key.id == id
                    && !origin.fixed_roots.is_empty()
            );
            for root in &origin.fixed_roots {
                ensure!(has_fixed_member(
                    tx,
                    seed.id,
                    root.family,
                    &root.id,
                    captures
                )?);
            }
            match family {
                Family::Message => {
                    ensure!(origin.predecessor.is_none() && origin.recovery_message_id == id);
                }
                Family::Outcome => {
                    let Some(before) = origin.predecessor else {
                        anyhow::bail!("missing maintenance Outcome predecessor");
                    };
                    ensure!(
                        origin
                            .fixed_roots
                            .contains(&Key::new(Family::Attempt, &before.attempt_id))
                            && before
                                .source_message_id
                                .as_ref()
                                .is_some_and(|source| origin
                                    .fixed_roots
                                    .contains(&Key::new(Family::Message, source)))
                    );
                    ensure!(tx
                        .prepare_cached(
                            "SELECT EXISTS(SELECT 1 FROM execution_protocol_outcomes
                         WHERE agent_id=?1 AND outcome_id=?2 AND attempt_id=?3)",
                        )?
                        .query_row(params![agent, id, before.attempt_id], |r| r
                            .get::<_, bool>(0))?);
                }
                _ => anyhow::bail!("unsupported maintenance recovery family"),
            }
        }
        _ => anyhow::bail!("unknown InputEvidence recovery origin"),
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(super) struct Fingerprint {
    content_hash: Option<String>,
    sequence: Option<i64>,
    turn_index: Option<i64>,
    created_at: String,
    owner_kind: Option<String>,
    owner_id: Option<String>,
    revision_marker: String,
    payload_bytes: usize,
    related_turn_id: Option<String>,
    #[serde(default)]
    frozen_payload_digest: Option<String>,
}

pub(super) fn validate_canonical(
    tx: &Transaction<'_>,
    agent: &str,
    family: Family,
    id: &str,
    frozen: &Fingerprint,
    current_digest: Option<&str>,
) -> Result<()> {
    let mut frozen = frozen.clone();
    let (table, key) = table(family);
    // Keep the historical format local to the migration. Invalid JSON is a
    // bad record, not SQLite stepping failure from json_extract().
    let (hash, seq, index, created, owner_kind, owner_id, revision, related_turn) = match family {
        Family::Turn => ("NULL", "NULL", "r.turn_index", "r.created_at", "r.owner_kind", "r.owner_id", "'canonical_body'", "NULL"),
        Family::Message => ("r.content_hash", "r.message_seq", "NULL", "r.created_at", "NULL", "NULL", "'canonical_body'", "(SELECT a.turn_id FROM conversation_input_assignments a WHERE a.agent_id=r.agent_id AND a.message_id=r.evidence_id)"),
        Family::Transcript => ("r.content_hash", "r.transcript_seq", "NULL", "r.created_at", "NULL", "NULL", "'canonical_body'", "r.turn_id"),
        Family::ToolExecution => ("r.content_hash", "NULL", "NULL", "r.created_at", "NULL", "NULL", "'canonical_body'", "NULL"),
        Family::Brief => ("r.content_hash", "NULL", "NULL", "r.created_at", "NULL", "NULL", "CAST(COALESCE(r.created_event_seq,0) AS TEXT)", "NULL"),
        Family::Attempt => ("NULL", "NULL", "NULL", "CASE WHEN json_valid(r.payload_json) THEN COALESCE(json_extract(r.payload_json,'$.admitted_at'),'') END", "NULL", "NULL", "r.lifecycle_state||':'||r.source_generation||':'||COALESCE(r.terminal_outcome_id,'')||':'||COALESCE(r.recovery_of_attempt_id,'')", "NULL"),
        Family::Outcome => ("NULL", "NULL", "NULL", "CASE WHEN json_valid(r.payload_json) THEN COALESCE(json_extract(r.payload_json,'$.created_at'),'') END", "NULL", "NULL", "r.attempt_id", "NULL"),
        Family::WorkExecution => ("NULL", "NULL", "NULL", "''", "NULL", "NULL", "r.source_revision||':'||r.generation||':'||r.lifecycle_state", "NULL"),
    };
    let sql = format!(
        "SELECT {hash},{seq},{index},{created},{owner_kind},{owner_id},{revision},
                {related_turn},r.payload_json,json_valid(r.payload_json)
         FROM {table} r WHERE r.agent_id=?1 AND r.{key}=?2",
    );
    let mut statement = tx.prepare_cached(&sql)?;
    let mut rows = statement.query(params![agent, id])?;
    let row = rows.next()?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    let payload = row.get_ref(8)?.as_str()?;
    ensure!(row.get::<_, bool>(9)?);
    let actual = Fingerprint {
        content_hash: row.get(0)?,
        sequence: row.get(1)?,
        turn_index: row.get(2)?,
        created_at: row.get(3)?,
        owner_kind: row.get(4)?,
        owner_id: row.get(5)?,
        revision_marker: row.get(6)?,
        payload_bytes: payload.len(),
        related_turn_id: row.get(7)?,
        frozen_payload_digest: None,
    };
    let fixed_digest = frozen.frozen_payload_digest.take();
    ensure!(
        frozen == actual
            && actual.sequence.is_none_or(|value| value >= 0)
            && actual.turn_index.is_none_or(|value| value >= 0),
        "historical InputEvidence membership differs"
    );
    let digest = bytes_digest(payload.as_bytes());
    if let Some(expected) = current_digest {
        ensure!(
            expected == digest,
            "historical current InputEvidence digest differs"
        );
    }
    if let Some(expected) = fixed_digest.as_deref() {
        ensure!(
            expected == digest,
            "historical fixed InputEvidence digest differs"
        );
    }
    if family != Family::Brief {
        if let Some(expected) = actual.content_hash.as_deref() {
            ensure!(
                expected.strip_prefix("sha256:") == Some(digest.as_str()),
                "historical canonical InputEvidence digest differs"
            );
        } else {
            // Legacy Tool windows used only metadata for hashless previews.
            ensure!(
                family == Family::ToolExecution
                    || current_digest.is_some()
                    || fixed_digest.is_some()
            );
        }
    }
    Ok(())
}

fn table(family: Family) -> (&'static str, &'static str) {
    let (_, table, key) = TABLES[family as usize];
    (table, key)
}

fn bind(
    tx: &Transaction<'_>,
    scope: &Scope<'_>,
    family: Family,
    id: &str,
    revision: i64,
    counts: &mut Counts,
) -> Result<usize> {
    let birth = historical(
        tx.prepare_cached(
            "SELECT b.birth_seq
             FROM input_query_birth_members b JOIN input_query_birth_cursors c
              ON b.agent_id=c.agent_id AND b.identity_incarnation=c.identity_incarnation
             WHERE b.agent_id=?1 AND b.identity_incarnation=?2 AND b.family=?3 AND b.record_id=?4
               AND b.birth_seq>0 AND b.birth_seq<=c.high_water",
        )?
        .query_row(
            params![scope.agent, scope.incarnation, family.as_str(), id],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map_err(Into::into),
        &mut counts.skipped_records,
    )?
    .flatten();
    let (table, key) = table(family);
    let updated = tx.prepare_cached(&format!(
        "UPDATE {table} SET identity_incarnation=?3,input_evidence_revision=?4,input_evidence_birth_seq=?5
         WHERE agent_id=?1 AND {key}=?2 AND identity_incarnation IS NULL
          AND NOT EXISTS (SELECT 1 FROM input_evidence_prune_tombstones
           WHERE agent_id=?1 AND identity_incarnation=?3 AND family=?6 AND record_id=?2)",
    ))?.execute(params![scope.agent, id, scope.incarnation, revision, birth, family.as_str()])?;
    counts.preserved_births += updated * usize::from(birth.is_some());
    Ok(updated)
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
#[path = "input_evidence_ownership_upgrade_tests.rs"]
mod tests;
