// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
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

function makeApp(shellInfo, isMobile = false) {
    const method = extractMethod(appSource, '\n    _syncMobileLandscapeHeader()');
    expect(method).not.toBeNull();
    const App = new Function(`
        return class App {
            constructor() {
                this._shellInfo = ${JSON.stringify(shellInfo)};
                this.isMobile = ${JSON.stringify(isMobile)};
                this.currentSessionId = null;
                this.isNarrowViewport = () => false;
            }
            ${method.trim()}
        };
    `)();
    return new App();
}

function setupHeader() {
    document.body.innerHTML = `
        <div id="headerControls"></div>
        <span id="sessionLabel"></span>
        <span id="sessionLabelMobile"></span>
        <div id="desktopChordShortcuts"></div>
        <button id="freezeBtn"></button>
        <button id="desktopNavBtn"></button>
        <button id="viewTabTerminal"></button>
        <button id="viewTabFiles"></button>
        <div id="filesView" style="display:none"></div>
    `;
}

describe('desktop shell header shortcuts', () => {
    it.each(['windows', 'macos'])('hides browser chord buttons in omtn-desktop on %s', (platform) => {
        setupHeader();
        const app = makeApp({
            contract_version: 1,
            platform,
            desktop_shell: true,
            native_shortcut_bridge: true,
        });

        app._syncMobileLandscapeHeader();

        expect(document.getElementById('desktopChordShortcuts').style.display).toBe('none');
    });

    it('keeps chord buttons in a desktop browser where the browser intercepts the keys', () => {
        setupHeader();
        const app = makeApp(null);

        app._syncMobileLandscapeHeader();

        expect(document.getElementById('desktopChordShortcuts').style.display).toBe('flex');
    });
});

describe('Files and Terminal header buttons', () => {
    it('shows only Files when it opens as a floating window', () => {
        setupHeader();
        const app = makeApp({ desktop_shell: true });
        app._filesPanelAvailable = () => true;
        app._syncMobileLandscapeHeader();
        expect(document.getElementById('viewTabFiles').hidden).toBe(false);
        expect(document.getElementById('viewTabTerminal').hidden).toBe(true);
    });

    it('shows only the button that leads to the other page on a narrow layout', () => {
        setupHeader();
        const app = makeApp({}, true);
        app.isNarrowViewport = () => true;
        const terminal = document.getElementById('viewTabTerminal');
        const files = document.getElementById('viewTabFiles');
        app._syncMobileLandscapeHeader();
        expect(files.hidden).toBe(false);
        expect(terminal.hidden).toBe(true);
        document.getElementById('filesView').style.display = 'flex';
        app._syncMobileLandscapeHeader();
        expect(files.hidden).toBe(true);
        expect(terminal.hidden).toBe(false);
    });
});
