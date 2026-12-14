import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import React from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import { ModelAccessEditor } from './model-access-editor';
import { OrganizationScreen } from './organization-screen';
import { openSection } from './test-route';

const ORG = '00000000-0000-4000-8000-000000000001';
const TEAM = '00000000-0000-4000-8000-000000000002';
const USER = '00000000-0000-4000-8000-000000000003';
const SA = '00000000-0000-4000-8000-000000000004';
const json = (body: unknown, status = 200, headers: Record<string, string> = {}) =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json', ...headers } });
const problem = (status: number, code: string, detail: string) =>
  json({ type: 'about:blank', code, title: code, status, detail, instance: '', request_id: 'req-1' }, status);
const access = (aliases: string[], version = 2) => ({
  id: '00000000-0000-4000-8000-0000000000aa', scope_kind: 'service-account', scope_id: SA, aliases, version,
  created_at: '2026-12-01T00:00:00Z', updated_at: '2026-12-02T00:00:00Z', updated_by: USER,
});
const route = (alias: string) => ({ id: `r-${alias}`, alias, operation: 'chat', deployment_id: 'd-1', deployment_name: 'd', model: 'm', family: 'bedrock', weight: 1, priority: 1 });

let container: HTMLDivElement;
let root: Root;
let fetchMock: ReturnType<typeof vi.fn>;
/** What GET of the scope's list answers: a list, or none (404). */
let stored: ReturnType<typeof access> | null;
let onWrite: (init: RequestInit) => Response;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
  stored = null;
  onWrite = init => {
    if (init.method === 'DELETE') return new Response(null, { status: 204 });
    return json(access(JSON.parse(String(init.body)).aliases, 3), 200, { ETag: '"v3"' });
  };
  fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
    if (url.includes('/model-access/')) {
      if (init?.method === 'PUT' || init?.method === 'DELETE') return onWrite(init);
      return stored ? json(stored, 200, { ETag: `"v${stored.version}"` }) : problem(404, 'not_found', 'no list');
    }
    if (url.includes('/catalog/deployments')) return json({ release_id: 'rel-1', items: [], next_page_token: null });
    if (url.includes('/catalog/routes')) return json({ release_id: 'rel-1', items: [route('claude-sonnet'), route('gpt-4o'), route('claude-sonnet')], next_page_token: null });
    if (url.endsWith(`/organizations/${ORG}/teams`) || url.includes(`/organizations/${ORG}/teams?`)) return json({ items: [{ id: TEAM, organization_id: ORG, name: 'Research', version: 1 }], next_page_token: null });
    if (url.includes('/members')) {
      return json({ items: [{ organization_id: ORG, team_id: null, user_id: USER, display_name: 'Ada', email: 'ada@example.com', role: 'Member', enabled: true, version: 1 }], next_page_token: null });
    }
    if (url.includes(`/organizations/${ORG}/`)) return json({ items: [], next_page_token: null });
    return json({}, 404);
  });
  vi.stubGlobal('fetch', fetchMock);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
  history.replaceState(null, '', '/');
});

const settle = async () => {
  for (let i = 0; i < 8; i += 1) await act(async () => { await Promise.resolve(); });
};
const button = (text: string, within: ParentNode = container) =>
  Array.from(within.querySelectorAll('button')).find(node => node.textContent === text || node.getAttribute('aria-label') === text) as HTMLButtonElement | undefined;
const click = async (text: string, within?: ParentNode) => {
  const target = button(text, within);
  expect(target, `button ${text}`).toBeTruthy();
  act(() => target!.click());
  await settle();
};
const type = async (input: HTMLInputElement, value: string) => {
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await settle();
};
const writes = () => fetchMock.mock.calls.filter(([, init]) => ['PUT', 'DELETE'].includes((init as RequestInit | undefined)?.method ?? ''));
const render = async (canChange = true) => {
  act(() => root.render(<ModelAccessEditor organizationId={ORG} scope="service-account" scopeId={SA} canChange={canChange} />));
  await settle();
};

describe('model access editor', () => {
  it('shows all models when no list is set, and the list when one is', async () => {
    await render();
    expect(container.textContent).toContain('All models');
    expect(container.textContent).toContain('every list that applies');
    expect(fetchMock.mock.calls[0][0]).toContain(`/organizations/${ORG}/model-access/service-accounts/${SA}`);

    stored = access(['claude-*', 'gpt-4o']);
    act(() => root.render(<ModelAccessEditor organizationId={ORG} scope="service-account" scopeId="other" canChange />));
    await settle();
    const list = container.querySelector('[aria-label="Permitted models"]')!;
    expect(list.textContent).toContain('claude-*');
    expect(list.textContent).toContain('gpt-4o');
    expect(container.textContent).not.toContain('All models');
  });

  it('saves the chosen catalog aliases and a pattern with If-Match and Idempotency-Key', async () => {
    stored = access(['gpt-4o'], 2);
    await render();
    await click('Edit');
    // Catalog aliases are offered once each, without those already chosen.
    expect(button('Add claude-sonnet')).toBeTruthy();
    expect(button('Add gpt-4o')).toBeFalsy();
    await click('Add claude-sonnet');
    await type(container.querySelector('input[aria-label="Alias or pattern"]') as HTMLInputElement, 'llama-*');
    await click('Add');
    await click('Save');

    const [[url, init]] = writes();
    expect(url).toContain(`/model-access/service-accounts/${SA}`);
    expect((init as RequestInit).method).toBe('PUT');
    const headers = new Headers((init as RequestInit).headers);
    expect(headers.get('If-Match')).toBe('"v2"');
    expect(headers.get('Idempotency-Key')).toBeTruthy();
    expect(JSON.parse(String((init as RequestInit).body))).toEqual({ aliases: ['gpt-4o', 'claude-sonnet', 'llama-*'] });
    expect(container.querySelector('[aria-label="Permitted models"]')!.textContent).toContain('llama-*');
  });

  it('sets a first list with If-Match *', async () => {
    await render();
    await click('Limit models');
    await click('Add gpt-4o');
    await click('Save');
    const headers = new Headers((writes()[0][1] as RequestInit).headers);
    expect(headers.get('If-Match')).toBe('*');
  });

  it('refuses an entry with whitespace before saving', async () => {
    await render();
    await click('Limit models');
    await type(container.querySelector('input[aria-label="Alias or pattern"]') as HTMLInputElement, 'two words');
    await click('Add');
    expect(container.querySelector('.field-error')?.textContent).toContain('no spaces');
    expect(container.querySelector('[aria-label="Chosen models"]')).toBeNull();
  });

  it('removes the list with DELETE, back to all models', async () => {
    stored = access(['gpt-4o'], 4);
    await render();
    await click('Remove limit');
    // Asked first: removing widens access.
    expect(writes()).toHaveLength(0);
    expect(container.textContent).toContain('adds no limit');
    await click('Remove limit');
    const [[url, init]] = writes();
    expect(url).toContain(`/model-access/service-accounts/${SA}`);
    expect((init as RequestInit).method).toBe('DELETE');
    expect(new Headers((init as RequestInit).headers).get('If-Match')).toBe('"v4"');
    expect(container.textContent).toContain('All models');
  });

  it('asks before saving an empty list, which permits nothing', async () => {
    stored = access(['gpt-4o']);
    await render();
    await click('Edit');
    await click('Remove gpt-4o');
    await click('Save');
    expect(writes()).toHaveLength(0);
    expect(container.textContent).toContain('can call no model');
    await click('Save empty list');
    expect(JSON.parse(String((writes()[0][1] as RequestInit).body))).toEqual({ aliases: [] });
    expect(container.textContent).toContain('No models');
  });

  it('shows the server’s problem when a save is refused', async () => {
    onWrite = () => problem(422, 'invalid_model_access', 'model access list may hold at most 200 entries');
    await render();
    await click('Limit models');
    await click('Add gpt-4o');
    await click('Save');
    expect(container.textContent).toContain('Model access list may hold at most 200 entries.');
    expect(container.textContent).toContain('invalid_model_access');
    // The form stays open with what was chosen.
    expect(container.querySelector('[aria-label="Chosen models"]')!.textContent).toContain('gpt-4o');
  });

  it('is read-only for a role without budget_write', async () => {
    stored = access(['gpt-4o']);
    await render(false);
    expect(container.querySelector('[aria-label="Permitted models"]')!.textContent).toContain('gpt-4o');
    expect(button('Edit')).toBeUndefined();
    expect(button('Remove limit')).toBeUndefined();
  });

  it('shows nothing to a role that may not read model access', async () => {
    fetchMock.mockImplementation(async () => problem(403, 'forbidden', 'no'));
    await render();
    expect(container.textContent).toBe('');
  });
});

describe('model access in the organization screen', () => {
  const context = { user_id: USER, organization_id: ORG, team_id: null, role: 'Owner' };
  const reads = () => fetchMock.mock.calls.map(([url]) => String(url)).filter(url => url.includes('/model-access/'));

  it('shows a team’s list with its team members', async () => {
    history.replaceState(null, '', '/admin/people/teams');
    act(() => root.render(<OrganizationScreen organizationId={ORG} userId={USER} context={context} />));
    await settle();
    openSection('people', 'teams');
    await settle();
    expect(reads()).toContain(`/api/admin/v1/organizations/${ORG}/model-access/teams/${TEAM}`);
    expect(container.querySelector('.model-access')?.textContent).toContain('All models');
  });

  it('opens a member’s list from the members table', async () => {
    history.replaceState(null, '', '/admin/people/members');
    act(() => root.render(<OrganizationScreen organizationId={ORG} userId={USER} context={context} />));
    await settle();
    openSection('people', 'members');
    await settle();
    expect(reads()).toHaveLength(0);
    await click('Models');
    expect(reads()).toContain(`/api/admin/v1/organizations/${ORG}/model-access/users/${USER}`);
    expect(document.body.textContent).toContain('applies to the service accounts this person owns');
  });
});
