import React from 'react';
import type { ProviderFamily } from './api';
import { blankImageOption, imageTermsHint, MAX_IMAGE_OPTIONS, type ImageOptionForm, type ImagePricing } from './image-options';
import { Button, FormField, RadioOption, TextInput } from './ui';

/** An image generation deployment's sizes and qualities (D-037), the first
 * its default, and whether it is priced per image or by tokens. */
export function ImageOptionsEditor({ id, family, currency, options, pricing, onChange }: {
  id: string;
  family: ProviderFamily | null;
  currency: string;
  options: ImageOptionForm[];
  pricing: ImagePricing;
  onChange: (options: ImageOptionForm[], pricing: ImagePricing) => void;
}) {
  const hint = imageTermsHint(family);
  const set = (index: number, change: Partial<ImageOptionForm>) => onChange(options.map((option, i) => (i === index ? { ...option, ...change } : option)), pricing);
  return (
    <fieldset className="plain-fieldset image-options">
      <legend className="cds--label">Sizes and qualities</legend>
      <p className="muted">
        In the provider’s terms: {family === 'gemini' ? 'an aspect ratio such as 16:9 and 1K or 2K' : 'a size such as 1024x1024 and a quality such as high or standard'}.
        {family === 'azure-openai' && ' The gateway calls a deployment as DALL·E 3 when its quality is standard or hd, and as a GPT image model otherwise, whatever the deployment is named.'}
        The first is the default when a request names neither.
      </p>
      <fieldset className="plain-fieldset">
        <legend className="cds--label">Priced</legend>
        <RadioOption id={`${id}-pricing-image`} name={`${id}-pricing`} value="per_image" checked={pricing === 'per_image'} onChange={() => onChange(options, 'per_image')}>
          Per image, by size and quality (DALL·E, Imagen, Nova Canvas, Titan)
        </RadioOption>
        <RadioOption id={`${id}-pricing-tokens`} name={`${id}-pricing`} value="tokens" checked={pricing === 'tokens'} onChange={() => onChange(options, 'tokens')}>
          By tokens: input and image output tokens (gpt-image-1, Gemini image models)
        </RadioOption>
      </fieldset>
      {options.map((option, index) => (
        <div key={index} className="form-grid image-option-row" role="group" aria-label={`Option ${index + 1}${index === 0 ? ' (default)' : ''}`}>
          <FormField label="Size" htmlFor={`${id}-size-${index}`}>
            <TextInput id={`${id}-size-${index}`} spellCheck={false} placeholder={hint.size} value={option.size} onChange={event => set(index, { size: event.target.value })} />
          </FormField>
          <FormField label="Quality" htmlFor={`${id}-quality-${index}`}>
            <TextInput id={`${id}-quality-${index}`} spellCheck={false} placeholder={hint.quality} value={option.quality} onChange={event => set(index, { quality: event.target.value })} />
          </FormField>
          <FormField label={pricing === 'tokens' ? 'Output tokens per image' : 'Output tokens (optional)'} htmlFor={`${id}-tokens-${index}`}>
            <TextInput id={`${id}-tokens-${index}`} inputMode="numeric" value={option.outputTokens} onChange={event => set(index, { outputTokens: event.target.value })} />
          </FormField>
          {pricing === 'per_image' && (
            <FormField label={`Per image, ${currency}`} htmlFor={`${id}-price-${index}`}>
              <TextInput id={`${id}-price-${index}`} inputMode="decimal" placeholder="0.04" value={option.price} onChange={event => set(index, { price: event.target.value })} />
            </FormField>
          )}
          <Button variant="ghost" type="button" disabled={options.length <= 1} onClick={() => onChange(options.filter((_, i) => i !== index), pricing)} aria-label={`Remove option ${index + 1}`}>Remove</Button>
        </div>
      ))}
      <div>
        <Button variant="ghost" type="button" disabled={options.length >= MAX_IMAGE_OPTIONS} onClick={() => onChange([...options, blankImageOption()], pricing)}>Add size and quality</Button>
      </div>
      <p className="muted">
        {pricing === 'tokens'
          ? 'Each request holds its number of images times the output tokens of the option it takes, at the output price, and is charged the tokens the provider reports.'
          : 'Each request holds its number of images times the price of the option it takes, and is charged for the images returned.'}
      </p>
    </fieldset>
  );
}
