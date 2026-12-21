// @vitest-environment jsdom
import { afterEach, describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const source = readFileSync(join(dirname(fileURLToPath(import.meta.url)), '../utils.js'), 'utf8');

afterEach(() => { document.body.replaceChildren(); });

describe('confirmation keyboard navigation', () => {
    it('focuses cancel, traps Tab in both directions and restores the invoking control', async () => {
        const app = new Function('return new class {' + source + '}')();
        const trigger = document.createElement('button');
        document.body.append(trigger);
        trigger.focus();
        const response = app.showConfirm('Remove?', 'This changes state');
        const cancel = document.getElementById('_cfmNo');
        const confirm = document.getElementById('_cfmYes');
        expect(document.querySelector('[role="dialog"]').getAttribute('aria-modal')).toBe('true');
        expect(document.activeElement).toBe(cancel);
        cancel.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, bubbles: true, cancelable: true }));
        expect(document.activeElement).toBe(confirm);
        confirm.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }));
        expect(document.activeElement).toBe(cancel);
        cancel.click();
        await expect(response).resolves.toBe(false);
        expect(document.activeElement).toBe(trigger);
    });
});
