// @vitest-environment jsdom
import { describe, it, expect, beforeAll, vi } from 'vitest';
import { readSource } from './helpers/source.js';

// Tests for showProgress modal helper added to utils.js. Mirrors the
// loading pattern in file_send_name.test.js: stitch the class-body
// fragment into a synthetic class via `new Function(...)` so the test
// exercises the same source the build concatenates into TerminalApp.

const utilsSource = readSource('js/utils.js');

let app;

beforeAll(() => {
    const src = `
        class Harness {
            ${utilsSource}
        }
        return new Harness();
    `;
    app = new Function(src)();
});

describe('showProgress', () => {
    it('renders modal with title, filename, and 0% bar', () => {
        document.body.innerHTML = '';
        const handle = app.showProgress('Uploading', { filename: 'test.bin', totalBytes: 1024 });
        const modal = document.querySelector('.modal-overlay');
        expect(modal).toBeTruthy();
        expect(modal.textContent).toContain('Uploading');
        expect(modal.querySelector('p').textContent).toBe('test.bin');
        expect(modal.querySelector('[data-progress-amount]').textContent).toBe('0 B / 1.0 KB');
        handle.close();
    });

    it('update(percent, status, bytes) drives bar width and transferred/total amount', () => {
        document.body.innerHTML = '';
        const handle = app.showProgress('Downloading', { filename: 'big.bin', totalBytes: 1000000 });
        handle.update(42.345, 'Downloaded 42.35%', { transferred: 512000, total: 1024000 });
        const modal = document.querySelector('.modal-overlay');
        expect(modal.querySelector('[data-progress-amount]').textContent).toBe('500.0 KB / 1000.0 KB');
        expect(modal.querySelector('[data-progress-status]').textContent).toBe('Downloaded 42.35%');
        expect(modal.querySelector('[data-progress-bar]').style.width).toBe('42.35%');
        handle.close();
    });

    it('_formatBytes adapts units up to TB; _formatAmount omits total when unknown', () => {
        expect(app._formatBytes(1023)).toBe('1023 B');
        expect(app._formatBytes(2048)).toBe('2.0 KB');
        expect(app._formatBytes(5 * 1024 * 1024)).toBe('5.00 MB');
        expect(app._formatBytes(3 * 1024 * 1024 * 1024)).toBe('3.00 GB');
        expect(app._formatBytes(2 * 1024 * 1024 * 1024 * 1024)).toBe('2.00 TB');
        // Download before start_resp: total unknown → show transferred only.
        expect(app._formatAmount(2048, 0)).toBe('2.0 KB');
    });

    it('error(message) replaces bar with red error text and shows OK button', () => {
        document.body.innerHTML = '';
        const handle = app.showProgress('Uploading', { filename: 'x.bin', totalBytes: 100 });
        handle.error('Upload timed out');
        const modal = document.querySelector('.modal-overlay');
        expect(modal.textContent).toContain('Upload timed out');
        expect(modal.querySelector('[data-progress-ok]')).toBeTruthy();
    });

    it('done(text) flashes status briefly then auto-closes', () => {
        vi.useFakeTimers();
        try {
            document.body.innerHTML = '';
            const handle = app.showProgress('Uploading', { filename: 'x.bin', totalBytes: 100 });
            handle.done('Done');
            const modal = document.querySelector('.modal-overlay');
            expect(modal.querySelector('[data-progress-status]').textContent).toBe('Done');
            vi.advanceTimersByTime(800);
            expect(document.querySelector('.modal-overlay')).toBeNull();
        } finally {
            vi.useRealTimers();
        }
    });

    it('Cancel button invokes onCancel callback', () => {
        document.body.innerHTML = '';
        let cancelled = false;
        const handle = app.showProgress('Uploading', {
            filename: 'x.bin',
            totalBytes: 100,
            onCancel: () => { cancelled = true; },
        });
        document.querySelector('[data-progress-cancel]').click();
        expect(cancelled).toBe(true);
        expect(document.querySelector('.modal-overlay')).toBeNull();
        // handle reference kept to ensure no stray timer or leak
        void handle;
    });
});
