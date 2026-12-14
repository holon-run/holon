use super::*;
use axum::extract::Query;

const USER_GLOBAL_LIBRARY_LABEL: &str = "user_global";

fn effective_user_home_dir(state: &AppState) -> Result<PathBuf> {
    state
        .host
        .config()
        .user_home_dir
        .clone()
        .or_else(|| crate::agent_template::user_home_dir().ok())
        .ok_or_else(|| anyhow!("HOME is not set; cannot resolve user-global skills"))
}

pub async fn list_skills(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_remote_access(&headers, &state).map_err(authentication_error_response)?;
    let skills = state
        .host
        .operator_agent_skills_view(&agent_id)
        .await
        .map_err(agent_access_error)?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": agent_id,
        "skills": skills.discoverable_skills,
        "catalog_only_roots": skills.catalog_only_roots,
    })))
}

pub async fn install_skill(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<crate::types::InstallSkillRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let agent_home = runtime.agent_home();
    let user_home = effective_user_home_dir(&state).map_err(error_response)?;
    let kind = request.kind.clone();
    let writer = state
        .host
        .context_resources()
        .begin_path_write({
            let mut paths = crate::skills::user_global_skill_root_candidates(&user_home);
            paths.push(agent_home.clone());
            paths
        })
        .map_err(error_response)?;
    let skill_name = tokio::task::spawn_blocking(move || {
        writer.enter_physical()?;
        let _writer = writer;
        crate::skills::install_skill_with_user_home(&agent_home, Some(&user_home), &kind)
    })
    .await
    .map_err(|err| error_response(anyhow!("skill install worker failed: {err}")))?
    .map_err(skill_install_error_response)?;
    runtime
        .append_audit_event(
            "skill_installed",
            json!({
                "target_agent_id": agent_id,
                "skill_name": skill_name,
                "kind": request.kind,
            }),
        )
        .await
        .map_err(error_response)?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": agent_id,
        "skill_name": skill_name,
        "compat": "install",
    })))
}

pub async fn add_skill_to_catalog(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<crate::types::AddSkillRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let user_home = effective_user_home_dir(&state).map_err(error_response)?;
    let writer = state
        .host
        .context_resources()
        .begin_path_write(crate::skills::user_global_skill_root_candidates(&user_home))
        .map_err(error_response)?;
    let skill_name = tokio::task::spawn_blocking(move || {
        writer.enter_physical()?;
        let _writer = writer;
        crate::skills::add_library_skill(&user_home, &request.kind)
    })
    .await
    .map_err(|err| error_response(anyhow!("skill install worker failed: {err}")))?
    .map_err(skill_install_error_response)?;
    Ok(Json(json!({
        "ok": true,
        "skill_name": skill_name,
        "library": USER_GLOBAL_LIBRARY_LABEL,
    })))
}

pub async fn remove_skill_from_catalog(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<crate::types::RemoveSkillRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let user_home = effective_user_home_dir(&state).map_err(error_response)?;
    let _writer = state
        .host
        .context_resources()
        .begin_path_write(crate::skills::user_global_skill_root_candidates(&user_home))
        .map_err(error_response)?;
    _writer.enter_physical().map_err(error_response)?;
    crate::skills::remove_library_skill(&user_home, &request.name).map_err(error_response)?;
    Ok(Json(json!({
        "ok": true,
        "skill_name": request.name,
        "library": USER_GLOBAL_LIBRARY_LABEL,
    })))
}

pub async fn reconcile_skill_catalog(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<crate::types::ReconcileSkillRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let user_home = effective_user_home_dir(&state).map_err(error_response)?;
    let _writer = state
        .host
        .context_resources()
        .begin_path_write(crate::skills::user_global_skill_root_candidates(&user_home))
        .map_err(error_response)?;
    _writer.enter_physical().map_err(error_response)?;
    let result = crate::skills::reconcile_library_skills(&user_home, request.name.as_deref())
        .map_err(error_response)?;
    Ok(Json(json!({
        "ok": true,
        "library": USER_GLOBAL_LIBRARY_LABEL,
        "result": result
    })))
}

pub async fn refresh_skill_catalog(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let user_home = effective_user_home_dir(&state).map_err(error_response)?;
    let _writer = state
        .host
        .context_resources()
        .begin_path_write(crate::skills::user_global_skill_root_candidates(&user_home))
        .map_err(error_response)?;
    _writer.enter_physical().map_err(error_response)?;
    let roots = crate::skills::existing_skill_roots(
        Some(&user_home),
        &crate::skills::COMPAT_SKILL_ROOT_SUFFIXES,
    )
    .into_iter()
    .map(|root| {
        crate::skills::skill_root_registration(
            crate::types::SkillRootSourceKind::UserGlobal,
            None,
            root,
        )
    })
    .collect::<Vec<_>>();

    let mut registry = state.skills_registry.write().await;
    registry
        .sync_effective_roots(roots.clone())
        .map_err(error_response)?;
    registry.rescan();
    let catalog = registry.catalog_for_roots(&roots, None);
    Ok(Json(json!({
        "ok": true,
        "library": USER_GLOBAL_LIBRARY_LABEL,
        "catalog": catalog,
    })))
}

pub async fn update_skill_catalog(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<crate::types::UpdateSkillRequest>,
) -> Result<axum::response::Response, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    jobs::create_skill_update_job(state, request).await
}

pub async fn check_skill_catalog(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<crate::types::CheckSkillRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let user_home = effective_user_home_dir(&state).map_err(error_response)?;
    let result = crate::skills::check_library_skills(&user_home, request.name.as_deref())
        .map_err(error_response)?;
    Ok(Json(json!({
        "ok": true,
        "library": USER_GLOBAL_LIBRARY_LABEL,
        "result": result,
    })))
}

pub async fn enable_skill(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<crate::types::EnableSkillRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let agent_home = runtime.agent_home();
    let user_home = effective_user_home_dir(&state).map_err(error_response)?;
    let _writer = state
        .host
        .context_resources()
        .begin_path_write(vec![agent_home.clone()])
        .map_err(error_response)?;
    _writer.enter_physical().map_err(error_response)?;
    let skill_name = crate::skills::enable_agent_skill(
        &agent_home,
        Some(&user_home),
        &request.name,
        &request.mode,
    )
    .map_err(skill_install_error_response)?;
    runtime
        .append_audit_event(
            "skill_enabled",
            json!({
                "target_agent_id": agent_id,
                "skill_name": skill_name,
                "mode": request.mode,
            }),
        )
        .await
        .map_err(error_response)?;
    Ok(Json(json!({
        "ok": true,
        "agent_id": agent_id,
        "skill_name": skill_name,
    })))
}

pub async fn uninstall_skill(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<crate::types::UninstallSkillRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    disable_or_uninstall_skill(agent_id, state, headers, request.name, true).await
}

pub async fn disable_skill(
    Path(agent_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<crate::types::DisableSkillRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    disable_or_uninstall_skill(agent_id, state, headers, request.name, false).await
}

async fn disable_or_uninstall_skill(
    agent_id: String,
    state: Arc<AppState>,
    headers: HeaderMap,
    skill_name: String,
    compat_uninstall: bool,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    authorize_control(&headers, &state).map_err(authentication_error_response)?;
    let runtime = state
        .host
        .get_operator_agent(&agent_id)
        .await
        .map_err(agent_access_error)?;
    let discovery = state
        .host
        .operator_agent_skill_discovery_context(&agent_id)
        .map_err(agent_access_error)?;
    let agent_home = runtime.agent_home();
    let _writer = state
        .host
        .context_resources()
        .begin_path_write(vec![agent_home.clone()])
        .map_err(error_response)?;
    _writer.enter_physical().map_err(error_response)?;

    let outcome = if compat_uninstall {
        crate::skills::uninstall_agent_skill_with_context(
            discovery.visibility,
            discovery.user_home.as_deref(),
            &agent_home,
            discovery.workspace_anchor.as_deref(),
            &skill_name,
        )
    } else {
        crate::skills::disable_agent_skill_with_context(
            discovery.visibility,
            discovery.user_home.as_deref(),
            &agent_home,
            discovery.workspace_anchor.as_deref(),
            &skill_name,
        )
    }
    .map_err(|error| skill_disable_error_response(&agent_id, compat_uninstall, error))?;

    let still_effective = outcome.remaining_effective_source.is_some();
    let audit_event_kind = if compat_uninstall {
        "skill_uninstalled"
    } else {
        "skill_disabled"
    };
    let mut audit_payload = json!({
        "target_agent_id": agent_id,
        "skill_name": skill_name,
        "removed_path": outcome.removed_path.to_string_lossy().to_string(),
        "still_effective": still_effective,
    });
    if let Some(remaining) = outcome.remaining_effective_source.as_ref() {
        audit_payload["remaining_effective_scope"] = json!(remaining.scope);
    }
    runtime
        .append_audit_event(audit_event_kind, audit_payload)
        .await
        .map_err(error_response)?;

    let mut response = json!({
        "ok": true,
        "agent_id": agent_id,
        "skill_name": skill_name,
        "removed_path": outcome.removed_path.to_string_lossy().to_string(),
        "still_effective": still_effective,
    });
    if compat_uninstall {
        response["compat"] = json!("uninstall");
    }
    if let Some(remaining) = outcome.remaining_effective_source.as_ref() {
        response["remaining_effective_source"] = json!(remaining);
        response["remaining_sources"] = json!(&outcome.remaining_sources);
        response["warning"] = json!(format_remaining_effective_warning(
            &agent_id,
            &skill_name,
            remaining,
            &outcome.remaining_sources,
        ));
    }
    Ok(Json(response))
}

fn format_remaining_effective_warning(
    agent_id: &str,
    skill_name: &str,
    effective: &crate::skills::EffectiveSkillSource,
    sources: &[crate::skills::EffectiveSkillSource],
) -> String {
    let has_user_fallback = sources
        .iter()
        .any(|source| source.scope == crate::types::SkillScope::UserGlobal)
        && effective.scope == crate::types::SkillScope::Workspace;
    let source_desc = match effective.scope {
        crate::types::SkillScope::Workspace if has_user_fallback => format!(
            "workspace ({}) (a user library fallback also exists)",
            effective.path.display()
        ),
        crate::types::SkillScope::Workspace => {
            format!("workspace ({})", effective.path.display())
        }
        crate::types::SkillScope::UserGlobal => {
            format!("user (user_global, {})", effective.path.display())
        }
        crate::types::SkillScope::Agent => format!("agent ({})", effective.path.display()),
    };
    let follow_up = match effective.scope {
        crate::types::SkillScope::Workspace if has_user_fallback => format!(
            "Ask a project maintainer to remove the workspace skill if it is no longer needed (and run `holon skills remove {skill_name}` to remove the shared user library copy), or restrict usage in this agent's AGENTS.md (note: this does not revoke service access)."
        ),
        crate::types::SkillScope::Workspace => {
            "Ask a project maintainer to remove the workspace skill if the project no longer needs it, or restrict usage in this agent's AGENTS.md (note: this does not revoke service access).".to_string()
        }
        crate::types::SkillScope::UserGlobal => format!(
            "Run `holon skills remove {skill_name}` to remove it from the shared user library, or restrict usage in this agent's AGENTS.md (note: this does not revoke service access)."
        ),
        crate::types::SkillScope::Agent => {
            "Inspect the agent's skill directories to remove any remaining copy.".to_string()
        }
    };
    format!(
        "Removed the agent-local installation of '{skill_name}' for agent '{agent_id}', but '{skill_name}' is still effective from {source_desc} and is not completely disabled. Run `holon skills list --agent {agent_id}` to verify. {follow_up}"
    )
}

pub async fn skills_catalog(
    Query(params): Query<std::collections::HashMap<String, String>>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    authorize_remote_access(&headers, &state).map_err(authentication_error_response)?;

    let scope_filter = params.get("scope").and_then(|s| match s.as_str() {
        "agent" => Some(crate::types::SkillScope::Agent),
        "workspace" => Some(crate::types::SkillScope::Workspace),
        "user" => Some(crate::types::SkillScope::UserGlobal),
        "user_global" => Some(crate::types::SkillScope::UserGlobal),
        _ => None,
    });

    let user_home = effective_user_home_dir(&state).ok();
    let roots = crate::skills::existing_skill_roots(
        user_home.as_deref(),
        &crate::skills::COMPAT_SKILL_ROOT_SUFFIXES,
    )
    .into_iter()
    .map(|root| {
        crate::skills::skill_root_registration(
            crate::types::SkillRootSourceKind::UserGlobal,
            None,
            root,
        )
    })
    .collect::<Vec<_>>();

    let mut registry = state.skills_registry.write().await;
    registry
        .sync_effective_roots(roots.clone())
        .map_err(error_response)?;
    let catalog = registry.catalog_for_roots(&roots, scope_filter);
    Ok(Json(json!({
        "ok": true,
        "library": USER_GLOBAL_LIBRARY_LABEL,
        "catalog": catalog,
        "scope": scope_filter,
    })))
}

pub async fn skill_detail(
    Path(skill_id): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    authorize_remote_access(&headers, &state).map_err(authentication_error_response)?;

    // Parse skill_id to determine the search scope. Agent-scoped skill_ids
    // have the form `agent_home:{owner}:{hash}:{skill_name}`. Everything else
    // falls through to the user-global catalog.
    if let Some(agent_id) = parse_agent_owner_from_skill_id(&skill_id) {
        return agent_scoped_skill_detail(&agent_id, &skill_id, &state).await;
    }

    let user_home = effective_user_home_dir(&state).ok();
    let roots = crate::skills::existing_skill_roots(
        user_home.as_deref(),
        &crate::skills::COMPAT_SKILL_ROOT_SUFFIXES,
    )
    .into_iter()
    .map(|root| {
        crate::skills::skill_root_registration(
            crate::types::SkillRootSourceKind::UserGlobal,
            None,
            root,
        )
    })
    .collect::<Vec<_>>();

    let mut registry = state.skills_registry.write().await;
    registry
        .sync_effective_roots(roots.clone())
        .map_err(error_response)?;
    let Some(skill) = registry
        .catalog_for_roots(&roots, Some(crate::types::SkillScope::UserGlobal))
        .into_iter()
        .find(|entry| entry.skill_id == skill_id)
    else {
        return Err(not_found(format!("skill {skill_id} not found")));
    };
    let content = tokio::fs::read_to_string(&skill.path)
        .await
        .map_err(|error| error_response(error.into()))?;

    Ok(Json(json!({
        "ok": true,
        "library": USER_GLOBAL_LIBRARY_LABEL,
        "skill": skill,
        "content": content,
    })))
}

pub async fn agent_skill_detail(
    Path((agent_id, skill_id)): Path<(String, String)>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    authorize_remote_access(&headers, &state).map_err(authentication_error_response)?;
    agent_scoped_skill_detail(&agent_id, &skill_id, &state).await
}

/// If `skill_id` starts with `agent_home:{owner}:`, return the owner agent_id.
fn parse_agent_owner_from_skill_id(skill_id: &str) -> Option<String> {
    let rest = skill_id.strip_prefix("agent_home:")?;
    let owner = rest.split(':').next()?;
    if owner.is_empty() {
        None
    } else {
        Some(owner.to_string())
    }
}

async fn agent_scoped_skill_detail(
    agent_id: &str,
    skill_id: &str,
    state: &AppState,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let skills = state
        .host
        .operator_agent_skills_view(agent_id)
        .await
        .map_err(agent_access_error)?;
    let Some(skill) = skills
        .discoverable_skills
        .iter()
        .find(|entry| entry.skill_id == skill_id)
    else {
        return Err(not_found(format!("skill {skill_id} not found")));
    };
    let content = tokio::fs::read_to_string(&skill.path)
        .await
        .map_err(|error| error_response(error.into()))?;

    Ok(Json(json!({
        "ok": true,
        "skill": skill,
        "content": content,
    })))
}
