import React from 'react';
import { DEFAULT_INPUT_TOKENS, DEFAULT_SESSION_SECONDS, MAX_INPUT_TOKENS, MAX_SESSION_SECONDS, type RealtimeLimitsForm } from './realtime-limits';
import { FormField, TextInput } from './ui';

/** A realtime capability's session limits (D-039): the longest a session
 * lasts and the most input one response reads. Blank is the gateway's
 * default. */
export function RealtimeLimitsEditor({ id, value, onChange }: {
  id: string;
  value: RealtimeLimitsForm;
  onChange: (value: RealtimeLimitsForm) => void;
}) {
  return (
    <div className="form-grid" role="group" aria-label="Realtime session limits">
      <FormField
        label="Longest session, minutes"
        htmlFor={`${id}-realtime-session`}
        hint={`Up to ${MAX_SESSION_SECONDS / 60}; blank for ${DEFAULT_SESSION_SECONDS / 60}. The gateway closes the session then.`}
      >
        <TextInput
          id={`${id}-realtime-session`}
          inputMode="decimal"
          placeholder={String(DEFAULT_SESSION_SECONDS / 60)}
          value={value.sessionMinutes}
          onChange={event => onChange({ ...value, sessionMinutes: event.target.value })}
        />
      </FormField>
      <FormField
        label="Input per response, tokens"
        htmlFor={`${id}-realtime-input`}
        hint={`The conversation one response may read, held before it starts: the model’s context window. Up to ${MAX_INPUT_TOKENS.toLocaleString('en')}; blank for ${DEFAULT_INPUT_TOKENS.toLocaleString('en')}.`}
      >
        <TextInput
          id={`${id}-realtime-input`}
          inputMode="numeric"
          placeholder={String(DEFAULT_INPUT_TOKENS)}
          value={value.inputTokens}
          onChange={event => onChange({ ...value, inputTokens: event.target.value })}
        />
      </FormField>
    </div>
  );
}
