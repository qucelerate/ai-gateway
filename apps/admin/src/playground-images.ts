// Images attached to a playground chat message (D-036): read in the browser,
// checked against the gateway's limits so a mistake is explained before the
// gateway refuses it, and sent inline as base64 `data:` URLs. The gateway
// checks every image again from its bytes.

import type { ChatImage, ImageMediaType } from './playground-code';

/** Largest image, decoded: the gateway's `MAX_IMAGE_BYTES`. */
export const MAX_IMAGE_BYTES = 3_750_000;
/** Longest side, in pixels. */
export const MAX_IMAGE_SIDE = 8_000;
/** Most images in one request. */
export const MAX_IMAGES = 20;
/** The inference body limit unless the operator raised it. */
export const DEFAULT_BODY_LIMIT = 20 * 1024 * 1024;

/** The type the bytes are, by their signature, or null for anything else. */
export function sniffImageType(bytes: Uint8Array): ImageMediaType | null {
  const starts = (...signature: number[]) => signature.every((value, index) => bytes[index] === value);
  if (starts(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a)) return 'image/png';
  if (starts(0xff, 0xd8, 0xff)) return 'image/jpeg';
  if (starts(0x47, 0x49, 0x46, 0x38)) return 'image/gif';
  if (starts(0x52, 0x49, 0x46, 0x46) && bytes[8] === 0x57 && bytes[9] === 0x45 && bytes[10] === 0x42 && bytes[11] === 0x50) return 'image/webp';
  return null;
}

/** An image's width and height from its header, or null where it cannot be
 * read here (the gateway then decides). */
export function imageDimensions(bytes: Uint8Array, type: ImageMediaType): { width: number; height: number } | null {
  const u16be = (at: number) => (bytes[at] << 8) | bytes[at + 1];
  const u16le = (at: number) => bytes[at] | (bytes[at + 1] << 8);
  const u24le = (at: number) => bytes[at] | (bytes[at + 1] << 8) | (bytes[at + 2] << 16);
  const u32be = (at: number) => ((bytes[at] << 24) >>> 0) + ((bytes[at + 1] << 16) | (bytes[at + 2] << 8) | bytes[at + 3]);
  const has = (length: number) => bytes.length >= length;
  switch (type) {
    case 'image/png':
      return has(24) ? { width: u32be(16), height: u32be(20) } : null;
    case 'image/gif':
      return has(10) ? { width: u16le(6), height: u16le(8) } : null;
    case 'image/webp': {
      if (!has(30)) return null;
      const chunk = String.fromCharCode(bytes[12], bytes[13], bytes[14], bytes[15]);
      if (chunk === 'VP8X') return { width: u24le(24) + 1, height: u24le(27) + 1 };
      if (chunk === 'VP8L') {
        const bits = bytes[21] | (bytes[22] << 8) | (bytes[23] << 16) | (bytes[24] << 24);
        return { width: (bits & 0x3fff) + 1, height: ((bits >>> 14) & 0x3fff) + 1 };
      }
      if (chunk === 'VP8 ') return { width: u16le(26) & 0x3fff, height: u16le(28) & 0x3fff };
      return null;
    }
    case 'image/jpeg': {
      // The first start-of-frame marker holds the size.
      let at = 2;
      while (has(at + 9)) {
        if (bytes[at] !== 0xff) return null;
        const marker = bytes[at + 1];
        if (marker === 0xff) {
          at += 1;
          continue;
        }
        const frame = marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc;
        if (frame) return { width: u16be(at + 7), height: u16be(at + 5) };
        // Markers without a length.
        if (marker === 0x01 || (marker >= 0xd0 && marker <= 0xd9)) {
          at += 2;
          continue;
        }
        at += 2 + u16be(at + 2);
      }
      return null;
    }
  }
}

/** Standard base64 of `bytes`. */
export function base64Of(bytes: Uint8Array): string {
  let binary = '';
  const step = 0x8000;
  for (let at = 0; at < bytes.length; at += step) binary += String.fromCharCode(...bytes.subarray(at, at + step));
  return btoa(binary);
}

/** A size in bytes as people read it. */
export function formatBytes(bytes: number): string {
  if (bytes >= 1_000_000) return `${(bytes / 1_000_000).toFixed(bytes >= 10_000_000 ? 0 : 1)} MB`;
  if (bytes >= 1_000) return `${Math.round(bytes / 1_000)} KB`;
  return `${bytes} B`;
}

/** The image `bytes` are, ready to send, or why it cannot be sent. */
export function imageFromBytes(bytes: Uint8Array, name: string): { image: ChatImage } | { problem: string } {
  const mediaType = sniffImageType(bytes);
  if (!mediaType) return { problem: `${name} is not a PNG, JPEG, GIF or WebP image.` };
  if (bytes.length > MAX_IMAGE_BYTES) return { problem: `${name} is ${formatBytes(bytes.length)}; an image may be at most ${formatBytes(MAX_IMAGE_BYTES)}.` };
  const size = imageDimensions(bytes, mediaType);
  if (size && (size.width > MAX_IMAGE_SIDE || size.height > MAX_IMAGE_SIDE)) {
    return { problem: `${name} is ${size.width}×${size.height} pixels; an image may be at most ${MAX_IMAGE_SIDE.toLocaleString('en')} pixels on a side.` };
  }
  if (size && (size.width === 0 || size.height === 0)) return { problem: `${name} has no pixels.` };
  return {
    image: {
      name,
      mediaType,
      bytes: bytes.length,
      dataUrl: `data:${mediaType};base64,${base64Of(bytes)}`,
      ...(size ? { width: size.width, height: size.height } : {}),
    },
  };
}

/** Adds `files` to the `attached` images, each checked; what could not be
 * added is said, file by file. `already` counts the images earlier messages
 * of the conversation carry, which the request sends too. */
export async function attachImages(files: File[], attached: ChatImage[], already = 0): Promise<{ images: ChatImage[]; problems: string[] }> {
  const images = [...attached];
  const problems: string[] = [];
  for (const file of files) {
    if (already + images.length >= MAX_IMAGES) {
      problems.push(`A request carries at most ${MAX_IMAGES} images, so ${file.name || 'the image'} was not added.`);
      continue;
    }
    const name = file.name || 'Pasted image';
    // Too large is said before reading it.
    if (file.size > MAX_IMAGE_BYTES) {
      problems.push(`${name} is ${formatBytes(file.size)}; an image may be at most ${formatBytes(MAX_IMAGE_BYTES)}.`);
      continue;
    }
    let bytes: Uint8Array;
    try {
      bytes = new Uint8Array(await file.arrayBuffer());
    } catch {
      problems.push(`${name} could not be read.`);
      continue;
    }
    const read = imageFromBytes(bytes, name);
    if ('problem' in read) problems.push(read.problem);
    else images.push(read.image);
  }
  return { images, problems };
}

/** How many images `messages` carry. */
export const imageCount = (messages: { images?: ChatImage[] }[]) => messages.reduce((total, message) => total + (message.images?.length ?? 0), 0);

/** Roughly how large a request's images make its body, in bytes. */
export const imagesBodyBytes = (messages: { images?: ChatImage[] }[]) =>
  messages.reduce((total, message) => total + (message.images ?? []).reduce((sum, image) => sum + image.dataUrl.length, 0), 0);
