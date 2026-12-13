use super::*;

/// Cheap membership facts, before selecting whose event and Brief anchors to read.
pub struct AgentRosterCandidate {
    pub agent_id: String,
    pub identity_json: String,
    pub state_json: Option<String>,
    pub state_updated_at: Option<String>,
    pub pending: usize,
    pub attachment: Option<String>,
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

impl ObserverSync {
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
                    p.supervisor_agent_id,
                    CASE WHEN p.state = 'cleanup_required' THEN p.updated_at END,
                    d.updated_at,
                    EXISTS(SELECT 1 FROM work_items w
                           WHERE w.agent_id = i.agent_id AND w.state = 'open')
                    OR EXISTS(SELECT 1 FROM wait_conditions w
                              WHERE w.agent_id = i.agent_id AND w.status = 'active')
             FROM agent_identities i
             LEFT JOIN agent_states s ON s.agent_id = i.agent_id
             LEFT JOIN agent_supervisions p ON p.child_agent_id = i.agent_id
                                           AND p.state IN ('active', 'cleanup_required')
             LEFT JOIN agent_deletion_jobs d ON d.agent_id = i.agent_id
                                             AND d.status = 'needs_attention'
             WHERE i.status = 'active' ORDER BY i.agent_id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(AgentRosterCandidate {
                agent_id: self.projection_text(row, 0)?,
                identity_json: self.projection_text(row, 1)?,
                state_json: self.projection_optional_text(row, 2)?,
                state_updated_at: self.projection_optional_text(row, 3)?,
                pending: row.get(4)?,
                attachment: self.projection_optional_text(row, 5)?,
                supervisor: self.projection_optional_text(row, 6)?,
                cleanup_since: self.projection_optional_text(row, 7)?,
                deletion_since: self.projection_optional_text(row, 8)?,
                has_open_work_or_wait: row.get(9)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn collect_selected_roster_anchors(
        &self,
        connection: &Connection,
        agent_ids: &[&str],
    ) -> Result<HashMap<String, AgentRosterAnchors>> {
        if agent_ids.is_empty() {
            return Ok(HashMap::new());
        }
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
