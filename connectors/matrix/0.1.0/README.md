# Matrix (0.1.0)

Matrix client-server reads and room messaging on matrix.org with an access token.

## What it provides

- `GET /account/whoami` — Get information about the owner of an access token.
- `GET /joined_rooms` — List the rooms the user is currently joined to.
- `GET /rooms/{roomId}/state` — Get all state events in the current state of a room.
- `GET /rooms/{roomId}/state/{eventType}/{stateKey}` — Get a specific state event by type and state key.
- `GET /sync` — Synchronise the client's state and receive updates.
- `GET /profile/{userId}` — Get all profile information for a user.
- `GET /presence/{userId}/status` — Get the presence state for a user.
- `PUT /rooms/{roomId}/send/{eventType}/{txnId}` — Send a message event to a room.

## Non-GET operations

The following operations use `POST`, `PATCH` or `DELETE`.

- `PUT /rooms/{roomId}/send/{eventType}/{txnId}` — Send a message event to a room.

## Authentication

Requests carry an HTTP `Authorization: Bearer <value>` header. The value itself is never part of this definition; clients obtain and store it in a Credential Profile.

## Target

`https://matrix.org/_matrix/client/v3`

## Notes

- The base URL is fixed to the matrix.org homeserver in this version.
- `PUT /rooms/{roomId}/send/{eventType}/{txnId}` posts a message to a room; every other operation is a read.

## Source

API schema adapted from the `holon-run/uxc` wrapper skill `matrix-openapi-skill` (MIT), commit `d817575`.
