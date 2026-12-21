// @vitest-environment jsdom
import { describe, it, expect, beforeAll } from 'vitest';
import { readSource } from './helpers/source.js';

const protoGenSource = readSource('js/proto_gen.js');
const protoSource = readSource('js/proto.js');
const filesSource = readSource('js/files.js');
const utilsSource = readSource('js/utils.js');

let app;

beforeAll(() => {
    globalThis.window = globalThis;
    new Function(protoGenSource)();
    globalThis.$root = globalThis.protobuf.roots['default'];

    const src = `
        class Harness {
            constructor() {
                this._uploadAckCallbacks = {};
                this._downloadStartCallbacks = {};
                this._downloadChunkCallbacks = {};
                this._fileCallbacks = {};
            }
            ${protoSource}
            ${filesSource}
            ${utilsSource}
        }
        return new Harness();
    `;
    app = new Function(src)();
});

describe('_handleChunkedTransferMessage', () => {
    it('routes file_upload_chunk_resp by transferId to registered callback', () => {
        const P = app._Proto;
        const transferId = 'xfer-test-1';
        const respBody = P.FileUploadChunkRespBody.encode(P.FileUploadChunkRespBody.create({
            transferId,
            chunkIdx: 2,
            error: '',
            done: true,
        })).finish();

        let received = null;
        app._uploadAckCallbacks[transferId] = (body) => { received = body; };

        const matched = app._handleChunkedTransferMessage({
            type: 'file_upload_chunk_resp',
            _rawBody: respBody,
        });

        expect(matched).toBe(true);
        expect(received).toBeTruthy();
        expect(received.transferId).toBe(transferId);
        expect(received.chunkIdx).toBe(2);
        expect(received.done).toBe(true);
    });

    it('routes file_download_start_resp by transferId', () => {
        const P = app._Proto;
        const transferId = 'xfer-test-2';
        const respBody = P.FileDownloadStartRespBody.encode(P.FileDownloadStartRespBody.create({
            transferId,
            totalSize: 12345,
            totalChunks: 5,
            name: 'test.bin',
            error: '',
        })).finish();

        let received = null;
        app._downloadStartCallbacks[transferId] = (body) => { received = body; };

        const matched = app._handleChunkedTransferMessage({
            type: 'file_download_start_resp',
            _rawBody: respBody,
        });

        expect(matched).toBe(true);
        expect(received.transferId).toBe(transferId);
        expect(Number(received.totalSize)).toBe(12345);
        expect(received.totalChunks).toBe(5);
        expect(received.name).toBe('test.bin');
    });

    it('routes file_download_chunk by transferId, supports multi-shot', () => {
        const P = app._Proto;
        const transferId = 'xfer-test-3';

        const chunks = [];
        app._downloadChunkCallbacks[transferId] = (body) => { chunks.push(body); };

        // Send two chunks with the same callback registered.
        for (const i of [0, 1]) {
            const data = new Uint8Array([i, i + 1, i + 2]);
            const body = P.FileDownloadChunkBody.encode(P.FileDownloadChunkBody.create({
                transferId,
                chunkIdx: i,
                isFinal: i === 1,
                data,
            })).finish();
            app._handleChunkedTransferMessage({
                type: 'file_download_chunk',
                _rawBody: body,
            });
        }

        expect(chunks.length).toBe(2);
        expect(chunks[0].chunkIdx).toBe(0);
        expect(chunks[1].chunkIdx).toBe(1);
        expect(chunks[1].isFinal).toBe(true);
        expect(Array.from(chunks[0].data)).toEqual([0, 1, 2]);
        expect(Array.from(chunks[1].data)).toEqual([1, 2, 3]);
    });

    it('returns true and does NOT throw on decode failure (caller watchdog responsible)', () => {
        // Intentionally bad bytes — proto decode will fail.
        let cbInvoked = false;
        app._uploadAckCallbacks['xfer-bad'] = () => { cbInvoked = true; };

        const matched = app._handleChunkedTransferMessage({
            type: 'file_upload_chunk_resp',
            _rawBody: new Uint8Array([0xff, 0xff, 0xff, 0xff, 0xff]),
        });

        // Matched the type (returns true to short-circuit downstream),
        // but did NOT fire the callback (decode failed).
        expect(matched).toBe(true);
        expect(cbInvoked).toBe(false);
        // Callback remains in the map — caller's watchdog will clean it up.
        expect(app._uploadAckCallbacks['xfer-bad']).toBeTruthy();

        // Cleanup for next test.
        delete app._uploadAckCallbacks['xfer-bad'];
    });

    it('returns false for non-chunked message types (legacy path falls through)', () => {
        const matched = app._handleChunkedTransferMessage({
            type: 'file_list_resp',
            data: 'something',
        });
        expect(matched).toBe(false);
    });

    it('silently drops chunked frame with no registered callback (no error)', () => {
        const P = app._Proto;
        const respBody = P.FileUploadChunkRespBody.encode(P.FileUploadChunkRespBody.create({
            transferId: 'xfer-orphan',
            chunkIdx: 0,
            error: '',
            done: false,
        })).finish();

        // No callback registered for xfer-orphan.
        const matched = app._handleChunkedTransferMessage({
            type: 'file_upload_chunk_resp',
            _rawBody: respBody,
        });

        expect(matched).toBe(true);
        // Just verifying no throw.
    });
});
