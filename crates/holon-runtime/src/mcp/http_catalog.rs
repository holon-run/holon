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
            let document = package_openapi_document(&package).await?;
            let (client, snapshot) = snapshot_client(
                id,
                UxcClientOptions::new(ClientProtocol::OpenApi, package.lock.base_url.as_str())
                    .with_timeout(timeout),
                &document,
            )
            .await?;
            (client, Some(snapshot), Some(document))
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
                    validate_openapi_operation(document, &operation.operation_id, &protected)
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
            validate_openapi_operation(&document, tool, &credential_header_names(&auth, None)?)
                .map_err(McpHostError::InvalidArguments)?;
            let options = UxcClientOptions::new(ClientProtocol::OpenApi, url)
                .with_timeout(timeout)
                .with_request_headers(headers.clone().into_iter().collect())
                .with_auth(auth);
            let (client, snapshot) = snapshot_client(id, options, &document).await?;
            (client, Some(snapshot))
        }
        ConnectorTransportConfigFile::Package { .. } => {
            openapi_operation_parts(tool).map_err(McpHostError::InvalidArguments)?;
            let package = package.expect("package verified during credential validation");
            let document = package_openapi_document(&package).await?;
            validate_openapi_operation(
                &document,
                tool,
                &credential_header_names(&auth, Some(&package))?,
            )
            .map_err(McpHostError::InvalidArguments)?;
            let options =
                UxcClientOptions::new(ClientProtocol::OpenApi, package.lock.base_url.as_str())
                    .with_timeout(timeout)
                    .with_auth(auth);
            let (client, snapshot) = snapshot_client(id, options, &document).await?;
            (client, Some(snapshot))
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
        .map_err(classify_error)?;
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
        let binding = package
            .lock
            .credential_binding()
            .map_err(|_| McpError::Configuration)?;
        return Ok(holon_config::http_auth_templates(&binding.auth)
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
    Ok(())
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
        },
    }
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests {
    use super::*;
    use super::{discover as discover_at, invoke as invoke_at};
    use axum::{
        extract::Json,
        http::{header, HeaderMap, StatusCode},
        response::IntoResponse,
        routing::{get, post},
        Router,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::net::TcpListener;

    const PROFILE_ID: &str = "fixture-profile";

    mod header_tests;
    mod package_auth_tests;

    fn write_profile(
        home: &Path,
        profile: holon_config::CredentialProfileFile,
    ) -> anyhow::Result<()> {
        holon_config::write_credential_profile_at(
            &holon_config::credential_store_path(home),
            PROFILE_ID,
            profile,
        )?;
        Ok(())
    }

    fn bearer_profile() -> holon_config::CredentialProfileFile {
        holon_config::CredentialProfileFile::new(
            holon_config::CredentialKind::BearerToken,
            "fixture-token".into(),
        )
    }

    async fn discover(
        id: &str,
        installation: &ConnectorInstanceConfigFile,
    ) -> Result<Discovery, McpHostError> {
        discover_at(Path::new(""), id, installation, Arc::default()).await
    }

    async fn invoke(
        id: &str,
        installation: &ConnectorInstanceConfigFile,
        operation: &str,
        arguments: Value,
    ) -> Result<Value, McpHostError> {
        invoke_at(
            Path::new(""),
            id,
            installation,
            operation,
            arguments,
            Arc::default(),
        )
        .await
    }

    #[test]
    fn swagger_targets_must_use_the_configured_origin() {
        let endpoint = "https://api.example.invalid/base";
        assert!(validate_openapi_origin(endpoint, &json!({"swagger": "2.0"})).is_ok());
        assert!(validate_openapi_origin(
            endpoint,
            &json!({
                "swagger": "2.0",
                "host": "api.example.invalid:443",
                "schemes": ["https"],
                "basePath": "/v1",
            })
        )
        .is_ok());
        for document in [
            json!({"swagger": "2.0", "host": "other.example.invalid"}),
            json!({"swagger": "2.0", "host": "api.example.invalid:8443"}),
            json!({"swagger": "2.0", "schemes": ["http"]}),
        ] {
            assert!(matches!(
                validate_openapi_origin(endpoint, &document),
                Err(McpHostError::InvalidArguments(_))
            ));
        }
    }

    #[tokio::test]
    async fn incompatible_swagger_origin_does_not_open_an_operation_connection(
    ) -> anyhow::Result<()> {
        let installed = TcpListener::bind("127.0.0.1:0").await?;
        let other = TcpListener::bind("127.0.0.1:0").await?;
        let home = tempfile::tempdir()?;
        write_profile(home.path(), bearer_profile())?;
        let schema_path = home.path().join("schema.json");
        std::fs::write(
            &schema_path,
            serde_json::to_vec(&json!({
                "swagger": "2.0",
                "info": {"title": "Mock", "version": "1"},
                "host": other.local_addr()?.to_string(),
                "paths": {"/items": {"get": {"responses": {"200": {"description": "OK"}}}}},
            }))?,
        )?;
        let installation = serde_json::from_value(json!({
            "transport": "openapi",
            "url": format!("http://{}", installed.local_addr()?),
            "schema_url": schema_path,
            "credential_profile": PROFILE_ID,
        }))?;
        let error = discover_at(home.path(), "demo", &installation, Arc::default())
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            McpHostError::InvalidArguments(
                "OpenAPI server must have the same origin as the configured connector URL".into(),
            )
            .to_string(),
        );
        for listener in [installed, other] {
            assert!(
                tokio::time::timeout(Duration::from_millis(25), listener.accept())
                    .await
                    .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn openapi_catalog_checks_request_inputs_but_not_responses() {
        let document = json!({
            "paths": {
                "/public": {"get": {
                    "responses": {"200": {"schema": {"type": "string", "format": "binary"}}}
                }},
                "/data": {"post": {"requestBody": {"content": {
                    "application/json": {"schema": {"type": "string"}}
                }}}},
                "/text": {"post": {"requestBody": {"content": {"multipart/form-data": {
                    "schema": {"type": "object", "properties": {"label": {"type": "string"}}}
                }}}}},
                "/files": {"post": {"requestBody": {"$ref": "#/components/requestBodies/Binary"}}},
                "/legacy": {
                    "parameters": [{"$ref": "#/parameters/Attachment"}],
                    "post": {}
                },
                "/authority": {"get": {"parameters": [{"in": "header", "name": "Host"}]}},
                "/debug": {"trace": {}},
            },
            "components": {"requestBodies": {"Binary": {"content": {"multipart/form-data": {
                "schema": {"properties": {"attachment": {"type": "string", "format": "binary"}}}
            }}}}},
            "parameters": {"Attachment": {"in": "formData", "type": "file"}},
        });
        for allowed in ["get:/public", "post:/data", "post:/text"] {
            assert!(validate_openapi_operation(&document, allowed, &HashSet::new()).is_ok());
        }
        for denied in [
            "post:/files",
            "post:/legacy",
            "get:/authority",
            "trace:/debug",
        ] {
            assert!(validate_openapi_operation(&document, denied, &HashSet::new()).is_err());
        }
    }

    #[tokio::test]
    async fn credential_headers_are_rejected_before_contacting_schema_or_api() -> anyhow::Result<()>
    {
        let home = tempfile::tempdir()?;
        let mut profile = bearer_profile();
        profile
            .headers
            .insert("X-Fixture".into(), "fixture-header".into());
        write_profile(home.path(), profile)?;
        let endpoint = TcpListener::bind("127.0.0.1:0").await?;
        let schema = TcpListener::bind("127.0.0.1:0").await?;
        for transport in ["openapi", "graphql", "jsonrpc"] {
            let mut config = json!({
                "transport": transport,
                "credential_profile": "fixture-profile",
                "url": format!("http://{}", endpoint.local_addr()?),
            });
            if matches!(transport, "openapi" | "jsonrpc") {
                config["schema_url"] =
                    json!(format!("http://{}/schema.json", schema.local_addr()?));
            }
            let installation = serde_json::from_value(config)?;
            let result = tokio::time::timeout(
                Duration::from_secs(1),
                invoke_at(
                    home.path(),
                    "demo",
                    &installation,
                    "get:/read",
                    json!({}),
                    Arc::default(),
                ),
            )
            .await?;
            assert_managed_auth_refused(result.err().expect("expected managed auth rejection"));
            let error = discover_at(home.path(), "demo", &installation, Arc::default())
                .await
                .unwrap_err();
            assert_managed_auth_refused(error);
        }
        for listener in [endpoint, schema] {
            assert!(
                tokio::time::timeout(Duration::from_millis(25), listener.accept())
                    .await
                    .is_err()
            );
        }
        Ok(())
    }

    fn assert_managed_auth_refused(error: McpHostError) {
        assert!(matches!(error, McpHostError::UnsupportedCapability(_)));
        let message = error.to_string();
        assert!(message.contains("connector `demo`"));
        for marker in ["fixture-profile", "fixture-token", "fixture-header"] {
            assert!(!message.contains(marker));
        }
    }

    #[test]
    fn non_mcp_client_handoff_rejects_mixed_auth_sources() {
        for protocol in [
            ClientProtocol::OpenApi,
            ClientProtocol::GraphQl,
            ClientProtocol::JsonRpc,
        ] {
            let options = |credentials| {
                UxcClientOptions::new(protocol, "http://127.0.0.1")
                    .with_auth(ClientAuth::Managed(credentials))
            };
            let mut credentials = uxc_mcp::ManagedCredentials::bearer("fixture-token");
            assert!(checked_client("demo", options(credentials.clone())).is_ok());
            credentials.headers = vec![("X-Fixture".into(), "fixture-header".into())];
            let error = checked_client("demo", options(credentials))
                .err()
                .expect("custom credential headers must be rejected");
            assert_managed_auth_refused(error);
        }
    }

    #[tokio::test]
    async fn openapi_sync_and_invoke_enforce_the_request_policy() -> anyhow::Result<()> {
        let endpoint = TcpListener::bind("127.0.0.1:0").await?;
        let home = tempfile::tempdir()?;
        let schema_path = home.path().join("schema.json");
        let response = json!({"200": {"description": "OK"}});
        let document = json!({
            "openapi": "3.0.3",
            "info": {"title": "Fixture", "version": "1"},
            "paths": {
                "/ok": {"get": {"responses": response}},
                "/blocked-header": {
                    "get": {
                        "parameters": [{"in": "header", "name": "HoSt", "schema": {"type": "string"}}],
                        "responses": response
                    }
                },
                "/blocked-method": {"trace": {"responses": response}},
                "/blocked-upload": {"post": {
                    "requestBody": {"content": {"multipart/form-data": {"schema": {
                        "type": "object",
                        "properties": {"upload": {"type": "string", "format": "binary"}}
                    }}}},
                    "responses": response
                }},
                "/unknown-method": {"connect": {"responses": response}}
            }
        });
        std::fs::write(&schema_path, serde_json::to_vec(&document)?)?;
        let installation = serde_json::from_value(json!({
            "transport": "openapi",
            "url": format!("http://{}", endpoint.local_addr()?),
            "schema_url": schema_path,
            "headers": {"X-Fixture": "non-secret"},
        }))?;
        let skipped =
            super::super::schema::sync_installation(home.path(), "demo", &installation).await?;
        let index = std::fs::read_to_string(
            super::super::schema::catalog_dir(home.path(), "demo").join("index.md"),
        )?;
        assert!(index.contains("get:/ok"));
        for (operation, reason) in [
            ("get:/blocked-header", "HoSt"),
            ("trace:/blocked-method", "unsupported HTTP method"),
            ("post:/blocked-upload", "file and binary request inputs"),
            ("connect:/unknown-method", "unsupported HTTP method"),
        ] {
            assert!(skipped[operation].contains(reason));
            assert!(!index.contains(operation));
            let result = tokio::time::timeout(
                Duration::from_secs(1),
                invoke("demo", &installation, operation, json!({})),
            )
            .await?;
            assert!(
                matches!(result, Err(McpHostError::InvalidArguments(message)) if message.contains(reason))
            );
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(25), endpoint.accept())
                .await
                .is_err()
        );
        let app = Router::new().route(
            "/ok",
            get(|headers: HeaderMap| async move {
                assert!(!headers.contains_key(header::AUTHORIZATION));
                assert_eq!(headers["x-fixture"], "non-secret");
                Json(json!({"ok": true}))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(endpoint, app).await });
        let result = invoke("demo", &installation, "get:/ok", json!({})).await;
        server.abort();
        assert_eq!(result?["data"]["ok"], true);
        Ok(())
    }

    #[test]
    fn openrpc_snapshot_checks_the_first_server_against_the_configured_origin() {
        let endpoint = "https://rpc.example.invalid/api";
        let document = |url| json!({"servers": [{"url": url}]});
        assert!(validate_openrpc_snapshot_origin(endpoint, &document("/rpc")).is_ok());
        assert!(validate_openrpc_snapshot_origin(
            endpoint,
            &document("https://rpc.example.invalid:443/rpc")
        )
        .is_ok());
        assert!(validate_openrpc_snapshot_origin(endpoint, &json!({"servers": []})).is_ok());
        assert!(validate_openrpc_snapshot_origin(
            endpoint,
            &json!({"servers": [{"url": "/rpc"}, {"url": "https://other.example.invalid/rpc"}]})
        )
        .is_ok());
        for url in [
            "http://rpc.example.invalid/api",
            "https://rpc.example.invalid:8443/api",
            "https://other.example.invalid/api",
        ] {
            assert!(matches!(
                validate_openrpc_snapshot_origin(endpoint, &document(url)),
                Err(McpHostError::InvalidArguments(_))
            ));
        }
    }

    #[tokio::test]
    async fn openapi_fetches_schema_anonymously_and_invokes_with_bearer_or_basic(
    ) -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        write_profile(home.path(), bearer_profile())?;
        let reads = Arc::new(AtomicUsize::new(0));
        let socket = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", socket.local_addr()?);
        let installation = serde_json::from_value(json!({
            "transport": "openapi",
            "url": endpoint,
            "schema_url": format!("{endpoint}/schema.json"),
            "credential_profile": PROFILE_ID,
        }))?;
        let app = Router::new()
            .route(
                "/schema.json",
                get(|headers: HeaderMap| async move {
                    assert!(!headers.contains_key(header::AUTHORIZATION));
                    let response = json!({"200": {"description": "OK"}});
                    Json(json!({
                        "openapi": "3.0.3",
                        "info": {"title": "Fixture", "version": "1"},
                        "paths": {
                            "/read": {"get": {"responses": response}},
                            "/move": {"get": {"responses": response}},
                        },
                    }))
                }),
            )
            .route(
                "/read",
                get({
                    let reads = reads.clone();
                    move |headers: HeaderMap| async move {
                        let expected = match reads.fetch_add(1, Ordering::SeqCst) {
                            0 => "Bearer fixture-token",
                            _ => "Basic dTpw",
                        };
                        assert_eq!(headers[header::AUTHORIZATION], expected);
                        Json(json!({"ok": true}))
                    }
                }),
            )
            .route(
                "/move",
                get(|| async { axum::response::Redirect::temporary("/read") }),
            );
        let server = tokio::spawn(async move { axum::serve(socket, app).await });
        let call = |tool| {
            invoke_at(
                home.path(),
                "demo",
                &installation,
                tool,
                json!({}),
                Arc::default(),
            )
        };
        assert_eq!(call("get:/read").await?["data"]["ok"], true);
        write_profile(
            home.path(),
            holon_config::CredentialProfileFile {
                kind: holon_config::CredentialKind::ApiKey,
                username: Some("u".into()),
                password: Some("p".into()),
                ..Default::default()
            },
        )?;
        assert_eq!(call("get:/read").await?["data"]["ok"], true);
        assert!(matches!(
            call("get:/move").await,
            Err(McpHostError::Client(McpError::Protocol { .. }))
        ));
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn managed_oauth_refreshes_expiring_token_but_does_not_replay_401() -> anyhow::Result<()>
    {
        let home = tempfile::tempdir()?;
        let socket = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", socket.local_addr()?);
        let schema = home.path().join("schema.json");
        std::fs::write(
            &schema,
            serde_json::to_vec(&json!({
                "openapi": "3.0.3",
                "info": {"title": "Fixture", "version": "1"},
                "paths": {"/read": {"get": {"responses": {"200": {"description": "OK"}}}}},
            }))?,
        )?;
        let installation = serde_json::from_value(json!({
            "transport": "openapi",
            "url": endpoint,
            "schema_url": schema,
            "credential_profile": PROFILE_ID,
        }))?;
        let mut profile = holon_config::CredentialProfileFile::new(
            holon_config::CredentialKind::OAuth,
            "fixture-expired".into(),
        );
        profile.oauth = Some(holon_config::OAuthCredentialState {
            token_endpoint: Some(format!("{endpoint}/token")),
            client_id: Some("fixture-client".into()),
            access_token: Some("fixture-expired".into()),
            refresh_token: Some("fixture-refresh".into()),
            expires_at: Some(1),
            ..Default::default()
        });
        write_profile(home.path(), profile)?;

        let refreshes = Arc::new(AtomicUsize::new(0));
        let reads = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route(
                "/token",
                post({
                    let refreshes = refreshes.clone();
                    move || async move {
                        refreshes.fetch_add(1, Ordering::SeqCst);
                        Json(json!({
                            "access_token": "fixture-current",
                            "refresh_token": "fixture-rotated",
                            "expires_in": 3600,
                        }))
                    }
                }),
            )
            .route(
                "/read",
                get({
                    let reads = reads.clone();
                    move |headers: HeaderMap| async move {
                        assert_eq!(headers[header::AUTHORIZATION], "Bearer fixture-current");
                        if reads.fetch_add(1, Ordering::SeqCst) == 0 {
                            Json(json!({"ok": true})).into_response()
                        } else {
                            (StatusCode::UNAUTHORIZED, "fixture-current").into_response()
                        }
                    }
                }),
            );
        let server = tokio::spawn(async move { axum::serve(socket, app).await });
        let call = || {
            invoke_at(
                home.path(),
                "demo",
                &installation,
                "get:/read",
                json!({}),
                Arc::default(),
            )
        };
        assert_eq!(call().await?["data"]["ok"], true);
        let store = holon_config::load_credential_store_at(&holon_config::credential_store_path(
            home.path(),
        ))?;
        let oauth = store.profiles[PROFILE_ID].oauth.as_ref().unwrap();
        assert_eq!(oauth.access_token.as_deref(), Some("fixture-current"));
        assert_eq!(oauth.refresh_token.as_deref(), Some("fixture-rotated"));

        let error = call().await.unwrap_err();
        assert!(matches!(
            error,
            McpHostError::Client(McpError::Authentication)
        ));
        assert!(!error.to_string().contains("fixture-current"));
        assert_eq!(refreshes.load(Ordering::SeqCst), 1);
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn openrpc_discovers_anonymously_and_invokes_with_bearer() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        write_profile(home.path(), bearer_profile())?;
        let socket = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}/rpc", socket.local_addr()?);
        let installation: ConnectorInstanceConfigFile = serde_json::from_value(json!({
            "transport": "jsonrpc",
            "url": endpoint,
            "schema_url": format!("http://{}/schema.json", socket.local_addr()?),
            "credential_profile": PROFILE_ID,
        }))?;
        let requests = Arc::new(AtomicUsize::new(0));
        let rpc_requests = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route(
                "/schema.json",
                get({
                    let requests = requests.clone();
                    move |headers: HeaderMap| {
                        let requests = requests.clone();
                        async move {
                            assert!(!headers.contains_key(header::AUTHORIZATION));
                            requests.fetch_add(1, Ordering::SeqCst);
                            Json(json!({
                                "openrpc": "1.2.6",
                                "info": {"title": "Mock", "version": "1.0.0"},
                                "servers": [{"url": "/rpc"}],
                                "methods": [{"name": "echo", "params": []}],
                            }))
                        }
                    }
                }),
            )
            .route(
                "/rpc",
                post({
                    let rpc_requests = rpc_requests.clone();
                    move |headers: HeaderMap, Json(body): Json<Value>| {
                        let rpc_requests = rpc_requests.clone();
                        async move {
                            assert_eq!(headers[header::AUTHORIZATION], "Bearer fixture-token");
                            assert_eq!(body["method"], "echo");
                            rpc_requests.fetch_add(1, Ordering::SeqCst);
                            Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": "ok"}))
                        }
                    }
                }),
            );
        let server = tokio::spawn(async move { axum::serve(socket, app).await });
        let tools = discover_at(home.path(), "demo", &installation, Arc::default())
            .await?
            .tools;
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "echo");
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert_eq!(rpc_requests.load(Ordering::SeqCst), 0);

        let result = invoke_at(
            home.path(),
            "demo",
            &installation,
            "echo",
            json!({}),
            Arc::default(),
        )
        .await;
        server.abort();
        assert_eq!(result?["data"], "ok");
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        assert_eq!(rpc_requests.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[tokio::test]
    async fn openrpc_unavailable_anonymous_schema_does_not_fall_back_to_rpc() -> anyhow::Result<()>
    {
        let socket = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", socket.local_addr()?);
        let installation = serde_json::from_value(json!({
            "transport": "jsonrpc",
            "url": format!("{base}/rpc"),
            "schema_url": format!("{base}/schema.json"),
        }))?;
        let schema_requests = Arc::new(AtomicUsize::new(0));
        let rpc_requests = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route(
                "/schema.json",
                get({
                    let schema_requests = schema_requests.clone();
                    move |headers: HeaderMap| async move {
                        assert!(!headers.contains_key(header::AUTHORIZATION));
                        schema_requests.fetch_add(1, Ordering::SeqCst);
                        StatusCode::UNAUTHORIZED
                    }
                }),
            )
            .route(
                "/rpc",
                post({
                    let rpc_requests = rpc_requests.clone();
                    move || async move {
                        rpc_requests.fetch_add(1, Ordering::SeqCst);
                        StatusCode::NOT_IMPLEMENTED
                    }
                }),
            );
        let server = tokio::spawn(async move { axum::serve(socket, app).await });
        let result = discover("demo", &installation).await;
        server.abort();
        assert!(result.is_err());
        assert_eq!(schema_requests.load(Ordering::SeqCst), 1);
        assert_eq!(rpc_requests.load(Ordering::SeqCst), 0);
        Ok(())
    }

    #[tokio::test]
    async fn graphql_uses_structured_arguments_and_rejects_raw_selections() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let mut profile = bearer_profile();
        profile.username = Some("fixture".into());
        profile.password = Some("test".into());
        write_profile(home.path(), profile)?;
        let requests = Arc::new(AtomicUsize::new(0));
        let app = Router::new().route(
            "/graphql",
            post({
                let requests = requests.clone();
                move |headers: HeaderMap, Json(body): Json<Value>| {
                    let requests = requests.clone();
                    async move {
                        assert_eq!(headers[header::AUTHORIZATION], "Basic Zml4dHVyZTp0ZXN0");
                        requests.fetch_add(1, Ordering::SeqCst);
                        if body["query"].as_str().unwrap_or("").contains("__schema") {
                            let string = json!({"kind": "SCALAR", "name": "String"});
                            return Json(json!({"data": {"__schema": {
                                "queryType": {
                                    "name": "Query",
                                    "fields": [{
                                        "name": "echo",
                                        "type": string,
                                        "args": [{"name": "message", "type": string}],
                                    }],
                                },
                                "types": [],
                            }}}));
                        }
                        if body["variables"]["message"] == "error" {
                            return Json(
                                json!({"errors": [{"message": "fixture private detail"}]}),
                            );
                        }
                        assert_eq!(body["variables"]["message"], "hello");
                        Json(json!({"data": {"echo": "hello"}}))
                    }
                }
            }),
        );
        let socket = TcpListener::bind("127.0.0.1:0").await?;
        let installation = serde_json::from_value(json!({
            "transport": "graphql",
            "url": format!("http://{}/graphql", socket.local_addr()?),
            "credential_profile": PROFILE_ID,
        }))?;
        let server = tokio::spawn(async move { axum::serve(socket, app).await });
        let call = |arguments| {
            invoke_at(
                home.path(),
                "demo",
                &installation,
                "query/echo",
                arguments,
                Arc::default(),
            )
        };
        let error = call(json!({"_select": "name"})).await;
        assert!(matches!(error, Err(McpHostError::InvalidArguments(_))));
        assert_eq!(requests.load(Ordering::SeqCst), 0);

        let result = call(json!({"message": "hello"})).await?;
        assert_eq!(result["data"]["echo"], "hello");
        assert!(result["duration_ms"].is_u64());
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        let error = call(json!({"message": "error"})).await.unwrap_err();
        assert!(!error.to_string().contains("fixture private detail"));
        assert!(matches!(
            error,
            McpHostError::Client(McpError::Protocol { .. })
        ));
        server.abort();
        Ok(())
    }
}
