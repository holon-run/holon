//! Compiled-binary CLI and HTTP API contract tests for #5679:
//! - `holon agent tree` (operator-only canonical lineage tree)
//! - `holon agent list --parent <id|self>` (strict canonical lineage-parent filter)
//! - `holon agent list --supervisor <id|self>` (direct supervision children, non-recursive, includes alive non-hot)
//! - `holon agent list --all` (alive non-hot visible entries, excluding deleted/retired)
//! - HTTP query parameters `lineage_parent`, `supervisor_id`, `all`, and observer `/agents/{id}/subagents` boundary.
mod support;

use anyhow::Result;
use chrono::Utc;
use holon::{
    config::AppConfig,
    host::RuntimeHost,
    provider::StubProvider,
    types::{
        AgentIdentityRecord, AgentKind, AgentLifecycleAttachment, AgentLifecycleAttachmentRecord,
        AgentLineageCreationCause, AgentLineageRecord, AgentOwnership, AgentProfilePreset,
        AgentRegistryStatus, AgentState, AgentStatus, AgentSupervisionRecord,
        AgentSupervisionState, AgentVisibility, HOLON_CALLER_AGENT_ID_ENV,
        HOLON_CALLER_AGENT_ID_HEADER, HOLON_CALLER_AUTHORITY_CLASS_ENV,
    },
};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde_json::Value;
use std::sync::Arc;
use support::{spawn_server_for_host, TestServerHandle};
use tokio::process::Command;

const TOKEN: &str = "agent-tree-list-filters-token";
const CREATOR_A: &str = "creator-a";
const SUP_B: &str = "supervisor-b";

struct Fixture {
    host: RuntimeHost,
    base: String,
    _server: TestServerHandle,
    _server_home: tempfile::TempDir,
    cli_home: tempfile::TempDir,
    http: Client,
}

impl Fixture {
    async fn new() -> Result<Self> {
        let server_home = tempfile::tempdir()?;
        std::fs::write(
            server_home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )?;
        let mut config = AppConfig::load_with_home(Some(server_home.path().to_path_buf()))?;
        config.control_token = Some(TOKEN.to_string());
        let seed_host =
            RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("done")))?;
        seed_host.ensure_default_agent_identity()?;
        seed_host.create_named_agent(CREATOR_A, None).await?;
        seed_host.create_named_agent(SUP_B, None).await?;

        let now = Utc::now();
        let seed_agent = |agent_id: &str,
                          name: Option<&str>,
                          status: AgentRegistryStatus,
                          attachment: AgentLifecycleAttachment,
                          lineage_parent: Option<&str>,
                          supervisor: Option<(&str, AgentSupervisionState)>,
                          hot_state: bool|
         -> Result<()> {
            let mut record = AgentIdentityRecord::new(
                agent_id,
                AgentKind::Named,
                AgentVisibility::Private,
                if attachment == AgentLifecycleAttachment::Independent {
                    AgentOwnership::SelfOwned
                } else {
                    AgentOwnership::ParentSupervised
                },
                if attachment == AgentLifecycleAttachment::Independent {
                    AgentProfilePreset::PublicNamed
                } else {
                    AgentProfilePreset::PrivateChild
                },
                None,
                None,
            );
            record.name = name.map(str::to_owned);
            record.status = status;
            seed_host.runtime_db().agent_identities().upsert(&record)?;
            let mut state = AgentState::new(agent_id);
            state.status = if hot_state {
                AgentStatus::AwakeRunning
            } else {
                AgentStatus::Asleep
            };
            seed_host
                .runtime_db()
                .agent_states()
                .upsert_for_fixture(&state)?;
            let relations = seed_host.runtime_db().agent_canonical_relations();
            relations.upsert_lifecycle_attachment(&AgentLifecycleAttachmentRecord {
                agent_id: agent_id.into(),
                attachment,
                revision: 1,
                created_at: now,
            })?;
            if let Some(parent) = lineage_parent {
                relations.upsert_lineage(&AgentLineageRecord {
                    child_agent_id: agent_id.into(),
                    parent_agent_id: parent.into(),
                    creation_cause: AgentLineageCreationCause::LegacySpawn,
                    revision: 1,
                    created_at: now,
                })?;
            }
            if let Some((sup_id, sup_state)) = supervisor {
                relations.upsert_supervision(&AgentSupervisionRecord {
                    supervision_id: format!("sup_{agent_id}"),
                    supervisor_agent_id: sup_id.into(),
                    child_agent_id: agent_id.into(),
                    delegated_from_work_item_id: None,
                    delegated_from_task_id: None,
                    state: sup_state,
                    revision: 1,
                    created_at: now,
                    updated_at: now,
                    supervisor_incarnation: Some(1),
                    child_incarnation: Some(1),
                    closed_at: (sup_state == AgentSupervisionState::Closed).then_some(now),
                    close_reason: None,
                })?;
            }
            Ok(())
        };

        // Dual-relation idle child: lineage_parent=creator-a, direct supervisor=supervisor-b.
        seed_agent(
            "dual-idle-child",
            Some("Dual Idle"),
            AgentRegistryStatus::Active,
            AgentLifecycleAttachment::SupervisionAttached,
            Some(CREATOR_A),
            Some((SUP_B, AgentSupervisionState::Active)),
            false,
        )?;
        // Supervision-only HOT child: NO lineage, direct supervisor=supervisor-b.
        seed_agent(
            "sup-only-hot",
            Some("Sup Only Hot"),
            AgentRegistryStatus::Active,
            AgentLifecycleAttachment::SupervisionAttached,
            None,
            Some((SUP_B, AgentSupervisionState::Active)),
            true,
        )?;
        // Nested grandchild supervised by dual-idle-child (tests non-recursive --supervisor).
        seed_agent(
            "grandchild-idle",
            Some("Grandchild"),
            AgentRegistryStatus::Active,
            AgentLifecycleAttachment::SupervisionAttached,
            Some("dual-idle-child"),
            Some(("dual-idle-child", AgentSupervisionState::Active)),
            false,
        )?;
        // Promoted independent child: keeps lineage=supervisor-b, supervision Closed.
        seed_agent(
            "promoted-lineage-only",
            Some("Promoted Child"),
            AgentRegistryStatus::Active,
            AgentLifecycleAttachment::Independent,
            Some(SUP_B),
            Some((SUP_B, AgentSupervisionState::Closed)),
            false,
        )?;
        // Deleted/retired child: must NEVER appear in --all, --parent, or --supervisor.
        seed_agent(
            "deleted-child",
            Some("Deleted Child"),
            AgentRegistryStatus::Deleted,
            AgentLifecycleAttachment::SupervisionAttached,
            Some(CREATOR_A),
            Some((SUP_B, AgentSupervisionState::Active)),
            false,
        )?;
        // Non-attention Deleting child: must NOT appear in --all or --supervisor.
        seed_agent(
            "deleting-child",
            Some("Deleting Child"),
            AgentRegistryStatus::Deleting,
            AgentLifecycleAttachment::SupervisionAttached,
            Some(CREATOR_A),
            Some((SUP_B, AgentSupervisionState::Active)),
            false,
        )?;

        seed_host.shutdown().await?;
        drop(seed_host);

        // Reopen cleanly so the server loads all seeded identities and relations from SQLite.
        let mut reopened_config =
            AppConfig::load_with_home(Some(server_home.path().to_path_buf()))?;
        reopened_config.control_token = Some(TOKEN.to_string());
        let host =
            RuntimeHost::new_with_provider(reopened_config, Arc::new(StubProvider::new("done")))?;
        let (base, server) = spawn_server_for_host(host.clone()).await?;
        let cli_home = tempfile::tempdir()?;
        std::fs::write(
            cli_home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )?;
        Ok(Self {
            host,
            base,
            _server: server,
            _server_home: server_home,
            cli_home,
            http: Client::new(),
        })
    }

    fn command(
        &self,
        caller: Option<&str>,
        authority: &str,
        token: Option<&str>,
        args: &[&str],
    ) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_holon"));
        cmd.env_clear()
            .env("HOME", self.cli_home.path())
            .env("HOLON_HOME", self.cli_home.path())
            .env("HOLON_HTTP_ADDR", self.base.trim_start_matches("http://"))
            .env("HOLON_AGENT_ID", "default")
            .env("HOLON_MODEL", "openai/gpt-5.4")
            .current_dir(self.cli_home.path())
            .kill_on_drop(true)
            .args(args);
        if let Some(token) = token {
            cmd.env("HOLON_CONTROL_TOKEN", token);
        }
        if let Some(id) = caller {
            cmd.env(HOLON_CALLER_AGENT_ID_ENV, id)
                .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, authority);
        }
        cmd
    }

    async fn cli_json(&self, caller: Option<&str>, args: &[&str]) -> Result<Value> {
        let out = self
            .command(caller, "runtime_instruction", Some(TOKEN), args)
            .output()
            .await?;
        assert!(
            out.status.success(),
            "{args:?}: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(serde_json::from_slice(&out.stdout)?)
    }

    async fn cli_text(&self, caller: Option<&str>, args: &[&str]) -> Result<String> {
        let out = self
            .command(caller, "runtime_instruction", Some(TOKEN), args)
            .output()
            .await?;
        assert!(
            out.status.success(),
            "{args:?}: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn request(&self, caller: Option<&str>, method: Method, path: &str) -> RequestBuilder {
        let mut request = self
            .http
            .request(method, format!("{}/api/{path}", self.base));
        if let Some(id) = caller {
            request = request.header(HOLON_CALLER_AGENT_ID_HEADER, id);
        }
        request
    }
}

fn entry_ids(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("JSON array")
        .iter()
        .map(|entry| {
            entry["identity"]["agent_id"]
                .as_str()
                .expect("agent_id")
                .to_string()
        })
        .collect()
}

fn count_tree_nodes(roots: &[Value]) -> usize {
    roots
        .iter()
        .map(|node| {
            1 + node["children"]
                .as_array()
                .map(|children| count_tree_nodes(children))
                .unwrap_or(0)
        })
        .sum()
}

#[tokio::test]
async fn agent_list_filters_separate_lineage_supervision_all_and_preserve_auth_and_output_parity(
) -> Result<()> {
    let f = Fixture::new().await?;

    // 1. Default `holon agent list`: hot roster includes Independent + hot sup-only-hot,
    // omits idle attached children and deleted/deleting identities.
    let default_list = f.cli_json(None, &["agent", "list"]).await?;
    let default_ids = entry_ids(&default_list);
    assert!(default_ids.contains(&CREATOR_A.to_string()));
    assert!(default_ids.contains(&SUP_B.to_string()));
    assert!(default_ids.contains(&"sup-only-hot".to_string()));
    assert!(default_ids.contains(&"promoted-lineage-only".to_string()));
    assert!(!default_ids.contains(&"dual-idle-child".to_string()));
    assert!(!default_ids.contains(&"grandchild-idle".to_string()));
    assert!(!default_ids.contains(&"deleted-child".to_string()));
    assert!(!default_ids.contains(&"deleting-child".to_string()));

    // 2. `holon agent list --all`: includes alive non-hot visible entries, excludes deleted/deleting.
    let all_list = f.cli_json(None, &["agent", "list", "--all"]).await?;
    let all_ids = entry_ids(&all_list);
    assert!(all_ids.contains(&"dual-idle-child".to_string()));
    assert!(all_ids.contains(&"grandchild-idle".to_string()));
    assert!(all_ids.contains(&"sup-only-hot".to_string()));
    assert!(!all_ids.contains(&"deleted-child".to_string()));
    assert!(!all_ids.contains(&"deleting-child".to_string()));

    // 3. `holon agent list --parent <id>`: ONLY canonical lineage-parent, NEVER returns supervision-only child.
    let parent_sup_b = f
        .cli_json(None, &["agent", "list", "--parent", SUP_B])
        .await?;
    assert_eq!(entry_ids(&parent_sup_b), vec!["promoted-lineage-only"]);
    let parent_sup_b_all = f
        .cli_json(None, &["agent", "list", "--parent", SUP_B, "--all"])
        .await?;
    assert_eq!(entry_ids(&parent_sup_b_all), vec!["promoted-lineage-only"]);

    // `--parent creator-a --all` finds idle dual-idle-child via canonical lineage (same source as tree).
    let parent_creator_a_all = f
        .cli_json(None, &["agent", "list", "--parent", CREATOR_A, "--all"])
        .await?;
    assert_eq!(entry_ids(&parent_creator_a_all), vec!["dual-idle-child"]);
    assert_eq!(
        parent_creator_a_all[0]["identity"]["lineage_parent_agent_id"],
        CREATOR_A
    );
    assert_eq!(parent_creator_a_all[0]["direct_supervisor_agent_id"], SUP_B);

    // 4. `holon agent list --supervisor <id>`: ONLY direct supervision children, non-recursive,
    // includes alive non-hot children (dual-idle-child), NEVER recurses into grandchild-idle,
    // NEVER returns promoted-lineage-only or deleted/deleting children.
    for caller in [None, Some(CREATOR_A), Some(SUP_B)] {
        let sup_b_children = f
            .cli_json(caller, &["agent", "list", "--supervisor", SUP_B])
            .await?;
        assert_eq!(
            entry_ids(&sup_b_children),
            vec!["dual-idle-child", "sup-only-hot"],
            "peer-control admission and results must match across caller={caller:?}"
        );
    }
    let nested_children = f
        .cli_json(None, &["agent", "list", "--supervisor", "dual-idle-child"])
        .await?;
    assert_eq!(entry_ids(&nested_children), vec!["grandchild-idle"]);
    let creator_sup_children = f
        .cli_json(None, &["agent", "list", "--supervisor", CREATOR_A])
        .await?;
    assert!(entry_ids(&creator_sup_children).is_empty());

    // 5. `self` selector works in agent mode and fails closed in operator mode.
    let self_sup = f
        .cli_json(Some(SUP_B), &["agent", "list", "--supervisor", "self"])
        .await?;
    assert_eq!(
        entry_ids(&self_sup),
        vec!["dual-idle-child", "sup-only-hot"]
    );
    let self_parent = f
        .cli_json(
            Some(CREATOR_A),
            &["agent", "list", "--parent", "self", "--all"],
        )
        .await?;
    assert_eq!(entry_ids(&self_parent), vec!["dual-idle-child"]);

    for flag in ["--parent", "--supervisor"] {
        let op_self = f
            .command(
                None,
                "runtime_instruction",
                Some(TOKEN),
                &["agent", "list", flag, "self"],
            )
            .output()
            .await?;
        assert!(
            !op_self.status.success(),
            "{flag} self must fail in operator mode"
        );
        assert!(
            String::from_utf8_lossy(&op_self.stderr).contains("requires agent mode"),
            "stderr={}",
            String::from_utf8_lossy(&op_self.stderr)
        );
    }

    // 6. Human text output and JSON output share identical relationship fields and count.
    let sup_b_json = f
        .cli_json(None, &["--json", "agent", "list", "--supervisor", SUP_B])
        .await?;
    let sup_b_text = f
        .cli_text(
            None,
            &["agent", "list", "--supervisor", SUP_B, "--output", "text"],
        )
        .await?;
    assert!(sup_b_text.contains("dual-idle-child (Dual Idle)"));
    assert!(sup_b_text.contains("attachment=supervision_attached"));
    assert!(sup_b_text.contains(&format!("lineage_parent={CREATOR_A}")));
    assert!(sup_b_text.contains(&format!("supervisor={SUP_B}")));
    assert!(sup_b_text.contains("sup-only-hot (Sup Only Hot)"));
    assert!(
        sup_b_text.contains(&format!("total={}", sup_b_json.as_array().unwrap().len())),
        "human output count must match JSON array len: {sup_b_text}"
    );

    // `--json --output text` is a usage error (exit code 2).
    let conflict = f
        .command(
            None,
            "runtime_instruction",
            Some(TOKEN),
            &["--json", "agent", "list", "--output", "text"],
        )
        .output()
        .await?;
    assert_eq!(conflict.status.code(), Some(2));

    // 7. HTTP API contract: explicit `lineage_parent` and `supervisor_id`, conflicting `parent` rejected,
    // malformed caller header rejected, unauthorized rejected, and observer `/agents/{id}/subagents` unchanged.
    let conflict_http = f
        .request(
            None,
            Method::GET,
            &format!("agents/list?parent={CREATOR_A}&lineage_parent={SUP_B}"),
        )
        .bearer_auth(TOKEN)
        .send()
        .await?;
    assert_eq!(conflict_http.status(), StatusCode::BAD_REQUEST);

    let malformed_caller_http = f
        .request(None, Method::GET, "agents/list?all=true")
        .header(HOLON_CALLER_AGENT_ID_HEADER, "bad/caller")
        .bearer_auth(TOKEN)
        .send()
        .await?;
    assert_eq!(malformed_caller_http.status(), StatusCode::BAD_REQUEST);

    let unauth_cli = f
        .command(
            None,
            "runtime_instruction",
            Some("wrong-token"),
            &["agent", "list", "--all"],
        )
        .output()
        .await?;
    assert!(!unauth_cli.status.success());

    // Observer `/api/agents/{id}/subagents?filter=all` retains its existing flattened Independent-root projection.
    let observer_subagents: Value = f
        .request(
            None,
            Method::GET,
            &format!("agents/{SUP_B}/subagents?filter=all"),
        )
        .bearer_auth(TOKEN)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let observer_ids: Vec<&str> = observer_subagents["subagents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["identity"]["agent_id"].as_str().unwrap())
        .collect();
    assert!(observer_ids.contains(&"dual-idle-child"));
    assert!(observer_ids.contains(&"sup-only-hot"));
    assert!(
        observer_ids.contains(&"grandchild-idle"),
        "observer /agents/{{id}}/subagents must keep flattened Independent-root semantics"
    );

    f.host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn agent_tree_matches_control_plane_in_operator_mode_and_rejects_agent_mode_and_unauth(
) -> Result<()> {
    let f = Fixture::new().await?;

    // 1. Operator mode JSON matches `/api/control/agents/tree` identically.
    let api_tree: Value = f
        .request(None, Method::GET, "control/agents/tree")
        .bearer_auth(TOKEN)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let cli_tree = f.cli_json(None, &["agent", "tree"]).await?;
    let cli_tree_json_flag = f.cli_json(None, &["--json", "agent", "tree"]).await?;
    assert_eq!(cli_tree, api_tree);
    assert_eq!(cli_tree_json_flag, api_tree);
    let roots = cli_tree["roots"].as_array().expect("roots array");
    let total_nodes = count_tree_nodes(roots);
    assert!(total_nodes >= 6);

    // 2. Human text output displays recursive lineage tree with matching relationship fields and node count.
    let tree_text = f
        .cli_text(None, &["agent", "tree", "--output", "text"])
        .await?;
    assert!(tree_text.contains(CREATOR_A));
    assert!(tree_text.contains("dual-idle-child (Dual Idle)"));
    assert!(tree_text.contains("grandchild-idle (Grandchild)"));
    assert!(tree_text.contains("promoted-lineage-only (Promoted Child)"));
    assert!(tree_text.contains(&format!("supervisor={SUP_B}")));
    assert!(
        tree_text.contains(&format!("total={total_nodes}")),
        "tree text total must match JSON node count: {tree_text}"
    );
    assert!(!tree_text.contains("deleted-child"));

    // 3. Agent mode explicitly rejects `holon agent tree`.
    let agent_mode_tree = f
        .command(
            Some(SUP_B),
            "runtime_instruction",
            Some(TOKEN),
            &["agent", "tree"],
        )
        .output()
        .await?;
    assert!(!agent_mode_tree.status.success());
    assert!(agent_mode_tree.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&agent_mode_tree.stderr);
    assert!(
        stderr.contains("operator mode"),
        "expected operator-mode refusal on stderr, got: {stderr}"
    );

    // 4. Malformed caller context fails closed (never falls back to operator mode).
    let mut malformed = f.command(None, "runtime_instruction", Some(TOKEN), &["agent", "tree"]);
    malformed.env(HOLON_CALLER_AGENT_ID_ENV, SUP_B); // missing HOLON_CALLER_AUTHORITY_CLASS
    let malformed_out = malformed.output().await?;
    assert!(!malformed_out.status.success());
    assert!(malformed_out.stdout.is_empty());

    // 5. Missing/wrong control token fails with authorization error.
    let unauth_out = f
        .command(
            None,
            "runtime_instruction",
            Some("wrong-token"),
            &["agent", "tree"],
        )
        .output()
        .await?;
    assert!(!unauth_out.status.success());

    f.host.shutdown().await?;
    Ok(())
}
