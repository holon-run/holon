use super::*;

/// Cheap membership facts, before selecting whose event and Brief anchors to read.
pub struct AgentRosterCandidate {
    pub agent_id: String,
    pub identity_json: String,
    pub state_json: Option<String>,
    pub state_updated_at: Option<String>,
    pub pending: usize,
    pub attachment: Option<String>,
    pub has_canonical_supervision: bool,
    pub supervisor: Option<String>,
    pub cleanup_since: Option<String>,
    pub deletion_since: Option<String>,
    pub has_open_work_or_wait: bool,
}

pub struct AgentRosterAnchors {
    pub event_head_seq: u64,
    pub oldest_retained_seq: u64,
    pub latest_brief: Option<AgentRosterLatestBriefRow>,
}

/// Per-agent canonical relation & deletion-attention facts for list publication.
#[derive(Debug, Clone, Default)]
pub struct AgentListRelationRow {
    pub attachment: Option<String>,
    pub lineage_parent: Option<String>,
    pub has_canonical_supervision: bool,
    pub supervisor: Option<String>,
    pub cleanup_since: Option<String>,
    pub deletion_since: Option<String>,
}

impl ObserverSync {
    pub fn collect_single_list_relation_row(
        &self,
        connection: &Connection,
        agent_id: &str,
        is_deleting: bool,
    ) -> Result<AgentListRelationRow> {
        let row = connection.query_row(
            "SELECT (SELECT a.attachment FROM agent_lifecycle_attachment_records a
                     WHERE a.agent_id = ?1 ORDER BY a.revision DESC LIMIT 1),
                    (SELECT l.parent_agent_id FROM agent_lineages l
                     WHERE l.child_agent_id = ?1 LIMIT 1),
                    (SELECT p.supervisor_agent_id FROM agent_supervisions p
                     WHERE p.child_agent_id = ?1
                     ORDER BY p.revision DESC, p.updated_at DESC, p.supervision_id DESC LIMIT 1),
                    (SELECT p.state FROM agent_supervisions p
                     WHERE p.child_agent_id = ?1
                     ORDER BY p.revision DESC, p.updated_at DESC, p.supervision_id DESC LIMIT 1),
                    (SELECT p.updated_at FROM agent_supervisions p
                     WHERE p.child_agent_id = ?1
                     ORDER BY p.revision DESC, p.updated_at DESC, p.supervision_id DESC LIMIT 1),
                    CASE WHEN ?2 != 0 THEN
                        (SELECT d.updated_at FROM agent_deletion_jobs d
                         WHERE d.agent_id = ?1 AND d.status = 'needs_attention'
                         ORDER BY d.updated_at DESC, d.deletion_id DESC LIMIT 1)
                    END",
            rusqlite::params![agent_id, i64::from(is_deleting)],
            |row| {
                let attachment = self.projection_optional_text(row, 0)?;
                let lineage_parent = self.projection_optional_text(row, 1)?;
                let supervisor_id = self.projection_optional_text(row, 2)?;
                let supervisor_state = self.projection_optional_text(row, 3)?;
                let supervisor_updated_at = self.projection_optional_text(row, 4)?;
                let deletion_since = self.projection_optional_text(row, 5)?;
                let has_canonical_supervision = supervisor_state.is_some();
                let (supervisor, cleanup_since) = match supervisor_state.as_deref() {
                    Some("active") => (supervisor_id, None),
                    Some("cleanup_required") => (supervisor_id, supervisor_updated_at),
                    _ => (None, None),
                };
                Ok(AgentListRelationRow {
                    attachment,
                    lineage_parent,
                    has_canonical_supervision,
                    supervisor,
                    cleanup_since,
                    deletion_since,
                })
            },
        )?;
        Ok(row)
    }

    pub fn collect_roster_candidates(
        &self,
        connection: &Connection,
    ) -> Result<Vec<AgentRosterCandidate>> {
        let mut statement = connection.prepare(
            "SELECT i.agent_id, i.payload_json, s.payload_json, s.updated_at,
                    (SELECT COUNT(*) FROM queue_entries q
                     WHERE q.agent_id = i.agent_id AND q.status IN ('queued', 'interrupted')),
                    (SELECT a.attachment FROM agent_lifecycle_attachment_records a
                     WHERE a.agent_id = i.agent_id ORDER BY a.revision DESC LIMIT 1),
                    (SELECT p.supervisor_agent_id FROM agent_supervisions p
                     WHERE p.child_agent_id = i.agent_id
                     ORDER BY p.revision DESC, p.updated_at DESC, p.supervision_id DESC LIMIT 1),
                    (SELECT p.state FROM agent_supervisions p
                     WHERE p.child_agent_id = i.agent_id
                     ORDER BY p.revision DESC, p.updated_at DESC, p.supervision_id DESC LIMIT 1),
                    (SELECT p.updated_at FROM agent_supervisions p
                     WHERE p.child_agent_id = i.agent_id
                     ORDER BY p.revision DESC, p.updated_at DESC, p.supervision_id DESC LIMIT 1),
                    CASE WHEN i.status = 'deleting' THEN
                        (SELECT d.updated_at FROM agent_deletion_jobs d
                         WHERE d.agent_id = i.agent_id AND d.status = 'needs_attention'
                         ORDER BY d.updated_at DESC, d.deletion_id DESC LIMIT 1)
                    END,
                    EXISTS(SELECT 1 FROM work_items w
                           WHERE w.agent_id = i.agent_id AND w.state = 'open')
                    OR EXISTS(SELECT 1 FROM wait_conditions w
                              WHERE w.agent_id = i.agent_id AND w.status = 'active')
             FROM agent_identities i
             LEFT JOIN agent_states s ON s.agent_id = i.agent_id
             WHERE i.status = 'active'
                OR (i.status = 'deleting' AND EXISTS(
                    SELECT 1 FROM agent_deletion_jobs d
                    WHERE d.agent_id = i.agent_id AND d.status = 'needs_attention'
                ))
             ORDER BY i.agent_id",
        )?;
        let rows = statement.query_map([], |row| {
            let supervisor_id = self.projection_optional_text(row, 6)?;
            let supervisor_state = self.projection_optional_text(row, 7)?;
            let supervisor_updated_at = self.projection_optional_text(row, 8)?;
            let has_canonical_supervision = supervisor_state.is_some();
            let (supervisor, cleanup_since) = match supervisor_state.as_deref() {
                Some("active") => (supervisor_id, None),
                Some("cleanup_required") => (supervisor_id, supervisor_updated_at),
                _ => (None, None),
            };
            Ok(AgentRosterCandidate {
                agent_id: self.projection_text(row, 0)?,
                identity_json: self.projection_text(row, 1)?,
                state_json: self.projection_optional_text(row, 2)?,
                state_updated_at: self.projection_optional_text(row, 3)?,
                pending: row.get(4)?,
                attachment: self.projection_optional_text(row, 5)?,
                has_canonical_supervision,
                supervisor,
                cleanup_since,
                deletion_since: self.projection_optional_text(row, 9)?,
                has_open_work_or_wait: row.get(10)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn collect_selected_roster_anchors(
        &self,
        connection: &Connection,
        agent_ids: &[&str],
    ) -> Result<HashMap<String, AgentRosterAnchors>> {
        let members = serde_json::to_string(agent_ids)?;
        let _query = self.diagnostics.start(StorageStage::RosterLatestBriefs);
        let mut statement = connection.prepare(
            "SELECT m.value, COALESCE(s.last_value, 0), COALESCE(w.oldest_retained_seq, 0),
                    b.evidence_id, b.created_event_seq, b.created_at, b.preview
             FROM json_each(?1) m
             LEFT JOIN runtime_sequences s
               ON s.domain = 'audit_event' AND s.scope_key = 'agent:' || m.value
             LEFT JOIN audit_event_retention_watermarks w ON w.scope_key = 'agent:' || m.value
             LEFT JOIN briefs b ON b.evidence_id = (
                 SELECT b2.evidence_id FROM briefs b2 WHERE b2.agent_id = m.value
                 ORDER BY b2.created_at DESC, b2.evidence_id DESC LIMIT 1
             )",
        )?;
        let rows = statement.query_map([members], |row| {
            let latest_brief = match self.projection_optional_text(row, 3)? {
                Some(brief_id) => Some(AgentRosterLatestBriefRow {
                    brief_id,
                    created_event_seq: row.get(4)?,
                    created_at: self.projection_text(row, 5)?,
                    preview: self.projection_optional_text(row, 6)?,
                }),
                None => None,
            };
            Ok((
                self.projection_text(row, 0)?,
                AgentRosterAnchors {
                    event_head_seq: row.get(1)?,
                    oldest_retained_seq: row.get(2)?,
                    latest_brief,
                },
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn roster_snapshot_metadata(
        &self,
        connection: &Connection,
    ) -> Result<(String, String, u64)> {
        Ok((
            self.read_metadata(connection, "runtime_id")?,
            self.read_metadata(connection, "event_log_epoch")?,
            self.read_metadata(connection, "visibility_policy_generation")?
                .parse()
                .context("invalid visibility policy generation")?,
        ))
    }
}
