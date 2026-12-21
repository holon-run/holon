//! Work reads use one selected resident domain; optional completion sources are
//! frozen by the original same-view head observation, never inferred on read.

use std::collections::BTreeSet;

use anyhow::{ensure, Result};

use crate::{
    runtime::{
        resident_input_evidence::{
            CapturedInputEvidence, InputEvidenceFamily, InputEvidenceKey, InputEvidenceReadError,
            PreparedInputEvidence,
        },
        resident_work::{CanonicalWorkRecord, CapturedWork, WorkFamily, WorkKey, WorkReadError},
    },
    runtime_db::context_inputs::CompletionBriefInput,
    types::{
        BriefKind, TranscriptEntryKind, WaitConditionRecord, WaitConditionStatus, WorkItemRecord,
    },
};

pub(crate) fn work_item(work: &CapturedWork, id: &str) -> Result<Option<WorkItemRecord>> {
    let key = WorkKey::new(WorkFamily::Work, id);
    work.lookup(&key)?
        .map(|qualified| {
            qualified.validate(&work.scope)?;
            match &qualified.record {
                CanonicalWorkRecord::Work(record) => Ok(record.clone()),
                _ => anyhow::bail!("resident Work family mismatch"),
            }
        })
        .transpose()
}

pub(super) fn active_waits(work: &CapturedWork) -> Result<Vec<WaitConditionRecord>> {
    if !work.live_complete {
        return Err(WorkReadError::IncompleteLive.into());
    }
    let mut waits = Vec::new();
    let mut owners = Vec::new();
    let mut owner_ids = BTreeSet::new();
    for id in &work.unresolved_wait_ids {
        let key = WorkKey::new(WorkFamily::Wait, id);
        let qualified = work
            .lookup(&key)?
            .ok_or_else(|| WorkReadError::NeedsPreparation(key.clone()))?;
        qualified.validate(&work.scope)?;
        let CanonicalWorkRecord::Wait(wait) = &qualified.record else {
            anyhow::bail!("resident Wait family mismatch")
        };
        if wait.status != WaitConditionStatus::Active {
            continue;
        }
        if let Some(id) = &wait.work_item_id {
            if owner_ids.insert(id.clone()) {
                if let Some(owner) = work_item(work, id)? {
                    owners.push(owner);
                }
            }
        }
        waits.push(wait.clone());
    }
    waits.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(crate::storage::filter_context_active_waits(waits, owners))
}

pub(super) fn completion_input<'a>(
    work: &CapturedWork,
    inputs: &'a CapturedInputEvidence,
    work_item_id: &str,
) -> Result<Option<CompletionBriefInput<'a>>> {
    ensure!(
        work.scope == inputs.scope,
        "completion source scope mismatch"
    );
    let Some(head) = work.latest_result(work_item_id)? else {
        return Ok(None);
    };
    let read = |family, id: &str| {
        let key = InputEvidenceKey::new(family, id);
        let record = inputs
            .lookup(&key)?
            .ok_or_else(|| InputEvidenceReadError::NeedsPreparation(key.clone()))?;
        ensure!(
            record.locator.scope == work.scope && record.locator.key == key,
            "completion source scope/key mismatch"
        );
        Ok::<_, anyhow::Error>(record)
    };
    let brief = read(InputEvidenceFamily::Brief, &head.brief_id)?;
    let PreparedInputEvidence::Brief(brief) = &brief.record else {
        anyhow::bail!("completion Brief family mismatch")
    };
    ensure!(
        brief.agent_id == work.scope.agent_id
            && brief.work_item_id.as_deref() == Some(work_item_id)
            && brief.kind == BriefKind::Result
            && !brief.text.is_empty(),
        "completion report scope/head mismatch"
    );
    let content_source = head
        .transcript_entry_id
        .as_ref()
        .map(|id| {
            ensure!(
                brief.content_source.transcript_entry_id() == Some(id.as_str()),
                "completion Transcript differs from the frozen head"
            );
            let record = read(InputEvidenceFamily::Transcript, id)?;
            match &record.record {
                PreparedInputEvidence::Transcript(entry)
                    if entry.agent_id == work.scope.agent_id =>
                {
                    Ok(std::borrow::Cow::Borrowed(entry))
                }
                _ => anyhow::bail!("completion Transcript family/scope mismatch"),
            }
        })
        .transpose()?;
    let source_message = head
        .source_message_id
        .as_ref()
        .map(|id| {
            ensure!(
                content_source
                    .as_ref()
                    .is_some_and(|entry| entry.kind == TranscriptEntryKind::IncomingMessage
                        && entry.related_message_id.as_deref() == Some(id.as_str())),
                "completion Message differs from the frozen Transcript head"
            );
            let record = read(InputEvidenceFamily::Message, id)?;
            match &record.record {
                PreparedInputEvidence::Message(message)
                    if message.agent_id == work.scope.agent_id =>
                {
                    Ok(std::borrow::Cow::Borrowed(message))
                }
                _ => anyhow::bail!("completion Message family/scope mismatch"),
            }
        })
        .transpose()?;
    Ok(Some(CompletionBriefInput {
        brief: std::borrow::Cow::Borrowed(brief),
        content_source,
        source_message,
    }))
}

/// Only the original bounded display candidates select completion paths. The
/// head itself must qualify; optional source edges are not strict body roots.
pub(crate) fn selected_completion_brief_ids(
    work: &CapturedWork,
    work_item_ids: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let mut heads = BTreeSet::new();
    for id in work_item_ids {
        if let Some(head) = work.latest_result(id)? {
            heads.insert(head.brief_id.clone());
        }
    }
    Ok(heads)
}

#[cfg(test)]
#[path = "work/tests.rs"]
pub(super) mod tests;
