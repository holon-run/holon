use std::path::Path;

use anyhow::{ensure, Result};
use holon_mcp_tasks_mvp::events::EventsServer;
use rmcp::ServiceExt;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    ensure!(
        args.len() == 2,
        "usage: holon-mcp-events <db> <fixture-json>"
    );
    let server = EventsServer::open(Path::new(&args[0]), Path::new(&args[1]))?;
    // stdout belongs exclusively to MCP. Diagnostics go to stderr.
    server
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}
