//! Peer control contract: real CLI + client and direct HTTP against the same isolated router.
mod support;

use anyhow::Result;
use holon::{
    host::RuntimeHost,
    types::{
        HOLON_CALLER_AGENT_ID_ENV, HOLON_CALLER_AGENT_ID_HEADER, HOLON_CALLER_AUTHORITY_CLASS_ENV,
    },
};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde_json::Value;
use support::{spawn_server_with_config, TestConfigBuilder, TestServerHandle};
use tokio::process::Command;

const A: &str = "peer-a";
const B: &str = "peer-b";
const CALLERS: [Option<&str>; 3] = [None, Some(A), Some(B)];
const TOKEN: &str = "peer-test-token";

struct Fixture {
    host: RuntimeHost,
    base: String,
    _server: TestServerHandle,
    home: tempfile::TempDir,
    http: Client,
}

impl Fixture {
    async fn new() -> Result<Self> {
        let config = TestConfigBuilder::new()
            .with_control_token(TOKEN)
            .build_retained();
        let (host, base, server) = spawn_server_with_config(config).await?;
        for id in [A, B] {
            host.create_named_agent(id, None).await?;
        }
        Ok(Self {
            host,
            base,
            _server: server,
            home: tempfile::tempdir()?,
            http: Client::new(),
        })
    }

    fn command(&self, caller: Option<&str>, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_holon"));
        cmd.env_clear()
            .env("HOME", self.home.path())
            .env("HOLON_HOME", self.home.path())
            .env("HOLON_HTTP_ADDR", self.base.trim_start_matches("http://"))
            .env("HOLON_CONTROL_TOKEN", TOKEN)
            .env("HOLON_AGENT_ID", "default")
            .env("HOLON_MODEL", "openai/gpt-5.4")
            .current_dir(self.home.path())
            .kill_on_drop(true)
            .args(args);
        if let Some(id) = caller {
            cmd.env(HOLON_CALLER_AGENT_ID_ENV, id)
                .env(HOLON_CALLER_AUTHORITY_CLASS_ENV, "runtime_instruction");
        }
        cmd
    }

    async fn cli(&self, caller: Option<&str>, args: &[&str]) -> Result<Value> {
        let out = self.command(caller, args).output().await?;
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(serde_json::from_slice(&out.stdout)?)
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

    async fn get(&self, caller: Option<&str>, path: &str) -> Result<Value> {
        Ok(self
            .request(caller, Method::GET, path)
            .bearer_auth(TOKEN)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
}

#[tokio::test]
async fn malformed_declaration_is_not_an_absent_caller() -> Result<()> {
    let f = Fixture::new().await?;
    let out = f
        .command(Some("bad/id"), &["inbox", "status", "--agent", B])
        .output()
        .await?;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains(HOLON_CALLER_AGENT_ID_ENV));
    let path = "control/agents/peer-b/inbox/status";
    for req in [
        f.request(Some("bad/id"), Method::GET, path),
        f.request(Some(A), Method::GET, path)
            .header(HOLON_CALLER_AGENT_ID_HEADER, B),
    ] {
        assert_eq!(
            req.bearer_auth(TOKEN).send().await?.status(),
            StatusCode::BAD_REQUEST
        );
    }
    for caller in CALLERS {
        assert_eq!(
            f.request(caller, Method::GET, path).send().await?.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    Ok(())
}

#[tokio::test]
async fn u1_explicit_views_and_defaults() -> Result<()> {
    let f = Fixture::new().await?;
    let before = f.host.workspace_entries()?.len();
    for caller in CALLERS {
        let parent = f.cli(caller, &["agent", "list", "--parent", B]).await?;
        assert_eq!(parent, serde_json::json!([]));
        assert_eq!(parent, f.get(caller, "agents/list?parent=peer-b").await?);
        let scoped = f.cli(caller, &["workspace", "list", "--agent", B]).await?;
        assert_eq!(scoped["agent_id"], B);
        assert_eq!(
            scoped,
            f.get(caller, "control/workspaces?agent=peer-b").await?
        );
        let all = f.cli(caller, &["workspace", "list", "--all"]).await?;
        assert!(all["agent_id"].is_null());
        assert_eq!(all, f.get(caller, "control/workspaces?all=true").await?);
        for (path, status) in [
            ("control/workspaces?agent=", 400),
            ("control/workspaces?agent=missing", 404),
            ("control/workspaces?all=true&agent=peer-b", 400),
        ] {
            let response = f
                .request(caller, Method::GET, path)
                .bearer_auth(TOKEN)
                .send()
                .await?;
            assert_eq!(response.status(), status);
            assert!(!response.text().await?.contains("workspace_anchor"));
        }
        assert_eq!(
            f.request(caller, Method::GET, "control/workspaces?all=true")
                .bearer_auth("invalid")
                .send()
                .await?
                .status(),
            401
        );
    }
    assert_eq!(f.cli(Some(A), &["workspace", "list"]).await?["agent_id"], A);
    assert_eq!(
        f.cli(Some(B), &["agent", "list", "--parent", "self"])
            .await?,
        serde_json::json!([])
    );
    for args in [
        &["workspace", "list"][..],
        &["agent", "list", "--parent", "self"],
    ] {
        assert!(!f.command(None, args).output().await?.status.success());
    }
    assert_eq!(f.host.workspace_entries()?.len(), before);
    Ok(())
}

#[tokio::test]
async fn u2_timezone_targets_only_b() -> Result<()> {
    let f = Fixture::new().await?;
    let a = "control/agents/peer-a/timezone";
    let b = "control/agents/peer-b/timezone";
    let before = f.get(None, a).await?;
    let original = f.get(None, b).await?;
    for caller in CALLERS {
        assert_eq!(
            f.cli(caller, &["agent", "timezone", "get"]).await?["agent_id"],
            caller.unwrap_or("default")
        );
        assert_eq!(
            f.cli(caller, &["agent", "timezone", "get", B]).await?,
            original
        );
        f.cli(caller, &["agent", "timezone", "set", "Asia/Tokyo", B])
            .await?;
        let changed = f.get(caller, b).await?;
        assert_eq!(changed["effective_timezone"], "Asia/Tokyo");
        for (token, zone, status) in [(TOKEN, "not/a_zone", 400), ("invalid", "UTC", 401)] {
            let response = f
                .request(caller, Method::POST, b)
                .bearer_auth(token)
                .json(&serde_json::json!({"timezone":zone}))
                .send()
                .await?;
            assert_eq!(response.status(), status);
            assert_eq!(f.get(None, b).await?, changed);
        }
        f.cli(caller, &["agent", "timezone", "clear", B]).await?;
        assert_eq!(f.get(None, b).await?, original);
        assert_eq!(f.get(None, a).await?, before);
    }
    Ok(())
}
