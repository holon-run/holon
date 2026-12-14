use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tracing::warn;

use crate::PackageIo;

use holon_domain::{
    ActiveSkillRecord, CatalogOnlySkillRoot, CatalogOnlySkillRootReason, SkillCatalogEntry,
    SkillInstallMode, SkillRootRegistration, SkillRootScanStatus, SkillRootSourceKind,
    SkillRootView, SkillRootWatchStatus, SkillScope, SkillsRuntimeView,
};
use holon_github::archive::{ArchiveHttpFailure, GitHubArchive, DEFAULT_ARCHIVE_BASE};
use holon_github::client::{BlockingClient, GitHubAuth, RateLimit};

const SKILL_ENTRYPOINT: &str = "SKILL.md";
const REPO_ROOT_SKILL_PATH: &str = ".";
const ROOT_SKILL_COMPANION_DIRS: &[&str] = &["scripts", "references", "assets", "tests"];
const INSTALL_METADATA_FILENAME: &str = ".holon-skill-install.json";
pub const REMOTE_SKILL_INSTALL_TIMEOUT_SECONDS: u64 = 120;
pub const SKILL_ROOT_SUFFIXES: [&str; 4] = [
    "skills",
    ".agents/skills",
    ".codex/skills",
    ".claude/skills",
];
pub const COMPAT_SKILL_ROOT_SUFFIXES: [&str; 3] =
    [".agents/skills", ".codex/skills", ".claude/skills"];
const SKILL_LOCK_FILENAME: &str = ".agents/.skill-lock.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillVisibility {
    DefaultAgent,
    NonDefaultAgent,
}

pub fn load_skills_runtime_view(
    io: &'static dyn PackageIo,
    visibility: SkillVisibility,
    user_home: Option<&Path>,
    agent_home: &Path,
    workspace_anchor: Option<&Path>,
    active_skills: &[ActiveSkillRecord],
) -> Result<SkillsRuntimeView> {
    let mut discovered_roots = Vec::new();
    let mut discoverable_skills = Vec::new();

    if matches!(visibility, SkillVisibility::DefaultAgent) {
        for root in user_global_skill_roots(user_home) {
            discoverable_skills.extend(load_catalog_for_scope(io, SkillScope::UserGlobal, &root)?);
            discovered_roots.push(SkillRootView {
                scope: SkillScope::UserGlobal,
                path: root,
            });
        }
    }

    for root in agent_skill_roots(agent_home) {
        discoverable_skills.extend(load_catalog_for_scope(io, SkillScope::Agent, &root)?);
        discovered_roots.push(SkillRootView {
            scope: SkillScope::Agent,
            path: root,
        });
    }

    let workspace_roots = workspace_skill_root_registrations(workspace_anchor, Some(agent_home));
    for root in &workspace_roots {
        discoverable_skills.extend(load_catalog_for_scope(
            io,
            SkillScope::Workspace,
            &root.root_path,
        )?);
        discovered_roots.push(SkillRootView {
            scope: SkillScope::Workspace,
            path: root.root_path.clone(),
        });
    }

    let catalog_only = workspace_catalog_only_root(&workspace_roots);
    if let Some(root) = catalog_only {
        discoverable_skills.retain(|entry| !workspace_skill_from_root(entry, root));
    }

    discoverable_skills = retain_highest_precedence_skills(discoverable_skills);
    discoverable_skills.sort_by(|left, right| left.skill_id.cmp(&right.skill_id));
    let active_skills = retain_active_skills_for_catalog(&discoverable_skills, active_skills);
    let discoverable_skills = std::sync::Arc::new(discoverable_skills);
    let attached_skills = discoverable_skills.clone();

    Ok(SkillsRuntimeView {
        agent_templates_catalog: Vec::new(),
        discovered_roots,
        catalog_only_roots: catalog_only_workspace_diagnostics(catalog_only),
        discoverable_skills,
        attached_skills,
        active_skills,
    })
}

pub fn find_skill_by_entrypoint<'a>(
    skills: &'a [SkillCatalogEntry],
    path: &Path,
) -> Option<&'a SkillCatalogEntry> {
    skills.iter().find(|entry| entry.path == path)
}

pub fn find_skill_by_script_path<'a>(
    skills: &'a [SkillCatalogEntry],
    path: &Path,
) -> Option<&'a SkillCatalogEntry> {
    skills.iter().find(|entry| {
        entry
            .path
            .parent()
            .map(|skill_root| path.starts_with(skill_root.join("scripts")))
            .unwrap_or(false)
    })
}

fn select_skill_root(base: Option<&Path>, suffixes: &[&str]) -> Option<PathBuf> {
    let base = base?;
    for suffix in suffixes {
        let candidate = base.join(suffix);
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

pub fn existing_skill_roots(base: Option<&Path>, suffixes: &[&str]) -> Vec<PathBuf> {
    let Some(base) = base else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    suffixes
        .iter()
        .map(|suffix| base.join(suffix))
        .filter(|candidate| candidate.is_dir())
        .filter(|candidate| seen.insert(skill_root_identity(candidate)))
        .collect()
}

fn skill_root_identity(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.components().collect())
}

pub fn user_global_skill_roots(user_home: Option<&Path>) -> Vec<PathBuf> {
    existing_skill_roots(user_home, &COMPAT_SKILL_ROOT_SUFFIXES)
}

/// Include absent roots so installing the first skill also invalidates readers.
pub fn user_global_skill_root_candidates(user_home: &Path) -> Vec<PathBuf> {
    COMPAT_SKILL_ROOT_SUFFIXES
        .iter()
        .map(|suffix| user_home.join(suffix))
        .collect()
}

pub fn agent_skill_roots(agent_home: &Path) -> Vec<PathBuf> {
    existing_skill_roots(Some(agent_home), &SKILL_ROOT_SUFFIXES)
}

pub fn workspace_skill_roots(workspace_anchor: Option<&Path>) -> Vec<PathBuf> {
    workspace_skill_root_registrations(workspace_anchor, None)
        .into_iter()
        .map(|root| root.root_path)
        .collect()
}

fn workspace_skill_root_registrations(
    workspace_anchor: Option<&Path>,
    agent_home: Option<&Path>,
) -> Vec<SkillRootRegistration> {
    let Some(anchor) = workspace_anchor else {
        return Vec::new();
    };
    let mut identities = BTreeMap::<PathBuf, usize>::new();
    let mut roots: Vec<SkillRootRegistration> = Vec::new();
    for suffix in SKILL_ROOT_SUFFIXES {
        let path = anchor.join(suffix);
        if !path.is_dir() {
            continue;
        }
        let identity = skill_root_identity(&path);
        let is_bare = suffix == "skills";
        if let Some(index) = identities.get(&identity) {
            // Keep the first path (and thus its ID), but honor a curated alias.
            if !is_bare {
                roots[*index].standalone_workspace_skills = false;
            }
            continue;
        }
        identities.insert(identity, roots.len());
        let mut root = skill_root_registration(SkillRootSourceKind::Workspace, None, path);
        // AgentHome may also be the execution root. Keep its existing
        // registrations and IDs, but don't treat its skills as a publish directory.
        root.standalone_workspace_skills = is_bare
            && !agent_home.is_some_and(|home| {
                anchor == home || skill_root_identity(anchor) == skill_root_identity(home)
            });
        roots.push(root);
    }
    roots
}

/// Apply workspace policy to the scan results before any same-name selection.
/// A bare workspace `skills/` root is a distribution library: it stays
/// registered for explicit installs but never contributes discoverable skills,
/// regardless of whether the hidden roots yield valid entries. A whole-root
/// curated alias clears `standalone_workspace_skills` and restores discovery.
pub fn workspace_catalog_only_root(roots: &[SkillRootRegistration]) -> Option<&Path> {
    roots
        .iter()
        .find(|root| root.standalone_workspace_skills)
        .map(|root| root.root_path.as_path())
}

/// Use the scanned source, not the physical target of a skill link.
pub fn workspace_skill_from_root(entry: &SkillCatalogEntry, root: &Path) -> bool {
    entry.scope == SkillScope::Workspace && entry.path.parent().and_then(Path::parent) == Some(root)
}

pub fn catalog_only_workspace_diagnostics(root: Option<&Path>) -> Vec<CatalogOnlySkillRoot> {
    root.map(|_| CatalogOnlySkillRoot {
        path: "skills/".to_string(),
        reason: CatalogOnlySkillRootReason::DistributionLibrary,
    })
    .into_iter()
    .collect()
}

pub fn load_catalog_for_scope(
    io: &'static dyn PackageIo,
    scope: SkillScope,
    root: &Path,
) -> Result<Vec<SkillCatalogEntry>> {
    load_catalog_for_root(io, scope, root, skill_root_id_for_scope(scope, root))
}

pub fn load_catalog_for_root(
    io: &'static dyn PackageIo,
    scope: SkillScope,
    root: &Path,
    root_id: String,
) -> Result<Vec<SkillCatalogEntry>> {
    let mut entries = Vec::new();
    let scan = crate::read_dir(io, root, |read_dir| -> Result<()> {
        for child in read_dir {
            let child = match child {
                Ok(child) => child,
                Err(error) => {
                    warn!(target: "holon::skills::base",
                        "skipping unreadable skill entry in {}: {error}",
                        root.display()
                    );
                    continue;
                }
            };
            let file_type = match child.file_type() {
                Ok(file_type) => file_type,
                Err(error) => {
                    warn!(target: "holon::skills::base",
                        "skipping skill entry with unreadable type {}: {error}",
                        child.path().display()
                    );
                    continue;
                }
            };
            // Accept both regular directories and symlinks-to-directories as skill entries.
            if !file_type.is_dir() && !file_type.is_symlink() {
                continue;
            }
            let skill_name = child.file_name().to_string_lossy().to_string();
            let skill_path = child.path().join(SKILL_ENTRYPOINT);
            if !skill_path.is_file() {
                continue;
            }
            let content = match io.read_to_string(&skill_path) {
                Ok(content) => content,
                Err(error) => {
                    warn!(target: "holon::skills::base",
                        "skipping unreadable skill file {}: {error}",
                        skill_path.display()
                    );
                    continue;
                }
            };
            let parsed = parse_skill_metadata(&content);
            let name = parsed.name.unwrap_or_else(|| skill_name.clone());
            let description = parsed
                .description
                .unwrap_or_else(|| first_body_paragraph(&content));
            entries.push(SkillCatalogEntry {
                skill_id: format!("{root_id}:{skill_name}"),
                root_id: root_id.clone(),
                skill_dir: skill_name,
                name,
                description,
                path: skill_path,
                scope,
            });
        }
        Ok(())
    });
    match scan {
        Ok(scanned) => scanned?,
        Err(error) => {
            warn!(target: "holon::skills::base", "skipping unreadable skill root {}: {error}", root.display())
        }
    }
    Ok(entries)
}

pub fn effective_skill_root_registrations(
    visibility: SkillVisibility,
    user_home: Option<&Path>,
    agent_id: &str,
    agent_home: &Path,
    workspace_anchor: Option<&Path>,
) -> Vec<SkillRootRegistration> {
    let mut roots = Vec::new();
    if matches!(visibility, SkillVisibility::DefaultAgent) {
        roots.extend(
            user_global_skill_roots(user_home)
                .into_iter()
                .map(|root_path| {
                    skill_root_registration(SkillRootSourceKind::UserGlobal, None, root_path)
                }),
        );
    }
    roots.extend(agent_skill_roots(agent_home).into_iter().map(|root_path| {
        skill_root_registration(
            SkillRootSourceKind::AgentHome,
            Some(agent_id.to_string()),
            root_path,
        )
    }));
    roots.extend(workspace_skill_root_registrations(
        workspace_anchor,
        Some(agent_home),
    ));
    roots
}

pub struct EffectiveSkillCatalog {
    pub entries: Vec<SkillCatalogEntry>,
    pub catalog_only_roots: Vec<CatalogOnlySkillRoot>,
}

pub fn skills_runtime_view_from_catalog(
    _io: &'static dyn PackageIo,
    catalog: EffectiveSkillCatalog,
    roots: &[SkillRootRegistration],
    active_skills: &[ActiveSkillRecord],
) -> Result<SkillsRuntimeView> {
    let EffectiveSkillCatalog {
        entries: mut catalog,
        catalog_only_roots,
    } = catalog;
    catalog.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.skill_id.cmp(&right.skill_id))
            .then_with(|| left.path.cmp(&right.path))
    });
    let active_skills = retain_active_skills_for_catalog(&catalog, active_skills);
    let catalog = std::sync::Arc::new(catalog);
    Ok(SkillsRuntimeView {
        agent_templates_catalog: Vec::new(),
        discovered_roots: collect_discovered_roots_from_registrations(roots),
        catalog_only_roots,
        discoverable_skills: catalog.clone(),
        attached_skills: catalog,
        active_skills,
    })
}

fn collect_discovered_roots_from_registrations(
    registrations: &[SkillRootRegistration],
) -> Vec<SkillRootView> {
    let mut roots = Vec::with_capacity(registrations.len());
    for registration in registrations {
        if !registration.root_path.is_dir() {
            continue;
        }
        roots.push(SkillRootView {
            scope: match registration.source_kind {
                SkillRootSourceKind::UserGlobal => SkillScope::UserGlobal,
                SkillRootSourceKind::AgentHome => SkillScope::Agent,
                SkillRootSourceKind::Workspace => SkillScope::Workspace,
            },
            path: registration.root_path.clone(),
        });
    }
    roots.sort_by(|left, right| {
        skill_scope_precedence(right.scope)
            .cmp(&skill_scope_precedence(left.scope))
            .then_with(|| left.path.cmp(&right.path))
    });
    roots.dedup_by(|left, right| left.scope == right.scope && left.path == right.path);
    roots
}

pub fn skill_root_registration(
    source_kind: SkillRootSourceKind,
    owner_agent_id: Option<String>,
    root_path: PathBuf,
) -> SkillRootRegistration {
    SkillRootRegistration {
        source_kind,
        owner_agent_id,
        root_path,
        standalone_workspace_skills: false,
        scan_status: SkillRootScanStatus::NeverScanned,
        watch_status: SkillRootWatchStatus::NotWatched,
    }
}

pub fn skill_root_id(registration: &SkillRootRegistration) -> String {
    let source = match registration.source_kind {
        SkillRootSourceKind::UserGlobal => "user_global",
        SkillRootSourceKind::AgentHome => "agent_home",
        SkillRootSourceKind::Workspace => "workspace",
    };
    let hash = short_root_hash(&registration.root_path);
    match (
        registration.source_kind,
        registration.owner_agent_id.as_deref(),
    ) {
        (SkillRootSourceKind::AgentHome, Some(owner)) => format!("{source}:{owner}:{hash}"),
        _ => format!("{source}:{hash}"),
    }
}

pub fn skill_root_id_for_scope(scope: SkillScope, root: &Path) -> String {
    let source = match scope {
        SkillScope::UserGlobal => "user_global",
        SkillScope::Agent => "agent_home",
        SkillScope::Workspace => "workspace",
    };
    format!("{source}:{}", short_root_hash(root))
}

fn short_root_hash(root: &Path) -> String {
    let normalized = root.components().collect::<PathBuf>();
    let digest = Sha256::digest(normalized.to_string_lossy().as_bytes());
    format!("{digest:x}")[..12].to_string()
}

fn retain_highest_precedence_skills(skills: Vec<SkillCatalogEntry>) -> Vec<SkillCatalogEntry> {
    let mut selected_by_name: std::collections::BTreeMap<String, SkillCatalogEntry> =
        std::collections::BTreeMap::new();
    for skill in skills {
        match selected_by_name.get(&skill.name) {
            Some(existing) if !skill_wins_catalog_selection(&skill, existing) => {}
            _ => {
                selected_by_name.insert(skill.name.clone(), skill);
            }
        }
    }
    selected_by_name.into_values().collect()
}

fn retain_active_skills_for_catalog(
    catalog: &[SkillCatalogEntry],
    active_skills: &[ActiveSkillRecord],
) -> Vec<ActiveSkillRecord> {
    active_skills
        .iter()
        .filter_map(|record| {
            catalog
                .iter()
                .find(|entry| entry.skill_id == record.skill_id)
                .map(|entry| ActiveSkillRecord {
                    skill_id: entry.skill_id.clone(),
                    name: entry.name.clone(),
                    path: entry.path.clone(),
                    scope: entry.scope,
                    agent_id: record.agent_id.clone(),
                    activation_source: record.activation_source,
                    activation_state: record.activation_state,
                    activated_at_turn: record.activated_at_turn,
                })
        })
        .collect()
}

pub fn skill_wins_catalog_selection(
    candidate: &SkillCatalogEntry,
    existing: &SkillCatalogEntry,
) -> bool {
    let candidate_precedence = skill_scope_precedence(candidate.scope);
    let existing_precedence = skill_scope_precedence(existing.scope);
    candidate_precedence > existing_precedence
        || (candidate_precedence == existing_precedence
            && (&candidate.skill_id, &candidate.path) < (&existing.skill_id, &existing.path))
}

pub fn skill_scope_precedence(scope: SkillScope) -> u8 {
    match scope {
        SkillScope::Workspace => 3,
        SkillScope::Agent => 2,
        SkillScope::UserGlobal => 1,
    }
}

#[derive(Default)]
struct ParsedSkillMetadata {
    name: Option<String>,
    description: Option<String>,
}

fn parse_skill_metadata(content: &str) -> ParsedSkillMetadata {
    let mut parsed = ParsedSkillMetadata::default();
    let mut lines = content.lines();
    if lines.next() != Some("---") {
        return parsed;
    }

    let mut frontmatter_lines = Vec::new();
    for line in lines {
        if line == "---" {
            break;
        }
        frontmatter_lines.push(line);
    }

    let mut index = 0;
    while index < frontmatter_lines.len() {
        let line = frontmatter_lines[index];
        if line.starts_with(' ') || line.starts_with('\t') {
            index += 1;
            continue;
        }
        let Some((raw_key, raw_value)) = line.split_once(':') else {
            index += 1;
            continue;
        };
        let key = raw_key.trim();
        let trimmed = raw_value.trim();
        let is_literal_block = matches!(trimmed, "|" | "|-" | "|+");
        let is_folded_block = matches!(trimmed, ">" | ">-" | ">+");

        let value = if is_literal_block || is_folded_block || trimmed.is_empty() {
            let mut block_lines = Vec::new();
            let mut cursor = index + 1;
            while cursor < frontmatter_lines.len() {
                let next = frontmatter_lines[cursor];
                if next.trim().is_empty() || next.starts_with(' ') || next.starts_with('\t') {
                    block_lines.push(next);
                    cursor += 1;
                } else {
                    break;
                }
            }
            index = cursor;
            collapse_yaml_block_scalar(&block_lines, is_literal_block)
        } else {
            index += 1;
            trimmed
                .trim_matches('"')
                .trim_matches('\'')
                .trim()
                .to_string()
        };

        match key {
            "name" if !value.is_empty() => parsed.name = Some(value),
            "description" if !value.is_empty() => parsed.description = Some(value),
            _ => {}
        }
    }
    parsed
}

fn collapse_yaml_block_scalar(lines: &[&str], literal: bool) -> String {
    let min_indent = lines
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);

    let dedented: Vec<&str> = lines
        .iter()
        .map(|line| {
            if line.trim().is_empty() {
                ""
            } else {
                &line[min_indent.min(line.len())..]
            }
        })
        .collect();

    if literal {
        return dedented.join("\n").trim().to_string();
    }

    let mut paragraphs = Vec::new();
    let mut current = Vec::new();
    for line in dedented {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !current.is_empty() {
                paragraphs.push(current.join(" "));
                current.clear();
            }
        } else {
            current.push(trimmed);
        }
    }
    if !current.is_empty() {
        paragraphs.push(current.join(" "));
    }
    paragraphs.join("\n\n").trim().to_string()
}

fn first_body_paragraph(content: &str) -> String {
    let body = if content.starts_with("---\n") || content.starts_with("---\r\n") {
        content
            .split_once("\n---\n")
            .map(|(_, body)| body)
            .or_else(|| content.split_once("\r\n---\r\n").map(|(_, body)| body))
            .unwrap_or(content)
    } else {
        content
    };
    body.split("\n\n")
        .map(str::trim)
        .find(|paragraph| !paragraph.is_empty())
        .unwrap_or_default()
        .replace('\n', " ")
}

const SKILL_ROOT_SUFFIX_AGENT: &str = "skills";
const SKILL_ROOT_SUFFIX_USER_LIBRARY: &str = ".agents/skills";

pub fn agent_skills_root(agent_home: &Path) -> PathBuf {
    // Prefer an existing skill root if one already exists (e.g. .agents/skills, .codex/skills).
    // This avoids creating a new `skills/` root that would shadow legacy roots.
    if let Some(existing) = select_skill_root(Some(agent_home), &SKILL_ROOT_SUFFIXES) {
        existing
    } else {
        agent_home.join(SKILL_ROOT_SUFFIX_AGENT)
    }
}

fn user_library_skills_root(user_home: &Path) -> PathBuf {
    if let Some(existing) = select_skill_root(Some(user_home), &COMPAT_SKILL_ROOT_SUFFIXES) {
        existing
    } else {
        user_home.join(SKILL_ROOT_SUFFIX_USER_LIBRARY)
    }
}

#[derive(Debug, Clone)]
pub struct SkillInstallConflict {
    pub skill_name: String,
    pub destination: PathBuf,
}

impl std::fmt::Display for SkillInstallConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "skill '{}' is already installed at {}; uninstall it first or choose a different skill name",
            self.skill_name,
            self.destination.display()
        )
    }
}

impl std::error::Error for SkillInstallConflict {}

#[derive(Debug, Clone)]
pub struct RemoteSkillInstallFailed {
    pub package: String,
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl std::fmt::Display for RemoteSkillInstallFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            Some(status) => write!(
                f,
                "remote skill install for '{}' failed with exit status {}",
                self.package, status
            ),
            None => {
                let package = safe_archive_text(&self.package, 96);
                let cause = safe_archive_text(&self.stderr, 256);
                write!(f, "remote skill install for '{package}' failed")?;
                if !cause.is_empty() {
                    write!(f, ": {cause}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for RemoteSkillInstallFailed {}

#[derive(Debug, Clone, Copy)]
enum ArchiveFetchFailureKind {
    Timeout,
    Connect,
    LocalIo,
    Other,
}

/// Typed context, rather than a replacement for the underlying archive error.
#[derive(Debug, Clone)]
pub struct RemoteSkillArchiveFetchFailed {
    pub package: String,
    pub cause: String,
    kind: ArchiveFetchFailureKind,
}

impl RemoteSkillArchiveFetchFailed {
    pub fn new(package: &str, error: &anyhow::Error) -> Self {
        let kind = if error.chain().any(|source| {
            source
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_timeout)
        }) {
            ArchiveFetchFailureKind::Timeout
        } else if error.chain().any(|source| {
            source
                .downcast_ref::<reqwest::Error>()
                .is_some_and(reqwest::Error::is_connect)
        }) {
            ArchiveFetchFailureKind::Connect
        } else if error.chain().any(|source| {
            source
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| {
                    matches!(
                        error.kind(),
                        std::io::ErrorKind::PermissionDenied
                            | std::io::ErrorKind::NotFound
                            | std::io::ErrorKind::StorageFull
                            | std::io::ErrorKind::ReadOnlyFilesystem
                            | std::io::ErrorKind::WriteZero
                    )
                })
        }) {
            ArchiveFetchFailureKind::LocalIo
        } else {
            ArchiveFetchFailureKind::Other
        };
        let cause = error
            .chain()
            .filter_map(|source| {
                let safe = safe_archive_text(&source.to_string(), 256);
                (!safe.is_empty()).then_some(safe)
            })
            .last()
            .unwrap_or_else(|| "unknown archive failure".into());
        Self {
            package: safe_archive_text(package, 96),
            cause,
            kind,
        }
    }

    pub fn retryable(&self) -> bool {
        matches!(
            self.kind,
            ArchiveFetchFailureKind::Timeout | ArchiveFetchFailureKind::Connect
        )
    }

    pub fn recovery_hint(&self) -> &'static str {
        match self.kind {
            ArchiveFetchFailureKind::Timeout | ArchiveFetchFailureKind::Connect => {
                "Check network connectivity and DNS, then retry the operation; this network failure may be temporary."
            }
            ArchiveFetchFailureKind::LocalIo => {
                "Check local disk space, temporary-directory access, and permissions before trying again."
            }
            ArchiveFetchFailureKind::Other => {
                "Check the reported archive cause, local resources, source contents, and archive limits before trying again; do not bypass archive validation."
            }
        }
    }
}

impl std::fmt::Display for RemoteSkillArchiveFetchFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "remote skill archive fetch for '{}' failed: {}",
            self.package, self.cause
        )
    }
}

impl std::error::Error for RemoteSkillArchiveFetchFailed {}

fn safe_archive_text(raw: &str, max_chars: usize) -> String {
    let line = raw
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    holon_domain::sanitize_runtime_error_text(line)
        .chars()
        .take(max_chars)
        .collect()
}

#[derive(Debug, Clone)]
pub struct RemoteSkillInstallTimedOut {
    pub package: String,
    pub timeout_seconds: u64,
}

impl std::fmt::Display for RemoteSkillInstallTimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "remote skill install for '{}' timed out after {} seconds",
            self.package, self.timeout_seconds
        )
    }
}

impl std::error::Error for RemoteSkillInstallTimedOut {}

trait RemoteSkillInstaller {
    fn add_global(
        &self,
        user_home: &Path,
        package: &str,
        skill: Option<&str>,
    ) -> Result<Vec<RemoteSkillInstall>>;
}

struct RustRemoteSkillInstaller(&'static dyn PackageIo);

impl RemoteSkillInstaller for RustRemoteSkillInstaller {
    fn add_global(
        &self,
        user_home: &Path,
        package: &str,
        skill: Option<&str>,
    ) -> Result<Vec<RemoteSkillInstall>> {
        if skill.is_none() && remote_package_ref_installs_all_skills(package) {
            let source = RemoteSkillSetSource::parse(package)?;
            return install_github_remote_skill_set(self.0, user_home, package, &source);
        }
        let source = RemoteSkillSource::parse(package, skill)?;
        let installed_path = install_github_remote_skill(self.0, user_home, package, &source)?;
        Ok(vec![RemoteSkillInstall::from_source(
            &source,
            installed_path,
        )])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RemoteSkillInstall {
    skill_name: String,
    owner: String,
    repo: String,
    reference: String,
    skill_path: String,
}

impl RemoteSkillInstall {
    fn from_source(source: &RemoteSkillSource, skill_path: String) -> Self {
        Self {
            skill_name: source.skill_name.clone(),
            owner: source.owner.clone(),
            repo: source.repo.clone(),
            reference: source.reference.clone(),
            skill_path,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RemoteSkillSetSource {
    owner: String,
    repo: String,
    reference: String,
    path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RemoteSkillSource {
    owner: String,
    repo: String,
    reference: String,
    path: String,
    skill_name: String,
}

impl RemoteSkillSetSource {
    fn parse(package: &str) -> Result<Self> {
        let trimmed = package.trim_end_matches('/');
        if let Some(url) = trimmed.strip_prefix("https://github.com/") {
            return Self::parse_github_path(url);
        }
        if let Some(url) = trimmed.strip_prefix("http://github.com/") {
            return Self::parse_github_path(url);
        }
        let mut parts = trimmed.split('/');
        let owner = parts.next().unwrap_or_default();
        let repo = parts.next().unwrap_or_default().trim_end_matches(".git");
        if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
            bail!("remote skill package must be a GitHub owner/repo ref or GitHub tree URL");
        }
        Ok(Self {
            owner: owner.to_string(),
            repo: repo.to_string(),
            reference: String::new(),
            path: "skills".to_string(),
        })
    }

    fn parse_github_path(path: &str) -> Result<Self> {
        let parts = path.split('/').collect::<Vec<_>>();
        if parts.len() < 2 || parts[0].is_empty() || parts[1].is_empty() {
            bail!("remote GitHub skill URL must include owner and repo");
        }
        let owner = parts[0].to_string();
        let repo = parts[1].trim_end_matches(".git").to_string();
        let mut reference = String::new();
        let mut skill_path = "skills".to_string();
        if parts.get(2) == Some(&"tree") {
            if let Some(part) = parts.get(3).filter(|part| !part.is_empty()) {
                reference = part.to_string();
            }
            let tree_path = parts.get(4..).unwrap_or(&[]).join("/");
            if !tree_path.is_empty() {
                skill_path = tree_path;
            }
        }
        Ok(Self {
            owner,
            repo,
            reference,
            path: skill_path,
        })
    }
}

impl RemoteSkillSource {
    fn parse(package: &str, skill: Option<&str>) -> Result<Self> {
        let trimmed = package.trim_end_matches('/');
        if let Some(url) = trimmed.strip_prefix("https://github.com/") {
            return Self::parse_github_path(url, skill);
        }
        if let Some(url) = trimmed.strip_prefix("http://github.com/") {
            return Self::parse_github_path(url, skill);
        }
        Self::parse_package_ref(trimmed, skill)
    }

    fn parse_github_path(path: &str, skill: Option<&str>) -> Result<Self> {
        let parts = path.split('/').collect::<Vec<_>>();
        if parts.len() < 2 || parts[0].is_empty() || parts[1].is_empty() {
            bail!("remote GitHub skill URL must include owner and repo");
        }
        let owner = parts[0].to_string();
        let repo = parts[1].trim_end_matches(".git").to_string();
        let mut reference = String::new();
        let mut skill_path = String::new();
        if parts.get(2) == Some(&"tree") {
            if let Some(part) = parts.get(3).filter(|part| !part.is_empty()) {
                reference = part.to_string();
            }
            skill_path = parts.get(4..).unwrap_or(&[]).join("/");
        }
        if skill_path == REPO_ROOT_SKILL_PATH {
            let skill_name = skill.map(str::to_string).unwrap_or_else(|| repo.clone());
            validate_skill_name(&skill_name)?;
            return Ok(Self {
                owner,
                repo,
                reference,
                path: REPO_ROOT_SKILL_PATH.to_string(),
                skill_name,
            });
        }
        if let Some(skill) = skill {
            validate_skill_name(skill)?;
            if skill_path.is_empty() {
                skill_path = format!("skills/{skill}");
            }
        }
        let skill_name = skill
            .map(str::to_string)
            .or_else(|| {
                skill_path
                    .rsplit('/')
                    .next()
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| repo.clone());
        validate_skill_name(&skill_name)?;
        if skill_path.is_empty() {
            skill_path = format!("skills/{skill_name}");
        }
        Ok(Self {
            owner,
            repo,
            reference,
            path: skill_path,
            skill_name,
        })
    }

    fn parse_package_ref(package: &str, skill: Option<&str>) -> Result<Self> {
        let (repo_ref, embedded_skill) = package
            .rsplit_once('@')
            .filter(|(repo, skill)| !repo.is_empty() && !skill.is_empty())
            .map(|(repo, skill)| (repo, Some(skill)))
            .unwrap_or((package, None));
        let mut parts = repo_ref.split('/');
        let owner = parts.next().unwrap_or_default();
        let repo = parts.next().unwrap_or_default().trim_end_matches(".git");
        if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
            bail!("remote skill package must be a GitHub owner/repo ref or GitHub tree URL");
        }
        let skill_name = skill
            .or(embedded_skill)
            .map(str::to_string)
            .unwrap_or_else(|| repo.to_string());
        validate_skill_name(&skill_name)?;
        Ok(Self {
            owner: owner.to_string(),
            repo: repo.to_string(),
            reference: String::new(),
            path: format!("skills/{skill_name}"),
            skill_name,
        })
    }
}

fn remote_package_ref_installs_all_skills(package: &str) -> bool {
    let trimmed = package.trim_end_matches('/');
    if trimmed
        .rsplit_once('@')
        .is_some_and(|(repo, skill)| !repo.is_empty() && !skill.is_empty())
    {
        return false;
    }
    if let Some(path) = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))
    {
        return path.split('/').nth(2) != Some("tree");
    }
    true
}

/// Download a remote skill directory and finalize the installation.
/// Downloads to `tmp`, verifies `SKILL_ENTRYPOINT` exists, records install
/// metadata, then renames to `destination`.
fn finalize_remote_skill_download(
    io: &'static dyn PackageIo,
    archive: &GitHubArchive,
    skill_path: &str,
    tmp: &Path,
    destination: &Path,
    package: &str,
) -> Result<()> {
    if is_repo_root_skill_path(skill_path) {
        copy_root_skill_from_archive(io, archive, tmp, package)?;
    } else {
        let source_dir = archive.directory(skill_path)?;
        copy_dir_all(io, &source_dir, tmp)?;
    }
    if !tmp.join(SKILL_ENTRYPOINT).is_file() {
        bail!(
            "remote skill '{}' did not contain {} at {}",
            package,
            SKILL_ENTRYPOINT,
            skill_path
        );
    }
    record_install_metadata(tmp, "remote")?;
    fs::rename(tmp, destination).with_context(|| {
        format!(
            "failed to install remote skill {} -> {}",
            package,
            destination.display()
        )
    })
}

fn install_github_remote_skill(
    io: &'static dyn PackageIo,
    user_home: &Path,
    package: &str,
    source: &RemoteSkillSource,
) -> Result<String> {
    let client = remote_skill_client()?;
    install_github_remote_skill_with_client_and_archive_base(
        io,
        user_home,
        package,
        source,
        &client,
        DEFAULT_ARCHIVE_BASE,
    )
}

fn install_github_remote_skill_with_client_and_archive_base(
    io: &'static dyn PackageIo,
    user_home: &Path,
    package: &str,
    source: &RemoteSkillSource,
    client: &BlockingClient,
    archive_base: &str,
) -> Result<String> {
    let reference = archive_reference(&source.reference);
    // Local-first check: an already-installed skill skips the network
    // round-trip entirely instead of paying for the archive download.
    if skip_installed_github_skill(user_home, &source.skill_name)? {
        return Ok(source.path.clone());
    }
    let archive = fetch_github_archive(
        client,
        &github_archive_cache_root(user_home),
        &source.owner,
        &source.repo,
        reference,
        archive_base,
        package,
    )?;
    let source = RemoteSkillSource {
        reference: reference.to_string(),
        ..source.clone()
    };
    install_github_remote_skill_from_archive(io, user_home, package, &source, &archive)
}

fn install_github_remote_skill_from_archive(
    io: &'static dyn PackageIo,
    user_home: &Path,
    package: &str,
    source: &RemoteSkillSource,
    archive: &GitHubArchive,
) -> Result<String> {
    let skills_root = user_library_skills_root(user_home);
    fs::create_dir_all(&skills_root)
        .with_context(|| format!("failed to create {}", skills_root.display()))?;
    let destination = match install_destination(&skills_root, &source.skill_name) {
        Ok(dest) => dest,
        Err(err) if err.downcast_ref::<SkillInstallConflict>().is_some() => {
            tracing::info!(target: "holon::skills::base",
                skill_name = %source.skill_name,
                destination = %skills_root.join(&source.skill_name).display(),
                "skill already installed globally; skipping re-install"
            );
            return Ok(source.path.clone());
        }
        Err(err) => return Err(err),
    };
    let tmp = skills_root.join(format!(
        ".tmp-holon-skill-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    if tmp.exists() {
        fs::remove_dir_all(&tmp).with_context(|| format!("failed to clear {}", tmp.display()))?;
    }
    fs::create_dir_all(&tmp).with_context(|| format!("failed to create {}", tmp.display()))?;
    let result = match finalize_remote_skill_download(
        io,
        archive,
        &source.path,
        &tmp,
        &destination,
        package,
    ) {
        Ok(()) => Ok(source.path.clone()),
        Err(original_error) if holon_github::archive::is_directory_not_found(&original_error) => {
            // Preserve the legacy non-flat repository behavior without another
            // network request: the archive is already available locally.
            let discovered_path = (!is_repo_root_skill_path(&source.path))
                .then(|| discover_skills_via_archive(archive, REPO_ROOT_SKILL_PATH, &source.repo))
                .and_then(|result| result.ok())
                .and_then(|skills| {
                    skills
                        .into_iter()
                        .find(|(name, path)| name == &source.skill_name && path != &source.path)
                        .map(|(_, path)| path)
                });
            if let Some(discovered_path) = discovered_path {
                fs::remove_dir_all(&tmp)
                    .with_context(|| format!("failed to clear {}", tmp.display()))?;
                fs::create_dir_all(&tmp)
                    .with_context(|| format!("failed to create {}", tmp.display()))?;
                finalize_remote_skill_download(
                    io,
                    archive,
                    &discovered_path,
                    &tmp,
                    &destination,
                    package,
                )
                .map(|()| discovered_path)
            } else {
                Err(original_error)
            }
        }
        Err(original_error) => Err(original_error),
    };
    if result.is_err() {
        let _ = fs::remove_dir_all(&tmp);
    }
    result
}

fn install_github_remote_skill_set(
    io: &'static dyn PackageIo,
    user_home: &Path,
    package: &str,
    source: &RemoteSkillSetSource,
) -> Result<Vec<RemoteSkillInstall>> {
    let client = remote_skill_client()?;
    install_github_remote_skill_set_with_client_and_archive_base(
        io,
        user_home,
        package,
        source,
        &client,
        DEFAULT_ARCHIVE_BASE,
    )
}

fn install_github_remote_skill_set_with_client_and_archive_base(
    io: &'static dyn PackageIo,
    user_home: &Path,
    package: &str,
    source: &RemoteSkillSetSource,
    client: &BlockingClient,
    archive_base: &str,
) -> Result<Vec<RemoteSkillInstall>> {
    let reference = archive_reference(&source.reference);
    let archive = fetch_github_archive(
        client,
        &github_archive_cache_root(user_home),
        &source.owner,
        &source.repo,
        reference,
        archive_base,
        package,
    )?;
    let skills = discover_skills_via_archive(&archive, &source.path, &source.repo)?;
    let mut seen = std::collections::HashSet::new();
    let skills: Vec<_> = skills
        .into_iter()
        .filter(|(name, _)| {
            if seen.insert(name.clone()) {
                true
            } else {
                warn!(target: "holon::skills::base",
                    skill_name = %name,
                    "duplicate skill name in remote skill set '{}'; keeping first match",
                    package
                );
                false
            }
        })
        .collect();
    if skills.is_empty() {
        bail!(
            "remote skill package '{}' did not contain any skill directories under {}",
            package,
            source.path
        );
    }

    let mut installed = Vec::new();
    for (skill_name, skill_path) in skills {
        let source = RemoteSkillSource {
            owner: source.owner.clone(),
            repo: source.repo.clone(),
            reference: reference.to_string(),
            path: skill_path,
            skill_name,
        };
        let installed_path =
            install_github_remote_skill_from_archive(io, user_home, package, &source, &archive)?;
        installed.push(RemoteSkillInstall {
            skill_name: source.skill_name,
            owner: source.owner,
            repo: source.repo,
            reference: source.reference,
            skill_path: installed_path,
        });
    }
    Ok(installed)
}

/// A GitHub skill install request, typically sourced from an agent template:
/// a package reference plus an optional explicit skill selector.
#[derive(Debug, Clone)]
pub struct GithubSkillInstallRequest {
    pub package: String,
    pub skill: Option<String>,
}

/// Install several GitHub skills into the user skill library in one pass.
///
/// - Skills already present in the library are skipped with zero network
///   traffic (the local check runs before any download).
/// - Requests that share a repository download its archive once, via the
///   content-addressed archive cache, instead of once per skill.
///
/// Returns the resolved skill names in request order (including skipped
/// ones) and syncs the remote skill lock for every resolved skill.
pub fn add_github_remote_skills_to_library(
    io: &'static dyn PackageIo,
    user_home: &Path,
    requests: &[GithubSkillInstallRequest],
) -> Result<Vec<String>> {
    if requests.is_empty() {
        return Ok(Vec::new());
    }
    let mut sources = Vec::with_capacity(requests.len());
    for request in requests {
        validate_remote_package(&request.package)?;
        if let Some(skill) = request.skill.as_deref() {
            validate_skill_name(skill)?;
        }
        sources.push(RemoteSkillSource::parse(
            &request.package,
            request.skill.as_deref(),
        )?);
    }
    let mut resolved_names: Vec<Option<String>> = vec![None; sources.len()];
    // Group pending installs by (owner, repo, reference) so each repository
    // archive is fetched once; BTreeMap keeps group order deterministic.
    let mut groups: std::collections::BTreeMap<(String, String, String), Vec<usize>> =
        std::collections::BTreeMap::new();
    for (index, source) in sources.iter().enumerate() {
        if skip_installed_github_skill(user_home, &source.skill_name)? {
            resolved_names[index] = Some(source.skill_name.clone());
            continue;
        }
        groups
            .entry((
                source.owner.clone(),
                source.repo.clone(),
                archive_reference(&source.reference).to_string(),
            ))
            .or_default()
            .push(index);
    }
    if !groups.is_empty() {
        let client = remote_skill_client()?;
        for ((owner, repo, reference), indexes) in groups {
            let package_label = format!("{owner}/{repo}@{reference}");
            let archive = fetch_github_archive(
                &client,
                &github_archive_cache_root(user_home),
                &owner,
                &repo,
                &reference,
                DEFAULT_ARCHIVE_BASE,
                &package_label,
            )?;
            for index in indexes {
                let source = &sources[index];
                install_github_remote_skill_from_archive(
                    io,
                    user_home,
                    &package_label,
                    source,
                    &archive,
                )?;
                resolved_names[index] = Some(source.skill_name.clone());
            }
        }
    }
    let mut installs = Vec::with_capacity(sources.len());
    let mut names = Vec::with_capacity(sources.len());
    for (index, source) in sources.iter().enumerate() {
        let skill_name = resolved_names[index]
            .clone()
            .unwrap_or_else(|| source.skill_name.clone());
        installs.push(RemoteSkillInstall::from_source(source, source.path.clone()));
        names.push(skill_name);
    }
    sync_remote_skill_lock_entries(io, user_home, &installs)?;
    Ok(names)
}

fn remote_skill_client() -> Result<BlockingClient> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(REMOTE_SKILL_INSTALL_TIMEOUT_SECONDS))
        .user_agent(format!("holon/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .context("failed to create remote skill HTTP client")?;
    BlockingClient::new(
        client,
        GitHubAuth::resolve_blocking(None, &["GITHUB_TOKEN", "GH_TOKEN"]),
        "https://api.github.com",
    )
}

fn archive_reference(reference: &str) -> &str {
    if reference.is_empty() {
        "HEAD"
    } else {
        reference
    }
}

fn fetch_github_archive(
    client: &BlockingClient,
    cache_root: &Path,
    owner: &str,
    repo: &str,
    reference: &str,
    archive_base: &str,
    package: &str,
) -> Result<GitHubArchive> {
    GitHubArchive::fetch_blocking_cached(client, owner, repo, reference, archive_base, cache_root)
        .map_err(|error| {
            if error
                .chain()
                .any(|cause| cause.is::<ArchiveHttpFailure>() || cause.is::<RateLimit>())
            {
                return error.context(format!("failed to fetch remote skill archive '{package}'"));
            }
            let context = RemoteSkillArchiveFetchFailed::new(package, &error);
            error.context(context)
        })
}

/// Content-addressed cache root for downloaded GitHub skill archives.
fn github_archive_cache_root(user_home: &Path) -> PathBuf {
    user_home
        .join(".holon")
        .join("cache")
        .join("github-archives")
}

/// Whether the skill is already installed in the user library, so the caller
/// can keep the existing skip semantics without any network traffic.
fn skip_installed_github_skill(user_home: &Path, skill_name: &str) -> Result<bool> {
    let skills_root = user_library_skills_root(user_home);
    match install_destination(&skills_root, skill_name) {
        Ok(_) => Ok(false),
        Err(err) if err.downcast_ref::<SkillInstallConflict>().is_some() => {
            tracing::info!(target: "holon::skills::base",
                skill_name = %skill_name,
                destination = %skills_root.join(skill_name).display(),
                "skill already installed globally; skipping re-install"
            );
            Ok(true)
        }
        Err(err) => Err(err),
    }
}

fn discover_skills_via_archive(
    archive: &GitHubArchive,
    path_prefix: &str,
    repo: &str,
) -> Result<Vec<(String, String)>> {
    let root = if is_repo_root_skill_path(path_prefix) {
        archive.root().to_path_buf()
    } else {
        archive.directory(path_prefix)?
    };
    let logical_prefix = if is_repo_root_skill_path(path_prefix) {
        String::new()
    } else {
        path_prefix.trim_end_matches('/').to_string()
    };
    let mut skills = Vec::new();
    collect_archive_skill_dirs(&root, &logical_prefix, repo, &mut skills)?;
    Ok(skills)
}

fn collect_archive_skill_dirs(
    directory: &Path,
    logical_path: &str,
    repo: &str,
    skills: &mut Vec<(String, String)>,
) -> Result<()> {
    if directory.join(SKILL_ENTRYPOINT).is_file() {
        let skill_name = logical_path
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(repo);
        validate_skill_name(skill_name)?;
        let skill_path = if logical_path.is_empty() {
            REPO_ROOT_SKILL_PATH.to_string()
        } else {
            logical_path.to_string()
        };
        skills.push((skill_name.to_string(), skill_path));
    }
    let mut entries = fs::read_dir(directory)
        .with_context(|| format!("failed to read {}", directory.display()))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.path());
    for entry in entries {
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let child_path = if logical_path.is_empty() {
                name
            } else {
                format!("{logical_path}/{name}")
            };
            collect_archive_skill_dirs(&entry.path(), &child_path, repo, skills)?;
        } else if file_type.is_symlink() || !file_type.is_file() {
            bail!(
                "selected GitHub archive subtree contains unsupported entry: {}",
                entry.path().display()
            );
        }
    }
    Ok(())
}

fn copy_root_skill_from_archive(
    io: &'static dyn PackageIo,
    archive: &GitHubArchive,
    destination: &Path,
    package: &str,
) -> Result<()> {
    let root = archive.root();
    let skill = root.join(SKILL_ENTRYPOINT);
    if !skill.is_file() {
        bail!(
            "remote skill '{}' did not contain {} at repository root",
            package,
            SKILL_ENTRYPOINT
        );
    }
    fs::copy(&skill, destination.join(SKILL_ENTRYPOINT))
        .with_context(|| format!("failed to copy {}", skill.display()))?;
    for companion in ROOT_SKILL_COMPANION_DIRS {
        let source = root.join(companion);
        if !source.is_dir() {
            continue;
        }
        let checked = archive.directory(companion)?;
        copy_dir_all(io, &checked, &destination.join(companion))?;
    }
    Ok(())
}

fn is_repo_root_skill_path(path: &str) -> bool {
    path == REPO_ROOT_SKILL_PATH
}

/// Validate that a skill name is a single path component with no traversal.
fn is_valid_skill_name(name: &str) -> bool {
    !(name.is_empty()
        || name.contains(std::path::is_separator)
        || name.contains('\\')
        || name.contains('\0')
        || name == "."
        || name == ".."
        || name.contains(".."))
}

fn validate_skill_name(name: &str) -> Result<()> {
    if !is_valid_skill_name(name) {
        bail!(
            "invalid skill name '{}': must be a single path component without traversal",
            name
        );
    }
    Ok(())
}

fn install_destination(skills_root: &Path, skill_name: &str) -> Result<PathBuf> {
    validate_skill_name(skill_name)?;
    let destination = skills_root.join(skill_name);
    if fs::symlink_metadata(&destination).is_ok() {
        return Err(SkillInstallConflict {
            skill_name: skill_name.to_string(),
            destination,
        }
        .into());
    }
    Ok(destination)
}

pub fn install_skill(
    io: &'static dyn PackageIo,
    agent_home: &Path,
    kind: &holon_domain::SkillInstallKind,
) -> Result<String> {
    install_skill_with_user_home(io, agent_home, None, kind)
}

pub fn install_skill_with_user_home(
    io: &'static dyn PackageIo,
    agent_home: &Path,
    user_home: Option<&Path>,
    kind: &holon_domain::SkillInstallKind,
) -> Result<String> {
    install_skill_with_user_home_and_remote_installer(
        io,
        agent_home,
        user_home,
        kind,
        &RustRemoteSkillInstaller(io),
    )
}

fn install_skill_with_user_home_and_remote_installer(
    io: &'static dyn PackageIo,
    agent_home: &Path,
    user_home: Option<&Path>,
    kind: &holon_domain::SkillInstallKind,
    remote_installer: &dyn RemoteSkillInstaller,
) -> Result<String> {
    let skills_root = agent_skills_root(agent_home);
    fs::create_dir_all(&skills_root)
        .with_context(|| format!("failed to create {}", skills_root.display()))?;
    let name = match kind {
        holon_domain::SkillInstallKind::Named { name, mode } => {
            validate_skill_name(name)?;
            let path = resolve_user_skill_by_name(io, user_home, name)?;
            materialize_local_skill(io, &skills_root, &path, mode)?
        }
        holon_domain::SkillInstallKind::Local { path, mode } => {
            materialize_local_skill(io, &skills_root, path, mode)?
        }
        holon_domain::SkillInstallKind::Remote {
            package,
            skill,
            mode,
        } => {
            validate_remote_package(package)?;
            if let Some(skill) = skill {
                validate_skill_name(skill)?;
            }
            let user_home = user_home.context("remote skill install requires a user home")?;
            let installed_skills =
                remote_installer.add_global(user_home, package, skill.as_deref())?;
            sync_remote_skill_lock_entries(io, user_home, &installed_skills)?;
            let skill_name = installed_skills
                .first()
                .context("remote skill install did not install any skills")?;
            let path = resolve_user_skill_by_name(io, Some(user_home), &skill_name.skill_name)?;
            materialize_local_skill(io, &skills_root, &path, mode)?
        }
    };
    Ok(name)
}

pub fn add_library_skill(
    io: &'static dyn PackageIo,
    user_home: &Path,
    kind: &holon_domain::SkillInstallKind,
) -> Result<String> {
    add_library_skill_with_remote_installer(io, user_home, kind, &RustRemoteSkillInstaller(io))
}

fn add_library_skill_with_remote_installer(
    io: &'static dyn PackageIo,
    user_home: &Path,
    kind: &holon_domain::SkillInstallKind,
    remote_installer: &dyn RemoteSkillInstaller,
) -> Result<String> {
    let skills_root = user_library_skills_root(user_home);
    fs::create_dir_all(&skills_root)
        .with_context(|| format!("failed to create {}", skills_root.display()))?;
    let name = match kind {
        holon_domain::SkillInstallKind::Named { name, mode } => {
            validate_skill_name(name)?;
            let path = resolve_user_skill_by_name(io, Some(user_home), name)?;
            materialize_local_skill(io, &skills_root, &path, mode)?
        }
        holon_domain::SkillInstallKind::Local { path, mode } => {
            materialize_local_skill(io, &skills_root, path, mode)?
        }
        holon_domain::SkillInstallKind::Remote {
            package,
            skill,
            mode: _,
        } => {
            validate_remote_package(package)?;
            if let Some(skill) = skill {
                validate_skill_name(skill)?;
            }
            let installed_skills =
                remote_installer.add_global(user_home, package, skill.as_deref())?;
            let first_skill_name = installed_skills
                .first()
                .context("remote skill install did not install any skills")?
                .skill_name
                .clone();
            sync_remote_skill_lock_entries(io, user_home, &installed_skills)?;
            first_skill_name
        }
    };
    if !matches!(kind, holon_domain::SkillInstallKind::Remote { .. }) {
        sync_skill_lock_entry(io, user_home, &name)?;
    }
    Ok(name)
}

pub fn enable_agent_skill(
    io: &'static dyn PackageIo,
    agent_home: &Path,
    user_home: Option<&Path>,
    name: &str,
    mode: &SkillInstallMode,
) -> Result<String> {
    install_skill_with_user_home(
        io,
        agent_home,
        user_home,
        &holon_domain::SkillInstallKind::Named {
            name: name.to_string(),
            mode: mode.clone(),
        },
    )
}

fn validate_remote_package(package: &str) -> Result<()> {
    if package.trim().is_empty() {
        bail!("remote skill package must not be empty");
    }
    if package.trim() != package {
        bail!("remote skill package must not contain leading or trailing whitespace");
    }
    if package.starts_with('-') {
        bail!("remote skill package must not start with '-'");
    }
    if package
        .chars()
        .any(|ch| ch.is_control() || ch.is_ascii_whitespace())
    {
        bail!("remote skill package must not contain whitespace or control characters");
    }
    Ok(())
}

fn materialize_local_skill(
    io: &'static dyn PackageIo,
    skills_root: &Path,
    path: &Path,
    mode: &SkillInstallMode,
) -> Result<String> {
    let path = normalize_local_skill_path(path)?;
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    validate_skill_name(file_name)?;
    let _ = install_destination(skills_root, file_name)?;
    let destination = match mode {
        SkillInstallMode::Linked => materialize_linked_skill_ref(skills_root, &path)?,
        SkillInstallMode::Copied => materialize_copied_skill_ref(io, skills_root, &path)?,
    };
    if *mode == SkillInstallMode::Copied {
        record_install_metadata(&destination, "copied")?;
    }
    Ok(destination
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
        .unwrap_or_default())
}

fn normalize_local_skill_path(path: &Path) -> Result<PathBuf> {
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .context("failed to resolve current directory for local skill path")?
            .join(path)
    };
    if !resolved.is_dir() {
        bail!("local skill directory does not exist: {}", path.display());
    }
    let entrypoint = resolved.join(SKILL_ENTRYPOINT);
    if !entrypoint.is_file() {
        bail!(
            "local skill ref {} does not contain {}",
            resolved.display(),
            SKILL_ENTRYPOINT
        );
    }
    Ok(resolved)
}

fn resolve_user_skill_by_name(
    io: &'static dyn PackageIo,
    user_home: Option<&Path>,
    name: &str,
) -> Result<PathBuf> {
    for root in existing_skill_roots(user_home, &COMPAT_SKILL_ROOT_SUFFIXES) {
        let mut root_matches = Vec::new();
        for skill in load_catalog_for_scope(io, SkillScope::UserGlobal, &root)? {
            let dir_name = skill
                .path
                .parent()
                .and_then(|path| path.file_name())
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if skill.name == name || dir_name == name {
                if let Some(skill_dir) = skill.path.parent() {
                    root_matches.push(skill_dir.to_path_buf());
                }
            }
        }
        root_matches.sort();
        root_matches.dedup();
        match root_matches.as_slice() {
            [] => {}
            [path] => return Ok(path.clone()),
            paths => bail!(
                "skill '{}' matched multiple user-global skill directories under {}: {}; use an explicit path",
                name,
                root.display(),
                paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
    bail!(
        "skill '{}' was not found in the user-global skill catalog; use an explicit path or add it to the skill library first",
        name
    )
}

fn materialize_linked_skill_ref(skills_root: &Path, path: &Path) -> Result<PathBuf> {
    crate::templates::materialize_local_skill_ref(skills_root, path)
}

fn materialize_copied_skill_ref(
    io: &'static dyn PackageIo,
    skills_root: &Path,
    path: &Path,
) -> Result<PathBuf> {
    fs::create_dir_all(skills_root)
        .with_context(|| format!("failed to create {}", skills_root.display()))?;
    let skill_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "local skill ref {} has no usable directory name",
                path.display()
            )
        })?;
    let destination = skills_root.join(skill_name);
    if destination.exists() {
        bail!(
            "local skill destination {} already exists",
            destination.display()
        );
    }
    if let Err(error) = copy_dir_all(io, path, &destination).with_context(|| {
        format!(
            "failed to copy local skill ref {} -> {}",
            path.display(),
            destination.display()
        )
    }) {
        let _ = fs::remove_dir_all(&destination);
        return Err(error);
    }
    Ok(destination)
}

fn copy_dir_all(io: &'static dyn PackageIo, src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst).with_context(|| format!("failed to create {}", dst.display()))?;
    crate::read_dir(io, src, |entries| -> Result<()> {
        for entry in entries {
            let entry = entry?;
            let file_type = entry.file_type()?;
            let src_path = entry.path();
            let dst_path = dst.join(entry.file_name());
            if file_type.is_dir() {
                copy_dir_all(io, &src_path, &dst_path)?;
            } else if file_type.is_file() {
                fs::copy(&src_path, &dst_path).with_context(|| {
                    format!(
                        "failed to copy {} -> {}",
                        src_path.display(),
                        dst_path.display()
                    )
                })?;
            } else if file_type.is_symlink() {
                bail!(
                    "copy mode does not support symlinks inside skill directories: {}",
                    src_path.display()
                );
            }
        }
        Ok(())
    })
    .with_context(|| format!("failed to read {}", src.display()))?
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct SkillInstallMetadata {
    install_mode: String,
}

fn record_install_metadata(destination: &Path, install_mode: &str) -> Result<()> {
    let payload = serde_json::to_vec_pretty(&SkillInstallMetadata {
        install_mode: install_mode.into(),
    })?;
    fs::write(destination.join(INSTALL_METADATA_FILENAME), payload).with_context(|| {
        format!(
            "failed to write install metadata for {}",
            destination.display()
        )
    })
}

fn read_install_metadata(
    io: &'static dyn PackageIo,
    skill_dir: &Path,
) -> Option<SkillInstallMetadata> {
    let content = io.read(&skill_dir.join(INSTALL_METADATA_FILENAME)).ok()?;
    serde_json::from_slice(&content).ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveSkillSource {
    pub scope: SkillScope,
    pub skill_id: String,
    pub name: String,
    pub skill_dir: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSkillUninstallOutcome {
    pub removed_path: PathBuf,
    pub remaining_effective_source: Option<EffectiveSkillSource>,
    pub remaining_sources: Vec<EffectiveSkillSource>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillUninstallError {
    InvalidName {
        name: String,
    },
    NotFound {
        name: String,
    },
    NotAgentInstalled {
        name: String,
        effective_source: EffectiveSkillSource,
        sources: Vec<EffectiveSkillSource>,
    },
    AmbiguousLocalRoots {
        name: String,
        destinations: Vec<PathBuf>,
    },
    InvalidLocalInstallation {
        name: String,
        destination: PathBuf,
    },
}

impl std::fmt::Display for SkillUninstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidName { name } => write!(
                f,
                "invalid skill name '{}': must be a single path component without traversal",
                name
            ),
            Self::NotFound { name } => write!(
                f,
                "skill '{}' is not installed in agent skills directory and has no effective discovery source",
                name
            ),
            Self::NotAgentInstalled {
                name,
                effective_source,
                ..
            } => write!(
                f,
                "skill '{}' is not installed in agent skills directory; it is provided by {} ({})",
                name,
                skill_scope_label(effective_source.scope),
                effective_source.path.display()
            ),
            Self::AmbiguousLocalRoots { name, destinations } => write!(
                f,
                "skill '{}' is installed in multiple agent skill roots: {}; remove the duplicate directories manually",
                name,
                destinations
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::InvalidLocalInstallation { name, destination } => write!(
                f,
                "directory '{}' for skill '{}' does not appear to be a skill installation (missing {})",
                destination.display(),
                name,
                SKILL_ENTRYPOINT
            ),
        }
    }
}

impl std::error::Error for SkillUninstallError {}

fn skill_scope_label(scope: SkillScope) -> &'static str {
    match scope {
        SkillScope::Workspace => "workspace",
        SkillScope::Agent => "agent",
        SkillScope::UserGlobal => "user",
    }
}

fn is_absent_path_error(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

fn read_to_string_strict(
    io: Option<&'static dyn PackageIo>,
    path: &Path,
) -> std::io::Result<String> {
    match io {
        Some(io) => io.read_to_string(path),
        None => fs::read_to_string(path),
    }
}

fn read_dir_entries_strict(
    io: Option<&'static dyn PackageIo>,
    root: &Path,
) -> std::io::Result<Vec<fs::DirEntry>> {
    match io {
        Some(io) => crate::read_dir(io, root, |read_dir| {
            read_dir.collect::<std::io::Result<Vec<_>>>()
        })?,
        None => fs::read_dir(root)?.collect::<std::io::Result<Vec<_>>>(),
    }
}

fn probe_existing_skill_roots_strict(
    base: &Path,
    suffixes: &[&str],
) -> std::io::Result<Vec<(PathBuf, PathBuf)>> {
    let mut seen = BTreeSet::new();
    let mut roots = Vec::new();
    for suffix in suffixes {
        let candidate = base.join(suffix);
        let meta = match fs::metadata(&candidate) {
            Ok(meta) => meta,
            Err(error) if is_absent_path_error(&error) => continue,
            Err(error) => return Err(error),
        };
        if !meta.is_dir() {
            continue;
        }
        let identity = fs::canonicalize(&candidate)?;
        if seen.insert(identity.clone()) {
            roots.push((candidate, identity));
        }
    }
    Ok(roots)
}

fn same_directory_strict(left: &Path, right: &Path) -> std::io::Result<bool> {
    if left == right {
        return Ok(true);
    }
    let left_canonical = match fs::canonicalize(left) {
        Ok(path) => path,
        Err(error) if is_absent_path_error(&error) => return Ok(false),
        Err(error) => return Err(error),
    };
    let right_canonical = match fs::canonicalize(right) {
        Ok(path) => path,
        Err(error) if is_absent_path_error(&error) => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(left_canonical == right_canonical)
}

fn probe_workspace_effective_roots_strict(
    workspace_anchor: &Path,
    agent_home: &Path,
) -> std::io::Result<Vec<(SkillRootRegistration, PathBuf)>> {
    let mut identities = BTreeMap::<PathBuf, usize>::new();
    let mut roots: Vec<(SkillRootRegistration, PathBuf)> = Vec::new();
    let anchor_is_agent_home = same_directory_strict(workspace_anchor, agent_home)?;

    for suffix in SKILL_ROOT_SUFFIXES {
        let path = workspace_anchor.join(suffix);
        let meta = match fs::metadata(&path) {
            Ok(meta) => meta,
            Err(error) if is_absent_path_error(&error) => continue,
            Err(error) => return Err(error),
        };
        if !meta.is_dir() {
            continue;
        }
        let identity = fs::canonicalize(&path)?;
        let is_bare = suffix == "skills";
        if let Some(&index) = identities.get(&identity) {
            if !is_bare {
                roots[index].0.standalone_workspace_skills = false;
            }
            continue;
        }
        identities.insert(identity.clone(), roots.len());
        let mut root = skill_root_registration(SkillRootSourceKind::Workspace, None, path);
        root.standalone_workspace_skills = is_bare && !anchor_is_agent_home;
        roots.push((root, identity));
    }

    roots.retain(|(root, _)| !root.standalone_workspace_skills);
    Ok(roots)
}

struct LocalSkillMatch {
    destination: PathBuf,
    canonical_root: PathBuf,
    is_symlink: bool,
    has_entrypoint: bool,
    frontmatter_name: Option<String>,
}

fn find_local_skill_matches_strict(
    io: Option<&'static dyn PackageIo>,
    agent_home: &Path,
    name: &str,
) -> Result<Vec<LocalSkillMatch>> {
    let mut matches = Vec::new();
    for (skills_root, canonical_root) in
        probe_existing_skill_roots_strict(agent_home, &SKILL_ROOT_SUFFIXES)?
    {
        let mut children = read_dir_entries_strict(io, &skills_root)?;
        children.sort_by_key(|entry| entry.path());
        for child in children {
            let child_path = child.path();
            let dir_name = child.file_name().to_string_lossy().to_string();
            let meta = fs::symlink_metadata(&child_path)?;
            let is_symlink = meta.file_type().is_symlink();
            let is_dir_or_link = meta.is_dir() || is_symlink;
            let skill_md = child_path.join(SKILL_ENTRYPOINT);

            if dir_name == name {
                let (has_entrypoint, frontmatter_name) = if is_dir_or_link {
                    match fs::metadata(&skill_md) {
                        Ok(entry_meta) if entry_meta.is_file() => {
                            let content = read_to_string_strict(io, &skill_md)?;
                            let parsed = parse_skill_metadata(&content);
                            (true, parsed.name)
                        }
                        Ok(_) => (false, None),
                        Err(error) if is_absent_path_error(&error) => (false, None),
                        Err(error) => return Err(error.into()),
                    }
                } else {
                    (false, None)
                };
                matches.push(LocalSkillMatch {
                    destination: child_path,
                    canonical_root: canonical_root.clone(),
                    is_symlink,
                    has_entrypoint,
                    frontmatter_name,
                });
                continue;
            }

            if !is_dir_or_link {
                continue;
            }
            match fs::metadata(&skill_md) {
                Ok(entry_meta) if entry_meta.is_file() => {
                    let content = read_to_string_strict(io, &skill_md)?;
                    let parsed = parse_skill_metadata(&content);
                    if parsed.name.as_deref() == Some(name) {
                        matches.push(LocalSkillMatch {
                            destination: child_path,
                            canonical_root: canonical_root.clone(),
                            is_symlink,
                            has_entrypoint: true,
                            frontmatter_name: parsed.name,
                        });
                    }
                }
                Ok(_) => {}
                Err(error) if is_absent_path_error(&error) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(matches)
}

fn scan_effective_root_matches_strict(
    io: &'static dyn PackageIo,
    scope: SkillScope,
    root: &Path,
    root_id: &str,
    requested_name: &str,
    alias_name: Option<&str>,
) -> Result<Vec<SkillCatalogEntry>> {
    let mut entries = Vec::new();
    let mut children = read_dir_entries_strict(Some(io), root)?;
    children.sort_by_key(|entry| entry.path());
    for child in children {
        let file_type = child.file_type()?;
        if !file_type.is_dir() && !file_type.is_symlink() {
            continue;
        }
        let skill_dir = child.file_name().to_string_lossy().to_string();
        let skill_path = child.path().join(SKILL_ENTRYPOINT);
        let entry_meta = match fs::metadata(&skill_path) {
            Ok(meta) => meta,
            Err(error) if is_absent_path_error(&error) => continue,
            Err(error) => return Err(error.into()),
        };
        if !entry_meta.is_file() {
            continue;
        }
        let content = io.read_to_string(&skill_path)?;
        let parsed = parse_skill_metadata(&content);
        let name = parsed.name.unwrap_or_else(|| skill_dir.clone());
        let matches_requested = name == requested_name
            || skill_dir == requested_name
            || alias_name.is_some_and(|alias| name == alias || skill_dir == alias);
        if !matches_requested {
            continue;
        }
        let description = parsed
            .description
            .unwrap_or_else(|| first_body_paragraph(&content));
        entries.push(SkillCatalogEntry {
            skill_id: format!("{root_id}:{skill_dir}"),
            root_id: root_id.to_string(),
            skill_dir,
            name,
            description,
            path: skill_path,
            scope,
        });
    }
    Ok(entries)
}

fn collect_effective_non_agent_sources_strict(
    io: &'static dyn PackageIo,
    visibility: SkillVisibility,
    user_home: Option<&Path>,
    agent_home: &Path,
    workspace_anchor: Option<&Path>,
    excluded_canonical_roots: &[PathBuf],
    requested_name: &str,
    alias_name: Option<&str>,
) -> Result<Vec<EffectiveSkillSource>> {
    let mut candidates = Vec::new();

    if let Some(anchor) = workspace_anchor {
        for (root, canonical_root) in probe_workspace_effective_roots_strict(anchor, agent_home)? {
            if excluded_canonical_roots.contains(&canonical_root) {
                continue;
            }
            let root_id = skill_root_id(&root);
            candidates.extend(scan_effective_root_matches_strict(
                io,
                SkillScope::Workspace,
                &root.root_path,
                &root_id,
                requested_name,
                alias_name,
            )?);
        }
    }

    if matches!(visibility, SkillVisibility::DefaultAgent) {
        if let Some(user_home) = user_home {
            for (root_path, canonical_root) in
                probe_existing_skill_roots_strict(user_home, &COMPAT_SKILL_ROOT_SUFFIXES)?
            {
                if excluded_canonical_roots.contains(&canonical_root) {
                    continue;
                }
                let registration =
                    skill_root_registration(SkillRootSourceKind::UserGlobal, None, root_path);
                let root_id = skill_root_id(&registration);
                candidates.extend(scan_effective_root_matches_strict(
                    io,
                    SkillScope::UserGlobal,
                    &registration.root_path,
                    &root_id,
                    requested_name,
                    alias_name,
                )?);
            }
        }
    }

    // Keep the winning candidate per scope (Workspace first, then UserGlobal).
    let mut winning_workspace: Option<SkillCatalogEntry> = None;
    let mut winning_user: Option<SkillCatalogEntry> = None;
    for entry in candidates {
        let slot = match entry.scope {
            SkillScope::Workspace => &mut winning_workspace,
            SkillScope::UserGlobal => &mut winning_user,
            SkillScope::Agent => continue,
        };
        if slot
            .as_ref()
            .is_none_or(|existing| skill_wins_catalog_selection(&entry, existing))
        {
            *slot = Some(entry);
        }
    }

    let mut sources = Vec::new();
    for entry in winning_workspace.into_iter().chain(winning_user) {
        sources.push(EffectiveSkillSource {
            scope: entry.scope,
            skill_id: entry.skill_id,
            name: entry.name,
            skill_dir: entry.skill_dir,
            path: entry.path,
        });
    }
    Ok(sources)
}

pub fn uninstall_skill(agent_home: &Path, name: &str) -> Result<()> {
    if !is_valid_skill_name(name) {
        return Err(SkillUninstallError::InvalidName {
            name: name.to_string(),
        }
        .into());
    }
    let matches = find_local_skill_matches_strict(None, agent_home, name)?;
    let [matched] = matches.as_slice() else {
        if matches.is_empty() {
            return Err(SkillUninstallError::NotFound {
                name: name.to_string(),
            }
            .into());
        }
        return Err(SkillUninstallError::AmbiguousLocalRoots {
            name: name.to_string(),
            destinations: matches.into_iter().map(|entry| entry.destination).collect(),
        }
        .into());
    };
    if !matched.has_entrypoint && !matched.is_symlink {
        return Err(SkillUninstallError::InvalidLocalInstallation {
            name: name.to_string(),
            destination: matched.destination.clone(),
        }
        .into());
    }
    crate::templates::remove_materialized_skill_destination(&matched.destination)?;
    Ok(())
}

pub fn uninstall_agent_skill_with_context(
    io: &'static dyn PackageIo,
    visibility: SkillVisibility,
    user_home: Option<&Path>,
    agent_home: &Path,
    workspace_anchor: Option<&Path>,
    name: &str,
) -> Result<AgentSkillUninstallOutcome> {
    if !is_valid_skill_name(name) {
        return Err(SkillUninstallError::InvalidName {
            name: name.to_string(),
        }
        .into());
    }
    let matches = find_local_skill_matches_strict(Some(io), agent_home, name)?;
    let [matched] = matches.as_slice() else {
        if matches.is_empty() {
            let sources = collect_effective_non_agent_sources_strict(
                io,
                visibility,
                user_home,
                agent_home,
                workspace_anchor,
                &[],
                name,
                None,
            )?;
            if let Some(effective_source) = sources.first().cloned() {
                return Err(SkillUninstallError::NotAgentInstalled {
                    name: name.to_string(),
                    effective_source,
                    sources,
                }
                .into());
            }
            return Err(SkillUninstallError::NotFound {
                name: name.to_string(),
            }
            .into());
        }
        return Err(SkillUninstallError::AmbiguousLocalRoots {
            name: name.to_string(),
            destinations: matches.into_iter().map(|entry| entry.destination).collect(),
        }
        .into());
    };
    if !matched.has_entrypoint && !matched.is_symlink {
        return Err(SkillUninstallError::InvalidLocalInstallation {
            name: name.to_string(),
            destination: matched.destination.clone(),
        }
        .into());
    }

    // Inspect remaining non-agent effective sources before mutating disk so
    // any read/permission failure aborts without partial removal.
    let remaining_sources = collect_effective_non_agent_sources_strict(
        io,
        visibility,
        user_home,
        agent_home,
        workspace_anchor,
        std::slice::from_ref(&matched.canonical_root),
        name,
        matched.frontmatter_name.as_deref(),
    )?;

    crate::templates::remove_materialized_skill_destination(&matched.destination)?;
    Ok(AgentSkillUninstallOutcome {
        removed_path: matched.destination.clone(),
        remaining_effective_source: remaining_sources.first().cloned(),
        remaining_sources,
    })
}

pub fn remove_library_skill(
    io: &'static dyn PackageIo,
    user_home: &Path,
    name: &str,
) -> Result<()> {
    remove_skill_from_roots(
        user_home,
        name,
        &COMPAT_SKILL_ROOT_SUFFIXES,
        "Skill Library",
    )?;
    remove_skill_lock_entry(io, user_home, name)?;
    Ok(())
}

pub fn disable_agent_skill(agent_home: &Path, name: &str) -> Result<()> {
    uninstall_skill(agent_home, name)
}

pub fn disable_agent_skill_with_context(
    io: &'static dyn PackageIo,
    visibility: SkillVisibility,
    user_home: Option<&Path>,
    agent_home: &Path,
    workspace_anchor: Option<&Path>,
    name: &str,
) -> Result<AgentSkillUninstallOutcome> {
    uninstall_agent_skill_with_context(
        io,
        visibility,
        user_home,
        agent_home,
        workspace_anchor,
        name,
    )
}

fn remove_skill_from_roots(base: &Path, name: &str, suffixes: &[&str], label: &str) -> Result<()> {
    validate_skill_name(name)?;
    let mut matches = Vec::new();
    for skills_root in existing_skill_roots(Some(base), suffixes) {
        let destination = skills_root.join(name);
        if let Ok(meta) = fs::symlink_metadata(&destination) {
            matches.push((destination, meta));
        }
    }
    let [(destination, meta)] = matches.as_slice() else {
        if matches.is_empty() {
            bail!("skill '{}' is not present in the {}", name, label);
        }
        bail!(
            "skill '{}' is present in multiple {} roots: {}; remove the duplicate directories manually",
            name,
            label,
            matches
                .iter()
                .map(|(path, _)| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    };
    if !destination.join(SKILL_ENTRYPOINT).exists() && !meta.is_symlink() {
        bail!(
            "directory '{}' does not appear to be a skill installation (missing {})",
            destination.display(),
            SKILL_ENTRYPOINT
        );
    }
    crate::templates::remove_materialized_skill_destination(destination)?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SkillLibraryCheckResult {
    pub skills_root: PathBuf,
    pub lock_path: PathBuf,
    pub skill_count: usize,
    pub lock_skill_count: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SkillLibraryReconcileResult {
    pub skills_root: PathBuf,
    pub lock_path: PathBuf,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub checked: SkillLibraryCheckResult,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SkillLibraryUpdateResult {
    pub skills_root: PathBuf,
    pub lock_path: PathBuf,
    pub statuses: Vec<SkillLibraryUpdateStatus>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SkillLibraryUpdateStatus {
    pub name: String,
    pub status: SkillLibraryUpdateState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SkillLibraryUpdateState {
    Updated,
    Unchanged,
    Skipped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillLibraryUpdateProgress {
    Started { total: usize },
    Item(SkillLibraryUpdateStatus),
}

pub fn check_library_skills(
    io: &'static dyn PackageIo,
    user_home: &Path,
    name_filter: Option<&str>,
) -> Result<SkillLibraryCheckResult> {
    if let Some(name) = name_filter {
        validate_skill_name(name)?;
    }
    let skills_root = user_library_skills_root(user_home);
    let lock_path = skill_lock_path(user_home);
    let present = library_skill_dirs(io, &skills_root, name_filter)?;
    let lock = read_skill_lock(io, user_home)?;
    let locked = locked_skill_names(&lock, name_filter);
    let present_names = present.keys().cloned().collect::<BTreeSet<_>>();
    let mut warnings = Vec::new();
    for name in present_names.difference(&locked) {
        warnings.push(format!(
            "skill '{name}' is present in ~/.agents/skills but missing from .skill-lock.json"
        ));
    }
    for name in locked.difference(&present_names) {
        warnings.push(format!(
            "skill '{name}' is present in .skill-lock.json but missing from ~/.agents/skills"
        ));
    }
    Ok(SkillLibraryCheckResult {
        skills_root,
        lock_path,
        skill_count: present_names.len(),
        lock_skill_count: locked.len(),
        warnings,
    })
}

pub fn reconcile_library_skills(
    io: &'static dyn PackageIo,
    user_home: &Path,
    name_filter: Option<&str>,
) -> Result<SkillLibraryReconcileResult> {
    if let Some(name) = name_filter {
        validate_skill_name(name)?;
    }
    let skills_root = user_library_skills_root(user_home);
    let lock_path = skill_lock_path(user_home);
    let present = library_skill_dirs(io, &skills_root, name_filter)?;
    let mut lock = read_skill_lock(io, user_home)?;
    let locked = locked_skill_names(&lock, name_filter);
    let present_names = present.keys().cloned().collect::<BTreeSet<_>>();
    let mut added = Vec::new();
    for name in present_names.difference(&locked) {
        upsert_skill_lock_entry(
            &mut lock,
            name,
            present.get(name).expect("present skill path"),
        )?;
        added.push(name.clone());
    }
    let mut removed = Vec::new();
    for name in locked.difference(&present_names) {
        remove_skill_lock_name(&mut lock, name);
        removed.push(name.clone());
    }
    if !added.is_empty() || !removed.is_empty() {
        write_skill_lock(user_home, &lock)?;
    }
    let checked = check_library_skills(io, user_home, name_filter)?;
    Ok(SkillLibraryReconcileResult {
        skills_root,
        lock_path,
        added,
        removed,
        checked,
    })
}

pub fn update_library_skills(
    io: &'static dyn PackageIo,
    user_home: &Path,
    name_filter: Option<&str>,
) -> Result<SkillLibraryUpdateResult> {
    update_library_skills_with_progress(io, user_home, name_filter, &mut |_| {})
}

pub fn update_library_skills_with_progress(
    io: &'static dyn PackageIo,
    user_home: &Path,
    name_filter: Option<&str>,
    on_progress: &mut dyn FnMut(SkillLibraryUpdateProgress),
) -> Result<SkillLibraryUpdateResult> {
    let mut updater = GithubSkillRemoteUpdater::new(io, user_home);
    update_library_skills_with_remote_updater(io, user_home, name_filter, &mut updater, on_progress)
}

trait SkillRemoteUpdater {
    fn latest_hash(&mut self, source: &LockedRemoteSkillSource) -> Result<String>;
    fn install(&mut self, source: &LockedRemoteSkillSource, destination: &Path) -> Result<()>;
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct GithubArchiveKey {
    owner: String,
    repo: String,
    reference: String,
}

struct GithubSkillRemoteUpdater {
    io: &'static dyn PackageIo,
    archives: HashMap<GithubArchiveKey, GitHubArchive>,
    archive_cache_root: PathBuf,
}

impl GithubSkillRemoteUpdater {
    fn new(io: &'static dyn PackageIo, user_home: &Path) -> Self {
        Self {
            io,
            archives: HashMap::new(),
            archive_cache_root: github_archive_cache_root(user_home),
        }
    }
}

impl SkillRemoteUpdater for GithubSkillRemoteUpdater {
    fn latest_hash(&mut self, source: &LockedRemoteSkillSource) -> Result<String> {
        let tmp = temp_skill_update_dir("hash");
        if tmp.exists() {
            fs::remove_dir_all(&tmp)
                .with_context(|| format!("failed to clear {}", tmp.display()))?;
        }
        fs::create_dir_all(&tmp).with_context(|| format!("failed to create {}", tmp.display()))?;
        let result = self
            .install(source, &tmp)
            .and_then(|()| hash_skill_folder(self.io, &tmp));
        let _ = fs::remove_dir_all(&tmp);
        result
    }

    fn install(&mut self, source: &LockedRemoteSkillSource, destination: &Path) -> Result<()> {
        let io = self.io;
        let archive = self.archive_for(source)?;
        let package = format!("{}/{}", source.owner, source.repo);
        if is_repo_root_skill_path(&source.skill_path) {
            copy_root_skill_from_archive(io, &archive, destination, &package)
        } else {
            let source_dir = archive.directory(&source.skill_path)?;
            copy_dir_all(io, &source_dir, destination)
        }
    }
}

impl GithubSkillRemoteUpdater {
    fn archive_key(source: &LockedRemoteSkillSource) -> GithubArchiveKey {
        GithubArchiveKey {
            owner: source.owner.clone(),
            repo: source.repo.clone(),
            reference: archive_reference(&source.reference).to_string(),
        }
    }

    fn archive_for(&mut self, source: &LockedRemoteSkillSource) -> Result<&GitHubArchive> {
        let key = Self::archive_key(source);
        if !self.archives.contains_key(&key) {
            let client = remote_skill_client()?;
            let package = format!("{}/{}", source.owner, source.repo);
            let archive = fetch_github_archive(
                &client,
                &self.archive_cache_root,
                &source.owner,
                &source.repo,
                &key.reference,
                DEFAULT_ARCHIVE_BASE,
                &package,
            )?;
            self.archives.insert(key.clone(), archive);
        }
        Ok(self.archives.get(&key).expect("archive inserted"))
    }
}

fn update_library_skills_with_remote_updater(
    io: &'static dyn PackageIo,
    user_home: &Path,
    name_filter: Option<&str>,
    updater: &mut dyn SkillRemoteUpdater,
    mut on_progress: impl FnMut(SkillLibraryUpdateProgress),
) -> Result<SkillLibraryUpdateResult> {
    if let Some(name) = name_filter {
        validate_skill_name(name)?;
    }
    let skills_root = user_library_skills_root(user_home);
    let lock_path = skill_lock_path(user_home);
    let mut lock = read_skill_lock(io, user_home)?;
    let Some(skills) = lock_skills(&lock) else {
        return Ok(SkillLibraryUpdateResult {
            skills_root,
            lock_path,
            statuses: Vec::new(),
        });
    };
    let entries = skills
        .iter()
        .filter(|(name, _)| name_filter.is_none_or(|filter| name.as_str() == filter))
        .map(|(name, entry)| (name.clone(), entry.clone()))
        .collect::<Vec<_>>();
    on_progress(SkillLibraryUpdateProgress::Started {
        total: entries.len(),
    });

    let mut statuses = Vec::new();
    let mut lock_changed = false;
    for (name, entry) in entries {
        let Some(source) = LockedRemoteSkillSource::from_lock_entry(&name, &entry) else {
            let status = SkillLibraryUpdateStatus {
                name,
                status: SkillLibraryUpdateState::Skipped,
                previous_hash: None,
                latest_hash: None,
                reason: Some("lock entry is not a supported remote GitHub v3 skill source".into()),
            };
            on_progress(SkillLibraryUpdateProgress::Item(status.clone()));
            statuses.push(status);
            continue;
        };
        let previous_hash = source.skill_folder_hash.clone();
        let latest_hash = match updater.latest_hash(&source) {
            Ok(hash) => hash,
            Err(error) => {
                let status = SkillLibraryUpdateStatus {
                    name,
                    status: SkillLibraryUpdateState::Failed,
                    previous_hash: Some(previous_hash),
                    latest_hash: None,
                    reason: Some(error.to_string()),
                };
                on_progress(SkillLibraryUpdateProgress::Item(status.clone()));
                statuses.push(status);
                continue;
            }
        };
        if latest_hash == previous_hash {
            let status = SkillLibraryUpdateStatus {
                name,
                status: SkillLibraryUpdateState::Unchanged,
                previous_hash: Some(previous_hash),
                latest_hash: Some(latest_hash),
                reason: None,
            };
            on_progress(SkillLibraryUpdateProgress::Item(status.clone()));
            statuses.push(status);
            continue;
        }
        let destination = skills_root.join(&source.skill_name);
        let install_result = update_skill_destination(updater, &source, &destination);
        match install_result {
            Ok(()) => {
                refresh_updated_lock_entry(
                    &mut lock,
                    &source.skill_name,
                    &source.skill_path,
                    &latest_hash,
                )?;
                lock_changed = true;
                let status = SkillLibraryUpdateStatus {
                    name,
                    status: SkillLibraryUpdateState::Updated,
                    previous_hash: Some(previous_hash),
                    latest_hash: Some(latest_hash),
                    reason: None,
                };
                on_progress(SkillLibraryUpdateProgress::Item(status.clone()));
                statuses.push(status);
            }
            Err(error) => {
                let status = SkillLibraryUpdateStatus {
                    name,
                    status: SkillLibraryUpdateState::Failed,
                    previous_hash: Some(previous_hash),
                    latest_hash: Some(latest_hash),
                    reason: Some(error.to_string()),
                };
                on_progress(SkillLibraryUpdateProgress::Item(status.clone()));
                statuses.push(status);
            }
        }
    }
    if lock_changed {
        write_skill_lock(user_home, &lock)?;
    }
    Ok(SkillLibraryUpdateResult {
        skills_root,
        lock_path,
        statuses,
    })
}

#[derive(Debug, Clone)]
struct LockedRemoteSkillSource {
    skill_name: String,
    owner: String,
    repo: String,
    reference: String,
    skill_path: String,
    skill_folder_hash: String,
}

impl LockedRemoteSkillSource {
    fn from_lock_entry(name: &str, entry: &serde_json::Value) -> Option<Self> {
        let object = entry.as_object()?;
        let source_type = object
            .get("sourceType")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        if !source_type.eq_ignore_ascii_case("github") {
            return None;
        }
        let skill_path = normalize_locked_skill_directory(
            object
                .get("skillPath")
                .and_then(|value| value.as_str())
                .filter(|path| !path.is_empty())?,
        );
        let skill_folder_hash = object
            .get("skillFolderHash")
            .and_then(|value| value.as_str())
            .filter(|hash| !hash.is_empty())?
            .to_string();
        let reference = object
            .get("ref")
            .and_then(|value| value.as_str())
            .filter(|reference| !reference.is_empty())
            .unwrap_or("")
            .to_string();
        let (owner, repo) = object
            .get("sourceUrl")
            .and_then(|value| value.as_str())
            .and_then(github_owner_repo_from_url)
            .or_else(|| {
                object
                    .get("source")
                    .and_then(|value| value.as_str())
                    .and_then(github_owner_repo_from_ref)
            })?;
        Some(Self {
            skill_name: name.to_string(),
            owner,
            repo,
            reference,
            skill_path,
            skill_folder_hash,
        })
    }
}

fn normalize_locked_skill_directory(skill_path: &str) -> String {
    let normalized = skill_path.replace('\\', "/");
    let mut components = normalized.split('/').collect::<Vec<_>>();
    if components
        .last()
        .is_some_and(|component| component.eq_ignore_ascii_case(SKILL_ENTRYPOINT))
    {
        components.pop();
    }
    components.join("/")
}

fn locked_skill_file_path(skill_directory: &str) -> String {
    let normalized = skill_directory.replace('\\', "/");
    let directory = normalized.trim_end_matches('/');
    if directory.is_empty() {
        SKILL_ENTRYPOINT.to_string()
    } else {
        format!("{directory}/{SKILL_ENTRYPOINT}")
    }
}

fn github_owner_repo_from_url(url: &str) -> Option<(String, String)> {
    let url = reqwest::Url::parse(url).ok()?;
    match url.host_str()? {
        "github.com" | "www.github.com" => {}
        _ => return None,
    }
    let mut segments = url.path_segments()?;
    let owner = segments.next()?.to_string();
    let repo = segments.next()?.trim_end_matches(".git").to_string();
    if owner.is_empty() || repo.is_empty() {
        None
    } else {
        Some((owner, repo))
    }
}

fn github_owner_repo_from_ref(source: &str) -> Option<(String, String)> {
    if source.starts_with("http://") || source.starts_with("https://") {
        return github_owner_repo_from_url(source);
    }
    let mut parts = source.trim_end_matches('/').split('/');
    let owner = parts.next()?.to_string();
    let repo = parts.next()?.trim_end_matches(".git").to_string();
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
        None
    } else {
        Some((owner, repo))
    }
}

fn update_skill_destination(
    updater: &mut dyn SkillRemoteUpdater,
    source: &LockedRemoteSkillSource,
    destination: &Path,
) -> Result<()> {
    let parent = destination.parent().ok_or_else(|| {
        anyhow::anyhow!("skill destination {} has no parent", destination.display())
    })?;
    fs::create_dir_all(parent).with_context(|| format!("failed to create {}", parent.display()))?;
    let tmp = temp_skill_update_dir(&source.skill_name);
    let backup = temp_skill_update_dir(&format!("backup-{}", source.skill_name));
    if tmp.exists() {
        fs::remove_dir_all(&tmp).with_context(|| format!("failed to clear {}", tmp.display()))?;
    }
    if backup.exists() {
        fs::remove_dir_all(&backup)
            .with_context(|| format!("failed to clear {}", backup.display()))?;
    }
    fs::create_dir_all(&tmp).with_context(|| format!("failed to create {}", tmp.display()))?;
    let result = updater.install(source, &tmp).and_then(|()| {
        if !tmp.join(SKILL_ENTRYPOINT).is_file() {
            bail!(
                "updated remote skill '{}' did not contain {} at {}",
                source.skill_name,
                SKILL_ENTRYPOINT,
                source.skill_path
            );
        }
        record_install_metadata(&tmp, "remote")?;
        if destination.exists() {
            fs::rename(destination, &backup).with_context(|| {
                format!(
                    "failed to move current skill {} -> {}",
                    destination.display(),
                    backup.display()
                )
            })?;
        }
        if let Err(error) = fs::rename(&tmp, destination).with_context(|| {
            format!(
                "failed to install updated skill {} -> {}",
                tmp.display(),
                destination.display()
            )
        }) {
            if backup.exists() {
                let _ = fs::rename(&backup, destination);
            }
            return Err(error);
        }
        if backup.exists() {
            fs::remove_dir_all(&backup)
                .with_context(|| format!("failed to remove {}", backup.display()))?;
        }
        Ok(())
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&tmp);
        let _ = fs::remove_dir_all(&backup);
    }
    result
}

fn temp_skill_update_dir(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "holon-skill-update-{}-{}-{}",
        std::process::id(),
        label,
        uuid::Uuid::new_v4()
    ))
}

fn refresh_updated_lock_entry(
    lock: &mut serde_json::Value,
    name: &str,
    skill_directory: &str,
    latest_hash: &str,
) -> Result<()> {
    let skills = lock_skills_mut(lock)?;
    let Some(entry) = skills.get_mut(name).and_then(|value| value.as_object_mut()) else {
        bail!("skill lock entry '{name}' disappeared during update");
    };
    entry.insert(
        "skillFolderHash".into(),
        serde_json::Value::String(latest_hash.into()),
    );
    entry.insert(
        "skillPath".into(),
        serde_json::Value::String(locked_skill_file_path(skill_directory)),
    );
    entry.insert(
        "updatedAt".into(),
        serde_json::Value::String(chrono::Utc::now().to_rfc3339()),
    );
    Ok(())
}

fn hash_skill_folder(io: &'static dyn PackageIo, skill_dir: &Path) -> Result<String> {
    let mut files = Vec::new();
    collect_skill_files(io, skill_dir, skill_dir, &mut files)?;
    let mut hasher = Sha256::new();
    for (relative_path, path) in files {
        hasher.update(relative_path.to_string_lossy().as_bytes());
        hasher.update([0]);
        hasher.update(
            io.read(&path)
                .with_context(|| format!("failed to read {}", path.display()))?,
        );
        hasher.update([0]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn collect_skill_files(
    io: &'static dyn PackageIo,
    root: &Path,
    dir: &Path,
    files: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<()> {
    let mut entries = crate::read_dir(io, dir, |entries| {
        entries.collect::<std::io::Result<Vec<_>>>()
    })
    .with_context(|| format!("failed to read {}", dir.display()))??;
    entries.sort_by_key(|entry| entry.path());
    for entry in entries {
        let file_type = entry.file_type()?;
        let path = entry.path();
        if file_type.is_dir() {
            collect_skill_files(io, root, &path, files)?;
        } else if file_type.is_file() {
            let relative_path = path
                .strip_prefix(root)
                .with_context(|| {
                    format!(
                        "failed to compute relative path for {} under {}",
                        path.display(),
                        root.display()
                    )
                })?
                .to_path_buf();
            if relative_path == Path::new(INSTALL_METADATA_FILENAME) {
                continue;
            }
            files.push((relative_path, path));
        }
    }
    Ok(())
}

fn sync_skill_lock_entry(io: &'static dyn PackageIo, user_home: &Path, name: &str) -> Result<()> {
    validate_skill_name(name)?;
    let destination = user_library_skills_root(user_home).join(name);
    let mut lock = read_skill_lock(io, user_home)?;
    upsert_skill_lock_entry(&mut lock, name, &destination)?;
    write_skill_lock(user_home, &lock)
}

fn sync_remote_skill_lock_entries(
    io: &'static dyn PackageIo,
    user_home: &Path,
    installed_skills: &[RemoteSkillInstall],
) -> Result<()> {
    let skills_root = user_library_skills_root(user_home);
    let mut lock = read_skill_lock(io, user_home)?;
    let object = lock
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("skill lock must contain a JSON object"))?;
    let version = object
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or_default()
        .max(3);
    object.insert("version".into(), serde_json::Value::Number(version.into()));

    for installed in installed_skills {
        validate_skill_name(&installed.skill_name)?;
        let destination = skills_root.join(&installed.skill_name);
        let folder_hash = hash_skill_folder(io, &destination)?;
        upsert_remote_skill_lock_entry(&mut lock, installed, &folder_hash)?;
    }
    write_skill_lock(user_home, &lock)
}

fn upsert_remote_skill_lock_entry(
    lock: &mut serde_json::Value,
    installed: &RemoteSkillInstall,
    folder_hash: &str,
) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    let skills = lock_skills_mut(lock)?;
    let mut entry = skills
        .remove(&installed.skill_name)
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let installed_at = entry
        .get("installedAt")
        .and_then(|value| value.as_str())
        .unwrap_or(&now)
        .to_string();
    let source = format!("{}/{}", installed.owner, installed.repo);

    entry.insert("name".into(), installed.skill_name.clone().into());
    entry.insert("source".into(), source.clone().into());
    entry.insert("sourceType".into(), "github".into());
    entry.insert(
        "sourceUrl".into(),
        format!("https://github.com/{source}").into(),
    );
    entry.insert("ref".into(), installed.reference.clone().into());
    entry.insert(
        "skillPath".into(),
        locked_skill_file_path(&installed.skill_path).into(),
    );
    entry.insert("skillFolderHash".into(), folder_hash.into());
    entry.insert("installedAt".into(), installed_at.into());
    entry.insert("updatedAt".into(), now.into());
    skills.insert(
        installed.skill_name.clone(),
        serde_json::Value::Object(entry),
    );
    Ok(())
}

fn remove_skill_lock_entry(io: &'static dyn PackageIo, user_home: &Path, name: &str) -> Result<()> {
    let mut lock = read_skill_lock(io, user_home)?;
    remove_skill_lock_name(&mut lock, name);
    write_skill_lock(user_home, &lock)
}

fn skill_lock_path(user_home: &Path) -> PathBuf {
    user_home.join(SKILL_LOCK_FILENAME)
}

fn read_skill_lock(io: &'static dyn PackageIo, user_home: &Path) -> Result<serde_json::Value> {
    let path = skill_lock_path(user_home);
    if !path.exists() {
        return Ok(serde_json::json!({
            "version": 1,
            "skills": {},
        }));
    }
    let value: serde_json::Value = serde_json::from_slice(
        &io.read(&path)
            .with_context(|| format!("failed to read {}", path.display()))?,
    )
    .with_context(|| format!("failed to parse {}", path.display()))?;
    match value {
        serde_json::Value::Object(_) => Ok(value),
        _ => bail!("skill lock {} must contain a JSON object", path.display()),
    }
}

fn write_skill_lock(user_home: &Path, lock: &serde_json::Value) -> Result<()> {
    let path = skill_lock_path(user_home);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    fs::write(&path, serde_json::to_vec_pretty(lock)?)
        .with_context(|| format!("failed to write {}", path.display()))
}

fn lock_skills_mut(
    lock: &mut serde_json::Value,
) -> Result<&mut serde_json::Map<String, serde_json::Value>> {
    let object = lock
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("skill lock must contain a JSON object"))?;
    let skills = object
        .entry("skills")
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !skills.is_object() {
        *skills = serde_json::Value::Object(serde_json::Map::new());
    }
    Ok(skills.as_object_mut().expect("skills is an object"))
}

fn lock_skills(lock: &serde_json::Value) -> Option<&serde_json::Map<String, serde_json::Value>> {
    lock.get("skills").and_then(|value| value.as_object())
}

fn upsert_skill_lock_entry(
    lock: &mut serde_json::Value,
    name: &str,
    skill_dir: &Path,
) -> Result<()> {
    let metadata = fs::symlink_metadata(skill_dir)
        .with_context(|| format!("failed to inspect {}", skill_dir.display()))?;
    let path = if metadata.file_type().is_symlink() {
        fs::read_link(skill_dir)
            .with_context(|| format!("failed to read {}", skill_dir.display()))?
    } else {
        skill_dir.to_path_buf()
    };
    let source = if metadata.file_type().is_symlink() {
        "linked"
    } else {
        "local"
    };
    let skills = lock_skills_mut(lock)?;
    let mut entry = skills
        .remove(name)
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    entry.insert("name".into(), serde_json::Value::String(name.into()));
    entry.insert(
        "path".into(),
        serde_json::Value::String(path.to_string_lossy().to_string()),
    );
    entry.insert("source".into(), serde_json::Value::String(source.into()));
    entry.insert(
        "updated_at".into(),
        serde_json::Value::String(chrono::Utc::now().to_rfc3339()),
    );
    skills.insert(name.into(), serde_json::Value::Object(entry));
    Ok(())
}

fn remove_skill_lock_name(lock: &mut serde_json::Value, name: &str) {
    if let Ok(skills) = lock_skills_mut(lock) {
        skills.remove(name);
    }
}

fn locked_skill_names(lock: &serde_json::Value, name_filter: Option<&str>) -> BTreeSet<String> {
    lock_skills(lock)
        .into_iter()
        .flat_map(|skills| skills.keys())
        .filter(|name| name_filter.is_none_or(|filter| name.as_str() == filter))
        .cloned()
        .collect()
}

fn library_skill_dirs(
    io: &'static dyn PackageIo,
    skills_root: &Path,
    name_filter: Option<&str>,
) -> Result<BTreeMap<String, PathBuf>> {
    let mut skills = BTreeMap::new();
    let scan = crate::read_dir(io, skills_root, |read_dir| -> Result<()> {
        for child in read_dir {
            let child = child?;
            let file_type = child.file_type()?;
            if !file_type.is_dir() && !file_type.is_symlink() {
                continue;
            }
            let name = child.file_name().to_string_lossy().to_string();
            if name_filter.is_some_and(|filter| name != filter) {
                continue;
            }
            skills.insert(name, child.path());
        }
        Ok(())
    });
    match scan {
        Ok(scanned) => scanned?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", skills_root.display()));
        }
    }
    Ok(skills)
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InstalledSkillView {
    #[serde(flatten)]
    pub catalog: SkillCatalogEntry,
    pub install_mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_target: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

pub fn list_installed_skills(
    io: &'static dyn PackageIo,
    agent_home: &Path,
) -> Result<Vec<InstalledSkillView>> {
    let mut entries = Vec::new();
    for skills_root in existing_skill_roots(Some(agent_home), &SKILL_ROOT_SUFFIXES) {
        let root_id = skill_root_id_for_scope(SkillScope::Agent, &skills_root);
        let scan = crate::read_dir(io, &skills_root, |read_dir| -> Result<()> {
            for child in read_dir {
                let child = child?;
                let file_type = child.file_type()?;
                if !file_type.is_dir() && !file_type.is_symlink() {
                    continue;
                }
                let skill_name = child.file_name().to_string_lossy().to_string();
                let skill_path = child.path().join(SKILL_ENTRYPOINT);
                let catalog = if skill_path.is_file() {
                    let content = io.read_to_string(&skill_path).with_context(|| {
                        format!("failed to read installed skill {}", skill_path.display())
                    })?;
                    let parsed = parse_skill_metadata(&content);
                    SkillCatalogEntry {
                        skill_id: format!("{root_id}:{skill_name}"),
                        root_id: root_id.clone(),
                        skill_dir: skill_name.clone(),
                        name: parsed.name.unwrap_or_else(|| skill_name.clone()),
                        description: parsed
                            .description
                            .unwrap_or_else(|| first_body_paragraph(&content)),
                        path: skill_path,
                        scope: SkillScope::Agent,
                    }
                } else {
                    SkillCatalogEntry {
                        skill_id: format!("{root_id}:{skill_name}"),
                        root_id: root_id.clone(),
                        skill_dir: skill_name.clone(),
                        name: skill_name.clone(),
                        description: String::new(),
                        path: skill_path,
                        scope: SkillScope::Agent,
                    }
                };
                entries.push(installed_skill_view(io, catalog)?);
            }
            Ok(())
        });
        match scan {
            Ok(scanned) => scanned?,
            Err(error) => {
                warn!(target: "holon::skills::base", "skipping unreadable installed skill root {}: {error}", skills_root.display())
            }
        }
    }
    entries.sort_by(|left, right| {
        left.catalog
            .name
            .cmp(&right.catalog.name)
            .then_with(|| left.catalog.skill_id.cmp(&right.catalog.skill_id))
            .then_with(|| left.catalog.path.cmp(&right.catalog.path))
    });
    Ok(entries)
}

fn installed_skill_view(
    io: &'static dyn PackageIo,
    catalog: SkillCatalogEntry,
) -> Result<InstalledSkillView> {
    let skill_dir = catalog
        .path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("skill path {} has no parent", catalog.path.display()))?;
    let metadata = fs::symlink_metadata(skill_dir)
        .with_context(|| format!("failed to inspect {}", skill_dir.display()))?;
    let link_target = if metadata.file_type().is_symlink() {
        Some(
            fs::read_link(skill_dir)
                .with_context(|| format!("failed to read link {}", skill_dir.display()))?,
        )
    } else {
        None
    };
    let install_metadata = if link_target.is_none() {
        read_install_metadata(io, skill_dir)
    } else {
        None
    };
    let warning = link_target
        .as_ref()
        .and_then(|target| {
            let target_path = if target.is_absolute() {
                target.clone()
            } else {
                skill_dir
                    .parent()
                    .unwrap_or_else(|| Path::new(""))
                    .join(target)
            };
            if !target_path.exists() {
                Some(format!("link target does not exist: {}", target.display()))
            } else if !target_path.join(SKILL_ENTRYPOINT).is_file() {
                Some(format!(
                    "link target does not contain {}: {}",
                    SKILL_ENTRYPOINT,
                    target.display()
                ))
            } else {
                None
            }
        })
        .or_else(|| {
            if !catalog.path.is_file() {
                Some(format!(
                    "installed skill does not contain {}: {}",
                    SKILL_ENTRYPOINT,
                    skill_dir.display()
                ))
            } else {
                None
            }
        });
    Ok(InstalledSkillView {
        install_mode: if link_target.is_some() {
            "linked".into()
        } else if matches!(
            install_metadata
                .as_ref()
                .map(|metadata| metadata.install_mode.as_str()),
            Some("copied")
        ) {
            "copied".into()
        } else {
            "copied".into()
        },
        catalog,
        link_target,
        warning,
    })
}

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod test_support;

#[cfg(test)]
mod tests;
