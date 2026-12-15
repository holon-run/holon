# Billing (2.0.0)

Second release of the example billing connector. It changes the target domain
and adds a write operation, which is exactly the kind of upgrade clients must
confirm explicitly before switching: a new target domain and new operations
never take effect without user confirmation.

## What it provides

- `GET /invoices` — list invoices for the authenticated account.
- `POST /invoices` — create a draft invoice.

## Authentication

Requests carry an HTTP `Authorization: Bearer <token>` header. The token
itself is never part of this definition; clients obtain and store it in a
Credential Profile.

## Target

`https://api.billing-v2.example.com` (invoice listing and creation).

## Changes since 1.0.0

- Target domain changed from `api.billing.example.com` to
  `api.billing-v2.example.com`.
- Added `POST /invoices`.

This service is an example domain reserved for catalog verification; it does
not resolve to a real deployment.
