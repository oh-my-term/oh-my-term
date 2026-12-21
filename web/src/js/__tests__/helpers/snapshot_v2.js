import { afterAll, onTestFinished, vi } from 'vitest';
import { SnapshotV2Client } from '../../snapshot_v2_client.js';
import { readSource } from './source.js';

export const VIEWER = new Uint8Array(32).fill(0x11);
export const SOURCE = new Uint8Array(32).fill(0x33);
export const HOLDER_GEN = new Uint8Array(16).fill(0x44);
export const CONN_GEN = new Uint8Array(16).fill(0x22);
export const SNAP_ID = () => new Uint8Array(16).fill(0x66);
export const sha256Of = async (bytes) =>
    new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));

export function loadProto() {
    vi.stubGlobal('window', globalThis);
    vi.stubGlobal('protobuf', undefined);
    new Function(readSource('js/proto_gen.js'))();
    vi.stubGlobal('$root', globalThis.protobuf.roots.default);
    afterAll(() => vi.unstubAllGlobals());
    return globalThis.$root.omt.v3;
}

export function snapshotHarness(sid) {
    const P = loadProto();
    function ident(reqId, snapshotId = SNAP_ID()) {
        return P.SnapshotIdentityV2.create({
            sid, viewerId: VIEWER, viewerConnGen: CONN_GEN,
            sourceId: SOURCE, holderGen: HOLDER_GEN, reqId, snapshotId,
        });
    }

    // Feed the wire scanner the same raw bytes as proto.js, alongside the decoded frame.
    function frameOf(phase, member, value, reqId) {
        const frame = P.SnapshotFrameV2.create({
            version: 2, phase, identity: ident(reqId), [member]: value,
        });
        const raw = P.SnapshotFrameV2.encode(frame).finish();
        return { _snapshotV2: P.SnapshotFrameV2.decode(raw), _snapshotV2Raw: raw };
    }

    function beginFrame(reqId, over = {}) {
        return frameOf(1, 'begin', P.SnapshotBeginV2.create({
            kind: 1, cols: 8, rows: 4,
            totalLen: 5, prefixLen: 0, bodyLen: 5, continuationLen: 0, chunkCount: 1,
            // A holder can claim known defaults only with all-default modes.
            defaultsKnown: { value: true },
            modes: P.SnapshotModesV2.create({ activeBuffer: 1 }),
            safeBoundary: true, trackerTrusted: true, modesRestorable: true,
            partialReason: ['not-full-kind'],
            ...over,
        }), reqId);
    }
    const chunkFrame = (reqId, index, data, totalLen) =>
        frameOf(2, 'chunk', P.SnapshotChunkV2.create({ chunkIndex: index, totalLen, data }), reqId);
    const endFrame = (reqId, totalLen, chunkCount, sha256) =>
        frameOf(3, 'end', P.SnapshotEndV2.create({ totalLen, chunkCount, sha256 }), reqId);
    const abortFrame = (reqId, reason) =>
        frameOf(4, 'abort', P.SnapshotAbortV2.create({ reason }), reqId);

    function makeHarness({ sessionId = sid, wireSessionId, Client = SnapshotV2Client, terminal } = {}) {
        const writes = [];
        const term = terminal || {
            cols: 80, rows: 24, clear: vi.fn(), reset: vi.fn(), resize: vi.fn(),
            write(bytes, cb) {
                writes.push(new Uint8Array(bytes));
                cb?.();
            },
        };
        const entry = {
            term,
            snapshotReplay: { dispose: vi.fn(), phase: 'live' },
            appendLiveOutput: vi.fn(),
        };
        let captured = null;
        const applied = vi.fn();
        const partialShown = vi.fn();
        const records = [];
        const unanswered = [];
        const client = new Client(sessionId, {
            wireSessionId,
            getEntry: () => entry,
            viewerId: () => VIEWER,
            sourceId: () => SOURCE,
            connGen: () => CONN_GEN,
            sendRequest: (maxBytes, viewerId, connGen, reqId) => {
                captured = new Uint8Array(reqId);
                return true;
            },
            onApplied: applied,
            onPartialShown: partialShown,
            onV2Unanswered: (why) => { unanswered.push(why); },
            appendLive: (chunk) => entry.appendLiveOutput(chunk),
            record: (event, extra) => records.push({ event, extra }),
        });
        onTestFinished(() => client.dispose());
        const lastWrite = () => writes.at(-1) || new Uint8Array(0);
        return {
            client, entry, term, writes, applied, partialShown, records, lastWrite,
            reqId: () => captured,
            unanswered,
            lastWriteText: () => new TextDecoder().decode(lastWrite()),
        };
    }

    return { P, ident, beginFrame, chunkFrame, endFrame, abortFrame, makeHarness };
}
