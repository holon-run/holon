//! Finite accepted query metadata. Birth membership never qualifies a body.
use super::*;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct InputQuerySelection {
    pub required_keys: BTreeSet<InputEvidenceKey>,
    pub birth_after: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct InputQueryCoverage {
    pub required_keys: BTreeSet<InputEvidenceKey>,
    pub birth_after: Option<u64>,
    pub birth_cursor: u64,
    // A cold canonical scan covers survivors through this cursor. Sequence
    // gaps in that cut can outlive pruned rows; subsequent ACKs cannot skip.
    scanned_through: u64,
    pub born: BTreeMap<u64, InputEvidenceKey>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum InputQueryError {
    #[error("Input query source was not prepared")]
    NeedsPreparation,
    #[error("Input query birth frontier is incomplete")]
    Incomplete,
    #[error("Input query requested frontier was not prepared")]
    FrontierNotPrepared,
}

impl InputQueryCoverage {
    pub(crate) fn from_canonical_scan(
        selection: &InputQuerySelection,
        cursor: u64,
        born: BTreeMap<u64, InputEvidenceKey>,
    ) -> Result<Self> {
        let coverage = Self {
            required_keys: selection.required_keys.clone(),
            birth_after: selection.birth_after,
            birth_cursor: cursor,
            scanned_through: cursor,
            born,
        };
        coverage.validate()?;
        Ok(coverage)
    }

    pub(crate) fn observation_keys(&self) -> impl Iterator<Item = &InputEvidenceKey> {
        self.required_keys.iter().chain(self.born.values())
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.scanned_through <= self.birth_cursor,
            InputQueryError::Incomplete
        );
        match self.birth_after {
            None => ensure!(self.born.is_empty(), InputQueryError::Incomplete),
            Some(after) => {
                ensure!(after <= self.birth_cursor, InputQueryError::Incomplete);
                let mut expected = self.scanned_through.max(after);
                for seq in self.born.keys() {
                    ensure!(
                        *seq > after && *seq <= self.birth_cursor,
                        InputQueryError::Incomplete
                    );
                    if *seq <= self.scanned_through {
                        continue;
                    }
                    expected = expected
                        .checked_add(1)
                        .context(InputQueryError::Incomplete)?;
                    ensure!(*seq == expected, InputQueryError::Incomplete);
                }
                ensure!(expected == self.birth_cursor, InputQueryError::Incomplete);
            }
        }
        Ok(())
    }

    pub(crate) fn validate_selection(&self, selection: &InputQuerySelection) -> Result<()> {
        self.validate()?;
        ensure!(
            selection.required_keys.iter().all(|key| {
                self.required_keys.contains(key) || self.born.values().any(|born| born == key)
            }),
            InputQueryError::NeedsPreparation
        );
        if let Some(after) = selection.birth_after {
            ensure!(
                after <= self.birth_cursor
                    && (after == self.birth_cursor
                        || self.birth_after.is_some_and(|base| base <= after)),
                InputQueryError::FrontierNotPrepared
            );
        }
        Ok(())
    }

    pub(crate) fn for_selection(&self, selection: &InputQuerySelection) -> Result<Self> {
        self.validate_selection(selection)?;
        let mut born = BTreeMap::new();
        if let Some(after) = selection.birth_after {
            for (seq, key) in self
                .born
                .range((std::ops::Bound::Excluded(after), std::ops::Bound::Unbounded))
            {
                born.insert(*seq, key.clone());
            }
        }
        Ok(Self {
            required_keys: selection.required_keys.clone(),
            birth_after: selection.birth_after,
            birth_cursor: self.birth_cursor,
            scanned_through: self.scanned_through,
            born,
        })
    }
}

/// Explicit preparation carries its caller's allocation ledger, not authority
/// to read any address outside the original body qualification contract.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct InputQueryRead {
    pub selection: InputQuerySelection,
    #[serde(skip)]
    pub ledger: InputEvidenceBudgetLedger,
}

/// Frozen owner metadata, not a body or mutation capability. It holds no domain
/// map and cannot discover a missing selection during a writer transaction.
#[derive(Debug)]
pub(crate) struct OriginalInputQuerySource {
    scope: InputEvidenceScope,
    base: Arc<InputQueryCoverage>,
    coverage: Arc<InputQueryCoverage>,
    ledger: InputEvidenceBudgetLedger,
    _roles: Option<super::super::input_query_roles::InputQueryRoles>,
}

impl OriginalInputQuerySource {
    pub(crate) fn validate_binding(
        &self,
        scope: &InputEvidenceScope,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<()> {
        ensure!(
            self.scope == *scope && self.ledger.same_ledger(ledger),
            "Input query source differs from original scope/ledger"
        );
        self.coverage.validate()
    }

    pub(crate) fn coverage(&self) -> &Arc<InputQueryCoverage> {
        &self.coverage
    }

    pub(crate) fn baseline(&self) -> &Arc<InputQueryCoverage> {
        &self.base
    }

    pub(crate) fn ledger(&self) -> &InputEvidenceBudgetLedger {
        &self.ledger
    }
}

/// A finite selected view, never a published Root or a full-history cache.
#[derive(Debug)]
pub(crate) struct CapturedBirthInputs {
    pub(crate) query: InputQueryCoverage,
    pub(crate) records: Vec<Arc<QualifiedInputEvidence>>,
    scope: InputEvidenceScope,
    ledger: InputEvidenceBudgetLedger,
}

impl CapturedBirthInputs {
    pub(crate) fn validate_binding(
        &self,
        scope: &InputEvidenceScope,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<()> {
        ensure!(
            self.scope == *scope && self.ledger.same_ledger(ledger),
            "Input birth capture differs from expected scope/ledger"
        );
        Ok(())
    }
}

impl ResidentInputEvidence {
    /// Product readers select qualified bodies from a complete birth interval.
    pub(crate) fn capture_birth_inputs(
        &self,
        selection: &InputQuerySelection,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<CapturedBirthInputs> {
        let accepted = self.query_coverage()?;
        accepted.validate_selection(selection)?;
        ensure!(
            selection.birth_after.is_some() && selection.required_keys.is_empty(),
            "Input birth reader requires an exact birth role"
        );
        ensure!(
            self.budget
                .as_ref()
                .is_some_and(|original| original.same_ledger(ledger)),
            "Input birth reader ledger differs"
        );
        let query = accepted.for_selection(selection)?;
        let count = query
            .born
            .values()
            .filter(|key| {
                matches!(
                    key.family,
                    InputEvidenceFamily::Message | InputEvidenceFamily::ToolExecution
                )
            })
            .count();
        let mut records = Vec::with_capacity(count);
        for key in query.born.values().filter(|key| {
            matches!(
                key.family,
                InputEvidenceFamily::Message | InputEvidenceFamily::ToolExecution
            )
        }) {
            if let Some(record) = self.domain.records().get(key) {
                ensure!(
                    record.locator.scope == *self.scope() && record.locator.key == *key,
                    "Input birth body locator differs"
                );
                records.push(record.clone());
            } else if !self.coverage().unavailable.contains(key) {
                return Err(InputEvidenceReadError::NeedsPreparation(key.clone()).into());
            }
        }
        Ok(CapturedBirthInputs {
            query,
            records,
            scope: self.scope().clone(),
            ledger: ledger.clone(),
        })
    }

    pub(crate) fn query_coverage(&self) -> Result<&InputQueryCoverage> {
        self.query
            .as_deref()
            .ok_or_else(|| InputQueryError::NeedsPreparation.into())
    }

    pub(crate) fn original_query_source_for_roles(
        &self,
        roles: super::super::input_query_roles::InputQueryRoles,
    ) -> Result<Option<OriginalInputQuerySource>> {
        roles.validate_binding(
            self.scope(),
            self.budget
                .as_ref()
                .context("Input query source has no ledger")?,
        )?;
        let Some(mut source) = self.original_query_source()? else {
            ensure!(
                roles.selection == InputQuerySelection::default(),
                InputQueryError::NeedsPreparation
            );
            return Ok(None);
        };
        source.coverage = Arc::new(source.base.for_selection(&roles.selection)?);
        source._roles = Some(roles);
        Ok(Some(source))
    }

    pub(crate) fn original_query_source(&self) -> Result<Option<OriginalInputQuerySource>> {
        let Some(coverage) = &self.query else {
            return Ok(None);
        };
        let ledger = self
            .budget
            .as_ref()
            .context("Input query source has no ledger")?;
        let source = OriginalInputQuerySource {
            scope: self.scope().clone(),
            base: coverage.clone(),
            coverage: coverage.clone(),
            ledger: ledger.clone(),
            _roles: None,
        };
        source.validate_binding(self.scope(), ledger)?;
        Ok(Some(source))
    }
}
