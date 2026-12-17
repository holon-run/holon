//! Validate HTTP declarations separately from the referenced values.
use super::*;
use anyhow::{bail, ensure};
use std::collections::{BTreeMap, BTreeSet};

/// Return canonical templates, never rendered values. Only explicit named
/// fields are allowed: the MCP renderer also understands OAuth aliases.
pub fn http_auth_templates(auth: &HttpConnectorAuth) -> Result<BTreeMap<String, String>> {
    let mut templates = BTreeMap::new();
    let HttpConnectorAuth::Headers { fields, headers } = auth else {
        return Ok(templates);
    };
    ensure!(
        (1..=16).contains(&headers.len()) && fields.len() == headers.len(),
        "expected one sensitive field per credential header"
    );
    let mut names = BTreeSet::new();
    for field in fields {
        let name = field.name.as_str();
        ensure!(
            field.sensitive
                && (1..=64).contains(&name.len())
                && name.as_bytes()[0].is_ascii_alphabetic()
                && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                && !matches!(
                    name,
                    "secret"
                        | "material"
                        | "token"
                        | "username"
                        | "password"
                        | "access_token"
                        | "refresh_token"
                )
                && names.insert(name),
            "invalid or duplicate HTTP credential field"
        );
    }
    for header in headers {
        let name = header.name.to_ascii_lowercase();
        let template = if name == "authorization" {
            header
                .template
                .strip_prefix("Bearer ")
                .ok_or_else(|| anyhow!("expected Bearer template"))?
        } else {
            validate_connector_request_header_name(&name)?;
            ensure!(
                !matches!(
                    name.as_str(),
                    "accept"
                        | "accept-encoding"
                        | "cookie"
                        | "content-type"
                        | "content-encoding"
                        | "expect"
                        | "keep-alive"
                        | "proxy-connection"
                        | "proxy-authenticate"
                        | "user-agent"
                        | "via"
                        | "forwarded"
                ) && !name.starts_with("x-forwarded-"),
                "reserved HTTP credential header"
            );
            &header.template
        };
        let field = template
            .strip_prefix("{{")
            .and_then(|v| v.strip_suffix("}}"));
        ensure!(
            field.is_some_and(|key| names.remove(key)),
            "invalid HTTP credential template"
        );
        ensure!(
            templates.insert(name, header.template.clone()).is_none(),
            "duplicate HTTP credential header"
        );
    }
    Ok(templates)
}

fn valid_value(value: &str) -> bool {
    !value.is_empty()
        && value.trim() == value
        && !value.chars().any(char::is_control)
        && HeaderValue::from_str(value).is_ok()
}

/// Validate before schema discovery and before handing a profile to the
/// adapter. A bound profile cannot be repurposed as an MCP template source.
pub fn validate_http_connector_credential_profile(
    profile: &CredentialProfileFile,
    transport: &ConnectorTransportConfigFile,
) -> Result<()> {
    let Some(binding) = &profile.http_binding else {
        ensure!(
            profile.headers.is_empty() || transport.is_mcp(),
            "manual HTTP headers require a restricted HTTP mapping"
        );
        return Ok(());
    };
    match transport {
        ConnectorTransportConfigFile::Openapi { headers, .. } => {
            let mut names = BTreeSet::new();
            for name in headers.keys() {
                let key = name.to_ascii_lowercase();
                ensure!(
                    !profile.headers.contains_key(&key) && names.insert(key),
                    "conflicting static HTTP header"
                );
            }
        }
        ConnectorTransportConfigFile::Jsonrpc { .. } => {}
        // GraphQL introspection currently runs through the authenticated adapter.
        _ => bail!("transport does not support HTTP credential mappings"),
    }
    validate_bound_profile(profile, binding)
}

pub fn validate_bound_profile(
    profile: &CredentialProfileFile,
    binding: &HttpCredentialBinding,
) -> Result<()> {
    ensure!(
        profile.headers == http_auth_templates(&binding.auth)?,
        "invalid stored HTTP credential mapping"
    );
    validate_http_material(profile, &binding.auth)
}

/// Render against the caller's validated declaration, not stale profile headers.
pub fn validate_http_material(
    profile: &CredentialProfileFile,
    auth: &HttpConnectorAuth,
) -> Result<()> {
    ensure!(profile.oauth.is_none(), "unexpected OAuth profile");
    let templates = http_auth_templates(auth)?;
    let basic = profile.username.is_some() || profile.password.is_some();
    let valid = match auth {
        HttpConnectorAuth::None {} => false,
        HttpConnectorAuth::Bearer {} => {
            !basic && profile.fields.is_empty() && valid_value(&profile.material)
        }
        HttpConnectorAuth::Basic {} => {
            profile.material.is_empty()
                && profile.fields.is_empty()
                && profile
                    .username
                    .as_deref()
                    .is_some_and(|v| valid_value(v) && !v.contains(':'))
                && profile.password.as_deref().is_some_and(valid_value)
        }
        HttpConnectorAuth::Headers { fields, .. } => {
            !basic
                && profile.material.is_empty()
                && profile.fields.len() == fields.len()
                && fields.iter().all(|field| {
                    profile
                        .fields
                        .get(&field.name)
                        .is_some_and(|v| valid_value(v))
                })
                && templates.values().all(|template| {
                    render_credential_template(template, Some(profile))
                        .is_ok_and(|value| valid_value(&value))
                })
        }
    };
    ensure!(
        valid,
        "missing, conflicting or invalid HTTP credential material"
    );
    Ok(())
}
