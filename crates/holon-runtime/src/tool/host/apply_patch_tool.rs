use super::serialize_success;
use crate::runtime::RuntimeHandle;
use crate::system::ExecutionScopeKind;
use crate::tool::apply_patch;
#[cfg(test)]
use crate::tool::apply_patch::ApplyPatchSurface;
#[cfg(test)]
use crate::tool::ToolResult;
use crate::types::ApplyPatchResult;
use crate::types::AuthorityClass;
use anyhow::Result;
use serde_json::Value;

pub(crate) use holon_tools::builtins::apply_patch_tool::*;

pub async fn execute(
    runtime: &RuntimeHandle,
    _agent_id: &str,
    _authority_class: &AuthorityClass,
    input: &Value,
) -> Result<crate::tool::ToolResult> {
    let surface = runtime.current_apply_patch_surface().await;
    let patch_input = extract_patch_input(input, surface)?;
    let contains_replacement_character = patch_input.contains('\u{FFFD}');
    let execution = runtime
        .effective_execution(ExecutionScopeKind::AgentTurn)
        .await?;
    let checkout_execution = runtime
        .admit_project_execution_root(
            None,
            Some(execution.workspace.execution_root()),
            true,
            "apply_patch",
            crate::system::WorkspaceUsageIntent::Write,
        )
        .await?;
    let admission = runtime.execution_admission_lease()?;
    let resource_runtime = runtime.clone();
    let (send, receive) = tokio::sync::oneshot::channel();
    runtime.spawn_owned_mutation(async move {
        let result = tokio::task::spawn_blocking(move || {
            let _admission = admission;
            let _checkout_execution = checkout_execution;
            apply_patch::apply_patch_with_writer(
                execution.workspace.execution_root(),
                &patch_input,
                surface,
                |paths| {
                    let writer = resource_runtime.begin_context_resource_write_for_paths(paths)?;
                    writer.enter_physical()?;
                    Ok(writer)
                },
            )
        })
        .await;
        let _ = send.send(result);
    })?;
    let outcome = receive
        .await
        .map_err(|error| anyhow::anyhow!("patch physical worker ended before returning: {error}"))?
        .map_err(|error| anyhow::anyhow!("patch physical worker failed: {error}"))?;
    let mut outcome = outcome.map_err(|error| {
        if contains_replacement_character {
            anyhow::Error::new(add_replacement_character_recovery_hint(
                crate::tool::tool_error_from_anyhow(&error),
            ))
        } else {
            error
        }
    })?;
    if contains_replacement_character {
        outcome.diagnostics.push(replacement_character_diagnostic());
    }
    let mut summary_text = if outcome.changed_files.is_empty() {
        "patched no files".to_string()
    } else {
        format!(
            "patched {}",
            outcome
                .changed_files
                .iter()
                .map(render_changed_file_summary)
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    if !outcome.diagnostics.is_empty() {
        summary_text.push_str(&render_diagnostics_summary(&outcome.diagnostics));
    }
    serialize_success(
        NAME,
        &ApplyPatchResult {
            changed_files: outcome.changed_files,
            changed_file_count: outcome.changed_paths.len(),
            changed_paths: outcome.changed_paths,
            ignored_metadata: outcome.ignored_metadata,
            diagnostics: outcome.diagnostics,
            summary_text: Some(summary_text),
        },
    )
}

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
mod tests;
