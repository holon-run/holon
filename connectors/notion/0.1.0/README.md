# Notion

Notion Public API connector covering the read-oriented traversal surface curated
from the Notion OpenAPI spec: `GET /users/me`, `POST /search`, page reads and
properties, block reads (including children traversal), and both the current
`POST /data_sources/{data_source_id}/query` query operation plus
`GET /databases/{database_id}` for legacy database IDs.

The `Notion-Version` header is pinned to the public literal `2026-12-01` via the
connector `auth.headers` public-literal support, so every request is sent with a
stable, connector-maintained API version. Authentication uses an integration
token sent as `Authorization: Bearer {{notionToken}}`.

The legacy `POST /databases/{database_id}/query` operation is deprecated by
Notion (since 2025-09-03) and is removed on `Notion-Version: 2026-12-01`
(verified: the endpoint answers `400 invalid_request_url`), so this curated
schema keeps only `GET /databases/{database_id}` for legacy database IDs and
uses `POST /data_sources/{data_source_id}/query` for queries. Note that since
Notion-Version `2026-03-11` the `in_trash` field replaces `archived` in page
and data source objects.
