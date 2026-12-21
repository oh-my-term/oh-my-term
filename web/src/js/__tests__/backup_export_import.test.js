// @vitest-environment jsdom
// Configuration backup / restore (#222): plaintext and encrypted round trips,
// the exclusion boundary (credentials never reach the file, and a hand-made
// file can never smuggle them back in), selective restore, and the rejection
// paths for unknown files.
//
// The real crypto.js primitives are used end to end (HKDF + AES-GCM via
// WebCrypto); only the vendored Argon2id wasm is replaced by a deterministic
// stand-in — crypto_argon2id_kdf.test.js exercises the real wasm.
import { describe, it, expect, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';

const cryptoSource = readSource('js/crypto.js');
const backupSource = readSource('js/backup.js');
// The pin gate deliberately reuses trust.js's decision function and modal, so
// the tests run the real ones (a stub could drift from the AUTH path).
const trustSource = readSource('js/trust.js');

// Deterministic password/salt-sensitive stand-in for the vendored wasm.
function mockArgon2id() {
    return { argon2id: async ({ password, salt }) => {
        const enc = new TextEncoder();
        const key = await crypto.subtle.importKey(
            'raw', enc.encode('omt-test-argon2-mock'),
            { name: 'HMAC', hash: 'SHA-256' }, false, ['sign']);
        const sig = await crypto.subtle.sign('HMAC', key,
            enc.encode(String(password) + '|' + String.fromCharCode(...salt)));
        return new Uint8Array(sig);
    } };
}

function makeApp() {
    globalThis.__omtArgon2id = mockArgon2id();
    const src = `
        class BackupApp {
            constructor() {
                this._promptAnswers = [];
                this._savedFiles = [];
                this._synced = {};
                this._deviceUi = null;
                this._pasteFileOff = null;
                this.showPrompt = async () => (this._promptAnswers.length ? this._promptAnswers.shift() : null);
                this.t = (key, vars) => {
                    if (!vars) return key;
                    return Object.entries(vars).reduce((acc, [k, v]) => acc.split('{' + k + '}').join(String(v)), key);
                };
                this.tHtml = this.t;
                this.escHtml = (value) => String(value).replace(/[&<>"]/g,
                    (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
                this.escAttr = this.escHtml;
                this.settingsTab = () => {};
                this._runExclusiveUiAction = async (key, options, fn) => fn();
                this._syncUserPref = (key, value) => { this._synced[key] = value; };
                this._syncDeviceUiPref = () => { this._synced.device_ui = JSON.parse(localStorage.getItem('terminalDeviceUi')); };
                this._configBackupSaveText = (text, filename) => this._savedFiles.push({ text, filename });
                // Same surface e2e.js gives the pin gate.
                this._isValidKnownHostsDeviceId = (id) => typeof id === 'string' && /^[A-Za-z0-9_-]{1,64}$/.test(id);
                this._knownHostsLoad = () => {
                    try { return JSON.parse(localStorage.getItem('omt_known_hosts') || '{}'); } catch (e) { return {}; }
                };
                this._knownHostsSave = (hosts) => localStorage.setItem('omt_known_hosts', JSON.stringify(hosts));
            }
            ${cryptoSource}
            ${trustSource}
            ${backupSource}
        }
        return new BackupApp();
    `;
    return new Function(src)();
}

function messageText() {
    return document.getElementById('configBackupMsg').textContent;
}

// A File-like object: _configBackupReadFile goes through FileReader.
function backupFile(text, name = 'omt-config-test.json') {
    return new File([text], name, { type: 'application/json' });
}

async function importText(app, text) {
    await app._configBackupImportFileChanged({ target: { files: [backupFile(text)], value: '' } });
}

function seedPreferences() {
    const deviceUi = { deviceOrder: ['dev-1'], deviceGroups: {}, groupOrder: [], collapsed: [], p2pOff: [] };
    localStorage.setItem('theme', 'light');
    localStorage.setItem('omt_lang', 'zh');
    localStorage.setItem('term_font_size', '16');
    localStorage.setItem('terminal_snippets', JSON.stringify([{ id: 1, label: 'deploy', content: 'make dist' }]));
    localStorage.setItem('terminalDeviceUi', JSON.stringify(deviceUi));
    localStorage.setItem('terminalSessionOrder', JSON.stringify(['s2', 's1']));
    return deviceUi;
}

const PIN = {
    fingerprint: 'ed25519:1111111111111111111111111111111111111111111111111111111111111111',
    pubkey_raw_b64: 'AAAA',
    device_name: 'lab',
    hostname: 'lab.pve',
    first_seen: '2026-08-01T00:00:00.000Z',
    last_seen: '2026-08-02T00:00:00.000Z',
    signed: true,
    verification: 'bootstrap',
    verified_at: '2026-08-01T00:00:00.000Z',
};

function seedPins(extra = {}) {
    const hosts = { 'dev-1': { ...PIN }, ...extra };
    localStorage.setItem('omt_known_hosts', JSON.stringify(hosts));
    return hosts;
}

function seedCredentials() {
    localStorage.setItem('omt_identity', JSON.stringify({ public_key: 'ssh-ed25519 AAA', private_key_jwk: { d: 'SEED' } }));
    localStorage.setItem('omt_jwt_token', 'eyJhbGciOi.SECRET.TOKEN');
    localStorage.setItem('omt_agent_profiles', JSON.stringify([{ id: 'p1', extra_headers: { Authorization: 'Bearer sk-live-1' } }]));
    localStorage.setItem('omt_server_url', 'https://omts.example/omt');
    // issue #16 W8-06: which workspace's plugin.js the user enabled — trust in
    // code on disk, not a preference to carry to another browser.
    localStorage.setItem('omt_agent_plugins', JSON.stringify({ v: 2, enabled: { 'aaaaaaaa/review': 'PLUGIN-GRANT-HASH' } }));
}

// The pin gate can open the trust.js TOFU modal; give the click a chance to
// land before asserting.
function tick() {
    return new Promise((resolve) => setTimeout(resolve, 0));
}

beforeEach(() => {
    localStorage.clear();
    document.body.innerHTML = '<div id="configImportPreview" hidden></div>'
        + '<div id="configBackupMsg"></div><div id="configBackupDetail" style="display:none"></div>';
});

describe('settings page wiring', () => {
    it('registers the tab in both nav lists and renders its three blocks', () => {
        const bodyHtml = readSource('body.html');
        expect((bodyHtml.match(/data-arg-tab="backup"/g) || [])).toHaveLength(2);
        const app = makeApp();
        // No duplicate `#configImportPreview` in the document: an ID selector
        // under a duplicate returns the first document match (nwsapi), not the
        // rendered one.
        document.body.innerHTML = '';
        const el = document.createElement('div');
        document.body.appendChild(el);
        app._renderBackupSettings(el);
        expect(el.querySelector('[data-settings-config-export]')).toBeTruthy();
        expect(el.querySelector('[data-act="config-backup-import"]')).toBeTruthy();
        expect(el.querySelector('#configBackupImportFile')).toBeTruthy();
        expect(el.querySelector('#configImportPreview').hasAttribute('hidden')).toBe(true);
        // The file input is a change-driven picker, not a second action button.
        expect(el.querySelector('#configBackupImportFile').getAttribute('accept')).toContain('json');
    });
});

describe('config backup export', () => {
    it('writes a plaintext envelope with the whitelisted keys and none of the credentials', async () => {
        const app = makeApp();
        seedPreferences();
        seedCredentials();
        seedPins();
        app._promptAnswers.push(''); // no password → plaintext

        await app._configBackupExport();

        expect(app._savedFiles).toHaveLength(1);
        const { text, filename } = app._savedFiles[0];
        expect(filename).toMatch(/^omt-config-\d{8}-\d{4}\.json$/);
        const envelope = JSON.parse(text);
        expect(envelope.kind).toBe('omt-config-backup');
        expect(envelope.version).toBe(1);
        expect(envelope.encrypted).toBe(false);
        expect(envelope.sections.appearance.theme).toBe('light');
        expect(envelope.sections.terminal.term_font_size).toBe('16');
        expect(envelope.sections.devices.terminalDeviceUi).toBe(localStorage.getItem('terminalDeviceUi'));
        expect(envelope.sections.sync.terminalSessionOrder).toBe(JSON.stringify(['s2', 's1']));
        // Device pins (public key material) travel with the backup.
        expect(JSON.parse(envelope.sections.devices.omt_known_hosts)['dev-1'].fingerprint).toBe(PIN.fingerprint);
        // Export asserts membership, not just absence-by-luck.
        const exportedKeys = Object.values(envelope.sections).flatMap((body) => Object.keys(body));
        expect(exportedKeys).not.toContain('omt_identity');
        expect(exportedKeys).not.toContain('omt_jwt_token');
        // Neither the key names nor their values may appear anywhere in the file.
        for (const secret of ['omt_identity', 'omt_jwt_token', 'omt_agent_profiles',
            'omt_server_url', 'omt_agent_plugins', 'PLUGIN-GRANT-HASH', 'SEED', 'SECRET.TOKEN', 'sk-live-1', 'private_key_jwk']) {
            expect(text, secret).not.toContain(secret);
        }
        expect(messageText()).toContain('settings_backup_export_done');
    });

    // Per-provider sign-in trust records are keyed by (server, provider), so
    // the key set can only be discovered from storage.
    it('carries per-provider sign-in trust records', async () => {
        const app = makeApp();
        const key = 'omt_oauth_trust:https://omts.example:github';
        const record = JSON.stringify({
            providerId: 'github', providerType: 'github',
            authorizationOrigin: 'https://github.com', authorizationPath: '/login/oauth/authorize',
            clientId: 'cid', redirectUri: 'https://omts.example/auth/callback', responseType: 'code',
            scopes: ['read'], extraParams: [],
        });
        localStorage.setItem(key, record);
        app._promptAnswers.push('');

        await app._configBackupExport();
        const envelope = JSON.parse(app._savedFiles[0].text);
        expect(envelope.sections.oauth[key]).toBe(record);

        localStorage.clear();
        await importText(app, app._savedFiles[0].text);
        await app._configBackupApply();
        expect(localStorage.getItem(key)).toBe(record);
    });

    it('reports an empty backup instead of writing an empty file', async () => {
        const app = makeApp();
        app._promptAnswers.push('');
        await app._configBackupExport();
        expect(app._savedFiles).toHaveLength(0);
        expect(messageText()).toContain('settings_backup_export_empty');
    });

    it('fails loud when the Argon2id wasm is missing (no silent plaintext downgrade)', async () => {
        const app = makeApp();
        seedPreferences();
        app._promptAnswers.push('hunter2');
        delete globalThis.__omtArgon2id;

        await app._configBackupExport();

        expect(app._savedFiles).toHaveLength(0);
        expect(messageText()).toContain('settings_backup_kdf_unavailable');
        // Nothing leaked to a file, and the plaintext never reached the disk.
        expect(localStorage.getItem('theme')).toBe('light');
    });
});

describe('config backup round trip', () => {
    it('restores global and per-device settings after localStorage is wiped', async () => {
        const app = makeApp();
        const deviceUi = seedPreferences();
        app._promptAnswers.push('');
        await app._configBackupExport();
        const { text } = app._savedFiles[0];

        localStorage.clear();
        await importText(app, text);
        expect(messageText()).toContain('settings_backup_import_ready');

        await app._configBackupApply();

        expect(localStorage.getItem('theme')).toBe('light');
        expect(localStorage.getItem('omt_lang')).toBe('zh');
        expect(localStorage.getItem('term_font_size')).toBe('16');
        expect(localStorage.getItem('terminal_snippets')).toBe(JSON.stringify([{ id: 1, label: 'deploy', content: 'make dist' }]));
        expect(JSON.parse(localStorage.getItem('terminalDeviceUi'))).toEqual(deviceUi);
        expect(messageText()).toContain('settings_backup_import_done');
    });

    it('round trips through a password-protected file and rejects a wrong password', async () => {
        const app = makeApp();
        seedPreferences();
        app._promptAnswers.push('hunter2');
        await app._configBackupExport();
        const { text } = app._savedFiles[0];
        const envelope = JSON.parse(text);
        expect(envelope.encrypted).toBe(true);
        expect(envelope.kdf).toBe('argon2id');
        expect(envelope.argon2).toEqual({ m: 19456, t: 2, p: 1 });
        expect(envelope.salt).toBeTruthy();
        expect(envelope.iv).toBeTruthy();
        expect(envelope.ciphertext).toBeTruthy();
        expect(envelope.sections).toBeUndefined();
        // The ciphertext hides the payload: no distinctive config marker is
        // recoverable from the raw bytes (long markers, so a random byte
        // sequence cannot collide).
        const ciphertextBytes = Buffer.from(envelope.ciphertext, 'base64').toString('utf8');
        for (const marker of ['terminal_snippets', 'make dist', 'deviceOrder', 'omt_identity', 'omt_lang']) {
            expect(text, marker).not.toContain(marker);
            expect(ciphertextBytes, marker).not.toContain(marker);
        }

        localStorage.clear();
        localStorage.setItem('term_font_size', '11');
        // Wrong password first: the failure must be clean and change nothing.
        app._promptAnswers.push('wrong-password');
        await importText(app, text);
        expect(messageText()).toContain('settings_backup_import_err_decrypt');
        expect(localStorage.getItem('term_font_size')).toBe('11');
        expect(localStorage.getItem('theme')).toBe(null);

        // Right password restores.
        app._promptAnswers.push('hunter2');
        await importText(app, text);
        expect(messageText()).toContain('settings_backup_import_decrypted');
        await app._configBackupApply();
        expect(localStorage.getItem('theme')).toBe('light');
        expect(localStorage.getItem('term_font_size')).toBe('16');
    });

    it('cancelling the password prompt leaves storage untouched', async () => {
        const app = makeApp();
        seedPreferences();
        app._promptAnswers.push('hunter2');
        await app._configBackupExport();
        const { text } = app._savedFiles[0];

        localStorage.clear();
        app._promptAnswers.push(null); // cancel
        await importText(app, text);
        expect(localStorage.getItem('theme')).toBe(null);
        expect(document.getElementById('configImportPreview').hasAttribute('hidden')).toBe(true);
    });

    // A big snippet set pushes the ciphertext well past the engine's
    // spread-argument limit; _toBase64 must survive it (codex review round-1
    // reproduced "Maximum call stack size exceeded" around 200 KB).
    it('encrypts and restores a large configuration', async () => {
        const app = makeApp();
        seedPreferences();
        const big = 'x'.repeat(300 * 1024);
        localStorage.setItem('terminal_snippets',
            JSON.stringify([{ id: 1, label: 'big', content: big }]));

        app._promptAnswers.push('hunter2');
        await app._configBackupExport();
        const { text } = app._savedFiles[0];
        expect(text.length).toBeGreaterThan(300 * 1024);
        expect(JSON.parse(text).ciphertext).toBeTruthy();

        localStorage.clear();
        app._promptAnswers.push('hunter2');
        await importText(app, text);
        expect(messageText()).toContain('settings_backup_import_decrypted');
        await app._configBackupApply();
        expect(JSON.parse(localStorage.getItem('terminal_snippets'))[0].content).toBe(big);
    });
});

describe('selective restore', () => {
    it('leaves unchecked sections alone', async () => {
        const app = makeApp();
        seedPreferences();
        app._promptAnswers.push('');
        await app._configBackupExport();
        const { text } = app._savedFiles[0];

        localStorage.clear();
        localStorage.setItem('term_font_size', '11'); // local value to keep
        await importText(app, text);

        const rows = [...document.querySelectorAll('#configImportPreview input[type="checkbox"]')];
        expect(rows.length).toBeGreaterThan(1);
        expect(rows.every((box) => box.checked)).toBe(true); // all checked by default
        const terminal = document.querySelector('#configImportPreview input[data-arg-section="terminal"]');
        terminal.checked = false;

        await app._configBackupApply();

        expect(localStorage.getItem('theme')).toBe('light');
        expect(localStorage.getItem('term_font_size')).toBe('11');
    });

    it('refuses an empty selection instead of restoring everything', async () => {
        const app = makeApp();
        seedPreferences();
        app._promptAnswers.push('');
        await app._configBackupExport();
        const { text } = app._savedFiles[0];

        localStorage.clear();
        await importText(app, text);
        for (const box of document.querySelectorAll('#configImportPreview input[type="checkbox"]')) box.checked = false;

        await app._configBackupApply();

        expect(localStorage.getItem('theme')).toBe(null);
        expect(messageText()).toContain('settings_backup_import_nothing_selected');
    });
});

describe('restore pushes synced prefs back to omts', () => {
    it('re-syncs the ordering and device_ui documents through the pending-marker channel', async () => {
        const app = makeApp();
        seedPreferences();
        app._promptAnswers.push('');
        await app._configBackupExport();
        const { text } = app._savedFiles[0];

        localStorage.clear();
        await importText(app, text);
        await app._configBackupApply();

        expect(app._synced.session_order).toEqual(['s2', 's1']);
        expect(app._synced.device_ui).toEqual({ deviceOrder: ['dev-1'], deviceGroups: {}, groupOrder: [], collapsed: [], p2pOff: [] });
    });
});

describe('import rejection paths', () => {
    it('rejects files that are not a config backup', async () => {
        const app = makeApp();
        await importText(app, 'not json at all');
        expect(messageText()).toContain('settings_backup_import_err_json');

        await importText(app, JSON.stringify({ kind: 'omt-identity-backup', version: 1 }));
        expect(messageText()).toContain('settings_backup_import_err_kind');

        await importText(app, JSON.stringify({ kind: 'omt-config-backup', version: 99, sections: {} }));
        expect(messageText()).toContain('settings_backup_import_err_version');
    });

    it('rejects an encrypted envelope with out-of-range KDF parameters', async () => {
        const app = makeApp();
        app._promptAnswers.push('password');
        await importText(app, JSON.stringify({
            kind: 'omt-config-backup', version: 1, encrypted: true,
            kdf: 'argon2id', argon2: { m: 99999999, t: 2, p: 1 },
            salt: 'AAAA', iv: 'AAAA', ciphertext: 'AAAA',
        }));
        expect(messageText()).toContain('settings_backup_import_err_kdf');
    });

    // _recordKdfParams's PBKDF2 branch exists for legacy identity records; a
    // backup envelope claiming an unknown kdf must be rejected outright, not
    // silently reinterpreted as PBKDF2 (codex review round-1).
    it('rejects an unknown KDF name instead of falling back to PBKDF2', async () => {
        const app = makeApp();
        await expect(app._configBackupDecryptPayload({
            kind: 'omt-config-backup', version: 1, encrypted: true,
            kdf: 'unknown', iterations: 210000,
            salt: 'AAAA', iv: 'AAAA', ciphertext: 'AAAA',
        }, 'password')).rejects.toThrow('omt-backup:kdf');
    });

    it('rejects a backup with no restorable setting', async () => {
        const app = makeApp();
        await importText(app, JSON.stringify({ kind: 'omt-config-backup', version: 1, sections: {} }));
        expect(messageText()).toContain('settings_backup_import_err_empty');
    });

    it('ignores unknown sections and keys instead of writing them', async () => {
        const app = makeApp();
        await importText(app, JSON.stringify({
            kind: 'omt-config-backup', version: 1,
            sections: {
                appearance: { theme: 'light', future_theme_knob: 'x' },
                made_up_section: { whatever: 'y' },
            },
        }));
        expect(messageText()).toContain('settings_backup_import_ready');
        await app._configBackupApply();
        expect(localStorage.getItem('theme')).toBe('light');
        expect(localStorage.getItem('future_theme_knob')).toBe(null);
        expect(localStorage.getItem('whatever')).toBe(null);
    });

    // A hand-written file is an untrusted input: the whitelist filter — not the
    // file's own section map — decides what may be written.
    it('never writes credential keys smuggled into a backup file', async () => {
        const app = makeApp();
        const forged = JSON.stringify({
            kind: 'omt-config-backup', version: 1,
            sections: {
                appearance: { theme: 'dark' },
                devices: {
                    omt_identity: '{"private_key_jwk":{"d":"ATTACKER"}}',
                    omt_jwt_token: 'forged.jwt.token',
                    omt_agent_profiles: '[{"extra_headers":{"Authorization":"Bearer forged"}}]',
                    omt_agent_plugins: '{"v":2,"enabled":{"aaaaaaaa/review":"ATTACKER-HASH"}}',
                },
                sync: { omt_server_url: 'https://attacker.example' },
            },
        });
        await importText(app, forged);
        await app._configBackupApply();

        expect(localStorage.getItem('theme')).toBe('dark');
        for (const key of ['omt_identity', 'omt_jwt_token', 'omt_agent_profiles', 'omt_server_url', 'omt_agent_plugins']) {
            expect(localStorage.getItem(key), key).toBe(null);
        }
    });

    // A key is only imported from the section that owns it: pins planted in a
    // foreign section are dropped instead of reaching the pin gate.
    it('ignores a pin placed in a section it does not belong to', async () => {
        const app = makeApp();
        seedPins({ 'dev-1': { ...PIN, fingerprint: 'ed25519:' + 'f'.repeat(64) } });
        const planted = { 'dev-9': { fingerprint: 'ed25519:' + '9'.repeat(64), pubkey_raw_b64: 'AAAA' } };
        await importText(app, JSON.stringify({
            kind: 'omt-config-backup', version: 1,
            sections: { sync: { omt_known_hosts: JSON.stringify(planted) } },
        }));
        await app._configBackupApply();

        const hosts = JSON.parse(localStorage.getItem('omt_known_hosts'));
        expect(hosts['dev-9']).toBeUndefined();
    });
});

describe('device pin gate (known_hosts)', () => {
    async function restorePins(app, importedHosts) {
        const body = { omt_known_hosts: JSON.stringify(importedHosts) };
        return app._configBackupRestoreKnownHosts({ devices: body }, new Set(['devices']), true);
    }

    it('restores a pin this browser has never seen, without asking', async () => {
        const app = makeApp();
        const result = await restorePins(app, { 'dev-1': { ...PIN } });

        expect(result).toMatchObject({ added: 1, refreshed: 0, adopted: 0, rejected: 0, invalid: 0 });
        expect(document.querySelector('[data-dialog="tofu"]')).toBe(null);
        const hosts = JSON.parse(localStorage.getItem('omt_known_hosts'));
        expect(hosts['dev-1'].fingerprint).toBe(PIN.fingerprint);
        expect(hosts['dev-1'].pubkey_raw_b64).toBe('AAAA');
    });

    it('keeps the local pin and only refreshes last_seen when the fingerprints agree', async () => {
        const app = makeApp();
        seedPins();
        const local = { ...PIN, last_seen: '2026-08-02T00:00:00.000Z', device_name: 'local-name' };
        localStorage.setItem('omt_known_hosts', JSON.stringify({ 'dev-1': local }));

        const result = await restorePins(app, { 'dev-1': { ...PIN, device_name: 'from-backup' } });

        expect(result).toMatchObject({ added: 0, refreshed: 1, adopted: 0, rejected: 0 });
        expect(document.querySelector('[data-dialog="tofu"]')).toBe(null);
        const hosts = JSON.parse(localStorage.getItem('omt_known_hosts'));
        expect(hosts['dev-1'].device_name).toBe('local-name');
        expect(hosts['dev-1'].last_seen).not.toBe('2026-08-02T00:00:00.000Z');
    });

    it('asks before replacing a pin whose fingerprint differs, and keeps the old one on Reject', async () => {
        const app = makeApp();
        seedPins();
        const incoming = { ...PIN, fingerprint: 'ed25519:' + 'a'.repeat(64), device_name: 'impostor' };

        const pending = restorePins(app, { 'dev-1': incoming });
        await tick();
        const modal = document.querySelector('[data-dialog="tofu"]');
        expect(modal).toBeTruthy();
        // Both fingerprints are shown for comparison, Reject is the default.
        expect(modal.textContent).toContain(PIN.fingerprint);
        expect(modal.textContent).toContain(incoming.fingerprint);
        expect(modal.querySelector('[data-action="reject"]').hasAttribute('autofocus')).toBe(true);
        modal.querySelector('[data-action="reject"]').click();

        const result = await pending;
        expect(result).toMatchObject({ added: 0, refreshed: 0, adopted: 0, rejected: 1 });
        const hosts = JSON.parse(localStorage.getItem('omt_known_hosts'));
        expect(hosts['dev-1'].fingerprint).toBe(PIN.fingerprint);
    });

    it('adopts the imported pin when the user accepts the change', async () => {
        const app = makeApp();
        seedPins();
        const incoming = { ...PIN, fingerprint: 'ed25519:' + 'a'.repeat(64) };

        const pending = restorePins(app, { 'dev-1': incoming });
        await tick();
        document.querySelector('[data-dialog="tofu"] [data-action="accept"]').click();

        const result = await pending;
        expect(result).toMatchObject({ adopted: 1, rejected: 0 });
        const hosts = JSON.parse(localStorage.getItem('omt_known_hosts'));
        expect(hosts['dev-1'].fingerprint).toBe(incoming.fingerprint);
        expect(hosts['dev-1'].pubkey_raw_b64).toBe('AAAA');
    });

    // Acceptance criterion: after a restore, connecting to the device must not
    // fall back into the first-seen ceremony — the live decision function sees
    // a matching pin, and the raw pubkey pin (#53) survived the round trip.
    it('a restored pin satisfies the live known_hosts check', async () => {
        const app = makeApp();
        await restorePins(app, { 'dev-1': { ...PIN } });

        const hosts = JSON.parse(localStorage.getItem('omt_known_hosts'));
        const decision = app.resolveKnownHostsDecision(
            hosts['dev-1'], { fingerprint: PIN.fingerprint }, new Date().toISOString());
        expect(decision.action).toBe('match');
        expect(hosts['dev-1'].pubkey_raw_b64).toBe('AAAA');
    });

    it('drops malformed pins instead of trusting them', async () => {
        const app = makeApp();
        const result = await restorePins(app, {
            'bad id with spaces': { ...PIN },
            'dev-2': { device_name: 'no fingerprint' },
            'dev-3': 'not-an-object',
        });

        expect(result).toMatchObject({ added: 0, invalid: 3 });
        expect(localStorage.getItem('omt_known_hosts')).toBe(null);
    });

    it('reports the pin outcome in the settings page after a restore', async () => {
        const app = makeApp();
        seedPreferences();
        seedPins();
        app._promptAnswers.push('');
        await app._configBackupExport();
        const { text } = app._savedFiles[0];

        localStorage.clear();
        await importText(app, text);
        await app._configBackupApply();

        const detail = document.getElementById('configBackupDetail');
        expect(detail.style.display).toBe('block');
        expect(detail.textContent).toContain('settings_backup_import_pins_added');
    });

    // The confirm() await yields; a twin tab or the live trust flow can write
    // known_hosts meanwhile. Deciding/saving against the pre-await snapshot
    // used to clobber that write (codex review round-1), so the gate now
    // re-reads per decision.
    it('a concurrent known_hosts write survives a Reject decided while the modal was open', async () => {
        const app = makeApp();
        seedPins();
        const incoming = { ...PIN, fingerprint: 'ed25519:' + 'b'.repeat(64), device_name: 'impostor' };

        const pending = restorePins(app, { 'dev-1': incoming });
        await tick();
        const live = JSON.parse(localStorage.getItem('omt_known_hosts'));
        live['dev-2'] = { ...PIN, fingerprint: 'ed25519:' + 'c'.repeat(64) };
        localStorage.setItem('omt_known_hosts', JSON.stringify(live));
        document.querySelector('[data-dialog="tofu"] [data-action="reject"]').click();

        const result = await pending;
        expect(result).toMatchObject({ rejected: 1 });
        const hosts = JSON.parse(localStorage.getItem('omt_known_hosts'));
        expect(hosts['dev-1'].fingerprint).toBe(PIN.fingerprint);
        // dev-2 was pinned by the live flow while the modal was open — the
        // stale-snapshot save must not have erased it.
        expect(hosts['dev-2'].fingerprint).toBe('ed25519:' + 'c'.repeat(64));
    });

    it('accept re-decides against fresh state instead of reusing the pre-await consent', async () => {
        const app = makeApp();
        seedPins();
        const incoming = { ...PIN, fingerprint: 'ed25519:' + 'b'.repeat(64) };

        const pending = restorePins(app, { 'dev-1': incoming });
        await tick();
        // The local state moves on while the modal is open (live
        // re-verification rewrote dev-1; a twin tab pinned dev-2).
        const live = JSON.parse(localStorage.getItem('omt_known_hosts'));
        live['dev-1'] = { ...PIN, fingerprint: 'ed25519:' + 'd'.repeat(64) };
        live['dev-2'] = { ...PIN, fingerprint: 'ed25519:' + 'c'.repeat(64) };
        localStorage.setItem('omt_known_hosts', JSON.stringify(live));
        document.querySelector('[data-dialog="tofu"] [data-action="accept"]').click();

        const result = await pending;
        // The user accepted THIS row for THIS device, so it lands — but via a
        // fresh decision, and the concurrently pinned dev-2 survives.
        const hosts = JSON.parse(localStorage.getItem('omt_known_hosts'));
        expect(result).toMatchObject({ adopted: 1 });
        expect(hosts['dev-1'].fingerprint).toBe(incoming.fingerprint);
        expect(hosts['dev-2'].fingerprint).toBe('ed25519:' + 'c'.repeat(64));
    });
});

describe('oauth login-trust gate (omt_oauth_trust:*)', () => {
    const TRUST = {
        providerId: 'github', providerType: 'github',
        authorizationOrigin: 'https://github.com', authorizationPath: '/login/oauth/authorize',
        clientId: 'client-abc', redirectUri: 'https://omts.example/omt/auth/callback',
        responseType: 'code', scopes: ['read:user'], extraParams: [],
    };
    const TRUST_KEY = 'omt_oauth_trust:https://omts.example:github';

    async function importSections(app, oauthBody, selected) {
        return app._configBackupRestoreOAuthTrust({ oauth: oauthBody }, selected, true);
    }

    it('restores a trust record this browser has never seen (first_seen equivalent)', async () => {
        const app = makeApp();
        const result = await importSections(app, { [TRUST_KEY]: JSON.stringify(TRUST) }, new Set(['oauth']));
        expect(result).toEqual({ added: 1, kept: 0 });
        expect(JSON.parse(localStorage.getItem(TRUST_KEY)).clientId).toBe('client-abc');
    });

    // A hand-edited file must not be able to plant a record that a later
    // attacker-served descriptor would compare equal against — the stored
    // record IS the comparison baseline, so a conflicting import keeps the
    // local row and the next login asks on its own (codex review round-1).
    it('keeps the local record when the imported one differs — the next login confirms', async () => {
        const app = makeApp();
        const local = { ...TRUST, clientId: 'local-client' };
        localStorage.setItem(TRUST_KEY, JSON.stringify(local));

        const result = await importSections(app,
            { [TRUST_KEY]: JSON.stringify({ ...TRUST, clientId: 'impostor' }) }, new Set(['oauth']));
        expect(result).toEqual({ added: 0, kept: 1 });
        expect(JSON.parse(localStorage.getItem(TRUST_KEY)).clientId).toBe('local-client');
    });

    it('an identical record is a no-op', async () => {
        const app = makeApp();
        localStorage.setItem(TRUST_KEY, JSON.stringify(TRUST));
        const result = await importSections(app, { [TRUST_KEY]: JSON.stringify(TRUST) }, new Set(['oauth']));
        expect(result).toEqual({ added: 0, kept: 0 });
    });

    it('respects the section selection', async () => {
        const app = makeApp();
        const result = await app._configBackupRestoreOAuthTrust(
            { oauth: { [TRUST_KEY]: JSON.stringify(TRUST) } }, new Set(), true);
        expect(result).toEqual({ added: 0, kept: 0 });
        expect(localStorage.getItem(TRUST_KEY)).toBe(null);
    });

    it('the generic apply loop never writes oauth keys, and a conflict surfaces in the summary', async () => {
        const app = makeApp();
        const local = { ...TRUST, clientId: 'local-client' };
        localStorage.setItem(TRUST_KEY, JSON.stringify(local));
        seedPreferences();
        app._promptAnswers.push('');
        await app._configBackupExport();
        // Re-export won't include oauth (nothing exported); craft the section.
        const { text } = app._savedFiles[0];
        const envelope = JSON.parse(text);
        envelope.sections.oauth = { [TRUST_KEY]: JSON.stringify({ ...TRUST, clientId: 'impostor' }) };

        await importText(app, JSON.stringify(envelope));
        await app._configBackupApply();

        // The impostor record never lands; the local one survives untouched.
        expect(JSON.parse(localStorage.getItem(TRUST_KEY)).clientId).toBe('local-client');
        const detail = document.getElementById('configBackupDetail');
        expect(detail.textContent).toContain('settings_backup_import_oauth_kept');
    });
});

describe('extended local settings coverage & native save bridge', () => {
    it('exports and restores toolbar position, recent sort, softkb layout/phrases, and ACP install mirror preferences', async () => {
        const app = makeApp();
        localStorage.setItem('omt_toolbar_position', 'bottom');
        localStorage.setItem('omt_session_sort_recent', '1');
        localStorage.setItem('omt_normal_keyboard_floating', '1');
        localStorage.setItem('terminal_kb_key_rows_height', '220');
        localStorage.setItem('terminal_kb_user_phrases', JSON.stringify([{ text: '终端', spelling: "zhong'duan" }]));
        localStorage.setItem('terminal_kb_user_freq', JSON.stringify([['终端', 5]]));
        localStorage.setItem('omt_acp_install_npmmirror', '1');
        localStorage.setItem('omt_acp_install_npm_registry', 'https://mirrors.cloud.tencent.com/npm/');
        localStorage.setItem('terminalDevicePasteFileOff', JSON.stringify(['dev-9']));

        app._promptAnswers.push('');
        await app._configBackupExport();
        const envelope = JSON.parse(app._savedFiles[0].text);
        expect(envelope.sections.appearance.omt_toolbar_position).toBe('bottom');
        expect(envelope.sections.appearance.omt_session_sort_recent).toBe('1');
        expect(envelope.sections.softkb.omt_normal_keyboard_floating).toBe('1');
        expect(envelope.sections.softkb.terminal_kb_key_rows_height).toBe('220');
        expect(envelope.sections.softkb.terminal_kb_user_phrases).toContain('终端');
        expect(envelope.sections.softkb.terminal_kb_user_freq).toContain('终端');
        expect(envelope.sections.agent.omt_acp_install_npmmirror).toBe('1');
        expect(envelope.sections.agent.omt_acp_install_npm_registry).toBe('https://mirrors.cloud.tencent.com/npm/');

        // Restore onto a fresh storage and verify caches/hooks are refreshed.
        localStorage.clear();
        let syncedToolbar = 0;
        app._syncToolbarPosition = () => { syncedToolbar += 1; };
        app._normalKeyboardFloating = false;
        app._pasteFileOff = new Set(['stale']);
        app._kb = {
            _readUserPinyinPhrases: () => JSON.parse(localStorage.getItem('terminal_kb_user_phrases') || '[]'),
            _readUserPinyinFreq: () => new Map(JSON.parse(localStorage.getItem('terminal_kb_user_freq') || '[]')),
        };

        await importText(app, JSON.stringify(envelope));
        await app._configBackupApply();

        expect(localStorage.getItem('omt_toolbar_position')).toBe('bottom');
        expect(localStorage.getItem('omt_session_sort_recent')).toBe('1');
        expect(localStorage.getItem('omt_normal_keyboard_floating')).toBe('1');
        expect(localStorage.getItem('terminal_kb_key_rows_height')).toBe('220');
        expect(localStorage.getItem('omt_acp_install_npmmirror')).toBe('1');
        expect(localStorage.getItem('omt_acp_install_npm_registry')).toBe('https://mirrors.cloud.tencent.com/npm/');
        expect(syncedToolbar).toBe(1);
        expect(app._normalKeyboardFloating).toBeNull();
        expect(app._pasteFileOff).toBeNull();
        expect(app._kb._userPinyinPhrases).toEqual([{ text: '终端', spelling: "zhong'duan" }]);
        expect(app._kb._userPinyinFreq.get('终端')).toBe(5);
    });

    it('uses _saveFileViaBridge on native shells instead of raw blob anchor download', async () => {
        const src = `
            class NativeBackupApp {
                constructor() {
                    this.saved = [];
                    this.modals = [];
                }
                _fileSaveBridgeInvoke() { return async () => {}; }
                async _saveFileViaBridge(_inv, bytes, filename, opts) {
                    this.saved.push({ text: new TextDecoder().decode(bytes), filename, opts });
                    return { handle: 'h-1', path: '/Downloads/' + filename };
                }
                _showFileSavedModal(handle, path, filename, size) {
                    this.modals.push({ handle, path, filename, size });
                }
                ${backupSource}
            }
            return new NativeBackupApp();
        `;
        const nativeApp = new Function(src)();
        await nativeApp._configBackupSaveText('{"kind":"omt-config-backup"}', 'omt-config-test.json');
        expect(nativeApp.saved).toHaveLength(1);
        expect(nativeApp.saved[0].filename).toBe('omt-config-test.json');
        expect(nativeApp.saved[0].opts).toEqual({ mime: 'application/json' });
        expect(nativeApp.modals).toHaveLength(1);
        expect(nativeApp.modals[0].path).toBe('/Downloads/omt-config-test.json');
    });
});
