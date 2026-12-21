# Health Vietnam Connector

Declarative OpenAPI 3 connector for [Health Vietnam](https://github.com/healthvietnam/healthvietnam.com) (`v1.2.0`), exposing public JSON APIs for multilingual medical reference guides, 60 deterministic clinical & nutrition calculators, 52 interactive health quiz methodologies, Vietnam hospital/BHYT facility lookup (`134,700+` facilities), and the zero-auth Streamable HTTP MCP endpoint (`https://healthvietnam.com/mcp`, `12` read-only tools).

## Authentication

- `auth.type: none` — read-only public endpoints require no credentials.

## Excluded Non-JSON Operation

- `GET /.well-known/search` (`agentMarkdownSearch`) returns `text/markdown` and is intentionally excluded from this JSON OpenAPI connector (`holon` OpenAPI runtime expects JSON responses). Use `GET /api/search.json` for structured JSON guide search instead.

## Scope & Data Handling

- Content & reference datasets are published under `CC BY 4.0` ([access & licensing policy](https://healthvietnam.com/en/ai-agent#licensing)).
- Informational and educational reference only (non-diagnostic). Requests sent to `healthvietnam.com` leave the local machine; do not send identifiable personal health information (PHI/PII) in public requests.
- Related agent resources (`5` installable `SKILL.md` skills and `60` browser-private calculators + `52` health quizzes) live at https://github.com/healthvietnam/healthvietnam.com.
