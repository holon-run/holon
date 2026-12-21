use super::*;
use crate::types::{SkillActivationSource, SkillActivationState, SkillRootSourceKind};
use std::time::Duration;
use tempfile::tempdir;

fn collect_discovered_roots_from_registrations(
    roots: &[SkillRootRegistration],
) -> Result<Vec<crate::types::SkillRootView>> {
    package::test_support::collect_discovered_roots_from_registrations(&RuntimePackageIo, roots)
}

fn retain_active_skills_for_catalog(
    catalog: &[SkillCatalogEntry],
    active: &[ActiveSkillRecord],
) -> Result<Vec<ActiveSkillRecord>> {
    package::test_support::retain_active_skills_for_catalog(&RuntimePackageIo, catalog, active)
}

#[test]
fn archive_fetch_classification_does_not_guess_from_io_or_error_text() {
    for error in [
        anyhow::anyhow!("connection timed out"),
        anyhow::anyhow!("GitHub archive exceeds the compressed size limit"),
        anyhow::anyhow!("selected archive directory contains unsupported entries"),
        anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
        anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::TimedOut)),
    ] {
        let context = RemoteSkillArchiveFetchFailed::new("owner/repo", &error);
        assert!(!context.retryable());
        let wrapped = error.context(context);
        assert!(wrapped
            .downcast_ref::<RemoteSkillArchiveFetchFailed>()
            .is_some());
        assert!(!crate::runtime_error::describe_runtime_error(&wrapped).retryable);
    }
}

#[test]
fn archive_fetch_typed_timeout_preserves_retryable_source() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(25))
        .build()
        .unwrap();
    // A listening socket with no response times out locally, without DNS or external I/O.
    let source = client.get(url).send().unwrap_err();
    assert!(source.is_timeout());
    let source = anyhow::Error::new(source);
    let context = RemoteSkillArchiveFetchFailed::new("owner/repo", &source);
    assert!(context.retryable());
    let error = source.context(context);
    assert!(error.downcast_ref::<reqwest::Error>().unwrap().is_timeout());
    let descriptor = crate::runtime_error::describe_runtime_error(&error);
    assert_eq!(descriptor.code, "remote_skill_archive_fetch_failed");
    assert!(descriptor.retryable);
    assert!(descriptor.recovery_hint.unwrap().contains("network"));
}

#[test]
fn catalog_runtime_view_projects_roots_and_active_skills() -> Result<()> {
    let home = tempdir()?;
    let roots = vec![skill_root_registration(
        SkillRootSourceKind::AgentHome,
        Some("default".into()),
        home.path().to_path_buf(),
    )];
    let catalog = vec![SkillCatalogEntry {
        skill_id: "visible".into(),
        root_id: "root".into(),
        skill_dir: "demo".into(),
        name: "canonical".into(),
        description: "description".into(),
        path: home.path().join("SKILL.md"),
        scope: SkillScope::Agent,
    }];
    let active = vec![ActiveSkillRecord {
        skill_id: "visible".into(),
        name: "stale".repeat(8192),
        path: home.path().join("stale"),
        scope: SkillScope::Workspace,
        agent_id: "default".into(),
        activation_source: SkillActivationSource::Explicit,
        activation_state: SkillActivationState::SessionActive,
        activated_at_turn: 7,
    }];
    let output = collect_discovered_roots_from_registrations(&roots)?;
    assert_eq!(output.len(), 1);
    assert_eq!(output[0].path, roots[0].root_path);
    let output = retain_active_skills_for_catalog(&catalog, &active)?;
    assert_eq!(output.len(), 1);
    assert_eq!(output[0].name, catalog[0].name);
    assert_eq!(output[0].path, catalog[0].path);
    assert_eq!(output[0].scope, SkillScope::Agent);
    assert_eq!(output[0].activated_at_turn, 7);
    let view = skills_runtime_view_from_catalog(
        EffectiveSkillCatalog {
            entries: catalog,
            catalog_only_roots: Vec::new(),
        },
        &roots,
        &active,
    )?;
    assert!(std::sync::Arc::ptr_eq(
        &view.discoverable_skills,
        &view.attached_skills,
    ));
    let wire = serde_json::to_value(view)?;
    assert!(wire["discoverable_skills"].is_array());
    assert_eq!(wire["discoverable_skills"], wire["attached_skills"]);
    Ok(())
}
