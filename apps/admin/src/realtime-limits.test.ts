import { describe, expect, it } from 'vitest';
import { audioPriceFields, audioPriceProblem, blankAudioPrices } from './audio-prices';
import { billableFields } from './pricing-model';
import {
  isRealtimeModel, opensRealtime, realtimeLimits, realtimeLimitsForm, realtimeLimitsText, sessionLength, takesToolDefinitions,
} from './realtime-limits';

describe('realtime limits (D-039)', () => {
  it('opens realtime sessions on OpenAI, Azure OpenAI, Gemini and Bedrock, for realtime models', () => {
    expect(['openai', 'azure-openai', 'gemini', 'bedrock', 'anthropic'].filter(family => opensRealtime(family as never))).toEqual(['openai', 'azure-openai', 'gemini', 'bedrock']);
    expect(isRealtimeModel('gemini-live-2.5-flash-native-audio')).toBe(true);
    expect(isRealtimeModel('gemini-3.1-flash-live-preview')).toBe(true);
    expect(isRealtimeModel('amazon.nova-2-sonic-v1:0')).toBe(true);
    expect(isRealtimeModel('gemini-2.5-flash')).toBe(false);
    expect(isRealtimeModel('amazon.nova-pro-v1:0')).toBe(false);
    expect(isRealtimeModel('gpt-realtime')).toBe(true);
    expect(isRealtimeModel('gpt-4o-mini-Realtime-preview')).toBe(true);
    expect(isRealtimeModel('gpt-4o')).toBe(false);
    expect(takesToolDefinitions('realtime')).toBe(true);
    expect(takesToolDefinitions('chat_stream')).toBe(false);
  });

  it('reads the form within the catalog’s bounds, blank as the gateway’s defaults', () => {
    expect(realtimeLimits({ sessionMinutes: '', inputTokens: ' ' })).toEqual({ limits: undefined });
    expect(realtimeLimits({ sessionMinutes: '1.5', inputTokens: '' })).toEqual({ limits: { max_session_seconds: 90, max_input_tokens: 32768 } });
    expect(realtimeLimits({ sessionMinutes: '', inputTokens: '2000000' })).toEqual({ limits: { max_session_seconds: 1800, max_input_tokens: 2_000_000 } });
    expect(realtimeLimits({ sessionMinutes: '60', inputTokens: '1' })).toEqual({ limits: { max_session_seconds: 3600, max_input_tokens: 1 } });
    for (const sessionMinutes of ['0', '60.1', '-1', 'x', '1e2']) expect(realtimeLimits({ sessionMinutes, inputTokens: '' })).toHaveProperty('problem');
    for (const inputTokens of ['0', '2000001', '1.5', 'many']) expect(realtimeLimits({ sessionMinutes: '', inputTokens })).toHaveProperty('problem');
    expect(realtimeLimitsForm(null)).toEqual({ sessionMinutes: '', inputTokens: '' });
    expect(realtimeLimitsForm({ max_session_seconds: 90, max_input_tokens: 500 })).toEqual({ sessionMinutes: '1.5', inputTokens: '500' });
  });

  it('says the limits in words', () => {
    expect(sessionLength(60)).toBe('1 minute');
    expect(sessionLength(1800)).toBe('30 minutes');
    expect(sessionLength(90)).toBe('90 seconds');
    expect(realtimeLimitsText(null)).toEqual(['Sessions up to 30 minutes (default)', 'Input up to 32,768 tokens per response (default)']);
    expect(realtimeLimitsText({ max_session_seconds: 600, max_input_tokens: 128_000 })).toEqual(['Sessions up to 10 minutes', 'Input up to 128,000 tokens per response']);
  });

  it('prices realtime by tokens, text and audio, both ways', () => {
    expect(billableFields('openai', 'realtime')).toEqual(['input', 'output', 'cached_input']);
    expect(audioPriceFields('realtime')).toEqual(['audioInput', 'audioOutput']);
    const audio = { ...blankAudioPrices(), audioInput: '32', audioOutput: '64' };
    expect(audioPriceProblem(audio, 'realtime', 'USD', { input: 0, output: 0 })).toBeNull();
    expect(audioPriceProblem(blankAudioPrices(), 'realtime', 'USD', { input: 400, output: 1600 })).toBeNull();
    expect(audioPriceProblem({ ...blankAudioPrices(), audioOutput: '64' }, 'realtime', 'USD', { input: 0, output: 0 })).toMatch(/hears/);
    expect(audioPriceProblem({ ...blankAudioPrices(), audioInput: '32' }, 'realtime', 'USD', { input: 0, output: 0 })).toMatch(/says/);
  });
});
