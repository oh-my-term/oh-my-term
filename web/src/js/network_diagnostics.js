const NETWORK_WINDOW_MS = 10 * 60_000;
const NETWORK_RECENT_LIMIT = 4096;
const NETWORK_CAPTURE_LIMIT = 8192;
const NETWORK_DIRECT_PASTE_LIMIT = 16 * 1024;

const NETWORK_EVENT_FIELDS = {
    network_change: ['source', 'kind', 'network', 'previousNetwork', 'hidden', 'nativeId'],
    network_type: ['network', 'previousNetwork', 'nativeId'],
    visibility: ['hidden'],
    ws_start: [],
    ws_open: ['reconnectAttempt'],
    ws_close: ['code', 'clean'],
    ws_error: [],
    ws_recover: ['reason'],
    relay_probe: ['result', 'rttMs', 'budgetMs', 'handover', 'attempt', 'bufferedBytes', 'lateReply', 'weakLevel', 'windowMs'],
    device_offline_wait: [],
    hello_ack: ['resumeResult'],
    replay_done: [],
    input_available: ['transport'],
    first_input: ['transport'],
    first_frame: ['transport', 'frameKind'],
    first_heartbeat: ['transport'],
    first_output: ['transport'],
    overlay_hidden: [],
    p2p_probe: ['result', 'rttMs', 'budgetMs', 'handover', 'attempt', 'transport'],
    p2p_check: ['transport'],
    channel_open: ['transport', 'dwellMs'],
    switched: ['transport', 'dwellMs'],
    fallback: ['reason', 'transport', 'wasActive'],
    marker: [],
};

const NETWORK_ENUMS = {
    source: ['system', 'browser_online', 'browser_interface', 'foreground', 'unknown'],
    kind: ['path_change', 'status_change', 'unknown'],
    network: ['wifi', 'cellular', 'ethernet', 'bluetooth', 'wimax', 'none', 'other', 'unknown'],
    previousNetwork: ['wifi', 'cellular', 'ethernet', 'bluetooth', 'wimax', 'none', 'other', 'unknown'],
    result: ['sent', 'ok', 'timeout', 'skipped', 'cancelled', 'unsupported'],
    transport: ['ws', 'tcp', 'udp', 'p2p', 'unknown'],
    frameKind: ['heartbeat', 'output', 'snapshot', 'other'],
    resumeResult: ['fresh', 'replay', 'snapshot_required', 'rejected'],
    reason: ['probe_timeout', 'watchdog', 'path_timeout', 'send_timeout', 'connect_timeout', 'peer_closed', 'closed', 'policy', 'other'],
};
const NETWORK_BOOLEANS = new Set(['hidden', 'clean', 'handover', 'wasActive', 'lateReply']);
const NETWORK_LABELS = {
    network_change: 'Network change', network_type: 'Network type', visibility: 'App visibility', ws_start: 'WebSocket connecting',
    ws_open: 'WebSocket open', ws_close: 'WebSocket closed', ws_error: 'WebSocket error',
    ws_recover: 'WebSocket recovery', relay_probe: 'WebSocket probe', hello_ack: 'Observer reply',
    device_offline_wait: 'Waiting for device to reconnect',
    replay_done: 'Replay finished', input_available: 'Keyboard input can be sent',
    first_input: 'First keyboard input queued', first_frame: 'First decrypted frame',
    first_heartbeat: 'First decrypted heartbeat', first_output: 'First decrypted terminal output',
    overlay_hidden: 'Reconnect UI cleared', p2p_probe: 'Direct probe',
    p2p_check: 'Checking direct path', channel_open: 'Direct connection open',
    switched: 'Switched to direct', fallback: 'Direct fallback', marker: 'Marked by user',
};

function networkFields(event, details) {
    return Object.fromEntries(NETWORK_EVENT_FIELDS[event].flatMap((field) => {
        const value = details[field];
        if (value == null) return [];
        if (Object.hasOwn(NETWORK_ENUMS, field)) {
            return [[field, NETWORK_ENUMS[field].includes(value) ? value : field === 'reason' ? 'other' : 'unknown']];
        }
        if (NETWORK_BOOLEANS.has(field)) return typeof value === 'boolean' ? [[field, value]] : [];
        return typeof value === 'number' && Number.isFinite(value) && value >= 0
            ? [[field, Math.round(value)]] : [];
    }));
}

export function normalizeNetworkKind(value) {
    return ({
        wifi: 'wifi', cellular: 'cellular', ethernet: 'ethernet', bluetooth: 'bluetooth',
        wimax: 'wimax', none: 'none', other: 'other', unknown: 'unknown',
    })[value] || 'unknown';
}

export function classifyNetworkFailure(value) {
    const reason = typeof value === 'string' ? value.toLowerCase() : '';
    if (/path probe timed out|heartbeat timeout/.test(reason)) return 'path_timeout';
    if (/send timeout|send-timeout|send_timeout/.test(reason)) return 'send_timeout';
    if (/connect timeout|negotiate.time.?out/.test(reason)) return 'connect_timeout';
    if (/closed by peer/.test(reason)) return 'peer_closed';
    if (reason === 'closed') return 'closed';
    if (/policy|denied|relay.blocked/.test(reason)) return 'policy';
    return 'other';
}

export function createNetworkDiagnostics(clock = () => performance.now()) {
    const origin = clock();
    let recent = [];
    const aliases = new Map();
    const sessionEpochs = new Map();
    // A closed or minimized pane can still have useful recent history.
    // Bound the local alias book separately so repeated attach/detach also
    // stays bounded. No raw IDs are placed in an event or an exported report.
    let nextAlias = 0;
    let nextLink = 0;
    let nextChange = 0;
    let capture = null;
    let currentChange = null;
    let notify = null;

    const elapsed = () => Math.max(0, Math.round(clock() - origin));

    function identify(sid) {
        if (!sid) return null;
        if (!aliases.has(sid)) {
            if (aliases.size >= 512) {
                const oldest = aliases.keys().next().value;
                aliases.delete(oldest);
                sessionEpochs.delete(oldest);
            }
            aliases.set(sid, 'S' + ++nextAlias);
        }
        return aliases.get(sid);
    }

    function forSession(sid) {
        if (!sid) return null;
        identify(sid);
        if (!sessionEpochs.has(sid)) sessionEpochs.set(sid, {});
        return sessionEpochs.get(sid);
    }

    function prune(before) {
        let end = 0;
        while (end < recent.length && recent[end].tMs < before) end++;
        if (end) recent = recent.slice(end);
    }

    function record(event, sid, details = {}, changeId = undefined) {
        if (!Object.hasOwn(NETWORK_EVENT_FIELDS, event)) return;
        const state = forSession(sid);
        const session = identify(sid);
        const tMs = elapsed();
        const change = changeId ?? state?.change ?? null;
        const item = {
            tMs, event,
            ...(session && { session }),
            ...(state?.link && { link: state.link }),
            ...(change && { change }),
            ...networkFields(event, details),
        };
        prune(tMs - NETWORK_WINDOW_MS);
        recent.push(item);
        if (recent.length > NETWORK_RECENT_LIMIT) recent.splice(0, 128);
        if (capture && capture.endedAtMs === null
            && (!session || !capture.session || session === capture.session)) {
            capture.events.push(item);
            if (capture.events.length > NETWORK_CAPTURE_LIMIT) {
                capture.events.splice(0, 128);
                capture.dropped += 128;
            }
        }
        try { notify?.(); } catch (_) { /* UI diagnostics only */ }
    }

    function startNetworkChange(details) {
        currentChange = ++nextChange;
        record('network_change', null, details, currentChange);
        return currentChange;
    }

    function beginSessionChange(sid, change) {
        const state = forSession(sid);
        state.change = change;
        state.transportEvents = {};
    }

    function beginConnection(sid) {
        const state = forSession(sid);
        state.link = ++nextLink;
        state.transportEvents = {};
        record('ws_start', sid);
    }

    function recordOnce(event, sid, details) {
        const state = forSession(sid);
        state.transportEvents ||= {};
        const key = event + ':' + (details.transport || '');
        if (state.transportEvents[key]) return;
        state.transportEvents[key] = true;
        record(event, sid, details);
    }

    function report({ sid, recording = false, version, platform } = {}) {
        const now = elapsed();
        prune(now - NETWORK_WINDOW_MS);
        const session = sid ? identify(sid) : null;
        const selected = recording && capture ? capture : null;
        const events = (selected ? selected.events : recent).filter(
            (e) => !session || !e.session || e.session === session);
        const allowedPlatforms = ['android', 'ios', 'macos', 'windows', 'linux', 'web'];
        return {
            schemaVersion: 1,
            platform: allowedPlatforms.includes(platform) ? platform : 'web',
            ...(typeof version === 'string' && /^\d+\.\d+\.\d+$/.test(version) && { omtaVersion: version }),
            recordedAt: new Date().toISOString(),
            session: selected?.session || session,
            capture: selected ? {
                startedAtMs: selected.startedAtMs,
                endedAtMs: selected.endedAtMs,
                dropped: selected.dropped,
            } : null,
            events,
        };
    }

    return {
        record, recordOnce, startNetworkChange, beginSessionChange, beginConnection, report,
        currentChange: () => currentChange,
        alias: identify,
        notify(callback) { notify = callback; },
        start(sid) {
            capture = { session: identify(sid), startedAtMs: elapsed(), endedAtMs: null, dropped: 0, events: [] };
            notify?.();
        },
        stop() {
            if (capture && capture.endedAtMs === null) capture.endedAtMs = elapsed();
            notify?.();
        },
        captureState() { return capture ? (capture.endedAtMs === null ? 'recording' : 'stopped') : 'none'; },
        mark() { record('marker', null, {}, currentChange); },
        clear() {
            recent = [];
            capture = null;
            notify?.();
        },
    };
}

function summarizeProbe(events, evt, transport) {
    const samples = events.filter((e) => e.event === evt && (!transport || e.transport === transport));
    const rtts = samples.filter((e) => e.result === 'ok' && e.rttMs != null).map((e) => e.rttMs).sort((a, b) => a - b);
    const timeouts = samples.filter((e) => e.result === 'timeout').length;
    if (!rtts.length && !timeouts) return null;
    const percentile = (p) => rtts[Math.ceil(rtts.length * p) - 1];
    return (rtts.length ? `RTT p50 ${percentile(0.5)} ms · p95 ${percentile(0.95)} ms (n=${rtts.length})` : 'no RTT samples')
        + ` · ${timeouts} timeouts`;
}

export function networkEventLine(event, start = 0) {
    const details = Object.entries(event)
        .filter(([key]) => !['tMs', 'event', 'session', 'link', 'change'].includes(key))
        .map(([key, value]) => `${key}=${value}`).join(' ');
    return [`${((event.tMs - start) / 1000).toFixed(3)}s`, event.session,
        event.link && `WS${event.link}`, event.change && `#${event.change}`,
        NETWORK_LABELS[event.event], details].filter(Boolean).join(' · ');
}

export function summarizeNetworkReport(report, limit = 36) {
    const changes = report.events.filter((event) => event.event === 'network_change');
    const last = changes.at(-1);
    const events = last ? report.events.filter((e) => e.tMs >= last.tMs || e.change === last.change) : report.events;
    return [
        'OMT network report · ' + report.platform + (report.omtaVersion ? ' · omta ' + report.omtaVersion : ''),
        report.session && 'Session ' + report.session,
        `${report.events.length} events${last ? ' · last network change #' + last.change : ''}`,
        ...[['WebSocket', 'relay_probe'], ['P2P TCP', 'p2p_probe', 'tcp'], ['P2P UDP', 'p2p_probe', 'udp']]
            .map(([label, event, transport]) => {
                const stat = summarizeProbe(report.events, event, transport);
                return stat && label + ' · ' + stat;
            }),
        report.capture?.dropped ? `${report.capture.dropped} earlier events exceeded the recording limit` : '',
        '',
        ...events.slice(0, limit).map((event) => networkEventLine(event, last?.tMs ?? events[0]?.tMs)),
        events.length > limit ? `… ${events.length - limit} more events in the JSON export` : '',
    ].filter(Boolean).join('\n');
}

export function debugTerminalPaste(text) {
    // A diagnostic string must never be able to close its own bracketed
    // paste envelope, inject Enter, or contain other terminal control codes.
    const clean = text.replace(/\r\n?/g, '\n').replace(/[\x00-\x08\x0b-\x1f\x7f-\x9f]/g, '');
    return {
        clean,
        direct: new TextEncoder().encode(clean).length <= NETWORK_DIRECT_PASTE_LIMIT,
    };
}
