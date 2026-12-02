import { describe, expect, it } from 'vitest';
import {
  MAX_IMAGES, MAX_IMAGE_BYTES, attachImages, base64Of, formatBytes, imageCount, imageDimensions, imageFromBytes, imagesBodyBytes, sniffImageType,
} from './playground-images';

const fromBase64 = (text: string) => new Uint8Array(Buffer.from(text, 'base64'));
/** A 1×1 PNG. */
const png = fromBase64('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==');

/** A PNG header claiming `width`×`height`. */
function pngOf(width: number, height: number): Uint8Array {
  const bytes = new Uint8Array(png);
  const view = new DataView(bytes.buffer);
  view.setUint32(16, width);
  view.setUint32(20, height);
  return bytes;
}

/** A JPEG with an APP0 segment, then a start-of-frame of `width`×`height`. */
function jpegOf(width: number, height: number): Uint8Array {
  return new Uint8Array([
    0xff, 0xd8,
    0xff, 0xe0, 0x00, 0x04, 0x00, 0x00,
    0xff, 0xc0, 0x00, 0x11, 0x08, height >> 8, height & 0xff, width >> 8, width & 0xff, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0xff, 0xd9,
  ]);
}

const gif = new Uint8Array([0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x20, 0x00, 0x10, 0x00, 0, 0]);
function webp(chunk: string, body: number[]): Uint8Array {
  const bytes = new Uint8Array(40);
  bytes.set([...'RIFF'].map(c => c.charCodeAt(0)), 0);
  bytes.set([...'WEBP'].map(c => c.charCodeAt(0)), 8);
  bytes.set([...chunk].map(c => c.charCodeAt(0)), 12);
  bytes.set(body, 20);
  return bytes;
}

const file = (bytes: Uint8Array, name: string, type = 'image/png') => new File([bytes as BlobPart], name, { type });

describe('playground images', () => {
  it('knows an image by its bytes, not its name', () => {
    expect(sniffImageType(png)).toBe('image/png');
    expect(sniffImageType(jpegOf(1, 1))).toBe('image/jpeg');
    expect(sniffImageType(gif)).toBe('image/gif');
    expect(sniffImageType(webp('VP8X', []))).toBe('image/webp');
    expect(sniffImageType(new TextEncoder().encode('<svg xmlns="http://www.w3.org/2000/svg"/>'))).toBeNull();
  });

  it('reads the dimensions from each format’s header', () => {
    expect(imageDimensions(pngOf(640, 480), 'image/png')).toEqual({ width: 640, height: 480 });
    expect(imageDimensions(jpegOf(1920, 1080), 'image/jpeg')).toEqual({ width: 1920, height: 1080 });
    expect(imageDimensions(gif, 'image/gif')).toEqual({ width: 32, height: 16 });
    // VP8X stores width-1 and height-1 in 24 bits.
    expect(imageDimensions(webp('VP8X', [0, 0, 0, 0, 99, 0, 0, 49, 0, 0]), 'image/webp')).toEqual({ width: 100, height: 50 });
    // VP8L packs 14-bit width-1 and height-1 after its signature byte.
    const lossless = (99) | (49 << 14);
    expect(imageDimensions(webp('VP8L', [0x2f, lossless & 0xff, (lossless >> 8) & 0xff, (lossless >> 16) & 0xff, (lossless >> 24) & 0xff]), 'image/webp'))
      .toEqual({ width: 100, height: 50 });
    expect(imageDimensions(webp('VP8 ', [0, 0, 0, 0, 0, 0, 100, 0, 50, 0]), 'image/webp')).toEqual({ width: 100, height: 50 });
    expect(imageDimensions(new Uint8Array([0xff, 0xd8, 0x00]), 'image/jpeg')).toBeNull();
  });

  it('makes a data URL of an image within the limits, and says why not otherwise', () => {
    const read = imageFromBytes(png, 'dot.png');
    expect(read).toEqual({ image: { name: 'dot.png', mediaType: 'image/png', bytes: png.length, width: 1, height: 1, dataUrl: `data:image/png;base64,${Buffer.from(png).toString('base64')}` } });
    expect(imageFromBytes(new TextEncoder().encode('hello'), 'notes.png')).toEqual({ problem: 'notes.png is not a PNG, JPEG, GIF or WebP image.' });
    expect(imageFromBytes(pngOf(8001, 10), 'wide.png')).toEqual({ problem: 'wide.png is 8001×10 pixels; an image may be at most 8,000 pixels on a side.' });
    expect(imageFromBytes(pngOf(0, 10), 'empty.png')).toEqual({ problem: 'empty.png has no pixels.' });
    const big = new Uint8Array(MAX_IMAGE_BYTES + 1);
    big.set(png);
    expect(imageFromBytes(big, 'big.png')).toEqual({ problem: 'big.png is 3.8 MB; an image may be at most 3.8 MB.' });
  });

  it('attaches files one by one, keeping the good ones and the count within 20', async () => {
    const attached = await attachImages([file(png, 'a.png'), file(new TextEncoder().encode('x'), 'b.txt', 'text/plain'), file(png, '')], []);
    expect(attached.images.map(image => image.name)).toEqual(['a.png', 'Pasted image']);
    expect(attached.problems).toEqual(['b.txt is not a PNG, JPEG, GIF or WebP image.']);
    // Earlier messages' images count toward the request's 20.
    const full = await attachImages([file(png, 'c.png'), file(png, 'd.png')], attached.images, MAX_IMAGES - 3);
    expect(full.images.map(image => image.name)).toEqual(['a.png', 'Pasted image', 'c.png']);
    expect(full.problems).toEqual(['A request carries at most 20 images, so d.png was not added.']);
    // Too large is said from the file's size, before it is read.
    const huge = new File([new Uint8Array(MAX_IMAGE_BYTES + 10) as BlobPart], 'huge.png');
    expect((await attachImages([huge], [])).problems).toEqual(['huge.png is 3.8 MB; an image may be at most 3.8 MB.']);
  });

  it('counts a conversation’s images and their size in the body', () => {
    const image = { name: 'a', mediaType: 'image/png' as const, bytes: 3, dataUrl: 'data:image/png;base64,AAAA' };
    const messages = [{ images: [image, image] }, {}, { images: [image] }];
    expect(imageCount(messages)).toBe(3);
    expect(imagesBodyBytes(messages)).toBe(3 * image.dataUrl.length);
  });

  it('encodes base64 in chunks and formats sizes', () => {
    const bytes = new Uint8Array(100_000).map((_, index) => index % 256);
    expect(base64Of(bytes)).toBe(Buffer.from(bytes).toString('base64'));
    expect(formatBytes(999)).toBe('999 B');
    expect(formatBytes(1_500)).toBe('2 KB');
    expect(formatBytes(3_750_000)).toBe('3.8 MB');
    expect(formatBytes(21_000_000)).toBe('21 MB');
  });
});
