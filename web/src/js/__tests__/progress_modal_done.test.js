// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const utilsSource = readSource('js/utils.js');

function loadApp() {
    const src = `
        class Harness {
            escHtml(s) { return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])); }
            ${utilsSource}
        }
        return new Harness();
    `;
    return new Function(src)();
}

describe('showProgress done behavior', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
    });

    it('sticky done keeps the modal open with an explicit close button', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        const progress = app.showProgress('Downloading', { filename: 'a.bin', stickyDone: true });
        progress.update(50, 'halfway', { transferred: 5, total: 10 });
        progress.done('Downloaded a.bin (10 B)', { sticky: true });
        await vi.advanceTimersByTimeAsync(2000);

        const okBtn = document.querySelector('[data-progress-ok]');
        expect(okBtn).toBeTruthy();
        expect(document.body.contains(okBtn)).toBe(true);
        expect(okBtn.textContent).toBe('Close');

        okBtn.click();
        expect(document.querySelector('.modal-overlay')).toBeNull();
        vi.useRealTimers();
    });

    it('non-sticky done auto-closes after 600ms (uploads unchanged)', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        const progress = app.showProgress('Uploading', { filename: 'a.bin' });
        progress.done();
        expect(document.querySelector('.modal-overlay')).toBeTruthy();
        await vi.advanceTimersByTimeAsync(700);
        expect(document.querySelector('.modal-overlay')).toBeNull();
        vi.useRealTimers();
    });
});
