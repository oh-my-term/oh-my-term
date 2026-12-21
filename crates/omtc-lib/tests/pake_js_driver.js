#!/usr/bin/env node
// gitea#25 wasm↔native interop driver — the BROWSER half of the pair.
//
// Loaded by tests/pake_js_interop.rs against the integrated view's REAL
// artifacts: the vendored wasm client (web/src/js/vendor/omt-pake.js) and
// the REAL e2e.js context/digest helpers — a mock does not count, this is
// the proof the two suite mirrors did not drift.
//
// Line protocol on stdio:
//   stdout: "KE1 <hex>" immediately, then "CTX <hex>" and "KE3 <hex>"
//           after a "KE2 <hex>" line arrives on stdin (stdin is then EOF).
//   Any failure prints "ERR <message>" on stdout and exits 1 (the wrong-
//   password case fails HERE, at client-side KE2 verification — exactly
//   the browser UX path).
'use strict';
const fs = require('fs');
const { BrowserWorker } = require('../../../web/src/js/__tests__/helpers/node-browser-worker.cjs');
const workerStats = { started: 0, messages: 0 };
globalThis.Worker = class extends BrowserWorker {
    constructor(url) { super(url); workerStats.started++; }
    postMessage(data) { workerStats.messages++; return super.postMessage(data); }
};

const [
    , ,
    vendorPath, e2ePath, password, sid,
    ecdhHex, userPkHex, devicePkHex, rkArg, tsArg,
] = process.argv;
const registerKey = rkArg === '1';
const issuedAtSecs = Number(tsArg);

function hexToBytes(h) {
    const out = new Uint8Array(h.length / 2);
    for (let i = 0; i < out.length; i++) out[i] = parseInt(h.substr(i * 2, 2), 16);
    return out;
}
function bytesToHex(b) {
    return Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
}

// Minimal stubs for constructing the real E2EApp outside a browser — the
// class only needs document/window to exist at construction time; the PAKE
// helpers themselves are pure.
globalThis.document = {
    // currentScript MUST be null, not undefined: the wasm-bindgen glue's
    // default-load detection guards on `!== null` and would deref .src.
    currentScript: null,
    getElementById: () => ({ textContent: fs.readFileSync(vendorPath, 'utf8') }),
    createElement: () => ({
        set textContent(_v) {},
        get innerHTML() { return ''; },
    }),
};
globalThis.window = globalThis;

// The production wrapper loads the pinned module inside a worker.
const app = new Function(`
    class E2EApp {
        escHtml(s) {
            if (s == null) return '';
            const d = document.createElement('div');
            d.textContent = String(s);
            return d.innerHTML;
        }
        ${fs.readFileSync(e2ePath, 'utf8')}
    }
    return new E2EApp();
`)();

async function main() {
    // The PRODUCTION browser wrappers (codex P2-3): start/finish go through
    // the real e2e.js methods, so the flat-blob handling and the wasm call
    // shape are the ones users run — not a hand-rolled copy.
    const pakeStart = await app._pakeClientStart(password);
    process.stdout.write(`KE1 ${bytesToHex(pakeStart.ke1)}\n`);

    // The KE2 arrives on stdin; read to EOF (the test closes stdin after).
    const stdin = fs.readFileSync(0, 'utf8');
    const ke2Line = stdin.split('\n').find((l) => l.startsWith('KE2 '));
    if (!ke2Line) throw new Error('no KE2 on stdin');
    const ke2 = hexToBytes(ke2Line.slice(4).trim());

    const ecdhPub = hexToBytes(ecdhHex);
    const userPk = hexToBytes(userPkHex);
    const devicePk = hexToBytes(devicePkHex);

    // Context for the byte-equality report against Rust build_context —
    // built by the REAL e2e.js mirrors (the same helpers _pakeClientFinish
    // calls internally).
    const digest = await app._pakeTransportDigest(ecdhPub, sid);
    const ctx = app._pakeContext(devicePk, digest, sid, userPk, registerKey, issuedAtSecs);

    // _pakeClientFinish consumes the stashed pending.pake shape (exactly
    // what _e2eStartAuth builds after a start) and internally rebuilds the
    // same digest/context.
    const pake = {
        state: 'ready',
        stateBlob: pakeStart.stateBlob,
        password: pakeStart.password,
        registerKey,
        issuedAtSecs,
        userPkBytes: userPk,
    };
    const ke3 = new Uint8Array(await app._pakeClientFinish(pake, ke2, devicePk, sid, ecdhPub));
    // Deterministic worker-path proof: the OPAQUE work must have run in a
    // real worker (start + finish each post), not via the old main-thread
    // eval fallback. Tick counting cannot distinguish a short worker run
    // from a main-thread computation.
    if (workerStats.started < 1 || workerStats.messages < 2) {
        throw new Error(`PAKE did not run through the worker (started=${workerStats.started}, messages=${workerStats.messages})`);
    }
    process.stdout.write(`CTX ${bytesToHex(ctx)}\n`);
    process.stdout.write(`KE3 ${bytesToHex(ke3)}\n`);
}

main().catch((e) => {
    process.stdout.write(`ERR ${e && e.message ? e.message : String(e)}\n`);
    process.exit(1);
});
