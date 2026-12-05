#!/usr/bin/env bash
# Starts QuCelerate AI Gateway on this machine with Docker Compose and prints
# the first-run setup link (README.md, "Quickstart").
#
#   scripts/quickstart.sh            run the published release images
#   scripts/quickstart.sh --build    build the images from this checkout
#
# On the first run it writes .env from .env.example with fresh random
# secrets; later runs keep the existing .env. Keep a copy of it: its
# GATEWAY_CREDENTIAL_ENCRYPTION_KEY seals the provider keys you add, and
# losing it makes them unreadable.
#
# Settings: GATEWAY_VERSION (release images, default `latest`) and
# GATEWAY_HTTP_PORT (default 8080; the shell's value or the one in .env). Stop the stack with
#   docker compose -f compose.yaml -f compose.release.yaml --profile app down
# (add -v to delete its database; drop the -f options after --build).
set -euo pipefail

cd "$(dirname "$0")/.."

build=0
case "${1:-}" in
  "") ;;
  --build) build=1 ;;
  *) sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//' >&2; exit 2 ;;
esac

die() { echo "quickstart: $*" >&2; exit 1; }

command -v docker >/dev/null || die "Docker is not installed"
docker info >/dev/null 2>&1 || die "Docker is not running (or this user can't reach it)"
compose_version=$(docker compose version --short 2>/dev/null) || die "Docker Compose v2 is missing"
# compose.yaml needs 2.24 or later (env_file with `required`, `!reset`).
if ! printf '2.24.0\n%s\n' "${compose_version#v}" | sort -C -V; then
  die "Docker Compose $compose_version is too old; 2.24 or later is needed"
fi
command -v openssl >/dev/null || die "openssl is needed to make the secrets"
command -v curl >/dev/null || die "curl is needed"

if [[ -e .env ]]; then
  echo "Using the existing .env"
else
  # Database passwords go into a URL, so they stay URL-safe (hex).
  secret() { openssl rand -base64 32 | tr '+/' '-_' | tr -d '='; }
  umask 077
  sed \
    -e "s/REPLACE_WITH_RANDOM_LOCAL_ADMIN_PASSWORD/$(openssl rand -hex 24)/" \
    -e "s/REPLACE_WITH_RANDOM_LOCAL_APP_PASSWORD/$(openssl rand -hex 24)/g" \
    -e "s/REPLACE_WITH_RANDOM_LOCAL_API_KEY_PEPPER/$(openssl rand -hex 32)/" \
    -e "s/REPLACE_WITH_32_BYTE_BASE64_SECRET/$(secret)/" \
    -e "s/REPLACE_WITH_32_BYTE_BASE64_KEY/$(secret)/" \
    -e "s/^# GATEWAY_CREDENTIAL_ENCRYPTION_KEY=.*/GATEWAY_CREDENTIAL_ENCRYPTION_KEY=$(secret)/" \
    .env.example >.env
  echo "Wrote .env with new random secrets (keep a copy of it)"
fi

started=$(date -u +%Y-%m-%dT%H:%M:%SZ)
compose=(docker compose)
if [[ $build -eq 1 ]]; then
  echo "Building the images from this checkout (several minutes the first time)"
  "${compose[@]}" --profile app up --build -d
else
  compose+=(-f compose.yaml -f compose.release.yaml)
  case "$(uname -m)" in
    x86_64 | amd64) ;;
    *) echo "Note: the release images are linux/amd64; Docker runs them under emulation here (install it, e.g. binfmt). Use --build for native images." ;;
  esac
  echo "Starting release ${GATEWAY_VERSION:-latest}"
  "${compose[@]}" --profile app up -d
fi

# The proxy's published port: GATEWAY_HTTP_PORT from the shell or .env.
published=$("${compose[@]}" port proxy 8080 2>/dev/null || true)
port=${published##*:}
[[ $port =~ ^[0-9]+$ ]] || die "the proxy has no published port; see: ${compose[*]} ps"

# While no organization exists, the gateway logs a one-time setup link when
# it starts. Only this run's logs count: an older link may be used already.
echo "Waiting for the gateway"
up=0
for _ in $(seq 1 90); do
  if curl -fsS -o /dev/null "http://localhost:$port/healthz" 2>/dev/null; then
    up=1
    break
  fi
  sleep 2
done
if [[ $up -eq 0 ]]; then
  die "the gateway did not answer within 3 minutes; see: ${compose[*]} logs gateway migrate"
fi
link=$("${compose[@]}" logs --no-color --since "$started" gateway 2>/dev/null |
  grep -o 'https\?://[^ "]*/admin/setup#token=[A-Za-z0-9_-]*' | tail -1 || true)

echo
if [[ -n $link ]]; then
  echo "Open this link to create the first organization and its owner (valid 24 hours):"
  echo "  $link"
else
  echo "The gateway is up. If you have not created an organization yet, make a setup link with:"
  echo "  ${compose[*]} exec gateway /usr/local/bin/gateway setup-link"
fi
cat <<EOF

Then, in the console at http://localhost:$port:
  1. Connections: connect a provider (an API key, ideally one only the gateway uses, with a spend limit).
  2. Policies > Budgets: add an organization budget.
  3. Identities: create a service account and an API key.
  4. Playground, or:
     curl http://localhost:$port/api/inference/v1/chat/completions \\
       -H "Authorization: Bearer \$GATEWAY_API_KEY" \\
       -H "Idempotency-Key: \$(openssl rand -hex 16)" \\
       -H "Content-Type: application/json" \\
       -d '{"model": "<your alias>", "messages": [{"role": "user", "content": "Hello"}]}'
EOF
