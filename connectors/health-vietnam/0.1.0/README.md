# Health Vietnam Connector

Declarative OpenAPI 3 connector for [Health Vietnam](https://github.com/healthvietnam/healthvietnam.com), exposing public medical reference guides, deterministic WHO Asia-Pacific clinical & nutrition calculators, Vietnam hospital/BHYT facility lookup, and the zero-auth Streamable HTTP MCP endpoint (`https://healthvietnam.com/mcp`).

## Authentication

- `auth.type: none` — read-only public endpoints require no credentials.

## Scope & Data Handling

- Content & reference datasets are published under `CC BY 4.0`.
- Informational reference only (non-diagnostic). Do not send identifiable personal health information (PHI/PII) in public requests.
- Related agent resources (`5` installable `SKILL.md` skills and `16` browser-private WHO Asia-Pacific calculators) live at https://github.com/healthvietnam/healthvietnam.com.
