// omt agent — model/plugin execution in a worker inside an opaque-origin
// iframe. The frame has its own restrictive CSP: hashed bootstrap and data workers,
// no network, no same-origin storage or parent DOM. Globals are additionally
// neutralized in the worker, but browser isolation is the security boundary.
// SDK calls cross a MessagePort and always pass the parent permission engine.
// Assembled as an IIFE — window.__omtAgentSandbox.

// The worker-side bootstrap. Wires the SDK bridge, then
// runs payloads compiled into the initial worker script.
//
// A plugin worker holds ONE plugin — the files of that plugin, and no other
// plugin's (issue #16, review round 7): the table its calls are answered from
// is this worker's own and is kept where plugin code cannot replace it. There
// was one worker for every enabled plugin, with one shared table on `self`:
// any plugin could swap another's tools under it, and the host believed — from
// a file index the same worker reported — that it was calling the other one.
export const SANDBOX_WORKER_SRC = `
'use strict';
// --- egress neutralization (must be the first thing the worker does) -----
// Worker/SharedWorker too: a nested worker would be a fresh global that has
// NOT been neutralized. caches (CacheStorage) writes the origin's HTTP cache.
const __neutralized = ['fetch', 'WebSocket', 'importScripts', 'XMLHttpRequest', 'EventSource',
    'Worker', 'SharedWorker', 'caches'];
for (const __name of __neutralized) {
    try {
        Object.defineProperty(self, __name, {
            configurable: false,
            get() { throw new Error('sandbox: ' + __name + ' is not available inside the agent sandbox'); },
        });
    } catch (e) { /* already locked */ }
}
const __calls = new Map();
let __callSeq = 0;
// What this worker's plugin defined: written once, when its files were
// loaded, and read where a tool is called. Not a global — plugin code, which
// runs in this same worker, has nothing to assign to make a call be answered
// from a table of its choosing (issue #16, review round 7).
let __plugins = null;
const __createSdk = (runId) => ({
    call(tool, args) {
        return new Promise((resolve, reject) => {
            __callSeq += 1;
            const id = __callSeq;
            __calls.set(id, { resolve, reject });
            // Only an OMITTED argument becomes {} (issue #16, review round 3
            // ⑥): null, a string or a number is a bad call, which the
            // permission engine's argument check then refuses — turning it
            // into {} made it a valid no-argument call.
            self.postMessage({ type: 'call', id, runId, tool, args: args === undefined ? {} : args });
        });
    },
    sleep(ms) { return new Promise((r) => setTimeout(r, Math.min(Number(ms) || 0, 30000))); },
});
self.sdk = __createSdk(null);
self.onmessage = async (ev) => {
    const msg = ev.data || {};
    if (msg.type === 'call_result') {
        const waiter = __calls.get(msg.id);
        if (!waiter) return;
        __calls.delete(msg.id);
        if (msg.ok) waiter.resolve(msg.result);
        else waiter.reject(new Error(String(msg.error || 'tool call failed')));
        return;
    }
    if (msg.type === 'run') {
        try {
            const result = await self.__runBody(__createSdk(msg.runId), msg.input === undefined ? null : msg.input);
            self.postMessage({ type: 'done', runId: msg.runId, result: result === undefined ? null : result });
        } catch (e) {
            self.postMessage({ type: 'error', runId: msg.runId, message: String((e && e.message) || e) });
        }
        return;
    }
    if (msg.type === 'load_plugins') {
        try {
            // Which file defined what is kept apart (issue #16, review round
            // 5): the host registers a file's tools only under the name it was
            // enabled as, so it has to know that this file — and no other —
            // defined that name. A name two files both define belongs to
            // neither: nothing runs under it. (The files are one plugin's: the
            // table is a Map and has no inherited members, so a plugin may be
            // named "constructor" — issue #16, review round 7.)
            const defs = new Map();
            const bodies = Array.from(self.__pluginBodies || []);
            let current = -1;   // the file being evaluated; -1 once all are done
            self.definePlugin = (def) => {
                if (!def || typeof def !== 'object' || !def.name) throw new Error('definePlugin needs {name, ...}');
                if (current < 0) throw new Error('definePlugin called after its plugin file finished');
                const name = String(def.name);
                let rec = defs.get(name);
                if (!rec) defs.set(name, (rec = { files: [] }));
                if (rec.files.indexOf(current) < 0) rec.files.push(current);
                rec.def = def;   // within one file, the last definition of a name stands
            };
            for (const [index, body] of bodies.entries()) {
                current = index;
                await body();
            }
            current = -1;
            const table = Object.create(null);
            const plugins = [];
            for (const [name, rec] of defs) {
                if (rec.files.length > 1) continue;
                table[name] = rec.def;
                plugins.push({
                    name: rec.def.name,
                    source: rec.files[0],
                    prompt: rec.def.prompt || null,
                    tools: (rec.def.tools || []).map((t) => ({
                        name: t.name, description: t.description || '',
                        input_schema: t.input_schema || { type: 'object', properties: {} },
                    })),
                });
            }
            __plugins = Object.freeze(table);
            self.postMessage({ type: 'plugins_loaded', runId: msg.runId, plugins });
        } catch (e) {
            self.postMessage({ type: 'error', runId: msg.runId, message: 'plugin load: ' + String((e && e.message) || e) });
        }
        return;
    }
    if (msg.type === 'plugin_call') {
        try {
            const plugin = __plugins ? __plugins[String(msg.plugin)] : null;
            const tool = plugin && (plugin.tools || []).find((t) => t.name === msg.tool);
            if (!tool || typeof tool.run !== 'function') throw new Error('unknown plugin tool ' + msg.plugin + '/' + msg.tool);
            const result = await tool.run(msg.args || {}, __createSdk(msg.runId));
            self.postMessage({ type: 'done', runId: msg.runId, result: result === undefined ? null : result });
        } catch (e) {
            self.postMessage({ type: 'error', runId: msg.runId, message: String((e && e.message) || e) });
        }
        return;
    }
};
`;

// This trusted frame creates workers after receiving a private port.
// No model text is interpolated into the frame HTML or its bootstrap script.
export const SANDBOX_FRAME_CSP = "default-src 'none'; script-src 'none'; worker-src data:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; require-trusted-types-for 'script'; trusted-types dompurify omt-html omt-sandbox-srcdoc omt-sandbox-worker omt-blob-worker omt-debug-eval";
export const FRAME_BOOTSTRAP = `
'use strict';
window.addEventListener('message', function init(event) {
    if (event.source !== parent || !event.data || event.data.type !== 'agent-sandbox-init' || !event.ports[0]) return;
    window.removeEventListener('message', init);
    const port = event.ports[0];
    // This frame is a separate realm (and a separate document for Trusted
    // Types). It inherits require-trusted-types-for 'script' from the parent,
    // so the data: worker URL needs a policy created HERE. The policy name is
    // in the inherited trusted-types allow-list; nothing else in this frame
    // creates it. Only the data:text/javascript prefix this bootstrap builds
    // is accepted.
    let workerUrlPolicy = null;
    try {
        if (window.trustedTypes && typeof window.trustedTypes.createPolicy === 'function') {
            workerUrlPolicy = window.trustedTypes.createPolicy('omt-sandbox-worker', {
                createScriptURL(value) {
                    const text = String(value);
                    if (text.indexOf('data:text/javascript;charset=utf-8,') !== 0) {
                        throw new TypeError('omt-trusted: unissued sandbox worker URL');
                    }
                    return text;
                },
            });
        }
    } catch (e) { /* duplicate or unsupported: the call below then reports the blocked worker */ }
    const workers = new Map();
    // One worker per enabled plugin, by the handle the host loaded it under
    // (the panel: the plugin's grant id). A plugin call names the handle, and
    // reaches that plugin's code — in that worker — and no other's (issue
    // #16, review round 7). There was one worker for every plugin.
    const pluginWorkers = new Map();
    const newline = String.fromCharCode(10);
    // Ends a worker: what it still owed is answered as failed, no handle
    // names it any more.
    const retire = (worker, message) => {
        for (const [runId, owner] of workers) {
            if (owner !== worker) continue;
            port.postMessage({ type: 'error', runId, message });
            workers.delete(runId);
        }
        worker.terminate();
        for (const [handle, owner] of pluginWorkers) {
            if (owner === worker) pluginWorkers.delete(handle);
        }
    };
    port.onmessage = (ev) => {
        const msg = ev.data || {};
        if (msg.type === 'call_result') {
            const worker = workers.get(msg.runId);
            if (worker) worker.postMessage(msg);
            return;
        }
        const handle = typeof msg.handle === 'string' ? msg.handle : '';
        try {
            let worker;
            if (msg.type === 'plugin_call') {
                worker = pluginWorkers.get(handle);
                if (!worker) throw new Error('No plugins loaded');
            } else {
                // Compile code as the initial worker script. Android WebView
                // cannot load blob:null workers or modules in an opaque origin.
                let source = event.data.source;
                if (msg.type === 'run') {
                    source += newline + 'self.__runBody = async (sdk, input) => {' + String(msg.code) + newline + '};';
                } else if (msg.type === 'load_plugins') {
                    source += newline + 'self.__pluginBodies = [' + (msg.sources || []).map(
                        (body) => 'async () => {' + String(body) + newline + '}',
                    ).join(',') + '];';
                } else return;
                if (msg.type === 'load_plugins' && !handle) throw new Error('plugin load needs a handle');
                // Trusted Types: the data: URL is issued by this frame's
                // omt-sandbox-worker policy (created above). Older engines
                // without Trusted Types keep the plain data: URL.
                const workerUrl = 'data:text/javascript;charset=utf-8,' + encodeURIComponent(source);
                worker = new Worker(workerUrlPolicy ? workerUrlPolicy.createScriptURL(workerUrl) : workerUrl);
                if (msg.type === 'load_plugins') {
                    // Loaded again under the same handle: the plugin's earlier worker — and what it still owed — ends.
                    if (pluginWorkers.has(handle)) retire(pluginWorkers.get(handle), 'plugin reloaded');
                    pluginWorkers.set(handle, worker);
                }
                worker.onmessage = (reply) => {
                    const result = reply.data || {};
                    if (workers.get(result.runId) !== worker) return;
                    port.postMessage(result);
                    if (result.type === 'done' || result.type === 'error' || result.type === 'plugins_loaded') {
                        workers.delete(result.runId);
                        // A plugin's worker stays for its calls; anything else ends with its run.
                        if (msg.type !== 'load_plugins' || pluginWorkers.get(handle) !== worker) worker.terminate();
                    }
                };
                worker.onerror = (error) => retire(worker, error.message || 'Sandbox worker could not start');
            }
            workers.set(msg.runId, worker);
            worker.postMessage(msg);
        } catch (error) {
            port.postMessage({type: 'error', runId: msg.runId, message: String(error.message || error)});
        }
    };
    port.start();
});
parent.postMessage({type: 'agent-sandbox-ready'}, '*');
`;

// The name a plugin was loaded under, as the frame needs it: a non-empty
// string. Nothing is loaded or called without one.
function pluginHandle(handle) {
    if (typeof handle !== 'string' || !handle) {
        throw new Error('the plugin needs a handle: the name it was loaded under');
    }
    return handle;
}

// Parent-side driver. One instance owns one isolated frame; `onCall(tool, args)` is
// where the parent enforces PERMISSIONS (the sandbox is not a bypass — every
// sdk.call crosses the same permission chain as a direct tool call).
export class Sandbox {
    constructor({ onCall, timeoutMs = 60000 }) {
        this.onCall = onCall;
        this.timeoutMs = timeoutMs;
        this.worker = null;
        this.pending = new Map(); // runId -> {resolve, reject, timer}
        this.runSeq = 0;
        this.generation = 0;
    }

    async _ensureWorker() {
        if (this.worker) return this.worker;
        if (this._starting) return this._starting;
        const generation = this.generation;
        this._starting = (async () => {
        const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(FRAME_BOOTSTRAP));
        if (generation !== this.generation) throw new Error('sandbox terminated');
        const hash = btoa(String.fromCharCode(...new Uint8Array(digest)));
        return await new Promise((resolve, reject) => {
            const frame = document.createElement('iframe');
            frame.hidden = true;
            frame.setAttribute('aria-hidden', 'true');
            frame.setAttribute('sandbox', 'allow-scripts');
            const channel = new MessageChannel();
            let ready = false;
            const cleanup = () => {
                clearTimeout(timer);
                window.removeEventListener('message', onReady);
            };
            const fail = (message) => {
                if (ready) return;
                cleanup(); frame.remove(); channel.port1.close(); channel.port2.close();
                reject(new Error(message));
            };
            const onReady = (ev) => {
                if (ev.source !== frame.contentWindow || !ev.data || ev.data.type !== 'agent-sandbox-ready') return;
                ready = true;
                cleanup();
                const bridge = {
                    postMessage: (msg) => channel.port1.postMessage(msg),
                    terminate: () => { channel.port1.close(); frame.remove(); },
                };
                channel.port1.onmessage = (event) => {
                    if (this.worker !== bridge) return;
                    if (event.data && event.data.type === 'bridge_error') { this._failAll(event.data.message); this.terminate(); return; }
                    this._onMessage(event.data || {}, bridge);
                };
                channel.port1.start();
                this.worker = bridge;
                this._cancelStart = null;
                frame.contentWindow.postMessage({ type: 'agent-sandbox-init', source: SANDBOX_WORKER_SRC }, '*', [channel.port2]);
                resolve(bridge);
            };
            const timer = setTimeout(() => fail('Sandbox isolation is unavailable on this host'), 10000);
            this._cancelStart = () => fail('sandbox terminated');
            window.addEventListener('message', onReady);
            const framePolicy = SANDBOX_FRAME_CSP.replace("script-src 'none'", "script-src 'sha256-" + hash + "'");
            // Trusted Types: srcdoc has its own policy name (the frame is a
            // fixed, non-interpolated bootstrap; nothing here is user data).
            frame.srcdoc = (globalThis.__omtTrustedSandboxSrcdoc || ((v) => v))(
                '<meta http-equiv="Content-Security-Policy" content="' + framePolicy + '">'
                + '<scr' + 'ipt>' + FRAME_BOOTSTRAP + '</scr' + 'ipt>');
            document.body.appendChild(frame);
        });
        })();
        try { return await this._starting; }
        finally { this._starting = null; this._cancelStart = null; }
    }

    _onMessage(msg, source = this.worker) {
        if (!source || source !== this.worker) return;
        if (msg.type === 'call') {
            // A finished/terminated run cannot schedule more tool work, and
            // a frame that names no call of a live run has nothing to answer.
            if (!this.pending.has(msg.runId) || !Number.isSafeInteger(msg.id)) return;
            const reply = (payload) => {
                if (this.worker === source && this.pending.has(msg.runId)) source.postMessage(Object.assign({ type: 'call_result', id: msg.id, runId: msg.runId }, payload));
            };
            // A malformed call (issue #16, round 4 ⑦) is answered at once as
            // a failed call. Dropped, the plugin's promise waited for the
            // run's timeout — which ends the worker, and with it every plugin
            // in it — instead of letting the plugin catch the error.
            if (typeof msg.tool !== 'string' || !/^[a-z][a-z0-9_]*$/.test(msg.tool)
                || !msg.args || typeof msg.args !== 'object' || Array.isArray(msg.args)) {
                reply({ ok: false, error: 'invalid sdk.call: the tool must be a tool name and the arguments an object' });
                return;
            }
            Promise.resolve()
                .then(() => {
                    if (this.worker !== source || !this.pending.has(msg.runId)) throw new Error('sandbox run ended');
                    return this.onCall(msg.tool, msg.args);
                })
                .then((result) => reply({ ok: true, result }))
                .catch((e) => reply({ ok: false, error: String((e && e.message) || e) }));
            return;
        }
        const waiter = msg.runId !== undefined && this.pending.get(msg.runId);
        if (!waiter) return;
        this.pending.delete(msg.runId);
        clearTimeout(waiter.timer);
        if (msg.type === 'done' || msg.type === 'plugins_loaded') waiter.resolve(msg);
        else waiter.reject(new Error(String(msg.message || 'sandbox run failed')));
    }

    async _post(payload, timeoutMs) {
        const generation = this.generation;
        const worker = await this._ensureWorker();
        if (generation !== this.generation || worker !== this.worker) throw new Error('sandbox terminated');
        this.runSeq += 1;
        const runId = this.runSeq;
        return new Promise((resolve, reject) => {
            const timer = setTimeout(() => {
                this.pending.delete(runId);
                this.terminate(); // a stuck run poisons the worker — restart clean
                reject(new Error('sandbox run timeout'));
            }, Math.min(timeoutMs || this.timeoutMs, 300000));
            this.pending.set(runId, { resolve, reject, timer });
            worker.postMessage(Object.assign({ runId }, payload));
        });
    }

    // Execute an async-function-body snippet with {sdk, input}.
    async run(code, input, timeoutMs) {
        const msg = await this._post({ type: 'run', code, input }, timeoutMs);
        return msg.result;
    }

    // Load one plugin — the files of that one plugin (definePlugin
    // convention) — into a worker of its own, under `handle`, and return what
    // it defined (names, prompts, tool tables). `handle` is the host's name
    // for the plugin (the panel: its grant id); every call to the plugin
    // names it too, and reaches that plugin's worker and no other's (issue
    // #16, review round 7).
    async loadPlugins(sources, timeoutMs, handle) {
        const msg = await this._post({ type: 'load_plugins', sources, handle: pluginHandle(handle) }, timeoutMs);
        return msg.plugins || [];
    }

    // Invoke a plugin tool in the worker the plugin was loaded under `handle`.
    async callPlugin(pluginName, toolName, args, timeoutMs, handle) {
        const msg = await this._post({ type: 'plugin_call', plugin: pluginName, tool: toolName, args,
            handle: pluginHandle(handle) }, timeoutMs);
        return msg.result;
    }

    _failAll(message) {
        for (const [, w] of this.pending) {
            clearTimeout(w.timer);
            w.reject(new Error(message));
        }
        this.pending.clear();
    }

    // The frame this sandbox is on, and whether the frame `frame` — read
    // before some work — has ended since (issue #16, review round 9). A run
    // or a load that runs out of time ends the whole frame (_post): every
    // worker of it, with whatever the other loads had loaded into them by
    // then. What was loaded in a frame that ended answers for nothing.
    frame() { return this.generation; }

    ended(frame) { return this.generation !== frame; }

    terminate() {
        this.generation += 1;
        if (this._cancelStart) this._cancelStart();
        if (this.worker) {
            try { this.worker.terminate(); } catch (e) { /* ignore */ }
            this.worker = null;
        }
        this._failAll('sandbox terminated');
    }
}

// Feature probe for the isolated frame/worker bridge. Called lazily by
// the js_run tool — a platform that forbids it reports a clean error instead
// of wedging the run.
export function sandboxSupported() {
    try {
        if (typeof document === 'undefined' || typeof MessageChannel !== 'function'
            || typeof Worker !== 'function' || typeof Blob !== 'function'
            || typeof URL === 'undefined' || typeof URL.createObjectURL !== 'function') {
            return false;
        }
        return true;
    } catch (e) {
        return false;
    }
}
