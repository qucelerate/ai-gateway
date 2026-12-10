# Agent instructions

Instructions for AI coding agents (Claude Code, Codex, Cursor, Copilot and
others) working in this repository. `CLAUDE.md` imports this file. Human
contributors: [CONTRIBUTING.md](CONTRIBUTING.md) says the same at more
length.

## The project

QuCelerate AI Gateway: one Rust binary serving a tenant-aware inference API
in front of each organization's own model provider accounts, with budgets,
routing, usage accounting and traces, plus an admin console (`apps/admin`),
a documentation site (`apps/docs`) and client libraries (`clients/`).
[ARCHITECTURE.md](ARCHITECTURE.md) maps the code and lists the invariants
to keep; the API contracts are in `openapi/` ([docs/api.md](docs/api.md)).

## Commands

`make help` lists them. The main ones:

| Command | What it does |
| --- | --- |
| `make setup` | Rust components, the apps' npm dependencies, pre-commit hooks |
| `make lint` | `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, console type check |
| `make test` | `cargo test --all-targets` (integration tests skip without a database) |
| `make db` | PostgreSQL from `compose.yaml`; then export `GATEWAY_TEST_DATABASE_URL` (CONTRIBUTING.md) to run the integration tests |
| `make test-admin` / `make coverage-admin` / `make knip` | Console tests, with coverage, and its dead-code check |
| `make docs` | Documentation contract checks and build |
| `make functional` | Playwright suite against a local stack with fake providers |
| `make audit` / `make model-cards` | Dependency advisories (needs `cargo-audit`) and model-card retrieval dates |
| `make check` | Everything CI checks for a gateway or console change, except the integration tests that need a database and the docs and functional suites |

Node.js is pinned in `.nvmrc`; Rust is the current stable (MSRV in
`Cargo.toml`). Client libraries have their own commands (CONTRIBUTING.md,
"Client libraries").

## Rules

- **Run the checks for what you touched before saying a change is done**,
  and report what you ran. Clippy warnings are errors.
- **Tests never call real model providers**: adapters are tested against
  local fakes. Add tests for new behavior.
- **Migrations:** a schema change is a new file in `migrations/`. Never
  edit a migration that exists: applied migrations are checksummed.
- **Contracts and docs:** a change to the HTTP API updates `openapi/` in
  the same change; user-visible behavior is documented in `apps/docs`,
  configuration in `.env.example`, and noted in `CHANGELOG.md` under
  *Unreleased*.
- **No secrets, real account IDs or real hostnames**, in code, tests, docs
  or commit messages. Use placeholders (`123456789012`,
  `example-project-123456`, `00000000-0000-4000-8000-000000000001`). CI
  runs gitleaks.
- **Decisions are cited as `D-0xx`** in comments and docs; keep a citation
  when you move the code it explains.
- **Sign off every commit** (`git commit -s`, DCO) and keep a pull request
  to one change, filling in its template.
- **Security issues** go to the private channel in [SECURITY.md](SECURITY.md),
  never to an issue or pull request.

## Development repository

Maintainers develop in a private repository and export each release here.
If `CONTRIBUTING.internal.md` exists in your checkout, you are in the
development repository: follow it as well. It covers work tracking (GitHub
milestones, issues and the project board), the review policy, and the
design notes and decision log in `docs/`.
