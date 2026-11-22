//! Poll-only MCP Events Beta (MCP 2026-07-28) over local stdio.

use std::{collections::HashMap, process::Stdio, time::Duration};

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

use super::{Inbox, PollPage, Receipt, PAGE_LIMIT};

const VERSION: &str = "2026-07-28";
const EVENTS_EXTENSION: &str = "io.modelcontextprotocol/events";
const FRAME_LIMIT: usize = 1024 * 1024;
const CATALOG_PAGE_LIMIT: usize = 16;
const RPC_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Descriptor {
    pub name: String,
    pub delivery: Vec<String>,
    pub input_schema: Value,
    pub payload_schema: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogPage {
    result_type: String,
    events: Vec<Descriptor>,
    next_cursor: Option<String>,
}

pub struct Plugin {
    installation: String,
    catalog: HashMap<String, Descriptor>,
    rpc: StdioRpc,
}

impl Plugin {
    /// Only a trusted host caller may select the installation and executable.
    /// stdio is a transport, not a sandbox; do not run untrusted executables.
    pub async fn connect(installation: String, mut command: Command) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("start MCP event plugin")?;
        let mut rpc = StdioRpc {
            input: child.stdin.take().context("missing MCP stdin")?,
            output: BufReader::new(child.stdout.take().context("missing MCP stdout")?),
            _child: child,
            next_id: 1,
            usable: true,
        };
        let discovery = rpc.request("server/discover", Map::new()).await?;
        ensure!(
            discovery["resultType"] == "complete"
                && discovery["supportedVersions"]
                    .as_array()
                    .is_some_and(|versions| versions.iter().any(|v| v == VERSION)),
            "incompatible MCP protocol version"
        );
        ensure!(
            discovery["capabilities"]["extensions"][EVENTS_EXTENSION].is_object(),
            "MCP server did not advertise Events"
        );
        let mut catalog = HashMap::new();
        let mut args = Map::new();
        for _ in 0..CATALOG_PAGE_LIMIT {
            let page: CatalogPage =
                serde_json::from_value(rpc.request("events/list", args).await?)?;
            ensure!(
                page.result_type == "complete",
                "unsupported MCP events/list result type"
            );
            for descriptor in page.events {
                ensure!(
                    catalog
                        .insert(descriptor.name.clone(), descriptor)
                        .is_none(),
                    "duplicate MCP event descriptor"
                );
            }
            match page.next_cursor {
                None => {
                    return Ok(Self {
                        installation,
                        catalog,
                        rpc,
                    })
                }
                Some(cursor) => args = Map::from_iter([("cursor".into(), cursor.into())]),
            }
        }
        anyhow::bail!("MCP event catalog exceeded page limit")
    }

    pub fn catalog(&self) -> &HashMap<String, Descriptor> {
        &self.catalog
    }

    /// One host-driven poll. The cursor is taken only from a persisted local
    /// binding and committed only after the entire page is accepted.
    pub async fn poll(&mut self, inbox: &mut Inbox, owner: &str, id: &str) -> Result<Receipt> {
        let expected = inbox.position(owner, id)?;
        ensure!(
            expected.binding.installation == self.installation,
            "binding belongs to a different plugin installation"
        );
        let descriptor = self
            .catalog
            .get(&expected.binding.name)
            .context("bound event is not advertised")?;
        ensure!(
            descriptor.delivery.iter().any(|mode| mode == "poll"),
            "bound event does not support polling"
        );
        let args = Map::from_iter([
            ("name".into(), json!(expected.binding.name)),
            ("arguments".into(), json!(expected.binding.arguments)),
            ("cursor".into(), json!(expected.cursor)),
            ("maxEvents".into(), json!(PAGE_LIMIT)),
        ]);
        let page: PollPage = serde_json::from_value(self.rpc.request("events/poll", args).await?)?;
        inbox.accept(id, &expected, page)
    }
}

struct StdioRpc {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    _child: Child,
    next_id: u64,
    usable: bool,
}

impl StdioRpc {
    async fn request(&mut self, method: &str, mut params: Map<String, Value>) -> Result<Value> {
        ensure!(self.usable, "MCP stdio connection must be reopened");
        // A cancelled, timed-out or broken exchange cannot be safely re-used.
        self.usable = false;
        let id = self.next_id;
        self.next_id += 1;
        params.insert(
            "_meta".into(),
            json!({
                "io.modelcontextprotocol/protocolVersion": VERSION,
                "io.modelcontextprotocol/clientInfo": {"name":"Holon","version":env!("CARGO_PKG_VERSION")},
                "io.modelcontextprotocol/clientCapabilities": {"extensions":{(EVENTS_EXTENSION):{}}},
            }),
        );
        let mut request =
            serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        ensure!(request.len() < FRAME_LIMIT, "MCP stdio request too large");
        request.push(b'\n');
        let response = timeout(RPC_TIMEOUT, async {
            self.input.write_all(&request).await?;
            self.input.flush().await?;
            let mut line = Vec::new();
            (&mut self.output)
                .take((FRAME_LIMIT + 1) as u64)
                .read_until(b'\n', &mut line)
                .await?;
            ensure!(
                line.last() == Some(&b'\n') && line.len() <= FRAME_LIMIT,
                "unterminated, missing or oversized MCP stdio response"
            );
            let response: Value = serde_json::from_slice(&line)?;
            ensure!(
                response["jsonrpc"] == "2.0" && response["id"].as_u64() == Some(id),
                "MCP stdio response did not match request"
            );
            Ok::<_, anyhow::Error>(response)
        })
        .await
        .with_context(|| format!("MCP {method} timed out"))??;
        self.usable = true;
        if let Some(error) = response.get("error") {
            // Do not echo plugin-controlled data into trusted diagnostics.
            anyhow::bail!(
                "MCP {method} returned error code {:?}",
                error["code"].as_i64()
            );
        }
        response
            .get("result")
            .cloned()
            .context("MCP response missing result")
    }
}
