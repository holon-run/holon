use crate::{
    date, opt_date, parse_column, stamp, AgentStatus, BindingHealth, BindingKind, BindingStatus,
    BindingStopReason, BusinessKey, BusinessKeyPage, ContextBoundary, ContextScope, ContextWindow,
    EntryDetail, EntryRef, EntrySummary, InboxEntry, InboxError, InboxPayload, InboxStore,
    InlinePayload, ReadPage, ReadQuery, Result, WakeClass, WakeRefresh, MAX_CONTEXT_LIMIT,
    MCP_GROUP_KEY_MAX_CHARS,
};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::collections::HashMap;

const ENTRY_COLUMNS: &str = "e.owner_agent_id, e.position, e.entry_id, e.binding_id, \
    e.binding_generation, e.external_event_id, e.source, e.event_name, e.subject, e.group_key, \
    e.wake_class, e.summary, e.payload_size, e.provenance_json, e.occurred_at, e.received_at, \
    e.acked_at, e.entity_key, e.operation_key";

impl InboxStore {
    /// Read one owner-scoped conversation window from a single read-only snapshot.
    pub fn read_context(
        &mut self,
        owner: &str,
        position: u64,
        before: u64,
        after: u64,
    ) -> Result<ContextWindow> {
        if before > MAX_CONTEXT_LIMIT || after > MAX_CONTEXT_LIMIT {
            return Err(InboxError::Invalid("inbox context limit out of range"));
        }
        let position_sql = i64::try_from(position).map_err(|_| InboxError::EntryNotFound)?;
        let tx = self.conn.transaction()?;
        let anchor = tx
            .query_row(
                &format!(
                    "SELECT {ENTRY_COLUMNS} FROM inbox_entries e
                     WHERE e.owner_agent_id = ?1 AND e.position = ?2"
                ),
                params![owner, position_sql],
                entry_metadata,
            )
            .optional()?
            .ok_or(InboxError::EntryNotFound)?;
        let (_, retained_floor_position) = positions(&tx, owner)?;
        let mut window = ContextWindow {
            anchor_position: position,
            scope: ContextScope::AnchorOnlyNoReliableKey,
            entries: Vec::new(),
            before: ContextBoundary::Uncertain,
            after: ContextBoundary::Uncertain,
            retained_floor_position,
        };
        if let Some(key) = reliable_group_key(&anchor) {
            let intact_binding_history: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM inbox_bindings
                 WHERE owner_agent_id = ?1 AND binding_id = ?2
                   AND generation = ?3 AND gap_detected = 0)",
                params![owner, anchor.binding_id, anchor.binding_generation],
                |row| row.get(0),
            )?;
            let (mut previous, more_before) = context_side(&tx, &anchor, key, before, true)?;
            let (next, more_after) = context_side(&tx, &anchor, key, after, false)?;
            let end = if intact_binding_history {
                ContextBoundary::NaturalEnd
            } else {
                ContextBoundary::Uncertain
            };
            window.scope = ContextScope::SameConversation;
            window.before = if more_before {
                ContextBoundary::More
            } else if retained_floor_position > 0 {
                ContextBoundary::RetentionTruncated
            } else {
                end
            };
            window.after = if more_after {
                ContextBoundary::More
            } else {
                end
            };
            previous.reverse();
            previous.push(anchor);
            previous.extend(next);
            window.entries = previous;
        } else {
            window.entries.push(anchor);
        }
        tx.commit()?;
        Ok(window)
    }

    /// Read the owner's bounded unread count and up to `limit` newest groups for a
    /// wake, excluding entries suppressed by the binding wake filter.
    pub fn read_wake_preview(
        &mut self,
        owner: &str,
        through_position: u64,
        limit: usize,
    ) -> Result<(u64, Vec<EntrySummary>)> {
        let tx = self.conn.transaction()?;
        let preview = Self::wake_preview(&tx, owner, through_position, limit)?;
        tx.commit()?;
        Ok(preview)
    }

    /// Trigger only on unfulfilled eligible events. Display all visible
    /// unread entries through the accepted head in that same read snapshot.
    pub fn refresh_wake(
        &mut self,
        owner: &str,
        instance: &str,
        after: u64,
        through: u64,
        limit: usize,
    ) -> Result<WakeRefresh<(u64, Vec<EntrySummary>)>> {
        let tx = self.conn.transaction()?;
        let (eligible, unproven): (bool, Option<u64>) = tx.query_row(
            "SELECT COALESCE(MAX(e.wake_eligible),0)=1,
                    MIN(CASE WHEN e.wake_eligible IS NULL THEN e.position END)
              FROM inbox_agent_state a
              JOIN inbox_entries e USING(owner_agent_id)
              WHERE a.owner_agent_id=?1 AND a.wake_instance=?2 AND e.position>?3
                AND e.position<=?4 AND e.acked_at IS NULL
                AND e.wake_filter_suppressed=0",
            params![owner, instance, after, through],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let preview = if eligible {
            WakeRefresh::Ready(Self::wake_preview(&tx, owner, through, limit)?)
        } else if let Some(first_position) = unproven {
            WakeRefresh::LegacyUnproven { first_position }
        } else {
            WakeRefresh::Stale
        };
        tx.commit()?;
        Ok(preview)
    }

    fn wake_preview(
        tx: &Connection,
        owner: &str,
        through_position: u64,
        limit: usize,
    ) -> Result<(u64, Vec<EntrySummary>)> {
        let unread_count = tx.query_row(
            "SELECT COUNT(*) FROM inbox_entries
             WHERE owner_agent_id = ?1 AND acked_at IS NULL AND wake_filter_suppressed = 0 AND position <= ?2",
            params![owner, through_position],
            |row| row.get(0),
        )?;
        let entries = {
            // Group before limiting so a busy conversation gets one row and
            // an exact count. Entries without a group key remain separate.
            let mut stmt = tx.prepare(&format!(
                "WITH groups AS (
                    SELECT MIN(position) AS first_position,
                           MAX(position) AS last_position, COUNT(*) AS entry_count
                    FROM inbox_entries
                    WHERE owner_agent_id = ?1 AND acked_at IS NULL AND position <= ?2
                      AND wake_filter_suppressed = 0
                    GROUP BY source, group_key, CASE WHEN group_key IS NULL THEN position END
                    ORDER BY last_position DESC LIMIT ?3
                 )
                 SELECT {ENTRY_COLUMNS}, g.first_position, g.last_position, g.entry_count
                 FROM groups g JOIN inbox_entries e
                   ON e.owner_agent_id = ?1 AND e.position = g.last_position
                 ORDER BY g.last_position DESC"
            ))?;
            let groups = stmt.query_map(params![owner, through_position, limit], |row| {
                Ok(EntrySummary {
                    first_position: row.get("first_position")?,
                    last_position: row.get("last_position")?,
                    count: row.get("entry_count")?,
                    latest: entry_metadata(row)?,
                    latest_payload: None,
                })
            })?;
            groups.collect::<rusqlite::Result<Vec<_>>>()?
        };
        Ok((unread_count, entries))
    }

    /// Fetch one bounded page. An omitted `after_position` starts at
    /// the retained floor; an explicit cursor below the floor reports a gap.
    /// Only `ack_through` affects the owner's unfiltered prefix.
    pub fn read_entries(
        &mut self,
        owner: &str,
        query: ReadQuery<'_>,
        now: DateTime<Utc>,
    ) -> Result<ReadPage> {
        self.read_entries_with_ack_count(owner, query, now)
            .map(|(_, page)| page)
    }

    /// Fetch one page and return the number of newly acknowledged entries
    /// committed in the same transaction (zero for a read-only query).
    pub fn read_entries_with_ack_count(
        &mut self,
        owner: &str,
        query: ReadQuery<'_>,
        now: DateTime<Utc>,
    ) -> Result<(usize, ReadPage)> {
        let limit = query.limit.unwrap_or(self.config.default_page_limit);
        if limit == 0 || limit > self.config.max_page_limit {
            return Err(InboxError::Invalid("inbox page limit out of range"));
        }

        if query.ack && query.ack_through.is_some() {
            return Err(InboxError::Invalid(
                "cannot acknowledge both page and prefix",
            ));
        }
        let tx = if query.ack || query.ack_through.is_some() {
            self.write()?
        } else {
            self.conn.transaction()?
        };
        let (head, floor) = positions(&tx, owner)?;
        if query.ack_through.is_some_and(|position| position > head) {
            return Err(InboxError::PositionBeyondHead {
                head_position: head,
            });
        }
        let after = query.after_position.unwrap_or(floor);
        validate_floor(after, floor)?;
        let acked_count = match query.ack_through {
            Some(position) => ack_prefix(&tx, owner, position, head, &stamp(now))?,
            None => 0,
        };

        let mut unread_ids = Vec::new();
        let mut page = ReadPage {
            acked_count: 0,
            entries: Vec::new(),
            last_position: None,
            next_after_position: after,
            has_more: false,
        };
        if after < head {
            let mut sql = format!(
                "SELECT {ENTRY_COLUMNS} FROM inbox_entries e
                 WHERE e.owner_agent_id = ?1 AND e.position > ?2
                   AND (?3 IS NULL OR e.binding_id = ?3)
                   AND (?4 IS NULL OR e.group_key = ?4)"
            );
            if !query.include_acked {
                sql.push_str(" AND e.acked_at IS NULL");
            }
            sql.push_str(" ORDER BY e.position LIMIT ?5");

            let mut stmt = tx.prepare(&sql)?;
            let mut rows = stmt.query(params![
                owner,
                after,
                query.binding_id,
                query.group_key,
                limit + 1,
            ])?;
            let mut groups = HashMap::new();
            for _ in 0..limit {
                let Some(row) = rows.next()? else {
                    break;
                };
                let mut entry = entry_metadata(row)?;
                if query.ack && entry.acked_at.is_none() {
                    unread_ids.push(entry.entry.entry_id.clone());
                    entry.acked_at = Some(now);
                }
                let position = entry.entry.position;
                page.last_position = Some(position);
                page.next_after_position = position;
                add_summary(&mut page.entries, &mut groups, entry, query.group_by_key);
            }
            // The lookahead is not part of this page, even if it shares a
            // group key with a returned entry.
            page.has_more = rows.next()?.is_some();
            if query.group_by_key {
                page.entries.sort_unstable_by_key(|item| item.last_position);
            }
        }
        if query.include_payload {
            load_inline_payloads(&tx, &mut page.entries)?;
        }
        if !unread_ids.is_empty() {
            page.acked_count =
                ack_selected(&tx, owner, unread_ids.iter().map(String::as_str), now)?;
        }
        tx.commit()?;
        Ok((acked_count + page.acked_count, page))
    }

    /// Fetch matching deliveries (including acknowledged ones) in position
    /// order, using only metadata. An omitted cursor starts at the retained
    /// floor; a supplied cursor below the floor still reports a gap.
    pub fn lookup_business_key(
        &mut self,
        owner: &str,
        key: BusinessKey<'_>,
        after_position: Option<u64>,
        limit: Option<u64>,
    ) -> Result<BusinessKeyPage> {
        if !key.is_valid() {
            return Err(InboxError::Invalid("invalid inbox business key"));
        }
        let limit = limit.unwrap_or(self.config.default_page_limit);
        if limit == 0 || limit > self.config.max_page_limit {
            return Err(InboxError::Invalid("inbox page limit out of range"));
        }
        let tx = self.conn.transaction()?;
        let (head, floor) = positions(&tx, owner)?;
        let after = after_position.unwrap_or(floor);
        validate_floor(after, floor)?;
        let mut page = BusinessKeyPage {
            entries: Vec::new(),
            next_after_position: after,
            has_more: false,
            retained_floor_position: floor,
        };
        if after < head {
            let (column, index, value) = match key {
                BusinessKey::Entity(key) => ("entity_key", "idx_inbox_entries_entity_key", key),
                BusinessKey::Operation(key) => {
                    ("operation_key", "idx_inbox_entries_operation_key", key)
                }
            };
            let mut stmt = tx.prepare(&format!(
                "SELECT {ENTRY_COLUMNS} FROM inbox_entries e INDEXED BY {index}
                 WHERE e.owner_agent_id = ?1 AND e.{column} = ?2 AND e.position > ?3
                 ORDER BY e.position LIMIT ?4"
            ))?;
            let mut rows = stmt.query(params![owner, value, after, limit + 1])?;
            for _ in 0..limit {
                let Some(row) = rows.next()? else {
                    break;
                };
                let entry = entry_metadata(row)?;
                page.next_after_position = entry.entry.position;
                page.entries.push(entry);
            }
            page.has_more = rows.next()?.is_some();
        }
        tx.commit()?;
        Ok(page)
    }

    /// Load one owner-scoped entry and its optional payload in one snapshot.
    pub fn read_entry_detail(&self, owner: &str, entry_id: &str) -> Result<EntryDetail> {
        entry_detail(&self.conn, owner, entry_id)
    }

    pub fn read_and_ack_entry(
        &mut self,
        owner: &str,
        entry_id: &str,
        now: DateTime<Utc>,
    ) -> Result<EntryDetail> {
        let tx = self.write()?;
        let mut detail = entry_detail(&tx, owner, entry_id)?;
        if detail.metadata.acked_at.is_none() {
            detail.acked_count = ack_selected(&tx, owner, [entry_id], now)?;
            detail.metadata.acked_at = Some(now);
        }
        tx.commit()?;
        Ok(detail)
    }

    /// ACK existing unacknowledged IDs in this owner only, returning the number changed.
    pub fn ack_ids(
        &mut self,
        owner: &str,
        entry_ids: &[&str],
        now: DateTime<Utc>,
    ) -> Result<usize> {
        let tx = self.write()?;
        let count = ack_selected(&tx, owner, entry_ids.iter().copied(), now)?;
        tx.commit()?;
        Ok(count)
    }

    /// ACK the unfiltered prefix through `position` without changing wake state.
    pub fn ack_through(&mut self, owner: &str, position: u64, now: DateTime<Utc>) -> Result<usize> {
        let tx = self.write()?;
        let (head, _) = positions(&tx, owner)?;
        let count = ack_prefix(&tx, owner, position, head, &stamp(now))?;
        tx.commit()?;
        Ok(count)
    }

    pub fn agent_status(&mut self, owner: &str) -> Result<AgentStatus> {
        let tx = self.conn.transaction()?;
        let mut status = tx
            .query_row(
                "SELECT head_position, retained_floor_position, eligible_wake_position,
                        discharged_position, wake_window_started_at, wake_hold_until,
                        wake_attempts, next_wake_retry_at, last_wake_error, unread_count,
                        unread_bytes,
                        (SELECT MIN(received_at) FROM inbox_entries
                         WHERE owner_agent_id = ?1 AND acked_at IS NULL)
                 FROM inbox_agent_state WHERE owner_agent_id = ?1",
                [owner],
                |row| {
                    Ok(AgentStatus {
                        head_position: row.get(0)?,
                        retained_floor_position: row.get(1)?,
                        eligible_wake_position: row.get(2)?,
                        discharged_position: row.get(3)?,
                        wake_window_started_at: opt_date(row, 4)?,
                        wake_hold_until: opt_date(row, 5)?,
                        wake_attempts: row.get(6)?,
                        next_wake_retry_at: opt_date(row, 7)?,
                        last_wake_error: row.get(8)?,
                        unread_count: row.get(9)?,
                        unread_bytes: row.get(10)?,
                        oldest_unread_at: opt_date(row, 11)?,
                        bindings: Vec::new(),
                    })
                },
            )
            .optional()?
            .unwrap_or_default();
        {
            let mut stmt = tx.prepare(
                "SELECT binding_id, kind, generation, status, stop_reason, gap_detected, last_error
                 FROM inbox_bindings WHERE owner_agent_id = ?1 ORDER BY binding_id",
            )?;
            status.bindings = stmt
                .query_map([owner], |row| {
                    let stop_reason: Option<String> = row.get(4)?;
                    Ok(BindingHealth {
                        binding_id: row.get(0)?,
                        kind: BindingKind::read(row, 1)?,
                        generation: row.get(2)?,
                        status: BindingStatus::read(row, 3)?,
                        stop_reason: stop_reason.as_deref().and_then(BindingStopReason::from_sql),
                        gap_detected: row.get(5)?,
                        last_error: row.get(6)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
        }
        tx.commit()?;
        Ok(status)
    }
}

fn reliable_group_key(entry: &InboxEntry) -> Option<&str> {
    entry.group_key.as_deref().filter(|key| {
        !key.trim().is_empty()
            && !(entry.source.starts_with("mcp:") && key.chars().count() >= MCP_GROUP_KEY_MAX_CHARS)
    })
}

fn context_side(
    conn: &Connection,
    anchor: &InboxEntry,
    key: &str,
    limit: u64,
    before: bool,
) -> Result<(Vec<InboxEntry>, bool)> {
    let (comparison, order) = if before { ("<", "DESC") } else { (">", "ASC") };
    // The local binding incarnation is the source namespace even when two
    // bindings both use the same source label (e.g. "webhook").
    let mut stmt = conn.prepare(&format!(
        "SELECT {ENTRY_COLUMNS} FROM inbox_entries e
         WHERE e.owner_agent_id = ?1 AND e.position {comparison} ?2
           AND e.binding_id = ?3 AND e.binding_generation = ?4
           AND e.source = ?5 AND e.group_key = ?6
         ORDER BY e.position {order} LIMIT ?7"
    ))?;
    let mut entries = stmt
        .query_map(
            params![
                anchor.owner_agent_id,
                anchor.entry.position,
                anchor.binding_id,
                anchor.binding_generation,
                anchor.source,
                key,
                limit + 1,
            ],
            entry_metadata,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let has_more = entries.len() as u64 > limit;
    if has_more {
        entries.pop();
    }
    Ok((entries, has_more))
}

pub(crate) fn positions(conn: &Connection, owner: &str) -> Result<(u64, u64)> {
    Ok(conn
        .query_row(
            "SELECT head_position, retained_floor_position FROM inbox_agent_state
             WHERE owner_agent_id = ?1",
            [owner],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .unwrap_or_default())
}

pub(crate) fn validate_floor(after: u64, floor: u64) -> Result<()> {
    if after < floor {
        return Err(InboxError::GapDetected {
            retained_floor_position: floor,
        });
    }
    Ok(())
}

fn entry_metadata(row: &Row<'_>) -> rusqlite::Result<InboxEntry> {
    Ok(InboxEntry {
        owner_agent_id: row.get(0)?,
        entry: EntryRef {
            position: row.get(1)?,
            entry_id: row.get(2)?,
        },
        binding_id: row.get(3)?,
        binding_generation: row.get(4)?,
        external_event_id: row.get(5)?,
        entity_key: row.get(17)?,
        operation_key: row.get(18)?,
        source: row.get(6)?,
        event_name: row.get(7)?,
        subject: row.get(8)?,
        group_key: row.get(9)?,
        wake_class: WakeClass::read(row, 10)?,
        summary: row.get(11)?,
        payload_size: row.get(12)?,
        provenance: parse_column(row, 13, |s| Ok(serde_json::from_str(s)?))?,
        occurred_at: date(row, 14)?,
        received_at: date(row, 15)?,
        acked_at: opt_date(row, 16)?,
    })
}

fn add_summary(
    summaries: &mut Vec<EntrySummary>,
    groups: &mut HashMap<String, usize>,
    entry: InboxEntry,
    grouped: bool,
) {
    let position = entry.entry.position;
    if let Some(key) = entry.group_key.as_ref().filter(|_| grouped) {
        if let Some(index) = groups.get(key) {
            let summary = &mut summaries[*index];
            summary.last_position = position;
            summary.count += 1;
            summary.latest = entry;
            return;
        }
        groups.insert(key.clone(), summaries.len());
    }
    summaries.push(EntrySummary {
        first_position: position,
        last_position: position,
        count: 1,
        latest: entry,
        latest_payload: None,
    });
}

fn load_inline_payloads(conn: &Connection, entries: &mut [EntrySummary]) -> Result<()> {
    const LIMIT: usize = 16 * 1024;
    let mut stmt = conn.prepare(
        "SELECT content_type, payload_sha256, payload_blob FROM inbox_payloads WHERE entry_id = ?1",
    )?;
    for summary in entries {
        summary.latest_payload = stmt
            .query_row([&summary.latest.entry.entry_id], |row| {
                let content_type: String = row.get(0)?;
                // Validate the whole borrowed blob before exposing even a short text prefix.
                let bytes = row.get_ref(2)?.as_blob()?;
                let text = std::str::from_utf8(bytes).ok();
                let truncated = bytes.len() > LIMIT || text.is_none();
                let payload_json = if truncated {
                    None
                } else {
                    InboxPayload::parse_json(&content_type, bytes)
                };
                let payload_text = text
                    .filter(|_| payload_json.is_none())
                    .map(|s| s[..s.floor_char_boundary(LIMIT)].to_owned());
                Ok(InlinePayload {
                    content_type,
                    payload_size: summary.latest.payload_size,
                    payload_sha256: row.get(1)?,
                    truncated,
                    payload_json,
                    payload_text,
                })
            })
            .optional()?;
    }
    Ok(())
}

fn entry_detail(conn: &Connection, owner: &str, entry_id: &str) -> Result<EntryDetail> {
    conn.query_row(
        &format!(
            "SELECT {ENTRY_COLUMNS}, p.content_type, p.payload_sha256, p.payload_blob
                     FROM inbox_entries e LEFT JOIN inbox_payloads p ON p.entry_id = e.entry_id
                     WHERE e.owner_agent_id = ?1 AND e.entry_id = ?2"
        ),
        params![owner, entry_id],
        |row| {
            let metadata = entry_metadata(row)?;
            let payload = if let Some(content_type) = row.get("content_type")? {
                Some(InboxPayload {
                    content_type,
                    payload_sha256: row.get("payload_sha256")?,
                    bytes: row.get("payload_blob")?,
                })
            } else {
                None
            };
            Ok(EntryDetail {
                metadata,
                payload,
                acked_count: 0,
            })
        },
    )
    .optional()?
    .ok_or(InboxError::EntryNotFound)
}

fn ack_selected<'a>(
    conn: &Connection,
    owner: &str,
    entry_ids: impl IntoIterator<Item = &'a str>,
    now: DateTime<Utc>,
) -> Result<usize> {
    let now = stamp(now);
    let mut count = 0;
    let mut bytes = 0u64;
    {
        let mut stmt = conn.prepare(
            "UPDATE inbox_entries SET acked_at = ?1
                 WHERE owner_agent_id = ?2 AND entry_id = ?3 AND acked_at IS NULL
                 RETURNING payload_size",
        )?;
        for entry_id in entry_ids {
            if let Some(size) = stmt
                .query_row(params![now, owner, entry_id], |row| row.get::<_, u64>(0))
                .optional()?
            {
                count += 1;
                bytes += size;
            }
        }
    }
    debit_unread(conn, owner, count, bytes, &now)?;
    Ok(count)
}

fn ack_prefix(
    conn: &Connection,
    owner: &str,
    position: u64,
    head: u64,
    now: &str,
) -> Result<usize> {
    if position > head {
        return Err(InboxError::PositionBeyondHead {
            head_position: head,
        });
    }
    let (count, bytes) = {
        let mut stmt = conn.prepare(
            "UPDATE inbox_entries SET acked_at = ?1
             WHERE owner_agent_id = ?2 AND position <= ?3 AND acked_at IS NULL
             RETURNING payload_size",
        )?;
        let mut rows = stmt.query(params![now, owner, position])?;
        let mut count = 0;
        let mut bytes = 0u64;
        while let Some(row) = rows.next()? {
            count += 1;
            bytes += row.get::<_, u64>(0)?;
        }
        (count, bytes)
    };
    debit_unread(conn, owner, count, bytes, now)?;
    Ok(count)
}

fn debit_unread(conn: &Connection, owner: &str, count: usize, bytes: u64, now: &str) -> Result<()> {
    if count > 0 {
        conn.execute(
            "UPDATE inbox_agent_state
             SET unread_count = unread_count - ?2, unread_bytes = unread_bytes - ?3, updated_at = ?4
             WHERE owner_agent_id = ?1",
            params![owner, count, bytes, now],
        )?;
    }
    Ok(())
}
