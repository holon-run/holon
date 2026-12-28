const fs = require("node:fs");
const os = require("node:os");
const readline = require("node:readline");

readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method } = JSON.parse(line);
  // Notifications carry no id and expect no response.
  if (id === undefined) return;
  let result;
  if (method === "initialize") {
    // Keep stdout reserved for MCP JSON-RPC.
    fs.writeFileSync(process.argv[2], JSON.stringify({
      tmpdir: os.tmpdir(),
      TMPDIR: process.env.TMPDIR,
      TMP: process.env.TMP,
      TEMP: process.env.TEMP,
    }));
    result = {
      protocolVersion: "2025-11-25",
      capabilities: { tools: {} },
      serverInfo: { name: "stdio-temp-dir-probe", version: "1.0.0" },
    };
  } else if (method === "tools/list") {
    result = { tools: [] };
  } else {
    // A legacy server rejects unknown methods instead of staying silent, so the
    // client's modern-protocol probe falls back immediately.
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id, error: { code: -32601, message: "Method not found" } }) + "\n");
    return;
  }
  process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id, result }) + "\n");
});
