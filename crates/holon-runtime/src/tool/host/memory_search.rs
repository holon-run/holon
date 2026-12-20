use std::collections::BTreeMap;

use super::serialize_success;
use crate::memory::MemorySearchResult;
use crate::runtime::RuntimeHandle;
use crate::tool::helpers::parse_tool_args;
use crate::tool::helpers::validate_non_empty;
use crate::types::AuthorityClass;
use anyhow::Result;
use serde::Serialize;
use serde_json::json;
use serde_json::Value;

pub(crate) use holon_tools::builtins::memory_search::*;

#[derive(Serialize)]
struct MemorySearchResponse {
    query: String,
    results: Vec<MemorySearchResult>,
    index_status: crate::memory::MemorySearchIndexStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    index_status_by_agent: Option<BTreeMap<String, crate::memory::MemorySearchIndexStatus>>,
}

pub(crate) async fn execute(
    runtime: &RuntimeHandle,
    agent_id: &str,
    _authority_class: &AuthorityClass,
    input: &Value,
) -> Result<crate::tool::ToolResult> {
    let args: MemorySearchArgs = parse_tool_args(NAME, input)?;
    let query = validate_non_empty(args.query, NAME, "query")?;
    // The memory layer normalizes the scope (trim, dedupe, empty -> caller
    // only); explicit non-empty scopes never implicitly add the caller.
    let agent_ids = args.agent_ids.unwrap_or_default();
    let response = runtime
        .search_memory_for_agents(
            &query,
            args.limit.unwrap_or(10),
            args.include_all_workspaces,
            &agent_ids,
        )
        .await?;
    let mut results = response.results;
    for result in &mut results {
        mark_cross_agent_search_evidence(result, agent_id);
    }
    serialize_success(
        NAME,
        &MemorySearchResponse {
            query,
            results,
            index_status: response.index_status,
            index_status_by_agent: response.index_status_by_agent,
        },
    )
}

/// Marks a search hit owned by another agent as cross-agent evidence. The
/// indexed `authority_class` describes the source message only; it comes from
/// trusted indexing metadata, is never inferred from content, is omitted when
/// absent, and never grants the searching agent any permission. Snippets stay
/// verbatim.
fn mark_cross_agent_search_evidence(result: &mut MemorySearchResult, caller_agent_id: &str) {
    if result.agent_id == caller_agent_id {
        return;
    }
    let origin_agent_id = result.agent_id.clone();
    let source_authority_class = result
        .metadata
        .get("authority_class")
        .cloned()
        .unwrap_or(Value::Null);
    if !result.metadata.is_object() {
        result.metadata = json!({});
    }
    result.metadata["cross_agent"] = json!({
        "origin_agent_id": origin_agent_id,
        "source_authority_class": source_authority_class,
        "evidence_only": true,
    });
}

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
mod tests;
