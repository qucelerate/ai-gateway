import React, { useEffect, useId, useRef, useState } from 'react';
import { allPages, api, newIdempotencyKey, type ApiProblem, type CatalogDeployment, type CatalogRoute, type ModelAccess, type ModelAccessScope } from './api';
import { ActionError, loadFailed, type SignIn } from './screen-feedback';
import { Button, InlineError, Message, TextInput } from './ui';

// The aliases a team, service account, API key or user may call (D-056).

/** Mirrors the server's checks, so a bad entry is caught before Save. */
const MAX_ENTRIES = 200;
const MAX_BYTES = 255;
/** Catalog aliases offered as buttons; the rest are suggested as you type. */
const OFFERED = 30;

function entryError(entry: string, entries: string[]): string | null {
  if (!entry) return 'Enter an alias or a pattern.';
  if (/\s/.test(entry)) return 'An alias or pattern has no spaces.';
  if (new TextEncoder().encode(entry).length > MAX_BYTES) return `At most ${MAX_BYTES} bytes.`;
  if (entries.includes(entry)) return 'Already in the list.';
  if (entries.length >= MAX_ENTRIES) return `A list holds at most ${MAX_ENTRIES} entries.`;
  return null;
}

/** The aliases the organization's active release routes, to choose from;
 * empty without a release. */
async function catalogAliases(organizationId: string): Promise<string[]> {
  const deployments = await allPages<CatalogDeployment, Awaited<ReturnType<typeof api.listDeployments>>>(token =>
    api.listDeployments(organizationId, { page_size: 100, page_token: token }));
  const releaseId = deployments.first.release_id;
  if (!releaseId) return [];
  const routes = await allPages<CatalogRoute, Awaited<ReturnType<typeof api.listRoutes>>>(token =>
    api.listRoutes(organizationId, releaseId, { page_size: 100, page_token: token }));
  return [...new Set(routes.items.map(route => route.alias))].sort();
}

const scopeNames: Record<ModelAccessScope, string> = { team: 'team', 'service-account': 'service account', 'api-key': 'API key', user: 'user' };

type Props = SignIn & {
  organizationId: string;
  scope: ModelAccessScope;
  scopeId: string;
  /** False for a role without `budget_write`: the list is shown, not changed. */
  canChange: boolean;
};

/** A scope's model access: all models, or the aliases and patterns it may
 * call; owners and admins can edit or remove the list. */
export function ModelAccessEditor({ organizationId, scope, scopeId, canChange, ...signIn }: Props) {
  const [access, setAccess] = useState<ModelAccess | null | undefined>(undefined);
  const [loadProblem, setLoadProblem] = useState<ApiProblem | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [editing, setEditing] = useState<string[] | null>(null);
  const [confirming, setConfirming] = useState<'empty' | 'remove' | null>(null);
  const [problem, setProblem] = useState<ApiProblem | null>(null);
  const [submitting, setSubmitting] = useState(false);
  // One key per change: a retry of the same change replays, not repeats.
  const key = useRef(newIdempotencyKey());
  const headingId = useId();

  useEffect(() => {
    let current = true;
    setAccess(undefined);
    setLoadProblem(null);
    setEditing(null);
    setConfirming(null);
    api.getModelAccess(organizationId, scope, scopeId).then(
      value => { if (current) setAccess(value); },
      caught => { if (current) setLoadProblem((caught as { problem?: ApiProblem }).problem ?? loadFailed('The model access could not be loaded.')); },
    );
    return () => { current = false; };
  }, [organizationId, scope, scopeId, attempt]);

  // A role without `budget_read` (a team admin) has nothing to see here.
  if (loadProblem?.status === 403) return null;

  const startChange = () => {
    key.current = newIdempotencyKey();
    setProblem(null);
  };
  const finish = (next: ModelAccess | null) => {
    setAccess(next);
    setEditing(null);
    setConfirming(null);
  };
  const run = async (change: () => Promise<ModelAccess | null>) => {
    setProblem(null);
    setSubmitting(true);
    try {
      finish(await change());
    } catch (caught) {
      setConfirming(null);
      setProblem((caught as { problem?: ApiProblem }).problem ?? loadFailed('The model access could not be changed.'));
    } finally {
      setSubmitting(false);
    }
  };
  const save = (aliases: string[]) => run(async () => (await api.setModelAccess(organizationId, scope, scopeId, aliases, access ?? null, key.current)).data);
  const remove = () => run(async () => {
    if (access) await api.deleteModelAccess(organizationId, access, key.current);
    return null;
  });

  return (
    <section className="model-access" aria-labelledby={headingId}>
      <div className="section-header">
        <h4 id={headingId}>Model access</h4>
        {canChange && access !== undefined && editing === null && confirming === null && (
          <div className="row-actions">
            <Button variant="ghost" type="button" onClick={() => { startChange(); setEditing(access?.aliases ?? []); }}>{access ? 'Edit' : 'Limit models'}</Button>
            {access && <Button variant="ghost" type="button" onClick={() => { startChange(); setConfirming('remove'); }}>Remove limit</Button>}
          </div>
        )}
      </div>
      <p className="hint">A request needs to pass every list that applies to it: its key’s, its service account’s, that account’s team’s and its owner’s.</p>
      {loadProblem && (
        <Message kind="error">The model access could not be loaded. <button type="button" className="inline-action" onClick={() => setAttempt(count => count + 1)}>Try again</button></Message>
      )}
      {access === undefined && !loadProblem && <p role="status">Loading model access…</p>}
      {access !== undefined && editing === null && <AccessSummary access={access} />}
      {editing !== null && (
        <AccessForm
          organizationId={organizationId}
          entries={editing}
          onChange={setEditing}
          submitting={submitting && confirming === null}
          onCancel={() => { setEditing(null); setProblem(null); }}
          onSave={() => {
            // An empty list permits nothing: say so before saving it.
            if (editing.length === 0) setConfirming('empty');
            else void save(editing);
          }}
          disabled={confirming !== null}
        />
      )}
      {confirming === 'empty' && (
        <Message kind="warning">
          With an empty list this {scopeNames[scope]} can call no model, and its requests are refused (<code>model_not_permitted</code>).{' '}
          <Button variant="danger" type="button" loading={submitting} onClick={() => void save([])}>Save empty list</Button>{' '}
          <Button variant="ghost" type="button" disabled={submitting} onClick={() => setConfirming(null)}>Cancel</Button>
        </Message>
      )}
      {confirming === 'remove' && (
        <Message kind="warning">
          Without a list this {scopeNames[scope]} adds no limit: it may call every model the other lists that apply allow.{' '}
          <Button variant="danger" type="button" loading={submitting} onClick={() => void remove()}>Remove limit</Button>{' '}
          <Button variant="ghost" type="button" disabled={submitting} onClick={() => setConfirming(null)}>Cancel</Button>
        </Message>
      )}
      <ActionError problem={problem} action="change model access" {...signIn} />
    </section>
  );
}

function AccessSummary({ access }: { access: ModelAccess | null }) {
  if (!access) return <p>All models</p>;
  if (access.aliases.length === 0) return <p><strong>No models</strong> <span className="muted">· every request is refused</span></p>;
  return (
    <ul className="model-access-list" aria-label="Permitted models">
      {access.aliases.map(alias => <li key={alias}><code>{alias}</code></li>)}
    </ul>
  );
}

function AccessForm({ organizationId, entries, onChange, onSave, onCancel, submitting, disabled }: {
  organizationId: string;
  entries: string[];
  onChange: (entries: string[]) => void;
  onSave: () => void;
  onCancel: () => void;
  submitting: boolean;
  disabled: boolean;
}) {
  const [aliases, setAliases] = useState<string[] | null>(null);
  const [aliasesProblem, setAliasesProblem] = useState<ApiProblem | null>(null);
  const [draft, setDraft] = useState('');
  const [error, setError] = useState<string | null>(null);
  const listId = useId();
  useEffect(() => {
    let current = true;
    catalogAliases(organizationId).then(
      value => { if (current) setAliases(value); },
      // Patterns and aliases can still be typed.
      caught => { if (current) setAliasesProblem((caught as { problem?: ApiProblem }).problem ?? loadFailed('The catalog’s aliases could not be loaded.')); },
    );
    return () => { current = false; };
  }, [organizationId]);

  const add = (entry: string) => {
    const problem = entryError(entry, entries);
    setError(problem);
    if (problem) return;
    onChange([...entries, entry]);
    setDraft('');
  };
  const unused = (aliases ?? []).filter(alias => !entries.includes(alias));
  // A large catalog is found by typing; the first few are a click away.
  const offered = unused.slice(0, OFFERED);

  return (
    <form onSubmit={event => { event.preventDefault(); onSave(); }}>
      {entries.length === 0
        ? <p className="muted">No models yet. Add aliases from the catalog, or patterns such as <code>claude-*</code>.</p>
        : (
          <ul className="model-access-list" aria-label="Chosen models">
            {entries.map(entry => (
              <li key={entry}>
                <code>{entry}</code>{' '}
                <button type="button" className="inline-action" aria-label={`Remove ${entry}`} disabled={disabled} onClick={() => onChange(entries.filter(other => other !== entry))}>Remove</button>
              </li>
            ))}
          </ul>
        )}
      <div className="model-access-add">
        <TextInput
          aria-label="Alias or pattern"
          placeholder="Alias, or a pattern such as claude-*"
          list={listId}
          value={draft}
          disabled={disabled}
          onChange={event => { setDraft(event.target.value); setError(null); }}
          // Enter adds the entry; Save is a button.
          onKeyDown={event => { if (event.key === 'Enter') { event.preventDefault(); add(draft.trim()); } }}
        />
        <datalist id={listId}>
          {unused.map(alias => <option key={alias} value={alias} />)}
        </datalist>
        <Button variant="ghost" type="button" disabled={disabled} onClick={() => add(draft.trim())}>Add</Button>
      </div>
      {error && <p className="field-error" role="alert">{error}</p>}
      {aliasesProblem && <InlineError problem={aliasesProblem} />}
      {offered.length > 0 && (
        <p className="hint">
          From the catalog{unused.length > offered.length ? ` (type to find the other ${unused.length - offered.length})` : ''}:{' '}
          {offered.map(alias => (
            <React.Fragment key={alias}>
              <button type="button" className="inline-action" aria-label={`Add ${alias}`} disabled={disabled} onClick={() => add(alias)}>{alias}</button>{' '}
            </React.Fragment>
          ))}
        </p>
      )}
      <div className="dialog-actions">
        <Button variant="ghost" type="button" onClick={onCancel} disabled={submitting || disabled}>Cancel</Button>
        <Button type="submit" loading={submitting} disabled={disabled}>Save</Button>
      </div>
    </form>
  );
}
