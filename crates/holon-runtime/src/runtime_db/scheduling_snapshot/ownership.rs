use super::*;
use rusqlite::named_params;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ownership {
    Missing,
    Unpublished,
    Foreign,
    Pruned,
    Published(u64),
}

/// A retired key cannot be reused, even by a later incarnation.
pub(super) fn ownership(
    tx: &Connection,
    scope: &InputEvidenceScope,
    key: &SchedulingKey,
) -> Result<Ownership> {
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM scheduling_prune_tombstones WHERE family=?1 AND record_id=?2)",
        params![family_name(key.family), key.id],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(Ownership::Pruned);
    }
    let (from, _, owner, _, _) = stored::source(key.family);
    let matcher = KeyMatch::new(key)?;
    let parent_matches = if key.family == SchedulingFamily::TimerWake {
        "AND (t.identity_incarnation IS NULL OR t.identity_incarnation=:incarnation)"
    } else {
        ""
    };
    let address = tx
        .query_row(
            &format!(
                "SELECT {owner}=:agent AND (c.identity_incarnation IS NULL OR
                 c.identity_incarnation=:incarnation) {parent_matches},
                 c.scheduling_publication_revision FROM {from} WHERE {}",
                matcher.clause("c.")
            ),
            named_params! {
                ":agent": scope.agent_id,
                ":incarnation": scope.identity_incarnation,
                ":id": matcher.id,
                ":message": matcher.message,
            },
            |r| Ok((r.get::<_, bool>(0)?, r.get::<_, Option<u64>>(1)?)),
        )
        .optional()?;
    Ok(match address {
        None => Ownership::Missing,
        Some((false, _)) => Ownership::Foreign,
        Some((true, None)) => Ownership::Unpublished,
        Some((true, Some(revision))) => Ownership::Published(revision),
    })
}

pub(super) fn publish_owned(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    key: &SchedulingKey,
    revision: u64,
) -> Result<()> {
    ensure!(
        matches!(
            ownership(tx, scope, key)?,
            Ownership::Unpublished | Ownership::Published(_)
        ),
        "Scheduling publication cannot reuse a foreign, missing or pruned key: {key:?}"
    );
    let matcher = KeyMatch::new(key)?;
    ensure!(
        tx.execute(
            &format!(
                "UPDATE {} SET identity_incarnation=:incarnation,
                 scheduling_publication_revision=:revision WHERE {}",
                stored::table(key.family),
                matcher.clause("")
            ),
            named_params! {
                ":incarnation": scope.identity_incarnation,
                ":revision": revision,
                ":id": matcher.id,
                ":message": matcher.message,
            },
        )? == 1,
        "canonical Scheduling row changed during publication"
    );
    Ok(())
}

/// Commit negative membership in the same transaction that removed the body.
pub(super) fn publish_pruned(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    key: &SchedulingKey,
    revision: u64,
) -> Result<()> {
    ensure!(
        ownership(tx, scope, key)? == Ownership::Missing,
        "Scheduling prune must remove exactly its original canonical body: {key:?}"
    );
    tx.execute(
        "INSERT INTO scheduling_prune_tombstones
         (agent_id,identity_incarnation,family,record_id,prune_revision) VALUES(?1,?2,?3,?4,?5)",
        params![
            scope.agent_id,
            scope.identity_incarnation,
            family_name(key.family),
            key.id,
            revision
        ],
    )?;
    Ok(())
}

struct KeyMatch<'a> {
    id: std::borrow::Cow<'a, str>,
    message: Option<String>,
    column: &'static str,
}

impl<'a> KeyMatch<'a> {
    fn new(key: &'a SchedulingKey) -> Result<Self> {
        let (id, message, column) = match key.family {
            SchedulingFamily::Timer => (key.id.as_str().into(), None, "timer_id"),
            SchedulingFamily::ExternalTrigger => {
                (key.id.as_str().into(), None, "external_trigger_id")
            }
            SchedulingFamily::TimerWake => {
                let (timer, message) = key.wake_pair()?;
                (timer.into(), Some(message), "timer_id")
            }
        };
        Ok(Self {
            id,
            message,
            column,
        })
    }

    fn clause(&self, alias: &str) -> String {
        let column = self.column;
        if self.message.is_some() {
            format!("{alias}{column}=:id AND {alias}message_id=:message")
        } else {
            format!("{alias}{column}=:id AND :message IS NULL")
        }
    }
}
