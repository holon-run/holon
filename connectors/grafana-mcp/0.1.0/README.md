# Grafana MCP (0.1.0)

Read-only access to a Grafana instance through the official Grafana MCP server
(`mcp-grafana` v2.10.0) over stdio.

## What it provides

MCP tools and resources for dashboards, datasources, PromQL/LogQL queries,
alerting rules and silences, OnCall, incident context, and related
observability workflows. The host starts `mcp-grafana` on demand with `uvx`
(`mcp-grafana==2.10.0`) and lists the tools after the server starts.

## Authentication

- Config `grafanaUrl` (`GRAFANA_URL`, required): Grafana base URL, such as
  `https://grafana.example.com` or a local endpoint like
  `http://localhost:3000`. The URL is not forced to HTTPS because Grafana is
  commonly self-hosted on a loopback or private address.
- Credential `serviceAccountToken` (`GRAFANA_SERVICE_ACCOUNT_TOKEN`, required):
  a Grafana service account token. Grant the service account the smallest role
  or scoped permissions that cover the intended read-only queries.
- Config `orgId` (`GRAFANA_ORG_ID`, optional): Grafana organization ID; leave
  empty to use the token's default organization.

The token is injected only into the child process environment and is never
stored in this package.

## Notes

- `--disable-write` pins this package to Grafana's read-only tool surface:
  write tools such as `update_dashboard` and `alerting_rules_write` are not
  registered. Under this flag, unrestricted `query_datasource` and raw SQL
  tools are also removed; Prometheus instant and range queries remain
  available. Enabling writes requires a separate package version without the
  flag rather than loosening this definition.
- `--usage-stats=disabled` opts out of `mcp-grafana`'s anonymous usage
  reporting, so no tool-usage statistics are sent to Grafana Labs.
- Requires `uv`/`uvx` on the host. The first launch downloads the platform
  wheel (about 20 MB) from PyPI.
- The server exposes tools plus MCP resources (for example Grafana app, panel
  viewer, datasource, and incident resources); it does not expose prompts.
- Grafana Cloud's hosted MCP endpoint is a separate remote service and is not
  used by this package.

## Source

- Upstream server: <https://github.com/grafana/mcp-grafana> (`v2.10.0`,
  Apache-2.0)
- Distribution: `mcp-grafana==2.10.0` on PyPI
