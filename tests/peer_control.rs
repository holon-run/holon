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
