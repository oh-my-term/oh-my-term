import { describe, it, expect, beforeAll } from 'vitest';
import { readSource } from './helpers/source.js';

// Regression test for: "Upload failed: Is a directory (os error 21)".
//
// Root cause: _fileSend() did not copy msg.name into the wire Header. The
// omtc handler then computed dest = Path::new(&msg.cwd).join(&msg.name) with
// an empty name, which resolved to the directory itself and std::fs::write
// returned EISDIR. file_rename and file_move carry the same latent bug since
// they also depend on msg.name.
//
// This test sits at the JS proto-encoding boundary that the existing Rust
// unit tests bypass (they construct msg.name by hand instead of round-tripping
// through the frame codec).

const protoGenSource = readSource('js/proto_gen.js');
const protoSource = readSource('js/proto.js');
const filesSource = readSource('js/files.js');

let app;

beforeAll(() => {
    globalThis.window = globalThis;
    new Function(protoGenSource)();
    globalThis.$root = globalThis.protobuf.roots['default'];

    // Stitch proto.js + files.js method bodies into one class, the same way
    // index.html concatenates them into TerminalApp at build time.
    const src = `
        class Harness {
            constructor() {
                this._fileCallbacks = {};
                this.showMessage = () => {};
                this.sentHeader = null;
                this.sentBody = null;
            }
            ${protoSource}
            ${filesSource}
        }
        return new Harness();
    `;
    app = new Function(src)();
});

describe('_fileSend wire format', () => {
    it('file_upload puts the filename into the header so omtc can resolve cwd/name', () => {
        // Fake WS that captures whatever _sendFrame hands to ws.send().
        const sentFrames = [];
        app.ws = {
            readyState: 1, // WebSocket.OPEN
            send: (frame) => sentFrames.push(frame),
        };
        globalThis.WebSocket = { OPEN: 1 };

        // No E2E session for this sid — force the plaintext control path
        // so we can decode the frame without crypto. The upload handler on
        // the omtc side does not care about encryption for this assertion;
        // we only need to verify header.name is populated.
        const sid = 'test-session';
        app._e2e = {
            [sid]: {
                currentKey: 'unused',
                currentKv: 0,
                senderId: 'test',
                _sendQueue: Promise.resolve(),
            },
        };
        // Override _sendFrameEncrypted to skip crypto and just emit the
        // plaintext frame — this keeps the test focused on _fileSend's
        // headerFields, which is where the bug lives.
        app._sendFrameEncrypted = function (ws, session, headerFields, body) {
            ws.send(this._encodeFrame(headerFields, body));
        };

        app._fileSend({
            type: 'file_upload',
            session_id: sid,
            cwd: '/tmp',
            name: 'hello.txt',
            data: 'aGVsbG8=', // base64 "hello"
        });

        expect(sentFrames.length).toBe(1);
        const decoded = app._decodeFrame(sentFrames[0]);
        // Before the fix: decoded.header.name === '' (empty) — omtc writes to the directory.
        expect(decoded.header.name).toBe('hello.txt');
        expect(decoded.header.sid).toBe(sid);
    });

    it('file_rename also propagates the new name via the header', () => {
        const sentFrames = [];
        app.ws = { readyState: 1, send: (f) => sentFrames.push(f) };
        const sid = 'test-session-2';
        app._e2e = {
            [sid]: { currentKey: 'unused', currentKv: 0, senderId: 'test', _sendQueue: Promise.resolve() },
        };
        app._sendFrameEncrypted = function (ws, session, headerFields, body) {
            ws.send(this._encodeFrame(headerFields, body));
        };

        app._fileSend({
            type: 'file_rename',
            session_id: sid,
            cwd: '/tmp/old.txt',
            name: '/tmp/new.txt',
        });

        expect(sentFrames.length).toBe(1);
        const decoded = app._decodeFrame(sentFrames[0]);
        expect(decoded.header.name).toBe('/tmp/new.txt');
    });
});
