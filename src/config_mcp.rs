//! `holon config connector` command family.
//!
//! Connector configuration is daemon-only (#5140): every subcommand forwards
//! to the connector management control routes and never edits
//! `$HOLON_HOME/config.json` locally. When the daemon is unreachable the
//! command fails with a non-zero exit and no local side effects; there is no
//! offline deferred-write mode. The ambient caller declaration is audit
//! provenance only; control-plane admission is the only authority.

use anyhow::{bail, Result};
use holon::{
    cli::{
        resolve_json_output, ConfigConnectorCommands, ConnectorBindingTarget,
        ConnectorCatalogOutputFormat, ConnectorPackageSourceArg, ConnectorSessionScope,
    },
    client::LocalClient,
    config::{
        AppConfig, ConnectorInstanceConfigFile, ConnectorPackageSource,
        ConnectorTransportConfigFile, McpEventBindingConfigFile, McpSessionScope,
    },
    mcp::packages::{
        is_official_catalog_origin, official_default_categories, validate_category_slug,
    },
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal;
use url::Url;

pub(super) async fn handle(
    remote_client: Option<LocalClient>,
    command: ConfigConnectorCommands,
    json: bool,
) -> Result<()> {
    // Fail closed on a malformed ambient caller context before any request
    // leaves this process; the declaration itself never authorizes.
    let caller = super::control_caller()?;
    let client = match remote_client {
        Some(client) => client.with_caller_agent_id(caller.clone())?,
        None => LocalClient::new(AppConfig::load()?)?.with_caller_agent_id(caller.clone())?,
    };
    if let ConfigConnectorCommands::Catalog {
        id,
        category,
        output,
    } = command
    {
        let resolved_output = resolve_json_output(json, output)?;
        if let Some(id) = id.as_deref() {
            super::mcp::validate_segment(id, "connector package id")?;
        }
        if let Some(category) = category.as_deref() {
            validate_category_slug(category)?;
        }
        let mut path = "/control/connector-packages/catalog".to_owned();
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if let Some(id) = id.as_deref() {
            query.append_pair("id", id);
        }
        if let Some(category) = category.as_deref() {
            query.append_pair("category", category);
        }
        let encoded = query.finish();
        if !encoded.is_empty() {
            path = format!("{path}?{encoded}");
        }
        let mut response = client.get_control_json(&path).await?;
        apply_catalog_category_compat_and_filter(&mut response, category.as_deref());
        let use_json = match resolved_output {
            ConnectorCatalogOutputFormat::Json => true,
            ConnectorCatalogOutputFormat::Text => false,
            ConnectorCatalogOutputFormat::Auto => {
                caller.is_some() || !std::io::stdout().is_terminal()
            }
        };
        if use_json {
            super::print_json(&response)?;
        } else {
            print!("{}", render_catalog_text(&response));
        }
        return Ok(());
    }
    let is_sync = matches!(command, ConfigConnectorCommands::Sync { .. });
    let response = forward(&client, command).await?;
    super::print_json(&response)?;
    if is_sync {
        ensure_sync_succeeded(&response)?;
    }
    Ok(())
}

/// Apply display-only official fallback categories when talking to an older
/// daemon that omits `categories`, and apply exact `--category` filtering on
/// the already-fetched list without issuing any extra network request.
fn apply_catalog_category_compat_and_filter(response: &mut Value, category: Option<&str>) {
    let official_origin = response
        .get("origin")
        .and_then(Value::as_str)
        .is_some_and(is_official_catalog_origin);
    let Some(connectors) = response.get_mut("connectors").and_then(Value::as_array_mut) else {
        return;
    };
    if official_origin {
        for row in connectors.iter_mut() {
            let Some(obj) = row.as_object_mut() else {
                continue;
            };
            let has_categories = obj
                .get("categories")
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty());
            if !has_categories {
                if let Some(id) = obj.get("id").and_then(Value::as_str) {
                    let fallback = official_default_categories(id);
                    if !fallback.is_empty() {
                        obj.insert("categories".to_owned(), json!(fallback));
                    }
                }
            }
        }
    }
    if let Some(slug) = category {
        connectors.retain(|row| {
            row.get("categories")
                .and_then(Value::as_array)
                .is_some_and(|cats| cats.iter().any(|c| c.as_str() == Some(slug)))
        });
    }
}

fn render_catalog_text(response: &Value) -> String {
    let mut out = String::new();
    if let Some(origin) = response.get("origin").and_then(Value::as_str) {
        out.push_str(&format!("Origin: {origin}\n"));
    }
    if let Some(notice) = response.get("upgrade_notice").and_then(Value::as_str) {
        out.push_str(&format!("Notice: {notice}\n"));
    }
    let connectors = response
        .get("connectors")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if connectors.is_empty() {
        out.push_str("No matching connector packages.\n");
        return out;
    }
    for row in connectors {
        let id = row.get("id").and_then(Value::as_str).unwrap_or("");
        let name = row.get("name").and_then(Value::as_str).unwrap_or(id);
        let protocol = row.get("protocol").and_then(Value::as_str).unwrap_or("");
        let latest = row
            .get("latest_version")
            .and_then(Value::as_str)
            .unwrap_or("");
        let summary = row.get("summary").and_then(Value::as_str).unwrap_or("");
        let categories: Vec<&str> = row
            .get("categories")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        out.push_str(&format!("{id}  {name} ({protocol}, latest {latest})"));
        if !categories.is_empty() {
            out.push_str(&format!("  [categories: {}]", categories.join(", ")));
        }
        out.push('\n');
        if !summary.is_empty() {
            out.push_str(&format!("  {summary}\n"));
        }
    }
    out
}

fn ensure_sync_succeeded(response: &Value) -> Result<()> {
    let Some(instances) = response.get("instances").and_then(Value::as_array) else {
        return Ok(());
    };
    let failures: Vec<String> = instances
        .iter()
        .filter(|row| row.get("synced").and_then(Value::as_bool) != Some(true))
        .map(|row| {
            let connector_id = row
                .get("connector_id")
                .and_then(Value::as_str)
                .unwrap_or("<unknown>");
            let detail = row
                .get("error")
                .and_then(|err| err.get("message").and_then(Value::as_str))
                .unwrap_or("schema sync failed");
            format!("{connector_id}: {detail}")
        })
        .collect();
    if failures.is_empty() {
        return Ok(());
    }
    bail!(
        "connector sync failed for {} connector(s): {}",
        failures.len(),
        failures.join("; ")
    );
}

async fn forward(client: &LocalClient, command: ConfigConnectorCommands) -> Result<Value> {
    match command {
        ConfigConnectorCommands::List => client.get_control_json("/control/connectors").await,
        ConfigConnectorCommands::Show { connector_id } => {
            super::mcp::validate_segment(&connector_id, "connector ID")?;
            client
                .get_control_json(&control_path(&["connectors", &connector_id]))
                .await
        }
        ConfigConnectorCommands::Sync { connector_id } => {
            if let Some(id) = connector_id.as_deref() {
                super::mcp::validate_segment(id, "connector ID")?;
            }
            client
                .post_local_discovery_json(
                    "/control/connectors",
                    &json!({ "connector_id": connector_id }),
                )
                .await
        }
        ConfigConnectorCommands::Add {
            connector_id: installation_id,
            mcp_stdio,
            mcp_http,
            openapi,
            graphql,
            jsonrpc,
            package,
            source: package_source,
            config,
            schema_url,
            headers,
            disabled,
            description,
            args,
            env,
            credential,
            min_poll_interval_ms,
            connect_timeout_ms,
            request_timeout_ms,
            close_timeout_ms,
            idle_ttl_secs,
            session_scope,
            exclusive_keys,
        } => {
            super::mcp::validate_segment(&installation_id, "connector ID")?;
            let transport = match (mcp_stdio, mcp_http, openapi, graphql, jsonrpc, package) {
                (Some(program), None, None, None, None, None) => {
                    ConnectorTransportConfigFile::Stdio { program, args }
                }
                (None, Some(url), None, None, None, None) => {
                    ConnectorTransportConfigFile::StreamableHttp { url }
                }
                (None, None, Some(url), None, None, None) => {
                    ConnectorTransportConfigFile::Openapi {
                        url,
                        schema_url,
                        headers: parse_pairs(&headers, "--header", str::to_owned)?,
                    }
                }
                (None, None, None, Some(url), None, None) => {
                    ConnectorTransportConfigFile::Graphql { url }
                }
                (None, None, None, None, Some(url), None) => {
                    ConnectorTransportConfigFile::Jsonrpc { url, schema_url }
                }
                (None, None, None, None, None, Some(package_spec)) => {
                    let package_spec = package_spec.trim();
                    let (package_id, version) = package_spec
                        .split_once('@')
                        .ok_or_else(|| anyhow::anyhow!("--package expects ID@VERSION"))?;
                    if package_id.is_empty() || version.is_empty() {
                        bail!("--package expects a non-empty ID and VERSION");
                    }
                    // The add path registers an instance from a package that
                    // must already be installed; the daemon fails closed when
                    // the exact version is missing or corrupted. MCP packages
                    // always start with allow_launch = false.
                    ConnectorTransportConfigFile::Package {
                        source: match package_source {
                            ConnectorPackageSourceArg::Official => ConnectorPackageSource::Official,
                            ConnectorPackageSourceArg::Custom => ConnectorPackageSource::Custom,
                        },
                        id: package_id.to_owned(),
                        version: version.to_owned(),
                        protocol: None,
                        mcp_transport: None,
                        config: parse_pairs(&config, "--config", str::to_owned)?,
                        allow_launch: false,
                    }
                }
                _ => bail!("specify exactly one connector transport"),
            };
            let installation = ConnectorInstanceConfigFile {
                // The daemon keeps a previously disabled definition disabled
                // on overwrite; `--disabled` always disables.
                enabled: !disabled,
                description,
                transport,
                credential_profile: credential,
                env: parse_pairs(&env, "--env", |raw| raw.to_string())?,
                min_poll_interval_ms,
                connect_timeout_ms,
                request_timeout_ms,
                close_timeout_ms,
                idle_ttl_secs,
                session_scope: session_scope.map(|scope| match scope {
                    ConnectorSessionScope::PerAgent => McpSessionScope::PerAgent,
                    ConnectorSessionScope::Shared => McpSessionScope::Shared,
                }),
                poll_scope: None,
                exclusive_keys,
            };
            let path = control_path(&["connectors", &installation_id]);
            if installation.enabled && installation.transport.is_mcp() {
                client.put_local_discovery_json(&path, &installation).await
            } else {
                client.put_control_json(&path, &installation).await
            }
        }
        ConfigConnectorCommands::Enable { connector_id } => {
            set_enabled(client, &connector_id, true).await
        }
        ConfigConnectorCommands::Disable { connector_id } => {
            set_enabled(client, &connector_id, false).await
        }
        ConfigConnectorCommands::ApproveLaunch {
            connector_id,
            revoke,
        } => {
            super::mcp::validate_segment(&connector_id, "connector ID")?;
            client
                .put_control_json(
                    &control_path(&["connectors", &connector_id, "launch-approval"]),
                    &json!({ "allow_launch": !revoke }),
                )
                .await
        }
        ConfigConnectorCommands::Remove { connector_id } => {
            super::mcp::validate_segment(&connector_id, "connector ID")?;
            client
                .delete_control_json(&control_path(&["connectors", &connector_id]), &json!({}))
                .await
        }
        ConfigConnectorCommands::Bind {
            target,
            tools,
            events,
            allow_args,
            delivery,
        } => {
            let path = binding_path(&target)?;
            let tools = if tools.is_empty() && events.is_empty() {
                vec!["*".to_owned()]
            } else {
                tools
            };
            let allowed_arguments = parse_pairs(&allow_args, "--allow-arg", |raw| {
                serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.into()))
            })?;
            let allowed_delivery: Vec<String> = delivery
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let event_bindings: Vec<_> = events
                .into_iter()
                .map(|event_name| McpEventBindingConfigFile {
                    event_name,
                    allowed_arguments: allowed_arguments.clone(),
                    allowed_delivery: allowed_delivery.clone(),
                })
                .collect();
            client
                .put_control_json(&path, &json!({ "tools": tools, "events": event_bindings }))
                .await
        }
        ConfigConnectorCommands::Unbind {
            target,
            tools,
            events,
        } => {
            let path = binding_path(&target)?;
            client
                .delete_control_json(&path, &json!({ "tools": tools, "events": events }))
                .await
        }
        ConfigConnectorCommands::Normalize => {
            client
                .post_control_json("/control/connectors/normalize", &json!({}))
                .await
        }
        ConfigConnectorCommands::Catalog { .. } => {
            unreachable!("catalog command is handled directly in handle()")
        }
        ConfigConnectorCommands::Install { id, version } => {
            super::mcp::validate_segment(&id, "connector package id")?;
            client
                .post_control_json(
                    "/control/connector-packages/install",
                    &json!({ "id": id, "version": version }),
                )
                .await
        }
        ConfigConnectorCommands::Import {
            id,
            version,
            base_url,
            file,
            stdin,
            url,
            name,
            summary,
            auth,
        } => {
            super::mcp::validate_segment(&id, "connector package id")?;
            super::mcp::validate_segment(&version, "connector package version")?;
            let document = if stdin {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)?;
                Some(text)
            } else {
                None
            };
            client
                .post_control_json(
                    "/control/connector-packages/import",
                    &json!({
                        "id": id,
                        "version": version,
                        "baseUrl": base_url,
                        "file": file,
                        "document": document,
                        "url": url,
                        "name": name,
                        "summary": summary,
                        "authType": auth,
                    }),
                )
                .await
        }
        ConfigConnectorCommands::Export {
            id,
            version,
            source,
            out,
        } => {
            super::mcp::validate_segment(&id, "connector package id")?;
            super::mcp::validate_segment(&version, "connector package version")?;
            let source = match source {
                ConnectorPackageSourceArg::Official => "official",
                ConnectorPackageSourceArg::Custom => "custom",
            };
            let target = std::path::Path::new(&out);
            if target.exists() {
                bail!("export target '{out}' already exists; pass a new directory");
            }
            let path = control_path(&["connector-packages", source, &id, &version, "export"]);
            let export = client.get_control_json(&path).await?;
            write_export_files(&export, target)?;
            let files: Vec<&str> = export["files"]
                .as_array()
                .map(|files| {
                    files
                        .iter()
                        .filter_map(|file| file["path"].as_str())
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({
                "source": source,
                "id": id,
                "version": version,
                "out": out,
                "files": files,
            }))
        }
        ConfigConnectorCommands::Installed => {
            client.get_control_json("/control/connector-packages").await
        }
        ConfigConnectorCommands::Uninstall {
            id,
            version,
            source,
        } => {
            super::mcp::validate_segment(&id, "connector package id")?;
            let source = match source {
                ConnectorPackageSourceArg::Official => "official",
                ConnectorPackageSourceArg::Custom => "custom",
            };
            super::mcp::validate_segment(&version, "connector package version")?;
            let path = control_path(&["connector-packages", source, &id, &version]);
            client.delete_control_json(&path, &json!({})).await
        }
        ConfigConnectorCommands::Upgrade {
            connector_id,
            to,
            latest,
            confirm,
            confirm_target,
            confirm_auth,
            credential,
            allow_operations,
            confirm_command,
            confirm_args,
            confirm_permissions,
            confirm_credentials,
            confirm_bindings,
            config,
        } => {
            super::mcp::validate_segment(&connector_id, "connector ID")?;
            let config = if config.is_empty() {
                None
            } else {
                Some(parse_pairs(&config, "--config", str::to_owned)?)
            };
            let confirm_args = confirm_command.as_ref().map(|_| confirm_args);
            switch_request(
                client,
                "upgrade",
                &connector_id,
                &json!({
                    "to": to,
                    "latest": latest,
                    "confirm": confirm,
                    "confirm_target": confirm_target,
                    "confirm_auth": confirm_auth,
                    "credential": credential,
                    "allow_operations": allow_operations,
                    "confirm_command": confirm_command,
                    "confirm_args": confirm_args,
                    "confirm_permissions": confirm_permissions,
                    "confirm_credentials": confirm_credentials,
                    "confirm_bindings": confirm_bindings,
                    "config": config,
                }),
            )
            .await
        }
        ConfigConnectorCommands::Rollback {
            connector_id,
            to,
            confirm,
            confirm_target,
            confirm_auth,
            credential,
            allow_operations,
            confirm_command,
            confirm_args,
            confirm_permissions,
            confirm_credentials,
            confirm_bindings,
            config,
        } => {
            super::mcp::validate_segment(&connector_id, "connector ID")?;
            let config = if config.is_empty() {
                None
            } else {
                Some(parse_pairs(&config, "--config", str::to_owned)?)
            };
            let confirm_args = confirm_command.as_ref().map(|_| confirm_args);
            switch_request(
                client,
                "rollback",
                &connector_id,
                &json!({
                    "to": to,
                    "confirm": confirm,
                    "confirm_target": confirm_target,
                    "confirm_auth": confirm_auth,
                    "credential": credential,
                    "allow_operations": allow_operations,
                    "confirm_command": confirm_command,
                    "confirm_args": confirm_args,
                    "confirm_permissions": confirm_permissions,
                    "confirm_credentials": confirm_credentials,
                    "confirm_bindings": confirm_bindings,
                    "config": config,
                }),
            )
            .await
        }
    }
}

async fn switch_request(
    client: &LocalClient,
    operation: &str,
    connector_id: &str,
    body: &Value,
) -> Result<Value> {
    let path = control_path(&["connectors", connector_id, operation]);
    client.post_control_json(&path, body).await
}

/// Write exported package files (version-local paths plus base64 bytes from
/// the control plane) into a new directory. Paths are checked defensively
/// before any write; content is declarative package data only.
fn write_export_files(export: &Value, target: &std::path::Path) -> Result<()> {
    use anyhow::Context as _;
    use base64::Engine as _;
    let files = export["files"]
        .as_array()
        .context("export response lists no files")?;
    for file in files {
        let relative = file["path"].as_str().context("export file has no path")?;
        for segment in relative.split('/') {
            if segment.is_empty() || segment == "." || segment == ".." || segment.starts_with('.') {
                bail!("export file path '{relative}' is unsafe");
            }
        }
        let encoded = file["bytes"].as_str().context("export file has no bytes")?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .context("export file bytes are not valid base64")?;
        let path = target.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("export directory {}", parent.display()))?;
        }
        std::fs::write(&path, bytes).with_context(|| format!("export file {}", path.display()))?;
    }
    Ok(())
}

async fn set_enabled(client: &LocalClient, connector_id: &str, enabled: bool) -> Result<Value> {
    super::mcp::validate_segment(connector_id, "connector ID")?;
    client
        .put_control_json(
            &control_path(&["connectors", connector_id, "enabled"]),
            &json!({ "enabled": enabled }),
        )
        .await
}

fn control_path(segments: &[&str]) -> String {
    // This origin is never sent; the client chooses the daemon transport.
    let mut url = Url::parse("http://localhost/control").expect("valid static control URL");
    url.path_segments_mut()
        .expect("static control URL has path segments")
        .extend(segments.iter().copied());
    url.path().to_owned()
}

fn binding_path(target: &ConnectorBindingTarget) -> Result<String> {
    match (
        target.agent.as_deref(),
        target.connector.as_deref(),
        target.agent_id.as_deref(),
        target.installation_id.as_deref(),
    ) {
        (Some(agent), Some(id), None, None) | (None, None, Some(agent), Some(id)) => {
            super::mcp::validate_segment(agent, "agent ID")?;
            super::mcp::validate_segment(id, "connector ID")?;
            Ok(control_path(&[
                "agents",
                agent,
                "connectors",
                id,
                "binding",
            ]))
        }
        _ => bail!(
            "specify --agent and --connector together, or use both legacy positional arguments"
        ),
    }
}

fn parse_pairs<T>(
    pairs: &[String],
    flag: &str,
    parse: impl Fn(&str) -> T,
) -> Result<BTreeMap<String, T>> {
    let mut values = BTreeMap::new();
    for pair in pairs {
        let Some((key, raw)) = pair.split_once('=') else {
            bail!("{flag} requires KEY=VALUE");
        };
        if key.is_empty() || key.chars().any(|c| c.is_whitespace() || c.is_control()) {
            bail!("{flag} has an invalid key");
        }
        if values.insert(key.into(), parse(raw)).is_some() {
            bail!("{flag} contains a duplicate key");
        }
    }
    Ok(values)
}

#[cfg(test)]
mod tests;
