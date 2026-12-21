import { describe, expect, it } from 'vitest';
import { readSource } from './helpers/source.js';
import { appDom } from './helpers/app_dom.js';
import { listenHttp, replyJson } from './helpers/local_http.js';
import { sessionHttp } from './helpers/session_http.js';
import { fileSession, readFileOp, replyFileOp } from './helpers/paste_transport.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';
import {
    OMT_ERROR_CODES,
    errorCodeAdvice,
    errorCodeByName,
    formatErrorCode,
    lookupErrorCode,
    resolveError,
} from '../error_codes.js';

const CODE_RE = /^OMT-[A-Z][0-9]{3}$/;

let errorWindow;

describe('error code registry integrity', () => {
    it('codes are unique and well-formed', () => {
        const seen = new Set();
        for (const entry of OMT_ERROR_CODES) {
            expect(entry.code).toMatch(CODE_RE);
            expect(seen.has(entry.code)).toBe(false);
            seen.add(entry.code);
        }
    });

    it('every entry carries bilingual summary and advice', () => {
        for (const entry of OMT_ERROR_CODES) {
            for (const field of ['summary', 'advice']) {
                expect(entry[field]?.en?.length, `${entry.code}.${field}.en`).toBeGreaterThan(0);
                expect(entry[field]?.zh?.length, `${entry.code}.${field}.zh`).toBeGreaterThan(0);
            }
        }
    });
});

describe('scenario names (batch 2 wiring anchor)', () => {
    it('every entry carries a unique non-empty name', () => {
        const names = OMT_ERROR_CODES.map((e) => e.name);
        for (const name of names) {
            expect(typeof name, 'entry.name').toBe('string');
            expect(name.length, name).toBeGreaterThan(0);
        }
        expect(new Set(names).size).toBe(names.length);
    });

    it('errorCodeByName round-trips every entry and rejects unknown names', () => {
        for (const entry of OMT_ERROR_CODES) {
            expect(errorCodeByName(entry.name)).toBe(entry.code);
        }
        expect(errorCodeByName('NOT_A_SCENARIO')).toBeNull();
        expect(errorCodeByName('toString')).toBeNull();
        expect(errorCodeByName(undefined)).toBeNull();
        expect(errorCodeByName('')).toBeNull();
    });
});

describe('resolveError unknown-code policy', () => {
    it('known codes resolve with their own summary and advice', () => {
        const r = resolveError(OMT_ERROR_CODES[0].code, 'zh');
        expect(r.known).toBe(true);
        expect(r.summary).toBe(OMT_ERROR_CODES[0].summary.zh);
        expect(r.advice).toBe(OMT_ERROR_CODES[0].advice.zh);
    });

    it('a well-formed UNKNOWN code still resolves — generic summary + refresh advice (older omta must not drop a newer server code)', () => {
        const r = resolveError('OMT-Z999', 'en');
        expect(r.known).toBe(false);
        expect(r.summary.length).toBeGreaterThan(0);
        expect(r.advice.toLowerCase()).toContain('update');
    });

    it('malformed or missing codes resolve to null (caller keeps its local message)', () => {
        expect(resolveError('INVALID')).toBeNull();
        expect(resolveError('OMT-ab1')).toBeNull();
        expect(resolveError(undefined)).toBeNull();
        expect(resolveError('')).toBeNull();
    });
});

describe('lookup and formatting helpers', () => {
    it('lookupErrorCode hits only registry entries', () => {
        expect(lookupErrorCode(OMT_ERROR_CODES[0].code)?.code).toBe(OMT_ERROR_CODES[0].code);
        expect(lookupErrorCode('OMT-Z999')).toBeNull();
    });

    it('formatErrorCode prefixes the code to the localized summary', () => {
        const code = OMT_ERROR_CODES[0].code;
        const entry = lookupErrorCode(code);
        expect(formatErrorCode(code, 'en')).toBe(`${code} — ${entry.summary.en}`);
        // Unknown-but-well-formed codes keep the generic summary so the
        // code is still searchable in Help (older omta never drops a newer
        // server code).
        expect(formatErrorCode('OMT-Z999')).toBe('OMT-Z999 — Something went wrong.');
        expect(formatErrorCode('')).toBe('');
    });

    it('errorCodeAdvice is empty for unknown codes', () => {
        expect(errorCodeAdvice('OMT-Z999')).toBe('');
        expect(errorCodeAdvice(OMT_ERROR_CODES[0].code, 'en').length).toBeGreaterThan(0);
    });

    it('server-busy (X102) is registered and distinct from rate-limit wording', () => {
        expect(lookupErrorCode('OMT-X102')?.code).toBe('OMT-X102');
    });

    it('rate-limit advice never promises UI the login page does not have (no retry seconds)', () => {
        // The login UI does not read the Retry-After header — advice that
        // says "wait the seconds shown" would point at information the user
        // is never shown (codex diff round 2, item 7).
        const rateLimited = lookupErrorCode('OMT-A103');
        expect(rateLimited.advice.en.toLowerCase()).not.toContain('second');
        expect(rateLimited.advice.zh).not.toContain('秒');
    });

    it('rate-limit advice covers both limits that share the code (5 and 15 minutes)', () => {
        // issue #16 W1-03: the per-network ATTEMPT limit answers in 300s,
        // the failed-sign-in limit in 900s — a single "15 minutes" sent the
        // first group away for three times longer than needed (codex r2).
        const rateLimited = lookupErrorCode('OMT-A103');
        expect(rateLimited.advice.en).toMatch(/about 5 minutes/);
        expect(rateLimited.advice.en).toMatch(/about 15 minutes/);
        expect(rateLimited.advice.zh).toMatch(/约 5 分钟/);
        expect(rateLimited.advice.zh).toMatch(/约 15 分钟/);
    });

    it('the i18n wrap shape exists in both locales and interpolates message + code', () => {
        const shape = (lang) => {
            for (const group of Object.values(OMT_I18N_DICTIONARIES)) {
                if (group.error_with_code?.[lang]) return group.error_with_code[lang];
            }
            return null;
        };
        expect(shape('en')).toBe('{message} ({code})');
        expect(shape('zh')).toBe('{message}（{code}）');
    });

    it('assemble sed contract: no `export default` (the pipeline strips a leading `export `, which would leave invalid `default ...` syntax)', () => {
        const src = readSource('js/error_codes.js');
        expect(src).not.toMatch(/^export default\b/m);
    });
});

function makeErrorLineApp({ dictionaries = OMT_I18N_DICTIONARIES, lang = 'en', bridge = true } = {}) {
    const { app, window } = appDom(undefined, { lang });
    errorWindow = window;
    app._i18n = createOmtI18n(dictionaries, { storage: window.localStorage });
    if (!bridge) delete window.__omtErrorLookup;
    return app;
}

const F101_LINE = 'OMT-F101 — A file operation on the device failed.';

describe('_errorCodeLine display helper', () => {
    it('resolves a scenario NAME through the real registry and wraps the message', () => {
        const app = makeErrorLineApp();
        expect(app._errorCodeLine('FILES_OP_FAILED', 'disk full'))
            .toBe(`disk full (${F101_LINE})`);
    });

    it('keeps a well-formed UNKNOWN server code (older omta never drops a newer code)', () => {
        const app = makeErrorLineApp();
        expect(app._errorCodeLine('OMT-Z999', 'boom'))
            .toBe('boom (OMT-Z999 — Something went wrong.)');
    });

    it('degrades to the plain message for unknown names, malformed codes and null', () => {
        const app = makeErrorLineApp();
        expect(app._errorCodeLine('NOT_A_SCENARIO', 'boom')).toBe('boom');
        expect(app._errorCodeLine('OMT-nope', 'boom')).toBe('boom');
        expect(app._errorCodeLine(null, 'boom')).toBe('boom');
        expect(app._errorCodeLine(undefined, 'boom')).toBe('boom');
    });

    it('degrades when the assembled bridge is missing (test harness / older page)', () => {
        const app = makeErrorLineApp({ bridge: false });
        expect(app._errorCodeLine('FILES_OP_FAILED', 'boom')).toBe('boom');
    });

    it('degrades when the formatter bridge is unusable (not a function, or throwing)', () => {
        const app = makeErrorLineApp();
        errorWindow.__omtErrorLookup = {};
        expect(app._errorCodeLine('FILES_OP_FAILED', 'boom')).toBe('boom');
        const { proxy, revoke } = Proxy.revocable(formatErrorCode, {});
        revoke();
        errorWindow.__omtErrorLookup = { formatErrorCode: proxy };
        expect(app._errorCodeLine('FILES_OP_FAILED', 'boom')).toBe('boom');
    });

    it('degrades when the registry bridge is not an array', () => {
        const app = makeErrorLineApp();
        errorWindow.__omtErrorCodes = { length: 0 };
        expect(app._errorCodeLine('FILES_OP_FAILED', 'boom')).toBe('boom');
    });

    it('degrades when the translator is missing (a failing path must not gain a new failure)', () => {
        const app = makeErrorLineApp();
        app.t = undefined;
        expect(app._errorCodeLine('FILES_OP_FAILED', 'boom')).toBe('boom');
    });

    it('uses the zh wrap shape in zh', () => {
        const app = makeErrorLineApp({ lang: 'zh' });
        expect(app._errorCodeLine('FILES_OP_FAILED', '磁盘已满'))
            .toBe(`磁盘已满（OMT-F101 — 设备上的文件操作失败。）`);
    });
});

describe('_errorCodeLine keeps the original text when t() cannot resolve', () => {
    it('wraps through the real dictionary in both locales', () => {
        for (const lang of ['en', 'zh']) {
            const app = makeErrorLineApp({ lang });
            const line = formatErrorCode('OMT-F101', lang);
            const expected = lang === 'en' ? `disk full (${line})` : `disk full（${line}）`;
            expect(app._errorCodeLine('FILES_OP_FAILED', 'disk full')).toBe(expected);
        }
    });

    it('a real i18n whose dictionary lacks the wrap entry degrades to text + code', () => {
        // Same real i18n implementation and real t() — only the entry is gone
        // (a page assembled without that dictionary group).
        const app = makeErrorLineApp({ dictionaries: {} });
        expect(app.t('error_with_code', { message: 'x', code: 'y' })).toBe('error_with_code');
        expect(app._errorCodeLine('FILES_OP_FAILED', 'disk full'))
            .toBe(`disk full (${formatErrorCode('OMT-F101', 'en')})`);
    });

    it('no i18n bridge at all (this._i18n === null) degrades the same way', () => {
        const app = makeErrorLineApp({ dictionaries: {} });
        app._i18n = null;
        expect(app._errorCodeLine('FILES_OP_FAILED', 'disk full'))
            .toBe(`disk full (${formatErrorCode('OMT-F101', 'en')})`);
    });
});

async function loginFailure({ dictionaries, lang = 'en', bridge = true, status = 500, data = { error: 'disk full', code: 'OMT-X102' } } = {}) {
    const serverUrl = await listenHttp((request, response) => {
        request.resume();
        if (request.method === 'POST' && request.url === '/auth/login') replyJson(response, data, status);
        else if (request.url === '/auth/providers') replyJson(response, { providers: [] });
        else response.writeHead(404).end();
    });
    const { app, document, window } = appDom(serverUrl, { lang });
    if (dictionaries === null) app._i18n = null;
    else if (dictionaries) app._i18n = createOmtI18n(dictionaries);
    if (!bridge) delete window.__omtErrorLookup;
    app.showLogin();
    await app._fetchProviders();
    document.getElementById('loginUsername').value = 'user';
    document.getElementById('loginPassword').value = 'test-password';
    const submit = document.getElementById('loginSubmitBtn');
    const loginError = document.getElementById('loginError');
    submit.click();
    await expect.poll(() => !submit.disabled && loginError.style.display === 'block', { timeout: 2000 }).toBe(true);
    return loginError.textContent;
}

describe('login error display', () => {
    it.each([undefined, {}, null])('keeps the server message when the i18n dictionary is %j', async dictionaries => {
        const error = await loginFailure({ dictionaries });
        expect(error).toBe(`disk full (${formatErrorCode('OMT-X102', 'en')})`);
        expect(error).not.toContain('login_error_with_code');
    });

    it('shows the server message when the error-code bridge is absent', async () => {
        expect(await loginFailure({ bridge: false })).toBe('disk full');
    });

    const attempts = 'too many sign-in attempts from this network, please try again in ~5 minutes';
    const limited = (lang, dictionaries) => loginFailure({
        lang, dictionaries, status: 429,
        data: { error: attempts, code: 'OMT-A103', reason: 'ip_login_attempts' },
    });

    it.each([['zh', '请约 5 分钟后再试'], ['en', 'try again in about 5 minutes']])(
        'localizes the per-network attempt limit in %s', async (lang, copy) => {
            const error = await limited(lang);
            expect(error).toContain(copy);
            expect(error).not.toContain(attempts);
            expect(error).toContain(formatErrorCode('OMT-A103', lang));
        });

    it('keeps the per-network attempt limit message if translation is unavailable', async () => {
        expect(await limited('en', {})).toBe(`${attempts} (${formatErrorCode('OMT-A103', 'en')})`);
    });

    it('keeps the 15-minute failure-limit message when there is no reason marker', async () => {
        const error = 'too many login attempts from this network, please try again in ~15 minutes';
        expect(await loginFailure({ status: 429, data: { error, code: 'OMT-A103' } }))
            .toBe(`${error} (${formatErrorCode('OMT-A103', 'en')})`);
    });
});

async function apiErrorResponse(body, { status = 500, statusMessage = 'ISE' } = {}) {
    const serverUrl = await listenHttp((request, response) => {
        request.resume();
        if (request.url === '/auth/providers') replyJson(response, { providers: [] });
        else response.writeHead(status, statusMessage).end(body);
    });
    return appDom(serverUrl);
}

const ownershipError = '{"error":"you do not own this device","code":"OMT-D102"}';

describe('api() server-code consumption', () => {
    it('attaches a registered server code and keeps the body as the detail', async () => {
        const { app, window } = await apiErrorResponse(ownershipError);
        const err = await app.api('DELETE', '/api/v1/user/devices/d1').catch(e => e);
        expect(err).toBeInstanceOf(window.Error);
        expect(err.message).toBe('Backend detail: you do not own this device');
        expect(err.omtCode).toBe('OMT-D102');
        expect(err.status).toBe(500);
        expect(err.rawMessage).toBe(ownershipError);
    });

    it('uses the localized 403 classification while preserving the JSON code', async () => {
        const { app } = await apiErrorResponse(ownershipError, { status: 403, statusMessage: 'Forbidden' });
        const err = await app.api('DELETE', '/api/v1/user/devices/d1').catch(e => e);
        expect(err.message).toBe('Forbidden. This account does not have permission for that action.');
        expect(err.backendCode).toBe('forbidden');
        expect(err.omtCode).toBe('OMT-D102');
    });

    it('keeps a well-formed UNKNOWN code (newer server, older omta still shows it)', async () => {
        const { app } = await apiErrorResponse('{"error":"boom","code":"OMT-Z999"}');
        await expect(app.api('GET', '/x')).rejects.toHaveProperty('omtCode', 'OMT-Z999');
    });

    it.each(['{"error":"boom","code":"nope"}', '{"error":"boom"}', 'plain text boom', '', '{"error":'])(
        'ignores malformed codes and non-JSON bodies (%j)', async body => {
            const { app } = await apiErrorResponse(body);
            const err = await app.api('GET', '/x').catch(e => e);
            expect(err.omtCode).toBeUndefined();
            expect(err.status).toBe(500);
            expect(err.rawMessage).toBe(body || 'ISE');
        });

    it('JSON bodies without a string error keep the raw text as detail', async () => {
        const { app } = await apiErrorResponse('{"error":42,"other":1}', { status: 502, statusMessage: 'Bad gateway' });
        const err = await app.api('GET', '/x').catch(e => e);
        expect(err.message).toBe('Backend detail: {"error":42,"other":1}');
        expect(err.omtCode).toBeUndefined();
    });

    it('a whitespace-only error falls back to the raw body and keeps the valid code', async () => {
        const { app } = await apiErrorResponse('{"error":"   ","code":"OMT-Z999"}');
        const err = await app.api('GET', '/x').catch(e => e);
        expect(err.message).toBe('Backend detail: {"error":"   ","code":"OMT-Z999"}');
        expect(err.omtCode).toBe('OMT-Z999');
    });

    it('a 401 opens the login view without throwing', async () => {
        const { app, document } = await apiErrorResponse('{"error":"expired"}', { status: 401, statusMessage: 'Unauthorized' });
        await expect(app.api('GET', '/x')).resolves.toBeUndefined();
        await app._fetchProviders();
        expect(document.getElementById('loginView').style.display).toBe('flex');
        expect(document.getElementById('loginUsername')).toBeTruthy();
    });

    it('formats the server code alongside the localized HTTP error', async () => {
        const { app } = await apiErrorResponse(ownershipError, { status: 403, statusMessage: 'Forbidden' });
        const err = await app.api('DELETE', '/x').catch(e => e);
        const shown = app._errorCodeLine(err.omtCode, err.message);
        expect(shown).toContain('OMT-D102 — You are not allowed to manage this device.');
        expect(shown).toContain(err.message);
    });
});

const D102_LINE = 'OMT-D102 — You are not allowed to manage this device.';

async function deviceFailure(action, data, status = 500) {
    const requests = [];
    const serverUrl = await listenHttp((request, response) => {
        request.resume();
        requests.push([request.method, request.url]);
        replyJson(response, data, status);
    });
    const { app, document, window } = appDom(serverUrl);
    const pending = app[action]('d1', 'one');
    if (action === 'deleteDevice') {
        const typed = document.getElementById('_typeConfirmInput');
        typed.value = 'one';
        typed.dispatchEvent(new window.Event('input', { bubbles: true }));
        document.getElementById('_typeConfirmYes').click();
    } else if (action === 'revokeDevice') {
        document.getElementById('_cfmYes').click();
    } else if (action === 'renameDevice') {
        document.getElementById('_promptInput').value = 'new-name';
        document.getElementById('_promptOk').click();
    }
    await pending;
    const buttons = document.querySelectorAll('#_msgOk');
    expect(buttons).toHaveLength(1);
    const message = buttons[0].closest('.modal-content');
    return { title: message.querySelector('h3').textContent, text: message.querySelector('p').textContent, requests };
}

describe('devices: server-emitted codes reach the error modal', () => {
    it.each([
        ['deleteDevice', 'DELETE', ''],
        ['revokeDevice', 'PUT', '/revoke'],
        ['resumeDevice', 'PUT', '/resume'],
        ['renameDevice', 'POST', '/rename'],
    ])('%s shows the error code supplied by the server', async (action, method, suffix) => {
        const { requests, text } = await deviceFailure(action, { error: 'rejected', code: 'OMT-D102' }, action === 'renameDevice' ? 409 : 500);
        expect(requests).toEqual([[method, '/api/v1/user/devices/d1' + suffix]]);
        expect(text).toContain(D102_LINE);
    });

    it('a failure without a server code shows the original detail alone', async () => {
        const { text } = await deviceFailure('deleteDevice', { error: 'failed to delete device' });
        expect(text).toContain('failed to delete device');
        expect(text).not.toMatch(/OMT-[A-Z][0-9]{3}/);
    });

    it('the offline rename message also shows the server code', async () => {
        const { title, text } = await deviceFailure('renameDevice', { error: 'device offline', code: 'OMT-X101' }, 409);
        expect(title).toBe('Cannot rename');
        expect(text).toContain('The device is offline');
        expect(text).toContain('OMT-X101 — Unexpected server error.');
    });
});

const C101_LINE = 'OMT-C101 — Could not create the terminal session on the device.';
const createPath = '/api/v1/terminal/sessions';

async function failingSessionCreate(status, data) {
    const device = { device_id: 'dev-1', client_key: 'ck1', client_os: 'linux' };
    const session = { id: 's1', device_id: device.device_id };
    const rig = await sessionHttp([device], [session]);
    rig.routes.set('POST ' + createPath, [response => replyJson(response, data, status)]);
    await rig.app.fetchSessions();
    return rig;
}

describe('sessions: quick-create failure carries OMT-C101', () => {
    it('a failed create shows the C101 line (local scenario fallback)', async () => {
        const { app, document } = await failingSessionCreate(500, { error: 'nope' });
        await app.createSessionOnDeviceOf('s1');
        const text = document.querySelector('#_msgOk').closest('.modal-content').querySelector('p').textContent;
        expect(text).toContain('nope');
        expect(text).toContain(C101_LINE);
    });

    it('shows the server code when the server returns a different code', async () => {
        const { app, document } = await failingSessionCreate(500, { error: 'boom', code: 'OMT-X101' });
        await app.createSessionOnDeviceOf('s1');
        const text = document.querySelector('#_msgOk').closest('.modal-content').querySelector('p').textContent;
        expect(text).toContain('OMT-X101 — Unexpected server error.');
        expect(text).not.toContain('OMT-C101');
    });

    it('a 401 opens sign-in and leaves no new terminal or create intent', async () => {
        const { app, document, requests } = await failingSessionCreate(401, { error: 'expired' });
        await expect(app.createSessionOnDeviceOf('s1')).resolves.toBeUndefined();
        await app._fetchProviders();
        expect(requests.filter(request => request.method === 'POST')).toHaveLength(1);
        expect(document.getElementById('loginUsername')).toBeTruthy();
        expect(document.getElementById('_msgOk')).toBeNull();
        expect(app.terminals).toEqual({});
        expect(app._localCreateMap()).toEqual({});
    });
});

async function runFileOperation(method, args, operation, error) {
    const { app, document, transport } = await fileSession();
    app.fileManagerPath = '/home/u';
    const pending = app[method](...args);
    const prompt = document.getElementById('_promptInput');
    if (prompt) {
        prompt.value = 'entry';
        document.getElementById('_promptOk').click();
    }
    document.getElementById('_cfmYes')?.click();
    await pending;
    const { header } = await readFileOp(app, transport, 0, operation);
    await replyFileOp(app, transport, header.reqId, { op: operation + '_resp', error });
    const dialogs = [...document.querySelectorAll('#_msgOk')]
        .map(button => button.closest('.modal-content').querySelector('p').textContent);
    return { app, document, dialogs, transport };
}

describe('files: device-side op errors carry OMT-F101', () => {
    it.each([
        ['fileMkdir', [], 'file_mkdir', 'permission denied'],
        ['fileNewFile', [], 'file_write', 'read-only fs'],
        ['fileDelete', ['/home/u/a.txt'], 'file_delete', 'device busy'],
        ['fileRename', ['/home/u/a.txt'], 'file_rename', 'name taken'],
        ['fileMove', ['/home/u/a.txt'], 'file_move', 'no such directory'],
    ])('%s shows exactly one F101 line alongside the device error', async (method, args, operation, error) => {
        const { dialogs } = await runFileOperation(method, args, operation, error);
        expect(dialogs).toHaveLength(1);
        expect(dialogs[0]).toContain(error);
        expect(dialogs[0].match(/OMT-F101/g)).toHaveLength(1);
        expect(dialogs[0]).toContain(F101_LINE);
    });

    it('shows F101 when the device cannot list drives', async () => {
        const { dialogs } = await runFileOperation('fileSwitchWindowsDrive', [null, null], 'file_list_drives', 'no drives');
        expect(dialogs).toEqual([`Error: no drives (${F101_LINE})`]);
    });

    it('shows F101 when the device cannot probe a file', async () => {
        const { dialogs, document, transport } = await runFileOperation('fileOpen', ['/home/u/blob.bin', false], 'file_probe', 'no such file');
        expect(dialogs).toEqual([`no such file (${F101_LINE})`]);
        expect(document.getElementById('_cfmYes')).toBeNull();
        expect(transport.frames).toHaveLength(1);
    });

    it('refreshes the listing after a successful mkdir without showing an error', async () => {
        const { app, dialogs, transport } = await runFileOperation('fileMkdir', [], 'file_mkdir', '');
        await readFileOp(app, transport, 1, 'file_list');
        expect(dialogs).toEqual([]);
    });
});

describe('new session dialog errors', () => {
    it.each([[500, 'quota exceeded'], [401, 'expired']])('handles HTTP %i from create', async (status, error) => {
        const { app, document, requests } = await failingSessionCreate(status, { error });
        await app.openNewSessionDialog('', { sessionKind: 'terminal' });
        document.getElementById('newName').value = 'shell';
        const errorBox = document.getElementById('newSessionError');
        await app.createSession(document.querySelector('[data-new-session-create]'));
        expect(requests.filter(request => request.method === 'POST').map(({ path, body }) => [path, body.device_id]))
            .toEqual([[createPath, 'dev-1']]);
        if (status === 500) {
            expect(errorBox.style.display).toBe('block');
            expect(errorBox.textContent).toContain(error);
            expect(errorBox.textContent).toContain(C101_LINE);
        } else {
            await app._fetchProviders();
            expect(document.getElementById('loginUsername')).toBeTruthy();
            expect(errorBox.style.display).toBe('none');
            expect(errorBox.textContent).toBe('');
        }
        expect(app.terminals).toEqual({});
        expect(app._localCreateMap()).toEqual({});
    });
});

describe('api() errors stay consumable by the rawMessage matchers', () => {
    it('a real api() stale-rev rejection is still recognised by the rename retry gates', async () => {
        const body = '{"error":"signed_meta rejected (stored_rev: 41 != 40)"}';
        const { app } = await apiErrorResponse(body, { status: 409, statusMessage: 'Conflict' });
        const err = await app.api('PUT', '/api/v1/user/devices/d1/rename').catch(e => e);
        expect(err.omtCode).toBeUndefined();

        expect(app._isSignedMetaStaleRevError(err)).toBe(true);
        expect(app._sessionRenameStoredRevFromError(err)).toBe(41);
    });
});

describe('settings: omta update-check failure carries OMT-U101', () => {
    function openUpdateStatus(invoke) {
        const { app, document } = appDom();
        app._omtaUpdateBridge = () => invoke;
        document.body.insertAdjacentHTML('beforeend', app._renderOmtaUpdatePanel());
        return { app, document, status: document.getElementById('settOmtaStatus') };
    }

    it('shows U101 when both the probe and combined check fail', async () => {
        const { app, status } = openUpdateStatus(async () => { throw new Error('bridge unavailable'); });
        await app._checkOmtaUpdate(null);
        expect(status.classList.contains('error')).toBe(true);
        expect(status.textContent).toContain('bridge unavailable');
        expect(status.textContent).toContain('OMT-U101 — Checking for omta updates failed.');
    });

    it.each([true, false])('shows the update result after accepting the download: %s', async accept => {
        const commands = [];
        const { app, document, status } = openUpdateStatus(async cmd => {
            commands.push(cmd);
            if (cmd === 'omta_update_probe') return { state: 'available', current_version: '1', latest_version: '2' };
            throw new Error('download failed');
        });
        const check = app._checkOmtaUpdate(null);
        const button = accept ? '_cfmYes' : '_cfmNo';
        await expect.poll(() => document.getElementById(button), { timeout: 2000 }).toBeTruthy();
        document.getElementById(button).click();
        await check;
        if (accept) {
            expect(status.classList.contains('error')).toBe(true);
            expect(status.textContent).toContain('download failed');
            expect(status.textContent).toContain('OMT-U101 — Checking for omta updates failed.');
            expect(commands).toEqual(['omta_update_probe', 'omta_update_check']);
        } else {
            expect(status.classList.contains('error')).toBe(false);
            expect(status.textContent).not.toMatch(/OMT-[A-Z][0-9]{3}/);
            expect(commands).toEqual(['omta_update_probe']);
        }
    });
});
