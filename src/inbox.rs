use anyhow::{anyhow, bail, Result};
use holon::{
    cli::{
        InboxCommands, InboxFilterArgs, InboxReadOptions, InboxSubCommands, InboxSubDelivery,
        InboxSubscribeArgs, InboxWebhookCommands, InboxWebhookPolicy,
    },
    client::LocalClient,
    config::AppConfig,
};
use serde_json::{json, Map, Value};
use url::Url;

pub(super) async fn handle(config: AppConfig, json: bool, command: InboxCommands) -> Result<()> {
    let caller = super::control_caller()?;
    let client = LocalClient::new(config)?.with_caller_agent_id(caller.clone())?;
    let explicit_agent = match &command {
        InboxCommands::Status { agent }
        | InboxCommands::Read { agent, .. }
        | InboxCommands::Context { agent, .. }
        | InboxCommands::Lookup { agent, .. }
        | InboxCommands::Ack { agent, .. }
        | InboxCommands::Webhook { agent, .. }
        | InboxCommands::Subscribe { agent, .. }
        | InboxCommands::FollowPr { agent, .. }
        | InboxCommands::Sub { agent, .. } => agent.as_deref(),
    };
    let agent_id = super::control_target(&client, explicit_agent, caller.as_deref()).await?;

    // Captured before `command` is consumed below: `doctor` without the
    // top-level `--json` renders compact human-readable diagnostics.
    let doctor_human = !json
        && matches!(
            &command,
            InboxCommands::Sub {
                command: InboxSubCommands::Doctor { .. },
                ..
            }
        );

    // Keep user-supplied path segments and query values separate from the route.
    let mut agent_root = Url::parse("http://localhost")?;
    agent_root
        .path_segments_mut()
        .map_err(|_| anyhow!("failed to construct agent control path"))?
        .extend(["control", "agents", &agent_id]);
    let agent_path = agent_root.path().to_owned();

    let mut url = agent_root;
    url.path_segments_mut()
        .map_err(|_| anyhow!("failed to construct inbox path"))?
        .push("inbox");

    let response = match command {
        InboxCommands::Status { .. } => {
            aggregate_inbox_status(&client, &agent_path, url.path()).await?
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
        InboxCommands::FollowPr {
            pr_ref, connector, ..
        } => {
            follow_pr(
                &client,
                &agent_id,
                &agent_path,
                url.path(),
                &pr_ref,
                connector.as_deref(),
            )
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
        let stop_reason = entry.get("stop_reason").and_then(Value::as_str);
        let generation = match entry.get("generation").and_then(Value::as_u64) {
            Some(generation) => generation.to_string(),
            None => "-".to_string(),
        };
        match stop_reason {
            Some(stop_reason) => println!(
                "{binding_id}  {status} ({stop_reason})  generation={generation}  checkpoint={}  gap_detected={}",
                flag_word(entry.get("has_checkpoint")),
                flag_word(entry.get("gap_detected")),
            ),
            None => println!(
                "{binding_id}  {status}  generation={generation}  checkpoint={}  gap_detected={}",
                flag_word(entry.get("has_checkpoint")),
                flag_word(entry.get("gap_detected")),
            ),
        }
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

async fn aggregate_inbox_status(
    client: &LocalClient,
    agent_path: &str,
    inbox_path: &str,
) -> Result<Value> {
    let mut status: Value = client
        .get_control_json(&format!("{inbox_path}/status"))
        .await?;

    let connectors_result: Result<Value> = client
        .get_control_json(&format!("{agent_path}/connectors"))
        .await;
    let subscriptions_result: Result<Value> = client
        .get_control_json(&format!("{inbox_path}/subscriptions"))
        .await;

    let Some(obj) = status.as_object_mut() else {
        return Ok(status);
    };

    let (connector_access, connector_access_error) = match connectors_result {
        Ok(payload) => {
            let items = payload
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            (Some(items), None)
        }
        Err(err) => (None, Some(err.to_string())),
    };

    let (subscriptions, subscriptions_error) = match subscriptions_result {
        Ok(payload) => {
            let items = payload
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            (Some(items), None)
        }
        Err(err) => (None, Some(err.to_string())),
    };

    let legacy_migrated_connectors = connector_access
        .as_ref()
        .map(|items| {
            items
                .iter()
                .filter(|item| {
                    item.get("source").and_then(Value::as_str) == Some("legacy_migrated")
                })
                .count()
        })
        .unwrap_or(0);
    let mut active_subscriptions = 0usize;
    let mut degraded_subscriptions = 0usize;
    let mut stopped_subscriptions = 0usize;
    if let Some(items) = subscriptions.as_ref() {
        for sub in items {
            let status_str = sub.get("status").and_then(Value::as_str).unwrap_or("");
            let stop_reason = sub.get("stop_reason").and_then(Value::as_str);
            match status_str {
                "active" | "opening" => active_subscriptions += 1,
                "degraded" => degraded_subscriptions += 1,
                "paused" if stop_reason == Some("authorization_revoked") => {
                    degraded_subscriptions += 1;
                }
                "paused" | "revoked" => stopped_subscriptions += 1,
                _ => {}
            }
        }
    }

    obj.insert(
        "connector_access".to_owned(),
        match &connector_access {
            Some(items) => Value::Array(items.clone()),
            None => Value::Null,
        },
    );
    if let Some(err) = connector_access_error {
        obj.insert("connector_access_error".to_owned(), Value::String(err));
    }
    obj.insert(
        "subscriptions".to_owned(),
        match &subscriptions {
            Some(items) => Value::Array(items.clone()),
            None => Value::Null,
        },
    );
    if let Some(err) = subscriptions_error {
        obj.insert("subscriptions_error".to_owned(), Value::String(err));
    }
    obj.insert(
        "summary".to_owned(),
        json!({
            "connector_access_count": connector_access.as_ref().map(Vec::len),
            "legacy_migrated_connectors": legacy_migrated_connectors,
            "active_subscriptions": active_subscriptions,
            "degraded_subscriptions": degraded_subscriptions,
            "stopped_subscriptions": stopped_subscriptions,
        }),
    );

    Ok(status)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PrTarget {
    repo: String,
    number: u64,
}

fn parse_pr_ref(raw: &str) -> Result<PrTarget> {
    let trimmed = raw.trim();
    let Some((repo, num_raw)) = trimmed.split_once('#') else {
        bail!("invalid PR reference '{raw}'; expected OWNER/REPO#NUMBER");
    };
    let mut segments = repo.split('/');
    let owner = segments.next().unwrap_or("");
    let name = segments.next().unwrap_or("");
    if owner.is_empty()
        || name.is_empty()
        || segments.next().is_some()
        || matches!(owner, "." | "..")
        || matches!(name, "." | "..")
        || repo.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        bail!("invalid repository '{repo}' in PR reference '{raw}'; expected OWNER/REPO#NUMBER");
    }
    let number: u64 = num_raw
        .parse()
        .map_err(|_| anyhow!("invalid PR number '{num_raw}' in PR reference '{raw}'"))?;
    if number == 0 {
        bail!("PR number must be greater than zero in '{raw}'");
    }
    Ok(PrTarget {
        repo: repo.to_owned(),
        number,
    })
}

struct FollowPrFeedSpec {
    event_name: &'static str,
    quiet_window_ms: Option<u64>,
    max_hold_ms: Option<u64>,
}

const FOLLOW_PR_FEEDS: [FollowPrFeedSpec; 2] = [
    FollowPrFeedSpec {
        event_name: "github.pr.activity",
        quiet_window_ms: Some(60_000),
        max_hold_ms: Some(180_000),
    },
    FollowPrFeedSpec {
        event_name: "github.pr.checks_settled",
        quiet_window_ms: None,
        max_hold_ms: None,
    },
];

enum ExistingFeedPlan {
    Reuse { binding_id: String, status: String },
    Resume,
    Create,
}

fn subscription_matches_pr(
    sub: &Value,
    connector_id: &str,
    event_name: &str,
    target: &PrTarget,
) -> bool {
    if sub.get("connector_id").and_then(Value::as_str) != Some(connector_id) {
        return false;
    }
    if sub.get("event_name").and_then(Value::as_str) != Some(event_name) {
        return false;
    }
    let Some(args) = sub.get("arguments").and_then(Value::as_object) else {
        return false;
    };
    if args.len() != 2 {
        return false;
    }
    let repo_match = args.get("repo").and_then(Value::as_str) == Some(target.repo.as_str());
    let number_match = args.get("number").and_then(Value::as_u64) == Some(target.number);
    repo_match && number_match
}

fn check_feed_compatibility(sub: &Value, spec: &FollowPrFeedSpec) -> Result<()> {
    let delivery = sub
        .get("delivery_mode")
        .and_then(Value::as_str)
        .unwrap_or("");
    if delivery != "poll" {
        bail!(
            "existing '{}' subscription '{}' has conflicting delivery_mode '{}' (expected 'poll')",
            spec.event_name,
            sub.get("binding_id").and_then(Value::as_str).unwrap_or("-"),
            delivery
        );
    }
    let policy = sub
        .get("notify_policy")
        .and_then(Value::as_str)
        .unwrap_or("");
    if policy != "coalesced" {
        bail!(
            "existing '{}' subscription '{}' has conflicting notify_policy '{}' (expected 'coalesced')",
            spec.event_name,
            sub.get("binding_id").and_then(Value::as_str).unwrap_or("-"),
            policy
        );
    }
    if sub.get("retire_on_terminal").and_then(Value::as_bool) != Some(true) {
        bail!(
            "existing '{}' subscription '{}' has conflicting retire_on_terminal (expected true)",
            spec.event_name,
            sub.get("binding_id").and_then(Value::as_str).unwrap_or("-")
        );
    }
    if sub.get("filters").is_some_and(|v| !v.is_null()) {
        bail!(
            "existing '{}' subscription '{}' defines custom filters that conflict with follow-pr defaults",
            spec.event_name,
            sub.get("binding_id").and_then(Value::as_str).unwrap_or("-")
        );
    }
    if let Some(expected_quiet) = spec.quiet_window_ms {
        if sub.get("quiet_window_ms").and_then(Value::as_u64) != Some(expected_quiet) {
            bail!(
                "existing '{}' subscription '{}' has conflicting quiet_window_ms (expected {})",
                spec.event_name,
                sub.get("binding_id").and_then(Value::as_str).unwrap_or("-"),
                expected_quiet
            );
        }
    }
    if let Some(expected_hold) = spec.max_hold_ms {
        if sub.get("max_hold_ms").and_then(Value::as_u64) != Some(expected_hold) {
            bail!(
                "existing '{}' subscription '{}' has conflicting max_hold_ms (expected {})",
                spec.event_name,
                sub.get("binding_id").and_then(Value::as_str).unwrap_or("-"),
                expected_hold
            );
        }
    }
    Ok(())
}

async fn follow_pr(
    client: &LocalClient,
    agent_id: &str,
    agent_path: &str,
    inbox_path: &str,
    pr_ref: &str,
    explicit_connector: Option<&str>,
) -> Result<Value> {
    let target = parse_pr_ref(pr_ref)?;
    if let Some(id) = explicit_connector {
        super::mcp::validate_segment(id, "connector ID")?;
    }

    // 1. Verify connector access (never modifies connectors, credentials, or access).
    let connectors_resp: Value = client
        .get_control_json(&format!("{agent_path}/connectors"))
        .await?;
    let accessible = connectors_resp
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let connector_id = if let Some(explicit_id) = explicit_connector {
        let Some(item) = accessible
            .iter()
            .find(|item| item.get("connector_id").and_then(Value::as_str) == Some(explicit_id))
        else {
            bail!(
                "agent '{agent_id}' does not have access to connector '{explicit_id}'; grant connector access before following a PR"
            );
        };
        let supports_events = item
            .get("granted_events")
            .and_then(Value::as_array)
            .is_some_and(|events| !events.is_empty());
        if !supports_events {
            bail!("connector '{explicit_id}' does not support MCP event subscriptions");
        }
        explicit_id.to_owned()
    } else {
        let mcp_candidates: Vec<String> = accessible
            .iter()
            .filter(|item| {
                item.get("granted_events")
                    .and_then(Value::as_array)
                    .is_some_and(|events| !events.is_empty())
            })
            .filter_map(|item| {
                item.get("connector_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        match mcp_candidates.len() {
            0 => bail!(
                "no accessible MCP connector found for agent '{agent_id}'; grant connector access before following a PR"
            ),
            1 => mcp_candidates.into_iter().next().unwrap(),
            _ => bail!(
                "multiple accessible MCP connectors found for agent '{agent_id}': {:?}; specify --connector <CONNECTOR_ID>",
                mcp_candidates
            ),
        }
    };

    // 2. Inspect existing subscriptions and validate conflicts BEFORE any mutation.
    let existing_resp: Value = client
        .get_control_json(&format!("{inbox_path}/subscriptions"))
        .await?;
    let existing_items = existing_resp
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut plans: Vec<(&FollowPrFeedSpec, ExistingFeedPlan)> =
        Vec::with_capacity(FOLLOW_PR_FEEDS.len());
    for spec in &FOLLOW_PR_FEEDS {
        let matching: Vec<&Value> = existing_items
            .iter()
            .filter(|sub| subscription_matches_pr(sub, &connector_id, spec.event_name, &target))
            .collect();
        if matching.len() > 1 {
            bail!(
                "multiple existing '{}' subscriptions found for {}#{} on connector '{}'; resolve manually via `holon inbox sub list`",
                spec.event_name,
                target.repo,
                target.number,
                connector_id
            );
        }
        let plan = if let Some(sub) = matching.first() {
            let status = sub.get("status").and_then(Value::as_str).unwrap_or("");
            let binding_id = sub
                .get("binding_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            match status {
                "active" | "opening" => {
                    check_feed_compatibility(sub, spec)?;
                    ExistingFeedPlan::Reuse {
                        binding_id,
                        status: status.to_owned(),
                    }
                }
                "degraded" => {
                    check_feed_compatibility(sub, spec)?;
                    ExistingFeedPlan::Resume
                }
                _ => ExistingFeedPlan::Resume,
            }
        } else {
            ExistingFeedPlan::Create
        };
        plans.push((spec, plan));
    }

    // 3. Apply missing/resumed narrow subscriptions; roll back newly created items on partial failure.
    let mut created_in_this_call: Vec<String> = Vec::new();
    let mut results: Vec<Value> = Vec::with_capacity(FOLLOW_PR_FEEDS.len());

    for (spec, plan) in plans {
        match plan {
            ExistingFeedPlan::Reuse { binding_id, status } => {
                results.push(json!({
                    "event_name": spec.event_name,
                    "binding_id": binding_id,
                    "status": status,
                    "action": "reused",
                }));
            }
            ExistingFeedPlan::Create | ExistingFeedPlan::Resume => {
                let mut body = json!({
                    "event_name": spec.event_name,
                    "connector_id": connector_id,
                    "arguments": {
                        "repo": target.repo,
                        "number": target.number,
                    },
                    "delivery": "poll",
                    "policy": "coalesced",
                    "retire_on_terminal": true,
                });
                if let Some(quiet_window_ms) = spec.quiet_window_ms {
                    body["quiet_window_ms"] = json!(quiet_window_ms);
                }
                if let Some(max_hold_ms) = spec.max_hold_ms {
                    body["max_hold_ms"] = json!(max_hold_ms);
                }
                match client
                    .post_control_json::<_, Value>(&format!("{inbox_path}/subscriptions"), &body)
                    .await
                {
                    Ok(added) => {
                        let binding_id = added
                            .get("binding_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let status = added
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("opening")
                            .to_owned();
                        let created = added
                            .get("created")
                            .and_then(Value::as_bool)
                            .unwrap_or(matches!(plan, ExistingFeedPlan::Create));
                        if created && !binding_id.is_empty() {
                            created_in_this_call.push(binding_id.clone());
                        }
                        let action = if created { "created" } else { "resumed" };
                        results.push(json!({
                            "event_name": spec.event_name,
                            "binding_id": binding_id,
                            "status": status,
                            "action": action,
                        }));
                    }
                    Err(err) => {
                        let mut rollback_failures = Vec::new();
                        for created_id in &created_in_this_call {
                            let mut del_url = Url::parse("http://localhost")?;
                            del_url
                                .path_segments_mut()
                                .map_err(|_| anyhow!("failed to construct rollback path"))?
                                .extend([
                                    "control",
                                    "agents",
                                    agent_id,
                                    "inbox",
                                    "subscriptions",
                                    created_id,
                                ]);
                            if let Err(rollback_err) = client
                                .delete_control_json::<_, Value>(del_url.path(), &json!({}))
                                .await
                            {
                                rollback_failures.push(format!("{created_id}: {rollback_err}"));
                            }
                        }
                        if rollback_failures.is_empty() && !created_in_this_call.is_empty() {
                            bail!(
                                "failed to subscribe to '{}' for {}#{}: {err} (rolled back newly created subscription(s): {:?})",
                                spec.event_name,
                                target.repo,
                                target.number,
                                created_in_this_call
                            );
                        } else if !rollback_failures.is_empty() {
                            bail!(
                                "failed to subscribe to '{}' for {}#{}: {err} (rollback also encountered errors: {:?})",
                                spec.event_name,
                                target.repo,
                                target.number,
                                rollback_failures
                            );
                        } else {
                            bail!(
                                "failed to subscribe to '{}' for {}#{}: {err}",
                                spec.event_name,
                                target.repo,
                                target.number
                            );
                        }
                    }
                }
            }
        }
    }

    Ok(json!({
        "ok": true,
        "agent_id": agent_id,
        "connector_id": connector_id,
        "repo": target.repo,
        "number": target.number,
        "subscriptions": results,
    }))
}
