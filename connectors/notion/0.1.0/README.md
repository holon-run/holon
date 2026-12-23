# Notion (0.1.0)

Notion workspace search, pages, blocks and databases through the Notion API with an internal integration token.

## What it provides

- `GET /users/me` — Retrieve the bot user for the active token
- `POST /search` — Search pages, data sources, and databases by title or object filter
- `GET /pages/{page_id}` — Retrieve a page by ID
- `PATCH /pages/{page_id}` — Update page properties, icon, cover, lock state, or trash state
- `POST /pages` — Create a page under a page, block, data source, or workspace parent
- `GET /pages/{page_id}/properties/{property_id}` — Retrieve one page property item
- `GET /blocks/{block_id}` — Retrieve a block by ID
- `PATCH /blocks/{block_id}` — Update the content or trash state of a block
- `DELETE /blocks/{block_id}` — Move a block to trash
- `GET /blocks/{block_id}/children` — Retrieve one level of child blocks for traversal
- `PATCH /blocks/{block_id}/children` — Append child blocks to a parent block, page, or database block
- `GET /data_sources/{data_source_id}` — Retrieve a data source by ID
- `POST /data_sources/{data_source_id}/query` — Query pages contained in a data source
- `GET /databases/{database_id}` — Retrieve a legacy database by ID
- `POST /databases/{database_id}/query` — Query pages contained in a legacy database

## Non-GET operations

The following operations use `POST`, `PATCH` or `DELETE`.

- `POST /search` — Search pages, data sources, and databases by title or object filter
- `PATCH /pages/{page_id}` — Update page properties, icon, cover, lock state, or trash state
- `POST /pages` — Create a page under a page, block, data source, or workspace parent
- `PATCH /blocks/{block_id}` — Update the content or trash state of a block
- `DELETE /blocks/{block_id}` — Move a block to trash
- `PATCH /blocks/{block_id}/children` — Append child blocks to a parent block, page, or database block
- `POST /data_sources/{data_source_id}/query` — Query pages contained in a data source
- `POST /databases/{database_id}/query` — Query pages contained in a legacy database

## Authentication

Requests carry an HTTP `Authorization: Bearer <value>` header. The value itself is never part of this definition; clients obtain and store it in a Credential Profile.

## Target

`https://api.notion.com/v1`

## Notes

- Use an internal integration token. Create the integration at notion.so/my-integrations, then share the relevant pages and databases with it.
- `POST /search` and the two `/query` operations are reads.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `notion-openapi-skill` (MIT), commit `d817575`.
