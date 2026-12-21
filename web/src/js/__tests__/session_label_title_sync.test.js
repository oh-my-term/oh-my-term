// @vitest-environment jsdom
import { describe, it, expect, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';

const appSource = readSource('js/app.js');

function extractMethod(src, signature) {
    const start = src.indexOf(signature);
    if (start < 0) return null;
    let i = src.indexOf('{', start);
    let depth = 0;
    for (; i < src.length; i++) {
        const ch = src[i];
        if (ch === '{') depth++;
        else if (ch === '}') {
            depth--;
            if (depth === 0) return src.slice(start, i + 1);
        }
    }
    return null;
}

function loadHarness() {
    const method = extractMethod(appSource, 'setSessionLabel(text)');
    expect(method).not.toBeNull();
    const src = `
        class Harness {
            constructor() {
                this.syncCalls = 0;
            }
            _syncMobileLandscapeHeader() {
                this.syncCalls++;
            }
            ${method}
        }
        return new Harness();
    `;
    return new Function(src)();
}

describe('setSessionLabel title sync', () => {
    beforeEach(() => {
        document.body.innerHTML = `
            <span id="sessionLabel"></span>
            <span id="sessionLabelMobile"></span>
            <span id="menuSessionLabel"></span>
        `;
        document.title = 'Oh My Term';
    });

    it('updates the browser title together with the visible session labels', () => {
        const app = loadHarness();

        app.setSessionLabel('build shell [Alpha]');

        expect(document.getElementById('sessionLabel').textContent).toBe('build shell [Alpha]');
        expect(document.getElementById('sessionLabelMobile').textContent).toBe('build shell [Alpha]');
        expect(document.getElementById('menuSessionLabel').textContent).toBe('build shell [Alpha]');
        expect(document.title).toBe('build shell [Alpha]');
        expect(app.syncCalls).toBe(1);
    });

    it('restores the default page title when the session label is cleared', () => {
        const app = loadHarness();

        app.setSessionLabel('build shell [Alpha]');
        app.setSessionLabel('');

        expect(document.getElementById('sessionLabel').textContent).toBe('');
        expect(document.getElementById('sessionLabelMobile').textContent).toBe('');
        expect(document.getElementById('menuSessionLabel').textContent).toBe('—');
        expect(document.title).toBe('Oh My Term');
        expect(app.syncCalls).toBe(2);
    });
});
