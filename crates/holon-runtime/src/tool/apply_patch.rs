//! Application-owned file read hooks for patch execution.

use anyhow::Result;
pub use holon_domain::ApplyPatchSurface;
use holon_tools::patch::{ApplyPatchOutcome, PatchHost};
use std::path::{Path, PathBuf};

const PATCH_HOST: PatchHost = PatchHost {
    read_text: |path| Ok(std::fs::read_to_string(path)),
    error_kind: |error| crate::tool::tool_error_from_anyhow(error).kind,
};

pub(crate) fn apply_patch_with_writer<W>(
    workspace_root: &Path,
    input: &str,
    surface: ApplyPatchSurface,
    begin_write: impl FnOnce(Vec<PathBuf>) -> Result<W>,
) -> Result<ApplyPatchOutcome> {
    holon_tools::patch::apply_patch(workspace_root, input, surface, &PATCH_HOST, begin_write)
}

#[cfg(test)]
pub(crate) async fn apply_patch(
    workspace_root: &Path,
    input: &str,
    surface: ApplyPatchSurface,
) -> Result<ApplyPatchOutcome> {
    holon_tools::patch::apply_patch(workspace_root, input, surface, &PATCH_HOST, |_| Ok(()))
}
