import type { CatalogOperation, ProviderFamily, RealtimeLimits } from './api';

// Realtime voice in the catalog (D-039): which families open realtime
// sessions, which models are realtime models, and a realtime capability's
// session limits (`realtime: {max_session_seconds, max_input_tokens}`). The
// bounds match the catalog's, so the form says what to fix before the
// server refuses the release.

/** The defaults the gateway applies when a capability sets no limits. */
export const DEFAULT_SESSION_SECONDS = 30 * 60;
export const DEFAULT_INPUT_TOKENS = 32_768;
/** The bounds of each limit: OpenAI ends its own sessions after an hour. */
export const MAX_SESSION_SECONDS = 60 * 60;
export const MAX_INPUT_TOKENS = 2_000_000;
/** A new realtime deployment's output cap: what OpenAI's realtime models
 * answer at most per response. */
export const REALTIME_OUTPUT_TOKENS = 4096;

/** The families whose adapters open realtime sessions: OpenAI's Realtime
 * events, passed through or translated from Gemini Live and Nova Sonic. */
export const opensRealtime = (family: ProviderFamily | null) =>
  family === 'openai' || family === 'azure-openai' || family === 'gemini' || family === 'bedrock';

/** Whether `model` names a realtime model, as the gateway decides it
 * (`gpt-realtime*`, `gpt-4o*-realtime-preview*`, Gemini Live's
 * `gemini-*-live*` and `*-native-audio*`, Amazon Nova Sonic). */
export function isRealtimeModel(model: string): boolean {
  const lower = model.toLowerCase();
  return lower.includes('realtime')
    || (lower.includes('gemini') && (lower.includes('-live') || lower.includes('native-audio')))
    || (lower.includes('nova') && lower.includes('sonic'));
}

/** The operations whose capability takes function tools: chat, chat batches
 * and realtime sessions. */
export const takesToolDefinitions = (operation: CatalogOperation) => operation === 'chat' || operation === 'chat_batch' || operation === 'realtime';

/** A realtime capability's limits as the form holds them; blank is the
 * gateway's default. */
export type RealtimeLimitsForm = { sessionMinutes: string; inputTokens: string };

export const blankRealtimeLimits = (): RealtimeLimitsForm => ({ sessionMinutes: '', inputTokens: '' });

/** The form of a capability's limits: blank where unset. A session length
 * that is not a whole number of minutes shows as a decimal. */
export function realtimeLimitsForm(limits: RealtimeLimits | null | undefined): RealtimeLimitsForm {
  if (!limits) return blankRealtimeLimits();
  return { sessionMinutes: String(Math.round((limits.max_session_seconds / 60) * 1000) / 1000), inputTokens: String(limits.max_input_tokens) };
}

/** The limits the form sets, or `undefined` when both are blank (the
 * gateway's defaults), or why one is not a limit. */
export function realtimeLimits(form: RealtimeLimitsForm): { limits: RealtimeLimits | undefined } | { problem: string } {
  const minutes = form.sessionMinutes.trim();
  const tokens = form.inputTokens.trim();
  if (!minutes && !tokens) return { limits: undefined };
  let seconds = DEFAULT_SESSION_SECONDS;
  if (minutes) {
    const value = /^\d+(\.\d+)?$/.test(minutes) ? Math.round(Number(minutes) * 60) : NaN;
    if (!(value >= 1 && value <= MAX_SESSION_SECONDS)) return { problem: `The longest session is 1 second to ${MAX_SESSION_SECONDS / 60} minutes, in minutes, like 30; blank for 30.` };
    seconds = value;
  }
  let input = DEFAULT_INPUT_TOKENS;
  if (tokens) {
    const value = /^\d+$/.test(tokens) ? Number(tokens) : NaN;
    if (!(value >= 1 && value <= MAX_INPUT_TOKENS)) return { problem: `Input per response is a whole number of tokens from 1 to ${MAX_INPUT_TOKENS.toLocaleString('en')}; blank for ${DEFAULT_INPUT_TOKENS.toLocaleString('en')}.` };
    input = value;
  }
  return { limits: { max_session_seconds: seconds, max_input_tokens: input } };
}

/** What is wrong with the form, if anything. */
export function realtimeLimitsProblem(form: RealtimeLimitsForm): string | null {
  const read = realtimeLimits(form);
  return 'problem' in read ? read.problem : null;
}

/** A session length as people read it: "30 minutes", "90 seconds". */
export function sessionLength(seconds: number): string {
  if (seconds % 60 === 0) return seconds === 60 ? '1 minute' : `${seconds / 60} minutes`;
  return seconds === 1 ? '1 second' : `${seconds} seconds`;
}

/** A capability's limits as people read them, one line each; the gateway's
 * defaults where it sets none. */
export function realtimeLimitsText(limits: RealtimeLimits | null | undefined): string[] {
  const seconds = limits?.max_session_seconds ?? DEFAULT_SESSION_SECONDS;
  const tokens = limits?.max_input_tokens ?? DEFAULT_INPUT_TOKENS;
  const suffix = limits ? '' : ' (default)';
  return [
    `Sessions up to ${sessionLength(seconds)}${suffix}`,
    `Input up to ${tokens.toLocaleString('en')} tokens per response${suffix}`,
  ];
}
