// Android WebViews may bypass the system VPN. Keep socket ownership in the shell.
class TauriWebSocket {
    constructor(url, protocols, proxy, profileId, accountEndpointId, accountToken, opts = null) {
        this.url = url;
        this.readyState = 0;
        this.binaryType = 'blob';
        this.bufferedAmount = 0;
        this.onopen = this.onmessage = this.onclose = this.onerror = null;
        this.transportPath = null;
        this._id = 'ws-' + Math.random().toString(36).slice(2) + '-' + Date.now().toString(36);
        this._invoke = omtResolveTauriInvoke(window);
        this._listeners = { open: [], message: [], close: [], error: [], quota: [], path: [] };
        if (opts?.sharedMux) {
            this._listeners.catalog = [];
            this.claimSession = sid => this._invoke('ws_proxy_claim', { id: this._id, sid });
        }
        this._unlisteners = [];
        this._watchdogTimer = null;
        this._sendChain = null;
        this._native = 'idle';

        const req = { id: this._id, url, headers: {}, protocols: TauriWebSocket._normalizeProtocols(protocols) };
        if (profileId) req.profileId = profileId;
        if (accountEndpointId) req.accountEndpointId = accountEndpointId;
        if (accountEndpointId && accountToken) req.accountToken = accountToken;
        if (proxy) req.proxy = proxy;
        if (typeof opts?.p2pEnabled === 'boolean') req.p2pEnabled = opts.p2pEnabled;
        const isDerp = /^ws:\/\/(?:tailscale-)?derp\.omt\.invalid\//.test(url);
        const ms = Number(opts?.connectTimeoutMs);
        this._watch('connect', ms > 0 ? ms : isDerp
            ? TauriWebSocket.NETWORK_CONNECT_WATCHDOG_MS : TauriWebSocket.CONNECT_WATCHDOG_MS);
        this._init(req);
    }

    async _init(req) {
        const listen = omtResolveTauriListen(window);
        const subscribe = async (type, handle) => {
            const unlisten = await listen('ws-proxy:' + this._id + ':' + type, (ev) => {
                if (this.readyState !== 3) handle(ev?.payload || {});
            });
            if (this.readyState === 3) this._unlisten(unlisten);
            else this._unlisteners.push(unlisten);
        };
        try {
            await Promise.all([
                subscribe('open', () => {
                    if (this.readyState !== 0) return;
                    this._native = 'accepted';
                    this._clearWatchdog();
                    this.readyState = 1;
                    this._emit('open', { type: 'open', target: this });
                }),
                ...(this.claimSession ? [subscribe('catalog', () => this._emit('catalog', {}))] : []),
                subscribe('message', (p) => this._message(p)),
                subscribe('close', (p) => this._finish(p.code || 1006, p.reason || '')),
                subscribe('error', (p) => this._emit('error', { type: 'error', message: p.error || 'error', target: this })),
                subscribe('path', ({ path }) => {
                    if (typeof path !== 'string' || !path) return;
                    this.transportPath = path;
                    this._emit('path', { type: 'path', path, target: this });
                }),
            ]);
            if (this.readyState !== 0) return;
            this._native = 'opening';
            await this._invoke('ws_proxy_open', this.claimSession ? { req, sharedMux: true } : { req });
            this._native = 'accepted';
            // A close sent during account lookup can precede registration in Rust.
            if (this._retryClose) this._closeNative(this._retryClose);
        } catch (e) {
            this._native = 'idle';
            if (this.readyState === 3) return;
            if (this.readyState === 2 && this._retryClose) {
                return this._finish(this._retryClose.code, this._retryClose.reason);
            }
            if (String(e).includes(TauriWebSocket.QUOTA_REJECT_PREFIX)) {
                this._failConnect(TauriWebSocket.QUOTA_REJECTED_REASON, TauriWebSocket.QUOTA_REJECTED_CLOSE_CODE);
            } else {
                this._failConnect(String(e));
            }
        }
    }

    _message({ binary, dataB64 }) {
        if (this.readyState !== 1) return;
        try {
            const bytes = TauriWebSocket._b64decode(dataB64 || '');
            const data = binary
                ? (this.binaryType === 'arraybuffer' ? bytes.buffer : new Blob([bytes]))
                : new TextDecoder().decode(bytes);
            this._emit('message', { type: 'message', data, target: this });
        } catch (e) { console.error('TauriWebSocket onmessage:', e); }
    }

    _watch(action, ms) {
        this._clearWatchdog();
        const state = this.readyState;
        this._watchdogTimer = setTimeout(() => {
            if (this.readyState === state) this._failConnect('ws_proxy ' + action + ' watchdog after ' + ms + 'ms');
        }, ms);
    }

    _clearWatchdog() {
        clearTimeout(this._watchdogTimer);
        this._watchdogTimer = null;
    }

    async _unlisten(unlisten) {
        try { await unlisten(); } catch (_) {}
    }

    _finish(code, reason, failed = false) {
        if (this.readyState === 3) return;
        this.readyState = 3;
        this.bufferedAmount = 0;
        this._finishPendingSend?.();
        this._clearWatchdog();
        for (const unlisten of this._unlisteners.splice(0)) this._unlisten(unlisten);
        if (failed) this._emit('error', { type: 'error', message: reason, target: this });
        this._emit('close', { type: 'close', code, reason, wasClean: code === 1000, target: this });
    }

    _failConnect(message, code = 1006) {
        if (this.readyState === 3) return;
        if (this._native !== 'idle') this._closeNative({ id: this._id, code: 1000, reason: 'shim terminated' });
        this._finish(code, message, true);
    }

    _enqueue(action, size = 0, onError = () => {}) {
        this.bufferedAmount += size;
        const task = (this._sendChain || Promise.resolve())
            .then(() => {
                if (this.readyState === 3) return;
                return new Promise((resolve, reject) => {
                    this._finishPendingSend = resolve;
                    Promise.resolve(action()).then(resolve, reject);
                });
            })
            .catch(onError)
            .finally(() => {
                this._finishPendingSend = null;
                if (this.readyState !== 3) this.bufferedAmount -= size;
                if (this._sendChain === task) this._sendChain = null;
            });
        this._sendChain = task;
        return task;
    }

    send(data, muxSid = null) {
        if (this.readyState !== 1) {
            throw new DOMException('TauriWebSocket.send: not open', 'InvalidStateError');
        }
        const send = (dataB64, binary) => this._invoke('ws_proxy_send', { req: { id: this._id, dataB64, binary } });
        const failed = (e) => this._emitSendError(e, muxSid);
        if (typeof Blob !== 'undefined' && data instanceof Blob) {
            this._enqueue(async () => {
                const bytes = new Uint8Array(await data.arrayBuffer());
                if (this.readyState !== 3) await send(TauriWebSocket._b64encode(bytes), true);
            }, data.size, failed);
            return;
        }

        const binary = typeof data !== 'string';
        let bytes;
        if (!binary) bytes = new TextEncoder().encode(data);
        else if (data instanceof ArrayBuffer) bytes = new Uint8Array(data);
        else if (ArrayBuffer.isView(data)) bytes = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
        else throw new TypeError('TauriWebSocket.send: unsupported data type');
        // Snapshot mutable views now, before waiting on any earlier IPC or Blob read.
        const b64 = TauriWebSocket._b64encode(bytes);
        this._enqueue(() => send(b64, binary), bytes.byteLength, failed);
    }

    _emitSendError(e, muxSid = null) {
        if (this.readyState === 3) return;
        if (String(e).includes(TauriWebSocket.QUOTA_REJECT_PREFIX)) {
            if (muxSid) {
                // On a multiplexed device socket, scope the 4400 quota
                // rejection to the offending terminal channel instead of
                // tearing down the catalog and other live sessions.
                this._emit('quota', {
                    type: 'quota',
                    sid: muxSid,
                    code: TauriWebSocket.QUOTA_REJECTED_CLOSE_CODE,
                    reason: TauriWebSocket.QUOTA_REJECTED_REASON,
                    target: this,
                });
                return;
            }
            this._failConnect(TauriWebSocket.QUOTA_REJECTED_REASON, TauriWebSocket.QUOTA_REJECTED_CLOSE_CODE);
            return;
        }
        console.error('ws_proxy_send:', e);
        this._emit('error', { type: 'error', message: String(e), target: this });
    }

    // EventTarget subset. Same (type, listener) pair registers once, per
    // EventTarget semantics.
    addEventListener(type, listener) {
        if (typeof listener !== 'function') return;
        const list = this._listeners[type];
        if (!list || list.includes(listener)) return;
        list.push(listener);
    }

    removeEventListener(type, listener) {
        const list = this._listeners[type];
        if (!list) return;
        const index = list.indexOf(listener);
        if (index !== -1) list.splice(index, 1);
    }

    // Dispatch one event to the onXxx property and every registered
    // listener. A throwing handler is logged and must not starve the rest.
    _emit(type, event) {
        const handler = this['on' + type];
        if (typeof handler === 'function') {
            try { handler(event); } catch (e) { console.error('TauriWebSocket ' + type + ' handler:', e); }
        }
        for (const listener of (this._listeners[type] || []).slice()) {
            try { listener(event); } catch (e) { console.error('TauriWebSocket ' + type + ' listener:', e); }
        }
    }

    detachSession(sid) {
        if (this.claimSession || !sid || this.readyState >= 2) return Promise.resolve();
        return this._enqueue(() => this._invoke('ws_proxy_detach_session', { req: { id: this._id, sid } }));
    }

    async _closeNative(req) {
        this._retryClose = this._native === 'opening' ? req : null;
        try { await this._invoke('ws_proxy_close', { req }); }
        catch (e) { console.error('ws_proxy_close:', e); }
    }

    close(code = 1000, reason = '') {
        if (this.readyState >= 2) return;
        this.readyState = 2;
        if (this._native === 'idle') {
            queueMicrotask(() => this._finish(code, reason));
            return;
        }
        this._watch('close', TauriWebSocket.CLOSE_WATCHDOG_MS);
        const close = () => this._closeNative({ id: this._id, code, reason });
        if (this._sendChain) this._enqueue(close);
        else close();
    }

    // Chunked base64 helpers — avoid "Maximum call stack size exceeded" for
    // large buffers when using String.fromCharCode.apply on whole arrays.
    static _b64encode(bytes) {
        if (bytes.toBase64) return bytes.toBase64();
        let s = '';
        const CHUNK = 0x8000;
        for (let i = 0; i < bytes.length; i += CHUNK) {
            s += String.fromCharCode.apply(null, bytes.subarray(i, i + CHUNK));
        }
        return btoa(s);
    }

    static _b64decode(b64) {
        if (Uint8Array.fromBase64) return Uint8Array.fromBase64(b64);
        const s = atob(b64);
        const out = new Uint8Array(s.length);
        for (let i = 0; i < s.length; i++) out[i] = s.charCodeAt(i);
        return out;
    }

    static _normalizeProtocols(protocols) {
        if (protocols == null) return [];
        if (typeof protocols === 'string') return [protocols];
        if (Array.isArray(protocols)) return protocols.slice();
        throw new TypeError('TauriWebSocket: unsupported protocols type');
    }
}
TauriWebSocket.CONNECTING = 0;
TauriWebSocket.OPEN = 1;
TauriWebSocket.CLOSING = 2;
TauriWebSocket.CLOSED = 3;
TauriWebSocket.CONNECT_WATCHDOG_MS = 20000;
TauriWebSocket.NETWORK_CONNECT_WATCHDOG_MS = 32000;
TauriWebSocket.CLOSE_WATCHDOG_MS = 20000;
TauriWebSocket.QUOTA_REJECT_PREFIX = 'omt-quota:';
TauriWebSocket.QUOTA_REJECTED_CLOSE_CODE = 4400;
TauriWebSocket.QUOTA_REJECTED_REASON = 'terminal-stream-quota';

function omtShouldUseTauriWebSocket(win) {
    if (win?.__OMT_SHELL__?.profile?.direct && win.__OMT_SHELL__.ws_proxy_available === true) {
        return true;
    }
    const shellPlatform = win && win.__OMT_SHELL__ && typeof win.__OMT_SHELL__.platform === 'string'
        ? win.__OMT_SHELL__.platform.toLowerCase()
        : '';
    if (shellPlatform) return shellPlatform === 'android';
    const ua = (win && win.navigator && typeof win.navigator.userAgent === 'string')
        ? win.navigator.userAgent
        : '';
    return /\bAndroid\b/i.test(ua);
}

function omtResolveTauriInvoke(win) {
    if (win && typeof win.__OMT_SHELL_INVOKE__ === 'function') {
        return win.__OMT_SHELL_INVOKE__;
    }
    const t = win && win.__TAURI__;
    if (t && t.core && typeof t.core.invoke === 'function') {
        return t.core.invoke.bind(t.core);
    }
    return null;
}

// Issue #18: Tauri delivers an event to every listener whose target is
// `Any`, and plain `listen()` registers `Any`. Worse, even a targeted
// listener list does not stop Tauri from evaluating the emit script — with
// the payload — inside every WebView that registered the same event name.
// Sensitive app events therefore travel through `__omtDispatchNativeEvent`:
// the native side evals that function in the ONE target WebView only. The
// Tauri listener is kept as a transport fallback for shells (Android) that
// still emit through the event plugin.
window.__omtEventTarget = function () {
    try {
        const internals = window.__TAURI_INTERNALS__;
        const label = internals && internals.metadata
            && internals.metadata.currentWindow
            && internals.metadata.currentWindow.label;
        if (label) return { kind: 'WebviewWindow', label };
    } catch (_) { /* fall through */ }
    return { kind: 'Any' };
};

// Event name -> [handler]. Populated only by `__omtListenEvent`, so a page
// receives exactly the events the native side evaluated in ITS context.
if (!window.__omtNativeEventHandlers) {
    Object.defineProperty(window, '__omtNativeEventHandlers', {
        value: Object.create(null),
        configurable: true,
    });
}

window.__omtDispatchNativeEvent = function (eventName, payload) {
    if (typeof eventName !== 'string') return;
    const handlers = window.__omtNativeEventHandlers[eventName];
    if (!handlers || handlers.length === 0) return;
    const event = { event: eventName, id: 0, payload: payload };
    handlers.slice().forEach(function (handler) {
        try {
            handler(event);
        } catch (e) {
            console.error('omt native event handler failed:', eventName, e);
        }
    });
};

window.__omtListenEvent = function (eventName, handler) {
    if (typeof eventName !== 'string' || typeof handler !== 'function') {
        return function () {};
    }
    const map = window.__omtNativeEventHandlers;
    const handlers = map[eventName] || (map[eventName] = []);
    handlers.push(handler);
    // A registration can be unlistened exactly once: calling the old handle
    // again must not remove a NEW registration of the same function.
    let active = true;
    return function () {
        if (!active) return;
        active = false;
        const index = handlers.indexOf(handler);
        if (index >= 0) handlers.splice(index, 1);
        // A stale unlisten must not remove a later subscription's array.
        if (handlers.length === 0 && map[eventName] === handlers) {
            delete map[eventName];
        }
    };
};

function omtResolveTauriListen(win) {
    const t = win && win.__TAURI__;
    const tauriListen = t && t.event && typeof t.event.listen === 'function'
        ? t.event.listen.bind(t.event)
        : null;
    const nativeListen = win && typeof win.__omtListenEvent === 'function'
        ? win.__omtListenEvent
        : null;
    if (!tauriListen && !nativeListen) return null;
    const shell = win && win.__OMT_SHELL__;
    // Only a shell that advertises directed delivery (and therefore has the
    // init-script bridge for old pages) may use the local handler. An OLDER
    // desktop shell also reports desktop_shell:true but emits through Tauri,
    // so keying on desktop_shell would silently drop every callback there.
    const directedEvents = !!(shell && shell.directed_events === true);
    // Desktop: native delivers sensitive events by evaluating the dispatcher
    // in this window only, so register the local handler only. Registering a
    // Tauri listener as well would either double-deliver (if a Tauri emit
    // existed) or create the cross-window payload-injection surface again.
    // Mobile shells still emit through the Tauri event plugin: use that
    // transport only (their native side never calls the dispatcher).
    if (directedEvents && nativeListen) {
        return async (event, handler) => nativeListen(event, handler);
    }
    if (tauriListen) {
        return async (event, handler, options) => {
            const opts = Object.assign({}, options);
            if (!opts.target) {
                const target = win && typeof win.__omtEventTarget === 'function'
                    ? win.__omtEventTarget()
                    : window.__omtEventTarget();
                opts.target = target;
            }
            return tauriListen(event, handler, opts);
        };
    }
    return async (event, handler) => nativeListen(event, handler);
}

// Feature-detected factory. Returns a native WebSocket on pure browser (no
// hard Tauri dependency); TauriWebSocket only when the Tauri v2 APIs are
// both present AND callable on Android shells.
window.__omtNewWebSocket = function (url, protocols, proxy, profileId, accountEndpointId, accountToken, opts) {
    const invoke = typeof window !== 'undefined' ? omtResolveTauriInvoke(window) : null;
    const listen = typeof window !== 'undefined' ? omtResolveTauriListen(window) : null;
    if (typeof invoke === 'function'
            && typeof listen === 'function'
            && (opts?.nativeDevice || profileId || accountEndpointId || omtShouldUseTauriWebSocket(window))) {
        return new TauriWebSocket(url, protocols, proxy, profileId, accountEndpointId, accountToken, opts);
    }
    return new WebSocket(url, protocols);
};
window.TauriWebSocket = TauriWebSocket;
