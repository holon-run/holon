use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::{IsTerminal, Read, Write},
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

mod config_credentials;
mod config_mcp;
mod inbox;
mod mcp;

#[cfg(test)]
mod main_tests;

use anyhow::{anyhow, Context, Result};
use clap::Parser;
use clap::ValueEnum;
use holon::{
    client::{
        local_config::LocalConfigClient, normalize_control_base_url,
        wire::RuntimeProviderHeaderUpdate, LocalClient, LocalHttpError, WorkspaceListView,
    },
    config::{
        built_in_provider_default_config, config_schema, credential_store_path, default_holon_home,
        get_config_key, load_credential_store_at, load_persisted_config_at, persisted_config_path,
        provider_config_view, provider_config_views, resolved_provider_discovery, set_config_key,
        set_provider_headers, unset_config_key, unset_provider_headers, validate_provider_config,
        AppConfig, ControlAuthMode, CredentialKind, CredentialSource, PersistedConfigTransaction,
        ProviderAuthConfig, ProviderConfigFile, ProviderEndpointId, ProviderId,
        ProviderTransportKind,
    },
    config::{AgentTemplateRemoteSourceConfigFile, AgentTemplatesConfigFile},
    daemon::{
        daemon_launch_with_profile, daemon_logs, daemon_prepare_update, daemon_status, daemon_stop,
        prepare_runtime_before_server_for_handoff_observed, prepare_serve_with_profile,
        DaemonServeProfile, ResolvedDaemonServePlan, RuntimeControlAuthMode, RuntimeServiceHandle,
        RuntimeStartupPhase, ServeProfileAccess, ServeProfileAuthentication, DAEMON_SERVE_ARGS_ENV,
        DAEMON_SERVE_RESOLUTION_ENV, PRE_SERVER_PREPARED_ENV,
    },
    diagnostics_store::DiagnosticsWriter,
    fd_limit::{apply_nofile_limit_policy, DEFAULT_NOFILE_TARGET},
    host::{PreparedRuntimeStorage, RuntimeHost},
    http::{
        self, AppState, CompleteWorkItemRequest, ControlRequest, CreateCommandTaskRequest,
        CreateWorkItemRequest, MemoryGetRequest, PickWorkItemRequest, SearchRequest,
        TaskInputRequest, TaskStopRequest, UpdateWorkItemRequest,
    },
    memory::{rebuild_memory_index, request_memory_index_rebuild},
    model_discovery::{
        discovery_cache_path, discovery_cache_status_for_provider, refresh_provider_models,
        DEFAULT_DISCOVERY_CACHE_TTL,
    },
    onboarding::{
        apply_onboarding_wizard_draft, onboarding_report, OnboardingApplySummary,
        OnboardingSearchSelection, OnboardingWizardSubmission,
    },
    onboarding_tui::run_onboarding_tui,
    otlp_exporter::OtlpExporter,
    provider::{
        llamacpp_discovery_doctor, model_query, provider_doctor, resolved_model_providers,
        resolved_models, resolved_provider_models,
    },
    resource_policy::{apply_startup_policy, startup_report},
    run_once::{run_once, RunOnceRequest},
    runtime::seed_scheduler_terminal_recovery_fixture,
    runtime_db::{
        RuntimeDb, RuntimeDbAuditCheck, RuntimeDbAuditOptions, RuntimeDbAuditReport, RuntimeDbLock,
    },
    solve::{run_solve, SolveRequest},
    storage::AppStorage,
    tui::run_tui,
    types::{
        AgentDeletionPhase, AgentDeletionResolution, AgentDeletionStatus, AgentInvocationContext,
        AgentRegistryStatus, AuditEvent, AuthorityClass, ControlAction, TimerStatus, TodoItem,
        WorkItemPlanStatus, HOLON_CALLER_AUTHORITY_CLASS_ENV,
    },
};
use tokio::net::TcpListener;
use tracing::warn;
use tracing_subscriber::EnvFilter;

use holon::cli::{
    AcpModelClearTargetArg, AgentAcpModelCommands, AgentCommands, AgentCreateOptions,
    AgentDetailArg, AgentDriverArg, AgentEnqueuePriorityArg, AgentModelCommands, AgentOutputFormat,
    AgentTriggerCommands, AgentWorkspaceModeArg, Cli, Commands, ConfigCommands,
    ConfigModelCommands, ConfigModelProviderCommands, ConfigProviderCommands,
    ConfigProviderHeaderCommands, ControlCommandAction, DaemonCommands, DeadLetterCommands,
    DebugCommands, DeletionResolveDecision, DeletionStatusFilter, EventsCommands, MemoryCommands,
    MemoryIndexCommands, MemoryOutputFormat, ModelOperationArg, ModelsDevCommands, QueueCommands,
    QueueDispositionFilter, ServeAccess, ServeOptions, SkillsCommands, TaskCommands,
    TemplateCommands, TimerCommands, TimerCreateArgs, TimerOutputFormat, WorkItemCommands,
    WorkspaceCommands, WorkspaceOutputFormat, WorktreeCommands,
};

// Linux daemons swap in jemalloc so freed pages are purged back to the OS
// instead of accumulating per-arena high-watermark RSS (#2931). Keep
// `allocator_label` below in sync with this declaration.
#[cfg(target_os = "linux")]
#[global_allocator]
static GLOBAL_ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

fn allocator_label() -> &'static str {
    if cfg!(target_os = "linux") {
        "jemalloc"
    } else {
        "system"
    }
}

#[derive(Debug)]
struct CliDiagnosticReported;

impl std::fmt::Display for CliDiagnosticReported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("diagnostic already reported")
    }
}

impl std::error::Error for CliDiagnosticReported {}

fn main() -> std::process::ExitCode {
    // Capture managed stdio before tracing, startup diagnostics or Tokio.
    let logs = match holon::daemon::logging::ManagedDaemonLog::from_env() {
        Ok(logs) => logs,
        Err(error) => {
            eprintln!("Error: {error:#}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let result = run_main(logs.as_ref());
    let code = match &result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            if let Some(status) = error.downcast_ref::<holon::daemon_cli::DaemonExitStatus>() {
                std::process::ExitCode::from(status.exit_code())
            } else if let Some(error) = error.downcast_ref::<clap::Error>() {
                let _ = error.print();
                std::process::ExitCode::from(error.exit_code() as u8)
            } else if error.downcast_ref::<CliDiagnosticReported>().is_some() {
                std::process::ExitCode::FAILURE
            } else {
                eprintln!("Error: {error:#}");
                std::process::ExitCode::FAILURE
            }
        }
    };
    drop(logs);
    code
}

fn run_main(logs: Option<&holon::daemon::logging::ManagedDaemonLog>) -> Result<()> {
    init_tracing();
    let policy = apply_startup_policy(allocator_label());
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let cli = match Cli::try_parse_from(argv.iter().cloned()) {
        Ok(cli) => cli,
        Err(error) => {
            use clap::error::ErrorKind;
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) {
                return Err(error.into());
            }
            if let Some(invocation) = holon::daemon_cli::probe_daemon_invocation(&argv) {
                return render_daemon_usage_error(invocation, &error);
            }
            return Err(error.into());
        }
    };
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(policy.tokio_worker_threads)
        .enable_all()
        .build()?
        .block_on(run(cli, logs))
}

/// Parse failures are part of the daemon contract: render the envelope (or the
/// bounded human equivalent) instead of clap's default stderr + exit 2.
fn render_daemon_usage_error(
    invocation: holon::daemon_cli::DaemonInvocation,
    error: &clap::Error,
) -> Result<()> {
    let code = holon::daemon_cli::usage_code(error.kind());
    let message = error
        .to_string()
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("invalid daemon command arguments")
        .trim()
        .trim_start_matches("error: ")
        .to_string();
    let envelope =
        holon::daemon_cli::DaemonEnvelope::usage(&invocation.command_path, code, message);
    holon::daemon_cli::emit(&envelope, invocation.json_mode)?;
    Err(holon::daemon_cli::DaemonExitStatus(envelope.exit_code()).into())
}

async fn run(cli: Cli, logs: Option<&holon::daemon::logging::ManagedDaemonLog>) -> Result<()> {
    match cli.command {
        Commands::Docs {
            topic,
            json,
            output,
        } => handle_docs_command(
            topic.as_deref(),
            json || output == holon::cli::DocsOutputFormat::Json,
        ),
        Commands::Config { command } => handle_config_command(command).await,
        Commands::Run {
            text,
            authority_class,
            json,
            agent,
            create_agent,
            template,
            max_turns,
            no_wait_for_tasks,
            home,
            workspace_root,
            cwd,
        } => {
            run_one_shot(
                text,
                authority_class,
                json,
                agent,
                create_agent,
                template,
                max_turns,
                no_wait_for_tasks,
                home,
                workspace_root,
                cwd,
            )
            .await
        }
        Commands::Solve {
            target_ref,
            repo,
            base,
            goal,
            role,
            agent,
            template,
            model,
            max_turns,
            timeout_seconds,
            authority_class,
            json,
            home,
            workspace,
            workspace_root,
            cwd,
            input,
            output,
        } => {
            run_solve_command(
                target_ref,
                repo,
                base,
                goal,
                role,
                agent,
                template,
                model,
                max_turns,
                timeout_seconds,
                authority_class,
                json,
                home,
                workspace.or(workspace_root),
                cwd,
                input,
                output,
            )
            .await
        }
        command => run_runtime_command(command, logs).await,
    }
}

async fn run_runtime_command(
    command: Commands,
    logs: Option<&holon::daemon::logging::ManagedDaemonLog>,
) -> Result<()> {
    if let Commands::Onboard { json } = &command {
        let config = AppConfig::load_for_config_inspection()?;
        let report = onboarding_report(&config);
        if *json || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
            return print_json(&serde_json::to_value(report)?);
        }
        let submission = run_onboarding_tui(config.clone())?;
        let summary = apply_onboarding_submission(&config, &submission).await?;
        println!("Holon onboarding configured.");
        println!("- applied via: {}", summary.applied_via);
        println!("- provider: {}", summary.provider);
        println!("- credential profile: {}", summary.credential_profile);
        println!("- default model: {}", summary.default_model);
        println!("- search: {}", summary.search);
        if summary.credential_written {
            println!("Credential material was stored locally and was not printed.");
        }
        return Ok(());
    }

    if let Commands::Tui {
        agent,
        no_alt_screen,
        connect: Some(connect),
        token,
        token_file,
        token_profile,
    } = &command
    {
        let config = AppConfig::load_for_config_inspection()?;
        let token = resolve_remote_token(
            &config,
            token.clone(),
            token_file.clone(),
            token_profile.clone(),
        )?;
        let client = LocalClient::remote(config.clone(), connect.clone(), token)?;
        client.handshake().await?;
        return run_tui(config, *no_alt_screen, Some(client), agent.clone()).await;
    }

    // Take ownership before the initial credential snapshot, not just before binding.
    if let Commands::Serve { options } = command {
        let lease = credential_maintenance_lease()
            .context("serve requires exclusive runtime database maintenance ownership")?;
        return serve(AppConfig::load()?, options, logs, lease).await;
    }
    let config = if runtime_command_uses_config_inspection(&command) {
        AppConfig::load_for_config_inspection()?
    } else {
        AppConfig::load()?
    };
    match command {
        Commands::Context => {
            let context = AgentInvocationContext::from_env().map_err(|error| anyhow!(error))?;
            print_json(&serde_json::json!({
                "mode": if context.is_some() { "agent" } else { "operator" },
                "context": context,
                "declaration_based": true,
                "authenticated": false,
            }))
        }
        Commands::Commands => print_json(&serde_json::to_value(holon::cli::collect_snapshot())?),
        Commands::Serve { .. } => {
            unreachable!("serve acquires the maintenance lease before loading")
        }
        Commands::Daemon { json, command } => handle_daemon_command(config, json, command).await,
        Commands::Prompt { text, agent } => {
            let client = LocalClient::new(config)?;
            let agent = resolve_agent_id(&client, agent).await?;
            let response = client.control_prompt(&agent, text).await?;
            print_json(&serde_json::to_value(response)?)
        }
        Commands::Tail { options, agent } => {
            let client = LocalClient::new(config)?;
            let agent = resolve_agent_id(&client, agent).await?;
            if !options.include_progress && !options.follow {
                print_json(&serde_json::to_value(
                    client.agent_briefs(&agent, options.limit).await?,
                )?)
            } else {
                holon::tail::observe(
                    &client,
                    &agent,
                    &options,
                    &mut holon::tail::stdout::Stdout::new()?,
                )
                .await
            }
        }
        Commands::Transcript { limit, agent } => {
            let client = LocalClient::new(config)?;
            let agent = resolve_agent_id(&client, agent).await?;
            print_json(&serde_json::to_value(
                client.agent_transcript(&agent, limit).await?,
            )?)
        }
        Commands::Events { command } => handle_events_command(&config, command).await,
        Commands::Queue { command } => handle_queue_command(&config, command).await,
        Commands::Task { command } => handle_task_command(&config, command).await,
        Commands::WorkItem { command } => handle_work_item_command(&config, command).await,
        Commands::Memory { command } => handle_memory_command(&config, command).await,
        Commands::MemoryIndex { command } => handle_memory_index_command(&config, command).await,
        Commands::Timer { command, legacy } => {
            let command = match command {
                Some(command) => command,
                None => TimerCommands::Create {
                    options: TimerCreateArgs {
                        after_ms: legacy.after_ms,
                        every_ms: legacy.every_ms,
                        calendar_expression: legacy.calendar_expression,
                        timezone: legacy.timezone,
                        title: None,
                        instruction: None,
                        summary: legacy.summary,
                        agent: legacy.agent,
                    },
                },
            };
            handle_timer_command(&config, command).await
        }
        Commands::Control { action, agent } => {
            let client = LocalClient::new(config.clone())?;
            let agent = resolve_agent_id(&client, agent).await?;
            if action == ControlCommandAction::Abort {
                return post_control_json(
                    &config,
                    &format!("/control/agents/{agent}/current-run/abort"),
                    &http::AbortCurrentRunRequest {
                        run_id: None,
                        mode: Some("stop_after_abort".into()),
                        authority_class: Some(AuthorityClass::OperatorInstruction),
                    },
                )
                .await;
            }
            post_control_json(
                &config,
                &format!("/control/agents/{agent}/control"),
                &ControlRequest {
                    action: action
                        .as_control_action()
                        .expect("abort action should be handled separately"),
                    authority_class: Some(AuthorityClass::OperatorInstruction),
                },
            )
            .await
        }
        Commands::Agent { command } => handle_agent_command(&config, command).await,
        Commands::Inbox { command } => inbox::handle(config, command).await,
        Commands::Connector { command } => mcp::handle(config, command).await,
        Commands::Skills { command } => handle_skills_command(&config, command).await,
        Commands::Template { command } => handle_template_command(&config, command).await,
        Commands::Workspace { command } => handle_workspace_command(&config, command).await,
        Commands::Tui {
            agent,
            no_alt_screen,
            connect: None,
            ..
        } => run_tui(config, no_alt_screen, None, agent).await,
        Commands::Tui {
            connect: Some(_), ..
        } => unreachable!("remote tui is handled before runtime config load"),
        Commands::Run { .. } => unreachable!("run command is handled separately"),
        Commands::Solve { .. } => unreachable!("solve command is handled separately"),
        Commands::Debug { command } => handle_debug_command(config, command).await,
        Commands::ModelsDev { command } => handle_models_dev_command(command).await,
        Commands::Onboard { .. } => unreachable!("onboard command is handled before runtime load"),
        Commands::Config { .. } => unreachable!("config commands are handled separately"),
        Commands::Docs { .. } => unreachable!("docs command is handled before runtime load"),
    }
}

fn handle_docs_command(topic: Option<&str>, json_mode: bool) -> Result<()> {
    let _ = AgentInvocationContext::from_env().map_err(|error| anyhow!(error))?;
    match topic {
        None => {
            if json_mode {
                let topics = holon_context::docs::DOCS_TOPICS
                    .iter()
                    .map(|entry| {
                        serde_json::json!({
                            "topic": entry.slug,
                            "title": entry.title,
                            "summary": entry.summary,
                        })
                    })
                    .collect::<Vec<_>>();
                print_json(&serde_json::json!({ "topics": topics }))
            } else {
                println!("{}", holon_context::docs::render_docs_index_markdown());
                Ok(())
            }
        }
        Some(raw_slug) => match holon_context::docs::get_doc_topic(raw_slug) {
            Some(entry) => {
                if json_mode {
                    print_json(&serde_json::json!({
                        "topic": entry.slug,
                        "title": entry.title,
                        "summary": entry.summary,
                        "content": entry.content,
                    }))
                } else {
                    print!("{}", entry.content);
                    if !entry.content.ends_with('\n') {
                        println!();
                    }
                    Ok(())
                }
            }
            None => {
                let available = holon_context::docs::DOCS_TOPICS
                    .iter()
                    .map(|entry| entry.slug)
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(anyhow!(
                    "unknown docs topic `{raw_slug}`; available topics: {available}"
                ))
            }
        },
    }
}

fn runtime_command_uses_config_inspection(command: &Commands) -> bool {
    matches!(
        command,
        Commands::Context
            | Commands::Commands
            | Commands::Events {
                command: EventsCommands::Tail { offline: true, .. }
            }
            | Commands::Debug {
                command: DebugCommands::SchedulerRecovery { .. }
                    | DebugCommands::SchedulerRecoveryFixture { .. }
                    | DebugCommands::SchedulerRestartFixture { .. }
            }
            | Commands::ModelsDev { .. }
    )
}

async fn handle_memory_index_command(
    config: &AppConfig,
    command: MemoryIndexCommands,
) -> Result<()> {
    match command {
        MemoryIndexCommands::Rebuild {
            agent,
            workspace,
            offline,
        } => {
            let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
            let agent_home = config.data_dir.join("agents").join(&agent);
            let runtime_db =
                RuntimeDb::open_for_cli(config.runtime_db_path(), config.runtime_db_lock_path())?;
            if offline {
                let storage = AppStorage::new_for_agent(&agent_home, agent.clone(), runtime_db)?;
                rebuild_memory_index(&storage, workspace.as_deref())?;
                println!(
                    "Rebuilt memory index for agent `{}`{} in offline mode.",
                    agent,
                    workspace
                        .as_deref()
                        .map(|workspace| format!(" in workspace `{workspace}`"))
                        .unwrap_or_default()
                );
            } else {
                let storage = AppStorage::new_for_agent(&agent_home, agent.clone(), runtime_db)?;
                request_memory_index_rebuild(&storage, workspace.as_deref(), "cli_rebuild")?;
                println!(
                    "Requested memory index rebuild for agent `{}`{}; the background indexer will apply it.",
                    agent,
                    workspace
                        .as_deref()
                        .map(|workspace| format!(" in workspace `{workspace}`"))
                        .unwrap_or_default()
                );
            }
            Ok(())
        }
    }
}

async fn handle_memory_command(config: &AppConfig, command: MemoryCommands) -> Result<()> {
    match command {
        MemoryCommands::Search {
            query,
            limit,
            include_all_workspaces,
            agent,
            types,
            output,
        } => {
            handle_memory_search(
                config,
                query,
                limit,
                include_all_workspaces,
                agent,
                types,
                output,
            )
            .await
        }
        MemoryCommands::Get {
            source_ref,
            agent,
            max_chars,
            output,
        } => handle_memory_get(config, source_ref, agent, max_chars, output).await,
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_memory_search(
    config: &AppConfig,
    query: String,
    limit: Option<usize>,
    include_all_workspaces: bool,
    agents: Vec<String>,
    types: Vec<String>,
    output: MemoryOutputFormat,
) -> Result<()> {
    let json_mode = memory_json_output(output, cli_caller_context_declared());
    let caller = match control_caller() {
        Ok(caller) => caller,
        Err(error) => {
            return report_memory_error(json_mode, "invalid_caller_context", &error, &[]);
        }
    };
    let client = match LocalClient::new(config.clone())
        .and_then(|client| client.with_caller_agent_id(caller.clone()))
    {
        Ok(client) => client,
        Err(error) => {
            return report_memory_error(json_mode, "invalid_caller_context", &error, &[]);
        }
    };
    let query = query.trim().to_string();
    if query.is_empty() {
        let error = anyhow!("query must not be empty");
        return report_memory_error(
            json_mode,
            "bad_request",
            &error,
            &[("field", serde_json::json!("query"))],
        );
    }
    let agent_ids = resolve_memory_search_agent_ids(caller.as_deref(), &agents);
    let request = SearchRequest {
        query: query.clone(),
        limit,
        include_all_workspaces,
        agent_ids,
        types,
    };
    let response = match client.search_memory(&request).await {
        Ok(response) => response,
        Err(error) => {
            let mut details = vec![("query", serde_json::json!(query))];
            if let Some(agent_ids) = &request.agent_ids {
                details.push(("agent_ids", serde_json::json!(agent_ids)));
            }
            return report_memory_error(json_mode, "memory_search_failed", &error, &details);
        }
    };
    if json_mode {
        if output == MemoryOutputFormat::Auto {
            println!("{}", serde_json::to_string(&response)?);
        } else {
            print_json(&response)?;
        }
    } else {
        print!("{}", render_memory_search_text(&response));
    }
    Ok(())
}

async fn handle_memory_get(
    config: &AppConfig,
    source_ref: String,
    explicit_agent: Option<String>,
    max_chars: Option<usize>,
    output: MemoryOutputFormat,
) -> Result<()> {
    let json_mode = memory_json_output(output, cli_caller_context_declared());
    let caller = match control_caller() {
        Ok(caller) => caller,
        Err(error) => {
            return report_memory_error(json_mode, "invalid_caller_context", &error, &[]);
        }
    };
    let client = match LocalClient::new(config.clone())
        .and_then(|client| client.with_caller_agent_id(caller.clone()))
    {
        Ok(client) => client,
        Err(error) => {
            return report_memory_error(json_mode, "invalid_caller_context", &error, &[]);
        }
    };
    let source_ref = source_ref.trim().to_string();
    if source_ref.is_empty() {
        let error = anyhow!("source_ref must not be empty");
        return report_memory_error(
            json_mode,
            "bad_request",
            &error,
            &[("field", serde_json::json!("source_ref"))],
        );
    }
    // Explicit target wins; in agent mode the declared caller is the default
    // target, while operator mode leaves the target unset so the route keeps
    // its default-agent behavior.
    let target_agent_id = explicit_agent
        .as_deref()
        .or(caller.as_deref())
        .map(|agent_id| agent_id.trim().to_string());
    let request = MemoryGetRequest {
        source_ref: source_ref.clone(),
        max_chars,
        agent_id: target_agent_id.clone(),
    };
    let response = match client.get_memory(&request).await {
        Ok(response) => response,
        Err(error) => {
            let mut details = vec![("source_ref", serde_json::json!(source_ref))];
            if let Some(agent_id) = &target_agent_id {
                details.push(("agent_id", serde_json::json!(agent_id)));
            }
            return report_memory_error(json_mode, "memory_get_failed", &error, &details);
        }
    };
    if let Some(target_agent_id) = target_agent_id.as_deref() {
        // Older daemons ignore unknown `agent_id` request fields and always
        // read the default agent, so verify the response owner before
        // printing any content.
        let response_agent_id = response
            .get("agent_id")
            .and_then(|value| value.as_str())
            .map(str::trim);
        if response_agent_id != Some(target_agent_id) {
            let message = match response_agent_id {
                Some(actual) => format!(
                    "memory get response agent `{actual}` does not match target `{target_agent_id}`"
                ),
                None => {
                    format!("memory get response omitted agent_id for target `{target_agent_id}`")
                }
            };
            let error = anyhow!(message);
            let details = vec![
                ("source_ref", serde_json::json!(source_ref)),
                ("expected_agent_id", serde_json::json!(target_agent_id)),
                ("actual_agent_id", serde_json::json!(response_agent_id)),
            ];
            return report_memory_error(json_mode, "memory_get_target_mismatch", &error, &details);
        }
    }
    if json_mode {
        if output == MemoryOutputFormat::Auto {
            println!("{}", serde_json::to_string(&response)?);
        } else {
            print_json(&response)?;
        }
    } else {
        print!("{}", render_memory_get_text(&response));
    }
    Ok(())
}

fn memory_json_output(output: MemoryOutputFormat, declared_context: bool) -> bool {
    match output {
        MemoryOutputFormat::Json => true,
        MemoryOutputFormat::Text => false,
        MemoryOutputFormat::Auto => declared_context || !std::io::stdout().is_terminal(),
    }
}

fn resolve_memory_search_agent_ids(
    caller: Option<&str>,
    explicit_agents: &[String],
) -> Option<Vec<String>> {
    if !explicit_agents.is_empty() {
        return Some(explicit_agents.to_vec());
    }
    caller.map(|caller| vec![caller.to_string()])
}

fn report_memory_error(
    json_mode: bool,
    default_code: &str,
    error: &anyhow::Error,
    extra_details: &[(&str, serde_json::Value)],
) -> Result<()> {
    if !json_mode {
        eprintln!("Error: {error:#}");
        return Err(CliDiagnosticReported.into());
    }
    let http_error = error.downcast_ref::<LocalHttpError>();
    let code = http_error
        .and_then(|error| error.code.clone())
        .unwrap_or_else(|| default_code.to_string());
    let message = http_error
        .map(|error| error.message.clone())
        .unwrap_or_else(|| format!("{error:#}"));
    let retryable = http_error
        .and_then(|error| error.retryable)
        .unwrap_or(false);
    let mut details = serde_json::Map::new();
    if let Some(http_error) = http_error {
        details.insert("status".into(), serde_json::json!(http_error.status_code));
        details.insert("path".into(), serde_json::json!(http_error.path));
        if let Some(domain) = http_error.domain {
            details.insert("domain".into(), serde_json::to_value(domain)?);
        }
        if !http_error.context.is_empty() {
            details.insert("context".into(), serde_json::to_value(&http_error.context)?);
        }
        if !http_error.correlation.is_empty() {
            details.insert(
                "correlation".into(),
                serde_json::to_value(&http_error.correlation)?,
            );
        }
    }
    for (key, value) in extra_details {
        details.insert((*key).to_string(), value.clone());
    }
    let mut payload = serde_json::Map::new();
    payload.insert("code".into(), serde_json::json!(code));
    payload.insert("message".into(), serde_json::json!(message));
    payload.insert("retryable".into(), serde_json::json!(retryable));
    payload.insert("details".into(), serde_json::Value::Object(details));
    if let Some(hint) = http_error.and_then(|error| error.hint.clone()) {
        payload.insert("recovery_hint".into(), serde_json::json!(hint));
    }
    eprintln!(
        "{}",
        serde_json::to_string(&serde_json::Value::Object(payload))?
    );
    Err(CliDiagnosticReported.into())
}

fn render_memory_search_text(response: &serde_json::Value) -> String {
    use std::fmt::Write as _;
    let query = response
        .get("query")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let limit = response
        .get("limit")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let results = response
        .get("results")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let freshness = response
        .pointer("/index_status/freshness")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let mut out = String::new();
    let _ = writeln!(out, "query: {query}");
    let _ = writeln!(out, "limit: {limit}");
    let _ = writeln!(out, "results: {}", results.len());
    let _ = writeln!(out, "index_status: {freshness}");
    for (index, result) in results.iter().enumerate() {
        let field = |name: &str| {
            result
                .get(name)
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
        };
        let _ = writeln!(out, "[{index}] source_ref: {}", field("source_ref"));
        let _ = writeln!(out, "    kind: {}", field("kind"));
        let _ = writeln!(out, "    agent_id: {}", field("agent_id"));
        if !field("title").is_empty() {
            let _ = writeln!(out, "    title: {}", field("title"));
        }
        if !field("snippet").is_empty() {
            let _ = writeln!(out, "    snippet: {}", field("snippet"));
        }
    }
    out
}

fn render_memory_get_text(response: &serde_json::Value) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for key in ["source_ref", "kind", "agent_id", "workspace_id", "title"] {
        if let Some(value) = response.get(key).and_then(serde_json::Value::as_str) {
            let _ = writeln!(out, "{key}: {value}");
        }
    }
    if let Some(updated_at) = response
        .get("updated_at")
        .and_then(serde_json::Value::as_str)
    {
        let _ = writeln!(out, "updated_at: {updated_at}");
    }
    if let Some(truncated) = response
        .get("truncated")
        .and_then(serde_json::Value::as_bool)
    {
        let _ = writeln!(out, "truncated: {truncated}");
    }
    if let Some(content) = response.get("content").and_then(serde_json::Value::as_str) {
        let _ = writeln!(out, "content:");
        let _ = writeln!(out, "{content}");
    }
    out
}

async fn resolve_agent_id(client: &LocalClient, agent: Option<String>) -> Result<String> {
    let context = cli_invocation_context()?;
    if let Some(agent) = agent {
        return Ok(agent);
    }
    if let Some(context) = context {
        return Ok(context.caller_agent_id);
    }
    match client.configured_default_agent_id().await? {
        Some(agent) => Ok(agent),
        None => Err(anyhow!(
            "no default agent configured; create an agent first"
        )),
    }
}

/// Project the sanitized external trigger list response (limit=1) into a
/// single-resource status object. Never carries token or URL material.
fn trigger_status_json(response: &serde_json::Value) -> serde_json::Value {
    let item = response
        .get("items")
        .and_then(serde_json::Value::as_array)
        .and_then(|items| items.first());
    let field = |name: &str| {
        item.and_then(|item| item.get(name))
            .cloned()
            .unwrap_or(serde_json::Value::Null)
    };
    let enabled = item
        .and_then(|item| item.get("status"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|status| status == "active");
    serde_json::json!({
        "enabled": enabled,
        "status": field("status"),
        "external_trigger_id": field("external_trigger_id"),
        "delivery_mode": field("delivery_mode"),
        "token_fingerprint": field("token_fingerprint"),
        "created_at": field("created_at"),
        "callback_base_url_is_loopback": response
            .get("callback_base_url_is_loopback")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
    })
}

async fn handle_agent_trigger(config: &AppConfig, command: AgentTriggerCommands) -> Result<()> {
    eprintln!("warning: `holon agent trigger` is deprecated; use `holon inbox webhook` instead.");
    let caller = control_caller()?;
    let client = LocalClient::new(config.clone())?.with_caller_agent_id(caller.clone())?;
    match command {
        AgentTriggerCommands::Url { agent } => {
            let agent_id = control_target(&client, agent.as_deref(), caller.as_deref()).await?;
            let value: serde_json::Value = client
                .post_control_json(
                    &format!("/control/agents/{agent_id}/external-triggers/ensure"),
                    &serde_json::json!({}),
                )
                .await?;
            print_json(&value)
        }
        AgentTriggerCommands::Status { agent } => {
            let agent_id = control_target(&client, agent.as_deref(), caller.as_deref()).await?;
            let response: serde_json::Value = client
                .get_control_json(&format!(
                    "/control/agents/{agent_id}/external-triggers?limit=1"
                ))
                .await?;
            print_json(&trigger_status_json(&response))
        }
        AgentTriggerCommands::Rotate { agent } => {
            let agent_id = control_target(&client, agent.as_deref(), caller.as_deref()).await?;
            let value: serde_json::Value = client
                .post_control_json(
                    &format!("/control/agents/{agent_id}/reset-callback"),
                    &serde_json::json!({}),
                )
                .await?;
            print_json(&value)
        }
        AgentTriggerCommands::Revoke { agent, id } => {
            let agent_id = control_target(&client, agent.as_deref(), caller.as_deref()).await?;
            let mut payload = serde_json::json!({});
            if let Some(external_trigger_id) = id {
                payload["external_trigger_id"] = serde_json::json!(external_trigger_id);
            }
            let value: serde_json::Value = client
                .post_control_json(
                    &format!("/control/agents/{agent_id}/external-triggers/revoke"),
                    &payload,
                )
                .await?;
            print_json(&value)
        }
    }
}

async fn run_one_shot(
    text: String,
    authority_class: AuthorityClass,
    json: bool,
    agent_id: Option<String>,
    create_agent: bool,
    template: Option<String>,
    max_turns: Option<u64>,
    no_wait_for_tasks: bool,
    home: Option<PathBuf>,
    workspace_root: Option<PathBuf>,
    cwd: Option<PathBuf>,
) -> Result<()> {
    let config = AppConfig::load_with_home(home)?;
    let response = run_once(
        config,
        RunOnceRequest {
            text,
            authority_class,
            agent_id,
            create_agent,
            template,
            max_turns,
            timeout_seconds: None,
            wait_for_tasks: !no_wait_for_tasks,
            workspace_root,
            cwd,
        },
    )
    .await?;

    if json {
        print_json(&serde_json::to_value(&response)?)?;
    } else {
        println!("{}", response.render_text());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_solve_command(
    target_ref: String,
    repo: Option<String>,
    base: Option<String>,
    goal: Option<String>,
    role: Option<String>,
    agent: Option<String>,
    template: Option<String>,
    model: Option<String>,
    max_turns: Option<u64>,
    timeout_seconds: Option<u64>,
    authority_class: AuthorityClass,
    json: bool,
    home: Option<PathBuf>,
    workspace_root: Option<PathBuf>,
    cwd: Option<PathBuf>,
    input_dir: Option<PathBuf>,
    output_dir: Option<PathBuf>,
) -> Result<()> {
    if let Some(model) = model.as_deref().filter(|model| !model.trim().is_empty()) {
        std::env::set_var("HOLON_MODEL", model);
    }
    let config = AppConfig::load_with_home(home)?;
    let response = run_solve(
        config,
        SolveRequest {
            target_ref,
            repo,
            base,
            goal,
            role,
            agent_id: agent,
            template,
            max_turns,
            timeout_seconds,
            authority_class,
            json,
            workspace_root,
            cwd,
            input_dir,
            output_dir,
        },
    )
    .await?;

    if json {
        print_json(&serde_json::to_value(&response)?)?;
    } else {
        println!("{}", response.render_text());
    }
    Ok(())
}

fn apply_serve_options(config: &mut AppConfig, options: ServeOptions) -> Result<Option<String>> {
    let access = options.access.unwrap_or(ServeAccess::Local);
    if access == ServeAccess::Cloudflare {
        if options.cloudflare_token_file.is_none() {
            anyhow::bail!(
                "--access cloudflare requires --cloudflare-token-file (Named Tunnel connector token, not an API token)"
            );
        }
        holon::daemon::validate_cloudflare_url(options.advertise.as_deref())?;
    } else if options.cloudflare_token_file.is_some() {
        anyhow::bail!("--cloudflare-token-file requires --access cloudflare");
    }
    let token = resolve_inline_or_file_token(options.token, options.token_file)?;
    if let Some(token) = token {
        config.control_token = Some(token);
    }

    if options.listen.is_some() && options.port.is_some() {
        return Err(anyhow!(
            "use only one of --listen or --port; use --listen ADDRESS:PORT for full control or --port with --host for a port-only override"
        ));
    }

    if let Some(listen) = options.listen {
        config.http_addr = listen;
    } else if matches!(access, ServeAccess::Tunnel | ServeAccess::Cloudflare) {
        config.http_addr = loopback_with_configured_port(&config.http_addr, options.port);
    } else if matches!(access, ServeAccess::Lan | ServeAccess::Tailnet) {
        config.http_addr =
            default_remote_listen_addr(options.host.as_deref(), &config.http_addr, options.port);
    } else if options.port.is_some() {
        config.http_addr = loopback_with_configured_port(&config.http_addr, options.port);
    }

    let advertise_url = match options.advertise {
        Some(url) => Some(validate_client_visible_url("advertise URL", &url)?),
        None => match access {
            ServeAccess::Local | ServeAccess::Tunnel => None,
            ServeAccess::Cloudflare => unreachable!("validated explicit advertise URL"),
            ServeAccess::Lan | ServeAccess::Tailnet => {
                let Some(host) = options
                    .host
                    .as_deref()
                    .filter(|host| !host.trim().is_empty())
                else {
                    return Err(anyhow!(
                        "--access {:?} requires --host or --advertise",
                        access
                    ));
                };
                Some(format!(
                    "http://{}",
                    client_visible_host_port(host, &config.http_addr)?
                ))
            }
        },
    };
    // callback_base_url is the local address for same-host webhook callbacks.
    // Always derive from the listen port unless explicitly overridden via env var.
    if std::env::var_os("HOLON_CALLBACK_BASE_URL").is_none() {
        let port = config
            .http_addr
            .rsplit_once(':')
            .and_then(|(_, port)| port.parse::<u16>().ok())
            .unwrap_or(7878);
        config.callback_base_url = format!("http://127.0.0.1:{port}");
    }
    config.callback_base_url =
        validate_client_visible_url("callback base URL", &config.callback_base_url)?;

    if access == ServeAccess::Cloudflare {
        let listen: SocketAddr = config
            .http_addr
            .parse()
            .context("invalid Cloudflare listener")?;
        if !listen.ip().is_loopback() || listen.port() == 0 {
            anyhow::bail!(
                "Cloudflare Named Tunnel requires a fixed loopback listener matching its preconfigured ingress"
            );
        }
    }
    let non_loopback_tcp = !config.tcp_listener_is_local();
    if non_loopback_tcp
        && config
            .control_token
            .as_deref()
            .is_none_or(|token| token.trim().is_empty())
    {
        return Err(anyhow!(
            "non-loopback TCP listen address {} requires --token, --token-file, or HOLON_CONTROL_TOKEN",
            config.http_addr
        ));
    }
    if matches!(
        access,
        ServeAccess::Lan | ServeAccess::Tailnet | ServeAccess::Cloudflare
    ) && config
        .control_token
        .as_deref()
        .is_none_or(|token| token.trim().is_empty())
    {
        return Err(anyhow!(
            "--access {:?} requires --token, --token-file, or HOLON_CONTROL_TOKEN",
            access
        ));
    }
    if non_loopback_tcp
        || matches!(
            access,
            ServeAccess::Lan | ServeAccess::Tailnet | ServeAccess::Cloudflare
        )
    {
        config.control_auth_mode = ControlAuthMode::Required;
    }

    Ok(advertise_url)
}

fn default_remote_listen_addr(
    host: Option<&str>,
    current: &str,
    explicit_port: Option<u16>,
) -> String {
    let port = explicit_port
        .or_else(|| {
            current
                .rsplit_once(':')
                .and_then(|(_, port)| port.parse::<u16>().ok())
        })
        .unwrap_or(7878);
    if let Some(host) = host {
        if let Ok(addr) = host.parse::<SocketAddr>() {
            return addr.to_string();
        }
        if host.parse::<std::net::IpAddr>().is_ok() {
            return format!("{host}:{port}");
        }
    }
    format!("0.0.0.0:{port}")
}

fn loopback_with_configured_port(current: &str, explicit_port: Option<u16>) -> String {
    let port = explicit_port
        .or_else(|| {
            current
                .rsplit_once(':')
                .and_then(|(_, port)| port.parse::<u16>().ok())
        })
        .unwrap_or(7878);
    format!("127.0.0.1:{port}")
}

fn client_visible_host_port(host: &str, listen: &str) -> Result<String> {
    let host = host.trim();
    let listen_port = listen
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .unwrap_or(7878);
    let host_port = if host
        .rsplit_once(':')
        .is_some_and(|(_, tail)| tail.parse::<u16>().is_ok())
    {
        host.to_string()
    } else {
        format!("{host}:{listen_port}")
    };
    let url = validate_client_visible_url("host URL", &format!("http://{host_port}"))?;
    let Some(host) = reqwest::Url::parse(&url)
        .ok()
        .and_then(|url| url.host_str().map(ToString::to_string))
    else {
        return Err(anyhow!("client-visible host must include a host"));
    };
    if matches!(host.as_str(), "0.0.0.0" | "::") {
        return Err(anyhow!(
            "0.0.0.0/:: is only valid for --listen; provide a client-reachable --host or --advertise"
        ));
    }
    Ok(url.trim_start_matches("http://").to_string())
}

fn validate_client_visible_url(label: &str, value: &str) -> Result<String> {
    let normalized = normalize_control_base_url(value.to_string(), label)
        .with_context(|| format!("invalid {label}"))?;
    Ok(normalized)
}

fn resolve_remote_token(
    config: &AppConfig,
    token: Option<String>,
    token_file: Option<PathBuf>,
    token_profile: Option<String>,
) -> Result<String> {
    let token = match (token, token_file, token_profile) {
        (Some(token), None, None) => token,
        (None, Some(path), None) => read_token_file(&path)?,
        (None, None, Some(profile)) => read_token_profile(config, &profile)?,
        (None, None, None) => {
            return Err(anyhow!(
                "remote TUI requires explicit --token, --token-file, or --token-profile"
            ));
        }
        _ => {
            return Err(anyhow!(
                "use exactly one of --token, --token-file, or --token-profile for remote TUI"
            ));
        }
    };
    let token = token.trim().to_string();
    if token.is_empty() {
        return Err(anyhow!("remote TUI token must not be empty"));
    }
    Ok(token)
}

fn resolve_inline_or_file_token(
    token: Option<String>,
    token_file: Option<PathBuf>,
) -> Result<Option<String>> {
    match (token, token_file) {
        (Some(_), Some(_)) => Err(anyhow!("use only one of --token or --token-file")),
        (Some(token), None) => Ok(Some(non_empty_token(token)?)),
        (None, Some(path)) => Ok(Some(non_empty_token(read_token_file(&path)?)?)),
        (None, None) => Ok(None),
    }
}

fn read_token_file(path: &Path) -> Result<String> {
    std::fs::read_to_string(path)
        .with_context(|| format!("failed to read token file {}", path.display()))
}

fn read_token_profile(config: &AppConfig, profile: &str) -> Result<String> {
    let profile = profile.trim();
    if profile.is_empty() {
        return Err(anyhow!("token profile must not be empty"));
    }
    let store = load_credential_store_at(&credential_store_path(&config.home_dir))?;
    store
        .unbound_profile(profile)?
        .map(|entry| entry.material.clone())
        .ok_or_else(|| anyhow!("token profile {profile:?} was not found"))
}

fn non_empty_token(token: String) -> Result<String> {
    let token = token.trim().to_string();
    if token.is_empty() {
        return Err(anyhow!("control token must not be empty"));
    }
    Ok(token)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DaemonServeLaunchOptions {
    args: Vec<OsString>,
    control_token_env: Option<String>,
}

fn safe_serve_args_for_metadata(args: &[OsString]) -> Vec<String> {
    args.iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn parse_serve_options_from_args(args: &[OsString]) -> Result<ServeOptions> {
    let argv = std::iter::once(OsString::from("holon"))
        .chain(std::iter::once(OsString::from("serve")))
        .chain(args.iter().cloned())
        .collect::<Vec<_>>();
    let cli = Cli::try_parse_from(argv).map_err(|err| anyhow!(err.to_string()))?;
    let Commands::Serve { options } = cli.command else {
        return Err(anyhow!(
            "recorded daemon start arguments did not parse as serve options"
        ));
    };
    Ok(options)
}

fn serve_args_for_options(options: &ServeOptions) -> DaemonServeLaunchOptions {
    let mut args = Vec::new();
    if let Some(access) = options.access {
        args.extend([
            OsString::from("--access"),
            OsString::from(
                access
                    .to_possible_value()
                    .expect("serve access should have clap value")
                    .get_name(),
            ),
        ]);
    }
    if let Some(host) = &options.host {
        args.extend([OsString::from("--host"), OsString::from(host)]);
    }
    if let Some(listen) = &options.listen {
        args.extend([OsString::from("--listen"), OsString::from(listen)]);
    }
    if let Some(port) = options.port {
        args.extend([OsString::from("--port"), OsString::from(port.to_string())]);
    }
    if let Some(advertise) = &options.advertise {
        args.extend([OsString::from("--advertise"), OsString::from(advertise)]);
    }
    if let Some(path) = &options.cloudflare_token_file {
        args.extend([
            OsString::from("--cloudflare-token-file"),
            path.as_os_str().to_owned(),
        ]);
    }
    if let Some(token_file) = &options.token_file {
        args.extend([
            OsString::from("--token-file"),
            token_file.as_os_str().to_os_string(),
        ]);
    }
    if let Some(enabled) = options.desktop_integration {
        args.push(OsString::from(format!("--desktop-integration={enabled}")));
    }
    if let Some(web_dist) = &options.web_dist {
        args.extend([
            OsString::from("--web-dist"),
            web_dist.as_os_str().to_os_string(),
        ]);
    }
    DaemonServeLaunchOptions {
        args,
        control_token_env: options.token.clone(),
    }
}

fn merge_serve_options(inherited: ServeOptions, explicit: ServeOptions) -> ServeOptions {
    let explicit_token = explicit.token.is_some();
    let explicit_token_file = explicit.token_file.is_some();
    let explicit_access = explicit.access.is_some();
    let explicit_host = explicit.host.is_some();
    let explicit_listen = explicit.listen.is_some();
    let explicit_port = explicit.port.is_some();
    let explicit_advertise = explicit.advertise.is_some();
    let explicit_web_dist = explicit.web_dist.is_some();
    let clear_inherited_advertise =
        explicit_access || explicit_host || explicit_listen || explicit_port;
    ServeOptions {
        reset_serve_options: false,
        desktop_integration_if_unconfigured: false,
        desktop_integration: explicit
            .desktop_integration
            .or(inherited.desktop_integration),
        access: explicit.access.or(inherited.access),
        cloudflare_token_file: explicit.cloudflare_token_file.or_else(|| {
            if explicit_access && explicit.access != Some(ServeAccess::Cloudflare) {
                None
            } else {
                inherited.cloudflare_token_file
            }
        }),
        host: explicit.host.or(inherited.host),
        listen: if explicit_listen {
            explicit.listen
        } else if explicit_port {
            None
        } else {
            inherited.listen
        },
        port: if explicit_port {
            explicit.port
        } else if explicit_listen {
            None
        } else {
            inherited.port
        },
        advertise: if explicit_advertise {
            explicit.advertise
        } else if clear_inherited_advertise {
            None
        } else {
            inherited.advertise
        },
        token: if explicit_token {
            explicit.token
        } else if explicit_token_file {
            None
        } else {
            inherited.token
        },
        token_file: if explicit_token_file {
            explicit.token_file
        } else if explicit_token {
            None
        } else {
            inherited.token_file
        },
        web_dist: if explicit_web_dist {
            explicit.web_dist
        } else {
            inherited.web_dist
        },
    }
}

#[cfg(test)]
fn restart_serve_launch_options(
    config: &mut AppConfig,
    options: ServeOptions,
    metadata: Option<&holon::daemon::RuntimeServiceMetadata>,
) -> Result<DaemonServeLaunchOptions> {
    let plan = resolve_daemon_serve_plan_with_inputs(
        config.clone(),
        options,
        None,
        metadata,
        parse_serve_options_from_args(&[])?,
        None,
        false,
    )?;
    *config = plan.config;
    Ok(DaemonServeLaunchOptions {
        args: plan.serve_args,
        control_token_env: plan.control_token_env,
    })
}

fn options_from_profile(profile: &DaemonServeProfile) -> ServeOptions {
    ServeOptions {
        reset_serve_options: false,
        desktop_integration_if_unconfigured: false,
        access: Some(match profile.access {
            ServeProfileAccess::Local => ServeAccess::Local,
            ServeProfileAccess::Tunnel => ServeAccess::Tunnel,
            ServeProfileAccess::Cloudflare => ServeAccess::Cloudflare,
            ServeProfileAccess::Lan => ServeAccess::Lan,
            ServeProfileAccess::Tailnet => ServeAccess::Tailnet,
        }),
        host: profile.host.clone(),
        listen: profile.listen.clone(),
        port: profile.port,
        advertise: profile.advertise.clone(),
        cloudflare_token_file: profile.cloudflare_token_file.clone(),
        token: None,
        token_file: match &profile.authentication {
            ServeProfileAuthentication::TokenFile { path } => Some(path.clone()),
            _ => None,
        },
        desktop_integration: Some(profile.desktop_integration),
        web_dist: profile.web_dist.clone(),
    }
}

fn explicit_serve_fields(options: &ServeOptions) -> Vec<&'static str> {
    let mut fields = Vec::new();
    for (present, field) in [
        (options.access.is_some(), "access"),
        (options.host.is_some(), "host"),
        (options.listen.is_some(), "listen"),
        (options.port.is_some(), "port"),
        (options.advertise.is_some(), "advertise"),
        (
            options.cloudflare_token_file.is_some(),
            "cloudflare_token_file",
        ),
        (options.token.is_some(), "authentication(--token)"),
        (options.token_file.is_some(), "authentication(--token-file)"),
        (options.desktop_integration.is_some(), "desktop_integration"),
        (options.web_dist.is_some(), "web_dist"),
        (options.reset_serve_options, "reset_serve_options"),
    ] {
        if present {
            fields.push(field);
        }
    }
    fields
}

fn resolve_daemon_serve_plan(
    config: AppConfig,
    explicit: ServeOptions,
    profile: Option<&DaemonServeProfile>,
    metadata: Option<&holon::daemon::RuntimeServiceMetadata>,
) -> Result<ResolvedDaemonServePlan> {
    let mut environment = parse_serve_options_from_args(&[])?;
    let mut environment_listen_source = None;
    if let Some(value) = std::env::var_os("HOLON_HTTP_ADDR") {
        environment.listen = Some(
            value
                .into_string()
                .map_err(|_| anyhow!("HOLON_HTTP_ADDR is not UTF-8"))?,
        );
        environment_listen_source = Some("HOLON_HTTP_ADDR");
    } else {
        // Container platforms (Railway and friends) inject PORT and require
        // serving on it. PORT ranks below HOLON_HTTP_ADDR and CLI flags, but
        // above inherited serve profiles so a persistent HOLON_HOME cannot
        // pin an old port across redeployments.
        if let Some(listen) = port_env_listen(std::env::var_os("PORT"))? {
            environment.listen = Some(listen);
            environment_listen_source = Some("PORT");
        }
    }
    if let Some(value) = std::env::var_os("HOLON_CONTROL_TOKEN") {
        environment.token = Some(
            value
                .into_string()
                .map_err(|_| anyhow!("HOLON_CONTROL_TOKEN is not UTF-8"))?,
        );
    }
    let explicit_auth_mode = std::env::var_os("HOLON_CONTROL_AUTH_MODE").is_some();
    let plan = resolve_daemon_serve_plan_with_inputs(
        config,
        explicit,
        profile,
        metadata,
        environment,
        environment_listen_source,
        explicit_auth_mode,
    )?;
    eprintln!("{}", plan.startup_summary);
    Ok(plan)
}

/// Resolve the container-platform `PORT` convention into a wildcard listen
/// address. Unset or blank values mean "no PORT intent"; invalid values fail
/// fast so platform port-wiring problems surface at startup.
fn port_env_listen(var: Option<OsString>) -> Result<Option<String>> {
    let Some(var) = var else {
        return Ok(None);
    };
    let raw = var
        .into_string()
        .map_err(|_| anyhow!("PORT is not UTF-8"))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let port: u16 = trimmed.parse().with_context(|| {
        format!("PORT must be a port number between 0 and 65535, got {trimmed:?}")
    })?;
    Ok(Some(format!("0.0.0.0:{port}")))
}

fn resolve_daemon_serve_plan_with_inputs(
    mut config: AppConfig,
    explicit: ServeOptions,
    profile: Option<&DaemonServeProfile>,
    metadata: Option<&holon::daemon::RuntimeServiceMetadata>,
    environment: ServeOptions,
    environment_listen_source: Option<&'static str>,
    explicit_auth_mode: bool,
) -> Result<ResolvedDaemonServePlan> {
    if explicit.reset_serve_options && explicit.desktop_integration_if_unconfigured {
        anyhow::bail!(
            "--desktop-integration-if-unconfigured cannot be combined with --reset-serve-options"
        );
    }
    let initialize_desktop = explicit.desktop_integration_if_unconfigured
        && explicit.desktop_integration.is_none()
        && profile.is_none()
        && metadata.is_none();
    if explicit.listen.is_some() && explicit.port.is_some() {
        anyhow::bail!("use only one of --listen or --port");
    }
    if explicit.token.is_some() && explicit.token_file.is_some() {
        anyhow::bail!("use only one of --token or --token-file");
    }
    let cli_fields = explicit_serve_fields(&explicit);
    let mut env_fields = Vec::new();
    if let Some(source) = environment_listen_source {
        env_fields.push(format!("{source}(listen)"));
    }
    if environment.token.is_some() {
        env_fields.push("HOLON_CONTROL_TOKEN(authentication)".to_string());
    }
    if explicit_auth_mode {
        env_fields.push("HOLON_CONTROL_AUTH_MODE(control_auth_mode)".to_string());
    } else if let Some(profile) = profile {
        config.control_auth_mode = match profile.control_auth_mode {
            RuntimeControlAuthMode::Auto => ControlAuthMode::Auto,
            RuntimeControlAuthMode::Required => ControlAuthMode::Required,
            RuntimeControlAuthMode::Disabled => ControlAuthMode::Disabled,
        };
    }
    let (base, inherited, external_required) = if let Some(profile) = profile {
        profile.validate()?;
        (
            "profile",
            options_from_profile(profile),
            matches!(
                profile.authentication,
                ServeProfileAuthentication::ExternalRequired
            ),
        )
    } else if let Some(metadata) = metadata {
        let mut inherited = parse_serve_options_from_args(
            &metadata
                .serve_args
                .iter()
                .map(OsString::from)
                .collect::<Vec<_>>(),
        )
        .map_err(|_| anyhow!("invalid legacy daemon serve options"))?;
        if inherited.token.is_some() || inherited.reset_serve_options {
            anyhow::bail!("legacy daemon metadata must not contain token material or reset flags");
        }
        if inherited.desktop_integration_if_unconfigured {
            anyhow::bail!(
                "legacy daemon metadata must not contain --desktop-integration-if-unconfigured"
            );
        }
        if inherited.listen.is_none() && inherited.port.is_none() {
            inherited.listen = Some(metadata.http_addr.clone());
        }
        (
            "legacy_metadata",
            inherited,
            metadata.control_token_env_configured,
        )
    } else {
        let mut defaults = parse_serve_options_from_args(&[])?;
        defaults.access = Some(ServeAccess::Local);
        ("defaults(no historical serve options)", defaults, false)
    };
    let access_override = explicit.access.is_some()
        && explicit.listen.is_none()
        && explicit.port.is_none()
        && environment.listen.is_none();
    let mut options = merge_serve_options(merge_serve_options(inherited, environment), explicit);
    if initialize_desktop {
        options.desktop_integration = Some(true);
    }
    if access_override {
        let inherited_port = options
            .listen
            .as_deref()
            .and_then(|listen| listen.rsplit_once(':'))
            .and_then(|(_, port)| port.parse::<u16>().ok());
        options.listen = None;
        options.port = options.port.or(inherited_port).or(Some(7878));
    }
    let cwd = std::env::current_dir().context("cannot resolve serve option paths")?;
    for path in [
        &mut options.token_file,
        &mut options.web_dist,
        &mut options.cloudflare_token_file,
    ]
    .into_iter()
    .flatten()
    {
        if path.is_relative() {
            *path = cwd.join(&*path);
        }
    }
    // A stored requirement is not downgraded just because this listener is local.
    if external_required && options.token.is_none() && options.token_file.is_none() {
        anyhow::bail!(
            "saved daemon authentication requires --token, --token-file, or HOLON_CONTROL_TOKEN; use --reset-serve-options to explicitly reset all serve intent"
        );
    }
    config.http_addr = "127.0.0.1:7878".into();
    config.control_token = None;
    let advertise = apply_serve_options(&mut config, options.clone())?;
    let _: SocketAddr = config
        .http_addr
        .parse()
        .context("invalid serve listen address")?;
    if config.control_auth_mode == ControlAuthMode::Required && config.control_token.is_none() {
        anyhow::bail!(
            "required daemon authentication needs --token, --token-file, or HOLON_CONTROL_TOKEN"
        );
    }
    if options.desktop_integration == Some(true) && !cfg!(target_os = "macos") {
        anyhow::bail!("desktop integration requires macOS");
    }
    if let Some(path) = &options.web_dist {
        if !path.is_dir() {
            anyhow::bail!("--web-dist must point to a directory: {}", path.display());
        }
    }
    if let Some(advertise) = &advertise {
        let url = reqwest::Url::parse(advertise).context("invalid advertise URL")?;
        if !url.username().is_empty() || url.password().is_some() {
            anyhow::bail!("advertise URL must not contain credentials");
        }
    }
    // Fill the default binding while retaining the user's listen-versus-port choice.
    if options.listen.is_none() && options.port.is_none() {
        options.listen = Some(config.http_addr.clone());
    }
    options.access = Some(options.access.unwrap_or(ServeAccess::Local));
    options.desktop_integration = Some(options.desktop_integration.unwrap_or(false));
    options.advertise = advertise;
    let profile = DaemonServeProfile {
        schema_version: 1,
        access: match options.access.unwrap_or(ServeAccess::Local) {
            ServeAccess::Local => ServeProfileAccess::Local,
            ServeAccess::Tunnel => ServeProfileAccess::Tunnel,
            ServeAccess::Cloudflare => ServeProfileAccess::Cloudflare,
            ServeAccess::Lan => ServeProfileAccess::Lan,
            ServeAccess::Tailnet => ServeProfileAccess::Tailnet,
        },
        host: options.host.clone(),
        listen: options.listen.clone(),
        port: options.port,
        advertise: options.advertise.clone(),
        cloudflare_token_file: options.cloudflare_token_file.clone(),
        desktop_integration: options.desktop_integration.unwrap_or(false),
        web_dist: options.web_dist.clone(),
        authentication: if let Some(path) = &options.token_file {
            ServeProfileAuthentication::TokenFile { path: path.clone() }
        } else if config.control_token.is_some() {
            ServeProfileAuthentication::ExternalRequired
        } else {
            ServeProfileAuthentication::None
        },
        control_auth_mode: config.control_auth_mode.into(),
    };
    profile.validate()?;
    // Logs explain even equal-valued explicit overrides, never credential values or argv.
    let startup_summary = format!(
        "daemon serve intent: base={base}; CLI overrides={}; env overrides={}; authentication={}",
        cli_fields.join(","),
        env_fields.join(","),
        match &profile.authentication {
            ServeProfileAuthentication::None => "none",
            ServeProfileAuthentication::TokenFile { .. } => "token_file",
            ServeProfileAuthentication::ExternalRequired => "external_required",
        }
    );
    let mut launch = serve_args_for_options(&options);
    // Pass the already resolved secret through the environment, including token-file input.
    launch.control_token_env = config.control_token.clone();
    Ok(ResolvedDaemonServePlan {
        config,
        profile,
        serve_args: launch.args,
        control_token_env: launch.control_token_env,
        startup_summary,
    })
}

fn resolve_recorded_daemon_serve_plan(
    config: &AppConfig,
    metadata: &holon::daemon::RuntimeServiceMetadata,
) -> Result<ResolvedDaemonServePlan> {
    let mut environment = parse_serve_options_from_args(&[])?;
    let recorded = parse_serve_options_from_args(
        &metadata
            .serve_args
            .iter()
            .map(OsString::from)
            .collect::<Vec<_>>(),
    )?;
    if metadata.control_token_env_configured && recorded.token_file.is_none() {
        environment.token = config.control_token.clone();
    }
    resolve_daemon_serve_plan_with_inputs(
        config.clone(),
        parse_serve_options_from_args(&[])?,
        None,
        Some(metadata),
        environment,
        None,
        true,
    )
}

async fn serve(
    mut config: AppConfig,
    options: ServeOptions,
    logs: Option<&holon::daemon::logging::ManagedDaemonLog>,
    maintenance_lease: RuntimeDbLock,
) -> Result<()> {
    warn_legacy_acp_config(&config.config_file_path);
    let (options, registration_lock) = if std::env::var_os(PRE_SERVER_PREPARED_ENV).is_some() {
        // The lifecycle parent holds the lock and already accepted this exact plan.
        if let Ok(summary) = std::env::var(DAEMON_SERVE_RESOLUTION_ENV) {
            eprintln!("{summary}");
        }
        (options, None)
    } else {
        let (plan, lock) = prepare_serve_with_profile(
            &config,
            options.reset_serve_options,
            |profile, metadata| {
                resolve_daemon_serve_plan(config.clone(), options, profile, metadata)
            },
        )
        .await?;
        let options = options_from_profile(&plan.profile);
        config = plan.config;
        std::env::set_var(
            DAEMON_SERVE_ARGS_ENV,
            serde_json::to_string(&safe_serve_args_for_metadata(&plan.serve_args))?,
        );
        (options, Some(lock))
    };
    let serve_args = serve_args_for_options(&options).args;
    let desktop_integration = options.desktop_integration.unwrap_or(false);
    let web_dist = options.web_dist.clone();
    let cloudflare_token_file = options.cloudflare_token_file.clone();
    let advertise_url = apply_serve_options(&mut config, options)?;
    if let Some(path) = &cloudflare_token_file {
        holon::cloudflare_tunnel::CloudflareTunnel::preflight(path)?;
    }
    if desktop_integration && !cfg!(target_os = "macos") {
        anyhow::bail!("desktop integration requires macOS");
    }
    if let Some(web_dist) = &web_dist {
        if !web_dist.is_dir() {
            return Err(anyhow!(
                "--web-dist must point to a directory: {}",
                web_dist.display()
            ));
        }
    }
    std::fs::create_dir_all(config.agent_root_dir())
        .with_context(|| format!("failed to create {}", config.agent_root_dir().display()))?;
    std::fs::create_dir_all(config.run_dir())
        .with_context(|| format!("failed to create {}", config.run_dir().display()))?;
    // Install before any runtime work: a worker-thread panic tears the tokio
    // runtime down and the process exits (#4697); the hook is the only place
    // left to capture a backtrace synchronously.
    holon::diagnostics::install_panic_report_hook(config.panic_report_dir());
    println!(
        "{}",
        apply_nofile_limit_policy(DEFAULT_NOFILE_TARGET).startup_summary()
    );
    if let Some(report) = startup_report() {
        println!("{}", report.startup_summary());
    }
    // Correlation only; keep accepting the legacy internal "1" marker.
    let startup = std::env::var(PRE_SERVER_PREPARED_ENV)
        .ok()
        .filter(|value| value.starts_with("startup_") && value.len() <= 128)
        .map(holon::startup::StartupObservation::with_id)
        .unwrap_or_default();
    let (
        host,
        diagnostics_writer,
        otlp_exporter,
        runtime_service,
        tcp_server_task,
        local_server_task,
        unix_server,
        projection_owner,
        startup_dispatch,
    ) = startup
        .observe("serve_startup", async {
            anyhow::ensure!(
                maintenance_lease.path() == config.runtime_db_maintenance_lock_path(),
                "runtime maintenance lease path mismatch"
            );
            enum ServeStorageHandoff {
                InProcessPrepared(PreparedRuntimeStorage),
                CrossProcessPrepared(RuntimeDbLock),
            }
            let storage_handoff = if std::env::var_os(PRE_SERVER_PREPARED_ENV).is_none() {
                ServeStorageHandoff::InProcessPrepared(
                    prepare_runtime_before_server_for_handoff_observed(
                        &config,
                        &startup,
                        maintenance_lease,
                    )?,
                )
            } else {
                ServeStorageHandoff::CrossProcessPrepared(maintenance_lease)
            };
            if std::env::var_os(DAEMON_SERVE_ARGS_ENV).is_none() {
                std::env::set_var(
                    DAEMON_SERVE_ARGS_ENV,
                    serde_json::to_string(&safe_serve_args_for_metadata(&serve_args))?,
                );
            }

            let host = match storage_handoff {
                ServeStorageHandoff::InProcessPrepared(prepared) => {
                    let host = RuntimeHost::new_for_daemon_startup_with_prepared_storage(
                        config.clone(),
                        &startup,
                        prepared,
                    )?;
                    host.mount_inbox().await?;
                    host
                }
                ServeStorageHandoff::CrossProcessPrepared(maintenance_lease) => {
                    let host = RuntimeHost::new_for_daemon_startup(config.clone(), &startup)?;
                    host.mount_inbox().await?;
                    host.adopt_runtime_db_maintenance_lease(maintenance_lease)
                        .await?;
                    host
                }
            };
            let diagnostics_writer = DiagnosticsWriter::start(
                config.diagnostics_db_path(),
                config.diagnostics_writer_config()?,
            )?;
            diagnostics_writer.install();
            let otlp_exporter = config
                .otlp_exporter_config()?
                .map(OtlpExporter::start)
                .transpose()?;
            if let Some(exporter) = otlp_exporter.as_ref() {
                exporter.install();
            }
            let runtime_service = RuntimeServiceHandle::new_starting_with_logging(&config, logs)?;
            // #4713: recovery publishes phase and candidate counters to the
            // handle so the health and status surfaces can report structured
            // Starting information while startup is in flight.
            host.install_startup_progress_tracker(runtime_service.startup_progress_tracker());
            // Internal launch handoff must not leak into commands spawned by this runtime.
            std::env::remove_var(PRE_SERVER_PREPARED_ENV);
            std::env::remove_var(DAEMON_SERVE_ARGS_ENV);
            std::env::remove_var(DAEMON_SERVE_RESOLUTION_ENV);
            host.begin_quarantine_report(&startup).await;
            // #4713 (listen-first): bind the primary listener immediately
            // after storage preparation and host initialization, before
            // startup recovery, so `/health` and `daemon status` answer with
            // structured Starting information during the recovery window
            // instead of refusing connections.
            let listener = host
                .bind_primary_listener_for_serve(&startup, &config.http_addr)
                .await?;
            let primary_addr = listener.local_addr()?;
            println!("Holon listening on {primary_addr}");
            if let Some(advertise_url) = &advertise_url {
                println!("Holon advertised at {advertise_url}");
            }
            // Keep local control and the Serve backend reachable for LAN/tailnet primaries.
            // Loopback and wildcard primaries already cover their loopback address family.
            let local_listener =
                if !primary_addr.ip().is_loopback() && !primary_addr.ip().is_unspecified() {
                    let local_addr = std::net::SocketAddr::new(
                        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                        primary_addr.port(),
                    );
                    let local = startup
                        .observe("bind_loopback", async {
                            TcpListener::bind(local_addr).await.with_context(|| {
                                format!("failed to bind localhost listener on {local_addr}")
                            })
                        })
                        .await?;
                    println!("Holon local listening on {}", local.local_addr()?);
                    Some(local)
                } else {
                    None
                };
            let local_addr = local_listener
                .as_ref()
                .map(TcpListener::local_addr)
                .transpose()?;

            let tcp_state =
                AppState::for_tcp_with_runtime_service(host.clone(), Some(runtime_service.clone()))
                    .with_http_listener_addresses(primary_addr, local_addr)
                    .with_desktop_integration(desktop_integration)
                    .with_advertise_url(advertise_url.clone())
                    .with_web_dist(web_dist.clone());

            // #4713 listen-first: every bound listener serves the pre-recovery
            // probe router until startup recovery and default preparation
            // finish, then swaps to the full daemon router. This keeps startup
            // recovery's never-activated-host precondition intact while
            // `/health` answers within seconds of process start.
            let router_swap = http::StartupRouterSwap::new();
            #[cfg(unix)]
            let unix_router_swap = http::StartupRouterSwap::new();
            // The probe router needs only config and the runtime-service handle;
            // constructing this state never mutates or activates the host.
            let probe_state = tcp_state.clone();
            // #4713: the unix control surface keeps the unix transport flavor
            // for both the pre-recovery probe router and the post-swap full
            // router. `authorize_control` grants unix control traffic trusted
            // local admission, so the unauthenticated readiness/status probes
            // `daemon status` sends during the startup window must answer with
            // the structured Starting state instead of a 401. The advertised
            // address and the localhost alias are one daemon-wide HTTP state:
            // one-time pairing tickets are minted over loopback and redeemed
            // from the advertised LAN or Tailscale address, so both surfaces
            // serve the same state instead of a per-listener copy.
            #[cfg(unix)]
            let unix_state = AppState::for_unix_with_runtime_service(
                host.clone(),
                Some(runtime_service.clone()),
            )
            .share_listener_state_from(&tcp_state)
            .with_web_dist(web_dist.clone());

            #[cfg(unix)]
            let unix_server = {
                ensure_socket_parent(&config.socket_path)?;
                let unix_listener = startup.observe_sync("bind_unix", || {
                    tokio::net::UnixListener::bind(&config.socket_path)
                        .with_context(|| format!("failed to bind {}", config.socket_path.display()))
                })?;
                runtime_service.write_state_files(&config)?;
                println!("Holon control socket on {}", config.socket_path.display());
                // #4713: serve the unix socket through the same swap so no
                // control route can mutate the host before startup recovery
                // finishes.
                let unix_router =
                    http::startup_swap_router(unix_state.clone(), unix_router_swap.clone());
                tokio::spawn(http::serve_unix(
                    unix_listener,
                    unix_router,
                    runtime_service.shutdown_signal(),
                ))
            };
            #[cfg(not(unix))]
            runtime_service.write_state_files(&config)?;
            #[cfg(not(unix))]
            let unix_server = ();
            drop(registration_lock);

            let projection_owner = tcp_state.clone();
            let tcp_server_task = tokio::spawn(holon_server::serve_tcp(
                listener,
                http::startup_swap_router(probe_state.clone(), router_swap.clone()),
                wait_for_shutdown(runtime_service.shutdown_signal()),
            ));
            let local_server_task = local_listener.map(|local| {
                tokio::spawn(holon_server::serve_tcp(
                    local,
                    http::startup_swap_router(probe_state.clone(), router_swap.clone()),
                    wait_for_shutdown(runtime_service.shutdown_signal()),
                ))
            });
            let tcp_router =
                startup.observe_sync("router", || Ok(http::router(tcp_state.clone())))?;
            // #4713: startup recovery runs after the listener is bound and
            // serving. The dispatch gate installed by recovery stays closed
            // until initialization succeeds, so business dispatch remains
            // blocked for not-yet-ready agents.
            runtime_service.set_startup_phase(RuntimeStartupPhase::Reconciling);
            // #5036: structural queue schema damage already failed startup
            // before the listener bound, so only a startup-recovery queue
            // compare-and-set rejection with a confirmed rollback can reach
            // the degraded management route below.
            let recovery = match host.recover_startup_deferred_observed(&startup).await {
                Ok((_, dispatch)) => Ok(dispatch),
                Err(error) => {
                    match holon::runtime_db::RuntimeDb::startup_queue_recovery_failure(&error) {
                        Some(failure) => Err(failure),
                        None => return Err(error),
                    }
                }
            };
            let startup_dispatch = match recovery {
                Ok(dispatch) => dispatch,
                Err(failure) => {
                    tracing::warn!(?failure, "starting in queue-degraded management mode");
                    router_swap.install(http::startup_queue_degraded_router(tcp_state));
                    #[cfg(unix)]
                    unix_router_swap.install(http::startup_queue_degraded_router(unix_state));
                    runtime_service.finish_startup_with_queue_failure(failure);
                    return Ok((
                        host,
                        diagnostics_writer,
                        otlp_exporter,
                        runtime_service,
                        tcp_server_task,
                        local_server_task,
                        unix_server,
                        projection_owner,
                        None,
                    ));
                }
            };
            startup
                .observe("bootstrap_sweep", async {
                    let swept = host.sweep_pending_agent_bootstraps()?;
                    if swept > 0 {
                        tracing::info!(
                            count = swept,
                            "resumed interrupted agent bootstraps in the background"
                        );
                    }
                    Ok(())
                })
                .await?;
            runtime_service.set_startup_phase(RuntimeStartupPhase::PreparingDefaultAgent);
            host.prepare_default_runtime_for_serve_observed(&startup)
                .await?;
            host.publish_quarantine_report().await;
            startup.observe_sync("serving_ready", || {
                runtime_service.mark_healthy();
                Ok(())
            })?;
            // #4713: startup recovery and default preparation are complete, so
            // the full daemon router may now replace the pre-recovery probe
            // router on the already-bound listeners.
            router_swap.install(tcp_router);
            #[cfg(unix)]
            unix_router_swap.install(http::router(unix_state));
            Ok((
                host,
                diagnostics_writer,
                otlp_exporter,
                runtime_service,
                tcp_server_task,
                local_server_task,
                unix_server,
                projection_owner,
                Some(startup_dispatch),
            ))
        })
        .await?;
    let disk_monitor = tokio::spawn({
        let host = host.clone();
        let service = runtime_service.clone();
        let shutdown = service.shutdown_signal();
        async move { host.run_daemon_disk_monitor(service, shutdown).await }
    });
    if let Some(startup_dispatch) = startup_dispatch {
        startup_dispatch.release();
        host.spawn_daemon_memory_indexer();
        host.spawn_daemon_runtime_db_retention();
        host.spawn_daemon_session_activity();
        host.spawn_daemon_deletion_coordinator();
        host.spawn_inbox_wake_bridge();
        host.spawn_mcp_subscriptions();
        spawn_stale_agent_template_remote_source_sync(&config, &host);
    }
    #[cfg(not(unix))]
    let _ = unix_server;

    // Remote ingress must already target the fixed loopback listener.
    let cloudflare_tunnel = if let Some(path) = &cloudflare_token_file {
        let url = advertise_url.as_deref().expect("validated Cloudflare URL");
        match holon::cloudflare_tunnel::CloudflareTunnel::start(path, url) {
            Ok(tunnel) => {
                runtime_service.set_tunnel_status(tunnel.status_handle());
                println!("Cloudflare Named Tunnel starting: {url}");
                println!("TUI: holon tui --connect {url} --token-file <HOLON_TOKEN_FILE>");
                Some(tunnel)
            }
            Err(_) => {
                runtime_service.set_tunnel_failed(url);
                tracing::warn!(
                    "Cloudflare Named Tunnel failed to start; local service remains available"
                );
                None
            }
        }
    } else {
        None
    };

    #[cfg(unix)]
    {
        let tcp_server = join_serve_task(tcp_server_task, "TCP server");
        let unix_server = async {
            unix_server
                .await
                .context("unix control server task failed")??;
            Ok::<(), anyhow::Error>(())
        };
        let result = if let Some(local_task) = local_server_task {
            tokio::try_join!(
                tcp_server,
                unix_server,
                join_serve_task(local_task, "localhost server")
            )
            .map(|_| ())
            .context("runtime servers failed")
        } else {
            tokio::try_join!(tcp_server, unix_server)
                .map(|_| ())
                .context("runtime servers failed")
        };
        let _ = runtime_service.request_shutdown();
        let _ = disk_monitor.await;
        projection_owner.close_projection_reads().await;
        let tunnel_result = if let Some(tunnel) = cloudflare_tunnel {
            tunnel.shutdown().await
        } else {
            Ok(())
        };
        let _ = runtime_service.cleanup_state_files(&config);
        host.shutdown_daemon_memory_indexer().await;
        let session_activity_result = host.shutdown_daemon_session_activity().await;
        if let Some(exporter) = otlp_exporter {
            exporter.shutdown()?;
        }
        diagnostics_writer.shutdown()?;
        return result.and(tunnel_result).and(session_activity_result);
    }

    #[cfg(not(unix))]
    {
        let result = async {
            if let Some(local_task) = local_server_task {
                tokio::try_join!(
                    join_serve_task(tcp_server_task, "TCP server"),
                    join_serve_task(local_task, "localhost server")
                )
                .map(|_| ())
                .context("runtime servers failed")?;
            } else {
                join_serve_task(tcp_server_task, "HTTP server").await?;
            }
            Ok::<(), anyhow::Error>(())
        }
        .await;
        let _ = runtime_service.request_shutdown();
        let _ = disk_monitor.await;
        projection_owner.close_projection_reads().await;
        let tunnel_result = if let Some(tunnel) = cloudflare_tunnel {
            tunnel.shutdown().await
        } else {
            Ok(())
        };
        let _ = runtime_service.cleanup_state_files(&config);
        host.shutdown_daemon_memory_indexer().await;
        let session_activity_result = host.shutdown_daemon_session_activity().await;
        if let Some(exporter) = otlp_exporter {
            exporter.shutdown()?;
        }
        diagnostics_writer.shutdown()?;
        result.and(tunnel_result).and(session_activity_result)
    }
}

fn ensure_socket_parent(socket_path: &Path) -> Result<()> {
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    Ok(())
}

/// Join one serve task spawned during the listen-first startup (#4713).
///
/// The TCP and local listeners start serving before startup recovery runs,
/// so their tasks are already live when the serve path reaches its final
/// join; a task failure must surface with the same context labels as the
/// previous inline awaits.
async fn join_serve_task(
    task: tokio::task::JoinHandle<std::io::Result<()>>,
    label: &str,
) -> Result<()> {
    match task.await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(anyhow::Error::new(error).context(format!("{label} failed"))),
        Err(join_error) => Err(anyhow::anyhow!("{label} task failed: {join_error}")),
    }
}

fn spawn_stale_agent_template_remote_source_sync(config: &AppConfig, host: &RuntimeHost) {
    let templates_config = config.stored_config.agent_templates.clone();
    let db = host.runtime_db().clone();
    let user_home = config.home_dir.clone();
    tokio::spawn(async move {
        let sync_candidates =
            match stale_agent_template_remote_source_sync_candidates(templates_config, db.clone())
                .await
            {
                Ok(candidates) => candidates,
                Err(error) => {
                    warn!(
                        error = %error,
                        "failed to inspect agent template remote source startup sync candidates"
                    );
                    return;
                }
            };
        for (source_id, source_config) in sync_candidates {
            if let Err(error) = holon::agent_template::sync_agent_template_remote_source(
                &db,
                &user_home,
                &source_id,
                &source_config,
            )
            .await
            {
                let message = error.to_string();
                let failure_db = db.clone();
                let failure_source_id = source_id.clone();
                let failure_config = source_config.clone();
                let record_result = tokio::task::spawn_blocking(move || {
                    holon::agent_template::record_agent_template_remote_source_sync_failure(
                        &failure_db,
                        &failure_source_id,
                        &failure_config,
                        &message,
                    )
                })
                .await
                .map_err(|err| anyhow!("remote source sync failure recorder worker failed: {err}"))
                .and_then(|result| result);
                if let Err(record_error) = record_result {
                    warn!(
                        source_id = %source_id,
                        error = %record_error,
                        "failed to persist agent template remote source startup sync failure"
                    );
                }
                warn!(
                    source_id = %source_id,
                    error = %error,
                    "agent template remote source startup sync failed"
                );
            }
        }
    });
}

async fn stale_agent_template_remote_source_sync_candidates(
    config: AgentTemplatesConfigFile,
    db: RuntimeDb,
) -> Result<Vec<(String, AgentTemplateRemoteSourceConfigFile)>> {
    tokio::task::spawn_blocking(move || {
        holon::agent_template::effective_agent_template_remote_sources(&config)
            .into_iter()
            .filter_map(|(source_id, source_config)| {
                if !source_config.enabled() {
                    return None;
                }
                match holon::agent_template::agent_template_remote_source_needs_sync(
                    &db,
                    &source_id,
                    chrono::Duration::hours(24),
                ) {
                    Ok(true) => Some((source_id, source_config)),
                    Ok(false) => None,
                    Err(error) => {
                        warn!(
                            source_id = %source_id,
                            error = %error,
                            "failed to inspect agent template remote source sync state"
                        );
                        None
                    }
                }
            })
            .collect()
    })
    .await
    .context("agent template remote source startup sync candidate worker failed")
}

async fn wait_for_shutdown(mut shutdown: tokio::sync::watch::Receiver<bool>) {
    while shutdown.changed().await.is_ok() {
        if *shutdown.borrow() {
            break;
        }
    }
}

async fn dump_prompt(
    config: AppConfig,
    text: String,
    agent: Option<String>,
    authority_class: AuthorityClass,
    manifest: bool,
    budget: Option<usize>,
) -> Result<()> {
    let host = RuntimeHost::new(config.clone())?;
    let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
    let prompt = if let Some(budget) = budget {
        host.preview_agent_prompt_with_budget(&agent, text, authority_class, budget)
            .await?
    } else {
        host.preview_agent_prompt(&agent, text, authority_class)
            .await?
    };
    if manifest {
        print!("{}", prompt.projection_manifest().canonical_json()?);
    } else {
        println!("{}", prompt.render_dump());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    fn serve_profile_plan(
        cli: &[&str],
        environment: &[&str],
        profile: Option<&DaemonServeProfile>,
    ) -> Result<ResolvedDaemonServePlan> {
        let parse = |args: &[&str]| {
            parse_serve_options_from_args(&args.iter().map(OsString::from).collect::<Vec<_>>())
        };
        let parsed_environment = parse(environment)?;
        let environment_listen_source = parsed_environment
            .listen
            .is_some()
            .then_some("HOLON_HTTP_ADDR");
        resolve_daemon_serve_plan_with_inputs(
            test_config(),
            parse(cli)?,
            profile,
            None,
            parsed_environment,
            environment_listen_source,
            false,
        )
    }

    fn serve_profile_plan_with_environment_listen(
        cli: &[&str],
        environment_listen: Option<&str>,
        environment_listen_source: Option<&'static str>,
        profile: Option<&DaemonServeProfile>,
    ) -> Result<ResolvedDaemonServePlan> {
        let mut environment = parse_serve_options_from_args(&[])?;
        environment.listen = environment_listen.map(str::to_string);
        resolve_daemon_serve_plan_with_inputs(
            test_config(),
            parse_serve_options_from_args(&cli.iter().map(OsString::from).collect::<Vec<_>>())?,
            profile,
            None,
            environment,
            environment_listen_source,
            false,
        )
    }

    #[test]
    fn port_env_listen_parses_platform_port_convention() {
        assert_eq!(port_env_listen(None).unwrap(), None);
        assert_eq!(port_env_listen(Some("".into())).unwrap(), None);
        assert_eq!(port_env_listen(Some("  ".into())).unwrap(), None);
        assert_eq!(
            port_env_listen(Some("8081".into())).unwrap().as_deref(),
            Some("0.0.0.0:8081")
        );
        assert_eq!(
            port_env_listen(Some(" 8081 ".into())).unwrap().as_deref(),
            Some("0.0.0.0:8081")
        );
        for invalid in ["http", "8081.5", "70000", "-1"] {
            let error = port_env_listen(Some(invalid.into())).unwrap_err();
            assert!(
                error.to_string().contains("PORT must be a port number"),
                "invalid value {invalid} must fail fast, got: {error}"
            );
        }
    }

    #[test]
    fn serve_listen_priority_explicit_over_port_env_over_defaults() {
        // Explicit --listen outranks the PORT environment tier.
        let explicit_listen = serve_profile_plan_with_environment_listen(
            &["--listen", "127.0.0.1:9001"],
            Some("0.0.0.0:8081"),
            Some("PORT"),
            None,
        )
        .unwrap();
        assert_eq!(explicit_listen.config.http_addr, "127.0.0.1:9001");

        // Explicit --port outranks the PORT environment tier as well.
        let explicit_port = serve_profile_plan_with_environment_listen(
            &["--port", "9002"],
            Some("0.0.0.0:8081"),
            Some("PORT"),
            None,
        )
        .unwrap();
        assert_eq!(explicit_port.config.http_addr, "127.0.0.1:9002");

        // PORT outranks an inherited serve profile, so a persistent
        // HOLON_HOME cannot pin an old port across redeployments.
        let initial = serve_profile_plan(
            &["--listen", "0.0.0.0:7000", "--token", "profile-secret"],
            &[],
            None,
        )
        .unwrap();
        let port_tier = serve_profile_plan_with_environment_listen(
            &["--token", "tier-secret"],
            Some("0.0.0.0:8081"),
            Some("PORT"),
            Some(&initial.profile),
        )
        .unwrap();
        assert_eq!(port_tier.config.http_addr, "0.0.0.0:8081");
        assert_eq!(port_tier.profile.listen.as_deref(), Some("0.0.0.0:8081"));
        assert!(port_tier.startup_summary.contains("PORT(listen)"));

        // PORT never weakens the non-loopback authentication requirement.
        let error = serve_profile_plan_with_environment_listen(
            &[],
            Some("0.0.0.0:8081"),
            Some("PORT"),
            None,
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("requires --token"));

        // Without flags and without PORT the loopback default is unchanged.
        let plain = serve_profile_plan(&[], &[], None).unwrap();
        assert_eq!(plain.config.http_addr, "127.0.0.1:7878");
        assert_eq!(plain.profile.listen.as_deref(), Some("127.0.0.1:7878"));
    }

    #[test]
    fn serve_profile_cli_env_and_inheritance_preserve_field_groups() {
        let initial = serve_profile_plan(
            &["--listen", "0.0.0.0:8787", "--token", "first-secret"],
            &[],
            None,
        )
        .unwrap();
        let inherited =
            serve_profile_plan(&[], &["--token", "second-secret"], Some(&initial.profile)).unwrap();
        assert_eq!(inherited.config.http_addr, "0.0.0.0:8787");
        assert_eq!(inherited.profile.listen, initial.profile.listen);
        let overridden = serve_profile_plan(
            &["--port", "9898"],
            &["--listen", "127.0.0.1:9797", "--token", "second-secret"],
            Some(&initial.profile),
        )
        .unwrap();
        assert_eq!(overridden.config.http_addr, "127.0.0.1:9898");
        assert_eq!(overridden.profile.listen, None);
        assert_eq!(overridden.profile.port, Some(9898));
        let encoded = serde_json::to_string(&overridden.profile).unwrap();
        assert!(!encoded.contains("first-secret"));
        assert!(!encoded.contains("second-secret"));
        assert!(overridden.startup_summary.contains("base=profile"));
        assert!(overridden.startup_summary.contains("CLI overrides=port"));
        assert!(overridden
            .startup_summary
            .contains("HOLON_CONTROL_TOKEN(authentication)"));
        assert!(!overridden.startup_summary.contains("second-secret"));
        assert!(!overridden
            .serve_args
            .iter()
            .any(|arg| arg == "second-secret"));
    }

    #[test]
    fn serve_profile_preserves_ephemeral_port_intent() {
        let args = ["--listen", "127.0.0.1:0"];
        for initial in [
            serve_profile_plan(&args, &[], None),
            serve_profile_plan(&[], &args, None),
        ] {
            let initial = initial.unwrap();
            assert_eq!(initial.config.http_addr, "127.0.0.1:0");
            assert_eq!(initial.profile.listen.as_deref(), Some("127.0.0.1:0"));
            assert_eq!(initial.profile.port, None);
            let encoded = serde_json::to_vec(&initial.profile).unwrap();
            let saved: DaemonServeProfile = serde_json::from_slice(&encoded).unwrap();
            saved.validate().unwrap();
            let inherited = serve_profile_plan(&[], &[], Some(&saved)).unwrap();
            assert_eq!(inherited.config.http_addr, "127.0.0.1:0");
            assert_eq!(inherited.profile, initial.profile);
            let reparsed = parse_serve_options_from_args(&inherited.serve_args).unwrap();
            assert_eq!(reparsed.listen, initial.profile.listen);
            assert_eq!(reparsed.port, initial.profile.port);
        }
        assert!(serve_profile_plan(&["--port", "0"], &[], None).is_err());
    }

    #[test]
    fn serve_profile_external_authentication_never_downgrades_on_loopback() {
        let initial = serve_profile_plan(&["--token", "initial-secret"], &[], None).unwrap();
        assert_eq!(initial.config.http_addr, "127.0.0.1:7878");
        let error = serve_profile_plan(&[], &[], Some(&initial.profile))
            .err()
            .unwrap();
        assert!(error
            .to_string()
            .contains("saved daemon authentication requires"));
        let reset = serve_profile_plan(&["--reset-serve-options"], &[], None).unwrap();
        assert_eq!(
            reset.profile.authentication,
            ServeProfileAuthentication::None
        );
        assert_eq!(reset.config.control_token, None);
    }

    #[test]
    fn serve_profile_relative_paths_and_auth_only_override_are_stable() {
        let directory = tempfile::tempdir_in(".").unwrap();
        let token_file = directory.path().join("token");
        fs::write(&token_file, "file-secret").unwrap();
        let initial = serve_profile_plan(
            &[
                "--access",
                "lan",
                "--host",
                "lab.example.test",
                "--listen",
                "0.0.0.0:8787",
                "--advertise",
                "https://lab.example.test",
                "--token-file",
                token_file.to_str().unwrap(),
                "--web-dist",
                ".",
            ],
            &[],
            None,
        )
        .unwrap();
        assert!(initial.profile.web_dist.as_ref().unwrap().is_absolute());
        let ServeProfileAuthentication::TokenFile { path } = &initial.profile.authentication else {
            panic!("expected token-file authentication");
        };
        assert!(path.is_absolute());
        let next =
            serve_profile_plan(&["--token", "inline-secret"], &[], Some(&initial.profile)).unwrap();
        assert_eq!(next.config.http_addr, initial.config.http_addr);
        assert_eq!(next.profile.advertise, initial.profile.advertise);
        assert_eq!(next.profile.web_dist, initial.profile.web_dist);
        assert_eq!(
            next.profile.desktop_integration,
            initial.profile.desktop_integration
        );
        assert_eq!(
            next.profile.authentication,
            ServeProfileAuthentication::ExternalRequired
        );
    }

    #[test]
    fn serve_profile_explicit_local_access_closes_inherited_wildcard() {
        let initial = serve_profile_plan(
            &[
                "--access",
                "lan",
                "--host",
                "lab.example.test",
                "--listen",
                "0.0.0.0:8787",
                "--token",
                "secret",
            ],
            &[],
            None,
        )
        .unwrap();
        for access in ["local", "tunnel"] {
            let next = serve_profile_plan(
                &["--access", access, "--token", "secret"],
                &[],
                Some(&initial.profile),
            )
            .unwrap();
            assert_eq!(next.config.http_addr, "127.0.0.1:8787");
            assert_eq!(next.profile.advertise, None);
        }
    }

    #[test]
    fn serve_profile_bind_overrides_invalidate_inherited_advertise() {
        let initial = serve_profile_plan(
            &[
                "--access",
                "lan",
                "--host",
                "lab.example.test",
                "--port",
                "8787",
                "--advertise",
                "https://old.example.test",
                "--token",
                "secret",
            ],
            &[],
            None,
        )
        .unwrap();
        let next = serve_profile_plan(
            &[],
            &["--listen", "0.0.0.0:9898", "--token", "secret"],
            Some(&initial.profile),
        )
        .unwrap();
        assert_eq!(
            next.profile.advertise.as_deref(),
            Some("http://lab.example.test:9898")
        );
        let explicit = serve_profile_plan(
            &["--advertise", "https://explicit.example.test"],
            &["--listen", "0.0.0.0:9898", "--token", "secret"],
            Some(&initial.profile),
        )
        .unwrap();
        assert_eq!(
            explicit.profile.advertise.as_deref(),
            Some("https://explicit.example.test")
        );
    }

    #[test]
    fn serve_profile_invalid_inputs_are_rejected_before_acceptance() {
        for args in [
            vec!["--token", ""],
            vec!["--listen", "127.0.0.1:8787", "--port", "9898"],
            vec!["--listen", "not-an-address"],
            vec!["--advertise", "https://user:password@example.test"],
            vec!["--token", "secret", "--token-file", "/missing"],
        ] {
            assert!(serve_profile_plan(&args, &[], None).is_err(), "{args:?}");
        }
    }

    #[test]
    fn serve_profile_desktop_false_and_required_policy_are_preserved() {
        let mut initial = serve_profile_plan(&[], &[], None).unwrap().profile;
        initial.desktop_integration = true;
        let next =
            serve_profile_plan(&["--desktop-integration=false"], &[], Some(&initial)).unwrap();
        assert!(!next.profile.desktop_integration);
        initial.desktop_integration = false;
        initial.control_auth_mode = RuntimeControlAuthMode::Required;
        assert!(serve_profile_plan(&[], &[], Some(&initial)).is_err());
    }

    #[test]
    fn serve_profile_desktop_hint_only_initializes_without_history() {
        let hint = "--desktop-integration-if-unconfigured";
        let fresh = serve_profile_plan(&[hint], &[], None);
        if cfg!(target_os = "macos") {
            assert!(fresh.unwrap().profile.desktop_integration);
        } else {
            assert!(fresh
                .err()
                .unwrap()
                .to_string()
                .contains("desktop integration requires macOS"));
        }
        let mut saved = serve_profile_plan(&[], &[], None).unwrap().profile;
        let inherited = serve_profile_plan(&[hint], &[], Some(&saved)).unwrap();
        assert!(!inherited.profile.desktop_integration);
        assert_eq!(inherited.profile, saved);
        saved.desktop_integration = true;
        for profile in [None, Some(&saved)] {
            let explicit =
                serve_profile_plan(&[hint, "--desktop-integration=false"], &[], profile).unwrap();
            assert!(!explicit.profile.desktop_integration);
        }
        let explicit = serve_profile_plan(&[hint, "--desktop-integration=true"], &[], None);
        if cfg!(target_os = "macos") {
            assert!(explicit.unwrap().profile.desktop_integration);
        } else {
            assert!(explicit
                .err()
                .unwrap()
                .to_string()
                .contains("desktop integration requires macOS"));
        }
        for args in [vec![], vec!["--desktop-integration=false"]] {
            let config = test_config();
            let metadata = runtime_metadata_with_serve_args(&config, args, false);
            let plan = resolve_daemon_serve_plan_with_inputs(
                config,
                parse_serve_options_from_args(&[hint.into()]).unwrap(),
                None,
                Some(&metadata),
                parse_serve_options_from_args(&[]).unwrap(),
                None,
                false,
            )
            .unwrap();
            assert!(!plan.profile.desktop_integration);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn serve_profile_desktop_hint_observes_profile_created_while_waiting_for_lock() {
        let home = tempfile::tempdir().unwrap();
        let mut config = test_config();
        config.home_dir = home.path().to_path_buf();
        config.data_dir = config.home_dir.clone();
        config.socket_path = config.home_dir.join("run/holon.sock");
        let lock =
            RuntimeDbLock::try_lock(holon::daemon::daemon_paths(&config).lifecycle_lock_path)
                .unwrap();
        assert!(holon::daemon::load_serve_profile(&config)
            .unwrap()
            .is_none());
        let request =
            parse_serve_options_from_args(&["--desktop-integration-if-unconfigured".into()])
                .unwrap();
        let pending = prepare_serve_with_profile(&config, false, |profile, metadata| {
            resolve_daemon_serve_plan_with_inputs(
                config.clone(),
                request,
                profile,
                metadata,
                parse_serve_options_from_args(&[])?,
                None,
                false,
            )
        });
        tokio::pin!(pending);
        tokio::select! {
            biased;
            _ = &mut pending => panic!("request must wait for the lifecycle lock"),
            _ = std::future::ready(()) => {}
        }
        let saved = serve_profile_plan(&["--desktop-integration=false"], &[], None)
            .unwrap()
            .profile;
        holon::daemon::persist_serve_profile(&config, &saved).unwrap();
        drop(lock);
        let (plan, registration_lock) =
            tokio::time::timeout(std::time::Duration::from_secs(5), &mut pending)
                .await
                .unwrap()
                .unwrap();
        assert!(!plan.profile.desktop_integration);
        assert_eq!(plan.profile, saved);
        assert_eq!(
            holon::daemon::load_serve_profile(&config).unwrap(),
            Some(saved)
        );
        drop(registration_lock);
    }

    #[test]
    fn serve_profile_desktop_hint_rejects_reset_and_legacy_replay() {
        let hint = OsString::from("--desktop-integration-if-unconfigured");
        assert!(
            parse_serve_options_from_args(&[hint.clone(), "--reset-serve-options".into(),])
                .is_err()
        );
        let mut request = parse_serve_options_from_args(&[hint]).unwrap();
        request.reset_serve_options = true;
        let error = resolve_daemon_serve_plan_with_inputs(
            test_config(),
            request,
            None,
            None,
            parse_serve_options_from_args(&[]).unwrap(),
            None,
            false,
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("cannot be combined"));
        let config = test_config();
        let metadata = runtime_metadata_with_serve_args(
            &config,
            vec!["--desktop-integration-if-unconfigured"],
            false,
        );
        let error = resolve_recorded_daemon_serve_plan(&config, &metadata)
            .err()
            .unwrap();
        assert!(error.to_string().contains(
            "legacy daemon metadata must not contain --desktop-integration-if-unconfigured"
        ));

        // The domain envelope must not echo the recorded arguments.
        let envelope = holon::daemon_cli::DaemonEnvelope::from_anyhow("daemon.start", &error);
        assert_eq!(
            envelope.exit_code(),
            holon::daemon_cli::exit_codes::DOMAIN_FAILURE
        );
        let failure = envelope.error.expect("domain failure carries an error");
        assert_eq!(failure.kind, holon::daemon_cli::DaemonErrorKind::Domain);
        assert_eq!(failure.code, "invalid_legacy_daemon_metadata");
        assert!(!failure
            .message
            .contains("desktop-integration-if-unconfigured"));
    }

    #[test]
    fn serve_profile_desktop_hint_is_request_only() {
        for command in [
            vec!["serve"],
            vec!["daemon", "start"],
            vec!["daemon", "restart"],
        ] {
            let cli = Cli::try_parse_from(
                ["holon"]
                    .into_iter()
                    .chain(command)
                    .chain(["--desktop-integration-if-unconfigured"]),
            )
            .unwrap();
            let options = match cli.command {
                Commands::Serve { options }
                | Commands::Daemon {
                    json: _,
                    command:
                        DaemonCommands::Start { options, .. } | DaemonCommands::Restart { options, .. },
                } => options,
                _ => panic!("expected lifecycle request"),
            };
            assert!(options.desktop_integration_if_unconfigured);
            assert_eq!(options.desktop_integration, None);
            assert!(!explicit_serve_fields(&options).contains(&"desktop_integration"));
            let launch = serve_args_for_options(&options);
            assert!(launch.args.is_empty());
            let recorded = safe_serve_args_for_metadata(&launch.args);
            assert!(recorded.is_empty());
            let replayed = parse_serve_options_from_args(&launch.args).unwrap();
            assert!(!replayed.desktop_integration_if_unconfigured);
            let merged = merge_serve_options(replayed, options);
            assert!(!merged.desktop_integration_if_unconfigured);
        }
        let plan = serve_profile_plan(
            &[
                "--desktop-integration-if-unconfigured",
                "--desktop-integration=false",
            ],
            &[],
            None,
        )
        .unwrap();
        let json = serde_json::to_value(&plan.profile).unwrap();
        assert!(json.get("desktop_integration_if_unconfigured").is_none());
        assert!(!options_from_profile(&plan.profile).desktop_integration_if_unconfigured);
    }

    #[test]
    fn desktop_serve_option_roundtrips_and_can_be_disabled_on_restart() {
        let enabled =
            parse_serve_options_from_args(&[OsString::from("--desktop-integration")]).unwrap();
        assert_eq!(enabled.desktop_integration, Some(true));
        let args = serve_args_for_options(&enabled).args;
        assert!(args.contains(&OsString::from("--desktop-integration=true")));
        let inherited = parse_serve_options_from_args(&args).unwrap();
        let disabled =
            parse_serve_options_from_args(&[OsString::from("--desktop-integration=false")])
                .unwrap();
        assert_eq!(
            merge_serve_options(inherited, disabled).desktop_integration,
            Some(false)
        );
        assert_eq!(
            parse_serve_options_from_args(&[])
                .unwrap()
                .desktop_integration,
            None
        );
    }

    use super::*;
    use holon::{
        cli::RuntimeDbDebugCommands,
        config::{provider_registry_for_tests, AltScreenMode, ModelRouteRef},
        runtime_db::RuntimeDb,
    };

    fn test_config() -> AppConfig {
        let home = tempfile::tempdir().unwrap().keep();
        let workspace = tempfile::tempdir().unwrap().keep();
        AppConfig {
            default_agent_id: "default".into(),
            default_agent_explicitly_configured: false,
            http_addr: "127.0.0.1:7878".into(),
            callback_base_url: "http://127.0.0.1:7878".into(),
            user_home_dir: None,
            home_dir: home.clone(),
            data_dir: home.clone(),
            socket_path: home.join("run").join("holon.sock"),
            workspace_dir: workspace,
            context_window_messages: 8,
            context_window_briefs: 8,
            compaction_trigger_messages: 10,
            compaction_keep_recent_messages: 4,
            prompt_budget_estimated_tokens: 16_384,
            compaction_trigger_estimated_tokens: 8_192,
            compaction_keep_recent_estimated_tokens: 2_048,
            recent_episode_candidates: 12,
            max_relevant_episodes: 3,
            control_token: Some("secret".into()),
            control_auth_mode: ControlAuthMode::Auto,
            auth: Default::default(),
            api_cors: Default::default(),
            api_projection: Default::default(),
            local_apps: Default::default(),
            config_file_path: home.join("config.json"),
            stored_config: Default::default(),
            default_model: ModelRouteRef::parse_compatible("anthropic/claude-sonnet-4-6").unwrap(),
            fallback_models: Vec::new(),
            vision_model: None,
            image_generation_model: None,
            vision_candidate_models: Vec::new(),
            runtime_max_output_tokens: 8192,
            default_tool_output_tokens: 8_000,
            max_tool_output_tokens: 64_000,
            command_task_output_retention_bytes: 8 * 1024 * 1024,
            command_task_output_quota_bytes: 64 * 1024 * 1024,
            daemon_disk_monitor: Default::default(),
            disable_provider_fallback: false,
            tui_alternate_screen: AltScreenMode::Auto,
            validated_model_overrides: Default::default(),
            validated_unknown_model_fallback: None,
            model_discovery_cache: Default::default(),
            providers: provider_registry_for_tests(None, Some("dummy"), home.join(".codex")),
            web_config: holon::web::WebConfig::default(),
        }
    }

    #[test]
    fn authority_class_for_cli_context_requires_inherited_authority_for_agents() {
        let incomplete = AgentInvocationContext {
            inherited_authority_class: None,
            ..trigger_caller_context()
        };
        for (case, context, expected) in [
            (
                "context free",
                None,
                Some(AuthorityClass::OperatorInstruction),
            ),
            (
                "inherited",
                Some(trigger_caller_context()),
                Some(AuthorityClass::RuntimeInstruction),
            ),
            ("missing authority", Some(incomplete), None),
        ] {
            let result = authority_class_for_cli_context(context);
            if let Some(expected) = expected {
                assert_eq!(
                    result.unwrap_or_else(|err| panic!("case={case}: {err}")),
                    expected,
                    "case={case}"
                );
            } else {
                let err = result
                    .expect_err(&format!("case={case}: must not fall back to operator"))
                    .to_string();
                assert!(
                    err.contains(HOLON_CALLER_AUTHORITY_CLASS_ENV),
                    "case={case}: {err}"
                );
                assert!(err.contains("operator authority"), "case={case}: {err}");
            }
        }
    }

    #[test]
    fn trigger_status_json_projects_sanitized_single_resource() {
        let response = serde_json::json!({
            "items": [
                {
                    "external_trigger_id": "trigger-1",
                    "delivery_mode": "wake_hint",
                    "status": "active",
                    "created_at": "2026-12-01T00:00:00Z",
                    "revoked_at": serde_json::Value::Null,
                    "token_fingerprint": "0123456789abcdef",
                }
            ],
            "callback_base_url_is_loopback": true,
        });
        let status = trigger_status_json(&response);
        assert_eq!(status["enabled"], true);
        assert_eq!(status["status"], "active");
        assert_eq!(status["external_trigger_id"], "trigger-1");
        assert_eq!(status["delivery_mode"], "wake_hint");
        assert_eq!(status["token_fingerprint"], "0123456789abcdef");
        assert_eq!(status["callback_base_url_is_loopback"], true);
        assert!(status.get("trigger_url").is_none());

        let empty = trigger_status_json(&serde_json::json!({
            "items": [],
            "callback_base_url_is_loopback": false,
        }));
        assert_eq!(empty["enabled"], false);
        assert!(empty["status"].is_null());
        assert!(empty["external_trigger_id"].is_null());
        assert!(empty["delivery_mode"].is_null());
        assert!(empty["token_fingerprint"].is_null());
        assert!(empty["created_at"].is_null());
        assert_eq!(empty["callback_base_url_is_loopback"], false);
    }

    fn trigger_caller_context() -> AgentInvocationContext {
        AgentInvocationContext {
            caller_agent_id: "agent-a".into(),
            source_task_id: None,
            source_turn_id: None,
            source_work_item_id: None,
            source_activation_id: None,
            inherited_authority_class: Some(AuthorityClass::RuntimeInstruction),
        }
    }

    #[tokio::test]
    async fn trigger_agent_scope_prefers_explicit_target() -> anyhow::Result<()> {
        let client = LocalClient::new(test_config())?;
        assert_eq!(
            control_target(&client, Some("agent-b"), Some("agent-a")).await?,
            "agent-b"
        );
        assert_eq!(
            control_target(&client, None, Some("agent-a")).await?,
            "agent-a"
        );
        Ok(())
    }

    #[test]
    fn tailnet_host_is_client_visible_not_listen_socket() {
        let mut config = test_config();
        let advertise = apply_serve_options(
            &mut config,
            ServeOptions {
                reset_serve_options: false,
                desktop_integration_if_unconfigured: false,
                access: Some(ServeAccess::Tailnet),
                host: Some("lab.tailnet.ts.net".into()),
                listen: None,
                port: None,
                advertise: None,
                cloudflare_token_file: None,
                token: None,
                token_file: None,
                web_dist: None,
                desktop_integration: None,
            },
        )
        .unwrap();

        assert_eq!(config.http_addr, "0.0.0.0:7878");
        assert_eq!(advertise.as_deref(), Some("http://lab.tailnet.ts.net:7878"));
        assert_eq!(config.callback_base_url, "http://127.0.0.1:7878");
        assert_eq!(config.control_auth_mode, ControlAuthMode::Required);
    }

    #[test]
    fn lan_port_updates_listen_and_advertise_urls() {
        let mut config = test_config();
        let advertise = apply_serve_options(
            &mut config,
            ServeOptions {
                reset_serve_options: false,
                desktop_integration_if_unconfigured: false,
                access: Some(ServeAccess::Lan),
                host: Some("192.168.1.10".into()),
                listen: None,
                port: Some(8787),
                advertise: None,
                cloudflare_token_file: None,
                token: None,
                token_file: None,
                web_dist: None,
                desktop_integration: None,
            },
        )
        .unwrap();

        assert_eq!(config.http_addr, "192.168.1.10:8787");
        assert_eq!(advertise.as_deref(), Some("http://192.168.1.10:8787"));
        assert_eq!(config.callback_base_url, "http://127.0.0.1:8787");
        assert_eq!(config.control_auth_mode, ControlAuthMode::Required);
    }

    #[test]
    fn daemon_start_accepts_and_forwards_serve_options() {
        let cli = Cli::parse_from([
            "holon",
            "daemon",
            "start",
            "--access",
            "lan",
            "--host",
            "192.168.1.10",
            "--port",
            "8787",
            "--token-file",
            "/tmp/holon.token",
        ]);
        let Commands::Daemon {
            json: _,
            command: DaemonCommands::Start { options, .. },
        } = cli.command
        else {
            panic!("expected daemon start command");
        };

        assert_eq!(options.access, Some(ServeAccess::Lan));
        let serve_launch = serve_args_for_options(&options);
        assert_eq!(
            serve_launch.args,
            vec![
                OsString::from("--access"),
                OsString::from("lan"),
                OsString::from("--host"),
                OsString::from("192.168.1.10"),
                OsString::from("--port"),
                OsString::from("8787"),
                OsString::from("--token-file"),
                OsString::from("/tmp/holon.token"),
            ]
        );
        assert_eq!(serve_launch.control_token_env, None);
    }

    #[tokio::test]
    async fn stale_template_remote_source_startup_sync_candidates_include_official_when_needed() {
        let home = tempfile::tempdir().unwrap();
        let db = RuntimeDb::open_and_migrate(
            home.path().join("runtime.sqlite"),
            home.path().join("runtime.sqlite.lock"),
        )
        .unwrap();
        let config = AgentTemplatesConfigFile::default();

        let candidates = stale_agent_template_remote_source_sync_candidates(config, db)
            .await
            .unwrap();

        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].0, "official");
        assert_eq!(candidates[0].1.url, "https://github.com/holon-run/holon");
    }

    #[tokio::test]
    async fn stale_template_remote_source_startup_sync_candidates_skip_recent_and_disabled_sources()
    {
        let home = tempfile::tempdir().unwrap();
        let db = RuntimeDb::open_and_migrate(
            home.path().join("runtime.sqlite"),
            home.path().join("runtime.sqlite.lock"),
        )
        .unwrap();
        db.connection()
            .unwrap()
            .execute(
                "INSERT INTO agent_template_remote_source_syncs \
                 (source_id, kind, url, requested_ref, enabled, status, last_synced_at, resolved_ref, resolved_revision, catalog_json, diagnostics_json, error, created_at, updated_at) \
                 VALUES (?1, 'github', ?2, 'main', 1, 'synced', ?3, 'main', NULL, '[]', '[]', NULL, ?3, ?3)",
                (
                    "official",
                    "https://github.com/holon-run/holon",
                    chrono::Utc::now().to_rfc3339(),
                ),
            )
            .unwrap();
        let mut config = AgentTemplatesConfigFile::default();
        config.remote_sources.insert(
            "disabled".into(),
            AgentTemplateRemoteSourceConfigFile {
                url: "https://github.com/example/templates".into(),
                git_ref: Some("main".into()),
                enabled: Some(false),
                credential_profile: None,
            },
        );

        let candidates = stale_agent_template_remote_source_sync_candidates(config, db)
            .await
            .unwrap();

        assert!(candidates.is_empty());
    }

    #[test]
    fn stale_template_remote_source_startup_sync_candidates_wait_for_blocking_worker() {
        let home = tempfile::tempdir().unwrap();
        let db = RuntimeDb::open_and_migrate(
            home.path().join("runtime.sqlite"),
            home.path().join("runtime.sqlite.lock"),
        )
        .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        runtime.block_on(async move {
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let worker = tokio::task::spawn_blocking(move || {
                started_tx.send(()).unwrap();
                let _ = release_rx.recv();
            });
            started_rx.await.unwrap();
            let pending = stale_agent_template_remote_source_sync_candidates(
                AgentTemplatesConfigFile::default(),
                db,
            );
            tokio::pin!(pending);
            tokio::select! {
                biased;
                result = &mut pending => panic!("candidate inspection must wait for a blocking worker: {result:?}"),
                _ = std::future::ready(()) => {}
            }
            release_tx.send(()).unwrap();
            worker.await.unwrap();
            let candidates = pending.await.unwrap();
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0].0, "official");
        });
    }

    fn parse_agent_create_request(flags: &[&str]) -> Result<http::CreateAgentRequest> {
        let args = ["holon", "agent", "create", "worker"];
        let cli = Cli::try_parse_from(args.into_iter().chain(flags.iter().copied()))?;
        let Commands::Agent {
            command: Some(AgentCommands::Create { options, .. }),
        } = cli.command
        else {
            panic!("expected agent create command");
        };
        agent_create_request(options)
    }

    #[test]
    fn agent_create_requires_explicit_acp_driver_for_harness_options() {
        for flag in ["--harness-profile", "--acp-role", "--acp-model"] {
            for flags in [
                vec![flag, "value"],
                vec!["--driver", "native", flag, "value"],
            ] {
                let err = parse_agent_create_request(&flags).unwrap_err();
                let usage = err.downcast_ref::<clap::Error>().unwrap();
                assert_eq!(usage.exit_code(), 2);
                assert!(usage.to_string().contains("--driver acp"));
            }
        }
        assert!(parse_agent_create_request(&["--driver", "unknown"]).is_err());
    }

    #[test]
    fn agent_create_preserves_default_and_explicit_driver_selections() {
        let default = parse_agent_create_request(&["--template", "worker-template"]).unwrap();
        assert_eq!(default.template.as_deref(), Some("worker-template"));
        assert!(default.execution_driver.is_none());
        assert!(default.acp_model.is_none());

        for driver in ["native", "acp"] {
            let request = parse_agent_create_request(&["--driver", driver]).unwrap();
            let selection = request.execution_driver.unwrap();
            assert_eq!(selection.kind.as_str(), driver);
            assert!(selection.harness_profile.is_none());
            assert!(selection.role.is_none());
            assert!(request.acp_model.is_none());
        }
    }

    #[test]
    fn agent_model_commands_use_positional_agent_id() {
        let cli = Cli::parse_from(["holon", "agent", "model", "get", "foo"]);
        let Commands::Agent {
            command:
                Some(AgentCommands::Model {
                    command: AgentModelCommands::Get { agent_id },
                }),
        } = cli.command
        else {
            panic!("expected agent model get command");
        };
        assert_eq!(agent_id.as_deref(), Some("foo"));

        let cli = Cli::parse_from(["holon", "agent", "model", "set", "openai/gpt-5.1", "foo"]);
        let Commands::Agent {
            command:
                Some(AgentCommands::Model {
                    command:
                        AgentModelCommands::Set {
                            model, agent_id, ..
                        },
                }),
        } = cli.command
        else {
            panic!("expected agent model set command");
        };
        assert_eq!(model, "openai/gpt-5.1");
        assert_eq!(agent_id.as_deref(), Some("foo"));

        let cli = Cli::parse_from(["holon", "agents", "list"]);
        assert!(matches!(
            cli.command,
            Commands::Agent {
                command: Some(AgentCommands::List { parent: None })
            }
        ));

        let cli = Cli::parse_from(["holon", "agent", "list", "--parent", "self"]);
        assert!(matches!(
            cli.command,
            Commands::Agent {
                command: Some(AgentCommands::List {
                    parent: Some(parent)
                })
            } if parent == "self"
        ));
    }

    pub(super) fn parse_cli(case: &str, prefix: &[&str], options: &[&str]) -> Commands {
        Cli::try_parse_from(prefix.iter().chain(options).copied())
            .unwrap_or_else(|err| panic!("case={case}: {err}"))
            .command
    }

    pub(super) fn assert_cli_rejected(prefix: &[&str], cases: &[(&str, &[&str])]) {
        for (case, options) in cases {
            Cli::try_parse_from(prefix.iter().chain(options.iter()).copied())
                .expect_err(&format!("case={case}: unexpectedly accepted {options:?}"));
        }
    }

    #[test]
    fn task_creation_and_lifecycle_flag_rules() {
        let prefix = &["holon", "task"];
        let parse = |case, args: &[&str]| {
            let Commands::Task { command } = parse_cli(case, prefix, args) else {
                panic!("case={case}: expected task");
            };
            command
        };
        assert!(
            matches!(parse("run", &["run", "status", "--cmd", "echo hi", "--agent", "runner"]),
            TaskCommands::Run { summary, cmd, agent, .. } if summary == "status" && cmd == "echo hi" && agent.as_deref() == Some("runner")),
            "case=run"
        );
        assert!(
            matches!(
                parse("list", &["list", "--limit", "12"]),
                TaskCommands::List {
                    limit: 12,
                    agent: None
                }
            ),
            "case=list"
        );
        assert!(
            matches!(parse("status", &["status", "task-1", "--agent", "runner"]), TaskCommands::Status {task_id, agent} if task_id == "task-1" && agent.as_deref() == Some("runner")),
            "case=status"
        );
        assert!(
            matches!(parse("input", &["input", "task-3", "--text", "hello"]), TaskCommands::Input {task_id, text, agent:None} if task_id == "task-3" && text == "hello"),
            "case=input"
        );
        assert!(
            matches!(parse("stop", &["stop", "task-4"]), TaskCommands::Stop {task_id, agent:None} if task_id == "task-4"),
            "case=stop"
        );
        assert_cli_rejected(
            prefix,
            &[
                ("missing cmd", &["run", "summary"]),
                ("missing run", &["summary", "--cmd", "echo hi"]),
            ],
        );
    }

    #[test]
    fn timer_command_flag_rules() {
        let prefix = &["holon", "timer"];
        let parse = |case, args: &[&str]| parse_cli(case, prefix, args);
        let Commands::Timer {
            command: None,
            legacy,
        } = parse("legacy", &["--after-ms", "100", "--every-ms", "50"])
        else {
            panic!("case=legacy");
        };
        assert_eq!(
            (legacy.after_ms, legacy.every_ms),
            (Some(100), Some(50)),
            "case=legacy"
        );
        let Commands::Timer {
            command: Some(TimerCommands::Create { options }),
            ..
        } = parse(
            "create",
            &["create", "--after-ms", "100", "--agent", "runner"],
        )
        else {
            panic!("case=create");
        };
        assert_eq!(
            (options.after_ms, options.agent.as_deref()),
            (Some(100), Some("runner")),
            "case=create"
        );
        let Commands::Timer {
            command: Some(TimerCommands::Edit {
                timer_id, content, ..
            }),
            ..
        } = parse(
            "edit",
            &[
                "edit",
                "timer-1",
                "--summary",
                "Take notes",
                "--clear-title",
            ],
        )
        else {
            panic!("case=edit");
        };
        assert_eq!(timer_id, "timer-1", "case=edit");
        assert_eq!(
            serde_json::to_value(content.into_patch()).expect("case=edit"),
            serde_json::json!({"instruction":"Take notes", "title":null}),
            "case=edit"
        );
        assert!(
            matches!(
                parse("list", &["list", "--limit", "10"]),
                Commands::Timer {
                    command: Some(TimerCommands::List { limit: 10, .. }),
                    ..
                }
            ),
            "case=list"
        );
        assert!(
            matches!(parse("cancel", &["cancel", "timer-1"]), Commands::Timer {command:Some(TimerCommands::Cancel {timer_id, ..}), ..} if timer_id == "timer-1"),
            "case=cancel"
        );
        let Commands::Timer {
            command:
                Some(TimerCommands::Get {
                    timer_id,
                    agent,
                    output,
                }),
            ..
        } = parse(
            "get",
            &["get", "timer-1", "--agent", "runner", "--output", "json"],
        )
        else {
            panic!("case=get");
        };
        assert_eq!(timer_id, "timer-1", "case=get");
        assert_eq!(agent.as_deref(), Some("runner"), "case=get");
        assert_eq!(output, TimerOutputFormat::Json, "case=get");
        assert!(
            matches!(
                parse("get_defaults", &["get", "timer-1"]),
                Commands::Timer {
                    command: Some(TimerCommands::Get {
                        output: TimerOutputFormat::Auto,
                        ..
                    }),
                    ..
                }
            ),
            "case=get_defaults"
        );
        assert_cli_rejected(
            prefix,
            &[
                ("empty edit", &["edit", "timer-1"]),
                (
                    "set and clear",
                    &[
                        "edit",
                        "timer-1",
                        "--instruction",
                        "Take notes",
                        "--clear-instruction",
                    ],
                ),
                ("legacy and list", &["--after-ms", "100", "list"]),
                ("missing schedule", &["create"]),
                ("zero limit", &["list", "--limit", "0"]),
                (
                    "invalid get output",
                    &["get", "timer-1", "--output", "yaml"],
                ),
            ],
        );
    }

    #[test]
    fn work_item_inspection_commands_parse_with_agent_options() {
        let cli = Cli::parse_from(["holon", "work-item", "list", "--agent", "runner"]);
        let Commands::WorkItem {
            command: WorkItemCommands::List { limit, agent },
        } = cli.command
        else {
            panic!("expected work-item list command");
        };
        assert_eq!(limit, 50);
        assert_eq!(agent.as_deref(), Some("runner"));

        let cli = Cli::parse_from([
            "holon",
            "work-item",
            "list",
            "--limit",
            "10",
            "--agent",
            "runner",
        ]);
        let Commands::WorkItem {
            command: WorkItemCommands::List { limit, agent },
        } = cli.command
        else {
            panic!("expected work-item list command");
        };
        assert_eq!(limit, 10);
        assert_eq!(agent.as_deref(), Some("runner"));

        let cli = Cli::parse_from(["holon", "work-item", "get", "work_123"]);
        let Commands::WorkItem {
            command:
                WorkItemCommands::Get {
                    work_item_id,
                    agent,
                },
        } = cli.command
        else {
            panic!("expected work-item get command");
        };
        assert_eq!(work_item_id, "work_123");
        assert_eq!(agent, None);

        assert!(Cli::try_parse_from(["holon", "work-item", "complete", "work_123"]).is_ok());
        assert!(Cli::try_parse_from([
            "holon",
            "work-item",
            "complete",
            "work_123",
            "--report",
            "completed"
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "holon",
            "work-item",
            "complete",
            "work_123",
            "--report",
            "completed",
            "--report-file",
            "-"
        ])
        .is_err());
    }

    fn parse_runtime_db(case: &str, prefix: &[&str], options: &[&str]) -> RuntimeDbDebugCommands {
        let Commands::Debug {
            command: DebugCommands::RuntimeDb { command },
        } = parse_cli(case, prefix, options)
        else {
            panic!("case={case}: expected debug runtime-db");
        };
        command
    }

    #[test]
    fn debug_runtime_db_agent_relations_flag_rules() {
        let prefix = &["holon", "debug", "runtime-db", "agent-relations"];
        for (case, options, expected) in [
            ("report", &["--json"][..], (false, false, 20, true)),
            (
                "apply",
                &["--apply", "--no-backup", "--diagnostic-sample-limit", "7"],
                (true, true, 7, false),
            ),
        ] {
            let RuntimeDbDebugCommands::AgentRelations {
                apply,
                no_backup,
                diagnostic_sample_limit,
                json,
            } = parse_runtime_db(case, prefix, options)
            else {
                panic!("case={case}: expected agent-relations");
            };
            assert_eq!(
                (apply, no_backup, diagnostic_sample_limit, json),
                expected,
                "case={case}"
            );
        }
        assert_cli_rejected(prefix, &[("no backup without apply", &["--no-backup"])]);
    }

    #[test]
    fn debug_runtime_db_wait_final_brief_publication_flag_rules() {
        let prefix = &[
            "holon",
            "debug",
            "runtime-db",
            "wait-final-brief-publication",
        ];
        for (case, options) in [
            ("report", &["--agent", "agent-a", "--json"][..]),
            (
                "apply",
                &[
                    "--apply",
                    "--plan",
                    "repair.sqlite",
                    "--no-backup",
                    "--diagnostic-sample-limit",
                    "7",
                ],
            ),
            ("resume", &["--plan", "repair.sqlite", "--resume"]),
        ] {
            let RuntimeDbDebugCommands::WaitFinalBriefPublication {
                apply,
                no_backup,
                plan,
                resume,
                agent,
                diagnostic_sample_limit,
                json,
            } = parse_runtime_db(case, prefix, options)
            else {
                panic!("case={case}: expected wait-final-brief-publication");
            };
            assert_eq!(apply, options.contains(&"--apply"), "case={case}");
            assert_eq!(no_backup, options.contains(&"--no-backup"), "case={case}");
            assert_eq!(resume, options.contains(&"--resume"), "case={case}");
            assert_eq!(
                plan,
                (apply || resume).then(|| "repair.sqlite".into()),
                "case={case}"
            );
            assert_eq!(
                agent.as_deref(),
                options.contains(&"--agent").then_some("agent-a"),
                "case={case}"
            );
            assert_eq!(
                diagnostic_sample_limit,
                if apply { 7 } else { 20 },
                "case={case}"
            );
            assert_eq!(json, options.contains(&"--json"), "case={case}");
        }
        assert_cli_rejected(
            prefix,
            &[
                ("no backup without apply", &["--no-backup"]),
                ("apply without plan", &["--apply"]),
                (
                    "apply with agent",
                    &["--apply", "--plan", "repair.sqlite", "--agent", "agent-a"],
                ),
                ("resume without plan", &["--resume"]),
                (
                    "resume with agent",
                    &["--resume", "--plan", "repair.sqlite", "--agent", "agent-a"],
                ),
                (
                    "apply and resume",
                    &["--apply", "--resume", "--plan", "repair.sqlite"],
                ),
            ],
        );
    }

    #[test]
    fn debug_runtime_db_turn_settlement_flag_rules() {
        let prefix = &["holon", "debug", "runtime-db", "turn-settlement"];
        for (case, options, write) in [
            (
                "report",
                &["--agent", "agent-a", "--turn", "turn-a", "--json"][..],
                false,
            ),
            (
                "apply",
                &[
                    "--apply",
                    "--plan",
                    "turn-settlement.json",
                    "--no-backup",
                    "--diagnostic-sample-limit",
                    "7",
                ],
                true,
            ),
        ] {
            let RuntimeDbDebugCommands::TurnSettlement {
                apply,
                no_backup,
                plan,
                agent,
                turn,
                diagnostic_sample_limit,
                json,
            } = parse_runtime_db(case, prefix, options)
            else {
                panic!("case={case}: expected turn-settlement");
            };
            assert_eq!(
                (apply, no_backup, json),
                (write, write, !write),
                "case={case}"
            );
            assert_eq!(
                plan,
                write.then(|| "turn-settlement.json".into()),
                "case={case}"
            );
            assert_eq!(
                agent.as_deref(),
                (!write).then_some("agent-a"),
                "case={case}"
            );
            assert_eq!(turn.as_deref(), (!write).then_some("turn-a"), "case={case}");
            assert_eq!(
                diagnostic_sample_limit,
                if write { 7 } else { 20 },
                "case={case}"
            );
        }
        assert_cli_rejected(
            prefix,
            &[
                ("apply without plan", &["--apply"]),
                ("no backup without apply", &["--no-backup"]),
                (
                    "apply with turn",
                    &[
                        "--apply",
                        "--plan",
                        "turn-settlement.json",
                        "--turn",
                        "turn-a",
                    ],
                ),
                (
                    "apply with agent",
                    &[
                        "--apply",
                        "--plan",
                        "turn-settlement.json",
                        "--agent",
                        "agent-a",
                    ],
                ),
            ],
        );
    }

    #[test]
    fn debug_scheduler_recovery_flag_rules() {
        let prefix = &["holon", "debug", "scheduler-recovery"];
        let message = "message:task-restart:task-1";
        for (case, options, expected_agent, expected_message, expected_result) in [
            (
                "agent",
                &["--agent", "pm", "--json"][..],
                Some("pm"),
                None,
                None,
            ),
            ("all", &["--all-affected", "--json"], None, None, None),
            (
                "message",
                &["--message-id", message],
                None,
                Some(message),
                None,
            ),
            (
                "rearm",
                &[
                    "--agent",
                    "pm",
                    "--apply",
                    "--rearm-task-result",
                    "result-a",
                ],
                Some("pm"),
                None,
                Some("result-a"),
            ),
            ("no backup", &["--apply", "--no-backup"], None, None, None),
        ] {
            let Commands::Debug {
                command:
                    DebugCommands::SchedulerRecovery {
                        agent,
                        message_id,
                        all_affected,
                        json,
                        apply,
                        rearm_task_result,
                        no_backup,
                    },
            } = parse_cli(case, prefix, options)
            else {
                panic!("case={case}: expected scheduler-recovery");
            };
            assert_eq!(agent.as_deref(), expected_agent, "case={case}");
            assert_eq!(message_id.as_deref(), expected_message, "case={case}");
            assert_eq!(rearm_task_result.as_deref(), expected_result, "case={case}");
            assert_eq!(
                all_affected,
                options.contains(&"--all-affected"),
                "case={case}"
            );
            assert_eq!(json, options.contains(&"--json"), "case={case}");
            assert_eq!(apply, options.contains(&"--apply"), "case={case}");
            assert_eq!(no_backup, options.contains(&"--no-backup"), "case={case}");
        }
        assert_cli_rejected(
            prefix,
            &[
                ("all with agent", &["--all-affected", "--agent", "pm"]),
                (
                    "all with message",
                    &["--all-affected", "--message-id", message],
                ),
                (
                    "rearm without apply",
                    &["--agent", "pm", "--rearm-task-result", "result-a"],
                ),
                (
                    "rearm without agent",
                    &["--apply", "--rearm-task-result", "result-a"],
                ),
                ("rearm alone", &["--rearm-task-result", "result-a"]),
                (
                    "rearm with all",
                    &[
                        "--agent",
                        "pm",
                        "--apply",
                        "--all-affected",
                        "--rearm-task-result",
                        "result-a",
                    ],
                ),
                (
                    "rearm with message",
                    &[
                        "--agent",
                        "pm",
                        "--apply",
                        "--message-id",
                        message,
                        "--rearm-task-result",
                        "result-a",
                    ],
                ),
                ("no backup without apply", &["--no-backup"]),
            ],
        );
    }

    #[test]
    fn hidden_offline_scheduler_commands_skip_runtime_model_resolution() {
        for args in [
            vec!["holon", "context"],
            vec!["holon", "commands"],
            vec!["holon", "events", "tail", "--agent", "runner", "--offline"],
            vec!["holon", "debug", "scheduler-recovery"],
            vec![
                "holon",
                "debug",
                "scheduler-recovery-fixture",
                "--objective",
                "terminal before settlement",
            ],
            vec![
                "holon",
                "debug",
                "scheduler-restart-fixture",
                "--checkpoint",
                "ingress_queue_admission",
                "--objective",
                "atomic ingress admission",
            ],
        ] {
            let cli = Cli::parse_from(args);
            assert!(runtime_command_uses_config_inspection(&cli.command));
        }
    }

    #[test]
    fn offline_event_page_reads_runtime_db_in_stable_envelope_shape() {
        let config = test_config();
        let runtime_db =
            RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())
                .unwrap();
        runtime_db
            .audit_events()
            .append(
                Some("runner"),
                &AuditEvent::legacy(
                    "provider_round_completed",
                    serde_json::json!({ "round": 1, "input_tokens": 10 }),
                ),
            )
            .unwrap();
        runtime_db
            .audit_events()
            .append(
                Some("runner"),
                &AuditEvent::legacy("tool_executed", serde_json::json!({ "tool_name": "Read" })),
            )
            .unwrap();

        let page = offline_event_page(
            &config,
            "runner",
            None,
            None,
            1,
            holon::cli::EventPageOrderCli::Asc,
        )
        .unwrap();

        assert_eq!(page.events.len(), 1);
        assert_eq!(page.events[0].event_type, "provider_round_completed");
        assert_eq!(page.events[0].payload["round"], 1);
        assert_eq!(page.newest_seq, Some(page.events[0].event_seq));
        assert_eq!(page.next_after_seq, page.newest_seq);
        assert_eq!(page.next_before_seq, None);
        assert!(page.has_newer);
        assert!(!page.has_older);

        let clamped = offline_event_page(
            &config,
            "runner",
            None,
            None,
            0,
            holon::cli::EventPageOrderCli::Asc,
        )
        .unwrap();
        assert_eq!(clamped.limit, 1);
        assert_eq!(clamped.events.len(), 1);
    }

    #[test]
    fn debug_trace_command_parses_query_modes() {
        let cli = Cli::parse_from(["holon", "debug", "trace", "trace-id", "--json"]);
        let Commands::Debug {
            command:
                DebugCommands::Trace {
                    trace_id,
                    search,
                    json,
                },
        } = cli.command
        else {
            panic!("expected debug trace command");
        };
        assert_eq!(trace_id.as_deref(), Some("trace-id"));
        assert_eq!(search, None);
        assert!(json);

        let cli = Cli::parse_from(["holon", "debug", "trace", "--search", "message-id"]);
        let Commands::Debug {
            command:
                DebugCommands::Trace {
                    trace_id,
                    search,
                    json,
                },
        } = cli.command
        else {
            panic!("expected debug trace search command");
        };
        assert_eq!(trace_id, None);
        assert_eq!(search.as_deref(), Some("message-id"));
        assert!(!json);

        assert!(Cli::try_parse_from([
            "holon",
            "debug",
            "trace",
            "trace-id",
            "--search",
            "message-id",
        ])
        .is_err());
    }

    #[test]
    fn export_scheduler_fixture_writes_replay_harness_shape() {
        let config = test_config();
        let agent_id = "default";
        let host = RuntimeHost::new(config.clone()).unwrap();
        let storage = host.agent_storage(agent_id).unwrap();
        let mut work_item = holon::types::WorkItemRecord::new(
            "default",
            "fixture work",
            holon::types::WorkItemState::Open,
        );
        work_item.id = "work-1".into();
        storage.insert_work_item(&work_item).unwrap();
        let mut agent = holon::types::AgentState::new("default");
        agent.current_work_item_id = Some(work_item.id.clone());
        storage.write_agent_for_fixture(&agent).unwrap();
        work_item.revision = 2;
        storage.update_work_item_expected(&work_item, 1).unwrap();

        let output = tempfile::tempdir().unwrap();
        export_scheduler_fixture(&config, None, output.path()).unwrap();

        let agent_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(output.path().join("agent.json")).unwrap())
                .unwrap();
        let expected_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(output.path().join("expected.json")).unwrap())
                .unwrap();
        assert_eq!(agent_json["current_work_item_id"].as_str(), Some("work-1"));
        assert_eq!(
            expected_json["current_work_item_revision"].as_u64(),
            Some(2)
        );
        assert!(output.path().join("ledger/messages.jsonl").exists());
        assert!(output.path().join("ledger/tools.jsonl").exists());
        assert!(output.path().join("ledger/transcript.jsonl").exists());
    }

    #[test]
    fn daemon_start_passes_inline_token_through_env_not_argv() {
        let options = ServeOptions {
            reset_serve_options: false,
            desktop_integration_if_unconfigured: false,
            access: Some(ServeAccess::Lan),
            host: Some("192.168.1.10".into()),
            listen: None,
            port: None,
            advertise: None,
            cloudflare_token_file: None,
            token: Some("secret-token".into()),
            token_file: None,
            web_dist: None,
            desktop_integration: None,
        };

        let serve_launch = serve_args_for_options(&options);
        assert_eq!(
            serve_launch.control_token_env.as_deref(),
            Some("secret-token")
        );
        let token_flag = OsString::from("--token");
        let token_value = OsString::from("secret-token");
        assert!(!serve_launch
            .args
            .iter()
            .any(|arg| arg == &token_flag || arg == &token_value));
    }

    fn named_tunnel_options() -> ServeOptions {
        parse_serve_options_from_args(
            &[
                "--access",
                "cloudflare",
                "--advertise",
                "https://holon.example.com",
                "--cloudflare-token-file",
                "connector.token",
                "--token",
                "holon-test-secret",
                "--port",
                "8787",
            ]
            .map(OsString::from),
        )
        .unwrap()
    }

    #[test]
    fn cloudflare_requires_holon_auth_even_on_loopback() {
        let mut config = test_config();
        config.control_token = None;
        config.control_auth_mode = ControlAuthMode::Disabled;
        let mut options = named_tunnel_options();
        options.token = None;
        assert!(apply_serve_options(&mut config, options).is_err());
        let url = apply_serve_options(&mut config, named_tunnel_options()).unwrap();
        assert_eq!(url.as_deref(), Some("https://holon.example.com"));
        assert_eq!(config.http_addr, "127.0.0.1:8787");
        assert_eq!(config.control_auth_mode, ControlAuthMode::Required);
    }

    #[test]
    fn cloudflare_rejects_quick_urls_non_loopback_and_incomplete_intent() {
        for url in [
            "http://holon.example.com",
            "https://demo.trycloudflare.com",
            "https://user:secret@holon.example.com",
            "https://holon.example.com/?token=secret",
            "https://holon.example.com/#secret",
            "https://holon.example.com/path",
            "https://127.0.0.1",
            "https://[::1]",
            "https://[2001:db8::1]",
        ] {
            let mut options = named_tunnel_options();
            options.advertise = Some(url.into());
            assert!(
                apply_serve_options(&mut test_config(), options).is_err(),
                "{url}"
            );
        }
        for listen in ["0.0.0.0:8787", "[::]:8787", "127.0.0.1:0"] {
            let mut options = named_tunnel_options();
            options.port = None;
            options.listen = Some(listen.into());
            assert!(
                apply_serve_options(&mut test_config(), options).is_err(),
                "{listen}"
            );
        }
        let mut options = named_tunnel_options();
        options.cloudflare_token_file = None;
        assert!(apply_serve_options(&mut test_config(), options).is_err());
        let mut options = named_tunnel_options();
        options.advertise = None;
        assert!(apply_serve_options(&mut test_config(), options).is_err());
        let mut options = named_tunnel_options();
        options.access = Some(ServeAccess::Tunnel);
        assert!(apply_serve_options(&mut test_config(), options).is_err());
        assert!(
            parse_serve_options_from_args(&["--access", "quick-tunnel"].map(OsString::from))
                .is_err()
        );
    }

    #[test]
    fn cloudflare_profile_roundtrip_restart_and_explicit_access_reset() {
        let empty = || parse_serve_options_from_args(&[]).unwrap();
        let plan = resolve_daemon_serve_plan_with_inputs(
            test_config(),
            named_tunnel_options(),
            None,
            None,
            empty(),
            None,
            false,
        )
        .unwrap();
        let path = plan.profile.cloudflare_token_file.as_ref().unwrap();
        assert!(path.is_absolute());
        assert_eq!(plan.profile.access, ServeProfileAccess::Cloudflare);
        assert!(plan
            .serve_args
            .iter()
            .any(|arg| arg == "--cloudflare-token-file"));
        let json = serde_json::to_string(&plan.profile).unwrap();
        assert!(!json.contains("holon-test-secret"));
        let profile: DaemonServeProfile = serde_json::from_str(&json).unwrap();
        let mut restart = empty();
        restart.token = Some("replacement-secret".into());
        let inherited = resolve_daemon_serve_plan_with_inputs(
            test_config(),
            restart,
            Some(&profile),
            None,
            empty(),
            None,
            false,
        )
        .unwrap();
        assert_eq!(
            inherited.profile.cloudflare_token_file,
            profile.cloudflare_token_file
        );
        assert_eq!(inherited.profile.advertise, profile.advertise);
        assert_eq!(
            inherited.config.control_auth_mode,
            ControlAuthMode::Required
        );
        let mut local = empty();
        local.access = Some(ServeAccess::Local);
        local.token = Some("replacement-secret".into());
        let local = resolve_daemon_serve_plan_with_inputs(
            test_config(),
            local,
            Some(&profile),
            None,
            empty(),
            None,
            false,
        )
        .unwrap();
        assert!(local.profile.cloudflare_token_file.is_none());
        assert!(local.profile.advertise.is_none());
        assert!(!local
            .serve_args
            .iter()
            .any(|arg| arg == "--cloudflare-token-file"));
    }

    #[test]
    fn serve_profile_recorded_token_file_survives_child_token_environment() {
        let home = tempfile::tempdir().unwrap();
        let token_path = home.path().join("control-token");
        fs::write(&token_path, "recorded-file-token").unwrap();
        let config = test_config();
        let metadata = runtime_metadata_with_serve_args(
            &config,
            vec!["--token-file", token_path.to_str().unwrap()],
            true,
        );
        let recorded = resolve_recorded_daemon_serve_plan(&config, &metadata).unwrap();
        assert_eq!(
            recorded.profile.authentication,
            ServeProfileAuthentication::TokenFile { path: token_path }
        );
        assert_eq!(
            recorded.config.control_token.as_deref(),
            Some("recorded-file-token")
        );
    }

    /// PID of a live process that is not this one (#4468).
    ///
    /// Run-file fixtures that must look like a running daemon cannot use
    /// `std::process::id()`: the daemon treats a recorded pid equal to its own
    /// as stale residue. The test process's parent stays alive for the whole
    /// run and is always a different process.
    #[cfg(unix)]
    fn live_foreign_pid() -> u32 {
        let pid = std::os::unix::process::parent_id();
        assert_ne!(pid, std::process::id());
        pid
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn serve_profile_running_legacy_start_compares_effective_options() {
        for recorded_args in [vec![], vec!["--listen", "127.0.0.1:9"], vec!["--port", "9"]] {
            let home = tempfile::tempdir().unwrap();
            let mut config = test_config();
            config.home_dir = home.path().to_path_buf();
            config.data_dir = config.home_dir.clone();
            config.socket_path = config.home_dir.join("run/holon.sock");
            config.http_addr = "127.0.0.1:9".into();
            config.control_token = None;
            let mut metadata = runtime_metadata_with_serve_args(&config, recorded_args, false);
            metadata.pid = live_foreign_pid();
            let initial = resolve_recorded_daemon_serve_plan(&config, &metadata).unwrap();
            metadata.config_fingerprint =
                holon::daemon::config_fingerprint(&initial.config).unwrap();
            let paths = holon::daemon::daemon_paths(&config);
            fs::create_dir_all(config.run_dir()).unwrap();
            fs::write(&paths.metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();
            assert!(!holon::daemon::serve_profile_path(&config).exists());

            let start = |explicit: &[OsString]| {
                let options = parse_serve_options_from_args(explicit).unwrap();
                let input_config = config.clone();
                daemon_launch_with_profile(
                    &config,
                    false,
                    false,
                    None,
                    move |profile, metadata| {
                        resolve_daemon_serve_plan_with_inputs(
                            input_config,
                            options,
                            profile,
                            metadata,
                            parse_serve_options_from_args(&[])?,
                            None,
                            false,
                        )
                    },
                    resolve_recorded_daemon_serve_plan,
                )
            };
            let result = start(&[]).await.unwrap();
            assert!(!result.process_created);
            assert_eq!(result.status.pid, Some(metadata.pid));
            assert_eq!(
                holon::daemon::load_serve_profile(&config).unwrap(),
                Some(initial.profile)
            );
            let result = start(&["--listen".into(), "127.0.0.1:9".into()])
                .await
                .unwrap();
            assert!(!result.process_created);
            assert_eq!(result.status.pid, Some(metadata.pid));
            let accepted = holon::daemon::load_serve_profile(&config).unwrap();
            let error = start(&["--advertise".into(), "http://127.0.0.1:9999".into()])
                .await
                .unwrap_err();
            assert!(error.to_string().contains("different serve options"));
            assert_eq!(
                holon::daemon::load_serve_profile(&config).unwrap(),
                accepted
            );
        }
    }

    fn runtime_metadata_with_serve_args(
        config: &AppConfig,
        args: Vec<&str>,
        control_token_env_configured: bool,
    ) -> holon::daemon::RuntimeServiceMetadata {
        holon::daemon::RuntimeServiceMetadata {
            pid: 123,
            home_dir: config.home_dir.clone(),
            socket_path: config.socket_path.clone(),
            http_addr: config.http_addr.clone(),
            started_at: chrono::Utc::now(),
            log_target: None,
            config_fingerprint: "test-fingerprint".into(),
            product_version: env!("HOLON_VERSION").into(),
            control_protocol_version: holon::daemon::DAEMON_CONTROL_PROTOCOL_VERSION,
            lifecycle_owner: holon::daemon::DaemonLifecycleOwner::Standalone,
            executable_path: std::env::current_exe().unwrap(),
            serve_args: args.into_iter().map(String::from).collect(),
            control_token_env_configured,
        }
    }

    #[test]
    fn daemon_restart_authentication_only_preserves_network_and_desktop_options() {
        let mut config = test_config();
        config.control_token = None;
        let token_file = config.home_dir.join("control.token");
        fs::write(&token_file, "file-secret").unwrap();
        let metadata = runtime_metadata_with_serve_args(
            &config,
            vec![
                "--access",
                "lan",
                "--host",
                "192.168.1.10",
                "--listen",
                "0.0.0.0:8787",
                "--advertise",
                "https://custom.example.test",
                "--desktop-integration=false",
            ],
            false,
        );
        let launch = restart_serve_launch_options(
            &mut config,
            ServeOptions {
                reset_serve_options: false,
                desktop_integration_if_unconfigured: false,
                access: None,
                host: None,
                listen: None,
                port: None,
                advertise: None,
                cloudflare_token_file: None,
                token: None,
                token_file: Some(token_file.clone()),
                web_dist: None,
                desktop_integration: None,
            },
            Some(&metadata),
        )
        .unwrap();

        assert_eq!(config.http_addr, "0.0.0.0:8787");
        assert_eq!(config.callback_base_url, "http://127.0.0.1:8787");
        assert_eq!(config.control_token.as_deref(), Some("file-secret"));
        assert_eq!(
            launch.args,
            vec![
                OsString::from("--access"),
                OsString::from("lan"),
                OsString::from("--host"),
                OsString::from("192.168.1.10"),
                OsString::from("--listen"),
                OsString::from("0.0.0.0:8787"),
                OsString::from("--advertise"),
                OsString::from("https://custom.example.test"),
                OsString::from("--token-file"),
                token_file.into_os_string(),
                OsString::from("--desktop-integration=false"),
            ]
        );
        assert_eq!(launch.control_token_env.as_deref(), Some("file-secret"));
    }

    #[test]
    fn daemon_restart_inherits_recorded_start_options_and_overrides_explicit_flags() {
        let mut config = test_config();
        config.control_token = None;
        let token_file = config.home_dir.join("control.token");
        fs::write(&token_file, "file-secret").unwrap();
        let metadata = runtime_metadata_with_serve_args(
            &config,
            vec![
                "--access",
                "lan",
                "--host",
                "192.168.1.10",
                "--port",
                "8787",
                "--advertise",
                "http://old.example.test:8787",
                "--token-file",
                token_file.to_str().unwrap(),
            ],
            false,
        );

        let launch = restart_serve_launch_options(
            &mut config,
            ServeOptions {
                reset_serve_options: false,
                desktop_integration_if_unconfigured: false,
                access: None,
                host: Some("192.168.1.11".into()),
                listen: None,
                port: None,
                advertise: None,
                cloudflare_token_file: None,
                token: None,
                token_file: None,
                web_dist: None,
                desktop_integration: None,
            },
            Some(&metadata),
        )
        .unwrap();

        assert_eq!(config.http_addr, "192.168.1.11:8787");
        assert_eq!(config.callback_base_url, "http://127.0.0.1:8787");
        assert_eq!(config.control_token.as_deref(), Some("file-secret"));
        assert_eq!(
            launch.args,
            vec![
                OsString::from("--access"),
                OsString::from("lan"),
                OsString::from("--host"),
                OsString::from("192.168.1.11"),
                OsString::from("--port"),
                OsString::from("8787"),
                OsString::from("--advertise"),
                OsString::from("http://192.168.1.11:8787"),
                OsString::from("--token-file"),
                token_file.as_os_str().to_os_string(),
                OsString::from("--desktop-integration=false"),
            ]
        );
        assert_eq!(launch.control_token_env.as_deref(), Some("file-secret"));
        assert!(!launch
            .args
            .iter()
            .any(|arg| arg == "http://old.example.test:8787"));
    }

    #[test]
    fn daemon_restart_explicit_access_clears_inherited_advertise_url() {
        let mut config = test_config();
        config.control_token = None;
        let token_file = config.home_dir.join("control.token");
        fs::write(&token_file, "file-secret").unwrap();
        let old_url = "http://old.example.test:8787";
        let metadata = runtime_metadata_with_serve_args(
            &config,
            vec![
                "--access",
                "lan",
                "--host",
                "192.168.1.10",
                "--port",
                "8787",
                "--advertise",
                old_url,
                "--token-file",
                token_file.to_str().unwrap(),
            ],
            false,
        );
        for access in [ServeAccess::Local, ServeAccess::Tunnel] {
            let case = format!("{access:?}");
            let mut config = config.clone();
            let request = ServeOptions {
                access: Some(access),
                ..parse_serve_options_from_args(&[]).expect(&format!("case={case}"))
            };
            let launch = restart_serve_launch_options(&mut config, request, Some(&metadata))
                .unwrap_or_else(|err| panic!("case={case}: {err}"));
            assert_eq!(config.http_addr, "127.0.0.1:8787", "case={case}");
            assert_ne!(config.callback_base_url, old_url, "case={case}");
            assert_eq!(
                config.control_token.as_deref(),
                Some("file-secret"),
                "case={case}"
            );
            assert!(
                !launch
                    .args
                    .iter()
                    .any(|arg| arg == "--advertise" || arg == old_url),
                "case={case}"
            );
        }
    }

    #[test]
    fn daemon_restart_listen_and_port_override_their_inherited_counterpart() {
        let mut config = test_config();
        let token_file = config.home_dir.join("control.token");
        fs::write(&token_file, "file-secret").unwrap();
        let metadata = runtime_metadata_with_serve_args(
            &config,
            vec![
                "--access",
                "lan",
                "--host",
                "192.168.1.10",
                "--port",
                "8787",
                "--token-file",
                token_file.to_str().unwrap(),
            ],
            false,
        );

        let launch = restart_serve_launch_options(
            &mut config,
            ServeOptions {
                reset_serve_options: false,
                desktop_integration_if_unconfigured: false,
                access: None,
                host: None,
                listen: Some("0.0.0.0:8989".into()),
                port: None,
                advertise: None,
                cloudflare_token_file: None,
                token: None,
                token_file: None,
                web_dist: None,
                desktop_integration: None,
            },
            Some(&metadata),
        )
        .unwrap();

        assert_eq!(config.http_addr, "0.0.0.0:8989");
        assert!(launch.args.iter().any(|arg| arg == "--listen"));
        assert!(launch.args.iter().any(|arg| arg == "0.0.0.0:8989"));
        assert!(!launch.args.iter().any(|arg| arg == "--port"));

        let metadata = runtime_metadata_with_serve_args(
            &config,
            vec![
                "--access",
                "lan",
                "--host",
                "192.168.1.10",
                "--listen",
                "0.0.0.0:7878",
                "--token-file",
                token_file.to_str().unwrap(),
            ],
            false,
        );

        let launch = restart_serve_launch_options(
            &mut config,
            ServeOptions {
                reset_serve_options: false,
                desktop_integration_if_unconfigured: false,
                access: None,
                host: None,
                listen: None,
                port: Some(8989),
                advertise: None,
                cloudflare_token_file: None,
                token: None,
                token_file: None,
                web_dist: None,
                desktop_integration: None,
            },
            Some(&metadata),
        )
        .unwrap();

        assert_eq!(config.http_addr, "192.168.1.10:8989");
        assert!(launch.args.iter().any(|arg| arg == "--port"));
        assert!(launch.args.iter().any(|arg| arg == "8989"));
        assert!(!launch.args.iter().any(|arg| arg == "--listen"));
    }

    #[test]
    fn daemon_restart_inline_token_overrides_inherited_token_file_without_argv_secret() {
        let mut config = test_config();
        config.control_token = None;
        let token_file = config.home_dir.join("control.token");
        fs::write(&token_file, "file-secret").unwrap();
        let metadata = runtime_metadata_with_serve_args(
            &config,
            vec![
                "--access",
                "lan",
                "--host",
                "192.168.1.10",
                "--token-file",
                token_file.to_str().unwrap(),
            ],
            false,
        );

        let launch = restart_serve_launch_options(
            &mut config,
            ServeOptions {
                reset_serve_options: false,
                desktop_integration_if_unconfigured: false,
                access: None,
                host: None,
                listen: None,
                port: None,
                advertise: None,
                cloudflare_token_file: None,
                token: Some("restart-secret".into()),
                token_file: None,
                web_dist: None,
                desktop_integration: None,
            },
            Some(&metadata),
        )
        .unwrap();

        assert_eq!(config.control_token.as_deref(), Some("restart-secret"));
        assert_eq!(launch.control_token_env.as_deref(), Some("restart-secret"));
        assert!(!launch
            .args
            .iter()
            .any(|arg| arg == "--token-file" || arg == token_file.as_os_str()));
        assert!(!launch.args.iter().any(|arg| arg == "restart-secret"));
    }

    #[test]
    fn daemon_restart_requires_new_token_when_previous_inline_token_was_not_persisted() {
        let mut config = test_config();
        config.control_token = None;
        let metadata = runtime_metadata_with_serve_args(&config, vec!["--access", "local"], true);

        let error = restart_serve_launch_options(
            &mut config,
            ServeOptions {
                reset_serve_options: false,
                desktop_integration_if_unconfigured: false,
                access: None,
                host: None,
                listen: None,
                port: None,
                advertise: None,
                cloudflare_token_file: None,
                token: None,
                token_file: None,
                web_dist: None,
                desktop_integration: None,
            },
            Some(&metadata),
        )
        .unwrap_err();

        assert!(error
            .to_string()
            .contains("saved daemon authentication requires"));
    }

    #[test]
    fn skills_install_only_absolutizes_existing_directories() {
        use holon::types::{SkillInstallKind, SkillInstallMode};
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("skills/demo");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "# Demo").unwrap();
        fs::write(dir.path().join("ghx"), "not a skill directory").unwrap();
        for (case, input, copy, expected) in [
            (
                "directory",
                "skills/demo",
                false,
                SkillInstallKind::Local {
                    path: skill_dir,
                    mode: SkillInstallMode::Linked,
                },
            ),
            (
                "unresolved",
                "missing",
                true,
                SkillInstallKind::Named {
                    name: "missing".into(),
                    mode: SkillInstallMode::Copied,
                },
            ),
            (
                "file",
                "ghx",
                false,
                SkillInstallKind::Named {
                    name: "ghx".into(),
                    mode: SkillInstallMode::Linked,
                },
            ),
        ] {
            let kind = build_skill_install_kind_from_cwd(input, copy, dir.path())
                .unwrap_or_else(|err| panic!("case={case}: {err}"));
            assert_eq!(kind, expected, "case={case}");
        }
    }

    #[test]
    fn template_detail_path_encodes_the_catalog_id_as_one_segment() {
        assert_eq!(
            template_detail_path("user_global:code-reviewer").unwrap(),
            "/templates/catalog/user_global:code-reviewer"
        );
        assert_eq!(
            template_detail_path("remote:official/worker").unwrap(),
            "/templates/catalog/remote:official%2Fworker"
        );
        assert_eq!(
            template_detail_path("weird id?").unwrap(),
            "/templates/catalog/weird%20id%3F"
        );
    }

    #[test]
    fn unspecified_listen_accepts_explicit_advertise_url() {
        let mut config = test_config();
        let advertise = apply_serve_options(
            &mut config,
            ServeOptions {
                reset_serve_options: false,
                desktop_integration_if_unconfigured: false,
                access: Some(ServeAccess::Lan),
                host: None,
                listen: Some("0.0.0.0:7878".into()),
                port: None,
                advertise: Some("http://lab.example.test:7878".into()),
                cloudflare_token_file: None,
                token: None,
                token_file: None,
                web_dist: None,
                desktop_integration: None,
            },
        )
        .unwrap();

        assert_eq!(config.http_addr, "0.0.0.0:7878");
        assert_eq!(advertise.as_deref(), Some("http://lab.example.test:7878"));
        assert_eq!(config.callback_base_url, "http://127.0.0.1:7878");
        assert_eq!(config.control_auth_mode, ControlAuthMode::Required);
    }

    #[test]
    fn callback_base_url_is_normalized_when_validated() {
        let mut config = test_config();
        config.callback_base_url = "http://lab.example.test:7878/#fragment".into();

        let advertise = apply_serve_options(
            &mut config,
            ServeOptions {
                reset_serve_options: false,
                desktop_integration_if_unconfigured: false,
                access: Some(ServeAccess::Local),
                host: None,
                listen: None,
                port: None,
                advertise: None,
                cloudflare_token_file: None,
                token: None,
                token_file: None,
                web_dist: None,
                desktop_integration: None,
            },
        )
        .unwrap();

        assert_eq!(advertise, None);
        // Without HOLON_CALLBACK_BASE_URL, callback_base_url is always derived
        // from the listen port as localhost, ignoring any prior value.
        assert_eq!(config.callback_base_url, "http://127.0.0.1:7878");
    }

    #[test]
    fn latency_diagnostics_groups_turn_phase_events() {
        let at = |secs: i64| {
            chrono::DateTime::parse_from_rfc3339(&format!("2026-05-07T00:00:{secs:02}Z"))
                .unwrap()
                .with_timezone(&chrono::Utc)
        };
        let event = |kind: &str, created_at, data| AuditEvent {
            id: holon::ids::audit_event_id(),
            event_seq: 0,
            event_log_epoch: String::new(),
            created_at,
            kind: kind.into(),
            contract_version: holon::runtime_event::LEGACY_RUNTIME_EVENT_CONTRACT_VERSION,
            payload_schema: holon::runtime_event::LEGACY_PAYLOAD_SCHEMA.into(),
            payload_schema_version: 1,
            data,
        };
        let events = vec![
            event(
                "message_admitted",
                at(0),
                serde_json::json!({ "message_id": "msg-1" }),
            ),
            event(
                "message_processing_started",
                at(2),
                serde_json::json!({ "id": "msg-1" }),
            ),
            event(
                "turn_started",
                at(2),
                serde_json::json!({
                    "turn_index": 42,
                    "message_id": "msg-1",
                    "run_id": "run-1",
                }),
            ),
            event(
                "turn_context_built",
                at(3),
                serde_json::json!({ "turn_index": 42, "duration_ms": 100 }),
            ),
            event(
                "provider_round_completed",
                at(4),
                serde_json::json!({
                    "turn_index": 42,
                    "round": 1,
                    "context_build_ms": 20,
                    "provider_round_ms": 300,
                    "input_tokens": 10,
                    "output_tokens": 5,
                    "provider_attempt_timeline": {
                        "winning_model_ref": "anthropic/claude-sonnet-4-6",
                        "attempts": [{
                            "provider": "anthropic",
                            "model_ref": "anthropic/claude-sonnet-4-6",
                            "outcome": "succeeded"
                        }]
                    }
                }),
            ),
            event(
                "tool_executed",
                at(5),
                serde_json::json!({
                    "turn_index": 42,
                    "tool_name": "ExecCommand",
                    "duration_ms": 400,
                    "summary": "ok"
                }),
            ),
            event(
                "turn_terminal",
                at(6),
                serde_json::json!({
                    "turn_index": 42,
                    "kind": "completed",
                    "duration_ms": 1000
                }),
            ),
        ];

        let diagnostics = build_latency_diagnostics(&events, 10);

        assert_eq!(diagnostics.len(), 1);
        let turn = &diagnostics[0];
        assert_eq!(turn.turn_index, 42);
        assert_eq!(turn.queue_wait_ms, Some(2000));
        assert_eq!(turn.context_build_ms, 120);
        assert_eq!(turn.provider_context_build_ms, 20);
        assert_eq!(turn.provider_round_ms, 300);
        assert_eq!(turn.tool_execution_ms, 400);
        assert_eq!(turn.total_ms, Some(1000));
        assert_eq!(turn.runtime_cleanup_ms(), Some(280));
        assert_eq!(
            turn.provider_rounds[0].provider.as_deref(),
            Some("anthropic")
        );
        assert_eq!(
            turn.provider_rounds[0].model_ref.as_deref(),
            Some("anthropic/claude-sonnet-4-6")
        );
    }
}

async fn handle_events_command(config: &AppConfig, command: EventsCommands) -> Result<()> {
    match command {
        EventsCommands::Tail {
            before_seq,
            after_seq,
            limit,
            order,
            agent,
            offline,
        } => {
            if offline {
                let agent = agent.ok_or_else(|| {
                    anyhow!(
                        "--offline requires an explicit --agent when no configured default is available"
                    )
                })?;
                return print_json(&serde_json::to_value(offline_event_page(
                    config, &agent, before_seq, after_seq, limit, order,
                )?)?);
            }
            let client = LocalClient::new(config.clone())?;
            let agent = resolve_agent_id(&client, agent).await?;
            let page = client
                .agent_events_page(
                    &agent,
                    holon::client::EventPageRequest {
                        before_seq,
                        after_seq,
                        limit: Some(limit),
                        order: Some(order.to_string()),
                    },
                )
                .await?;
            print_json(&serde_json::to_value(page)?)
        }
        EventsCommands::Stream {
            after_seq,
            limit,
            max_events,
            agent,
        } => {
            let client = LocalClient::new(config.clone())?;
            let agent = resolve_agent_id(&client, agent).await?;
            let mut stream = client
                .stream_agent_events(
                    &agent,
                    holon::client::EventStreamRequest { after_seq, limit },
                )
                .await?;
            let mut seen = 0usize;
            loop {
                let event = stream.next_event().await?;
                println!("{}", serde_json::to_string(&event.data)?);
                seen += 1;
                if max_events.is_some_and(|max| seen >= max) {
                    return Ok(());
                }
            }
        }
    }
}

fn offline_event_page(
    config: &AppConfig,
    agent_id: &str,
    before_seq: Option<u64>,
    after_seq: Option<u64>,
    limit: usize,
    order: holon::cli::EventPageOrderCli,
) -> Result<holon::client::EventPageResponse> {
    let limit = limit.clamp(1, holon::http::MAX_EVENT_STREAM_WINDOW);
    let runtime_db =
        RuntimeDb::open_for_cli(config.runtime_db_path(), config.runtime_db_lock_path())?;
    let descending = matches!(order, holon::cli::EventPageOrderCli::Desc);
    let mut events = runtime_db.audit_events().range(
        Some(agent_id),
        before_seq,
        after_seq,
        descending,
        limit.saturating_add(1),
    )?;
    let has_more = events.len() > limit;
    if has_more {
        events.truncate(limit);
    }
    let oldest_seq = events.iter().map(|event| event.event_seq).min();
    let newest_seq = events.iter().map(|event| event.event_seq).max();
    let event_log_epoch = runtime_db.event_log_epoch()?;
    let envelopes = events
        .into_iter()
        .map(|event| {
            let legacy = holon::runtime_event::is_legacy_event_shape(
                &event.payload_schema,
                event.contract_version,
            );
            holon::client::StreamEventEnvelope {
                projection_effect: None,
                id: event.id,
                event_seq: event.event_seq,
                event_log_epoch: Some(if event.event_log_epoch.is_empty() {
                    event_log_epoch.clone()
                } else {
                    event.event_log_epoch
                }),
                ts: event.created_at,
                agent_id: agent_id.to_string(),
                event_type: event.kind,
                payload_schema: (!legacy).then(|| event.payload_schema.clone()),
                payload_schema_version: (!legacy).then_some(event.payload_schema_version),
                payload: event.data,
            }
        })
        .collect();
    Ok(holon::client::EventPageResponse {
        events: envelopes,
        event_log_epoch,
        contract_version: holon::runtime_event::RUNTIME_EVENT_CONTRACT_VERSION,
        oldest_seq,
        newest_seq,
        next_before_seq: if descending && has_more {
            oldest_seq
        } else {
            None
        },
        next_after_seq: if !descending && has_more {
            newest_seq
        } else {
            None
        },
        cursor_seq: runtime_db.audit_events().latest_event_seq(Some(agent_id))?,
        has_older: descending && has_more,
        has_newer: !descending && has_more,
        order: order.to_string(),
        limit,
    })
}

async fn handle_debug_command(config: AppConfig, command: DebugCommands) -> Result<()> {
    match command {
        DebugCommands::Prompt {
            text,
            agent,
            authority_class,
            manifest,
            budget,
        } => dump_prompt(config, text, agent, authority_class, manifest, budget).await,
        DebugCommands::Latency {
            agent,
            limit,
            events_limit,
        } => print_latency_diagnostics(&config, agent, limit, events_limit),
        DebugCommands::Performance { json } => print_performance_diagnostics(&config, json).await,
        DebugCommands::Trace {
            trace_id,
            search,
            json,
        } => print_trace_diagnostics(&config, trace_id, search, json).await,
        DebugCommands::RuntimeDb { command } => handle_runtime_db_debug_command(&config, command),
        DebugCommands::SchedulerFixture { agent, output } => {
            export_scheduler_fixture(&config, agent, &output)
        }
        DebugCommands::SchedulerRecovery {
            agent,
            message_id,
            all_affected,
            json,
            apply,
            rearm_task_result,
            no_backup,
        } => print_scheduler_recovery_report(
            &config,
            agent,
            message_id,
            all_affected,
            json,
            apply,
            rearm_task_result,
            no_backup,
        ),
        DebugCommands::SchedulerRecoveryFixture {
            agent,
            objective,
            json,
        } => seed_scheduler_recovery_fixture(&config, agent, objective, json).await,
        DebugCommands::SchedulerRestartFixture {
            agent,
            checkpoint,
            stage,
            objective,
            json,
        } => {
            seed_scheduler_restart_fixture(&config, agent, checkpoint, stage, objective, json).await
        }
    }
}

async fn seed_scheduler_recovery_fixture(
    config: &AppConfig,
    agent: Option<String>,
    objective: String,
    json: bool,
) -> Result<()> {
    holon::runtime::require_scheduler_acceptance_fixtures_enabled()?;
    let _maintenance_lock = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())
        .context("scheduler recovery fixture requires holon serve to be stopped")?;
    let agent_id = agent.unwrap_or_else(|| config.default_agent_id.clone());
    let fixture = seed_scheduler_terminal_recovery_fixture(config, &agent_id, objective).await?;
    if json {
        print_json(&serde_json::to_value(fixture)?)
    } else {
        println!("{}", serde_json::to_string_pretty(&fixture)?);
        Ok(())
    }
}

async fn seed_scheduler_restart_fixture(
    config: &AppConfig,
    agent: Option<String>,
    checkpoint: String,
    stage: String,
    objective: String,
    json: bool,
) -> Result<()> {
    holon::runtime::require_scheduler_acceptance_fixtures_enabled()?;
    let _maintenance_lock = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())
        .context("scheduler restart fixture requires holon serve to be stopped")?;
    let agent_id = agent.unwrap_or_else(|| config.default_agent_id.clone());
    let fixture = holon::runtime::seed_scheduler_restart_fixture(
        config,
        &agent_id,
        &checkpoint,
        &stage,
        objective,
    )
    .await?;
    if json {
        print_json(&fixture)
    } else {
        println!("{}", serde_json::to_string_pretty(&fixture)?);
        Ok(())
    }
}

fn print_scheduler_recovery_report(
    config: &AppConfig,
    agent: Option<String>,
    message_id: Option<String>,
    all_affected: bool,
    json: bool,
    apply: bool,
    rearm_task_result: Option<String>,
    no_backup: bool,
) -> Result<()> {
    let caller = control_caller()?;
    let runtime_db = RuntimeDb::open_for_scheduler_recovery(
        config.runtime_db_path(),
        config.runtime_db_lock_path(),
    )?;
    let _maintenance_lock = apply
        .then(|| RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path()))
        .transpose()
        .context("scheduler recovery apply requires holon serve to be stopped")?;
    let maintenance = _maintenance_lock
        .as_ref()
        .map(|lease| {
            holon::runtime_db::OfflineInputMaintenance::for_database(
                &runtime_db,
                lease,
                &config.runtime_db_maintenance_lock_path(),
            )
        })
        .transpose()?;
    if all_affected {
        tracing::debug!(?caller, all_affected = true, apply, "scheduler recovery");
        return print_all_scheduler_recovery_reports(
            config,
            &runtime_db,
            json,
            apply,
            no_backup,
            maintenance.as_ref(),
        );
    }
    let agent_id = agent
        .or_else(|| caller.clone())
        .unwrap_or_else(|| config.default_agent_id.clone());
    tracing::debug!(
        ?caller,
        target_agent = %agent_id,
        apply,
        rearm_task_result = rearm_task_result.as_deref(),
        "scheduler recovery"
    );
    let storage = AppStorage::new_for_agent(
        config.agent_root_dir().join(&agent_id),
        agent_id.clone(),
        runtime_db.clone(),
    )?;
    let mut report = holon::runtime::scheduler_recovery_report(&storage, &runtime_db, &agent_id)?;
    filter_scheduler_recovery_report(&mut report, message_id.as_deref(), true)?;
    let mut apply_result = None;
    if apply {
        let backup_policy = if no_backup {
            holon::runtime::SchedulerRecoveryBackupPolicy::SkipApproved
        } else {
            holon::runtime::SchedulerRecoveryBackupPolicy::Required
        };
        let applied = if let Some(identity) = rearm_task_result.as_deref() {
            holon::runtime::rearm_scheduler_task_result_recovery_with_caller(
                &runtime_db,
                &agent_id,
                identity,
                backup_policy,
                caller.as_deref(),
            )?
        } else {
            holon::runtime::apply_scheduler_recovery_plan_with_maintenance(
                &storage,
                &runtime_db,
                &agent_id,
                &report,
                backup_policy,
                maintenance
                    .as_ref()
                    .context("scheduler recovery maintenance capability missing")?,
            )?
        };
        apply_result = Some((applied, backup_policy));
        report = holon::runtime::scheduler_recovery_report(&storage, &runtime_db, &agent_id)?;
        filter_scheduler_recovery_report(&mut report, message_id.as_deref(), false)?;
    }
    if json {
        return print_json(&serde_json::json!({
            "report": report,
            "apply": apply_result.map(|((changed, backup_path), backup_policy)| serde_json::json!({
                "changed": changed,
                "backup_path": backup_path,
                "backup_policy": backup_policy,
                "backup_created": backup_path.is_some(),
            })),
        }));
    }
    println!(
        "Scheduler recovery candidates for {} (execution partition initialized: {})",
        report.agent_id, report.execution_partition_initialized
    );
    if let Some(((changed, backup_path), backup_policy)) = apply_result {
        println!(
            "- applied recovery changes={} backup_policy={} backup={}",
            changed,
            serde_json::to_value(backup_policy)?
                .as_str()
                .unwrap_or("unknown"),
            backup_path
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "not-created".into())
        );
    }
    for candidate in report.candidates {
        println!(
            "- {}: eligible={} reason={} target={:?}",
            candidate.message_id,
            candidate.eligible,
            candidate.reason,
            candidate.target_queue_status
        );
    }
    for candidate in report.task_result_claim_recoveries {
        println!(
            "- task_result_claim:{} attempt={} work_item={} health={:?} lane_blocked={} age_seconds={} eligible={} decision={} generation={} reason={} target={:?}",
            candidate.message_id,
            candidate.activation_id,
            candidate.work_item_id,
            candidate.health,
            candidate.lane_blocked,
            candidate.claim_age_seconds,
            candidate.eligible,
            candidate.recovery_decision,
            candidate.recovery_generation,
            candidate.reason,
            candidate
                .proposed_queue_entry
                .as_ref()
                .map(|entry| &entry.status),
        );
    }
    for result in report.pending_task_results {
        println!(
            "- pending_task_result:{} identity={} task={} owner={:?} state={} deferred={:?} next_recheck={:?} epoch={} attempts={}/{} paused_at={:?} root={:?}",
            result.message_id,
            result.result_identity,
            result.task_id,
            result.owner,
            result.state,
            result.deferred_reason,
            result.next_recheck_at,
            result.recovery_epoch,
            result.recovery_attempts,
            result.recovery_attempt_limit,
            result.recovery_paused_at,
            result.last_recovery_root_attempt_id,
        );
    }
    if report.pending_task_results_truncated {
        println!("- pending_task_results: truncated at 128 records");
    }
    for candidate in report.continuation_reconciliations {
        println!(
            "- continuation:{} parent={} stale_target={:?} active_target={} eligible={} reason={}",
            candidate.continuation_id,
            candidate.work_item_id,
            candidate.stale_active_work_item_id,
            candidate.active_work_item_id,
            candidate.eligible,
            candidate.reason,
        );
    }
    Ok(())
}

fn print_all_scheduler_recovery_reports(
    config: &AppConfig,
    runtime_db: &RuntimeDb,
    json: bool,
    apply: bool,
    no_backup: bool,
    maintenance: Option<&holon::runtime_db::OfflineInputMaintenance<'_>>,
) -> Result<()> {
    let before = runtime_db.retired_scheduler_cleanup_inventory()?;
    let agent_ids = before.affected_agents();
    let mut storages = Vec::with_capacity(agent_ids.len());
    let mut reports = Vec::with_capacity(agent_ids.len());
    let mut report_errors = Vec::new();
    for agent_id in &agent_ids {
        let storage = AppStorage::new_for_agent(
            config.agent_root_dir().join(agent_id),
            agent_id.clone(),
            runtime_db.clone(),
        )?;
        match holon::runtime::scheduler_recovery_report(&storage, runtime_db, agent_id) {
            Ok(report) => reports.push(Some(report)),
            Err(error) => {
                report_errors.push(serde_json::json!({
                    "agent_id": agent_id,
                    "error": format!("{error:#}"),
                }));
                reports.push(None);
            }
        }
        storages.push(storage);
    }

    let mut changed = 0;
    let mut backup_path = None;
    let mut fallback_results = Vec::new();
    if apply && !before.is_fixed_point() {
        if !no_backup {
            backup_path = Some(runtime_db.create_scheduler_recovery_backup()?);
        }
        for ((storage, report), agent_id) in storages.iter().zip(&reports).zip(&agent_ids) {
            let Some(report) = report else {
                continue;
            };
            changed += holon::runtime::apply_scheduler_recovery_plan_with_maintenance(
                storage,
                runtime_db,
                agent_id,
                report,
                holon::runtime::SchedulerRecoveryBackupPolicy::SkipApproved,
                maintenance.context("scheduler recovery maintenance capability missing")?,
            )?
            .0;
        }
        let after_exact = runtime_db.retired_scheduler_cleanup_inventory()?;
        for result in runtime_db.apply_retired_scheduler_cleanup_fallbacks_with_maintenance(
            &after_exact.affected_agents(),
            maintenance.context("scheduler fallback maintenance capability missing")?,
        )? {
            changed += result.actions.len();
            fallback_results.push(result);
        }
    }

    let after = runtime_db.retired_scheduler_cleanup_inventory()?;
    if json {
        print_json(&serde_json::json!({
            "before": before,
            "reports": reports,
            "report_errors": report_errors,
            "apply": apply.then(|| serde_json::json!({
                "changed": changed,
                "backup_path": backup_path,
                "backup_policy": if no_backup { "skip_approved" } else { "required" },
                "backup_created": backup_path.is_some(),
                "fallback_results": fallback_results,
            })),
            "after": after,
        }))?;
    } else {
        println!(
            "Scheduler recovery affected agents={} blockers={}",
            agent_ids.join(","),
            before.blockers.len()
        );
        for (agent_id, report) in agent_ids.iter().zip(&reports) {
            if let Some(report) = report {
                println!(
                    "- {}: candidates={} task_result_claims={} continuations={}",
                    report.agent_id,
                    report.candidates.len(),
                    report.task_result_claim_recoveries.len(),
                    report.continuation_reconciliations.len(),
                );
            } else {
                println!(
                    "- {agent_id}: exact recovery report unavailable; typed fallback required"
                );
            }
        }
        if apply {
            println!(
                "- applied recovery changes={} fallbacks={} backup={}",
                changed,
                fallback_results.len(),
                backup_path
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "not-created".into())
            );
        }
        println!("- remaining blockers={}", after.blockers.len());
    }
    if apply && !after.is_fixed_point() {
        return Err(anyhow!(
            "scheduler recovery did not reach the retired scheduler cleanup fixed point: \
             remaining_blockers={} affected_agents={}",
            after.blockers.len(),
            after.affected_agents().join(",")
        ));
    }
    Ok(())
}

fn filter_scheduler_recovery_report(
    report: &mut holon::runtime::SchedulerRecoveryReport,
    message_id: Option<&str>,
    require_match: bool,
) -> Result<()> {
    let Some(message_id) = message_id else {
        return Ok(());
    };
    let matching = report
        .task_result_claim_recoveries
        .iter()
        .filter(|candidate| candidate.message_id == message_id)
        .count();
    if matching > 1 || (require_match && matching != 1) {
        return Err(anyhow!(
            "scheduler recovery selector `{message_id}` matched {matching} TaskResult claim candidates; expected exactly one"
        ));
    }
    report.candidates.clear();
    report.continuation_reconciliations.clear();
    report
        .task_result_claim_recoveries
        .retain(|candidate| candidate.message_id == message_id);
    Ok(())
}

async fn handle_models_dev_command(command: ModelsDevCommands) -> Result<()> {
    use holon::model_catalog::models_dev::{
        audit_mappings, generate_artifact, parse_snapshot, MappingAuditReport, ProviderMapping,
    };
    use sha2::Digest;

    // Canonical checked-in supplement consumed by the runtime include_str! and CI;
    // refresh never derives a supplement path from --output-dir.
    const CANONICAL_SUPPLEMENT_PATH: &str =
        "crates/holon-model-catalog/data/supplemental_catalog.json";

    match command {
        ModelsDevCommands::Refresh {
            url,
            output_dir,
            supplement_path,
        } => {
            let supplement_path = match supplement_path {
                Some(path) => path,
                None => {
                    let canonical = std::path::PathBuf::from(CANONICAL_SUPPLEMENT_PATH);
                    if !canonical.is_file() {
                        anyhow::bail!(
                            "canonical supplement catalog not found at {}; pass \
                             --supplement-path explicitly to target a supplement file",
                            canonical.display()
                        );
                    }
                    canonical
                }
            };
            println!("Fetching models.dev snapshot from {url} …");
            let response = reqwest::get(&url)
                .await
                .map_err(|e| anyhow!("failed to fetch models.dev snapshot: {e}"))?;
            if !response.status().is_success() {
                anyhow::bail!("models.dev fetch returned status {}", response.status());
            }
            let raw_json = response
                .text()
                .await
                .map_err(|e| anyhow!("failed to read models.dev response: {e}"))?;
            let fetched_at = chrono::Utc::now().to_rfc3339();
            let sha = sha2::Sha256::digest(raw_json.as_bytes());
            let upstream_revision = sha.iter().map(|b| format!("{b:02x}")).collect::<String>();

            std::fs::create_dir_all(&output_dir)
                .map_err(|e| anyhow!("failed to create output dir: {e}"))?;
            let snapshot_path = output_dir.join("snapshot.json");
            std::fs::write(&snapshot_path, &raw_json)
                .map_err(|e| anyhow!("failed to write snapshot: {e}"))?;

            let generated = generate_artifact(
                &raw_json,
                &upstream_revision,
                &fetched_at,
                env!("HOLON_VERSION"),
            )
            .map_err(|e| anyhow!("artifact generation failed: {e}"))?;

            let artifact_path = output_dir.join("artifact.json");
            let artifact_json = generated
                .artifact
                .to_json()
                .map_err(|e| anyhow!("failed to serialize artifact: {e}"))?;
            std::fs::write(&artifact_path, format!("{artifact_json}\n"))
                .map_err(|e| anyhow!("failed to write artifact: {e}"))?;

            let parsed_snapshot =
                parse_snapshot(&raw_json).map_err(|e| anyhow!("parse error: {e}"))?;
            let report = audit_mappings(&parsed_snapshot, &ProviderMapping::default_mappings());

            // Draft the supplemental catalog for allowlisted providers.
            let previous_supplement = match std::fs::read_to_string(&supplement_path) {
                Ok(raw) => Some(
                    holon::model_catalog::models_dev::ModelsDevSupplement::parse(&raw)
                        .map_err(|e| anyhow!("previous supplement invalid: {e}"))?,
                ),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(err) => {
                    return Err(anyhow!("failed to read previous supplement: {err}"));
                }
            };
            let legacy = holon::model_catalog::legacy_builtin_catalog()
                .map_err(|e| anyhow!("built-in catalog invalid: {e}"))?;
            let cutoff = (chrono::Utc::now().date_naive()
                - chrono::Duration::days(holon::model_catalog::models_dev::RECENCY_WINDOW_DAYS))
            .format("%Y-%m-%d")
            .to_string();
            let update = holon::model_catalog::models_dev::supplement::generate(
                &parsed_snapshot,
                previous_supplement.as_ref(),
                &legacy,
                &cutoff,
                &upstream_revision,
                env!("HOLON_VERSION"),
            )
            .map_err(|e| anyhow!("supplement generation failed: {e}"))?;
            let supplement_json = update
                .supplement
                .to_json()
                .map_err(|e| anyhow!("failed to serialize supplement: {e}"))?;
            std::fs::write(&supplement_path, format!("{supplement_json}\n"))
                .map_err(|e| anyhow!("failed to write supplement: {e}"))?;
            let mut summary = holon::model_catalog::models_dev::render_summary_markdown(&update);
            let mut refreshed_catalog = legacy.clone();
            update
                .supplement
                .apply_to(&mut refreshed_catalog)
                .map_err(anyhow::Error::msg)?;
            let mut coverage = holon::model_catalog::models_dev::coverage::generate_coverage(
                &parsed_snapshot,
                &refreshed_catalog,
                &holon::model_catalog::models_dev::coverage::endpoint_associations()
                    .map_err(anyhow::Error::msg)?,
            )
            .map_err(anyhow::Error::msg)?;
            let review_path = output_dir.join("metadata-review.json");
            match std::fs::read_to_string(&review_path) {
                Ok(raw) => {
                    let reviewed = serde_json::from_str::<
                        holon::model_catalog::models_dev::coverage::CoverageBaseline,
                    >(&raw)
                    .map_err(|e| anyhow!("failed to parse metadata review: {e}"))?;
                    holon::model_catalog::models_dev::coverage::annotate_reviews(
                        &mut coverage,
                        &reviewed,
                    );
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(anyhow!("failed to read metadata review: {e}")),
            }
            summary.push_str(
                &holon::model_catalog::models_dev::coverage::render_coverage_summary(&coverage),
            );
            let summary_path = output_dir.join("refresh-summary.md");
            std::fs::write(&summary_path, &summary)
                .map_err(|e| anyhow!("failed to write refresh summary: {e}"))?;

            println!("Snapshot  → {}", snapshot_path.display());
            println!(
                "Artifact  → {} ({} models)",
                artifact_path.display(),
                generated.artifact.model_count()
            );
            println!("Mapped    → {} providers", report.mapped.len());
            println!(
                "Unmapped  → {} upstream providers",
                report.unmapped_upstream.len()
            );
            println!("Stale     → {} Holon mappings", report.stale_holon.len());
            println!(
                "Supplement→ {} ({} models: {} drafted, {} retained, {} removed, {} deferred)",
                supplement_path.display(),
                update.supplement.models.len(),
                update.drafted.len(),
                update.retained.len(),
                update.removed.len(),
                update.deferred.len()
            );
            println!("Summary   → {}", summary_path.display());
            if !report.stale_holon.is_empty() {
                eprintln!("WARNING: stale mappings (models.dev ID not in snapshot):");
                for entry in &report.stale_holon {
                    eprintln!("  {} → {}", entry.models_dev_id, entry.holon_provider_id);
                }
            }
            Ok(())
        }
        ModelsDevCommands::Validate {
            input_dir,
            supplement_path,
        } => {
            let snapshot_path = input_dir.join("snapshot.json");
            let artifact_path = input_dir.join("artifact.json");
            let raw_json = std::fs::read_to_string(&snapshot_path)
                .map_err(|e| anyhow!("failed to read snapshot: {e}"))?;
            let artifact_json = std::fs::read_to_string(&artifact_path)
                .map_err(|e| anyhow!("failed to read artifact: {e}"))?;
            let artifact: holon::model_catalog::models_dev::ModelsDevArtifact =
                serde_json::from_str(&artifact_json)
                    .map_err(|e| anyhow!("failed to parse artifact JSON: {e}"))?;
            artifact
                .validate()
                .map_err(|e| anyhow!("artifact validation failed: {e}"))?;
            let snapshot =
                parse_snapshot(&raw_json).map_err(|e| anyhow!("failed to parse snapshot: {e}"))?;
            let report = audit_mappings(&snapshot, &ProviderMapping::default_mappings());
            println!("Artifact valid ({} models)", artifact.model_count());
            println!(
                "Audit: mapped={}, unmapped={}, stale={}",
                report.mapped.len(),
                report.unmapped_upstream.len(),
                report.stale_holon.len()
            );
            if !report.stale_holon.is_empty() {
                eprintln!(
                    "WARNING: {} stale mapping(s) need attention",
                    report.stale_holon.len()
                );
            }
            let explicitly_required = supplement_path.is_some();
            let supplement_path =
                supplement_path.unwrap_or_else(|| input_dir.join("supplemental_catalog.json"));
            if explicitly_required || supplement_path.exists() {
                let raw = std::fs::read_to_string(&supplement_path)
                    .map_err(|e| anyhow!("failed to read supplement: {e}"))?;
                let supplement = holon::model_catalog::models_dev::ModelsDevSupplement::parse(&raw)
                    .map_err(|e| anyhow!("supplement validation failed: {e}"))?;
                let legacy = holon::model_catalog::legacy_builtin_catalog()
                    .map_err(|e| anyhow!("built-in catalog invalid: {e}"))?;
                let mut catalog = legacy.clone();
                supplement
                    .apply_to(&mut catalog)
                    .map_err(|e| anyhow!("supplement validation failed: {e}"))?;
                println!("Supplement valid ({} models)", supplement.models.len());
            }
            Ok(())
        }
        ModelsDevCommands::Coverage {
            snapshot,
            baseline,
            check,
            json,
        } => {
            use holon::model_catalog::models_dev::coverage::{
                annotate_reviews, check_coverage, endpoint_associations, generate_coverage,
                render_coverage_summary, CoverageBaseline,
            };
            let raw = std::fs::read_to_string(&snapshot)
                .map_err(|e| anyhow!("failed to read snapshot: {e}"))?;
            let parsed =
                parse_snapshot(&raw).map_err(|e| anyhow!("failed to parse snapshot: {e}"))?;
            let mut report = generate_coverage(
                &parsed,
                &holon::model_catalog::BuiltInModelCatalog::new(),
                &endpoint_associations().map_err(anyhow::Error::msg)?,
            )
            .map_err(anyhow::Error::msg)?;
            let reviewed = match std::fs::read_to_string(&baseline) {
                Ok(raw) => Some(
                    serde_json::from_str::<CoverageBaseline>(&raw)
                        .map_err(|e| anyhow!("failed to parse metadata review: {e}"))?,
                ),
                Err(e) if !check && e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(anyhow!("failed to read metadata review: {e}")),
            };
            if let Some(reviewed) = &reviewed {
                annotate_reviews(&mut report, reviewed);
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print!("{}", render_coverage_summary(&report));
            }
            if check {
                let errors =
                    check_coverage(&report, reviewed.as_ref().expect("check requires baseline"));
                if !errors.is_empty() {
                    anyhow::bail!("metadata coverage review failed:\n{}", errors.join("\n"));
                }
            }
            Ok(())
        }
        ModelsDevCommands::Audit { snapshot, json } => {
            let raw_json = std::fs::read_to_string(&snapshot)
                .map_err(|e| anyhow!("failed to read snapshot: {e}"))?;
            let parsed =
                parse_snapshot(&raw_json).map_err(|e| anyhow!("failed to parse snapshot: {e}"))?;
            let report: MappingAuditReport =
                audit_mappings(&parsed, &ProviderMapping::default_mappings());
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report)
                        .map_err(|e| anyhow!("failed to serialize audit: {e}"))?
                );
            } else {
                println!("Provider mapping audit");
                println!("Mapped ({}):", report.mapped.len());
                for entry in &report.mapped {
                    println!("  {} → {}", entry.models_dev_id, entry.holon_provider_id);
                }
                println!("Unmapped upstream ({}):", report.unmapped_upstream.len());
                for id in &report.unmapped_upstream {
                    println!("  {id}");
                }
                println!("Stale Holon mappings ({}):", report.stale_holon.len());
                for entry in &report.stale_holon {
                    println!("  {} → {}", entry.models_dev_id, entry.holon_provider_id);
                }
            }
            Ok(())
        }
    }
}

fn handle_runtime_db_debug_command(
    config: &AppConfig,
    command: holon::cli::RuntimeDbDebugCommands,
) -> Result<()> {
    match command {
        holon::cli::RuntimeDbDebugCommands::AgentRelations {
            apply,
            no_backup,
            diagnostic_sample_limit,
            json,
        } => {
            let _maintenance_lock = apply
                .then(|| {
                    RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())
                        .context("runtime database maintenance is already running")
                })
                .transpose()?;
            let path = config.runtime_db_path();
            let db = if apply {
                anyhow::ensure!(
                    path.is_file(),
                    "agent relation backfill requires an existing runtime database: {}",
                    path.display()
                );
                RuntimeDb::open_for_cli(path, config.runtime_db_lock_path())?
            } else {
                RuntimeDb::open_for_agent_relation_backfill(path, config.runtime_db_lock_path())?
            };
            let backup_path = if apply && !no_backup {
                Some(db.create_agent_relation_backfill_backup()?)
            } else {
                None
            };
            let report = db.agent_canonical_relations().backfill_with_backup(
                apply,
                diagnostic_sample_limit,
                backup_path.map(|path| path.display().to_string()),
            )?;
            if json {
                print_json(&serde_json::to_value(&report)?)
            } else {
                println!(
                    "agent relation backfill: mode={} scanned={} changed={} unchanged={} diagnostics={} migrated_axes={}",
                    if report.apply { "apply" } else { "report" },
                    report.scanned_agents,
                    report.changed_agents,
                    report.unchanged_agents,
                    report.diagnostic_agents,
                    report.migrated_axes
                );
                if let Some(backup_path) = &report.backup_path {
                    println!("  backup: {backup_path}");
                }
                for diagnostic in &report.diagnostics {
                    println!(
                        "  agent={} migrated_axes={:?}",
                        diagnostic.agent_id, diagnostic.migrated_axes
                    );
                    for issue in &diagnostic.issues {
                        println!(
                            "    axis={:?} resolution={:?} detail={}",
                            issue.axis, issue.resolution, issue.detail
                        );
                    }
                }
                Ok(())
            }
        }
        holon::cli::RuntimeDbDebugCommands::Audit {
            check,
            baseline_through,
            sample_limit,
            json,
        } => {
            let check = match check {
                holon::cli::RuntimeDbAuditCheckArg::ProjectionEffects => {
                    RuntimeDbAuditCheck::ProjectionEffects
                }
                holon::cli::RuntimeDbAuditCheckArg::BriefIntegrity => {
                    RuntimeDbAuditCheck::BriefIntegrity
                }
                holon::cli::RuntimeDbAuditCheckArg::All => RuntimeDbAuditCheck::All,
            };
            let baseline_through = baseline_through
                .map(|value| {
                    chrono::DateTime::parse_from_rfc3339(&value)
                        .with_context(|| {
                            format!("invalid --baseline-through RFC3339 timestamp `{value}`")
                        })
                        .map(|value| value.with_timezone(&chrono::Utc))
                })
                .transpose()?;
            let db =
                RuntimeDb::open_for_cli(config.runtime_db_path(), config.runtime_db_lock_path())?;
            let report = db.audit(RuntimeDbAuditOptions {
                check,
                baseline_through,
                sample_limit,
            })?;
            if json {
                print_json(&serde_json::to_value(&report)?)?;
            } else {
                print_runtime_db_audit_human(&report);
            }
            if report.has_new_violations() {
                return Err(anyhow!("runtime database audit found new violations"));
            }
            Ok(())
        }
        holon::cli::RuntimeDbDebugCommands::Retention { dry_run, json } => {
            let policy = config.runtime_db_retention_policy()?;
            let db =
                RuntimeDb::open_for_cli(config.runtime_db_path(), config.runtime_db_lock_path())?;
            let report = if dry_run {
                db.plan_retention(policy, chrono::Utc::now())?
            } else {
                let _maintenance_lock =
                    RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())
                        .context("runtime database maintenance is already running")?;
                db.run_retention_pass(policy, chrono::Utc::now())?
            };
            if json {
                print_json(&serde_json::to_value(report)?)
            } else {
                println!("{}", serde_json::to_string_pretty(&report)?);
                Ok(())
            }
        }
        holon::cli::RuntimeDbDebugCommands::Compact { json } => {
            let report = RuntimeDb::compact_offline(
                &config.runtime_db_path(),
                &config.runtime_db_lock_path(),
                &config.runtime_db_maintenance_lock_path(),
            )?;
            if json {
                print_json(&serde_json::to_value(report)?)
            } else {
                println!("{}", serde_json::to_string_pretty(&report)?);
                Ok(())
            }
        }
        holon::cli::RuntimeDbDebugCommands::ConversationInputAssignmentRollback { apply, json } => {
            let _maintenance_lock = RuntimeDbLock::try_lock(
                config.runtime_db_maintenance_lock_path(),
            )
            .context("conversation input assignment rollback requires holon serve to be stopped")?;
            let _migration_lock = RuntimeDbLock::try_lock(config.runtime_db_lock_path()).context(
                "conversation input assignment rollback cannot run during a database migration",
            )?;
            let db = RuntimeDb::open_for_conversation_input_assignment_rollback(
                config.runtime_db_path(),
                config.runtime_db_lock_path(),
            )?;
            let report = if apply {
                db.apply_conversation_input_assignment_rollback()?
            } else {
                db.plan_conversation_input_assignment_rollback()?
            };
            if json {
                print_json(&serde_json::to_value(report)?)
            } else {
                println!(
                    "conversation input assignment rollback: mode={} eligible={} changed={} backup_verified={} head=v{} ({}) target=v{} ({})",
                    if report.apply { "apply" } else { "dry-run" },
                    report.eligible,
                    report.changed,
                    report.backup_verified,
                    report.current_version,
                    report.current_name.as_deref().unwrap_or("<none>"),
                    report.target_version,
                    report.target_name
                );
                if let Some(backup_path) = &report.backup_path {
                    println!("  backup: {}", backup_path.display());
                }
                if let Some(reason) = &report.reason {
                    println!("  reason: {reason}");
                }
                Ok(())
            }
        }
        holon::cli::RuntimeDbDebugCommands::WaitFinalBriefPublication {
            apply,
            no_backup,
            plan,
            resume,
            agent,
            diagnostic_sample_limit,
            json,
        } => {
            let db =
                RuntimeDb::open_for_cli(config.runtime_db_path(), config.runtime_db_lock_path())?;
            let mut progress =
                |progress: &holon::runtime_db::WaitFinalBriefPublicationRepairProgress| {
                    eprintln!("WaitFor final Brief publication repair: {progress}");
                };
            let report = if apply {
                let plan = plan
                    .as_deref()
                    .context("--apply requires a completed repair plan")?;
                db.preflight_wait_final_brief_publication_repair_plan(plan)?;
                let _maintenance_lock =
                    RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path()).context(
                        "WaitFor final Brief publication repair requires holon serve to be stopped",
                    )?;
                let backup_path = if no_backup {
                    None
                } else {
                    Some(db.create_wait_final_brief_publication_repair_backup()?)
                };
                let maintenance = holon::runtime_db::OfflineInputMaintenance::for_database(
                    &db,
                    &_maintenance_lock,
                    &config.runtime_db_maintenance_lock_path(),
                )?;
                db.apply_wait_final_brief_publication_repair_plan_with_maintenance(
                    plan,
                    diagnostic_sample_limit,
                    backup_path,
                    &mut progress,
                    &maintenance,
                )?
            } else {
                db.prepare_wait_final_brief_publication_repair(
                    plan.as_deref(),
                    resume,
                    agent.as_deref(),
                    diagnostic_sample_limit,
                    &mut progress,
                )?
            };
            if json {
                print_json(&serde_json::to_value(report)?)
            } else {
                println!(
                    "WaitFor final Brief publication repair: mode={} scanned={} repairable={} repaired={} skipped={}",
                    if report.apply {
                        "apply"
                    } else if report.plan_path.is_some() {
                        "prepare"
                    } else {
                        "dry-run"
                    },
                    report.scanned_briefs,
                    report.repairable_briefs,
                    report.repaired_briefs,
                    report.skipped_briefs
                );
                if let Some(plan_path) = &report.plan_path {
                    println!("  plan: {}", plan_path.display());
                }
                if let Some(backup_path) = &report.backup_path {
                    println!("  backup: {}", backup_path.display());
                }
                for diagnostic in &report.diagnostics {
                    println!(
                        "  {} brief={} agent={} turn={} reason={}",
                        diagnostic.status,
                        diagnostic.brief_id,
                        diagnostic.agent_id,
                        diagnostic.turn_id.as_deref().unwrap_or("<none>"),
                        diagnostic.reason
                    );
                }
                Ok(())
            }
        }
        holon::cli::RuntimeDbDebugCommands::TurnSettlement {
            apply,
            no_backup,
            plan,
            agent,
            turn,
            diagnostic_sample_limit,
            json,
        } => {
            let mut progress = |progress: &holon::runtime_db::TurnSettlementRepairProgress| {
                eprintln!("Turn settlement reconciliation: {progress}");
            };
            let report = if apply {
                let plan = plan
                    .as_deref()
                    .context("--apply requires a completed repair plan")?;
                let _maintenance_lock =
                    RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path()).context(
                        "Turn settlement reconciliation apply requires holon serve to be stopped",
                    )?;
                let _migration_lock = RuntimeDbLock::try_lock(config.runtime_db_lock_path())
                    .context(
                    "Turn settlement reconciliation apply cannot run during a database migration",
                )?;
                RuntimeDb::preflight_turn_settlement_repair_plan_read_only(
                    &config.runtime_db_path(),
                    plan,
                )?;
                let db = RuntimeDb::open_for_turn_settlement_repair(
                    config.runtime_db_path(),
                    config.runtime_db_lock_path(),
                )?;
                let backup_path = if no_backup {
                    None
                } else {
                    Some(db.create_turn_settlement_repair_backup()?)
                };
                let maintenance = holon::runtime_db::OfflineInputMaintenance::for_database(
                    &db,
                    &_maintenance_lock,
                    &config.runtime_db_maintenance_lock_path(),
                )?;
                db.apply_turn_settlement_repair_plan_with_maintenance(
                    plan,
                    backup_path,
                    diagnostic_sample_limit,
                    &mut progress,
                    &maintenance,
                )?
            } else {
                RuntimeDb::prepare_turn_settlement_repair_read_only(
                    &config.runtime_db_path(),
                    plan.as_deref(),
                    agent.as_deref(),
                    turn.as_deref(),
                    diagnostic_sample_limit,
                    &mut progress,
                )?
            };
            if json {
                print_json(&serde_json::to_value(report)?)
            } else {
                println!(
                    "Turn settlement reconciliation: mode={} scanned={} repairable={} repaired={} already_settled={} skipped={}",
                    if report.apply {
                        "apply"
                    } else if report.plan_path.is_some() {
                        "prepare"
                    } else {
                        "dry-run"
                    },
                    report.scanned_turns,
                    report.repairable_turns,
                    report.repaired_turns,
                    report.already_settled_turns,
                    report.skipped_turns
                );
                if let Some(plan_path) = &report.plan_path {
                    println!("  plan: {}", plan_path.display());
                }
                if let Some(backup_path) = &report.backup_path {
                    println!("  backup: {}", backup_path.display());
                }
                for diagnostic in &report.diagnostics {
                    println!(
                        "  {} agent={} turn={} reason={}",
                        diagnostic.status,
                        diagnostic.agent_id,
                        diagnostic.turn_id,
                        diagnostic.reason
                    );
                }
                Ok(())
            }
        }
        holon::cli::RuntimeDbDebugCommands::WorkItemSourceRevision(args) => {
            // Parse-level rules cover the batch/single split; validate()
            // enforces the single-item --agent/--work-item pair before any
            // lock is taken.
            args.validate()?;
            let apply = args.apply;
            let no_backup = args.no_backup;
            let batch = args.batch;
            let json = args.json;
            let agent = &args.agent;
            let work_item = &args.work_item;
            if apply && batch {
                let _maintenance_lock =
                    RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path()).context(
                        "WorkItem source revision repair apply requires holon serve to be stopped",
                    )?;
                let _migration_lock = RuntimeDbLock::try_lock(config.runtime_db_lock_path())
                    .context(
                    "WorkItem source revision repair apply cannot run during a database migration",
                )?;
                // Reuse the offline turn-settlement opener: existing file,
                // current schema, no migrations, sidecar protection.
                let db = RuntimeDb::open_for_turn_settlement_repair(
                    config.runtime_db_path(),
                    config.runtime_db_lock_path(),
                )?;
                let report =
                    db.apply_work_item_source_revision_repair_batch(agent.as_deref(), no_backup)?;
                if json {
                    print_json(&serde_json::to_value(&report)?)?;
                } else {
                    println!(
                        "WorkItem source revision repair: mode=apply-batch scanned={} repairable={} repaired={} failed={} untried={}",
                        report.scanned_registrations,
                        report.repairable,
                        report.repaired,
                        report.failed.as_ref().map_or_else(
                            || "-".to_string(),
                            |failure| { format!("{}/{}", failure.agent_id, failure.work_item_id) }
                        ),
                        report.untried.len()
                    );
                    if let Some(backup_path) = &report.backup_path {
                        println!("  backup: {}", backup_path.display());
                    }
                    print_work_item_source_revision_entries(&report.entries);
                }
                if let Some(failure) = &report.failed {
                    anyhow::bail!(
                        "WorkItem source revision batch apply stopped at {}/{}: {}; repaired={} \
                         untried={}; committed repairs stay committed (see report above)",
                        failure.agent_id,
                        failure.work_item_id,
                        failure.error,
                        report.repaired,
                        report.untried.len()
                    );
                }
                Ok(())
            } else {
                let report =
                    if apply {
                        let agent = agent
                            .as_deref()
                            .context("WorkItem source revision repair apply requires --agent")?;
                        let work_item = work_item.as_deref().context(
                            "WorkItem source revision repair apply requires --work-item",
                        )?;
                        let _maintenance_lock =
                    RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path()).context(
                        "WorkItem source revision repair apply requires holon serve to be stopped",
                    )?;
                        let _migration_lock = RuntimeDbLock::try_lock(config.runtime_db_lock_path())
                    .context(
                    "WorkItem source revision repair apply cannot run during a database migration",
                )?;
                        // Reuse the offline turn-settlement opener: existing file,
                        // current schema, no migrations, sidecar protection.
                        let db = RuntimeDb::open_for_turn_settlement_repair(
                            config.runtime_db_path(),
                            config.runtime_db_lock_path(),
                        )?;
                        let backup_path = if no_backup {
                            None
                        } else {
                            Some(db.create_work_item_source_revision_repair_backup()?)
                        };
                        db.apply_work_item_source_revision_repair(agent, work_item, backup_path)?
                    } else {
                        RuntimeDb::audit_work_item_source_revision_repair_read_only(
                            &config.runtime_db_path(),
                            agent.as_deref(),
                            work_item.as_deref(),
                        )?
                    };
                if json {
                    print_json(&serde_json::to_value(report)?)
                } else {
                    println!(
                        "WorkItem source revision repair: mode={} scanned={} repaired={}",
                        if report.apply { "apply" } else { "audit" },
                        report.scanned_registrations,
                        report.repaired
                    );
                    if let Some(backup_path) = &report.backup_path {
                        println!("  backup: {}", backup_path.display());
                    }
                    print_work_item_source_revision_entries(&report.entries);
                    Ok(())
                }
            }
        }
    }
}

fn print_work_item_source_revision_entries(
    entries: &[holon::runtime_db::work_item_source_revision_repair::WorkItemSourceRevisionRepairEntry],
) {
    for entry in entries {
        println!(
            "  {} agent={} work_item={} source={} durable={} state={} missing={:?} repaired={} consistent={}",
            entry.verdict,
            entry.agent_id,
            entry.work_item_id,
            entry.source_revision,
            entry.durable_revision,
            entry.registration_state,
            entry.missing_revision_evidence,
            entry.repaired,
            entry.already_consistent
        );
        if let Some(pre_repair) = &entry.input_evidence_pre_repair_digest {
            println!(
                "    input-evidence pre-repair digest={} post-repair digest={}",
                pre_repair,
                entry
                    .input_evidence_post_repair_digest
                    .as_deref()
                    .unwrap_or("-")
            );
        }
        if let Some(counts) = &entry.input_evidence_refreeze {
            println!(
                "    input-evidence refreeze refreshed/candidates current={}/{} eligibility={}/{} seed-recovery={}/{}",
                counts.current.refreshed,
                counts.current.candidates,
                counts.eligibility.refreshed,
                counts.eligibility.candidates,
                counts.seed_recovery.refreshed,
                counts.seed_recovery.candidates
            );
        }
    }
}

fn print_runtime_db_audit_human(report: &RuntimeDbAuditReport) {
    println!("runtime database audit");
    println!("  path: {}", report.database.path);
    println!("  schema version: {}", report.database.schema_version);
    println!("  runtime id: {}", report.database.runtime_id);
    println!("  event-log epoch: {}", report.database.event_log_epoch);
    println!(
        "  baseline through: {}",
        report
            .baseline
            .baseline_through
            .map(|value| value.to_rfc3339())
            .unwrap_or_else(|| "<none; findings count as new violations>".to_string())
    );
    if let Some(audit) = &report.projection_effects {
        println!("projection effects");
        println!(
            "  unsupported: historical_baseline={} new_violation={}",
            audit.totals.historical_baseline, audit.totals.new_violation
        );
        for group in &audit.groups {
            println!(
                "  agent={} kind={} contract={} schema={}@{} classification={} effect={} reason={} count={} historical_baseline={} new_violation={} samples={}",
                group.agent_id,
                group.kind,
                group.contract_version,
                if group.payload_schema.is_empty() {
                    "<legacy>"
                } else {
                    &group.payload_schema
                },
                group.payload_schema_version,
                group.classification,
                group.projection_effect.unwrap_or("-"),
                group.unsupported_reason.unwrap_or("-"),
                group.count,
                group.historical_baseline,
                group.new_violation,
                group.sample_event_ids.join(","),
            );
        }
    }
    if let Some(audit) = &report.brief_integrity {
        println!("brief integrity");
        for agent in &audit.agents {
            println!(
                "  agent={} retained_event_floor={} event_head={} operator_messages={} terminal_turns={} deliveries={} briefs={} brief_created_events={} valid_linked_briefs={}",
                agent.agent_id,
                agent
                    .retained_event_floor
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                agent
                    .event_head
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                agent.counts.operator_messages,
                agent.counts.terminal_turns,
                agent.counts.operator_visible_assistant_deliveries,
                agent.counts.canonical_briefs,
                agent.counts.brief_created_events,
                agent.counts.valid_linked_briefs,
            );
            for category in &agent.categories {
                println!(
                    "    category={} observable_offline={} historical_baseline={} new_violation={} samples={} description={}",
                    category.category,
                    category.observable_offline,
                    category.historical_baseline,
                    category.new_violation,
                    category.sample_ids.join(","),
                    category.description,
                );
            }
        }
    }
}

fn export_scheduler_fixture(
    config: &AppConfig,
    agent: Option<String>,
    output: &Path,
) -> Result<()> {
    let agent_id = agent.unwrap_or_else(|| config.default_agent_id.clone());
    let host = RuntimeHost::new(config.clone())?;
    let agent_home = config.data_dir.join("agents").join(&agent_id);
    let storage = host.agent_storage(&agent_id)?;
    let agent = storage.read_agent()?.with_context(|| {
        format!(
            "agent state not found for {agent_id} in {}",
            agent_home.display()
        )
    })?;
    let ledger_dir = output.join("ledger");
    fs::create_dir_all(&ledger_dir)
        .with_context(|| format!("failed to create {}", ledger_dir.display()))?;

    let pending_wake_hint_reason = agent
        .pending_wake_hint
        .as_ref()
        .map(|pending| pending.reason.clone());
    let last_turn_terminal_kind = agent
        .last_turn_terminal
        .as_ref()
        .map(|terminal| terminal.kind.clone());
    write_json_pretty(
        &output.join("agent.json"),
        &serde_json::json!({
            "current_work_item_id": agent.current_work_item_id.clone(),
            "pending_wake_hint_reason": pending_wake_hint_reason,
            "turn_index": agent.turn_index,
            "last_turn_terminal_kind": last_turn_terminal_kind,
        }),
    )?;

    let work_queue = storage.work_queue_prompt_projection()?;
    let active_tasks = storage.latest_active_task_records_for_agent(&agent.id, usize::MAX)?;
    let has_blocking_active_tasks = active_tasks.iter().any(|task| task.is_blocking());
    let active_timers = storage
        .latest_timer_records()?
        .into_iter()
        .filter(|timer| timer.agent_id == agent.id && timer.status == TimerStatus::Active)
        .collect::<Vec<_>>();
    let replay_message_ids = storage
        .recovery_snapshot(&agent.id)?
        .replay_messages
        .into_iter()
        .map(|message| message.id)
        .collect::<Vec<_>>();
    write_json_pretty(
        &output.join("expected.json"),
        &serde_json::json!({
            "current_work_item_id": work_queue.current.as_ref().map(|item| item.id.clone()),
            "current_work_item_revision": work_queue.current.as_ref().map(|item| item.revision),
            "queued_work_items": work_queue.queued_runnable.len(),
            "yielded_work_items": work_queue.yielded.len(),
            "triggered_blocked_work_items": work_queue.triggered_blocked.len(),
            "waiting_for_operator_work_items": work_queue.waiting_for_operator.len(),
            "blocked_work_items": work_queue.blocked.len(),
            "completed_recent_work_items": work_queue.completed_recent.len(),
            "active_tasks": active_tasks.len(),
            "has_blocking_active_tasks": has_blocking_active_tasks,
            "pending_wake_hint": agent.pending_wake_hint.is_some(),
            "active_timers": active_timers.len(),
            "runtime_error": storage.read_recent_events(128)?.iter().any(|event| event.kind == "runtime_error"),
            "replay_message_ids": replay_message_ids,
            "turn_terminal_kind": last_turn_terminal_kind,
        }),
    )?;

    write_jsonl(
        &ledger_dir.join("messages.jsonl"),
        &storage.read_recent_messages(usize::MAX)?,
    )?;
    write_jsonl(
        &ledger_dir.join("queue_entries.jsonl"),
        &storage.read_recent_queue_entries(usize::MAX)?,
    )?;
    write_jsonl(
        &ledger_dir.join("events.jsonl"),
        &storage.read_recent_events(usize::MAX)?,
    )?;
    write_jsonl(
        &ledger_dir.join("tasks.jsonl"),
        &storage.read_recent_tasks(usize::MAX)?,
    )?;
    write_jsonl(
        &ledger_dir.join("work_items.jsonl"),
        &storage.read_recent_work_items(usize::MAX)?,
    )?;
    write_jsonl(
        &ledger_dir.join("timers.jsonl"),
        &storage.read_recent_timers(usize::MAX)?,
    )?;
    write_jsonl(
        &ledger_dir.join("tools.jsonl"),
        &storage.read_recent_tool_executions(usize::MAX)?,
    )?;
    write_jsonl(
        &ledger_dir.join("briefs.jsonl"),
        &storage.read_recent_briefs(usize::MAX)?,
    )?;
    write_jsonl(
        &ledger_dir.join("transcript.jsonl"),
        &storage.read_recent_transcript(usize::MAX)?,
    )?;
    write_jsonl(
        &ledger_dir.join("external_triggers.jsonl"),
        &storage.read_recent_external_triggers(usize::MAX)?,
    )?;

    println!(
        "Exported scheduler fixture for agent {agent_id} to {}",
        output.display()
    );
    Ok(())
}

fn write_json_pretty(path: &Path, value: &serde_json::Value) -> Result<()> {
    let content = serde_json::to_vec_pretty(value)?;
    fs::write(path, content).with_context(|| format!("failed to write {}", path.display()))
}

fn write_jsonl<T: serde::Serialize>(path: &Path, values: &[T]) -> Result<()> {
    let mut content = Vec::new();
    for value in values {
        serde_json::to_writer(&mut content, value)?;
        content.push(b'\n');
    }
    fs::write(path, content).with_context(|| format!("failed to write {}", path.display()))
}

#[derive(Debug, Default)]
struct TurnLatencyDiagnostics {
    turn_index: u64,
    run_id: Option<String>,
    message_id: Option<String>,
    terminal_kind: Option<String>,
    total_ms: Option<u64>,
    queue_wait_ms: Option<u64>,
    context_build_ms: u64,
    provider_context_build_ms: u64,
    provider_round_ms: u64,
    tool_execution_ms: u64,
    provider_rounds: Vec<ProviderRoundLatencyDiagnostics>,
    tools: Vec<ToolLatencyDiagnostics>,
}

impl TurnLatencyDiagnostics {
    fn runtime_cleanup_ms(&self) -> Option<u64> {
        self.total_ms.map(|total| {
            total.saturating_sub(
                self.provider_context_build_ms
                    .saturating_add(self.provider_round_ms)
                    .saturating_add(self.tool_execution_ms),
            )
        })
    }
}

#[derive(Debug)]
struct ProviderRoundLatencyDiagnostics {
    round: u64,
    duration_ms: u64,
    provider: Option<String>,
    model_ref: Option<String>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

#[derive(Debug)]
struct ToolLatencyDiagnostics {
    tool_name: String,
    duration_ms: u64,
    summary: Option<String>,
}

fn print_latency_diagnostics(
    config: &AppConfig,
    agent: Option<String>,
    limit: usize,
    events_limit: usize,
) -> Result<()> {
    let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
    let agent_home = config.data_dir.join("agents").join(&agent);
    let runtime_db =
        RuntimeDb::open_for_cli(config.runtime_db_path(), config.runtime_db_lock_path())?;
    let storage = AppStorage::new_for_agent(&agent_home, agent.clone(), runtime_db)?;
    let events = storage.read_recent_events(events_limit)?;
    let diagnostics = build_latency_diagnostics(&events, limit);
    if diagnostics.is_empty() {
        println!(
            "No turn latency data found for agent {agent} in {}",
            agent_home.join(".holon/ledger/events.jsonl").display()
        );
        return Ok(());
    }
    for turn in diagnostics {
        let total = turn
            .total_ms
            .map(format_duration_ms)
            .unwrap_or_else(|| "unknown".into());
        let run = turn.run_id.as_deref().unwrap_or("unknown");
        let kind = turn.terminal_kind.as_deref().unwrap_or("unknown");
        println!(
            "turn {} run={} kind={} runtime_total={}",
            turn.turn_index, run, kind, total
        );
        println!(
            "  queue_wait        {}",
            turn.queue_wait_ms
                .map(format_duration_ms)
                .unwrap_or_else(|| "unknown".into())
        );
        println!(
            "  context_build     {}",
            format_duration_ms(turn.context_build_ms)
        );
        for provider_round in &turn.provider_rounds {
            let provider = provider_round.provider.as_deref().unwrap_or("provider");
            let model = provider_round.model_ref.as_deref().unwrap_or("model");
            let input = provider_round
                .input_tokens
                .map(|value| value.to_string())
                .unwrap_or_else(|| "?".into());
            let output = provider_round
                .output_tokens
                .map(|value| value.to_string())
                .unwrap_or_else(|| "?".into());
            println!(
                "  provider round {:<2} {}  {}/{} input={} output={}",
                provider_round.round,
                format_duration_ms(provider_round.duration_ms),
                provider,
                model,
                input,
                output
            );
        }
        for tool in &turn.tools {
            let summary = tool
                .summary
                .as_deref()
                .filter(|summary| !summary.trim().is_empty())
                .map(|summary| format!("  {}", summary.trim()))
                .unwrap_or_default();
            println!(
                "  tool {:<14} {}{}",
                tool.tool_name,
                format_duration_ms(tool.duration_ms),
                summary
            );
        }
        println!(
            "  tool_execution    {}",
            format_duration_ms(turn.tool_execution_ms)
        );
        println!(
            "  turn_cleanup      {}",
            turn.runtime_cleanup_ms()
                .map(format_duration_ms)
                .unwrap_or_else(|| "unknown".into())
        );
    }
    Ok(())
}

async fn print_performance_diagnostics(config: &AppConfig, json: bool) -> Result<()> {
    let client = LocalClient::new(config.clone())?;
    let snapshot = client.performance_diagnostics().await?;
    if json {
        return print_json(&serde_json::to_value(snapshot)?);
    }

    println!(
        "process uptime {}",
        format_duration_ms(snapshot.process_uptime_ms)
    );
    print_metric_group("http", &snapshot.http);
    print_metric_group("projections", &snapshot.projections);
    print_metric_group("db", &snapshot.db);
    print_metric_group("scheduler", &snapshot.scheduler);
    Ok(())
}

async fn print_trace_diagnostics(
    config: &AppConfig,
    trace_id: Option<String>,
    search: Option<String>,
    json: bool,
) -> Result<()> {
    let client = LocalClient::new(config.clone())?;
    if let Some(query) = search {
        let traces = client.search_recent_traces(&query).await?;
        if json {
            return print_json(&serde_json::to_value(traces)?);
        }
        for trace in traces {
            println!(
                "{}  {} us  {} spans  {} errors",
                trace.trace_id, trace.duration_us, trace.span_count, trace.error_count
            );
        }
        return Ok(());
    }
    if let Some(trace_id) = trace_id {
        let trace = client.recent_trace(&trace_id).await?;
        if json {
            return print_json(&serde_json::to_value(trace)?);
        }
        println!(
            "{}  {} us  {} spans  {} errors",
            trace.trace_id, trace.duration_us, trace.span_count, trace.error_count
        );
        for span in trace.spans {
            let offset_us = span
                .started_at
                .signed_duration_since(trace.started_at)
                .num_microseconds()
                .unwrap_or_default()
                .max(0);
            println!(
                "{offset_us:>10} us  {:>10} us  {:<30} {:?}",
                span.duration_us, span.name, span.status
            );
        }
        return Ok(());
    }
    let traces = client.recent_traces().await?;
    if json {
        return print_json(&serde_json::to_value(traces)?);
    }
    for trace in traces {
        println!(
            "{}  {} us  {} spans  {} errors",
            trace.trace_id, trace.duration_us, trace.span_count, trace.error_count
        );
    }
    Ok(())
}

fn print_metric_group(group: &str, metrics: &[holon::diagnostics::MetricSnapshot]) {
    println!("{group}:");
    for metric in metrics {
        if metric.count == 0 {
            continue;
        }
        let bytes = metric
            .avg_bytes
            .map(|avg| format!(" avg_bytes={avg:.0}"))
            .unwrap_or_default();
        println!(
            "  {:<36} count={} avg_ms={:.1} max_ms={}{}",
            metric.name, metric.count, metric.avg_ms, metric.max_ms, bytes
        );
    }
}

fn build_latency_diagnostics(events: &[AuditEvent], limit: usize) -> Vec<TurnLatencyDiagnostics> {
    let mut turns = BTreeMap::<u64, TurnLatencyDiagnostics>::new();
    let mut admitted_at_by_message = BTreeMap::<String, chrono::DateTime<chrono::Utc>>::new();
    let mut processing_at_by_message = BTreeMap::<String, chrono::DateTime<chrono::Utc>>::new();
    for event in events {
        match event.kind.as_str() {
            "message_admitted" => {
                if let Some(message_id) = event
                    .data
                    .get("message_id")
                    .and_then(|value| value.as_str())
                {
                    admitted_at_by_message.insert(message_id.to_string(), event.created_at);
                }
            }
            "message_processing_started" => {
                if let Some(message_id) = event.data.get("id").and_then(|value| value.as_str()) {
                    processing_at_by_message.insert(message_id.to_string(), event.created_at);
                }
            }
            "turn_started" => {
                if let Some(turn_index) = event
                    .data
                    .get("turn_index")
                    .and_then(|value| value.as_u64())
                {
                    let turn = turns
                        .entry(turn_index)
                        .or_insert_with(|| TurnLatencyDiagnostics {
                            turn_index,
                            ..TurnLatencyDiagnostics::default()
                        });
                    turn.message_id = event
                        .data
                        .get("message_id")
                        .and_then(|value| value.as_str())
                        .map(ToString::to_string);
                    turn.run_id = event
                        .data
                        .get("run_id")
                        .and_then(|value| value.as_str())
                        .map(ToString::to_string);
                }
            }
            "turn_context_built" => {
                if let Some(turn_index) = event
                    .data
                    .get("turn_index")
                    .and_then(|value| value.as_u64())
                {
                    let turn = turns
                        .entry(turn_index)
                        .or_insert_with(|| TurnLatencyDiagnostics {
                            turn_index,
                            ..TurnLatencyDiagnostics::default()
                        });
                    turn.context_build_ms = turn.context_build_ms.saturating_add(
                        event
                            .data
                            .get("duration_ms")
                            .and_then(|value| value.as_u64())
                            .unwrap_or(0),
                    );
                    if turn.run_id.is_none() {
                        turn.run_id = event
                            .data
                            .get("run_id")
                            .and_then(|value| value.as_str())
                            .map(ToString::to_string);
                    }
                }
            }
            "provider_round_completed" => {
                if let Some(turn_index) = event
                    .data
                    .get("turn_index")
                    .and_then(|value| value.as_u64())
                {
                    let duration_ms = event
                        .data
                        .get("provider_round_ms")
                        .or_else(|| event.data.get("duration_ms"))
                        .and_then(|value| value.as_u64())
                        .unwrap_or(0);
                    let turn = turns
                        .entry(turn_index)
                        .or_insert_with(|| TurnLatencyDiagnostics {
                            turn_index,
                            ..TurnLatencyDiagnostics::default()
                        });
                    turn.provider_round_ms = turn.provider_round_ms.saturating_add(duration_ms);
                    let context_build_ms = event
                        .data
                        .get("context_build_ms")
                        .and_then(|value| value.as_u64())
                        .unwrap_or(0);
                    turn.context_build_ms = turn.context_build_ms.saturating_add(context_build_ms);
                    turn.provider_context_build_ms = turn
                        .provider_context_build_ms
                        .saturating_add(context_build_ms);
                    if turn.run_id.is_none() {
                        turn.run_id = event
                            .data
                            .get("run_id")
                            .and_then(|value| value.as_str())
                            .map(ToString::to_string);
                    }
                    let timeline = event.data.get("provider_attempt_timeline");
                    let winning = timeline
                        .and_then(|value| value.get("winning_model_ref"))
                        .and_then(|value| value.as_str());
                    let attempt = timeline
                        .and_then(|value| value.get("attempts"))
                        .and_then(|value| value.as_array())
                        .and_then(|attempts| {
                            attempts
                                .iter()
                                .rev()
                                .find(|attempt| {
                                    attempt.get("outcome").and_then(|value| value.as_str())
                                        == Some("succeeded")
                                })
                                .or_else(|| attempts.last())
                        });
                    turn.provider_rounds.push(ProviderRoundLatencyDiagnostics {
                        round: event
                            .data
                            .get("round")
                            .and_then(|value| value.as_u64())
                            .unwrap_or(0),
                        duration_ms,
                        provider: attempt
                            .and_then(|attempt| attempt.get("provider"))
                            .and_then(|value| value.as_str())
                            .map(ToString::to_string),
                        model_ref: winning
                            .or_else(|| {
                                attempt
                                    .and_then(|attempt| attempt.get("model_ref"))
                                    .and_then(|value| value.as_str())
                            })
                            .map(ToString::to_string),
                        input_tokens: event
                            .data
                            .get("input_tokens")
                            .and_then(|value| value.as_u64()),
                        output_tokens: event
                            .data
                            .get("output_tokens")
                            .and_then(|value| value.as_u64()),
                    });
                }
            }
            "tool_executed" => {
                if let Some(turn_index) = event
                    .data
                    .get("turn_index")
                    .and_then(|value| value.as_u64())
                {
                    let duration_ms = event
                        .data
                        .get("duration_ms")
                        .and_then(|value| value.as_u64())
                        .unwrap_or(0);
                    let tool_name = event
                        .data
                        .get("tool_name")
                        .and_then(|value| value.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let turn = turns
                        .entry(turn_index)
                        .or_insert_with(|| TurnLatencyDiagnostics {
                            turn_index,
                            ..TurnLatencyDiagnostics::default()
                        });
                    turn.tool_execution_ms = turn.tool_execution_ms.saturating_add(duration_ms);
                    turn.tools.push(ToolLatencyDiagnostics {
                        tool_name,
                        duration_ms,
                        summary: event
                            .data
                            .get("summary")
                            .and_then(|value| value.as_str())
                            .map(ToString::to_string),
                    });
                }
            }
            "turn_terminal" => {
                if let Some(turn_index) = event
                    .data
                    .get("turn_index")
                    .and_then(|value| value.as_u64())
                {
                    let turn = turns
                        .entry(turn_index)
                        .or_insert_with(|| TurnLatencyDiagnostics {
                            turn_index,
                            ..TurnLatencyDiagnostics::default()
                        });
                    turn.total_ms = event
                        .data
                        .get("duration_ms")
                        .and_then(|value| value.as_u64());
                    turn.terminal_kind = event
                        .data
                        .get("kind")
                        .and_then(|value| value.as_str())
                        .map(ToString::to_string);
                }
            }
            _ => {}
        }
    }

    for turn in turns.values_mut() {
        if let Some(message_id) = turn.message_id.as_ref() {
            if let (Some(admitted_at), Some(processing_at)) = (
                admitted_at_by_message.get(message_id),
                processing_at_by_message.get(message_id),
            ) {
                turn.queue_wait_ms = processing_at
                    .signed_duration_since(*admitted_at)
                    .num_milliseconds()
                    .try_into()
                    .ok();
            }
        }
    }

    let mut values = turns.into_values().collect::<Vec<_>>();
    values.sort_by_key(|turn| turn.turn_index);
    values.into_iter().rev().take(limit).collect()
}

fn format_duration_ms(duration_ms: u64) -> String {
    if duration_ms >= 1000 {
        format!("{:.1}s", duration_ms as f64 / 1000.0)
    } else {
        format!("{duration_ms}ms")
    }
}

async fn handle_daemon_command(
    config: AppConfig,
    json_mode: bool,
    command: DaemonCommands,
) -> Result<()> {
    let command_path = daemon_command_path(&command);
    let envelope = match run_daemon_command(config, command).await {
        Ok(DaemonCommandPayload::Data(data)) => {
            holon::daemon_cli::DaemonEnvelope::ok(command_path, data)
        }
        Ok(DaemonCommandPayload::BlockedWithData(data, error)) => {
            holon::daemon_cli::DaemonEnvelope::blocked_with_data(command_path, data, error)
        }
        Ok(DaemonCommandPayload::Report {
            status,
            data,
            error,
        }) => holon::daemon_cli::DaemonEnvelope::report(command_path, status, data, error),
        Err(error) => {
            tracing::error!(
                command = command_path,
                error = %format!("{error:#}"),
                "holon daemon command failed"
            );
            holon::daemon_cli::DaemonEnvelope::from_anyhow(command_path, &error)
        }
    };
    holon::daemon_cli::emit(&envelope, json_mode)?;
    let code = envelope.exit_code();
    if code == holon::daemon_cli::exit_codes::OK {
        Ok(())
    } else {
        Err(holon::daemon_cli::DaemonExitStatus(code).into())
    }
}

/// One daemon command payload before the shared renderer attaches the envelope.
enum DaemonCommandPayload {
    Data(serde_json::Value),
    Report {
        status: holon::daemon_cli::DaemonStatus,
        data: serde_json::Value,
        error: Option<holon::daemon_cli::DaemonError>,
    },
    BlockedWithData(serde_json::Value, holon::daemon_cli::DaemonError),
}

fn daemon_command_path(command: &DaemonCommands) -> &'static str {
    match command {
        DaemonCommands::Start { .. } => "daemon.start",
        DaemonCommands::Stop => "daemon.stop",
        DaemonCommands::PrepareUpdate => "daemon.prepare-update",
        DaemonCommands::Status => "daemon.status",
        DaemonCommands::Quarantine { .. } => "daemon.quarantine",
        DaemonCommands::ValidateStartup { .. } => "daemon.validate-startup",
        DaemonCommands::Restart { .. } => "daemon.restart",
        DaemonCommands::Logs { .. } => "daemon.logs",
    }
}

async fn run_daemon_command(
    config: AppConfig,
    command: DaemonCommands,
) -> Result<DaemonCommandPayload> {
    Ok(match command {
        DaemonCommands::Start {
            options,
            start_timeout,
        } => daemon_launch_payload(
            daemon_launch_with_profile(
                &config,
                false,
                options.reset_serve_options,
                start_timeout,
                |profile, metadata| {
                    resolve_daemon_serve_plan(config.clone(), options, profile, metadata)
                },
                resolve_recorded_daemon_serve_plan,
            )
            .await?,
        )?,
        DaemonCommands::Stop => {
            DaemonCommandPayload::Data(serde_json::to_value(daemon_stop(&config).await?)?)
        }
        DaemonCommands::PrepareUpdate => {
            DaemonCommandPayload::Data(serde_json::to_value(daemon_prepare_update(&config).await?)?)
        }
        DaemonCommands::Status => {
            let view = daemon_status(&config).await?;
            match daemon_status_blocker(&view) {
                Some(error) => {
                    DaemonCommandPayload::BlockedWithData(serde_json::to_value(&view)?, error)
                }
                None => DaemonCommandPayload::Data(serde_json::to_value(&view)?),
            }
        }
        DaemonCommands::Quarantine { retry: None } => DaemonCommandPayload::Data(
            serde_json::to_value(holon::daemon::read_quarantine_report(&config))?,
        ),
        DaemonCommands::Quarantine {
            retry: Some(agent_id),
        } => DaemonCommandPayload::Data(
            LocalClient::new(config.clone())?
                .with_caller_agent_id(control_caller()?)?
                .retry_constructor_quarantine(&agent_id)
                .await?,
        ),
        DaemonCommands::ValidateStartup { migrate } => {
            use holon::startup_validation::{ReportStatus, StartupValidationMode};
            let mode = if migrate {
                StartupValidationMode::Migrate
            } else {
                StartupValidationMode::ReadOnly
            };
            let report = holon::startup_validation::validate_startup(&config, mode);
            let data = serde_json::to_value(&report)?;
            if report.status == ReportStatus::Ok {
                DaemonCommandPayload::Data(data)
            } else {
                let (status, kind) = match report.status {
                    ReportStatus::Blocked => (
                        holon::daemon_cli::DaemonStatus::Blocked,
                        holon::daemon_cli::DaemonErrorKind::Precondition,
                    ),
                    _ => (
                        holon::daemon_cli::DaemonStatus::Failed,
                        holon::daemon_cli::DaemonErrorKind::Domain,
                    ),
                };
                let failure = report
                    .failures
                    .last()
                    .expect("a non-ok validation report carries a failure");
                let error = holon::daemon_cli::DaemonError::new(
                    kind,
                    failure.code.as_str(),
                    failure.operator_message.clone(),
                    failure.retryable,
                );
                DaemonCommandPayload::Report {
                    status,
                    data,
                    error: Some(error),
                }
            }
        }
        DaemonCommands::Restart {
            options,
            start_timeout,
        } => daemon_launch_payload(
            daemon_launch_with_profile(
                &config,
                true,
                options.reset_serve_options,
                start_timeout,
                |profile, metadata| {
                    resolve_daemon_serve_plan(config.clone(), options, profile, metadata)
                },
                resolve_recorded_daemon_serve_plan,
            )
            .await?,
        )?,
        DaemonCommands::Logs { tail } => {
            DaemonCommandPayload::Data(serde_json::to_value(daemon_logs(&config, tail).await?)?)
        }
    })
}

fn daemon_launch_payload(
    result: holon::daemon::DaemonLifecycleResult,
) -> Result<DaemonCommandPayload> {
    use holon::daemon_cli::{DaemonError, DaemonErrorKind};

    let mut data = serde_json::to_value(&result)?;
    if result.status.startup_queue_failure.is_some() {
        // The flattened status probe succeeded, but the launch did not reach
        // execution readiness. Keep the two outcomes distinct in the CLI.
        data["ok"] = false.into();
        return Ok(DaemonCommandPayload::BlockedWithData(
            data,
            DaemonError::new(
                DaemonErrorKind::Precondition,
                "startup_queue_failure",
                result.status.message,
                false,
            ),
        ));
    }
    Ok(DaemonCommandPayload::Data(data))
}

/// `status` answers with a lifecycle view, so most states stay a successful
/// payload. Only a runtime the operator expects to be healthy becomes blocked:
/// a requested runtime that is gone, unresponsive, or on an incompatible
/// contract. Leftover metadata after an explicit stop stays an ordinary
/// `stale` view, which is what the migration and menu-hint flows report on.
fn daemon_status_blocker(
    view: &holon::daemon::DaemonStatusView,
) -> Option<holon::daemon_cli::DaemonError> {
    use holon::daemon::DaemonLifecycleState;
    use holon::daemon_cli::{DaemonError, DaemonErrorKind};

    // `DaemonStatusView::ok` only reports that the status probe itself
    // produced a view; it stays true for every lifecycle state. The machine
    // outcome therefore follows the lifecycle state, not that flag.
    let (kind, code, retryable, message) = match view.state {
        DaemonLifecycleState::Stopped | DaemonLifecycleState::Stale if !view.desired_running => {
            return None;
        }
        DaemonLifecycleState::Stopped => (
            DaemonErrorKind::DaemonUnavailable,
            "daemon_not_running",
            true,
            "the daemon should be running but is not; start it with `holon daemon start`",
        ),
        DaemonLifecycleState::Stale => (
            DaemonErrorKind::Precondition,
            "daemon_stale_state",
            false,
            "the daemon left stale state files behind; inspect them before clearing",
        ),
        DaemonLifecycleState::Unresponsive => (
            DaemonErrorKind::DaemonUnavailable,
            "daemon_unresponsive",
            true,
            "the daemon is running but its control surface is unresponsive",
        ),
        DaemonLifecycleState::VersionMismatch => (
            DaemonErrorKind::Precondition,
            "daemon_contract_incompatible",
            false,
            "the running runtime uses an incompatible daemon lifecycle contract; restart it",
        ),
        DaemonLifecycleState::Running | DaemonLifecycleState::Degraded => return None,
    };
    Some(DaemonError::new(kind, code, message, retryable))
}

/// Resolve an optional CLI workspace selector path against the CLI working
/// directory so the daemon never interprets a relative path against its own
/// cwd. Empty values stay absent so selector-exclusivity checks apply.
fn resolve_cli_workspace_selector_path(
    command: &str,
    path: Option<std::path::PathBuf>,
) -> Result<Option<std::path::PathBuf>> {
    let path = match path {
        Some(path) if !path.as_os_str().is_empty() => path,
        _ => return Ok(None),
    };
    let resolved = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .with_context(|| format!("resolve {command} path from the CLI working directory"))?
            .join(path)
    };
    Ok(Some(resolved))
}

async fn handle_workspace_command(config: &AppConfig, command: WorkspaceCommands) -> Result<()> {
    let caller = control_caller()?;
    let client = LocalClient::new(config.clone())?.with_caller_agent_id(caller.clone())?;
    match command {
        WorkspaceCommands::Repair { path } => {
            anyhow::ensure!(
                !path.as_os_str().is_empty(),
                "workspace path must not be empty"
            );
            let path = if path.is_absolute() {
                path
            } else {
                std::env::current_dir()
                    .context("resolve workspace repair path from the CLI working directory")?
                    .join(path)
            };
            let path = path
                .to_str()
                .context("workspace path must be valid UTF-8")?;
            let report = client.repair_workspace(path.to_owned()).await?;
            print_json(&serde_json::to_value(&report)?)?;
            if report.status == holon::client::wire::WorkspaceRepairStatus::Blocked {
                anyhow::bail!("workspace repair blocked; give the diagnostic to the operator");
            }
            Ok(())
        }
        WorkspaceCommands::List { agent, all } => {
            let view = workspace_list_view(agent.as_deref(), all, caller.as_deref())?;
            print_json(&serde_json::to_value(client.list_workspaces(view).await?)?)
        }
        WorkspaceCommands::Attach { agent, path } => {
            let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
            print_json(&serde_json::to_value(
                client
                    .attach_workspace(&agent, path.display().to_string())
                    .await?,
            )?)
        }
        WorkspaceCommands::Exit {
            agent,
            confirm_agent_home_recovery,
        } => {
            let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
            print_json(&serde_json::to_value(
                client
                    .exit_workspace_with_recovery_confirmation(&agent, confirm_agent_home_recovery)
                    .await
                    .with_context(|| format!("If {agent} is deleted, inspect the registration with holon workspace reconcile <workspace> and ask the operator to use holon agent delete {agent} --resolve quarantine-worktree --execution-root-id <id>"))?,
            )?)
        }
        WorkspaceCommands::Detach {
            agent,
            workspace_id,
        } => {
            let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
            print_json(&serde_json::to_value(
                client.detach_workspace(&agent, workspace_id).await?,
            )?)
        }
        WorkspaceCommands::Reconcile {
            workspace_id,
            apply,
        } => print_json(&serde_json::to_value(
            client
                .reconcile_workspace_roots(&workspace_id, apply)
                .await?,
        )?),
        WorkspaceCommands::Status { agent, output } => {
            let agent = cli_target_agent(config, agent)?;
            let state = client.workspace_state(&agent).await?;
            emit_workspace_command_output(
                output,
                caller.as_deref(),
                &serde_json::to_value(&state)?,
                &workspace_status_text(&state),
            )
        }
        WorkspaceCommands::Switch {
            agent,
            workspace_id,
            execution_root_id,
            path,
            cwd,
            output,
        } => {
            let agent = cli_target_agent(config, agent)?;
            let resolved_path = resolve_cli_workspace_selector_path("workspace switch", path)?;
            let request = holon::client::wire::SwitchWorkspaceRequest {
                workspace_id: workspace_id
                    .clone()
                    .filter(|value| !value.trim().is_empty()),
                execution_root_id: execution_root_id
                    .clone()
                    .filter(|value| !value.trim().is_empty()),
                path: resolved_path
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .filter(|value| !value.trim().is_empty()),
                cwd: cwd.map(|cwd| cwd.display().to_string()),
            };
            ensure_exactly_one_selector(
                "workspace switch",
                &[
                    request.workspace_id.is_some(),
                    request.execution_root_id.is_some(),
                    request.path.is_some(),
                ],
            )?;
            let result = client.switch_workspace(&agent, request).await?;
            emit_workspace_command_output(
                output,
                caller.as_deref(),
                &serde_json::to_value(&result)?,
                &workspace_result_text(&result.summary_text, "switched active workspace"),
            )
        }
        WorkspaceCommands::Worktree { command } => {
            handle_worktree_command(config, command, caller.as_deref()).await
        }
    }
}

async fn handle_worktree_command(
    config: &AppConfig,
    command: WorktreeCommands,
    caller: Option<&str>,
) -> Result<()> {
    let client =
        LocalClient::new(config.clone())?.with_caller_agent_id(caller.map(str::to_owned))?;
    match command {
        WorktreeCommands::List { agent, output } => {
            let agent = cli_target_agent(config, agent)?;
            let summary = client.worktree_summary(&agent).await?;
            emit_workspace_command_output(
                output,
                caller,
                &serde_json::to_value(&summary)?,
                &summary.summary,
            )
        }
        WorktreeCommands::Create {
            agent,
            workspace_id,
            branch,
            base_ref,
            label,
            path,
            no_activate,
            on_existing,
            output,
        } => {
            let agent = cli_target_agent(config, agent)?;
            let request = holon::client::wire::CreateWorktreeRequest {
                workspace_id,
                branch,
                base_ref,
                label,
                path: path.map(|path| path.display().to_string()),
                activate: !no_activate,
                on_existing: on_existing.map(|policy| match policy {
                    holon::cli::CreateWorktreeOnExistingArg::Reuse => {
                        holon::client::wire::CreateWorktreeExistingPolicy::Reuse
                    }
                    holon::cli::CreateWorktreeOnExistingArg::Error => {
                        holon::client::wire::CreateWorktreeExistingPolicy::Error
                    }
                }),
            };
            let result = client.create_worktree(&agent, request).await?;
            emit_workspace_command_output(
                output,
                caller,
                &serde_json::to_value(&result)?,
                &workspace_result_text(&result.summary_text, "created worktree"),
            )
        }
        WorktreeCommands::Remove {
            agent,
            execution_root_id,
            path,
            return_to,
            branch_policy,
            merged_into,
            output,
        } => {
            let agent = cli_target_agent(config, agent)?;
            let resolved_path = resolve_cli_workspace_selector_path("worktree remove", path)?;
            ensure_exactly_one_selector(
                "worktree remove",
                &[execution_root_id.is_some(), resolved_path.is_some()],
            )?;
            let request = holon::client::wire::RemoveWorktreeRequest {
                execution_root_id,
                path: resolved_path.map(|path| path.display().to_string()),
                return_to,
                branch_policy: branch_policy.map(|policy| match policy {
                    holon::cli::RemoveWorktreeBranchPolicyArg::Keep => {
                        holon::client::wire::RemoveWorktreeBranchPolicy::Keep
                    }
                    holon::cli::RemoveWorktreeBranchPolicyArg::DeleteIfMerged => {
                        holon::client::wire::RemoveWorktreeBranchPolicy::DeleteIfMerged
                    }
                }),
                merged_into,
            };
            let result = client.remove_worktree(&agent, request).await?;
            emit_workspace_command_output(
                output,
                caller,
                &serde_json::to_value(&result)?,
                &workspace_result_text(&result.summary_text, "removed worktree"),
            )
        }
    }
}

fn emit_workspace_command_output(
    output: WorkspaceOutputFormat,
    caller: Option<&str>,
    value: &serde_json::Value,
    text_line: &str,
) -> Result<()> {
    match output {
        WorkspaceOutputFormat::Json => print_json(value),
        WorkspaceOutputFormat::Text => {
            println!("{text_line}");
            Ok(())
        }
        WorkspaceOutputFormat::Auto => {
            if caller.is_some() || !std::io::stdout().is_terminal() {
                print_json(value)
            } else {
                println!("{text_line}");
                Ok(())
            }
        }
    }
}

fn workspace_status_text(state: &holon::types::WorkspaceStateResult) -> String {
    match &state.active {
        Some(active) => format!(
            "agent {} active workspace {} ({} {}) at {}; {} attached, {} execution roots, {} occupancies",
            state.agent_id,
            active.workspace_id,
            workspace_projection_label(&active.projection_kind),
            workspace_access_label(&active.access_mode),
            active.execution_root.display(),
            state.workspaces.len(),
            state.execution_roots.len(),
            state.occupancies.len(),
        ),
        None => format!(
            "agent {} has no active workspace; {} attached, {} execution roots, {} occupancies",
            state.agent_id,
            state.workspaces.len(),
            state.execution_roots.len(),
            state.occupancies.len(),
        ),
    }
}

fn workspace_projection_label(
    kind: &holon::types::execution_types::WorkspaceProjectionKind,
) -> &'static str {
    match kind {
        holon::types::execution_types::WorkspaceProjectionKind::CanonicalRoot => "canonical_root",
        holon::types::execution_types::WorkspaceProjectionKind::GitWorktreeRoot => {
            "git_worktree_root"
        }
    }
}

fn workspace_access_label(
    mode: &holon::types::execution_types::WorkspaceAccessMode,
) -> &'static str {
    match mode {
        holon::types::execution_types::WorkspaceAccessMode::SharedRead => "shared_read",
        holon::types::execution_types::WorkspaceAccessMode::ExclusiveWrite => "exclusive_write",
    }
}

fn workspace_result_text(summary: &Option<String>, fallback: &str) -> String {
    summary.clone().unwrap_or_else(|| fallback.to_string())
}

fn ensure_exactly_one_selector(command: &str, selectors: &[bool]) -> Result<()> {
    let count = selectors.iter().filter(|selected| **selected).count();
    if count != 1 {
        return Err(clap::Error::raw(
            clap::error::ErrorKind::InvalidValue,
            format!(
                "{command} requires exactly one selector; provide exactly one of the mutually exclusive target options"
            ),
        )
        .into());
    }
    Ok(())
}

fn workspace_list_view<'a>(
    agent: Option<&'a str>,
    all: bool,
    caller: Option<&str>,
) -> Result<WorkspaceListView<'a>> {
    match (agent, all) {
        (Some(_), true) => anyhow::bail!("--agent and --all are mutually exclusive"),
        (Some(agent), false) => Ok(WorkspaceListView::Agent(agent)),
        (None, true) => Ok(WorkspaceListView::All),
        (None, false) if caller.is_some() => Ok(WorkspaceListView::Caller),
        (None, false) => anyhow::bail!("no current agent; choose --agent <ID> or --all"),
    }
}

#[cfg(test)]
#[test]
fn workspace_list_requires_an_explicit_view_without_a_caller() {
    let error = workspace_list_view(None, false, None).unwrap_err();
    assert!(error.to_string().contains("choose --agent <ID> or --all"));
    assert!(matches!(
        workspace_list_view(None, false, Some("a")).unwrap(),
        WorkspaceListView::Caller
    ));
    assert!(matches!(
        workspace_list_view(Some("b"), false, Some("a")).unwrap(),
        WorkspaceListView::Agent("b")
    ));
    assert!(matches!(
        workspace_list_view(None, true, None).unwrap(),
        WorkspaceListView::All
    ));
}

async fn handle_task_command(config: &AppConfig, command: TaskCommands) -> Result<()> {
    let client = LocalClient::new(config.clone())?;
    match command {
        TaskCommands::List { limit, agent } => {
            let agent = cli_target_agent(config, agent)?;
            print_json(&serde_json::to_value(
                client.agent_tasks(&agent, limit).await?,
            )?)
        }
        TaskCommands::Run {
            summary,
            cmd,
            workdir,
            shell,
            login,
            tty,
            yield_time_ms,
            max_output_tokens,
            agent,
        } => {
            let agent = cli_target_agent(config, agent)?;
            post_control_json(
                config,
                &format!("/control/agents/{agent}/tasks"),
                &CreateCommandTaskRequest {
                    summary,
                    cmd,
                    workdir,
                    shell,
                    login,
                    tty: Some(tty),
                    yield_time_ms,
                    max_output_tokens,
                    accepts_input: Some(false),
                    authority_class: Some(cli_authority_class()?),
                    invocation_context: cli_invocation_context()?,
                },
            )
            .await
        }
        TaskCommands::Status { task_id, agent } => {
            let agent = cli_target_agent(config, agent)?;
            print_json(&serde_json::to_value(
                client.task_status(&agent, &task_id).await?,
            )?)
        }
        TaskCommands::Input {
            task_id,
            text,
            agent,
        } => {
            let agent = cli_target_agent(config, agent)?;
            post_control_json(
                config,
                &format!("/control/agents/{agent}/tasks/{task_id}/input"),
                &TaskInputRequest {
                    text,
                    authority_class: Some(cli_authority_class()?),
                    invocation_context: cli_invocation_context()?,
                },
            )
            .await
        }
        TaskCommands::Stop { task_id, agent } => {
            let agent = cli_target_agent(config, agent)?;
            post_control_json(
                config,
                &format!("/control/agents/{agent}/tasks/{task_id}/stop"),
                &TaskStopRequest {
                    authority_class: Some(cli_authority_class()?),
                    invocation_context: cli_invocation_context()?,
                },
            )
            .await
        }
    }
}

async fn handle_timer_command(config: &AppConfig, command: TimerCommands) -> Result<()> {
    let client = LocalClient::new(config.clone())?;
    match command {
        TimerCommands::Create { options } => {
            if options.calendar_expression.is_some() && options.every_ms.is_some() {
                anyhow::bail!(
                    "--every-ms cannot be combined with --calendar-expression; \
                     provide either a calendar or relative schedule"
                );
            }
            let agent = options
                .agent
                .unwrap_or_else(|| config.default_agent_id.clone());
            print_json(&serde_json::to_value(
                client
                    .create_timer_with_request(
                        &agent,
                        &holon::client::wire::CreateTimerRequest {
                            duration_ms: options.after_ms,
                            interval_ms: options.every_ms,
                            calendar_expression: options.calendar_expression,
                            timezone: options.timezone,
                            title: options.title,
                            instruction: options.instruction,
                            summary: options.summary,
                            authority_class: Some(AuthorityClass::OperatorInstruction),
                        },
                    )
                    .await?,
            )?)
        }
        TimerCommands::List { limit, agent } => {
            let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
            print_json(&serde_json::to_value(client.timers(&agent, limit).await?)?)
        }
        TimerCommands::Get {
            timer_id,
            agent,
            output,
        } => handle_timer_get(config, &timer_id, agent, output).await,
        TimerCommands::Edit {
            timer_id,
            agent,
            content,
        } => {
            let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
            print_json(&serde_json::to_value(
                client
                    .edit_timer_content(&agent, &timer_id, &content.into_patch())
                    .await?,
            )?)
        }
        TimerCommands::Pause { timer_id, agent } => {
            let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
            print_json(&serde_json::to_value(
                client.pause_timer(&agent, &timer_id).await?,
            )?)
        }
        TimerCommands::Resume { timer_id, agent } => {
            let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
            print_json(&serde_json::to_value(
                client.resume_timer(&agent, &timer_id).await?,
            )?)
        }
        TimerCommands::Cancel { timer_id, agent } => {
            let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
            print_json(&serde_json::to_value(
                client.cancel_timer(&agent, &timer_id).await?,
            )?)
        }
    }
}

async fn handle_timer_get(
    config: &AppConfig,
    timer_id: &str,
    explicit_agent: Option<String>,
    output: TimerOutputFormat,
) -> Result<()> {
    let json_mode = timer_get_json_output(output, cli_caller_context_declared());
    let caller = match control_caller() {
        Ok(caller) => caller,
        Err(error) => {
            return report_timer_get_error(json_mode, "invalid_caller_context", &error, None);
        }
    };
    let agent = match cli_target_agent(config, explicit_agent) {
        Ok(agent) => agent,
        Err(error) => {
            return report_timer_get_error(json_mode, "invalid_caller_context", &error, None);
        }
    };
    let client = match LocalClient::new(config.clone())
        .and_then(|client| client.with_caller_agent_id(caller))
    {
        Ok(client) => client,
        Err(error) => {
            return report_timer_get_error(json_mode, "invalid_caller_context", &error, None);
        }
    };
    let timer = match client.timer(&agent, timer_id).await {
        Ok(timer) => timer,
        Err(error) => {
            return report_timer_get_error(
                json_mode,
                "timer_get_failed",
                &error,
                Some((&agent, timer_id)),
            );
        }
    };
    if json_mode {
        let value = serde_json::to_value(&timer)?;
        if output == TimerOutputFormat::Auto {
            println!("{}", serde_json::to_string(&value)?);
        } else {
            print_json(&value)?;
        }
    } else {
        print!("{}", render_timer_text(&timer));
    }
    Ok(())
}

fn timer_get_json_output(output: TimerOutputFormat, declared_context: bool) -> bool {
    match output {
        TimerOutputFormat::Json => true,
        TimerOutputFormat::Text => false,
        TimerOutputFormat::Auto => declared_context || !std::io::stdout().is_terminal(),
    }
}

fn cli_caller_context_declared() -> bool {
    use holon::types::{
        HOLON_CALLER_AGENT_ID_ENV, HOLON_CALLER_AUTHORITY_CLASS_ENV,
        HOLON_CALLER_SOURCE_ACTIVATION_ID_ENV, HOLON_CALLER_SOURCE_TASK_ID_ENV,
        HOLON_CALLER_SOURCE_TURN_ID_ENV, HOLON_CALLER_SOURCE_WORK_ITEM_ID_ENV,
    };
    [
        HOLON_CALLER_AGENT_ID_ENV,
        HOLON_CALLER_AUTHORITY_CLASS_ENV,
        HOLON_CALLER_SOURCE_TASK_ID_ENV,
        HOLON_CALLER_SOURCE_TURN_ID_ENV,
        HOLON_CALLER_SOURCE_WORK_ITEM_ID_ENV,
        HOLON_CALLER_SOURCE_ACTIVATION_ID_ENV,
    ]
    .into_iter()
    .any(|name| std::env::var_os(name).is_some())
}

fn report_timer_get_error(
    json_mode: bool,
    default_code: &str,
    error: &anyhow::Error,
    target: Option<(&str, &str)>,
) -> Result<()> {
    if !json_mode {
        eprintln!("Error: {error:#}");
        return Err(CliDiagnosticReported.into());
    }
    let http_error = error.downcast_ref::<LocalHttpError>();
    let code = http_error
        .and_then(|error| error.code.clone())
        .unwrap_or_else(|| default_code.to_string());
    let message = http_error
        .map(|error| error.message.clone())
        .unwrap_or_else(|| format!("{error:#}"));
    let retryable = http_error
        .and_then(|error| error.retryable)
        .unwrap_or(false);
    let mut details = serde_json::Map::new();
    if let Some(http_error) = http_error {
        details.insert("status".into(), serde_json::json!(http_error.status_code));
        details.insert("path".into(), serde_json::json!(http_error.path));
        if let Some(domain) = http_error.domain {
            details.insert("domain".into(), serde_json::to_value(domain)?);
        }
        if !http_error.context.is_empty() {
            details.insert("context".into(), serde_json::to_value(&http_error.context)?);
        }
        if !http_error.correlation.is_empty() {
            details.insert(
                "correlation".into(),
                serde_json::to_value(&http_error.correlation)?,
            );
        }
    }
    if let Some((agent_id, timer_id)) = target {
        details.insert("agent_id".into(), serde_json::json!(agent_id));
        details.insert("timer_id".into(), serde_json::json!(timer_id));
    }
    let mut payload = serde_json::Map::new();
    payload.insert("code".into(), serde_json::json!(code));
    payload.insert("message".into(), serde_json::json!(message));
    payload.insert("retryable".into(), serde_json::json!(retryable));
    payload.insert("details".into(), serde_json::Value::Object(details));
    if let Some(hint) = http_error.and_then(|error| error.hint.clone()) {
        payload.insert("recovery_hint".into(), serde_json::json!(hint));
    }
    eprintln!(
        "{}",
        serde_json::to_string(&serde_json::Value::Object(payload))?
    );
    Err(CliDiagnosticReported.into())
}

fn render_timer_text(timer: &holon::types::TimerRecord) -> String {
    use std::fmt::Write as _;
    let status = match timer.status {
        TimerStatus::Active => "active",
        TimerStatus::Paused => "paused",
        TimerStatus::Completed => "completed",
        TimerStatus::Cancelled => "cancelled",
    };
    let mut out = String::new();
    let _ = writeln!(out, "id: {}", timer.id);
    let _ = writeln!(out, "agent_id: {}", timer.agent_id);
    let _ = writeln!(out, "status: {status}");
    let schedule = match &timer.calendar {
        Some(calendar) => format!("calendar {} ({})", calendar.expression, calendar.timezone),
        None => match timer.interval_ms {
            Some(interval_ms) => format!("after {}ms, every {}ms", timer.duration_ms, interval_ms),
            None => format!("after {}ms", timer.duration_ms),
        },
    };
    let _ = writeln!(out, "schedule: {schedule}");
    let _ = writeln!(out, "repeat: {}", timer.repeat);
    let _ = writeln!(out, "created_at: {}", timer.created_at.to_rfc3339());
    let _ = writeln!(
        out,
        "next_fire_at: {}",
        timer
            .next_fire_at
            .map(|value| value.to_rfc3339())
            .unwrap_or_else(|| "null".into())
    );
    let _ = writeln!(
        out,
        "last_fired_at: {}",
        timer
            .last_fired_at
            .map(|value| value.to_rfc3339())
            .unwrap_or_else(|| "null".into())
    );
    let _ = writeln!(out, "fire_count: {}", timer.fire_count);
    if let Some(remaining) = timer.paused_remaining_ms {
        let _ = writeln!(out, "paused_remaining_ms: {remaining}");
    }
    if let Some(title) = &timer.content.title {
        let _ = writeln!(out, "title: {title}");
    }
    if let Some(instruction) = &timer.content.instruction {
        let _ = writeln!(out, "instruction: {instruction}");
    }
    out
}

async fn handle_work_item_command(config: &AppConfig, command: WorkItemCommands) -> Result<()> {
    let client = LocalClient::new(config.clone())?;
    match command {
        WorkItemCommands::List { limit, agent } => {
            let agent = cli_target_agent(config, agent)?;
            print_json(&serde_json::to_value(
                client.agent_work_items(&agent, limit).await?,
            )?)
        }
        WorkItemCommands::Get {
            work_item_id,
            agent,
        } => {
            let agent = cli_target_agent(config, agent)?;
            print_json(&serde_json::to_value(
                client.work_item(&agent, &work_item_id).await?,
            )?)
        }
        WorkItemCommands::Create { objective, agent } => {
            let agent = cli_target_agent(config, agent)?;
            post_control_json(
                config,
                &format!("/control/agents/{agent}/work-items"),
                &CreateWorkItemRequest {
                    objective,
                    authority_class: Some(cli_authority_class()?),
                    invocation_context: cli_invocation_context()?,
                },
            )
            .await
        }
        WorkItemCommands::Pick {
            work_item_id,
            reason,
            clear_blocker,
            agent,
        } => {
            let agent = cli_target_agent(config, agent)?;
            post_control_json(
                config,
                &format!("/control/agents/{agent}/work-items/{work_item_id}/pick"),
                &PickWorkItemRequest {
                    reason,
                    clear_blocker,
                    authority_class: Some(cli_authority_class()?),
                    invocation_context: cli_invocation_context()?,
                },
            )
            .await
        }
        WorkItemCommands::Update {
            work_item_id,
            objective,
            plan_status,
            todo_json,
            blocked_by_json,
            recheck_after,
            agent,
        } => {
            let agent = cli_target_agent(config, agent)?;
            let plan_status = plan_status
                .map(|value| parse_work_item_plan_status(&value))
                .transpose()?;
            let todo_list = todo_json
                .map(|value| serde_json::from_str::<Vec<TodoItem>>(&value))
                .transpose()
                .context("--todo-json must contain a JSON array of todo items")?;
            let blocked_by = blocked_by_json
                .map(|value| serde_json::from_str::<serde_json::Value>(&value))
                .transpose()
                .context("--blocked-by-json must contain valid JSON")?;
            post_control_json(
                config,
                &format!("/control/agents/{agent}/work-items/{work_item_id}"),
                &UpdateWorkItemRequest {
                    objective,
                    plan_status,
                    todo_list,
                    blocked_by,
                    recheck_after: recheck_after.map(Some),
                    authority_class: Some(cli_authority_class()?),
                    invocation_context: cli_invocation_context()?,
                },
            )
            .await
        }
        WorkItemCommands::Complete {
            work_item_id,
            report,
            report_file,
            agent,
        } => {
            let agent = cli_target_agent(config, agent)?;
            let report_text = read_report_input(report, report_file)?;
            post_control_json(
                config,
                &format!("/control/agents/{agent}/work-items/{work_item_id}/complete"),
                &CompleteWorkItemRequest {
                    report_text,
                    authority_class: Some(cli_authority_class()?),
                    invocation_context: cli_invocation_context()?,
                },
            )
            .await
        }
    }
}

fn cli_target_agent(config: &AppConfig, explicit: Option<String>) -> Result<String> {
    let context = cli_invocation_context()?;
    if let Some(agent) = explicit {
        return Ok(agent);
    }
    Ok(context
        .map(|context| context.caller_agent_id)
        .unwrap_or_else(|| config.default_agent_id.clone()))
}

fn cli_agent_list_parent(parent: String, caller: Option<&str>) -> Result<String> {
    if parent == "self" {
        return caller
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("--parent self requires agent mode"));
    }
    holon::types::ids::validate_agent_id_format(&parent)?;
    Ok(parent)
}

async fn handle_queue_command(config: &AppConfig, command: QueueCommands) -> Result<()> {
    use holon::client::wire::QueueDispositionsQuery;
    use holon::types::QueueDisposition;

    let client = LocalClient::new(config.clone())?.with_caller_agent_id(control_caller()?)?;
    match command {
        QueueCommands::Dispositions {
            agent,
            disposition,
            include_acknowledged,
            cursor,
            limit,
        } => {
            let query = QueueDispositionsQuery {
                disposition: disposition.map(|filter| match filter {
                    QueueDispositionFilter::Degraded => QueueDisposition::Degraded,
                    QueueDispositionFilter::DeadLettered => QueueDisposition::DeadLettered,
                }),
                include_acknowledged,
                cursor,
                limit,
            };
            let page = client.queue_dispositions(&agent, &query).await?;
            print_json(&serde_json::to_value(page)?)
        }
        QueueCommands::DeadLetter {
            command:
                DeadLetterCommands::Ack {
                    agent,
                    incarnation,
                    message_id,
                },
        } => {
            client
                .acknowledge_queue_dead_letter(&agent, &message_id, incarnation)
                .await?;
            print_json(&serde_json::json!({"acknowledged": true}))
        }
    }
}

async fn control_target(
    client: &LocalClient,
    explicit_agent: Option<&str>,
    caller: Option<&str>,
) -> Result<String> {
    let agent_id = match explicit_agent.or(caller) {
        Some(agent) => agent.to_owned(),
        None => client
            .configured_default_agent_id()
            .await?
            .ok_or_else(|| anyhow!("no default agent configured; create an agent first"))?,
    };
    holon::types::ids::validate_agent_id_format(&agent_id)?;
    Ok(agent_id)
}

fn control_caller_context() -> Result<(Option<AgentInvocationContext>, AuthorityClass)> {
    use holon::types::{
        ids::validate_agent_id_format, HOLON_CALLER_AGENT_ID_ENV, HOLON_CALLER_AUTHORITY_CLASS_ENV,
        HOLON_CALLER_SOURCE_ACTIVATION_ID_ENV, HOLON_CALLER_SOURCE_TASK_ID_ENV,
        HOLON_CALLER_SOURCE_TURN_ID_ENV, HOLON_CALLER_SOURCE_WORK_ITEM_ID_ENV,
    };
    // The shared context parser treats some present but invalid values as
    // absent. Control commands must never turn such a declaration into operator
    // mode (or silently discard malformed optional provenance).
    for name in [
        HOLON_CALLER_AGENT_ID_ENV,
        HOLON_CALLER_AUTHORITY_CLASS_ENV,
        HOLON_CALLER_SOURCE_TASK_ID_ENV,
        HOLON_CALLER_SOURCE_TURN_ID_ENV,
        HOLON_CALLER_SOURCE_WORK_ITEM_ID_ENV,
        HOLON_CALLER_SOURCE_ACTIVATION_ID_ENV,
    ] {
        if let Some(raw) = std::env::var_os(name) {
            let value = raw
                .to_str()
                .filter(|value| {
                    !value.is_empty()
                        && *value == value.trim()
                        && !value.chars().any(char::is_control)
                })
                .ok_or_else(|| anyhow!("invalid control caller context: {name}"))?;
            if name == HOLON_CALLER_AGENT_ID_ENV {
                validate_agent_id_format(value)
                    .map_err(|_| anyhow!("invalid control caller context: {name}"))?;
            }
        }
    }

    let context = cli_invocation_context().map_err(|_| {
        anyhow!(
            "invalid control caller context: check {HOLON_CALLER_AGENT_ID_ENV} \
             and {HOLON_CALLER_AUTHORITY_CLASS_ENV}"
        )
    })?;
    let authority_class = authority_class_for_cli_context(context.clone())?;
    Ok((context, authority_class))
}

fn control_caller() -> Result<Option<String>> {
    let (context, _) = control_caller_context()?;
    Ok(context.map(|context| context.caller_agent_id))
}

fn cli_invocation_context() -> Result<Option<AgentInvocationContext>> {
    AgentInvocationContext::from_env().map_err(|error| anyhow!(error))
}

fn cli_authority_class() -> Result<AuthorityClass> {
    authority_class_for_cli_context(cli_invocation_context()?)
}

fn authority_class_for_cli_context(
    context: Option<AgentInvocationContext>,
) -> Result<AuthorityClass> {
    match context {
        Some(context) => context.inherited_authority_class.ok_or_else(|| {
            anyhow!(
                "agent invocation context is missing {HOLON_CALLER_AUTHORITY_CLASS_ENV}; \
                 refusing to fall back to operator authority"
            )
        }),
        None => Ok(AuthorityClass::OperatorInstruction),
    }
}

fn parse_work_item_plan_status(value: &str) -> Result<WorkItemPlanStatus> {
    match value.trim().to_ascii_lowercase().as_str() {
        "draft" => Ok(WorkItemPlanStatus::Draft),
        "ready" => Ok(WorkItemPlanStatus::Ready),
        "needs_input" | "needs-input" => Ok(WorkItemPlanStatus::NeedsInput),
        _ => Err(anyhow!(
            "invalid --plan-status {value:?}; expected draft, ready, or needs_input"
        )),
    }
}

fn read_report_input(report: Option<String>, report_file: Option<PathBuf>) -> Result<String> {
    if let Some(report) = report {
        return Ok(report);
    }
    let Some(path) = report_file else {
        return Err(anyhow!(
            "one of --report or --report-file <path|-> is required"
        ));
    };
    if path == Path::new("-") {
        let mut report = String::new();
        std::io::stdin().read_to_string(&mut report)?;
        return Ok(report);
    }
    fs::read_to_string(&path)
        .with_context(|| format!("failed to read completion report {}", path.display()))
}

fn agent_create_request(options: AgentCreateOptions) -> Result<http::CreateAgentRequest> {
    use holon::types::{AgentExecutionDriver, AgentExecutionDriverKind};

    if options.driver != Some(AgentDriverArg::Acp)
        && (options.harness_profile.is_some()
            || options.acp_role.is_some()
            || options.acp_model.is_some())
    {
        return Err(clap::Error::raw(
            clap::error::ErrorKind::ArgumentConflict,
            "--harness-profile, --acp-role and --acp-model require --driver acp",
        )
        .into());
    }

    Ok(http::CreateAgentRequest {
        authority_class: Some(AuthorityClass::OperatorInstruction),
        name: None,
        template: options.template,
        execution_driver: options.driver.map(|driver| AgentExecutionDriver {
            kind: match driver {
                AgentDriverArg::Native => AgentExecutionDriverKind::Native,
                AgentDriverArg::Acp => AgentExecutionDriverKind::Acp,
            },
            harness_profile: options.harness_profile,
            role: options.acp_role,
        }),
        acp_model: options.acp_model,
        // One-time hint so the new agent's first default reply
        // follows the creator's locale.
        initial_response_language: holon::agent_locale::detect_response_language(),
    })
}

async fn handle_agent_command(config: &AppConfig, command: Option<AgentCommands>) -> Result<()> {
    match command {
        None | Some(AgentCommands::List { parent: None }) => {
            let client =
                LocalClient::new(config.clone())?.with_caller_agent_id(control_caller()?)?;
            print_json(&serde_json::to_value(client.list_agent_entries().await?)?)
        }
        Some(AgentCommands::List {
            parent: Some(parent),
        }) => {
            let caller = control_caller()?;
            let parent = cli_agent_list_parent(parent, caller.as_deref())?;
            let client = LocalClient::new(config.clone())?.with_caller_agent_id(caller)?;
            print_json(&serde_json::to_value(
                client.list_agent_entries_for_parent(&parent).await?,
            )?)
        }
        Some(AgentCommands::Get { agent_id, detail }) => {
            let agent = cli_target_agent(config, agent_id)?;
            let client = LocalClient::new(config.clone())?;
            match detail {
                AgentDetailArg::Compact => print_json(&serde_json::to_value(
                    client.get_agent_compact(&agent).await?,
                )?),
                #[allow(deprecated)] // CLI keeps serving full during the deprecation window (#5336)
                AgentDetailArg::Full => {
                    warn_deprecated_agent_detail_full();
                    print_json(&serde_json::to_value(client.get_agent(&agent).await?)?)
                }
            }
        }
        Some(AgentCommands::Status { agent_id, detail }) => {
            let agent = agent_id.unwrap_or_else(|| config.default_agent_id.clone());
            let client = LocalClient::new(config.clone())?;
            let status = match detail {
                AgentDetailArg::Compact => client
                    .agent_status_compact(&agent)
                    .await
                    .and_then(|summary| serde_json::to_value(summary).map_err(Into::into)),
                #[allow(deprecated)] // CLI keeps serving full during the deprecation window (#5336)
                AgentDetailArg::Full => {
                    warn_deprecated_agent_detail_full();
                    client
                        .agent_status(&agent)
                        .await
                        .and_then(|summary| serde_json::to_value(summary).map_err(Into::into))
                }
            };
            match status {
                Ok(summary) => print_json(&summary),
                Err(err) => {
                    // If the agent is being deleted, show deletion status as JSON instead.
                    if let Some(http_err) = err.downcast_ref::<LocalHttpError>() {
                        if http_err.has_code("agent_deleting") || http_err.has_code("agent_deleted")
                        {
                            let deletion = client.get_agent_deletion_status(&agent).await?;
                            return print_json(&serde_json::to_value(&deletion)?);
                        }
                    }
                    Err(err)
                }
            }
        }
        Some(AgentCommands::Delete {
            agent_id,
            yes,
            dry_run,
            force,
            reason,
            confirmation_token,
            from_policy_version,
            target_policy_version,
            no_archive,
            expected_incarnation,
            cascade_supervised_children,
            archive,
            wait,
            timeout,
            resolve,
            deletion_id,
            execution_root_id,
            json,
        }) => {
            handle_agent_delete(
                config,
                &agent_id,
                yes,
                dry_run,
                force,
                reason,
                confirmation_token,
                from_policy_version,
                target_policy_version,
                no_archive,
                expected_incarnation,
                cascade_supervised_children,
                archive,
                wait,
                timeout,
                resolve,
                deletion_id,
                execution_root_id,
                json,
            )
            .await
        }
        Some(AgentCommands::Deletions {
            status,
            json,
            resources,
            include_incomplete,
            execution_root_id,
            deletion_id,
            incarnation,
            retry_root,
            expected_version,
        }) => {
            if !resources {
                if let Some(deletion_id) = deletion_id {
                    return handle_agent_deletion_record(config, &deletion_id, json).await;
                }
                return handle_agent_deletions(config, status, json).await;
            }
            let client = LocalClient::new(config.clone())?;
            if let Some(execution_root_id) = retry_root {
                let request = holon::client::wire::RetryDeletionResource {
                    deletion_id: deletion_id.context("missing original deletion id")?,
                    incarnation: incarnation.context("missing original incarnation")?,
                    execution_root_id,
                    expected_version: expected_version
                        .context("missing expected resource version")?,
                };
                return print_json(&client.retry_deletion_resource(&request).await?);
            }
            if deletion_id.is_some() != incarnation.is_some() {
                anyhow::bail!(
                    "--resources history lookup requires both --deletion-id and --incarnation"
                );
            }
            let resources = client
                .deletion_resources_filtered(
                    deletion_id.as_deref().zip(incarnation),
                    include_incomplete,
                    execution_root_id.as_deref(),
                )
                .await?;
            if json {
                return print_json(&serde_json::to_value(resources)?);
            }
            for entry in resources {
                eprintln!(
                    "{} incarnation={} root={} version={} status={} reason={} basis={} identity={}/{} completed={} disposal_allowed={}{} next: {}",
                    entry.deletion_id,
                    entry.incarnation,
                    entry.execution_root_id,
                    entry.version,
                    entry.status,
                    entry.reason.as_deref().unwrap_or("-"),
                    entry.evidence_basis.as_deref().unwrap_or("-"),
                    entry.identity_status.as_deref().unwrap_or("unknown"),
                    entry.identity_phase.as_deref().unwrap_or("-"),
                    entry.identity_completed,
                    entry.disposal_allowed,
                    entry
                        .identity_blocker
                        .as_deref()
                        .map(|b| format!(" identity_blocker={b}"))
                        .unwrap_or_default(),
                    entry.next_step
                );
            }
            Ok(())
        }
        Some(AgentCommands::Create { agent_id, options }) => {
            post_control_json(
                config,
                &format!("/control/agents/{agent_id}/create"),
                &agent_create_request(options)?,
            )
            .await
        }
        Some(AgentCommands::Repair { agent_id }) => {
            let client = LocalClient::new(config.clone())?;
            let repair = client.repair_agent(&agent_id).await?;
            let detail = match repair.job_id {
                Some(job_id) => client
                    .wait_for_agent_bootstrap_job(&agent_id, &job_id)
                    .await?
                    .unwrap_or(repair.detail),
                None => repair.detail,
            };
            print_json(&serde_json::to_value(detail)?)
        }
        Some(AgentCommands::Rename { agent_id, name }) => {
            // Agent-mode renames carry the ambient caller so the rename audit
            // keeps a caller trace (#5180); control auth stays the gate.
            let context = cli_invocation_context()?;
            let caller_agent_id = context.map(|context| context.caller_agent_id).or_else(|| {
                std::env::var("HOLON_AGENT_ID")
                    .ok()
                    .filter(|id| !id.trim().is_empty())
            });
            let agent_id = agent_id.filter(|id| id != "self");
            if agent_id.is_none() && caller_agent_id.is_none() {
                anyhow::bail!("agent rename requires an explicit Agent ID outside an Agent shell");
            }
            let agent_id = cli_target_agent(config, agent_id.or_else(|| caller_agent_id.clone()))?;
            let client = LocalClient::new(config.clone())?.with_caller_agent_id(caller_agent_id)?;
            let detail = client.rename_agent(&agent_id, &name).await?;
            print_json(&serde_json::to_value(detail)?)
        }
        Some(AgentCommands::Promote { agent_id, name }) => {
            // Peer control-plane contract (#5572): explicit target is authoritative;
            // declared caller context is trace-only and malformed declarations fail closed.
            let caller_agent_id = control_caller()?;
            holon::types::ids::validate_agent_id_format(&agent_id)?;
            let client = LocalClient::new(config.clone())?.with_caller_agent_id(caller_agent_id)?;
            let response = client
                .promote_agent(
                    &agent_id,
                    &holon::client::wire::PromoteAgentRequest {
                        name,
                        expected_incarnation: None,
                        expected_supervision_id: None,
                    },
                )
                .await?;
            print_json(&serde_json::to_value(response)?)
        }
        Some(AgentCommands::Start { agent_id }) => {
            control_agent_lifecycle(config, agent_id, ControlAction::Start).await
        }
        Some(AgentCommands::Stop { agent_id }) => {
            control_agent_lifecycle(config, agent_id, ControlAction::Stop).await
        }
        Some(AgentCommands::Abort { agent_id }) => {
            let agent = agent_id.unwrap_or_else(|| config.default_agent_id.clone());
            post_control_json(
                config,
                &format!("/control/agents/{agent}/current-run/abort"),
                &http::AbortCurrentRunRequest {
                    run_id: None,
                    mode: Some("stop_after_abort".into()),
                    authority_class: Some(AuthorityClass::OperatorInstruction),
                },
            )
            .await
        }
        Some(AgentCommands::Timezone { command }) => {
            let caller = control_caller()?;
            let client = LocalClient::new(config.clone())?.with_caller_agent_id(caller.clone())?;
            let target = |explicit: Option<String>| -> Result<String> {
                let id = explicit
                    .or_else(|| caller.clone())
                    .unwrap_or_else(|| config.default_agent_id.clone());
                holon::types::ids::validate_agent_id_format(&id)?;
                Ok(id)
            };
            match command {
                holon::cli::AgentTimezoneCommands::Get { agent_id } => {
                    let agent = target(agent_id)?;
                    print_json(&client.agent_timezone(&agent).await?)
                }
                holon::cli::AgentTimezoneCommands::Set { timezone, agent_id } => {
                    let agent = target(agent_id)?;
                    print_json(&client.set_agent_timezone(&agent, timezone).await?)
                }
                holon::cli::AgentTimezoneCommands::Clear { agent_id } => {
                    let agent = target(agent_id)?;
                    print_json(&client.clear_agent_timezone(&agent).await?)
                }
            }
        }
        Some(AgentCommands::Model { command }) => {
            let client = LocalClient::new(config.clone())?;
            match command {
                AgentModelCommands::Get { agent_id } => {
                    let agent = agent_id.unwrap_or_else(|| config.default_agent_id.clone());
                    let model = client.agent_model(&agent).await?;
                    print_json(&serde_json::to_value(&model)?)
                }
                AgentModelCommands::Set {
                    model,
                    agent_id,
                    reasoning_effort,
                    service_tier,
                } => {
                    let agent = agent_id.unwrap_or_else(|| config.default_agent_id.clone());
                    // Read-modify-write: omitted flags keep the current
                    // override values so switching models no longer silently
                    // clears them (#4363).
                    let current = client.agent_model(&agent).await?;
                    let (effort, effort_cleared) = holon::cli::resolve_effort_override(
                        reasoning_effort.as_deref(),
                        current.override_reasoning_effort.as_deref(),
                    );
                    let (tier, tier_cleared) = holon::cli::resolve_tier_override(
                        service_tier.as_deref(),
                        current.override_service_tier,
                    )
                    .map_err(|error| anyhow::anyhow!(error))?;
                    let result = client
                        .set_agent_model_override(&agent, model, effort, tier)
                        .await?;
                    if effort_cleared {
                        eprintln!("Cleared reasoning_effort override for agent {agent}");
                    }
                    if tier_cleared {
                        eprintln!("Cleared service_tier override for agent {agent}");
                    }
                    print_json(&result)
                }
                AgentModelCommands::Clear { agent_id } => {
                    let agent = agent_id.unwrap_or_else(|| config.default_agent_id.clone());
                    print_json(&client.clear_agent_model_override(&agent).await?)
                }
            }
        }
        Some(AgentCommands::AcpModel { command }) => {
            let caller = control_caller()?;
            let client = LocalClient::new(config.clone())?.with_caller_agent_id(caller.clone())?;
            let target = |explicit: Option<String>| -> Result<String> {
                let id = explicit
                    .or_else(|| caller.clone())
                    .unwrap_or_else(|| config.default_agent_id.clone());
                holon::types::ids::validate_agent_id_format(&id)?;
                Ok(id)
            };
            match command {
                AgentAcpModelCommands::Get { agent_id } => {
                    let agent = target(agent_id)?;
                    let snapshot = client.agent_state_snapshot(&agent).await?;
                    let acp_model = snapshot.agent.agent.acp_model.ok_or_else(|| {
                        anyhow::anyhow!("agent `{agent}` does not use an ACP execution driver")
                    })?;
                    print_json(&serde_json::to_value(acp_model)?)
                }
                AgentAcpModelCommands::Set {
                    agent_id,
                    model,
                    thinking_level,
                } => {
                    if model.is_none() && thinking_level.is_none() {
                        anyhow::bail!("at least one of --model or --thinking-level is required");
                    }
                    let agent = target(agent_id)?;
                    print_json(
                        &client
                            .set_agent_acp_model(&agent, model, thinking_level)
                            .await?,
                    )
                }
                AgentAcpModelCommands::Clear {
                    agent_id,
                    target: clear_target,
                } => {
                    let agent = target(agent_id)?;
                    let wire_target = clear_target.map(|t| match t {
                        AcpModelClearTargetArg::All => {
                            holon::client::wire::AcpModelClearTarget::All
                        }
                        AcpModelClearTargetArg::Model => {
                            holon::client::wire::AcpModelClearTarget::Model
                        }
                        AcpModelClearTargetArg::ThinkingLevel => {
                            holon::client::wire::AcpModelClearTarget::ThinkingLevel
                        }
                    });
                    print_json(&client.clear_agent_acp_model(&agent, wire_target).await?)
                }
                AgentAcpModelCommands::Refresh { agent_id } => {
                    let agent = target(agent_id)?;
                    print_json(&client.refresh_agent_acp_models(&agent).await?)
                }
            }
        }
        Some(AgentCommands::Trigger { command }) => handle_agent_trigger(config, command).await,
        Some(AgentCommands::ResetCallback { agent }) => {
            eprintln!(
                "warning: `holon agent reset-callback` is deprecated; use `holon inbox webhook rotate` instead."
            );
            // Keep the legacy configured target for context-free invocations.
            let agent = match cli_invocation_context()? {
                None => Some(agent.unwrap_or_else(|| config.default_agent_id.clone())),
                Some(_) => agent,
            };
            handle_agent_trigger(config, AgentTriggerCommands::Rotate { agent }).await
        }
        Some(AgentCommands::Send {
            target_agent_id,
            message,
            stdin,
            from,
            forward,
            reply_context_id,
            correlation_id,
            idempotency_key,
            output,
        }) => {
            handle_agent_send(
                config,
                target_agent_id,
                message,
                stdin,
                from,
                forward,
                reply_context_id,
                correlation_id,
                idempotency_key,
                output,
            )
            .await
        }
        Some(AgentCommands::Invoke {
            message,
            stdin,
            from,
            agent,
            new_subagent,
            reply_timeout_ms,
            template,
            name,
            workspace_mode,
            model,
            driver,
            acp_profile,
            acp_role,
            acp_model,
            output,
        }) => {
            handle_agent_invoke(
                config,
                message,
                stdin,
                from,
                agent,
                new_subagent,
                reply_timeout_ms,
                template,
                name,
                workspace_mode,
                model,
                driver,
                acp_profile,
                acp_role,
                acp_model,
                output,
            )
            .await
        }
        Some(AgentCommands::Enqueue {
            text,
            stdin,
            agent,
            priority,
            output,
        }) => handle_agent_enqueue(config, text, stdin, agent, priority, output).await,
    }
}

/// Stderr-only deprecation notice for `--detail full` (#5336).
///
/// The full `AgentSummary` read model is unbounded on agents with large
/// history queues. The CLI still serves it during the deprecation window, so
/// this notice must stay on stderr and leave the JSON stdout untouched.
fn warn_deprecated_agent_detail_full() {
    eprintln!(
        "warning: `--detail full` is deprecated (#5336) and will be removed in a future \
         breaking release; the full AgentSummary is still returned during the \
         deprecation window. Prefer the default compact output plus dedicated \
         queries: `holon agent model get`, agent state, tasks, work-items, \
         timers, briefs. Migration notes: docs/website/reference/full-status-deprecation.md"
    );
}

fn read_cli_text_input(inline: Option<String>, stdin: bool, label: &str) -> Result<String> {
    let text = if stdin {
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        buf
    } else if let Some(text) = inline {
        text
    } else {
        return Err(clap::Error::raw(
            clap::error::ErrorKind::MissingRequiredArgument,
            format!("provide {label} or pass --stdin"),
        )
        .into());
    };
    if text.trim().is_empty() {
        return Err(clap::Error::raw(
            clap::error::ErrorKind::InvalidValue,
            format!("{label} must not be empty"),
        )
        .into());
    }
    Ok(text)
}

fn emit_agent_command_output(
    output: AgentOutputFormat,
    agent_mode: bool,
    value: &serde_json::Value,
    text_line: &str,
) -> Result<()> {
    match output {
        AgentOutputFormat::Json => print_json(value),
        AgentOutputFormat::Text => {
            println!("{text_line}");
            Ok(())
        }
        AgentOutputFormat::Auto => {
            if agent_mode || !std::io::stdout().is_terminal() {
                print_json(value)
            } else {
                println!("{text_line}");
                Ok(())
            }
        }
    }
}

fn parse_invoke_model_spec(spec: &str) -> Result<holon::types::AgentModelRequest> {
    let route = holon::config::ModelRouteRef::parse_compatible(spec).map_err(|error| {
        clap::Error::raw(
            clap::error::ErrorKind::InvalidValue,
            format!("invalid --model {spec:?}: {error}"),
        )
    })?;
    let model_ref = route.model_ref();
    Ok(holon::types::AgentModelRequest {
        provider: model_ref.provider.as_str().to_string(),
        model: model_ref.model,
        reasoning_effort: None,
        temperature: None,
        max_output_tokens: None,
        allow_fallback: None,
    })
}

#[allow(clippy::too_many_arguments)]
async fn handle_agent_send(
    config: &AppConfig,
    target_agent_id: String,
    message: Option<String>,
    stdin: bool,
    from: Option<String>,
    forward: bool,
    reply_context_id: Option<String>,
    correlation_id: Option<String>,
    idempotency_key: Option<String>,
    output: AgentOutputFormat,
) -> Result<()> {
    let (invocation_context, authority_class) = control_caller_context()?;
    let caller_id = invocation_context
        .as_ref()
        .map(|ctx| ctx.caller_agent_id.clone());
    let message = read_cli_text_input(message, stdin, "message")?;
    holon::types::ids::validate_agent_id_format(&target_agent_id)?;
    let client = LocalClient::new(config.clone())?.with_caller_agent_id(caller_id.clone())?;
    let sender_agent_id = control_target(&client, from.as_deref(), caller_id.as_deref()).await?;
    let receipt = client
        .send_agent_message(
            &sender_agent_id,
            &holon::client::wire::ControlAgentSendMessageRequest {
                target_agent_id,
                message,
                forward,
                reply_context_id,
                correlation_id,
                idempotency_key,
                authority_class: Some(authority_class),
                invocation_context: invocation_context.clone(),
            },
        )
        .await?;
    let summary = if receipt.idempotent_replay {
        format!(
            "replayed message delivery {} for agent {}",
            receipt.delivery_id, receipt.target_agent_id
        )
    } else {
        format!(
            "accepted message delivery {} for agent {}",
            receipt.delivery_id, receipt.target_agent_id
        )
    };
    emit_agent_command_output(
        output,
        invocation_context.is_some(),
        &serde_json::to_value(&receipt)?,
        &summary,
    )
}

#[allow(clippy::too_many_arguments)]
async fn handle_agent_invoke(
    config: &AppConfig,
    message: Option<String>,
    stdin: bool,
    from: Option<String>,
    agent: Option<String>,
    new_subagent: bool,
    reply_timeout_ms: Option<u64>,
    template: Option<String>,
    name: Option<String>,
    workspace_mode: Option<AgentWorkspaceModeArg>,
    model: Option<String>,
    driver: Option<AgentDriverArg>,
    acp_profile: Option<String>,
    acp_role: Option<String>,
    acp_model: Option<String>,
    output: AgentOutputFormat,
) -> Result<()> {
    let (invocation_context, authority_class) = control_caller_context()?;
    let caller_id = invocation_context
        .as_ref()
        .map(|ctx| ctx.caller_agent_id.clone());
    if driver != Some(AgentDriverArg::Acp)
        && (acp_profile.is_some() || acp_role.is_some() || acp_model.is_some())
    {
        return Err(clap::Error::raw(
            clap::error::ErrorKind::ArgumentConflict,
            "--acp-profile, --acp-role and --acp-model require --driver acp",
        )
        .into());
    }
    if driver == Some(AgentDriverArg::Acp) && model.is_some() {
        return Err(clap::Error::raw(
            clap::error::ErrorKind::ArgumentConflict,
            "--model cannot be combined with --driver acp; use --acp-model instead",
        )
        .into());
    }
    let initial_message = read_cli_text_input(message, stdin, "message")?;
    let target = if new_subagent {
        let model = model.as_deref().map(parse_invoke_model_spec).transpose()?;
        let workspace_mode = match workspace_mode {
            Some(AgentWorkspaceModeArg::Worktree) => {
                holon::types::ChildAgentWorkspaceMode::Worktree
            }
            Some(AgentWorkspaceModeArg::Inherit) | None => {
                holon::types::ChildAgentWorkspaceMode::Inherit
            }
        };
        let execution_driver =
            driver.map(
                |driver| holon::client::wire::ControlAgentExecutionDriverInput {
                    kind: match driver {
                        AgentDriverArg::Native => "native".to_string(),
                        AgentDriverArg::Acp => "acp".to_string(),
                    },
                    harness_profile: acp_profile,
                    role: acp_role,
                    model: acp_model,
                },
            );
        holon::client::wire::ControlAgentInvokeTarget::NewSubagent {
            template,
            name,
            workspace_mode,
            model,
            execution_driver,
        }
    } else {
        let target_agent_id = agent.ok_or_else(|| {
            clap::Error::raw(
                clap::error::ErrorKind::MissingRequiredArgument,
                "provide --agent <target_agent_id> or --new-subagent",
            )
        })?;
        holon::types::ids::validate_agent_id_format(&target_agent_id)?;
        holon::client::wire::ControlAgentInvokeTarget::ExistingAgent {
            agent_id: target_agent_id,
            reply_timeout_ms,
        }
    };
    let client = LocalClient::new(config.clone())?.with_caller_agent_id(caller_id.clone())?;
    let caller_agent_id = control_target(&client, from.as_deref(), caller_id.as_deref()).await?;
    let receipt = client
        .invoke_agent(
            &caller_agent_id,
            &holon::client::wire::ControlAgentInvokeRequest {
                target,
                initial_message,
                authority_class: Some(authority_class),
                invocation_context: invocation_context.clone(),
            },
        )
        .await?;
    let summary = format!(
        "invoked agent {}; task_id={}",
        receipt.agent_id, receipt.task_handle.task_id
    );
    emit_agent_command_output(
        output,
        invocation_context.is_some(),
        &serde_json::to_value(&receipt)?,
        &summary,
    )
}

async fn handle_agent_enqueue(
    config: &AppConfig,
    text: Option<String>,
    stdin: bool,
    agent: Option<String>,
    priority: AgentEnqueuePriorityArg,
    output: AgentOutputFormat,
) -> Result<()> {
    let (invocation_context, authority_class) = control_caller_context()?;
    let caller_id = invocation_context
        .as_ref()
        .map(|ctx| ctx.caller_agent_id.clone());
    let text = read_cli_text_input(text, stdin, "text")?;
    let priority = match priority {
        AgentEnqueuePriorityArg::Interject => holon::types::Priority::Interject,
        AgentEnqueuePriorityArg::Next => holon::types::Priority::Next,
        AgentEnqueuePriorityArg::Normal => holon::types::Priority::Normal,
        AgentEnqueuePriorityArg::Background => holon::types::Priority::Background,
    };
    let client = LocalClient::new(config.clone())?.with_caller_agent_id(caller_id.clone())?;
    let target_agent_id = control_target(&client, agent.as_deref(), caller_id.as_deref()).await?;
    let result = client
        .enqueue_agent_followup(
            &target_agent_id,
            &holon::client::wire::ControlAgentEnqueueRequest {
                text,
                priority: Some(priority),
                authority_class: Some(authority_class),
                invocation_context: invocation_context.clone(),
            },
        )
        .await?;
    let summary = result
        .summary_text
        .clone()
        .unwrap_or_else(|| format!("enqueued follow-up: {}", result.follow_up_text));
    emit_agent_command_output(
        output,
        invocation_context.is_some(),
        &serde_json::to_value(&result)?,
        &summary,
    )
}

async fn control_agent_lifecycle(
    config: &AppConfig,
    agent_id: Option<String>,
    action: ControlAction,
) -> Result<()> {
    let agent = agent_id.unwrap_or_else(|| config.default_agent_id.clone());
    let client = LocalClient::new(config.clone())?;
    print_json(&client.control_agent(&agent, action).await?)
}

#[allow(clippy::too_many_arguments)]
async fn handle_agent_delete(
    config: &AppConfig,
    agent_id: &str,
    yes: bool,
    dry_run: bool,
    force: bool,
    reason: Option<String>,
    confirmation_token: Option<String>,
    from_policy_version: Option<u32>,
    target_policy_version: Option<u32>,
    no_archive: bool,
    expected_incarnation: Option<u64>,
    cascade_supervised_children: bool,
    archive: bool,
    wait: bool,
    timeout: Option<u64>,
    resolve: Option<DeletionResolveDecision>,
    deletion_id: Option<String>,
    execution_root_id: Option<String>,
    json: bool,
) -> Result<()> {
    if let Some(decision) = resolve {
        return handle_agent_deletion_resolution(
            config,
            agent_id,
            decision,
            dry_run,
            reason,
            confirmation_token,
            from_policy_version,
            target_policy_version,
            expected_incarnation,
            deletion_id,
            execution_root_id,
            json,
        )
        .await;
    }
    if !force && (reason.is_some() || confirmation_token.is_some()) {
        anyhow::bail!(
            "--reason and --confirmation-token require --force or --resolve migrate-handoff-policy"
        );
    }
    // Fail closed on a malformed ambient caller context before any control
    // request leaves this process (#4845). The declaration is advisory and
    // never authorizes; control-plane authentication stays the only source.
    let context = cli_invocation_context()?;
    let client = LocalClient::new(config.clone())?.with_caller_agent_id(
        context
            .as_ref()
            .map(|context| context.caller_agent_id.clone()),
    )?;

    if force {
        if dry_run {
            let response = client
                .preview_force_delete_agent(
                    agent_id,
                    expected_incarnation,
                    cascade_supervised_children,
                    no_archive,
                )
                .await?;
            if json {
                return print_json(&serde_json::to_value(&response)?);
            }
            print_force_delete_preview(&response.preview);
            return Ok(());
        }

        let trimmed_reason = reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "--force delete requires a non-empty --reason <REASON>.\n  \
                     Preview first: holon agent delete {agent_id} --force --dry-run"
                )
            })?
            .to_owned();

        let (commit_incarnation, commit_token) = if !yes {
            if !std::io::stdin().is_terminal() {
                anyhow::bail!(
                    "interactive confirmation unavailable in non-interactive mode.\n\
                     Non-interactive force delete requires --expected-incarnation <n>, --yes, and --reason <reason>:\n  \
                     holon agent delete {agent_id} --force --dry-run\n  \
                     holon agent delete {agent_id} --force --expected-incarnation <n> --yes --reason \"{trimmed_reason}\""
                );
            }
            let preview_response = client
                .preview_force_delete_agent(
                    agent_id,
                    expected_incarnation,
                    cascade_supervised_children,
                    no_archive,
                )
                .await?;
            let preview = &preview_response.preview;
            print_force_delete_preview(preview);
            if !preview.eligible {
                anyhow::bail!(
                    "force delete cannot proceed ({}): {}",
                    preview.reason_code,
                    preview.message
                );
            }
            eprintln!();
            eprintln!(
                "⚠  Force-delete supervised child \"{}\" (incarnation {})?",
                preview.agent_id, preview.incarnation
            );
            eprintln!("   Reason: {trimmed_reason}");
            eprintln!(
                "   Archive user deliverables first: {}",
                if preview.archive.enabled {
                    "yes"
                } else {
                    "no (--no-archive)"
                }
            );
            eprint!("\n   Proceed with this exact preview scope? [y/N]: ");
            std::io::stderr().flush()?;
            let mut input = String::new();
            std::io::stdin().read_line(&mut input)?;
            if !input.trim().eq_ignore_ascii_case("y") {
                eprintln!("Cancelled.");
                return Ok(());
            }
            (
                preview.incarnation,
                confirmation_token.or_else(|| preview.confirmation_token.clone()),
            )
        } else {
            let incarnation = expected_incarnation.ok_or_else(|| {
                anyhow::anyhow!(
                    "non-interactive --force --yes requires --expected-incarnation <n> and --reason <reason>.\n  \
                     Preview first: holon agent delete {agent_id} --force --dry-run"
                )
            })?;
            (incarnation, confirmation_token)
        };

        let response = client
            .force_delete_agent(
                agent_id,
                commit_incarnation,
                trimmed_reason,
                cascade_supervised_children,
                no_archive,
                commit_token,
            )
            .await?;
        if json {
            return print_json(&serde_json::to_value(&response)?);
        }
        eprintln!(
            "Force-deleting agent \"{agent_id}\" (job: {}, phase: {}, created: {})",
            response.job.deletion_id,
            format_deletion_phase(&response.job.phase),
            response.created
        );
        if let Some(path) = &response.job.archive_path {
            eprintln!("Archive destination on the server: {}", path.display());
        }
        eprintln!(
            "Inspect durable record after deletion: holon agent deletions --deletion-id {}",
            response.job.deletion_id
        );
        if wait {
            let timeout_secs = timeout.unwrap_or(300);
            wait_for_deletion(&client, agent_id, &response.job.deletion_id, timeout_secs).await?;
        }
        return Ok(());
    }

    if dry_run {
        if cascade_supervised_children || archive {
            anyhow::bail!(
                "--dry-run without --force runs safe cleanup preflight and cannot be combined \
                 with --cascade-supervised-children or --archive"
            );
        }
        let incarnation = match expected_incarnation {
            Some(incarnation) => incarnation,
            None => client.agent_detail(agent_id).await?.identity.incarnation,
        };
        let response = client
            .preflight_agent_cleanup(agent_id, incarnation)
            .await?;
        if json {
            return print_json(&serde_json::to_value(&response)?);
        }
        let preflight = &response.preflight;
        eprintln!(
            "Safe cleanup preflight for \"{}\" (incarnation {}): {:?} (safe_to_submit={})",
            preflight.agent_id,
            preflight.expected_incarnation,
            preflight.verdict,
            preflight.safe_to_submit
        );
        eprintln!(
            "  reason: {} — {}",
            preflight.reason_code, preflight.message
        );
        if let Some(blocker) = &preflight.blocker {
            eprintln!("  blocker: {blocker}");
        }
        if !preflight.missing_evidence.is_empty() {
            eprintln!(
                "  missing_evidence: {}",
                preflight.missing_evidence.join(", ")
            );
        }
        if let Some(job) = &preflight.existing_job {
            eprintln!(
                "  existing_job: {} (status={:?}, phase={:?})",
                job.deletion_id, job.status, job.phase
            );
        }
        if let Some(hint) = &preflight.recovery_hint {
            eprintln!("  hint: {hint}");
        }
        return Ok(());
    }

    if expected_incarnation.is_some() && (cascade_supervised_children || archive) {
        anyhow::bail!(
            "--expected-incarnation selects the shared safe cleanup admission and cannot be \
             combined with --cascade-supervised-children or --archive"
        );
    }

    // Confirmation
    if !yes {
        if std::io::stdin().is_terminal() {
            eprintln!();
            eprintln!("⚠  Permanently delete agent \"{agent_id}\"?");
            eprintln!("   This operation is irreversible.");
            eprintln!("   Agent home and all associated data will be removed.");
            eprint!("\n   Proceed? [y/N]: ");
            std::io::stderr().flush()?;
            let mut input = String::new();
            std::io::stdin().read_line(&mut input)?;
            if !input.trim().eq_ignore_ascii_case("y") {
                eprintln!("Cancelled.");
                return Ok(());
            }
        } else {
            anyhow::bail!(
                "interactive confirmation unavailable in non-interactive mode.\n\
                 Re-run with --yes (-y) to skip confirmation:\n  \
                 holon agent delete {agent_id} --yes"
            );
        }
    }

    // Route selection (#4845): private parent-supervised child agents without
    // explicit admin options go through the shared safe cleanup admission —
    // the same admission, persistent job, and idempotency as the `DeleteAgent`
    // tool entry. Admission failures surface as errors; the CLI never
    // silently falls back to the operator delete path.
    let supervised_incarnation =
        if expected_incarnation.is_none() && !cascade_supervised_children && !archive {
            supervised_child_incarnation(&client, agent_id).await?
        } else {
            None
        };
    let shared_admission_incarnation = expected_incarnation.or(supervised_incarnation);

    // Initiate deletion
    let response = match if let Some(incarnation) = shared_admission_incarnation {
        client.delete_agent_supervised(agent_id, incarnation).await
    } else {
        client
            .delete_agent_with_archive(agent_id, cascade_supervised_children, archive)
            .await
    } {
        Ok(resp) => resp,
        Err(err) => {
            if let Some(http_err) = err.downcast_ref::<LocalHttpError>() {
                if http_err.has_code("agent_deleting") {
                    eprintln!(
                        "Agent \"{agent_id}\" is already being deleted.\n\
                         Check progress: holon agent status {agent_id}"
                    );
                    return Ok(());
                }
                if http_err.has_code("agent_deleted") {
                    eprintln!("Agent \"{agent_id}\" was already deleted.");
                    return Ok(());
                }
            }
            return Err(err);
        }
    };

    if json {
        return print_json(&serde_json::to_value(&response)?);
    }

    eprintln!(
        "Deleting agent \"{agent_id}\" (phase: {})",
        format_deletion_phase(&response.job.phase)
    );
    if let Some(warning) = &response.caller_supervision_warning {
        eprintln!("⚠  Caller supervision warning: {warning}");
    }
    if let Some(path) = &response.job.archive_path {
        eprintln!("Archive destination on the server: {}", path.display());
    }

    if wait {
        let timeout_secs = timeout.unwrap_or(300);
        wait_for_deletion(&client, agent_id, &response.job.deletion_id, timeout_secs).await?;
    }
    Ok(())
}

/// Read the current incarnation for a private / child / supervision-attached
/// target so the CLI routes through the shared safe cleanup admission (#4845,
/// #5526). Fails closed on read errors (never falls back to destructive
/// operator delete) and routes any child/private/parent-supervised/delegated
/// identity—even with missing `parent_agent_id` or supervision records—through
/// safe cleanup so the server's shared judgment decides eligibility.
async fn supervised_child_incarnation(client: &LocalClient, agent_id: &str) -> Result<Option<u64>> {
    let detail = client.agent_detail(agent_id).await?;
    let is_promoted_independent = detail.canonical_relations.resolution
        == holon::types::AgentCanonicalResolution::Resolved
        && detail.identity.ownership == holon::types::AgentOwnership::SelfOwned
        && detail
            .canonical_relations
            .durability
            .as_ref()
            .is_some_and(|d| d.durability == holon::types::AgentCanonicalDurability::Persistent)
        && detail
            .canonical_relations
            .lifecycle_attachment
            .as_ref()
            .is_some_and(|a| a.attachment == holon::types::AgentLifecycleAttachment::Independent)
        && detail
            .canonical_relations
            .supervision
            .as_ref()
            .is_some_and(|s| {
                s.state == holon::types::AgentSupervisionState::Closed
                    && s.close_reason == Some(holon::types::AgentSupervisionCloseReason::Promoted)
            });
    if is_promoted_independent {
        return Ok(None);
    }
    let is_safe_cleanup_candidate = detail.identity.kind == holon::types::AgentKind::Child
        || detail.identity.visibility == holon::types::AgentVisibility::Private
        || detail.identity.ownership == holon::types::AgentOwnership::ParentSupervised
        || detail.canonical_relations.supervision.is_some()
        || detail
            .canonical_relations
            .lifecycle_attachment
            .as_ref()
            .is_some_and(|attachment| {
                attachment.attachment == holon::types::AgentLifecycleAttachment::SupervisionAttached
            })
        || detail.identity.delegated_from_task_id.is_some();
    if is_safe_cleanup_candidate {
        Ok(Some(detail.identity.incarnation))
    } else {
        Ok(None)
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_agent_deletion_resolution(
    config: &AppConfig,
    agent_id: &str,
    decision: DeletionResolveDecision,
    dry_run: bool,
    reason: Option<String>,
    confirmation_token: Option<String>,
    from_policy_version: Option<u32>,
    target_policy_version: Option<u32>,
    expected_incarnation: Option<u64>,
    deletion_id: Option<String>,
    execution_root_id: Option<String>,
    json: bool,
) -> Result<()> {
    let client = LocalClient::new(config.clone())?
        .with_caller_agent_id(cli_invocation_context()?.map(|context| context.caller_agent_id))?;
    if dry_run && decision != DeletionResolveDecision::MigrateHandoffPolicy {
        anyhow::bail!("--dry-run with --resolve is only supported for migrate-handoff-policy");
    }
    if decision != DeletionResolveDecision::MigrateHandoffPolicy
        && (reason.is_some()
            || confirmation_token.is_some()
            || from_policy_version.is_some()
            || target_policy_version.is_some())
    {
        anyhow::bail!(
            "--reason, --confirmation-token, --from-policy-version, and --target-policy-version \
             with --resolve require --resolve migrate-handoff-policy"
        );
    }
    if !matches!(
        decision,
        DeletionResolveDecision::ResumeWorkspace
            | DeletionResolveDecision::RetainConflictingRoot
            | DeletionResolveDecision::ReverifyWorkspace
            | DeletionResolveDecision::MigrateHandoffPolicy
            | DeletionResolveDecision::RetryArchive
    ) && deletion_id.is_some()
    {
        anyhow::bail!(
            "--deletion-id requires --resolve resume-workspace, retain-conflicting-root, reverify-workspace, migrate-handoff-policy, or retry-archive"
        );
    }
    if decision == DeletionResolveDecision::MigrateHandoffPolicy && dry_run {
        if execution_root_id.is_some() {
            anyhow::bail!(
                "--execution-root-id is not accepted with --resolve migrate-handoff-policy"
            );
        }
        if reason.is_some() || confirmation_token.is_some() {
            anyhow::bail!(
                "--reason and --confirmation-token are for confirmed submission, not --dry-run preflight"
            );
        }
        let incarnation = expected_incarnation.context("missing --expected-incarnation")?;
        let deletion_id = deletion_id.context("missing --deletion-id")?;
        let response = client
            .preflight_deletion_policy_migration(
                agent_id,
                incarnation,
                &deletion_id,
                target_policy_version,
            )
            .await?;
        if let Some(expected_from) = from_policy_version {
            if response.preflight.current_policy_version != Some(expected_from) {
                anyhow::bail!(
                    "preflight current_policy_version ({:?}) does not match --from-policy-version {expected_from}",
                    response.preflight.current_policy_version
                );
            }
        }
        if json {
            return print_json(&serde_json::to_value(&response)?);
        }
        let p = &response.preflight;
        eprintln!(
            "Policy migration preflight for {} (agent {}, incarnation {}): eligible={}, reason_code={}, current_policy={:?}, target_policy={}, handed_off={}",
            p.deletion_id,
            p.agent_id,
            p.incarnation,
            p.eligible,
            p.reason_code,
            p.current_policy_version,
            p.target_policy_version,
            p.handed_off
        );
        eprintln!("  {}", p.message);
        if let Some(token) = &p.confirmation_token {
            eprintln!("  confirmation_token: {token}");
        }
        if !p.missing_evidence.is_empty() {
            eprintln!("  missing_evidence: {}", p.missing_evidence.join(", "));
        }
        for step in &p.next_steps {
            eprintln!("  next: {step}");
        }
        return Ok(());
    }
    let decision = match decision {
        DeletionResolveDecision::Abandon
        | DeletionResolveDecision::ReverifyWorkspace
        | DeletionResolveDecision::MigrateHandoffPolicy
        | DeletionResolveDecision::RetryArchive
            if execution_root_id.is_some() =>
        {
            anyhow::bail!(
                "--execution-root-id requires --resolve quarantine-worktree, resume-workspace, or retain-conflicting-root"
            )
        }
        DeletionResolveDecision::Abandon => AgentDeletionResolution::Abandon,
        DeletionResolveDecision::ResumeWorkspace => AgentDeletionResolution::ResumeWorkspace {
            incarnation: expected_incarnation.context("missing --expected-incarnation")?,
            deletion_id: deletion_id.context("missing --deletion-id")?,
            execution_root_id: execution_root_id.context("missing --execution-root-id")?,
        },
        DeletionResolveDecision::QuarantineWorktree => {
            AgentDeletionResolution::QuarantineWorktree {
                execution_root_id: execution_root_id.context("missing --execution-root-id")?,
            }
        }
        DeletionResolveDecision::RetainConflictingRoot => {
            AgentDeletionResolution::RetainConflictingRoot {
                incarnation: expected_incarnation.context("missing --expected-incarnation")?,
                deletion_id: deletion_id.context("missing --deletion-id")?,
                execution_root_id: execution_root_id.context("missing --execution-root-id")?,
            }
        }
        DeletionResolveDecision::ReverifyWorkspace => AgentDeletionResolution::ReverifyWorkspace {
            incarnation: expected_incarnation.context("missing --expected-incarnation")?,
            deletion_id: deletion_id.context("missing --deletion-id")?,
        },
        DeletionResolveDecision::MigrateHandoffPolicy => {
            AgentDeletionResolution::MigrateHandoffPolicy {
                incarnation: expected_incarnation.context("missing --expected-incarnation")?,
                deletion_id: deletion_id.context("missing --deletion-id")?,
                expected_from_policy_version: from_policy_version.unwrap_or(1),
                target_policy_version: target_policy_version.unwrap_or(2),
                reason: reason.context(
                    "missing --reason (run --resolve migrate-handoff-policy --dry-run first)",
                )?,
                confirmation_token: confirmation_token.context(
                    "missing --confirmation-token from --resolve migrate-handoff-policy --dry-run",
                )?,
            }
        }
        DeletionResolveDecision::RetryArchive => AgentDeletionResolution::RetryArchive {
            incarnation: expected_incarnation.context("missing --expected-incarnation")?,
            deletion_id: deletion_id.context("missing --deletion-id")?,
        },
    };
    let abandon = decision == AgentDeletionResolution::Abandon;
    let is_retry_archive = matches!(decision, AgentDeletionResolution::RetryArchive { .. });
    let is_retain_conflict = matches!(
        decision,
        AgentDeletionResolution::RetainConflictingRoot { .. }
    );
    let is_reverify_workspace =
        matches!(decision, AgentDeletionResolution::ReverifyWorkspace { .. });
    let is_policy_migration = matches!(
        decision,
        AgentDeletionResolution::MigrateHandoffPolicy { .. }
    );
    let response = client.resolve_agent_deletion(agent_id, decision).await?;
    if json {
        return print_json(&serde_json::to_value(&response)?);
    }
    if is_retry_archive {
        eprintln!(
            "Archive retry scheduled for {} ({:?}).",
            response.job.deletion_id, response.job.status
        );
        return Ok(());
    }
    if is_retain_conflict {
        eprintln!(
            "Retained-conflict resolution recorded for {} ({:?}); ambiguous registration, Git, and disk left untouched.",
            response.job.deletion_id, response.job.status
        );
        return Ok(());
    }
    if is_reverify_workspace {
        eprintln!(
            "Workspace re-verification recorded for {} ({:?}); original job continues at Workspace without skipping phases or resetting retry budget.",
            response.job.deletion_id, response.job.status
        );
        return Ok(());
    }
    if is_policy_migration {
        eprintln!(
            "Handoff policy migration recorded for {} ({:?}); original job re-runs Workspace under the migrated policy without skipping phases.",
            response.job.deletion_id, response.job.status
        );
        return Ok(());
    }
    if !abandon {
        eprintln!(
            "Worktree resolution recorded for {} ({:?}); checkout preserved.",
            response.job.deletion_id, response.job.status
        );
        return Ok(());
    }
    eprintln!(
        "Abandoned deletion job \"{}\" for agent \"{agent_id}\".",
        response.job.deletion_id
    );
    if response.cleanup.private_history_cleared {
        eprintln!("Cleanup verified: private history is already cleared.");
    } else {
        eprintln!("Residual private history remains on disk.");
    }
    if response.cleanup.retained_lineage_children > 0 {
        eprintln!(
            "Retained lineage children: {}",
            response.cleanup.retained_lineage_children
        );
    }
    eprintln!("Agent \"{agent_id}\" is active again.");
    Ok(())
}

async fn handle_agent_deletions(
    config: &AppConfig,
    status: DeletionStatusFilter,
    json: bool,
) -> Result<()> {
    let client = LocalClient::new(config.clone())?;
    let response = match status {
        DeletionStatusFilter::NeedsAttention => {
            client.list_agent_deletions_needing_attention().await?
        }
    };
    if json {
        return print_json(&serde_json::to_value(&response)?);
    }
    if response.deletions.is_empty() {
        eprintln!("No deletion jobs are parked in needs_attention.");
        return Ok(());
    }
    eprintln!(
        "Deletion jobs needing attention: {}",
        response.deletions.len()
    );
    for job in &response.deletions {
        let failure_kind = job
            .failure_kind
            .map(|kind| format!("{kind:?}"))
            .unwrap_or_else(|| "unclassified".into());
        eprintln!(
            "- deletion \"{}\" (agent \"{}\", phase {:?}, attempts {}, {}): {}",
            job.deletion_id,
            job.agent_id,
            job.phase,
            job.attempts,
            failure_kind,
            job.last_error.as_deref().unwrap_or("unknown error")
        );
        let required_input = job
            .required_input
            .map(|input| format!("{input:?}"))
            .unwrap_or_else(|| "unspecified".into());
        eprintln!(
            "  required input: {required_input}; cancel a pending deletion with: holon agent delete {} --resolve abandon",
            job.agent_id
        );
        if let Some(conflict) = &job.workspace_conflict {
            eprintln!(
                "  workspace conflict: type={}, root={}{}",
                conflict.conflict_type,
                conflict.execution_root_id.as_deref().unwrap_or("unknown"),
                conflict
                    .payload_execution_root_id
                    .as_deref()
                    .map(|id| format!(" (payload_root={id})"))
                    .unwrap_or_default()
            );
            eprintln!("  next step: {}", conflict.next_step);
        } else if job.phase == AgentDeletionPhase::Workspace {
            if job.failure_kind
                == Some(holon::types::AgentDeletionFailureKind::RetryBudgetExhausted)
                && job
                    .last_error
                    .as_deref()
                    .is_some_and(|err| err.contains("inconsistent workspace occupancy"))
            {
                eprintln!(
                    "  re-verify legacy occupancy timestamp false-positive on original job: holon agent delete {} --resolve reverify-workspace --expected-incarnation <n> --deletion-id {}",
                    job.agent_id, job.deletion_id
                );
            } else {
                eprintln!("  preserve an unowned checkout and continue: holon agent delete {} --resolve quarantine-worktree --execution-root-id <id>", job.agent_id);
            }
        } else if job.phase == AgentDeletionPhase::Archive && job.archive_path.is_some() {
            eprintln!(
                "  retry archive: holon agent delete {} --resolve retry-archive --expected-incarnation <n> --deletion-id {}",
                job.agent_id, job.deletion_id
            );
        }
    }
    Ok(())
}

fn print_force_delete_preview(preview: &holon::types::ForceDeletePreview) {
    eprintln!(
        "Force delete preview for \"{}\" (incarnation {}, status={:?}): {} (eligible={})",
        preview.agent_id,
        preview.incarnation,
        preview.identity_status,
        preview.verdict,
        preview.eligible
    );
    eprintln!("  reason: {} — {}", preview.reason_code, preview.message);
    if !preview.execution_blockers.is_empty() {
        eprintln!("  execution blockers:");
        for blocker in &preview.execution_blockers {
            eprintln!(
                "    - {}@{} [{}]: {}",
                blocker.agent_id, blocker.incarnation, blocker.kind, blocker.message
            );
            for step in &blocker.recovery_steps {
                eprintln!("      step: {step}");
            }
        }
    }
    let pw = &preview.pending_work;
    eprintln!(
        "  pending work to cancel: sleep={} (expired={}), wake_hint={}, inbox_wake={}, timers={}, timer_wakes={}, waits={}, queued_inputs={}, pending_deliveries={}, open_work_items={}, unfinished_inbound_tasks={}",
        pw.sleeping_until
            .map(|t| t.to_rfc3339())
            .unwrap_or_else(|| "none".into()),
        pw.sleep_expired,
        pw.had_pending_wake_hint,
        pw.had_inbox_wake,
        pw.active_timers,
        pw.pending_timer_wakes,
        pw.active_waits,
        pw.queued_inputs,
        pw.pending_deliveries,
        pw.open_work_items,
        pw.unfinished_inbound_tasks
    );
    eprintln!(
        "  descendants (cascade={}): direct={}, affected={}, blocking={}",
        preview.descendants.cascade_supervised_children,
        preview.descendants.direct_supervised_children.len(),
        preview.descendants.affected_descendants.len(),
        preview.descendants.blocking_descendants.len()
    );
    if !preview.descendants.blocking_descendants.is_empty() {
        let names: Vec<String> = preview
            .descendants
            .blocking_descendants
            .iter()
            .map(|d| format!("{}@{}", d.agent_id, d.incarnation))
            .collect();
        eprintln!("    blocking children: {}", names.join(", "));
    }
    eprintln!(
        "  archive: enabled={}, has_home={}, has_user_deliverables={}, archive_root={}",
        preview.archive.enabled,
        preview.archive.has_agent_home,
        preview.archive.has_user_deliverables,
        preview.archive.archive_root.display()
    );
    eprintln!(
        "  external resources: roots=[{}], query={}",
        preview.external_resources.execution_root_ids.join(", "),
        preview.external_resources.query_path
    );
    if let Some(job) = &preview.existing_job {
        eprintln!(
            "  existing job: {} (mode={:?}, status={:?}, phase={:?})",
            job.deletion_id, job.mode, job.status, job.phase
        );
    }
    if let Some(token) = &preview.confirmation_token {
        eprintln!("  confirmation_token: {token}");
    }
    for step in &preview.next_steps {
        eprintln!("  next: {step}");
    }
}

async fn handle_agent_deletion_record(
    config: &AppConfig,
    deletion_id: &str,
    json: bool,
) -> Result<()> {
    let client = LocalClient::new(config.clone())?
        .with_caller_agent_id(cli_invocation_context()?.map(|context| context.caller_agent_id))?;
    let response = client.get_agent_deletion_record(deletion_id).await?;
    if json {
        return print_json(&serde_json::to_value(&response)?);
    }
    let record = &response.record;
    eprintln!(
        "Deletion record \"{}\" (agent \"{}\", incarnation {}): status={:?}, phase={:?}",
        record.deletion_id, record.agent_id, record.incarnation, record.status, record.phase
    );
    if let Some(completed_at) = record.completed_at {
        eprintln!("  completed_at: {}", completed_at.to_rfc3339());
    }
    if let Some(policy_version) = record.policy_version {
        eprintln!("  handoff_policy_version: {policy_version}");
    }
    if let Some(handed_off_at) = record.handed_off_at {
        eprintln!("  handed_off_at: {}", handed_off_at.to_rfc3339());
    }
    if let Some(blocker) = &record.identity_blocker {
        eprintln!("  identity_blocker: {blocker}");
    }
    if let Some(migration) = &record.policy_migration {
        eprintln!(
            "  policy_migration: v{} -> v{} by {} at {} (reason={})",
            migration.from_policy_version,
            migration.to_policy_version,
            migration.migrated_by,
            migration.migrated_at.to_rfc3339(),
            migration.reason
        );
    }
    if let Some(audit) = &record.force_delete_audit {
        eprintln!(
            "  audit ({}): principal={}, declared_caller={}, requested_at={}, reason={}",
            audit.event_kind,
            audit.control_principal,
            audit.declared_caller_agent_id.as_deref().unwrap_or("none"),
            audit.requested_at.to_rfc3339(),
            audit.reason
        );
        if let Some(sleep) = audit.original_sleeping_until {
            eprintln!("  original_sleeping_until: {}", sleep.to_rfc3339());
        }
        eprintln!(
            "  cascade: enabled={}, descendants={}",
            audit.cascade_supervised_children,
            audit.cascade_descendants.len()
        );
        eprintln!(
            "  disposition: archive_enabled={}, timers={}, waits={}, queued_inputs={}, external_roots={}",
            audit.disposition_summary.archive_enabled,
            audit.disposition_summary.pending_timers,
            audit.disposition_summary.active_waits,
            audit.disposition_summary.queued_inputs,
            audit.disposition_summary.external_root_ids.len()
        );
    }
    if !record.recovery_decisions.is_empty() {
        eprintln!("  recovery decisions:");
        for decision in &record.recovery_decisions {
            eprintln!(
                "    - {} by {} at {}{}",
                decision.decision,
                decision.operator,
                decision.decided_at.to_rfc3339(),
                decision
                    .execution_root_id
                    .as_deref()
                    .map(|id| format!(" (root={id})"))
                    .unwrap_or_default()
            );
        }
    }
    if let Some(counts) = &record.resources {
        eprintln!(
            "  external roots: pending={}, checking={}, removed={}, retained={}, resolved_elsewhere={}",
            counts.pending,
            counts.checking,
            counts.removed,
            counts.retained,
            counts.resolved_elsewhere
        );
    }
    Ok(())
}

async fn wait_for_deletion(
    client: &LocalClient,
    agent_id: &str,
    deletion_id: &str,
    timeout_secs: u64,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!(
                "timed out waiting for deletion to complete ({timeout_secs}s)\n\
                 Agent \"{agent_id}\" is still in Deleting state.\n\
                 Check progress: holon agent status {agent_id}"
            );
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        let status = client.get_agent_deletion_status(agent_id).await?;
        if let Some(ref job) = status.job {
            anyhow::ensure!(
                job.deletion_id == deletion_id,
                "deletion changed; inspect the original job {deletion_id}"
            );
            match job.status {
                AgentDeletionStatus::Completed => {
                    eprintln!("Deleted agent \"{agent_id}\"");
                    if let Some(counts) = status.resources {
                        eprintln!(
                            "External roots: pending={}, checking={}, removed={}, retained={}, resolved elsewhere={}",
                            counts.pending, counts.checking, counts.removed, counts.retained, counts.resolved_elsewhere
                        );
                        if counts.retained > 0 {
                            eprintln!("Operator attention: holon agent deletions --resources");
                        }
                    }
                    return Ok(());
                }
                AgentDeletionStatus::RetryableFailed => {
                    eprintln!(
                        "Deletion failed (retryable): {}\n\
                         The deletion job will be retried.\n\
                         Check progress: holon agent status {agent_id}",
                        job.last_error.as_deref().unwrap_or("unknown error")
                    );
                    return Ok(());
                }
                AgentDeletionStatus::NeedsAttention => {
                    let reason = job.last_error.as_deref().unwrap_or("unknown error");
                    let required_input = job
                        .required_input
                        .map(|input| format!("{input:?}"))
                        .unwrap_or_else(|| "unspecified".into());
                    anyhow::bail!(
                        "deletion stopped and needs attention: {reason}\n\
                         Required operator input: {required_input}\n\
                         Cancel deletion: holon agent delete {agent_id} --resolve abandon\n\
                         For an unowned worktree: holon agent delete {agent_id} --resolve quarantine-worktree --execution-root-id <id>\n\
                         Inspect: holon agent status {agent_id}"
                    );
                }
                AgentDeletionStatus::Abandoned => {
                    eprintln!(
                        "Deletion for agent \"{agent_id}\" was abandoned; the agent is active again."
                    );
                    return Ok(());
                }
                AgentDeletionStatus::Pending | AgentDeletionStatus::Running => {}
            }
        }
        match status.identity.status {
            AgentRegistryStatus::Deleted => {
                eprintln!("Deleted agent \"{agent_id}\"");
                return Ok(());
            }
            AgentRegistryStatus::Active => {
                eprintln!("Agent \"{agent_id}\" is active (deletion may have been cancelled).");
                return Ok(());
            }
            AgentRegistryStatus::Deleting => {} // keep polling
        }
    }
}

fn format_deletion_phase(phase: &AgentDeletionPhase) -> &'static str {
    use AgentDeletionPhase::*;
    match phase {
        Fence => "Fence",
        Quiesce => "Quiesce",
        Ingress => "Ingress",
        Scheduler => "Scheduler",
        Workspace => "Workspace",
        Archive => "Archive",
        Index => "Index",
        Home => "Home",
        Finalize => "Finalize",
    }
}

async fn handle_skills_command(config: &AppConfig, command: SkillsCommands) -> Result<()> {
    match command {
        SkillsCommands::List { agent } => {
            let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
            let response: serde_json::Value =
                get_json(config, &format!("/agents/{agent}/skills")).await?;
            print_json(&response)
        }
        SkillsCommands::Catalog => {
            let response: serde_json::Value = get_json(config, "/skills/catalog").await?;
            print_json(&response)
        }
        SkillsCommands::Add {
            source,
            remote,
            skill,
            copy,
        } => {
            let kind = build_skill_add_kind(&source, remote, skill, copy)?;
            post_control_json(
                config,
                "/skills/catalog/add",
                &holon::types::AddSkillRequest { kind },
            )
            .await
        }
        SkillsCommands::Remove { name } => {
            post_control_json(
                config,
                "/skills/catalog/remove",
                &holon::types::RemoveSkillRequest { name },
            )
            .await
        }
        SkillsCommands::Reconcile { name } => {
            post_control_json(
                config,
                "/skills/catalog/reconcile",
                &holon::types::ReconcileSkillRequest { name },
            )
            .await
        }
        SkillsCommands::Refresh => {
            post_control_json(
                config,
                "/skills/catalog/refresh",
                &holon::types::RefreshCatalogRequest {},
            )
            .await
        }
        SkillsCommands::Update { name } => {
            let response = post_control_json_value(
                config,
                "/skills/catalog/update",
                &holon::types::UpdateSkillRequest { name },
            )
            .await?;
            let job_id = response["job"]["id"]
                .as_str()
                .ok_or_else(|| anyhow!("skill update response did not include a job id"))?;
            let job = wait_for_job(config, job_id).await?;
            if job["status"] == "failed" {
                return Err(anyhow!(
                    "{}",
                    job["error"]
                        .as_str()
                        .or_else(|| job["summary"].as_str())
                        .unwrap_or("skill update failed")
                ));
            }
            print_json(job.get("result").unwrap_or(&job))
        }
        SkillsCommands::Check { name } => {
            post_control_json(
                config,
                "/skills/catalog/check",
                &holon::types::CheckSkillRequest { name },
            )
            .await
        }
        SkillsCommands::Enable { name, copy, agent } => {
            let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
            let mode = if copy {
                holon::types::SkillInstallMode::Copied
            } else {
                holon::types::SkillInstallMode::Linked
            };
            post_control_json(
                config,
                &format!("/control/agents/{agent}/skills/enable"),
                &holon::types::EnableSkillRequest { name, mode },
            )
            .await
        }
        SkillsCommands::Disable { name, agent } => {
            let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
            post_control_json(
                config,
                &format!("/control/agents/{agent}/skills/disable"),
                &holon::types::DisableSkillRequest { name },
            )
            .await
        }
        SkillsCommands::Install {
            name_or_path,
            remote,
            skill,
            copy,
            agent,
        } => {
            let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
            let kind = if remote {
                let mode = if copy {
                    holon::types::SkillInstallMode::Copied
                } else {
                    holon::types::SkillInstallMode::Linked
                };
                holon::types::SkillInstallKind::Remote {
                    package: name_or_path,
                    skill,
                    mode,
                }
            } else {
                if skill.is_some() {
                    anyhow::bail!("--skill requires --remote");
                }
                build_skill_install_kind(&name_or_path, copy)?
            };
            post_control_json(
                config,
                &format!("/control/agents/{agent}/skills/install"),
                &holon::types::InstallSkillRequest { kind },
            )
            .await
        }
        SkillsCommands::Uninstall { name, agent } => {
            let agent = agent.unwrap_or_else(|| config.default_agent_id.clone());
            post_control_json(
                config,
                &format!("/control/agents/{agent}/skills/uninstall"),
                &holon::types::UninstallSkillRequest { name },
            )
            .await
        }
    }
}

async fn handle_template_command(config: &AppConfig, command: TemplateCommands) -> Result<()> {
    match command {
        TemplateCommands::Catalog => {
            let response: serde_json::Value = get_json(config, "/templates/catalog").await?;
            print_json(&response)
        }
        TemplateCommands::Show { catalog_id } => {
            let path = template_detail_path(&catalog_id)?;
            let response: serde_json::Value = get_json(config, &path).await?;
            print_json(&response)
        }
    }
}

/// Build the read-only template-detail API path for a catalog id.
///
/// Catalog ids can contain a colon (`user_global:foo`) or slashes
/// (`remote:owner/repo/name`), so the id is encoded as one path segment and
/// percent-decoded by the API's `{catalog_id}` route.
fn template_detail_path(catalog_id: &str) -> Result<String> {
    let mut url = url::Url::parse("http://holon.local").expect("static base URL");
    url.path_segments_mut()
        .map_err(|_| anyhow!("failed to build template detail path"))?
        .extend(["templates", "catalog", catalog_id]);
    Ok(url.path().to_string())
}

fn build_skill_add_kind(
    source: &str,
    remote: bool,
    skill: Option<String>,
    copy: bool,
) -> Result<holon::types::SkillInstallKind> {
    if remote {
        let mode = if copy {
            holon::types::SkillInstallMode::Copied
        } else {
            holon::types::SkillInstallMode::Linked
        };
        Ok(holon::types::SkillInstallKind::Remote {
            package: source.to_string(),
            skill,
            mode,
        })
    } else {
        if skill.is_some() {
            anyhow::bail!("--skill requires --remote");
        }
        build_skill_install_kind(source, copy)
    }
}

fn build_skill_install_kind(
    name_or_path: &str,
    copy: bool,
) -> Result<holon::types::SkillInstallKind> {
    let cwd = std::env::current_dir().context("failed to resolve current directory")?;
    build_skill_install_kind_from_cwd(name_or_path, copy, &cwd)
}

fn build_skill_install_kind_from_cwd(
    name_or_path: &str,
    copy: bool,
    cwd: &Path,
) -> Result<holon::types::SkillInstallKind> {
    let mode = if copy {
        holon::types::SkillInstallMode::Copied
    } else {
        holon::types::SkillInstallMode::Linked
    };
    let path = PathBuf::from(name_or_path);
    if path.is_absolute() {
        return Ok(holon::types::SkillInstallKind::Local { path, mode });
    }
    let resolved = cwd.join(&path);
    if resolved.is_dir() {
        Ok(holon::types::SkillInstallKind::Local {
            path: resolved,
            mode,
        })
    } else {
        Ok(holon::types::SkillInstallKind::Named {
            name: name_or_path.into(),
            mode,
        })
    }
}

async fn post_control_json<T: serde::Serialize>(
    config: &AppConfig,
    path: &str,
    payload: &T,
) -> Result<()> {
    let client = LocalClient::new(config.clone())?;
    let value: serde_json::Value = client.post_control_json(path, payload).await?;
    print_json(&value)
}

async fn post_control_json_value<T: serde::Serialize>(
    config: &AppConfig,
    path: &str,
    payload: &T,
) -> Result<serde_json::Value> {
    let client = LocalClient::new(config.clone())?;
    client.post_control_json(path, payload).await
}

async fn wait_for_job(config: &AppConfig, job_id: &str) -> Result<serde_json::Value> {
    const JOB_WAIT_TIMEOUT: Duration = Duration::from_secs(180);
    let deadline = tokio::time::Instant::now() + JOB_WAIT_TIMEOUT;
    while tokio::time::Instant::now() < deadline {
        let response = get_json(config, &format!("/jobs/{job_id}")).await?;
        let job = response
            .get("job")
            .ok_or_else(|| anyhow!("job response did not include a job"))?;
        if matches!(job["status"].as_str(), Some("completed") | Some("failed")) {
            return Ok(job.clone());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Err(anyhow!(
        "timed out after {} seconds waiting for job {job_id}",
        JOB_WAIT_TIMEOUT.as_secs()
    ))
}

async fn get_json(config: &AppConfig, path: &str) -> Result<serde_json::Value> {
    let client = LocalClient::new(config.clone())?;
    client.get_json(path).await
}

async fn handle_config_command(command: ConfigCommands) -> Result<()> {
    warn_legacy_acp_config(&config_file_path());
    match command {
        ConfigCommands::Get { key } => config_get_command(key).await,
        ConfigCommands::Set { key, value, file } => match (value, file) {
            (Some(value), None) => config_set_command(key, value).await,
            (None, Some(file)) => {
                if key != "auth" {
                    anyhow::bail!(
                        "`--file` is only supported for the 'auth' key (atomic auth migration); got key {key:?}"
                    );
                }
                config_set_auth_file_command(file).await
            }
            // clap rejects `--file` together with a positional value and
            // requires the value when `--file` is absent.
            _ => unreachable!("clap enforces value/--file exclusivity"),
        },
        ConfigCommands::Unset { key } => config_unset_command(key).await,
        ConfigCommands::Providers { command } => handle_config_providers_command(command).await,
        ConfigCommands::Credentials { offline, command } => {
            config_credentials::handle(offline, command).await
        }
        ConfigCommands::Connector { command } => config_mcp::handle(command).await,
        ConfigCommands::Models { command } => handle_config_models_command(command).await,
        ConfigCommands::ModelProviders { command } => {
            handle_config_model_providers_command(command).await
        }
        ConfigCommands::MigrateModelRoutes { write } => {
            config_migrate_model_routes_command(write).await
        }
        ConfigCommands::List => config_list_command().await,
        ConfigCommands::Schema => config_schema_command().await,
        ConfigCommands::WebProviders => config_web_providers_command(),
        ConfigCommands::Doctor => {
            let config = AppConfig::load_for_config_inspection()?;
            print_json(&provider_doctor(&config))
        }
    }
}

fn config_web_providers_command() -> Result<()> {
    let config = AppConfig::load_for_config_inspection()?;
    let mut web_config = config.web_config.clone();
    let mut derived_ids = std::collections::BTreeSet::new();
    for (id, provider) in holon::web::derived_native_search_providers(
        &web_config,
        &config.providers,
        &config.validated_model_overrides,
    ) {
        if web_config.providers.contains_key(&id) {
            continue;
        }
        derived_ids.insert(id.clone());
        web_config.providers.insert(id, provider);
    }
    for (id, provider) in
        holon::web::derived_standalone_search_providers(&web_config, &config.providers)
    {
        if web_config.providers.contains_key(&id) {
            continue;
        }
        derived_ids.insert(id.clone());
        web_config.search.derived_providers.insert(id.clone());
        web_config.providers.insert(id, provider);
    }
    let search_providers = holon::web::search::list_search_providers(&web_config)
        .into_iter()
        .map(|provider_id| {
            let source = if derived_ids.contains(&provider_id) {
                "derived"
            } else if web_config.providers.contains_key(&provider_id) {
                "configured"
            } else {
                "builtin"
            };
            serde_json::json!({
                "provider_id": provider_id,
                "source": source,
            })
        })
        .collect::<Vec<_>>();
    let fetch_providers = holon::web::fetch::list_fetch_providers(&config.web_config)
        .into_iter()
        .map(|info| {
            serde_json::json!({
                "provider_id": info.provider_id,
                "kind": info.kind,
                "extract_modes": info.extract_modes,
            })
        })
        .collect::<Vec<_>>();
    print_json(&serde_json::json!({
        "search_enabled": web_config.search.enabled,
        "fetch_enabled": config.web_config.fetch.enabled,
        "search_providers": search_providers,
        "fetch_providers": fetch_providers,
    }))
}

async fn config_migrate_model_routes_command(write: bool) -> Result<()> {
    if let Some((client, _response)) = local_runtime_config().await? {
        let report = client.migrate_model_config_routes(write).await?;
        return print_json(&serde_json::to_value(report)?);
    }

    let config = AppConfig::load_for_config_inspection()?;
    let _maintenance_lock = write
        .then(|| RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path()))
        .transpose()
        .context("model route migration write requires holon serve to be stopped")?;
    let runtime_db =
        RuntimeDb::open_for_cli(config.runtime_db_path(), config.runtime_db_lock_path())?;
    let report = holon::model_config_migration::migrate_model_config_routes(
        &config.config_file_path,
        &runtime_db,
        write,
    )?;
    print_json(&serde_json::to_value(report)?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigAppliedVia {
    DaemonApi,
    OfflineStore,
}

impl ConfigAppliedVia {
    fn as_str(self) -> &'static str {
        match self {
            Self::DaemonApi => "daemon_api",
            Self::OfflineStore => "offline_store",
        }
    }
}

fn print_config_applied_via(applied_via: ConfigAppliedVia) {
    eprintln!("applied_via={}", applied_via.as_str());
}

async fn local_runtime_config(
) -> Result<Option<(LocalConfigClient, http::RuntimeConfigReadResponse)>> {
    let explicit_home = match std::env::var("HOLON_HOME") {
        Ok(_) => true,
        Err(std::env::VarError::NotPresent) => false,
        Err(std::env::VarError::NotUnicode(_)) => anyhow::bail!("HOLON_HOME is not UTF-8"),
    };
    let mut config = AppConfig::load_for_config_inspection()?;
    if explicit_home {
        if let Some(socket) = std::env::var_os("HOLON_SOCKET_PATH") {
            config.socket_path = socket.into();
        }
    }
    let explicit_http = std::env::var_os("HOLON_HTTP_ADDR");
    LocalConfigClient::probe(config.into(), explicit_home, explicit_http.as_deref()).await
}

async fn config_get_command(key: String) -> Result<()> {
    if let Some((_client, response)) = local_runtime_config().await? {
        let config = load_persisted_config_at(&response.config_file_path)?;
        return print_json(&get_config_key(&config, &key)?);
    }

    let path = config_file_path();
    let config = load_persisted_config_at(&path)?;
    print_json(&get_config_key(&config, &key)?)
}

async fn config_set_command(key: String, value: String) -> Result<()> {
    if let Some((client, _response)) = local_runtime_config().await? {
        let response = apply_runtime_config_update(
            &client,
            http::RuntimeConfigUpdateEntry {
                key: key.clone(),
                value: Some(serde_json::Value::String(value.clone())),
                unset: false,
            },
        )
        .await?;
        let config = load_persisted_config_at(&response.config_file_path)?;
        print_config_applied_via(ConfigAppliedVia::DaemonApi);
        return print_json(&get_config_key(&config, &key)?);
    }

    let path = config_file_path();
    let transaction = PersistedConfigTransaction::begin(&path)?;
    let mut config = transaction.load()?;
    set_config_key(&mut config, &key, &value)?;
    // Write-path candidate validation: a config whose auth section would be
    // invalid is never persisted (issue #4725). Sequential single-key auth
    // writes cannot migrate local<->oidc, so the error points at the atomic
    // migration command.
    holon::config::authentication::validate_auth_candidate(&config.auth)?;
    transaction.save(&config)?;
    print_config_applied_via(ConfigAppliedVia::OfflineStore);
    print_json(&get_config_key(&config, &key)?)
}

/// `holon config set auth --file <path>`: atomic local<->oidc migration.
///
/// The file holds a complete auth section (mode, oidc, optional session). It
/// is validated as a whole and replaces `config.auth` in one write, so the
/// persisted config never passes through an invalid combination.
async fn config_set_auth_file_command(path: std::path::PathBuf) -> Result<()> {
    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("failed to read auth section file {}", path.display()))?;

    if let Some((client, _response)) = local_runtime_config().await? {
        let response = apply_runtime_config_update(
            &client,
            http::RuntimeConfigUpdateEntry {
                key: "auth".into(),
                value: Some(serde_json::Value::String(content)),
                unset: false,
            },
        )
        .await?;
        let config = load_persisted_config_at(&response.config_file_path)?;
        print_config_applied_via(ConfigAppliedVia::DaemonApi);
        return print_json(&get_config_key(&config, "auth")?);
    }

    let target = config_file_path();
    let transaction = PersistedConfigTransaction::begin(&target)?;
    let mut config = transaction.load()?;
    set_config_key(&mut config, "auth", &content)?;
    transaction.save(&config)?;
    print_config_applied_via(ConfigAppliedVia::OfflineStore);
    print_json(&get_config_key(&config, "auth")?)
}

async fn config_unset_command(key: String) -> Result<()> {
    if let Some((client, _response)) = local_runtime_config().await? {
        apply_runtime_config_update(
            &client,
            http::RuntimeConfigUpdateEntry {
                key: key.clone(),
                value: None,
                unset: true,
            },
        )
        .await?;
        print_config_applied_via(ConfigAppliedVia::DaemonApi);
        return print_json(&serde_json::json!({
            "key": key,
            "status": "unset"
        }));
    }

    let path = config_file_path();
    let transaction = PersistedConfigTransaction::begin(&path)?;
    let mut config = transaction.load()?;
    unset_config_key(&mut config, &key)?;
    // Same write-path candidate validation as `config set`: an unset that
    // would leave the persisted auth invalid is rejected before saving.
    holon::config::authentication::validate_auth_candidate(&config.auth)?;
    transaction.save(&config)?;
    print_config_applied_via(ConfigAppliedVia::OfflineStore);
    print_json(&serde_json::json!({
        "key": key,
        "status": "unset"
    }))
}

async fn config_list_command() -> Result<()> {
    if let Some((_client, response)) = local_runtime_config().await? {
        let config = load_persisted_config_at(&response.config_file_path)?;
        return print_json(&serde_json::to_value(config)?);
    }

    let path = config_file_path();
    let config = load_persisted_config_at(&path)?;
    print_json(&serde_json::to_value(config)?)
}

async fn config_schema_command() -> Result<()> {
    print_json(&serde_json::to_value(config_schema())?)
}

async fn apply_runtime_config_update(
    client: &LocalConfigClient,
    update: http::RuntimeConfigUpdateEntry,
) -> Result<http::RuntimeConfigUpdateResponse> {
    let key = update.key.clone();
    let response = client
        .update_runtime_config(&http::RuntimeConfigUpdateRequest {
            updates: vec![update],
        })
        .await?;
    let result = response
        .results
        .iter()
        .find(|result| result.key == key)
        .with_context(|| format!("daemon runtime config response omitted result for {key}"))?;
    if result.effect == http::RuntimeConfigUpdateEffect::Rejected {
        anyhow::bail!(
            "daemon rejected runtime config update for {}: {}",
            result.key,
            result.reason
        );
    }
    if result.effect == http::RuntimeConfigUpdateEffect::AcceptedRequiresRestart {
        eprintln!("daemon_update_note={}: {}", result.key, result.reason);
    }
    Ok(response)
}

async fn apply_onboarding_submission(
    config: &AppConfig,
    submission: &OnboardingWizardSubmission,
) -> Result<OnboardingApplySummary> {
    if let Some((client, _response)) = local_runtime_config().await? {
        let mut updates = vec![http::RuntimeConfigUpdateEntry {
            key: "model.default".into(),
            value: Some(serde_json::Value::String(
                submission.draft.default_model.as_string(),
            )),
            unset: false,
        }];
        match submission.draft.search {
            OnboardingSearchSelection::Disabled => {
                updates.push(http::RuntimeConfigUpdateEntry {
                    key: "web.search.enabled".into(),
                    value: Some(serde_json::json!(false)),
                    unset: false,
                });
            }
            OnboardingSearchSelection::Auto => {
                updates.extend([
                    http::RuntimeConfigUpdateEntry {
                        key: "web.search.enabled".into(),
                        value: Some(serde_json::json!(true)),
                        unset: false,
                    },
                    http::RuntimeConfigUpdateEntry {
                        key: "web.search.builtin_provider.enabled".into(),
                        value: Some(serde_json::json!(true)),
                        unset: false,
                    },
                    http::RuntimeConfigUpdateEntry {
                        key: "web.search.provider".into(),
                        value: Some(serde_json::Value::String("auto".into())),
                        unset: false,
                    },
                ]);
            }
            OnboardingSearchSelection::ManagedDuckDuckGo => {
                updates.extend([
                    http::RuntimeConfigUpdateEntry {
                        key: "web.search.enabled".into(),
                        value: Some(serde_json::json!(true)),
                        unset: false,
                    },
                    http::RuntimeConfigUpdateEntry {
                        key: "web.search.builtin_provider.enabled".into(),
                        value: Some(serde_json::json!(false)),
                        unset: false,
                    },
                    http::RuntimeConfigUpdateEntry {
                        key: "web.search.provider".into(),
                        value: Some(serde_json::Value::String("duckduckgo".into())),
                        unset: false,
                    },
                    http::RuntimeConfigUpdateEntry {
                        key: "web.search.providers".into(),
                        value: Some(serde_json::json!(["duckduckgo"])),
                        unset: false,
                    },
                ]);
            }
        }
        apply_runtime_config_updates(&client, updates).await?;
        let mut summary = apply_onboarding_wizard_draft(
            config,
            &submission.draft,
            submission.credential_material.clone(),
        )?;
        summary.applied_via = ConfigAppliedVia::DaemonApi.as_str().into();
        return Ok(summary);
    }

    apply_onboarding_wizard_draft(
        config,
        &submission.draft,
        submission.credential_material.clone(),
    )
}

async fn apply_runtime_config_updates(
    client: &LocalConfigClient,
    updates: Vec<http::RuntimeConfigUpdateEntry>,
) -> Result<http::RuntimeConfigUpdateResponse> {
    let response = client
        .update_runtime_config(&http::RuntimeConfigUpdateRequest { updates })
        .await?;
    for result in &response.results {
        if result.effect == http::RuntimeConfigUpdateEffect::Rejected {
            anyhow::bail!(
                "daemon rejected runtime config update for {}: {}",
                result.key,
                result.reason
            );
        }
        if result.effect == http::RuntimeConfigUpdateEffect::AcceptedRequiresRestart {
            eprintln!("daemon_update_note={}: {}", result.key, result.reason);
        }
    }
    Ok(response)
}

async fn handle_config_models_command(command: ConfigModelCommands) -> Result<()> {
    match command {
        ConfigModelCommands::List {
            provider,
            operation,
            all,
        } => {
            let config = AppConfig::load_for_config_inspection()?;
            let operation = operation.map(ModelOperationArg::into_media_operation);
            let mut models = match provider.as_deref() {
                Some(provider) => {
                    ensure_known_model_provider(&config, provider)?;
                    resolved_provider_models(&config, provider)
                }
                None => resolved_models(&config),
            };
            models.retain(|model| model_query::model_matches(model, operation, all));
            print_json(&serde_json::to_value(models)?)
        }
        ConfigModelCommands::Refresh { provider } => {
            let provider_id = ProviderId::parse(&provider)?;
            let config = AppConfig::load_for_config_inspection()?;
            let provider = config.providers.get(&provider_id).with_context(|| {
                format!(
                    "provider {} is not configured or built in",
                    provider_id.as_str()
                )
            })?;
            let discovery = resolved_provider_discovery(&config.stored_config, provider);
            let report = refresh_provider_models(
                provider,
                discovery.as_ref(),
                &discovery_cache_path(&config.home_dir),
            )
            .await?;
            print_json(&serde_json::to_value(report)?)
        }
    }
}

async fn handle_config_model_providers_command(command: ConfigModelProviderCommands) -> Result<()> {
    match command {
        ConfigModelProviderCommands::List { operation, all } => {
            let config = AppConfig::load_for_config_inspection()?;
            let operation = operation.map(ModelOperationArg::into_media_operation);
            let mut providers = resolved_model_providers(&config);
            providers.retain(|provider| model_query::provider_matches(provider, operation, all));
            print_json(&serde_json::to_value(providers)?)
        }
    }
}

/// Reject provider ids that no resolved provider projection knows about, so a
/// typo does not silently print an empty model array.
fn ensure_known_model_provider(config: &AppConfig, provider: &str) -> Result<()> {
    let known = resolved_model_providers(config)
        .iter()
        .any(|entry| entry.id == provider || entry.route_provider == provider);
    if known {
        return Ok(());
    }
    anyhow::bail!(
        "unknown model provider {provider}; run `holon config model-providers list` to see provider ids"
    )
}

async fn handle_config_providers_command(command: ConfigProviderCommands) -> Result<()> {
    match command {
        ConfigProviderCommands::Headers { command } => {
            let (provider, endpoint, entries, unset) = match command {
                ConfigProviderHeaderCommands::Set {
                    provider,
                    endpoint,
                    headers,
                } => (provider, endpoint, headers, false),
                ConfigProviderHeaderCommands::Unset {
                    provider,
                    endpoint,
                    names,
                } => (provider, endpoint, names, true),
            };
            let provider = ProviderId::parse(&provider)?;
            let endpoint = endpoint
                .map(|endpoint| {
                    serde_json::from_value::<ProviderEndpointId>(serde_json::Value::String(
                        endpoint,
                    ))
                })
                .transpose()?;
            if let Some((client, _)) = local_runtime_config().await? {
                let key = match endpoint.as_ref() {
                    Some(endpoint) => format!(
                        "providers.{}.endpoints.{}.headers",
                        provider.as_str(),
                        endpoint.as_str()
                    ),
                    None => format!("providers.{}.headers", provider.as_str()),
                };
                let update = if unset {
                    RuntimeProviderHeaderUpdate::Unset(entries.clone())
                } else {
                    RuntimeProviderHeaderUpdate::Set(entries.clone())
                };
                let response =
                    apply_provider_update(&client, key, Some(serde_json::to_value(update)?))
                        .await?;
                let mut names: Vec<_> = entries
                    .iter()
                    .map(|entry| {
                        entry
                            .split('=')
                            .next()
                            .unwrap_or_default()
                            .to_ascii_lowercase()
                    })
                    .collect();
                names.sort();
                return print_json(&serde_json::json!({
                    "applied_via": "daemon_api",
                    "reload_generation": response.reload.requested_generation,
                    "provider": provider.as_str(),
                    "endpoint": endpoint.as_ref().map(ProviderEndpointId::as_str),
                    "header_names": names,
                    "status": if unset { "unset" } else { "set" },
                }));
            }
            let path = config_file_path();
            let transaction = PersistedConfigTransaction::begin(&path)?;
            let mut config = transaction.load()?;
            let names = if unset {
                unset_provider_headers(&mut config, &provider, endpoint.as_ref(), &entries)?
            } else {
                set_provider_headers(&mut config, &provider, endpoint.as_ref(), &entries)?
            };
            transaction.save(&config)?;
            print_json(&serde_json::json!({
                "applied_via": "offline_store",
                "provider": provider.as_str(),
                "endpoint": endpoint.as_ref().map(ProviderEndpointId::as_str),
                "header_names": names,
                "status": if unset { "unset" } else { "set" },
            }))
        }
        ConfigProviderCommands::Set {
            provider,
            transport,
            base_url,
            credential_source,
            credential_kind,
            credential_env,
            credential_profile,
            credential_external,
        } => {
            let id = ProviderId::parse(&provider)?;
            let built_in_defaults = built_in_provider_default_config(&id)?;
            let transport = match (transport, built_in_defaults.as_ref()) {
                (Some(raw), Some(defaults)) => {
                    let parsed = ProviderTransportKind::parse(&raw)?;
                    let id_str = id.as_str();
                    if (id_str.ends_with("-anthropic") || id_str.ends_with("-openai"))
                        && parsed != defaults.transport
                    {
                        return Err(anyhow!(
                            "provider {} has fixed transport {}; remove --transport or set it to {}",
                            id_str,
                            defaults.transport.as_str(),
                            defaults.transport.as_str()
                        ));
                    }
                    parsed
                }
                (Some(raw), None) => ProviderTransportKind::parse(&raw)?,
                (None, Some(defaults)) => defaults.transport,
                (None, None) => {
                    return Err(anyhow!(
                        "provider {} requires --transport when no built-in default exists",
                        id.as_str()
                    ));
                }
            };
            let base_url = match (base_url, built_in_defaults.as_ref()) {
                (Some(value), _) => value,
                (None, Some(defaults)) => defaults.base_url.clone(),
                (None, None) => {
                    return Err(anyhow!(
                        "provider {} requires --base-url when no built-in default exists",
                        id.as_str()
                    ));
                }
            };
            let provider_config = ProviderConfigFile {
                headers: Default::default(),
                cache_capabilities: None,
                transport,
                base_url,
                auth: ProviderAuthConfig {
                    source: CredentialSource::parse(&credential_source)?,
                    kind: CredentialKind::parse(&credential_kind)?,
                    env: credential_env,
                    profile: credential_profile.map(|value| value.trim().to_string()),
                    external: credential_external,
                    client_id: None,
                },
                reasoning_effort: None,
                builtin_web_search: None,
                discovery: None,
                endpoints: BTreeMap::new(),
                plans: BTreeMap::new(),
            };
            // Replace the same whole definition as the offline command, in
            // one PATCH; omitted fields must not survive as stale overrides.
            let (generation, effective_home) =
                if let Some((client, daemon)) = local_runtime_config().await? {
                    let home = daemon
                        .config_file_path
                        .parent()
                        .context("local daemon did not report a configuration directory")?
                        .to_owned();
                    let response = apply_provider_update(
                        &client,
                        format!("providers.{}", id.as_str()),
                        Some(serde_json::to_value(provider_config)?),
                    )
                    .await?;
                    (Some(response.reload.requested_generation), Some(home))
                } else {
                    validate_provider_config(&id, &provider_config)?;
                    let path = config_file_path();
                    let transaction = PersistedConfigTransaction::begin(&path)?;
                    let mut config = transaction.load()?;
                    config.providers.insert(id.clone(), provider_config);
                    transaction.save(&config)?;
                    (None, None)
                };

            // Reload is asynchronous; use the persisted definition to keep
            // the same provider and discovery views as the offline command.
            let effective = AppConfig::load_with_home_for_config_inspection(effective_home)?;
            let provider = effective.providers.get(&id).with_context(|| {
                format!("provider {} was saved but did not resolve", id.as_str())
            })?;
            let discovery = discovery_cache_status_for_provider(
                provider,
                resolved_provider_discovery(&effective.stored_config, provider).as_ref(),
                &effective.model_discovery_cache,
                DEFAULT_DISCOVERY_CACHE_TTL,
                false,
            );
            let refresh_command = discovery
                .supports_auto_refresh
                .then(|| format!("holon config models refresh --provider {}", id.as_str()));
            let mut result = serde_json::json!({
                "applied_via": "offline_store",
                "provider": provider_config_view(&effective, provider),
                "model_discovery": discovery,
                "next_step": refresh_command,
            });
            if let Some(generation) = generation {
                result["applied_via"] = serde_json::json!("daemon_api");
                result["reload_generation"] = serde_json::json!(generation);
            }
            print_json(&result)
        }
        ConfigProviderCommands::Get { provider } => {
            let id = ProviderId::parse(&provider)?;
            let config = AppConfig::load_for_config_inspection()?;
            let provider = config
                .providers
                .get(&id)
                .with_context(|| format!("unknown provider {}", id.as_str()))?;
            print_json(&serde_json::to_value(provider_config_view(
                &config, provider,
            ))?)
        }
        ConfigProviderCommands::List => {
            let config = AppConfig::load_for_config_inspection()?;
            print_json(&serde_json::to_value(provider_config_views(&config))?)
        }
        ConfigProviderCommands::Remove { provider } => {
            let id = ProviderId::parse(&provider)?;
            if let Some((client, _)) = local_runtime_config().await? {
                let response =
                    apply_provider_update(&client, format!("providers.{}", id.as_str()), None)
                        .await?;
                return print_json(&serde_json::json!({
                    "applied_via": "daemon_api",
                    "reload_generation": response.reload.requested_generation,
                    "provider": id.as_str(),
                    "status": if response.changed { "removed" } else { "not_configured" },
                }));
            }
            let path = config_file_path();
            let transaction = PersistedConfigTransaction::begin(&path)?;
            let mut config = transaction.load()?;
            let removed = config.providers.remove(&id).is_some();
            transaction.save(&config)?;
            print_json(&serde_json::json!({
                "applied_via": "offline_store",
                "provider": id.as_str(),
                "status": if removed { "removed" } else { "not_configured" },
            }))
        }
        ConfigProviderCommands::Doctor { provider } => {
            let id = ProviderId::parse(&provider)?;
            let config = AppConfig::load_for_config_inspection()?;
            let provider_cfg = config
                .providers
                .get(&id)
                .with_context(|| format!("unknown provider {}", id.as_str()))?;
            let doctor = provider_doctor(&config);
            let chain_entries = doctor["providers"]
                .as_array()
                .map(|entries| {
                    entries
                        .iter()
                        .filter(|entry| entry["provider"].as_str() == Some(id.as_str()))
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let is_llamacpp = provider_cfg.route_provider.as_str() == "llamacpp";
            let mut report = if is_llamacpp {
                llamacpp_discovery_doctor(&config, provider_cfg).await
            } else {
                serde_json::json!({})
            };
            report["provider"] = serde_json::to_value(provider_config_view(&config, provider_cfg))?;
            if is_llamacpp {
                report["provider"]["base_url"] = report["discovery"]["base_url"].clone();
            }
            report["model_chain_diagnostics"] = serde_json::json!(chain_entries);
            print_json(&report)
        }
    }
}

async fn apply_provider_update(
    client: &LocalConfigClient,
    key: String,
    value: Option<serde_json::Value>,
) -> Result<http::RuntimeConfigUpdateResponse> {
    apply_runtime_config_update(
        client,
        http::RuntimeConfigUpdateEntry {
            key,
            unset: value.is_none(),
            value,
        },
    )
    .await
}

fn warn_legacy_acp_config(path: &std::path::Path) {
    if holon::config::has_legacy_acp_config_at(path) {
        eprintln!("warning: {}", holon::config::LEGACY_ACP_CONFIG_WARNING);
    }
}

fn config_file_path() -> std::path::PathBuf {
    let home_dir = std::env::var("HOLON_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| default_holon_home());
    persisted_config_path(&home_dir)
}

fn credential_maintenance_lease() -> Result<RuntimeDbLock> {
    let home = credential_home()?;
    RuntimeDbLock::try_lock(AppConfig::maintenance_lock_path_for_home(&home))
}

fn credential_home() -> Result<std::path::PathBuf> {
    match std::env::var("HOLON_HOME") {
        Ok(home) if !home.is_empty() => Ok(home.into()),
        Err(std::env::VarError::NotPresent) => Ok(default_holon_home()),
        _ => anyhow::bail!("invalid HOLON_HOME"),
    }
}

fn trim_trailing_newlines(value: &mut String) {
    while value.ends_with('\n') || value.ends_with('\r') {
        value.pop();
    }
}

fn print_json(value: &serde_json::Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(std::io::stderr().is_terminal())
        .with_writer(std::io::stderr)
        .try_init();
}
