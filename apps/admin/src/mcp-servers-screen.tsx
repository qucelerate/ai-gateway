import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  ApiError,
  ApiProblemError,
  api,
  newIdempotencyKey,
  type ApiProblem,
  type McpPolicy,
  type McpServer,
  type McpTools,
} from './api';
import { DataTable, type Column } from './data-table';
import { McpCalls, accountName, useDirectory, type Directory } from './mcp-calls-screen';
import { MAX_LIMIT, policyForm, policyInput, type McpPolicyForm } from './mcp-policy-form';
import { formatMoney } from './money';
import { ActionError, ReportError, loadFailed, type SignIn } from './screen-feedback';
import { Badge, Button, CheckOption, ConfirmDialog, Dialog, EmptyState, FormField, Message, RadioOption, TextInput, formatDate, uuidHint, useRouteTab } from './ui';
import { offersChanges } from './write-access';

// MCP servers (D-043, D-044): the servers the active release names, what each
// one offers now against what was approved, and who may call it, how often and
// at what price. Calls made through them are in the second section.

export const mcpTabs = [['servers', 'Servers'], ['calls', 'Calls']] as const;
type McpTab = (typeof mcpTabs)[number][0];
const mcpTabKeys = mcpTabs.map(([key]) => key);

export function McpScreen({ organizationId, role, ...signIn }: SignIn & { organizationId: string; role?: string | null }) {
  const [tab] = useRouteTab<McpTab>(mcpTabKeys, 'servers');
  if (!organizationId) return <EmptyState title="Waiting for organization context" text="Select a confirmed organization to manage its MCP servers." />;
  return tab === 'calls'
    ? <McpCalls organizationId={organizationId} {...signIn} />
    : <McpServers organizationId={organizationId} canChange={offersChanges(role)} {...signIn} />;
}

/** The problem in `caught`, for an error message. */
export function problemOf(caught: unknown, detail: string): ApiProblem {
  if (caught instanceof ApiProblemError) return { ...caught.problem, status: caught.status };
  if (caught instanceof ApiError) return { ...loadFailed(detail), status: caught.status, code: caught.code };
  return loadFailed(detail);
}

const authLabels: Record<McpServer['auth'], string> = { none: 'None', bearer: 'Bearer token', header: 'Header' };

const serverColumns: Column<McpServer>[] = [
  { id: 'name', label: 'Name', primary: true, value: server => server.name },
  { id: 'url', label: 'URL', value: server => server.url, render: server => <code>{server.url}</code> },
  {
    id: 'auth',
    label: 'Authentication',
    value: server => server.auth,
    title: server => server.credential ? `Credential ${server.credential}` : undefined,
    render: server => `${authLabels[server.auth] ?? server.auth}${server.auth === 'header' && server.header_name ? ` (${server.header_name})` : ''}`,
  },
  {
    id: 'approved',
    label: 'Approved',
    value: server => server.approved_at,
    title: server => server.approved_at ?? undefined,
    render: server => (server.approved_at ? formatDate(server.approved_at) : <Badge kind="warning">Not approved</Badge>),
  },
];

function McpServers({ organizationId, canChange, ...signIn }: SignIn & { organizationId: string; canChange: boolean }) {
  const [servers, setServers] = useState<McpServer[] | null>(null);
  const [problem, setProblem] = useState<ApiProblem | null>(null);
  const directory = useDirectory(organizationId);
  const load = useCallback(async () => {
    setProblem(null);
    try {
      setServers(await api.listMcpServers(organizationId));
    } catch (caught) {
      setProblem(problemOf(caught, 'The MCP servers could not be loaded.'));
    }
  }, [organizationId]);
  useEffect(() => { void load(); }, [load]);

  return (
    <div className="mcp-servers">
      <div className="section-header">
        <div>
          <h2>MCP servers</h2>
          <p className="muted">
            The MCP servers the active catalog release names. Agents see only the tools of a server’s approved snapshot; open a server to compare it with
            the latest discovery, approve it, and set who may call it, how often and at what price.
          </p>
        </div>
      </div>
      {problem && <ReportError problem={problem} what="MCP servers" onRetry={() => void load()} {...signIn} />}
      {!servers && !problem && <Message kind="info">Loading MCP servers…</Message>}
      {servers && servers.length === 0 && (
        <EmptyState title="No MCP servers" text="Add an MCP server to a catalog release (its mcp_servers) and activate the release; it appears here." />
      )}
      {servers && servers.length > 0 && (
        <DataTable
          label="MCP servers"
          urlKey="mcp-servers"
          columns={serverColumns}
          rows={servers}
          rowKey={server => server.name}
          detail={server => (
            <McpServerDetail organizationId={organizationId} server={server} canChange={canChange} directory={directory} onApproved={() => void load()} {...signIn} />
          )}
        />
      )}
    </div>
  );
}

type PolicyState = { policy: McpPolicy; etag: string | null };

/** One server: its snapshots, drift and policy. */
export function McpServerDetail({ organizationId, server, canChange, directory, onApproved, ...signIn }: SignIn & {
  organizationId: string;
  server: McpServer;
  canChange: boolean;
  directory: Directory;
  onApproved: () => void;
}) {
  const [tools, setTools] = useState<McpTools | null>(null);
  const [toolsProblem, setToolsProblem] = useState<ApiProblem | null>(null);
  const [policy, setPolicy] = useState<PolicyState | null>(null);
  const [policyProblem, setPolicyProblem] = useState<ApiProblem | null>(null);
  const loadTools = useCallback(async () => {
    setToolsProblem(null);
    try {
      setTools(await api.mcpTools(organizationId, server.name));
    } catch (caught) {
      setToolsProblem(problemOf(caught, 'The tools could not be loaded.'));
    }
  }, [organizationId, server.name]);
  const loadPolicy = useCallback(async () => {
    setPolicyProblem(null);
    try {
      const { data, meta } = await api.mcpPolicy(organizationId, server.name);
      setPolicy({ policy: data, etag: meta.etag ?? null });
    } catch (caught) {
      setPolicyProblem(problemOf(caught, 'The policy could not be loaded.'));
    }
  }, [organizationId, server.name]);
  useEffect(() => { void loadTools(); void loadPolicy(); }, [loadTools, loadPolicy]);

  return (
    <div className="mcp-server-detail">
      {toolsProblem && <ReportError problem={toolsProblem} what={`tools of ${server.name}`} onRetry={() => void loadTools()} {...signIn} />}
      {!tools && !toolsProblem && <Message kind="info">Loading tools…</Message>}
      {tools && (
        <ToolsView
          organizationId={organizationId}
          server={server}
          tools={tools}
          canChange={canChange}
          onChanged={approved => { void loadTools(); if (approved) onApproved(); }}
          {...signIn}
        />
      )}
      {policyProblem && <ReportError problem={policyProblem} what={`policy of ${server.name}`} onRetry={() => void loadPolicy()} {...signIn} />}
      {policy && (
        <PolicyView
          organizationId={organizationId}
          server={server.name}
          state={policy}
          toolNames={(tools?.approved ?? tools?.latest)?.tools.map(tool => tool.name) ?? []}
          canChange={canChange}
          directory={directory}
          onChanged={setPolicy}
          onReload={() => void loadPolicy()}
          {...signIn}
        />
      )}
    </div>
  );
}

/** Whether the latest discovery differs from what is approved. */
export function needsApproval(tools: McpTools): boolean {
  if (!tools.latest) return false;
  if (!tools.approved) return true;
  return tools.approved.id !== tools.latest.id;
}

function ToolsView({ organizationId, server, tools, canChange, onChanged, ...signIn }: SignIn & {
  organizationId: string;
  server: McpServer;
  tools: McpTools;
  canChange: boolean;
  onChanged: (approved: boolean) => void;
}) {
  const [discovering, setDiscovering] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const [approving, setApproving] = useState(false);
  const [problem, setProblem] = useState<{ action: string; problem: ApiProblem } | null>(null);
  // A retry after a lost response sends the same key, so it replays.
  const discoverKey = useRef<string | null>(null);
  const approveKey = useRef<{ snapshot: string; key: string } | null>(null);
  const { latest, approved, drift } = tools;

  const discover = async () => {
    setDiscovering(true);
    setProblem(null);
    discoverKey.current ??= newIdempotencyKey();
    try {
      await api.discoverMcpTools(organizationId, server.name, discoverKey.current);
      discoverKey.current = null;
      onChanged(false);
    } catch (caught) {
      setProblem({ action: 'list this server’s tools', problem: problemOf(caught, 'The server’s tools could not be listed.') });
    } finally {
      setDiscovering(false);
    }
  };
  const approve = async () => {
    if (!latest) return;
    setApproving(true);
    setProblem(null);
    if (approveKey.current?.snapshot !== latest.id) approveKey.current = { snapshot: latest.id, key: newIdempotencyKey() };
    try {
      await api.approveMcpTools(organizationId, server.name, latest.id, approveKey.current.key);
      approveKey.current = null;
      setConfirming(false);
      onChanged(true);
    } catch (caught) {
      setConfirming(false);
      setProblem({ action: 'approve tools', problem: problemOf(caught, 'The snapshot could not be approved.') });
    } finally {
      setApproving(false);
    }
  };

  const changes = drift ? drift.added.length + drift.removed.length + drift.changed.length : 0;
  return (
    <section className="mcp-tools" aria-label={`Tools of ${server.name}`}>
      <div className="section-header">
        <div><h3>Tools</h3></div>
        {canChange && (
          <div className="table-toolbar-actions">
            <Button variant="ghost" type="button" loading={discovering} onClick={() => void discover()}>{discovering ? 'Discovering…' : 'Discover'}</Button>
            {needsApproval(tools) && <Button type="button" onClick={() => setConfirming(true)}>Approve latest</Button>}
          </div>
        )}
      </div>
      {problem && <ActionError problem={problem.problem} action={problem.action} {...signIn} />}
      <dl className="detail-list">
        <dt>Latest discovery</dt>
        <dd>{latest ? <SnapshotSummary snapshot={latest} /> : <span className="muted">Not discovered yet</span>}</dd>
        <dt>Approved</dt>
        <dd>
          {approved
            ? <><SnapshotSummary snapshot={approved} /> · approved {formatDate(approved.approval.approved_at)}{approved.id === latest?.id ? ' (the latest)' : ''}</>
            : <span className="muted">Nothing approved: agents see no tools from this server.</span>}
        </dd>
      </dl>
      {drift === null ? null : changes === 0 ? (
        <p className="muted mcp-drift-none">The latest discovery offers the same tools as the approved snapshot.</p>
      ) : (
        <div className="mcp-drift" aria-label="Changes since the approved snapshot">
          <p>{approved ? 'Since the approved snapshot:' : 'Not yet approved:'}</p>
          <ul className="plain-list">
            {drift.added.map(name => <li key={`added-${name}`}><Badge kind="success">Added</Badge> <code>{name}</code> <span className="muted">not callable until approved</span></li>)}
            {drift.changed.map(name => <li key={`changed-${name}`}><Badge kind="warning">Changed</Badge> <code>{name}</code> <span className="muted">input schema changed; refused until approved</span></li>)}
            {drift.removed.map(name => <li key={`removed-${name}`}><Badge kind="danger">Removed</Badge> <code>{name}</code> <span className="muted">no longer offered by the server</span></li>)}
          </ul>
        </div>
      )}
      {(approved ?? latest) && (
        <ul className="plain-list mcp-tool-list" aria-label={approved ? 'Approved tools' : 'Discovered tools'}>
          {(approved ?? latest)!.tools.map(tool => (
            <li key={tool.name}><code>{tool.name}</code>{tool.description && <span className="muted"> · {tool.description}</span>}</li>
          ))}
        </ul>
      )}
      <ConfirmDialog
        open={confirming}
        onClose={() => setConfirming(false)}
        onConfirm={() => void approve()}
        title={`Approve the tools of ${server.name}?`}
        confirmText="Approve"
        danger={false}
        submitting={approving}
      >
        Agents will see and may call the {latest?.tool_count ?? 0} tools of the latest discovery
        {drift && changes > 0 ? ` (${drift.added.length} added, ${drift.changed.length} changed, ${drift.removed.length} removed)` : ''}, as the server’s policy allows.
      </ConfirmDialog>
    </section>
  );
}

function SnapshotSummary({ snapshot }: { snapshot: { tool_count: number; discovered_at: string; server_info: { name?: string; version?: string } & Record<string, unknown>; protocol_version: string | null } }) {
  const info = [snapshot.server_info?.name, snapshot.server_info?.version].filter(value => typeof value === 'string' && value).join(' ');
  return (
    <>
      {snapshot.tool_count} {snapshot.tool_count === 1 ? 'tool' : 'tools'} · discovered {formatDate(snapshot.discovered_at)}
      {info && <span className="muted"> · {info}</span>}
      {snapshot.protocol_version && <span className="muted"> · protocol {snapshot.protocol_version}</span>}
    </>
  );
}

const limitText = (limit: { calls_per_minute?: number; max_concurrent?: number } | undefined) => {
  if (!limit) return 'No limit';
  return [
    limit.calls_per_minute !== undefined && `${limit.calls_per_minute.toLocaleString()} a minute`,
    limit.max_concurrent !== undefined && `${limit.max_concurrent.toLocaleString()} at once`,
  ].filter(Boolean).join(', ');
};

function PolicyView({ organizationId, server, state, toolNames, canChange, directory, onChanged, onReload, ...signIn }: SignIn & {
  organizationId: string;
  server: string;
  state: PolicyState;
  toolNames: string[];
  canChange: boolean;
  directory: Directory;
  onChanged: (next: PolicyState) => void;
  /** Reads the policy again, after another change was found. */
  onReload: () => void;
}) {
  const [editing, setEditing] = useState(false);
  const [removing, setRemoving] = useState(false);
  const [removePending, setRemovePending] = useState(false);
  const [removeProblem, setRemoveProblem] = useState<ApiProblem | null>(null);
  const removeKey = useRef<string | null>(null);
  const { policy } = state;
  // A removed policy keeps its version (the next write names it) but has
  // no update time.
  const exists = policy.version > 0 && policy.updated_at != null;
  // Never `*`: a policy someone else set meanwhile is not overwritten.
  const ifMatch = state.etag ?? `"v${policy.version}"`;
  const teamName = (id: string) => directory.teams.find(team => team.id === id)?.name ?? uuidHint(id) ?? id;
  const tools = [...new Set([...Object.keys(policy.limits.tools ?? {}), ...Object.keys(policy.prices?.tools ?? {})])];

  const remove = async () => {
    setRemovePending(true);
    setRemoveProblem(null);
    removeKey.current ??= newIdempotencyKey();
    try {
      await api.deleteMcpPolicy(organizationId, server, ifMatch, removeKey.current);
      removeKey.current = null;
      setRemoving(false);
      // The removal is a version of its own, which the next write names:
      // shown at once, then read back.
      const removed = policy.version + 1;
      onChanged({ policy: { server, access: null, limits: {}, prices: null, version: removed, updated_at: null }, etag: `"v${removed}"` });
      onReload();
    } catch (caught) {
      setRemoveProblem(problemOf(caught, 'The policy could not be removed.'));
    } finally {
      setRemovePending(false);
    }
  };

  return (
    <section className="mcp-policy" aria-label={`Policy of ${server}`}>
      <div className="section-header">
        <div><h3>Policy</h3></div>
        {canChange && (
          <div className="table-toolbar-actions">
            <Button variant="ghost" type="button" onClick={() => setEditing(true)}>{exists ? 'Edit policy' : 'Set policy'}</Button>
            {exists && <Button variant="danger" type="button" onClick={() => { setRemoveProblem(null); setRemoving(true); }}>Remove policy</Button>}
          </div>
        )}
      </div>
      {!exists ? (
        <p className="muted">No policy: every service account with an <code>mcp</code> key may call every approved tool, without limits, at no charge.</p>
      ) : (
        <dl className="detail-list">
          <dt>Access</dt>
          <dd>
            {policy.access === null ? 'Every service account with an mcp key' : (
              <>
                {policy.access.service_account_ids.length === 0 && policy.access.team_ids.length === 0 && 'Nobody'}
                {policy.access.service_account_ids.map(id => accountName(directory, id)).join(', ')}
                {policy.access.service_account_ids.length > 0 && policy.access.team_ids.length > 0 && '; '}
                {policy.access.team_ids.length > 0 && `teams ${policy.access.team_ids.map(teamName).join(', ')}`}
              </>
            )}
          </dd>
          <dt>Tools</dt>
          <dd>{policy.access?.tools ? policy.access.tools.map(tool => <code key={tool}>{tool} </code>) : 'Every approved tool'}</dd>
          <dt>Limits</dt>
          <dd>{limitText(policy.limits.default)} <span className="muted">per service account and tool</span></dd>
          <dt>Prices</dt>
          <dd>{policy.prices ? `In ${policy.prices.currency}; a tool not listed costs nothing` : 'Calls cost nothing'}</dd>
          {policy.updated_at && <><dt>Updated</dt><dd>{formatDate(policy.updated_at)}</dd></>}
        </dl>
      )}
      {exists && tools.length > 0 && (
        <table className="data-grid mcp-policy-tools" aria-label={`Per-tool limits and prices of ${server}`}>
          <thead><tr><th scope="col">Tool</th><th scope="col">Limits</th><th scope="col">Price a call</th></tr></thead>
          <tbody>
            {tools.map(tool => (
              <tr key={tool}>
                <th scope="row"><code>{tool}</code></th>
                <td>{policy.limits.tools?.[tool] ? limitText(policy.limits.tools[tool]) : 'Default'}</td>
                <td>{policy.prices && policy.prices.tools[tool] !== undefined ? formatMoney(policy.prices.tools[tool], policy.prices.currency) : '—'}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {editing && (
        <PolicyDialog
          organizationId={organizationId}
          server={server}
          policy={exists ? policy : null}
          ifMatch={ifMatch}
          toolNames={toolNames}
          directory={directory}
          onClose={stale => { setEditing(false); if (stale) onReload(); }}
          onSaved={next => { setEditing(false); onChanged(next); }}
          {...signIn}
        />
      )}
      <ConfirmDialog
        open={removing}
        onClose={() => { setRemoving(false); if (removeProblem && (removeProblem.status === 409 || removeProblem.status === 412)) onReload(); }}
        onConfirm={() => void remove()}
        title={`Remove the policy of ${server}?`}
        confirmText="Remove policy"
        submitting={removePending}
        problem={removeProblem}
      >
        Every service account with an mcp key will be able to call every approved tool of {server}, without limits and at no charge. The policy stays in the
        audit history.
      </ConfirmDialog>
    </section>
  );
}

function PolicyDialog({ organizationId, server, policy, ifMatch, toolNames, directory, onClose, onSaved, ...signIn }: SignIn & {
  organizationId: string;
  server: string;
  policy: McpPolicy | null;
  ifMatch: string;
  toolNames: string[];
  directory: Directory;
  /** `stale`: the policy changed since the dialog opened. */
  onClose: (stale: boolean) => void;
  onSaved: (next: PolicyState) => void;
}) {
  const [form, setForm] = useState<McpPolicyForm>(() => policyForm(policy, toolNames));
  const [error, setError] = useState('');
  const [problem, setProblem] = useState<ApiProblem | null>(null);
  const [saving, setSaving] = useState(false);
  // The same body retried keeps its key, so a lost response replays; a
  // changed body is a new attempt.
  const attempt = useRef<{ body: string; key: string } | null>(null);
  const update = (next: Partial<McpPolicyForm>) => setForm(current => ({ ...current, ...next }));
  const toggle = (list: string[], id: string, on: boolean) => (on ? [...list, id] : list.filter(other => other !== id));
  const setRow = (tool: string, next: Partial<McpPolicyForm['rows'][number]>) =>
    setForm(current => ({ ...current, rows: current.rows.map(row => (row.tool === tool ? { ...row, ...next } : row)) }));

  const save = async (event: React.FormEvent) => {
    event.preventDefault();
    const result = policyInput(form);
    if ('error' in result) {
      setError(result.error);
      return;
    }
    setError('');
    setProblem(null);
    const body = JSON.stringify(result.input);
    if (attempt.current?.body !== body) attempt.current = { body, key: newIdempotencyKey() };
    setSaving(true);
    try {
      const { data, meta } = await api.setMcpPolicy(organizationId, server, result.input, ifMatch, attempt.current.key);
      attempt.current = null;
      onSaved({ policy: data, etag: meta.etag ?? null });
    } catch (caught) {
      setProblem(problemOf(caught, 'The policy could not be saved.'));
    } finally {
      setSaving(false);
    }
  };

  // Ids the policy names that are not (or no longer) listed stay choosable.
  const accounts = [...directory.serviceAccounts.map(account => ({ id: account.id, name: account.name }))];
  for (const id of form.serviceAccountIds) if (!accounts.some(account => account.id === id)) accounts.push({ id, name: id });
  const teams = [...directory.teams.map(team => ({ id: team.id, name: team.name }))];
  for (const id of form.teamIds) if (!teams.some(team => team.id === id)) teams.push({ id, name: id });
  const conflict = !!problem && (problem.status === 409 || problem.status === 412);

  return (
    <Dialog open onClose={() => { if (!saving) onClose(conflict); }} title={`Policy of ${server}`} size="lg">
      <form className="policy-form mcp-policy-form" onSubmit={event => void save(event)}>
        <fieldset className="plain-fieldset">
          <legend className="cds--label">Who may use this server</legend>
          <RadioOption name="mcp-access" checked={!form.restricted} onChange={() => update({ restricted: false })}>Every service account with an mcp key</RadioOption>
          <RadioOption name="mcp-access" checked={form.restricted} onChange={() => update({ restricted: true })}>Only the service accounts and teams chosen</RadioOption>
        </fieldset>
        {form.restricted && (
          <>
            <fieldset className="plain-fieldset checkbox-group" aria-label="Service accounts">
              <legend className="cds--label">Service accounts</legend>
              {accounts.length === 0 && <span className="muted">No service accounts.</span>}
              {accounts.map(account => (
                <CheckOption key={account.id} checked={form.serviceAccountIds.includes(account.id)} onChange={event => update({ serviceAccountIds: toggle(form.serviceAccountIds, account.id, event.target.checked) })}>
                  {account.name}
                </CheckOption>
              ))}
            </fieldset>
            <fieldset className="plain-fieldset checkbox-group" aria-label="Teams">
              <legend className="cds--label">Teams <span className="muted">(their service accounts)</span></legend>
              {teams.length === 0 && <span className="muted">No teams.</span>}
              {teams.map(team => (
                <CheckOption key={team.id} checked={form.teamIds.includes(team.id)} onChange={event => update({ teamIds: toggle(form.teamIds, team.id, event.target.checked) })}>
                  {team.name}
                </CheckOption>
              ))}
            </fieldset>
            <fieldset className="plain-fieldset">
              <legend className="cds--label">Tools they may see and call</legend>
              <RadioOption name="mcp-tools" checked={form.allTools} onChange={() => update({ allTools: true })}>Every approved tool</RadioOption>
              <RadioOption name="mcp-tools" checked={!form.allTools} onChange={() => update({ allTools: false })}>Only the tools chosen</RadioOption>
              {!form.allTools && (
                <div className="checkbox-group" role="group" aria-label="Tools">
                  {form.rows.length === 0 && <span className="muted">No approved tools yet: approve a discovery first.</span>}
                  {form.rows.map(row => (
                    <CheckOption key={row.tool} checked={form.tools.includes(row.tool)} onChange={event => update({ tools: toggle(form.tools, row.tool, event.target.checked) })}>
                      <code>{row.tool}</code>
                    </CheckOption>
                  ))}
                </div>
              )}
            </fieldset>
          </>
        )}
        <fieldset className="plain-fieldset">
          <legend className="cds--label">Limits for each service account, per tool</legend>
          <div className="form-grid">
            <FormField label="Calls per minute" htmlFor="mcp-default-cpm" hint="Blank: no limit.">
              <TextInput id="mcp-default-cpm" inputMode="numeric" value={form.defaultCallsPerMinute} onChange={event => update({ defaultCallsPerMinute: event.target.value })} />
            </FormField>
            <FormField label="Calls at once" htmlFor="mcp-default-concurrent" hint={`Up to ${MAX_LIMIT.toLocaleString()}.`}>
              <TextInput id="mcp-default-concurrent" inputMode="numeric" value={form.defaultMaxConcurrent} onChange={event => update({ defaultMaxConcurrent: event.target.value })} />
            </FormField>
          </div>
        </fieldset>
        <fieldset className="plain-fieldset">
          <legend className="cds--label">Prices</legend>
          <CheckOption checked={form.priced} onChange={event => update({ priced: event.target.checked })}>Charge for calls</CheckOption>
          {form.priced && (
            <FormField label="Currency" htmlFor="mcp-currency" hint="Prices are of one call; budgets count them in this currency.">
              <TextInput id="mcp-currency" maxLength={3} value={form.currency} onChange={event => update({ currency: event.target.value.toUpperCase() })} />
            </FormField>
          )}
        </fieldset>
        {form.rows.length > 0 && (
          <table className="data-grid mcp-policy-rows" aria-label="Each tool’s own limits and price">
            <thead>
              <tr>
                <th scope="col">Tool</th>
                <th scope="col">Calls per minute</th>
                <th scope="col">Calls at once</th>
                {form.priced && <th scope="col">Price a call ({form.currency || '—'})</th>}
              </tr>
            </thead>
            <tbody>
              {form.rows.map(row => (
                <tr key={row.tool}>
                  <th scope="row"><code>{row.tool}</code></th>
                  <td><TextInput aria-label={`${row.tool} calls per minute`} inputMode="numeric" placeholder="Default" value={row.callsPerMinute} onChange={event => setRow(row.tool, { callsPerMinute: event.target.value })} /></td>
                  <td><TextInput aria-label={`${row.tool} calls at once`} inputMode="numeric" placeholder="Default" value={row.maxConcurrent} onChange={event => setRow(row.tool, { maxConcurrent: event.target.value })} /></td>
                  {form.priced && <td><TextInput aria-label={`${row.tool} price a call`} inputMode="decimal" placeholder="Free" value={row.price} onChange={event => setRow(row.tool, { price: event.target.value })} /></td>}
                </tr>
              ))}
            </tbody>
          </table>
        )}
        {error && <Message kind="error">{error}</Message>}
        {conflict
          ? <Message kind="error">Someone changed this policy since you opened it. Close this dialog to read the current policy, then edit it again.</Message>
          : <ActionError problem={problem} action="change MCP server policies" {...signIn} />}
        <div className="dialog-actions">
          <Button variant="ghost" type="button" onClick={() => onClose(conflict)} disabled={saving}>Cancel</Button>
          <Button type="submit" loading={saving}>Save policy</Button>
        </div>
      </form>
    </Dialog>
  );
}
