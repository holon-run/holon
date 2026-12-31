use super::*;
use clap::{CommandFactory, Parser};
use holon::cli::{Cli, Commands, ConnectorCommands};
use std::time::Duration;

#[test]
fn stdin_preserves_literal_multiline_and_nested_arguments() {
    let input = br#"{"text":"quote: \"\n$VAR","nested":{"items":[1,true]}}"#;
    let arguments = read_stdin_arguments(input.as_slice()).unwrap();
    assert_eq!(arguments["text"], "quote: \"\n$VAR");
    assert_eq!(arguments["nested"], json!({ "items": [1, true] }));
    assert!(read_stdin_arguments(b"{}".as_slice()).unwrap().is_empty());
    for invalid in [b"[]".as_slice(), b"null", b"", b"{}{}"] {
        assert!(read_stdin_arguments(invalid).is_err());
    }
}

#[test]
fn connector_call_timeout_accepts_existing_duration_formats() {
    let cases = [
        ("500ms", Duration::from_millis(500)),
        ("30s", Duration::from_secs(30)),
        ("2m", Duration::from_secs(120)),
        ("1h", Duration::from_secs(3600)),
        ("1d", Duration::from_secs(86_400)),
        ("15", Duration::from_secs(15)),
    ];
    for (raw, expected) in cases {
        let cli = Cli::try_parse_from([
            "holon",
            "connector",
            "call",
            "demo",
            "send_document",
            "--timeout",
            raw,
        ])
        .unwrap_or_else(|err| panic!("expected --timeout {raw} to parse: {err}"));
        match cli.command {
            Commands::Connector {
                command: ConnectorCommands::Call { timeout, .. },
            } => assert_eq!(timeout, Some(expected), "raw={raw}"),
            other => panic!("unexpected parsed command: {other:?}"),
        }
    }

    let omitted = Cli::try_parse_from(["holon", "connector", "call", "demo", "send_document"])
        .expect("call without --timeout should parse");
    match omitted.command {
        Commands::Connector {
            command: ConnectorCommands::Call { timeout, .. },
        } => assert_eq!(timeout, None),
        other => panic!("unexpected parsed command: {other:?}"),
    }
}

#[test]
fn connector_call_timeout_rejects_non_positive_and_invalid_values() {
    for raw in [
        "0",
        "0ms",
        "0s",
        "0m",
        "0h",
        "0d",
        "-5s",
        "",
        "   ",
        "abc",
        "1.5s",
        "99999999999999999d",
    ] {
        let arg = format!("--timeout={raw}");
        let err =
            Cli::try_parse_from(["holon", "connector", "call", "demo", "send_document", &arg])
                .expect_err(&format!("expected --timeout={raw} to be rejected"));
        assert_eq!(err.exit_code(), 2, "raw={raw}: {err}");
    }
}

#[test]
fn connector_call_help_documents_timeout_and_result_unknown_contract() {
    let mut cmd = Cli::command();
    let connector = cmd
        .find_subcommand_mut("connector")
        .expect("connector subcommand");
    let call = connector
        .find_subcommand_mut("call")
        .expect("connector call subcommand");
    let help = call.render_long_help().to_string();
    assert!(help.contains("--timeout <DURATION>"), "{help}");
    assert!(help.contains("request_timeout_ms"), "{help}");
    assert!(help.contains("control_request_not_sent"), "{help}");
    assert!(help.contains("connector_call_result_unknown"), "{help}");
    assert!(help.contains("do not retry automatically"), "{help}");
}
