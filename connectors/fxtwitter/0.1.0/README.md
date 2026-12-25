# FxTwitter (0.1.0)

Read-only X/Twitter posts, threads, conversations, profiles, and trends via
the public FxTwitter API from the FxEmbed project. No authentication.

## What it provides

- `GET /2/status/{id}` — fetch one post by snowflake ID, with optional inline translations, author stats, and video captions
- `GET /2/status/{id}/reposts` — list accounts that reposted a post
- `GET /2/thread/{id}` — fetch a thread unrolled into an ordered list of posts
- `GET /2/conversation/{id}` — fetch a thread plus ranked replies
- `GET /2/profile/{handle}` — fetch a user profile
- `GET /2/profile/{handle}/about` — fetch About Account stats for a user
- `GET /2/profile/{handle}/articles` — list a user's X Articles
- `GET /2/profile/{handle}/followers` — list a user's followers
- `GET /2/profile/{handle}/following` — list accounts a user follows
- `GET /2/profile/{handle}/media` — list a user's posts that carry media
- `GET /2/profile/{handle}/statuses` — list a user's posts, optionally including replies and grouped threads
- `GET /2/trends` — list current trending topics

Every operation is a read; nothing on the remote service is created, changed,
or deleted.

## Authentication

None. The public API is rate limited to 1000 requests per minute per IP
address; heavier use calls for a self-hosted FxEmbed instance.

## Pagination

List endpoints (reposts, replies, articles, followers, following, media,
statuses) return a `cursor` object with `top` and `bottom` fields. Pass
`cursor.bottom` as the `cursor` query parameter to fetch the next page.

## Target

`https://api.fxtwitter.com`

## Notes

- Responses are JSON; every payload carries a `code` field mirroring the HTTP
  status, so upstream errors stay visible even when the HTTP status is 200.
- Timeline endpoints (`/statuses`, `/media`, `/conversation`) issue extra
  upstream fetches and can intermittently answer HTTP 5xx with an empty
  result set; treat that as retryable rather than a permanent failure.
- The public instance does not serve `/2/search`, `/2/search/users`,
  `/2/typeahead`, or `/2/status/{id}/quotes` (they return 503 without upstream
  credentials), so those documented operations are intentionally excluded
  from this schema.

## Source

API schema adapted from the official FxTwitter OpenAPI 3.0 specification
published by the FxEmbed project (MIT) at
`https://api.fxtwitter.com/2/openapi.json`. Every included operation was
verified against the public instance on 2026-12-25; the four excluded
operations returned HTTP 503.
