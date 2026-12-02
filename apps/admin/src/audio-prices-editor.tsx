import React from 'react';
import type { CatalogOperation } from './api';
import { audioPriceFields, audioPriceHint, audioPriceLabel, type AudioPriceField, type AudioPriceForm } from './audio-prices';
import { FormField, TextInput } from './ui';

/** The audio prices of the given operations (D-038), each field once:
 * audio input tokens on chat and transcription, per minute on
 * transcription, per character and audio output tokens on speech. Blank is
 * zero. Nothing when none of the operations has audio prices. */
export function AudioPricesEditor({ id, operations, currency, value, onChange }: {
  id: string;
  operations: CatalogOperation[];
  currency: string;
  value: AudioPriceForm;
  onChange: (value: AudioPriceForm) => void;
}) {
  const fields: { field: AudioPriceField; operation: CatalogOperation }[] = [];
  for (const operation of operations) {
    for (const field of audioPriceFields(operation)) {
      if (!fields.some(item => item.field === field)) fields.push({ field, operation });
    }
  }
  if (fields.length === 0) return null;
  return (
    <div className="form-grid" role="group" aria-label="Audio prices">
      {fields.map(({ field, operation }) => (
        <FormField key={field} label={audioPriceLabel(field, currency)} htmlFor={`${id}-audio-${field}`} hint={audioPriceHint(field, operation)}>
          <TextInput
            id={`${id}-audio-${field}`}
            inputMode="decimal"
            placeholder="0"
            value={value[field]}
            onChange={event => onChange({ ...value, [field]: event.target.value })}
          />
        </FormField>
      ))}
    </div>
  );
}
