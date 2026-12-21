// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { readSource, fragmentClass } from './helpers/source.js';
import { sessionMethods } from './helpers/sessions.js';

const terminalMethods = fragmentClass(readSource('js/terminal.js')).prototype;
const sidebarMethods = fragmentClass(readSource('js/sidebar.js')).prototype;
const sessionsSrc = readSource('js/sessions.js');

describe('ACP mount race prevention and xterm-to-ACP reconciliation', () => {
    beforeEach(() => {
        document.body.innerHTML = '<div id="terminal"></div><div id="terminalPlaceholder"></div>';
        localStorage.clear();
    });

    afterEach(() => {
        delete window.__omtAcpView;
        delete window.__omtTerminalRuntime;
    });

    it('mounts AcpSessionView via _peekLocalCreate when this.sessions temporarily misses the new ACP row', async () => {
        const acpCtors = [];
        class FakeAcpSessionView {
            constructor(el, opts) {
                this.el = el;
                this.opts = opts;
                this.ensureCacheHydrated = vi.fn(async () => {});
                this.destroy = vi.fn();
                this.handleRawOutput = vi.fn();
                acpCtors.push(this);
            }
        }
        window.__omtAcpView = { AcpSessionView: FakeAcpSessionView };
        const createXtermRuntime = vi.fn(() => {
            throw new Error('must not create xterm runtime for ACP local create');
        });
        window.__omtTerminalRuntime = { createTerminalSessionRuntime: createXtermRuntime };

        const sid = 'dev-1~acp-new-1';
        const app = Object.assign(Object.create(terminalMethods), {
            sessions: [], // Simulates fetchSessions() race dropping the just-reserved row
            terminals: {},
            allDevices: [{ id: 'dev-1', llm_providers: [{ id: 'p1', name: 'P1', protocol: 'anthropic' }] }],
            _deviceLlmProviders: new Map([['dev-1', [{ id: 'p1', name: 'P1', protocol: 'anthropic' }]]]),
            _peekLocalCreate: sessionMethods._peekLocalCreate,
            _registerLocalCreate: sessionMethods._registerLocalCreate,
            _localCreateMap: sessionMethods._localCreateMap,
            _llmProviderMatchesAgent: () => true,
            t: (k) => k,
        });
        app._registerLocalCreate(sid, {
            cmd: '__omt_acp__',
            args: JSON.stringify({
                v: 1,
                agent_id: 'claude',
                permission_mode: 'yolo',
                yolo: true,
                provider_id: 'p1',
            }),
            cwd: '/workspace/project',
            name: 'project',
            deviceId: 'dev-1',
        });

        const entry = app._getOrCreateTerminal(sid);

        expect(createXtermRuntime).not.toHaveBeenCalled();
        expect(entry.isAcp).toBe(true);
        expect(acpCtors).toHaveLength(1);
        expect(acpCtors[0].opts.session).toMatchObject({
            id: sid,
            session_kind: 'acp',
            device_id: 'dev-1',
            agent_id: 'claude',
            cwd: '/workspace/project',
            name: 'project',
            permission_mode: 'yolo',
            yolo: true,
            provider_id: 'p1',
        });
        expect(acpCtors[0].opts.availableProviders).toHaveLength(1);
        expect(acpCtors[0].opts.onBrowseDir).toEqual(expect.any(Function));
        app._deviceViewerTarget = deviceId => ({ deviceId });
        app._requestDeviceCatalog = vi.fn().mockResolvedValue({ acp_repair: 'repaired' });
        await expect(acpCtors[0].opts.repairAdapter()).resolves.toBe('repaired');
        expect(app._requestDeviceCatalog).toHaveBeenCalledWith({ deviceId: 'dev-1' }, {
            op: 'repair_acp_adapter', agent_id: 'claude',
        });
        app._launchAcpAdapterInstallerFromSession = vi.fn();

        acpCtors[0].opts.installAdapter({ useMirror: true });
        expect(app._launchAcpAdapterInstallerFromSession).toHaveBeenCalledWith(expect.objectContaining({
            deviceId: 'dev-1', agentId: 'claude', useMirror: true,
        }));
        // Local create skips IndexedDB cache hydration for brand-new sessions
        expect(acpCtors[0].ensureCacheHydrated).not.toHaveBeenCalled();
    });

    it('upgrades an existing misclassified xterm entry to AcpSessionView in _getOrCreateTerminal', () => {
        const acpCtors = [];
        class FakeAcpSessionView {
            constructor(el, opts) {
                this.el = el;
                this.opts = opts;
                this.ensureCacheHydrated = vi.fn(async () => {});
                this.destroy = vi.fn();
                acpCtors.push(this);
            }
        }
        window.__omtAcpView = { AcpSessionView: FakeAcpSessionView };

        const sid = 'dev-1~acp-race';
        const destroyed = [];
        const app = Object.assign(Object.create(terminalMethods), {
            sessions: [{ id: sid, device_id: 'dev-1', session_kind: 'acp', agent_id: 'claude', name: 'project' }],
            terminals: {
                [sid]: {
                    sessionId: sid,
                    el: document.createElement('div'),
                    ws: { readyState: 1 },
                    term: { write: vi.fn(), dispose: vi.fn() },
                },
            },
            _destroyTerminal: vi.fn((id) => {
                destroyed.push(id);
                delete app.terminals[id];
            }),
            t: (k) => k,
        });

        const entry = app._getOrCreateTerminal(sid);

        expect(destroyed).toEqual([sid]);
        expect(entry.isAcp).toBe(true);
        expect(app.terminals[sid]).toBe(entry);
        expect(acpCtors).toHaveLength(1);
    });

    it('reconciles active, split-pane, and background misclassified xterm entries when ACP metadata arrives', () => {
        class FakeAcpSessionView {}
        window.__omtAcpView = { AcpSessionView: FakeAcpSessionView };

        // 1. Active normal-view session -> destroy xterm and reconnect as ACP
        const activeSid = 'dev-1~active-acp';
        const connectCalls = [];
        const activeApp = Object.assign(Object.create(terminalMethods), {
            currentSessionId: activeSid,
            sessions: [{ id: activeSid, session_kind: 'acp', agent_id: 'claude' }],
            terminals: { [activeSid]: { sessionId: activeSid, ws: { readyState: 1 } } },
            _destroyTerminal: vi.fn((id) => { delete activeApp.terminals[id]; }),
            connectTerminal: vi.fn((id) => { connectCalls.push(id); }),
        });
        expect(activeApp._reconcileAcpTerminalEntry(activeSid)).toBe(true);
        expect(activeApp._destroyTerminal).toHaveBeenCalledWith(activeSid);
        expect(connectCalls).toEqual([activeSid]);

        // 2. Split-view pane -> destroy xterm and reopen via _splitOpen
        const splitSid = 'dev-1~split-acp';
        const fakePane = { sid: splitSid, terminal: document.createElement('div') };
        const splitApp = Object.assign(Object.create(terminalMethods), {
            currentSessionId: splitSid,
            _splitView: { panes: new Map([[splitSid, fakePane]]) },
            _splitPane: (id) => (id === splitSid ? fakePane : null),
            _splitOpen: vi.fn(),
            sessions: [{ id: splitSid, session_kind: 'acp', agent_id: 'claude' }],
            terminals: { [splitSid]: { sessionId: splitSid, ws: { readyState: 1 } } },
            _destroyTerminal: vi.fn((id) => { delete splitApp.terminals[id]; }),
            connectTerminal: vi.fn(),
        });
        expect(splitApp._reconcileAcpTerminalEntry(splitSid)).toBe(true);
        expect(splitApp._destroyTerminal).toHaveBeenCalledWith(splitSid);
        expect(splitApp._splitOpen).toHaveBeenCalledWith(fakePane);
        expect(splitApp.connectTerminal).not.toHaveBeenCalled();

        // 3. Background session -> destroy xterm only (no focus hijack)
        const bgSid = 'dev-1~bg-acp';
        const bgApp = Object.assign(Object.create(terminalMethods), {
            currentSessionId: 'dev-1~other',
            sessions: [{ id: bgSid, session_kind: 'acp', agent_id: 'claude' }],
            terminals: { [bgSid]: { sessionId: bgSid, ws: { readyState: 1 } } },
            _destroyTerminal: vi.fn((id) => { delete bgApp.terminals[id]; }),
            connectTerminal: vi.fn(),
        });
        expect(bgApp._reconcileAcpTerminalEntry(bgSid)).toBe(true);
        expect(bgApp._destroyTerminal).toHaveBeenCalledWith(bgSid);
        expect(bgApp.connectTerminal).not.toHaveBeenCalled();

        // 4. Already-ACP entry -> no-op
        const okApp = Object.assign(Object.create(terminalMethods), {
            currentSessionId: activeSid,
            sessions: [{ id: activeSid, session_kind: 'acp', agent_id: 'claude' }],
            terminals: { [activeSid]: { sessionId: activeSid, isAcp: true } },
            _destroyTerminal: vi.fn(),
        });
        expect(okApp._reconcileAcpTerminalEntry(activeSid)).toBe(false);
        expect(okApp._destroyTerminal).not.toHaveBeenCalled();
    });

    it('triggers reconciliation from _applyDeviceCatalogPush and fetchSessions when session_kind=acp arrives', async () => {
        const sid = 'dev-1~late-acp';
        const reconciled = [];
        const app = Object.assign(Object.create(sessionMethods), {
            sessions: [],
            terminals: { [sid]: { sessionId: sid, ws: { readyState: 1 } } },
            _reconcileAcpTerminalEntry: vi.fn((id) => {
                reconciled.push(id);
                app.terminals[id] = { sessionId: id, isAcp: true };
                return true;
            }),
            _syncCatalogDeviceName: vi.fn(),
            _saveSyncedDeviceMeta: vi.fn(),
            _applyDeviceAcpPolicyMeta: vi.fn(),
            _markDeviceLive: vi.fn(),
            renderSessionList: vi.fn(),
            applyTerminalTheme: vi.fn(),
        });

        app._applyDeviceCatalogPush(
            { deviceId: 'dev-1', target: { deviceId: 'dev-1', name: 'dev-1' } },
            {
                device_name: 'dev-1',
                sessions: [{
                    id: 'late-acp',
                    name: 'project',
                    status: 'running',
                    session_kind: 'acp',
                    agent_id: 'claude',
                    created_ms: 1000,
                    updated_ms: 2000,
                }],
            },
        );
        expect(reconciled).toEqual([sid]);

        // Also test fetchSessions path
        const sid2 = 'dev-1~fetch-acp';
        const reconciled2 = [];
        const fetchApp = Object.assign(Object.create(sessionMethods), {
            sessions: [],
            terminals: { [sid2]: { sessionId: sid2, ws: { readyState: 1 } } },
            api: vi.fn(async () => [{
                id: sid2,
                device_id: 'dev-1',
                name: 'project',
                status: 'running',
                session_kind: 'acp',
                agent_id: 'claude',
            }]),
            _seedSessionSignedNames: vi.fn(async () => {}),
            _persistDeadSessionState: vi.fn(),
            _reconcileAcpTerminalEntry: vi.fn((id) => {
                reconciled2.push(id);
                return true;
            }),
            _syncPrefsFromServer: vi.fn(async () => {}),
            renderSessionList: vi.fn(),
            applyTerminalTheme: vi.fn(),
        });
        await fetchApp.fetchSessions();
        expect(reconciled2).toEqual([sid2]);
    });

    it('connectTerminal does not early-return on an open misclassified xterm entry for an ACP session', () => {
        class FakeAcpSessionView {
            constructor() {
                this.ensureCacheHydrated = vi.fn(async () => {});
                this.destroy = vi.fn();
            }
        }
        window.__omtAcpView = { AcpSessionView: FakeAcpSessionView };
        const sid = 'dev-1~reclick-acp';
        const openWs = vi.fn();
        const app = Object.assign(Object.create(terminalMethods), {
            currentSessionId: sid,
            sessions: [{ id: sid, device_id: 'dev-1', session_kind: 'acp', agent_id: 'claude', name: 'project', status: 'running' }],
            terminals: {
                [sid]: {
                    sessionId: sid,
                    el: document.createElement('div'),
                    ws: { readyState: WebSocket.OPEN },
                    wsConfirmed: true,
                    term: { focus: vi.fn(), dispose: vi.fn() },
                    fitAddon: { fit: vi.fn() },
                },
            },
            isNarrowViewport: () => false,
            _logObserverDiagnostic: vi.fn(),
            _updateInputboxVisibility: vi.fn(),
            _updateSoftKeyboardVisibility: vi.fn(),
            _updateAutoScrollIndicator: vi.fn(),
            _emitCdpEvent: vi.fn(),
            renderSessionList: vi.fn(),
            _shouldShowSessionLoading: () => false,
            _resetSessionLoading: vi.fn(),
            _getFilesInstance: () => null,
            switchView: vi.fn(),
            _requestTerminalFit: vi.fn(),
            setSessionLabel: vi.fn(),
            _persistDeadSessionState: vi.fn(),
            _showDeadSessionOverlay: () => false,
            _destroyTerminal: vi.fn((id) => { delete app.terminals[id]; }),
            _openSessionWS: openWs,
            t: (k) => k,
        });

        app.connectTerminal(sid);

        expect(app._destroyTerminal).toHaveBeenCalledWith(sid);
        expect(app.terminals[sid]?.isAcp).toBe(true);
        expect(openWs).toHaveBeenCalledWith(sid);
    });

    it('clears mux.lastCatalogRaw on mutating catalog RPC and recognizes _peekLocalCreate in _isAcpSession', () => {
        expect(sessionsSrc).toMatch(/else if \(pending\.operation\)\s*\{\s*mux\.lastCatalogAt = 0;\s*mux\.lastCatalogRaw = null;/);

        const sid = 'dev-1~sidebar-acp';
        const app = Object.assign(Object.create(sidebarMethods), {
            sessions: [],
            terminals: {},
            _peekLocalCreate: () => ({ cmd: '__omt_acp__' }),
        });
        expect(app._isAcpSession(sid)).toBe(true);
    });

    it('dispatches ACP sync immediately without waiting for PTY resize confirmation or refreshCount cap', async () => {
        vi.useFakeTimers();
        try {
            const sid = 'dev-1~acp-fast-sync';
            const sentFrames = [];
            const scheduleHistorySync = vi.fn();
            const sendHistorySync = vi.fn(async (sendFn) => sendFn({ op: 'sync', after_seq: 12, history_page_size: 96, sync_request_id: '1' }));
            const ws = { readyState: WebSocket.OPEN };
            const entry = {
                sessionId: sid,
                isAcp: true,
                ws,
                e2eReady: true,
                humanAttachPending: true,
                attachSnapshotRefreshCount: 2,
                term: { cols: 80, rows: 24 },
                acpView: {
                    isCacheHydrated: () => true,
                    hasSettledHistory: () => false,
                    sendHistorySync,
                    scheduleHistorySync,
                },
            };
            const sendResize = vi.fn(() => true);
            const app = Object.assign(Object.create(terminalMethods), {
                terminals: { [sid]: entry },
                _recordTerminalOperation: vi.fn(),
                _omtcSupportsPtyResizeConfirmation: () => true,
                _sendResize: sendResize,
                _sendTerminalInputFrame: vi.fn((_sid, payload, _ws, onSettled) => {
                    sentFrames.push(JSON.parse(payload));
                    onSettled?.(true);
                    return true;
                }),
                _syncSessionLoadingVisibility: vi.fn(),
                _appendSessionLoadingStep: vi.fn(),
                _terminalT: (k) => k,
            });

            app._scheduleAttachSnapshotRefresh(sid, entry, 'session-key');
            await vi.advanceTimersByTimeAsync(100);

            expect(sendResize).not.toHaveBeenCalled();
            expect(entry.attachSnapshotResizeTarget).toBeUndefined();
            expect(sendHistorySync).toHaveBeenCalledTimes(1);
            expect(sentFrames).toEqual([{ op: 'sync', after_seq: 12, history_page_size: 96, sync_request_id: '1' }]);
            expect(scheduleHistorySync).not.toHaveBeenCalled();

            // When encrypted send settles false, ACP schedules a retry instead of silently dropping.
            app._sendTerminalInputFrame = vi.fn((_sid, _payload, _ws, onSettled) => {
                onSettled?.(false);
                return true;
            });
            app._sendAttachSnapshotRefresh(sid, entry, 'retry-check', 3);
            await vi.advanceTimersByTimeAsync(0);
            expect(scheduleHistorySync).toHaveBeenCalledTimes(1);
        } finally {
            vi.useRealTimers();
        }
    });
});
