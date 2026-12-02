import { describe, expect, it } from 'vitest';
import { MAX_AUDIO_BYTES, MAX_AUDIO_CLIPS, attachAudio, audioBodyBytes, clipCount, clipFromBytes, looksLikeAudio, sniffAudioFormat, wavDurationMs } from './playground-audio';

/** A WAV clip with `samples` bytes of data at `byteRate` bytes a second. */
function wavOf(samples: number, byteRate = 16_000): Uint8Array {
  const bytes = new Uint8Array(44 + samples);
  const view = new DataView(bytes.buffer);
  const ascii = (at: number, text: string) => [...text].forEach((char, index) => { bytes[at + index] = char.charCodeAt(0); });
  ascii(0, 'RIFF');
  view.setUint32(4, 36 + samples, true);
  ascii(8, 'WAVE');
  ascii(12, 'fmt ');
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, byteRate / 2, true);
  view.setUint32(28, byteRate, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  ascii(36, 'data');
  view.setUint32(40, samples, true);
  return bytes;
}
const id3 = new Uint8Array([0x49, 0x44, 0x33, 4, 0, 0, 0, 0, 0, 0]);
const frame = new Uint8Array([0xff, 0xfb, 0x90, 0x64]);

describe('playground audio clips (D-038)', () => {
  it('knows WAV and MP3 by their bytes, and nothing else', () => {
    expect(sniffAudioFormat(wavOf(4))).toBe('wav');
    expect(sniffAudioFormat(id3)).toBe('mp3');
    expect(sniffAudioFormat(frame)).toBe('mp3');
    // A frame sync with the reserved layer is not MPEG audio.
    expect(sniffAudioFormat(new Uint8Array([0xff, 0xf9]))).toBeNull();
    // RIFF that is not WAVE (WebP), Ogg, FLAC and text are refused.
    expect(sniffAudioFormat(new Uint8Array([...'RIFF0000WEBP'].map(char => char.charCodeAt(0))))).toBeNull();
    expect(sniffAudioFormat(new Uint8Array([...'OggS'].map(char => char.charCodeAt(0))))).toBeNull();
    expect(sniffAudioFormat(new Uint8Array([...'fLaC'].map(char => char.charCodeAt(0))))).toBeNull();
    expect(sniffAudioFormat(new Uint8Array())).toBeNull();
  });

  it('reads a WAV clip’s length from its header', () => {
    expect(wavDurationMs(wavOf(32_000))).toBe(2000);
    expect(wavDurationMs(wavOf(8_000, 32_000))).toBe(250);
    // No fmt chunk before data: unknown.
    const broken = wavOf(4);
    broken[12] = 0x78;
    expect(wavDurationMs(broken)).toBeNull();
  });

  it('makes a clip of the bytes, or says why not', () => {
    const read = clipFromBytes(wavOf(16_000), 'hello.wav');
    if (!('clip' in read)) throw new Error(read.problem);
    expect(read.clip).toMatchObject({ name: 'hello.wav', format: 'wav', mediaType: 'audio/wav', bytes: 16_044, durationMs: 1000 });
    expect(read.clip.dataUrl.startsWith('data:audio/wav;base64,UklGR')).toBe(true);
    const mp3 = clipFromBytes(id3, 'song.mp3');
    expect(mp3).toMatchObject({ clip: { format: 'mp3', mediaType: 'audio/mpeg' } });
    expect('clip' in mp3 && mp3.clip.durationMs).toBeFalsy();
    expect(clipFromBytes(new Uint8Array([1, 2, 3]), 'x.wav')).toEqual({ problem: 'x.wav is not a WAV or MP3 file.' });
  });

  it('attaches files up to the limits, saying what it left out', async () => {
    const file = (name: string, bytes: Uint8Array, size?: number) => {
      const made = new File([new Uint8Array(bytes)], name, { type: 'audio/wav' });
      if (size !== undefined) Object.defineProperty(made, 'size', { value: size });
      return made;
    };
    const { audio, problems } = await attachAudio(
      [file('a.wav', wavOf(4)), file('big.wav', wavOf(4), MAX_AUDIO_BYTES + 1), file('b.mp3', id3), file('c.wav', wavOf(4))],
      [],
      2,
    );
    expect(audio.map(clip => clip.name)).toEqual(['a.wav', 'b.mp3']);
    expect(problems).toEqual(['big.wav is 25 MB; a clip may be at most 25 MB.', `A request carries at most ${MAX_AUDIO_CLIPS} audio clips, so c.wav was not added.`]);
  });

  it('counts the clips of a conversation and the body they make, and tells audio files by type or name', () => {
    const read = clipFromBytes(wavOf(4), 'a.wav');
    if (!('clip' in read)) throw new Error(read.problem);
    const messages = [{ audio: [read.clip, read.clip] }, {}, { audio: [read.clip] }];
    expect(clipCount(messages)).toBe(3);
    expect(audioBodyBytes(messages)).toBe(3 * read.clip.dataUrl.length);
    expect(looksLikeAudio(new File([], 'x', { type: 'audio/mpeg' }))).toBe(true);
    expect(looksLikeAudio(new File([], 'Clip.WAV'))).toBe(true);
    expect(looksLikeAudio(new File([], 'dot.png', { type: 'image/png' }))).toBe(false);
  });
});
