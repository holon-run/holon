use super::*;
use crate::types::AgentTemplateSourceKind;
use holon_agent_templates::templates::test_support::{self, EnvGuard};
use std::{fs, thread, time::Duration};
use tempfile::tempdir;

mod archive_tests;

const TEMPLATE_AGENTS_FILENAME: &str = "AGENTS.md";
const TEMPLATE_MANIFEST_FILENAME: &str = "template.toml";
const TEMPLATE_SKILLS_FILENAME: &str = "skills.toml";

fn parse_skill_refs(path: PathBuf) -> Result<impl std::fmt::Debug> {
    test_support::parse_skill_refs(TEMPLATES, path)
}

fn templates_root_for_home(home: &Path) -> PathBuf {
    package::templates_root_for_home(home)
}

fn builtin_template_catalog_entry(template: &BuiltinTemplate) -> AgentTemplateCatalogEntry {
    test_support::builtin_template_catalog_entry(TEMPLATES, template)
}

#[test]
fn template_parse_catalog_keeps_all_metadata_and_skills() {
    let home = tempdir().unwrap();
    let agent_home = tempdir().unwrap();
    for index in 0..17 {
        let root = templates_root_for_home(home.path()).join(format!("template-{index}"));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join(TEMPLATE_AGENTS_FILENAME),
            "# Test\n\nCatalog summary.",
        )
        .unwrap();
        fs::write(root.join(TEMPLATE_MANIFEST_FILENAME), format!(
                "schema='1'\nid='template-{index}'\nname='Template {index}'\nsummary='Description {index}'\n"
            )).unwrap();
        let mut skills = (0..6)
            .map(|skill| {
                format!(
                    "[[skills]]\nkind='github'\nrepo='owner/repo'\npath='skills/skill-{skill}'\n"
                )
            })
            .collect::<String>();
        if index == 16 {
            skills.push('#');
            skills.extend(std::iter::repeat_n('a', 1138 - skills.len()));
        }
        fs::write(root.join(TEMPLATE_SKILLS_FILENAME), skills).unwrap();
    }
    let catalog = discover_agent_templates_catalog(Some(home.path()), agent_home.path());
    assert_eq!(catalog.len(), 17);
    for entry in &catalog {
        assert_eq!(entry.included_skills.len(), 6);
        assert!(entry.description.starts_with("Description "));
    }
}

#[test]
fn effective_remote_sources_include_official_source_by_default() {
    let config = AgentTemplatesConfigFile::default();

    let sources = effective_agent_template_remote_sources(&config);

    let official = sources
        .get(OFFICIAL_AGENT_TEMPLATE_REMOTE_SOURCE_ID)
        .expect("official remote source should be registered by default");
    assert_eq!(official.url, OFFICIAL_AGENT_TEMPLATE_REMOTE_SOURCE_URL);
    assert!(official.enabled());
}

#[test]
fn effective_remote_sources_preserve_explicit_official_override() {
    let mut config = AgentTemplatesConfigFile::default();
    config.remote_sources.insert(
        OFFICIAL_AGENT_TEMPLATE_REMOTE_SOURCE_ID.to_string(),
        AgentTemplateRemoteSourceConfigFile {
            url: "https://github.com/example/custom".into(),
            git_ref: Some("dev".into()),
            enabled: Some(false),
            credential_profile: None,
        },
    );

    let sources = effective_agent_template_remote_sources(&config);

    let official = sources
        .get(OFFICIAL_AGENT_TEMPLATE_REMOTE_SOURCE_ID)
        .expect("explicit official remote source should be preserved");
    assert_eq!(official.url, "https://github.com/example/custom");
    assert_eq!(official.git_ref.as_deref(), Some("dev"));
    assert!(!official.enabled());
}

#[test]
fn catalog_entry_has_name_and_schema_from_template_toml() {
    let entry = builtin_template_catalog_entry(
        BUILTIN_TEMPLATES
            .iter()
            .find(|t| t.template_id == "holon-default")
            .unwrap(),
    );
    assert_eq!(entry.name, "Holon Default Agent");
    assert_eq!(
        entry.schema_version.as_deref(),
        Some("holon.agent_template.v1")
    );
    assert!(!entry.description.is_empty());
}

#[test]
fn resolve_agent_template_detail_builtin() {
    let entry = builtin_template_catalog_entry(
        BUILTIN_TEMPLATES
            .iter()
            .find(|template| template.template_id == DEFAULT_AGENT_TEMPLATE_ID)
            .unwrap(),
    );
    let detail = resolve_agent_template_detail(&entry).unwrap();
    assert_eq!(detail.template_id, "holon-default");
    assert_eq!(detail.source, AgentTemplateSourceKind::Builtin);
    assert!(!detail.agents_md.is_empty());
    assert!(detail.skills.is_empty());
    assert_eq!(detail.name, "Holon Default Agent");
    assert_eq!(
        detail.schema_version.as_deref(),
        Some("holon.agent_template.v1")
    );
}

#[tokio::test]
async fn remote_source_needs_sync_when_never_synced_but_not_after_recent_success() {
    let _lock = crate::test_env::lock_env();
    let home = tempdir().unwrap();
    let db = RuntimeDb::open_and_migrate(
        home.path().join("runtime.sqlite"),
        home.path().join("runtime.sqlite.lock"),
    )
    .unwrap();
    let source_id = "official";
    let config = AgentTemplateRemoteSourceConfigFile {
        url: "https://github.com/owner/repo".into(),
        git_ref: Some("main".into()),
        enabled: Some(true),
        credential_profile: None,
    };

    assert!(
        agent_template_remote_source_needs_sync(&db, source_id, chrono::Duration::hours(24))
            .unwrap()
    );

    let status = AgentTemplateRemoteSourceStatus {
        source_id: source_id.into(),
        kind: "github".into(),
        url: config.url.clone(),
        requested_ref: config.git_ref.clone(),
        enabled: config.enabled(),
        status: AgentTemplateRemoteSourceSyncStatus::Synced,
        last_synced_at: Some(Utc::now()),
        resolved_ref: Some("main".into()),
        resolved_revision: Some("abc123".into()),
        error: None,
    };
    upsert_remote_source_sync(&db, &status, &[], &[]).unwrap();

    assert!(
        !agent_template_remote_source_needs_sync(&db, source_id, chrono::Duration::hours(24))
            .unwrap()
    );
}

const REMOTE_SOURCE_READER_HANG_GUARD_BUDGET: Duration = Duration::from_secs(60);
const REMOTE_SOURCE_READER_SATURATION_BUDGET: Duration = Duration::from_millis(100);

fn remote_source_reader_fixture(
    checkout_budget: Duration,
) -> Result<(
    tempfile::TempDir,
    RuntimeDb,
    AgentTemplateRemoteSourceConfigFile,
)> {
    let home = tempdir()?;
    let mut db = RuntimeDb::open_and_migrate(
        home.path().join("runtime.sqlite"),
        home.path().join("runtime.sqlite.lock"),
    )?;
    db.configure_reader_pool_for_tests(1, checkout_budget)?;
    let config = AgentTemplateRemoteSourceConfigFile {
        url: "https://github.com/owner/repo".into(),
        git_ref: Some("main".into()),
        enabled: Some(true),
        credential_profile: None,
    };
    let status = AgentTemplateRemoteSourceStatus {
        source_id: "official".into(),
        kind: "github".into(),
        url: config.url.clone(),
        requested_ref: config.git_ref.clone(),
        enabled: true,
        status: AgentTemplateRemoteSourceSyncStatus::Synced,
        last_synced_at: Some(Utc::now()),
        resolved_ref: Some("main".into()),
        resolved_revision: Some("abc123".into()),
        error: None,
    };
    let catalog = [AgentTemplateCatalogEntry {
        catalog_id: "remote:official:worker".into(),
        template: "remote:official:worker".into(),
        template_id: "worker".into(),
        source: AgentTemplateSourceKind::Remote,
        path: None,
        name: "Worker".into(),
        schema_version: None,
        description: String::new(),
        included_skills: Vec::new(),
        source_id: Some("official".into()),
        resolved_ref: Some("main".into()),
        resolved_revision: Some("abc123".into()),
        source_url: None,
    }];
    upsert_remote_source_sync(&db, &status, &catalog, &[])?;
    Ok((home, db, config))
}

fn remote_source_stored_payload(db: &RuntimeDb) -> Result<(String, String, String, i64)> {
    db.with_read(|connection| {
        Ok(connection.query_row(
            "SELECT status, catalog_json, diagnostics_json, retry_count \
                 FROM agent_template_remote_source_syncs WHERE source_id = 'official'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?)
    })
}

#[test]
fn remote_source_readers_reuse_capacity_one_and_release_before_failure_write() -> Result<()> {
    // This case verifies capacity-1 reuse and lease release rather than checkout
    // latency, so the checkout budget only acts as a hang guard.
    let (_home, db, config) = remote_source_reader_fixture(REMOTE_SOURCE_READER_HANG_GUARD_BUDGET)?;
    let sources = BTreeMap::from([("official".into(), config.clone())]);
    let catalog = load_remote_source_row(&db, "official")?.unwrap().catalog;
    assert!(!catalog.is_empty());
    for _ in 0..3 {
        assert_eq!(
            load_remote_template_catalog_snapshot(&db, &sources)?
                .sources
                .len(),
            1
        );
        assert!(!agent_template_remote_source_needs_sync(
            &db,
            "official",
            chrono::Duration::hours(24),
        )?);
        record_agent_template_remote_source_sync_failure(
            &db,
            "official",
            &config,
            "temporary failure",
        )?;
        assert_eq!(
            load_remote_source_row(&db, "official")?.unwrap().catalog,
            catalog
        );
    }
    record_agent_template_remote_source_sync_failure(&db, "missing", &config, "first failure")?;
    assert!(load_remote_source_row(&db, "missing")?
        .unwrap()
        .catalog
        .is_empty());
    assert_eq!(db.reader_pool_stats_for_tests().connections_opened, 1);
    Ok(())
}

#[test]
fn remote_source_reader_saturation_propagates_without_overwriting_catalog() -> Result<()> {
    let (_home, db, config) = remote_source_reader_fixture(REMOTE_SOURCE_READER_SATURATION_BUDGET)?;
    let sources = BTreeMap::from([("official".into(), config.clone())]);
    let before = remote_source_stored_payload(&db)?;
    let worker_db = db.clone();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        worker_db.with_read(|_| {
            started_tx.send(())?;
            release_rx.recv_timeout(Duration::from_secs(10))?;
            Ok(())
        })
    });
    started_rx.recv_timeout(Duration::from_secs(5))?;
    let reads = [
        (
            "snapshot",
            load_remote_template_catalog_snapshot(&db, &sources).map(drop),
        ),
        (
            "empty snapshot",
            load_remote_template_catalog_snapshot(&db, &BTreeMap::new()).map(drop),
        ),
        (
            "needs sync",
            agent_template_remote_source_needs_sync(&db, "official", chrono::Duration::hours(24))
                .map(drop),
        ),
        (
            "failure recorder",
            record_agent_template_remote_source_sync_failure(&db, "official", &config, "failed")
                .map(drop),
        ),
    ];
    release_tx.send(())?;
    worker.join().expect("reader thread panicked")?;
    for (name, result) in reads {
        let error = result.expect_err(name);
        assert!(
            error
                .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
                .is_some(),
            "{name}: {error:#}",
        );
    }
    assert_eq!(remote_source_stored_payload(&db)?, before);
    assert_eq!(db.reader_pool_stats_for_tests().connections_opened, 1);
    Ok(())
}

#[test]
fn remote_source_decode_failure_does_not_overwrite_catalog() -> Result<()> {
    // This case verifies decode-failure preservation rather than checkout latency,
    // so the checkout budget only acts as a hang guard.
    let (_home, db, config) = remote_source_reader_fixture(REMOTE_SOURCE_READER_HANG_GUARD_BUDGET)?;
    db.transaction(|tx| {
        tx.execute(
            "UPDATE agent_template_remote_source_syncs SET diagnostics_json = 'invalid json' \
                 WHERE source_id = 'official'",
            [],
        )?;
        Ok(())
    })?;
    let before = remote_source_stored_payload(&db)?;
    let error =
        record_agent_template_remote_source_sync_failure(&db, "official", &config, "failed")
            .expect_err("a decode failure must not replace a stored catalog with an empty one");
    assert!(
        format!("{error:#}").contains("failed to decode remote template diagnostics_json"),
        "{error:#}",
    );
    assert_eq!(remote_source_stored_payload(&db)?, before);
    assert_eq!(db.reader_pool_stats_for_tests().connections_opened, 1);
    Ok(())
}

#[tokio::test]
async fn failed_remote_source_sync_is_deferred_until_retry_deadline() {
    let _lock = crate::test_env::lock_env();
    let home = tempdir().unwrap();
    let db = RuntimeDb::open_and_migrate(
        home.path().join("runtime.sqlite"),
        home.path().join("runtime.sqlite.lock"),
    )
    .unwrap();
    let status = AgentTemplateRemoteSourceStatus {
        source_id: "official".into(),
        kind: "github".into(),
        url: "https://github.com/owner/repo".into(),
        requested_ref: Some("main".into()),
        enabled: true,
        status: AgentTemplateRemoteSourceSyncStatus::Failed,
        last_synced_at: Some(Utc::now()),
        resolved_ref: None,
        resolved_revision: None,
        error: Some(
            "GitHub archive request failed (HTTP 429; retry after 2099-01-01T00:00:00+00:00)"
                .into(),
        ),
    };
    upsert_remote_source_sync(&db, &status, &[], &[]).unwrap();

    let retry_at: String = db
        .connection()
        .unwrap()
        .query_row(
            "SELECT next_retry_at FROM agent_template_remote_source_syncs \
                 WHERE source_id = 'official'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(retry_at.starts_with("2099-01-01T00:00:00"));
    assert!(
        !agent_template_remote_source_needs_sync(&db, "official", chrono::Duration::hours(24))
            .unwrap()
    );
}

#[tokio::test]
async fn provenance_blank_template_records_blank_source() {
    let _lock = crate::test_env::lock_env();
    let home = tempdir().unwrap();
    let _guard = EnvGuard::set("HOME", home.path().display().to_string());
    seed_builtin_templates().unwrap();

    let agent_home = home.path().join("agent-builtin");
    let provenance = initialize_agent_home_without_template(&agent_home)
        .await
        .unwrap();

    assert!(provenance.selector.is_none());
    assert!(matches!(provenance.source, TemplateProvenanceSource::Blank));
    assert!(provenance.schema_version.is_none());
}
