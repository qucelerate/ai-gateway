import type { CatalogManifest, CatalogOperation, ManifestCapability, PriceObservation, ProviderFamily, VerifiedModel, VerifiedPrice } from './api';
import { audioOperationOf, audioPriceProblem, audioPriceUnits, blankAudioPrices, hearsAudio, speaks, takesAudioByDefault, transcribes, writeAudioPrices, type AudioPriceForm } from './audio-prices';
import { blankImageOption, generatesImages, imageManifest, imageOptionsProblem, isImageModel, type ImageOptionForm, type ImagePricing } from './image-options';
import { parseMoney } from './money';
import { REALTIME_OUTPUT_TOKENS, blankRealtimeLimits, isRealtimeModel, opensRealtime, realtimeLimits, realtimeLimitsProblem, takesToolDefinitions, type RealtimeLimitsForm } from './realtime-limits';

// Add provider: a new release that is the active one plus a provider
// account, a deployment per chosen model, its prices and its aliases. The
// catalog checks the whole release again when it is created; these checks
// only say what to fix before sending it.

/** One model to add, as the form holds it: prices are decimal major units
 * per million tokens, as price lists publish them. */
export type ModelChoice = {
  model: string;
  alias: string;
  operations: CatalogOperation[];
  currency: string;
  input: string;
  output: string;
  cachedInput: string;
  /** The cached input price is the input price standing in for one the
   * price list does not publish, until one is entered. */
  cachedAssumed: boolean;
  /** The price source the prices came from; null when typed. `exact`
   * false: the source's amounts were rounded up or raised to a higher
   * tier's, so the price is an upper bound. */
  source: { name: string; item: string; exact?: boolean } | null;
  /** Whether its chat and chat batch take tool definitions (D-032). */
  tools: boolean;
  /** Whether its chat and chat batch read images (D-036). On where the
   * listing says the model reads them; otherwise the admin opts in. */
  images: boolean;
  /** OpenAI's chat reasoning price, if the admin enters one: empty or 0
   * charges reasoning tokens at the output price. */
  reasoning: string;
  /** Anthropic's five-minute cache write price: follows 1.25 times the
   * input price until the admin enters one (null). `derived` reads it. */
  cacheWrite: string | null;
  /** Batch prices that follow half the chat price until the admin enters
   * one (null). `derived` reads them. */
  batchInput: string | null;
  batchOutput: string | null;
  batchCachedInput: string | null;
  /** Image generation's sizes and qualities and how it is priced (D-037),
   * used when `operations` has `image_generation`. */
  imageOptions: ImageOptionForm[];
  imagePricing: ImagePricing;
  /** Whether its chat and chat batch take audio clips (D-038); offered only
   * where the family's API hears audio. */
  audioInput: boolean;
  /** Its audio prices (D-038): audio input tokens on chat and
   * transcription, per minute on transcription, per character and audio
   * output tokens on speech; blank is zero. */
  audio: AudioPriceForm;
  /** A realtime session's limits (D-039), used when `operations` has
   * `realtime`; blank is the gateway's default. */
  realtime: RealtimeLimitsForm;
};

// Limits for a new deployment; the Releases tab shows them per release.
const CAPABILITY: Omit<ManifestCapability, 'operation'> = {
  max_input_bytes: 1_048_576,
  max_output_tokens: 8192,
  max_tokens_per_byte: 1,
  tokenizer: 'configured',
  reservation_ttl_seconds: 300,
  // Accounting reserves against the byte bound and settles on reported
  // usage, which every family supports.
  chat_input_count_mode: 'unsupported',
};

/** The operations a new deployment of the family may offer here. A chat
 * batch is offered where the gateway runs the family's own batch API at a
 * price of its own; elsewhere the Pricing tab can add one later. */
export function offeredOperations(family: ProviderFamily): CatalogOperation[] {
  if (family === 'anthropic') return ['chat', 'chat_batch'];
  const operations: CatalogOperation[] = family === 'openai' ? ['chat', 'embeddings', 'chat_batch'] : ['chat', 'embeddings'];
  // Image generation where the family's adapter makes images (D-037),
  // transcription and speech where it transcribes and speaks (D-038).
  if (generatesImages(family)) operations.push('image_generation');
  if (transcribes(family)) operations.push('transcription');
  if (speaks(family)) operations.push('speech');
  // Realtime voice where the adapter opens realtime sessions (D-039).
  if (opensRealtime(family)) operations.push('realtime');
  return operations;
}

/** Transcription, speech and realtime voice: priced by tokens or by their
 * audio prices, so a blank token price is zero. */
const audioOperation = (operation: CatalogOperation) => operation === 'transcription' || operation === 'speech' || operation === 'realtime';

/** Whether a new deployment takes tools unless the admin says otherwise:
 * Anthropic's and OpenAI's APIs take them natively, for every model that
 * chats. Elsewhere tools depend on the model, so the admin opts in. */
export function toolsByDefault(family: ProviderFamily): boolean {
  return family === 'anthropic' || family === 'openai';
}

/** The operations whose capability may take tools. */
export function takesTools(operation: CatalogOperation): boolean {
  return operation === 'chat' || operation === 'chat_batch';
}

/** Whether the family's own price is entered here: these publish no price
 * list the gateway can read. */
export function publishesNoPriceList(family: ProviderFamily): boolean {
  return family === 'anthropic' || family === 'openai';
}

/** Whether the family's cache writes are priced apart: Anthropic reports
 * them (`cache_creation_input_tokens`), charged at the catalog's `other`
 * price, which Anthropic sets at 1.25 times input for a five-minute write. */
export function pricesCacheWrite(family: ProviderFamily): boolean {
  return family === 'anthropic';
}

/** Whether a reasoning price may be entered for the family. A price of
 * zero charges reasoning tokens at the output price (`reasoning_rate`),
 * which is how OpenAI bills them, and prices a response that reports no
 * reasoning count; a price of its own needs that count, else the request
 * cannot be settled. Anthropic and Bedrock report none, and must be zero. */
export function pricesReasoning(family: ProviderFamily): boolean {
  return family === 'openai';
}

/** Half a decimal price, exactly: "2.5" is "1.25". Null if not a price. */
export function half(value: string): string | null {
  return scaled(value, 5n, 1);
}

/** 1.25 times a decimal price, exactly: "3" is "3.75". Null if not a price. */
export function withQuarter(value: string): string | null {
  return scaled(value, 125n, 2);
}

/** `value` times `factor` / 10^`places`, exactly. */
function scaled(value: string, factor: bigint, places: number): string | null {
  const match = /^\s*(\d+)(?:\.(\d*))?\s*$/.exec(value);
  if (!match) return null;
  const fraction = match[2] ?? '';
  const digits = (BigInt(match[1] + fraction) * factor).toString().padStart(fraction.length + places + 1, '0');
  const point = digits.length - fraction.length - places;
  const whole = digits.slice(0, point).replace(/^0+(?=\d)/, '');
  const rest = digits.slice(point).replace(/0+$/, '');
  return rest ? `${whole}.${rest}` : whole;
}

/** The prices that follow others, as they stand: what the admin entered,
 * else what they follow (blank while that is not a price). */
export function derived(choice: ModelChoice): { batchInput: string; batchOutput: string; batchCachedInput: string; cacheWrite: string; batchCacheWrite: string } {
  const cacheWrite = choice.cacheWrite ?? withQuarter(choice.input) ?? '';
  return {
    batchInput: choice.batchInput ?? half(choice.input) ?? '',
    batchOutput: choice.batchOutput ?? half(choice.output) ?? '',
    batchCachedInput: choice.batchCachedInput ?? half(choice.cachedInput) ?? '',
    cacheWrite,
    // Anthropic's batch discount applies to cache writes too.
    batchCacheWrite: half(cacheWrite) ?? '',
  };
}

/** Embedding models embed, image models make images where the family's
 * adapter does, speech to text models transcribe, text to speech models
 * speak and realtime models hold voice sessions (none of them chats);
 * everything else chats (streamed or not: one operation). */
export function defaultOperations(family: ProviderFamily, model: string): CatalogOperation[] {
  if (/embed/i.test(model) && family !== 'anthropic') return ['embeddings'];
  if (isRealtimeModel(model) && opensRealtime(family)) return ['realtime'];
  if (isImageModel(model) && generatesImages(family)) return ['image_generation'];
  const audio = audioOperationOf(model);
  if (audio && offeredOperations(family).includes(audio)) return [audio];
  return ['chat'];
}

/** The deployment a model gets under `key`. Deployment names appear in
 * URL paths, so anything but letters, digits, `.`, `_`, `:` and `-` is a
 * dash. */
export function deploymentName(key: string, model: string): string {
  return `${key}-${model.replace(/[^A-Za-z0-9._:-]+/g, '-')}`.slice(0, 255);
}

/** A published price restated per million tokens, exactly. */
export function perMillion(value: string | null, perTokens: PriceObservation['per_tokens']): string | null {
  if (value === null || !/^\d+(\.\d+)?$/.test(value)) return null;
  const places = perTokens === 1 ? 6 : perTokens === 1000 ? 3 : 0;
  const [integer, fraction = ''] = value.split('.');
  const digits = integer + fraction.padEnd(places, '0');
  const point = integer.length + places;
  const whole = digits.slice(0, point).replace(/^0+(?=\d)/, '');
  const rest = digits.slice(point).replace(/0+$/, '');
  return rest ? `${whole}.${rest}` : whole;
}

/** A per-million price as the catalog's money units per token. A price
 * finer than one unit per token is rounded up, never down, and is not
 * `exact`. */
export function perTokenPrice(value: string, currency: string): { units: number; exact: boolean } | null {
  const units = parseMoney(value, currency);
  if (units === null) return null;
  const perToken = Math.ceil(units / 1_000_000);
  return Number.isSafeInteger(perToken) ? { units: perToken, exact: perToken * 1_000_000 === units } : null;
}

/** The form's values from a published price. A price list may publish
 * only some prices: a missing input or output price stays blank, to be
 * entered, and missing cached input is charged as input, an upper bound. */
export function fromObservation(choice: ModelChoice, observation: PriceObservation): ModelChoice {
  const input = perMillion(observation.input, observation.per_tokens) ?? '';
  return {
    ...choice,
    currency: observation.currency,
    input,
    output: perMillion(observation.output, observation.per_tokens) ?? '',
    cachedInput: perMillion(observation.cached_input, observation.per_tokens) ?? input,
    cachedAssumed: perMillion(observation.cached_input, observation.per_tokens) === null,
    source: { name: observation.source, item: observation.item },
  };
}

/** A new choice doing what verification found the model supports: the
 * operations its listing states, of those offered here (else the name's
 * defaults), and images and tools where its chat certainly takes them. */
export function withListedCapabilities(choice: ModelChoice, family: ProviderFamily, listed: VerifiedModel): ModelChoice {
  const offered = offeredOperations(family);
  // A listing's streamed chat is chat (D-020); a batch is added on its own.
  const stated = (listed.operations ?? [])
    .map(operation => (operation === 'chat_stream' ? 'chat' : operation))
    .filter((operation): operation is CatalogOperation => offered.includes(operation as CatalogOperation) && !operation.endsWith('_batch'));
  return {
    ...choice,
    operations: stated.length ? [...new Set(stated)] : choice.operations,
    images: choice.images || Boolean(listed.images),
    tools: choice.tools || Boolean(listed.tools),
  };
}

/** The model Bedrock's identifiers name, without a cross-region profile's
 * prefix (`us.`, `global.`) or a version suffix (`-v1:0`, `-1:0`, `:0`):
 * Converse calls `qwen.qwen3-32b-v1:0` what the OpenAI-compatible endpoint
 * calls `qwen.qwen3-32b`, and Anthropic's dated identifiers are its
 * undated ones. A bare `-5` is the model's own (`zai.glm-5`). */
function bedrockModelName(model: string): string {
  return model
    .replace(/^(us|eu|apac|jp|au|ca|us-gov|global)\./, '')
    .replace(/(-v\d+(:\d+)?|-\d+:\d+|:\d+)$/, '')
    // Anthropic's snapshot date: Converse's `anthropic.claude-haiku-4-5-20251001-v1:0`.
    .replace(/-\d{8}$/, '');
}

/** Of the models Bedrock's OpenAI-compatible endpoint lists, those Converse
 * does not also list: one served by both is added through Converse, which
 * the gateway calls with more of its features. */
export function onlyOnMantle<T extends { model: string }>(mantle: T[], converse: { model: string }[]): T[] {
  const served = new Set(converse.map(model => bedrockModelName(model.model)));
  return mantle.filter(model => !served.has(bedrockModelName(model.model)));
}

/** A new choice priced at what verification found published for it. */
export function withListedPrice(choice: ModelChoice, price: VerifiedPrice): ModelChoice {
  return {
    ...choice,
    currency: price.currency,
    input: price.input,
    output: price.output,
    cachedInput: price.cached_input,
    cachedAssumed: price.cached_input_assumed,
    source: { name: price.source, item: price.item, exact: price.exact },
  };
}

export function newChoice(family: ProviderFamily, model: string): ModelChoice {
  return {
    model,
    alias: model,
    operations: defaultOperations(family, model),
    currency: 'USD',
    input: '',
    output: '',
    // Anthropic's cache read price differs by model (0.1, 0.05 or 0.025
    // times input), so it is entered, not assumed.
    cachedInput: family === 'anthropic' ? '' : '0',
    cachedAssumed: false,
    source: null,
    tools: toolsByDefault(family),
    images: false,
    reasoning: '',
    cacheWrite: null,
    batchInput: null,
    batchOutput: null,
    batchCachedInput: null,
    imageOptions: [blankImageOption()],
    // gpt-image and Gemini's image models bill tokens; the others per image.
    imagePricing: /gpt-image|gemini/i.test(model) ? 'tokens' : 'per_image',
    audioInput: takesAudioByDefault(family, model),
    audio: blankAudioPrices(),
    realtime: blankRealtimeLimits(),
  };
}

/** Whether the choice makes only images, priced per image: its output price may then be blank, for 0. */
const imagesPerImageOnly = (choice: ModelChoice) =>
  choice.operations.length > 0 && choice.operations.every(operation => operation === 'image_generation') && choice.imagePricing === 'per_image';

/** The audio prices an operation of the choice takes: none on chat that
 * takes no audio. */
const audioOf = (choice: ModelChoice, operation: CatalogOperation): AudioPriceForm =>
  (takesTools(operation) && !choice.audioInput ? blankAudioPrices() : choice.audio);

/** What is wrong with one choice, if anything. */
export function choiceProblem(family: ProviderFamily, choice: ModelChoice): string | null {
  if (!choice.alias.trim() || choice.alias !== choice.alias.trim() || choice.alias.length > 128) return 'Give it an alias of 1 to 128 characters, without surrounding spaces.';
  if (choice.operations.length === 0) return 'Choose at least one operation.';
  if (!/^[A-Z]{3}$/.test(choice.currency)) return 'The currency is a three-letter code, like USD.';
  const embeddingsOnly = choice.operations.every(operation => operation === 'embeddings');
  const chats = choice.operations.includes('chat');
  const batch = choice.operations.includes('chat_batch');
  const follows = derived(choice);
  // Transcription, speech and realtime alone may leave token prices blank,
  // for 0: they may be priced by the minute, the character or audio tokens
  // instead.
  const audioOnly = choice.operations.every(audioOperation);
  const prices: [string, string, boolean][] = [
    ['input', choice.input, !(audioOnly && !choice.input.trim())],
    ['output', choice.output, !embeddingsOnly && !(imagesPerImageOnly(choice) && !choice.output.trim()) && !(audioOnly && !choice.output.trim())],
    ['cached input', choice.cachedInput, true],
    ['cache write', follows.cacheWrite, !embeddingsOnly && pricesCacheWrite(family)],
    // Optional: empty is zero, charged at the output price.
    ['reasoning', choice.reasoning, chats && pricesReasoning(family) && choice.reasoning.trim() !== ''],
    ['batch input', follows.batchInput, batch],
    ['batch output', follows.batchOutput, batch],
    ['batch cached input', follows.batchCachedInput, batch],
    ['batch cache write', follows.batchCacheWrite, batch && pricesCacheWrite(family)],
  ];
  for (const [label, value, asked] of prices) {
    if (asked && perTokenPrice(value, choice.currency) === null) return `Enter the ${label} price per million tokens, like 2.50.`;
  }
  const tokens = (value: string) => (value.trim() ? perTokenPrice(value, choice.currency)?.units ?? 0 : 0);
  for (const operation of choice.operations) {
    const problem = audioPriceProblem(audioOf(choice, operation), operation, choice.currency, { input: tokens(choice.input), output: tokens(choice.output) });
    if (problem) return problem;
  }
  if (choice.operations.includes('realtime')) {
    const problem = realtimeLimitsProblem(choice.realtime);
    if (problem) return problem;
  }
  if (choice.operations.includes('image_generation')) {
    const output = choice.output.trim() ? perTokenPrice(choice.output, choice.currency) : null;
    return imageOptionsProblem(choice.imageOptions, choice.imagePricing, choice.currency, (output?.units ?? 0) > 0);
  }
  return null;
}

export type Addition = { key: string; family: ProviderFamily; location: string | null; choices: ModelChoice[] };

/** The base release plus the addition, or why it cannot be added. */
export function addProvider(base: CatalogManifest | null, addition: Addition, now: Date): { manifest: CatalogManifest } | { problem: string } {
  const { key, family, location, choices } = addition;
  if (choices.length === 0) return { problem: 'Choose at least one model.' };
  const manifest: CatalogManifest = base
    ? structuredClone(base)
    : { release: { version: '' }, providers: [], deployments: [], prices: [], routes: [] };
  if (manifest.providers.some(provider => provider.adapter_instance_key === key)) {
    return { problem: `${key} is already in the catalog.` };
  }
  manifest.release.version = `${now.toISOString().slice(0, 16)}Z + ${key}`.slice(0, 128);
  manifest.providers.push({ adapter_instance_key: key, family });
  const routes = new Set(manifest.routes.map(route => `${route.alias}\u0000${route.operation}`));
  const date = now.toISOString().slice(0, 10);
  for (const choice of choices) {
    const problem = choiceProblem(family, choice);
    if (problem) return { problem: `${choice.model}: ${problem}` };
    const name = deploymentName(key, choice.model);
    const images = imageManifest(choice.imageOptions, choice.imagePricing, choice.currency);
    const limits = realtimeLimits(choice.realtime);
    const realtime = 'limits' in limits ? limits.limits : undefined;
    if (manifest.deployments.some(deployment => deployment.name === name)) {
      return { problem: `${choice.model} is chosen twice.` };
    }
    manifest.deployments.push({
      name,
      model: choice.model,
      location,
      adapter_instance_key: key,
      capabilities: choice.operations.map(operation => ({
        operation,
        ...CAPABILITY,
        // A realtime response's output cap is the model's (D-039).
        ...(operation === 'realtime' ? { max_output_tokens: REALTIME_OUTPUT_TOKENS } : {}),
        ...(choice.tools && takesToolDefinitions(operation) ? { tools: true } : {}),
        ...(choice.images && takesTools(operation) ? { images: true } : {}),
        ...(choice.audioInput && takesTools(operation) && hearsAudio(family, choice.model, operation) ? { audio_input: true } : {}),
        ...(operation === 'image_generation' ? { image_options: images.options } : {}),
        ...(operation === 'realtime' && realtime ? { realtime } : {}),
      })),
    });
    const zero = { units: 0, exact: true };
    const price = (value: string) => perTokenPrice(value, choice.currency) ?? zero;
    const follows = derived(choice);
    for (const operation of choice.operations) {
      const batch = operation === 'chat_batch';
      const input = price(batch ? follows.batchInput : choice.input);
      const output = operation === 'embeddings' ? zero : price(batch ? follows.batchOutput : choice.output);
      // A reasoning price of zero charges reasoning at the output price;
      // only chat takes one the admin entered. Anthropic's cache writes
      // are the `other` tokens.
      const cached = price(batch ? follows.batchCachedInput : choice.cachedInput);
      const cacheWrite = operation !== 'embeddings' && pricesCacheWrite(family) ? price(batch ? follows.batchCacheWrite : follows.cacheWrite) : zero;
      const reasoning = operation === 'chat' && pricesReasoning(family) && choice.reasoning.trim() ? price(choice.reasoning) : zero;
      // The operation's own audio prices (D-038); checked above.
      const audio = audioPriceUnits(audioOf(choice, operation), operation, choice.currency);
      if ('problem' in audio) return { problem: `${choice.model}: ${audio.problem}` };
      const alias = choice.alias;
      if (routes.has(`${alias}\u0000${operation}`)) {
        return { problem: `The alias ${alias} already routes ${operation}; choose another.` };
      }
      routes.add(`${alias}\u0000${operation}`);
      const row: CatalogManifest['prices'][number] = {
        deployment: name,
        operation,
        input_minor_per_token: input.units,
        output_minor_per_token: output.units,
        cached_input_minor_per_token: cached.units,
        reasoning_minor_per_token: reasoning.units,
        other_minor_per_token: cacheWrite.units,
        currency: choice.currency,
        source: choice.source ? choice.source.name.slice(0, 128) : 'admin',
        source_version: choice.source ? choice.source.item.slice(0, 128) : date,
        // Rounded up to whole units per token, or charging cached input as
        // input, a price is an upper bound.
        confidence: input.exact && output.exact && cached.exact && reasoning.exact && cacheWrite.exact && audio.exact && !choice.cachedAssumed && choice.source?.exact !== false ? 'known' : 'conservative',
        // Per-image prices (D-037), left out when priced by tokens.
        ...(operation === 'image_generation' && images.prices.length ? { image_prices: images.prices } : {}),
      };
      manifest.prices.push(writeAudioPrices(row, audio.prices));
      manifest.routes.push({ alias, operation, deployment: name });
    }
  }
  return { manifest };
}
