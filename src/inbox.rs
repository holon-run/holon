use anyhow::{anyhow, bail, Result};
use holon::{
    cli::{InboxCommands, InboxReadOptions, InboxWebhookCommands, InboxWebhookPolicy},
    client::LocalClient,
    config::AppConfig,
    types::{
        ids::validate_agent_id_format, HOLON_CALLER_AGENT_ID_ENV, HOLON_CALLER_AUTHORITY_CLASS_ENV,
        HOLON_CALLER_SOURCE_ACTIVATION_ID_ENV, HOLON_CALLER_SOURCE_TASK_ID_ENV,
        HOLON_CALLER_SOURCE_TURN_ID_ENV, HOLON_CALLER_SOURCE_WORK_ITEM_ID_ENV,
    },
};
use serde_json::json;
use url::Url;

pub(super) async fn handle(config: AppConfig, command: InboxCommands) -> Result<()> {
    let caller = caller_agent_id()?;
    let client = LocalClient::new(config)?.with_caller_agent_id(caller.clone())?;
    let explicit_agent = match &command {
        InboxCommands::Status { agent }
        | InboxCommands::Read { agent, .. }
        | InboxCommands::Ack { agent, .. }
        | InboxCommands::Webhook { agent, .. } => agent.as_deref(),
    };
    let agent_id = match explicit_agent.or(caller.as_deref()) {
        Some(agent) => agent.to_owned(),
        None => client
            .configured_default_agent_id()
            .await?
            .ok_or_else(|| anyhow!("no default agent configured; create an agent first"))?,
    };
    validate_agent_id_format(&agent_id)?;

    // Keep user-supplied path segments and query values separate from the route.
    let mut url = Url::parse("http://localhost")?;
    url.path_segments_mut()
        .map_err(|_| anyhow!("failed to construct inbox path"))?
        .extend(["control", "agents", &agent_id, "inbox"]);

    let response = match command {
        InboxCommands::Status { .. } => {
            client
                .get_control_json(&format!("{}/status", url.path()))
                .await?
        }
        InboxCommands::Read {
            entry_id: Some(entry_id),
            ..
        } => {
            if matches!(entry_id.as_str(), "" | "." | "..") {
                bail!("invalid inbox entry ID");
            }
            url.path_segments_mut()
                .map_err(|_| anyhow!("failed to construct inbox entry path"))?
                .extend(["entries", &entry_id]);
            client.get_control_json(url.path()).await?
        }
        InboxCommands::Read {
            ack_through: Some(through_position),
            query,
            ..
        } => {
            client
                .post_control_json(
                    &format!("{}/ack", url.path()),
                    &json!({ "through_position": through_position, "read_next": query }),
                )
                .await?
        }
        InboxCommands::Read { query, .. } => {
            let query = page_query(&query);
            client
                .get_control_json(&format!("{}/entries{query}", url.path()))
                .await?
        }
        InboxCommands::Ack {
            entry_ids, through, ..
        } => {
            let body = match through {
                Some(through_position) => json!({ "through_position": through_position }),
                None => json!({ "entry_ids": entry_ids }),
            };
            client
                .post_control_json(&format!("{}/ack", url.path()), &body)
                .await?
        }
        InboxCommands::Webhook { command, .. } => match command {
            InboxWebhookCommands::Url {
                name,
                policy,
                quiet_window_ms,
                max_hold_ms,
            } => {
                validate_webhook_name(name.as_str())?;
                let mut body = json!({ "name": name });
                if let Some(policy) = policy {
                    body["policy"] = match policy {
                        InboxWebhookPolicy::Coalesced => json!("coalesced"),
                        InboxWebhookPolicy::Quiet => json!("quiet"),
                    };
                }
                if let Some(quiet_window_ms) = quiet_window_ms {
                    body["quiet_window_ms"] = json!(quiet_window_ms);
                }
                if let Some(max_hold_ms) = max_hold_ms {
                    body["max_hold_ms"] = json!(max_hold_ms);
                }
                client
                    .post_control_json(&format!("{}/webhooks/ensure", url.path()), &body)
                    .await?
            }
            InboxWebhookCommands::List => {
                client
                    .get_control_json(&format!("{}/webhooks", url.path()))
                    .await?
            }
            InboxWebhookCommands::Rotate { name } => {
                validate_webhook_name(name.as_str())?;
                client
                    .post_control_json(
                        &format!("{}/webhooks/rotate", url.path()),
                        &json!({ "name": name }),
                    )
                    .await?
            }
            InboxWebhookCommands::Revoke { name } => {
                validate_webhook_name(name.as_str())?;
                client
                    .post_control_json(
                        &format!("{}/webhooks/revoke", url.path()),
                        &json!({ "name": name }),
                    )
                    .await?
            }
        },
    };
    super::print_json(&response)
}

fn validate_webhook_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 128 {
        bail!("webhook name must be 1-128 characters");
    }
    if name.chars().any(|c| c.is_control() || c.is_whitespace()) {
        bail!("webhook name must not contain whitespace or control characters");
    }
    if matches!(name, "." | "..") {
        bail!("invalid webhook name");
    }
    Ok(())
}

fn caller_agent_id() -> Result<Option<String>> {
    // The shared context parser treats some present but invalid values as
    // absent. Inbox commands must never turn such a declaration into operator
    // mode (or silently discard malformed optional provenance).
    for name in [
        HOLON_CALLER_AGENT_ID_ENV,
        HOLON_CALLER_AUTHORITY_CLASS_ENV,
        HOLON_CALLER_SOURCE_TASK_ID_ENV,
        HOLON_CALLER_SOURCE_TURN_ID_ENV,
        HOLON_CALLER_SOURCE_WORK_ITEM_ID_ENV,
        HOLON_CALLER_SOURCE_ACTIVATION_ID_ENV,
    ] {
        if let Some(raw) = std::env::var_os(name) {
            let value = raw
                .to_str()
                .filter(|value| {
                    !value.is_empty()
                        && *value == value.trim()
                        && !value.chars().any(char::is_control)
                })
                .ok_or_else(|| anyhow!("invalid inbox caller context: {name}"))?;
            if name == HOLON_CALLER_AGENT_ID_ENV {
                validate_agent_id_format(value)
                    .map_err(|_| anyhow!("invalid inbox caller context: {name}"))?;
            }
        }
    }

    let context = super::cli_invocation_context().map_err(|_| {
        anyhow!(
            "invalid inbox caller context: check {HOLON_CALLER_AGENT_ID_ENV} \
             and {HOLON_CALLER_AUTHORITY_CLASS_ENV}"
        )
    })?;
    super::authority_class_for_cli_context(context.clone())?;
    Ok(context.map(|context| context.caller_agent_id))
}

fn page_query(options: &InboxReadOptions) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    if let Some(position) = options.after_position {
        query.append_pair("after_position", &position.to_string());
    }
    if let Some(binding) = &options.binding_id {
        query.append_pair("binding_id", binding);
    }
    if let Some(group) = &options.group_key {
        query.append_pair("group_key", group);
    }
    if options.group_by_key {
        query.append_pair("group_by_key", "true");
    }
    if options.include_acked {
        query.append_pair("include_acked", "true");
    }
    if let Some(limit) = options.limit {
        query.append_pair("limit", &limit.to_string());
    }
    let query = query.finish();
    if query.is_empty() {
        query
    } else {
        format!("?{query}")
    }
}
