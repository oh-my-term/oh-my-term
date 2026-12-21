// Snapshot V2 is decoded only on the encrypted path. Without an active receiver
// even a valid V2 frame must leave the terminal untouched while legacy output works.
import { describe, it, expect, vi } from 'vitest';
import { createHash } from 'node:crypto';
import { fragmentClass, readSource } from './helpers/source.js';
import { loadProto } from './helpers/snapshot_v2.js';

loadProto();
const ProtoCodec = fragmentClass(readSource('js/proto.js'));
const codec = new ProtoCodec();
const { _processTerminalMessage: processTerminalMessage } = fragmentClass(readSource('js/terminal.js')).prototype;

// Wire-spec §5 fixed vector bodies (full literals, generated from the
// canonical Rust constants in omt-common/src/snapshot_v2.rs — keep in sync).
const VECTORS = {
    BEGIN:         '080210011a94010a06732d64656d6f122011111111111111111111111111111111111111111111111111111111111111' +
        '111a10222222222222222222222222222222222220333333333333333333333333333333333333333333333333333333' +
        '33333333332a10444444444444444444444444444444443210555555555555555555555555555555553a106666666666' +
        '6666666666666666666666224a08011007180220013003380540024a02080150016a126465636f6465722d756e766572' +
        '696669656470098001058801049001029a01020801a80101b00101c00101c80101d00101d80101',
    CHUNK0:         '080210021a94010a06732d64656d6f122011111111111111111111111111111111111111111111111111111111111111' +
        '111a10222222222222222222222222222222222220333333333333333333333333333333333333333333333333333333' +
        '33333333332a10444444444444444444444444444444443210555555555555555555555555555555553a106666666666' +
        '66666666666666666666662a0910091a051b5b484142',
    CHUNK1:         '080210021a94010a06732d64656d6f122011111111111111111111111111111111111111111111111111111111111111' +
        '111a10222222222222222222222222222222222220333333333333333333333333333333333333333333333333333333' +
        '33333333332a10444444444444444444444444444444443210555555555555555555555555555555553a106666666666' +
        '66666666666666666666662a0a080110091a041b5b306d',
    END:         '080210031a94010a06732d64656d6f122011111111111111111111111111111111111111111111111111111111111111' +
        '111a10222222222222222222222222222222222220333333333333333333333333333333333333333333333333333333' +
        '33333333332a10444444444444444444444444444444443210555555555555555555555555555555553a106666666666' +
        '66666666666666666666663226080910021a20b24090acec0ba4930d6b911abd4050e599500164c1633025cce15a7bb5' +
        '807086',
    ABORT:         '080210041a94010a06732d64656d6f122011111111111111111111111111111111111111111111111111111111111111' +
        '111a10222222222222222222222222222222222220333333333333333333333333333333333333333333333333333333' +
        '33333333332a10444444444444444444444444444444443210555555555555555555555555555555553a106666666666' +
        '66666666666666666666663a090a0774696d656f7574',
};

const SEQ = { BEGIN: 101, CHUNK0: 102, CHUNK1: 103, END: 104, ABORT: 105 };

const hexToBytes = (hex) => new Uint8Array(Buffer.from(hex, 'hex'));

function makeTerm() {
    // Every entry point that could mutate the terminal is recorded. A V2
    // frame must leave ALL of them at zero call count.
    const term = {
        cols: 100,
        rows: 30,
        write: vi.fn(),
        writeln: vi.fn(),
        reset: vi.fn(),
        clear: vi.fn(),
        resize: vi.fn(),
        scrollLines: vi.fn(),
        scrollToBottom: vi.fn(),
        focus: vi.fn(),
        writeUtf8: vi.fn(),
        buffer: { active: { type: 'normal' } },
    };
    return term;
}

function makeEntry(term) {
    return {
        e2eReady: true,
        e2eStatus: 'pending',
        wsConfirmed: true, // skip the first-output connection banner block
        ended: false,
        ws: { readyState: 1 },
        term,
        mismatchBtn: { style: { display: 'none' } },
        snapshotReplay: undefined, // live phase: no replay buffering
        attachSnapshotRefreshInFlight: false,
        attachSnapshotRefreshScheduled: false,
    };
}

function makeApp() {
    return {
        currentSessionId: 's-demo',
        _handleFileMessage: vi.fn(), // unknown types land here (file-manager fallback)
        _appendLiveOutput: vi.fn(), // legacy output path
        _recordTerminalOperation: vi.fn(), // output-branch operation recorder
        _syncSessionLoadingVisibility: vi.fn(() => true), // returns "loading done"
        _emitCdpEvent: vi.fn(),
        _handleFilesCwd: vi.fn(),
    };
}

function decodeVector(name) {
    const header = {
        sid: 's-demo',
        type: 57,
        kv: 1,
        seq: SEQ[name],
        status: 'snapshot',
    };
    const body = hexToBytes(VECTORS[name]);
    // Real decode path for E2E frames: header parsed, body decrypted
    // elsewhere — _decodeMessageBody is exactly what the frame loop calls
    // with the plaintext.
    const msg = codec._decodeMessageBody(header, body);
    return { header, msg };
}

describe('snapshot V2 dispatch (gitea#8 — M4: encrypted-path decode, arbiter-gated render)', () => {
    it('Class A only: the ENCRYPTED map decodes type 57, the plaintext map still does not', () => {
        expect(codec._Proto.MsgType.TYPE_SNAPSHOT_V2).toBe(57);
        for (const name of Object.keys(VECTORS)) {
            const { header, msg } = decodeVector(name);
            const plaintext = codec._decodeMessage(codec._encodeFrame(header, hexToBytes(VECTORS[name])));
            expect(plaintext.type).toBe('unknown');
            expect(plaintext._snapshotV2).toBeUndefined();
            expect(msg.type).toBe('snapshot_v2');
            expect(msg._snapshotV2).toBeTruthy();
            expect(msg._snapshotV2.version).toBe(2);
        }
    });

    it('dispatch without an arbiter renders nothing for all four phases + ABORT', () => {
        const term = makeTerm();
        const entry = makeEntry(term);
        const app = makeApp();

        for (const name of ['BEGIN', 'CHUNK0', 'CHUNK1', 'END', 'ABORT']) {
            const { msg } = decodeVector(name);
            expect(() => processTerminalMessage.call(app, 's-demo', msg, entry)).not.toThrow();
        }

        for (const recorder of [
            term.write, term.writeln, term.reset, term.clear,
            term.resize, term.scrollLines, term.scrollToBottom, term.writeUtf8,
        ]) {
            expect(recorder).toHaveBeenCalledTimes(0);
        }
        expect(term.cols).toBe(100);
        expect(term.rows).toBe(30);
        expect(term.buffer.active.type).toBe('normal');
        // The V2 branch RETURNS before the file-manager fallback: frames
        // route to the (absent) arbiter and nothing else consumes them.
        expect(app._handleFileMessage).not.toHaveBeenCalled();
        // The relay-alive proof fired on the branch (same as snapshot_begin).
        expect(entry.deviceOffline).toBe(false);
    });

    it('legacy output still renders on the same session after V2 frames', () => {
        const term = makeTerm();
        const entry = makeEntry(term);
        const app = makeApp();

        for (const name of ['BEGIN', 'CHUNK0', 'CHUNK1', 'END']) {
            const { msg } = decodeVector(name);
            processTerminalMessage.call(app, 's-demo', msg, entry);
        }

        // A plain legacy output frame on the same session must still take
        // the normal live path — zero-render is type isolation, not a dead
        // viewer.
        processTerminalMessage.call(app, 's-demo', {
            type: 'output',
            _rawBody: new Uint8Array([0x1b, 0x5b, 0x32, 0x4a]), // ESC[2J
        }, entry);
        expect(app._appendLiveOutput).toHaveBeenCalled();
        // Still no direct term mutation from the V2 frames themselves.
        expect(term.reset).toHaveBeenCalledTimes(0);
    });
});

// Keep the generated schema byte-compatible with the Rust wire vectors.
describe('snapshot V2 schema roundtrip on the regenerated proto_gen', () => {
    function decodeSchema(name) {
        const FrameV2 = globalThis.$root.omt.v3.SnapshotFrameV2;
        return FrameV2.decode(hexToBytes(VECTORS[name]));
    }

    function reencode(msg) {
        const FrameV2 = globalThis.$root.omt.v3.SnapshotFrameV2;
        return FrameV2.encode(FrameV2.fromObject ? FrameV2.fromObject(msg) : msg).finish();
    }

    function bytesEq(a, b, what) {
        expect(Buffer.from(a).equals(Buffer.from(b)), what).toBe(true);
    }

    it('decodes and re-encodes all five vectors byte-identically', () => {
        for (const name of Object.keys(VECTORS)) {
            const msg = decodeSchema(name);
            bytesEq(reencode(msg), hexToBytes(VECTORS[name]), `re-encode mismatch for ${name}`);
        }
    });

    it('BEGIN field surface matches the wire-spec §5 sample', () => {
        const { version, phase, identity, begin } = decodeSchema('BEGIN');
        expect(version).toBe(2);
        expect(phase).toBe(1); // BEGIN_META
        expect(identity.sid).toBe('s-demo');
        expect(identity.viewerId.length).toBe(32);
        expect(identity.viewerConnGen.length).toBe(16);
        expect(identity.sourceId.length).toBe(32);
        expect(identity.holderGen.length).toBe(16);
        expect(identity.reqId.length).toBe(16);
        expect(identity.snapshotId.length).toBe(16);
        expect(begin.kind).toBe(1); // NORMALIZED
        expect(begin.coverageSeq).toBe(7);
        expect(begin.sampleOffset).toBe(2);
        expect(begin.geometrySeq).toBe(3);
        expect(begin.cols).toBe(5);
        expect(begin.rows).toBe(2);
        // wrapper PRESENT with value=true (false presence is the wrapper's
        // whole reason to exist — see the next test).
        expect(begin.defaultsKnown).toBeTruthy();
        expect(begin.defaultsKnown.value).toBe(true);
        // Every eligibility axis the sample asserts true…
        for (const axis of [
            'trackerTrusted', 'trustedBaseline', 'continuationComplete',
            'attrsSupported', 'wrapRestorable', 'safeBoundary', 'modesRestorable',
        ]) {
            expect(begin[axis]).toBe(true);
        }
        // …and the two that gate this batch: N12 unverified ⇒ never full.
        expect(!begin.decoderEquivalenceVerified).toBe(true); // proto3-omitted ⇒ undefined/false
        expect(!begin.fullEligible).toBe(true);
        expect(begin.screenPoisoned == null || begin.screenPoisoned === false).toBe(true);
        expect(begin.bodyTruncated == null || begin.bodyTruncated === false).toBe(true);
        expect(begin.partialReason).toEqual(['decoder-unverified']);
        expect(begin.totalLen).toBe(9);
        expect(begin.prefixLen).toBe(0);
        expect(begin.bodyLen).toBe(5);
        expect(begin.continuationLen).toBe(4);
        expect(begin.chunkCount).toBe(2);
        expect(begin.modes.activeBuffer).toBe(1);
    });

    it('BoolValue wrapper keeps FALSE presence (`4a 00`) across the codec', () => {
        // Build the present-but-false form object-level (string surgery on
        // the vector would also have to re-encode the begin submessage
        // length). proto3 `bool` cannot carry this distinction — it is the
        // reason field 9 is a wrapper at all, and the Rust validator
        // REJECTS a V2 BEGIN whose wrapper is absent.
        const FrameV2 = globalThis.$root.omt.v3.SnapshotFrameV2;
        const msg = decodeSchema('BEGIN');
        msg.begin.defaultsKnown = { value: false };
        const out = Buffer.from(reencode(msg));
        const hex = out.toString('hex');
        expect(hex).toContain('4a00'); // wrapper present, payload empty
        expect(hex).not.toContain('4a020801'); // …not the true form

        const back = FrameV2.decode(out);
        expect(back.begin.defaultsKnown).toBeTruthy(); // still PRESENT
        expect(!back.begin.defaultsKnown.value).toBe(true); // value false/omitted
        bytesEq(reencode(back), out, 'false presence round-trips stably');
    });

    it('cross-partition chunks assemble: payload, SHA-256, explicit split', () => {
        const begin = decodeSchema('BEGIN').begin;
        const chunk0 = decodeSchema('CHUNK0').chunk;
        const chunk1 = decodeSchema('CHUNK1').chunk;
        const end = decodeSchema('END').end;

        expect(chunk0.chunkIndex).toBe(0);
        expect(chunk1.chunkIndex).toBe(1);
        expect(chunk0.totalLen).toBe(begin.totalLen);
        expect(chunk1.totalLen).toBe(begin.totalLen);

        // payload = prefix || body || continuation; CHUNKs are plain slices
        // and may cross partitions — reassemble by index order, then split
        // by BEGIN's EXPLICIT lengths, never by sniffing escapes.
        const payload = Buffer.concat([Buffer.from(chunk0.data), Buffer.from(chunk1.data)]);
        expect(payload.length).toBe(begin.totalLen);
        const digest = createHash('sha256').update(payload).digest();
        bytesEq(digest, end.sha256, 'END.sha256 must equal SHA-256(payload)');

        const prefix = payload.subarray(0, begin.prefixLen);
        const body = payload.subarray(begin.prefixLen, begin.prefixLen + begin.bodyLen);
        const continuation = payload.subarray(begin.prefixLen + begin.bodyLen);
        expect(prefix.length).toBe(0);
        expect([...body]).toEqual([0x1b, 0x5b, 0x48, 0x41, 0x42]); // ESC[HAB
        expect([...continuation]).toEqual([0x1b, 0x5b, 0x30, 0x6d]); // ESC[0m
    });

    it('chunk boundaries may CROSS partitions (wire-spec §4)', () => {
        // The fixed vectors happen to split exactly at the body/continuation
        // boundary (5|4). Re-slice the same payload at [0,7) and [7,9) so
        // chunk 0 straddles the offset-5 partition line — schema-legal per
        // "CHUNK 只是这个连续字节串的分片，可跨上述分区" — and prove the
        // assembly is partition-agnostic: same payload, same digest, and
        // the explicit-length split is the ONLY correct way to read it.
        const begin = decodeSchema('BEGIN').begin;
        const end = decodeSchema('END').end;
        const ChunkV2 = globalThis.$root.omt.v3.SnapshotChunkV2;
        const FrameV2 = globalThis.$root.omt.v3.SnapshotFrameV2;

        const payload = Buffer.concat([
            Buffer.from(decodeSchema('CHUNK0').chunk.data),
            Buffer.from(decodeSchema('CHUNK1').chunk.data),
        ]);
        const slices = [payload.subarray(0, 7), payload.subarray(7, 9)];

        const frames = slices.map((data, i) => {
            const chunk = ChunkV2.create({
                chunkIndex: i,
                totalLen: begin.totalLen,
                data: new Uint8Array(data),
            });
            // Wrap in a frame so the schema path (not bare bytes) proves it.
            return FrameV2.encode({
                version: 2,
                phase: 2, // CHUNK
                identity: decodeSchema('CHUNK0').identity,
                chunk,
            }).finish();
        });

        const reassembled = Buffer.concat(
            frames.map(f => Buffer.from(FrameV2.decode(f).chunk.data))
        );
        expect(reassembled.equals(payload)).toBe(true);
        bytesEq(
            createHash('sha256').update(reassembled).digest(),
            end.sha256,
            'cross-partition slicing must not change the digest',
        );
        const continuation = reassembled.subarray(begin.prefixLen + begin.bodyLen);
        expect([...continuation]).toEqual([0x1b, 0x5b, 0x30, 0x6d]);
    });
});
