import type { AudioPrices, CatalogOperation, ProviderFamily } from './api';
import { formatMoney, parseMoney, toMajor } from './money';

// Audio in the catalog (D-038): which families transcribe, speak and hear
// audio in chat, and the four audio price dimensions. A price's audio
// dimensions belong to certain operations: audio input tokens to chat,
// transcription and realtime sessions (D-039), audio output tokens to speech
// and realtime, characters to speech, seconds to transcription. A
// transcription must be priced by the second or by input tokens, speech by
// the character or by output tokens, a realtime session by tokens both in
// and out. These checks match
// the catalog's, so the form says what to fix before the server refuses the
// release.

/** An audio price as the form holds it, in major units: audio tokens per
 * million, audio per minute (stored per second), characters per million.
 * Blank is zero. */
export type AudioPriceForm = { audioInput: string; audioOutput: string; perMinute: string; perMillionCharacters: string };
export type AudioPriceField = keyof AudioPriceForm;

export const blankAudioPrices = (): AudioPriceForm => ({ audioInput: '', audioOutput: '', perMinute: '', perMillionCharacters: '' });

/** The families whose adapters transcribe audio: Gemini with its chat
 * models, Bedrock with Amazon Transcribe (`transcribe.standard`). */
export const transcribes = (family: ProviderFamily) => family === 'openai' || family === 'azure-openai' || family === 'gemini' || family === 'bedrock';
/** The families whose adapters speak text: Bedrock with Amazon Polly
 * (`polly.<engine>`). */
export const speaks = (family: ProviderFamily) => family === 'openai' || family === 'azure-openai' || family === 'gemini' || family === 'bedrock';

/** Whether `model` is one of Amazon's speech models a Bedrock connection
 * serves: Polly's engines and Transcribe (`transcribe.standard`). */
export const isAwsSpeechModel = (model: string) => model.startsWith('polly.') || model === 'transcribe.standard';

/** Gemini publishers whose models are called through another wire API than
 * Gemini's, which hears no audio here. */
const NOT_GEMINI_WIRE = new Set(['anthropic', 'mistralai', 'xai', 'meta', 'deepseek-ai', 'qwen', 'openai']);

/** Whether a chat deployment of `model` on `family` may take audio clips
 * (on `operation`, when one is named): never on Anthropic, nor a Gemini
 * endpoint or partner model called through another API. Bedrock's Converse
 * takes audio blocks only for models known to hear them (Nova 2 Omni, as
 * the catalog's `takes_audio_input`), and its batch jobs carry none. */
export function hearsAudio(family: ProviderFamily | null, model: string, operation?: CatalogOperation): boolean {
  if (family === null || family === 'anthropic') return false;
  if (family === 'bedrock') return operation !== 'chat_batch' && model.toLowerCase().includes('nova-2-omni');
  if (family !== 'gemini') return true;
  const slash = model.indexOf('/');
  if (slash < 0) return true;
  const publisher = model.slice(0, slash);
  return publisher !== 'endpoints' && !NOT_GEMINI_WIRE.has(publisher);
}

/** Whether `model` is a speech to text or text to speech model, as the
 * gateway decides it: `whisper-*`, `tts-*`, `*-tts*`, `*transcribe*` and
 * Amazon Polly's `polly.*`. */
export function isAudioModel(model: string): boolean {
  const name = model.toLowerCase();
  return name.startsWith('whisper') || name.startsWith('tts-') || name.includes('-tts') || name.includes('transcribe') || name.startsWith('polly.');
}

/** The audio operation an audio model serves, or null. */
export function audioOperationOf(model: string): 'transcription' | 'speech' | null {
  if (!isAudioModel(model)) return null;
  const name = model.toLowerCase();
  return name.startsWith('whisper') || name.includes('transcribe') ? 'transcription' : 'speech';
}

/** Whether `model` on `family` certainly hears audio in chat, so a new
 * deployment takes it unless the admin says otherwise: OpenAI's audio chat
 * models and Gemini's own chat models, as the gateway's automatic offers
 * decide. */
export function takesAudioByDefault(family: ProviderFamily, model: string): boolean {
  const name = model.toLowerCase();
  if (family === 'openai' || family === 'azure-openai') {
    return name.startsWith('gpt-') && name.includes('audio') && !name.includes('realtime') && !isAudioModel(name);
  }
  if (family === 'gemini') {
    const own = name.startsWith('google/') ? name.slice('google/'.length) : name;
    return own.startsWith('gemini-') && !own.includes('/') && !['embedding', 'live', '-image'].some(part => own.includes(part)) && !isAudioModel(own);
  }
  if (family === 'bedrock') return name.includes('nova-2-omni');
  return false;
}

/** The chat operations: those with an `audio_input` flag. */
export const isChatOperation = (operation: CatalogOperation) => operation === 'chat' || operation === 'chat_stream' || operation === 'chat_batch';

/** The audio price fields of an operation, the one it is usually priced by first. */
export function audioPriceFields(operation: CatalogOperation): AudioPriceField[] {
  if (isChatOperation(operation)) return ['audioInput'];
  if (operation === 'transcription') return ['perMinute', 'audioInput'];
  if (operation === 'speech') return ['perMillionCharacters', 'audioOutput'];
  // A realtime response hears and speaks audio at its own rates (D-039).
  if (operation === 'realtime') return ['audioInput', 'audioOutput'];
  return [];
}

const columns: Record<AudioPriceField, keyof AudioPrices> = {
  audioInput: 'audio_input_minor_per_token',
  audioOutput: 'audio_output_minor_per_token',
  perMinute: 'minor_per_second',
  perMillionCharacters: 'minor_per_character',
};
/** How many of the stored unit one quoted unit is. */
const divisors: Record<AudioPriceField, number> = { audioInput: 1_000_000, audioOutput: 1_000_000, perMinute: 60, perMillionCharacters: 1_000_000 };

/** A field's label, with its unit. */
export function audioPriceLabel(field: AudioPriceField, currency: string): string {
  switch (field) {
    case 'audioInput': return `Audio input, ${currency} per 1M tokens`;
    case 'audioOutput': return `Audio output, ${currency} per 1M tokens`;
    case 'perMinute': return `Audio, ${currency} per minute`;
    case 'perMillionCharacters': return `Characters, ${currency} per 1M`;
  }
}

/** A field's hint, on its operation. */
export function audioPriceHint(field: AudioPriceField, operation: CatalogOperation): string {
  switch (field) {
    case 'audioInput':
      return operation === 'transcription'
        ? 'For a model priced by tokens (gpt-4o-transcribe); blank charges audio tokens at the input price.'
        : operation === 'realtime'
          ? 'The speech heard, as the model counts it; blank charges it at the input price. Cached audio is charged at the cached input price.'
          : 'Audio tokens the provider reports apart from text; blank charges them at the input price.';
    case 'audioOutput':
      return operation === 'realtime'
        ? 'The speech the model says; blank charges it at the output price.'
        : 'For a model priced by tokens (gpt-4o-mini-tts); blank charges audio tokens at the output price.';
    case 'perMinute': return 'For a model priced by duration (Whisper, Amazon Transcribe); charged per second, rounded up.';
    case 'perMillionCharacters': return 'For a model priced by characters (tts-1, Amazon Polly).';
  }
}

/** The form of a price's audio dimensions. */
export function audioPriceForm(price: AudioPrices | null | undefined, currency: string): AudioPriceForm {
  const form = blankAudioPrices();
  for (const field of Object.keys(columns) as AudioPriceField[]) {
    const value = price?.[columns[field]] ?? 0;
    form[field] = value > 0 ? toMajor(value * divisors[field], currency) : '';
  }
  return form;
}

const fieldPhrases: Record<AudioPriceField, string> = {
  audioInput: 'audio input price per million tokens, like 40',
  audioOutput: 'audio output price per million tokens, like 12',
  perMinute: 'price per minute of audio, like 0.006',
  perMillionCharacters: 'price per million characters, like 15',
};

/** One field in money units per stored unit, rounded up (and then not
 * exact); blank is zero. Null when it is not a price. */
function fieldUnits(field: AudioPriceField, value: string, currency: string): { units: number; exact: boolean } | null {
  if (!value.trim()) return { units: 0, exact: true };
  const amount = parseMoney(value, currency);
  if (amount === null) return null;
  const units = Math.ceil(amount / divisors[field]);
  return Number.isSafeInteger(units) ? { units, exact: units * divisors[field] === amount } : null;
}

/** The audio dimensions an operation's form sets, in money units: only its
 * own, zero where blank. Or why a field is not a price. */
export function audioPriceUnits(form: AudioPriceForm, operation: CatalogOperation, currency: string): { prices: Required<AudioPrices>; exact: boolean } | { problem: string } {
  const prices: Required<AudioPrices> = { audio_input_minor_per_token: 0, audio_output_minor_per_token: 0, minor_per_second: 0, minor_per_character: 0 };
  let exact = true;
  for (const field of audioPriceFields(operation)) {
    const units = fieldUnits(field, form[field], currency);
    if (!units) return { problem: `Enter the ${fieldPhrases[field]}, or leave it blank.` };
    prices[columns[field]] = units.units;
    exact &&= units.exact;
  }
  return { prices, exact };
}

/** What is wrong with an operation's audio prices, given its token prices
 * in money units, if anything. */
export function audioPriceProblem(form: AudioPriceForm, operation: CatalogOperation, currency: string, tokens: { input: number; output: number }): string | null {
  const read = audioPriceUnits(form, operation, currency);
  if ('problem' in read) return read.problem;
  const { prices } = read;
  if (operation === 'transcription' && !(prices.minor_per_second > 0 || tokens.input > 0 || prices.audio_input_minor_per_token > 0)) {
    return 'Price the transcription: per minute of audio, or by input or audio input tokens.';
  }
  if (operation === 'speech' && !(prices.minor_per_character > 0 || tokens.output > 0 || prices.audio_output_minor_per_token > 0)) {
    return 'Price the speech: per million characters, or by output or audio output tokens.';
  }
  if (operation === 'realtime' && !(tokens.input > 0 || prices.audio_input_minor_per_token > 0)) {
    return 'Price what a realtime session hears: by input or audio input tokens.';
  }
  if (operation === 'realtime' && !(tokens.output > 0 || prices.audio_output_minor_per_token > 0)) {
    return 'Price what a realtime session says: by output or audio output tokens.';
  }
  return null;
}

/** Sets a price's audio dimensions: each one above zero, the rest left out
 * as the server stores them. */
export function writeAudioPrices<T extends AudioPrices>(price: T, prices: Required<AudioPrices>): T {
  const target: AudioPrices = price;
  for (const column of Object.values(columns)) {
    if (prices[column] > 0) target[column] = prices[column];
    else delete target[column];
  }
  return price;
}

/** Whether a price has any audio dimension. */
export const hasAudioPrices = (price: AudioPrices | null | undefined) =>
  Boolean(price && (price.audio_input_minor_per_token || price.audio_output_minor_per_token || price.minor_per_second || price.minor_per_character));

/** A price's audio dimensions as people read them, one line each. */
export function audioPricesText(price: AudioPrices | null | undefined, currency: string): string[] {
  if (!price) return [];
  const lines: string[] = [];
  const money = (amount: number) => formatMoney(amount, currency);
  if (price.minor_per_second) lines.push(`${money(price.minor_per_second * 60)} per minute of audio`);
  if (price.minor_per_character) lines.push(`${money(price.minor_per_character * 1_000_000)} per 1M characters`);
  if (price.audio_input_minor_per_token) lines.push(`Audio input ${money(price.audio_input_minor_per_token * 1_000_000)} per 1M tokens`);
  if (price.audio_output_minor_per_token) lines.push(`Audio output ${money(price.audio_output_minor_per_token * 1_000_000)} per 1M tokens`);
  return lines;
}
