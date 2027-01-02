use super::*;
use serde_json::json;

fn spec(name: &str) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: String::new(),
        input_schema: json!({}),
        freeform_grammar: None,
    }
}

#[test]
fn test_sleep_and_retired_sections_are_not_emitted() {
    let sections = tool_sections(&[spec("ExecCommand"), spec("TaskOutput")]);
    for retired in [
        "tool_sleep",
        "tool_read",
        "tool_glob",
        "tool_grep",
        "tool_task_control",
    ] {
        assert!(
            !sections.iter().any(|s| s.name == retired),
            "unexpected section {retired}"
        );
    }
}

#[test]
fn test_agent_invocation_section_gating_and_core_routing_invariants() {
    for name in [tn::CREATE_AGENT, tn::INVOKE_AGENT, tn::SEND_AGENT_MESSAGE] {
        let sections = tool_sections(&[spec(name)]);
        let content = &sections
            .iter()
            .find(|section| section.name == "tool_agent_invocation")
            .expect("agent invocation section")
            .content;
        assert!(content.contains("agent_contract"));
        assert!(content.contains("creation provenance or lineage"));
        assert!(content.contains("task-result channel"));
        assert!(!content.contains("Reply to the operator for operator work"));
        assert!(!content.contains("TaskOutput"));
    }

    let send_only = &tool_sections(&[spec("SendAgentMessage")])[0].content;
    assert!(send_only.contains("reply_context_id"));
    assert!(send_only.contains("forward=true"));
    assert!(!send_only.contains("new_subagent"));
    assert!(!send_only.contains("CreateAgent"));
    assert!(!send_only.contains("holon tail"));

    let create_only = &tool_sections(&[spec("CreateAgent")])[0].content;
    assert!(create_only.contains("CreateAgent"));
    assert!(create_only.contains("real parallelism"));
    assert!(!create_only.contains("new_subagent"));
    assert!(!create_only.contains("reply_context_id"));

    let invoke_content = &tool_sections(&[spec("InvokeAgent")])[0].content;
    assert!(invoke_content.contains("existing_agent"));
    assert!(invoke_content.contains("new_subagent"));
    assert!(invoke_content.contains("SendAgentMessage"));
    assert!(invoke_content.contains("`TaskStatus`"));
    assert!(invoke_content.contains("`TaskInput`"));
    assert!(invoke_content.contains("`TaskStop`"));
    assert!(!invoke_content.contains("reply_context_id"));

    let invoke_with_cli = &tool_sections(&[spec("InvokeAgent"), spec("ExecCommand")])
        .into_iter()
        .find(|s| s.name == "tool_agent_invocation")
        .expect("agent invocation with cli")
        .content;
    assert!(invoke_with_cli.contains("holon docs agents"));
    assert!(invoke_with_cli.contains("`holon task status`"));
    assert!(invoke_with_cli.contains("`holon task input`"));
    assert!(invoke_with_cli.contains("`holon task stop`"));
    for hidden in [
        "TaskStatus",
        "TaskInput",
        "TaskStop",
        "ListTasks",
        "GetAgent",
        "ListSubagents",
    ] {
        assert!(
            !invoke_with_cli.contains(hidden),
            "CLI agent invocation guidance must not mention hidden tool {hidden}"
        );
    }

    assert!(!tool_sections(&[])
        .iter()
        .any(|section| section.name == "tool_agent_invocation"));
}

#[test]
fn test_single_tool_sections_preserve_contract_invariants() {
    let cases: &[(&str, &str, &str, &[&str], &[&str])] = &[
        (
            "get_agent",
            "GetAgent",
            "tool_get_agent",
            &["read-only", "TaskStatus"],
            &["TaskOutput"],
        ),
        (
            "enqueue",
            "Enqueue",
            "tool_enqueue",
            &["receipt", "never inherits operator authority"],
            &[],
        ),
        (
            "exec_command_batch",
            "ExecCommandBatch",
            "tool_exec_command_batch",
            &["does not promote", "ExecCommand"],
            &["shell-level `&`"],
        ),
        (
            "workspace",
            "SwitchWorkspace",
            "tool_workspace",
            &["active workspace", "agent_home", "Shell `cd`"],
            &["workspace://"],
        ),
    ];

    for &(case, tool_name, section_name, required, forbidden) in cases {
        let sections = tool_sections(&[spec(tool_name)]);
        let section = sections
            .iter()
            .find(|s| s.name == section_name)
            .unwrap_or_else(|| panic!("case={case}: missing section {section_name}"));
        for needle in required {
            assert!(
                section.content.contains(needle),
                "case={case}: missing {needle:?}"
            );
        }
        for needle in forbidden {
            assert!(
                !section.content.contains(needle),
                "case={case}: unexpected {needle:?}"
            );
        }
    }
}

#[test]
fn test_task_control_section_gating_and_non_polling_invariants() {
    for trigger in ["ListTasks", "TaskStatus", "TaskInput", "TaskStop"] {
        let sections = tool_sections(&[spec(trigger)]);
        let section = sections
            .iter()
            .find(|s| s.name == "tool_task_control")
            .unwrap_or_else(|| panic!("task control section for {trigger}"));
        assert!(section.content.contains("TaskStatus"));
        assert!(section.content.contains("WaitFor"));
        assert!(section.content.contains("accepts_input"));
        assert!(!section.content.contains("TaskOutput"));
        assert!(!section.content.contains("holon task output"));
    }
}

#[test]
fn test_exec_command_and_holon_cli_invariants() {
    let sections = tool_sections(&[spec("ExecCommand")]);
    let exec = sections
        .iter()
        .find(|s| s.name == "tool_exec_command")
        .expect("exec command section");
    assert!(exec.content.contains("rg -n"));
    assert!(exec.content.contains("reuse_running"));
    assert!(!exec.content.contains("disposition=promoted_to_task"));

    let cli = sections
        .iter()
        .find(|s| s.name == "holon_cli_contract")
        .expect("holon cli contract section");
    assert!(cli.content.contains("not authentication"));
    assert!(cli.content.contains("holon commands"));
    assert!(cli.content.contains("holon context"));
    assert!(cli.content.contains("holon docs"));
    assert!(cli
        .content
        .contains("holon timer create | list | get | edit | pause | resume | cancel"));
    assert!(cli.content.contains("--after-ms <ms> [--every-ms <ms>]"));
    assert!(cli.content.contains("--at <rfc3339>"));
    assert!(cli
        .content
        .contains("--calendar-expression <expr> --timezone <tz>"));
    assert!(cli.content.contains("--title"));
    assert!(cli.content.contains("--instruction"));
    assert!(cli
        .content
        .contains("holon workspace status | attach | detach | switch"));
    assert!(cli
        .content
        .contains("holon workspace worktree create | remove"));
    assert!(cli
        .content
        .contains("holon agent get | list --supervisor self | list --parent self | list --all | create | delete | enqueue"));
    assert!(cli.content.contains("holon work-item list | get"));
    assert!(cli
        .content
        .contains("holon task list | status | input | stop"));
    assert!(cli.content.contains("--expected-incarnation"));
    assert!(cli.content.contains("recursive `holon run`"));
    assert!(!cli.content.contains("/apps/{agent_id}/{app_id}/"));
    assert!(!cli.content.contains("DeleteAgent(agent_id, incarnation)"));
    assert!(!cli.content.contains("remove only that owned child"));
}

#[test]
fn test_work_item_sections_preserve_lifecycle_invariants() {
    let write_sections = tool_sections(&[spec("CreateWorkItem")]);
    let write = write_sections
        .iter()
        .find(|s| s.name == "tool_work_item_write")
        .expect("work item write section");
    assert!(write.content.contains("plan_artifact.path"));
    assert!(write.content.contains("current_work_item"));
    assert!(write.content.contains("in-turn recap footprint"));
    assert!(
        !write.content.contains("ListWorkItems"),
        "ListWorkItems guidance must be gated out when ListWorkItems is absent"
    );
    assert!(
        !write.content.contains("holon work-item list"),
        "CLI work-item guidance must be gated out when ExecCommand is absent"
    );
    assert!(write.content.contains("plan_status"));
    assert!(write.content.contains("WaitFor"));
    assert!(write.content.contains("CompleteWorkItem"));
    assert!(!write.content.contains("complete it first"));
    assert!(!write.content.contains("result_summary"));

    let write_with_shell_sections = tool_sections(&[spec("CreateWorkItem"), spec("ExecCommand")]);
    let write_with_shell = write_with_shell_sections
        .iter()
        .find(|s| s.name == "tool_work_item_write")
        .expect("work item write section with ExecCommand");
    assert!(write_with_shell.content.contains("holon work-item list"));
    assert!(
        !write_with_shell.content.contains("ListWorkItems"),
        "ListWorkItems guidance must be omitted when shell hides ListWorkItems"
    );

    let write_with_list_sections = tool_sections(&[spec("CreateWorkItem"), spec("ListWorkItems")]);
    let write_with_list = write_with_list_sections
        .iter()
        .find(|s| s.name == "tool_work_item_write")
        .expect("work item write section with ListWorkItems");
    assert!(write_with_list.content.contains("ListWorkItems"));
    assert!(
        !write_with_list.content.contains("holon work-item list"),
        "CLI work-item guidance must be omitted when ExecCommand is absent"
    );

    let write_with_both_sections = tool_sections(&[
        spec("CreateWorkItem"),
        spec("ListWorkItems"),
        spec("ExecCommand"),
    ]);
    let write_with_both = write_with_both_sections
        .iter()
        .find(|s| s.name == "tool_work_item_write")
        .expect("work item write section with ListWorkItems and ExecCommand");
    assert!(write_with_both
        .content
        .contains("`ListWorkItems` / `holon work-item list`"));

    let sched = write_sections
        .iter()
        .find(|s| s.name == "tool_work_item_scheduling")
        .expect("work item scheduling section");
    assert!(sched.content.contains("runtime_scheduling_contract"));
    assert!(sched
        .content
        .contains("Ending a response only yields the turn"));
    assert!(!sched.content.contains("continuation frame"));
    assert!(
        !write.content.contains("PickWorkItem") && !sched.content.contains("PickWorkItem"),
        "PickWorkItem guidance must be gated out when PickWorkItem is absent"
    );

    let with_pick = tool_sections(&[spec("CreateWorkItem"), spec("PickWorkItem")]);
    assert!(with_pick
        .iter()
        .find(|s| s.name == "tool_work_item_write")
        .unwrap()
        .content
        .contains("PickWorkItem"));
    assert!(with_pick
        .iter()
        .find(|s| s.name == "tool_work_item_scheduling")
        .unwrap()
        .content
        .contains("PickWorkItem"));

    let read_sections = tool_sections(&[spec("GetWorkItem"), spec("ListWorkItems")]);
    assert_eq!(
        read_sections
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        vec!["tool_work_item_read"],
        "read-only WorkItem surfaces must not emit write or scheduling transition sections"
    );
    let read = &read_sections[0];
    assert!(read.content.contains("ListWorkItems"));
    assert!(read.content.contains("GetWorkItem"));
    for write_tool in ["PickWorkItem", "UpdateWorkItem", "CompleteWorkItem"] {
        assert!(
            !read.content.contains(write_tool),
            "read-only WorkItem guidance must not recommend absent write tool {write_tool}"
        );
    }
}

#[test]
fn test_wait_for_and_timer_sections_preserve_ownership_and_wake_invariants() {
    let wait_sections = tool_sections(&[spec("WaitFor")]);
    let wait = wait_sections
        .iter()
        .find(|s| s.name == "tool_wait_for")
        .expect("wait for section");
    for required in [
        "runtime_scheduling_contract",
        "Event Inbox subscriptions or webhooks",
        "continue_turn",
        "yield_and_wait",
        "yield_and_reenter",
        "awaiting_final_report",
        "independent business blockers",
        "stale bindings or revisions fail closed",
    ] {
        assert!(wait.content.contains(required), "missing {required}");
    }
    assert!(!wait.content.contains("execution-bound WorkItem first"));
    assert!(!wait.content.contains("To wait on another WorkItem"));

    let timer_sections = tool_sections(&[spec("CreateTimer")]);
    let timer = timer_sections
        .iter()
        .find(|s| s.name == "tool_timer")
        .expect("timer section");
    assert!(timer.content.contains("does not pause the current turn"));
    assert!(timer.content.contains("WaitFor"));
    assert!(timer.content.contains("CancelTimer"));
}

#[test]
fn test_apply_patch_surface_exclusivity_between_json_and_codex_dsl() {
    let json_sections = tool_sections(&[spec("ApplyPatch")]);
    assert!(
        !json_sections.iter().any(|s| s.name == "tool_file_mutation"),
        "file mutation guidance must be consolidated into tool_apply_patch"
    );
    let json_patch = json_sections
        .iter()
        .find(|s| s.name == "tool_apply_patch")
        .expect("json apply patch section");
    assert!(json_patch
        .content
        .contains("Current ApplyPatch surface is a JSON/function tool"));
    assert!(json_patch.content.contains("--- a/relative/path"));
    assert!(!json_patch
        .content
        .contains("Current ApplyPatch surface is Codex DSL freeform"));
    assert!(!json_patch.content.contains("*** Begin Patch"));

    let dsl_sections = tool_sections(&[ToolSpec {
        name: "ApplyPatch".into(),
        description: String::new(),
        input_schema: json!({}),
        freeform_grammar: Some(holon_domain::ToolFreeformGrammar {
            syntax: "lark".into(),
            definition: "start: /.+/".into(),
        }),
    }]);
    assert!(!dsl_sections.iter().any(|s| s.name == "tool_file_mutation"));
    let dsl_patch = dsl_sections
        .iter()
        .find(|s| s.name == "tool_apply_patch")
        .expect("dsl apply patch section");
    assert!(dsl_patch
        .content
        .contains("Current ApplyPatch surface is Codex DSL freeform"));
    assert!(dsl_patch.content.contains("*** Begin Patch"));
    assert!(!dsl_patch.content.contains("--- a/relative/path"));
    assert!(!dsl_patch
        .content
        .contains("Current ApplyPatch surface is a JSON/function tool"));
}

#[test]
fn test_all_registered_tool_families_emit_non_empty_sections() {
    let tools = [
        "WaitFor",
        "CreateTimer",
        "CreateAgent",
        "GetAgent",
        "Enqueue",
        "CreateWorkItem",
        "GetWorkItem",
        "TaskStatus",
        "ExecCommand",
        "ExecCommandBatch",
        "ApplyPatch",
        "SwitchWorkspace",
    ]
    .into_iter()
    .map(spec)
    .collect::<Vec<_>>();

    let sections = tool_sections(&tools);
    assert!(!sections.is_empty());
    for section in &sections {
        assert!(
            !section.content.trim().is_empty(),
            "empty content for {}",
            section.name
        );
    }
    assert!(tool_sections(&[]).is_empty());
}

#[test]
fn test_shell_surface_hides_cli_replaced_sections_and_trims_create_agent_guidance() {
    let shell_tools = [
        tn::EXEC_COMMAND,
        tn::APPLY_PATCH,
        tn::WAIT_FOR,
        tn::INVOKE_AGENT,
        tn::SEND_AGENT_MESSAGE,
        tn::ENQUEUE,
    ]
    .into_iter()
    .map(spec)
    .collect::<Vec<_>>();
    let sections = tool_sections(&shell_tools);
    for omitted in ["tool_timer", "tool_workspace", "tool_get_agent"] {
        assert!(
            !sections.iter().any(|s| s.name == omitted),
            "shell surface must omit {omitted}"
        );
    }
    let agent_invocation = sections
        .iter()
        .find(|s| s.name == "tool_agent_invocation")
        .expect("tool_agent_invocation should remain for InvokeAgent/SendAgentMessage");
    assert!(!agent_invocation.content.contains("CreateAgent"));
    assert!(agent_invocation.content.contains("InvokeAgent"));
    assert!(agent_invocation.content.contains("SendAgentMessage"));
    assert!(agent_invocation.content.contains("holon docs agents"));
    assert!(agent_invocation.content.contains("`holon task status`"));
    for hidden in [
        "TaskStatus",
        "TaskInput",
        "TaskStop",
        "ListTasks",
        "GetAgent",
        "ListSubagents",
    ] {
        assert!(
            !agent_invocation.content.contains(hidden),
            "shell tool_agent_invocation must not mention hidden tool {hidden}"
        );
    }
}

#[test]
fn test_guidance_normalizes_line_endings() {
    assert_eq!(guidance("one\r\ntwo\r\n"), "one\ntwo");
    assert_eq!(guidance("one\ntwo\n\n"), "one\ntwo");
}
