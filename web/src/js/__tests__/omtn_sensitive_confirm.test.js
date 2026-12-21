// Issue #128 — knowledge-pinning reflection test for the omtn native
// confirmation gate (crates/omtn-confirm.rs).
//
// The security property: sensitive omtn writes that re-root a trust anchor
// (server URL, OTA pin) must route through ConfirmStore::prepare, and the
// confirmation surface must be a native-created page whose content comes from
// native_confirm_lookup. If someone adds or refactors one of these commands
// and drops the gate, this test fails — see the module docs in
// crates/omtn-confirm.rs ("How to add a new sensitive operation").

import { readSource } from './helpers/source.js';
import { describe, test, expect } from 'vitest';
import { readFileSync } from 'fs';
import { JSDOM } from 'jsdom';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';
import { join } from 'path';

const __dirname = import.meta.dirname;
const repoRoot = join(__dirname, '..', '..', '..', '..');

const read = (rel) => readFileSync(join(repoRoot, rel), 'utf-8');
const desktopSrc = read('crates/omtn-desktop/src/main.rs');
const androidSrc = read('crates/omtn-android/src/lib.rs');
const confirmModule = read('crates/omtn-confirm.rs');
const shellModule = read('crates/omtn_shell.rs');
const confirmPage = read('web/src/native-confirm.html');

function fnBody(src, fnName) {
    const marker = `fn ${fnName}`;
    const start = src.indexOf(marker);
    expect(start, `${fnName} not found`).toBeGreaterThan(-1);
    const end = src.indexOf("\n}", start);
    expect(end, `${fnName} closing brace not found`).toBeGreaterThan(start);
    return src.slice(start, end + 2);
}

describe('B2-a identity-device-binding-change gate (contract §4, gitea#5)', () => {
    const arrayBody = (name) => {
        const start = confirmModule.indexOf(`const ${name}`);
        expect(start, `${name} must exist`).toBeGreaterThan(-1);
        const end = confirmModule.indexOf('];', start);
        return confirmModule.slice(start, end);
    };
    const identitySrc = read('crates/omtn-desktop/src/identity.rs');

    test('the kind is in BOTH allowlists — inside the array bounds, not anywhere', () => {
        for (const name of ['SENSITIVE_CONFIRM_KINDS', 'FIRST_SET_CONFIRM_KINDS']) {
            expect(arrayBody(name)).toContain('"identity-device-binding-change"');
        }
    });

    test('set / clear / default all route through run_binding_confirm (prepare_forced)', () => {
        // run_binding_confirm is an async fn with nested braces — slice to
        // the next doc comment instead of fnBody's first "\n}".
        const start = identitySrc.indexOf('fn run_binding_confirm');
        const runConfirm = identitySrc.slice(start, identitySrc.indexOf('\n/// ', start));
        expect(runConfirm).toContain('prepare_forced');
        for (const cmd of ['identity_device_binding_set', 'identity_device_binding_clear', 'identity_default_key_set']) {
            const start = identitySrc.indexOf(`pub async fn ${cmd}`);
            const body = identitySrc.slice(start, identitySrc.indexOf('\n/// ', start));
            expect(body, cmd).toContain('run_binding_confirm');
        }
    });

    test('the confirm payload binds target, old binding and versions', () => {
        // set: old→new binding with versions; default: old default + version
        const setStart = identitySrc.indexOf('pub async fn identity_device_binding_set');
        const setBody = identitySrc.slice(setStart, identitySrc.indexOf('\n/// ', setStart));
        expect(setBody).toContain('"op": "set"');
        expect(setBody).toContain('"oldBinding"');
        expect(setBody).toContain('"oldEffective"');
        const defStart = identitySrc.indexOf('pub async fn identity_default_key_set');
        const defBody = identitySrc.slice(defStart, identitySrc.indexOf('\n/// ', defStart));
        expect(defBody).toContain('"op": "default"');
        expect(defBody).toContain('"oldDefaultVersion"');
    });
});

describe('omtn native confirmation gate (issue #128)', () => {
    test('both trust-anchor kinds are registered in SENSITIVE_CONFIRM_KINDS', () => {
        expect(confirmModule).toContain('pub const SENSITIVE_CONFIRM_KINDS');
        expect(confirmModule).toContain('"server-url-change"');
        expect(confirmModule).toContain('"omta-update-channel-change"');
        expect(confirmModule).toContain('"omtn-update-channel-change"');
        expect(confirmModule).toContain('"export-identity"');
        expect(confirmModule).toContain('"identity-intent-sign"');
    });

    test('desktop onboarding keeps an existing profile immutable and confirms new trust anchors', () => {
        const body = fnBody(desktopSrc, 'onboarding_validate_server_url');
        const checkExisting = body.indexOf('if profile.web_base_url != validated');
        const persistExisting = body.indexOf('write_web_base_url_for(&profile_id, &validated)');
        expect(checkExisting).toBeGreaterThan(-1);
        expect(persistExisting).toBeGreaterThan(checkExisting);
        expect(body.slice(checkExisting, persistExisting)).toContain('return Err');
        expect(body).toContain('if omtn_profiles::create_requires_confirm(&registry)');
        expect(body).toContain('confirm_store().prepare_forced');
        expect(body).toContain('"profile-create"');
    });

    test('desktop omta_update_set_config routes pin rotation through ConfirmStore::prepare', () => {
        const body = fnBody(desktopSrc, 'omta_update_set_config');
        expect(body).toContain('confirm_store().prepare');
        expect(body).toContain('"omta-update-channel-change"');
        // Issue #189 N2: the command must gate on the shared three-condition
        // judge — a plain "prepare" substring still matches prepare_forced,
        // so pin this explicitly to keep the URL/allow_http arms from being
        // "simplified" away.
        expect(body).toContain('update_channel_confirm_required');
    });

    test('desktop omtn_update_check_set gates source/pin changes through the native confirm (sources rewrite)', () => {
        // The omtn update channel is a trust anchor like the omta one: a
        // renderer-reachable command that can re-point catalog_url or swap
        // the release pin must be confirm-gated. Async fn with nested
        // braces — slice to the next top-level doc comment, like the
        // identity tests above.
        const start = desktopSrc.indexOf('async fn omtn_update_check_set');
        expect(start, 'omtn_update_check_set not found').toBeGreaterThan(-1);
        const body = desktopSrc.slice(start, desktopSrc.indexOf('\n/// ', start));
        expect(body).toContain('prepare_forced');
        expect(body).toContain('"omtn-update-channel-change"');
        expect(body).toContain('omtn_channel_change_requires_confirm');
        // codex review round-2 #02: the pending payload must bind the FULL
        // candidate the dialog displays plus the baseline it was computed
        // against — a patch payload lets resolve() inherit live values and
        // combine the approval with a concurrent change the user never saw.
        expect(body).toContain('"expected"');
        expect(body).toContain('"candidate"');
        expect(body).toContain('candidate.stored_catalog_url');
        // codex review round-2 #01: the no-confirm direct path (enabled-only
        // or identical channel) re-gates under the write lock — deciding on
        // an unlocked snapshot leaves a write window between judge and lock.
        expect(body).toContain('omta_config_write_lock()');
        expect(body).toContain('omtn update channel changed since the gate check');
    });

    test('the omtn channel approval applies verbatim and refuses on baseline drift', () => {
        // Resolver arm routes the approved payload to the shared commit
        // helper; the helper compares the payload's expected baseline
        // against the live channel and refuses when they diverge (a stale
        // approval must never mix with a newer channel state).
        const resolveStart = desktopSrc.indexOf('fn native_confirm_resolve');
        expect(resolveStart).toBeGreaterThan(-1);
        const resolve = desktopSrc.slice(resolveStart, desktopSrc.indexOf('\n}', resolveStart) + 2);
        expect(resolve).toContain('"omtn-update-channel-change" => ');
        expect(resolve).toContain('apply_confirmed_omtn_update_source');
        const applyStart = desktopSrc.indexOf('fn apply_confirmed_omtn_update_source_to_value');
        expect(applyStart).toBeGreaterThan(-1);
        const apply = desktopSrc.slice(applyStart, desktopSrc.indexOf('\n}', applyStart) + 2);
        // The refusal compares BOTH baseline fields against the live state
        // before applying anything.
        expect(apply).toContain('payload["expected"]["catalog_url"]');
        expect(apply).toContain('payload["expected"]["pubkey_b64"]');
        expect(apply).toContain('omtn update channel changed since confirmation');
    });

    test('android onboarding_validate_server_url + storage_set gate web_base_url changes', () => {
        const validate = fnBody(androidSrc, 'onboarding_validate_server_url');
        expect(validate).toContain('gate_web_base_url_change');
        const gate = fnBody(androidSrc, 'gate_web_base_url_change');
        // 2026-09-17 confirm-dialog rework: the gate is confirm-only — the
        // decision comes from the system dialog and the caller's own write
        // path lands once (no store round trip, no page navigation).
        expect(gate).toContain('confirm_dialog::confirm');
        expect(gate).toContain('"server url change was declined"');
        expect(gate).not.toContain('set_secret');
        const storageSet = fnBody(androidSrc, 'storage_set');
        expect(storageSet).toContain('gate_web_base_url_change');
    });

    test('android omta_update_set_config routes pin rotation through the system-dialog confirm', () => {
        const body = fnBody(androidSrc, 'omta_update_set_config');
        expect(body).toContain('confirm_dialog::confirm');
        // codex r3 P1-2 / r4 #8: the rotation dialog must SHOW the actual key
        // material in BOTH language branches — not just announce a change.
        // These exact format lines vanish if either branch is stripped.
        expect(body).toContain('"旧：{}"');
        expect(body).toContain('"新：{}"');
        expect(body).toContain('"Old: {}"');
        expect(body).toContain('"New: {}"');
        // Both language branches must bind the actual old/new key material
        // (current from the store, new from the validated probe). Regex form:
        // rustfmt now wraps the validated_probe chain across lines.
        expect(body).toContain('current.pinned_pubkey_b64.clone()');
        expect(body).toMatch(/validated_probe\s*\.\s*pinned_pubkey_b64\s*\.\s*clone\(\)/);
        // Issue #189 N2: same as the desktop arm — pin the shared judge so
        // the URL/allow_http gate arms cannot silently regress to pin-only.
        expect(body).toContain('update_channel_confirm_required');
        // The approved apply must bypass the gate tail (frozen config path).
        expect(body).toContain('omta_config_write_lock');
    });

    test('android export_identity_private_jwk asks over the system dialog and returns in-call', () => {
        // Issue #178 R8: the JWK handoff must never apply without a native
        // user approval. 2026-09-17 confirm-dialog rework: the approval IS
        // the dialog decision of this very invocation (page JS cannot click
        // a system dialog); no slot arming or page navigation involved.
        const body = fnBody(androidSrc, 'export_identity_private_jwk');
        expect(body).toContain('confirm_dialog::confirm');
        expect(body).toContain('"identity export was declined"');
        expect(body).toContain('to_webcrypto_jwk');
        // Legacy page path kept for older omtn pairings.
        expect(androidSrc).toContain('grant_export_approval()');
    });

    test('Android import validates, confirms over the dialog, and applies in-call', () => {
        const command = fnBody(androidSrc, 'import_identity_private_jwk').split('// Export hands')[0];
        // codex r4 #8: validation must come BEFORE the dialog — a bad key
        // never reaches a prompt. Index ordering pins the sequence, which a
        // plain "contains" cannot.
        expect(command.indexOf('from_webcrypto_jwk')).toBeGreaterThan(-1);
        expect(command.indexOf('ssh_fingerprint')).toBeGreaterThan(
            command.indexOf('from_webcrypto_jwk'));
        expect(command.indexOf('confirm_dialog::confirm')).toBeGreaterThan(
            command.indexOf('ssh_fingerprint'));
        expect(command).toContain('"identity import was declined"');
        // Three-state comment semantics (absent=keep, empty=remove,
        // value=store). B2-b step 6 moved them from the command body into
        // apply_import_comment (the command now threads a typed
        // Option<String> and delegates). The arms below are the regression
        // signal: flatten the None arm and a null comment DELETES the
        // stored comment; storage failures must propagate — no `let _ =`.
        const commentArm = fnBody(androidSrc, 'apply_import_comment');
        expect(commentArm).toContain('comment: Option<&str>');
        expect(commentArm).toContain('Some("") =>');
        expect(commentArm).toContain('set_secret(IDENTITY_COMMENT_KEY, value.as_bytes())');
        expect(commentArm).toContain('remove_secret(IDENTITY_COMMENT_KEY)');
        // Best-effort cleanup of the DEAD old key's comment is the ONE
        // legitimate swallow (B2-b step 6): every outcome-affecting write
        // above it propagates via map_err — a second `let _ =` anywhere
        // else in this function is the regression signal.
        expect((commentArm.match(/let _ =/g) || []).length).toBe(1);
        expect(commentArm).toContain('let _ = crate::storage::remove_secret(');
        expect(commentArm).toMatch(/identity_comment_storage_key\(\s*old_key_id/);
        // Registry-world apply path: the old inline fingerprint
        // set_secret became the §5 cache invalidation helper.
        expect(command).toContain('apply_import_replace');
        expect(command).toContain('invalidate_identity_fingerprint_cache');
        expect(androidSrc).not.toContain('take_fresh_import_approval');
    });

    test('desktop sign_with_identity keeps the native confirm for authorize-pubkey only', () => {
        // Issue #182 follow-up, narrowed 2026-09-04: rename intents auto-sign
        // (omta is trusted as an OTA-verified bundle; the omta-level gesture
        // red line still pins which page paths submit renames).
        // Authorize-pubkey re-roots a trust anchor (#178) and stays gated.
        const desktopIdentity = read('crates/omtn-desktop/src/identity.rs');
        const body = fnBody(desktopIdentity, 'sign_with_identity');
        expect(body).toContain('is_authorize_pubkey_intent_message');
        expect(body).not.toContain('is_sensitive_intent_message');
        const gate = fnBody(desktopSrc, 'gate_sensitive_intent_sign');
        // Chained across lines in the source — assert both links.
        expect(gate).toContain('confirm_store()');
        expect(gate).toContain('.prepare(');
        expect(gate).toContain('"identity-intent-sign"');
        // A None `existing` would hit prepare's first-set exemption (Ok(None))
        // and the gate would hard-error instead of ever opening its window.
        expect(gate).toContain('Some("identity")');
        // The desktop resolve must know the kind: without an apply arm the
        // approval reports failure and the parked sign sees "declined".
        const resolveStart = desktopSrc.indexOf('fn native_confirm_resolve');
        expect(resolveStart).toBeGreaterThan(-1);
        const resolve = fnBody(desktopSrc, 'native_confirm_resolve');
        expect(resolve).toContain('"identity-intent-sign" => Ok(())');
    });

    test('rename intents are no longer gated anywhere in the sign path', () => {
        // Product decision 2026-09-04: renames auto-sign. The gate predicate
        // must match the authorize-pubkey prefix only.
        const gateModule = read('crates/omt-common/src/identity_sign_gate.rs');
        expect(gateModule).toContain('pub fn is_authorize_pubkey_intent_message');
        expect(gateModule).toContain('starts_with(authorize_pubkey_intent::DOMAIN_TAG)');
        expect(gateModule).not.toContain('pub fn is_sensitive_intent_message');
        expect(gateModule).not.toContain('starts_with(rename_intent::DOMAIN_TAG)');
    });

    test('android sign_with_identity keeps the native confirm for authorize-pubkey only', () => {
        const androidBody = fnBody(androidSrc, 'sign_with_identity');
        expect(androidBody).toContain('is_authorize_pubkey_intent_message');
        expect(androidBody).not.toContain('is_sensitive_intent_message');
        // 2026-09-17 confirm-dialog rework: the dialog decision signs THESE
        // bytes in THIS invocation — the old armed-slot retry could never
        // complete (fresh nonce per retry vs the digest-bound slot).
        expect(androidBody).toContain('confirm_dialog::confirm');
        expect(androidBody).toContain('"identity signing was declined"');
        // Legacy page path kept for older omtn pairings.
        expect(androidSrc).toContain('grant_intent_sign_approval(payload_sha256)');
    });

    test('rename flows never fall back to unsigned when the native gate is pending', () => {
        // The best-effort signed-rename fallback must rethrow gate errors —
        // otherwise a compromised page could dodge the confirmation by
        // simply sending the unsigned legacy rename.
        const devices = read('web/src/js/devices.js');
        const sessions = read('web/src/js/sessions.js');
        for (const src of [devices, sessions]) {
            const fallbackIdx = src.indexOf('falling back to unsigned');
            expect(fallbackIdx).toBeGreaterThan(-1);
            const guard = src.slice(Math.max(0, fallbackIdx - 800), fallbackIdx);
            expect(guard).toContain('identity_sign_confirm_pending');
            expect(guard).toMatch(/confirmation \(required\|timed out\|closed\)/);
        }
    });

    test('both shells register the confirm-page commands', () => {
        expect(desktopSrc).toContain('native_confirm_lookup,');
        expect(desktopSrc).toContain('native_confirm_resolve,');
        expect(androidSrc).toContain('native_confirm_lookup,');
        expect(androidSrc).toContain('native_confirm_resolve,');
    });

    test('confirm page renders via textContent only and talks only to the native confirm commands', () => {
        // Every <script> block on the page (theme hook included).
        const scripts = confirmPage.split('<script>').slice(1)
            .map((chunk) => chunk.split('</script>')[0]);
        expect(scripts.length).toBeGreaterThanOrEqual(1);
        for (const script of scripts) {
            expect(script).not.toContain('innerHTML');
            expect(script).not.toContain('insertAdjacentHTML');
            expect(script).not.toContain('document.write');
        }
        expect(confirmPage).toContain("native_confirm_lookup', { token }");
        expect(confirmPage).toContain("const decision = { token, approve }");
        expect(confirmPage).toContain("native_confirm_resolve', decision");
        // The page must never be reachable with a malformed token shape.
        expect(confirmPage).toContain("/^[0-9a-fA-F]{32}$/.test(token)");
    });

    test('only the native incoming-file confirmation may remember a peer', () => {
        expect(confirmPage).toContain('approvable && view.canRemember === true');
        expect(confirmPage).toContain('!rememberOption.hidden && approve && rememberEl.checked');
        expect(desktopSrc).toContain('"peer-file-accept" if remember == Some(true)');
    });

    test('confirm page keeps native settle one-shot after an apply failure', () => {
        // native_confirm_resolve consumes the token before applying the
        // change. A failed apply therefore leaves the page terminal: both
        // actions stay busy and hidden, and the message sends the user back
        // to the app for a fresh request.
        expect(confirmPage).toContain('if (settling) return;');
        expect(confirmPage).toContain("actionsEl.classList.add('is-loading')");
        expect(confirmPage).toContain('actionsEl.hidden = true');
        expect(confirmPage).toContain("setState('error', '!')");
        expect(confirmPage).not.toContain('resetActions');
        expect(confirmPage.match(/settling\s*=\s*false/g)).toHaveLength(1);
        expect(confirmPage).toContain('native_confirm_failed_approve');
    });

    test('native apply failure leaves the confirmation page terminal', async () => {
        const token = '0123456789abcdef0123456789abcdef';
        const calls = [];
        let rejectResolve;
        const dom = new JSDOM(confirmPage, {
            url: `https://app.example/native-confirm.html?token=${token}`,
            runScripts: 'dangerously',
            beforeParse(window) {
                window.__omtI18n = { createOmtI18n, OMT_I18N_DICTIONARIES };
                window.__OMT_SHELL_INVOKE__ = (command, args) => {
                    calls.push({ command, args });
                    if (command === 'native_confirm_lookup') {
                        // Real dictionary keys, like every production
                        // ConfirmRequest — literal text has no entry and the
                        // page now treats an untranslatable confirm as
                        // undecidable (issue #16 codex round 1).
                        return Promise.resolve({
                            kind: 'server-url-change',
                            title: 'nc_server_change_title',
                            message: 'nc_server_change_message',
                            fields: [{ label: 'nc_server_current', value: 'https://omts.example' }],
                        });
                    }
                    if (command === 'native_confirm_resolve') {
                        return new Promise((_, reject) => { rejectResolve = reject; });
                    }
                    return Promise.reject(new Error(`unexpected command: ${command}`));
                };
            },
        });
        const { document } = dom.window;
        const waitFor = () => new Promise((resolve) => dom.window.setTimeout(resolve, 0));
        await waitFor();

        const actions = document.getElementById('actions');
        const approve = document.getElementById('approve');
        expect(actions.hidden).toBe(false);
        approve.click();
        approve.click();
        expect(calls.filter(({ command }) => command === 'native_confirm_resolve')).toHaveLength(1);
        expect(approve.disabled).toBe(true);

        rejectResolve(new Error('single-use token already consumed'));
        await waitFor();
        expect(actions.hidden).toBe(true);
        expect(actions.classList.contains('is-loading')).toBe(true);
        expect(approve.disabled).toBe(true);
        expect(document.getElementById('message').textContent)
            .toContain('Return to the app and start again.');

        // A terminal state cannot issue another native resolve call.
        approve.click();
        document.getElementById('deny').click();
        expect(calls.filter(({ command }) => command === 'native_confirm_resolve')).toHaveLength(1);
        dom.window.close();
    });

    // Runs a confirm page in jsdom against one lookup view and reports what
    // the user could do, plus every native call the page made.
    const driveConfirmPage = async (html, view, dictionaries = OMT_I18N_DICTIONARIES) => {
        const token = '0123456789abcdef0123456789abcdef';
        const calls = [];
        const dom = new JSDOM(html, {
            url: `https://app.example/native-confirm.html?token=${token}`,
            runScripts: 'dangerously',
            beforeParse(window) {
                // An assembled page carries its own runtime and dictionary;
                // the source page takes the ones given here.
                if (!window.__omtI18n) {
                    window.__omtI18n = { createOmtI18n, OMT_I18N_DICTIONARIES: dictionaries };
                }
                window.__OMT_SHELL_INVOKE__ = (command, args) => {
                    calls.push({ command, args });
                    if (command === 'native_confirm_lookup') return Promise.resolve(view);
                    if (command === 'native_confirm_resolve') return Promise.resolve(null);
                    return Promise.reject(new Error(`unexpected command: ${command}`));
                };
            },
        });
        const waitFor = () => new Promise((resolve) => dom.window.setTimeout(resolve, 0));
        await waitFor();
        const { document } = dom.window;
        const out = {
            // Live reads: a click changes them a tick later.
            get state() { return document.getElementById('confirm-card').dataset.state; },
            get title() { return document.getElementById('title').textContent; },
            get message() { return document.getElementById('message').textContent; },
            get actionsHidden() { return document.getElementById('actions').hidden; },
            get approveHidden() { return document.getElementById('approve').hidden; },
            get fieldsHidden() { return document.getElementById('fields').hidden; },
            get body() { return document.body.textContent; },
            click: (id) => document.getElementById(id).click(),
            resolves: () => calls.filter(({ command }) => command === 'native_confirm_resolve').map(({ args }) => args.approve),
            close: () => dom.window.close(),
            waitFor,
        };
        return out;
    };

    // The current dictionary minus the foreign-key / TLS warning keys: what
    // a page older than the shell carries.
    const olderDictionary = () => {
        const older = {};
        for (const [group, entries] of Object.entries(OMT_I18N_DICTIONARIES)) {
            older[group] = Object.fromEntries(Object.entries(entries)
                .filter(([key]) => !/^ssh_(confirm_authorize_.*foreign|tls_verify_off|field_tls_verify|pubkey_owner|pubkey_fp)/.test(key)));
        }
        return older;
    };

    const foreignKeyView = {
        kind: 'ssh-install-authorize-foreign-key',
        title: 'ssh_confirm_authorize_title_foreign_key_insecure',
        message: 'ssh_confirm_authorize_message_foreign_key_insecure',
        fields: [
            { label: 'ssh_field_target', value: 'box.lan:22' },
            { label: 'ssh_field_tls_verify', value: 'ssh_tls_verify_off', valueIsKey: true },
        ],
    };

    // issue #16 (codex round 1): a shell newer than the active omta page can
    // hand the confirm page a kind whose dictionary keys that page lacks.
    // Rendering the raw key names beside a live Approve button let the user
    // accept a warning they could not read. Approve is withheld; Deny stays
    // live, because declining needs nothing the user must read first
    // (codex round 2: it used to leave the page with no decision at all).
    test('confirm page offers only Deny when a required key has no translation', async () => {
        const page = await driveConfirmPage(confirmPage, foreignKeyView, olderDictionary());

        expect(page.state).toBe('error');
        expect(page.title).toBe('Cannot confirm');
        expect(page.message).toContain('This confirmation cannot be displayed');
        expect(page.fieldsHidden).toBe(true);
        // No raw dictionary key is shown anywhere.
        expect(page.body).not.toContain('ssh_confirm_authorize');
        expect(page.body).not.toContain('ssh_tls_verify_off');
        // Approve is gone — not even a synthetic click can resolve it …
        expect(page.actionsHidden).toBe(false);
        expect(page.approveHidden).toBe(true);
        page.click('approve');
        await page.waitFor();
        expect(page.resolves()).toEqual([]);
        // … while Deny is a real, live decision.
        page.click('deny');
        await page.waitFor();
        expect(page.resolves()).toEqual([false]);
        expect(page.message).toBe('Declined. Nothing was changed.');
        page.close();
    });

    // issue #16 (codex round 2): the REAL old confirm page — 4489b08,
    // assembled with its own dictionary, exactly what an activated omta
    // bundle of that build carries — against the view a newer shell now
    // sends. The old page prints the raw dictionary key as the title and
    // wires Approve anyway. That page cannot be fixed any more, so the shell
    // must never serve it: the desktop loader pins the shell-owned security
    // pages to the build-embedded copy.
    test('the 4489b08 confirm page approves an unreadable warning — the shell serves only its own page', async () => {
        const oldPage = readSource('js/__tests__/snapshots/4489b08-native-confirm.html');
        expect(oldPage).toContain('OMT_I18N_DICTIONARIES');
        expect(oldPage).not.toContain('ssh_confirm_authorize_title_foreign_key_insecure');

        // The hazard, as the review measured it on the real old page.
        const old = await driveConfirmPage(oldPage, foreignKeyView);
        expect(old.state).toBe('ready');
        expect(old.title).toContain('ssh_confirm_authorize_title_foreign_key_insecure');
        expect(old.actionsHidden).toBe(false);
        old.click('approve');
        await old.waitFor();
        expect(old.resolves()).toEqual([true]);
        old.close();

        // The page the shell serves instead refuses to approve that view —
        // here with a dictionary that lacks the keys, the same situation the
        // old page was in.
        const current = await driveConfirmPage(confirmPage, foreignKeyView, olderDictionary());
        expect(current.state).toBe('error');
        expect(current.title).toBe('Cannot confirm');
        expect(current.approveHidden).toBe(true);
        current.click('approve');
        await current.waitFor();
        expect(current.resolves()).toEqual([]);
        current.close();

        // … and the loader hands that page out for both shell-owned entries
        // before it ever reads the activated bundle.
        const owned = fnBody(shellModule, 'is_shell_owned_entry(');
        expect(owned).toContain('"native-confirm.html"');
        expect(owned).toContain('"native-ssh-creds.html"');
        const loader = fnBody(desktopSrc, 'omta_load_entry(');
        const decide = loader.indexOf('if omtn_shell::is_shell_owned_entry(&entry) {');
        expect(decide).toBeGreaterThan(-1);
        expect(decide).toBeLessThan(loader.indexOf('omtn_shell::read_active_entry('));
        expect(decide).toBeLessThan(loader.indexOf('runtime.begin_omta_load('));
        // The shell-owned arm serves the embedded copy.
        const arm = loader.slice(decide, loader.indexOf('} else {', decide));
        expect(arm).toContain('fallback.to_string()');
    });

    test('a missing VALUE key is caught too, a complete view still renders with its buttons', async () => {
        const token = '0123456789abcdef0123456789abcdef';
        const view = {
            kind: 'ssh-install-authorize',
            title: 'ssh_confirm_authorize_title',
            message: 'ssh_confirm_authorize_message',
            fields: [
                { label: 'ssh_field_target', value: 'box.lan:22' },
                { label: 'ssh_field_pubkey_owner', value: 'ssh_pubkey_owner_own', valueIsKey: true },
            ],
        };
        const run = async (dictionaries, lookup) => {
            const dom = new JSDOM(confirmPage, {
                url: `https://app.example/native-confirm.html?token=${token}`,
                runScripts: 'dangerously',
                beforeParse(window) {
                    window.__omtI18n = { createOmtI18n, OMT_I18N_DICTIONARIES: dictionaries };
                    window.__OMT_SHELL_INVOKE__ = (command) => command === 'native_confirm_lookup'
                        ? Promise.resolve(lookup)
                        : Promise.reject(new Error(`unexpected command: ${command}`));
                },
            });
            const waitFor = () => new Promise((resolve) => dom.window.setTimeout(resolve, 0));
            await waitFor();
            const { document } = dom.window;
            const out = {
                state: document.getElementById('confirm-card').dataset.state,
                actionsHidden: document.getElementById('actions').hidden,
                approveHidden: document.getElementById('approve').hidden,
                title: document.getElementById('title').textContent,
                rows: [...document.querySelectorAll('#fields dd')].map((dd) => dd.textContent),
            };
            dom.window.close();
            return out;
        };
        // Full dictionary: the normal confirm renders and can be approved.
        const complete = await run(OMT_I18N_DICTIONARIES, view);
        expect(complete.state).toBe('ready');
        expect(complete.actionsHidden).toBe(false);
        expect(complete.rows[1]).toBe(OMT_I18N_DICTIONARIES.common.ssh_pubkey_owner_own.en);
        // A valueIsKey row whose key is missing blocks the decision as well.
        const older = {};
        for (const [group, entries] of Object.entries(OMT_I18N_DICTIONARIES)) {
            older[group] = Object.fromEntries(Object.entries(entries)
                .filter(([key]) => !/^ssh_pubkey_owner/.test(key)));
        }
        const blocked = await run(older, view);
        expect(blocked.state).toBe('error');
        // No Approve without the copy; Deny stays available.
        expect(blocked.actionsHidden).toBe(false);
        expect(blocked.approveHidden).toBe(true);
        expect(blocked.title).toBe('Cannot confirm');
    });

    // issue #16 (codex round 1): the ASSEMBLED confirm page must carry the
    // SSH install warning copy — the assembler prunes this page's dictionary
    // to the keys the native sources mention — and render it readably in
    // both languages, with the decision buttons present only when it can.
    test('the assembled confirm page carries the SSH warning copy in both languages', async () => {
        const html = readFileSync(join(repoRoot, 'web', 'static', 'native-confirm.html'), 'utf-8');
        const script = [...html.matchAll(/<script[^>]*>([\s\S]*?)<\/script>/g)]
            .map((m) => m[1])
            .find((body) => body.includes('OMT_I18N_DICTIONARIES'));
        const win = {};
        new Function('window', script)(win);
        const pruned = Object.assign({}, ...Object.values(win.__omtI18n.OMT_I18N_DICTIONARIES));
        for (const key of [
            'ssh_confirm_authorize_title_insecure', 'ssh_confirm_authorize_message_insecure',
            'ssh_confirm_authorize_title_foreign_key', 'ssh_confirm_authorize_message_foreign_key',
            'ssh_confirm_authorize_title_foreign_key_insecure', 'ssh_confirm_authorize_message_foreign_key_insecure',
            'ssh_field_pubkey_fp', 'ssh_field_pubkey_owner', 'ssh_pubkey_owner_own', 'ssh_pubkey_owner_foreign',
            'ssh_field_tls_verify', 'ssh_tls_verify_off', 'native_confirm_missing_copy',
            'ssh_confirm_authorize_title_plain_http', 'ssh_confirm_authorize_message_plain_http',
            'ssh_confirm_authorize_title_foreign_key_plain_http', 'ssh_confirm_authorize_message_foreign_key_plain_http',
            'ssh_tls_plain_http',
        ]) {
            expect(pruned[key], `${key} must ride with the assembled confirm page`).toEqual(OMT_I18N_DICTIONARIES.common[key]);
            expect(pruned[key].en, `${key}.en`).toBeTypeOf('string');
            expect(pruned[key].zh, `${key}.zh`).toBeTypeOf('string');
        }

        const dict = OMT_I18N_DICTIONARIES.common;
        const view = {
            kind: 'ssh-install-authorize-foreign-key',
            title: 'ssh_confirm_authorize_title_foreign_key_insecure',
            message: 'ssh_confirm_authorize_message_foreign_key_insecure',
            fields: [
                { label: 'ssh_field_target', value: 'box.lan:22' },
                { label: 'ssh_field_tls_verify', value: 'ssh_tls_verify_off', valueIsKey: true },
            ],
        };
        const run = async (lang) => {
            const token = '0123456789abcdef0123456789abcdef';
            const dom = new JSDOM(html, {
                url: `https://app.example/native-confirm.html?token=${token}`,
                runScripts: 'dangerously',
                beforeParse(window) {
                    window.localStorage.setItem('omt_lang', lang);
                    window.__OMT_SHELL_INVOKE__ = (command) => (command === 'native_confirm_lookup'
                        ? Promise.resolve(view)
                        : Promise.reject(new Error(`unexpected command: ${command}`)));
                },
            });
            const waitFor = () => new Promise((resolve) => dom.window.setTimeout(resolve, 0));
            await waitFor();
            const { document } = dom.window;
            const out = {
                title: document.getElementById('title').textContent,
                message: document.getElementById('message').textContent,
                row: document.querySelector('#fields dd:last-of-type').textContent,
                actionsHidden: document.getElementById('actions').hidden,
            };
            dom.window.close();
            return out;
        };
        // The page ships its own runtime and dictionary: nothing is injected.
        for (const lang of ['en', 'zh']) {
            const rendered = await run(lang);
            expect(rendered.title, lang).toBe(dict.ssh_confirm_authorize_title_foreign_key_insecure[lang]);
            expect(rendered.message, lang).toBe(dict.ssh_confirm_authorize_message_foreign_key_insecure[lang]);
            expect(rendered.row, lang).toBe(dict.ssh_tls_verify_off[lang]);
            expect(rendered.title, lang).not.toContain('ssh_');
            expect(rendered.actionsHidden, lang).toBe(false);
        }
    });

    test('confirm page translates native keys and valueIsKey-flagged values', async () => {
        // omtn passes dictionary KEYS in ConfirmRequest; the trusted page
        // translates them. Field VALUES stay verbatim data unless Rust
        // explicitly flags them with valueIsKey — translation is never
        // inferred from the value's content.
        const token = '0123456789abcdef0123456789abcdef';
        const dom = new JSDOM(confirmPage, {
            url: `https://app.example/native-confirm.html?token=${token}`,
            runScripts: 'dangerously',
            beforeParse(window) {
                window.__omtI18n = { createOmtI18n, OMT_I18N_DICTIONARIES };
                window.__OMT_SHELL_INVOKE__ = (command) => {
                    if (command === 'native_confirm_lookup') {
                        return Promise.resolve({
                            kind: 'server-url-change',
                            title: 'nc_server_change_title',
                            message: 'nc_server_change_message',
                            fields: [
                                { label: 'nc_server_current', value: 'https://old.example' },
                                { label: 'nc_server_new', value: 'nc_value_none', valueIsKey: true },
                                // A user-supplied value that happens to look
                                // like the retired `i18n:` prefix convention
                                // must render byte-for-byte.
                                { label: 'nc_mcp_args', value: 'i18n:nc_value_none' },
                            ],
                        });
                    }
                    return Promise.reject(new Error(`unexpected command: ${command}`));
                };
            },
        });
        const { document } = dom.window;
        const waitFor = () => new Promise((resolve) => dom.window.setTimeout(resolve, 0));
        await waitFor();

        expect(document.getElementById('title').textContent).toBe('Change account server?');
        expect(document.getElementById('message').textContent).toContain('different omts address');
        const dts = document.querySelectorAll('#fields dt');
        const dds = document.querySelectorAll('#fields dd');
        expect(dts[0].textContent).toBe('Current address');
        expect(dds[0].textContent).toBe('https://old.example');
        expect(dds[1].textContent).toBe('(none)');
        expect(dds[2].textContent).toBe('i18n:nc_value_none');
        dom.window.close();
    });
});

describe('issue #5 SSH install confirm kinds (ssh_install)', () => {
    // Same bounds-checked array slice as the identity section: a bare
    // toContain on the whole module would match comments or unrelated
    // arrays.
    const arrayBody = (name) => {
        const start = confirmModule.indexOf(`const ${name}`);
        expect(start, `${name} must exist`).toBeGreaterThan(-1);
        const end = confirmModule.indexOf('];', start);
        return confirmModule.slice(start, end);
    };

    // issue #16 W5-02: the install authorization for a key that is not one of
    // this machine's identity keys is its own kind (the wording differs), so
    // it shares every gate rule with the three above.
    const sshKinds = [
        'ssh-hostkey-trust', 'ssh-install-authorize', 'ssh-install-authorize-foreign-key', 'ssh-hostkey-remove',
    ];

    test('hostkey trust / install authorize / foreign-key authorize / hostkey remove are all sensitive confirms', () => {
        const sensitive = arrayBody('SENSITIVE_CONFIRM_KINDS');
        for (const kind of sshKinds) {
            expect(sensitive, kind).toContain(`"${kind}"`);
        }
    });

    // codex round 2: this used to assert the install kinds are NOT in the
    // first-set table while its title claimed they never ride the exemption —
    // backwards. They decide which host the shell connects to and as who,
    // exactly like the host-key pin: in the table (a plain `prepare` confirms
    // a first set too), on top of the hook's prepare_forced.
    test('hostkey trust and both install authorizations are first-set kinds; hostkey remove is not', () => {
        const firstSet = arrayBody('FIRST_SET_CONFIRM_KINDS');
        expect(firstSet).toContain('"ssh-hostkey-trust"');
        expect(firstSet).toContain('"ssh-install-authorize"');
        expect(firstSet).toContain('"ssh-install-authorize-foreign-key"');
        expect(firstSet).not.toContain('"ssh-hostkey-remove"');
    });

    test('the ssh kinds resolve as identity-intent (Ok(())) — resolve never auto-approves them', () => {
        // ssh install decisions are one-shot user intents made in the
        // native window; resolve's job is to accept that intent, not to
        // second-guess it. Pin the arm so a future kind-split cannot
        // silently drop one into a decline path.
        const arm = /"ssh-hostkey-trust"\s*\|\s*"ssh-install-authorize"\s*\|\s*"ssh-install-authorize-foreign-key"\s*\|\s*"ssh-hostkey-remove"\s*=>\s*Ok\(\(\)\)/;
        expect(arm.test(desktopSrc), 'ssh kinds resolve arm not found in main.rs').toBe(true);
        // Every ssh kind the gate registers is covered by that one arm: a
        // kind listed in SENSITIVE_CONFIRM_KINDS but missing from the arm
        // would fail at resolve time with "unknown confirmation kind".
        const listed = [...arrayBody('SENSITIVE_CONFIRM_KINDS').matchAll(/"(ssh-[a-z-]+)"/g)].map((m) => m[1]);
        expect(listed.sort()).toEqual([...sshKinds].sort());
    });
});
