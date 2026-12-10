# Architecture

A map of the code for contributors and coding agents. How the gateway
behaves, for operators and API users, is in the documentation site's
architecture pages: [apps/docs/architecture/](apps/docs/architecture/index.md).

## What it is

One Rust binary that serves an authenticated, tenant-aware inference API
(OpenAI-shaped, plus Gemini-API and MCP surfaces) in front of the model
provider accounts each organization connects. It routes a request to a
deployment from a versioned catalog, reserves budget before calling the
provider, settles the actual usage afterwards, and records a trace.

The binary runs as one of four profiles (`src/config.rs`,
`GatewayProfile`): `all-in-one`, `api` (inference and admin API), `worker`
(background jobs) and `data-plane` (inference only, from configuration
snapshots). PostgreSQL is the system of record; ClickHouse (analytics) and
an object store (trace content, usage exports) are optional.

## Code map

| Path | What is there |
| --- | --- |
| `src/domain/` | Types and rules with no I/O: tenancy, catalog and routing, prices, budgets and accounting, end users, batches, caching, model cards. |
| `src/application/` | Use cases that combine domain rules with storage and providers: inference admission, reservation and settlement, admin operations, discovery and price sync. |
| `src/persistence/` | PostgreSQL access (sqlx); one module per area. Schema changes are new files in `migrations/`. |
| `src/provider/` | The adapter contract and one adapter per provider family (OpenAI, Azure OpenAI, Azure AI Foundry, Anthropic, Bedrock, Gemini, OpenAI-compatible). |
| `src/transport/` | HTTP handlers (axum): the inference API, the admin API, sign-in, streaming. |
| `src/jobs/` | Worker jobs: accounting recovery, outbox and webhooks, usage export, discovery, price sync, retention. |
| `src/agent_tools/` | `gwctl`'s commands and the MCP tools for agents (stdio and `/api/mcp`). |
| `src/doctor/` | `gateway doctor`: read-only checks of a deployment. |
| `src/bin/` | `gwctl` (client CLI) and `gateway-load` (load and resilience testing). |
| `migrations/` | The schema, applied in order; never edit a released file. |
| `openapi/` | The published API contracts: `inference-v1.json` and the `admin-*-v1.json` documents ([docs/api.md](docs/api.md)). |
| `apps/admin/` | The admin console (React, Carbon, Vite). |
| `apps/docs/` | The documentation site (VitePress), with its contract and accessibility checks. |
| `clients/` | Client libraries: Rust, Python, Go, Java, C; `clients/conformance/` is their shared contract suite. |
| `deploy/helm/` | The Helm chart. `docker/`, `compose.yaml`: images and the local stack. |
| `tests/` | Rust integration tests (PostgreSQL; they skip without `GATEWAY_TEST_DATABASE_URL`), `tests/functional/` (Playwright against a local stack with fake providers), `tests/load/`. |

## Invariants worth knowing before changing code

- **Fail closed.** An unknown capability, an unpriced deployment or an
  unsafe endpoint is refused, never guessed.
- **Reserve, call, settle.** Reservation and settlement are separate short
  transactions; no database lock is held across a provider call, and crash
  recovery settles what a crash left open.
- **Idempotency.** Inference requests carry an `Idempotency-Key`; a retry
  with the same key never charges twice.
- **Tenancy.** Every query is scoped to an organization; cross-tenant access
  is a bug, tested for.
- **No content by default.** Traces keep prompts and answers only under an
  organization's trace policy; keys and credentials are never logged.
- **Tests use fakes.** No test calls a real model provider.
