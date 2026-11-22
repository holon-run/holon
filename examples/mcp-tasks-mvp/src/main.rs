use std::path::Path;

use anyhow::{ensure, Result};
use holon_mcp_tasks_mvp::CiServer;
use rmcp::ServiceExt;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    ensure!(
        args.len() == 2 || (args.len() == 3 && args[2] == "--crash-after-create"),
        "usage: holon-mcp-tasks-mvp <task-db> <fake-ci-json> [--crash-after-create]"
    );
    let server = CiServer::open(Path::new(&args[0]), Path::new(&args[1]), args.len() == 3)?;
    // stdout belongs exclusively to MCP. Diagnostics go to stderr.
    server
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}
