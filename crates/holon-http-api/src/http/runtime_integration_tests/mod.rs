use super::*;
use crate::runtime::http_test_support as fixture;
use crate::{
    config::AppConfig,
    host::AgentStateProjectionSource,
    types::{
        AgentIdentityRecord, AgentKind, AgentListEntry, AgentStatus, AgentVisibility,
        ControlAction, PendingWakeHint,
    },
};
use anyhow::Context;
use fixture::test_host;
use std::time::Duration;

mod agent_promote_http_tests;
mod agent_summary_scheduling_tests;
mod callback_discovery_tests;
mod child_summary_ownership_tests;
mod cold_scheduling_tests;
mod complete_api_tests;
mod control_prompt_delivery_tests;
mod deletion_decoupling_http_tests;
mod event_read_tests;
mod event_stream_http_tests;
mod observer_sync_http_tests;
mod operator_state_http_tests;
mod projection_storage_view_tests;
mod quarantine_tests;
mod reader_pool_http_tests;
mod resource_writer_tests;
mod work_planning_http_tests;
mod workspace_multi_writer_http_tests;
mod workspace_reverify_http_tests;
