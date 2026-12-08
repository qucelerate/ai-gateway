import React, { useEffect, useRef, useState } from 'react';
import {
  api,
  newIdempotencyKey,
  type ApiProblem,
  type CacheEntry,
  type CacheEntryPage,
  type CacheMode,
  type CachePolicy,
  type CachePolicyInput,
  type CacheScope,
} from './api';
import { formatCount } from './money';
import { cacheInput, type CacheAliasValues } from './policy-forms';
import { ActionError, ReportError, loadFailed, type SignIn } from './screen-feedback';
import { Badge, Button, CheckOption, Dialog, EmptyState, FormField, LoadMore, Message, Select, TextInput, formatDate, uuidHint } from './ui';

// The Caching section of Policies (D-045): which aliases' chat answers the
// gateway reuses, and the entries it holds. Modelled on Tracing: a cache
// holds answers, so changing it takes the same permission.

type Props = SignIn & { organizationId: string; canChange: boolean };

export const cacheModes: [CacheMode, string, string][] = [
  ['exact', 'Exact', 'Only the same request: the same messages, tools and parameters.'],
  ['semantic', 'Semantic', 'The same request, or one whose last user message is close enough in meaning.'],
];
export const cacheScopes: [CacheScope, string][] = [
  ['organization', 'Whole organization'],
  ['service_account', 'Each service account'],
  ['end_user', 'Each end user'],
];
const reasons: Record<string, string> = {
  expired: 'Expired',
  invalidated: 'Invalidated',
  marked_wrong: 'Marked wrong',
  policy: 'Policy changed',
};

export const rowValues = (policy: CachePolicy): CacheAliasValues[] =>
  policy.aliases.map(alias => {
    const threshold = alias.similarity_threshold.toFixed(2);
    const ttlMinutes = String(Math.max(1, Math.round(alias.ttl_seconds / 60)));
    return {
      alias: alias.alias,
      mode: alias.mode,
      threshold,
      ttlMinutes,
      scope: alias.scope,
      sampled: alias.sampled_requests,
      saved: { threshold: [threshold, alias.similarity_threshold], ttl: [ttlMinutes, alias.ttl_seconds] },
    };
  });
const newRow = (): CacheAliasValues => ({ alias: '', mode: 'exact', threshold: '0.95', ttlMinutes: '1440', scope: 'organization', sampled: false });

type Values = { enabled: boolean; embeddingAlias: string; aliases: CacheAliasValues[] };
type Errors = { embedding?: string; form?: string; rows?: Record<number, string> };

export function Caching({ organizationId, canChange, ...signIn }: Props) {
  return (
    <>
      <CachePolicyForm organizationId={organizationId} canChange={canChange} {...signIn} />
      <CacheEntries organizationId={organizationId} canChange={canChange} {...signIn} />
    </>
  );
}

function CachePolicyForm({ organizationId, canChange, ...signIn }: Props) {
  const [policy, setPolicy] = useState<CachePolicy | null>(null);
  const [loadProblem, setLoadProblem] = useState<ApiProblem | null>(null);
  const [attemptLoad, setAttemptLoad] = useState(0);
  const keepEdits = useRef(false);
  const [values, setValues] = useState<Values>({ enabled: false, embeddingAlias: '', aliases: [] });
  const [errors, setErrors] = useState<Errors>({});
  const [confirming, setConfirming] = useState<CachePolicyInput | null>(null);
  const [problem, setProblem] = useState<ApiProblem | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [saved, setSaved] = useState(false);
  const attempt = useRef<{ body: string; key: string } | null>(null);
  useEffect(() => {
    let current = true;
    setLoadProblem(null);
    api.cachePolicy(organizationId).then(
      value => {
        if (!current) return;
        setPolicy(value);
        if (keepEdits.current) {
          keepEdits.current = false;
          setProblem(null);
          attempt.current = null;
        } else {
          setValues({ enabled: value.enabled, embeddingAlias: value.embedding_alias ?? '', aliases: rowValues(value) });
        }
      },
      caught => { if (current) setLoadProblem((caught as { problem?: ApiProblem }).problem ?? loadFailed('The cache policy could not be loaded.')); },
    );
    return () => { current = false; };
  }, [organizationId, attemptLoad]);
  if (loadProblem) return <ReportError problem={loadProblem} what="cache policy" onRetry={() => setAttemptLoad(value => value + 1)} {...signIn} />;
  if (!policy) return <Message kind="info">Loading cache policy…</Message>;

  const change = (next: Partial<Values>) => {
    setSaved(false);
    setValues(previous => ({ ...previous, ...next }));
  };
  const changeRow = (index: number, next: Partial<CacheAliasValues>) =>
    change({ aliases: values.aliases.map((row, at) => (at === index ? { ...row, ...next } : row)) });
  const save = async (next: CachePolicyInput) => {
    const body = JSON.stringify(next);
    if (attempt.current?.body !== body) attempt.current = { body, key: newIdempotencyKey() };
    setProblem(null);
    setSubmitting(true);
    try {
      const { data } = await api.setCachePolicy(organizationId, next, policy.version, attempt.current.key);
      attempt.current = null;
      setPolicy(data);
      setConfirming(null);
      setSaved(true);
    } catch (caught) {
      setProblem((caught as { problem?: ApiProblem }).problem ?? loadFailed('The cache policy could not be saved.'));
    } finally {
      setSubmitting(false);
    }
  };
  const submit = (event: React.FormEvent) => {
    event.preventDefault();
    setSaved(false);
    const built = cacheInput(values);
    if ('errors' in built) {
      setErrors(built.errors);
      return;
    }
    setErrors({});
    // Turning the cache off, or dropping an alias, ends entries at once.
    const kept = new Set(built.policy.enabled ? built.policy.aliases.map(row => row.alias) : []);
    if (policy.enabled && policy.aliases.some(row => !kept.has(row.alias))) setConfirming(built.policy);
    else void save(built.policy);
  };
  const dropped = confirming
    ? (confirming.enabled ? policy.aliases.filter(row => !confirming.aliases.some(next => next.alias === row.alias)).map(row => row.alias) : null)
    : [];
  return (
    <div className="cds--tile detail-panel">
      <div className="detail-header">
        <div>
          <h3>Response caching</h3>
          <p className="meta">
            Answer repeated chat requests from earlier answers instead of calling a provider. A cached answer is charged nothing, still counts against rate limits and needs room in the budget, and shows as a cache hit in usage and traces. Answers are kept encrypted and never shared outside this organization.
          </p>
        </div>
      </div>
      <form onSubmit={submit} className="policy-form">
        <fieldset className="plain-fieldset" disabled={submitting || !canChange}>
          <CheckOption checked={values.enabled} onChange={event => change({ enabled: event.target.checked })}>Cache responses for the aliases below</CheckOption>
          {values.enabled && (
            <>
              <FormField label="Embedding alias" htmlFor="cache-embedding" hint="The alias whose embeddings route embeds requests for semantic matching. Each embedding is an ordinary, charged embeddings request." error={errors.embedding}>
                <TextInput id="cache-embedding" value={values.embeddingAlias} placeholder="embed-default" onChange={event => change({ embeddingAlias: event.target.value })} />
              </FormField>
              {values.aliases.length ? values.aliases.map((row, index) => (
                <fieldset className="plain-fieldset" key={index}>
                  <legend>{row.alias.trim() || `Alias ${index + 1}`}</legend>
                  <FormField label="Alias" htmlFor={`cache-alias-${index}`}>
                    <TextInput id={`cache-alias-${index}`} value={row.alias} onChange={event => changeRow(index, { alias: event.target.value })} />
                  </FormField>
                  <FormField label="Match" htmlFor={`cache-mode-${index}`} hint={cacheModes.find(([mode]) => mode === row.mode)?.[2]}>
                    <Select id={`cache-mode-${index}`} value={row.mode} onChange={event => changeRow(index, { mode: event.target.value as CacheMode })}>
                      {cacheModes.map(([mode, label]) => <option key={mode} value={mode}>{label}</option>)}
                    </Select>
                  </FormField>
                  {row.mode === 'semantic' && (
                    <FormField label="Least similarity" htmlFor={`cache-threshold-${index}`} hint="0.80 to 1.00. Higher answers fewer requests from the cache, and fewer wrongly.">
                      <TextInput id={`cache-threshold-${index}`} inputMode="decimal" value={row.threshold} onChange={event => changeRow(index, { threshold: event.target.value })} />
                    </FormField>
                  )}
                  <FormField label="Keep answers (minutes)" htmlFor={`cache-ttl-${index}`} hint="1 to 43,200 minutes (30 days).">
                    <TextInput id={`cache-ttl-${index}`} inputMode="numeric" value={row.ttlMinutes} onChange={event => changeRow(index, { ttlMinutes: event.target.value })} />
                  </FormField>
                  <FormField label="Shared by" htmlFor={`cache-scope-${index}`} hint="Answers are never shared outside this organization.">
                    <Select id={`cache-scope-${index}`} value={row.scope} onChange={event => changeRow(index, { scope: event.target.value as CacheScope })}>
                      {cacheScopes.map(([scope, label]) => <option key={scope} value={scope}>{label}</option>)}
                    </Select>
                  </FormField>
                  <CheckOption checked={row.sampled} onChange={event => changeRow(index, { sampled: event.target.checked })}>Also cache requests whose temperature is not 0</CheckOption>
                  {errors.rows?.[index] && <Message kind="error">{errors.rows[index]}</Message>}
                  <div className="dialog-actions">
                    <Button type="button" variant="ghost" onClick={() => change({ aliases: values.aliases.filter((_, at) => at !== index) })}>Remove alias</Button>
                  </div>
                </fieldset>
              )) : <p className="meta">No aliases are cached yet.</p>}
              {errors.form && <Message kind="error">{errors.form}</Message>}
              <div><Button type="button" variant="ghost" onClick={() => change({ aliases: [...values.aliases, newRow()] })}>Add alias</Button></div>
            </>
          )}
        </fieldset>
        {!confirming && problem?.code === 'version_conflict' && (
          <Message kind="error">
            Someone changed the cache policy since you opened it.{' '}
            <button type="button" className="inline-action" onClick={() => { keepEdits.current = true; setAttemptLoad(value => value + 1); }}>Load the current policy</button>; your edits are kept.
          </Message>
        )}
        {!confirming && problem?.code !== 'version_conflict' && <ActionError problem={problem} action="change the cache policy" {...signIn} />}
        {saved && <Message kind="success">Cache policy saved.</Message>}
        {canChange
          ? <div className="dialog-actions"><Button type="submit" loading={submitting && !confirming}>Save policy</Button></div>
          : <p className="meta">Your role can view the cache policy but not change it.</p>}
      </form>
      {policy.updated_at && <p className="meta">Last changed {formatDate(policy.updated_at)}.</p>}
      {confirming && (
        <Dialog open alert onClose={() => { if (!submitting) setConfirming(null); }} title="End cached answers?">
          <div className="dialog-body">
            <p>
              {dropped === null
                ? 'Turning the cache off ends every cached answer now. Requests go to their providers again.'
                : `Removing ${dropped.join(', ')} ends its cached answers now.`}
            </p>
          </div>
          <ActionError problem={problem} action="change the cache policy" {...signIn} />
          <div className="dialog-actions">
            <Button variant="ghost" onClick={() => setConfirming(null)} disabled={submitting}>Cancel</Button>
            <Button variant="danger" onClick={() => void save(confirming)} loading={submitting}>Save and end answers</Button>
          </div>
        </Dialog>
      )}
    </div>
  );
}

function CacheEntries({ organizationId, canChange, ...signIn }: Props) {
  const [alias, setAlias] = useState('');
  const [includeDeleted, setIncludeDeleted] = useState(false);
  const [page, setPage] = useState<CacheEntryPage | null>(null);
  const [loading, setLoading] = useState(false);
  const [loadProblem, setLoadProblem] = useState<ApiProblem | null>(null);
  const [reload, setReload] = useState(0);
  const [ending, setEnding] = useState<{ entry: CacheEntry } | { alias: string | null } | null>(null);
  const [problem, setProblem] = useState<ApiProblem | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const attempt = useRef<{ target: string; key: string } | null>(null);
  // Each first page starts a generation; a response from an older one (a
  // filter since changed, or its "Load more") is ignored.
  const generation = useRef(0);
  const load = async (before: string | null) => {
    const mine = before ? generation.current : ++generation.current;
    setLoading(true);
    setLoadProblem(null);
    try {
      const next = await api.cacheEntries(organizationId, { alias: alias || undefined, includeDeleted, before });
      if (mine !== generation.current) return;
      setPage(previous => (before && previous ? { ...next, items: [...previous.items, ...next.items] } : next));
    } catch (caught) {
      if (mine !== generation.current) return;
      setLoadProblem((caught as { problem?: ApiProblem }).problem ?? loadFailed('Cached entries could not be loaded.'));
    } finally {
      if (mine === generation.current) setLoading(false);
    }
  };
  useEffect(() => { void load(null); }, [organizationId, alias, includeDeleted, reload]); // eslint-disable-line react-hooks/exhaustive-deps

  const end = async () => {
    if (!ending) return;
    const target = 'entry' in ending ? `entry:${ending.entry.id}` : `alias:${ending.alias ?? ''}`;
    if (attempt.current?.target !== target) attempt.current = { target, key: newIdempotencyKey() };
    setProblem(null);
    setSubmitting(true);
    try {
      const result = 'entry' in ending
        ? await api.markCacheEntryWrong(organizationId, ending.entry.id, attempt.current.key)
        : await api.invalidateCache(organizationId, ending.alias, attempt.current.key);
      attempt.current = null;
      setEnding(null);
      setNotice('entry' in ending ? 'The entry was marked wrong; its answer was cleared.' : `${formatCount(result.invalidated)} cached ${result.invalidated === 1 ? 'answer' : 'answers'} ended.`);
      setReload(value => value + 1);
    } catch (caught) {
      setProblem((caught as { problem?: ApiProblem }).problem ?? loadFailed('The cache could not be changed.'));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="cds--tile detail-panel">
      <div className="detail-header">
        <div>
          <h3>Cached answers</h3>
          <p className="meta">Newest first. The answers themselves are never shown here; the request that produced one is under Traces by its request ID.</p>
        </div>
        {canChange && <Button type="button" variant="ghost" onClick={() => { setProblem(null); setEnding({ alias: alias || null }); }}>{alias ? `Invalidate ${alias}` : 'Invalidate all'}</Button>}
      </div>
      {page && page.aliases.length > 0 && (
        <table className="cds--data-table cds--data-table--sm">
          <thead><tr><th>Alias</th><th>Live answers</th><th>Hits served</th></tr></thead>
          <tbody>
            {page.aliases.map(row => (
              <tr key={row.alias}><td>{row.alias}</td><td>{formatCount(row.live_entries)}</td><td>{formatCount(row.hits)}</td></tr>
            ))}
          </tbody>
        </table>
      )}
      <div className="policy-form">
        <FormField label="Alias" htmlFor="cache-filter-alias">
          <Select id="cache-filter-alias" value={alias} onChange={event => setAlias(event.target.value)}>
            <option value="">All aliases</option>
            {(page?.aliases ?? []).map(row => <option key={row.alias} value={row.alias}>{row.alias}</option>)}
          </Select>
        </FormField>
        <CheckOption checked={includeDeleted} onChange={event => setIncludeDeleted(event.target.checked)}>Show ended answers</CheckOption>
      </div>
      {notice && <Message kind="success">{notice}</Message>}
      {loadProblem && <ReportError problem={loadProblem} what="cached entries" onRetry={() => setReload(value => value + 1)} {...signIn} />}
      {page && !page.items.length && <EmptyState title="No cached answers" text="Answers appear here once a cached alias serves a request." />}
      {page && page.items.length > 0 && (
        <table className="cds--data-table cds--data-table--sm" aria-label="Cached answers">
          <thead>
            <tr><th>Entry</th><th>Alias</th><th>Shared by</th><th>Hits</th><th>Written</th><th>Expires</th><th>State</th>{canChange && <th><span className="sr-only">Actions</span></th>}</tr>
          </thead>
          <tbody>
            {page.items.map(entry => (
              <tr key={entry.id}>
                <td className="mono" title={entry.id}>{uuidHint(entry.id)}</td>
                <td>{entry.alias}{entry.semantic ? ' · semantic' : ''}</td>
                <td>{cacheScopes.find(([scope]) => scope === entry.scope)?.[1] ?? entry.scope}{entry.service_account_id ? ` · ${uuidHint(entry.service_account_id)}` : ''}</td>
                <td>{formatCount(entry.hits)}</td>
                <td>{formatDate(entry.created_at)}</td>
                <td>{formatDate(entry.expires_at)}</td>
                <td>{entry.deleted_at ? <Badge kind="neutral">{reasons[entry.deleted_reason ?? ''] ?? 'Ended'}</Badge> : <Badge kind="success">Live</Badge>}</td>
                {canChange && (
                  <td>{!entry.deleted_at && <Button type="button" variant="ghost" onClick={() => { setProblem(null); setEnding({ entry }); }}>Mark wrong</Button>}</td>
                )}
              </tr>
            ))}
          </tbody>
        </table>
      )}
      <LoadMore hasMore={Boolean(page?.next_before)} loading={loading} onClick={() => void load(page?.next_before ?? null)} />
      {ending && (
        <Dialog open alert onClose={() => { if (!submitting) setEnding(null); }} title={'entry' in ending ? 'Mark this answer wrong?' : 'Invalidate cached answers?'}>
          <div className="dialog-body">
            <p>
              {'entry' in ending
                ? `Entry ${uuidHint(ending.entry.id)} of ${ending.entry.alias} stops answering now and its stored answer is cleared. The next matching request goes to the provider.`
                : `Every live cached answer${ending.alias ? ` of ${ending.alias}` : ''} stops answering now and its stored answer is cleared.`}
            </p>
          </div>
          <ActionError problem={problem} action="change the cache" {...signIn} />
          <div className="dialog-actions">
            <Button variant="ghost" onClick={() => setEnding(null)} disabled={submitting}>Cancel</Button>
            <Button variant="danger" onClick={() => void end()} loading={submitting}>{'entry' in ending ? 'Mark wrong' : 'Invalidate'}</Button>
          </div>
        </Dialog>
      )}
    </div>
  );
}
