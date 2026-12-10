# Metrics

Every gateway process can serve Prometheus metrics: request rates and outcomes, provider health, accounting, background work and the response cache. This page lists every metric, what its labels mean, and alerts worth starting from.

## Turning metrics on

Set `GATEWAY_METRICS_ADDR` (for example `127.0.0.1:9464`) on every process that runs the gateway: `all-in-one`, `api`, `data-plane` and `worker`. Each process then serves `GET /metrics` in the Prometheus text format on that address, apart from the API listener. Without the setting, no metrics listener is opened. The address must not share `BIND_ADDR`'s port when either is unspecified (`[::]` covers `0.0.0.0`), nor equal it, and a bind failure stops startup.

The metrics listener has no authentication. Bind it to loopback or a private interface that only your scraper can reach, and never expose it publicly.

```yaml
# Prometheus scrape configuration for one gateway process.
scrape_configs:
  - job_name: ai-gateway
    static_configs:
      - targets: ["127.0.0.1:9464"]
```

In Kubernetes, scrape each pod: every process reports only its own traffic.

## What metrics never contain

Label values come from fixed sets (route templates, operations, provider families, outcomes, problem codes, status classes) with one exception, below. No metric carries an organization, team, service account, key, end user or deployment id, a model name, a URL, a prompt, an answer or a provider's message.

The exception is the MCP gateway's two families, `gateway_mcp_tool_calls_total` and `gateway_mcp_tool_call_duration_seconds`: their `server` label is the name an organization gave a registered MCP server, and `tool` is the name of an approved tool (any other tool is `other`). Those names can say something about a tenant, and each new server or approved tool adds series. Restrict who can scrape and read these metrics accordingly, or drop the two families at the scraper (`metric_relabel_configs` with `action: drop`) if that matters to you. Every other family reveals nothing about any tenant, and its series stay bounded however many tenants you serve.

Counters reset when a process restarts, so read them with `rate()` and `increase()`. Aggregate across processes with `sum by (...)`.

## Requests and providers

| Metric | Type | Labels | Process |
| --- | --- | --- | --- |
| `gateway_build_info` | gauge | `version`; always 1 | all |
| `gateway_process_start_time_seconds` | gauge | | all |
| `gateway_http_requests_total` | counter | `route` (template), `method`, `status` (class) | api, data plane |
| `gateway_http_requests_by_version_total` | counter | `version` (`HTTP/1.1`, `HTTP/2`, `HTTP/3`, `HTTP/1.0`) | api, data plane |
| `gateway_http_request_duration_seconds` | histogram | `route`; time to the response head (for streams, see the provider call duration) | api, data plane |
| `gateway_inference_requests_total` | counter | `operation`, `outcome` (`ok` or the problem code; a started stream when it ends: `ok`, its error code, `incomplete`, `abandoned`) | api, data plane |
| `gateway_provider_calls_total` | counter | `provider_family`, `operation`, `outcome` | api, data plane |
| `gateway_provider_call_duration_seconds` | histogram | `provider_family`, `operation`; streams until their end | api, data plane |
| `gateway_provider_retries_total` | counter | `provider_family`, `operation`, `reason` (`not_sent`, `rate_limited`) | api, data plane |
| `gateway_provider_circuit_transitions_total` | counter | `transition` (`opened`, `closed`, `reopened`) | api, data plane |
| `gateway_route_selections_total` | counter | `provider_family`, `outcome` (`picked`, `skipped_circuit_open`, `skipped_rate_limited`, `skipped_unavailable`, `picked_unhealthy` for routes of more than one deployment; `skipped_policy` and `skipped_restricted` for routes of any size) | api, data plane |
| `gateway_route_failovers_total` | counter | `provider_family` (of the deployment that failed), `reason` (`not_sent`, `rate_limited`, `circuit_open`, `refused`) | api, data plane |
| `gateway_mcp_tool_calls_total` | counter | `server`, `tool` (`other` when not approved), `outcome` (`ok`, `tool_error`, `refused`, `upstream_failure`, `timeout`) | api, data plane |
| `gateway_mcp_tool_call_duration_seconds` | histogram | `server`, `tool`; until the server's response or the refusal | api, data plane |

Provider call outcomes are `ok`, an error category (`rate_limited`, `unavailable`, `timeout`, `provider`, `protocol`, `authentication`, `authorization`, `invalid_request`, `unsupported_feature`, `cancelled`, `internal`), `incomplete` (a stream ended without completing) or `abandoned` (the client left mid-stream). The inference outcomes `rate_limit_exceeded`, `concurrency_limit_exceeded` and `quota_exceeded` are the gateway's own limits. `provider_*` outcomes come from the provider, and `provider_circuit_open` means the gateway refused to call a failing deployment.

## Response cache

These count the [response cache](/architecture/caching.md) for aliases that have it turned on. Aliases without it record nothing here.

| Metric | Type | Labels | Process |
| --- | --- | --- | --- |
| `gateway_cache_lookups_total` | counter | `result`: `exact` or `semantic` (a hit) or `miss`, one per request looked up; and `error`, counted besides, for each read of the cache that failed (the policy, an exact lookup, the semantic candidates or an entry). A failed read is not a lost hit by itself: a failed exact lookup can still end in a semantic hit, and an unreadable entry in a miss. When the policy itself cannot be read, the request records only `error` and is not cached | api, data plane |
| `gateway_cache_lookup_duration_seconds` | histogram | `kind`: `exact`, or `semantic` (including the embedding call) | api, data plane |
| `gateway_cache_writes_total` | counter | `outcome`: `stored`, `skipped` (not kept: unfinished, too large, or the cache was turned off), `dropped` (too many writes in flight) or `failed` | api, data plane |

The hit rate is `sum(rate(gateway_cache_lookups_total{result=~"exact|semantic"}[1h])) / sum(rate(gateway_cache_lookups_total{result!="error"}[1h]))`. Semantic hits are cheaper than a provider call only while the embedding is: compare their mean durations over the same window: `sum(rate(gateway_cache_lookup_duration_seconds_sum{kind="semantic"}[1h])) / sum(rate(gateway_cache_lookup_duration_seconds_count{kind="semantic"}[1h]))` against `sum(rate(gateway_provider_call_duration_seconds_sum{operation="chat"}[1h])) / sum(rate(gateway_provider_call_duration_seconds_count{operation="chat"}[1h]))` (or `histogram_quantile(0.95, sum by (le) (rate(..._bucket[1h])))` for a percentile). A rising share of `dropped` writes means answers arrive faster than the cache can store them; nothing is lost but the chance of a later hit.

## Accounting, budgets and limits

| Metric | Type | Labels | Process |
| --- | --- | --- | --- |
| `gateway_settlements_total` | counter | `outcome` (`settled`, `unknown`, `refused`, `bound_breach`, `input_count_drift`) | api, data plane |
| `gateway_settlement_retries_total` | counter | `outcome` (`scheduled`, `succeeded`, `abandoned`, `not_scheduled`) | api, data plane |
| `gateway_settlement_retries_pending` | gauge | | api, data plane |
| `gateway_accounting_reservations_recovered_total` | counter | | worker |
| `gateway_accounting_reservations_overdue` | gauge | | worker |
| `gateway_reconciliation_items_open` | gauge | | worker |
| `gateway_budget_leases_total` | counter | `event` (`taken`, `returned`), `reason` (`idle`, `drained`, `shutdown`, `expired`, `limit`, `operator`), with budget leases on | api, data plane, worker |
| `gateway_budget_lease_minor_total` | counter | `kind` (`leased`, `used`): minor units leased, and used when leases were returned | api, data plane, worker |
| `gateway_budget_lease_reservations_total` | counter | `path`: `lease` (held in memory under a lease) or `bucket` (the budget's row locked, as without leases) | api, data plane |
| `gateway_rate_limit_leases_total` | counter | `event` (`taken`, `returned`), `reason` (`ended`, `shutdown`; `expired` in the worker), with rate-limit leases on | api, data plane, worker |
| `gateway_rate_limit_lease_admissions_total` | counter | `kind` (`leased`, `used`) | api, data plane, worker |
| `gateway_rate_limit_admissions_total` | counter | `path` (`lease`, `policy`), with rate-limit leases on | api, data plane |

## Catalog and models

| Metric | Type | Labels | Process |
| --- | --- | --- | --- |
| `gateway_model_evidence_total` | counter | `outcome` (`written`, `failed`, `dropped`) | api, data plane |
| `gateway_model_probes_total` | counter | `outcome` (`verified`, `refused`, `inconclusive`, `failed`) | worker |
| `gateway_model_discovery_jobs_total` | counter | `outcome` (`succeeded`, `failed`) | worker |
| `gateway_model_agreements_total` | counter | `outcome` (`accepted`, `already_accepted`, `unconfirmed`, `failed`) | api |
| `gateway_model_agreement_checks_total` | counter | `status` (`pending`, `available`, `verified`, `refused`, `failed`, `error`) | worker |
| `gateway_model_card_match_syncs_total` | counter | `outcome` (`ok`, `error`) | api |
| `gateway_price_source_fetches_total` | counter | `outcome` (`changed`, `unchanged`, `failed`) | worker |
| `gateway_price_sources_failing` | gauge | | worker |
| `gateway_catalog_prices_adopted_total` | counter | | worker |

## Configuration and processes

| Metric | Type | Labels | Process |
| --- | --- | --- | --- |
| `gateway_config_applied_sequence` | gauge | | api, data plane |
| `gateway_config_age_seconds` | gauge | seconds since the process last read the configuration feed | api, data plane |
| `gateway_config_reloads_total` | counter | `reason` (`start`, `entry_lost`) | api, data plane |
| `gateway_db_pool_connections` | gauge | `pool` (`api`, `worker`), `state` (`idle`, `in_use`, `max`) | all |
| `gateway_worker_task_runs_total` | counter | `task`, `outcome` (`ok`, `error`) | worker |
| `gateway_credential_secrets_resealed_total` | counter | `kind` (`provider_credential`, `webhook_secret`) | worker |
| `gateway_credential_secrets_pending_reseal` | gauge | | worker |

## Events, traces and exports

| Metric | Type | Labels | Process |
| --- | --- | --- | --- |
| `gateway_outbox_events_total` | counter | `outcome` (`dispatched`, `failed`) | worker |
| `gateway_outbox_pending_events` | gauge | | worker |
| `gateway_outbox_oldest_pending_age_seconds` | gauge | 0 when none | worker |
| `gateway_webhook_delivery_attempts_total` | counter | `outcome` (`delivered`, `failed`, `parked`) | worker |
| `gateway_webhook_deliveries_pending` | gauge | | worker |
| `gateway_trace_content_total` | counter | `state` (`stored`, `off`, `unavailable`, `failed`, `dropped`) | api, data plane |
| `gateway_usage_export_objects_total` | counter | `outcome` (`written`, `failed`) | worker |
| `gateway_usage_export_records_total` | counter | | worker |
| `gateway_usage_export_records_queued` | gauge | | worker |
| `gateway_usage_exports_failing` | gauge | exports whose writes have failed for an hour | worker |
| `gateway_retention_swept_rows_total` | counter | `table` | worker |

The worker samples its gauges every minute, across all organizations.

## Analytics sink

Only with the optional ClickHouse analytics sink configured.

| Metric | Type | Labels | Process |
| --- | --- | --- | --- |
| `gateway_analytics_sink_rows_total` | counter | `kind` (`written`, `deleted`, `backfilled`) | worker |
| `gateway_analytics_sink_errors_total` | counter | `stage` (`write`, `backfill`, `schema`, `check`) | worker |
| `gateway_analytics_sink_queue_entries` | gauge | entries waiting; a request queued twice counts twice until written | worker |
| `gateway_analytics_sink_lag_seconds` | gauge | age of the oldest queue entry; 0 when none | worker |
| `gateway_analytics_sink_phase` | gauge | `phase` (`off`, `starting`, `backfilling`, `live`): 1 for the current one | worker |
| `gateway_analytics_reads_total` | counter | `store` (`clickhouse`, `postgres`), `reason` (`ok`, `not_live`, `behind`, `other_store`, `error`) | api |

## Alerts to start from

Tune the thresholds to your traffic.

| Alert | Expression | What it means |
| --- | --- | --- |
| Gateway errors | `sum(rate(gateway_http_requests_total{status="5xx"}[5m])) / sum(rate(gateway_http_requests_total[5m])) > 0.02` for 10 minutes | The gateway itself is failing requests. |
| Provider failing | `sum by (provider_family) (rate(gateway_provider_calls_total{outcome=~"unavailable\|timeout\|provider\|protocol"}[5m])) / sum by (provider_family) (rate(gateway_provider_calls_total[5m])) > 0.1` | A provider is unhealthy. `authentication` or `authorization` outcomes mean its credentials are failing. |
| Database saturated | `gateway_db_pool_connections{state="in_use"} >= ignoring(state) gateway_db_pool_connections{state="max"}` for 5 minutes | Requests wait for database connections. |
| Settlements failing | `gateway_settlement_retries_pending > 0` for 15 minutes | Settlements are retrying on database errors. |
| Accounting recovery stalled | `gateway_accounting_reservations_overdue > 0` for 10 minutes | Expired reservations are not being released; check the worker is running. |
| Usage unreported | `sum(rate(gateway_settlements_total{outcome="unknown"}[1h])) / sum(rate(gateway_settlements_total[1h])) > 0.05` | Providers report no usage, so requests are charged at their reservation. |
| Events stuck | `gateway_outbox_oldest_pending_age_seconds > 600` | Webhooks and notifications are not going out. |
| Webhook endpoint parked | `increase(gateway_webhook_delivery_attempts_total{outcome="parked"}[1h]) > 0` | A customer endpoint failed for a day; redeliver once it is fixed. |
| Worker not running | `absent(gateway_worker_task_runs_total{task="backlog_sample"})` | No worker is sampling; background work has stopped. |
| Configuration stale | `gateway_config_age_seconds > 60` | The process cannot read the configuration feed and serves what it last loaded; `/readyz` already fails. |
| Usage export failing | `gateway_usage_exports_failing > 0` | An organization's export writes have failed for an hour. |
| Response cache failing | `sum(rate(gateway_cache_lookups_total{result="error"}[10m])) > 0` for 10 minutes | Reads of the cache are failing, so some requests that could have been answered from it go to the provider (all of them, if the policy cannot be read); check the database. |

See [Reliability signals](/operations/signals.md) for what clients can observe of the same failures.
