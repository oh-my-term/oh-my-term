// @vitest-environment jsdom
import { describe, it, expect, beforeEach } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';

const { _androidInsetsApply: applyBody, _imePanCursorSurvivesLift: guardBody } =
    fragmentClass(readSource('js/app.js')).prototype;

const PAYLOAD = {
    safeTop: 24, safeLeft: 0, safeRight: 0, safeBottom: 48,
    imeBottom: 800, imeVisible: true,
    terminalBottomGap: 0, isLandscape: false, immersiveLandscape: false,
};

function mountTerminalArea(top = 100, height = 600, lift = 300) {
    document.body.innerHTML = '<div id="app"><div id="mainArea"><div id="terminalArea"><div class="xterm-screen"></div></div></div></div>';
    const area = document.getElementById('terminalArea');
    area.getBoundingClientRect = () => ({
        top: top - (document.body.classList.contains('ime-pan-lift') ? lift : 0),
        height,
    });
    area.firstChild.getBoundingClientRect = area.getBoundingClientRect;
}

function termWith({ cursorY, baseY = 0, viewportY = 0 }) {
    return {
        element: document.getElementById('terminalArea'),
        rows: 30,
        buffer: { active: { cursorY, baseY, viewportY } },
    };
}

beforeEach(() => {
    localStorage.clear();
    document.documentElement.style.cssText = '';
    document.body.className = '';
    mountTerminalArea();
});

describe('pan-lift cursor guard', () => {
    function survives(term, lift = 300) {
        return guardBody.call({
            currentSessionId: 's1',
            terminals: { s1: { term } },
            _imePanLiftOffset: () => 0,
        }, lift);
    }

    it.each([0, 500])('checks top and bottom prompts with %i lines of scrollback', baseY => {
        const bottom = { baseY, viewportY: baseY };
        expect(survives(termWith({ ...bottom, cursorY: 1 }))).toBe(false);
        expect(survives(termWith({ ...bottom, cursorY: 28 }))).toBe(true);
    });

    it('keeps the cursor below the fixed toolbar, using the rendered screen height', () => {
        document.getElementById('mainArea').getBoundingClientRect = () => ({ top: 100 });
        expect(survives(termWith({ cursorY: 14 }))).toBe(false);
        expect(survives(termWith({ cursorY: 15 }))).toBe(true);
        document.querySelector('.xterm-screen').getBoundingClientRect = () => ({ top: 100, height: 480 });
        expect(survives(termWith({ cursorY: 15 }))).toBe(false);
    });

    it('accounts for the viewport offset when reading history', () => {
        expect(survives(termWith({ cursorY: 5, baseY: 500, viewportY: 470 }))).toBe(false);
        const visible = termWith({ cursorY: 5, baseY: 500, viewportY: 490 });
        expect(survives(visible)).toBe(true);
        expect(survives(visible, 500)).toBe(false);
    });

    it('declines a lift without a live session, buffer, row count or screen', () => {
        expect(guardBody.call({}, 300)).toBe(false);
        const term = termWith({ cursorY: 28 });
        expect(survives({ ...term, buffer: null })).toBe(false);
        expect(survives({ ...term, rows: 0 })).toBe(false);
        document.querySelector('.xterm-screen').remove();
        expect(survives(term)).toBe(false);
        expect(guardBody.call({}, 0)).toBe(true);
    });
});

describe('pan-lift decline reruns in resize mode and locks per IME window', () => {
    function makeApp({ cursorTop }) {
        const calls = [];
        const app = {
            currentSessionId: 's1',
            terminals: { s1: { term: termWith({ cursorY: cursorTop, viewportY: 0 }) } },
            _imePanLiftEnabled: () => true,
            _syncTerminalAreaGeometry: () => {},
            _imePanLiftOffset: () => 300,
        };
        app._imePanCursorSurvivesLift = guardBody.bind(app);
        app._androidInsetsApply = (payload, force) => {
            calls.push(force);
            applyBody.call(app, payload, force);
        };
        app._declineCalls = calls;
        return app;
    }

    it('top cursor: pan declines and the body class stays off (resize layout)', () => {
        const app = makeApp({ cursorTop: 1 });
        app._androidInsetsApply(PAYLOAD, false);
        expect(document.body.classList.contains('ime-pan-lift')).toBe(false);
        expect(app._imePanDeclinedIme).toBe(true);
        // the decline reran the apply exactly once in resize mode
        expect(app._declineCalls).toEqual([false, true]);
    });

    it('bottom cursor: pan applies', () => {
        const app = makeApp({ cursorTop: 28 });
        app._androidInsetsApply(PAYLOAD, false);
        expect(document.body.classList.contains('ime-pan-lift')).toBe(true);
        expect(app._declineCalls).toEqual([false]);
    });

    it('a decline locks the IME window even after the cursor moves down', () => {
        const app = makeApp({ cursorTop: 1 });
        app._androidInsetsApply(PAYLOAD, false);
        app.terminals.s1.term = termWith({ cursorY: 28 });
        app._androidInsetsApply(PAYLOAD, false);
        expect(document.body.classList.contains('ime-pan-lift')).toBe(false);
        // IME close clears the lock; the next open re-judges
        applyBody.call(app, { ...PAYLOAD, imeVisible: false, imeBottom: 0 }, false);
        expect(app._imePanDeclinedIme).toBe(false);
    });
});
