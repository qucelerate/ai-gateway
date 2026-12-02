import type { ImageOption, ImagePrice, ProviderFamily } from './api';
import { formatMoney, parseMoney, toMajor } from './money';

// Image generation in the catalog (D-037): the sizes and qualities a
// deployment takes (`image_options`, the first its default) and how it is
// priced. A price is either per image, one for every option (`image_prices`),
// or by tokens, where every option bounds its output tokens and the output
// price is not zero. These checks match the catalog's, so the form says what
// to fix before the server refuses the release.

/** Most options a deployment lists. */
export const MAX_IMAGE_OPTIONS = 32;
/** Most output tokens one image may be bounded at. */
export const MAX_IMAGE_OUTPUT_TOKENS = 1_000_000;
/** Longest size or quality, in UTF-8 bytes. */
const MAX_TERM_BYTES = 32;

/** How an image generation deployment is priced. */
export type ImagePricing = 'per_image' | 'tokens';

/** One option as a form holds it. `price` is in major units per image, for
 * per-image pricing; `outputTokens` is blank when the option has no bound. */
export type ImageOptionForm = { size: string; quality: string; outputTokens: string; price: string };

/** The families whose adapters generate images. */
export const generatesImages = (family: ProviderFamily) =>
  family === 'openai' || family === 'azure-openai' || family === 'gemini' || family === 'bedrock';

/** Whether a model name is an image generation model, as the gateway
 * decides it: `gpt-image-*` and `dall-e-*`, `imagen-*`, Gemini image models,
 * Nova Canvas and Titan Image Generator. */
export function isImageModel(model: string): boolean {
  const name = model.toLowerCase();
  return ['-image', 'dall-e', 'imagen-', 'nova-canvas', 'titan-image'].some(part => name.includes(part));
}

/** An empty option for a new row. */
export const blankImageOption = (): ImageOptionForm => ({ size: '', quality: '', outputTokens: '', price: '' });

/** Examples of a family's terms, for placeholders. */
export function imageTermsHint(family: ProviderFamily | null): { size: string; quality: string } {
  return family === 'gemini' ? { size: '1:1', quality: '1K' } : { size: '1024x1024', quality: family === 'bedrock' ? 'standard' : 'high' };
}

/** The forms of a capability's options, with their per-image prices. */
export function imageOptionForms(options: ImageOption[] | undefined, prices: ImagePrice[] | undefined, currency: string): ImageOptionForm[] {
  return (options ?? []).map(option => {
    const price = prices?.find(item => item.size === option.size && item.quality === option.quality);
    return {
      size: option.size,
      quality: option.quality,
      outputTokens: option.output_tokens === undefined ? '' : String(option.output_tokens),
      price: price ? toMajor(price.minor_per_image, currency) : '',
    };
  });
}

/** Per image when the release lists per-image prices, else by tokens. */
export const pricingOf = (prices: ImagePrice[] | undefined): ImagePricing => (prices?.length ? 'per_image' : 'tokens');

const byteLength = (text: string) => new TextEncoder().encode(text).length;

function outputBound(value: string): number | null {
  if (!/^\d+$/.test(value.trim())) return null;
  const number = Number(value.trim());
  return number >= 1 && number <= MAX_IMAGE_OUTPUT_TOKENS ? number : null;
}

/** A per-image price in money units, or null if it is not a positive price. */
export function perImageUnits(value: string, currency: string): number | null {
  const units = parseMoney(value, currency);
  return units !== null && units > 0 ? units : null;
}

/** What is wrong with the options and their pricing, if anything.
 * `outputPriced`: whether the price charges output tokens (above zero). */
export function imageOptionsProblem(forms: ImageOptionForm[], pricing: ImagePricing, currency: string, outputPriced: boolean): string | null {
  if (forms.length === 0) return 'List at least one size and quality the model makes.';
  if (forms.length > MAX_IMAGE_OPTIONS) return `List at most ${MAX_IMAGE_OPTIONS} sizes and qualities.`;
  const seen = new Set<string>();
  for (const [index, form] of forms.entries()) {
    const row = `Option ${index + 1}`;
    const size = form.size.trim();
    const quality = form.quality.trim();
    if (!size || byteLength(size) > MAX_TERM_BYTES) return `${row}: enter a size of 1 to ${MAX_TERM_BYTES} characters, such as 1024x1024 or 16:9.`;
    if (!quality || byteLength(quality) > MAX_TERM_BYTES) return `${row}: enter a quality of 1 to ${MAX_TERM_BYTES} characters, such as high, standard or 2K.`;
    const key = `${size}\u0000${quality}`;
    if (seen.has(key)) return `${row}: ${size} at ${quality} is listed twice.`;
    seen.add(key);
    if (form.outputTokens.trim() && outputBound(form.outputTokens) === null) {
      return `${row}: output tokens are a whole number from 1 to ${MAX_IMAGE_OUTPUT_TOKENS.toLocaleString('en')}, or blank.`;
    }
    if (pricing === 'tokens' && !form.outputTokens.trim()) {
      return `${row}: priced by tokens, every option needs the most output tokens one image takes.`;
    }
    if (pricing === 'per_image' && perImageUnits(form.price, currency) === null) {
      return `${row}: enter the price of one image in ${currency}, above 0, such as 0.04.`;
    }
  }
  if (pricing === 'tokens' && !outputPriced) return 'Priced by tokens, the output price must be above 0.';
  if (pricing === 'per_image' && outputPriced && forms.some(form => !form.outputTokens.trim())) {
    return 'The output price is above 0, so every option needs the most output tokens one image takes; or set the output price to 0.';
  }
  return null;
}

/** The manifest's options and per-image prices from valid forms: trimmed,
 * `output_tokens` left out when blank and `image_prices` empty when priced
 * by tokens, so an unchanged release keeps its digest. */
export function imageManifest(forms: ImageOptionForm[], pricing: ImagePricing, currency: string): { options: ImageOption[]; prices: ImagePrice[] } {
  const options = forms.map(form => {
    const option: ImageOption = { size: form.size.trim(), quality: form.quality.trim() };
    const bound = outputBound(form.outputTokens);
    if (form.outputTokens.trim() && bound !== null) option.output_tokens = bound;
    return option;
  });
  const prices = pricing === 'per_image'
    ? forms.map(form => ({ size: form.size.trim(), quality: form.quality.trim(), minor_per_image: perImageUnits(form.price, currency) ?? 0 }))
    : [];
  return { options, prices };
}

/** Options and prices read-only: `1024x1024 high (4,160 tokens) · $0.04`. */
export function imageOptionsText(options: ImageOption[] | undefined, prices: ImagePrice[] | undefined, currency: string | null): string[] {
  return (options ?? []).map((option, index) => {
    const price = prices?.find(item => item.size === option.size && item.quality === option.quality);
    return [
      `${option.size} ${option.quality}`,
      option.output_tokens !== undefined ? ` (≤ ${option.output_tokens.toLocaleString('en')} output tokens)` : '',
      price && currency ? ` · ${formatMoney(price.minor_per_image, currency)} per image` : '',
      index === 0 ? ' · default' : '',
    ].join('');
  });
}
