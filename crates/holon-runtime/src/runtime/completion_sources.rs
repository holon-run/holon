//! Focused optional completion edges captured in the canonical read view.
//! These observations do not change ordinary input lookup availability.

use serde::{Deserialize, Serialize};

use super::resident_input_evidence::{
    EvidenceLocator, InputEvidenceFamily, InputEvidenceKey, PreparedInputEvidence,
    QualifiedInputEvidence,
};
use crate::types::TranscriptEntryKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CompletionSourceEdge {
    BriefTranscript,
    IncomingTranscriptMessage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CompletionOptionalAbsence {
    GlobalAbsent,
    HistoricalTableUnavailable,
}

/// Minted by same-transaction qualification after the head and owner qualify.
/// A source/head version or target write invalidates this exact observation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CompletionOptionalSourceObservation {
    pub head: EvidenceLocator,
    pub source: EvidenceLocator,
    pub edge: CompletionSourceEdge,
    pub declared_target: InputEvidenceKey,
    pub availability: CompletionOptionalAbsence,
}

impl CompletionOptionalSourceObservation {
    pub(crate) fn matches(
        &self,
        head: &QualifiedInputEvidence,
        source: &QualifiedInputEvidence,
    ) -> bool {
        if self.head != head.locator
            || self.source != source.locator
            || self.head.scope != self.source.scope
            || self.head.scope.agent_id.is_empty()
            || self.head.scope.identity_incarnation == 0
            || self.head.content_digest.is_empty()
            || self.source.content_digest.is_empty()
        {
            return false;
        }
        let PreparedInputEvidence::Brief(brief) = &head.record else {
            return false;
        };
        let Some(transcript_id) = brief.content_source.transcript_entry_id() else {
            return false;
        };
        match (self.edge, &source.record) {
            (CompletionSourceEdge::BriefTranscript, PreparedInputEvidence::Brief(_)) => {
                self.head == self.source
                    && self.declared_target
                        == InputEvidenceKey::new(InputEvidenceFamily::Transcript, transcript_id)
            }
            (
                CompletionSourceEdge::IncomingTranscriptMessage,
                PreparedInputEvidence::Transcript(transcript),
            ) => {
                transcript.id == transcript_id
                    && transcript.kind == TranscriptEntryKind::IncomingMessage
                    && transcript
                        .related_message_id
                        .as_deref()
                        .is_some_and(|message_id| {
                            self.declared_target
                                == InputEvidenceKey::new(InputEvidenceFamily::Message, message_id)
                        })
            }
            _ => false,
        }
    }

    pub(crate) fn observes_key(&self, key: &InputEvidenceKey) -> bool {
        &self.head.key == key || &self.source.key == key || &self.declared_target == key
    }
}

/// Each owning path remains independent. A strict path to the same Transcript
/// must still resolve its Message even when a completion-only path may omit it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum CompletionInputPath {
    Strict,
    Head(String),
    Transcript(String),
}

pub(crate) fn completion_references(
    owner: &QualifiedInputEvidence,
    path: &CompletionInputPath,
    head: Option<&QualifiedInputEvidence>,
    observations: &[CompletionOptionalSourceObservation],
    references: std::collections::BTreeSet<InputEvidenceKey>,
) -> anyhow::Result<Vec<(InputEvidenceKey, CompletionInputPath)>> {
    use CompletionInputPath::*;
    if matches!(path, Strict) {
        return Ok(references.into_iter().map(|key| (key, Strict)).collect());
    }
    let head = head.ok_or_else(|| {
        super::resident_input_evidence::InputEvidenceReadError::NeedsPreparation(
            InputEvidenceKey::new(
                InputEvidenceFamily::Brief,
                match path {
                    Head(id) | Transcript(id) => id,
                    Strict => unreachable!(),
                },
            ),
        )
    })?;
    let PreparedInputEvidence::Brief(brief) = &head.record else {
        anyhow::bail!("completion head is not a qualified Brief");
    };
    let transcript_key = brief
        .content_source
        .transcript_entry_id()
        .map(|id| InputEvidenceKey::new(InputEvidenceFamily::Transcript, id));
    match path {
        Head(id) => anyhow::ensure!(
            owner.locator == head.locator && brief.id == *id,
            "completion path differs from its qualified head"
        ),
        Transcript(id) => anyhow::ensure!(
            brief.id == *id && transcript_key.as_ref() == Some(&owner.locator.key),
            "completion path differs from its declared Transcript"
        ),
        Strict => unreachable!(),
    }
    Ok(references.into_iter().filter_map(|key| {
        let optional_edge = match path {
            Head(_) if transcript_key.as_ref() == Some(&key) => Some(CompletionSourceEdge::BriefTranscript),
            Transcript(_) if matches!(&owner.record, PreparedInputEvidence::Transcript(entry)
                if entry.kind == TranscriptEntryKind::IncomingMessage
                && entry.related_message_id.as_ref().is_some_and(|id| key == InputEvidenceKey::new(InputEvidenceFamily::Message,id))) => Some(CompletionSourceEdge::IncomingTranscriptMessage),
            _ => None,
        };
        if optional_edge.is_some_and(|edge| observations.iter().any(|proof|
            proof.edge == edge && proof.declared_target == key && proof.matches(head,owner))) {
            return None;
        }
        let child_path = if matches!(path, Head(_)) && optional_edge == Some(CompletionSourceEdge::BriefTranscript) {
            Transcript(brief.id.clone())
        } else { Strict };
        Some((key, child_path))
    }).collect())
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
