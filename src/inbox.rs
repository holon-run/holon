use anyhow::{anyhow, bail, Result};
use holon::{
    cli::{
        InboxCommands, InboxFilterArgs, InboxReadOptions, InboxSubCommands, InboxSubDelivery,
        InboxSubscribeArgs, InboxWebhookCommands, InboxWebhookPolicy,
    },
    client::LocalClient,
    config::AppConfig,
    types::{
        ids::validate_agent_id_format, HOLON_CALLER_AGENT_ID_ENV, HOLON_CALLER_AUTHORITY_CLASS_ENV,
        HOLON_CALLER_SOURCE_ACTIVATION_ID_ENV, HOLON_CALLER_SOURCE_TASK_ID_ENV,
        HOLON_CALLER_SOURCE_TURN_ID_ENV, HOLON_CALLER_SOURCE_WORK_ITEM_ID_ENV,
    },
};
use serde_json::{json, Map, Value};
use url::Url;

pub(super) async fn handle(config: AppConfig, command: InboxCommands) -> Result<()> {
    let caller = caller_agent_id()?;
    let client = LocalClient::new(config)?.with_caller_agent_id(caller.clone())?;
    let explicit_agent = match &command {
        InboxCommands::Status { agent }
        | InboxCommands::Read { agent, .. }
        | InboxCommands::Context { agent, .. }
        | InboxCommands::Lookup { agent, .. }
        | InboxCommands::Ack { agent, .. }
        | InboxCommands::Webhook { agent, .. }
        | InboxCommands::Subscribe { agent, .. }
        | InboxCommands::Sub { agent, .. } => agent.as_deref(),
    };
    let agent_id = match explicit_agent.or(caller.as_deref()) {
        Some(agent) => agent.to_owned(),
        None => client
            .configured_default_agent_id()
            .await?
            .ok_or_else(|| anyhow!("no default agent configured; create an agent first"))?,
    };
    validate_agent_id_format(&agent_id)?;

    // Captured before `command` is consumed below: `doctor` without `--json`
    // renders compact human-readable diagnostics instead of raw JSON.
    let doctor_human = matches!(
        &command,
        InboxCommands::Sub {
            command: InboxSubCommands::Doctor { json: false, .. },
            ..
        }
    );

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
        InboxCommands::Context {
            position,
            before,
            after,
            ..
        } => {
            {
                let mut query = url.query_pairs_mut();
                query.append_pair("position", &position.to_string());
                if let Some(before) = before {
                    query.append_pair("before", &before.to_string());
                }
                if let Some(after) = after {
                    query.append_pair("after", &after.to_string());
                }
            }
            client
                .get_control_json(&format!(
                    "{}/context?{}",
                    url.path(),
                    url.query().unwrap_or_default()
                ))
                .await?
        }
        InboxCommands::Lookup {
            entity_key,
            operation_key,
            after_position,
            limit,
            ..
        } => {
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            if let Some(key) = entity_key {
                query.append_pair("entity_key", &key);
            }
            if let Some(key) = operation_key {
                query.append_pair("operation_key", &key);
            }
            if let Some(position) = after_position {
                query.append_pair("after_position", &position.to_string());
            }
            if let Some(limit) = limit {
                query.append_pair("limit", &limit.to_string());
            }
            client
                .get_control_json(&format!("{}/lookup?{}", url.path(), query.finish()))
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
                filters,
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
                add_filters(&mut body, filters);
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
        InboxCommands::Subscribe { subscription, .. }
        | InboxCommands::Sub {
            command: InboxSubCommands::Add(subscription),
            ..
        } => {
            let InboxSubscribeArgs {
                event_name,
                connector,
                args,
                args_json,
                policy,
                quiet_window_ms,
                max_hold_ms,
                delivery,
                retire_on_terminal,
                ttl,
                filters,
            } = subscription;
            if event_name.trim().is_empty() {
                bail!("event_name must not be empty");
            }
            let arguments = super::mcp::parse_key_value_and_json_args(&args, args_json.as_deref())?;
            let mut body = json!({
                "event_name": event_name,
                "arguments": Value::Object(arguments),
            });
            if let Some(connector_id) = connector {
                body["connector_id"] = json!(connector_id);
            }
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
            if let Some(delivery) = delivery {
                body["delivery"] = match delivery {
                    InboxSubDelivery::Auto => json!("auto"),
                    InboxSubDelivery::Poll => json!("poll"),
                    InboxSubDelivery::Stream => json!("stream"),
                };
            }
            if let Some(retire) = retire_on_terminal {
                body["retire_on_terminal"] = json!(retire);
            }
            if let Some(raw_ttl) = ttl {
                body["ttl_ms"] = json!(parse_duration_ms(&raw_ttl)?);
            }
            add_filters(&mut body, filters);
            client
                .post_control_json(&format!("{}/subscriptions", url.path()), &body)
                .await?
        }
        InboxCommands::Sub {
            command: InboxSubCommands::List,
            ..
        } => {
            client
                .get_control_json(&format!("{}/subscriptions", url.path()))
                .await?
        }
        InboxCommands::Sub {
            command: InboxSubCommands::Status { binding_id },
            ..
        } => {
            super::mcp::validate_segment(&binding_id, "subscription binding ID")?;
            url.path_segments_mut()
                .map_err(|_| anyhow!("failed to construct inbox subscription path"))?
                .extend(["subscriptions", &binding_id]);
            client.get_control_json(url.path()).await?
        }
        InboxCommands::Sub {
            command: InboxSubCommands::Doctor { binding_id, .. },
            ..
        } => match binding_id {
            Some(binding_id) => {
                super::mcp::validate_segment(&binding_id, "subscription binding ID")?;
                url.path_segments_mut()
                    .map_err(|_| anyhow!("failed to construct inbox subscription path"))?
                    .extend(["subscriptions", &binding_id]);
                client
                    .get_control_json(&format!("{}?view=diagnosis", url.path()))
                    .await?
            }
            None => {
                client
                    .get_control_json(&format!("{}/subscriptions?view=diagnosis", url.path()))
                    .await?
            }
        },
        InboxCommands::Sub {
            command: InboxSubCommands::Remove { binding_id },
            ..
        } => {
            super::mcp::validate_segment(&binding_id, "subscription binding ID")?;
            url.path_segments_mut()
                .map_err(|_| anyhow!("failed to construct inbox subscription path"))?
                .extend(["subscriptions", &binding_id]);
            client.delete_control_json(url.path(), &json!({})).await?
        }
    };

    if doctor_human {
        print_subscription_diagnostics(&response);
        Ok(())
    } else {
        super::print_json(&response)
    }
}

/// Compact human-readable rendering for `holon inbox sub doctor`.
///
/// Reads only the diagnosis contract fields. `arguments`, `remote_checkpoint`,
/// and `last_error` are never printed even if a route response carries them.
fn print_subscription_diagnostics(response: &Value) {
    let entries: Vec<&Value> = if let Some(items) = response.get("items").and_then(Value::as_array)
    {
        items.iter().collect()
    } else if let Some(subscription) = response.get("subscription") {
        vec![subscription]
    } else {
        Vec::new()
    };
    if entries.is_empty() {
        println!("no MCP event subscriptions to diagnose");
        return;
    }
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            println!();
        }
        let binding_id = entry
            .get("binding_id")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let status = entry.get("status").and_then(Value::as_str).unwrap_or("-");
        let generation = match entry.get("generation").and_then(Value::as_u64) {
            Some(generation) => generation.to_string(),
            None => "-".to_string(),
        };
        println!(
            "{binding_id}  {status}  generation={generation}  checkpoint={}  gap_detected={}",
            flag_word(entry.get("has_checkpoint")),
            flag_word(entry.get("gap_detected")),
        );
        let diagnosis = entry.get("diagnosis");
        let reason_code = diagnosis
            .and_then(|diagnosis| diagnosis.get("reason_code"))
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let automatic_recovery = diagnosis
            .and_then(|diagnosis| diagnosis.get("automatic_recovery"))
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        println!("  reason: {reason_code}  automatic_recovery: {automatic_recovery}");
        let next_step = diagnosis
            .and_then(|diagnosis| diagnosis.get("next_step"))
            .and_then(Value::as_str)
            .unwrap_or("-");
        println!("  next: {next_step}");
        if let Some(rebuild_guidance) = diagnosis
            .and_then(|diagnosis| diagnosis.get("rebuild_guidance"))
            .and_then(Value::as_str)
        {
            println!("  rebuild: {rebuild_guidance}");
        }
    }
}

fn flag_word(value: Option<&Value>) -> &'static str {
    match value.and_then(Value::as_bool) {
        Some(true) => "yes",
        Some(false) => "no",
        None => "-",
    }
}

fn add_filters(body: &mut Value, args: InboxFilterArgs) {
    let mut filters = Map::new();
    if let Some(receive) = args.receive_filter {
        filters.insert("receive".to_owned(), Value::Object(receive));
    }
    if let Some(wake) = args.wake_filter {
        filters.insert("wake".to_owned(), Value::Object(wake));
    }
    if !filters.is_empty() {
        body["filters"] = Value::Object(filters);
    }
}

fn parse_duration_ms(raw: &str) -> Result<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("--ttl must not be empty");
    }
    let (num_str, multiplier) = if let Some(s) = trimmed.strip_suffix("ms") {
        (s, 1u64)
    } else if let Some(s) = trimmed.strip_suffix('s') {
        (s, 1_000u64)
    } else if let Some(s) = trimmed.strip_suffix('m') {
        (s, 60_000u64)
    } else if let Some(s) = trimmed.strip_suffix('h') {
        (s, 3_600_000u64)
    } else if let Some(s) = trimmed.strip_suffix('d') {
        (s, 86_400_000u64)
    } else {
        (trimmed, 1_000u64)
    };
    let value: u64 = num_str.trim().parse().map_err(|_| {
        anyhow!("invalid --ttl duration '{raw}'; expected e.g. 30s, 15m, 2h, 500ms")
    })?;
    let ms = value
        .checked_mul(multiplier)
        .ok_or_else(|| anyhow!("--ttl duration '{raw}' overflowed"))?;
    if ms == 0 {
        bail!("--ttl duration must be greater than zero");
    }
    Ok(ms)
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

pub(super) fn caller_agent_id() -> Result<Option<String>> {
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
