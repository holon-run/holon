//! Tests for the top-level `--json` flag: where it parses, how each selected
//! command classifies it, and how it resolves against `--output` formats.

use super::*;
use clap::{CommandFactory, FromArgMatches, Parser};
use JsonOutputSupport::{Contract, Native, OutputFormat, Unsupported};

fn parse(argv: &[&str]) -> Cli {
    Cli::try_parse_from(argv.iter().copied())
        .unwrap_or_else(|error| panic!("parse {argv:?}: {error}"))
}

#[test]
fn json_flag_is_global_across_the_command_tree() {
    // The contract covers a leading top-level `--json` and a trailing one
    // placed after the selected leaf.
    for (group, leaf) in [
        (&["config"][..], &["schema"][..]),
        (&["timer"][..], &["get", "timer-1"][..]),
        (&["agent"][..], &["timezone", "set", "UTC"][..]),
        (&["prompt"][..], &["--agent", "main", "hello"][..]),
        (&["control"][..], &["stop", "--agent", "main"][..]),
        (&["transcript"][..], &["--agent", "main"][..]),
        (
            &["tail"][..],
            &["--agent", "main", "--include-progress"][..],
        ),
        (&["models-dev"][..], &["validate"][..]),
    ] {
        let leading = [vec!["holon", "--json"], group.to_vec(), leaf.to_vec()].concat();
        let trailing = [vec!["holon"], group.to_vec(), leaf.to_vec(), vec!["--json"]].concat();
        assert!(parse(&leading).json, "{leading:?} should request JSON");
        assert!(parse(&trailing).json, "{trailing:?} should request JSON");
    }
    for argv in [
        &["holon", "config", "schema"][..],
        &["holon", "timer", "get", "timer-1", "--output", "json"][..],
    ] {
        assert!(
            !parse(&argv).json,
            "{argv:?} should not request JSON implicitly"
        );
    }
    let both = [
        "holon", "timer", "get", "timer-1", "--json", "--output", "json",
    ];
    assert!(
        parse(&both).json,
        "{both:?} should accept `--json` beside `--output json`"
    );
}

#[test]
fn two_step_parse_reports_the_selected_leaf_path() {
    // `run_main` parses in two steps so it can classify the selected command
    // before any handler runs; the result must equal a direct parse.
    for (argv, expected_path) in [
        (vec!["holon", "--json", "docs", "skills"], vec!["docs"]),
        (vec!["holon", "docs", "--output", "json"], vec!["docs"]),
        (
            vec!["holon", "agent", "list", "--json"],
            vec!["agent", "list"],
        ),
        (
            vec!["holon", "--json", "agent", "timezone", "set", "UTC"],
            vec!["agent", "timezone", "set"],
        ),
        (
            vec!["holon", "timer", "get", "timer-1", "--output", "text"],
            vec!["timer", "get"],
        ),
        (
            vec!["holon", "daemon", "status", "--json"],
            vec!["daemon", "status"],
        ),
    ] {
        let direct = parse(&argv);
        let matches = Cli::command()
            .try_get_matches_from(argv.iter().copied())
            .unwrap_or_else(|error| panic!("get matches for {argv:?}: {error}"));
        assert_eq!(command_path(&matches), expected_path, "{argv:?}");
        let stepped = Cli::from_arg_matches(&matches)
            .unwrap_or_else(|error| panic!("build Cli for {argv:?}: {error}"));
        assert_eq!(format!("{stepped:?}"), format!("{direct:?}"), "{argv:?}");
    }
}

#[test]
fn explicit_output_is_detected_only_where_the_caller_passed_it() {
    // `run_main` reads this before any handler runs. Every level of the
    // selected path is probed without assuming the command declares
    // `--output`; an unguarded lookup panics on e.g. `agent delete`.
    let matches_for = |argv: &[&str]| {
        Cli::command()
            .try_get_matches_from(argv.iter().copied())
            .unwrap_or_else(|error| panic!("get matches for {argv:?}: {error}"))
    };
    for argv in [
        &["holon", "timer", "get", "timer-1", "--output", "text"][..],
        &["holon", "docs", "skills", "--output", "text"][..],
        &[
            "holon", "--json", "memory", "search", "query", "--output", "json",
        ][..],
        &["holon", "agent", "enqueue", "follow-up", "--output", "json"][..],
    ] {
        assert!(output_is_explicit(&matches_for(argv)), "{argv:?}");
    }
    // Bare `holon` is not probed: clap answers a missing subcommand with
    // help instead of matches, so no handler ever observes that input.
    for argv in [
        &["holon", "timer", "get", "timer-1"][..],
        &["holon", "timer", "get", "timer-1", "--json"][..],
        &["holon", "docs", "skills"][..],
        &["holon", "agent", "delete", "agent-1"][..],
        &["holon", "--json", "agent", "enqueue", "follow-up"][..],
        &["holon", "config", "schema"][..],
    ] {
        assert!(!output_is_explicit(&matches_for(argv)), "{argv:?}");
    }
}

#[test]
fn json_output_support_classifies_each_output_family() {
    for path in [
        &["context", "get"][..],
        &["commands"],
        &["events", "tail"],
        &["queue", "dispositions"],
        &["task", "status"],
        &["work-item", "get"],
        &["work-item", "create"],
        &["agent", "timezone", "set"],
        &["timer", "create"],
        &["workspace", "repair"],
        // #5646 phase two: native single-object/array results.
        &["prompt"],
        &["control", "start"],
        &["control", "stop"],
        &["control", "abort"],
        &["transcript"],
        &["tail"],
    ] {
        assert_eq!(json_output_support(path), Native, "{path:?}");
    }
    for path in [
        &["docs"][..],
        &["work-item", "list"],
        &["agent", "list"],
        &["agent", "tree"],
        &["agent", "send"],
        &["agent", "invoke"],
        &["agent", "invocation"],
        &["agent", "enqueue"],
        &["memory", "search"],
        &["memory", "get"],
        &["timer", "get"],
        &["workspace", "status"],
        &["workspace", "switch"],
        &["workspace", "worktree", "list"],
        &["workspace", "worktree", "create"],
        &["workspace", "worktree", "remove"],
        &["config", "connector", "catalog"],
    ] {
        assert_eq!(json_output_support(path), OutputFormat, "{path:?}");
    }
    for path in [
        &["daemon", "status"][..],
        &["login"],
        &["whoami"],
        &["logout"],
        &["onboard"],
        &["run"],
        &["solve"],
        &["agent", "delete"],
        &["agent", "deletions"],
        &["inbox", "sub", "doctor"],
        &["debug", "performance"],
        &["debug", "runtime-db", "audit"],
        &["models-dev", "audit"],
        &["models-dev", "coverage"],
        &["models-dev", "refresh"],
        &["models-dev", "validate"],
    ] {
        assert_eq!(json_output_support(path), Contract, "{path:?}");
    }
    for path in [
        &["serve"][..],
        &["tui"],
        &["debug", "latency"],
        &["debug", "prompt"],
        &["config", "credentials", "oauth", "login"],
    ] {
        assert_eq!(json_output_support(path), Unsupported, "{path:?}");
    }
}

/// Every command a caller can select must carry an explicit `--json` decision.
fn assert_selectable_commands_are_classified(command: &clap::Command, path: &mut Vec<String>) {
    // `path` excludes the root command name, matching `command_path`.
    if !path.is_empty() && (!command.has_subcommands() || !command.is_subcommand_required_set()) {
        let segments: Vec<&str> = path.iter().map(String::as_str).collect();
        assert!(
            classified_json_output_support(&segments).is_some(),
            "`{}` has no `--json` classification; record one in `classified_json_output_support`",
            path.join(" ")
        );
    }
    for subcommand in command.get_subcommands() {
        // clap's generated `help` subcommands print help before classification.
        if subcommand.get_name() == "help" {
            continue;
        }
        path.push(subcommand.get_name().to_string());
        assert_selectable_commands_are_classified(subcommand, path);
        path.pop();
    }
}

#[test]
fn every_selectable_command_has_a_json_classification() {
    // Command-tree invariants, as required by the #5646 acceptance criteria.
    Cli::command().debug_assert();
    assert_selectable_commands_are_classified(&Cli::command(), &mut Vec::new());
}

#[test]
fn unsupported_json_request_is_rejected_before_any_handler() {
    assert!(reject_unsupported_json(&["serve"], false).is_ok());
    assert!(reject_unsupported_json(&["agent", "list"], true).is_ok());

    let error = reject_unsupported_json(&["memory-index", "rebuild"], true)
        .expect_err("--json without a JSON contract is a usage error");
    assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    assert_eq!(
        error.to_string().trim_end(),
        "error: --json is not supported for `memory-index rebuild`; omit --json"
    );
    assert_eq!(error.exit_code(), 2);
}

fn assert_resolve_never_silently_overrides_text<F: OutputFormatChoice + std::fmt::Debug>(
    auto: F,
    json: F,
    text: F,
) {
    for (json_flag, given, expected) in [
        (false, auto, auto),
        (false, json, json),
        (false, text, text),
        (true, auto, json),
        (true, json, json),
    ] {
        assert_eq!(
            resolve_json_output(json_flag, given).ok(),
            Some(expected),
            "--json {json_flag} with --output {given:?}"
        );
    }
    let error = resolve_json_output(true, text)
        .expect_err("--json with --output text must not silently pick a format");
    assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    assert_eq!(
        error.to_string().trim_end(),
        "error: --json conflicts with `--output text`; use one output format"
    );
}

#[test]
fn json_request_resolves_against_each_output_format_family() {
    use AgentOutputFormat as Agent;
    use ConnectorCatalogOutputFormat as ConnectorCatalog;
    use MemoryOutputFormat as Memory;
    use TimerOutputFormat as Timer;
    use WorkspaceOutputFormat as Workspace;

    assert_resolve_never_silently_overrides_text(Agent::Auto, Agent::Json, Agent::Text);
    assert_resolve_never_silently_overrides_text(
        ConnectorCatalog::Auto,
        ConnectorCatalog::Json,
        ConnectorCatalog::Text,
    );
    assert_resolve_never_silently_overrides_text(Memory::Auto, Memory::Json, Memory::Text);
    assert_resolve_never_silently_overrides_text(Timer::Auto, Timer::Json, Timer::Text);
    assert_resolve_never_silently_overrides_text(Workspace::Auto, Workspace::Json, Workspace::Text);
}
