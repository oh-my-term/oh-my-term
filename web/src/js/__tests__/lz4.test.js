import { describe, it, expect, beforeAll } from 'vitest';
import { readSource } from './helpers/source.js';

const lz4Source = readSource('js/lz4.js');

let LZ4;
beforeAll(() => {
  // Execute the script to capture the LZ4 global it defines
  const fn = new Function(lz4Source + '\nreturn LZ4;');
  LZ4 = fn();
});

describe('LZ4', () => {
  it('compress_decompress_roundtrip', () => {
    const original = new TextEncoder().encode('Hello, LZ4 compression world! This is a test string.');
    const compressed = LZ4.compress(original);
    const decompressed = LZ4.decompress(compressed);
    expect(decompressed).toEqual(original);
  });

  it('decompress_too_short_input', () => {
    // Input less than 4 bytes should throw
    expect(() => LZ4.decompress(new Uint8Array([0, 1, 2]))).toThrow('LZ4: input too short');
  });

  it('compress_empty', () => {
    const empty = new Uint8Array(0);
    const compressed = LZ4.compress(empty);
    const decompressed = LZ4.decompress(compressed);
    expect(decompressed).toEqual(empty);
  });

  it('compress_repetitive_data_smaller', () => {
    // Highly repetitive data should compress to smaller size
    // Need at least 13 bytes for _compressBlock to attempt compression
    const repeated = new Uint8Array(200).fill(0xAB);
    const compressed = LZ4.compress(repeated);
    // compressed includes 4-byte header; total should still be smaller than original
    expect(compressed.length).toBeLessThan(repeated.length);
  });

  it('compress_random_data_roundtrip', () => {
    // Deterministic "random" bytes for reproducibility
    const data = new Uint8Array(256);
    for (let i = 0; i < 256; i++) {
      data[i] = (i * 37 + 13) & 0xFF;
    }
    const compressed = LZ4.compress(data);
    const decompressed = LZ4.decompress(compressed);
    expect(decompressed).toEqual(data);
  });

  it('decompress_malformed_throws', () => {
    // Input claiming uncompressed size > 16 MB should throw (OOM protection)
    const corrupt = new Uint8Array(4);
    const view = new DataView(corrupt.buffer);
    view.setUint32(0, 17 * 1024 * 1024, true); // 17 MB > 16 MB limit
    expect(() => LZ4.decompress(corrupt)).toThrow('LZ4: uncompressed size exceeds maximum');
  });
});
