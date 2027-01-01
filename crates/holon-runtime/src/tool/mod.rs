//! Application bindings for the built-in tool crate
//!
//! This module provides a clear separation of concerns for tool functionality:
//! - `spec`: Tool schema definitions (ToolSpec, ToolCall, ToolResult)
//! - `dispatch`: Tool routing and registry (ToolRegistry)
//! - `helpers`: Shared utility functions
//! - `host`: Runtime operations used by the built-in tools

pub(crate) mod apply_patch;
pub mod dispatch;
pub mod error;
pub(crate) mod helpers;
pub mod names;
pub mod spec;
pub(crate) mod summary;
#[path = "host/mod.rs"]
pub(crate) mod tools;

// Re-export the key types that are used throughout the codebase
pub use apply_patch::ApplyPatchSurface;
pub use dispatch::ToolRegistry;
pub use error::{tool_error_from_anyhow, ToolError};
pub use spec::{ToolCall, ToolResult, ToolSpec};

pub use holon_tools::model_tool_schema_inventory;

pub async fn list_work_items_json(
    runtime: &crate::runtime::RuntimeHandle,
    filter: Option<&str>,
    limit: usize,
) -> anyhow::Result<serde_json::Value> {
    let filter = filter
        .map(|value| {
            serde_json::from_value(serde_json::Value::String(value.to_owned()))
                .map_err(anyhow::Error::from)
        })
        .transpose()?
        .unwrap_or(holon_tools::builtins::list_work_items::ListWorkItemsFilter::All);
    let result = tools::list_work_items::query(runtime, filter, limit.clamp(1, 100), false).await?;
    let encode_started = std::time::Instant::now();
    let value = serde_json::to_value(result)?;
    crate::diagnostics::io_probe::update_work_items_trace(|trace| {
        trace.json_encode_ns =
            trace
                .json_encode_ns
                .saturating_add(crate::diagnostics::io_probe::duration_ns(
                    encode_started.elapsed(),
                ));
    });
    Ok(value)
}

#[cfg(feature = "http-test-support")]
pub use tools::apply_patch_tool::execute as run_apply_patch_for_http_test;
