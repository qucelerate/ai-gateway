---
description: "Response caching of chat: exact and semantic matches per alias, scoped within an organization, charged nothing but still budgeted and rate-limited, encrypted, and ended rather than deleted."
---

# Response caching

The gateway can answer a repeated chat request from an earlier answer instead of calling a provider. Caching is off until an owner or admin turns it on for the organization and lists the [aliases](catalog.md) it covers, in the admin console (*Policies → Caching*) or through the admin API (`/api/admin/v1/organizations/{org}/cache-policy`, permission `tracing_write`, audited as `cache_policy.set`). A cache holds answers, which are content, so it takes the same permission as [tracing](data-and-retention.md).

## What is cached

Only chat (`/chat/completions` and its stream) on a listed alias. A request is left to its provider, neither answered from the cache nor stored in it, when:

- a message carries an image or audio, or is a tool call or a tool result (tool *definitions* are fine);
- its `temperature` is not `0` and the alias does not also cache sampled requests;
- it sends `Gateway-Cache: off`.

Only answers that finished with `stop` or `tool_calls`, and fit in 256 KiB, are stored. A cut-off, filtered or failed answer is never stored.

## Matching

Each alias matches in one of two modes:

| Mode | Answers a request when |
| --- | --- |
| `exact` | an earlier request was the same: every message, tool, parameter and output setting. |
| `semantic` | an exact match first; otherwise an earlier request was the same but for its last user message, and that message's embedding is at least `similarity_threshold` similar (cosine, 0.80 to 1.00, 0.95 by default). |

A semantic alias needs an `embedding_alias`: the alias whose `embeddings` route embeds the last user message. Each embedding is an ordinary embeddings request made with the caller's key: charged, budgeted and traced like any other. The gateway compares it with at most the 256 newest candidates that share the rest of the request, and answers from the most similar one at or above the threshold.

Every key includes the [catalog release](catalog.md) that served the answer, so a new release never answers from the old one's entries.

Pick the threshold for the cost of a wrong answer: at 0.95 a semantic match is close to a rephrasing; lower values answer more requests from the cache and answer more of them wrongly. Measure on your own traffic before lowering it.

## Scope

Answers are never shared between organizations. Within one, each alias chooses who shares them:

| `scope` | Shared by |
| --- | --- |
| `organization` | every key in the organization |
| `service_account` | the keys of one service account |
| `end_user` | one [end user](budgets-and-rate-limits.md) (`Gateway-End-User`) of one service account; requests naming no end user share their service account's |

## Charging, limits and traces

A hit is admitted as the request would be: it needs the `chat` scope, a [budget](budgets-and-rate-limits.md) with room for the request's largest possible cost, and room under every rate limit, and it is refused with the same `429` when there is none. It then settles at zero: no provider is called and nothing is charged. The usage record and the trace mark it as a cache hit, with the entry, the match, the similarity and the tokens the answer cost when it was first produced.

The response says so too:

- the `Gateway-Cache` response header is `hit` or `miss` on a cached alias;
- a hit's body carries `cache`: `{"match": "exact" | "semantic", "similarity": …, "entry_id": …, "original_usage": {…}}`, and its `usage` is zero; a stream's `response.completed` event carries the same `cache`.

A streamed hit replays the stored answer as the usual events. A streamed miss is stored once it completes.

## Expiry and invalidation

Each alias sets `ttl_seconds` (60 seconds to 30 days, one day by default); an entry answers until then. Entries end, and are never deleted:

- at expiry, swept within a minute;
- when the cache is turned off, or an alias removed, in the same commit as the policy change, so no process serves another hit from them;
- on *Invalidate* (`POST .../cache-invalidations`, for the organization or one alias, audited as `cache.invalidate`);
- on *Mark wrong* (`DELETE .../cache-entries/{entry}`, audited as `cache_entry.delete`).

An ended entry keeps its row, with when and why it ended, so usage and traces that point at it stay explained; its sealed answer and key are cleared then.

## Storage

Each entry's answer is sealed with AES-256-GCM under a key of its own, and that key is sealed by the gateway's credential keyring, as [trace content](data-and-retention.md) is. Keys are HMACs, so the store holds no request text; a semantic entry also holds its last user message's embedding. The console and admin API list entries with their alias, scope, size, hits and expiry, never their content; the request that produced an answer is found in *Traces* by its request ID.

## Metrics

With metrics turned on (`GATEWAY_METRICS_ADDR`), each process counts its lookups and writes for cached aliases; aliases without the cache record nothing.

| Metric | Labels |
| --- | --- |
| `gateway_cache_lookups_total` | `result`: `exact` or `semantic` (a hit), `miss`, or `error` (the cache could not be read, so the request went to the provider) |
| `gateway_cache_lookup_duration_seconds` | `kind`: `exact`, or `semantic` (including the embedding call) |
| `gateway_cache_writes_total` | `outcome`: `stored`, `skipped` (not kept: unfinished, too large, or the cache was turned off), `dropped` (too many writes in flight) or `failed` |

Like every gateway metric, they carry no organization, alias or end user. Per-organization and per-alias hits are in the console's *Caching* page and in usage. See [Metrics](/operations/metrics.md) for the hit rate, an alert, and every other metric.
