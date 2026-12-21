import { describe, it, expect, vi } from 'vitest';
import { terminal, termSrc } from './helpers/terminal.js';

describe('observer recovery', () => {
    it('routes observer hello/replay control frames in the websocket message path', () => {
        expect(termSrc).toMatch(/TYPE_OBSERVER_HELLO_ACK/);
        expect(termSrc).toMatch(/TYPE_OBSERVER_REPLAY_DONE/);
        expect(termSrc).toMatch(/_sendObserverHello\(/);
        expect(termSrc).toMatch(/_ackObserverFrameSeq\(sessionId,\s*entry,\s*ws,\s*header\.seq\)/);
    });

    it('summarizes observer diagnostics without exposing resume token contents', () => {
        const observerDiagnosticState = terminal._observerDiagnosticState;
        const app = {
            currentSessionId: 'sid-current',
            terminals: { 'sid-1': {}, 'sid-2': {} },
            _ensureObserverDiagnosticsPageId: vi.fn(() => 'page-test'),
        };
        const entry = {
            observer: {
                channelId: 'chan-1234567890',
                resumeToken: Uint8Array.from([1, 2, 3]),
                lastAckedSeq: 42,
                connectionEpoch: 7,
                sessionEpochHint: 9,
                resumeResult: 'replay',
                helloPending: true,
                replayDone: false,
            },
            reconnectAttempt: 3,
            reconnectAttemptActive: true,
            wsConfirmed: false,
            e2eStatus: 'pending',
            e2eReady: false,
        };

        const state = observerDiagnosticState.call(app, 'sid-1', entry, {
            event: 'observer_hello_send',
            reason: 'reconnect',
        });

        expect(state).toEqual({
            pageInstanceId: 'page-test',
            event: 'observer_hello_send',
            reason: 'reconnect',
            sessionId: 'sid-1',
            currentSessionId: 'sid-current',
            terminalCount: 2,
            hasChannelId: true,
            channelIdSuffix: '34567890',
            hasResumeToken: true,
            lastAckedSeq: 42,
            connectionEpoch: 7,
            sessionEpochHint: 9,
            resumeResult: 'replay',
            helloPending: true,
            replayDone: false,
            reconnectAttempt: 3,
            reconnectAttemptActive: true,
            wsConfirmed: false,
            e2eStatus: 'pending',
            e2eReady: false,
        });
    });

    it('logs observer hello diagnostics before sending a fresh channel attach', () => {
        const sendObserverHello = terminal._sendObserverHello;
        const app = {
            _terminalT: (key) => key,
            _Proto: {
                ObserverHelloBody: {
                    create: (body) => body,
                    encode: (body) => ({ finish: () => body }),
                },
                MsgType: {
                    TYPE_OBSERVER_HELLO: 99,
                },
            },
            _appendSessionLoadingStep: vi.fn(),
            _sendFrame: vi.fn(),
            _syncSessionLoadingVisibility: vi.fn(),
            _logObserverDiagnostic: vi.fn(),
        };
        const entry = {
            observer: {
                lastAckedSeq: 0,
            },
            reconnectAttempt: 4,
        };
        const ws = { readyState: 1 };

        sendObserverHello.call(app, 'sid-1', entry, ws, 22);

        expect(app._logObserverDiagnostic).toHaveBeenCalledWith(
            'observer_hello_send',
            'sid-1',
            entry,
            {
                helloMode: 'fresh',
                reconnectAttemptId: 22,
                wsReadyState: 1,
            },
        );
        expect(app._sendFrame).toHaveBeenCalled();
    });

    it('replay resume keeps the existing E2E key but stays pending until a client frame decrypts', () => {
        const handleObserverHelloAck = terminal._handleObserverHelloAck;
        const app = {
            _terminalT: (key) => key,
            _Proto: {
                ObserverResumeResult: {
                    OBSERVER_RESUME_RESULT_FRESH: 1,
                    OBSERVER_RESUME_RESULT_REPLAY: 2,
                    OBSERVER_RESUME_RESULT_SNAPSHOT_REQUIRED: 3,
                    OBSERVER_RESUME_RESULT_REJECTED: 4,
                },
            },
            _e2e: {
                sid: {
                    currentKey: { k: 1 },
                },
            },
            _startSessionCrypto: vi.fn(),
            _scheduleAttachSnapshotRefresh: vi.fn(),
                _armSnapshotRecoveryWatchdog: vi.fn(),
            _appendSessionLoadingStep: vi.fn(),
            _syncSessionLoadingVisibility: vi.fn(() => false),
            _hideOverlay: vi.fn(),
            _shouldIgnoreReconnectOwnedEvent: vi.fn(() => false),
            currentSessionId: 'sid',
        };
        const entry = {
            observer: {
                lastAckedSeq: 7,
            },
            e2eReady: false,
            e2eStatus: 'pending',
        };

        handleObserverHelloAck.call(app, 'sid', entry, { readyState: 1 }, {
            channelId: 'chan-1',
            resumeToken: Uint8Array.from([1, 2, 3]),
            connectionEpoch: 2,
            result: 2,
            replayFromSeq: 8,
            replayToSeq: 9,
        }, null);

        expect(entry.observer.channelId).toBe('chan-1');
        expect(Array.from(entry.observer.resumeToken)).toEqual([1, 2, 3]);
        expect(entry.observer.connectionEpoch).toBe(2);
        expect(entry.observer.resumeResult).toBe('replay');
        expect(entry.e2eReady).toBe(false);
        expect(entry.e2eStatus).toBe('pending');
        expect(app._startSessionCrypto).not.toHaveBeenCalled();
        expect(app._scheduleAttachSnapshotRefresh).not.toHaveBeenCalled();
    });

    it('snapshot_required reuses the existing E2E key, stays pending, and requests a fresh snapshot', () => {
        const handleObserverHelloAck = terminal._handleObserverHelloAck;
        const app = {
            _terminalT: (key) => key,
            _Proto: {
                ObserverResumeResult: {
                    OBSERVER_RESUME_RESULT_FRESH: 1,
                    OBSERVER_RESUME_RESULT_REPLAY: 2,
                    OBSERVER_RESUME_RESULT_SNAPSHOT_REQUIRED: 3,
                    OBSERVER_RESUME_RESULT_REJECTED: 4,
                },
            },
            _e2e: {
                sid: {
                    currentKey: { k: 1 },
                },
            },
            _startSessionCrypto: vi.fn(),
            _scheduleAttachSnapshotRefresh: vi.fn(),
                _armSnapshotRecoveryWatchdog: vi.fn(),
            _appendSessionLoadingStep: vi.fn(),
            _syncSessionLoadingVisibility: vi.fn(() => false),
            _hideOverlay: vi.fn(),
            _shouldIgnoreReconnectOwnedEvent: vi.fn(() => false),
            currentSessionId: 'sid',
        };
        const entry = {
            observer: {
                lastAckedSeq: 7,
            },
            e2eReady: false,
            e2eStatus: 'pending',
        };

        handleObserverHelloAck.call(app, 'sid', entry, { readyState: 1 }, {
            channelId: 'chan-1',
            resumeToken: Uint8Array.from([1, 2, 3]),
            connectionEpoch: 2,
            result: 3,
            replayFromSeq: 0,
            replayToSeq: 0,
        }, null);

        expect(entry.observer.resumeResult).toBe('snapshot_required');
        expect(entry.e2eReady).toBe(false);
        expect(entry.e2eStatus).toBe('pending');
        expect(app._startSessionCrypto).not.toHaveBeenCalled();
        expect(app._scheduleAttachSnapshotRefresh).toHaveBeenCalledWith(
            'sid',
            entry,
            'observer-resume-snapshot',
        );
    });

    it('invalidates confirmed PTY geometry only when observer recovery cannot preserve it', () => {
        const handleObserverHelloAck = terminal._handleObserverHelloAck;
        const cases = [
            { result: 1, expectedResume: 'fresh', invalidates: true },
            { result: 2, expectedResume: 'replay', invalidates: false },
            { result: 3, expectedResume: 'snapshot_required', invalidates: true },
        ];

        for (const testCase of cases) {
            const invalidatePtyGeometry = vi.fn();
            const app = {
                _terminalT: (key) => key,
                _Proto: {
                    ObserverResumeResult: {
                        OBSERVER_RESUME_RESULT_FRESH: 1,
                        OBSERVER_RESUME_RESULT_REPLAY: 2,
                        OBSERVER_RESUME_RESULT_SNAPSHOT_REQUIRED: 3,
                        OBSERVER_RESUME_RESULT_REJECTED: 4,
                    },
                },
                _e2e: { sid: { currentKey: { k: 1 } } },
                _startSessionCrypto: vi.fn(),
                _scheduleAttachSnapshotRefresh: vi.fn(),
                _armSnapshotRecoveryWatchdog: vi.fn(),
                _appendSessionLoadingStep: vi.fn(),
                _syncSessionLoadingVisibility: vi.fn(),
            };
            const entry = {
                observer: { lastAckedSeq: 0 },
                scheduler: { invalidatePtyGeometry },
                e2eReady: false,
                e2eStatus: 'pending',
            };

            handleObserverHelloAck.call(app, 'sid', entry, { readyState: 1 }, {
                channelId: 'chan-1',
                result: testCase.result,
                replayFromSeq: 1,
                replayToSeq: testCase.result === 2 ? 1 : 0,
            }, null);

            expect(entry.observer.resumeResult).toBe(testCase.expectedResume);
            expect(invalidatePtyGeometry).toHaveBeenCalledTimes(testCase.invalidates ? 1 : 0);
        }
    });

    it('marks observer resume ready only after a client-originated encrypted frame succeeds', () => {
        const promoteObserverResumeReady = terminal._promoteObserverResumeReady;
        for (const resumeResult of ['replay', 'snapshot_required']) {
            const app = {
                _terminalT: (key) => key,
                _e2e: {
                    sid: {
                        currentKey: { k: 1 },
                    },
                },
                _appendSessionLoadingStep: vi.fn(),
                _syncSessionLoadingVisibility: vi.fn(() => false),
                _maybeCompleteReconnectAttempt: vi.fn(),
            };
            const entry = {
                observer: {
                    resumeResult,
                    replayDone: true,
                },
                e2eReady: false,
                e2eStatus: 'pending',
                e2eRejectMsg: 'old error',
                e2eRejectMode: 'e2e-failed',
                e2eRejectCopyKey: 'overlay_e2e_failed',
                e2eRejectDetails: { reason: 'old' },
            };

            promoteObserverResumeReady.call(app, 'sid', entry);

            expect(entry.e2eReady).toBe(true);
            expect(entry.e2eStatus).toBe('ready');
            expect(entry.e2eRejectMsg).toBeUndefined();
            expect(entry.e2eRejectMode).toBeUndefined();
            expect(entry.e2eRejectCopyKey).toBeUndefined();
            expect(entry.e2eRejectDetails).toBeUndefined();
            expect(app._appendSessionLoadingStep).toHaveBeenCalledWith('sid', 'overlay_step_observer_restored');
            expect(app._syncSessionLoadingVisibility).toHaveBeenCalledWith('sid', entry);
            expect(app._maybeCompleteReconnectAttempt).toHaveBeenCalledWith('sid', entry);
        }
    });

    it('queries a grant only when recovery did not preserve the direct viewer', () => {
        const promote = terminal._promoteObserverResumeReady;
        const app = {
            _terminalT: key => key,
            _e2e: { sid: { currentKey: {} } },
            _appendSessionLoadingStep: vi.fn(),
            _syncSessionLoadingVisibility: vi.fn(),
            _maybeQueryP2pGrant: vi.fn(),
        };
        const entry = () => ({ observer: { resumeResult: 'replay', replayDone: true } });
        expect(promote.call(app, 'sid', entry(), true)).toBe(true);
        expect(app._maybeQueryP2pGrant).not.toHaveBeenCalled();
        expect(promote.call(app, 'sid', entry())).toBe(true);
        expect(app._maybeQueryP2pGrant).toHaveBeenCalledOnce();
    });

    it('restarts an interrupted attach snapshot after replay resume becomes ready', () => {
        const promoteObserverResumeReady = terminal._promoteObserverResumeReady;
        const app = {
            _terminalT: (key) => key,
            _e2e: { sid: { currentKey: { k: 1 } } },
            _appendSessionLoadingStep: vi.fn(),
            _syncSessionLoadingVisibility: vi.fn(),
            _maybeCompleteReconnectAttempt: vi.fn(),
            _scheduleAttachSnapshotRefresh: vi.fn(),
                _armSnapshotRecoveryWatchdog: vi.fn(),
        };
        const entry = {
            observer: { resumeResult: 'replay', replayDone: true },
            e2eReady: false,
            e2eStatus: 'pending',
            attachSnapshotRecoveryNeeded: true,
        };

        expect(promoteObserverResumeReady.call(app, 'sid', entry)).toBe(true);

        expect(entry.attachSnapshotRecoveryNeeded).toBe(false);
        expect(app._scheduleAttachSnapshotRefresh).toHaveBeenCalledWith(
            'sid',
            entry,
            'observer-replay-recovery',
        );
    });

    it('clears a stale offline latch when the observer resume promotes to ready', () => {
        // 2026-09-21 prod (relay) regression: the device's WS blip set
        // the latch on the old node; after `moved` the page resumes with an
        // EMPTY replay (0..0) so no relayed data frame ever clears it, and
        // the grant's negotiate event then aborted every healthy attempt
        // (connect → resume → grant → disconnected, every 15s, last_acked
        // frozen). The promote is the device answering the rekey on THIS
        // ws — the latch's premise ("relay cannot carry") is dead.
        const promoteObserverResumeReady = terminal._promoteObserverResumeReady;
        const app = {
            _terminalT: (key) => key,
            _e2e: { sid: { currentKey: { k: 1 } } },
            _appendSessionLoadingStep: vi.fn(),
            _syncSessionLoadingVisibility: vi.fn(),
            _maybeCompleteReconnectAttempt: vi.fn(),
        };
        const entry = {
            observer: { resumeResult: 'replay', replayDone: true },
            e2eReady: false,
            e2eStatus: 'pending',
            deviceOffline: true,
        };

        expect(promoteObserverResumeReady.call(app, 'sid', entry)).toBe(true);
        expect(entry.deviceOffline).toBe(false);
    });

    it('maps replay results for both generated proto enum names and local shorthand', () => {
        const handleObserverHelloAck = terminal._handleObserverHelloAck;
        const makeApp = (ObserverResumeResult) => ({
            _terminalT: (key) => key,
            _Proto: { ObserverResumeResult },
            _e2e: {
                sid: {
                    currentKey: { k: 1 },
                },
            },
            _startSessionCrypto: vi.fn(),
            _scheduleAttachSnapshotRefresh: vi.fn(),
                _armSnapshotRecoveryWatchdog: vi.fn(),
            _appendSessionLoadingStep: vi.fn(),
            _syncSessionLoadingVisibility: vi.fn(() => false),
            _hideOverlay: vi.fn(),
            _shouldIgnoreReconnectOwnedEvent: vi.fn(() => false),
            currentSessionId: 'sid',
        });

        const generatedApp = makeApp({
            OBSERVER_RESUME_RESULT_FRESH: 1,
            OBSERVER_RESUME_RESULT_REPLAY: 2,
            OBSERVER_RESUME_RESULT_SNAPSHOT_REQUIRED: 3,
            OBSERVER_RESUME_RESULT_REJECTED: 4,
        });
        const shorthandApp = makeApp({
            FRESH: 1,
            REPLAY: 2,
            SNAPSHOT_REQUIRED: 3,
            REJECTED: 4,
        });
        const generatedEntry = { observer: { lastAckedSeq: 0 }, e2eReady: false, e2eStatus: 'pending' };
        const shorthandEntry = { observer: { lastAckedSeq: 0 }, e2eReady: false, e2eStatus: 'pending' };

        for (const [app, entry, channelId] of [
            [generatedApp, generatedEntry, 'chan-generated'],
            [shorthandApp, shorthandEntry, 'chan-shorthand'],
        ]) {
            handleObserverHelloAck.call(app, 'sid', entry, { readyState: 1 }, {
                channelId,
                resumeToken: Uint8Array.from([1, 2, 3]),
                connectionEpoch: 2,
                result: 2,
                replayFromSeq: 1,
                replayToSeq: 1,
            }, null);
        }

        expect(generatedEntry.observer.resumeResult).toBe('replay');
        expect(shorthandEntry.observer.resumeResult).toBe('replay');
    });
});
