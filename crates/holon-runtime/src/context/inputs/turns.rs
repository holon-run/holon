use std::{borrow::Borrow, ops::Deref, sync::Arc};

use anyhow::{ensure, Result};
use serde::{Serialize, Serializer};

use crate::{
    runtime::resident_input_evidence::{PreparedInputEvidence, QualifiedInputEvidence},
    types::TurnRecord,
};

/// History retains the original qualified body.
/// Legacy adapters move their already-owned record into the same read facade.
#[derive(Debug, Clone)]
pub(crate) struct ContextHistoryTurn(HistoryTurn);

#[derive(Debug, Clone)]
enum HistoryTurn {
    Qualified {
        evidence: Arc<QualifiedInputEvidence>,
    },
    Owned(Arc<TurnRecord>),
}

impl ContextHistoryTurn {
    pub(super) fn qualified(evidence: Arc<QualifiedInputEvidence>) -> Result<Self> {
        ensure!(
            matches!(evidence.record, PreparedInputEvidence::Turn(_)),
            "resident history evidence family mismatch"
        );
        Ok(Self(HistoryTurn::Qualified { evidence }))
    }

    pub(crate) fn owned(record: TurnRecord) -> Result<Self> {
        Ok(Self(HistoryTurn::Owned(Arc::new(record))))
    }

    pub(crate) fn copy_owned(record: &TurnRecord) -> Result<Self> {
        Self::owned(record.clone())
    }
}

impl Deref for ContextHistoryTurn {
    type Target = TurnRecord;

    fn deref(&self) -> &Self::Target {
        match &self.0 {
            HistoryTurn::Qualified { evidence, .. } => match &evidence.record {
                PreparedInputEvidence::Turn(record) => record,
                _ => unreachable!("qualified history constructor checked the family"),
            },
            HistoryTurn::Owned(record) => record,
        }
    }
}

impl Borrow<TurnRecord> for ContextHistoryTurn {
    fn borrow(&self) -> &TurnRecord {
        self
    }
}

impl Serialize for ContextHistoryTurn {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.deref().serialize(serializer)
    }
}

impl PartialEq<TurnRecord> for ContextHistoryTurn {
    fn eq(&self, other: &TurnRecord) -> bool {
        self.deref() == other
    }
}
