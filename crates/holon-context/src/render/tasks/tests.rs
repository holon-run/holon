use super::*;
use holon_domain::{TaskKind, TaskStatus};
use serde_json::json;

#[test]
fn active_task_text_uses_redacted_command_and_bounds_inline_fields() {
    let now = chrono::Utc::now();
    let task = TaskRecord {
        id: "task-active".into(),
        agent_id: "agent".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: Some("work-current\nspoofed: true".into()),
        summary: Some("Run verification\ninjected: true".into()),
        detail: Some(json!({
            "cmd": "PRIVATE_COMMAND",
            "cmd_digest": "digest\nspoofed: true",
            "workdir": "/workspace\nspoofed: true",
            "output_path": "/tmp/output\nspoofed: true",
        })),
        recovery: None,
    };
    let mut terminal = task.clone();
    terminal.id = "task-terminal".into();
    terminal.status = TaskStatus::Completed;
    let text = render_active_tasks(
        &[task, terminal],
        3,
        TaskInspectionSurface::NativeTools,
        |cmd| {
            assert_eq!(cmd, "PRIVATE_COMMAND");
            "redacted\npreview".into()
        },
    );
    assert!(text.contains("summary: Run verification injected: true"));
    assert!(text.contains("associated_work_item: work-current spoofed: true"));
    assert!(text.contains("cmd_preview: redacted preview"));
    assert!(text.contains("cmd_digest: digest spoofed: true"));
    assert!(text.contains("workdir: /workspace spoofed: true"));
    assert!(text.contains("output_path: /tmp/output spoofed: true"));
    assert!(text.contains("use ListTasks for the full list"));
    assert!(text.contains("status: use TaskStatus(task-active) for lifecycle details"));
    assert!(text.contains(
        "... 1 more active tasks not shown; use ListTasks for the full active task list."
    ));
    assert!(!text.contains("task-terminal"));
    assert!(!text.contains("PRIVATE_COMMAND"));
    assert!(!text.contains("\ninjected: true"));
    assert!(!text.contains("\nspoofed: true"));
}

#[test]
fn active_task_text_uses_holon_cli_commands_on_cli_surface() {
    let now = chrono::Utc::now();
    let task = TaskRecord {
        id: "task-active".into(),
        agent_id: "agent".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: Some("work-current".into()),
        summary: Some("Run verification".into()),
        detail: None,
        recovery: None,
    };
    let text = render_active_tasks(&[task], 3, TaskInspectionSurface::HolonCli, |cmd| {
        cmd.to_string()
    });
    assert!(text.contains("use holon task list for the full list"));
    assert!(text.contains("status: use holon task status task-active for lifecycle details"));
    assert!(text.contains(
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
            !text.contains(hidden),
            "CLI active_tasks output must not mention hidden tool {hidden}:\n{text}"
        );
    }

    let spec = |name: &str| ToolSpec {
        name: name.into(),
        description: String::new(),
        input_schema: json!({}),
        freeform_grammar: None,
    };
    assert_eq!(
        TaskInspectionSurface::from_available_tools(&[spec("ExecCommand"), spec("WaitFor")]),
        TaskInspectionSurface::HolonCli
    );
    assert_eq!(
        TaskInspectionSurface::from_available_tools(&[spec("TaskStatus"), spec("ListTasks")]),
        TaskInspectionSurface::NativeTools
    );
    assert_eq!(
        TaskInspectionSurface::from_available_tools(&[spec("ExecCommand"), spec("TaskStatus")]),
        TaskInspectionSurface::NativeTools
    );
}
