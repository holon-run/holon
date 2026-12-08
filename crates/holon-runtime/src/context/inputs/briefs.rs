use std::{borrow::Borrow, ops::Deref, sync::Arc};

use anyhow::{ensure, Result};
use serde::{Serialize, Serializer};

use super::{BriefRecord, PreparedInputEvidence, QualifiedInputEvidence};

/// Both history windows retain the same qualified Brief.
#[derive(Debug, Clone)]
pub(crate) struct ContextHistoryBrief(HistoryBrief);

#[derive(Debug, Clone)]
enum HistoryBrief {
    Qualified {
        evidence: Arc<QualifiedInputEvidence>,
    },
    Owned(Arc<BriefRecord>),
}

impl ContextHistoryBrief {
    pub(super) fn qualified(evidence: Arc<QualifiedInputEvidence>) -> Result<Self> {
        ensure!(
            matches!(evidence.record, PreparedInputEvidence::Brief(_)),
            "resident history Brief family mismatch"
        );
        Ok(Self(HistoryBrief::Qualified { evidence }))
    }

    pub(crate) fn owned(record: BriefRecord) -> Result<Self> {
        Ok(Self(HistoryBrief::Owned(Arc::new(record))))
    }
}

impl Deref for ContextHistoryBrief {
    type Target = BriefRecord;

    fn deref(&self) -> &Self::Target {
        match &self.0 {
            HistoryBrief::Qualified { evidence, .. } => match &evidence.record {
                PreparedInputEvidence::Brief(record) => record,
                _ => unreachable!("qualified history Brief has another family"),
            },
            HistoryBrief::Owned(record) => record,
        }
    }
}

impl Borrow<BriefRecord> for ContextHistoryBrief {
    fn borrow(&self) -> &BriefRecord {
        self
    }
}

impl PartialEq<BriefRecord> for ContextHistoryBrief {
    fn eq(&self, other: &BriefRecord) -> bool {
        self.deref() == other
    }
}

impl Serialize for ContextHistoryBrief {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.deref().serialize(serializer)
    }
}
