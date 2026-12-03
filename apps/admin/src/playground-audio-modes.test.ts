import { afterEach, describe, expect, it, vi } from 'vitest';
import type { CatalogDeployment, CatalogRoute } from './api';
import {
  audioModels, defaultVoice, hasAudioClient, sendSpeech, sendTranscription, sniffTranscriptionFormat, speechRequest, speechSnippet, speechUsage,
  transcriptionRequest, transcriptionSnippet, type SpeechRequest, type TranscriptionRequest,
} from './playground-audio-modes';
import { languages, type Language } from './playground-code';

const price = {
  id: 'p', currency: 'USD', input_minor_per_token: 0, output_minor_per_token: 0, cached_input_minor_per_token: 0,
  reasoning_minor_per_token: 0, other_minor_per_token: 0, source: 'list', source_version: '1', confidence: 'known' as const, minor_per_second: 10_000,
};
const deployment = (id: string, family: 'openai' | 'gemini', operation: 'transcription' | 'speech'): CatalogDeployment => ({
  id, provider_account_id: 'a', adapter_instance_key: 'k', family, name: `dep-${id}`, model: `model-${id}`, location: null,
  operations: [{ operation, capability: { id: `c-${id}`, max_output_tokens: 1 }, price }],
});
const route = (alias: string, id: string, operation: 'transcription' | 'speech', family: 'openai' | 'gemini', priority = 1): CatalogRoute => ({
  id: `r-${alias}-${id}`, alias, operation, deployment_id: id, deployment_name: `dep-${id}`, model: `model-${id}`, family, weight: 1, priority,
});
const ascii = (text: string) => new Uint8Array([...text].map(char => char.charCodeAt(0)));

afterEach(() => vi.unstubAllGlobals());

describe('playground audio modes (D-038)', () => {
  it('lists the aliases routed for each operation, by their preferred deployment', () => {
    const deployments = [deployment('1', 'openai', 'transcription'), deployment('2', 'openai', 'transcription'), deployment('3', 'gemini', 'speech')];
    const routes = [route('hear', '2', 'transcription', 'openai', 2), route('hear', '1', 'transcription', 'openai'), route('say', '3', 'speech', 'gemini')];
    expect(audioModels(routes, deployments, 'transcription')).toEqual([
      { alias: 'hear', model: 'model-1', deploymentName: 'dep-1', family: 'openai', location: null, deployments: 2, price },
    ]);
    const [say] = audioModels(routes, deployments, 'speech');
    expect(say.alias).toBe('say');
    expect(defaultVoice(say.family)).toBe('Kore');
    expect(defaultVoice('openai')).toBe('alloy');
    expect(defaultVoice('bedrock')).toBe('Joanna');
  });

  it('knows the containers a transcription takes by their bytes', () => {
    expect(sniffTranscriptionFormat(ascii('RIFF\0\0\0\0WAVE'))).toBe('wav');
    expect(sniffTranscriptionFormat(ascii('fLaC'))).toBe('flac');
    expect(sniffTranscriptionFormat(ascii('OggS'))).toBe('ogg');
    expect(sniffTranscriptionFormat(ascii('\0\0\0\x18ftypM4A '))).toBe('mp4');
    expect(sniffTranscriptionFormat(new Uint8Array([0x1a, 0x45, 0xdf, 0xa3]))).toBe('webm');
    expect(sniffTranscriptionFormat(ascii('ID3'))).toBe('mp3');
    expect(sniffTranscriptionFormat(ascii('hello'))).toBeNull();
  });

  it('builds a transcription request, leaving blank options out, and says what is wrong', () => {
    const form = { alias: 'hear', language: '', prompt: '', temperature: '' };
    const clip = { format: 'mp4' as const, bytes: 10 };
    expect(transcriptionRequest(form, clip)).toEqual({ request: { model: 'hear', fileName: 'clip.m4a' } });
    expect(transcriptionRequest({ ...form, language: ' en ', prompt: 'Names: Qucelerate', temperature: '0.2' }, clip).request)
      .toEqual({ model: 'hear', fileName: 'clip.m4a', language: 'en', prompt: 'Names: Qucelerate', temperature: 0.2 });
    expect(transcriptionRequest(form, null).error).toBe('Choose or record a clip to transcribe.');
    expect(transcriptionRequest(form, null).request.fileName).toBe('clip.wav');
    expect(transcriptionRequest({ ...form, language: 'en us' }, clip).error).toBe('A language is a code such as en, or blank to detect it.');
    expect(transcriptionRequest({ ...form, temperature: '1.5' }, clip).error).toBe('Temperature is a number from 0 to 1, or blank.');
    expect(transcriptionRequest({ ...form, prompt: 'x'.repeat(4097) }, clip).error).toBe('A prompt is at most 4,096 characters.');
  });

  it('builds a speech request, leaving MP3 and blank options out, and says what is wrong', () => {
    const form = { alias: 'say', input: 'Hello', voice: 'alloy', instructions: '', speed: '', format: 'mp3' as const };
    expect(speechRequest(form)).toEqual({ request: { model: 'say', input: 'Hello', voice: 'alloy' } });
    expect(speechRequest({ ...form, instructions: 'Calm', speed: '1.5', format: 'wav' }).request)
      .toEqual({ model: 'say', input: 'Hello', voice: 'alloy', instructions: 'Calm', speed: 1.5, response_format: 'wav' });
    expect(speechRequest({ ...form, input: '  ' }).error).toBe('Write the text to speak.');
    expect(speechRequest({ ...form, input: 'x'.repeat(4097) }).error).toBe('The text is at most 4,096 characters.');
    expect(speechRequest({ ...form, voice: ' ' }).error).toBe('Name a voice of the model’s, such as alloy or Kore.');
    expect(speechRequest({ ...form, voice: 'v'.repeat(65) }).error).toBe('Name a voice of the model’s, such as alloy or Kore.');
    expect(speechRequest({ ...form, speed: '0.1' }).error).toBe('Speed is a number from 0.25 to 4, or blank.');
  });

  it('reads speech usage from the response headers, or none', () => {
    expect(speechUsage(new Headers({ 'X-Gateway-Usage-Characters': '12', 'X-Gateway-Usage-Quality': 'exact' }))).toEqual({ input_tokens: 0, output_tokens: 0, characters: 12, quality: 'exact' });
    expect(speechUsage(new Headers({ 'X-Gateway-Usage-Input-Tokens': '5', 'X-Gateway-Usage-Output-Tokens': '40', 'X-Gateway-Usage-Audio-Output-Tokens': '38' })))
      .toEqual({ input_tokens: 5, output_tokens: 40, audio_output_tokens: 38 });
    expect(speechUsage(new Headers({ 'X-Gateway-Usage-Characters': 'lots' }))).toBeNull();
    expect(speechUsage(new Headers())).toBeNull();
  });

  it('transcribes as a multipart form with the key alone, and speaks as JSON', async () => {
    const fetchMock = vi.fn(async (url: string) => (url.endsWith('/transcriptions')
      ? new Response(JSON.stringify({ text: 'Hi.', usage: { input_tokens: 0, output_tokens: 0, audio_seconds: 2 } }), { status: 200, headers: { 'X-Request-Id': 'req-t' } })
      : new Response(new Uint8Array([1, 2, 3]), { status: 200, headers: { 'Content-Type': 'audio/wav', 'X-Gateway-Usage-Characters': '5' } })));
    vi.stubGlobal('fetch', fetchMock);
    let clock = 0;
    const heard = await sendTranscription('gw_k', { model: 'hear', fileName: 'clip.wav', temperature: 0 }, new Blob([new Uint8Array([1])]), { now: () => (clock += 5) });
    expect(heard).toEqual({ text: 'Hi.', usage: { input_tokens: 0, output_tokens: 0, audio_seconds: 2 }, requestId: 'req-t', totalMs: 5 });
    const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit];
    expect(url).toBe('/api/inference/v1/audio/transcriptions');
    expect(init.credentials).toBe('omit');
    const headers = init.headers as Record<string, string>;
    expect(headers.Authorization).toBe('Bearer gw_k');
    expect(headers['Idempotency-Key']).toMatch(/^[0-9a-f-]{36}$/);
    // The browser writes the multipart Content-Type with its boundary.
    expect(headers['Content-Type']).toBeUndefined();
    const form = init.body as FormData;
    expect([...form.keys()]).toEqual(['file', 'model', 'temperature', 'response_format']);
    expect(form.get('temperature')).toBe('0');

    const spoken = await sendSpeech('gw_k', { model: 'say', input: 'Hello', voice: 'alloy', response_format: 'wav' });
    expect(spoken).toMatchObject({ mediaType: 'audio/wav', bytes: 3, usage: { input_tokens: 0, output_tokens: 0, characters: 5 } });
    const [, speechInit] = fetchMock.mock.calls[1] as unknown as [string, RequestInit];
    expect(JSON.parse(String(speechInit.body))).toEqual({ model: 'say', input: 'Hello', voice: 'alloy', response_format: 'wav' });
  });

  it('turns a refusal into an error with its code and request id', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ code: 'audio_options_unsupported', detail: 'No speed here.' }), {
      status: 422, headers: { 'X-Request-Id': 'req-x' },
    })));
    await expect(sendSpeech('gw_k', { model: 'say', input: 'Hi', voice: 'Kore', speed: 2 }))
      .rejects.toMatchObject({ status: 422, code: 'audio_options_unsupported', detail: 'No speed here.', requestId: 'req-x' });
  });

  describe('code', () => {
    const BASE = 'https://gateway.example.com';
    const transcription: TranscriptionRequest = { model: 'hear', fileName: 'clip.mp3', language: 'en', prompt: 'Names', temperature: 0.2 };
    const speech: SpeechRequest = { model: 'say', input: 'Hello', voice: 'nova', instructions: 'Calm', speed: 1, response_format: 'wav' };

    it.each(languages.map(([language]) => language))('%s names the key by variable, the file and the endpoint', (language: Language) => {
      for (const style of ['client', 'raw'] as const) {
        const heard = transcriptionSnippet(language, style, transcription, `${BASE}/`);
        expect(heard.code).toContain('GATEWAY_API_KEY');
        expect(heard.code).toContain('clip.mp3');
        expect(heard.setup).toContain('Save the audio as clip.mp3');
        const spoken = speechSnippet(language, style, speech, BASE);
        expect(spoken.code).toContain('GATEWAY_API_KEY');
        expect(spoken.code).toContain('speech.wav');
        if (heard.style === 'raw') {
          expect(heard.code).toContain(`${BASE}/api/inference/v1/audio/transcriptions`);
          expect(spoken.code).toContain(`${BASE}/api/inference/v1/audio/speech`);
        }
      }
    });

    it('calls each client’s audio methods', () => {
      const heard = (language: Language) => transcriptionSnippet(language, 'client', transcription, BASE).code;
      const spoken = (language: Language) => speechSnippet(language, 'client', speech, BASE).code;
      expect(heard('python')).toContain('client.audio_transcriptions(');
      expect(heard('python')).toContain('temperature=0.2,');
      expect(spoken('python')).toContain('client.audio_speech(');
      expect(spoken('python')).toContain('speed=1.0,');
      expect(heard('rust')).toContain('TranscriptionRequest::new("hear", std::fs::read("clip.mp3")?, "clip.mp3")');
      expect(heard('rust')).toContain('client.audio_transcriptions(&request)');
      expect(spoken('rust')).toContain('.response_format(SpeechFormat::Wav)');
      expect(spoken('rust')).toContain('client.audio_speech(&request)');
      expect(heard('go')).toContain('client.AudioTranscriptions(context.Background(), gateway.TranscriptionRequest{');
      expect(heard('go')).toContain('Temperature: gateway.Float(0.2),');
      expect(spoken('go')).toContain('ResponseFormat: gateway.SpeechFormatWAV,');
      expect(spoken('go')).toContain('client.AudioSpeech(');
      expect(heard('java')).toContain('client.audioTranscriptions(request)');
      expect(heard('java')).toContain('.withLanguage("en")');
      expect(spoken('java')).toContain('client.audioSpeech(request)');
      expect(spoken('java')).toContain('.withSpeed(1.0)');
      expect(heard('cpp')).toContain('client.audio_transcriptions(request)');
      expect(spoken('cpp')).toContain('client.audio_speech(request)');
      expect(spoken('cpp')).toContain('request.response_format = "wav";');
      expect(hasAudioClient('curl')).toBe(false);
      expect(hasAudioClient('javascript')).toBe(false);
    });

    it('has curl send the clip as a form file and save the speech', () => {
      const heard = transcriptionSnippet('curl', 'raw', transcription, BASE).code;
      expect(heard).toContain('-F file=@clip.mp3');
      expect(heard).toContain("--form-string 'model=hear'");
      expect(heard).toContain("--form-string 'temperature=0.2'");
      const spoken = speechSnippet('curl', 'raw', speech, BASE).code;
      expect(spoken).toContain('--output speech.wav');
      expect(spoken).toContain("grep -i '^x-gateway-usage-' headers.txt");
      // MP3 is the default format and the default file.
      expect(speechSnippet('curl', 'raw', { model: 'say', input: '', voice: '' }, BASE).code).toContain('--output speech.mp3');
    });

    it('falls back to raw HTTP with a note where there is no client', () => {
      const shown = transcriptionSnippet('javascript', 'client', transcription, BASE);
      expect(shown.style).toBe('raw');
      expect(shown.note).toContain('no JavaScript client');
      expect(shown.code).toContain('new FormData()');
    });
  });
});
