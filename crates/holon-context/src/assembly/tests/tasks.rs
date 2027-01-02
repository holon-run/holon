use super::*;
use crate::render::tasks::ACTIVE_TASKS_CONTEXT_LIMIT;
use holon_domain::{TaskKind, TaskRecord, TaskStatus};

fn active_task(id: &str, detail: Option<serde_json::Value>) -> TaskRecord {
    let now = chrono::Utc::now();
    TaskRecord {
        id: id.into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: Some("work-current".into()),
        summary: Some("Run a long verification task".into()),
        detail,
        recovery: None,
    }
}

fn context_for_tasks(active_tasks: Vec<TaskRecord>, active_task_count: usize) -> ContextAssembly {
    let agent = AgentState::new("default");
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Continue".into(),
        },
    );
    let fixture = Fixture {
        active_tasks,
        active_task_count,
        ..Fixture::default()
    };
    fixture
        .build_context(
            &agent,
            &execution_snapshot_for(&agent),
            &SkillsRuntimeView::default(),
            &message,
            None,
            &ContextConfig::default(),
        )
        .unwrap()
}

#[test]
fn build_context_projects_active_command_task_and_omits_when_empty() {
    let empty = context_for_tasks(Vec::new(), 0);
    assert!(empty
        .plan
        .sections
        .iter()
        .all(|section| section.name != "active_tasks"));

    let task = active_task(
        "task-running",
        Some(json!({
            "cmd": "cargo test a_very_long_target_name_that_should_still_be_previewed_without_reading_output",
            "cmd_digest": "cmd-123",
            "workdir": "/workspace",
            "tty": true,
            "accepts_input": true,
            "input_target": "stdin",
            "output_path": "/tmp/holon-task-output.txt",
        })),
    );

    let built = context_for_tasks(vec![task], 1);
    let active_tasks = built
        .plan
        .sections
        .iter()
        .find(|section| section.name == "active_tasks")
        .expect("active_tasks section")
        .content
        .clone();

    assert!(active_tasks.contains("Active managed tasks"));
    assert!(active_tasks.contains("- task_id: task-running"));
    assert!(active_tasks.contains("task_ref: task:task-running"));
    assert!(active_tasks.contains("kind: command_task"));
    assert!(active_tasks.contains("summary: Run a long verification task"));
    assert!(active_tasks.contains("associated_work_item: work-current"));
    assert!(active_tasks.contains("cmd_preview: cargo test"));
    assert!(active_tasks.contains("cmd_digest: cmd-123"));
    assert!(active_tasks.contains("workdir: /workspace"));
    assert!(active_tasks.contains("tty: true"));
    assert!(active_tasks.contains("accepts_input: true"));
    assert!(active_tasks.contains("input_target: stdin"));
    assert!(active_tasks.contains("output_path: /tmp/holon-task-output.txt"));
    assert!(active_tasks.contains("use TaskStatus(task-running)"));
    assert!(active_tasks.contains("runtime-confirmed command files"));
    assert!(active_tasks.contains("bounded holon tail --agent"));
    assert!(active_tasks.contains("WaitFor(wake=task_result, resource=task-running)"));
    assert!(!active_tasks.contains("TaskOutput"));
    assert!(!active_tasks.contains("status: running"));
    assert!(!active_tasks.contains("wait_policy"));
}

#[test]
fn build_context_sanitizes_active_task_scalars_and_command_preview() {
    let task = TaskRecord {
        summary: Some("Run verification\ninjected: true".to_string()),
        work_item_id: Some("work-current\nspoofed: true".to_string()),
        ..active_task(
            "task-running",
            Some(json!({
                "cmd": "TOKEN=abc123 python - <<'PY'\nprint('FINAL_SECRET_MARKER')\nPY",
                "cmd_digest": "cmd-123\nspoofed: true",
                "workdir": "/workspace\nspoofed: true",
                "output_path": "/tmp/holon-task-output.txt\nspoofed: true",
            })),
        )
    };

    let built = context_for_tasks(vec![task], 1);
    let active_tasks = built
        .plan
        .sections
        .iter()
        .find(|section| section.name == "active_tasks")
        .expect("active_tasks section")
        .content
        .clone();

    assert!(active_tasks.contains("summary: Run verification injected: true"));
    assert!(active_tasks.contains("associated_work_item: work-current spoofed: true"));
    assert!(
        active_tasks.contains("cmd_preview: [omitted: command contains heredoc or inline script]")
    );
    assert!(active_tasks.contains("cmd_digest: cmd-123 spoofed: true"));
    assert!(active_tasks.contains("workdir: /workspace spoofed: true"));
    assert!(active_tasks.contains("output_path: /tmp/holon-task-output.txt spoofed: true"));
    assert!(!active_tasks.contains("TOKEN=abc123"));
    assert!(!active_tasks.contains("FINAL_SECRET_MARKER"));
    assert!(!active_tasks.contains("\ninjected: true"));
    assert!(!active_tasks.contains("\nspoofed: true"));
}

#[test]
fn build_context_limits_active_tasks_and_reports_hidden_count() {
    let tasks = (0..ACTIVE_TASKS_CONTEXT_LIMIT)
        .map(|index| active_task(&format!("task-{index}"), None))
        .collect();
    let built = context_for_tasks(tasks, ACTIVE_TASKS_CONTEXT_LIMIT + 1);
    let active_tasks = built
        .plan
        .sections
        .iter()
        .find(|section| section.name == "active_tasks")
        .expect("active_tasks section")
        .content
        .clone();

    assert_eq!(
        active_tasks.matches("- task_id:").count(),
        ACTIVE_TASKS_CONTEXT_LIMIT
    );
    assert!(active_tasks.contains("... 1 more active tasks not shown"));
    assert!(active_tasks.contains("use ListTasks for the full active task list"));
}

#[test]
fn build_context_uses_cli_task_hints_on_shell_surface() {
    let agent = AgentState::new("default");
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Continue".into(),
        },
    );
    let tasks = (0..ACTIVE_TASKS_CONTEXT_LIMIT)
        .map(|index| active_task(&format!("task-{index}"), None))
        .collect();
    let fixture = Fixture {
        active_tasks: tasks,
        active_task_count: ACTIVE_TASKS_CONTEXT_LIMIT + 2,
        task_inspection_surface: TaskInspectionSurface::HolonCli,
        ..Fixture::default()
    };
    let built = fixture
        .build_context(
            &agent,
            &execution_snapshot_for(&agent),
            &SkillsRuntimeView::default(),
            &message,
            None,
            &ContextConfig::default(),
        )
        .unwrap();
    let active_tasks = built
        .plan
        .sections
        .iter()
        .find(|section| section.name == "active_tasks")
        .expect("active_tasks section")
        .content
        .clone();

    assert!(active_tasks.contains("use holon task list for the full list"));
    assert!(active_tasks.contains("status: use holon task status task-0 for lifecycle details"));
    assert!(active_tasks.contains(
        "... 2 more active tasks not shown; use holon task list for the full active task list."
    ));
    for hidden in [
        "TaskStatus",
        "TaskInput",
        "TaskStop",
        "ListTasks",
        "GetAgent",
        "ListSubagents",
    ] {
        assert!(
            !active_tasks.contains(hidden),
            "shell active_tasks must not reference hidden native tool {hidden}:\n{active_tasks}"
        );
    }
}
