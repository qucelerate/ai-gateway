import { describe, expect, it } from 'vitest';
import {
  blankImageOption, generatesImages, imageManifest, imageOptionForms, imageOptionsProblem, imageOptionsText, isImageModel, pricingOf,
  type ImageOptionForm,
} from './image-options';

const row = (size: string, quality: string, outputTokens = '', price = ''): ImageOptionForm => ({ size, quality, outputTokens, price });

describe('image generation options', () => {
  it('knows the families and models that make images, as the gateway does', () => {
    expect(['openai', 'azure-openai', 'gemini', 'bedrock'].every(family => generatesImages(family as never))).toBe(true);
    expect(generatesImages('anthropic')).toBe(false);
    expect(generatesImages('openai-compatible')).toBe(false);
    for (const model of ['gpt-image-1', 'dall-e-3', 'imagen-4.0-generate-001', 'gemini-2.5-flash-image', 'amazon.nova-canvas-v1:0', 'amazon.titan-image-generator-v2:0']) {
      expect(isImageModel(model), model).toBe(true);
    }
    expect(isImageModel('gpt-4o')).toBe(false);
  });

  it('reads a release’s options and per-image prices into rows, and back unchanged', () => {
    const options = [{ size: '1024x1024', quality: 'standard' }, { size: '1024x1792', quality: 'hd', output_tokens: 100 }];
    const prices = [{ size: '1024x1792', quality: 'hd', minor_per_image: 8_000_000 }, { size: '1024x1024', quality: 'standard', minor_per_image: 4_000_000 }];
    const forms = imageOptionForms(options, prices, 'USD');
    expect(forms).toEqual([row('1024x1024', 'standard', '', '0.04'), row('1024x1792', 'hd', '100', '0.08')]);
    expect(pricingOf(prices)).toBe('per_image');
    expect(pricingOf(undefined)).toBe('tokens');
    // Back to the manifest: output_tokens left out when blank, prices in option order.
    expect(imageManifest(forms, 'per_image', 'USD')).toEqual({
      options,
      prices: [{ size: '1024x1024', quality: 'standard', minor_per_image: 4_000_000 }, { size: '1024x1792', quality: 'hd', minor_per_image: 8_000_000 }],
    });
  });

  it('trims terms and leaves per-image prices out when priced by tokens', () => {
    expect(imageManifest([row(' 1024x1024 ', ' high ', ' 4160 ', '0.04')], 'tokens', 'USD')).toEqual({
      options: [{ size: '1024x1024', quality: 'high', output_tokens: 4160 }],
      prices: [],
    });
  });

  it('says what to fix, as the catalog checks it', () => {
    const problem = (forms: ImageOptionForm[], pricing: 'per_image' | 'tokens', outputPriced = false) => imageOptionsProblem(forms, pricing, 'USD', outputPriced);
    expect(problem([], 'per_image')).toMatch(/at least one/);
    expect(problem(Array.from({ length: 33 }, (_, index) => row(`${index}x${index}`, 'high', '', '0.01')), 'per_image')).toMatch(/at most 32/);
    expect(problem([row('', 'high', '', '0.04')], 'per_image')).toMatch(/^Option 1: enter a size/);
    expect(problem([row('x'.repeat(33), 'high', '', '0.04')], 'per_image')).toMatch(/size of 1 to 32/);
    expect(problem([row('1024x1024', ' ', '', '0.04')], 'per_image')).toMatch(/quality/);
    expect(problem([row('1024x1024', 'high', '', '0.04'), row('1024x1024 ', 'high', '', '0.04')], 'per_image')).toMatch(/^Option 2: 1024x1024 at high is listed twice/);
    expect(problem([row('1024x1024', 'high', '0', '0.04')], 'per_image')).toMatch(/whole number from 1 to 1,000,000/);
    expect(problem([row('1024x1024', 'high', '1000001', '0.04')], 'per_image')).toMatch(/whole number/);
    expect(problem([row('1024x1024', 'high', '', '0')], 'per_image')).toMatch(/price of one image in USD, above 0/);
    expect(problem([row('1024x1024', 'high', '', '0.04')], 'per_image')).toBeNull();
    // Priced per image with an output price, every option needs a bound.
    expect(problem([row('1024x1024', 'high', '', '0.04')], 'per_image', true)).toMatch(/output price is above 0/);
    expect(problem([row('1024x1024', 'high', '500', '0.04')], 'per_image', true)).toBeNull();
    // Priced by tokens: every option bounded, and the output price above 0.
    expect(problem([row('1024x1024', 'high')], 'tokens', true)).toMatch(/needs the most output tokens/);
    expect(problem([row('1024x1024', 'high', '4160')], 'tokens', false)).toMatch(/output price must be above 0/);
    expect(problem([row('1024x1024', 'high', '4160')], 'tokens', true)).toBeNull();
  });

  it('starts a row blank and shows options read-only with the default marked', () => {
    expect(blankImageOption()).toEqual(row('', ''));
    expect(imageOptionsText(
      [{ size: '1024x1024', quality: 'high', output_tokens: 4160 }, { size: '1536x1024', quality: 'high' }],
      [{ size: '1536x1024', quality: 'high', minor_per_image: 6_000_000 }],
      'USD',
    )).toEqual(['1024x1024 high (≤ 4,160 output tokens) · default', '1536x1024 high · $0.06 per image']);
  });
});
