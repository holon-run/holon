//! Shared Provider/Model query predicates and page handling.
//!
//! The Agent tools (`ListModelProviders` / `ListProviderModels`), the HTTP
//! routes (`GET /api/models/providers[...]`) and the CLI (`holon config
//! model-providers list`, `holon config models list`) all query the same
//! resolved projection. Availability, media capability and paging decisions
//! must therefore live here instead of being re-derived per surface.

use holon_domain::MediaOperation;
use holon_domain::{
    ModelAvailability, ModelProviderAvailability, ModelProviderEntry, ProviderModelEntry,
};

/// Page size used when a caller does not pass `limit`.
pub const DEFAULT_PAGE_LIMIT: usize = 100;

/// Largest page a caller may request.
pub const MAX_PAGE_LIMIT: usize = 500;

/// The cursor did not match a model in the filtered set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidCursor;

/// Resolve the effective page size, applying the shared default and bounds.
pub fn clamp_page_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_PAGE_LIMIT).clamp(1, MAX_PAGE_LIMIT)
}

/// Provider group id shared by every Provider projection.
///
/// The default endpoint is the plain provider family; any other endpoint is
/// qualified as `family:endpoint`.
pub fn provider_group_id(provider_family: &str, endpoint: &str) -> String {
    if endpoint == "default" {
        provider_family.to_string()
    } else {
        format!("{provider_family}:{endpoint}")
    }
}

/// Whether a resolved model belongs to the given provider selector.
///
/// Accepts the group id exposed by the Provider list (which may contain `:`)
/// and the legacy `route_provider` id, matching the Agent tool contract.
pub fn model_matches_provider(model: &ProviderModelEntry, provider: &str) -> bool {
    model.route_provider == provider
        || provider_group_id(&model.provider_family, &model.endpoint) == provider
}

/// Whether a resolved provider belongs in a filtered provider list.
///
/// `include_unavailable` is the diagnostic view: it skips every filter, so a
/// requested `operation` is ignored rather than applied on top of it.
pub fn provider_matches(
    provider: &ModelProviderEntry,
    operation: Option<MediaOperation>,
    include_unavailable: bool,
) -> bool {
    include_unavailable
        || match operation {
            Some(operation) => provider.media.selectable_models(operation) > 0,
            None => provider.availability != ModelProviderAvailability::Unavailable,
        }
}

/// Whether a resolved model belongs in a filtered model list.
///
/// `include_unavailable` is the diagnostic view: it skips every filter, so a
/// requested `operation` is ignored rather than applied on top of it.
pub fn model_matches(
    model: &ProviderModelEntry,
    operation: Option<MediaOperation>,
    include_unavailable: bool,
) -> bool {
    include_unavailable
        || match operation {
            Some(operation) => model.media.operation(operation).call_selectable,
            None => model.availability != ModelAvailability::Unavailable,
        }
}

/// Slice one page out of an already-filtered model list.
///
/// The cursor is the `model_ref` of the last entry returned by the previous
/// page, so pages concatenate back into the full filtered sequence. A cursor
/// that no longer matches is rejected rather than silently restarting at the
/// first page, which would make paginated callers repeat entries.
pub fn page_models(
    models: Vec<ProviderModelEntry>,
    cursor: Option<&str>,
    limit: usize,
) -> Result<(Vec<ProviderModelEntry>, Option<String>), InvalidCursor> {
    let limit = limit.clamp(1, MAX_PAGE_LIMIT);
    let start = match cursor {
        None => 0,
        Some(cursor) => {
            models
                .iter()
                .position(|model| model.model_ref == cursor)
                .ok_or(InvalidCursor)?
                + 1
        }
    };
    let mut page = models
        .into_iter()
        .skip(start)
        .take(limit + 1)
        .collect::<Vec<_>>();
    if page.len() <= limit {
        return Ok((page, None));
    }

    page.truncate(limit);
    let next_cursor = page.last().map(|model| model.model_ref.clone());
    Ok((page, next_cursor))
}

#[cfg(test)]
mod tests;
