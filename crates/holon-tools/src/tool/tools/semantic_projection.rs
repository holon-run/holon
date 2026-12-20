//! Budgeted receipts shared by immediate delivery and history compaction.
use super::estimated_tokens;
use super::truncate_chars;
use crate::tool::spec::ToolResultEnvelope;
use serde_json::json;
use serde_json::Map;
use serde_json::Value;

fn fields(value: &Value, keys: &[&str]) -> Value {
    let mut result = Map::new();
    for key in keys {
        if let Some(value) = value.get(*key) {
            result.insert((*key).into(), value.clone());
        }
    }
    Value::Object(result)
}

pub fn work_item(value: &Value, objective_chars: usize) -> Value {
    let mut result = fields(
        value,
        &[
            "id",
            "state",
            "scheduling_state",
            "is_current",
            "is_runnable",
            "reason_code",
            "plan_artifact_status",
        ],
    );
    if objective_chars > 0 {
        if let Some(objective) = value.get("objective").and_then(Value::as_str) {
            result["objective"] = json!(truncate_chars(objective, objective_chars));
        }
        if let Some(blocker) = value.get("blocked_by").and_then(Value::as_str) {
            result["blocked_by"] = json!(truncate_chars(blocker, objective_chars));
        }
    }
    result
}

fn copy_warnings(value: &Value, result: &mut Value, chars: usize) {
    if let Some(warnings) = value["warnings"].as_array() {
        result["warnings"] = json!(warnings
            .iter()
            .take(8)
            .map(|warning| {
                if let Some(text) = warning.as_str() {
                    json!(truncate_chars(text, chars.clamp(32, 256)))
                } else {
                    let mut item = fields(warning, &["code"]);
                    if let Some(message) = warning["message"].as_str() {
                        item["message"] = json!(truncate_chars(message, chars.clamp(32, 256)));
                    }
                    item
                }
            })
            .collect::<Vec<_>>());
        result["warnings_omitted_count"] = json!(warnings.len().saturating_sub(8));
    }
}

fn transition(value: &Value, chars: usize) -> Value {
    let mut result = fields(
        value,
        &[
            "previous_work_item_id",
            "current_work_item_id",
            "frame_id",
            "suspended_work_item_id",
            "active_work_item_id",
            "return_policy",
            "previous_readiness",
            "current_readiness",
            "switch_kind",
            "terminal_transition",
            "current_focus_mode",
            "blocker_cleared",
        ],
    );
    if let Some(reason) = value["reason"].as_str() {
        result["reason"] = json!(truncate_chars(reason, chars.min(128)));
    }
    copy_warnings(value, &mut result, chars);
    result
}

fn text_preview(value: &str, chars: usize) -> Value {
    let content = value.chars().take(chars).collect::<String>();
    json!({
        "content": content,
        "shown_chars": content.chars().count(),
        "range_unit": "unicode_scalar",
        "start": 0,
        "end_exclusive": content.chars().count(),
        "projection_truncated": content.len() < value.len(),
    })
}

fn command(value: &Value, chars: usize) -> Value {
    let mut result = fields(
        value,
        &[
            "outcome",
            "exit_status",
            "truncated",
            "stdout_total_lines",
            "stdout_total_chars",
            "stderr_total_lines",
            "stderr_total_chars",
            "artifacts",
            "stdout_artifact",
            "stderr_artifact",
            "stdout_ref",
            "stderr_ref",
            "task_handle",
            "initial_output_truncated",
        ],
    );
    for key in ["stdout_preview", "stderr_preview", "initial_output_preview"] {
        if let Some(text) = value.get(key).and_then(Value::as_str) {
            result[key] = text_preview(text, chars);
        }
    }
    result
}

fn generic_facts(value: &Value, depth: usize, nodes: &mut usize) -> Option<Value> {
    if depth > 3 || *nodes == 0 {
        return None;
    }
    *nodes -= 1;
    match value {
        Value::Object(map) => {
            let mut facts = Map::new();
            for (key, value) in map.iter().take(32) {
                if *nodes == 0 {
                    break;
                }
                if !value.is_object()
                    && !value.is_array()
                    && (matches!(
                        key.as_str(),
                        "id" | "state" | "status" | "count" | "total" | "returned"
                    ) || key.ends_with("_id")
                        || key.ends_with("_ref")
                        || key.ends_with("_count"))
                {
                    *nodes -= 1;
                    let value = if matches!(key.as_str(), "state" | "status") {
                        value
                            .as_str()
                            .map(|text| json!(truncate_chars(text, 96)))
                            .unwrap_or_else(|| value.clone())
                    } else {
                        value.clone()
                    };
                    facts.insert(key.clone(), value);
                } else if let Some(nested) = generic_facts(value, depth + 1, nodes) {
                    facts.insert(key.clone(), nested);
                }
            }
            (!facts.is_empty()).then_some(Value::Object(facts))
        }
        Value::Array(items) => {
            let items = items
                .iter()
                .take(4)
                .filter_map(|item| generic_facts(item, depth + 1, nodes))
                .collect::<Vec<_>>();
            (!items.is_empty()).then_some(Value::Array(items))
        }
        _ => None,
    }
}

fn semantic_result(name: &str, value: &Value, chars: usize, rows: usize) -> Value {
    match name {
        "WaitFor" => fields(
            value,
            &[
                "continuation",
                "disposition",
                "scope",
                "owner",
                "work_item_id",
                "waiter_work_item_id",
                "requested_work_item_id",
                "owner_selection",
                "task_id",
                "result_message_id",
                "wait_condition_id",
                "claimed_by_work_item_id",
                "wake",
                "wait_registered",
                "expected_output",
            ],
        ),
        "ListWorkItems" => {
            let mut result = fields(
                value,
                &["filter", "limit", "returned", "total_matching", "context"],
            );
            let items = value.get("work_items").and_then(Value::as_array);
            let shown = items.map_or(0, |items| items.len().min(rows));
            result["work_items"] = json!(items
                .into_iter()
                .flatten()
                .take(shown)
                .map(|item| {
                    let mut row = work_item(item, chars.min(96));
                    if chars > 1024 {
                        if let Some(todo) = item.get("todo_list") {
                            row["todo_list"] = todo.clone();
                        }
                    }
                    row
                })
                .collect::<Vec<_>>());
            result["shown"] = json!(shown);
            result["omitted_count"] = json!(items.map_or(0, Vec::len) - shown);
            let mut omitted = vec![
                "plan_artifact",
                "plan_artifact_status",
                "completion_report",
                "work_refs",
            ];
            if chars <= 1024 {
                omitted.push("todo_list");
            }
            result["details_omitted"] = json!(omitted);
            result
        }
        "PickWorkItem" | "CompleteWorkItem" => {
            let mut result = fields(
                value,
                &[
                    "current_work_item_id",
                    "transition",
                    "terminal_transition",
                    "binding_note",
                    "continuation_created",
                    "continuation_resolved",
                    "continuation_resumed",
                    "completed_transition",
                    "completion_mode",
                    "completion_phase",
                    "work_item_id",
                    "request_id",
                    "status",
                    "completion_report_promoted",
                    "warnings",
                ],
            );
            for key in [
                "transition",
                "continuation_created",
                "continuation_resolved",
                "continuation_resumed",
            ] {
                if let Some(value) = value.get(key).filter(|value| value.is_object()) {
                    result[key] = transition(value, chars);
                }
            }
            for key in ["previous_work_item", "current_work_item", "work_item"] {
                if let Some(item) = value.get(key) {
                    result[key] = work_item(item, chars.min(96));
                }
            }
            copy_warnings(value, &mut result, chars);
            result
        }
        "MemoryGet" => {
            let memory = &value["memory"];
            let mut result = fields(
                memory,
                &["source_ref", "kind", "truncated", "source_artifact"],
            );
            if chars >= 256 {
                if let Some(title) = memory["title"].as_str() {
                    result["title"] = json!(truncate_chars(title, 96));
                }
            }
            if let Some(content) = memory["content"].as_str() {
                result["preview"] = text_preview(content, chars);
            }
            json!({"memory": result})
        }
        "ExecCommand" => command(value, chars),
        "ExecCommandBatch" => {
            let mut result = fields(
                value,
                &[
                    "item_count",
                    "completed_count",
                    "failed_count",
                    "rejected_count",
                    "skipped_count",
                ],
            );
            let items = value["items"].as_array();
            result["items"] = json!(items
                .into_iter()
                .flatten()
                .take(rows)
                .map(|item| {
                    let mut result =
                        fields(item, &["index", "status", "error_kind", "error_message"]);
                    if let Some(output) = item.get("result") {
                        result["result"] = command(output, chars);
                    }
                    result
                })
                .collect::<Vec<_>>());
            result["omitted_count"] = json!(items.map_or(0, Vec::len).saturating_sub(rows));
            result
        }
        _ => {
            let mut result = match generic_facts(value, 0, &mut 64) {
                Some(Value::Object(map)) => Value::Object(map),
                Some(facts) => json!({"facts": facts}),
                None => json!({}),
            };
            if let Some(item) = value.get("work_item") {
                result["work_item"] = work_item(item, chars.min(96));
            }
            result["body_omitted"] = json!(true);
            result["result_type"] = json!(match value {
                Value::Null => "null",
                Value::Bool(_) => "boolean",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                Value::Array(_) => "array",
                Value::Object(_) => "object",
            });
            result["result_fields"] = json!(value
                .as_object()
                .map(|map| map.keys().take(32).collect::<Vec<_>>()));
            result
        }
    }
}

/// None means that even a useful receipt cannot fit; never emit an empty success.

pub fn project(
    envelope: &ToolResultEnvelope,
    output_ref: Option<&str>,
    budget: usize,
) -> Option<String> {
    let value = envelope.result.as_ref().unwrap_or(&Value::Null);
    let mut receipt = json!({
        "tool_name": envelope.tool_name,
        "status": envelope.status,
        "provider_projection_truncated": true,
    });
    if let Some(reference) = output_ref.or_else(|| value["output_ref"].as_str()) {
        receipt["output_ref"] = json!(reference);
    }
    if let Some(artifact) = value.get("recovery_artifact") {
        receipt["recovery_artifact"] = artifact.clone();
    }
    if let Some(summary) = &envelope.summary_text {
        receipt["summary_text"] = json!(truncate_chars(summary, 256));
    }
    if let Some(input_coercion) = &envelope.input_coercion {
        receipt["input_coercion"] = json!(input_coercion);
    }
    if let Some(error) = &envelope.error {
        receipt["error"] = json!({
            "kind": error.kind,
            "message": truncate_chars(&error.message, 256),
            "recovery_hint": error.recovery_hint.as_deref().map(|text| truncate_chars(text, 256)),
            "retryable": error.retryable,
        });
    }
    // Remove optional detail and shorten text before ever dropping identities.
    for rows in [usize::MAX, 64, 32, 16, 8, 4, 1, 0] {
        if rows == 0 && envelope.tool_name == "ExecCommandBatch" {
            continue;
        }
        for chars in [
            budget.saturating_mul(4),
            budget.saturating_mul(3),
            budget.saturating_mul(2),
            4096,
            2048,
            1024,
            256,
            96,
            32,
            0,
        ] {
            if let Some(summary) = &envelope.summary_text {
                receipt["summary_text"] = json!(truncate_chars(summary, chars.clamp(32, 256)));
            }
            if chars == 0
                && matches!(
                    envelope.tool_name.as_str(),
                    "MemoryGet" | "ExecCommand" | "ExecCommandBatch"
                )
            {
                continue;
            }
            receipt["result"] = semantic_result(&envelope.tool_name, value, chars, rows);
            let rendered = serde_json::to_string(&receipt).ok()?;
            if estimated_tokens(&rendered) <= budget {
                return Some(rendered);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests;
