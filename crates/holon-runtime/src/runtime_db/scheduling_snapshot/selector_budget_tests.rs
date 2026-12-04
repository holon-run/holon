use super::super::{
    selector_sql::{borrowed_fragment, format_selector},
    tests::{ledger, request, scope},
};
use super::*;
use crate::diagnostics::resource_io::ResourceReadMaterial;
use std::{cell::Cell, fmt};

#[test]
fn empty_accepted_history_keeps_complete_coverage_and_last_material_holder() -> Result<()> {
    let (_home, db) = super::super::tests::legacy(true, |_| Ok(()))?;
    let ledger = ledger()?;
    let scope = scope();
    let request = request();
    let snapshot =
        Arc::new(db.transaction(|tx| {
            prepare_scheduling_domain_snapshot_tx(tx, &scope, &request, &ledger)
        })?);
    let SchedulingBootstrapSnapshot::Current(current) = snapshot.as_ref() else {
        anyhow::bail!("live scope must retain complete empty Scheduling coverage");
    };
    assert_eq!(current.resident.coverage().history.len(), 3);
    for history in current.resident.coverage().history.values() {
        assert!(history.is_exhaustive);
        assert!(history.keys.is_empty());
        assert!(history.loaded_keys.is_empty());
    }
    let held = Arc::clone(&snapshot);
    drop(snapshot);
    assert!(ledger.report()?.observed_bytes > 0);
    drop(held);
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn selector_counting_rejects_before_owning_format_and_keeps_last_guard() -> Result<()> {
    struct Probe<'a> {
        text: &'a str,
        calls: &'a Cell<usize>,
    }
    impl fmt::Display for Probe<'_> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            self.calls.set(self.calls.get() + 1);
            f.write_str(self.text)
        }
    }
    let scope = scope();
    let request = request();
    let ledger = ledger()?;
    let header = ResourceReadMaterial::new(&ledger, &scope)?.finish()?;
    let text = "é'".repeat(1024);
    let cost = (text.len() + std::mem::size_of::<String>() + scope.agent_id.len() + 128) as u64 * 8;
    for bytes_bound in [false, true] {
        let phase = ResourceReadMaterial::with_test_limits(
            &ledger,
            &scope,
            if bytes_bound {
                header.0 + cost * 2 - 1
            } else {
                1024 * 1024
            },
            if bytes_bound { 4096 } else { header.1 + 15 },
        )?;
        let weak = Arc::downgrade(&phase.guard()?);
        let mut material = Material::new(&scope, &request, &ledger);
        let calls = Cell::new(0);
        let probe = Probe {
            text: &text,
            calls: &calls,
        };
        let fragment = borrowed_fragment(|f| write!(f, "{probe}"));
        let composed = borrowed_fragment(|f| write!(f, "{fragment}"));
        assert_eq!(
            calls.get(),
            0,
            "borrowed composition does not format or allocate"
        );
        assert_eq!(phase.finish()?, header);
        {
            let _entry = phase.enter();
            assert_eq!(
                format_selector(&mut material, format_args!("{composed}"))?,
                text
            );
            assert_eq!(calls.get(), 2);
            assert_eq!(phase.finish()?, (header.0 + cost, header.1 + 8));
            let error = format_selector(&mut material, format_args!("{composed}")).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("ResourceExhausted: context resource read material"),
                "{error:#}"
            );
            assert_eq!(
                calls.get(),
                3,
                "rejection must never enter owning formatting"
            );
        }
        assert!(phase.finish().is_err());
        let holders = material.guards.clone();
        drop(material);
        drop(phase);
        assert!(weak.upgrade().is_some());
        drop(holders);
        assert!(weak.upgrade().is_none());
        assert_eq!(ledger.report()?.observed_bytes, 0);
    }
    let calls = Cell::new(0);
    let probe = Probe {
        text: &text,
        calls: &calls,
    };
    let mut small = request.clone();
    small.byte_limit = 1;
    let mut material = Material::new(&scope, &small, &ledger);
    assert_eq!(
        format_selector(&mut material, format_args!("{probe}"))?,
        text
    );
    assert_eq!(calls.get(), 2);
    assert!(ledger.report()?.observed_bytes > 0);
    drop(material);
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn loader_live_and_history_selectors_reject_before_sql_prepare() -> Result<()> {
    let scope = scope();
    let request = request();
    let ledger = ledger()?;
    let mut connection = Connection::open_in_memory()?;
    let tx = connection.transaction()?;
    {
        for bytes_bound in [false, true] {
            let header = ResourceReadMaterial::new(&ledger, &scope)?.finish()?;
            let phase = ResourceReadMaterial::with_test_limits(
                &ledger,
                &scope,
                if bytes_bound {
                    header.0
                } else {
                    16 * 1024 * 1024
                },
                if bytes_bound { 4096 } else { header.1 },
            )?;
            let mut material = Material::new(&scope, &request, &ledger);
            let error = {
                let _entry = phase.enter();
                ids(
                    &tx,
                    &scope,
                    SchedulingFamily::Timer,
                    IdWindow::Live,
                    None,
                    &mut material,
                )
                .unwrap_err()
            };
            assert!(
                error
                    .to_string()
                    .contains("ResourceExhausted: context resource read material"),
                "{error:#}"
            );
            assert!(phase.finish().is_err());
            drop(material);
            drop(phase);
            assert_eq!(ledger.report()?.observed_bytes, 0);
        }
        // Identical selectors with sufficient original budget reach SQLite;
        // missing tables prove no SQL work can mask the low-budget refusal.
        let phase =
            ResourceReadMaterial::with_test_limits(&ledger, &scope, 16 * 1024 * 1024, 4096)?;
        let mut material = Material::new(&scope, &request, &ledger);
        let error = {
            let _entry = phase.enter();
            ids(
                &tx,
                &scope,
                SchedulingFamily::Timer,
                IdWindow::Live,
                None,
                &mut material,
            )
            .unwrap_err()
        };
        assert!(error.to_string().contains("no such table"), "{error:#}");
        phase.finish()?;
        drop(material);
        drop(phase);
        assert_eq!(ledger.report()?.observed_bytes, 0);
    }
    Ok(())
}
