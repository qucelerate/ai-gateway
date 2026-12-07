import React, { useEffect, useMemo, useState } from 'react';
import { api, type McpCall, type McpCallFilters, type McpCallOutcome, type McpServer, type ServiceAccount, type Team } from './api';
import { DataTable, type Column } from './data-table';
import { formatMoney } from './money';
import { ReportError, type SignIn } from './screen-feedback';
import { traceHref } from './traces-screen';
import { everyPage, useCollection } from './use-collection';
import { AppLink, Badge, Button, EmptyState, FormField, LoadMore, Message, Select, TextInput, formatDate, uuidHint } from './ui';

// MCP tool calls (D-044): every call an agent made through the gateway's MCP
// endpoint, newest first, filtered on the server by the fields above the table.

export const mcpOutcomes: McpCallOutcome[] = ['ok', 'tool_error', 'refused', 'upstream_failure', 'timeout', 'in_flight'];
const outcomeLabels: Record<McpCallOutcome, string> = {
  ok: 'OK', tool_error: 'Tool error', refused: 'Refused', upstream_failure: 'Server failed', timeout: 'Timed out', in_flight: 'In flight',
};
const outcomeKinds: Record<McpCallOutcome, 'success' | 'danger' | 'warning' | 'neutral'> = {
  ok: 'success', tool_error: 'warning', refused: 'danger', upstream_failure: 'danger', timeout: 'danger', in_flight: 'neutral',
};

/** Names of the organization's service accounts and teams, by id, for
 * labelling ids; empty when they cannot be read. */
export type Directory = { serviceAccounts: ServiceAccount[]; teams: Team[] };

export function useDirectory(organizationId: string): Directory {
  const [directory, setDirectory] = useState<Directory>({ serviceAccounts: [], teams: [] });
  useEffect(() => {
    let current = true;
    void Promise.all([
      everyPage(params => api.listServiceAccounts(organizationId, params)).then(page => page.items).catch(() => [] as ServiceAccount[]),
      everyPage(params => api.listTeams(organizationId, params)).then(page => page.items).catch(() => [] as Team[]),
    ]).then(([serviceAccounts, teams]) => { if (current) setDirectory({ serviceAccounts, teams }); });
    return () => { current = false; };
  }, [organizationId]);
  return directory;
}

/** A service account's name, else a short form of its id. */
export function accountName(directory: Directory, id: string): string {
  return directory.serviceAccounts.find(account => account.id === id)?.name ?? uuidHint(id) ?? id;
}

const filterKeys = { server: 'mcp.server', tool: 'mcp.tool', outcome: 'mcp.outcome', service_account_id: 'mcp.service_account' } as const;
type FilterName = keyof typeof filterKeys;

/** The filters in the address (`mcp.server`, `mcp.tool`, `mcp.outcome`,
 * `mcp.service_account`). */
export function readCallFilters(search: string): McpCallFilters {
  const params = new URLSearchParams(search);
  const filters: McpCallFilters = {};
  for (const [name, key] of Object.entries(filterKeys) as [FilterName, string][]) {
    const value = params.get(key)?.trim();
    if (!value) continue;
    if (name === 'outcome') {
      if ((mcpOutcomes as string[]).includes(value)) filters.outcome = value as McpCallOutcome;
    } else {
      filters[name] = value;
    }
  }
  return filters;
}

function writeCallFilters(filters: McpCallFilters) {
  const params = new URLSearchParams(location.search);
  for (const [name, key] of Object.entries(filterKeys) as [FilterName, string][]) {
    const value = filters[name];
    if (value) params.set(key, value); else params.delete(key);
  }
  const search = params.toString();
  history.replaceState(history.state, '', `${location.pathname}${search ? `?${search}` : ''}${location.hash}`);
}

function useCallFilters(): [McpCallFilters, (next: McpCallFilters) => void] {
  const [filters, setFilters] = useState(() => readCallFilters(location.search));
  useEffect(() => {
    const reread = () => setFilters(readCallFilters(location.search));
    addEventListener('popstate', reread);
    return () => removeEventListener('popstate', reread);
  }, []);
  return [filters, next => { writeCallFilters(next); setFilters(next); }];
}

const uuidPattern = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

function callColumns(directory: Directory): Column<McpCall>[] {
  return [
    { id: 'started', label: 'Started', value: call => call.started_at, title: call => call.started_at, render: call => formatDate(call.started_at) },
    { id: 'server', label: 'Server', primary: true, value: call => call.server },
    { id: 'tool', label: 'Tool', value: call => call.tool },
    {
      id: 'outcome',
      label: 'Outcome',
      value: call => call.outcome,
      render: call => <Badge kind={outcomeKinds[call.outcome] ?? 'neutral'}>{outcomeLabels[call.outcome] ?? call.outcome}</Badge>,
    },
    { id: 'error_code', label: 'Error', value: call => call.error_code ?? null, render: call => (call.error_code ? <code>{call.error_code}</code> : '—') },
    { id: 'service_account', label: 'Service account', value: call => call.service_account_id, title: call => call.service_account_id, render: call => accountName(directory, call.service_account_id) },
    { id: 'latency', label: 'Latency', value: call => call.latency_ms ?? null, render: call => (call.latency_ms === undefined ? '—' : `${call.latency_ms.toLocaleString()} ms`) },
    {
      id: 'amount',
      label: 'Cost',
      value: call => call.amount_minor ?? null,
      render: call => (call.amount_minor === undefined || !call.currency ? '—' : formatMoney(call.amount_minor, call.currency)),
    },
    {
      id: 'trace',
      label: 'Trace',
      value: call => call.trace_id ?? null,
      render: call => (call.trace_id ? <AppLink to={traceHref(call.trace_id)}>Trace</AppLink> : '—'),
    },
  ];
}

export function McpCalls({ organizationId, ...signIn }: SignIn & { organizationId: string }) {
  const [filters, setFilters] = useCallFilters();
  const directory = useDirectory(organizationId);
  const [servers, setServers] = useState<McpServer[]>([]);
  useEffect(() => {
    let current = true;
    api.listMcpServers(organizationId).then(list => { if (current) setServers(list); }).catch(() => undefined);
    return () => { current = false; };
  }, [organizationId]);
  const filterKey = JSON.stringify(filters);
  const calls = useCollection<McpCall>(params => api.listMcpCalls(organizationId, { ...params, ...filters }), [organizationId, filterKey]);
  const columns = useMemo(() => callColumns(directory), [directory]);
  const filtered = Object.values(filters).some(Boolean);

  return (
    <div className="mcp-calls">
      <div className="section-header">
        <div>
          <h2>Tool calls</h2>
          <p className="muted">Every tool call agents made through the gateway, newest first: who called, what it cost, and how it ended. Arguments and results are in each call’s trace, where tracing kept content.</p>
        </div>
      </div>
      <CallFilters filters={filters} servers={servers} directory={directory} onApply={setFilters} />
      {calls.error && (calls.error.status === 400
        ? <Message kind="error">These filters are not valid ({calls.error.code}). Change or clear them above.</Message>
        : <ReportError problem={calls.error} what="MCP tool calls" onRetry={() => void calls.load(true)} {...signIn} />)}
      {calls.loading && <Message kind="info">Loading tool calls…</Message>}
      {!calls.loading && !calls.error && calls.items.length === 0 ? (
        <EmptyState
          title={filtered ? 'No calls match these filters' : 'No tool calls yet'}
          text={filtered ? 'Clear or change the filters above.' : 'Calls appear here once an agent calls a tool through the gateway’s MCP endpoint.'}
        />
      ) : (
        <DataTable
          label="MCP tool calls"
          urlKey="mcp-calls"
          columns={columns}
          rows={calls.loading || calls.error ? [] : calls.items}
          rowKey={call => call.id}
          pageSize={1000}
          detail={call => <CallDetail call={call} directory={directory} />}
        />
      )}
      <LoadMore hasMore={calls.hasMore && !calls.error} loading={calls.loadingMore} onClick={calls.loadMore} />
    </div>
  );
}

function CallFilters({ filters, servers, directory, onApply }: { filters: McpCallFilters; servers: McpServer[]; directory: Directory; onApply: (next: McpCallFilters) => void }) {
  const [draft, setDraft] = useState(filters);
  const [error, setError] = useState('');
  useEffect(() => setDraft(filters), [filters]);
  const set = (name: FilterName, value: string) => setDraft(current => ({ ...current, [name]: value || undefined }));
  const submit = (event: React.FormEvent) => {
    event.preventDefault();
    const account = draft.service_account_id?.trim();
    if (account && !uuidPattern.test(account)) {
      setError('Enter the service account as its ID (a UUID), or choose it from the list.');
      return;
    }
    setError('');
    onApply({ ...draft, tool: draft.tool?.trim() || undefined, service_account_id: account || undefined });
  };
  // A server or account named in the address but not listed stays choosable.
  const serverNames = servers.map(server => server.name);
  if (draft.server && !serverNames.includes(draft.server)) serverNames.push(draft.server);
  const known = directory.serviceAccounts.some(account => account.id === draft.service_account_id);
  return (
    <form className="audit-filters" onSubmit={submit} aria-label="Filter tool calls">
      <div className="audit-filter">
        <FormField label="Server" htmlFor="mcp-calls-server">
          <Select id="mcp-calls-server" value={draft.server ?? ''} onChange={event => set('server', event.target.value)}>
            <option value="">Every server</option>
            {serverNames.map(name => <option key={name} value={name}>{name}</option>)}
          </Select>
        </FormField>
      </div>
      <div className="audit-filter">
        <FormField label="Tool" htmlFor="mcp-calls-tool">
          <TextInput id="mcp-calls-tool" value={draft.tool ?? ''} placeholder="Every tool" onChange={event => set('tool', event.target.value)} />
        </FormField>
      </div>
      <div className="audit-filter">
        <FormField label="Outcome" htmlFor="mcp-calls-outcome">
          <Select id="mcp-calls-outcome" value={draft.outcome ?? ''} onChange={event => set('outcome', event.target.value)}>
            <option value="">Every outcome</option>
            {mcpOutcomes.map(outcome => <option key={outcome} value={outcome}>{outcomeLabels[outcome]}</option>)}
          </Select>
        </FormField>
      </div>
      <div className="audit-filter">
        {directory.serviceAccounts.length > 0 && (!draft.service_account_id || known) ? (
          <FormField label="Service account" htmlFor="mcp-calls-account">
            <Select id="mcp-calls-account" value={draft.service_account_id ?? ''} onChange={event => set('service_account_id', event.target.value)}>
              <option value="">Every service account</option>
              {directory.serviceAccounts.map(account => <option key={account.id} value={account.id}>{account.name}</option>)}
            </Select>
          </FormField>
        ) : (
          <FormField label="Service account ID" htmlFor="mcp-calls-account">
            <TextInput id="mcp-calls-account" value={draft.service_account_id ?? ''} placeholder="Every service account" aria-invalid={!!error} onChange={event => set('service_account_id', event.target.value)} />
          </FormField>
        )}
      </div>
      <div className="audit-filter-actions">
        <Button variant="ghost" type="submit">Apply</Button>
        {Object.values(filters).some(Boolean) && <Button variant="ghost" type="button" onClick={() => { setError(''); onApply({}); }}>Clear</Button>}
      </div>
      {error && <span className="field-error" role="alert">{error}</span>}
    </form>
  );
}

function CallDetail({ call, directory }: { call: McpCall; directory: Directory }) {
  const team = call.team_id ? directory.teams.find(entry => entry.id === call.team_id)?.name : undefined;
  return (
    <dl className="detail-list">
      <dt>Call</dt><dd><code>{call.id}</code></dd>
      <dt>Started</dt><dd>{new Date(call.started_at).toLocaleString()} <span className="muted">({call.started_at})</span></dd>
      <dt>Service account</dt><dd>{accountName(directory, call.service_account_id)} · <code>{call.service_account_id}</code></dd>
      {call.team_id && <><dt>Team</dt><dd>{team ? `${team} · ` : ''}<code>{call.team_id}</code></dd></>}
      {call.api_key_id && <><dt>API key</dt><dd><code>{call.api_key_id}</code></dd></>}
      {call.end_user && <><dt>End user</dt><dd><code>{call.end_user}</code></dd></>}
      {call.session_id && <><dt>Session</dt><dd><code>{call.session_id}</code></dd></>}
      <dt>Request</dt><dd><code>{call.request_id}</code></dd>
      {call.trace_id && <><dt>Trace</dt><dd><AppLink to={traceHref(call.trace_id)}>Open the trace</AppLink> <span className="muted">(<code>{call.trace_id}</code>)</span></dd></>}
    </dl>
  );
}
