// @vitest-environment jsdom
// #227 B1: the desktop-only "Key file" settings block — omta picks the file
// and shows status, but native registers it (issue #128: the renderer never
// passes key paths to signing commands) behind the identity-key-path-change
// sensitive confirmation, which binds the FILE to the PUBLIC KEY the user
// saw.

import { readSource } from './helpers/source.js';
import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join } from 'path';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

const __dirname = import.meta.dirname;
const settingsSrc = readSource('js/settings.js');
const i18nSrc = readSource('js/i18n.js');
const repoRoot = join(__dirname, '..', '..', '..', '..');
const identityRs = readFileSync(
    join(repoRoot, 'crates', 'omtn-desktop', 'src', 'identity.rs'), 'utf-8');
const confirmRs = readFileSync(
    join(repoRoot, 'crates', 'omtn-confirm.rs'), 'utf-8');
const registryRs = readFileSync(
    join(repoRoot, 'crates', 'identity_registry.rs'), 'utf-8');
const perms = readFileSync(
    join(repoRoot, 'crates', 'omtn-desktop', 'permissions', 'omta.toml'), 'utf-8');

describe('custom identity key file settings (#227 B1)', () => {
    it('the settings block is desktop-gated, status-probed, and command-driven', () => {
        // Desktop only…
        expect(settingsSrc).toContain('if (this._shellInfo?.desktop_shell !== true) return null;');
        // …older omtn keeps today's settings (block stays empty on error)…
        expect(settingsSrc).toContain("status = await invoke('identity_custom_key_status');");
        expect(settingsSrc).toContain('return; // older omtn — keep today\'s single-key settings only');
        // …and the two actions drive exactly the gated native commands.
        expect(settingsSrc).toContain("invoke('identity_custom_key_set', { path: picked })");
        expect(settingsSrc).toContain("invoke('identity_custom_key_clear')");
    });

    it('the data-act actions acquire the bridge explicitly (real-device regression)', () => {
        // `invoke` is NOT a global in the assembled bundle — the pick/clear
        // handlers must go through _identityKeyFileBridge() like the render
        // path does, or the buttons die with "Can't find variable: invoke".
        const pickSrc = settingsSrc.slice(
            settingsSrc.indexOf('async _identityKeyfilePick(btn)'));
        const clearSrc = settingsSrc.slice(
            settingsSrc.indexOf('async _identityKeyfileClear(btn)'));
        for (const [name, src] of [['pick', pickSrc], ['clear', clearSrc]]) {
            expect(src, name).toContain('const invoke = this._identityKeyFileBridge();');
            expect(src, name).toContain('if (!invoke) return;');
        }
    });

    it('i18n covers the settings copy and the confirm surface in en and zh', () => {
        for (const key of ['settings_keyfile_title', 'settings_keyfile_desc', 'settings_keyfile_pick',
            'settings_keyfile_clear', 'settings_keyfile_auto', 'settings_keyfile_problem',
            'nc_identity_keypath_title', 'nc_identity_keypath_message', 'nc_identity_keypath_file',
            'nc_identity_keypath_pubkey', 'nc_identity_keypath_change_clear']) {
            expect(i18nSrc).toContain(`${key}:`);
        }
    });

    it('native binds the confirmed public key to the file and stops on divergence', () => {
        // Registration persists BOTH values; resolution re-checks them.
        expect(identityRs).toContain('identity_custom_key_path');
        expect(identityRs).toContain('identity_custom_key_pubkey');
        expect(identityRs).toContain('identity_key_changed');
        // No silent fallback: a custom entry means the custom file, error or not.
        expect(identityRs).toContain('silent fallback');
    });

    it('the confirm kind is registered and first-set-gated (red line)', () => {
        expect(confirmRs).toContain('"identity-key-path-change"');
        const firstSet = confirmRs.slice(confirmRs.indexOf('const FIRST_SET_CONFIRM_KINDS'));
        expect(firstSet).toContain('"identity-key-path-change"');
    });

    it('the new commands are in the omta ACL allowlist', () => {
        for (const cmd of ['identity_custom_key_pick', 'identity_custom_key_set',
            'identity_custom_key_clear', 'identity_custom_key_status']) {
            expect(perms).toContain(`"${cmd}"`);
        }
    });

    // issue #16 W5-03: `set` probes the file BEFORE the confirm (the confirm
    // shows the key — that binding is the point of this block), so the page
    // must not be able to point that probe at an arbitrary path.
    it('set only opens a path the user just picked natively, via a capped regular-file read', () => {
        const item = (marker) => {
            const start = identityRs.indexOf(marker);
            expect(start, `${marker} not found`).toBeGreaterThan(-1);
            const end = identityRs.indexOf('\n}\n', start);
            return identityRs.slice(start, end);
        };
        const pick = item('pub async fn identity_custom_key_pick(');
        const set = item('pub async fn identity_custom_key_set(');
        // The picker remembers its result natively; the page only echoes it …
        expect(pick).toContain('state.note_picked_key_path(instance_id, path)');
        // … as the picker's OWN path: a name that is not valid Unicode is
        // refused at pick time instead of being echoed lossily (codex r2).
        expect(pick).toContain('key_file_unsupported_path');
        expect(pick).not.toContain('to_string_lossy().to_string()');
        // … and `set` consumes that pick for the SAME path before any read:
        // one value — never trimmed, never re-encoded — is claimed, probed,
        // shown in the confirm and persisted.
        const claim = item('fn claim_picked_key_path(');
        // codex round 3: the claimed value is the PICKER's own path, matched
        // against the page's string byte-for-byte — never re-built from what
        // the page sent (a trailing slash compares equal as a `Path`).
        expect(claim).toContain('state\n        .take_picked_key_path(instance_id, page_path)\n        .ok_or_else(');
        expect(claim).not.toContain('PathBuf::from(page_path)');
        expect(claim).not.toContain('trim()');
        const gate = set.indexOf('let path = claim_picked_key_path(&state, instance_id, &path)?;');
        const probe = set.indexOf('probe_custom_key_file(&path)');
        expect(gate).toBeGreaterThan(-1);
        expect(probe).toBeGreaterThan(gate);
        expect(set).toContain('value: path.clone(),');
        expect(set).toContain('serde_json::json!({ "profileId": profile_id, "path": path, "pubkey": pubkey })');
        expect(set).not.toContain('trim()');
        // Single use: the pick is consumed by `take_picked_key_path`.
        const take = item('fn take_picked_key_path(');
        expect(take).toContain("*owner == instance_id");
        expect(take).toContain("picked.to_str() == Some(page_path) && at.elapsed() < PICKED_KEY_PATH_TTL");
        // What comes back is the picker's stored value.
        expect(take).toContain('picked.take().map(|(_, path, _)| path)');
        // codex round 3: the stored path is read back as it was confirmed —
        // the legacy-pair reader must not trim it (a trailing space is part
        // of the file name), or the status would probe another file.
        const entry = item('fn identity_custom_key_status(');
        expect(entry).toContain('custom_key_status_for(crate::custom_identity_key_entry_for(&profile_id))');
        expect(identityRs).toContain('probe_custom_key_file(std::path::Path::new(&path))');
        const desktopSrc = readFileSync(join(repoRoot, 'crates', 'omtn-desktop', 'src', 'main.rs'), 'utf-8');
        const reader = desktopSrc.slice(
            desktopSrc.indexOf('pub(crate) fn custom_identity_key_entry_from_value('));
        const readerBody = reader.slice(0, reader.indexOf('\n}\n'));
        expect(readerBody).toContain('.filter(|p| !p.trim().is_empty())?;');
        expect(readerBody).not.toMatch(/identity_custom_key_path"\]\s*\.as_str\(\)\?\.trim\(\)/);
        // The probe read is capped and regular-files-only (no read_to_string) …
        const probeFn = item('fn probe_custom_key_file(');
        expect(probeFn).toContain('read_key_file_capped(path)?');
        expect(probeFn).not.toContain('read_to_string');
        // … and so are the two reads that used to be plain (codex r2): the
        // re-check after approval (under the config write lock) and the
        // legacy-pair migration (an OLD config's path).
        const apply = item('fn write_identity_key_entry_to_config(');
        expect(apply).toContain('read_key_file_capped(std::path::Path::new(path))');
        expect(apply).not.toContain('read_to_string');
        const migrate = item('fn migrate_legacy_custom_key(');
        expect(migrate).toContain('identity_registry::migrate_legacy_custom_key_with(cfg, read_key_file_capped)');
        // The shared migration takes the reader as a parameter; its own plain
        // form is compiled for the host tests only.
        const wrapperAt = registryRs.indexOf('#[cfg(test)]\npub fn migrate_legacy_custom_key(');
        expect(wrapperAt).toBeGreaterThan(-1);
        const shared = registryRs.slice(registryRs.indexOf('pub fn migrate_legacy_custom_key_with('), wrapperAt);
        expect(shared).toContain('read_key_file(std::path::Path::new(&path))');
        expect(shared).not.toContain('read_to_string');
    });
});

// issue #16 (codex round 2, cleanup): the plan-intake refusals added by this
// batch used to reach the UI as raw English ("deviceName must not contain
// '@@'", "key_file_unpicked: …"). Native now emits a stable `code: detail`
// and the page shows a translated sentence with the detail interpolated.
describe('issue #16: native refusals reach the UI translated', () => {
    const dictionary = Object.assign({}, ...Object.values(OMT_I18N_DICTIONARIES));
    const harness = (storage = localStorage) => {
        const i18n = createOmtI18n(OMT_I18N_DICTIONARIES, { storage, document, navigator });
        const cryptoSrc = readSource('js/crypto.js');
        const src = `
            class Harness {
                constructor(i18n) { this._i18n = i18n; this.t = (key, vars) => i18n.t(key, vars); }
                ${cryptoSrc}
            }
            return new Harness(i18n);`;
        return new Function('cryptoSrc', 'i18n', src)(cryptoSrc, i18n);
    };

    it('each code maps to translated copy with the native detail interpolated', () => {
        const app = harness();
        expect(app._nativeErrorText('key_file_unpicked: choose the key file in the file picker first'))
            .toBe(dictionary.native_error_key_file_unpicked.en);
        expect(app._nativeErrorText('key_file_unsupported_path: cannot register …'))
            .toBe(dictionary.native_error_key_file_unsupported_path.en);
        const pubkey = app._nativeErrorText(new Error(
            'authorized_pubkey_invalid: is not a valid Ed25519 public key: malformed blob'));
        expect(pubkey).toContain(dictionary.native_error_authorized_pubkey_invalid.en.replace('{detail}', ''));
        expect(pubkey).toContain('not a valid Ed25519 public key');
        const device = app._nativeErrorText("device_name_invalid: must not contain '@@'");
        expect(device).toContain(dictionary.native_error_device_name_invalid.en.replace('{detail}', ''));
        expect(device).toContain("must not contain '@@'");
        const server = app._nativeErrorText('server_url_not_allowed: web base URL must use https://');
        expect(server).toContain(dictionary.native_error_server_url_not_allowed.en.split('({detail})')[0]);
        expect(server).toContain('must use https://');
        // Anything without a known code passes through untouched.
        expect(app._nativeErrorText('something else: with a colon')).toBe('something else: with a colon');
        expect(app._nativeErrorText(new Error('plain'))).toBe('plain');
        expect(app._nativeErrorText('')).toBe('');
        expect(app._nativeErrorText(null)).toBe('');
        // Both languages carry every mapped key.
        for (const key of ['native_error_key_file_unpicked', 'native_error_key_file_unsupported_path',
            'native_error_authorized_pubkey_invalid', 'native_error_device_name_invalid',
            'native_error_server_url_not_allowed']) {
            expect(dictionary[key]?.en, `${key}.en`).toBeTypeOf('string');
            expect(dictionary[key]?.zh, `${key}.zh`).toBeTypeOf('string');
        }
    });

    it('the key-file block and the SSH wizard show the translated text', () => {
        const method = (marker) => {
            const start = settingsSrc.indexOf(marker);
            expect(start, `${marker} not found`).toBeGreaterThan(-1);
            return settingsSrc.slice(start, settingsSrc.indexOf('\n    }\n', start));
        };
        for (const marker of ['async _identityKeyfilePick(', 'async _identityKeyfileClear(']) {
            const body = method(marker);
            expect(body, marker).toContain('msg().textContent = this._nativeErrorText(e);');
            expect(body, marker).not.toContain('String((e && e.message) || e)');
        }
        const dialogSrc = readFileSync(join(repoRoot, 'web', 'src', 'js', 'dialog.js'), 'utf-8');
        expect(dialogSrc).toMatch(/const (\w+) = this\._nativeErrorText\(e\);\s*append\('✗ ' \+ \1\);/);
        expect(dialogSrc).not.toContain("append('✗ ' + String((e && e.message) || e));");
    });

    it('native intake refusals carry the stable codes', () => {
        const modRs = readFileSync(join(repoRoot, 'crates', 'omtn-desktop', 'src', 'ssh_install', 'mod.rs'), 'utf-8');
        const scriptRs = readFileSync(join(repoRoot, 'crates', 'omtn-desktop', 'src', 'ssh_install', 'script.rs'), 'utf-8');
        expect(scriptRs).toContain('format!("authorized_pubkey_invalid: {reason}")');
        expect(scriptRs).not.toContain('format!("authorizedPubkey {reason}")');
        expect(modRs).toContain('"authorized_pubkey_invalid: is required"');
        expect(modRs).toContain('"device_name_invalid: is required"');
        expect(modRs).toContain('"device_name_invalid: must not contain \'@@\'"');
        expect(modRs).toContain('"device_name_invalid: only letters, digits and @ . - _ are allowed"');
        expect(modRs).toContain('"server_url_not_allowed: {e}"');
        for (const raw of ['"deviceName is required"', '"deviceName contains disallowed characters"',
            '"deviceName must not contain \'@@\'"', '"authorizedPubkey is required"']) {
            expect(modRs, raw).not.toContain(raw);
        }
    });

    // codex round 3 (W5-05): the catalog-address refusals of
    // installer_metainfo_verify (wizard + downloads page) and the mobile
    // bare-server-root refusals (onboarding page) were bare English.
    const zhStorage = { getItem: () => 'zh', setItem() {}, removeItem() {} };

    it('the catalog-address refusals translate in the wizard and on the downloads page', () => {
        const installerRs = readFileSync(join(repoRoot, 'crates', 'omtn-installer.rs'), 'utf-8');
        const rule = installerRs.slice(
            installerRs.indexOf('pub(crate) fn assert_page_catalog_url('));
        // Every refusal the rule can raise is one of these codes.
        const codes = ['metainfo_url_not_https', 'metainfo_url_has_credentials',
            'metainfo_url_has_fragment', 'metainfo_url_bad_file', 'metainfo_url_has_query',
            'metainfo_url_untrusted_source'];
        const raised = [...rule.matchAll(/Err\((?:format!\()?\s*"([a-z_]+):/g)].map((m) => m[1]);
        expect([...raised].sort()).toEqual([...codes].sort());
        expect(rule.slice(0, rule.indexOf('\n}\n')).match(/\bErr\(/g)).toHaveLength(codes.length);
        expect(installerRs).toContain('format!("metainfo_url_invalid: {e}")');

        for (const lang of ['en', 'zh']) {
            const app = harness(lang === 'zh' ? zhStorage : { getItem: () => 'en', setItem() {} });
            for (const code of [...codes, 'metainfo_url_invalid']) {
                const key = `native_error_${code}`;
                expect(dictionary[key]?.en, `${key}.en`).toBeTypeOf('string');
                expect(dictionary[key]?.zh, `${key}.zh`).toBeTypeOf('string');
                // The code picks the sentence in the UI language; the native
                // detail is interpolated where the sentence has a slot.
                const text = app._nativeErrorText(`${code}: some native detail`);
                expect(text, `${lang} ${code}`).toBe(dictionary[key][lang].replace('{detail}', 'some native detail'));
            }
            // An unknown code still passes through untouched.
            expect(app._nativeErrorText('something else: with a colon')).toBe('something else: with a colon');
        }
        // The untrusted-source detail is the bare origin, and the sentence
        // says where the allowed mirrors are saved.
        const en = harness({ getItem: () => 'en', setItem() {} });
        expect(en._nativeErrorText('metainfo_url_untrusted_source: https://evil.example'))
            .toContain(dictionary.native_error_metainfo_url_untrusted_source.en
                .replace('{detail}', 'https://evil.example'));
        expect(dictionary.native_error_metainfo_url_untrusted_source.en).toContain('Settings → Default mirror');
        expect(dictionary.native_error_metainfo_url_untrusted_source.zh).toContain('设置 → 默认镜像');
        // The wizard already went through the helper (round 2); the downloads
        // page inserted the raw message.
        const downloadsSrc = readFileSync(join(repoRoot, 'web', 'src', 'js', 'downloads.js'), 'utf-8');
        const start = downloadsSrc.indexOf('async _downloadInstallerNatively(card, cardEl, link) {');
        const native = downloadsSrc.slice(start, downloadsSrc.indexOf('_handOffToBrowser(card) {', start));
        expect(start).toBeGreaterThan(-1);
        expect(native).toContain("invoke('installer_metainfo_verify', {");
        expect(native).toContain('message: this._nativeErrorText(err),');
        expect(native).not.toMatch(/download_native_failed', \{ message \}\)/);
    });

    it('the onboarding page translates the bare-server-root refusals', () => {
        const shellRs = readFileSync(
            join(repoRoot, 'crates', 'omtn-android', 'src', 'shell_config.rs'), 'utf-8');
        const probe = shellRs.slice(
            shellRs.indexOf('pub fn assert_probeable_web_base_url('));
        const codes = ['server_url_has_credentials', 'server_url_has_query',
            'server_url_has_fragment'];
        const raised = [...probe.slice(0, probe.indexOf('\n}\n')).matchAll(/Err\((?:format!\()?\s*"([a-z_]+):/g)]
            .map((m) => m[1]);
        expect([...raised].sort()).toEqual([...codes].sort());
        // An unparsable address gets its own code before the three rules.
        expect(probe).toContain('format!("server_url_invalid: {e}")');

        // render-i18n-html.py keeps only keys named directly by the onboarding page.
        const page = readFileSync(join(repoRoot, 'web', 'src', 'onboarding.html'), 'utf-8');
        for (const code of codes) {
            const key = `native_error_${code}`;
            expect(dictionary[key]?.en, `${key}.en`).toBeTypeOf('string');
            expect(dictionary[key]?.zh, `${key}.zh`).toBeTypeOf('string');
            expect(page, `${key} named by the page`).toContain(`'${key}'`);
        }
    });
});
