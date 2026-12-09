# MCP servers

The gateway fronts your organization's [MCP](https://modelcontextprotocol.io) servers the way it fronts model providers. An agent connects to `/api/mcp/v1/<server>` with a gateway key and never holds the server's own credential. It sees and calls only the tools an administrator approved, and the gateway records every tool call. A server's policy can also say who may use it and which tools, limit how often each service account calls them, and put a price on a call that budgets pay.

The gateway speaks MCP's streamable HTTP transport (protocol `2025-06-18`, and the `2025-03-26` subset of it) to agents and to servers. Servers must speak streamable HTTP: stdio servers are not supported.

## Register a server

An administrator adds the server to a catalog release under `mcp_servers`, next to the providers and deployments:

```jsonc
{
  "release": { "version": "2026-12-04" },
  "providers": [ /* ... */ ],
  "deployments": [ /* ... */ ],
  "mcp_servers": [
    {
      "name": "github",
      "url": "https://mcp.example.com/github/mcp",
      "auth": "bearer",
      "credential": "mcp-github"
    },
    {
      "name": "tickets",
      "url": "https://tickets.example.com/mcp",
      "auth": "header",
      "header_name": "x-api-key",
      "credential": "mcp-tickets"
    }
  ]
}
```

- `name` is the server's name in URLs: lowercase letters, digits and hyphens, up to 63 characters, unique in the release.
- `url` is the server's streamable HTTP endpoint. It must be `https://` on a public address. For a server inside your network, the operator lists its origin in `GATEWAY_MCP_PRIVATE_ENDPOINTS`.
- `auth` is how the gateway authenticates to the server. `none` sends nothing. `bearer` sends `Authorization: Bearer <secret>`. `header` sends the secret in the header named by `header_name`.
- `credential` names the secret, for `bearer` and `header`. Set it like a provider's credential, with only an `api_key`:

```bash
curl -s -X PUT "$GATEWAY_BASE_URL/api/admin/v1/organizations/$ORG_ID/catalog/credentials/mcp-github" \
  -H "Authorization: Bearer $GATEWAY_AGENT_TOKEN" \
  -H "Idempotency-Key: $(uuidgen)" -H "If-Match: *" \
  -H "Content-Type: application/json" \
  -d "{\"api_key\": \"$GITHUB_MCP_TOKEN\"}"
```

The secret is sealed in the gateway's credential store and is only ever sent to that server.

The gateway checks each server's address against its egress rules when a release is created or activated. A release naming a server it may not reach is refused with `422 invalid_manifest`. It checks the address again on every connection, so a host name that later resolves to a private address is never followed.

## Discover and approve tools

Agents see no tools until an administrator approves them. Activate the release, then run discovery. The gateway connects to the server, calls `initialize` and every page of `tools/list`, and stores what it found as a new snapshot: each tool's name, description and a digest of its input schema.

```bash
curl -s -X POST "$GATEWAY_BASE_URL/api/admin/v1/organizations/$ORG_ID/catalog/mcp-servers/github/discover" \
  -H "Authorization: Bearer $GATEWAY_AGENT_TOKEN" -H "Idempotency-Key: $(uuidgen)"
```

Review the snapshot, then approve it by id:

```bash
curl -s -X POST "$GATEWAY_BASE_URL/api/admin/v1/organizations/$ORG_ID/catalog/mcp-servers/github/approve" \
  -H "Authorization: Bearer $GATEWAY_AGENT_TOKEN" -H "Idempotency-Key: $(uuidgen)" \
  -H "Content-Type: application/json" -d '{"snapshot_id": "<id from discovery>"}'
```

From then on agents can list and call the snapshot's tools.

Snapshots are never changed. Run discovery again whenever the server changes. `GET .../mcp-servers/github/tools` shows the latest snapshot, the approved one, and the drift between them: tools `added`, `removed`, and `changed` (a different input schema).

The gateway refuses a tool whose schema changed since approval until you approve a snapshot that has the new schema. It also refuses a tool that no approved snapshot lists. It notices a changed schema when discovery runs, and also when a server's own `tools/list` answer differs from the approved schema. An approval holds only for the URL it was discovered at: a release that moves the server to another URL needs a new discovery and approval.

Discovering and approving need `catalog_write`, and both are written to the admin audit log. Reading needs `catalog_read`.

## Set a server's policy

Without a policy a server is open to every `mcp` key of the organization, with no limits and no price. A policy, one per server, changes that:

```bash
curl -s -X PUT "$GATEWAY_BASE_URL/api/admin/v1/organizations/$ORG_ID/catalog/mcp-servers/github/policy" \
  -H "Authorization: Bearer $GATEWAY_AGENT_TOKEN" \
  -H "Idempotency-Key: $(uuidgen)" -H "If-Match: *" \
  -H "Content-Type: application/json" -d '{
    "access": {
      "service_account_ids": ["<service account id>"],
      "team_ids": ["<team id>"],
      "tools": ["search_issues", "get_issue"]
    },
    "limits": {
      "default": {"calls_per_minute": 120},
      "tools": {"search_issues": {"calls_per_minute": 30, "max_concurrent": 2}}
    },
    "prices": {"currency": "USD", "tools": {"search_issues": 1000000}}
  }'
```

- **`access`** names the service accounts, and the teams whose service accounts, may use the server. Once it is set, everyone else is refused from `initialize` on with `403 mcp_server_not_permitted`, even in a session they opened before. `tools` lists the tools they may see and call; leave it out (or `null`) for every approved tool. A listed tool must still be approved. Leave `access` out to keep the server open to every `mcp` key.
- **`limits`** bound each service account's calls of each tool: `calls_per_minute` in any 60 seconds, and `max_concurrent` in flight at once. `default` applies to every tool without limits of its own; a tool's own limits replace the default for it. They come on top of the organization's rate limits, which count each tool call as one request.
- **`prices`** set what one call of a tool costs, in money units of `currency` (10⁻⁶ of the currency's smallest unit, as every price and budget: `1000000` is one US cent). A tool not listed costs nothing.

The policy takes effect on the next call each gateway process admits. `GET .../policy` shows it with its `ETag`; a server that never had one is shown open at version 0, with no `ETag`, and `If-Match: "v0"` sets a first policy only if nobody set one meanwhile. `PUT` answers `201` when it puts a policy in force where none was, and `200` when it replaces one. `DELETE .../policy` (with `If-Match`) removes it: the policy is kept, marked deleted, and the server is open again; `GET` then shows it open at the version the removal left, with no `updated_at`, and the next `PUT` names that version. If a stored policy's limits or prices no longer read (edited by hand in the database), every call of the server is refused with `policy_unreadable` until an administrator sets the policy again, rather than admitted unlimited or free. Setting and removing need `catalog_write` and are written to the admin audit log as `mcp_server.policy_set` and `mcp_server.policy_deleted`. The console's **MCP servers** page shows and edits the same policy.

### How a call is charged

Every call the gateway admits is reserved and settled like an inference request, under deployment `mcp:<server>` and model `<tool>`:

1. Before the call is sent, its price is reserved against every budget that covers the key: the organization's, the team's, the service account's and the key's, and the end user's allowance and credits. The organization's rate and concurrency limits and the end user's plan count it as one request. If no budget can pay the price, the call is refused (`budget_exceeded`) and never sent. An unpriced call holds nothing and needs no budget.
2. Once the call has been sent to the server, it is settled at its price, whatever came back: a result, a tool error, a server failure, a timeout or the client leaving. The server may have done the work in each case, so the gateway charges for it. The one exception is a server that answers `404` because it no longer knows the session: it refused the call without running it, so the call costs nothing.
3. A call the gateway never sent (refused by the policy or a limit, over budget, or the server unreachable) costs nothing. Its reservation is released at once; if the gateway cannot release it (the client left while it was being reserved, the release failed, or the process stopped), the worker releases it within a minute. The call's record says durably that it was not sent, so this holds even if the reservation expired first: the worker then releases its hold and resolves its reconciliation item.

A call's record shows its outcome as soon as the answer is on its way back, so a call sent right after it is not counted as still in flight. Its charge is recorded once the reservation is settled, a moment later.

Calls show in usage reports and exports like inference requests, with one `calls` counted and the price as their amount, and each has a trace. Where the organization's trace policy ([data and retention](/architecture/data-and-retention.md)) keeps content for the key's service account or team, the trace keeps the call's tool name and arguments and the server's result or error, bounded as all trace content is. Where it does not, nothing more is stored. The console's **MCP calls** page lists recorded calls by server, tool, outcome and service account (`GET .../catalog/mcp-calls`).

## Connect an agent

Create an API key with the `mcp` scope for a service account. A key with only `mcp` reaches the MCP gateway and nothing else; a key without `mcp` is refused there with `403 insufficient_scope`.

With Claude Code:

```bash
claude mcp add --transport http github "$GATEWAY_BASE_URL/api/mcp/v1/github" \
  --header "Authorization: Bearer $GATEWAY_MCP_KEY"
```

With the MCP TypeScript SDK:

```ts
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StreamableHTTPClientTransport } from '@modelcontextprotocol/sdk/client/streamableHttp.js';

const transport = new StreamableHTTPClientTransport(
  new URL(`${process.env.GATEWAY_BASE_URL}/api/mcp/v1/github`),
  { requestInit: { headers: { Authorization: `Bearer ${process.env.GATEWAY_MCP_KEY}` } } },
);
const client = new Client({ name: 'my-agent', version: '1.0.0' });
await client.connect(transport);

const { tools } = await client.listTools();
console.log(tools.map(tool => tool.name));
const result = await client.callTool({ name: 'search_issues', arguments: { query: 'is:open' } });
console.log(result.content);
await transport.terminateSession();
```

To record which of your app's users a call was for, send `Gateway-End-User` as on inference requests.

## What the gateway does in between

- **Sessions.** `initialize` returns the gateway's own `Mcp-Session-Id`. The gateway maps it to the server's session and binds it to the key that opened it. Another key's session id is refused with `404 mcp_session_not_found`. A session ends after it sits idle for `GATEWAY_MCP_SESSION_IDLE_SECONDS` (30 minutes by default), on `DELETE`, or when the server ends its own. The client then sends `initialize` again, as MCP SDKs do.
- **One message per request.** Each POST carries one JSON-RPC message. A batch is refused with a JSON-RPC error. The gateway answers `GET` with `405` because it opens no stream outside a response, which MCP clients accept.
- **Refusals.** A `tools/call` the gateway refuses gets a JSON-RPC error and is never sent to the server:

  | Code | `data.reason` | Why |
  | --- | --- | --- |
  | `-32602` | `tool_not_approved`, `tool_schema_changed` | The tool is not approved, or its schema changed since. |
  | `-32602` | `tool_not_permitted` | The server's policy does not let this service account use the tool. |
  | `-32053` | `rate_limited`, `concurrency_limited` | Over the tool's limits in the server's policy, or the organization's or end user's rate limits. `data.retry_after_seconds` says when to try again. |
  | `-32054` | `budget_exceeded` | No budget covering the key can pay the call's price. |
  | `-32054` | `end_user_not_registered` | The end user has no plan, and the service account no default. |
  | `-32054` | `end_user_revoked` | The app revoked this end-user ID; new calls are not admitted. |
  | `-32054` | `policy_unreadable` | The server's stored policy no longer reads; an administrator must set it again. |

- **Tools only.** Resources, prompts and completions have no approval of their own yet, so the gateway passes none of them on: `initialize` offers only the server's `tools` (and `logging`), and a request such as `resources/list` or `prompts/get` gets a JSON-RPC error (code `-32601`, `data.reason` `method_not_served`). A method sent as a notification (without an `id`) is refused the same way unless it is one of MCP's own `notifications/*`, since a notification's answer is never seen.
- **End users.** A service account whose end user setting is required must name the end user (`Gateway-End-User`) on MCP requests too, or gets `400 end_user_required`.
- **Pass-through.** Responses stream through as JSON or as events. Requests the server sends while answering (a `ping`, a sampling or elicitation request) pass to the client, and the client's answers pass back.
- **Bounds.** Request bodies, each message and each whole response are bounded, and every request has a deadline (`GATEWAY_MCP_*`). A call that runs past them gets a JSON-RPC error: `-32051` for the timeout, `-32052` for a response too large, `-32050` when the server fails or sends an event the gateway cannot read (which it never passes on unfiltered).
- **Records.** Every `tools/call` is recorded with its organization, service account, key, end user, server, tool, request id, start time, latency, outcome (`ok`, `tool_error`, `refused`, `upstream_failure` or `timeout`), error code, trace and charge. A call is recorded in flight when it is admitted, which is what `max_concurrent` counts, and finished when it ends; the worker finishes one a stopped process left in flight past the call timeout and a minute as `upstream_failure` with `abandoned` (overwritten with the real outcome if the call does end), and marks sessions idle past `GATEWAY_MCP_SESSION_IDLE_SECONDS` expired. Every time the limits and the worker compare is the database's clock, so replicas' clocks do not matter. Arguments and results are never in the record; they are only in the trace, where the trace policy keeps content. Records are kept as long as the organization's usage retention period and deleted with the usage they go with, counted in the retention policy's `purged` totals (`mcp_tool_calls`, `mcp_sessions`) and audited as `retention.usage_purged`. Calls are also counted in `gateway_mcp_tool_calls_total` and timed in `gateway_mcp_tool_call_duration_seconds`.

Errors before a session exists are problem documents, such as this one for a server name the catalog does not have:

```json
{
  "type": "https://gateway.invalid/problems/mcp_server_not_found",
  "code": "mcp_server_not_found",
  "title": "Not Found",
  "status": 404,
  "detail": "the organization's catalog has no MCP server of this name",
  "instance": "/api/mcp/v1/githb",
  "request_id": "6a0c1f3e-2b7d-4c55-9f1e-0d3b8a1c2e4f"
}
```

The [error reference](/support/errors.md) lists each `mcp_*` code with its causes.
