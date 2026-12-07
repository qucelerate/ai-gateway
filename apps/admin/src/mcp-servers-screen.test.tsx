import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import React from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import { McpScreen } from './mcp-servers-screen';
import { policyForm, policyInput } from './mcp-policy-form';
import type { McpPolicy } from './api';

const json = (body: unknown, status = 200, headers: Record<string, string> = {}) =>
  new Response(status === 204 ? null : JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json', ...headers } });

const ORG = '00000000-0000-4000-8000-000000000001';
const SA = '11111111-1111-4111-8111-111111111111';
const TEAM = '22222222-2222-4222-8222-222222222222';
const snapshot = (id: string, tools: string[]) => ({
  id, server: 'github', url: 'https://mcp.example.test/mcp', release_id: '33333333-3333-4333-8333-333333333333', protocol_version: '2025-06-18',
  server_info: { name: 'example', version: '1.2.0' }, tools: tools.map(name => ({ name, description: `${name} it`, input_schema_digest: 'a'.repeat(64) })),
  tool_count: tools.length, digest: 'b'.repeat(64), discovered_by: null, discovered_at: '2026-12-01T10:00:00Z',
});
const servers = [
  { name: 'github', url: 'https://mcp.example.test/mcp', auth: 'bearer', credential: 'github-token', approved_at: '2026-12-01T11:00:00Z' },
  { name: 'search', url: 'https://search.example.test/mcp', auth: 'none', approved_at: null },
];
const tools = {
  server: 'github',
  url: 'https://mcp.example.test/mcp',
  latest: snapshot('44444444-4444-4444-8444-444444444444', ['create_issue', 'list_repos', 'search_code']),
  approved: { ...snapshot('55555555-5555-4555-8555-555555555555', ['create_issue', 'list_repos', 'delete_repo']), approval: { id: 'ap-1', snapshot_id: '55555555-5555-4555-8555-555555555555', approved_by: null, approved_at: '2026-12-01T11:00:00Z' } },
  drift: { added: ['search_code'], removed: ['delete_repo'], changed: ['list_repos'] },
};
const policy: McpPolicy = {
  server: 'github',
  access: { service_account_ids: [SA], team_ids: [], tools: null },
  limits: { default: { calls_per_minute: 60 } },
  prices: null,
  version: 3,
  updated_at: '2026-12-02T09:00:00Z',
};

describe('MCP servers', () => {
  let container: HTMLDivElement;
  let root: Root;
  let fetchMock: ReturnType<typeof vi.fn>;
  const settle = async () => { for (let i = 0; i < 8; i += 1) await act(async () => { await Promise.resolve(); }); };
  const writes = (method: string) => fetchMock.mock.calls.filter(([, init]) => (init as RequestInit | undefined)?.method === method) as [string, RequestInit][];
  const button = (text: string) => Array.from(container.querySelectorAll('button')).find(node => node.textContent === text) as HTMLButtonElement | undefined;
  const typeInto = (input: HTMLInputElement, value: string) => {
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
  };

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    history.replaceState(null, '', '/admin/mcp/servers');
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    let stored: McpPolicy = policy;
    fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      const path = String(url);
      if (path.includes('/service-accounts')) return json({ items: [{ id: SA, organization_id: ORG, team_id: null, owner_user_id: 'u', name: 'radar', enabled: true, created_at: '2026-01-01T00:00:00Z', version: 1 }], next_page_token: null });
      if (path.includes('/teams')) return json({ items: [{ id: TEAM, organization_id: ORG, name: 'Platform', version: 1 }], next_page_token: null });
      // The server's policy, versioned as the backend does: a write must
      // name the current version, and a removal is a version of its own.
      const ifMatch = new Headers(init?.headers).get('If-Match');
      const stale = () => json({ code: 'version_conflict', status: 409, detail: 'stale' }, 409);
      if (path.endsWith('/policy') && init?.method === 'PUT') {
        if (ifMatch !== `"v${stored.version}"`) return stale();
        stored = { ...policy, ...JSON.parse(String(init.body)), version: stored.version + 1, updated_at: '2026-12-03T09:00:00Z' };
        return json(stored, 200, { ETag: `"v${stored.version}"` });
      }
      if (path.endsWith('/policy') && init?.method === 'DELETE') {
        if (ifMatch !== `"v${stored.version}"`) return stale();
        stored = { server: 'github', access: null, limits: {}, prices: null, version: stored.version + 1, updated_at: null };
        return json(null, 204);
      }
      if (path.endsWith('/github/policy')) return json(stored, 200, { ETag: `"v${stored.version}"` });
      if (path.endsWith('/github/tools')) return json(tools);
      if (path.endsWith('/approve')) return json({ id: 'ap-2', snapshot_id: tools.latest.id, approved_by: null, approved_at: '2026-12-03T00:00:00Z' });
      if (path.endsWith('/catalog/mcp-servers')) return json({ data: servers });
      return json({ code: 'not_found', status: 404, detail: path }, 404);
    });
    vi.stubGlobal('fetch', fetchMock);
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  });

  const render = async (role = 'Owner') => {
    act(() => root.render(<McpScreen organizationId={ORG} role={role} />));
    await settle();
  };
  const openGithub = async () => {
    await render();
    act(() => container.querySelector<HTMLButtonElement>('button[aria-label="Expand github"]')!.click());
    await settle();
  };

  it('lists servers with their URL, authentication and approval', async () => {
    await render();
    const text = container.textContent ?? '';
    expect(text).toContain('github');
    expect(text).toContain('https://mcp.example.test/mcp');
    expect(text).toContain('Bearer token');
    expect(text).toContain('search');
    expect(text).toContain('Not approved');
  });

  it('shows the drift from the approved snapshot and approves the latest', async () => {
    await openGithub();
    const drift = container.querySelector('[aria-label="Changes since the approved snapshot"]')!;
    const items = Array.from(drift.querySelectorAll('li')).map(item => item.textContent);
    expect(items.find(item => item?.includes('search_code'))).toContain('Added');
    expect(items.find(item => item?.includes('list_repos'))).toContain('Changed');
    expect(items.find(item => item?.includes('delete_repo'))).toContain('Removed');
    act(() => button('Approve latest')!.click());
    await settle();
    expect(document.body.textContent).toContain('1 added, 1 changed, 1 removed');
    act(() => button('Approve')!.click());
    await settle();
    const [[url, init]] = writes('POST');
    expect(url).toContain('/catalog/mcp-servers/github/approve');
    expect(JSON.parse(String(init.body))).toEqual({ snapshot_id: tools.latest.id });
    expect(new Headers(init.headers).get('Idempotency-Key')).toBeTruthy();
  });

  it('hides changes from a read-only role', async () => {
    await render('Auditor');
    act(() => container.querySelector<HTMLButtonElement>('button[aria-label="Expand github"]')!.click());
    await settle();
    expect(container.textContent).toContain('Since the approved snapshot');
    expect(button('Approve latest')).toBeUndefined();
    expect(button('Edit policy')).toBeUndefined();
  });

  it('saves the policy with If-Match and an idempotency key', async () => {
    await openGithub();
    expect(container.textContent).toContain('radar');
    expect(container.textContent).toContain('60 a minute');
    act(() => button('Edit policy')!.click());
    await settle();
    // The team joins the service account; one tool gets its own limit and,
    // with prices on, a price of one cent.
    act(() => (Array.from(document.querySelectorAll('label')).find(label => label.textContent === 'Platform')!).click());
    typeInto(document.querySelector<HTMLInputElement>('input[aria-label="create_issue calls at once"]')!, '2');
    act(() => (Array.from(document.querySelectorAll('label')).find(label => label.textContent === 'Charge for calls')!).click());
    typeInto(document.querySelector<HTMLInputElement>('input[aria-label="create_issue price a call"]')!, '0.01');
    act(() => button('Save policy')!.click());
    await settle();
    const [[url, init]] = writes('PUT');
    expect(url).toContain('/catalog/mcp-servers/github/policy');
    const headers = new Headers(init.headers);
    expect(headers.get('If-Match')).toBe('"v3"');
    expect(headers.get('Idempotency-Key')).toBeTruthy();
    expect(JSON.parse(String(init.body))).toEqual({
      access: { service_account_ids: [SA], team_ids: [TEAM], tools: null },
      limits: { default: { calls_per_minute: 60 }, tools: { create_issue: { max_concurrent: 2 } } },
      // Money units are 10⁻⁶ of a cent: one cent is 1,000,000.
      prices: { currency: 'USD', tools: { create_issue: 1_000_000 } },
    });
    // The saved policy shows, and the next change names its version.
    expect(document.querySelector('[role="dialog"]')).toBeNull();
    act(() => button('Remove policy')!.click());
    await settle();
    act(() => (Array.from(document.querySelectorAll('[role="alertdialog"] button')).find(node => node.textContent === 'Remove policy') as HTMLButtonElement).click());
    await settle();
    const [[deleteUrl, deleteInit]] = writes('DELETE');
    expect(deleteUrl).toContain('/catalog/mcp-servers/github/policy');
    expect(new Headers(deleteInit.headers).get('If-Match')).toBe('"v4"');
    expect(container.textContent).toContain('No policy');
  });

  it('sets a policy again right after removing one', async () => {
    await openGithub();
    act(() => button('Remove policy')!.click());
    await settle();
    act(() => (Array.from(document.querySelectorAll('[role="alertdialog"] button')).find(node => node.textContent === 'Remove policy') as HTMLButtonElement).click());
    await settle();
    expect(container.textContent).toContain('No policy');
    act(() => button('Set policy')!.click());
    await settle();
    typeInto(document.getElementById('mcp-default-cpm') as HTMLInputElement, '30');
    act(() => button('Save policy')!.click());
    await settle();
    const puts = writes('PUT');
    expect(puts).toHaveLength(1);
    expect(new Headers(puts[0][1].headers).get('If-Match')).toBe('"v4"');
    // Saved: the dialog closed, without a conflict.
    expect(document.querySelector('[role="dialog"]')).toBeNull();
    expect(container.textContent).toContain('30 a minute');
  });

  it('sets a policy after a removal with the version the removal left', async () => {
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => {
      const path = String(url);
      if (path.endsWith('/policy') && init?.method === 'PUT') return json({ ...policy, version: 5 }, 200, { ETag: '"v5"' });
      if (path.endsWith('/github/policy')) return json({ server: 'github', access: null, limits: {}, prices: null, version: 4, updated_at: null }, 200, { ETag: '"v4"' });
      if (path.endsWith('/github/tools')) return json(tools);
      if (path.endsWith('/catalog/mcp-servers')) return json({ data: servers });
      return json({ items: [], next_page_token: null });
    });
    await openGithub();
    expect(container.textContent).toContain('No policy');
    expect(button('Remove policy')).toBeUndefined();
    act(() => button('Set policy')!.click());
    await settle();
    typeInto(document.getElementById('mcp-default-cpm') as HTMLInputElement, '30');
    act(() => button('Save policy')!.click());
    await settle();
    const [[, init]] = writes('PUT');
    expect(new Headers(init.headers).get('If-Match')).toBe('"v4"');
  });

  it('sets a first policy with If-Match "v0", never *', async () => {
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => {
      const path = String(url);
      if (path.endsWith('/policy') && init?.method === 'PUT') return json({ ...policy, version: 1 }, 201, { ETag: '"v1"' });
      if (path.endsWith('/github/policy')) return json({ server: 'github', access: null, limits: {}, prices: null, version: 0, updated_at: null });
      if (path.endsWith('/github/tools')) return json(tools);
      if (path.endsWith('/catalog/mcp-servers')) return json({ data: servers });
      return json({ items: [], next_page_token: null });
    });
    await openGithub();
    expect(container.textContent).toContain('No policy');
    act(() => button('Set policy')!.click());
    await settle();
    typeInto(document.getElementById('mcp-default-cpm') as HTMLInputElement, '0');
    act(() => button('Save policy')!.click());
    await settle();
    expect(document.body.textContent).toContain('Every tool: calls per minute must be a whole number');
    expect(writes('PUT')).toHaveLength(0);
    typeInto(document.getElementById('mcp-default-cpm') as HTMLInputElement, '30');
    act(() => button('Save policy')!.click());
    await settle();
    const [[, init]] = writes('PUT');
    expect(new Headers(init.headers).get('If-Match')).toBe('"v0"');
    expect(JSON.parse(String(init.body))).toEqual({ access: null, limits: { default: { calls_per_minute: 30 } }, prices: null });
  });
});

describe('MCP policy form', () => {
  it('round-trips a policy through the form', () => {
    const full: McpPolicy = {
      ...policy,
      access: { service_account_ids: [SA], team_ids: [TEAM], tools: ['create_issue'] },
      limits: { default: { calls_per_minute: 10, max_concurrent: 2 }, tools: { create_issue: { calls_per_minute: 5 } } },
      prices: { currency: 'EUR', tools: { create_issue: 1, list_repos: 123_450_000 } },
    };
    const form = policyForm(full, ['list_repos']);
    expect(form.rows.map(row => row.tool)).toEqual(['list_repos', 'create_issue']);
    expect(policyInput(form)).toEqual({ input: { access: full.access, limits: full.limits, prices: full.prices } });
  });

  it('keeps a tool named __proto__ as a tool of its own', () => {
    const proto = JSON.parse('{"__proto__": {"calls_per_minute": 7}}') as Record<string, { calls_per_minute: number }>;
    const prices = JSON.parse('{"__proto__": 5000000}') as Record<string, number>;
    const saved: McpPolicy = { ...policy, limits: { tools: proto }, prices: { currency: 'USD', tools: prices } };
    const form = policyForm(saved, ['__proto__', 'list_repos']);
    expect(form.rows).toEqual([
      { tool: '__proto__', callsPerMinute: '7', maxConcurrent: '', price: '0.05' },
      { tool: 'list_repos', callsPerMinute: '', maxConcurrent: '', price: '' },
    ]);
    const result = policyInput(form);
    if (!('input' in result)) throw new Error(result.error);
    const body = JSON.parse(JSON.stringify(result.input));
    expect(Object.keys(body.limits.tools)).toEqual(['__proto__']);
    expect(Object.getOwnPropertyDescriptor(body.limits.tools, '__proto__')?.value).toEqual({ calls_per_minute: 7 });
    expect(Object.getOwnPropertyDescriptor(body.prices.tools, '__proto__')?.value).toBe(5_000_000);
    // A tool without a price of its own is not given Object.prototype's.
    expect(policyForm({ ...policy, prices: { currency: 'USD', tools: {} } }, ['__proto__']).rows[0].price).toBe('');
  });

  it('refuses a restricted policy without tools and a bad currency', () => {
    const form = policyForm(null, ['a']);
    expect(policyInput({ ...form, restricted: true, allTools: false })).toEqual({ error: 'Choose at least one tool, or allow every approved tool.' });
    expect('error' in policyInput({ ...form, priced: true, currency: 'US' })).toBe(true);
    expect('error' in policyInput({ ...form, defaultMaxConcurrent: '1000001' })).toBe(true);
  });
});
