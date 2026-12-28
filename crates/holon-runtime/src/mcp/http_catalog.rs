//! Discovery and execution for schema-based HTTP connectors.

use super::{
    credentials::{schema_http_auth, unsupported_connector_credential_headers},
    McpHostError, McpToolSummary,
};
use holon_config::{
    validate_connector_request_header_name, ConnectorInstanceConfigFile,
    ConnectorTransportConfigFile,
};
use serde_json::{json, Value};
#[cfg(test)]
use std::sync::Arc;
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    time::Duration,
};
use uxc_client::{
    jsonrpc::JsonRpcAdapter, openapi::OpenAPIAdapter, ClientAuth, ClientError, ClientProtocol,
    ProtocolAdapter, ServiceInfo, UxcClient, UxcClientOptions,
};
use uxc_mcp::McpError;

#[derive(Debug)]
pub(super) struct Discovery {
    pub service: ServiceInfo,
    pub tools: Vec<McpToolSummary>,
    pub skipped_operations: BTreeMap<String, String>,
}

pub(super) async fn discover(
    home: &Path,
    id: &str,
    installation: &ConnectorInstanceConfigFile,
    credential_lock: super::credentials::CredentialLock,
) -> Result<Discovery, McpHostError> {
    installation
        .validate(id)
        .map_err(|error| McpHostError::InvalidArguments(error.to_string()))?;
    let (auth, package) = schema_http_auth(home, id, installation, credential_lock).await?;
    let timeout = Duration::from_millis(installation.request_timeout_ms());
    let protected = credential_header_names(&auth, package.as_deref())?;
    let (client, _schema_snapshot, openapi) = match &installation.transport {
        ConnectorTransportConfigFile::Openapi {
            url, schema_url, ..
        } => {
            let document = checked_openapi_document(url, schema_url.as_deref(), timeout).await?;
            let (client, snapshot) = snapshot_client(
                id,
                UxcClientOptions::new(ClientProtocol::OpenApi, url).with_timeout(timeout),
                &document,
            )
            .await?;
            (client, Some(snapshot), Some(document))
        }
        ConnectorTransportConfigFile::Package { .. } => {
            let package = package.expect("package verified during credential validation");
            match package.lock.protocol.as_str() {
                "openapi3" => {
                    let document = package_openapi_document(&package).await?;
                    let (client, snapshot) = snapshot_client(
                        id,
                        UxcClientOptions::new(
                            ClientProtocol::OpenApi,
                            package.lock.base_url.as_str(),
                        )
                        .with_timeout(timeout),
                        &document,
                    )
                    .await?;
                    (client, Some(snapshot), Some(document))
                }
                "graphql" => (
                    checked_client(
                        id,
                        UxcClientOptions::new(
                            ClientProtocol::GraphQl,
                            package.lock.base_url.as_str(),
                        )
                        .with_timeout(timeout)
                        .with_auth(auth),
                    )?,
                    None,
                    None,
                ),
                "jsonrpc" => {
                    let schema = package_openrpc_document(&package).await?;
                    let (client, snapshot) = snapshot_client(
                        id,
                        UxcClientOptions::new(
                            ClientProtocol::JsonRpc,
                            package.lock.base_url.as_str(),
                        )
                        .with_timeout(timeout),
                        &schema,
                    )
                    .await?;
                    (client, Some(snapshot), None)
                }
                _ => return Err(McpError::Configuration.into()),
            }
        }
        ConnectorTransportConfigFile::Jsonrpc { url, schema_url } => {
            let (client, snapshot) =
                anonymous_openrpc_catalog(id, url, schema_url.as_deref(), timeout).await?;
            (client, Some(snapshot), None)
        }
        ConnectorTransportConfigFile::Graphql { url } => (
            checked_client(
                id,
                UxcClientOptions::new(ClientProtocol::GraphQl, url)
                    .with_timeout(timeout)
                    .with_auth(auth),
            )?,
            None,
            None,
        ),
        _ => return Err(McpError::Configuration.into()),
    };
    let mut skipped_operations = openapi
        .as_ref()
        .map(unsupported_openapi_methods)
        .unwrap_or_default();
    let service = client.discover().await.map_err(classify_error)?;
    let tools = client
        .list_operations()
        .await
        .map_err(classify_error)?
        .into_iter()
        .filter_map(|operation| {
            if let Some(document) = &openapi {
                if let Err(reason) =
                    validate_openapi_operation(document, &operation.operation_id, &protected, None)
                {
                    skipped_operations.insert(operation.operation_id, reason);
                    return None;
                }
            }
            Some(McpToolSummary {
                name: operation.operation_id,
                title: Some(operation.display_name),
                description: operation.description,
                input_schema: operation.input_schema,
                output_schema: operation.output_schema,
            })
        })
        .collect();
    Ok(Discovery {
        service,
        tools,
        skipped_operations,
    })
}

pub(super) async fn invoke(
    home: &Path,
    id: &str,
    installation: &ConnectorInstanceConfigFile,
    tool: &str,
    arguments: Value,
    credential_lock: super::credentials::CredentialLock,
) -> Result<Value, McpHostError> {
    installation
        .validate(id)
        .map_err(|error| McpHostError::InvalidArguments(error.to_string()))?;
    let (auth, package) = schema_http_auth(home, id, installation, credential_lock).await?;
    let timeout = Duration::from_millis(installation.request_timeout_ms());
    let (client, _snapshot) = match &installation.transport {
        ConnectorTransportConfigFile::Openapi {
            url,
            schema_url,
            headers,
        } => {
            openapi_operation_parts(tool).map_err(McpHostError::InvalidArguments)?;
            let document = checked_openapi_document(url, schema_url.as_deref(), timeout).await?;
            validate_openapi_operation(
                &document,
                tool,
                &credential_header_names(&auth, None)?,
                None,
            )
            .map_err(McpHostError::InvalidArguments)?;
            let options = UxcClientOptions::new(ClientProtocol::OpenApi, url)
                .with_timeout(timeout)
                .with_request_headers(headers.clone().into_iter().collect())
                .with_auth(auth);
            let (client, snapshot) = snapshot_client(id, options, &document).await?;
            (client, Some(snapshot))
        }
        ConnectorTransportConfigFile::Package { .. } => {
            let package = package.expect("package verified during credential validation");
            match package.lock.protocol.as_str() {
                "openapi3" => {
                    openapi_operation_parts(tool).map_err(McpHostError::InvalidArguments)?;
                    let document = package_openapi_document(&package).await?;
                    let protected = credential_header_names(&auth, Some(&package))?;
                    validate_openapi_operation(&document, tool, &protected, Some(&arguments))
                        .map_err(McpHostError::InvalidArguments)?;
                    let options = UxcClientOptions::new(
                        ClientProtocol::OpenApi,
                        package.lock.base_url.as_str(),
                    )
                    .with_timeout(timeout)
                    .with_auth(auth);
                    let (client, snapshot) = snapshot_client(id, options, &document).await?;
                    (client, Some(snapshot))
                }
                "graphql" => {
                    // Only structured variables, never a raw GraphQL fragment.
                    if arguments.get("_select").is_some() {
                        return Err(McpHostError::InvalidArguments(
                            "raw GraphQL selection overrides are not supported".into(),
                        ));
                    }
                    (
                        checked_client(
                            id,
                            UxcClientOptions::new(
                                ClientProtocol::GraphQl,
                                package.lock.base_url.as_str(),
                            )
                            .with_timeout(timeout)
                            .with_auth(auth),
                        )?,
                        None,
                    )
                }
                "jsonrpc" => {
                    let schema = package_openrpc_document(&package).await?;
                    let methods = super::packages::openrpc_operation_inventory(&schema);
                    if !methods.contains_key(tool) {
                        return Err(McpHostError::InvalidArguments(format!(
                            "method '{tool}' is missing from the checked OpenRPC document"
                        )));
                    }
                    let options = UxcClientOptions::new(
                        ClientProtocol::JsonRpc,
                        package.lock.base_url.as_str(),
                    )
                    .with_timeout(timeout)
                    .with_auth(auth);
                    let (client, snapshot) = snapshot_client(id, options, &schema).await?;
                    (client, Some(snapshot))
                }
                _ => return Err(McpError::Configuration.into()),
            }
        }
        ConnectorTransportConfigFile::Jsonrpc { url, schema_url } => {
            let schema = checked_openrpc_document(url, schema_url.as_deref(), timeout).await?;
            let options = UxcClientOptions::new(ClientProtocol::JsonRpc, url)
                .with_timeout(timeout)
                .with_auth(auth);
            let (client, snapshot) = snapshot_client(id, options, &schema).await?;
            (client, Some(snapshot))
        }
        ConnectorTransportConfigFile::Graphql { url } => {
            // Only structured variables, never a raw GraphQL fragment.
            if arguments.get("_select").is_some() {
                return Err(McpHostError::InvalidArguments(
                    "raw GraphQL selection overrides are not supported".into(),
                ));
            }
            (
                checked_client(
                    id,
                    UxcClientOptions::new(ClientProtocol::GraphQl, url)
                        .with_timeout(timeout)
                        .with_auth(auth),
                )?,
                None,
            )
        }
        _ => return Err(McpError::Configuration.into()),
    };
    let outcome = client
        .invoke(tool, arguments)
        .await
        .map_err(|error| classify_invoke_error(client.protocol(), error))?;
    Ok(json!({
        "data": outcome.data,
        "status_code": outcome.status_code,
        "duration_ms": outcome.duration_ms,
    }))
}

fn credential_header_names(
    auth: &ClientAuth,
    package: Option<&super::packages::VerifiedPackage>,
) -> Result<HashSet<String>, McpHostError> {
    // Managed package providers resolve values only at send time. Reserve the
    // verified names now, without snapshotting or exposing those values.
    if let Some(package) = package {
        return Ok(package
            .lock
            .http_header_templates()
            .map_err(|_| McpError::Configuration)?
            .into_keys()
            .collect());
    }
    Ok(match auth {
        ClientAuth::Managed(credentials) => credentials
            .headers
            .iter()
            .map(|(name, _)| name.to_ascii_lowercase())
            .collect(),
        _ => HashSet::new(),
    })
}

fn checked_client(id: &str, options: UxcClientOptions) -> Result<UxcClient, McpHostError> {
    for name in options.request_headers.keys() {
        validate_connector_request_header_name(name)
            .map_err(|error| McpHostError::InvalidArguments(error.to_string()))?;
    }
    let client = match &options.auth {
        ClientAuth::Managed(credentials) => {
            if !credentials.headers.is_empty()
                && (credentials.token.is_some()
                    || credentials.username.is_some()
                    || credentials.password.is_some())
            {
                return Err(unsupported_connector_credential_headers(id));
            }
            let endpoint =
                url::Url::parse(&options.endpoint_url).map_err(|_| McpError::Configuration)?;
            let origin = endpoint.origin().ascii_serialization();
            UxcClient::new_with_allowed_origin(options, &origin)
        }
        _ => UxcClient::new(options),
    };
    client.map_err(classify_error).map_err(Into::into)
}

async fn anonymous_openrpc_catalog(
    id: &str,
    endpoint: &str,
    schema_url: Option<&str>,
    timeout: Duration,
) -> Result<(UxcClient, tempfile::NamedTempFile), McpHostError> {
    let schema = checked_openrpc_document(endpoint, schema_url, timeout).await?;
    snapshot_client(
        id,
        UxcClientOptions::new(ClientProtocol::JsonRpc, endpoint).with_timeout(timeout),
        &schema,
    )
    .await
}

/// Load the OpenAPI document of an installed package through a local file
/// locator. Offline by construction: neither the catalog origin nor the
/// target service is contacted.
async fn package_openapi_document(
    package: &super::packages::VerifiedPackage,
) -> Result<Value, McpHostError> {
    super::packages::load_package_document(package)
        .await
        .map_err(|error| {
            McpHostError::SourceUnavailable(format!(
                "package {}/{} schema is unreadable: {error}",
                package.lock.id, package.lock.version
            ))
        })
}

/// Load the verified local OpenRPC JSON document of an installed `jsonrpc`
/// package. Offline by construction: never fetches remotely or falls back.
/// Also pins `servers` in the in-memory snapshot to the confirmed `base_url`
/// so UXC always posts to the exact confirmed full endpoint (origin + path).
async fn package_openrpc_document(
    package: &super::packages::VerifiedPackage,
) -> Result<Value, McpHostError> {
    let mut schema = super::packages::load_package_openrpc_document(package)
        .await
        .map_err(|error| {
            McpHostError::SourceUnavailable(format!(
                "package {}/{} OpenRPC schema is unreadable: {error}",
                package.lock.id, package.lock.version
            ))
        })?;
    if let Some(obj) = schema.as_object_mut() {
        obj.insert(
            "servers".to_owned(),
            serde_json::json!([{ "url": package.lock.base_url }]),
        );
    }
    Ok(schema)
}

async fn checked_openrpc_document(
    endpoint: &str,
    schema_url: Option<&str>,
    timeout: Duration,
) -> Result<Value, McpHostError> {
    let adapter = JsonRpcAdapter::new()
        .with_schema_url_override(schema_url.map(str::to_owned))
        .with_timeout(Some(timeout));
    let schema = adapter
        .fetch_schema(endpoint)
        .await
        .map_err(|_| McpError::Protocol {
            json_rpc_code: None,
            message: None,
        })?;
    validate_openrpc_snapshot_origin(endpoint, &schema)?;
    Ok(schema)
}

async fn snapshot_client(
    id: &str,
    options: UxcClientOptions,
    schema: &Value,
) -> Result<(UxcClient, tempfile::NamedTempFile), McpHostError> {
    // Let UXC normalize the same document that passed validation; do not make
    // it fetch the remote document again with installation authentication.
    let snapshot = tempfile::NamedTempFile::new().map_err(anyhow::Error::from)?;
    let path = tokio::fs::canonicalize(snapshot.path())
        .await
        .map_err(anyhow::Error::from)?;
    let locator = path.to_str().ok_or(McpError::Configuration)?;
    // A parseable URL would change the base for relative OpenRPC server URLs.
    if path.is_relative() || url::Url::parse(locator).is_ok() {
        return Err(McpError::Configuration.into());
    }
    let bytes = serde_json::to_vec(schema).map_err(anyhow::Error::from)?;
    tokio::fs::write(&path, bytes)
        .await
        .map_err(anyhow::Error::from)?;
    let client = checked_client(id, options.with_schema_url(locator))?;
    Ok((client, snapshot))
}

async fn checked_openapi_document(
    endpoint: &str,
    schema_url: Option<&str>,
    timeout: Duration,
) -> Result<Value, McpHostError> {
    let document = OpenAPIAdapter::new()
        .with_schema_url_override(schema_url.map(str::to_owned))
        .with_timeout(Some(timeout))
        .fetch_schema(endpoint)
        .await
        .map_err(|_| McpError::Protocol {
            json_rpc_code: None,
            message: None,
        })?;
    validate_openapi_origin(endpoint, &document)?;
    Ok(document)
}

fn validate_openapi_origin(endpoint: &str, document: &Value) -> Result<(), McpHostError> {
    let endpoint = url::Url::parse(endpoint).map_err(|_| McpError::Configuration)?;
    let mismatch = || {
        McpHostError::InvalidArguments(
            "OpenAPI server must have the same origin as the configured connector URL".into(),
        )
    };
    if document.get("swagger").and_then(Value::as_str) != Some("2.0") {
        // The pinned adapter uses the installed URL for OAS 3, not `servers`.
        return Ok(());
    }

    let schemes = match document.get("schemes") {
        None => vec![endpoint.scheme()],
        Some(schemes) => {
            let schemes = schemes.as_array().ok_or_else(mismatch)?;
            if schemes.is_empty() {
                vec![endpoint.scheme()]
            } else {
                schemes
                    .iter()
                    .map(|value| value.as_str().ok_or_else(mismatch))
                    .collect::<Result<Vec<_>, _>>()?
            }
        }
    };
    let host = match document.get("host") {
        None => None,
        Some(host) => Some(host.as_str().ok_or_else(mismatch)?.trim()),
    };
    if host.is_some_and(|host| {
        host.is_empty()
            || host.chars().any(|c| {
                c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\' | '?' | '#' | '@')
            })
    }) {
        return Err(mismatch());
    }
    for scheme in schemes {
        if scheme != endpoint.scheme() {
            return Err(mismatch());
        }
        if let Some(host) = host {
            let target = url::Url::parse(&format!("{scheme}://{host}/")).map_err(|_| mismatch())?;
            if target.origin() != endpoint.origin() {
                return Err(mismatch());
            }
        }
    }
    Ok(())
}

fn allowed_openapi_method(method: &str) -> bool {
    matches!(
        method,
        "get" | "post" | "put" | "patch" | "delete" | "head" | "options"
    )
}

fn openapi_operation_parts(id: &str) -> Result<(&str, &str), String> {
    let (method, path) = id
        .split_once(':')
        .filter(|(_, path)| path.starts_with('/'))
        .ok_or_else(|| "invalid OpenAPI operation ID; expected method:/path".to_owned())?;
    if !allowed_openapi_method(method) {
        return Err("unsupported HTTP method for OpenAPI connector requests".into());
    }
    Ok((method, path))
}

fn unsupported_openapi_methods(document: &Value) -> BTreeMap<String, String> {
    let mut skipped = BTreeMap::new();
    if let Some(paths) = document.get("paths").and_then(Value::as_object) {
        for (path, item) in paths.iter().filter(|(path, _)| path.starts_with('/')) {
            if let Some(item) = item.as_object() {
                for method in item.keys().filter(|key| {
                    !matches!(
                        key.as_str(),
                        "$ref" | "summary" | "description" | "servers" | "parameters"
                    ) && !key.starts_with("x-")
                }) {
                    if !allowed_openapi_method(method) {
                        skipped.insert(
                            format!("{method}:{path}"),
                            "unsupported HTTP method for OpenAPI connector requests".into(),
                        );
                    }
                }
            }
        }
    }
    skipped
}

fn validate_openapi_operation(
    document: &Value,
    id: &str,
    protected: &HashSet<String>,
    package_arguments: Option<&Value>,
) -> Result<(), String> {
    let (method, path) = openapi_operation_parts(id)?;
    let item = document
        .get("paths")
        .and_then(|paths| paths.get(path))
        .ok_or_else(|| "operation is missing from the checked OpenAPI document".to_owned())?;
    if item.get("$ref").is_some() {
        return Err("referenced OpenAPI path items are not supported".into());
    }
    let operation = item
        .get(method)
        .filter(|operation| operation.is_object())
        .ok_or_else(|| "operation is missing from the checked OpenAPI document".to_owned())?;

    // Scan request inputs, including local references, not response schemas.
    // A reference cycle is traversed once. Unresolved inputs are not exposed.
    let mut pending = [
        item.get("parameters"),
        operation.get("parameters"),
        operation.get("requestBody"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let mut visited = HashSet::new();
    while let Some(node) = pending.pop() {
        if node.get("format").and_then(Value::as_str) == Some("binary")
            || node.get("type").and_then(Value::as_str) == Some("file")
        {
            return Err("OpenAPI file and binary request inputs are not supported".into());
        }
        if node.get("in").and_then(Value::as_str) == Some("header") {
            let name = node
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing OpenAPI request header name".to_owned())?;
            validate_connector_request_header_name(name).map_err(|error| error.to_string())?;
            if protected.contains(&name.to_ascii_lowercase()) {
                return Err("OpenAPI request header conflicts with credential mapping".into());
            }
        }
        if let Some(reference) = node.get("$ref") {
            let Some(pointer) = reference
                .as_str()
                .and_then(|reference| reference.strip_prefix('#'))
                .filter(|pointer| pointer.starts_with('/'))
            else {
                return Err("external OpenAPI request input references are not supported".into());
            };
            if visited.insert(pointer) {
                let Some(target) = document.pointer(pointer) else {
                    return Err("unresolved OpenAPI request input reference".into());
                };
                pending.push(target);
            }
        }
        if let Some(object) = node.as_object() {
            pending.extend(object.values());
        }
        if let Some(array) = node.as_array() {
            pending.extend(array);
        }
    }
    if let Some(args) = package_arguments.and_then(Value::as_object) {
        for key in args
            .keys()
            .filter(|key| protected.contains(&key.to_ascii_lowercase()))
        {
            // Only a declared URL parameter consumes this exact argument name.
            // Header names, unlike path and query arguments, are case-insensitive.
            let declared = [item, operation]
                .into_iter()
                .filter_map(|scope| scope.get("parameters")?.as_array())
                .flatten()
                .any(|parameter| is_url_parameter(document, parameter, key));
            if !declared {
                return Err("request argument conflicts with a package header".into());
            }
        }
    }
    Ok(())
}

fn is_url_parameter<'a>(document: &'a Value, mut parameter: &'a Value, key: &str) -> bool {
    let mut seen = HashSet::new();
    while let Some(reference) = parameter.get("$ref").and_then(Value::as_str) {
        if !seen.insert(reference) {
            return false;
        }
        let Some(target) = reference
            .strip_prefix('#')
            .and_then(|path| document.pointer(path))
        else {
            return false;
        };
        parameter = target;
    }
    parameter.get("name").and_then(Value::as_str) == Some(key)
        && matches!(
            parameter.get("in").and_then(Value::as_str),
            Some("query" | "path")
        )
}

fn validate_openrpc_snapshot_origin(endpoint: &str, schema: &Value) -> Result<(), McpHostError> {
    let endpoint =
        url::Url::parse(endpoint.trim_end_matches('/')).map_err(|_| McpError::Configuration)?;
    let Some(servers) = schema.get("servers") else {
        return Ok(());
    };
    let invalid = || McpHostError::InvalidArguments("invalid OpenRPC server declaration".into());
    let Some(server) = servers.as_array().ok_or_else(invalid)?.first() else {
        return Ok(());
    };
    let declared = server
        .get("url")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(invalid)?;

    // The pinned adapter takes the first server. With a local snapshot it
    // resolves relative targets against the installed URL, not the fetch URL.
    let target = match url::Url::parse(declared) {
        Ok(url) => url,
        Err(url::ParseError::RelativeUrlWithoutBase) => {
            endpoint.join(declared).map_err(|_| invalid())?
        }
        Err(_) => return Err(invalid()),
    };
    if !matches!(target.scheme(), "http" | "https")
        || !target.username().is_empty()
        || target.password().is_some()
        || target.fragment().is_some()
    {
        return Err(invalid());
    }
    if target.origin() != endpoint.origin() {
        return Err(McpHostError::InvalidArguments(
            "OpenRPC server must have the same origin as the configured connector URL".into(),
        ));
    }
    Ok(())
}

fn classify_error(error: ClientError) -> McpError {
    // Transport diagnostics may contain response bodies, endpoint details, or
    // user input. Preserve the category, not the upstream text.
    match error {
        ClientError::Configuration(_) => McpError::Configuration,
        ClientError::Authentication => McpError::Authentication,
        ClientError::Timeout => McpError::Timeout,
        _ => McpError::Protocol {
            json_rpc_code: None,
            message: None,
        },
    }
}

fn classify_invoke_error(protocol: ClientProtocol, error: ClientError) -> McpHostError {
    // Only OpenAPI tool invocations surface an observed upstream HTTP status
    // code, keeping the no-body-leak boundary intact by carrying only the u16.
    if protocol == ClientProtocol::OpenApi {
        if let ClientError::Upstream {
            status: Some(status @ 300..=599),
            ..
        } = error
        {
            return McpHostError::UpstreamHttpStatus { status };
        }
    }
    classify_error(error).into()
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;
