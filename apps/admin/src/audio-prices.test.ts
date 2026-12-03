import { describe, expect, it } from 'vitest';
import { audioOperationOf, hearsAudio, isAudioModel, speaks, takesAudioByDefault, transcribes } from './audio-prices';

describe('audio families and models (D-038)', () => {
  it('transcribes and speaks on Gemini and Bedrock as the gateway does', () => {
    expect(transcribes('gemini')).toBe(true);
    expect(transcribes('bedrock')).toBe(true);
    expect(transcribes('anthropic')).toBe(false);
    expect(speaks('bedrock')).toBe(true);
    expect(speaks('anthropic')).toBe(false);
  });

  it("names Amazon's speech models by their operation", () => {
    for (const engine of ['standard', 'neural', 'long-form', 'generative']) {
      expect(isAudioModel(`polly.${engine}`)).toBe(true);
      expect(audioOperationOf(`polly.${engine}`)).toBe('speech');
    }
    expect(audioOperationOf('transcribe.standard')).toBe('transcription');
    expect(isAudioModel('amazon.nova-pro-v1:0')).toBe(false);
  });

  it('hears audio in Bedrock chat on Nova 2 Omni alone, as the catalog does', () => {
    expect(hearsAudio('bedrock', 'us.amazon.nova-2-omni-v1:0')).toBe(true);
    expect(hearsAudio('bedrock', 'us.amazon.nova-2-omni-v1:0', 'chat_stream')).toBe(true);
    // The catalog refuses audio on any other Bedrock model, and on a batch
    // capability (Bedrock's batch jobs carry no audio).
    expect(hearsAudio('bedrock', 'amazon.nova-pro-v1:0')).toBe(false);
    expect(hearsAudio('bedrock', 'anthropic.claude-sonnet-4-6')).toBe(false);
    expect(hearsAudio('bedrock', 'us.amazon.nova-2-omni-v1:0', 'chat_batch')).toBe(false);
    expect(hearsAudio('gemini', 'gemini-2.5-flash', 'chat_batch')).toBe(true);
    expect(hearsAudio('openai', 'gpt-4o-audio-preview', 'chat_batch')).toBe(true);
    expect(hearsAudio('bedrock', 'polly.neural')).toBe(false);
    expect(hearsAudio('bedrock', 'transcribe.standard')).toBe(false);
    expect(hearsAudio('anthropic', 'claude')).toBe(false);
    expect(takesAudioByDefault('bedrock', 'us.amazon.nova-2-omni-v1:0')).toBe(true);
    expect(takesAudioByDefault('bedrock', 'amazon.nova-2-lite-v1:0')).toBe(false);
  });
});
