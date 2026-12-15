# Billing (1.0.0)

Example billing service used as the reference connector for the catalog's
first release. It demonstrates the smallest useful definition: one HTTPS
endpoint, bearer authentication, and a single operation.

## What it provides

- `GET /invoices` — list invoices for the authenticated account.

## Authentication

Requests carry an HTTP `Authorization: Bearer <token>` header. The token
itself is never part of this definition; clients obtain and store it in a
Credential Profile.

## Target

`https://api.billing.example.com` (read-only, invoice listing).

This service is an example domain reserved for catalog verification; it does
not resolve to a real deployment.
