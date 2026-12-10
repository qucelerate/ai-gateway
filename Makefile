# Developer commands. Each target runs the same checks CI runs; see
# CONTRIBUTING.md ("Building and testing") for what they need.
#
#   make setup   tools and JavaScript dependencies, pre-commit hooks
#   make check   lint, tests, audit, model cards and the console checks CI runs
#   make dev     the local stack (scripts/quickstart.sh --build)

.PHONY: help setup dev db fmt lint test test-admin coverage-admin knip build-admin docs functional audit model-cards check

help:
	@sed -n 's/^#   make /make /p' $(MAKEFILE_LIST)
	@echo "Other targets: db fmt lint test audit model-cards test-admin coverage-admin knip build-admin docs functional"

setup:
	rustup component add rustfmt clippy
	cd apps/admin && npm ci
	cd apps/docs && npm ci
	cd tests/functional && npm ci
	@if command -v pre-commit >/dev/null; then pre-commit install; \
	else echo "pre-commit not installed; skipping hooks (pipx install pre-commit)"; fi
	@test -f .env || echo "Copy .env.example to .env and set its passwords before 'make db' or 'make dev'."

# The full local stack: PostgreSQL, migrations, the gateway, the console.
dev:
	scripts/quickstart.sh --build

# PostgreSQL only, for the integration tests: then export
# GATEWAY_TEST_DATABASE_URL (CONTRIBUTING.md). Without it they skip.
db:
	docker compose up -d postgres

fmt:
	cargo fmt --all

lint:
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings
	cd apps/admin && npx tsc -b

test:
	cargo test --all-targets

test-admin:
	cd apps/admin && npm test

coverage-admin:
	cd apps/admin && npm run test:coverage

knip:
	cd apps/admin && npm run knip

build-admin:
	cd apps/admin && npm run build

docs:
	cd apps/docs && npm run check:contract && npm run build

# The browser suite against its own Compose stack with fake providers.
functional:
	tests/functional/run.sh

# Rust CI's other gates: security advisories (exceptions and their reasons
# in .cargo/audit.toml; the two ignored crates must stay out of the build)
# and the model cards' retrieval dates.
audit:
	@command -v cargo-audit >/dev/null || { echo "cargo-audit missing: cargo install cargo-audit --version 0.22.2 --locked"; exit 1; }
	@for crate in rsa libsqlite3-sys; do \
	  if cargo tree --target all --edges normal,build --invert "$$crate" 2>/dev/null | grep -q .; then \
	    echo "$$crate is now part of the build; revisit .cargo/audit.toml" >&2; exit 1; fi; \
	done
	cargo audit

model-cards:
	python3 -I scripts/check-model-card-dates.py

check: lint test audit model-cards coverage-admin knip build-admin
