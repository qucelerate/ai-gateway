import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import React from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import type { TraceContent } from './api';
import { TraceContentSection, formatClipLength, imageRequestText, realtimeRequestText, realtimeResponseText, speechRequestText, speechResponseText, tracedAudioText, tracedImageText, transcriptionRequestText } from './traces-screen';

const json = (body: unknown) => new Response(JSON.stringify(body), { status: 200, headers: { 'Content-Type': 'application/json' } });
const stored = (request: TraceContent['request'], response: TraceContent['response']): TraceContent => ({
  trace_id: 't1', state: 'stored', started_at: null, provider_started_at: null, first_event_at: null, finished_at: null,
  expired_at: null, request_bytes: null, response_bytes: null, truncated: { request: false, response: false }, request, response,
});
const sha = 'a'.repeat(64);

describe('trace content with images and audio', () => {
  let container: HTMLDivElement;
  let root: Root;
  const show = async (content: TraceContent) => {
    vi.stubGlobal('fetch', vi.fn(async () => json(content)));
    act(() => root.render(<TraceContentSection organizationId="org-1" traceId="t1" state="stored" />));
    for (let i = 0; i < 8; i += 1) await act(async () => { await Promise.resolve(); });
  };

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });
  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  });

  it('describes an image by type, dimensions, size and digest, never its data', () => {
    expect(tracedImageText({ media_type: 'image/png', bytes: 2_400_000, width: 1024, height: 768, sha256: sha, detail: 'low' }))
      .toBe(`image/png · 1024×768 · 2.4 MB · detail low · sha256 ${sha}`);
    expect(tracedImageText({ bytes: 900, width: 1, height: 1, sha256: sha })).toBe(`unknown type · 1×1 · 900 B · sha256 ${sha}`);
    expect(imageRequestText({ prompt: 'p', n: 2, size: '1024x1024', quality: 'hd', output_format: 'png' })).toBe('2 images · 1024x1024 hd · PNG');
  });

  it('lists the images a chat message carried', async () => {
    await show(stored(
      { messages: [{ role: 'user', content: 'What is this?', images: [{ media_type: 'image/jpeg', bytes: 50_000, width: 640, height: 480, sha256: sha }] }, { role: 'user', content: '', images: [{ media_type: 'image/png', bytes: 10, width: 2, height: 2, sha256: sha }] }] },
      { model: 'gpt-4o', choices: [{ index: 0, content: 'A cat.', finish_reason: 'stop' }] },
    ));
    const request = container.querySelector('[aria-label="Request"]')!;
    expect(request.textContent).toContain('What is this?');
    expect(request.textContent).toContain(`image/jpeg · 640×480 · 50 KB · sha256 ${sha}`);
    expect(request.querySelectorAll('.trace-images li')).toHaveLength(2);
    // A message of images alone shows no empty text.
    expect(request.querySelectorAll('.trace-text')).toHaveLength(1);
  });

  it('shows an image generation request and the images made, with the revised prompt', async () => {
    await show(stored(
      { prompt: 'A lighthouse at dusk', n: 1, size: '1024x1024', quality: 'standard', output_format: 'png' },
      { model: 'dall-e-3', images: [{ media_type: 'image/png', bytes: 1_500_000, width: 1024, height: 1024, sha256: sha, revised_prompt: 'A tall lighthouse at dusk, watercolour' }] },
    ));
    const request = container.querySelector('[aria-label="Request"]')!;
    expect(request.textContent).toContain('1 image · 1024x1024 standard · PNG');
    expect(request.textContent).toContain('A lighthouse at dusk');
    const response = container.querySelector('[aria-label="Response"]')!;
    expect(response.textContent).toContain('dall-e-3 · 1 image');
    expect(response.textContent).toContain(`image/png · 1024×1024 · 1.5 MB · sha256 ${sha}`);
    expect(response.textContent).toContain('Revised prompt: A tall lighthouse at dusk, watercolour');
    expect(response.querySelector('img')).toBeNull();
  });

  it('describes a clip by format, length, size and digest, never its audio (D-038)', () => {
    expect(formatClipLength(1500)).toBe('1.5 s');
    expect(formatClipLength(12_400)).toBe('12 s');
    expect(formatClipLength(125_000)).toBe('2 min 5 s');
    expect(formatClipLength(3_600_000)).toBe('1 h');
    expect(tracedAudioText({ format: 'wav', bytes: 96_000, duration_ms: 3000, duration_source: 'container', sha256: sha })).toBe(`WAV · 3 s · 96 KB · sha256 ${sha}`);
    expect(tracedAudioText({ format: 'mp3', bytes: 2_000_000, duration_ms: 125_000, duration_source: 'size_bound', sha256: sha }))
      .toBe(`MP3 · at most 2 min 5 s (bounded by size) · 2.0 MB · sha256 ${sha}`);
    expect(transcriptionRequestText({ audio: { format: 'wav', bytes: 1, duration_ms: 1, duration_source: 'container', sha256: sha }, language: 'en', temperature: 0 }))
      .toBe('Transcription · language en · temperature 0');
    expect(speechRequestText({ input: 'Hi', voice: 'alloy', speed: 1.5, response_format: 'mp3' })).toBe('Voice alloy · MP3 · speed 1.5');
    expect(speechResponseText({ model: 'tts-1', format: 'opus', bytes: 4000, sha256: sha })).toBe(`OPUS · 4 KB · sha256 ${sha}`);
  });

  it('lists the clips a chat message carried', async () => {
    await show(stored(
      { messages: [{ role: 'user', content: 'What is said?', audio: [{ format: 'wav', bytes: 32_000, duration_ms: 1000, duration_source: 'container', sha256: sha }] }, { role: 'user', content: '', audio: [{ format: 'mp3', bytes: 10, duration_ms: 1, duration_source: 'size_bound', sha256: sha }] }] },
      { model: 'gpt-4o-audio-preview', choices: [{ index: 0, content: 'Hello.', finish_reason: 'stop' }] },
    ));
    const request = container.querySelector('[aria-label="Request"]')!;
    expect(request.textContent).toContain(`WAV · 1 s · 32 KB · sha256 ${sha}`);
    expect(request.querySelectorAll('[aria-label="1 audio clip"]')).toHaveLength(2);
    // A message of audio alone shows no empty text.
    expect(request.querySelectorAll('.trace-text')).toHaveLength(1);
    expect(request.querySelector('audio')).toBeNull();
  });

  it('shows a transcription’s clip, prompt and transcript', async () => {
    await show(stored(
      { audio: { format: 'flac', bytes: 500_000, duration_ms: 30_000, duration_source: 'container', sha256: sha }, language: 'fr', prompt: 'Names: Qucelerate' },
      { model: 'whisper-1', text: 'Bonjour à tous.' },
    ));
    const request = container.querySelector('[aria-label="Request"]')!;
    expect(request.textContent).toContain('Transcription · language fr');
    expect(request.textContent).toContain(`FLAC · 30 s · 500 KB · sha256 ${sha}`);
    expect(request.textContent).toContain('Prompt: Names: Qucelerate');
    const response = container.querySelector('[aria-label="Response"]')!;
    expect(response.textContent).toContain('whisper-1 · transcript');
    expect(response.textContent).toContain('Bonjour à tous.');
  });

  it('shows a speech request’s text and voice, and the audio made, described', async () => {
    await show(stored(
      { input: 'Thanks for calling.', voice: 'nova', instructions: 'Warm', response_format: 'wav' },
      { model: 'gpt-4o-mini-tts', format: 'wav', bytes: 48_000, duration_ms: 1500, sha256: sha },
    ));
    const request = container.querySelector('[aria-label="Request"]')!;
    expect(request.textContent).toContain('Voice nova · WAV');
    expect(request.textContent).toContain('Thanks for calling.');
    expect(request.textContent).toContain('Instructions: Warm');
    const response = container.querySelector('[aria-label="Response"]')!;
    expect(response.textContent).toContain('gpt-4o-mini-tts · speech');
    expect(response.textContent).toContain(`WAV · 1.5 s · 48 KB · sha256 ${sha}`);
    expect(response.querySelector('audio')).toBeNull();
  });

  it('shows a realtime response: its session, what the user said, the transcript and the usage (D-039)', async () => {
    await show(stored(
      { operation: 'realtime', session_id: 'rts_123', response: 1, input_transcripts: ['What is a gateway?', 'In short.'] },
      { status: 'completed', transcript: 'A gateway routes requests.', usage: { input_tokens: 1200, output_tokens: 80, cached_tokens: 300, input_audio_tokens: 900, output_audio_tokens: 60 } },
    ));
    const request = container.querySelector('[aria-label="Request"]')!;
    expect(request.textContent).toContain('Realtime session rts_123 · response 2 · what the user said, transcribed');
    expect(Array.from(request.querySelectorAll('pre')).map(pre => pre.textContent)).toEqual(['What is a gateway?', 'In short.']);
    const response = container.querySelector('[aria-label="Response"]')!;
    expect(response.textContent).toContain('Realtime response · completed · 1,200 in (300 cached, 900 audio) · 80 out (60 audio)');
    expect(response.textContent).toContain('A gateway routes requests.');
    expect(realtimeRequestText({ operation: 'realtime', session_id: 's', response: 0, input_transcripts: [] })).toBe('Realtime session s · response 1 · what the user said, transcribed');
    expect(realtimeResponseText({ status: null, transcript: '', usage: null })).toBe('Realtime response · no status · no usage reported');
  });

  it('says when a realtime response heard no transcribed speech and said nothing', async () => {
    await show(stored(
      { operation: 'realtime', session_id: 'rts_1', response: 0, input_transcripts: [] },
      { status: 'cancelled', transcript: '', usage: { input_tokens: 5, output_tokens: 0, cached_tokens: 0, input_audio_tokens: 0, output_audio_tokens: 0 } },
    ));
    expect(container.querySelector('[aria-label="Request"]')!.textContent).toContain('No speech transcribed before this response');
    expect(container.querySelector('[aria-label="Response"]')!.textContent).toContain('The response said nothing.');
    expect(container.querySelector('[aria-label="Response"]')!.textContent).toContain('Realtime response · cancelled · 5 in · 0 out');
  });
});
