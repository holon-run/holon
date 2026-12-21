use std::{
    collections::BTreeMap,
    env,
    path::{Path, PathBuf},
};

use crate::{
    agent_package_io::RuntimePackageIo,
    config::{
        credential_store_path, load_credential_store_at, AgentTemplateRemoteSourceConfigFile,
        AgentTemplatesConfigFile, CredentialKind,
    },
    runtime_db::RuntimeDb,
    types::{AgentTemplateCatalogEntry, AgentTemplateDetail},
};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use holon_agent_templates::templates::{
    self as package, BuiltinSkill, BuiltinSkillFile, BuiltinTemplate, TemplateEnvironment,
};
use holon_github::archive::DEFAULT_ARCHIVE_BASE;
use rusqlite::{params, OptionalExtension};

pub use package::{
    agent_memory_operator_path, agent_memory_self_path, ensure_agent_home_layout,
    materialize_local_skill_ref, recover_template_staging, remove_materialized_skill_destination,
    remove_user_template, seed_builtin_templates, seed_builtin_templates_for_home,
    template_provenance_path, template_staging_path, user_home_dir, validate_github_template_url,
    AgentTemplateCatalogDiagnostic, AgentTemplateRemoteSourceStatus,
    AgentTemplateRemoteSourceSyncStatus, TemplateProvenanceRecord, TemplateProvenanceSource,
    DEFAULT_AGENT_TEMPLATE_ID, GITHUB_SOLVE_AGENT_TEMPLATE_ID,
    OFFICIAL_AGENT_TEMPLATE_REMOTE_SOURCE_ID, OFFICIAL_AGENT_TEMPLATE_REMOTE_SOURCE_URL,
    REQUIRED_AGENT_HOME_GUIDANCE,
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct AgentTemplateRemoteCatalogSnapshot {
    pub catalog: Vec<AgentTemplateCatalogEntry>,
    pub sources: Vec<AgentTemplateRemoteSourceStatus>,
    pub diagnostics: Vec<AgentTemplateCatalogDiagnostic>,
}

const DEFAULT_BUILTIN_TEMPLATE: BuiltinTemplate = BuiltinTemplate {
    template_id: "holon-default",
    agents_md: include_str!("../../../builtin_templates/holon-default/AGENTS.md"),
    template_toml: include_str!("../../../builtin_templates/holon-default/template.toml"),
    skill_names: &[],
};
const BUILTIN_TEMPLATES: &[BuiltinTemplate] = &[DEFAULT_BUILTIN_TEMPLATE];

const BUILTIN_SKILLS: &[BuiltinSkill] = &[
    BuiltinSkill {
        name: "ghx",
        skill_md: include_str!("../../../skills/ghx/SKILL.md"),
        files: &[],
    },
    BuiltinSkill {
        name: "github-issue-solve",
        skill_md: include_str!("../../../skills/github-issue-solve/SKILL.md"),
        files: &[BuiltinSkillFile {
            path: "references/issue-solve-workflow.md",
            content: include_str!(
                "../../../skills/github-issue-solve/references/issue-solve-workflow.md"
            ),
        }],
    },
    BuiltinSkill {
        name: "github-pr-fix",
        skill_md: include_str!("../../../skills/github-pr-fix/SKILL.md"),
        files: &[
            BuiltinSkillFile {
                path: "references/diagnostics.md",
                content: include_str!("../../../skills/github-pr-fix/references/diagnostics.md"),
            },
            BuiltinSkillFile {
                path: "references/pr-fix-workflow.md",
                content: include_str!(
                    "../../../skills/github-pr-fix/references/pr-fix-workflow.md"
                ),
            },
        ],
    },
    BuiltinSkill {
        name: "github-review",
        skill_md: include_str!("../../../skills/github-review/SKILL.md"),
        files: &[],
    },
];

const TEMPLATES: TemplateEnvironment = TemplateEnvironment::new(
    &RuntimePackageIo,
    BUILTIN_TEMPLATES,
    BUILTIN_SKILLS,
    github_template_archive_base,
);

fn github_template_archive_base() -> String {
    if cfg!(any(test, feature = "http-test-support")) {
        env::var("HOLON_TEMPLATE_GITHUB_API_BASE")
            .unwrap_or_else(|_| DEFAULT_ARCHIVE_BASE.to_string())
    } else {
        DEFAULT_ARCHIVE_BASE.to_string()
    }
}

pub fn effective_agent_template_remote_sources(
    config: &AgentTemplatesConfigFile,
) -> BTreeMap<String, AgentTemplateRemoteSourceConfigFile> {
    let mut sources = config.remote_sources.clone();
    sources
        .entry(OFFICIAL_AGENT_TEMPLATE_REMOTE_SOURCE_ID.to_string())
        .or_insert_with(|| AgentTemplateRemoteSourceConfigFile {
            url: OFFICIAL_AGENT_TEMPLATE_REMOTE_SOURCE_URL.to_string(),
            git_ref: None,
            enabled: Some(true),
            credential_profile: None,
        });
    sources
}

pub fn load_remote_template_catalog_snapshot(
    db: &RuntimeDb,
    configured_sources: &BTreeMap<String, AgentTemplateRemoteSourceConfigFile>,
) -> Result<AgentTemplateRemoteCatalogSnapshot> {
    let rows = db.with_read(|connection| {
        configured_sources
            .keys()
            .map(|source_id| load_remote_source_stored_row(connection, source_id))
            .collect::<Result<Vec<_>>>()
    })?;
    let catalog = Vec::new();
    let mut sources = Vec::new();
    let mut diagnostics = Vec::new();

    for ((source_id, config), row) in configured_sources.iter().zip(rows) {
        let enabled = config.enabled();
        let Some(row) = row.map(RemoteSourceStoredRow::decode).transpose()? else {
            let status = if enabled {
                AgentTemplateRemoteSourceSyncStatus::NotSynced
            } else {
                AgentTemplateRemoteSourceSyncStatus::Disabled
            };
            sources.push(AgentTemplateRemoteSourceStatus {
                source_id: source_id.clone(),
                kind: "github".into(),
                url: config.url.clone(),
                requested_ref: config.git_ref.clone(),
                enabled,
                status,
                last_synced_at: None,
                resolved_ref: None,
                resolved_revision: None,
                error: None,
            });
            continue;
        };
        diagnostics.extend(row.diagnostics.iter().cloned());
        let mut status = row.status;
        if !enabled {
            status = AgentTemplateRemoteSourceSyncStatus::Disabled;
        }
        sources.push(AgentTemplateRemoteSourceStatus {
            source_id: source_id.clone(),
            kind: row.kind,
            url: config.url.clone(),
            requested_ref: config.git_ref.clone(),
            enabled,
            status,
            last_synced_at: row.last_synced_at,
            resolved_ref: row.resolved_ref,
            resolved_revision: row.resolved_revision,
            error: row.error,
        });
    }

    Ok(AgentTemplateRemoteCatalogSnapshot {
        catalog,
        sources,
        diagnostics,
    })
}

pub fn agent_template_remote_source_needs_sync(
    db: &RuntimeDb,
    source_id: &str,
    stale_after: chrono::Duration,
) -> Result<bool> {
    let Some(row) = load_remote_source_row(db, source_id)? else {
        return Ok(true);
    };
    if row.status != AgentTemplateRemoteSourceSyncStatus::Synced {
        if row
            .next_retry_at
            .is_some_and(|next_retry_at| next_retry_at > Utc::now())
        {
            return Ok(false);
        }
        return Ok(true);
    }
    let Some(last_synced_at) = row.last_synced_at else {
        return Ok(row
            .next_retry_at
            .is_none_or(|next_retry_at| next_retry_at <= Utc::now()));
    };
    if row
        .next_retry_at
        .is_some_and(|next_retry_at| next_retry_at > Utc::now())
    {
        return Ok(false);
    }
    Ok(Utc::now().signed_duration_since(last_synced_at) >= stale_after)
}

#[derive(Debug)]
struct RemoteSourceDbRow {
    kind: String,
    status: AgentTemplateRemoteSourceSyncStatus,
    last_synced_at: Option<DateTime<Utc>>,
    resolved_ref: Option<String>,
    resolved_revision: Option<String>,
    catalog: Vec<AgentTemplateCatalogEntry>,
    diagnostics: Vec<AgentTemplateCatalogDiagnostic>,
    error: Option<String>,
    next_retry_at: Option<DateTime<Utc>>,
}

fn load_remote_source_row(db: &RuntimeDb, source_id: &str) -> Result<Option<RemoteSourceDbRow>> {
    db.with_read(|connection| load_remote_source_stored_row(connection, source_id))?
        .map(RemoteSourceStoredRow::decode)
        .transpose()
}

struct RemoteSourceStoredRow {
    kind: String,
    status: String,
    last_synced_at: Option<String>,
    resolved_ref: Option<String>,
    resolved_revision: Option<String>,
    catalog_json: String,
    diagnostics_json: String,
    error: Option<String>,
    next_retry_at: Option<String>,
}

impl RemoteSourceStoredRow {
    fn decode(self) -> Result<RemoteSourceDbRow> {
        Ok(RemoteSourceDbRow {
            kind: self.kind,
            status: parse_remote_source_sync_status(&self.status),
            last_synced_at: self
                .last_synced_at
                .map(|value| value.parse())
                .transpose()
                .context("failed to parse remote source last_synced_at")?,
            resolved_ref: self.resolved_ref,
            resolved_revision: self.resolved_revision,
            catalog: serde_json::from_str(&self.catalog_json)
                .context("failed to decode remote template catalog_json")?,
            diagnostics: serde_json::from_str(&self.diagnostics_json)
                .context("failed to decode remote template diagnostics_json")?,
            error: self.error,
            next_retry_at: self
                .next_retry_at
                .map(|value| value.parse())
                .transpose()
                .context("failed to parse remote source next_retry_at")?,
        })
    }
}

fn load_remote_source_stored_row(
    connection: &rusqlite::Connection,
    source_id: &str,
) -> Result<Option<RemoteSourceStoredRow>> {
    Ok(connection
        .query_row(
            "SELECT kind, status, last_synced_at, resolved_ref, resolved_revision, catalog_json, diagnostics_json, error, next_retry_at \
             FROM agent_template_remote_source_syncs WHERE source_id = ?1",
            [source_id],
            |row| {
                let status: String = row.get(1)?;
                let last_synced_at: Option<String> = row.get(2)?;
                let catalog_json: String = row.get(5)?;
                let diagnostics_json: String = row.get(6)?;
                Ok(RemoteSourceStoredRow {
                    kind: row.get::<_, String>(0)?,
                    status,
                    last_synced_at,
                    resolved_ref: row.get::<_, Option<String>>(3)?,
                    resolved_revision: row.get::<_, Option<String>>(4)?,
                    catalog_json,
                    diagnostics_json,
                    error: row.get::<_, Option<String>>(7)?,
                    next_retry_at: row.get::<_, Option<String>>(8)?,
                })
            },
        )
        .optional()?)
}

fn parse_remote_source_sync_status(value: &str) -> AgentTemplateRemoteSourceSyncStatus {
    match value {
        "synced" => AgentTemplateRemoteSourceSyncStatus::Synced,
        "partially_failed" => AgentTemplateRemoteSourceSyncStatus::PartiallyFailed,
        "failed" => AgentTemplateRemoteSourceSyncStatus::Failed,
        "disabled" => AgentTemplateRemoteSourceSyncStatus::Disabled,
        _ => AgentTemplateRemoteSourceSyncStatus::NotSynced,
    }
}

fn remote_source_sync_status_label(status: &AgentTemplateRemoteSourceSyncStatus) -> &'static str {
    match status {
        AgentTemplateRemoteSourceSyncStatus::NotSynced => "not_synced",
        AgentTemplateRemoteSourceSyncStatus::Synced => "synced",
        AgentTemplateRemoteSourceSyncStatus::PartiallyFailed => "partially_failed",
        AgentTemplateRemoteSourceSyncStatus::Failed => "failed",
        AgentTemplateRemoteSourceSyncStatus::Disabled => "disabled",
    }
}

pub async fn sync_agent_template_remote_source(
    db: &RuntimeDb,
    user_home: &Path,
    source_id: &str,
    config: &AgentTemplateRemoteSourceConfigFile,
) -> Result<AgentTemplateRemoteSourceStatus> {
    if !config.enabled() {
        let status = AgentTemplateRemoteSourceStatus {
            source_id: source_id.to_string(),
            kind: "github".into(),
            url: config.url.clone(),
            requested_ref: config.git_ref.clone(),
            enabled: false,
            status: AgentTemplateRemoteSourceSyncStatus::Disabled,
            last_synced_at: None,
            resolved_ref: None,
            resolved_revision: None,
            error: None,
        };
        upsert_remote_source_sync(
            db,
            &status,
            &[],
            &[AgentTemplateCatalogDiagnostic {
                source_id: source_id.to_string(),
                severity: "info".into(),
                message: "remote source is disabled".into(),
            }],
        )?;
        return Ok(status);
    }

    let parsed = package::parse_github_repo_url(&config.url)?;
    let token = config
        .credential_profile
        .as_deref()
        .map(|profile| load_github_template_credential_profile_token(user_home, profile))
        .transpose()?;
    let sync = package::install_remote_template_source(
        TEMPLATES,
        user_home,
        source_id,
        &config.url,
        parsed,
        config.git_ref.as_deref(),
        token,
    )
    .await?;
    upsert_remote_source_sync(db, &sync.status, &sync.catalog, &sync.diagnostics)?;
    Ok(sync.status)
}

pub fn record_agent_template_remote_source_sync_failure(
    db: &RuntimeDb,
    source_id: &str,
    config: &AgentTemplateRemoteSourceConfigFile,
    error: &str,
) -> Result<AgentTemplateRemoteSourceStatus> {
    let previous_catalog = load_remote_source_row(db, source_id)?
        .map(|row| row.catalog)
        .unwrap_or_default();
    let diagnostic = AgentTemplateCatalogDiagnostic {
        source_id: source_id.to_string(),
        severity: "error".into(),
        message: error.to_string(),
    };
    let status = AgentTemplateRemoteSourceStatus {
        source_id: source_id.to_string(),
        kind: "github".into(),
        url: config.url.clone(),
        requested_ref: config.git_ref.clone(),
        enabled: config.enabled(),
        status: AgentTemplateRemoteSourceSyncStatus::Failed,
        last_synced_at: Some(Utc::now()),
        resolved_ref: None,
        resolved_revision: None,
        error: Some(error.to_string()),
    };
    upsert_remote_source_sync(db, &status, &previous_catalog, &[diagnostic])?;
    Ok(status)
}

fn upsert_remote_source_sync(
    db: &RuntimeDb,
    status: &AgentTemplateRemoteSourceStatus,
    catalog: &[AgentTemplateCatalogEntry],
    diagnostics: &[AgentTemplateCatalogDiagnostic],
) -> Result<()> {
    let status_label = remote_source_sync_status_label(&status.status);
    let last_synced_at = status.last_synced_at.map(|t| t.to_rfc3339());
    let catalog_json = serde_json::to_string(catalog)?;
    let diagnostics_json = serde_json::to_string(diagnostics)?;
    let now = Utc::now().to_rfc3339();
    let created_at = now.clone();
    db.transaction(|tx| {
        let previous_retry_count: i64 = tx
            .query_row(
                "SELECT COALESCE(retry_count, 0) FROM agent_template_remote_source_syncs \
                 WHERE source_id = ?1",
                [status.source_id.as_str()],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let retrying = matches!(
            status.status,
            AgentTemplateRemoteSourceSyncStatus::Failed
                | AgentTemplateRemoteSourceSyncStatus::PartiallyFailed
        );
        let retry_count = if retrying {
            previous_retry_count.saturating_add(1)
        } else {
            0
        };
        let retry_after = status
            .error
            .as_deref()
            .and_then(|error| error.split_once("retry after "))
            .and_then(|(_, value)| value.split_whitespace().next())
            .map(|value| {
                value.trim_end_matches(|character| matches!(character, ')' | '.' | ',' | ';'))
            })
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .map(|value| value.with_timezone(&Utc));
        let next_retry_at = if retrying {
            let deadline = retry_after.unwrap_or_else(|| {
                let delay_seconds = 60_i64
                    .saturating_mul(1_i64 << (retry_count as u32).min(8))
                    .min(6 * 60 * 60);
                Utc::now() + chrono::Duration::seconds(delay_seconds)
            });
            Some(deadline.to_rfc3339())
        } else {
            None
        };
        tx.execute(
            "INSERT INTO agent_template_remote_source_syncs \
             (source_id, kind, url, requested_ref, enabled, status, last_synced_at, resolved_ref, resolved_revision, catalog_json, diagnostics_json, error, next_retry_at, retry_count, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16) \
             ON CONFLICT(source_id) DO UPDATE SET \
               kind = excluded.kind, url = excluded.url, requested_ref = excluded.requested_ref, \
               enabled = excluded.enabled, status = excluded.status, last_synced_at = excluded.last_synced_at, \
               resolved_ref = excluded.resolved_ref, resolved_revision = excluded.resolved_revision, \
               catalog_json = excluded.catalog_json, diagnostics_json = excluded.diagnostics_json, \
               error = excluded.error, next_retry_at = excluded.next_retry_at, \
               retry_count = excluded.retry_count, updated_at = excluded.updated_at",
            params![
                status.source_id,
                status.kind,
                status.url,
                status.requested_ref,
                if status.enabled { 1 } else { 0 },
                status_label,
                last_synced_at,
                status.resolved_ref,
                status.resolved_revision,
                catalog_json,
                diagnostics_json,
                status.error,
                next_retry_at,
                retry_count,
                created_at,
                now,
            ],
        )?;
        Ok(())
    })
}

fn load_github_template_credential_profile_token(
    user_home: &Path,
    profile: &str,
) -> Result<String> {
    let store_path = credential_store_path(user_home);
    let store = load_credential_store_at(&store_path)?;
    let entry = store.unbound_profile(profile)?.ok_or_else(|| {
        anyhow!("GitHub template credential profile '{profile}' is not configured")
    })?;
    if entry.kind != CredentialKind::BearerToken && entry.kind != CredentialKind::ApiKey {
        bail!("GitHub template credential profile '{profile}' must be api_key or bearer_token");
    }
    let token = entry.material.trim();
    if token.is_empty() {
        bail!("GitHub template credential profile '{profile}' is empty");
    }
    Ok(token.to_string())
}

pub async fn initialize_agent_home_from_template(
    agent_home: &Path,
    template: &str,
) -> Result<TemplateProvenanceRecord> {
    package::initialize_agent_home_from_template(TEMPLATES, agent_home, template).await
}

pub async fn initialize_agent_home_from_template_with_catalog(
    agent_home: &Path,
    home_dir: &Path,
    catalog_agent_home: &Path,
    template: &str,
) -> Result<TemplateProvenanceRecord> {
    package::initialize_agent_home_from_template_with_catalog(
        TEMPLATES,
        agent_home,
        home_dir,
        catalog_agent_home,
        template,
    )
    .await
}

/// Execution driver declared by a template's `[execution]` section, if any.
pub async fn execution_driver_for_template(
    home_dir: Option<&Path>,
    catalog_agent_home: &Path,
    template: &str,
) -> Result<Option<crate::types::AgentExecutionDriver>> {
    let Some(home_dir) = home_dir else {
        return Ok(None);
    };
    let binding =
        package::template_execution_binding(TEMPLATES, template, home_dir, catalog_agent_home)
            .await?;
    let Some(binding) = binding else {
        return Ok(None);
    };
    let kind = match binding.driver.as_deref() {
        None | Some("native") => crate::types::AgentExecutionDriverKind::Native,
        Some("acp") => crate::types::AgentExecutionDriverKind::Acp,
        Some(other) => bail!("unknown template execution driver `{other}`"),
    };
    Ok(Some(crate::types::AgentExecutionDriver {
        kind,
        harness_profile: binding.harness_profile,
        role: binding.role,
    }))
}

pub async fn initialize_agent_home_without_template(
    agent_home: &Path,
) -> Result<TemplateProvenanceRecord> {
    package::initialize_agent_home_without_template(TEMPLATES, agent_home).await
}

pub async fn initialize_agent_home_without_template_with_home(
    agent_home: &Path,
    home_dir: &Path,
) -> Result<TemplateProvenanceRecord> {
    package::initialize_agent_home_without_template_with_home(TEMPLATES, agent_home, home_dir).await
}

pub async fn initialize_agent_home_from_template_with_home(
    agent_home: &Path,
    home_dir: &Path,
    template: &str,
) -> Result<TemplateProvenanceRecord> {
    package::initialize_agent_home_from_template_with_home(
        TEMPLATES, agent_home, home_dir, template,
    )
    .await
}

pub async fn ensure_agent_home_agents_md_from_template(
    agent_home: &Path,
    template: &str,
) -> Result<Option<TemplateProvenanceRecord>> {
    package::ensure_agent_home_agents_md_from_template(TEMPLATES, agent_home, template).await
}

pub async fn ensure_agent_home_agents_md_from_template_with_catalog(
    agent_home: &Path,
    home_dir: &Path,
    catalog_agent_home: &Path,
    template: &str,
) -> Result<Option<TemplateProvenanceRecord>> {
    package::ensure_agent_home_agents_md_from_template_with_catalog(
        TEMPLATES,
        agent_home,
        home_dir,
        catalog_agent_home,
        template,
    )
    .await
}

pub async fn ensure_agent_home_agents_md_from_template_with_home(
    agent_home: &Path,
    home_dir: &Path,
    template: &str,
) -> Result<Option<TemplateProvenanceRecord>> {
    package::ensure_agent_home_agents_md_from_template_with_home(
        TEMPLATES, agent_home, home_dir, template,
    )
    .await
}

pub async fn ensure_agent_home_agents_md_from_builtin_template(
    agent_home: &Path,
    home_dir: &Path,
    template_id: &str,
) -> Result<Option<TemplateProvenanceRecord>> {
    package::ensure_agent_home_agents_md_from_builtin_template(
        TEMPLATES,
        agent_home,
        home_dir,
        template_id,
    )
    .await
}

pub async fn ensure_agent_home_agents_md_without_template_with_home(
    agent_home: &Path,
    home_dir: &Path,
) -> Result<Option<TemplateProvenanceRecord>> {
    package::ensure_agent_home_agents_md_without_template_with_home(TEMPLATES, agent_home, home_dir)
        .await
}

pub fn discover_agent_templates_catalog(
    user_home: Option<&Path>,
    agent_home: &Path,
) -> Vec<AgentTemplateCatalogEntry> {
    package::discover_agent_templates_catalog(TEMPLATES, user_home, agent_home)
}

pub fn resolve_agent_template_detail(
    entry: &AgentTemplateCatalogEntry,
) -> Option<AgentTemplateDetail> {
    package::resolve_agent_template_detail(TEMPLATES, entry)
}

pub async fn resolve_remote_agent_template_detail(
    entry: &AgentTemplateCatalogEntry,
) -> Result<AgentTemplateDetail> {
    package::resolve_remote_agent_template_detail(TEMPLATES, entry).await
}

pub fn builtin_skill_names() -> Vec<&'static str> {
    package::builtin_skill_names(TEMPLATES)
}

pub fn materialize_builtin_skill_ref(skills_root: &Path, name: &str) -> Result<PathBuf> {
    package::materialize_builtin_skill_ref(TEMPLATES, skills_root, name)
}

pub fn parse_template_manifest_for_api(template_dir: &Path) -> Option<serde_json::Value> {
    package::parse_template_manifest_for_api(TEMPLATES, template_dir)
}

pub fn install_template_from_github(user_home: &Path, github_url: &str) -> Result<String> {
    package::install_template_from_github(TEMPLATES, user_home, github_url)
}

#[cfg(all(test, any(holon_lib_test_shard = "c", holon_lib_test_shard = "core-a")))]
mod tests;
