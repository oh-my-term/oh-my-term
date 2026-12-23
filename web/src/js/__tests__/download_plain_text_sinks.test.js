// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

// showToast() and textContent are plain-text sinks. Passing them tHtml()
// output shows the entities literally: "can't" became "can&#39;t" and a
// path like "R&D" became "R&amp;D".
const downloadsSource = readSource('js/downloads.js');
const filesSource = readSource('js/files.js');
const { t, tHtml } = createOmtI18n(OMT_I18N_DICTIONARIES, { navigator: { language: 'en' } });

describe('download and saved-file messages in plain-text sinks', () => {
    it('shows a native failure message verbatim in the installer progress line', () => {
        const Downloads = fragmentClass(downloadsSource);
        const app = Object.assign(new Downloads(), { t, tHtml });
        const wrap = document.createElement('div');
        wrap.innerHTML = '<div class="download-modal-progress-text"></div>';

        app._updateInstallerProgress(wrap, { state: 'failed', error: `can't write "C:\\R&D\\<new>"` });

        expect(wrap.querySelector('.download-modal-progress-text').textContent)
            .toBe(`Download or verification failed: can't write "C:\\R&D\\<new>"`);
    });

    it('never hands escaped translations to showToast or textContent', () => {
        const escapedToSink = /(?:showToast\(\s*|textContent\s*=\s*)this\.\w*[tT]Html\(/;
        expect(downloadsSource).not.toMatch(escapedToSink);
        expect(filesSource).not.toMatch(escapedToSink);
    });
});
