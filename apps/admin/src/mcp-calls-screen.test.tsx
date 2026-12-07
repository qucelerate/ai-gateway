import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import React from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import { McpScreen } from './mcp-servers-screen';
import { readCallFilters } from './mcp-calls-screen';
import { formatMoney } from './money';

const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });
const ORG = '00000000-0000-4000-8000-000000000001';
const SA = '11111111-1111-4111-8111-111111111111';
const call = (id: string, extra: Record<string, unknown> = {}) => ({
  id, server: 'github', tool: 'create_issue', outcome: 'ok', service_account_id: SA, request_id: `req-${id}`,
  started_at: '2026-12-03T10:00:00Z', latency_ms: 412, amount_minor: 10000, currency: 'USD', trace_id: `66666666-6666-4666-8666-00000000000${id}`, ...extra,
});

describe('MCP calls', () => {
  let container: HTMLDivElement;
  let root: Root;
  let fetchMock: ReturnType<typeof vi.fn>;
  const settle = async () => { for (let i = 0; i < 8; i += 1) await act(async () => { await Promise.resolve(); }); };
  const callUrls = () => fetchMock.mock.calls.map(([url]) => String(url)).filter(url => url.includes('/mcp-calls'));
  const button = (text: string) => Array.from(container.querySelectorAll('button')).find(node => node.textContent === text) as HTMLButtonElement;
  const choose = (id: string, value: string) => {
    const select = document.getElementById(id) as HTMLSelectElement;
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, 'value')!.set!.call(select, value);
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
  };
  const typeInto = (id: string, value: string) => {
    const input = document.getElementById(id) as HTMLInputElement;
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
  };

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    fetchMock = vi.fn(async (url: string) => {
      const path = String(url);
      if (path.includes('/service-accounts')) return json({ items: [{ id: SA, organization_id: ORG, team_id: null, owner_user_id: 'u', name: 'radar', enabled: true, created_at: '2026-01-01T00:00:00Z', version: 1 }], next_page_token: null });
      if (path.includes('/teams')) return json({ items: [], next_page_token: null });
      if (path.includes('/catalog/mcp-servers')) return json({ data: [{ name: 'github', url: 'https://mcp.example.test/mcp', auth: 'none', approved_at: null }] });
      if (path.includes('/mcp-calls')) {
        return path.includes('page_token=next')
          ? json({ data: [call('3', { outcome: 'refused', error_code: 'rate_limited', amount_minor: 0, trace_id: undefined })], next_page_token: null })
          : json({ data: [call('1'), call('2', { outcome: 'in_flight', latency_ms: undefined })], next_page_token: 'next' });
      }
      return json({ code: 'not_found', status: 404 }, 404);
    });
    vi.stubGlobal('fetch', fetchMock);
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  });

  it('reads its filters from the address', () => {
    expect(readCallFilters('?mcp.server=github&mcp.tool=x&mcp.outcome=bogus&mcp.service_account=abc')).toEqual({ server: 'github', tool: 'x', service_account_id: 'abc' });
  });

  it('lists calls with their cost and trace, and pages on', async () => {
    history.replaceState(null, '', '/admin/mcp/calls');
    act(() => root.render(<McpScreen organizationId={ORG} role="Owner" />));
    await settle();
    const text = container.textContent ?? '';
    expect(text).toContain('create_issue');
    expect(text).toContain('radar');
    expect(text).toContain('412 ms');
    expect(text).toContain(formatMoney(10000, 'USD'));
    expect(text).toContain('In flight');
    expect(container.querySelector('a[href="/admin/traces/66666666-6666-4666-8666-000000000001"]')).not.toBeNull();
    act(() => button('Load more').click());
    await settle();
    expect(callUrls().at(-1)).toContain('page_token=next');
    expect(container.textContent).toContain('rate_limited');
  });

  it('sends the filters in the query string and keeps them in the address', async () => {
    history.replaceState(null, '', '/admin/mcp/calls?mcp.outcome=refused');
    act(() => root.render(<McpScreen organizationId={ORG} role="Owner" />));
    await settle();
    expect(callUrls()[0]).toContain('outcome=refused');
    choose('mcp-calls-server', 'github');
    typeInto('mcp-calls-tool', ' create_issue ');
    choose('mcp-calls-account', SA);
    act(() => button('Apply').click());
    await settle();
    const query = new URLSearchParams(callUrls().at(-1)!.split('?')[1]);
    expect(query.get('server')).toBe('github');
    expect(query.get('tool')).toBe('create_issue');
    expect(query.get('outcome')).toBe('refused');
    expect(query.get('service_account_id')).toBe(SA);
    expect(new URLSearchParams(location.search).get('mcp.tool')).toBe('create_issue');
    act(() => button('Clear').click());
    await settle();
    expect(callUrls().at(-1)).not.toContain('outcome=');
    expect(location.search).toBe('');
  });
});
