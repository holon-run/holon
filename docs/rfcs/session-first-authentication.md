# Session-First Authentication

## Status

Accepted for the first authentication storage and configuration slice of
Issue #2735. HTTP/OIDC protocol handlers are implemented in a later slice.

## Context

Holon supports a local, single-operator deployment as well as remote
deployments that need OIDC-backed identities. Sending a long-lived control
token with every request makes revocation, expiry, device management, and
audit difficult. The authentication model therefore treats an opaque session
as the normal request credential, regardless of how that session was created.

## Contract

### Authentication modes

`local` is the default mode. It is intended for a single operator and does
not require an OIDC provider. A local bootstrap/recovery credential can be
exchanged for an opaque session by a future authentication endpoint.

`oidc` requires an HTTPS issuer and client ID. OIDC authorization-code/PKCE
login creates the same opaque session type after the callback is validated.
Redirect URIs may use HTTPS or target `localhost` for local development.

Configuration rejects an OIDC provider in `local` mode and rejects `oidc`
mode without a provider. Session absolute and idle TTLs must both be
positive, and idle TTL must not exceed absolute TTL.

### Principals and sessions

An authenticated request is associated with a principal. OIDC principals are
identified by the pair `(issuer, subject)` and have a stable internal
`user_id`. Display name and email are profile attributes, not identity keys.

Sessions are random opaque values. Runtime storage keeps only a SHA-256
digest (`session_digest`), never the raw session value. A session records its
user, authentication method, creation/expiry timestamps, last-seen timestamp,
and optional revocation timestamp. A session is active only when it is not
revoked, has not passed its absolute expiry, and has not exceeded its idle
expiry.

Request activity updates a daemon-wide in-memory last-seen timestamp shared by
all HTTP listeners. Idle expiry uses the maximum of persisted and in-memory
activity. Successful admissions coalesce into one background checkpoint batch
every `min(60 seconds, idle TTL / 4)`; clean rounds submit no write transaction.
Session creation, revocation, disabled-user and absolute-expiry checks retain
their durable admission boundaries. Checkpoints never move activity backwards
or clear revocation, and do not block request admission on the writer queue.
The daemon joins the checkpoint worker and saves remaining activity during
graceful shutdown. A failed activity save is logged and retains dirty activity;
it does not become a cached fatal Host shutdown result or prevent listeners
from stopping. Once listeners drain, serve retries the final save and reports
any remaining save error. On a crash, activity since the last successful checkpoint
can be lost and idle expiry can occur earlier after restart; under healthy
storage this window is one checkpoint interval plus checkpoint execution time.
Checkpoint failures retain dirty activity for retry and are logged; they can
extend that restart-loss window.

Interactive clients should use a cookie jar or an equivalent secure session
store. A bearer form may be supported by protocol adapters, but it carries
the opaque session rather than a long-lived control token.

### Request authentication failures

The HTTP authentication boundary distinguishes two failure classes:

- `Rejected`: missing, invalid, expired, or revoked credentials, disabled
  users, and existing static-token rejection reasons.
- `Infrastructure`: a dependency failed while checking a credential or
  resolving its actor. Session and user lookup preserve the original error
  chain in this class. Activity checkpoint failures are reported by the
  background worker rather than failing an otherwise valid request.

Session authentication tries an opaque Bearer session before the session
cookie. Only `Rejected` permits trying the next supplied session credential.
`Infrastructure` stops that search immediately, so a later credential
rejection cannot overwrite a storage failure. A stale Bearer session can
still fall back to a valid cookie when storage is healthy.

In `local` mode, trusted-local admission and requests whose existing policy
does not require a control token retain their independent admission rules.
Where a control token is required, the configured static control Bearer is
also an independent credential: admission requires its existing strict
scheme/token match, even if session validation encountered an infrastructure
failure. Missing or invalid static credentials must not replace a preceding
infrastructure error with an authentication rejection. Static admission does
not bypass subsequent database-dependent actor resolution or business
operations, including the existing actor rules for mixed Bearer/cookie
requests. `oidc` mode requires a session and never falls back to a configured
static control token.

All HTTP authentication exits preserve this classification, including
protected APIs, OIDC middleware, session identity/logout, and pairing
admission. `Rejected` retains the existing `401 auth_required` reason and
hint contract. `Infrastructure` uses the ordinary runtime error mapper
without first converting its source to a string. Retryable runtime database
failures therefore return `503 runtime_db_busy`, `domain: storage`,
`retryable: true`, and the original safe `context.operation` (for example,
`reader pool checkout`). Database quarantine keeps its dedicated `503`
contract; non-retryable internal/storage failures retain their existing
classification, normally `500`, rather than becoming authentication
rejections or synthetic retryable busy errors.

OIDC HTML entrypoints redirect to login only for `Rejected`. Infrastructure
failures return the service error without a login redirect or session-cookie
invalidation. Clients must treat `503 runtime_db_busy` as a temporary service
failure, not as logout or a terminal authentication rejection. These rules
do not relax credential, disabled-user, or Origin checks.

### Bootstrap and recovery credentials

Static control credentials are bootstrap/recovery credentials, not the normal
per-request credential. They are stored as digests, have an expiry, may be
bound to a user and scope, and can be revoked. Redemption must atomically
mark a credential consumed so concurrent requests cannot redeem it twice.

The initial implementation intentionally keeps transport and endpoint policy
out of the domain/storage module. A later HTTP slice defines how a local
operator or an explicitly configured recovery path presents the credential.
Unix-socket admission remains a separate trusted local channel and must not
be confused with an unauthenticated TCP listener.

### OIDC login transactions

OIDC state, nonce, and transaction values are stored as digests. Login
transactions have a bounded lifetime and a consumed marker, allowing the
callback handler to enforce one-time use without persisting protocol secrets.

### Native callback proof binding

The custom URI scheme is a delivery channel, not an application identity.
Native login requires `state` and an S256 `code_challenge` at
`/auth/oidc/native/start`. An omitted `code_challenge_method` means S256;
an explicit method other than `S256` (including `plain`) is rejected.
The application generates a fresh 32-byte random
verifier and keeps it in platform secure storage for at most ten minutes.
This proof is independent of the daemon-to-provider PKCE verifier.

The login transaction retains only the native challenge. Its callback ticket
has scope `native-session:<challenge>` and expires after two minutes. The
callback URL contains state, ticket and `code_challenge_method=S256`, never
the verifier. Updated apps reject callbacks without the method marker so they
do not silently downgrade when connected to an older daemon. Exchanging it at
`/auth/session/exchange/native` requires `native_verifier`; all bootstrap
exchange routes enforce the same scope check. A wrong or missing proof neither
issues a session nor consumes the ticket. Validation and consumption are atomic.
Intercepting the callback can deny delivery but cannot redeem its ticket.

Manual local tokens, recovery credentials, pairing, and browser OIDC are
unchanged. Older native apps must update to initiate OIDC; we do not fall back
to an unbound bearer callback. In-flight native transactions created by an old
daemon are rejected and restarted. This does not impose HTTPS-only on LANs
or bypass TLS certificate validation.

### Capability discovery and CLI OIDC login

`GET /api/auth/method` retains `mode` and incrementally advertises two
independent boolean capabilities:

- `native_oidc_loopback`: true only in OIDC mode when the daemon supports the
  CLI loopback extension on `/api/auth/oidc/native/start` and
  `/api/auth/session/exchange/native`.
- `device_login`: true only in OIDC mode when the daemon supports Holon-side
  cross-device authorization on `/api/auth/device/*` and `/device`.

CLI login (`holon --profile <NAME> login` and `holon --profile <NAME> login
--device`) proceeds only when `mode` is `oidc` and the exact chosen capability
is explicitly `true`. Missing, unknown, `false`, `local`, or legacy `404`
responses fail before launching a browser or creating a transaction, without
version guessing, automatic mode switching, pairing/token attempts, static
credential mutation, or local fallback. Both paths store only the issued
revocable Holon Session in the shared profile session store; normal commands
and agent invocations never auto-trigger login.

#### CLI Native OIDC loopback extension (`holon --profile <NAME> login`)

1. The CLI exclusively binds an OS-assigned ephemeral port on `127.0.0.1`,
   generates a fresh random `state` and S256 PKCE verifier/challenge, and opens
   `GET /api/auth/oidc/native/start?client=cli&callback_port=<port>&state=<state>&code_challenge=<challenge>&code_challenge_method=S256`.
2. The daemon accepts only a non-zero decimal `callback_port` for `client=cli`,
   constructs `http://127.0.0.1:<port>/oidc/callback` itself, rejects custom
   callback URLs, unknown/duplicate query parameters, and any `callback_port`
   supplied by mobile clients (`android`, `ios`, or omitted `client`).
3. After independent upstream OIDC validation, the daemon issues a 2-minute
   single-use bootstrap ticket scoped to
   `native-session-cli:http://127.0.0.1:<port>/oidc/callback:<challenge>` and
   redirects to the loopback callback with only `state`, `ticket`, and
   `code_challenge_method=S256` (no session cookie or upstream tokens).
4. The CLI strictly verifies `GET`, exact `Host: 127.0.0.1:<port>`, exact path
   `/oidc/callback`, non-duplicate parameters, matching `state`, and
   `code_challenge_method=S256`, releases the listener on completion,
   cancellation, or timeout, and never logs the full callback URL.
5. `POST /api/auth/session/exchange/native` accepts `credential` (ticket),
   `native_verifier`, `client=cli`, and `callback_port`. Validation and
   consumption are atomic via `consume_bootstrap_credential_for_scopes`. The
   CLI branch rejects static tokens, normal bootstrap/recovery credentials, and
   mobile tickets; mobile and generic branches cannot redeem CLI tickets even
   with the verifier. Success returns `NativeSessionResponse` and issues an
   independent session (`auth_method = "oidc_native_cli"`).

#### Holon-side cross-device authorization (`holon --profile <NAME> login --device`)

Cross-device login reuses the node's existing Web OIDC flow without changing
upstream OIDC configuration, enabling upstream OAuth Device Grant, or adding
database tables/migrations:

1. `POST /api/auth/device/start` (OIDC mode only; `403` in `local` mode)
   creates a bounded in-memory transaction storing only SHA-256 digests of the
   high-entropy `device_code` and normalized `user_code`. It returns
   `verification_uri` (same-origin `/device` derived from the configured OIDC
   redirect origin), `user_code`, `device_code`, `expires_in`, and `interval`
   (seconds). The CLI verifies `verification_uri` is exact same-origin
   `/device` before displaying only `verification_uri`, `user_code`, and expiry;
   `device_code` stays only in initiating-process memory.
2. Visiting `/device` in a browser requires an authenticated Web OIDC session;
   unauthenticated OIDC requests redirect to `/login?return_to=%2Fdevice`, and
   `GET /api/auth/oidc/start?return_to=%2Fdevice` preserves only the fixed
   `/device` return target in the OIDC login transaction.
3. Entering `user_code` sends `POST /api/auth/device/lookup` with an
   authenticated Web OIDC browser session cookie (`auth_method == "oidc"`) and
   unconditional same-origin anti-CSRF verification (enforced even when
   `api.csrf.trusted_origins` is empty). The page displays node origin,
   authenticated identity, self-reported CLI label, shared session permissions,
   expiry, and an explicit warning. Visiting `/device`, completing login, or
   possessing `user_code` alone never auto-approves.
4. Explicit approval or denial sends `POST /api/auth/device/decision` carrying
   the session-bound `confirmation_token` returned by `lookup` plus the same
   Web OIDC cookie and anti-CSRF checks. Decisions bind only to the verified
   browser identity and never deliver any CLI credential to the browser.
5. The CLI polls `POST /api/auth/device/poll` with `device_code` in the JSON
   body, obeying `interval` and server-enforced `slow_down` backoff. Approval
   atomically transitions the transaction to `Consumed` once and issues an
   independent Holon Session (`auth_method = "oidc_device"`,
   `NativeSessionResponse`) without copying browser cookies. Denied, expired,
   cancelled, invalid, or already-consumed states terminate polling.
6. Cancellation stops polling and sends `POST /api/auth/device/cancel` with
   `device_code`; if unreachable, the CLI reports that the pending code will
   expire automatically rather than claiming revocation.
7. Pending and approved-unclaimed transactions share the same expiry, are lost
   on daemon restart, enforce creation/lookup/poll rate limits without exposing
   valid codes or accounts, and serialize concurrent approve/deny/cancel/claim
   outcomes atomically. Local pairing endpoints remain forbidden in OIDC mode.

## Runtime database boundary

The runtime database contains:

- `auth_users`: internal user records keyed externally by issuer and subject.
- `auth_sessions`: opaque-session digests and lifecycle state.
- `auth_bootstrap_credentials`: one-time or short-lived bootstrap/recovery
  credential digests and atomic consumption state.
- `auth_login_transactions`: bounded OIDC transaction digests and consumption
  state.

Repositories operate on domain records and timestamps. They do not issue raw
credentials, perform OIDC discovery, or make transport authorization
decisions. Those responsibilities belong to the authentication protocol and
admission layers.

## Security invariants

1. Raw session, bootstrap, state, and nonce values are not persisted.
2. Expiry and revocation are checked at admission time.
3. Bootstrap redemption is single-use under concurrency.
4. OIDC identity matching uses issuer plus subject, never email alone.
5. Local mode remains usable without an OIDC provider.

### Menu-initiated pairing (local mode)

The macOS menu can request a two-minute, single-use pairing ticket from the
local daemon (`POST /api/auth/pairing/issue`) using an explicit valid control
token or existing session, even if general control admission is optional.
Trusted Unix admission is also allowed. OIDC mode rejects issuance; a menu must not bypass OIDC with
local credentials. The issuer keeps only a digest in bounded in-memory state.
Consumption is atomic and removes the ticket even if subsequent session
creation fails; daemon restart invalidates all outstanding tickets.
The store is daemon-wide rather than listener-local: a menu mints the ticket
over the loopback listener and its holder redeems it from the advertised LAN or
Tailscale address, so every listener of one daemon must serve the same tickets.

The browser receives the ticket in a `/login#pair=...` fragment, removes the
fragment from history before POSTing it to `/api/auth/pairing/redeem`, and gets
the normal HttpOnly session cookie. The Android client exchanges the
same ticket at `/api/auth/pairing/redeem/native` for an opaque session
credential after confirming the target and, for HTTP, the plaintext risk.
Neither QR nor browser URL contains the long-lived control token.
The QR is created only on operator request and is hidden on timeout.

The fragment avoids HTTP request-line and referrer leakage, **not** network
eavesdropping: plaintext LAN traffic still exposes ticket redemption and
session cookies to an on-path party. Prefer Tailscale HTTPS; the menu explicitly
warns when the selected destination is HTTP. Android redeems only after
confirmation and saves the revocable session credential.

## Follow-up slices

The next implementation slice adds `/auth/login`, `/auth/callback`, and
bootstrap-to-session issuance. A subsequent slice applies session admission
to HTTP, Web, TUI, and remote operator transports.
