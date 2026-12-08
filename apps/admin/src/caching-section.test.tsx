import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import React from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import { Caching } from './caching-section';
import { cacheText } from './traces-screen';

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });
const ENTRY = '33333333-3333-3333-3333-333333333333';
const setting = { alias: 'chat-default', mode: 'semantic', similarity_threshold: 0.92, ttl_seconds: 3600, scope: 'service_account', sampled_requests: false };
let policy: Record<string, unknown>;
const entry = {
  id: ENTRY, alias: 'chat-default', release_id: '44444444-4444-4444-4444-444444444444', scope: 'service_account',
  service_account_id: '55555555-5555-5555-5555-555555555555', semantic: true, content_bytes: 812,
  source_request_id: '66666666-6666-6666-6666-666666666666', hits: 7, last_hit_at: '2026-12-08T09:00:00Z',
  created_at: '2026-12-08T08:00:00Z', expires_at: '2026-12-08T09:00:00Z', deleted_at: null, deleted_reason: null,
};

describe('caching section', () => {
  let container: HTMLDivElement;
  let root: Root;
  let fetchMock: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    policy = { enabled: true, embedding_alias: 'embed-default', aliases: [setting], version: 2, updated_at: '2026-12-01T00:00:00Z' };
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (url.includes('/cache-policy')) {
        if (init?.method === 'PUT') return json({ ...policy, ...JSON.parse(String(init.body)), version: 3 });
        return json(policy);
      }
      if (url.includes('/cache-entries/') && init?.method === 'DELETE') return json({ alias: null, invalidated: 1, version: 1 });
      if (url.includes('/cache-entries')) return json({ items: [entry], aliases: [{ alias: 'chat-default', live_entries: 1, hits: 7 }], next_before: null });
      if (url.includes('/cache-invalidations')) return json({ alias: null, invalidated: 4, version: 2 });
      return json({}, 404);
    });
    vi.stubGlobal('fetch', fetchMock);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  });

  const settle = async () => {
    for (let i = 0; i < 6; i += 1) await act(async () => { await Promise.resolve(); });
  };
  const button = (text: string) => Array.from(document.querySelectorAll('button')).find(node => node.textContent === text) as HTMLButtonElement;
  const calls = (method: string) => fetchMock.mock.calls.filter(([, init]) => (init as RequestInit | undefined)?.method === method);
  const render = async (canChange = true) => {
    act(() => root.render(<Caching organizationId="org-1" canChange={canChange} onSignIn={() => undefined} />));
    await settle();
  };

  it('shows the policy and entries, never content', async () => {
    await render();
    expect((document.getElementById('cache-threshold-0') as HTMLInputElement).value).toBe('0.92');
    expect((document.getElementById('cache-ttl-0') as HTMLInputElement).value).toBe('60');
    expect(container.textContent).toContain('Hits served');
    expect(container.textContent).toContain('Live');
  });

  it('asks before turning the cache off, then saves against the version', async () => {
    await render();
    const enabled = Array.from(container.querySelectorAll('.check-option')).find(node => node.textContent === 'Cache responses for the aliases below')!.querySelector('input')!;
    act(() => enabled.click());
    const form = enabled.form as HTMLFormElement;
    act(() => form.requestSubmit());
    await settle();
    expect(calls('PUT')).toHaveLength(0);
    expect(container.textContent).toContain('Turning the cache off ends every cached answer now.');
    act(() => button('Save and end answers').click());
    await settle();
    const [[url, init]] = calls('PUT');
    expect(String(url)).toBe('/api/admin/v1/organizations/org-1/cache-policy');
    expect(new Headers((init as RequestInit).headers).get('If-Match')).toBe('"v2"');
    expect(JSON.parse(String((init as RequestInit).body)).enabled).toBe(false);
    expect(container.textContent).toContain('Cache policy saved.');
  });

  it('marks an entry wrong with an idempotency key', async () => {
    await render();
    act(() => button('Mark wrong').click());
    await settle();
    act(() => Array.from(document.querySelectorAll('.dialog-actions button')).find(node => node.textContent === 'Mark wrong')!.dispatchEvent(new MouseEvent('click', { bubbles: true })));
    await settle();
    const [[url, init]] = calls('DELETE');
    expect(String(url)).toBe(`/api/admin/v1/organizations/org-1/cache-entries/${ENTRY}`);
    expect(new Headers((init as RequestInit).headers).get('Idempotency-Key')).toBeTruthy();
    expect(container.textContent).toContain('marked wrong');
  });

  it('invalidates every entry', async () => {
    await render();
    act(() => button('Invalidate all').click());
    await settle();
    act(() => button('Invalidate').click());
    await settle();
    const [[url, init]] = calls('POST');
    expect(String(url)).toBe('/api/admin/v1/organizations/org-1/cache-invalidations');
    expect(JSON.parse(String((init as RequestInit).body))).toEqual({});
    expect(container.textContent).toContain('4 cached answers ended.');
  });

  it('shows the entries of the filter chosen last, whichever answer comes last', async () => {
    await render();
    let release: (() => void) | undefined;
    const base = fetchMock.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    fetchMock.mockImplementation(async (url: string, init?: RequestInit) => {
      if (url.includes('/cache-entries') && url.includes('include_deleted=true')) {
        // The older filter's answer, held back until after the newer one.
        await new Promise<void>(resolve => { release = resolve; });
        return json({ items: [{ ...entry, id: 'stale-entry', deleted_at: '2026-12-08T09:30:00Z', deleted_reason: 'expired' }], aliases: [], next_before: null });
      }
      return base(url, init);
    });
    const show = Array.from(container.querySelectorAll('.check-option')).find(node => node.textContent === 'Show ended answers')!.querySelector('input')!;
    act(() => show.click());
    await settle();
    act(() => show.click());
    await settle();
    act(() => release!());
    await settle();
    expect(container.textContent).not.toContain('Expired');
    expect(container.textContent).toContain('Live');
  });

  it('offers no changes to a read-only role', async () => {
    await render(false);
    expect(button('Save policy')).toBeUndefined();
    expect(button('Mark wrong')).toBeUndefined();
    expect(container.textContent).toContain('Your role can view the cache policy but not change it.');
  });

  it('describes a cache hit on a trace', () => {
    expect(cacheText({ match: 'semantic', similarity: 0.9612, entry_id: ENTRY, original_input_tokens: 1200, original_output_tokens: 80 }))
      .toBe('Answered from the cache: Semantic match (similarity 0.961), no provider call · first cost 1,200 in, 80 out · entry 33333333…3333');
    expect(cacheText({ match: 'exact', similarity: null, entry_id: ENTRY, original_input_tokens: null, original_output_tokens: null }))
      .toBe('Answered from the cache: Exact match, no provider call · entry 33333333…3333');
  });
});
