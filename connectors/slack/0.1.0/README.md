# Slack (0.1.0)

Slack conversations, history, chat posting and reactions through the Web API with a bot token.

## What it provides

- `GET /auth.test` — Validate the active token and return workspace identity.
- `GET /conversations.list` — List channels and conversations visible to the token.
- `GET /conversations.info` — Fetch metadata for a conversation by ID.
- `GET /conversations.history` — Read message history from a conversation.
- `GET /conversations.replies` — Read replies in a thread.
- `POST /chat.postMessage` — Post a message to a channel or thread.
- `POST /reactions.add` — Add an emoji reaction to a message.

## Non-GET operations

The following operations use `POST`, `PATCH` or `DELETE`.

- `POST /chat.postMessage` — Post a message to a channel or thread.
- `POST /reactions.add` — Add an emoji reaction to a message.

## Authentication

Requests carry an HTTP `Authorization: Bearer <value>` header. The value itself is never part of this definition; clients obtain and store it in a Credential Profile.

## Target

`https://slack.com/api`

## Notes

- Use a bot token (`xoxb-...`) with the scopes required by the operations you call.
- `POST /chat.postMessage` and `POST /reactions.add` change the workspace.
- The Web API answers HTTP 200 with `ok` set to false for rejected requests, so check the response body as well as the status code.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `slack-openapi-skill` (MIT), commit `d817575`.
