// issue #16 W5-05 — native GETs to page-supplied URLs (omtn shells).
//
// `installer_metainfo_verify` fetches the metainfo URL the PAGE hands over
// from native code, so the page's CSP `connect-src` never sees that request.
// Left unchecked the command was a GET to any host with any query string — a
// way for injected page JS to send data out. The Rust tests pin the rule
// itself (`installer::assert_page_catalog_url`, the android server-root
// probe); this reflection test pins the wiring in both shells and the two
// page-side facts the allowlist relies on.

import { describe, test, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(__dirname, '..', '..', '..', '..');
const read = (rel) => readFileSync(join(repoRoot, rel), 'utf-8');
const installerSrc = read('crates/omtn-installer.rs');
const desktopSrc = read('crates/omtn-desktop/src/main.rs');
const androidSrc = read('crates/omtn-android/src/lib.rs');
const androidShellSrc = read('crates/omtn-android/src/shell_config.rs');
const settingsSrc = read('web/src/js/settings.js');
const downloadsSrc = read('web/src/js/downloads.js');

// Rust item: from its marker to the first closing brace at column 0.
function rustItem(src, marker) {
    const start = src.indexOf(marker);
    expect(start, `${marker} not found`).toBeGreaterThan(-1);
    const end = src.indexOf('\n}\n', start);
    expect(end, `${marker} closing brace not found`).toBeGreaterThan(start);
    return src.slice(start, end + 3);
}

// Class method in page JS: from its marker to the next closing brace at
// method indentation (nested blocks close deeper).
function jsMethod(src, marker) {
    const start = src.indexOf(marker);
    expect(start, `${marker} not found`).toBeGreaterThan(-1);
    const end = src.indexOf('\n    }\n', start);
    expect(end, `${marker} closing brace not found`).toBeGreaterThan(start);
    return src.slice(start, end + 7);
}

const officialHosts = (() => {
    const line = installerSrc.match(/pub\(crate\) const OFFICIAL_RELEASE_HOSTS: \[&str; \d+\] = \[([^\]]+)\];/);
    expect(line, 'OFFICIAL_RELEASE_HOSTS not found').not.toBeNull();
    return [...line[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
})();

describe('issue #16 W5-05: a page-supplied catalog URL is confined before any fetch', () => {
    test('installer_metainfo_verify checks the URL against the trusted origins, then fetches', () => {
        const body = rustItem(installerSrc, 'pub async fn installer_metainfo_verify(');
        const check = body.indexOf('assert_page_catalog_url(&parsed, &crate::trusted_release_origins())?;');
        const fetch = body.indexOf('fetch_and_verify_metainfo(&fetch_url');
        expect(check, 'allowlist check before the fetch').toBeGreaterThan(-1);
        expect(fetch).toBeGreaterThan(check);
        // The origin probe only trusts https origins, so http sources never
        // sneak in through the saved list.
        const origin = rustItem(installerSrc, 'pub(crate) fn https_origin(');
        expect(origin).toContain('if parsed.scheme() != "https"');
    });

    test('both shells hand the rule only the sources the user CONFIRMED natively', () => {
        expect(rustItem(desktopSrc, 'pub(crate) fn trusted_release_origins()'))
            .toContain('trusted_release_origins_at(&read_config())');
        const desktop = rustItem(desktopSrc, 'fn trusted_release_origins_at(');
        // "apply default mirror" writes the omta manifest and the omtn
        // catalog natively, through the confirm gates.
        expect(desktop).toContain('saved.extend(cfg.manifest_url);');
        expect(desktop).toContain('shell_config::omtn_update_catalog_url_from_value(stored)');
        expect(desktop).toContain('installer::trusted_release_origins_from(saved)');
        // codex round 3: the server root is NOT a source. Its FIRST value is
        // saved without a confirmation (onboarding input, or the page's
        // legacy localStorage value migrated on first run — app.js), so the
        // page alone decides it; a catalog signature is only checked after
        // the request went out.
        expect(desktop).not.toMatch(/web_base_url|server_url|read_web_base_url/);

        // Mobile has no omtn source editing: the saved omta manifest only,
        // read on the installer build.
        const android = rustItem(androidSrc, 'pub(crate) fn trusted_release_origins()');
        expect(android).toContain('saved.extend(config.manifest_url);');
        expect(android).not.toContain('stored_api_base_url_for_csp_pin');
        expect(android).toContain('crate::installer::trusted_release_origins_from(saved)');
        const gate = androidSrc.slice(
            androidSrc.lastIndexOf('#[cfg(', androidSrc.indexOf('pub(crate) fn trusted_release_origins()')),
            androidSrc.indexOf('pub(crate) fn trusted_release_origins()'),
        );
        expect(gate).toContain('target_os = "android"');
    });

    test('the wizard can only produce URLs the rule accepts', () => {
        // Every built-in mirror host is an official release host …
        const hosts = [...jsMethod(settingsSrc, '_builtinMirrors() {').matchAll(/https:\/\/([^/'"]+)/g)]
            .map((m) => m[1]);
        expect(hosts.length).toBeGreaterThan(0);
        for (const host of hosts) expect(officialHosts).toContain(host);
        // … and the catalog URL is `<base>/metainfo.json` plus the one
        // cache-buster the rule carves out (digits only).
        const catalog = jsMethod(downloadsSrc, '_downloadCatalogUrl() {');
        expect(catalog).toContain("this._officialChannelBase('omtc') + '/metainfo.json?nocache=' + Date.now()");
    });

    test('"apply default mirror" saves the channels natively before the mirror becomes the default', () => {
        // The allowlist trusts a custom mirror ONLY because its omta manifest
        // (and omtn catalog on desktop) are stored natively first, behind the
        // confirm gates. Reordering these would make a freshly applied mirror
        // unusable in the wizard.
        const apply = jsMethod(settingsSrc, 'async _applyDefaultMirror(');
        const omtaSave = apply.indexOf("omtaWrite('omta_update_set_config'");
        const omtnSave = apply.indexOf("omtnWrite('omtn_update_check_set'");
        const becomesDefault = apply.indexOf("['omt_default_mirror', mirror.id]");
        for (const [name, at] of [['omta save', omtaSave], ['omtn save', omtnSave], ['default mirror', becomesDefault]]) {
            expect(at, name).toBeGreaterThan(-1);
        }
        expect(omtaSave).toBeLessThan(becomesDefault);
        expect(omtnSave).toBeLessThan(becomesDefault);
        expect(apply).toContain('manifest_url: mirror.omtaManifest');
        expect(apply).toContain('catalogUrl: mirror.omtnCatalog');
    });

    test('android probes only a bare server root — for roots the PAGE submits', () => {
        const validate = rustItem(androidShellSrc, 'pub async fn validate_web_base_url(');
        const check = validate.indexOf('assert_probeable_web_base_url(url)?;');
        expect(check, 'bare-root check before the probe').toBeGreaterThan(-1);
        expect(check).toBeLessThan(validate.indexOf('probe_web_base_url(&normalized)'));
        const probe = rustItem(androidShellSrc, 'async fn probe_web_base_url(');
        expect(probe).toContain('reqwest::Client::builder()');
        // Only the page-submitted path is strict — reading a saved root stays
        // lenient, so a legacy value cannot lock anyone out at startup.
        expect(rustItem(androidShellSrc, 'pub fn cached_startup_url('))
            .not.toContain('assert_probeable_web_base_url');
        // codex round 3: the legacy-key migration branch has its own rule —
        // a fragment is dropped, credentials / a query string are kept as
        // stored for the user to edit — and startup goes through it instead
        // of the page-submission rule.
        const legacy = rustItem(androidShellSrc, 'pub async fn migrate_legacy_web_base_url(');
        expect(legacy).toContain('clean_legacy_root(saved)?');
        expect(legacy).not.toContain('assert_probeable_web_base_url');
        const clean = rustItem(androidShellSrc, 'fn clean_legacy_root(');
        expect(clean).toContain('url.query().is_some()');
        expect(clean).toContain('url.set_fragment(None)');
        const resolve = rustItem(androidSrc, 'async fn resolve_saved_web_base_url(');
        expect(resolve).toContain('crate::shell_config::migrate_legacy_web_base_url(&saved, allow_dev_http).await');
        expect(resolve).not.toContain('validate_web_base_url(');
    });

    // codex round 4: the legacy root that rule KEEPS (credentials, a query
    // string) is handed to the onboarding form to edit, through its own
    // command — a backfill and nothing else. The startup getters keep
    // answering `None` for it: a mobile page that receives a URL launches
    // terminal.html with it.
    test('android offers the kept legacy root to the form through a backfill-only getter', () => {
        const pending = rustItem(androidShellSrc, 'pub fn pending_legacy_server_url(');
        expect(pending).toContain('if web_base_url.is_some() {');
        expect(pending).not.toMatch(/probe|validate_web_base_url|assert_probeable/);

        // The command reads storage and applies the rule: no request, no write.
        const cmd = rustItem(androidSrc, 'async fn onboarding_get_pending_server_url()');
        expect(cmd).toContain('crate::shell_config::pending_legacy_server_url(');
        expect(cmd).not.toMatch(/set_secret|remove_secret|validate_web_base_url|probe/);
        // Registered, and allowed to the bundled page (app ACL, issue #182).
        expect(androidSrc).toMatch(/onboarding_get_server_url,\s+onboarding_get_pending_server_url,/);
        const acl = read('crates/omtn-android/permissions/omta.toml');
        expect(acl).toMatch(/"onboarding_get_server_url",\s+"onboarding_get_pending_server_url",/);
        // Neither startup getter falls back to the kept value.
        for (const marker of ['async fn onboarding_is_complete()', 'async fn onboarding_get_server_url()']) {
            expect(rustItem(androidSrc, marker), marker).not.toContain('pending_legacy_server_url');
        }

        // Page: one place asks for it, and that place only fills the input.
        const page = read('web/src/onboarding.html');
        expect(page.match(/invoke\('onboarding_get_pending_server_url'\)/g)).toHaveLength(1);
        const start = page.indexOf('function backfillPendingServerUrl() {');
        expect(start, 'backfillPendingServerUrl not found').toBeGreaterThan(-1);
        const backfill = page.slice(start, page.indexOf('\n  }\n', start));
        expect(backfill).toContain('if (pending && input && !input.value) input.value = pending;');
        expect(backfill).not.toMatch(/fetch\(|connectAndLaunch\(|location\.replace|onboarding_validate_server_url/);
        // Both entries that show the form use it when no current root exists:
        // the mobile cold start and `?edit=1`.
        expect(page).toMatch(/if \(!url\) return backfillPendingServerUrl\(\);/);
        expect(page).toMatch(/if \(!url && !devices\.length\) return backfillPendingServerUrl\(\);/);
    });
});
