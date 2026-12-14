<p align="center">
  <a href="https://qucelerate.com/ai-gateway/">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="apps/docs/public/images/qucelerate-logo-dark.png">
      <img alt="QuCelerate" src="apps/docs/public/images/qucelerate-logo.png" width="240">
    </picture>
  </a>
</p>

<h1 align="center">QuCelerate AI Gateway</h1>

<p align="center">
  <strong>A self-hosted AI gateway with centralized budgets, routing, and tracing.</strong>
</p>

<p align="center">
  <a href="https://github.com/qucelerate/ai-gateway/releases"><img alt="Release" src="https://img.shields.io/github/v/release/qucelerate/ai-gateway"></a>
  <a href="https://github.com/qucelerate/ai-gateway/actions/workflows/rust-ci.yml"><img alt="Rust CI" src="https://github.com/qucelerate/ai-gateway/actions/workflows/rust-ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/github/license/qucelerate/ai-gateway"></a>
</p>

<p align="center">
  <a href="https://qucelerate.com/ai-gateway/"><strong>Product page</strong></a> ·
  <a href="https://gateway.qucelerate.com"><strong>Documentation</strong></a> ·
  <a href="#quickstart">Quickstart</a> ·
  <a href="#is-it-right-for-you">Is it right for you?</a> ·
  <a href="CHANGELOG.md">Changelog</a>
</p>

QuCelerate AI Gateway gives your applications one API across OpenAI,
Anthropic, AWS Bedrock, Azure, Google Gemini, and self-hosted model servers.
Set budgets and rate limits for your teams, apps, and API keys, route requests
across providers, and inspect usage and traces from one admin console.

Open source under the MIT license, written in Rust, and deployed on your own
infrastructure with PostgreSQL. There is no paid edition.

![The admin console showing budgets, usage, and a request trace for a support application.](apps/docs/public/images/console-tour.gif)

<sub>The admin console after a support app answered 10,000 tickets: budgets,
usage by service account, and a request trace with reserved and settled costs.
The demo uses the test suite's Bedrock stand-in at Claude 3.5 Haiku prices;
it is not a production workload or benchmark. Recorded from the console by
<a href="tests/functional/readme-media.sh">the README media script</a>.
Click the image to view it at full size.</sub>

## Why use it

- **Check budgets before calling a provider.** Reserve each request's maximum
  estimated cost against every applicable budget, then settle the actual cost.
  This keeps concurrent requests within the gateway's accounting limits;
  provider invoices can still differ. [How accounting works](https://gateway.qucelerate.com/architecture/accounting)
- **Avoid duplicate work on retries.** An `Idempotency-Key` prevents the same
  request from running or being charged twice by the gateway. Failover happens
  only when the original provider cannot have started work.
- **Use one API across seven provider families.** Chat, streaming, tools,
  structured output, embeddings, batches, images, speech, and realtime voice
  are available where the provider supports them. Applications using Google's
  Gen AI SDK can use the gateway's Gemini API endpoint unchanged.
- **Version models, prices, and routes together.** Activate or roll back an
  immutable catalog release containing models, aliases, deployments, and prices.
  Discover which models your provider accounts can access.
- **Inspect usage and control agent access.** Use the admin console's Playground,
  usage dashboards, exports, request traces, and audit log. The included
  [MCP gateway](https://gateway.qucelerate.com/quickstarts/mcp) provides per-tool
  access controls, limits, and prices for your MCP servers.
- **Run it on your own infrastructure.** Deploy the Rust binary and PostgreSQL
  with Docker Compose or the Helm chart. Provider keys are encrypted at rest;
  AWS, Azure, and Google support keyless connections where available.

## Is it right for you?

**It fits** if you run several apps or teams on paid model APIs and want
spend held to a budget per team, app, key or customer; if you need one audit
trail and one set of keys in front of several providers; or if you must keep
the gateway, its keys and its traces on your own infrastructure.

**It may not fit** if you want a hosted service (there isn't one), a drop-in
for OpenAI's SDKs (the API follows OpenAI's chat format but requires an
`Idempotency-Key`, so use our clients, Google's Gen AI SDK or plain HTTP), or
a hard ceiling on what a provider bills (see
[below](#budgets-are-a-strong-control-not-a-hard-ceiling)). The
[evaluation guide](https://gateway.qucelerate.com/guide/evaluating) lists
what to check before relying on it.

## Quickstart

Needs Docker with Compose 2.24 or later, git, openssl and curl.

**1. Start it.**

```sh
git clone https://github.com/qucelerate/ai-gateway.git && cd ai-gateway
scripts/quickstart.sh
```

The script writes `.env` with fresh secrets, starts the signed release images
with PostgreSQL, and ends with a one-time setup link:

```text
Wrote .env with new random secrets (keep a copy of it)
Starting release latest
Waiting for the gateway

Open this link to create the first organization and its owner (valid 24 hours):
  http://localhost:8080/admin/setup#token=…
```

Keep a copy of `.env`: it holds the key that seals the provider keys you add.

**2. Set it up in the console.** Open the link to create your organization
and its owner (no identity provider needed), then at <http://localhost:8080>:

1. **Connections → Connect a provider**: an Anthropic or OpenAI API key
   (ideally one only the gateway uses, with a spend limit), or any
   OpenAI-compatible endpoint. Choose models, their aliases and prices.
2. **Policies → Budgets**: add an organization budget. Nothing is served
   until a budget covers the request.
3. **Identities**: create a service account and an API key, and
   `export GATEWAY_API_KEY=<the key>`.

**3. Call a model** in the console's **Playground**, or from the shell:

```sh
curl http://localhost:8080/api/inference/v1/chat/completions \
  -H "Authorization: Bearer $GATEWAY_API_KEY" \
  -H "Idempotency-Key: $(openssl rand -hex 16)" \
  -H "Content-Type: application/json" \
  -d '{"model": "<your alias>", "messages": [{"role": "user", "content": "Hello"}]}'
```

The answer, shortened (the text is the model's own):

```json
{
  "id": "d9996bdd-4d61-4c33-89b6-e1da398b5f90",
  "model": "<your alias>",
  "choices": [{
    "index": 0,
    "message": {"role": "assistant", "content": "Hello! How can I help you today?"},
    "finish_reason": "stop"
  }],
  "usage": {"input_tokens": 8, "output_tokens": 10, "quality": "exact", "completeness": "complete"}
}
```

The request now shows under **Usage** with its cost, and the budget's
**Used this period** has grown by it. A request no budget covers gets
`429 quota_exceeded`, saying that no budget covers it.

`scripts/quickstart.sh --build` builds the images from your checkout instead
(the release images are linux/amd64). The
[installation runbook](https://gateway.qucelerate.com/install/agents) covers
both paths step by step, Helm on Kubernetes, and `gateway doctor`.

## Use it from your code

| You use | Point it at | Notes |
| --- | --- | --- |
| Our clients for Python, Rust, Go, Java, C/C++ | `http://localhost:8080` | Handle keys, idempotency, retries and streaming. [Client libraries](https://gateway.qucelerate.com/clients/) |
| Google's Gen AI SDK (JavaScript, Python, …) | `http://localhost:8080/api/inference/gemini` | Unchanged: any model alias answers, whichever provider it routes to. [Gemini API apps](https://gateway.qucelerate.com/quickstarts/gemini-api) |
| Any HTTP client | `http://localhost:8080/api/inference/v1/` | OpenAI's chat format, plus an `Idempotency-Key` on every request. [HTTP reference](https://gateway.qucelerate.com/reference/) |

OpenAI's own SDKs aren't a drop-in: the gateway requires an
`Idempotency-Key` on every request and reports usage in its own shape.

```python
# pip install qucelerate-ai-gateway
import os
from qucelerate_ai_gateway import Client

with Client("http://localhost:8080", os.environ["GATEWAY_API_KEY"]) as client:
    response = client.chat("<your alias>", [{"role": "user", "content": "Hello"}])
    print(response.content)
```

```js
// npm install @google/genai: an app built in Google AI Studio needs only a new base URL and key
import { GoogleGenAI } from '@google/genai';

const ai = new GoogleGenAI({
  apiKey: process.env.GATEWAY_API_KEY,
  httpOptions: { baseUrl: 'http://localhost:8080/api/inference/gemini' },
});
console.log((await ai.models.generateContent({ model: '<your alias>', contents: 'Hello' })).text);
```

## How it works

![Apps call QuCelerate AI Gateway through its OpenAI-style API or the Gemini API shape; the gateway checks keys, budgets and rate limits, routes to OpenAI, Anthropic, AWS Bedrock, Azure, Gemini and Vertex AI, or self-hosted models, and records usage and traces.](apps/docs/public/images/architecture.svg)

Your apps call one versioned HTTP API. The gateway authenticates the caller,
reserves the request's largest possible cost against every budget that
covers it, routes it to a deployment on one of your provider accounts, and
settles the actual cost afterwards. The
[request lifecycle](https://gateway.qucelerate.com/architecture/request-lifecycle)
follows one request through every step.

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

## Budgets are a strong control, not a hard ceiling

A budget caps what the gateway calculates, not what a provider bills.
Providers bill from their own meters: a model that produces more than its cap
allows for, a request whose outcome is unknown after a timeout, an
out-of-date catalog price, or use of the same account outside the gateway can
all make the invoice differ. **Set a spending limit or budget alert with each
provider as well**, watch the gateway's reconciliation items, and compare its
usage reports with your invoices. See
[Budgets and their limits](https://gateway.qucelerate.com/operations/budgets).

## Features

- [Budgets and rate limits](https://gateway.qucelerate.com/architecture/budgets-and-rate-limits): money, requests, tokens and concurrency per organization, team, service account, API key and end user, reserved before each call.
- [End-user plans and credits](https://gateway.qucelerate.com/architecture/budgets-and-rate-limits): monthly allowances and purchased credit for your app's own customers.
- [Accounting](https://gateway.qucelerate.com/architecture/accounting): integer money units, settlement at the actual cost, and reconciliation items for outcomes a provider leaves unknown.
- [Catalog releases](https://gateway.qucelerate.com/architecture/catalog): models, aliases, deployments and prices as versioned, immutable releases you activate or roll back in one switch.
- [Discovery and model cards](https://gateway.qucelerate.com/guide/providers): what each provider account can call, and sourced facts about each model and provider's data handling.
- [Failover and circuits](https://gateway.qucelerate.com/architecture/providers#failover): another deployment takes a request only when the provider can't have started it.
- [Tracing and usage](https://gateway.qucelerate.com/architecture/data-and-retention): route, usage, cost and timing for every request; content, encrypted, only when you turn it on; reports, exports and retention.
- [Batches](https://gateway.qucelerate.com/architecture/providers): JSONL batches on each provider's batch API where there is one, with the same budgets.
- [MCP gateway](https://gateway.qucelerate.com/quickstarts/mcp): agents reach approved tools of your MCP servers with a gateway key; per-tool access, limits and prices.
- [Images, speech and realtime voice](https://gateway.qucelerate.com/quickstarts/): image generation, text to speech, transcription and realtime sessions under the same keys and budgets.
- [Security](https://gateway.qucelerate.com/architecture/security): encrypted provider keys, keyless cloud identities, tenant isolation, OIDC or local sign-in, roles and an audit log.
- [Automation](https://gateway.qucelerate.com/architecture/security): agent tokens, the `gwctl` CLI and MCP tools for the admin API, under the same permissions and audit log as people.
- [One release for everything](https://gateway.qucelerate.com/troubleshooting/releases): one tag `vYYYY.M.PATCH` publishes the container images and Helm chart (signed with cosign), the documentation and all five clients at one version; changes that need you to act are under *Breaking* in [CHANGELOG.md](CHANGELOG.md).

## Running it in production

The gateway is one Rust binary (API and worker profiles) with PostgreSQL as
the system of record. [Deployment](https://gateway.qucelerate.com/operations/)
covers the Helm chart, separate API and worker processes, TLS and HTTP/3, OIDC
sign-in, and scaling. Client libraries are experimental: their APIs may still
change, and each is checked against one conformance suite.

Telemetry is off by default. If you turn it on (`GATEWAY_TELEMETRY=true`),
the worker sends one anonymous report a day; the
[Telemetry](https://gateway.qucelerate.com/operations/telemetry) page lists
every field. If your organization runs the gateway, please add it to
[ADOPTERS.md](ADOPTERS.md).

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
