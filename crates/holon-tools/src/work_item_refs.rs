//! WorkItem references derived from supplied messages and tool records.

use chrono::Utc;
use holon_domain::{
    command_output_source_ref, command_receipt_source_ref, MessageBody, MessageEnvelope,
    ToolExecutionRecord, WorkItemRef, WorkItemRefKind, WorkItemRefStatus,
};
use serde_json::Value;
use url::Url;

use crate::helpers::command_preview;

pub fn message_work_refs(message: &MessageEnvelope) -> Vec<WorkItemRef> {
    let mut refs = Vec::new();
    for source_ref in message.source_refs.values() {
        if let Some(work_ref) = work_ref_from_source_ref(source_ref, "message source ref") {
            refs.push(work_ref);
        }
        refs.extend(extract_github_refs(source_ref, "message source ref", None));
    }
    refs.extend(extract_github_refs(
        &message_body_text(&message.body),
        "current input",
        None,
    ));
    refs
}

pub fn extract_tool_refs(tool: &ToolExecutionRecord) -> Vec<WorkItemRef> {
    let mut refs = Vec::new();
    match tool.tool_name.as_str() {
        "ApplyPatch" => {
            if let Some(input) = tool
                .input
                .as_str()
                .or_else(|| tool.input.get("patch").and_then(Value::as_str))
            {
                for path in extract_patch_files(input) {
                    refs.push(work_ref(
                        WorkItemRefKind::File,
                        path.clone(),
                        Some(path),
                        "file changed by ApplyPatch",
                        None,
                    ));
                }
            }
        }
        crate::names::EXEC_COMMAND => {
            if let Some(cmd) = tool.input.get("cmd").and_then(Value::as_str) {
                let cmd_ref = command_receipt_source_ref(&tool.id, None);
                refs.push(work_ref(
                    WorkItemRefKind::ToolExecution,
                    cmd_ref.clone(),
                    Some(command_preview(cmd)),
                    "command executed for this WorkItem",
                    Some(cmd_ref.clone()),
                ));
                refs.push(work_ref(
                    WorkItemRefKind::ToolExecution,
                    command_output_source_ref(&tool.id, None, "output"),
                    Some(format!("{} output", command_preview(cmd))),
                    "command output may need reopening",
                    Some(command_output_source_ref(&tool.id, None, "output")),
                ));
                refs.extend(extract_github_refs(
                    cmd,
                    "GitHub command inspected",
                    Some(cmd_ref),
                ));
            }
        }
        crate::names::EXEC_COMMAND_BATCH => {
            if let Some(items) = tool.input.get("items").and_then(Value::as_array) {
                for (offset, item) in items.iter().enumerate() {
                    if let Some(cmd) = item.get("cmd").and_then(Value::as_str) {
                        let index = offset + 1;
                        let cmd_ref = command_receipt_source_ref(&tool.id, Some(index));
                        refs.push(work_ref(
                            WorkItemRefKind::ToolExecution,
                            cmd_ref.clone(),
                            Some(command_preview(cmd)),
                            "batch command executed for this WorkItem",
                            Some(cmd_ref.clone()),
                        ));
                        refs.push(work_ref(
                            WorkItemRefKind::ToolExecution,
                            command_output_source_ref(&tool.id, Some(index), "output"),
                            Some(format!("{} output", command_preview(cmd))),
                            "batch command output may need reopening",
                            Some(command_output_source_ref(&tool.id, Some(index), "output")),
                        ));
                        refs.extend(extract_github_refs(
                            cmd,
                            "GitHub command inspected",
                            Some(cmd_ref),
                        ));
                    }
                }
            }
        }
        crate::names::MEMORY_GET | crate::names::MEMORY_SEARCH => {
            if let Some(source_ref) = tool.input.get("source_ref").and_then(Value::as_str) {
                if let Some(work_ref) = work_ref_from_source_ref(source_ref, "runtime memory used")
                {
                    refs.push(work_ref);
                }
            }
        }
        _ => {}
    }
    refs
}

fn work_ref_from_source_ref(source_ref: &str, reason: &str) -> Option<WorkItemRef> {
    let (kind, title) = if source_ref.starts_with("tool_execution:") {
        (WorkItemRefKind::ToolExecution, "tool execution")
    } else if source_ref.starts_with("task:") {
        (WorkItemRefKind::Task, "task")
    } else if source_ref.starts_with("work_item:") {
        (WorkItemRefKind::Other, "work item")
    } else if source_ref.starts_with("agent_memory:")
        || source_ref.starts_with("brief:")
        || source_ref.starts_with("turn:")
        || source_ref.starts_with("episode:")
    {
        (WorkItemRefKind::Memory, "memory")
    } else if source_ref.starts_with("workspace_profile:") {
        (WorkItemRefKind::Workspace, "workspace")
    } else {
        return None;
    };
    Some(work_ref(
        kind,
        source_ref.to_string(),
        Some(title.to_string()),
        reason,
        Some(source_ref.to_string()),
    ))
}

fn extract_github_refs(text: &str, reason: &str, source_ref: Option<String>) -> Vec<WorkItemRef> {
    let mut refs = Vec::new();
    refs.extend(extract_github_url_refs(text, reason, source_ref.clone()));
    refs.extend(extract_gh_command_refs(text, reason, source_ref));
    refs
}

fn extract_github_url_refs(
    text: &str,
    reason: &str,
    source_ref: Option<String>,
) -> Vec<WorkItemRef> {
    text.split_whitespace()
        .filter_map(|token| {
            let token = token
                .trim_matches(|ch: char| matches!(ch, '"' | '\'' | '`' | ',' | ')' | ']' | '}'));
            let parsed = Url::parse(token).ok()?;
            if parsed.host_str() != Some("github.com") {
                return None;
            }
            let segments = parsed.path_segments()?.collect::<Vec<_>>();
            if segments.len() < 4 {
                return None;
            }
            let owner = segments[0];
            let repo = segments[1];
            let number = segments[3].parse::<u64>().ok()?;
            match segments[2] {
                "issues" => Some(github_ref(
                    WorkItemRefKind::Issue,
                    owner,
                    repo,
                    number,
                    reason,
                    source_ref.clone(),
                )),
                "pull" => Some(github_ref(
                    WorkItemRefKind::Pr,
                    owner,
                    repo,
                    number,
                    reason,
                    source_ref.clone(),
                )),
                _ => None,
            }
        })
        .collect()
}

fn extract_gh_command_refs(
    text: &str,
    reason: &str,
    source_ref: Option<String>,
) -> Vec<WorkItemRef> {
    let words = shell_words(text);
    if words.len() < 5 || words.first().map(String::as_str) != Some("gh") {
        return Vec::new();
    }
    let kind = match words.get(1).map(String::as_str) {
        Some("issue") => WorkItemRefKind::Issue,
        Some("pr") => WorkItemRefKind::Pr,
        _ => return Vec::new(),
    };
    let number = words
        .iter()
        .skip(2)
        .find_map(|word| word.parse::<u64>().ok());
    let Some(number) = number else {
        return Vec::new();
    };
    let repo = words.windows(2).find_map(|window| {
        if window[0] == "--repo" || window[0] == "-R" {
            Some(window[1].as_str())
        } else {
            None
        }
    });
    let Some((owner, repo)) = repo.and_then(|repo| repo.split_once('/')) else {
        return Vec::new();
    };
    vec![github_ref(kind, owner, repo, number, reason, source_ref)]
}

fn github_ref(
    kind: WorkItemRefKind,
    owner: &str,
    repo: &str,
    number: u64,
    reason: &str,
    source_ref: Option<String>,
) -> WorkItemRef {
    let prefix = match kind {
        WorkItemRefKind::Issue => "issue",
        WorkItemRefKind::Pr => "pr",
        _ => "github",
    };
    work_ref(
        kind,
        format!("github:{owner}/{repo}#{number}"),
        Some(format!("{owner}/{repo}#{number}")),
        reason,
        source_ref,
    )
    .with_metadata("github_kind", prefix)
}

fn work_ref(
    kind: WorkItemRefKind,
    ref_id: String,
    title: Option<String>,
    reason: &str,
    source_ref: Option<String>,
) -> WorkItemRef {
    WorkItemRef {
        kind,
        ref_id,
        title,
        reason: reason.to_string(),
        status: WorkItemRefStatus::Active,
        last_seen_at: Utc::now(),
        source_ref,
        metadata: serde_json::Map::new(),
    }
}

trait WorkItemRefExt {
    fn with_metadata(self, key: &str, value: &str) -> Self;
}

impl WorkItemRefExt for WorkItemRef {
    fn with_metadata(mut self, key: &str, value: &str) -> Self {
        self.metadata
            .insert(key.to_string(), Value::String(value.to_string()));
        self
    }
}

fn message_body_text(body: &MessageBody) -> String {
    match body {
        MessageBody::Text { text } => text.clone(),
        MessageBody::Brief { title, text, .. } => title
            .as_deref()
            .map(|title| format!("{title}\n{text}"))
            .unwrap_or_else(|| text.clone()),
        MessageBody::Json { value } => value.to_string(),
    }
}

fn shell_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in input.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if let Some(open) = quote {
            if ch == open {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            continue;
        }
        if ch.is_whitespace() {
            if !current.is_empty() {
                words.push(current);
                current = String::new();
            }
            continue;
        }
        current.push(ch);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn extract_patch_files(input: &str) -> Vec<String> {
    let lines = input.lines().collect::<Vec<_>>();
    let mut files = Vec::new();
    let mut pending_rename_from: Option<String> = None;
    let mut index = 0usize;
    while index < lines.len() {
        if let Some(path) = lines[index].strip_prefix("rename from ") {
            pending_rename_from = Some(strip_diff_prefix(path).to_string());
            index += 1;
            continue;
        }
        if let Some(path) = lines[index].strip_prefix("rename to ") {
            if let Some(from) = pending_rename_from.take() {
                push_unique_patch_file(&mut files, from);
                push_unique_patch_file(&mut files, strip_diff_prefix(path).to_string());
            }
            index += 1;
            continue;
        }
        if let Some(old_path) = lines[index].strip_prefix("--- ") {
            if index + 1 < lines.len() {
                if let Some(new_path) = lines[index + 1].strip_prefix("+++ ") {
                    for path in [old_path, new_path] {
                        let path = strip_diff_prefix(path);
                        if path != "/dev/null" {
                            push_unique_patch_file(&mut files, path.to_string());
                        }
                    }
                    index += 2;
                    continue;
                }
            }
        }
        index += 1;
    }
    files
}

fn strip_diff_prefix(path: &str) -> &str {
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path)
        .trim()
}

fn push_unique_patch_file(files: &mut Vec<String>, path: String) {
    if !path.is_empty() && !files.iter().any(|existing| existing == &path) {
        files.push(path);
    }
}

#[cfg(test)]
mod tests;
