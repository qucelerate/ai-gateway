# QuCelerate AI Gateway

**A self-hosted LLM gateway that holds every request to a budget before it
reaches the provider.** One API in front of OpenAI, Anthropic, AWS Bedrock,
Azure and Google Gemini, with rate limits, a priced model catalog and
tracing, written in Rust and MIT licensed.

[![Release](https://img.shields.io/github/v/release/qucelerate/ai-gateway)](https://github.com/qucelerate/ai-gateway/releases)
[![Rust CI](https://github.com/qucelerate/ai-gateway/actions/workflows/rust-ci.yml/badge.svg)](https://github.com/qucelerate/ai-gateway/actions/workflows/rust-ci.yml)
[![License: MIT](https://img.shields.io/github/license/qucelerate/ai-gateway)](LICENSE)

**[Documentation](https://gateway.qucelerate.com)** ·
[Quickstarts](https://gateway.qucelerate.com/quickstarts/) ·
[API reference](https://gateway.qucelerate.com/reference/) ·
[Releases](https://github.com/qucelerate/ai-gateway/releases) ·
[Changelog](CHANGELOG.md)

![Apps call QuCelerate AI Gateway through its OpenAI-style API or the Gemini API shape; the gateway checks keys, budgets and rate limits, routes to OpenAI, Anthropic, AWS Bedrock, Azure, Gemini and Vertex AI, or self-hosted models, and records usage and traces.](apps/docs/public/images/architecture.svg)

Your apps call one versioned HTTP API. The gateway authenticates the caller,
**reserves the request's largest possible cost against every budget that
covers it before sending it**, routes it to a deployment on one of your
provider accounts, and settles the actual cost afterwards, so concurrent requests can't spend past
a budget in the gateway's accounting.

## Quickstart

Needs Docker with Compose 2.24 or later, git, openssl and curl.

```sh
git clone https://github.com/qucelerate/ai-gateway.git && cd ai-gateway
scripts/quickstart.sh
```

The script writes `.env` with fresh secrets (keep a copy: it holds the key
that seals the provider keys you add), starts the signed release images
with PostgreSQL, and prints a one-time setup link. Open it to create the
first organization and its owner; no identity provider is needed. Then, in
the console at <http://localhost:8080>:

1. **Connections → Connect a provider**: an Anthropic or OpenAI API key
   (ideally one only the gateway uses, with a spend limit), or any
   OpenAI-compatible endpoint. Choose models, their aliases and prices.
2. **Policies → Budgets**: add an organization budget. Nothing is served
   until a budget covers the request.
3. **Identities**: create a service account and an API key.

Then try it in the console's **Playground**, or call it:

```sh
curl http://localhost:8080/api/inference/v1/chat/completions \
  -H "Authorization: Bearer $GATEWAY_API_KEY" \
  -H "Idempotency-Key: $(openssl rand -hex 16)" \
  -H "Content-Type: application/json" \
  -d '{"model": "<your alias>", "messages": [{"role": "user", "content": "Hello"}]}'
```

`scripts/quickstart.sh --build` builds the images from your checkout
instead (the release images are linux/amd64). The
[installation runbook](https://gateway.qucelerate.com/install/agents) covers
both paths step by step, Helm on Kubernetes, and `gateway doctor`.

## Call it from your code

**Our clients** for Python, Rust, Go, Java and C/C++ handle keys,
idempotency, retries and streaming:

```python
import os
from qucelerate_ai_gateway import Client

with Client("http://localhost:8080", os.environ["GATEWAY_API_KEY"]) as client:
    response = client.chat("<your alias>", [{"role": "user", "content": "Hello"}])
    print(response.content)
```

`pip install qucelerate-ai-gateway`, `cargo add qucelerate-ai-gateway`, and
the others in [Client libraries](https://gateway.qucelerate.com/clients/).

**Google's Gen AI SDK** works unchanged against the gateway's Gemini API
shape, so an app built in Google AI Studio needs only a new base URL and
key. Any model alias answers, whichever provider it routes to:

```js
import { GoogleGenAI } from '@google/genai';

const ai = new GoogleGenAI({
  apiKey: process.env.GATEWAY_API_KEY,
  httpOptions: { baseUrl: 'http://localhost:8080/api/inference/gemini' },
});
console.log((await ai.models.generateContent({ model: '<your alias>', contents: 'Hello' })).text);
```

**Any HTTP client** works with the OpenAI-style API above. It follows
OpenAI's chat format but isn't a drop-in for OpenAI's SDKs: every request
carries an `Idempotency-Key`, so a retry is never billed twice. See the
[HTTP reference](https://gateway.qucelerate.com/reference/).

## Providers and what they serve

| Provider family | Chat, streaming | Embeddings | Native batches | Image generation | Speech, transcription | Realtime voice |
| --- | :-: | :-: | :-: | :-: | :-: | :-: |
| OpenAI | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Azure OpenAI | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Google Gemini API and Vertex AI | ✅ | ✅ | ✅ (Vertex AI) | ✅ | ✅ | ✅ (Gemini Live) |
| AWS Bedrock | ✅ | ✅ | ✅ | ✅ | ✅ (Transcribe, Polly) | ✅ (Nova Sonic) |
| Anthropic | ✅ | | ✅ | | | |
| Azure AI Foundry | ✅ | ✅ | | | | |
| OpenAI-compatible endpoints, such as self-hosted model servers | ✅ | ✅ | | | | |

Tools, structured output (JSON Schema) and image input work with every
family, for the models whose catalog entry says they take them. Batch lines
for the other families can run emulated, each sent as an ordinary request at
the on-demand price, where the organization allows it. Cloud
accounts connect without long-lived keys where the cloud allows it (an AWS
role, an Entra app, Google service-account impersonation); API keys are
stored encrypted. See
[Providers and adapters](https://gateway.qucelerate.com/architecture/providers).

## What it does

- **[Budgets and rate limits](https://gateway.qucelerate.com/architecture/budgets-and-rate-limits)**
  at the organization, team, service account, API key and end-user level:
  money in integer units, requests, tokens and concurrency per minute. End
  users of an app can have monthly plans and purchased credits.
- **[Catalog releases](https://gateway.qucelerate.com/architecture/catalog)**:
  models, aliases, deployments and prices as versioned, immutable releases;
  activating or rolling one back is one switch. The gateway can discover
  what each provider account can call and offer it once it is priced.
  Model cards carry sourced facts about each model and each provider's data
  handling.
- **[Tracing and usage](https://gateway.qucelerate.com/architecture/data-and-retention)**:
  route, usage, cost and timing for every request; request and response
  content, encrypted, when an organization turns it on. Usage reports and
  exports in the console.
- **Batches** across providers, on the provider's batch API where there is
  one, with the same budgets and accounting.
- **Admin console**: organizations, teams, identities and sign-in (local
  accounts or OIDC), connections, catalog, budgets, usage, audit,
  and a Playground that shows each request as code.
- **Automation**: agent tokens, the `gwctl` CLI and MCP tools, through the
  same permission checks and audit log as people.
- **One signed release for everything**: a tag `vYYYY.M.PATCH` publishes the
  container images and Helm chart (signed with cosign), the documentation
  site and all five client libraries at the same version. Changes that need
  you to act are listed under *Breaking* in [CHANGELOG.md](CHANGELOG.md).

### Budgets are a strong control, not a hard ceiling

A budget caps what the gateway calculates, not what a provider bills.
Providers bill from their own meters: a model that produces more than its cap
allows for, a request whose outcome is unknown after a timeout, an
out-of-date catalog price, or use of the same account outside the gateway can
all make the invoice differ. **Set a spending limit or budget alert with each
provider as well**, watch the gateway's reconciliation items, and compare its
usage reports with your invoices. See
[Budgets and their limits](https://gateway.qucelerate.com/operations/budgets).

## Running it in production

The gateway is one Rust binary (API and worker profiles) with PostgreSQL as
the system of record. [Deployment](https://gateway.qucelerate.com/operations/)
covers the Helm chart, separate API and worker processes, TLS and HTTP/3, OIDC
sign-in, and scaling. Client libraries are experimental: their APIs may still
change, and each is checked against one conformance suite.

## Repository layout

| Path | What |
| --- | --- |
| `src/` | The gateway (Rust): API, worker, provider adapters, accounting |
| `migrations/` | PostgreSQL schema migrations |
| `openapi/` | The published OpenAPI contracts (inference and admin APIs) |
| `apps/admin/` | Admin console (React, Carbon) |
| `apps/docs/` | Documentation site (VitePress), published at gateway.qucelerate.com |
| `clients/` | Client libraries: Rust, Python, Go, Java, C/C++ |
| `model-cards/` | Model cards and provider data-handling facts |
| `docker/`, `Dockerfile`, `compose.yaml`, `compose.release.yaml` | Container images and the local stack |
| `tests/` | Integration, functional (browser) and load tests |

## Contributing, security and support

- [CONTRIBUTING.md](CONTRIBUTING.md): building, testing, sign-off, and how
  pull requests are merged and released.
- [SECURITY.md](SECURITY.md): report vulnerabilities privately, never in a
  public issue.
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) and [CHANGELOG.md](CHANGELOG.md).
- Questions and ideas: [open an issue](https://github.com/qucelerate/ai-gateway/issues/new/choose).
  To hear about new releases, use **Watch → Custom → Releases** on GitHub.

## License

MIT; see [LICENSE](LICENSE) and, for third-party code and data,
[NOTICE](NOTICE). QuCelerate AI Gateway is open-source software provided
without warranty. There is no commercial offering or paid support: issues
and pull requests are handled by the maintainers on a best-effort basis.

If the gateway is useful to you, a star on
[GitHub](https://github.com/qucelerate/ai-gateway) helps others find it.
