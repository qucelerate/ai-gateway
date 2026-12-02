import { afterEach, describe, expect, it, vi } from 'vitest';
import type { CatalogDeployment, CatalogRoute } from './api';
import { InferenceError } from './playground-api';
import {
  RealtimeSession, base64ToPcm16, browserAudio, closeText, dialectOf, floatToPcm16, mintClientSecret, pcm16ToBase64, pcm16ToFloat,
  realtimeErrorText, realtimeModels, realtimeUrl, realtimeUsage, resample, sessionTotals, sessionUpdate,
  type AudioIO, type ClientSecretRequest, type RealtimeDeps, type SocketLike, type VoiceSnapshot,
} from './playground-realtime';

/** A WebSocket the test drives: it records what the session sends and
 * delivers what the test says the gateway sent. */
class FakeSocket implements SocketLike {
  readyState = 0;
  onopen: ((event: Event) => void) | null = null;
  onmessage: ((event: MessageEvent) => void) | null = null;
  onclose: ((event: CloseEvent) => void) | null = null;
  onerror: ((event: Event) => void) | null = null;
  sent: Record<string, unknown>[] = [];
  closedWith: { code?: number; reason?: string } | null = null;
  constructor(public url: string, public protocols: string[]) {}
  send(data: string) { this.sent.push(JSON.parse(data)); }
  close(code?: number, reason?: string) {
    this.closedWith = { code, reason };
    this.readyState = 2;
  }
  open() {
    this.readyState = 1;
    this.onopen?.(new Event('open'));
  }
  deliver(event: Record<string, unknown>) { this.onmessage?.({ data: JSON.stringify(event) } as MessageEvent); }
  closed(code: number, reason = '') {
    this.readyState = 3;
    this.onclose?.({ code, reason } as CloseEvent);
  }
}

/** Audio the test drives: the microphone's callback is kept, to speak into. */
function fakeAudio() {
  const io = {
    prepared: 0,
    micStarted: 0,
    micStopped: 0,
    played: [] as Int16Array[],
    playbackStopped: 0,
    closed: 0,
    deny: false,
    onChunk: null as ((pcm: Int16Array) => void) | null,
    prepare() { io.prepared += 1; },
    async startMic(onChunk: (pcm: Int16Array) => void) {
      if (io.deny) throw new DOMException('denied', 'NotAllowedError');
      io.micStarted += 1;
      io.onChunk = onChunk;
    },
    stopMic() { io.micStopped += 1; io.onChunk = null; },
    play(pcm: Int16Array) { io.played.push(pcm); },
    stopPlayback() { io.playbackStopped += 1; },
    close() { io.closed += 1; io.onChunk = null; },
  };
  return io satisfies AudioIO;
}

const price = {
  id: 'p', currency: 'USD', input_minor_per_token: 400, output_minor_per_token: 1600, cached_input_minor_per_token: 40,
  reasoning_minor_per_token: 0, other_minor_per_token: 0, source: 'admin', source_version: '1', confidence: 'known' as const,
  audio_input_minor_per_token: 3200, audio_output_minor_per_token: 6400,
};

function setup({ mint }: { mint?: (key: string, request: ClientSecretRequest) => Promise<{ value: string; expires_at: number; model: string }> } = {}) {
  const sockets: FakeSocket[] = [];
  const audio = fakeAudio();
  const mintSecret = vi.fn(mint ?? (async (_key: string, request: ClientSecretRequest) => ({ value: 'gwrt_secret', expires_at: 1, model: request.model })));
  const deps: RealtimeDeps = {
    mintSecret,
    openSocket: (url, protocols) => {
      const socket = new FakeSocket(url, protocols);
      sockets.push(socket);
      return socket;
    },
    audio: () => audio,
    origin: 'https://gateway.example.com',
  };
  const snapshots: VoiceSnapshot[] = [];
  const session = new RealtimeSession(deps, { alias: 'voice x', price }, { voice: 'marin', instructions: 'Be brief.', transcribe: true }, snapshot => snapshots.push(snapshot));
  const last = () => snapshots[snapshots.length - 1];
  return { session, sockets, audio, mintSecret, snapshots, last };
}

const flush = async () => { for (let i = 0; i < 5; i++) await Promise.resolve(); };

describe('realtime session (D-039)', () => {
  it('mints a secret with the key, opens the socket with it, sets the session up and streams both ways', async () => {
    const { session, sockets, audio, mintSecret, snapshots, last } = setup();
    const started = session.start('gw_key', { mic: true });
    // Prepared in the click, before anything is awaited.
    expect(audio.prepared).toBe(1);
    expect(last().state).toBe('minting');
    await started;
    expect(mintSecret).toHaveBeenCalledWith('gw_key', { model: 'voice x', expires_in: 60 }, expect.any(AbortSignal));
    const [socket] = sockets;
    expect(socket.url).toBe('wss://gateway.example.com/api/inference/v1/realtime?model=voice%20x');
    expect(socket.protocols).toEqual(['realtime', 'gateway-client-secret.gwrt_secret']);
    expect(last().state).toBe('connecting');
    socket.open();
    expect(last().state).toBe('open');

    // The settings go once the session exists, in its shape.
    socket.deliver({ type: 'session.created', session: { type: 'realtime', audio: {} } });
    await flush();
    expect(socket.sent[0]).toEqual({
      type: 'session.update',
      session: {
        type: 'realtime',
        instructions: 'Be brief.',
        audio: {
          input: { format: { type: 'audio/pcm', rate: 24000 }, turn_detection: { type: 'server_vad' }, transcription: { model: 'whisper-1' } },
          output: { format: { type: 'audio/pcm', rate: 24000 }, voice: 'marin' },
        },
      },
    });
    expect(audio.micStarted).toBe(1);
    expect(last().mic).toBe('on');

    // Microphone audio goes in pieces of 100 ms.
    audio.onChunk!(new Int16Array(1200).fill(1));
    expect(socket.sent).toHaveLength(1);
    audio.onChunk!(new Int16Array(1200).fill(-2));
    expect(socket.sent[1].type).toBe('input_audio_buffer.append');
    const appended = base64ToPcm16(socket.sent[1].audio as string);
    expect(appended).toHaveLength(2400);
    expect([appended[0], appended[2399]]).toEqual([1, -2]);

    // The user speaks over the model: its speech stops; the transcript fills.
    socket.deliver({ type: 'input_audio_buffer.speech_started', item_id: 'item_1' });
    expect(audio.playbackStopped).toBe(1);
    expect(last().speaking).toBe(true);
    socket.deliver({ type: 'input_audio_buffer.speech_stopped', item_id: 'item_1' });
    socket.deliver({ type: 'conversation.item.input_audio_transcription.completed', item_id: 'item_1', transcript: 'What is a gateway?' });
    socket.deliver({ type: 'response.created', response: { id: 'resp_1' } });
    const speech = pcm16ToBase64(new Int16Array([5, -5, 7]));
    socket.deliver({ type: 'response.output_audio.delta', response_id: 'resp_1', item_id: 'item_2', delta: speech });
    // The beta name plays too.
    socket.deliver({ type: 'response.audio.delta', response_id: 'resp_1', item_id: 'item_2', delta: speech });
    expect(audio.played.map(pcm => [...pcm])).toEqual([[5, -5, 7], [5, -5, 7]]);
    socket.deliver({ type: 'response.output_audio_transcript.delta', response_id: 'resp_1', item_id: 'item_2', delta: 'A gate' });
    socket.deliver({ type: 'response.output_audio_transcript.delta', response_id: 'resp_1', item_id: 'item_2', delta: 'way.' });
    expect(last().transcript).toEqual([
      { key: 'user-item_1', role: 'user', text: 'What is a gateway?', done: true },
      { key: 'response-resp_1-item_2', role: 'assistant', text: 'A gateway.', done: false },
    ]);
    socket.deliver({
      type: 'response.done',
      response: {
        id: 'resp_1', status: 'completed',
        usage: { input_tokens: 100, output_tokens: 80, input_token_details: { cached_tokens: 30, audio_tokens: 60, cached_tokens_details: { audio_tokens: 10 } }, output_token_details: { audio_tokens: 60 } },
      },
    });
    expect(last().transcript[1].done).toBe(true);
    expect(last().responses).toEqual([{
      id: 'resp_1', index: 0, status: 'completed',
      usage: { input_tokens: 100, output_tokens: 80, cached_input_tokens: 30, audio_input_tokens: 50, audio_output_tokens: 60 },
      // 20 text in at 400, 30 cached at 40, 50 audio in at 3200, 20 text out at 1600, 60 audio out at 6400.
      cost: 20 * 400 + 30 * 40 + 50 * 3200 + 20 * 1600 + 60 * 6400,
    }]);
    expect(sessionTotals(last().responses)).toEqual({ input: 100, output: 80, cost: 20 * 400 + 30 * 40 + 50 * 3200 + 20 * 1600 + 60 * 6400 });

    // Typed text, as a fallback without a microphone.
    expect(session.sendText('And in French?')).toBe(true);
    expect(socket.sent.slice(-2)).toEqual([
      { type: 'conversation.item.create', item: { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'And in French?' }] } },
      { type: 'response.create' },
    ]);
    expect(last().transcript.at(-1)).toMatchObject({ role: 'user', text: 'And in French?', typed: true });
    expect(snapshots.length).toBeGreaterThan(5);
  });

  it('speaks the beta shape to a session that does', async () => {
    const { session, sockets } = setup();
    await session.start('gw_key', { mic: false });
    sockets[0].open();
    sockets[0].deliver({ type: 'session.created', session: { object: 'realtime.session', modalities: ['audio', 'text'], input_audio_format: 'pcm16' } });
    expect(sockets[0].sent[0]).toEqual({
      type: 'session.update',
      session: {
        instructions: 'Be brief.', voice: 'marin', input_audio_format: 'pcm16', output_audio_format: 'pcm16',
        turn_detection: { type: 'server_vad' }, input_audio_transcription: { model: 'whisper-1' },
      },
    });
    expect(sessionUpdate('beta', { voice: 'alloy', instructions: ' ', transcribe: false })).toEqual({
      type: 'session.update',
      session: { voice: 'alloy', input_audio_format: 'pcm16', output_audio_format: 'pcm16', turn_detection: { type: 'server_vad' } },
    });
    expect(dialectOf({ type: 'realtime' })).toBe('ga');
    expect(dialectOf(null)).toBe('ga');
    // The beta's text events fill the transcript too.
    sockets[0].deliver({ type: 'response.text.delta', response_id: 'r', item_id: 'i', delta: 'Hi' });
    sockets[0].deliver({ type: 'response.text.done', response_id: 'r', item_id: 'i', text: 'Hi!' });
  });

  it('shows an error event in plain words and keeps the session open', async () => {
    const { session, sockets, last } = setup();
    await session.start('gw_key', { mic: false });
    sockets[0].open();
    sockets[0].deliver({ type: 'error', error: { type: 'invalid_request_error', code: 'realtime_output_cap_exceeded', message: 'max_output_tokens 9000 exceeds 4096', event_id: 'e1' } });
    sockets[0].deliver({ type: 'error', error: { message: 'Something upstream.' } });
    expect(last().errors).toEqual([
      { key: 1, text: 'That asked for longer responses than the model’s output cap, so it was not sent.', code: 'realtime_output_cap_exceeded' },
      { key: 2, text: 'Something upstream.' },
    ]);
    expect(last().state).toBe('open');
  });

  it('says a budget stopped the session on 1008, with its code, and lets go of the microphone', async () => {
    const { session, sockets, audio, last } = setup();
    await session.start('gw_key', { mic: true });
    sockets[0].open();
    sockets[0].deliver({ type: 'session.created', session: { type: 'realtime' } });
    await flush();
    sockets[0].deliver({ type: 'error', error: { code: 'quota_exceeded', message: 'budget exhausted' } });
    sockets[0].closed(1008, 'quota_exceeded');
    expect(last().errors[0].text).toBe('A budget has no room for the next response. The gateway stops the session.');
    expect(last().state).toBe('closed');
    expect(last().closed).toEqual({
      code: 1008, reason: 'quota_exceeded', byUser: false,
      text: 'A budget has no room for the next response. The gateway closed the session (quota_exceeded).',
    });
    expect(audio.closed).toBe(1);
    expect(last().mic).toBe('off');
    expect(session.sendText('still there?')).toBe(false);
  });

  it('stops cleanly: closes 1000, stops the microphone and the speaker, and says so', async () => {
    const { session, sockets, audio, last } = setup();
    await session.start('gw_key', { mic: true });
    sockets[0].open();
    sockets[0].deliver({ type: 'session.created', session: { type: 'realtime' } });
    await flush();
    session.stop();
    expect(sockets[0].closedWith).toEqual({ code: 1000, reason: 'stopped' });
    expect(audio.micStopped).toBe(1);
    expect(audio.playbackStopped).toBe(1);
    expect(last().state).toBe('closing');
    // Audio still arriving is not sent.
    audio.onChunk?.(new Int16Array(4800));
    expect(sockets[0].sent).toHaveLength(1);
    sockets[0].closed(1000, 'stopped');
    expect(last().state).toBe('closed');
    expect(last().closed).toMatchObject({ byUser: true, text: 'You ended the session.' });
    expect(audio.closed).toBe(1);
  });

  it('stopped while the secret is made opens no socket', async () => {
    let release: () => void = () => {};
    const { session, sockets, audio, last } = setup({
      mint: (_key, request) => new Promise(resolve => { release = () => resolve({ value: 'gwrt_late', expires_at: 1, model: request.model }); }),
    });
    const started = session.start('gw_key', { mic: true });
    await flush();
    session.stop();
    expect(last()).toMatchObject({ state: 'closed', closed: { byUser: true } });
    release();
    await started;
    expect(sockets).toHaveLength(0);
    expect(audio.closed).toBe(1);
  });

  it('after dispose reports nothing and detaches from the socket', async () => {
    const { session, sockets, audio, snapshots } = setup();
    await session.start('gw_key', { mic: false });
    sockets[0].open();
    const seen = snapshots.length;
    session.dispose();
    expect(sockets[0].closedWith).toEqual({ code: 1000, reason: 'stopped' });
    expect(sockets[0].onmessage).toBeNull();
    expect(sockets[0].onclose).toBeNull();
    expect(audio.closed).toBe(1);
    // The closing snapshot was the last.
    expect(snapshots.length).toBe(seen + 1);
  });

  it('shows a refused secret as the gateway’s problem, and no key as no session', async () => {
    const refused = setup({ mint: async () => { throw new InferenceError(404, 'realtime_unsupported', 'voice x has no realtime route.', 'req-1'); } });
    await refused.session.start('gw_key', { mic: false });
    expect(refused.last().state).toBe('closed');
    expect(refused.last().failure).toMatchObject({ status: 404, code: 'realtime_unsupported' });
    expect(refused.sockets).toHaveLength(0);
    expect(refused.audio.closed).toBe(1);

    const keyless = setup();
    await keyless.session.start(Promise.resolve(null), { mic: false });
    expect(keyless.mintSecret).not.toHaveBeenCalled();
    expect(keyless.last().closed?.text).toBe('No key to open the session with.');
  });

  it('keeps the session when the microphone is refused, for typing', async () => {
    const { session, sockets, audio, last } = setup();
    audio.deny = true;
    await session.start('gw_key', { mic: true });
    sockets[0].open();
    sockets[0].deliver({ type: 'session.created', session: { type: 'realtime' } });
    await flush();
    expect(last().mic).toBe('denied');
    expect(session.sendText('Hello')).toBe(true);
  });

  it('mutes: nothing is sent while muted', async () => {
    const { session, sockets, audio, last } = setup();
    await session.start('gw_key', { mic: true });
    sockets[0].open();
    sockets[0].deliver({ type: 'session.created', session: { type: 'realtime' } });
    await flush();
    session.setMuted(true);
    expect(last().mic).toBe('muted');
    audio.onChunk!(new Int16Array(4800));
    expect(sockets[0].sent).toHaveLength(1);
    session.setMuted(false);
    audio.onChunk!(new Int16Array(4800));
    expect(sockets[0].sent).toHaveLength(2);
  });

  it('mutes mid-piece: what was heard before is dropped, and the next piece holds only new audio', async () => {
    const { session, sockets, audio } = setup();
    await session.start('gw_key', { mic: true });
    sockets[0].open();
    sockets[0].deliver({ type: 'session.created', session: { type: 'realtime' } });
    await flush();
    // Half a piece heard, then muted.
    audio.onChunk!(new Int16Array(1200).fill(7));
    session.setMuted(true);
    session.setMuted(false);
    audio.onChunk!(new Int16Array(1200).fill(3));
    expect(sockets[0].sent).toHaveLength(1);
    audio.onChunk!(new Int16Array(1200).fill(5));
    expect(sockets[0].sent).toHaveLength(2);
    const appended = base64ToPcm16(sockets[0].sent[1].audio as string);
    expect(appended).toHaveLength(2400);
    expect(appended.every(sample => sample === 3 || sample === 5)).toBe(true);
    expect([appended[0], appended[2399]]).toEqual([3, 5]);
  });

  it('says why a socket that never opened closed', async () => {
    const { session, sockets, last } = setup();
    await session.start('gw_key', { mic: false });
    sockets[0].closed(1006);
    expect(last().closed?.text).toMatch(/did not open/);
    expect(last().failure).toBeNull();
  });
});

describe('realtime helpers', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('lists realtime aliases with their shortest session, smallest cap and tools only where every deployment takes them', () => {
    const deployment = (id: string, seconds: number | null, cap: number, tools: boolean): CatalogDeployment => ({
      id, provider_account_id: 'a', adapter_instance_key: 'openai-main', family: 'openai', name: `rt-${id}`, model: 'gpt-realtime', location: null,
      operations: [{ operation: 'realtime', capability: { id: `c-${id}`, max_output_tokens: cap, tools, ...(seconds ? { realtime: { max_session_seconds: seconds, max_input_tokens: 32768 } } : {}) }, price }],
    });
    const route = (id: string, deploymentId: string, priority: number): CatalogRoute => ({
      id, alias: 'voice', operation: 'realtime', deployment_id: deploymentId, deployment_name: `rt-${deploymentId}`, model: 'gpt-realtime', family: 'openai', weight: 1, priority,
    });
    const chat: CatalogRoute = { ...route('c', 'a', 1), alias: 'chat', operation: 'chat' };
    const [voice, ...rest] = realtimeModels([route('1', 'a', 2), route('2', 'b', 1), chat], [deployment('a', 600, 4096, true), deployment('b', null, 2048, false)]);
    expect(rest).toEqual([]);
    expect(voice).toMatchObject({ alias: 'voice', deploymentName: 'rt-b', deployments: 2, maxSessionSeconds: 600, maxOutputTokens: 2048, tools: false, price });
    // No limits: the gateway's default.
    expect(realtimeModels([route('2', 'b', 1)], [deployment('b', null, 2048, false)])[0].maxSessionSeconds).toBe(1800);
  });

  it('mints a secret with the key alone and reads its problem when refused', async () => {
    const fetchMock = vi.fn(async (_url: string, init?: RequestInit) => {
      if (JSON.parse(String(init?.body)).model === 'gone') {
        return new Response(JSON.stringify({ code: 'realtime_unsupported', detail: 'No realtime route.' }), { status: 404, headers: { 'X-Request-Id': 'req-2' } });
      }
      return new Response(JSON.stringify({ value: 'gwrt_x', expires_at: 99, model: 'voice' }), { status: 200 });
    });
    vi.stubGlobal('fetch', fetchMock);
    await expect(mintClientSecret('gw_key', { model: 'voice', expires_in: 60 })).resolves.toEqual({ value: 'gwrt_x', expires_at: 99, model: 'voice' });
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe('/api/inference/v1/realtime/client_secrets');
    expect(init?.credentials).toBe('omit');
    expect(new Headers(init?.headers).get('Authorization')).toBe('Bearer gw_key');
    expect(JSON.parse(String(init?.body))).toEqual({ model: 'voice', expires_in: 60 });
    await expect(mintClientSecret('gw_key', { model: 'gone' })).rejects.toMatchObject({ status: 404, code: 'realtime_unsupported', requestId: 'req-2' });
    fetchMock.mockImplementationOnce(async () => { throw new TypeError('offline'); });
    await expect(mintClientSecret('gw_key', { model: 'voice' })).rejects.toMatchObject({ code: 'network_error' });
  });

  it('builds the socket address from the page', () => {
    expect(realtimeUrl('http://localhost:8080/', 'a/b')).toBe('ws://localhost:8080/api/inference/v1/realtime?model=a%2Fb');
  });

  it('converts audio: resamples, clips, and round-trips PCM16 through base64 little-endian', () => {
    expect(resample(new Float32Array(4800).fill(0.5), 48000)).toHaveLength(2400);
    expect(resample(new Float32Array([0, 1, 0, 1]), 48000, 24000)).toEqual(new Float32Array([0.5, 0.5]));
    expect(resample(new Float32Array([0, 1]), 12000, 24000)).toEqual(new Float32Array([0, 0.5, 1, 1]));
    expect([...floatToPcm16(new Float32Array([-2, -1, 0, 1, 2]))]).toEqual([-32768, -32768, 0, 32767, 32767]);
    const pcm = new Int16Array([0, 1, -1, 32767, -32768, 256]);
    expect(pcm16ToBase64(pcm)).toBe(btoa(String.fromCharCode(0, 0, 1, 0, 255, 255, 255, 127, 0, 128, 0, 1)));
    expect([...base64ToPcm16(pcm16ToBase64(pcm))]).toEqual([...pcm]);
    expect(pcm16ToFloat(new Int16Array([-32768, 16384]))).toEqual(new Float32Array([-1, 0.5]));
  });

  it('reads usage, and says errors and closes in plain words', () => {
    expect(realtimeUsage(null)).toBeNull();
    expect(realtimeUsage({ input_tokens: 5 })).toBeNull();
    expect(realtimeUsage({ input_tokens: 5, output_tokens: 3 })).toEqual({ input_tokens: 5, output_tokens: 3 });
    expect(realtimeErrorText('realtime_session_expired', 'x')).toBe('The session reached its longest length, so the gateway ends it.');
    expect(realtimeErrorText('rate_limit_exceeded', 'x')).toMatch(/rate limit/);
    expect(closeText(1000, '')).toBe('The session ended.');
    expect(closeText(1008, 'concurrency_limit_exceeded')).toMatch(/in flight.*\(concurrency_limit_exceeded\)/);
    expect(closeText(1008, 'something_new')).toBe('A budget or limit refused the next response. The gateway closed the session (something_new).');
    expect(closeText(1011, '')).toBe('The provider’s session failed, so the gateway closed it.');
    expect(closeText(4000, 'x')).toBe('The session closed (4000: x).');
  });
});

describe('browser audio', () => {
  afterEach(() => vi.unstubAllGlobals());

  /** Web Audio and getUserMedia as far as browserAudio uses them. */
  function fakeWebAudio() {
    const contexts: { closed: boolean; resumed: number; started: number[]; stopped: number }[] = [];
    const track = { stop: vi.fn() };
    let grant: (() => void) | null = null;
    const getUserMedia = vi.fn(() => new Promise<MediaStream>(resolve => { grant = () => resolve({ getTracks: () => [track] } as unknown as MediaStream); }));
    class FakeContext {
      state = { closed: false, resumed: 0, started: [] as number[], stopped: 0 };
      sampleRate = 48000;
      currentTime = 1;
      destination = {};
      constructor() { contexts.push(this.state); }
      resume() { this.state.resumed += 1; return Promise.resolve(); }
      close() { this.state.closed = true; return Promise.resolve(); }
      createMediaStreamSource() { return { connect: vi.fn(), disconnect: vi.fn() }; }
      createScriptProcessor() { return { connect: vi.fn(), disconnect: vi.fn(), onaudioprocess: null }; }
      createGain() { return { gain: { value: 1 }, connect: vi.fn(), disconnect: vi.fn() }; }
      createBuffer(_channels: number, length: number, rate: number) {
        const data = new Float32Array(length);
        return { duration: length / rate, getChannelData: () => data };
      }
      createBufferSource() {
        const state = this.state;
        return { buffer: null, connect: vi.fn(), onended: null, start: (at: number) => state.started.push(at), stop: () => { state.stopped += 1; } };
      }
    }
    vi.stubGlobal('AudioContext', FakeContext);
    vi.stubGlobal('navigator', { mediaDevices: { getUserMedia } });
    return { contexts, track, getUserMedia, grant: () => grant?.() };
  }

  it('streams the microphone at 24 kHz, plays speech back to back, and lets go of everything on close', async () => {
    const web = fakeWebAudio();
    const audio = browserAudio();
    audio.prepare();
    expect(web.contexts[0].resumed).toBe(1);
    const chunks: Int16Array[] = [];
    const started = audio.startMic(pcm => chunks.push(pcm));
    web.grant();
    await started;
    expect(web.getUserMedia).toHaveBeenCalledWith({ audio: { channelCount: 1, echoCancellation: true, noiseSuppression: true, autoGainControl: true } });
    audio.play(new Int16Array(2400));
    audio.play(new Int16Array(2400));
    // The second starts where the first ends: 0.1 s later.
    expect(web.contexts[0].started).toEqual([1, 1.1]);
    audio.stopPlayback();
    expect(web.contexts[0].stopped).toBe(2);
    audio.close();
    expect(web.track.stop).toHaveBeenCalled();
    expect(web.contexts[0].closed).toBe(true);
    // Closed: nothing more plays.
    audio.play(new Int16Array(10));
    expect(web.contexts).toHaveLength(1);
  });

  it('closed while the browser asks for the microphone, stops it once granted', async () => {
    const web = fakeWebAudio();
    const audio = browserAudio();
    const started = audio.startMic(() => {});
    audio.close();
    web.grant();
    await started;
    expect(web.track.stop).toHaveBeenCalled();
  });
});

describe('realtime code (D-039)', () => {
  it('mints with the client where it has the call, and raw HTTP everywhere', async () => {
    const { clientSecretSnippet, connectSnippet, hasRealtimeClient } = await import('./playground-realtime-code');
    const request = { model: 'voice', expires_in: 120 };
    expect(['python', 'rust', 'go', 'java', 'cpp', 'javascript', 'curl'].filter(language => hasRealtimeClient(language as never))).toEqual(['python', 'rust', 'go', 'java', 'cpp']);
    expect(clientSecretSnippet('rust', 'client', request, 'https://gw/').code).toContain('.realtime_client_secret("voice", Some(120), None)');
    expect(clientSecretSnippet('go', 'client', request, 'https://gw').code).toContain('ExpiresIn: 120,');
    expect(clientSecretSnippet('java', 'client', request, 'https://gw').code).toContain('new RealtimeClientSecretRequest("voice").withExpiresIn(120)');
    expect(clientSecretSnippet('cpp', 'client', request, 'https://gw').code).toContain('client.realtime_client_secret("voice", 120)');
    const js = clientSecretSnippet('javascript', 'client', request, 'https://gw');
    expect(js).toMatchObject({ style: 'raw', note: expect.stringMatching(/no JavaScript client/) });
    expect(js.code).toContain('"https://gw/api/inference/v1/realtime/client_secrets"');
    expect(clientSecretSnippet('cpp', 'raw', { model: 'voice' }, 'https://gw').code).toContain('"{\\"model\\":\\"voice\\"}"');
    const browser = connectSnippet('browser', 'a b', 'alloy', 'https://gw').code;
    expect(browser).toContain('"wss://gw/api/inference/v1/realtime?model=a%20b"');
    expect(browser).toContain('["realtime", `gateway-client-secret.${secret}`]');
    expect(connectSnippet('python', 'voice', 'alloy', 'http://localhost:8080').code).toContain('ws://localhost:8080/api/inference/v1/realtime?model=voice');
  });
});
