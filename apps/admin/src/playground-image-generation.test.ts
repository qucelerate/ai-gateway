import { afterEach, describe, expect, it, vi } from 'vitest';
import type { CatalogDeployment, CatalogRoute } from './api';
import { tokenize } from './code-highlight';
import { InferenceError } from './playground-api';
import {
  IMAGES_PATH, hasImageClient, imageFileName, imageGenerationCost, imageGenerationLanguages, imageGenerationRequest, imageGenerationSnippet, imageModels,
  sendImageGeneration, type ImageGenerationForm,
} from './playground-image-generation';

const price = {
  id: 'p', currency: 'USD', input_minor_per_token: 5, output_minor_per_token: 0, cached_input_minor_per_token: 0,
  reasoning_minor_per_token: 0, other_minor_per_token: 0, source: 'list', source_version: '1', confidence: 'known' as const,
  image_prices: [{ size: '1024x1024', quality: 'standard', minor_per_image: 4_000_000 }, { size: '1024x1024', quality: 'hd', minor_per_image: 8_000_000 }],
};
const deployment = (id: string, name: string, options: { size: string; quality: string }[]): CatalogDeployment => ({
  id, provider_account_id: 'a', adapter_instance_key: 'openai', family: 'openai', name, model: 'dall-e-3', location: null,
  operations: [{ operation: 'image_generation', capability: { id: `c-${id}`, max_output_tokens: 1, image_options: options }, price }],
});
const deployments = [
  deployment('d1', 'dalle-a', [{ size: '1024x1024', quality: 'standard' }, { size: '1024x1024', quality: 'hd' }, { size: '1792x1024', quality: 'hd' }]),
  deployment('d2', 'dalle-b', [{ size: '1024x1024', quality: 'hd' }, { size: '1024x1024', quality: 'standard' }]),
];
const route = (id: string, alias: string, deploymentId: string, priority = 1, operation: CatalogRoute['operation'] = 'image_generation'): CatalogRoute => ({
  id, alias, operation, deployment_id: deploymentId, deployment_name: deploymentId === 'd1' ? 'dalle-a' : 'dalle-b', model: 'dall-e-3', family: 'openai', weight: 1, priority,
});
const form = (values: Partial<ImageGenerationForm> = {}): ImageGenerationForm => ({ alias: 'draw', prompt: 'A lighthouse', n: '1', option: -1, format: 'png', ...values });

afterEach(() => vi.unstubAllGlobals());

describe('playground image generation', () => {
  it('lists image aliases by their preferred deployment, offering the options every deployment lists', () => {
    const models = imageModels([route('r1', 'draw', 'd2', 2), route('r2', 'draw', 'd1', 1), route('r3', 'chat', 'd1', 1, 'chat')], deployments);
    expect(models).toEqual([{
      alias: 'draw', model: 'dall-e-3', deploymentName: 'dalle-a', location: null, deployments: 2, price,
      // In the preferred deployment's order; 1792x1024 is not on dalle-b.
      options: [{ size: '1024x1024', quality: 'standard' }, { size: '1024x1024', quality: 'hd' }],
    }]);
  });

  it('sends only what differs from the defaults, and says what to fix', () => {
    const [model] = imageModels([route('r1', 'draw', 'd1')], deployments);
    expect(imageGenerationRequest(form(), model)).toEqual({ request: { model: 'draw', prompt: 'A lighthouse' } });
    expect(imageGenerationRequest(form({ n: '2', option: 2, format: 'webp' }), model).request)
      .toEqual({ model: 'draw', prompt: 'A lighthouse', n: 2, size: '1792x1024', quality: 'hd', output_format: 'webp' });
    expect(imageGenerationRequest(form({ prompt: '  ' }), model).error).toBe('Describe the image to make.');
    expect(imageGenerationRequest(form({ prompt: 'x'.repeat(32_001) }), model).error).toMatch(/32,000/);
    for (const n of ['0', '5', '1.5', 'x', '']) expect(imageGenerationRequest(form({ n }), model).error, n).toBe('Make 1 to 4 images.');
  });

  it('posts with the key only, and returns the images as data URLs with their revised prompts', async () => {
    const png = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==';
    const fetch = vi.fn(async (_url: string, _init: RequestInit) => new Response(JSON.stringify({
      created: 1, model: 'dall-e-3', data: [{ b64_json: png, revised_prompt: 'A tall lighthouse' }, { b64_json: '/9j/AAAA' }], usage: { input_tokens: 3, output_tokens: 0, images: 2 },
    }), { status: 200, headers: { 'X-Request-Id': 'req-1' } }));
    vi.stubGlobal('fetch', fetch);
    let clock = 0;
    const result = await sendImageGeneration('gw_secret', { model: 'draw', prompt: 'A lighthouse', n: 2 }, { now: () => (clock += 50) });
    const [url, init] = fetch.mock.calls[0];
    expect(url).toBe(IMAGES_PATH);
    expect(init.credentials).toBe('omit');
    expect((init.headers as Record<string, string>).Authorization).toBe('Bearer gw_secret');
    expect(JSON.parse(init.body as string)).toEqual({ model: 'draw', prompt: 'A lighthouse', n: 2 });
    expect(result).toEqual({
      images: [
        { dataUrl: `data:image/png;base64,${png}`, mediaType: 'image/png', bytes: 70, revisedPrompt: 'A tall lighthouse' },
        { dataUrl: 'data:image/jpeg;base64,/9j/AAAA', mediaType: 'image/jpeg', bytes: 6 },
      ],
      usage: { input_tokens: 3, output_tokens: 0, images: 2 },
      model: 'dall-e-3',
      requestId: 'req-1',
      totalMs: 50,
    });
  });

  it('turns a refusal into an inference error with its code', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ code: 'image_options_unsupported', detail: 'No 512x512.' }), { status: 422 })));
    const failure = await sendImageGeneration('k', { model: 'draw', prompt: 'p' }).catch(caught => caught);
    expect(failure).toBeInstanceOf(InferenceError);
    expect(failure).toMatchObject({ status: 422, code: 'image_options_unsupported', detail: 'No 512x512.' });
  });

  it('estimates the cost per image at the option taken, or by tokens', () => {
    const usage = { input_tokens: 10, output_tokens: 0, images: 2 };
    expect(imageGenerationCost(usage, price, { size: '1024x1024', quality: 'hd' })).toBe(2 * 8_000_000 + 10 * 5);
    expect(imageGenerationCost(usage, price, { size: '512x512', quality: 'hd' })).toBeNull();
    const tokens = { ...price, image_prices: undefined, output_minor_per_token: 40 };
    expect(imageGenerationCost({ input_tokens: 10, output_tokens: 1000, images: 1 }, tokens, undefined)).toBe(10 * 5 + 1000 * 40);
    expect(imageGenerationCost(null, price, undefined)).toBeNull();
  });

  it('names saved images by their type', () => {
    expect(imageFileName(0, 'image/png')).toBe('image-1.png');
    expect(imageFileName(2, 'image/jpeg')).toBe('image-3.jpg');
    expect(imageFileName(1, 'image/webp')).toBe('image-2.webp');
  });

  it('writes client and raw HTTP code in every language, hostile text kept inside its literals', () => {
    const request = { model: 'draw "x"', prompt: 'Quote " and \' and ` and \\ and $HOME ${x}\n\u2028line\u2029sep', n: 2, size: '1024x1024', quality: 'hd', output_format: 'jpeg' as const };
    for (const [language] of imageGenerationLanguages) {
      expect(hasImageClient(language)).toBe(language !== 'curl' && language !== 'javascript');
      for (const style of ['client', 'raw'] as const) {
        const code = imageGenerationSnippet(language, style, request, 'https://gw.example/');
        const client = style === 'client' && hasImageClient(language);
        expect(code.style).toBe(client ? 'client' : 'raw');
        // A client is made with the gateway's address; raw HTTP posts to the endpoint.
        expect(code.code).toContain(client ? '"https://gw.example"' : 'https://gw.example/api/inference/v1/images/generations');
        expect(code.code).not.toContain('gw.example/"');
        // C keeps U+2028 and U+2029 as themselves in a UTF-8 literal.
        if (language !== 'cpp') expect(code.code).not.toMatch(/[\u2028\u2029]/);
        expect(tokenize(code.code, code.syntax).map(token => token.text).join('')).toBe(code.code);
        expect(Boolean(code.note)).toBe(style === 'client' && !client);
      }
    }
    expect(imageGenerationSnippet('python', 'raw', request, 'https://gw.example').code).toContain('image-{number}.jpg');
    const client = (language: 'python' | 'rust' | 'go' | 'java' | 'cpp') => imageGenerationSnippet(language, 'client', request, 'https://gw.example').code;
    expect(client('python')).toContain('client.image_generations(');
    expect(client('python')).toContain('n=2,\n        size="1024x1024",\n        quality="hd",\n        output_format="jpeg",');
    expect(client('rust')).toContain('.output_format(ImageOutputFormat::Jpeg);');
    expect(client('go')).toContain('N: gateway.Int(2),');
    expect(client('go')).toContain('OutputFormat: gateway.ImageFormatJPEG,');
    expect(client('java')).toContain('.withOutputFormat("jpeg");');
    expect(client('cpp')).toContain('request.output_format = "jpeg";');
    // Only what the request sets is passed.
    const plain = imageGenerationSnippet('rust', 'client', { model: 'draw', prompt: 'p' }, 'https://gw.example').code;
    expect(plain).toContain('let request = ImageGenerationRequest::new("draw", "p");');
    expect(plain).not.toContain('ImageOutputFormat');
    expect(imageGenerationSnippet('javascript', 'client', request, 'https://gw.example').note).toContain('no JavaScript client');
    expect(imageGenerationSnippet('curl', 'raw', { model: 'm', prompt: '' }, 'https://gw.example').code).toContain('A lighthouse at dusk');
  });
});
