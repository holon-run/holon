use super::serialize_success;
use super::work_item_query::lifecycle_view;
use super::work_item_query::query_context_from_work_items;
use super::work_item_query::view_for_record_with_evidence;
use super::work_item_query::WorkItemLifecycleView;
use crate::runtime::RuntimeHandle;
use crate::tool::helpers::parse_tool_args;
use crate::types::AuthorityClass;
use crate::types::WorkItemReadiness;
use crate::types::WorkItemState;
use anyhow::Result;
use serde_json::Value;

pub(crate) use holon_tools::builtins::list_work_items::*;

pub(crate) async fn execute(
    runtime: &RuntimeHandle,
    _agent_id: &str,
    _authority_class: &AuthorityClass,
    input: &Value,
) -> Result<crate::tool::ToolResult> {
    let args: ListWorkItemsArgs = parse_tool_args(NAME, input)?;
    let filter = args.filter.unwrap_or(ListWorkItemsFilter::All);
    let limit = args.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let result = query(runtime, filter, limit, args.include_todo_list).await?;
    let summary = format!(
        "Returned {} of {} matching work items.",
        result.returned, result.total_matching
    );
    let mut result = serialize_success(NAME, &result)?;
    result.envelope.summary_text = Some(summary);
    Ok(result)
}

pub(crate) async fn query(
    runtime: &RuntimeHandle,
    filter: ListWorkItemsFilter,
    limit: usize,
    include_todo_list: bool,
) -> Result<ListWorkItemsResult> {
    use crate::diagnostics::{attribution, io_probe};

    let snapshot_started = std::time::Instant::now();
    let mut snapshot_timer = attribution::HTTP_WORK_ITEMS_RESULT_SNAPSHOT.start();
    let mut snapshot = runtime.capture_work_query_snapshot().await?;
    let snapshot_rows = snapshot.items.len();
    snapshot_timer.rows(snapshot_rows);
    drop(snapshot_timer);
    io_probe::update_work_items_trace(|trace| {
        trace.snapshot_capture_ns = io_probe::duration_ns(snapshot_started.elapsed());
        trace.db_work_item_rows_read = snapshot_rows as u64;
    });

    let filter_started = std::time::Instant::now();
    let mut filter_timer = attribution::HTTP_WORK_ITEMS_RESULT_FILTER.start();
    let context = query_context_from_work_items(&snapshot.state, &snapshot.items);
    let matching = std::mem::take(&mut snapshot.items)
        .into_iter()
        .filter(|projection| matches_filter(projection, &filter))
        .collect::<Vec<_>>();
    let total_matching = matching.len();
    let selected = matching.into_iter().take(limit).collect::<Vec<_>>();
    filter_timer.rows(selected.len());
    drop(filter_timer);
    io_probe::update_work_items_trace(|trace| {
        trace.filter_select_ns = io_probe::duration_ns(filter_started.elapsed());
    });

    let summaries_started = std::time::Instant::now();
    let mut summaries_timer = attribution::HTTP_WORK_ITEMS_RESULT_SUMMARIES.start();
    let completed_items: Vec<(String, Option<String>)> = selected
        .iter()
        .filter(|projection| projection.work_item.state == WorkItemState::Completed)
        .map(|projection| {
            (
                projection.work_item.id.clone(),
                projection.work_item.result_brief_id.clone(),
            )
        })
        .collect();
    let completion_evidence = if !completed_items.is_empty() {
        let submitted = std::time::Instant::now();
        let trace_handle = io_probe::current_work_items_trace();
        let evidence = runtime
            .storage()
            .read_block("tool.list_work_items.completion_evidence", move |storage| {
                let _trace_guard = io_probe::enter_blocking_work_items_trace(trace_handle);
                let queue_elapsed = submitted.elapsed();
                io_probe::update_work_items_trace(|trace| {
                    trace.blocking_pool_queue_ns = trace
                        .blocking_pool_queue_ns
                        .saturating_add(io_probe::duration_ns(queue_elapsed));
                });
                storage.read_work_items_completion_evidence(&completed_items)
            })
            .await?;
        io_probe::update_work_items_trace(|trace| {
            trace.read_block_await_ns = trace
                .read_block_await_ns
                .saturating_add(io_probe::duration_ns(submitted.elapsed()));
        });
        summaries_timer.rows(evidence.delivery_summary_rows_read);
        Some(evidence)
    } else {
        None
    };
    drop(summaries_timer);
    io_probe::update_work_items_trace(|trace| {
        trace.delivery_summaries_ns = io_probe::duration_ns(summaries_started.elapsed());
    });

    let views_started = std::time::Instant::now();
    let mut views_timer = attribution::HTTP_WORK_ITEMS_RESULT_VIEWS.start();
    let preloaded_briefs = completion_evidence.as_ref().map(|e| &e.briefs_by_id);
    let delivery_summaries = completion_evidence
        .as_ref()
        .map(|e| &e.delivery_summaries_by_work_item);
    let mut work_items = Vec::with_capacity(selected.len());
    for projection in selected {
        let record = projection.work_item.clone();
        work_items.push(
            view_for_record_with_evidence(
                runtime,
                &context,
                record,
                include_todo_list,
                preloaded_briefs,
                delivery_summaries,
                Some(projection),
            )
            .await?,
        );
    }
    views_timer.rows(work_items.len());
    drop(views_timer);
    io_probe::update_work_items_trace(|trace| {
        trace.view_assemble_ns = io_probe::duration_ns(views_started.elapsed());
    });

    Ok(ListWorkItemsResult {
        context,
        filter,
        returned: work_items.len(),
        total_matching,
        limit,
        work_items,
    })
}

fn matches_filter(
    projection: &crate::work_item_scheduling::WorkItemSchedulingProjection,
    filter: &ListWorkItemsFilter,
) -> bool {
    match filter {
        ListWorkItemsFilter::All => true,
        ListWorkItemsFilter::Open => {
            lifecycle_view(&projection.work_item.state) == WorkItemLifecycleView::Open
        }
        ListWorkItemsFilter::Completing => {
            lifecycle_view(&projection.work_item.state) == WorkItemLifecycleView::Completing
        }
        ListWorkItemsFilter::Completed => {
            lifecycle_view(&projection.work_item.state) == WorkItemLifecycleView::Completed
        }
        ListWorkItemsFilter::Current => projection.is_current,
        ListWorkItemsFilter::Queued => {
            !projection.is_current
                && projection.work_item.state == WorkItemState::Open
                && projection.readiness == WorkItemReadiness::Runnable
        }
        ListWorkItemsFilter::Yielded => projection.readiness == WorkItemReadiness::Yielded,
        ListWorkItemsFilter::Blocked => {
            !projection.is_current && projection.readiness == WorkItemReadiness::Blocked
        }
        ListWorkItemsFilter::WaitingForOperator => {
            projection.readiness == WorkItemReadiness::WaitingForOperator
        }
        ListWorkItemsFilter::Runnable => projection.readiness == WorkItemReadiness::Runnable,
    }
}
