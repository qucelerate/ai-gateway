// The playground's voice mode (D-039): the aliases routed for realtime
// sessions, the client secret a browser opens one with (minted with an
// ordinary `gw_` key, never the admin session), the session itself as a
// state machine over a WebSocket and Web Audio, and the code that does the
// same. Audio is PCM16 at 24 kHz both ways, the Realtime API's default.

import type { CatalogDeployment, CatalogPrice, CatalogRoute, ProviderFamily } from './api';
import { estimateCost, InferenceError, type Usage } from './playground-api';
import { DEFAULT_SESSION_SECONDS } from './realtime-limits';

export const REALTIME_PATH = '/api/inference/v1/realtime';
export const CLIENT_SECRETS_PATH = '/api/inference/v1/realtime/client_secrets';
/** The rate the session's audio is in, both ways. */
export const REALTIME_SAMPLE_RATE = 24_000;
/** How long a minted secret lives: enough to open the socket at once. */
export const SECRET_SECONDS = 60;
/** Microphone audio is sent in pieces of about this many samples (100 ms). */
const CHUNK_SAMPLES = REALTIME_SAMPLE_RATE / 10;
/** The input transcription model the session asks for, which OpenAI and
 * Azure OpenAI both serve. */
export const TRANSCRIPTION_MODEL = 'whisper-1';
/** The voices OpenAI's realtime models speak in. */
export const realtimeVoices = ['alloy', 'ash', 'ballad', 'coral', 'echo', 'sage', 'shimmer', 'verse', 'marin', 'cedar'] as const;

/** An alias routed for realtime sessions, with its preferred deployment's
 * family and price, and the limits every session on it has: the shortest
 * session and smallest output cap of its deployments. */
export type RealtimeModel = {
  alias: string;
  model: string;
  deploymentName: string;
  family: ProviderFamily;
  location: string | null;
  deployments: number;
  price: CatalogPrice | null;
  maxSessionSeconds: number;
  maxOutputTokens: number | null;
  /** Whether every deployment of the alias takes function tools. */
  tools: boolean;
};

/** The aliases of a release routed for realtime, by alias. An alias routed
 * to several deployments (D-023) shows its preferred one: lowest priority,
 * then highest weight. */
export function realtimeModels(routes: CatalogRoute[], deployments: CatalogDeployment[]): RealtimeModel[] {
  const byId = new Map(deployments.map(deployment => [deployment.id, deployment]));
  const models = new Map<string, RealtimeModel & { rank: [number, number]; ids: Set<string> }>();
  for (const route of routes) {
    if (route.operation !== 'realtime') continue;
    const deployment = byId.get(route.deployment_id);
    const operation = deployment?.operations.find(item => item.operation === 'realtime');
    const seconds = operation?.capability?.realtime?.max_session_seconds ?? DEFAULT_SESSION_SECONDS;
    const cap = operation?.capability?.max_output_tokens ?? null;
    const tools = operation?.capability?.tools === true;
    const rank: [number, number] = [route.priority ?? 1, -(route.weight ?? 1)];
    const existing = models.get(route.alias);
    const ids = existing?.ids ?? new Set<string>();
    ids.add(route.deployment_id);
    const limits = existing
      ? {
          maxSessionSeconds: Math.min(existing.maxSessionSeconds, seconds),
          maxOutputTokens: existing.maxOutputTokens === null ? cap : cap === null ? existing.maxOutputTokens : Math.min(existing.maxOutputTokens, cap),
          tools: existing.tools && tools,
        }
      : { maxSessionSeconds: seconds, maxOutputTokens: cap, tools };
    const better = !existing || rank[0] < existing.rank[0] || (rank[0] === existing.rank[0] && rank[1] < existing.rank[1]);
    if (existing && !better) {
      Object.assign(existing, limits, { deployments: ids.size });
      continue;
    }
    models.set(route.alias, {
      alias: route.alias,
      model: route.model,
      deploymentName: route.deployment_name,
      family: route.family,
      location: deployment?.location ?? null,
      deployments: ids.size,
      price: operation?.price ?? null,
      ...limits,
      rank,
      ids,
    });
  }
  return [...models.values()]
    .map(({ rank: _rank, ids: _ids, ...model }) => model)
    .sort((a, b) => a.alias.localeCompare(b.alias));
}

// ------------------------------------------------------------ the secret

/** What a client secret request sends. */
export type ClientSecretRequest = { model: string; expires_in?: number };
/** A minted client secret: `value` opens one session on `model` before
 * `expires_at` (Unix seconds). */
export type ClientSecret = { value: string; expires_at: number; model: string };

/** A refused or failed inference response as an error. */
async function failure(response: Response): Promise<InferenceError> {
  const requestId = response.headers.get('X-Request-Id');
  let code = 'request_failed';
  let detail = `The gateway answered ${response.status}.`;
  let problemId: string | null = null;
  try {
    const problem = await response.json() as { code?: string; detail?: string; title?: string; request_id?: string };
    code = problem.code ?? code;
    detail = problem.detail || problem.title || detail;
    problemId = problem.request_id ?? null;
  } catch {
    // Not a problem document: keep the status.
  }
  return new InferenceError(response.status, code, detail, requestId ?? problemId);
}

/** Mints a client secret for one session with `apiKey` alone (D-007): never
 * the session, never cached. */
export async function mintClientSecret(apiKey: string, request: ClientSecretRequest, signal?: AbortSignal): Promise<ClientSecret> {
  let response: Response;
  try {
    response = await fetch(CLIENT_SECRETS_PATH, {
      method: 'POST',
      credentials: 'omit',
      cache: 'no-store',
      headers: { Authorization: `Bearer ${apiKey}`, 'Content-Type': 'application/json', Accept: 'application/json' },
      body: JSON.stringify(request),
      signal,
    });
  } catch (caught) {
    if (caught instanceof DOMException && caught.name === 'AbortError') throw caught;
    throw new InferenceError(0, 'network_error', 'The gateway could not be reached.', null);
  }
  if (!response.ok) throw await failure(response);
  const body = await response.json() as Partial<ClientSecret>;
  if (typeof body.value !== 'string' || !body.value) throw new InferenceError(response.status, 'request_failed', 'The gateway returned no client secret.', response.headers.get('X-Request-Id'));
  return { value: body.value, expires_at: body.expires_at ?? 0, model: body.model ?? request.model };
}

/** The WebSocket address of a session on `model`, from the page's origin. */
export function realtimeUrl(origin: string, model: string): string {
  return `${origin.replace(/\/+$/, '').replace(/^http/, 'ws')}${REALTIME_PATH}?model=${encodeURIComponent(model)}`;
}

/** The subprotocols a browser offers: `realtime`, and the secret. */
export const realtimeProtocols = (secret: string) => ['realtime', `gateway-client-secret.${secret}`];

// ------------------------------------------------------------------ audio

/** `input` at `fromRate` as `toRate`: each output sample the mean of the
 * input samples it spans (a box filter, which keeps speech clear enough and
 * folds little above 12 kHz back), or linear interpolation when upsampling. */
export function resample(input: Float32Array, fromRate: number, toRate = REALTIME_SAMPLE_RATE): Float32Array {
  if (fromRate === toRate) return input.slice();
  const ratio = fromRate / toRate;
  const length = Math.floor(input.length / ratio);
  const output = new Float32Array(length);
  for (let index = 0; index < length; index++) {
    const start = index * ratio;
    if (ratio > 1) {
      const from = Math.floor(start);
      const to = Math.min(input.length, Math.floor(start + ratio));
      let sum = 0;
      for (let at = from; at < to; at++) sum += input[at];
      output[index] = to > from ? sum / (to - from) : input[from] ?? 0;
    } else {
      const at = Math.floor(start);
      const next = Math.min(input.length - 1, at + 1);
      const fraction = start - at;
      output[index] = input[at] * (1 - fraction) + input[next] * fraction;
    }
  }
  return output;
}

/** Samples in -1..1 as signed 16-bit PCM, clipped. */
export function floatToPcm16(samples: Float32Array): Int16Array {
  const pcm = new Int16Array(samples.length);
  for (let index = 0; index < samples.length; index++) {
    const value = Math.max(-1, Math.min(1, samples[index]));
    pcm[index] = value < 0 ? Math.round(value * 0x8000) : Math.round(value * 0x7fff);
  }
  return pcm;
}

/** 16-bit PCM as samples in -1..1. */
export function pcm16ToFloat(pcm: Int16Array): Float32Array {
  const samples = new Float32Array(pcm.length);
  for (let index = 0; index < pcm.length; index++) samples[index] = pcm[index] / 0x8000;
  return samples;
}

/** PCM16 as the base64 of its little-endian bytes, as events carry it. */
export function pcm16ToBase64(pcm: Int16Array): string {
  const bytes = new Uint8Array(pcm.length * 2);
  const view = new DataView(bytes.buffer);
  pcm.forEach((sample, index) => view.setInt16(index * 2, sample, true));
  let binary = '';
  for (let at = 0; at < bytes.length; at += 0x8000) binary += String.fromCharCode(...bytes.subarray(at, at + 0x8000));
  return btoa(binary);
}

/** The PCM16 an event's base64 carries; a trailing odd byte is dropped. */
export function base64ToPcm16(base64: string): Int16Array {
  const binary = atob(base64);
  const pcm = new Int16Array(binary.length >> 1);
  for (let index = 0; index < pcm.length; index++) {
    const low = binary.charCodeAt(index * 2);
    const high = binary.charCodeAt(index * 2 + 1);
    const value = (high << 8) | low;
    pcm[index] = value >= 0x8000 ? value - 0x10000 : value;
  }
  return pcm;
}

/** The microphone and the speaker, as a session uses them. */
export interface AudioIO {
  /** Called in the click that starts a session, so the browser lets audio
   * play. */
  prepare(): void;
  /** Starts the microphone; `onChunk` gets its audio as 24 kHz PCM16.
   * Rejects when the browser does not allow it. */
  startMic(onChunk: (pcm: Int16Array) => void): Promise<void>;
  stopMic(): void;
  /** Plays 24 kHz PCM16 after what is queued. */
  play(pcm: Int16Array): void;
  /** Stops what is playing and drops what is queued. */
  stopPlayback(): void;
  /** Lets go of the microphone and the audio context. */
  close(): void;
}

/** The browser's microphone and speaker through Web Audio: the microphone
 * through a ScriptProcessor (no worklet module to load), resampled to
 * 24 kHz; speech scheduled back to back as it arrives. */
export function browserAudio(): AudioIO {
  let context: AudioContext | null = null;
  let stream: MediaStream | null = null;
  let nodes: AudioNode[] = [];
  const playing = new Set<AudioBufferSourceNode>();
  let playhead = 0;
  let closed = false;
  const contextOf = () => {
    context ??= new AudioContext();
    return context;
  };
  const stopMic = () => {
    for (const node of nodes) node.disconnect();
    nodes = [];
    stream?.getTracks().forEach(track => track.stop());
    stream = null;
  };
  const stopPlayback = () => {
    for (const node of playing) {
      try {
        node.stop();
      } catch {
        // Already ended.
      }
    }
    playing.clear();
    playhead = 0;
  };
  return {
    prepare() {
      if (closed) return;
      void contextOf().resume().catch(() => {});
    },
    async startMic(onChunk) {
      const media = await navigator.mediaDevices.getUserMedia({ audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true } });
      // Closed while the browser asked: the microphone goes at once.
      if (closed) {
        media.getTracks().forEach(track => track.stop());
        return;
      }
      stopMic();
      stream = media;
      const audio = contextOf();
      const source = audio.createMediaStreamSource(media);
      const processor = audio.createScriptProcessor(4096, 1, 1);
      // A processor only runs when connected; silenced so it is not heard.
      const silence = audio.createGain();
      silence.gain.value = 0;
      processor.onaudioprocess = event => onChunk(floatToPcm16(resample(event.inputBuffer.getChannelData(0), audio.sampleRate)));
      source.connect(processor);
      processor.connect(silence);
      silence.connect(audio.destination);
      nodes = [source, processor, silence];
    },
    stopMic,
    play(pcm) {
      if (closed || pcm.length === 0) return;
      const audio = contextOf();
      const buffer = audio.createBuffer(1, pcm.length, REALTIME_SAMPLE_RATE);
      buffer.getChannelData(0).set(pcm16ToFloat(pcm));
      const node = audio.createBufferSource();
      node.buffer = buffer;
      node.connect(audio.destination);
      const at = Math.max(audio.currentTime, playhead);
      node.start(at);
      playhead = at + buffer.duration;
      playing.add(node);
      node.onended = () => playing.delete(node);
    },
    stopPlayback,
    close() {
      closed = true;
      stopMic();
      stopPlayback();
      void context?.close().catch(() => {});
      context = null;
    },
  };
}

// ----------------------------------------------------------------- events

/** The Realtime API's two shapes: GA (`session.type` is `realtime`, audio
 * settings under `audio`) and the beta (flat `input_audio_format` and the
 * like), which Azure's preview API versions still speak. */
export type Dialect = 'ga' | 'beta';

/** The shape a session speaks, from its `session.created` event. */
export function dialectOf(session: unknown): Dialect {
  if (!session || typeof session !== 'object') return 'ga';
  const value = session as Record<string, unknown>;
  if (value.type === 'realtime' || 'audio' in value) return 'ga';
  return 'input_audio_format' in value || 'modalities' in value ? 'beta' : 'ga';
}

/** What the playground sets on a session. Blank instructions keep the
 * model's own. */
export type VoiceSettings = { voice: string; instructions: string; transcribe: boolean };

/** The `session.update` the playground sends once the session exists: PCM16
 * at 24 kHz both ways, the server's voice activity detection to take turns,
 * the voice, and (when asked) transcripts of what the user says. */
export function sessionUpdate(dialect: Dialect, settings: VoiceSettings): Record<string, unknown> {
  const instructions = settings.instructions.trim() ? { instructions: settings.instructions } : {};
  if (dialect === 'beta') {
    return {
      type: 'session.update',
      session: {
        ...instructions,
        voice: settings.voice,
        input_audio_format: 'pcm16',
        output_audio_format: 'pcm16',
        turn_detection: { type: 'server_vad' },
        ...(settings.transcribe ? { input_audio_transcription: { model: TRANSCRIPTION_MODEL } } : {}),
      },
    };
  }
  const format = { type: 'audio/pcm', rate: REALTIME_SAMPLE_RATE };
  return {
    type: 'session.update',
    session: {
      type: 'realtime',
      ...instructions,
      audio: {
        input: {
          format,
          turn_detection: { type: 'server_vad' },
          ...(settings.transcribe ? { transcription: { model: TRANSCRIPTION_MODEL } } : {}),
        },
        output: { format, voice: settings.voice },
      },
    },
  };
}

/** The events that say `text` as the user and ask for a response. */
export function textEvents(text: string): Record<string, unknown>[] {
  return [
    { type: 'conversation.item.create', item: { type: 'message', role: 'user', content: [{ type: 'input_text', text }] } },
    { type: 'response.create' },
  ];
}

/** The usage a `response.done` reports, in the playground's terms: audio
 * input as the gateway charges it, without the cached part. Null when it
 * reports none. */
export function realtimeUsage(usage: unknown): Usage | null {
  if (!usage || typeof usage !== 'object') return null;
  const value = usage as { input_tokens?: number; output_tokens?: number; input_token_details?: { cached_tokens?: number; audio_tokens?: number; cached_tokens_details?: { audio_tokens?: number } }; output_token_details?: { audio_tokens?: number } };
  if (typeof value.input_tokens !== 'number' || typeof value.output_tokens !== 'number') return null;
  const cached = value.input_token_details?.cached_tokens ?? 0;
  const audioIn = value.input_token_details?.audio_tokens ?? 0;
  const cachedAudio = value.input_token_details?.cached_tokens_details?.audio_tokens ?? 0;
  const audioOut = value.output_token_details?.audio_tokens ?? 0;
  return {
    input_tokens: value.input_tokens,
    output_tokens: value.output_tokens,
    ...(cached ? { cached_input_tokens: cached } : {}),
    ...(audioIn - cachedAudio > 0 ? { audio_input_tokens: audioIn - cachedAudio } : {}),
    ...(audioOut ? { audio_output_tokens: audioOut } : {}),
  };
}

/** Problem codes a budget or limit refuses the next response with. */
const limitTexts: Record<string, string> = {
  quota_exceeded: 'A budget has no room for the next response.',
  rate_limit_exceeded: 'A rate limit has no room for the next response.',
  concurrency_limit_exceeded: 'Too many requests are in flight for the next response.',
};

/** An `error` event in plain language. */
export function realtimeErrorText(code: string | undefined, message: string | undefined): string {
  switch (code) {
    case 'realtime_output_cap_exceeded': return 'That asked for longer responses than the model’s output cap, so it was not sent.';
    case 'tools_unsupported': return 'This model takes no function tools here, so that was not sent.';
    case 'realtime_event_invalid': return 'The gateway could not read an event, so it was not sent.';
    case 'realtime_event_too_large': return 'An event was larger than 1 MiB, so it was not sent.';
    case 'realtime_session_expired': return 'The session reached its longest length, so the gateway ends it.';
    case 'provider_failure': return 'The provider’s session failed.';
    default:
      if (code && limitTexts[code]) return `${limitTexts[code]} The gateway stops the session.`;
      return message || 'The session reported an error.';
  }
}

/** Why a session closed, in plain language. */
export function closeText(code: number, reason: string): string {
  switch (code) {
    case 1000: return 'The session ended.';
    case 1008: return `${limitTexts[reason] ?? 'A budget or limit refused the next response.'} The gateway closed the session${reason ? ` (${reason})` : ''}.`;
    case 1009: return 'A message was larger than the gateway takes (2 MiB), so it closed the session.';
    case 1011: return 'The provider’s session failed, so the gateway closed it.';
    case 1006: return 'The connection was lost.';
    default: return `The session closed (${code}${reason ? `: ${reason}` : ''}).`;
  }
}

// ---------------------------------------------------------------- session

/** A WebSocket as the session uses it; the browser's, or a test's. */
export interface SocketLike {
  readonly readyState: number;
  onopen: ((event: Event) => void) | null;
  onmessage: ((event: MessageEvent) => void) | null;
  onclose: ((event: CloseEvent) => void) | null;
  onerror: ((event: Event) => void) | null;
  send(data: string): void;
  close(code?: number, reason?: string): void;
}

export type RealtimeDeps = {
  mintSecret: (apiKey: string, request: ClientSecretRequest, signal?: AbortSignal) => Promise<ClientSecret>;
  openSocket: (url: string, protocols: string[]) => SocketLike;
  audio: () => AudioIO;
  /** The gateway's address the socket opens on: the page's origin. */
  origin: string;
};

export const browserDeps = (): RealtimeDeps => ({
  mintSecret: mintClientSecret,
  openSocket: (url, protocols) => new WebSocket(url, protocols),
  audio: browserAudio,
  origin: location.origin,
});

/** `minting` a secret, `connecting` the socket, `open`, `closing` after
 * Stop, `closed` (the session or the attempt over). */
export type VoiceState = 'idle' | 'minting' | 'connecting' | 'open' | 'closing' | 'closed';
/** One line of the transcript: what the user said (heard or typed) or what
 * the model said, as it arrives. */
export type TranscriptLine = { key: string; role: 'user' | 'assistant'; text: string; done: boolean; typed?: boolean };
/** One response of the session, once it is done: its usage and estimated
 * cost. */
export type ResponseRecord = { id: string; index: number; status: string | null; usage: Usage | null; cost: number | null };
export type VoiceNotice = { key: number; text: string; code?: string };
export type VoiceSnapshot = {
  state: VoiceState;
  transcript: TranscriptLine[];
  responses: ResponseRecord[];
  /** Error events, in plain language. */
  errors: VoiceNotice[];
  /** A failure before the socket opened: the secret refused, say. */
  failure: InferenceError | null;
  /** How the session closed, once it did. */
  closed: { code: number; reason: string; text: string; byUser: boolean } | null;
  /** Whether the microphone is on, and whether it was refused. */
  mic: 'off' | 'starting' | 'on' | 'muted' | 'denied';
  /** The user is speaking, as the server's voice detection hears it. */
  speaking: boolean;
};

export const emptySnapshot = (): VoiceSnapshot => ({ state: 'idle', transcript: [], responses: [], errors: [], failure: null, closed: null, mic: 'off', speaking: false });

const OPEN = 1;
const CONNECTING = 0;

/** One realtime session in the playground: mint a secret with the page's
 * key, open the socket with it, send the settings once the session exists,
 * stream the microphone, play what the model says, and keep the transcript
 * and each response's usage. Every change is reported through `onChange`;
 * after `dispose` none is. */
export class RealtimeSession {
  private snapshot: VoiceSnapshot = emptySnapshot();
  private socket: SocketLike | null = null;
  private audio: AudioIO | null = null;
  private abort: AbortController | null = null;
  private disposed = false;
  private stopped = false;
  private muted = false;
  private wantMic = false;
  private pending: Int16Array[] = [];
  private pendingSamples = 0;
  private notices = 0;

  constructor(
    private readonly deps: RealtimeDeps,
    private readonly model: { alias: string; price: CatalogPrice | null },
    private readonly settings: VoiceSettings,
    private readonly onChange: (snapshot: VoiceSnapshot) => void,
  ) {}

  get state(): VoiceState {
    return this.snapshot.state;
  }

  private update(change: Partial<VoiceSnapshot> | ((current: VoiceSnapshot) => Partial<VoiceSnapshot>)) {
    if (this.disposed) return;
    const next = typeof change === 'function' ? change(this.snapshot) : change;
    this.snapshot = { ...this.snapshot, ...next };
    this.onChange(this.snapshot);
  }

  /** Starts the session with `apiKey` (the page's key, or a promise of it);
   * with `mic`, the microphone once it opens. Call it in the click that
   * starts it, so the browser lets audio play. */
  async start(apiKey: string | Promise<string | null>, { mic }: { mic: boolean }): Promise<void> {
    if (this.snapshot.state !== 'idle') return;
    this.wantMic = mic;
    this.audio = this.deps.audio();
    this.audio.prepare();
    const controller = new AbortController();
    this.abort = controller;
    this.update({ state: 'minting' });
    let secret: ClientSecret;
    try {
      const key = await apiKey;
      if (this.stopped || this.disposed) return;
      if (!key) {
        this.finish(null);
        return;
      }
      secret = await this.deps.mintSecret(key, { model: this.model.alias, expires_in: SECRET_SECONDS }, controller.signal);
    } catch (caught) {
      // Stopped meanwhile: `stop` has said so.
      if (this.disposed || this.stopped) return;
      const stopped = caught instanceof DOMException && caught.name === 'AbortError';
      this.finish(stopped ? null : caught instanceof InferenceError ? caught : new InferenceError(0, 'request_failed', caught instanceof Error ? caught.message : 'The client secret could not be made.', null));
      return;
    } finally {
      if (this.abort === controller) this.abort = null;
    }
    if (this.stopped || this.disposed) return;
    this.update({ state: 'connecting' });
    let socket: SocketLike;
    try {
      socket = this.deps.openSocket(realtimeUrl(this.deps.origin, this.model.alias), realtimeProtocols(secret.value));
    } catch (caught) {
      this.finish(new InferenceError(0, 'network_error', caught instanceof Error ? caught.message : 'The session could not be opened.', null));
      return;
    }
    this.socket = socket;
    socket.onopen = () => {
      if (this.disposed || this.socket !== socket) return;
      this.update({ state: 'open' });
    };
    socket.onmessage = event => {
      if (this.disposed || this.socket !== socket) return;
      if (typeof event.data === 'string') this.receive(event.data);
    };
    socket.onerror = () => {
      // A close event follows, with what is known.
    };
    socket.onclose = event => {
      if (this.socket !== socket) return;
      this.socket = null;
      const opened = this.snapshot.state === 'open' || this.snapshot.state === 'closing';
      const byUser = this.stopped;
      const text = byUser
        ? 'You ended the session.'
        : !opened && event.code === 1006
          ? 'The session did not open: the gateway refused it or could not be reached. The secret may have expired, or the alias may have no realtime route.'
          : closeText(event.code, event.reason);
      this.release();
      this.update({ state: 'closed', closed: { code: event.code, reason: event.reason, text, byUser }, speaking: false, mic: this.snapshot.mic === 'denied' ? 'denied' : 'off' });
    };
  }

  /** Sends what the user typed, and asks for a response. */
  sendText(text: string): boolean {
    const socket = this.socket;
    if (!socket || socket.readyState !== OPEN || this.snapshot.state !== 'open' || !text.trim()) return false;
    for (const event of textEvents(text)) socket.send(JSON.stringify(event));
    this.update(current => ({ transcript: [...current.transcript, { key: `typed-${current.transcript.length}`, role: 'user', text, done: true, typed: true }] }));
    return true;
  }

  /** Mutes or unmutes the microphone: muted, nothing is sent. */
  setMuted(muted: boolean) {
    this.muted = muted;
    if (this.snapshot.mic === 'on' || this.snapshot.mic === 'muted') this.update({ mic: muted ? 'muted' : 'on' });
    // What was heard before muting is dropped, its count with it, so the
    // first piece after unmuting holds only what is heard then.
    if (muted) {
      this.pending = [];
      this.pendingSamples = 0;
    }
  }

  /** Ends the session cleanly (1000), or the attempt to open one. */
  stop() {
    if (this.stopped) return;
    this.stopped = true;
    this.abort?.abort();
    const socket = this.socket;
    this.audio?.stopMic();
    this.audio?.stopPlayback();
    if (socket && (socket.readyState === OPEN || socket.readyState === CONNECTING)) {
      this.update({ state: 'closing', mic: this.snapshot.mic === 'denied' ? 'denied' : 'off' });
      socket.close(1000, 'stopped');
      return;
    }
    if (this.snapshot.state !== 'closed') this.finish(null, true);
  }

  /** Stops the session and lets go of everything; reports nothing more. */
  dispose() {
    this.stop();
    this.disposed = true;
    if (this.socket) {
      this.socket.onopen = this.socket.onmessage = this.socket.onerror = this.socket.onclose = null;
      this.socket = null;
    }
    this.release();
  }

  private release() {
    this.audio?.close();
    this.audio = null;
    this.pending = [];
    this.pendingSamples = 0;
  }

  /** The attempt ended before a socket did: with `failure`, or stopped. */
  private finish(failure: InferenceError | null, byUser = this.stopped) {
    this.release();
    this.update({
      state: 'closed',
      failure,
      closed: failure ? null : { code: 1000, reason: '', text: byUser ? 'You ended the session.' : 'No key to open the session with.', byUser },
    });
  }

  private send(event: Record<string, unknown>) {
    const socket = this.socket;
    if (socket && socket.readyState === OPEN) socket.send(JSON.stringify(event));
  }

  private async startMic() {
    const audio = this.audio;
    if (!audio || this.stopped) return;
    this.update({ mic: 'starting' });
    try {
      await audio.startMic(pcm => this.heard(pcm));
    } catch {
      this.update({ mic: 'denied' });
      return;
    }
    if (this.disposed || this.stopped || this.audio !== audio) {
      audio.stopMic();
      return;
    }
    this.update({ mic: this.muted ? 'muted' : 'on' });
  }

  /** Microphone audio: sent in pieces of about 100 ms. */
  private heard(pcm: Int16Array) {
    if (this.muted || this.snapshot.state !== 'open') return;
    this.pending.push(pcm);
    this.pendingSamples += pcm.length;
    if (this.pendingSamples < CHUNK_SAMPLES) return;
    const joined = new Int16Array(this.pendingSamples);
    let at = 0;
    for (const piece of this.pending) {
      joined.set(piece, at);
      at += piece.length;
    }
    this.pending = [];
    this.pendingSamples = 0;
    this.send({ type: 'input_audio_buffer.append', audio: pcm16ToBase64(joined) });
  }

  private line(key: string, role: TranscriptLine['role'], change: (line: TranscriptLine) => TranscriptLine) {
    this.update(current => {
      const at = current.transcript.findIndex(line => line.key === key);
      const line = at >= 0 ? current.transcript[at] : { key, role, text: '', done: false };
      const next = change(line);
      return { transcript: at >= 0 ? current.transcript.map((item, index) => (index === at ? next : item)) : [...current.transcript, next] };
    });
  }

  /** Acts on one event of the session. */
  private receive(data: string) {
    let event: Record<string, unknown> & { type?: string };
    try {
      event = JSON.parse(data);
    } catch {
      return;
    }
    const text = (name: string) => (typeof event[name] === 'string' ? event[name] as string : '');
    const responseKey = () => `response-${text('response_id')}-${text('item_id')}`;
    switch (event.type) {
      case 'session.created': {
        this.send(sessionUpdate(dialectOf(event.session), this.settings));
        if (this.wantMic) void this.startMic();
        break;
      }
      case 'input_audio_buffer.speech_started':
        // The user talks over the model: what it was saying stops.
        this.audio?.stopPlayback();
        this.update({ speaking: true });
        if (text('item_id')) this.line(`user-${text('item_id')}`, 'user', line => line);
        break;
      case 'input_audio_buffer.speech_stopped':
        this.update({ speaking: false });
        break;
      case 'conversation.item.input_audio_transcription.delta':
        this.line(`user-${text('item_id')}`, 'user', line => ({ ...line, text: line.text + text('delta') }));
        break;
      case 'conversation.item.input_audio_transcription.completed':
        this.line(`user-${text('item_id')}`, 'user', line => ({ ...line, text: text('transcript'), done: true }));
        break;
      case 'response.output_audio.delta':
      case 'response.audio.delta':
        if (text('delta')) this.audio?.play(base64ToPcm16(text('delta')));
        break;
      case 'response.output_audio_transcript.delta':
      case 'response.audio_transcript.delta':
      case 'response.output_text.delta':
      case 'response.text.delta':
        this.line(responseKey(), 'assistant', line => ({ ...line, text: line.text + text('delta') }));
        break;
      case 'response.output_audio_transcript.done':
      case 'response.audio_transcript.done':
        this.line(responseKey(), 'assistant', line => ({ ...line, text: text('transcript') || line.text, done: true }));
        break;
      case 'response.output_text.done':
      case 'response.text.done':
        this.line(responseKey(), 'assistant', line => ({ ...line, text: text('text') || line.text, done: true }));
        break;
      case 'response.done': {
        const response = (event.response ?? {}) as { id?: string; status?: string; usage?: unknown };
        const usage = realtimeUsage(response.usage);
        this.update(current => ({
          responses: [...current.responses, {
            id: response.id ?? `response-${current.responses.length}`,
            index: current.responses.length,
            status: response.status ?? null,
            usage,
            cost: estimateCost(usage, this.model.price),
          }],
          transcript: current.transcript.map(line => (line.role === 'assistant' && response.id && line.key.startsWith(`response-${response.id}-`) ? { ...line, done: true } : line)),
        }));
        break;
      }
      case 'error': {
        const error = (event.error ?? {}) as { code?: string; message?: string };
        this.update(current => ({ errors: [...current.errors, { key: ++this.notices, text: realtimeErrorText(error.code, error.message), ...(error.code ? { code: error.code } : {}) }] }));
        break;
      }
      default:
        break;
    }
  }
}

/** The sessions' usage added up, and their estimated cost (null when no
 * response was priced). */
export function sessionTotals(responses: ResponseRecord[]): { input: number; output: number; cost: number | null } {
  let cost: number | null = null;
  let input = 0;
  let output = 0;
  for (const response of responses) {
    input += response.usage?.input_tokens ?? 0;
    output += response.usage?.output_tokens ?? 0;
    if (response.cost !== null) cost = (cost ?? 0) + response.cost;
  }
  return { input, output, cost };
}
