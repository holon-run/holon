use std::{borrow::Borrow, ops::Deref, sync::Arc};

use anyhow::{ensure, Result};
use serde::{Serialize, Serializer};

use super::{PreparedInputEvidence, QualifiedInputEvidence, ToolContextProjection};

/// History windows and Turn references retain the same qualified projection.
#[derive(Debug, Clone)]
pub(crate) struct ContextHistoryTool(HistoryTool);

#[derive(Debug, Clone)]
enum HistoryTool {
    Qualified {
        evidence: Arc<QualifiedInputEvidence>,
    },
    Owned(Arc<ToolContextProjection>),
}

impl ContextHistoryTool {
    pub(super) fn qualified(evidence: Arc<QualifiedInputEvidence>) -> Result<Self> {
        ensure!(
            matches!(evidence.record, PreparedInputEvidence::ToolExecution(_)),
            "resident history ToolExecution family mismatch"
        );
        Ok(Self(HistoryTool::Qualified { evidence }))
    }

    pub(crate) fn owned(record: ToolContextProjection) -> Result<Self> {
        Ok(Self(HistoryTool::Owned(Arc::new(record))))
    }
}

impl Deref for ContextHistoryTool {
    type Target = ToolContextProjection;

    fn deref(&self) -> &Self::Target {
        match &self.0 {
            HistoryTool::Qualified { evidence, .. } => match &evidence.record {
                PreparedInputEvidence::ToolExecution(record) => record,
                _ => unreachable!("qualified history ToolExecution has another family"),
            },
            HistoryTool::Owned(record) => record,
        }
    }
}

impl Borrow<ToolContextProjection> for ContextHistoryTool {
    fn borrow(&self) -> &ToolContextProjection {
        self
    }
}

impl PartialEq<ToolContextProjection> for ContextHistoryTool {
    fn eq(&self, other: &ToolContextProjection) -> bool {
        self.deref() == other
    }
}

impl Serialize for ContextHistoryTool {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.deref().serialize(serializer)
    }
}
