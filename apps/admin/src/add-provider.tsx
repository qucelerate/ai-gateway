import React, { useEffect, useRef, useState } from 'react';
import {
  api,
  type CatalogOperation,
  type CatalogRelease,
  type PriceObservation,
  type ProviderAccount,
  type ProviderFamily,
  type Verification,
  type VerifiedModel,
} from './api';
import {
  addProvider,
  choiceProblem,
  derived,
  fromObservation,
  newChoice,
  offeredOperations,
  withListedCapabilities,
  withListedPrice,
  perMillion,
  pricesCacheWrite,
  pricesReasoning,
  publishesNoPriceList,
  takesTools,
  type ModelChoice,
} from './add-provider-form';
import { conflictMessage, useCatalogChange } from './catalog-change';
import { ActionError, type SignIn } from './screen-feedback';
import { Button, FormField, TextInput, CheckOption, Message } from './ui';
import { ImageOptionsEditor } from './image-options-editor';
import { AudioPricesEditor } from './audio-prices-editor';
import { hearsAudio } from './audio-prices';
import { RealtimeLimitsEditor } from './realtime-limits-editor';
import { REALTIME_OUTPUT_TOKENS, takesToolDefinitions } from './realtime-limits';

const operationLabels: Record<CatalogOperation, string> = { chat: 'Chat', chat_stream: 'Streamed chat', embeddings: 'Embeddings', chat_batch: 'Chat batch', embeddings_batch: 'Embeddings batch', image_generation: 'Image generation', transcription: 'Transcription', speech: 'Speech', realtime: 'Realtime voice' };
const SHOWN = 100;

/** An account Add provider can add: its catalog name and family, what
 * verifying its connection listed, and how its models are marked when
 * listed with another account's. */
export type AddSource = { accountKey: string; family: ProviderFamily; verification: Verification; label?: string };

/**
 * Add provider: the verified connection's account joins the catalog with
 * the models chosen from what verification listed, their prices and their
 * aliases. The new release is the active one plus this account; it is
 * created and then activated, so requests can use it at once.
 */
export function AddProvider({ organizationId, sources, onAdded, ...signIn }: SignIn & {
  organizationId: string;
  /** The accounts to add, each with what verifying it listed: usually one,
   * or Bedrock with its OpenAI-compatible endpoint, added together as one
   * connection (its models listed once, each under the account serving it). */
  sources: AddSource[];
  /** Called once the release is active, with what was added and the
   * accounts it declares, so the connection can be saved for them at once. */
  onAdded: (summary: string, accounts: ProviderAccount[], models: Record<string, string[]>) => void;
}) {
  // Each listed model, with the source serving it; a model listed twice is
  // offered by the first source that lists it.
  const listed: { model: VerifiedModel; source: AddSource }[] = [];
  for (const source of sources) {
    for (const model of source.verification.models ?? []) {
      // A model only a profile calls is offered through its profiles (a
      // call to its own identifier is refused), and an endpoint serving
      // what the gateway does not call is not offered at all.
      if (model.availability === 'profile_only' || model.availability === 'endpoint_only') continue;
      if (!listed.some(entry => entry.model.model === model.model)) listed.push({ model, source });
    }
  }
  const models = listed.map(entry => entry.model);
  const sourceOf = (model: string) => listed.find(entry => entry.model.model === model)?.source ?? sources[0];
  const accountKeys = sources.map(source => source.accountKey).join(' and ');
  const [filter, setFilter] = useState('');
  const [choices, setChoices] = useState<ModelChoice[]>([]);
  const [added, setAdded] = useState<CatalogRelease | null>(null);
  const change = useCatalogChange(organizationId);
  const { submitting, problem, invalid } = change;
  const body = JSON.stringify([sources.map(source => [source.accountKey, source.family]), choices]);
  // Changed choices are a new release.
  useEffect(() => change.reset(), [body]); // eslint-disable-line react-hooks/exhaustive-deps

  const shown = models.filter(model => model.model.toLowerCase().includes(filter.trim().toLowerCase()));
  const chosen = (model: string) => choices.some(choice => choice.model === model);
  // A chosen model starts at its defaults: its id as alias, what its
  // listing says it supports (else the family's operations for its name),
  // and the price verification found published for it, so it needs no
  // editing unless no source prices it.
  const fresh = (model: string) => {
    const { family } = sourceOf(model);
    const found = models.find(entry => entry.model === model);
    const choice = found ? withListedCapabilities(newChoice(family, model), family, found) : newChoice(family, model);
    return found?.price ? withListedPrice(choice, found.price) : choice;
  };
  const toggle = (model: string) => setChoices(current => (
    current.some(choice => choice.model === model)
      ? current.filter(choice => choice.model !== model)
      : [...current, fresh(model)]
  ));
  // Bulk choice works on what the search shows, every match and not only
  // the first SHOWN, and keeps choices made outside it. It takes only the
  // models with a published price, so it needs no editing; a model without
  // one is chosen on its own and given a price.
  // A family with no published prices (Anthropic, OpenAI) has none to
  // choose by: there, every shown model is taken, as before.
  const anyPriced = models.some(model => model.price);
  const priced = anyPriced ? shown.filter(model => model.price) : shown;
  const unpriced = shown.length - priced.length;
  const allPricedChosen = priced.length > 0 && priced.every(model => chosen(model.model));
  const chooseShown = () => setChoices(current => [
    ...current,
    ...priced.filter(model => !current.some(choice => choice.model === model.model)).map(model => fresh(model.model)),
  ]);
  const clearShown = () => setChoices(current => current.filter(choice => !shown.some(model => model.model === choice.model)));
  const update = (next: ModelChoice) => setChoices(current => current.map(choice => (choice.model === next.model ? next : choice)));
  // Only the accounts a chosen model is served by join the catalog.
  const adding = sources
    .map(source => ({ source, picked: choices.filter(choice => sourceOf(choice.model) === source) }))
    .filter(({ picked }) => picked.length > 0);

  const submit = async () => {
    const release = await change.submit(base => {
      let manifest = base;
      const now = new Date();
      for (const { source, picked } of adding) {
        const result = addProvider(manifest, { key: source.accountKey, family: source.family, location: source.verification.region ?? null, choices: picked }, now);
        if ('problem' in result) return result;
        manifest = result.manifest;
      }
      if (!manifest) return { problem: 'Choose at least one model.' };
      manifest.release.version = `${now.toISOString().slice(0, 16)}Z + ${adding.map(({ source }) => source.accountKey).join(' + ')}`.slice(0, 128);
      return manifest;
    });
    if (!release) return;
    setAdded(release);
    const names = adding.map(({ source }) => source.accountKey).join(' and ');
    onAdded(
      `Added ${names} with ${choices.length === 1 ? 'one model' : `${choices.length} models`}; release ${release.version} is active.`,
      adding.map(({ source, picked }) => ({ id: '', release_id: release.id, adapter_instance_key: source.accountKey, family: source.family, deployment_count: picked.length })),
      Object.fromEntries(adding.map(({ source, picked }) => [source.accountKey, picked.map(choice => choice.model)])),
    );
  };

  // Finish says what was added, next to saving the connection for it.
  if (added) return null;
  return (
    <section className="add-provider" aria-labelledby="add-provider-title">
      <h4 id="add-provider-title">Add it as a provider</h4>
      <p className="muted">Choose the models to offer. Each starts with its own name as the alias requests use and its published price, which budgets and usage are charged at; open one to change them now, or change them later under Catalog. A model no price source covers needs a price entered. The catalog’s current release, plus <strong>{accountKeys}</strong>{sources.length > 1 ? ' (each with the models it serves)' : ''}, becomes the active one.</p>
      {models.length === 0
        ? <Message kind="info">The connection listed no models, so there is nothing to add yet.</Message>
        : (
          <>
            {/* What a click sends is captured when it starts: nothing can
                change until the server answers. */}
            <fieldset className="plain-fieldset" disabled={submitting}>
              {models.length > 10 && (
                <FormField label="Find a model" htmlFor="add-provider-filter">
                  <TextInput id="add-provider-filter" value={filter} onChange={event => setFilter(event.target.value)} placeholder="claude, gpt-4o, gemini…" />
                </FormField>
              )}
              <div className="model-bulk">
                <Button type="button" variant="ghost" onClick={chooseShown} disabled={priced.length === 0 || allPricedChosen}>
                  {unpriced === 0
                    ? (filter.trim() ? `Select all ${priced.length} matching` : `Select all ${priced.length}`)
                    : `Select all ${priced.length} priced`}
                </Button>
                <Button type="button" variant="ghost" onClick={clearShown} disabled={!shown.some(model => chosen(model.model))}>
                  {filter.trim() ? 'Clear matching' : 'Clear all'}
                </Button>
                <span className="muted">{choices.length === 1 ? 'One model chosen' : `${choices.length} models chosen`}</span>
              </div>
              {unpriced > 0 && (
                <p className="muted">
                  {unpriced === 1 ? 'One model has' : `${unpriced} models have`} no published price per token (an image model priced per image, or one not priced yet). Choose one on its own to enter a price.
                </p>
              )}
              <div className="checkbox-group" role="group" aria-label="Models">
                {shown.slice(0, SHOWN).map(model => (
                  <CheckOption key={model.model} checked={chosen(model.model)} onChange={() => toggle(model.model)}>
                    <code>{model.model}</code>{sourceOf(model.model).label && <span className="muted"> · {sourceOf(model.model).label}</span>}{anyPriced && !model.price && <span className="muted"> · no published price</span>}
                  </CheckOption>
                ))}
              </div>
              {shown.length > SHOWN && <p className="muted">{shown.length - SHOWN} more match; narrow the search.</p>}
              {choices.map(choice => (
                <ChoiceForm key={choice.model} organizationId={organizationId} family={sourceOf(choice.model).family} choice={choice} onChange={update} />
              ))}
            </fieldset>
            {invalid && <Message kind="error">{invalid}</Message>}
            {conflictMessage(problem)
              ? <Message kind="error">{conflictMessage(problem)}</Message>
              : <ActionError problem={problem} action="change the catalog" {...signIn} />}
            <div className="dialog-actions">
              <Button onClick={() => void submit()} loading={submitting} disabled={choices.length === 0 || choices.some(choice => choiceProblem(sourceOf(choice.model).family, choice) !== null)}>
                Add {adding.length > 0 ? adding.map(({ source }) => source.accountKey).join(' and ') : accountKeys} and activate
              </Button>
            </div>
          </>
        )}
    </section>
  );
}

/** One chosen model: its alias, operations and prices. */
function ChoiceForm({ organizationId, family, choice, onChange }: {
  organizationId: string;
  family: ProviderFamily;
  choice: ModelChoice;
  onChange: (choice: ModelChoice) => void;
}) {
  const id = `add-${choice.model.replace(/[^A-Za-z0-9_-]/g, '-')}`;
  const operations = offeredOperations(family);
  const embeddingsOnly = choice.operations.every(operation => operation === 'embeddings');
  const chats = choice.operations.includes('chat');
  const batch = choice.operations.includes('chat_batch');
  const follows = derived(choice);
  const audioOnly = choice.operations.length > 0 && choice.operations.every(operation => operation === 'transcription' || operation === 'speech');
  const realtime = choice.operations.includes('realtime');
  const realtimeOnly = realtime && choice.operations.length === 1;
  const problem = choiceProblem(family, choice);
  const toggle = (operation: CatalogOperation) => onChange({
    ...choice,
    operations: choice.operations.includes(operation)
      ? choice.operations.filter(item => item !== operation)
      : operations.filter(item => item === operation || choice.operations.includes(item)),
  });
  // An edited price is the admin's; an entered cached price is no longer
  // assumed, and a batch price that followed the chat one no longer does.
  const price = (field: 'input' | 'output' | 'cachedInput' | 'cacheWrite' | 'reasoning' | 'batchInput' | 'batchOutput' | 'batchCachedInput', value: string) => onChange({
    ...choice,
    [field]: value,
    source: null,
    cachedAssumed: field === 'cachedInput' ? false : choice.cachedAssumed,
  });
  // Collapsed to a summary at its defaults; open from the start only when
  // it needs something (no published price).
  const [initiallyOpen] = useState(() => problem !== null);
  const summary = problem
    ? 'needs a price'
    : choice.source
      ? `${choice.input} in / ${choice.output} out ${choice.currency} per million, from ${choice.source.item}`
      : `${choice.input} in / ${choice.output} out ${choice.currency} per million`;
  return (
    <details className="add-provider-model" open={initiallyOpen}>
      <summary>
        <code>{choice.model}</code>{choice.alias !== choice.model && <> as <code>{choice.alias}</code></>}{' '}
        <span className={problem ? 'choice-needs' : 'muted'}>{summary}</span>
      </summary>
    <fieldset className="plain-fieldset">
      <legend className="sr-only">{choice.model}</legend>
      <FormField label="Alias" htmlFor={`${id}-alias`} hint="The model name requests send.">
        <TextInput id={`${id}-alias`} value={choice.alias} onChange={event => onChange({ ...choice, alias: event.target.value })} />
      </FormField>
      <div className="checkbox-group" role="group" aria-label={`${choice.model} operations`}>
        {operations.map(operation => (
          <CheckOption key={operation} checked={choice.operations.includes(operation)} onChange={() => toggle(operation)}>{operationLabels[operation]}</CheckOption>
        ))}
      </div>
      {choice.operations.some(takesToolDefinitions) && (
        <CheckOption id={`${id}-tools`} checked={choice.tools} onChange={() => onChange({ ...choice, tools: !choice.tools })}>
          Tool calling: takes tool definitions and returns tool calls
        </CheckOption>
      )}
      {choice.operations.some(takesTools) && (
        <CheckOption id={`${id}-images`} checked={choice.images} onChange={() => onChange({ ...choice, images: !choice.images })}>
          Images: reads images sent in chat messages
        </CheckOption>
      )}
      {choice.operations.some(operation => takesTools(operation) && hearsAudio(family, choice.model, operation)) && (
        <CheckOption id={`${id}-audio-input`} checked={choice.audioInput} onChange={() => onChange({ ...choice, audioInput: !choice.audioInput })}>
          Audio: hears audio clips sent in chat messages
        </CheckOption>
      )}
      {publishesNoPriceList(family)
        ? <p className="muted">Anthropic and OpenAI publish no machine-readable price list: enter the model’s list price.</p>
        : <PriceLookup organizationId={organizationId} model={choice.model} onUse={observation => onChange(fromObservation(choice, observation))} />}
      <div className="form-grid">
        <FormField label={`Input, ${choice.currency} per 1M tokens`} htmlFor={`${id}-input`} hint={audioOnly ? 'Text tokens; blank or 0 for a model priced per minute or per character only.' : realtimeOnly ? 'Text tokens; blank or 0 when only audio input is priced.' : undefined}>
          <TextInput id={`${id}-input`} inputMode="decimal" value={choice.input} onChange={event => price('input', event.target.value)} />
        </FormField>
        {!embeddingsOnly && (
          <FormField label={`Output, ${choice.currency} per 1M tokens`} htmlFor={`${id}-output`} hint={choice.operations.includes('image_generation') ? 'Image output tokens too; blank or 0 for a model priced per image only.' : audioOnly ? 'Blank or 0 for a model priced per minute or per character only.' : realtimeOnly ? 'Text tokens; blank or 0 when only audio output is priced.' : undefined}>
            <TextInput id={`${id}-output`} inputMode="decimal" value={choice.output} onChange={event => price('output', event.target.value)} />
          </FormField>
        )}
        <FormField label={`Cached input, ${choice.currency} per 1M tokens`} htmlFor={`${id}-cached`} hint={family === 'anthropic' ? 'Cache reads: 0.1 times input on most models, less on some (see Anthropic’s pricing).' : undefined}>
          <TextInput id={`${id}-cached`} inputMode="decimal" value={choice.cachedInput} onChange={event => price('cachedInput', event.target.value)} />
        </FormField>
        {!embeddingsOnly && pricesCacheWrite(family) && (
          <FormField label={`Cache write, ${choice.currency} per 1M tokens`} htmlFor={`${id}-cache-write`} hint="Five-minute cache writes cost 1.25 times input; follows that until you change it.">
            <TextInput id={`${id}-cache-write`} inputMode="decimal" value={follows.cacheWrite} onChange={event => price('cacheWrite', event.target.value)} />
          </FormField>
        )}
        {chats && pricesReasoning(family) && (
          <FormField label={`Reasoning, ${choice.currency} per 1M tokens`} htmlFor={`${id}-reasoning`} hint="Empty or 0: reasoning tokens are charged at the output price.">
            <TextInput id={`${id}-reasoning`} inputMode="decimal" placeholder="0" value={choice.reasoning} onChange={event => price('reasoning', event.target.value)} />
          </FormField>
        )}
      </div>
      {batch && (
        <div className="form-grid">
          <FormField label={`Batch input, ${choice.currency} per 1M tokens`} htmlFor={`${id}-batch-input`} hint="Batches usually cost half; follows half the input price until you change it.">
            <TextInput id={`${id}-batch-input`} inputMode="decimal" value={follows.batchInput} onChange={event => price('batchInput', event.target.value)} />
          </FormField>
          <FormField label={`Batch output, ${choice.currency} per 1M tokens`} htmlFor={`${id}-batch-output`} hint={pricesReasoning(family) ? 'Batch reasoning tokens are charged at it too.' : undefined}>
            <TextInput id={`${id}-batch-output`} inputMode="decimal" value={follows.batchOutput} onChange={event => price('batchOutput', event.target.value)} />
          </FormField>
          <FormField label={`Batch cached input, ${choice.currency} per 1M tokens`} htmlFor={`${id}-batch-cached`}>
            <TextInput id={`${id}-batch-cached`} inputMode="decimal" value={follows.batchCachedInput} onChange={event => price('batchCachedInput', event.target.value)} />
          </FormField>
        </div>
      )}
      {family === 'anthropic' && <p className="muted">Anthropic counts thinking as output, so there is no reasoning price.{batch ? ' A batch’s cache writes are charged at half the cache write price.' : ''}</p>}
      <AudioPricesEditor
        id={id}
        operations={choice.operations.filter(operation => operation !== 'chat_batch' && (operation !== 'chat' || choice.audioInput))}
        currency={choice.currency}
        value={choice.audio}
        onChange={audio => onChange({ ...choice, audio, source: null })}
      />
      {realtime && (
        <>
          <RealtimeLimitsEditor id={id} value={choice.realtime} onChange={limits => onChange({ ...choice, realtime: limits })} />
          <p className="muted">Realtime voice: each response may say up to {REALTIME_OUTPUT_TOKENS.toLocaleString('en')} tokens, which Edit on the deployment can lower. Realtime models are never offered automatically.</p>
        </>
      )}
      {choice.operations.includes('image_generation') && (
        <ImageOptionsEditor
          id={`${id}-images`}
          family={family}
          currency={choice.currency}
          options={choice.imageOptions}
          pricing={choice.imagePricing}
          onChange={(imageOptions, imagePricing) => onChange({ ...choice, imageOptions, imagePricing })}
        />
      )}
      {choice.source && <p className="muted">From {choice.source.name}: {choice.source.item}</p>}
      {problem && (choice.input || choice.output || Object.values(choice.audio).some(Boolean) || Object.values(choice.realtime).some(Boolean)) && <Message kind="error">{problem}</Message>}
    </fieldset>
    </details>
  );
}

/** Prices the gateway's price sources publish for a model. */
function PriceLookup({ organizationId, model, onUse }: {
  organizationId: string;
  model: string;
  onUse: (observation: PriceObservation) => void;
}) {
  const [query, setQuery] = useState(model);
  const [found, setFound] = useState<PriceObservation[] | null>(null);
  const [failed, setFailed] = useState(false);
  const [searching, setSearching] = useState(false);
  const latest = useRef(0);
  const search = async () => {
    const request = ++latest.current;
    setSearching(true);
    setFailed(false);
    try {
      const page = await api.priceObservations(organizationId, query.trim(), { page_size: 20 });
      if (latest.current === request) setFound(page.items);
    } catch {
      if (latest.current === request) setFailed(true);
    } finally {
      if (latest.current === request) setSearching(false);
    }
  };
  const id = `price-${model.replace(/[^A-Za-z0-9_-]/g, '-')}`;
  return (
    <div className="price-lookup">
      <FormField label="Find its price" htmlFor={id} hint="Searches the price lists this gateway syncs.">
        <div className="inline-form">
          <TextInput id={id} value={query} onChange={event => setQuery(event.target.value)} />
          <Button variant="ghost" onClick={() => void search()} loading={searching} disabled={!query.trim()}>Search</Button>
        </div>
      </FormField>
      {failed && <Message kind="error">Prices could not be searched; enter them below.</Message>}
      {found && found.length === 0 && <p className="muted">No published price matches; enter it below.</p>}
      {found && found.length > 0 && (
        <ul className="price-results">
          {found.map(observation => (
            <li key={`${observation.source}\u0000${observation.item}\u0000${observation.region ?? ''}`}>
              <span>
                <strong>{observation.item}</strong>
                {observation.region && <> · {observation.region}</>}
                {' · '}in {perMillion(observation.input, observation.per_tokens) ?? '—'} / out {perMillion(observation.output, observation.per_tokens) ?? '—'} {observation.currency} per 1M
                <span className="muted"> ({observation.source})</span>
              </span>
              <Button variant="ghost" onClick={() => onUse(observation)}>Use</Button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
