// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';
import { sessionMethods } from './helpers/sessions.js';

const devices = fragmentClass(readSource('js/devices.js')).prototype;
const utils = fragmentClass(readSource('js/utils.js')).prototype;

describe('unverified-name badge dialog (#178 R13d follow-up)', () => {
    it('session badge markup carries its own data-act, reason and an svg icon', () => {
        const app = Object.assign(Object.create(sessionMethods), {
            sessions: [],
            escAttr: (v) => String(v).replace(/"/g, '&quot;'),
            escHtml: (v) => String(v),
            _sessionT: (k) => k,
            _sessionDisplayName: () => 'workbench',
            _sessionSignedNameState: () => ({ verified: false, reason: 'bad_sig', value: 'workbench' }),
            _isSessionAttached: () => false,
            _p2p: null,
            _sessionStatusBadges: () => '',
            _tipCopyBtnHtml: () => '<button class="tip-copy-btn">c</button>',
        });
        const html = app._renderSessionItem({
            id: 'sess-1', name: 'workbench', status: 'live', group_name: '',
        });
        expect(html).toContain('data-act="session-unverified-info"');
        expect(html).toContain('data-arg-id="sess-1"');
        expect(html).toContain('data-arg-reason="bad_sig"');
        expect(html).toContain('<svg class="unverified-badge-icon"');
        expect(html).not.toContain('❔'); // raw glyph replaced by the icon
    });

    it('session badge action opens the dialog with the base name and confirm re-signs without the device suffix', async () => {
        const table = sessionMethods._dataActSessions;
        const submit = vi.fn();
        const dialog = vi.fn(() => Promise.resolve('confirm'));
        const app = {
            sessions: [{ id: 'sess-1', name: 'workbench', device_name: 'GPU' }],
            connectTerminal: vi.fn(),
            _sessionBaseName: (s) => s.name, // the stored name WITHOUT " [GPU]"
            showUnverifiedNameDialog: dialog,
            _submitSessionRename: submit,
            toggleGroup: () => {},
        };
        const click = table.call(app).click;
        const el = {
            getAttribute: (k) => ({ 'data-arg-id': 'sess-1', 'data-arg-reason': '' })[k] || null,
        };
        await click['session-unverified-info'](el);
        expect(dialog).toHaveBeenCalledWith('session', '', 'workbench');
        expect(submit).toHaveBeenCalledWith('sess-1', 'workbench'); // no " [GPU]" baked in
        expect(app.connectTerminal).not.toHaveBeenCalled();
    });

    it('_seedSessionSignedNames verifies HTTP-delivered records via ingest instead of seeding unverified', async () => {
        const seed = sessionMethods._seedSessionSignedNames;
        const ingested = [];
        const seeded = [];
        const app = {
            _signedMetaCache: {
                ingest: async (entries, opts) => {
                    for (const e of entries) ingested.push({ e, opts });
                },
                seedRecord: (r) => { seeded.push(r); return true; },
            },
            _verifySignedMetaEntry: async (e) => ({ ok: true }),
            _signedNameEntryFromSession: null, // bound below from the module
        };
        const entryBuilder = sessionMethods._signedNameEntryFromSession;
        app._signedNameEntryFromSession = entryBuilder.bind(app);
        await seed.call(app, [
            { id: 's1', signed_name: { value: 'workbench', rev: 3, issued_at: 1, signer_fp: 'fp', sig_b64: 'AQID' } },
            { id: 's2', signed_name: { value: 'raw', rev: 1 } }, // no sig material
        ]);
        expect(ingested).toHaveLength(1);
        expect(ingested[0].e.scope).toBe('session');
        expect(ingested[0].e.scope_id).toBe('s1');
        expect(typeof ingested[0].opts.verify).toBe('function');
        // the unsigned-material record falls back to a plain seed
        expect(seeded).toHaveLength(1);
        expect(seeded[0].scope_id).toBe('s2');
    });

    it('record_missing: a name verified before but arriving with no record is flagged, never auto-cleared', async () => {
        const seed = sessionMethods._seedSessionSignedNames;
        const seeded = [];
        const app = {
            _signedMetaCache: {
                ingest: async () => {},
                seedRecord: (r) => { seeded.push(r); return true; },
                hasVerifiedHistory: async (scope, id, field) => (id === 's1'), // s1 had a verified floor
            },
            _verifySignedMetaEntry: async () => ({ ok: true }),
        };
        const entryBuilder = sessionMethods._signedNameEntryFromSession;
        app._signedNameEntryFromSession = entryBuilder.bind(app);
        await seed.call(app, [
            { id: 's1', name: 'tampered' },  // record vanished server-side
            { id: 's2', name: 'never-signed' }, // no baseline — stays quiet
        ]);
        const missing = seeded.find(r => r.reason === 'record_missing');
        expect(missing).toBeDefined();
        expect(missing.scope_id).toBe('s1');
        expect(seeded.filter(r => r.reason === 'record_missing')).toHaveLength(1); // s2 not flagged
    });

    it('gesture red line: no automatic path ever calls the signing submit entry points', () => {
        // The ONLY legitimate callers of the signing submits are the rename
        // prompt and the badge dialog's confirm button — both explicit user
        // gestures. Any automatic path (seed/fetch/refresh/ingest) calling
        // them would let a compromised relay launder a forged name into a
        // device-signed one (#178 hard requirement).
        const forbidden = /_submitSessionRename|_submitDeviceRename/;
        for (const method of [
            sessionMethods._seedSessionSignedNames,
            sessionMethods._refreshSessionSignedNameRev,
            sessionMethods.fetchSessions,
            devices._seedDeviceSignedNames,
            devices.fetchAllDevices,
        ]) {
            expect(method).toBeTypeOf('function');
            expect(method.toString(), method.name).not.toMatch(forbidden);
        }
    });

    it('_sessionBaseName excludes the display-only device suffix while _sessionDisplayName keeps it', () => {
        const base = sessionMethods._sessionBaseName;
        const display = sessionMethods._sessionDisplayName;
        const app = Object.create(sessionMethods);
        const session = { id: 'sess-9', name: 'workbench', device_name: 'GPU' };
        expect(base.call(app, session)).toBe('workbench');
        expect(display.call(app, session)).toBe('workbench [GPU]');
    });

    it('device badge action confirm re-signs via _submitDeviceRename', async () => {
        const table = devices._dataActDevices;
        const submit = vi.fn();
        const app = {
            showUnverifiedNameDialog: vi.fn(() => Promise.resolve('confirm')),
            _submitDeviceRename: submit,
        };
        const click = table.call(app).click;
        const el = {
            getAttribute: (k) => ({
                'data-arg-id': 'dev-1',
                'data-arg-name': 'laptop',
                'data-arg-reason': 'no_tofu',
            })[k] || null,
        };
        await click['device-unverified-info'](el);
        expect(app.showUnverifiedNameDialog).toHaveBeenCalledWith('device', 'no_tofu', 'laptop');
        expect(submit).toHaveBeenCalledWith('dev-1', 'laptop');
    });

    it('showUnverifiedNameDialog renders the name row, reason-tiered detail and resolves the choice', async () => {
        const dialog = utils.showUnverifiedNameDialog;
        const messages = {
            unverified_name_title_session: { en: 'Session name is not verified' },
            unverified_name_title_device: { en: 'Device name is not verified' },
            unverified_name_current_label: { en: 'Current name: ' },
            unverified_name_body: { en: 'served by the relay' },
            unverified_name_confirm: { en: 'Confirm & re-sign this name' },
            device_name_unverified_bad_sig: { en: 'signature verification failed' },
            device_name_unverified: { en: 'signature is not verified' },
        };
        const app = {
            t: (k) => (messages[k] ? messages[k].en : k),
            tHtml: (k) => ({ cancel: 'Cancel' })[k] || k,
            escHtml: (v) => String(v),
            _emitCdpEvent: () => {},
        };

        const p = dialog.call(app, 'session', 'bad_sig', 'workbench');
        const modal = document.querySelector('.modal-overlay');
        expect(modal).not.toBeNull();
        expect(modal.innerHTML).toContain('Session name is not verified');
        expect(modal.innerHTML).toContain('unverified-dialog-name');
        expect(modal.querySelector('.unverified-dialog-name').textContent).toBe('Current name: workbench');
        expect(modal.innerHTML).toContain('served by the relay');
        // reason-tiered detail text wins over the generic one
        expect(modal.innerHTML).toContain('signature verification failed');
        expect(modal.innerHTML).toContain('Confirm &amp; re-sign this name');
        modal.querySelector('#_uvConfirm').click();
        await expect(p).resolves.toBe('confirm');

        const p2 = dialog.call(app, 'device', '', 'laptop');
        const modal2 = document.querySelector('.modal-overlay');
        expect(modal2.innerHTML).toContain('Device name is not verified');
        expect(modal2.innerHTML).toContain('signature is not verified');
        modal2.querySelector('#_uvCancel').click();
        await expect(p2).resolves.toBeNull();
    });
});
