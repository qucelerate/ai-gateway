import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import React from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { act } from 'react-dom/test-utils';
import type { CatalogManifest } from './api';
import { EditDeploymentDialog } from './catalog-actions';

const ORG = '64bd1ec5-dbcc-4bbc-b0f4-9dcf3e1581f2';
const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });
const capability = (operation: string) => ({
  operation, max_input_bytes: 4096, max_output_tokens: 32, max_tokens_per_byte: 1, tokenizer: 'configured',
  reservation_ttl_seconds: 17, chat_input_count_mode: 'unsupported',
});
const price = (operation: string) => ({
  deployment: 'gpt', operation, input_minor_per_token: 250, output_minor_per_token: 1000, cached_input_minor_per_token: 125,
  reasoning_minor_per_token: 0, other_minor_per_token: 0, currency: 'USD', source: 'test', source_version: 'v1', confidence: 'known',
});
const manifest = {
  release: { version: 'v1' },
  providers: [{ adapter_instance_key: 'openai-main', family: 'openai' }],
  deployments: [{ name: 'gpt', model: 'gpt-4o', location: null, adapter_instance_key: 'openai-main', capabilities: [capability('chat'), capability('chat_batch'), capability('embeddings')] }],
  prices: [price('chat'), price('chat_batch'), { ...price('embeddings'), output_minor_per_token: 0 }],
  routes: [{ alias: 'smart', operation: 'chat', deployment: 'gpt' }],
};

describe('edit a deployment', () => {
  let container: HTMLDivElement;
  let root: Root;
  let posted: { deployments: { capabilities: { operation: string; tools?: boolean }[] }[] }[];

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    posted = [];
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
      if (url.endsWith('/catalog/releases/rel-1/manifest')) return json(manifest);
      if (url.endsWith('/activate')) return json({ release: { id: 'rel-2' }, activation_version: 4 });
      if (url.endsWith('/catalog/releases') && init?.method === 'POST') {
        const body = JSON.parse(String(init.body));
        posted.push(body);
        return json({ id: 'rel-2', version: body.release.version, digest: 'd', created_at: '', sealed_at: '', active: false, activated_at: null }, 201);
      }
      if (url.includes('/catalog/releases?')) return json({ items: [{ id: 'rel-1', version: 'v1', digest: 'd', created_at: '', sealed_at: '', active: true, activated_at: '' }], next_page_token: null, activation_version: 3 });
      return json({}, 404);
    }));
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  });

  const settle = async () => {
    for (let i = 0; i < 8; i += 1) await act(async () => { await Promise.resolve(); });
  };

  it('offers tool calling for chat batches as well as chat, and saves it', async () => {
    const onChanged = vi.fn();
    act(() => root.render(<EditDeploymentDialog organizationId={ORG} releaseId="rel-1" name="gpt" model="gpt-4o" onClose={() => {}} onChanged={onChanged} />));
    await settle();
    expect(document.getElementById('edit-chat-tools')).not.toBeNull();
    expect(document.getElementById('edit-embeddings-tools')).toBeNull();
    const batch = document.getElementById('edit-chat_batch-tools') as HTMLInputElement;
    expect(batch.checked).toBe(false);
    act(() => batch.click());
    act(() => (batch.form as HTMLFormElement).requestSubmit());
    await settle();
    expect(posted).toHaveLength(1);
    expect(posted[0].deployments[0].capabilities.map(item => [item.operation, item.tools === true]))
      .toEqual([['chat', false], ['chat_batch', true], ['embeddings', false]]);
    expect(onChanged).toHaveBeenCalled();
  });

  it('edits an image generation deployment’s sizes and per-image prices', async () => {
    const images = {
      ...manifest,
      deployments: [...manifest.deployments, {
        name: 'dalle', model: 'dall-e-3', location: null, adapter_instance_key: 'openai-main',
        capabilities: [{ ...capability('image_generation'), image_options: [{ size: '1024x1024', quality: 'standard' }] }],
      }],
      prices: [...manifest.prices, {
        ...price('image_generation'), deployment: 'dalle', input_minor_per_token: 0, output_minor_per_token: 0, cached_input_minor_per_token: 0,
        image_prices: [{ size: '1024x1024', quality: 'standard', minor_per_image: 4_000_000 }],
      }],
    };
    const answer = (fetch as unknown as ReturnType<typeof vi.fn>).getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => (url.endsWith('/catalog/releases/rel-1/manifest') ? json(images) : answer(url, init))));
    act(() => root.render(<EditDeploymentDialog organizationId={ORG} releaseId="rel-1" name="dalle" model="dall-e-3" onClose={() => {}} onChanged={() => {}} />));
    await settle();
    const price1 = document.getElementById('edit-image_generation-price-0') as HTMLInputElement;
    expect(price1.value).toBe('0.04');
    const set = (input: HTMLInputElement, value: string) => act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => { (Array.from(document.querySelectorAll('button')).find(button => button.textContent === 'Add size and quality') as HTMLButtonElement).click(); });
    set(document.getElementById('edit-image_generation-size-1') as HTMLInputElement, '1792x1024');
    set(document.getElementById('edit-image_generation-quality-1') as HTMLInputElement, 'hd');
    set(document.getElementById('edit-image_generation-price-1') as HTMLInputElement, '0.12');
    act(() => (price1.form as HTMLFormElement).requestSubmit());
    await settle();
    expect(posted).toHaveLength(1);
    const release = posted[0] as unknown as CatalogManifest;
    expect(release.deployments.find(item => item.name === 'dalle')!.capabilities[0].image_options)
      .toEqual([{ size: '1024x1024', quality: 'standard' }, { size: '1792x1024', quality: 'hd' }]);
    expect(release.prices.find(item => item.deployment === 'dalle')!.image_prices)
      .toEqual([{ size: '1024x1024', quality: 'standard', minor_per_image: 4_000_000 }, { size: '1792x1024', quality: 'hd', minor_per_image: 12_000_000 }]);
  });

  it('offers audio input on chat where the family hears it, prices audio tokens, and saves both (D-038)', async () => {
    act(() => root.render(<EditDeploymentDialog organizationId={ORG} releaseId="rel-1" name="gpt" model="gpt-4o" onClose={() => {}} onChanged={() => {}} />));
    await settle();
    expect(document.getElementById('edit-embeddings-audio-input')).toBeNull();
    // The audio price shows once audio is on.
    expect(document.getElementById('edit-chat-audio-audioInput')).toBeNull();
    const audio = document.getElementById('edit-chat-audio-input') as HTMLInputElement;
    act(() => audio.click());
    const audioPrice = document.getElementById('edit-chat-audio-audioInput') as HTMLInputElement;
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(audioPrice, '40');
      audioPrice.dispatchEvent(new Event('input', { bubbles: true }));
    });
    act(() => (audio.form as HTMLFormElement).requestSubmit());
    await settle();
    expect(posted).toHaveLength(1);
    const release = posted[0] as unknown as CatalogManifest;
    expect(release.deployments[0].capabilities[0].audio_input).toBe(true);
    expect(release.prices.find(item => item.operation === 'chat')!.audio_input_minor_per_token).toBe(4000);
  });

  it('edits a transcription deployment’s per-minute price', async () => {
    const whisper = {
      ...manifest,
      deployments: [{ name: 'whisper', model: 'whisper-1', location: null, adapter_instance_key: 'openai-main', capabilities: [capability('transcription')] }],
      prices: [{ ...price('transcription'), deployment: 'whisper', input_minor_per_token: 0, output_minor_per_token: 0, cached_input_minor_per_token: 0, minor_per_second: 10_000 }],
      routes: [{ alias: 'hear', operation: 'transcription', deployment: 'whisper' }],
    };
    const answer = (fetch as unknown as ReturnType<typeof vi.fn>).getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => (url.endsWith('/catalog/releases/rel-1/manifest') ? json(whisper) : answer(url, init))));
    act(() => root.render(<EditDeploymentDialog organizationId={ORG} releaseId="rel-1" name="whisper" model="whisper-1" onClose={() => {}} onChanged={() => {}} />));
    await settle();
    expect(document.getElementById('edit-transcription-audio-input')).toBeNull();
    const perMinute = document.getElementById('edit-transcription-audio-perMinute') as HTMLInputElement;
    expect(perMinute.value).toBe('0.006');
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(perMinute, '0.003');
      perMinute.dispatchEvent(new Event('input', { bubbles: true }));
    });
    act(() => (perMinute.form as HTMLFormElement).requestSubmit());
    await settle();
    expect(posted).toHaveLength(1);
    const release = posted[0] as unknown as CatalogManifest;
    expect(release.prices[0].minor_per_second).toBe(5000);
  });
});
