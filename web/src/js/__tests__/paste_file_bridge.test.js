// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import * as pasteFile from '../paste_file.js';
import { fragmentClass, readSource } from './helpers/source.js';
import { terminal } from './helpers/terminal.js';
import { appDom } from './helpers/app_dom.js';

const device = fragmentClass(readSource('js/devices.js'), readSource('js/downloads.js')).prototype;

beforeEach(() => {
    document.body.replaceChildren();
    vi.stubGlobal('__omtPasteFile', pasteFile);
});

afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    vi.useRealTimers();
});

function setClipboardApi(clipboard) {
    vi.stubGlobal('navigator', { clipboard });
}

function makeHarness(overrides = {}) {
    return Object.assign(Object.create(terminal), {
        _deviceSupportsPasteImage: device._deviceSupportsPasteImage,
        _compareVersions: device._compareVersions,
        _pasteDirsBySession: null,
        _pasteActiveBySession: new Set(),
        _fileSend: vi.fn(),
        _sendInput: vi.fn((_sid, _data, _ws, onSettled) => onSettled(true)),
        terminals: {},
        showTermToast: vi.fn(),
        async _waitForPasteConnection(entry) {
            if (entry.ws?.readyState === WebSocket.OPEN) return entry.ws;
            this.showTermToast('disconnected');
            return null;
        },
        // Per-device source: sessions map to devices; the default enabled
        // here makes the bridge tests exercise the upload path. The gating
        // tests override this or swap the session table.
        sessions: [{ id: 'sess-1', device_id: 'dev-1' }],
        // Explicit array = "already loaded" — _ensurePasteDevicesLoaded is a
        // no-op unless a test opts into the lazy-load behavior.
        allDevices: [{ id: 'dev-1', client_os: 'linux', client_version: '3.54.0' }],
        _pasteFileEnabledForDevice: vi.fn().mockReturnValue(true),
        _terminalT: (key, vars) => key + (vars ? ':' + JSON.stringify(vars) : ''),
    }, overrides);
}

function clipboardData(items) {
    return { items, files: [] };
}

function fileItem(name, type = 'application/octet-stream') {
    const file = { name, type, size: 42 };
    return { kind: 'file', type, getAsFile: () => file };
}

function imageItem(type = 'image/png') {
    return fileItem('unknown', type);
}

function openEntry(bracketedPaste = false) {
    return {
        sessionId: 'sess-1',
        ws: { readyState: WebSocket.OPEN },
        term: { modes: { bracketedPasteMode: bracketedPaste } },
    };
}

describe('_handleTerminalPasteFiles claim policy', () => {
    it('claims a file-carrying paste and hands it to the confirm flow', async () => {
        const harness = makeHarness({
            _confirmAndPasteFiles: vi.fn().mockResolvedValue(undefined),
        });
        const claimed = harness._handleTerminalPasteFiles(
            'sess-1', openEntry(true), clipboardData([fileItem('report.pdf')]),
        );
        expect(claimed).toBe(true);
        expect(harness._confirmAndPasteFiles).toHaveBeenCalledWith(
            expect.objectContaining({ sessionId: 'sess-1' }),
            expect.arrayContaining([expect.objectContaining({ mime: 'application/octet-stream' })]),
            {},
        );
        await vi.waitUntil(() => !harness._pasteActiveBySession.has('sess-1'), { interval: 1 });
    });

    it('does not claim text pastes', () => {
        const harness = makeHarness();
        const claimed = harness._handleTerminalPasteFiles(
            'sess-1',
            openEntry(),
            clipboardData([{ kind: 'string', type: 'text/plain', getAsFile: () => null }]),
        );
        expect(claimed).toBe(false);
        expect(harness._sendInput).not.toHaveBeenCalled();
    });

    it('does not claim file pastes while the device is gated off', () => {
        const harness = makeHarness({ _pasteFileEnabledForDevice: vi.fn().mockReturnValue(false) });
        const claimed = harness._handleTerminalPasteFiles(
            'sess-1', openEntry(), clipboardData([fileItem('report.pdf')]),
        );
        expect(claimed).toBe(false);
        expect(harness._sendInput).not.toHaveBeenCalled();
        expect(harness.showTermToast).not.toHaveBeenCalled();
    });
});

describe('file-paste gate', () => {
    it('defaults to OFF for an unknown session or a device-less session', () => {
        const harness = makeHarness();
        expect(harness._pasteFileEnabledForSession('no-such-session')).toBe(false);
        expect(harness._pasteFileEnabledForSession(undefined)).toBe(false);
        harness.sessions = [{ id: 'sess-1' }];
        expect(harness._pasteFileEnabledForSession('sess-1')).toBe(false);
    });

    it('gates per device: one device on, another off', () => {
        const harness = makeHarness({
            sessions: [
                { id: 'sess-on', device_id: 'dev-on' },
                { id: 'sess-off', device_id: 'dev-off' },
            ],
        });
        harness._pasteFileEnabledForDevice = vi.fn((deviceId) => deviceId === 'dev-on');
        expect(harness._pasteFileEnabledForSession('sess-on')).toBe(true);
        expect(harness._pasteFileEnabledForSession('sess-off')).toBe(false);
    });

    it('does not read the host clipboard while the device is gated off', async () => {
        setClipboardApi({ readText: vi.fn().mockResolvedValue('') });
        const reader = vi.fn().mockResolvedValue({ type: 'image/png' });
        const bridge = vi.fn();
        const harness = makeHarness({
            _pasteFileEnabledForDevice: vi.fn().mockReturnValue(false),
            _readClipboardImageFile: reader,
        });
        harness._pasteClipboardFiles = bridge;
        await harness._pasteFilesFromHostClipboard(openEntry());
        expect(reader).not.toHaveBeenCalled();
        expect(bridge).not.toHaveBeenCalled();
    });

    it('rechecks the device preference after an asynchronous clipboard read', async () => {
        setClipboardApi({ readText: async () => '' });
        const app = makeHarness({
            _readClipboardImageFile: vi.fn(async () => {
                app._pasteFileEnabledForDevice.mockReturnValue(false);
                return { type: 'image/png' };
            }),
            _confirmAndPasteFiles: vi.fn(),
        });
        await app._pasteFilesFromHostClipboard(openEntry());
        expect(app._readClipboardImageFile).toHaveBeenCalledTimes(1);
        expect(app._pasteFileEnabledForDevice).toHaveBeenCalledTimes(2);
        expect(app._confirmAndPasteFiles).not.toHaveBeenCalled();
    });

    it('skips the gate for explicit menu gestures (opts.gated = false)', async () => {
        const harness = makeHarness({ _pasteFileEnabledForDevice: vi.fn().mockReturnValue(false) });
        const confirm = vi.fn().mockResolvedValue(undefined);
        harness._confirmAndPasteFiles = confirm;
        harness._pasteClipboardFiles(openEntry(), [{ file: { name: 'a.pdf' }, mime: 'application/pdf' }], { gated: false });
        expect(confirm).toHaveBeenCalledTimes(1);
        await vi.waitUntil(() => !harness._pasteActiveBySession.has('sess-1'), { interval: 1 });
        expect(harness._pasteFileEnabledForDevice).not.toHaveBeenCalled();
    });

    it('keeps the per-device preference independent of the retired global toggle', () => {
        const settingsSrc = readSource('js/settings.js');
        expect(settingsSrc).not.toContain('async _setPasteImage(el)');
        expect(settingsSrc).not.toContain('omt_paste_image_enabled');
        expect(settingsSrc).not.toContain('legacyPasteImageNotice');
    });
});

describe('terminal clipboard keyboard handling', () => {
    function openWithKeyboard(userAgent, enabled = true) {
        vi.stubGlobal('navigator', { userAgent });
        vi.stubGlobal('__omtReadClipboardImage', vi.fn());
        const el = document.createElement('div');
        const listeners = vi.spyOn(el, 'addEventListener');
        const term = { attachCustomKeyEventHandler: vi.fn() };
        const hostRead = vi.fn().mockResolvedValue(undefined);
        terminal._afterTerminalRuntimeOpen.call({
            _initLongPressSelection() {},
            _initDesktopSelectionMenu() {},
            _initSelectionCopyKeys() {},
            _handleTerminalPasteFiles: () => false,
            _pasteFileEnabledForSession: () => enabled,
            _pasteFilesFromHostClipboard: hostRead,
        }, { sessionId: 'session', term, el });
        const onKey = term.attachCustomKeyEventHandler.mock.calls[0][0];
        // jsdom cannot synthesize a trusted paste event. Drive the installed capture handler.
        const paste = listeners.mock.calls.find(([type]) => type === 'paste')[1];
        return { onKey, paste, hostRead };
    }

    it.each([true, false])('hands Ctrl+V back to the browser only when enabled (%s)', enabled => {
        const { onKey, hostRead } = openWithKeyboard('X11 AppleWebKit/537 Chrome/121', enabled);
        const key = { type: 'keydown', key: 'v', ctrlKey: true };
        expect(onKey(key)).toBe(!enabled);
        expect(onKey({ ...key, type: 'keyup' })).toBe(true);
        expect(onKey({ ...key, key: 'x' })).toBe(true);
        expect(onKey({ ...key, shiftKey: true })).toBe(true);
        expect(hostRead).not.toHaveBeenCalled();
    });

    it('handles Linux Ctrl+Shift+V and an empty paste event with one host request', async () => {
        const { onKey, paste, hostRead } = openWithKeyboard('X11 Linux AppleWebKit/605.1.15');
        const empty = { isTrusted: true, clipboardData: { getData: () => '' } };
        expect(onKey({ type: 'keydown', key: 'V', ctrlKey: true, shiftKey: true })).toBe(false);
        paste(empty);
        expect(hostRead).toHaveBeenCalledTimes(1);
        await hostRead.mock.results[0].value;
        paste({ ...empty, isTrusted: false });
        paste({ ...empty, clipboardData: { getData: () => 'text' } });
        expect(hostRead).toHaveBeenCalledTimes(1);
        paste(empty);
        expect(hostRead).toHaveBeenCalledTimes(2);
        await hostRead.mock.results[1].value;
    });
});

describe('_pasteFilesFromHostClipboard (WebKitGTK keydown path)', () => {
    it('bridges an image-only clipboard through the claim path', async () => {
        setClipboardApi({ readText: vi.fn().mockResolvedValue('') });
        const file = { type: 'image/png' };
        const bridge = vi.fn();
        const harness = makeHarness({ _readClipboardImageFile: vi.fn().mockResolvedValue(file) });
        harness._pasteClipboardFiles = bridge;
        const entry = openEntry();
        await harness._pasteFilesFromHostClipboard(entry);
        expect(bridge).toHaveBeenCalledWith(entry, [{ file, mime: 'image/png' }]);
    });

    it('leaves text-bearing clipboards to the native paste', async () => {
        setClipboardApi({ readText: vi.fn().mockResolvedValue('some text') });
        const reader = vi.fn().mockResolvedValue({ type: 'image/png' });
        const harness = makeHarness({ _readClipboardImageFile: reader });
        await harness._pasteFilesFromHostClipboard(openEntry());
        expect(reader).not.toHaveBeenCalled();
    });

    it('does nothing when the clipboard carries no image', async () => {
        setClipboardApi({ readText: vi.fn().mockResolvedValue('') });
        const bridge = vi.fn();
        const harness = makeHarness({ _readClipboardImageFile: vi.fn().mockResolvedValue(null) });
        harness._pasteClipboardFiles = bridge;
        await harness._pasteFilesFromHostClipboard(openEntry());
        expect(bridge).not.toHaveBeenCalled();
    });

    it('still reads the image when readText is denied', async () => {
        setClipboardApi({ readText: vi.fn().mockRejectedValue(new Error('denied')) });
        const bridge = vi.fn();
        const harness = makeHarness({
            _readClipboardImageFile: vi.fn().mockResolvedValue({ type: 'image/png' }),
        });
        harness._pasteClipboardFiles = bridge;
        await harness._pasteFilesFromHostClipboard(openEntry());
        expect(bridge).toHaveBeenCalled();
    });
});

describe('_readClipboardImageFile', () => {
    const PNG_B64 = 'iVBORw0KGgo='; // enough bytes to prove decoding, not a real png

    it('prefers the async clipboard API when it yields an image', async () => {
        const blob = { size: 7 };
        setClipboardApi({
            read: vi.fn().mockResolvedValue([
                { types: ['text/plain'], getType: vi.fn() },
                { types: ['image/png'], getType: vi.fn().mockResolvedValue(blob) },
            ]),
        });
        const harness = makeHarness();
        const file = await harness._readClipboardImageFile();
        expect(file).toBeInstanceOf(File);
        expect(file.type).toBe('image/png');
    });

    it('falls back to omtn clipboard_read_image when the web API cannot', async () => {
        setClipboardApi({ read: vi.fn().mockRejectedValue(new Error('unsupported')) });
        const invoke = vi.fn().mockResolvedValue({ mime: 'image/png', data_base64: PNG_B64 });
        globalThis.window.__TAURI__ = { core: { invoke } };
        try {
            const harness = makeHarness();
            const file = await harness._readClipboardImageFile();
            expect(file).toBeInstanceOf(File);
            expect(file.type).toBe('image/png');
            expect(file.size).toBeGreaterThan(0);
            expect(invoke).toHaveBeenCalledWith('clipboard_read_image');
        } finally {
            delete globalThis.window.__TAURI__;
        }
    });

    it('returns null when neither reader yields an image', async () => {
        setClipboardApi({ read: vi.fn().mockResolvedValue([]) });
        const invoke = vi.fn().mockResolvedValue(null);
        globalThis.window.__TAURI__ = { core: { invoke } };
        try {
            const harness = makeHarness();
            expect(await harness._readClipboardImageFile()).toBeNull();
        } finally {
            delete globalThis.window.__TAURI__;
        }
    });
});

describe('per-session inputbox drafts', () => {
    it('saves, restores and resizes a draft', () => {
        const { app, document } = appDom();
        const input = document.getElementById('oiTextarea');
        input.value = 'draft for A';
        app._saveInputboxDraft('A');
        expect(app._inputboxDrafts.A).toBe('draft for A');
        input.value = '';
        app._restoreInputboxDraft('A');
        expect(input.value).toBe('draft for A');
        expect(input.style.height).toBe('56px');
    });

    it('keeps a separate draft per session', () => {
        const { app, document } = appDom();
        const input = document.getElementById('oiTextarea');
        input.value = 'A text';
        app._saveInputboxDraft('A');
        app._restoreInputboxDraft('B');
        expect(input.value).toBe('');
        input.value = 'B text';
        app._saveInputboxDraft('B');
        app._restoreInputboxDraft('A');
        expect(input.value).toBe('A text');
        app._restoreInputboxDraft('B');
        expect(input.value).toBe('B text');
    });

    it('restores an emptied draft as empty', () => {
        const { app, document } = appDom();
        const input = document.getElementById('oiTextarea');
        input.value = 'sent';
        app._saveInputboxDraft('A');
        input.value = '';
        app._saveInputboxDraft('A');
        app._restoreInputboxDraft('A');
        expect(input.value).toBe('');
    });

    it('ignores null session ids', () => {
        const { app, document } = appDom();
        expect(() => {
            app._saveInputboxDraft(null);
            app._restoreInputboxDraft(null);
        }).not.toThrow();
        expect(document.getElementById('oiTextarea').value).toBe('');
    });

    it('connectTerminal saves the outgoing and restores the incoming draft', () => {
        // Wiring guard: the switch path must keep drafts per session.
        const connectSrc = terminal.connectTerminal.toString();
        const saveIdx = connectSrc.indexOf('this._saveInputboxDraft(previousSessionId)');
        const restoreIdx = connectSrc.indexOf('this._restoreInputboxDraft(sessionId)');
        expect(saveIdx).toBeGreaterThan(-1);
        expect(restoreIdx).toBeGreaterThan(-1);
        expect(restoreIdx).toBeGreaterThan(saveIdx);
    });
});

describe('nav-dropdown Paste File wiring', () => {
    it('opens paste for the navigation target and closes the dropdown', () => {
        const body = new DOMParser().parseFromString(readSource('body.html'), 'text/html');
        const item = body.querySelector('#navDropdown #pasteFileMenuItem');
        expect(item).not.toBeNull();
        expect(item.dataset.act).toBe('paste-file');
        expect(body.querySelector('#headerMenu [data-act="paste-file"]')).toBeNull();
        const app = {
            currentSessionId: 'active',
            _navSessionId: 'target',
            _activateNavTarget(sid) { this.currentSessionId = sid; },
            pasteFileFromMenu: vi.fn(function () { return this.currentSessionId; }),
            closeNavDropdown: vi.fn(),
        };
        const actions = fragmentClass(readSource('js/app.js')).prototype._dataActBody.call(app);
        actions.click[item.dataset.act](item);
        expect(app.pasteFileFromMenu).toHaveReturnedWith('target');
        expect(app.closeNavDropdown).toHaveBeenCalledOnce();
    });

});

describe('device-list lazy load (fresh page never opened the Devices tab)', () => {
    it.each([true, false])('resumes clipboard paste only for enabled devices (enabled=%s)', async enabled => {
        const app = makeHarness({
            allDevices: null,
            _pasteClipboardFiles: vi.fn(),
            _pasteFileEnabledForDevice: id => enabled && app.allDevices?.some(device => device.id === id),
            fetchAllDevices: vi.fn(async () => {
                app.allDevices = [{ id: 'dev-1', client_os: 'linux' }];
            }),
        });
        const load = vi.spyOn(app, '_ensurePasteDevicesLoaded');
        const entry = openEntry(true);
        expect(app._handleTerminalPasteFiles('sess-1', entry, clipboardData([fileItem('a.txt')]))).toBe(true);
        await load.mock.results[0].value;
        expect(app.fetchAllDevices).toHaveBeenCalledTimes(1);
        expect(app._pasteClipboardFiles).toHaveBeenCalledTimes(enabled ? 1 : 0);
        if (enabled) expect(app._pasteClipboardFiles.mock.calls[0][0]).toBe(entry);
    });

    it.each([
        ['3.54.0', true],
        ['3.50.0', true],
        ['3.49.9', false],
    ])('opens the picker synchronously and checks device support once %s arrives', async (version, supported) => {
        const devices = Promise.withResolvers();
        const completed = Promise.withResolvers();
        const entry = openEntry();
        const app = makeHarness({
            currentSessionId: 'sess-1',
            terminals: { 'sess-1': entry },
            allDevices: null,
            fetchAllDevices: vi.fn(async () => { app.allDevices = await devices.promise; }),
            _pasteClipboardFiles: vi.fn(completed.resolve),
            showTermToast: vi.fn(completed.resolve),
        });
        const click = vi.spyOn(HTMLInputElement.prototype, 'click').mockImplementation(() => {});
        const menu = app.pasteFileFromMenu();
        expect(click).toHaveBeenCalledTimes(1);
        const input = click.mock.contexts[0];
        expect(input.type).toBe('file');
        expect(app.fetchAllDevices).toHaveBeenCalledTimes(1);
        expect(app._pasteClipboardFiles).not.toHaveBeenCalled();
        const picked = { name: 'a.txt', type: 'text/plain' };
        Object.defineProperty(input, 'files', { value: [picked] });
        input.dispatchEvent(new Event('change'));
        expect(input.isConnected).toBe(false);
        expect(app._pasteClipboardFiles).not.toHaveBeenCalled();
        devices.resolve([{ id: 'dev-1', client_version: version }]);
        await Promise.all([menu, completed.promise]);
        if (supported) {
            expect(app._pasteClipboardFiles).toHaveBeenCalledExactlyOnceWith(
                entry, [{ file: picked, mime: 'text/plain' }], { gated: false },
            );
            expect(app.showTermToast).not.toHaveBeenCalled();
        } else {
            expect(app.showTermToast).toHaveBeenCalledWith(expect.stringContaining(version), 6000);
            expect(app._pasteClipboardFiles).not.toHaveBeenCalled();
        }
    });
});
