//! Connector-owned templates; the CLI only applies bounded, same-connector plans.
use super::*;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    version: u8,
    subscriptions: Vec<Feed>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Feed {
    event_name: String,
    arguments: Value,
    delivery: String,
    policy: String,
    retire_on_terminal: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    quiet_window_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_hold_ms: Option<u64>,
}

impl Plan {
    fn validate(&self, grants: &[Value]) -> Result<()> {
        if self.version != 1 || !(1..=16).contains(&self.subscriptions.len()) {
            bail!("expected a v1 follow plan with 1..16 subscriptions");
        }
        for (i, feed) in self.subscriptions.iter().enumerate() {
            let quiet = feed.quiet_window_ms.unwrap_or_default();
            let hold = feed.max_hold_ms.unwrap_or_default();
            if feed.event_name.is_empty()
                || feed.event_name.len() > 256
                || feed
                    .event_name
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control())
                || !feed.arguments.is_object()
                || !matches!(feed.delivery.as_str(), "poll" | "stream")
                || !matches!(feed.policy.as_str(), "coalesced" | "quiet")
                || quiet > hold
                || hold > 86_400_000
            {
                bail!("invalid follow subscription at index {i}");
            }
            if !grants.iter().any(|g| g == "*" || g == &feed.event_name) {
                bail!(
                    "event '{}' is not granted on this connector",
                    feed.event_name
                );
            }
            if self.subscriptions[..i].iter().any(|other| {
                other.event_name == feed.event_name && other.arguments == feed.arguments
            }) {
                bail!("duplicate follow subscription at index {i}");
            }
        }
        Ok(())
    }
}

pub(super) async fn expand(
    client: &LocalClient,
    agent_id: &str,
    agent_path: &str,
    connector: &str,
    request: Option<(String, String)>,
    dry_run: bool,
) -> Result<Value> {
    crate::mcp::validate_segment(connector, "connector ID")?;
    let connectors: Value = client
        .get_control_json(&format!("{agent_path}/connectors"))
        .await?;
    let grants = connectors["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["connector_id"] == connector))
        .and_then(|item| item["granted_events"].as_array())
        .filter(|events| !events.is_empty())
        .ok_or_else(|| anyhow!("no event access to connector '{connector}'"))?;
    let (tool, arguments) = match &request {
        None => ("follow_list", json!({})),
        Some((template, target)) => (
            "follow_expand",
            json!({"template":template, "target":target}),
        ),
    };
    let mut url = Url::parse("http://localhost")?;
    url.path_segments_mut()
        .map_err(|_| anyhow!("invalid connector path"))?
        .extend([
            "control",
            "agents",
            agent_id,
            "connectors",
            connector,
            "tools",
            "call",
        ]);
    let mut outcome: Value = client
        .post_control_json(url.path(), &json!({"tool_name":tool,"arguments":arguments}))
        .await?;
    if outcome["is_error"] != false
        || outcome["connector_id"] != connector
        || outcome["tool_name"] != tool
    {
        bail!("connector '{connector}' failed to run {tool}; check plugin support and target");
    }
    let data = outcome["structured_content"].take();
    if data.to_string().len() > 65536 {
        bail!("oversized follow result");
    }
    let Some((template, target)) = request else {
        if data["version"] != 1 || !data["templates"].is_array() {
            bail!("invalid follow catalog");
        }
        return Ok(data);
    };
    let plan: Plan = serde_json::from_value(data).map_err(|_| anyhow!("invalid follow plan"))?;
    plan.validate(grants)?;
    let results = apply(
        client,
        agent_id,
        &format!("{agent_path}/inbox"),
        connector,
        &plan.subscriptions,
        dry_run,
    )
    .await?;
    Ok(
        json!({"ok":true,"agent_id":agent_id,"connector_id":connector,"template":template,"target":target,"dry_run":dry_run,"subscriptions":results}),
    )
}
enum ExistingFeedPlan {
    Reuse { binding_id: String, status: String },
    Resume,
    Create,
}

fn check_feed_compatibility(sub: &Value, spec: &Feed) -> Result<()> {
    let delivery = if sub["delivery_mode"] == "push" {
        "stream"
    } else {
        sub["delivery_mode"].as_str().unwrap_or_default()
    };
    for (field, compatible) in [
        ("delivery_mode", delivery == spec.delivery),
        ("notify_policy", sub["notify_policy"] == spec.policy),
        (
            "retire_on_terminal",
            sub["retire_on_terminal"] == spec.retire_on_terminal,
        ),
        ("filters", sub["filters"].is_null()),
        // Omitted windows leave the existing schedule alone, as in follow-pr.
        (
            "quiet_window_ms",
            spec.quiet_window_ms
                .is_none_or(|ms| sub["quiet_window_ms"].as_u64().unwrap_or_default() == ms),
        ),
        (
            "max_hold_ms",
            spec.max_hold_ms
                .is_none_or(|ms| sub["max_hold_ms"].as_u64().unwrap_or_default() == ms),
        ),
    ] {
        if !compatible {
            bail!(
                "existing '{}' subscription {} has conflicting {field}",
                spec.event_name,
                sub["binding_id"]
            );
        }
    }
    Ok(())
}

// Compatibility adapter for older GitHub plugins without follow tools.
pub(super) async fn legacy_pr(
    client: &LocalClient,
    agent_id: &str,
    inbox_path: &str,
    connector_id: &str,
    target: &PrTarget,
) -> Result<Vec<Value>> {
    let feeds = ["github.pr.activity", "github.pr.checks_settled"].map(|event| Feed {
        event_name: event.to_owned(),
        arguments: json!({"repo":target.repo,"number":target.number}),
        delivery: "poll".into(),
        policy: "coalesced".into(),
        retire_on_terminal: true,
        quiet_window_ms: (event == "github.pr.activity").then_some(60_000),
        max_hold_ms: (event == "github.pr.activity").then_some(180_000),
    });
    apply(client, agent_id, inbox_path, connector_id, &feeds, false).await
}

async fn apply(
    client: &LocalClient,
    agent_id: &str,
    inbox_path: &str,
    connector_id: &str,
    feeds: &[Feed],
    dry_run: bool,
) -> Result<Vec<Value>> {
    // 2. Inspect existing subscriptions and validate conflicts BEFORE any mutation.
    let existing_resp: Value = client
        .get_control_json(&format!("{inbox_path}/subscriptions"))
        .await?;
    let existing_items = existing_resp
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("invalid subscription list"))?;

    let mut plans: Vec<(&Feed, ExistingFeedPlan)> = Vec::with_capacity(feeds.len());
    for spec in feeds {
        let matching: Vec<&Value> = existing_items
            .iter()
            .filter(|sub| {
                sub["connector_id"] == connector_id
                    && sub["event_name"] == spec.event_name
                    && sub["arguments"] == spec.arguments
            })
            .collect();
        if matching.len() > 1 {
            bail!(
                "multiple existing '{}' subscriptions found on connector '{}'; resolve manually via `holon inbox sub list`",
                spec.event_name,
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
    let mut results: Vec<Value> = Vec::with_capacity(feeds.len());

    for (spec, plan) in plans {
        if dry_run {
            let action = match plan {
                ExistingFeedPlan::Reuse { .. } => "reuse",
                ExistingFeedPlan::Resume => "resume",
                ExistingFeedPlan::Create => "create",
            };
            results.push(json!({"action":action, "subscription":spec}));
            continue;
        }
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
                let mut body = serde_json::to_value(spec)?;
                body["connector_id"] = json!(connector_id);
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
                            .unwrap_or(false);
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
                                "failed to subscribe to '{}': {err} (rolled back newly created subscription(s): {:?})",
                                spec.event_name,
                                created_in_this_call
                            );
                        } else if !rollback_failures.is_empty() {
                            bail!(
                                "failed to subscribe to '{}': {err} (rollback also encountered errors: {:?})",
                                spec.event_name,
                                rollback_failures
                            );
                        } else {
                            bail!("failed to subscribe to '{}': {err}", spec.event_name,);
                        }
                    }
                }
            }
        }
    }

    Ok(results)
}
