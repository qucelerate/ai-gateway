# MCP servers

The gateway fronts your organization's [MCP](https://modelcontextprotocol.io) servers the way it fronts model providers. An agent connects to `/api/mcp/v1/<server>` with a gateway key and never holds the server's own credential. It sees and calls only the tools an administrator approved, and the gateway records every tool call.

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
- **Refusals.** A `tools/call` for a tool that is not approved, or whose schema changed, gets a JSON-RPC error (code `-32602`, `data.reason` `tool_not_approved` or `tool_schema_changed`) and is never sent to the server.
- **Tools only.** Resources, prompts and completions have no approval of their own yet, so the gateway passes none of them on: `initialize` offers only the server's `tools` (and `logging`), and a request such as `resources/list` or `prompts/get` gets a JSON-RPC error (code `-32601`, `data.reason` `method_not_served`). A method sent as a notification (without an `id`) is refused the same way unless it is one of MCP's own `notifications/*`, since a notification's answer is never seen.
- **End users.** A service account whose end user setting is required must name the end user (`Gateway-End-User`) on MCP requests too, or gets `400 end_user_required`.
- **Pass-through.** Responses stream through as JSON or as events. Requests the server sends while answering (a `ping`, a sampling or elicitation request) pass to the client, and the client's answers pass back.
- **Bounds.** Request bodies, each message and each whole response are bounded, and every request has a deadline (`GATEWAY_MCP_*`). A call that runs past them gets a JSON-RPC error: `-32051` for the timeout, `-32052` for a response too large, `-32050` when the server fails or sends an event the gateway cannot read (which it never passes on unfiltered).
- **Records.** Every `tools/call` is recorded with its organization, service account, key, end user, server, tool, request id, start time, latency, outcome (`ok`, `tool_error`, `refused`, `upstream_failure` or `timeout`) and error code. Arguments and results are never recorded. Calls are also counted in `gateway_mcp_tool_calls_total` and timed in `gateway_mcp_tool_call_duration_seconds`.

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
