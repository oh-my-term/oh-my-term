// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { buildRemoteDebugCommandHandlers } from '../remote_debug.js';

describe('remote debug terminal interaction trace', () => {
    afterEach(() => {
        document.body.innerHTML = '';
        vi.restoreAllMocks();
    });

    it('records event outcomes and terminal state without terminal text', async () => {
        const terminalElement = document.createElement('div');
        terminalElement.className = 'xterm';
        document.body.appendChild(terminalElement);
        let selectionListener = null;
        const selectionDisposable = { dispose: vi.fn() };
        const term = {
            element: terminalElement,
            hasSelection: vi.fn(() => true),
            getSelection: vi.fn(() => 'private terminal text'),
            onSelectionChange: vi.fn((listener) => {
                selectionListener = listener;
                return selectionDisposable;
            }),
            modes: { mouseTrackingMode: 'vt200' },
            buffer: { active: { type: 'alternate', viewportY: 0, baseY: 0 } },
        };
        const handlers = buildRemoteDebugCommandHandlers({
            app: {
                currentSessionId: 'sid',
                terminals: { sid: { sessionId: 'sid', term, el: terminalElement } },
            },
        });

        const started = await handlers.startTerminalInteractionTrace({ sessionId: 'sid', capacity: 32 });
        expect(started).toMatchObject({ started: true, active: true, sessionId: 'sid', capacity: 32 });

        terminalElement.dispatchEvent(new MouseEvent('mousemove', {
            bubbles: true,
            cancelable: true,
            buttons: 0,
            clientX: 10,
            clientY: 30,
        }));

        terminalElement.addEventListener('contextmenu', (event) => {
            event.preventDefault();
            const menu = document.createElement('div');
            menu.id = 'terminalSelectionMenu';
            menu.dataset.desktop = '1';
            document.body.appendChild(menu);
        });
        terminalElement.dispatchEvent(new MouseEvent('contextmenu', {
            bubbles: true,
            cancelable: true,
            button: 2,
            clientX: 12,
            clientY: 34,
        }));
        selectionListener();
        await new Promise((resolve) => setTimeout(resolve, 0));

        const dumped = await handlers.dumpTerminalInteractionTrace();
        expect(dumped.entries).toEqual(expect.arrayContaining([
            expect.objectContaining({
                kind: 'dom-event',
                eventType: 'mousemove',
                target: 'terminal',
                buttons: 0,
                clientX: 10,
                clientY: 30,
            }),
            expect.objectContaining({
                kind: 'dom-event',
                eventType: 'contextmenu',
                target: 'terminal',
                defaultPrevented: true,
                button: 2,
                clientX: 12,
                clientY: 34,
                selectionLength: 21,
                selectionMenuVisible: true,
                selectionMenuDesktop: true,
                bufferType: 'alternate',
                mouseTrackingMode: 'vt200',
            }),
            expect.objectContaining({ kind: 'xterm-selection-change' }),
        ]));
        expect(JSON.stringify(dumped)).not.toContain('private terminal text');

        const stopped = await handlers.stopTerminalInteractionTrace();
        expect(stopped.active).toBe(false);
        expect(selectionDisposable.dispose).toHaveBeenCalledOnce();
    });

    it('rejects unattached sessions and stops the previous trace on restart', async () => {
        const terminalElement = document.createElement('div');
        document.body.appendChild(terminalElement);
        const firstDisposable = { dispose: vi.fn() };
        const term = {
            element: terminalElement,
            onSelectionChange: vi.fn(() => firstDisposable),
            buffer: { active: { type: 'normal', viewportY: 2, baseY: 4 } },
        };
        const handlers = buildRemoteDebugCommandHandlers({
            app: {
                currentSessionId: 'sid',
                terminals: { sid: { sessionId: 'sid', term, el: terminalElement } },
            },
        });

        expect(await handlers.startTerminalInteractionTrace({ sessionId: 'missing' }))
            .toMatchObject({ started: false, reason: 'terminal session not attached' });
        await handlers.startTerminalInteractionTrace({ sessionId: 'sid' });
        await handlers.startTerminalInteractionTrace({ sessionId: 'sid' });
        expect(firstDisposable.dispose).toHaveBeenCalledTimes(1);
        await handlers.stopTerminalInteractionTrace();
    });
});
