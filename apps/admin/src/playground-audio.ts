// Audio clips attached to a playground chat message (D-038): read in the
// browser, checked against the gateway's limits so a mistake is explained
// before the gateway refuses it, and sent inline as base64 `input_audio`
// parts. The gateway checks every clip again from its bytes.
import type { ChatAudio, ChatAudioFormat } from './playground-code';
import { base64Of, formatBytes } from './playground-images';

/** Largest clip, decoded: the gateway's `MAX_AUDIO_BYTES`. */
export const MAX_AUDIO_BYTES = 25_000_000;
/** Most clips in one request. */
export const MAX_AUDIO_CLIPS = 4;

/** The format `bytes` are in, by signature: WAV (`RIFF….WAVE`) or MP3 (an
 * ID3 tag or an MPEG audio frame sync); null for anything else. */
export function sniffAudioFormat(bytes: Uint8Array): ChatAudioFormat | null {
  const ascii = (at: number, text: string) => [...text].every((char, index) => bytes[at + index] === char.charCodeAt(0));
  if (bytes.length >= 12 && ascii(0, 'RIFF') && ascii(8, 'WAVE')) return 'wav';
  if (bytes.length >= 3 && ascii(0, 'ID3')) return 'mp3';
  // Frame sync: eleven set bits, then a layer other than "reserved".
  if (bytes.length >= 2 && bytes[0] === 0xff && (bytes[1] & 0xe0) === 0xe0 && (bytes[1] & 0x06) !== 0) return 'mp3';
  return null;
}

/** A WAV clip's length in milliseconds, from its `fmt ` byte rate and its
 * `data` size; null where the header cannot be read here. */
export function wavDurationMs(bytes: Uint8Array): number | null {
  const u32 = (at: number) => (bytes[at] | (bytes[at + 1] << 8) | (bytes[at + 2] << 16) | (bytes[at + 3] << 24)) >>> 0;
  let byteRate = 0;
  let at = 12;
  while (at + 8 <= bytes.length) {
    const id = String.fromCharCode(bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]);
    const size = u32(at + 4);
    if (id === 'fmt ' && at + 16 <= bytes.length) byteRate = u32(at + 16);
    if (id === 'data') {
      if (!byteRate) return null;
      const data = Math.min(size, bytes.length - at - 8);
      return Math.round((data / byteRate) * 1000);
    }
    at += 8 + size + (size % 2);
  }
  return null;
}

const mediaTypes: Record<ChatAudioFormat, ChatAudio['mediaType']> = { wav: 'audio/wav', mp3: 'audio/mpeg' };

/** The clip `bytes` are, ready to send, or why it cannot be sent. */
export function clipFromBytes(bytes: Uint8Array, name: string): { clip: ChatAudio } | { problem: string } {
  const format = sniffAudioFormat(bytes);
  if (!format) return { problem: `${name} is not a WAV or MP3 file.` };
  if (bytes.length > MAX_AUDIO_BYTES) return { problem: `${name} is ${formatBytes(bytes.length)}; a clip may be at most ${formatBytes(MAX_AUDIO_BYTES)}.` };
  const durationMs = format === 'wav' ? wavDurationMs(bytes) : null;
  return {
    clip: {
      name,
      format,
      mediaType: mediaTypes[format],
      bytes: bytes.length,
      dataUrl: `data:${mediaTypes[format]};base64,${base64Of(bytes)}`,
      ...(durationMs !== null ? { durationMs } : {}),
    },
  };
}

/** Adds `files` to the `attached` clips, each checked; what could not be
 * added is said, file by file. `already` counts the clips earlier messages
 * of the conversation carry, which the request sends too. */
export async function attachAudio(files: File[], attached: ChatAudio[], already = 0): Promise<{ audio: ChatAudio[]; problems: string[] }> {
  const audio = [...attached];
  const problems: string[] = [];
  for (const file of files) {
    const name = file.name || 'Pasted audio';
    if (already + audio.length >= MAX_AUDIO_CLIPS) {
      problems.push(`A request carries at most ${MAX_AUDIO_CLIPS} audio clips, so ${name} was not added.`);
      continue;
    }
    // Too large is said before reading it.
    if (file.size > MAX_AUDIO_BYTES) {
      problems.push(`${name} is ${formatBytes(file.size)}; a clip may be at most ${formatBytes(MAX_AUDIO_BYTES)}.`);
      continue;
    }
    let bytes: Uint8Array;
    try {
      bytes = new Uint8Array(await file.arrayBuffer());
    } catch {
      problems.push(`${name} could not be read.`);
      continue;
    }
    const read = clipFromBytes(bytes, name);
    if ('problem' in read) problems.push(read.problem);
    else audio.push(read.clip);
  }
  return { audio, problems };
}

/** Whether a file looks like audio by its type or name, before its bytes
 * are read: what the attach button sends here rather than to images. */
export const looksLikeAudio = (file: File) => file.type.startsWith('audio/') || /\.(wav|mp3)$/i.test(file.name);

/** How many clips `messages` carry. */
export const clipCount = (messages: { audio?: ChatAudio[] }[]) => messages.reduce((total, message) => total + (message.audio?.length ?? 0), 0);

/** Roughly how large a request's clips make its body, in bytes. */
export const audioBodyBytes = (messages: { audio?: ChatAudio[] }[]) =>
  messages.reduce((total, message) => total + (message.audio ?? []).reduce((sum, clip) => sum + clip.dataUrl.length, 0), 0);
