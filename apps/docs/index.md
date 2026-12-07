---
title: AI Gateway documentation
titleTemplate: QuCelerate AI Gateway
description: Install, call, operate and understand QuCelerate AI Gateway, the self-hosted, open-source LLM gateway that holds every request to a budget before it reaches the provider.
---

# AI Gateway documentation

QuCelerate AI Gateway is a self-hosted, open-source (MIT) LLM gateway written in Rust. Your apps call one API; the gateway authenticates each request, holds its largest possible cost against budgets and rate limits before calling OpenAI, Anthropic, AWS Bedrock, Azure, Google Gemini or your own model servers, and records what happened. For what it does and why, see the [product page](https://qucelerate.com/ai-gateway/); these pages are how to install, call, run and understand it.

## Quickstart

On a machine with Docker (Compose 2.24 or later), git, openssl and curl:

```bash
git clone https://github.com/qucelerate/ai-gateway.git && cd ai-gateway
scripts/quickstart.sh
```

The script writes `.env` with fresh secrets, starts the signed release images with PostgreSQL, and prints a one-time setup link. Open it to create the first organization and its owner, then, in the console at `http://localhost:8080`, connect a provider, add an organization budget, and create a service account and an API key. Try a model in the console's Playground, or call it:

```bash
curl http://localhost:8080/api/inference/v1/chat/completions \
  -H "Authorization: Bearer $GATEWAY_API_KEY" \
  -H "Idempotency-Key: $(openssl rand -hex 16)" \
  -H "Content-Type: application/json" \
  -d '{"model": "<your alias>", "messages": [{"role": "user", "content": "Hello"}]}'
```

The [installation runbook](/install/agents.md) covers every step with the output to expect, building the images yourself, Helm on Kubernetes and `gateway doctor`.

## What it is, and what it is not

- **It is a control point.** Every request is authenticated, admitted against budgets and rate limits, routed through the active catalog release, and settled. Accounting is exact within the gateway: integer money units, recorded in PostgreSQL transactions.
- **A budget is not a ceiling on a provider's invoice.** If a provider times out after it has accepted a request, the gateway keeps the full reservation and records an item to reconcile, but the provider may still bill the request. Calls made outside the gateway are not counted at all. Set spending limits with each provider as well. [Budgets and their limits](/operations/budgets.md) lists every case.
- **It runs where you run it.** There is no hosted service and no commercial offering. The source, releases and issue tracker are in the `qucelerate/ai-gateway` repository on GitHub (the icon at the top of every page). See [getting help](/support/index.md).

## Choose a path

- **Installing:** the [installation runbook](/install/agents.md), written for people and AI coding agents alike.
- **Understanding the design:** the [architecture section](/architecture/index.md), from the [request lifecycle](/architecture/request-lifecycle.md) to [accounting](/architecture/accounting.md) and [scaling](/architecture/scaling.md).
- **Calling the API:** the [quickstarts](/quickstarts/index.md), the [HTTP reference](/reference/index.md) and the [client libraries](/clients/index.md).
- **Operating it:** [deployment](/operations/index.md), [reliability signals](/operations/signals.md) and [security](/security/index.md).
- **Something is wrong:** the [troubleshooting guide](/support/troubleshooting.md) and the [error-code reference](/support/errors.md).

::: tip For AI agents
This site publishes `/llms.txt`, an index of every page, and `/llms-full.txt`, all pages in one Markdown file. Every page is also available as Markdown at its own path with `.md` added, such as `/install/agents.md`. Start with the [installation runbook](/install/agents.md).
:::
