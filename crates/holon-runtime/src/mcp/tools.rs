//! Host-proxied on-demand `MCP Tools` (`tools/list`, `tools/call`) execution.
//!
//! By default (`idle_ttl_secs` omitted or `0`), tool calls remain ephemeral
//! (`connect -> call -> close`). When an installation configures a positive
//! `idle_ttl_secs`, tool calls route through `uxc_mcp::McpSessionPool` keyed by
//! `(scope, installation_id, config_and_credential_fingerprint)`.

use super::{
    credentials::{build_connect_options, build_connect_options_with_fingerprint},
    http_catalog, load_effective_mcp_config, schema, McpHostError, McpInstallationListResult,
    McpToolCallOutcome, McpToolListResult, McpToolSummary,
};
use crate::host::RuntimeHost;
use holon_config::{
    ConnectorConfigFile, ConnectorInstanceConfigFile, McpBindingError, McpSessionScope,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fmt::Write as _, time::Duration};
use uxc_mcp::{McpClient, McpSessionPolicy, McpTool};

pub(crate) fn agent_session_prefix(agent_id: &str) -> String {
    format!("agent:{agent_id}|")
}

fn installation_key_marker(installation_id: &str) -> String {
    format!("|inst:{installation_id}|")
}

fn session_scope_prefix(scope: McpSessionScope, agent_id: &str, installation_id: &str) -> String {
    match scope {
        McpSessionScope::PerAgent => format!("agent:{agent_id}|inst:{installation_id}|"),
        McpSessionScope::Shared => format!("shared|inst:{installation_id}|"),
    }
}

fn session_config_fingerprint(
    installation: &ConnectorInstanceConfigFile,
    credential_fingerprint: Option<&str>,
) -> String {
    let payload = json!({
        "transport": &installation.transport,
        "credential_profile": &installation.credential_profile,
        "credential_fingerprint": credential_fingerprint,
        "env": &installation.env,
        "connect_timeout_ms": installation.connect_timeout_ms(),
        "request_timeout_ms": installation.request_timeout_ms(),
        "close_timeout_ms": installation.close_timeout_ms(),
        "idle_ttl_secs": installation.idle_ttl_secs(),
        "session_scope": installation.session_scope().as_str(),
        "exclusive_keys": &installation.exclusive_keys,
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn build_session_policy(installation: &ConnectorInstanceConfigFile) -> McpSessionPolicy {
    McpSessionPolicy {
        idle_ttl: Some(Duration::from_secs(installation.idle_ttl_secs())),
        exclusive_keys: installation.exclusive_keys.clone(),
        cache_tools: true,
    }
}

async fn evict_installation_sessions(host: &RuntimeHost, installation_id: &str) {
    let marker = installation_key_marker(installation_id.trim());
    let _ = host
        .inner
        .mcp_host
        .session_pool
        .evict_matching(|key| key.contains(&marker))
        .await;
}

/// Evict pooled sessions that are no longer authorized after a grant resolution failure.
async fn evict_on_binding_error(
    host: &RuntimeHost,
    cfg: &ConnectorConfigFile,
    agent_id: &str,
    installation_id: &str,
    err: &McpBindingError,
) {
    let installation_id = installation_id.trim();
    match err {
        McpBindingError::SourceUnavailable(_) => {
            evict_installation_sessions(host, installation_id).await;
        }
        McpBindingError::GrantDenied(_) => {
            // If this agent has no remaining tool grants on the installation,
            // evict its per_agent session immediately.
            let agent_has_any_tool = cfg.bindings.iter().any(|g| {
                g.connector_id == installation_id
                    && g.matches_agent(agent_id)
                    && !g.tools.is_empty()
            });
            if !agent_has_any_tool {
                let prefix =
                    session_scope_prefix(McpSessionScope::PerAgent, agent_id, installation_id);
                let _ = host
                    .inner
                    .mcp_host
                    .session_pool
                    .evict_matching(|key| key.starts_with(&prefix))
                    .await;
            }
            // If no agent at all retains any tool grant on this installation,
            // also evict any shared session.
            let any_tool_grant = cfg
                .bindings
                .iter()
                .any(|g| g.connector_id == installation_id && !g.tools.is_empty());
            if !any_tool_grant {
                let shared_prefix =
                    session_scope_prefix(McpSessionScope::Shared, agent_id, installation_id);
                let _ = host
                    .inner
                    .mcp_host
                    .session_pool
                    .evict_matching(|key| key.starts_with(&shared_prefix))
                    .await;
            }
        }
        McpBindingError::AmbiguousSource { .. } => {}
    }
}

/// Evict any pooled session for `installation_id` whose scope or config/credential
/// fingerprint no longer matches the current effective configuration.
async fn evict_stale_installation_sessions(
    host: &RuntimeHost,
    installation_id: &str,
    scope: McpSessionScope,
    fingerprint: &str,
) {
    let marker = installation_key_marker(installation_id);
    let expected_scope_tag = match scope {
        McpSessionScope::PerAgent => "agent:",
        McpSessionScope::Shared => "shared|",
    };
    let expected_fp_suffix = format!("|fp:{fingerprint}");
    let _ = host
        .inner
        .mcp_host
        .session_pool
        .evict_matching(|key| {
            key.contains(&marker)
                && (!key.starts_with(expected_scope_tag) || !key.ends_with(&expected_fp_suffix))
        })
        .await;
}

pub(crate) fn list_installations(
    host: &RuntimeHost,
    agent_id: &str,
) -> Result<McpInstallationListResult, McpHostError> {
    let cfg = load_effective_mcp_config(host)?;
    Ok(McpInstallationListResult {
        agent_id: agent_id.to_string(),
        items: cfg.list_bound_instances(agent_id),
    })
}

async fn refresh_pooled_schema(
    host: &RuntimeHost,
    installation_id: &str,
    installation: &ConnectorInstanceConfigFile,
    session_key: &str,
    listed: Option<&[McpTool]>,
) -> Result<(), McpHostError> {
    let home = &host.config().home_dir;
    let pool = &host.inner.mcp_host.session_pool;
    let options = || {
        build_connect_options(
            home,
            installation_id,
            installation,
            host.inner.mcp_host.credential_lock.clone(),
        )
    };
    let fetched;
    let tools = match listed {
        Some(tools) => tools,
        None => {
            // Read through the pool so its tools/list_changed invalidation applies.
            fetched = pool
                .list_tools(
                    session_key,
                    options().await?,
                    build_session_policy(installation),
                )
                .await?;
            &fetched
        }
    };
    if schema::tools_need_refresh(home, installation_id, tools).unwrap_or(true) {
        let discovery = pool
            .discover(
                session_key,
                options().await?,
                build_session_policy(installation),
            )
            .await?;
        schema::write_tools(home, installation_id, installation, &discovery, tools)?;
    }
    Ok(())
}

async fn refresh_connected_schema(
    home: &std::path::Path,
    installation_id: &str,
    installation: &ConnectorInstanceConfigFile,
    client: &mut McpClient,
    listed: Option<&[McpTool]>,
) -> Result<(), McpHostError> {
    if schema::read_manifest(home, installation_id).is_ok_and(|manifest| manifest.is_some()) {
        return Ok(());
    }
    let discovery = client.discover().await?;
    let fetched;
    let tools = match listed {
        Some(tools) => tools,
        None => {
            fetched = client.list_tools().await?;
            &fetched
        }
    };
    schema::write_tools(home, installation_id, installation, &discovery, tools)?;
    Ok(())
}

fn log_refresh_failure(installation_id: &str, result: Result<(), McpHostError>) {
    if let Err(error) = result {
        tracing::warn!(installation_id, error = %error, "could not refresh local MCP schema");
    }
}

pub(crate) async fn list_tools(
    host: &RuntimeHost,
    agent_id: &str,
    installation_id: &str,
) -> Result<McpToolListResult, McpHostError> {
    let cfg = load_effective_mcp_config(host)?;
    let (installation, filter) = match cfg.resolve_tool_list_binding(agent_id, installation_id) {
        Ok(resolved) => resolved,
        Err(err) => {
            evict_on_binding_error(host, &cfg, agent_id, installation_id, &err).await;
            return Err(err.into());
        }
    };
    let installation_id = installation_id.trim();

    if !installation.transport.is_mcp() {
        let home = &host.config().home_dir;
        let http_catalog::Discovery {
            service, mut tools, ..
        } = http_catalog::discover(
            home,
            installation_id,
            installation,
            host.inner.mcp_host.credential_lock.clone(),
        )
        .await?;
        log_refresh_failure(
            installation_id,
            schema::write_http_catalog(home, installation_id, installation, service, &tools)
                .map_err(McpHostError::from),
        );
        if let Some(allowed) = filter {
            tools.retain(|tool| allowed.contains(&tool.name));
        }
        return Ok(McpToolListResult {
            installation_id: installation_id.to_string(),
            tools,
        });
    }

    let tools = if installation.idle_ttl_secs() > 0 {
        host.inner.mcp_host.ensure_session_reaper_started();
        let (options, credential_fingerprint) = build_connect_options_with_fingerprint(
            &host.config().home_dir,
            installation_id,
            installation,
            host.inner.mcp_host.credential_lock.clone(),
        )
        .await?;
        let scope = installation.session_scope();
        let fp = session_config_fingerprint(installation, credential_fingerprint.as_deref());
        evict_stale_installation_sessions(host, installation_id, scope, &fp).await;
        let session_key = format!(
            "{}fp:{fp}",
            session_scope_prefix(scope, agent_id, installation_id)
        );
        let policy = build_session_policy(installation);
        let tools = host
            .inner
            .mcp_host
            .session_pool
            .list_tools(&session_key, options, policy)
            .await?;
        log_refresh_failure(
            installation_id,
            refresh_pooled_schema(
                host,
                installation_id,
                installation,
                &session_key,
                Some(&tools),
            )
            .await,
        );
        tools
    } else {
        evict_installation_sessions(host, installation_id).await;
        let options = build_connect_options(
            &host.config().home_dir,
            installation_id,
            installation,
            host.inner.mcp_host.credential_lock.clone(),
        )
        .await?;
        let mut client = McpClient::connect(options).await?;
        let result = client.list_tools().await;
        if let Ok(tools) = &result {
            log_refresh_failure(
                installation_id,
                refresh_connected_schema(
                    &host.config().home_dir,
                    installation_id,
                    installation,
                    &mut client,
                    Some(tools),
                )
                .await,
            );
        }
        let _ = client.close().await;
        result?
    };

    let filtered = tools
        .into_iter()
        .filter(|tool| match &filter {
            None => true,
            Some(allowed) => allowed.contains(&tool.name),
        })
        .map(|tool| McpToolSummary {
            name: tool.name,
            title: tool.title,
            description: tool.description,
            input_schema: tool.input_schema,
            output_schema: tool.output_schema,
        })
        .collect();

    Ok(McpToolListResult {
        installation_id: installation_id.to_string(),
        tools: filtered,
    })
}

pub(crate) async fn call_tool(
    host: &RuntimeHost,
    agent_id: &str,
    installation_id: &str,
    tool_name: &str,
    arguments: Option<Value>,
) -> Result<McpToolCallOutcome, McpHostError> {
    if tool_name.trim().is_empty() {
        return Err(McpHostError::InvalidArguments(
            "tool_name must not be empty".to_string(),
        ));
    }
    if let Some(ref args) = arguments {
        if !args.is_object() {
            return Err(McpHostError::InvalidArguments(
                "tool arguments must be a JSON object".to_string(),
            ));
        }
    }

    let cfg = load_effective_mcp_config(host)?;
    let installation = match cfg.resolve_tool_binding(agent_id, installation_id, tool_name) {
        Ok(resolved) => resolved,
        Err(err) => {
            evict_on_binding_error(host, &cfg, agent_id, installation_id, &err).await;
            return Err(err.into());
        }
    };
    let installation_id = installation_id.trim();

    if !installation.transport.is_mcp() {
        let home = &host.config().home_dir;
        let result = http_catalog::invoke(
            home,
            installation_id,
            installation,
            tool_name,
            arguments.unwrap_or(Value::Null),
            host.inner.mcp_host.credential_lock.clone(),
        )
        .await?;
        log_refresh_failure(
            installation_id,
            async {
                if schema::read_manifest(home, installation_id)?.is_none() {
                    let http_catalog::Discovery { service, tools, .. } = http_catalog::discover(
                        home,
                        installation_id,
                        installation,
                        host.inner.mcp_host.credential_lock.clone(),
                    )
                    .await?;
                    schema::write_http_catalog(
                        home,
                        installation_id,
                        installation,
                        service,
                        &tools,
                    )?;
                }
                Ok(())
            }
            .await,
        );
        return Ok(McpToolCallOutcome {
            installation_id: installation_id.to_string(),
            tool_name: tool_name.to_string(),
            is_error: false,
            content: Vec::new(),
            structured_content: Some(result),
            meta: None,
        });
    }

    let outcome = if installation.idle_ttl_secs() > 0 {
        host.inner.mcp_host.ensure_session_reaper_started();
        let (options, credential_fingerprint) = build_connect_options_with_fingerprint(
            &host.config().home_dir,
            installation_id,
            installation,
            host.inner.mcp_host.credential_lock.clone(),
        )
        .await?;
        let scope = installation.session_scope();
        let fp = session_config_fingerprint(installation, credential_fingerprint.as_deref());
        evict_stale_installation_sessions(host, installation_id, scope, &fp).await;
        let session_key = format!(
            "{}fp:{fp}",
            session_scope_prefix(scope, agent_id, installation_id)
        );
        let policy = build_session_policy(installation);
        let outcome = host
            .inner
            .mcp_host
            .session_pool
            .call_tool(&session_key, options, policy, tool_name, arguments)
            .await?;
        log_refresh_failure(
            installation_id,
            refresh_pooled_schema(host, installation_id, installation, &session_key, None).await,
        );
        outcome
    } else {
        evict_installation_sessions(host, installation_id).await;
        let options = build_connect_options(
            &host.config().home_dir,
            installation_id,
            installation,
            host.inner.mcp_host.credential_lock.clone(),
        )
        .await?;
        let mut client = McpClient::connect(options).await?;
        let result = client.call_tool(tool_name, arguments).await;
        if result.is_ok() {
            log_refresh_failure(
                installation_id,
                refresh_connected_schema(
                    &host.config().home_dir,
                    installation_id,
                    installation,
                    &mut client,
                    None,
                )
                .await,
            );
        }
        let _ = client.close().await;
        result?
    };

    Ok(McpToolCallOutcome {
        installation_id: installation_id.to_string(),
        tool_name: tool_name.to_string(),
        is_error: outcome.is_error,
        content: outcome.content,
        structured_content: outcome.structured_content,
        meta: outcome.meta,
    })
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests {
    use super::*;
    use holon_config::ConnectorTransportConfigFile;
    use std::collections::BTreeMap;

    fn sample_installation() -> ConnectorInstanceConfigFile {
        ConnectorInstanceConfigFile {
            enabled: true,
            description: None,
            transport: ConnectorTransportConfigFile::Stdio {
                program: "/usr/local/bin/playwright-mcp".into(),
                args: vec!["--headless".into()],
            },
            credential_profile: Some("browser-auth".into()),
            env: BTreeMap::from([("TOKEN".into(), "{{secret}}".into())]),
            min_poll_interval_ms: None,
            connect_timeout_ms: None,
            request_timeout_ms: None,
            close_timeout_ms: None,
            idle_ttl_secs: Some(300),
            session_scope: Some(McpSessionScope::PerAgent),
            exclusive_keys: vec!["chrome:profile-a".into()],
        }
    }

    #[test]
    fn session_fingerprint_changes_on_config_or_credential_or_policy_edits() {
        let base = sample_installation();
        let fp_base = session_config_fingerprint(&base, Some("cred-hash-1"));

        let fp_cred_changed = session_config_fingerprint(&base, Some("cred-hash-2"));
        assert_ne!(fp_base, fp_cred_changed);

        let mut args_changed = base.clone();
        args_changed.transport = ConnectorTransportConfigFile::Stdio {
            program: "/usr/local/bin/playwright-mcp".into(),
            args: vec!["--headed".into()],
        };
        assert_ne!(
            fp_base,
            session_config_fingerprint(&args_changed, Some("cred-hash-1"))
        );

        let mut excl_changed = base.clone();
        excl_changed.exclusive_keys = vec!["chrome:profile-b".into()];
        assert_ne!(
            fp_base,
            session_config_fingerprint(&excl_changed, Some("cred-hash-1"))
        );

        let mut ttl_changed = base.clone();
        ttl_changed.idle_ttl_secs = Some(60);
        assert_ne!(
            fp_base,
            session_config_fingerprint(&ttl_changed, Some("cred-hash-1"))
        );

        // Session key never contains raw secret strings.
        assert!(!fp_base.contains("cred-hash-1"));
    }
}
