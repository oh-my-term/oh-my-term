import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const sessionsSrc = readSource('js/sessions.js');
const terminalSrc = readSource('js/terminal.js');
const styles = readSource('styles.css');
const i18nSrc = readSource('js/i18n.js');

// `lost` is the reconciled zombie-session state: the PTY vanished without a
// normal exit. It must be visually distinct from `exited` everywhere and must
// not demand a close confirmation (there is nothing left to confirm).
describe('lost session UI state', () => {
    it('renders a dedicated status dot and tag for lost sessions', () => {
        expect(sessionsSrc).toMatch(/s\.status === 'lost' \? 'status-lost'/);
        expect(sessionsSrc).toMatch(/session-lost-tag/);
        expect(styles).toMatch(/\.status-lost\s*\{/);
        expect(styles).toMatch(/\.session-lost-tag\s*\{/);
        // Theme-aware: light theme must override the lost colors too.
        expect(styles).toMatch(/body\.theme-light \.status-lost/);
    });

    it('has lost wording in i18n (list tag + overlay + close hint)', () => {
        for (const key of ['session_lost_tag', 'session_lost_hint',
            'overlay_session_lost_title', 'overlay_session_lost_body', 'overlay_session_lost_advice']) {
            expect(i18nSrc).toContain(`${key}:`);
        }
    });

    it('terminal treats a lost status frame as a dead session with its own overlay', () => {
        expect(terminalSrc).toMatch(/msg\.status === 'lost'/);
        expect(terminalSrc).toMatch(/deadSessionKind = 'lost'/);
        // Overlay spec picks the lost prefix both from live state and listed state.
        expect(terminalSrc).toMatch(/prefix: 'overlay_session_lost'/);
        expect(terminalSrc).toMatch(/listedSession\?\.status === 'lost'/);
    });

    it('closing a lost session skips confirmation like an exited one', () => {
        expect(sessionsSrc).toMatch(/session\.status === 'exited' \|\| session\.status === 'lost'/);
    });

    it('dead-session overlay offers OK + New session instead of Close', () => {
        const bodySrc = readSource('body.html');
        const appSrc = readSource('js/app.js');
        expect(bodySrc).toContain('id="overlayOkBtn" data-overlay-button="acknowledge" class="modal-btn primary" data-act="close-overlay" data-i18n="ok"');
        expect(bodySrc).toContain('id="overlayNewSessionBtn" data-overlay-button="new" class="modal-btn primary" data-act="overlay-new-session" data-i18n="new_session"');
        // ended (covers ended + lost) shows OK + New session; the plain
        // Close survives only for the e2e-security failure mode.
        expect(styles).toContain('.connection-overlay[data-mode="ended"] [data-overlay-button="acknowledge"] { display: inline-flex; }');
        expect(styles).toContain('.connection-overlay[data-mode="ended"] [data-overlay-button="new"] { display: inline-flex; }');
        expect(styles).not.toContain('[data-mode="ended"] [data-overlay-button="close"]');
        expect(styles).toContain('[data-mode="e2e-failed-security"]) [data-overlay-button="close"] { display: inline-flex; }');
        // New session quick-creates on the dead session's device.
        expect(appSrc).toMatch(/'overlay-new-session'[\s\S]*?createSessionOnDeviceOf/);
    });
});
