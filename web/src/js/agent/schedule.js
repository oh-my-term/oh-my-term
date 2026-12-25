// omt agent — schedules: when Osan starts a chat on its own.
//
// Timing and storage only; the panel runs what is due. Schedules fire while
// an oh-my-term page is open — nothing here outlives the browser. A run is
// marked before it starts, so a crash loses a run rather than repeating one.
//
// Storage: localStorage `omt_agent_schedules`, changed under a Web Lock,
// never part of a backup file.
//
// Assembled as its own IIFE — window.__omtAgentSchedule (see the Makefile).

export const SCHEDULES_KEY = 'omt_agent_schedules';
export const SCHEDULE_LIMITS = {
    count: 20, name: 80, prompt: 4000, minMinutes: 15, maxMinutes: 7 * 24 * 60,
    graceMs: 5 * 60000,          // a page in the background ticks late
    catchUpMs: 24 * 3600000,     // how old a missed run may be made up for
    failures: 3,
};

function fail(code, message) {
    const error = new Error(message);
    error.code = code;
    return error;
}

// { kind:'interval', minutes } | { kind:'daily', time:'HH:MM', days:[0-6] } |
// { kind:'once', at: ms }. Local time, days as Date#getDay.
export function normalizeSpec(raw) {
    const spec = raw && typeof raw === 'object' ? raw : {};
    if (spec.kind === 'interval') {
        const minutes = Number(spec.minutes);
        if (!Number.isInteger(minutes) || minutes < SCHEDULE_LIMITS.minMinutes || minutes > SCHEDULE_LIMITS.maxMinutes) {
            throw fail('interval', 'an interval is a whole number of minutes from ' + SCHEDULE_LIMITS.minMinutes
                + ' to ' + SCHEDULE_LIMITS.maxMinutes);
        }
        return { kind: 'interval', minutes };
    }
    if (spec.kind === 'daily') {
        if (!/^([01]\d|2[0-3]):[0-5]\d$/.test(String(spec.time))) throw fail('time', 'the time must be HH:MM');
        const days = [...new Set(spec.days === undefined ? [0, 1, 2, 3, 4, 5, 6] : (Array.isArray(spec.days) ? spec.days : []))]
            .filter((d) => Number.isInteger(d) && d >= 0 && d <= 6).sort();
        if (!days.length) throw fail('days', 'pick at least one day');
        return { kind: 'daily', time: spec.time, days };
    }
    if (spec.kind === 'once') {
        const at = Number(spec.at);
        if (!Number.isFinite(at) || at <= 0) throw fail('at', 'the date is not valid');
        return { kind: 'once', at: Math.floor(at) };
    }
    throw fail('spec', 'unknown kind of schedule');
}

function dailySlot(spec, dayStart, offset) {
    const [h, m] = spec.time.split(':').map(Number);
    const at = new Date(dayStart.getFullYear(), dayStart.getMonth(), dayStart.getDate() + offset, h, m);
    // The weekday of the date asked for, whatever a clock change did to it.
    const day = new Date(dayStart.getFullYear(), dayStart.getMonth(), dayStart.getDate() + offset, 12).getDay();
    return spec.days.includes(day) ? at.getTime() : null;
}

// The first run strictly after `after`; `since` anchors intervals.
export function nextFireAfter(spec, since, after) {
    if (spec.kind === 'once') return spec.at > after ? spec.at : null;
    if (spec.kind === 'interval') {
        const step = spec.minutes * 60000;
        return since + Math.max(1, Math.floor((after - since) / step) + 1) * step;
    }
    for (let i = 0; i <= 8; i += 1) {
        const at = dailySlot(spec, new Date(after), i);
        if (at !== null && at > after) return at;
    }
    return null;
}

// The latest run at or before `now`.
function latestSlot(spec, since, now) {
    if (spec.kind === 'once') return spec.at <= now ? spec.at : null;
    if (spec.kind === 'interval') {
        const step = spec.minutes * 60000;
        const n = Math.floor((now - since) / step);
        return n >= 1 ? since + n * step : null;
    }
    for (let i = 0; i >= -8; i -= 1) {
        const at = dailySlot(spec, new Date(now), i);
        if (at !== null && at <= now) return at;
    }
    return null;
}

// What to do about a schedule now: null, or its latest slot and whether to
// run it. However many slots went by unseen, there is one run at most.
export function dueSlot(schedule, now) {
    if (!schedule.enabled) return null;
    const slot = latestSlot(schedule.spec, schedule.since, now);
    if (slot === null || slot <= schedule.last_slot || (slot < schedule.since && schedule.spec.kind !== 'once')) return null;
    const late = now - slot;
    const run = late <= SCHEDULE_LIMITS.graceMs
        || (schedule.missed === 'run_once' && late <= SCHEDULE_LIMITS.catchUpMs);
    return { slot, run };
}

export function normalizeSchedule(raw) {
    if (!raw || typeof raw !== 'object') throw fail('spec', 'not a schedule');
    const name = String(raw.name || '').replace(/\s+/g, ' ').trim().slice(0, SCHEDULE_LIMITS.name);
    const prompt = String(raw.prompt || '').trim();
    if (!name) throw fail('name', 'the schedule needs a name');
    if (!prompt) throw fail('prompt', 'the schedule needs a task');
    if (prompt.length > SCHEDULE_LIMITS.prompt) throw fail('prompt_long', 'the task is longer than ' + SCHEDULE_LIMITS.prompt + ' characters');
    const scope = raw.scope && typeof raw.scope === 'object' ? raw.scope : {};
    const ids = (list) => [...new Set((Array.isArray(list) ? list : []).filter((v) => typeof v === 'string' && v))].slice(0, 200);
    const last = raw.last_run && typeof raw.last_run === 'object' ? raw.last_run : null;
    return {
        id: String(raw.id || ''),
        name,
        prompt,
        spec: normalizeSpec(raw.spec),
        // Only the exact word opens a wider choice.
        scope: scope.mode === 'all' ? { mode: 'all', deviceIds: [], sessionIds: [] }
            : { mode: 'scoped', deviceIds: ids(scope.deviceIds), sessionIds: ids(scope.sessionIds) },
        provider: String(raw.provider || ''),
        model: String(raw.model || ''),
        approval: raw.approval === 'auto' ? 'auto' : 'deny',
        missed: raw.missed === 'run_once' ? 'run_once' : 'skip',
        enabled: raw.enabled === true,
        account: String(raw.account || ''),
        source: raw.source === 'user' ? 'user' : 'chat',
        since: Number(raw.since) || 0,
        last_slot: Number(raw.last_slot) || 0,
        failures: Number(raw.failures) || 0,
        paused: raw.paused === true,
        last_run: last ? {
            at: Number(last.at) || 0, chat_id: String(last.chat_id || ''),
            status: String(last.status || ''), denied: Number(last.denied) || 0,
            error: String(last.error || '').slice(0, 300),
        } : null,
    };
}

export function loadSchedules(storage) {
    const raw = storage.getItem(SCHEDULES_KEY);
    if (!raw) return [];
    let doc;
    try { doc = JSON.parse(raw); } catch (e) { doc = null; }
    if (!doc || !Array.isArray(doc.schedules)) throw fail('unreadable', 'the stored schedules could not be read');
    const out = [];
    for (const item of doc.schedules) {
        try { const s = normalizeSchedule(item); if (s.id) out.push(s); } catch (e) { /* not a schedule */ }
    }
    return out;
}

async function commit(storage, change) {
    const step = () => {
        const schedules = loadSchedules(storage);
        const result = change(schedules);
        storage.setItem(SCHEDULES_KEY, JSON.stringify({ version: 1, schedules }));
        return result;
    };
    const locks = typeof navigator !== 'undefined' && navigator.locks;
    if (!locks || typeof locks.request !== 'function') return step();
    return await locks.request('omt-agent-schedules', { mode: 'exclusive' }, async () => step());
}

// Add (no id) or change what the user edits. The clock starts anew: a
// changed schedule does not owe the runs of the old one.
export async function saveSchedule(storage, raw, now = Date.now()) {
    const wanted = normalizeSchedule(raw);
    if (wanted.enabled && wanted.spec.kind === 'once' && wanted.spec.at <= now) throw fail('past', 'that time has passed');
    return await commit(storage, (schedules) => {
        const at = wanted.id ? schedules.findIndex((s) => s.id === wanted.id) : -1;
        if (wanted.id && at < 0) throw fail('missing', 'no such schedule');
        if (at < 0 && schedules.length >= SCHEDULE_LIMITS.count) throw fail('full', 'at most ' + SCHEDULE_LIMITS.count + ' schedules');
        const next = {
            ...wanted,
            id: wanted.id || 's' + now.toString(36) + Math.random().toString(36).slice(2, 8),
            since: now, last_slot: now, failures: 0, paused: false,
            last_run: at >= 0 ? schedules[at].last_run : null,
        };
        if (at >= 0) schedules[at] = next; else schedules.push(next);
        return next;
    });
}

export async function removeSchedule(storage, id) {
    return await commit(storage, (schedules) => {
        const at = schedules.findIndex((s) => s.id === id);
        if (at < 0) throw fail('missing', 'no such schedule');
        return schedules.splice(at, 1)[0];
    });
}

// Take a slot: the schedule as it is now, or null when another page took it,
// or it was turned off or changed since it was looked at.
export async function claimSlot(storage, id, slot) {
    return await commit(storage, (schedules) => {
        const s = schedules.find((x) => x.id === id);
        if (!s || !s.enabled || s.last_slot >= slot) return null;
        s.last_slot = slot;
        if (s.spec.kind === 'once') s.enabled = false;
        return { ...s };
    });
}

export async function recordRun(storage, id, run, { failed = false } = {}) {
    return await commit(storage, (schedules) => {
        const s = schedules.find((x) => x.id === id);
        if (!s) return null;
        s.last_run = run;
        s.failures = failed ? s.failures + 1 : 0;
        if (s.enabled && s.failures >= SCHEDULE_LIMITS.failures) { s.enabled = false; s.paused = true; }
        return { ...s };
    });
}

// --- Lightweight 5-field cron parser (min hour dom mon dow, local time) ---

function parseCronField(field, min, max, { mapSevenToZero = false } = {}) {
    const raw = String(field || '').trim();
    if (!raw) throw fail('cron', 'empty cron field');
    const set = new Set();
    for (const part of raw.split(',')) {
        const seg = part.trim();
        if (!seg) throw fail('cron', 'empty cron list item');
        const slash = seg.split('/');
        if (slash.length > 2) throw fail('cron', 'invalid cron step: ' + seg);
        const step = slash.length === 2 ? Number(slash[1]) : 1;
        if (!Number.isInteger(step) || step < 1) throw fail('cron', 'invalid cron step: ' + seg);
        const rangePart = slash[0];
        let lo;
        let hi;
        if (rangePart === '*') {
            lo = min;
            hi = max;
        } else if (rangePart.includes('-')) {
            const bounds = rangePart.split('-');
            if (bounds.length !== 2) throw fail('cron', 'invalid cron range: ' + seg);
            lo = Number(bounds[0]);
            hi = Number(bounds[1]);
        } else {
            lo = Number(rangePart);
            hi = slash.length === 2 ? max : lo;
        }
        if (!Number.isInteger(lo) || !Number.isInteger(hi)) throw fail('cron', 'invalid cron number: ' + seg);
        const upper = mapSevenToZero ? max + 1 : max;
        if (lo < min || hi > upper || lo > hi) throw fail('cron', 'cron value out of range: ' + seg);
        for (let v = lo; v <= hi; v += step) {
            set.add(mapSevenToZero && v === 7 ? 0 : v);
        }
    }
    if (!set.size) throw fail('cron', 'cron field matched no values');
    return set;
}

export function parseCronExpr(expr) {
    const parts = String(expr || '').trim().split(/\s+/);
    if (parts.length !== 5) {
        throw fail('cron', 'cron expression must have 5 fields (minute hour day-of-month month day-of-week)');
    }
    return {
        raw: parts.join(' '),
        minutes: parseCronField(parts[0], 0, 59),
        hours: parseCronField(parts[1], 0, 23),
        doms: parseCronField(parts[2], 1, 31),
        months: parseCronField(parts[3], 1, 12),
        dows: parseCronField(parts[4], 0, 6, { mapSevenToZero: true }),
        domWildcard: parts[2] === '*',
        dowWildcard: parts[4] === '*',
    };
}

export function nextCronFireAfter(expr, afterMs = Date.now()) {
    const parsed = typeof expr === 'string' ? parseCronExpr(expr) : expr;
    const start = new Date(Math.floor(afterMs / 60000) * 60000 + 60000);
    const limitYear = start.getFullYear() + 2;
    const d = new Date(start.getTime());
    d.setSeconds(0, 0);
    while (d.getFullYear() <= limitYear) {
        if (!parsed.months.has(d.getMonth() + 1)) {
            d.setMonth(d.getMonth() + 1, 1);
            d.setHours(0, 0, 0, 0);
            continue;
        }
        const domMatch = parsed.doms.has(d.getDate());
        const dowMatch = parsed.dows.has(d.getDay());
        const dayOk = (parsed.domWildcard && parsed.dowWildcard)
            ? true
            : (parsed.domWildcard ? dowMatch : (parsed.dowWildcard ? domMatch : (domMatch || dowMatch)));
        if (!dayOk) {
            d.setDate(d.getDate() + 1);
            d.setHours(0, 0, 0, 0);
            continue;
        }
        if (!parsed.hours.has(d.getHours())) {
            d.setHours(d.getHours() + 1, 0, 0, 0);
            continue;
        }
        if (!parsed.minutes.has(d.getMinutes())) {
            d.setMinutes(d.getMinutes() + 1, 0, 0);
            continue;
        }
        return d.getTime();
    }
    return null;
}
