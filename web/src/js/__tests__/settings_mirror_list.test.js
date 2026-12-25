// @vitest-environment jsdom
// Mirror list (2026-09-24): the update-channel presets grew into a mirror
// registry — GitHub / Gitee / gh-proxy builtins plus user-added self-hosted
// customs — with one selectable DEFAULT mirror. This file pins the data
// model: URL shapes (gh-proxy prefixes every GitHub URL), the read-time
// fallback off the retired preset key, custom-mirror normalization, and
// the backup exclusion entries. The panel/apply flows are pinned alongside
// the preset tests they replace.
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const settingsSource = readSource('js/settings.js');
const downloadsSource = readSource('js/downloads.js');
const dialogSource = readSource('js/dialog.js');
const backupSource = readSource('js/backup.js');
const tailSource = readSource('tail.html');

function extractMethod(src, signature) {
    const start = src.indexOf(signature);
    if (start < 0) return null;
    let i = src.indexOf('{', start + signature.length - 1);
    let depth = 0;
    for (; i < src.length; i++) {
        if (src[i] === '{') depth++;
        else if (src[i] === '}') {
            depth--;
            if (depth === 0) return src.slice(start, i + 1);
        }
    }
    return null;
}

function loadMethod(src, signature, replacement) {
    const body = extractMethod(src, signature);
    expect(body, signature).not.toBeNull();
    // eslint-disable-next-line no-new-func
    return new Function(`return (${body.replace(signature, replacement)});`)();
}

function makeApp() {
    const app = new Function(`
        return new class {
            constructor() {
                this.escHtml = value => String(value).replace(/[&<>"]/g, character => ({
                    '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;',
                }[character]));
                this.escAttr = this.escHtml;
                this.t = (key, vars = {}) => key + (Object.keys(vars).length
                    ? ' ' + JSON.stringify(vars) : '');
                this.tHtml = this.t;
            }
            ${settingsSource}
            ${downloadsSource}
        };
    `)();
    app.showToast = vi.fn();
    return app;
}

// Desktop-shell shape for the apply/probe flows.
const DESKTOP_SHELL = {
    desktop_shell: true,
    mobile_shell: false,
    local_assets: true,
    contract_version: 6,
    omtn_update_check: true,
};

function mountShellBridge(app, shell, handlers) {
    app._shellInfo = shell;
    const calls = [];
    window.__omtShellBridge = {
        invokeCommand: () => async (cmd, payload) => {
            calls.push([cmd, payload]);
            const handler = handlers && handlers[cmd];
            if (handler) return handler(payload);
            return {};
        },
    };
    return calls;
}

const GH_LATEST = (repo) => 'https://github.com/oh-my-term/' + repo + '/releases/latest/download';
const GITEE_LATEST = (repo) => 'https://gitee.com/oh-my-term/' + repo + '/releases/download/latest';

beforeEach(() => {
    localStorage.clear();
    document.body.innerHTML = '';
    delete window.__omtShellBridge;
});

describe('builtin mirror table', () => {
    it('GitHub and Gitee entries carry all four channel URLs plus the per-component downloads map', () => {
        const app = makeApp();
        const mirrors = app._builtinMirrors();
        expect(mirrors['builtin:github'].omtc).toBe(GH_LATEST('release-omtc'));
        expect(mirrors['builtin:github'].omtnCatalog).toBe(GH_LATEST('release-omtn') + '/metainfo.json');
        expect(mirrors['builtin:github'].omtaManifest).toBe(GH_LATEST('release-omta') + '/omta-update.json');
        // downloads is a per-component repo map, not the channel URLs —
        // release-omts exists there but has no channel of its own.
        expect(mirrors['builtin:github'].downloads).toEqual({
            omtc: GH_LATEST('release-omtc'),
            omtn: GH_LATEST('release-omtn'),
            omts: GH_LATEST('release-omts'),
        });
        // Gitee has NO GitHub-style releases/latest/download alias — its
        // latest alias is /releases/download/latest/<file>.
        expect(mirrors['builtin:gitee'].omtc).toBe(GITEE_LATEST('release-omtc'));
        expect(mirrors['builtin:gitee'].omtnCatalog).toBe(GITEE_LATEST('release-omtn') + '/metainfo.json');
        expect(mirrors['builtin:gitee'].omtaManifest).toBe(GITEE_LATEST('release-omta') + '/omta-update.json');
        expect(mirrors['builtin:gitee'].downloads.omts).toBe(GITEE_LATEST('release-omts'));
    });

    it('gh-proxy prefixes EVERY GitHub URL, channel URLs and downloads alike', () => {
        const app = makeApp();
        const mirrors = app._builtinMirrors();
        const P = (u) => 'https://gh-proxy.com/' + u;
        expect(mirrors['builtin:ghproxy'].omtc).toBe(P(GH_LATEST('release-omtc')));
        expect(mirrors['builtin:ghproxy'].omtnCatalog).toBe(P(GH_LATEST('release-omtn') + '/metainfo.json'));
        // The manifest is host-relative, so the prefixed manifest URL keeps
        // resolve_bundle_url joining onto the prefixed host (release#3).
        expect(mirrors['builtin:ghproxy'].omtaManifest).toBe(P(GH_LATEST('release-omta') + '/omta-update.json'));
        expect(mirrors['builtin:ghproxy'].downloads).toEqual({
            omtc: P(GH_LATEST('release-omtc')),
            omtn: P(GH_LATEST('release-omtn')),
            omts: P(GH_LATEST('release-omts')),
        });
    });
});

describe('default mirror id + retired-key fallback', () => {
    it('falls back to builtin:auto with no keys at all', () => {
        const app = makeApp();
        expect(app._readDefaultMirrorId()).toBe('builtin:auto');
    });

    it('explains the retired omt_channel_preset at read time', () => {
        const app = makeApp();
        localStorage.setItem('omt_channel_preset', 'gitee');
        expect(app._readDefaultMirrorId()).toBe('builtin:gitee');
        localStorage.setItem('omt_channel_preset', 'github');
        expect(app._readDefaultMirrorId()).toBe('builtin:github');
    });

    it('a stored id wins; a dead id (custom mirror removed) falls back to auto', () => {
        const app = makeApp();
        localStorage.setItem('omt_default_mirror', 'builtin:gitee');
        expect(app._readDefaultMirrorId()).toBe('builtin:gitee');
        localStorage.setItem('omt_default_mirror', 'cdeadbeef');
        expect(app._readDefaultMirrorId()).toBe('builtin:auto');
    });
});

describe('custom mirrors: storage + normalization + resolution', () => {
    it('round-trips through JSON, tolerating garbage', () => {
        const app = makeApp();
        expect(app._readCustomMirrors()).toEqual([]);
        localStorage.setItem('omt_custom_mirrors', 'not json');
        expect(app._readCustomMirrors()).toEqual([]);
        localStorage.setItem('omt_custom_mirrors', '{"a":1}');
        expect(app._readCustomMirrors()).toEqual([]);
        localStorage.setItem('omt_custom_mirrors', '[{"id":"c1","base":"https://x.example"},{"nope":true},[1,2],"x"]');
        expect(app._readCustomMirrors()).toEqual([{ id: 'c1', base: 'https://x.example' }]);
        app._writeCustomMirrors([{ id: 'c1', label: 'lab', base: 'https://m.example/d' }]);
        expect(app._readCustomMirrors()).toEqual([{ id: 'c1', label: 'lab', base: 'https://m.example/d' }]);
    });

    it('normalizes trailing slashes and rebuilds through the URL parser', () => {
        const app = makeApp();
        expect(app._normalizeMirrorBase('https://mirror.example/omt/dist/')).toBe('https://mirror.example/omt/dist');
        expect(app._normalizeMirrorBase('  https://mirror.example  ')).toBe('https://mirror.example');
        expect(app._normalizeMirrorBase('https://mirror.example//omt//dist//')).toBe('https://mirror.example/omt/dist');
        // a query is REJECTED (review P2-1): every derived URL appends a
        // filename, so a base like /d?token=x would put omta-update.json
        // inside the query — fail-closed at entry instead. Credentials and
        // fragments are rejected the same way.
        expect(app._normalizeMirrorBase('https://mirror.example/d?token=x')).toBe('');
        expect(app._normalizeMirrorBase('https://user:pass@mirror.example/d')).toBe('');
        expect(app._normalizeMirrorBase('https://mirror.example/d#frag')).toBe('');
    });

    it('enforces https except for loopback hosts (same rule as the omtc source field)', () => {
        const app = makeApp();
        expect(app._normalizeMirrorBase('http://mirror.example/d')).toBe('');
        expect(app._normalizeMirrorBase('ftp://mirror.example/d')).toBe('');
        expect(app._normalizeMirrorBase('mirror.example/d')).toBe('');
        expect(app._normalizeMirrorBase('http://localhost:8080/omt/dist')).toBe('http://localhost:8080/omt/dist');
        expect(app._normalizeMirrorBase('http://127.0.0.1:9000/d')).toBe('http://127.0.0.1:9000/d');
        expect(app._normalizeMirrorBase('http://[::1]:9000/d')).toBe('http://[::1]:9000/d');
    });

    it('resolves a custom mirror to the dist-layout triplet with hostname label fallback', () => {
        const app = makeApp();
        app._writeCustomMirrors([
            { id: 'c1', label: '公司内网', base: 'https://mirror.internal.example/omt/dist' },
            { id: 'c2', base: 'https://other.example/d/' },
        ]);
        const m1 = app._resolveMirror('c1');
        expect(m1.builtin).toBe(false);
        expect(m1.label).toBe('公司内网');
        expect(m1.omtc).toBe('https://mirror.internal.example/omt/dist');
        expect(m1.omtnCatalog).toBe('https://mirror.internal.example/omt/dist/metainfo.json');
        expect(m1.omtaManifest).toBe('https://mirror.internal.example/omt/dist/omta-update.json');
        expect(m1.downloads).toEqual({
            omtc: 'https://mirror.internal.example/omt/dist',
            omtn: 'https://mirror.internal.example/omt/dist',
            omts: 'https://mirror.internal.example/omt/dist',
        });
        expect(app._resolveMirror('c2').label).toBe('other.example');
        expect(app._resolveMirror('nope')).toBeNull();
    });

    it('ignores a persisted mirror outside the current URL policy', () => {
        const app = makeApp();
        app._writeCustomMirrors([{ id: 'old', base: 'file:///example-dist' }]);
        expect(app._resolveMirror('old')).toBeNull();
        expect(app._allMirrors().some((mirror) => mirror.id === 'old')).toBe(false);
    });

    it('lists auto + builtins first, customs in add order', () => {
        const app = makeApp();
        app._writeCustomMirrors([{ id: 'cz', base: 'https://z.example' }, { id: 'ca', base: 'https://a.example' }]);
        expect(app._allMirrors().map((m) => m.id)).toEqual([
            'builtin:auto', 'builtin:github', 'builtin:gitee', 'builtin:ghproxy', 'cz', 'ca',
        ]);
    });

    it('download URLs follow the default mirror and fall back to GitHub', () => {
        const app = makeApp();
        // No keys: the GitHub fallback is byte-identical to the canonical
        // channels the old switch produced.
        expect(app._officialChannelBase('omtc')).toBe(GH_LATEST('release-omtc'));
        expect(app._officialChannelBase('omts')).toBe(GH_LATEST('release-omts'));
        expect(app._officialChannelBase('bogus')).toBeNull();
        localStorage.setItem('omt_default_mirror', 'builtin:gitee');
        expect(app._officialChannelBase('omtc')).toBe(GITEE_LATEST('release-omtc'));
        expect(app._downloadCatalogUrl()).toContain(GITEE_LATEST('release-omtc') + '/metainfo.json');
        localStorage.setItem('omt_default_mirror', 'cmine');
        app._writeCustomMirrors([{ id: 'cmine', base: 'https://mirror.internal.example/omt/dist' }]);
        // A custom (dist-layout) mirror serves everything under one root.
        expect(app._officialChannelBase('omtn')).toBe('https://mirror.internal.example/omt/dist');
        expect(app._downloadBinaryUrl('omtn-desktop-windows-amd64-v1.2.3.zip'))
            .toBe('https://mirror.internal.example/omt/dist/omtn-desktop-windows-amd64-v1.2.3.zip?v=omtn-desktop-windows-amd64-v1.2.3.zip');
    });
});

describe('retired-key migration and backup exclusions', () => {
    it('tail.html carries the old choice over BEFORE removing the retired key, never overwriting', () => {
        expect(tailSource).toContain("localStorage.getItem('omt_channel_preset')");
        expect(tailSource).toContain("localStorage.setItem('omt_default_mirror'");
        expect(tailSource).toContain("localStorage.removeItem('omt_channel_preset')");
        // The carry-over must run before the removal and only when the new
        // key is absent (source-order contract: fallback is write-side
        // migration, the reader fallback alone can never fire after startup).
        const carry = tailSource.indexOf("localStorage.setItem('omt_default_mirror'");
        const drop = tailSource.indexOf("localStorage.removeItem('omt_channel_preset')");
        expect(carry).toBeGreaterThan(-1);
        expect(drop).toBeGreaterThan(carry);
        expect(tailSource).toContain("!localStorage.getItem('omt_default_mirror')");
    });

    it('backup excludes the mirror keys as environment, the retired ones as cleanup', () => {
        // Which mirror is reachable is a property of this machine's network,
        // never a cross-device preference (same family as omt_omtc_source).
        expect(backupSource).toContain("omt_default_mirror: 'environment'");
        expect(backupSource).toContain("omt_custom_mirrors: 'environment'");
        // the unified pin is per-deployment trust material, like the legacy
        // omtc-only pin it supersedes
        expect(backupSource).toContain("omt_mirror_pubkey: 'environment'");
        // the +Device memory key is retired: the picker follows the global
        // mirror now
        expect(backupSource).toContain("omt_addclient_last_mirror: 'retired-key-cleanup'");
        expect(backupSource).toContain("omt_channel_preset: 'retired-key-cleanup'");
    });
});

describe('mirror panel + one-tap apply', () => {
    function mountPanel(app) {
        document.body.innerHTML = `<div>${app._renderMirrorPanel()}</div>`;
    }

    it('renders the radio list with the applied default checked and per-mirror rows', () => {
        const app = makeApp();
        app._shellInfo = { ...DESKTOP_SHELL };
        mountPanel(app);
        const ids = Array.from(document.querySelectorAll('[data-mirror-id]'))
            .map((r) => r.getAttribute('data-mirror-id'));
        expect(ids).toEqual(['builtin:auto', 'builtin:github', 'builtin:gitee', 'builtin:ghproxy']);
        expect(document.querySelector('[data-mirror-id="builtin:auto"]').checked).toBe(true);
        // radio selection alone writes nothing — the write is Apply's job
        document.querySelector('[data-mirror-id="builtin:gitee"]').checked = true;
        expect(localStorage.getItem('omt_default_mirror')).toBeNull();
        expect(localStorage.getItem('omt_omtc_source')).toBeNull();
        // custom rows carry a remove button OUTSIDE the label; builtins none
        expect(document.querySelectorAll('[data-act="mirror-remove"]')).toHaveLength(0);
    });

    it('hides the add form when the shell probe bridge is absent', () => {
        const app = makeApp();
        app._shellInfo = {}; // plain browser
        mountPanel(app);
        expect(document.getElementById('settMirrorBase')).toBeNull();
        mountShellBridge(app, DESKTOP_SHELL);
        mountPanel(app);
        expect(document.getElementById('settMirrorBase')).toBeTruthy();
    });

    it('mobile capability bit: pre-4.2.35 shells (no omta_channel_validate bit) hide the add form; the bit opens it regardless of contract', () => {
        const app = makeApp();
        const mobile = { ...DESKTOP_SHELL, desktop_shell: false, mobile_shell: true };
        mountShellBridge(app, mobile);
        mountPanel(app);
        // the 4.2.3x mobile shells never shipped omta_update_channel_validate
        // and carry no bit — the custom-mirror add must not render an entry
        // point that would dead-end on invoke
        expect(document.getElementById('settMirrorBase')).toBeNull();
        app._shellInfo = { ...mobile, omta_channel_validate: true };
        mountPanel(app);
        expect(document.getElementById('settMirrorBase')).toBeTruthy();
    });

    it('mobile apply: no bit falls back to the direct write; the bit probes like desktop', async () => {
        const app = makeApp();
        const mobile = { ...DESKTOP_SHELL, desktop_shell: false, mobile_shell: true };
        const calls = mountShellBridge(app, mobile);
        await app._applyDefaultMirror('builtin:gitee');
        expect(calls.map((c) => c[0])).not.toContain('omta_update_channel_validate');
        expect(calls.map((c) => c[0])).toContain('omta_update_set_config');

        const appBit = makeApp();
        const callsBit = mountShellBridge(appBit, { ...mobile, omta_channel_validate: true }, {
            'omta_update_get_config': () => ({ allow_http: false }),
        });
        await appBit._applyDefaultMirror('builtin:gitee');
        const validate = callsBit.find(([c]) => c === 'omta_update_channel_validate');
        expect(validate).toBeTruthy();
        expect(validate[1].manifestUrl).toBe(GITEE_LATEST('release-omta') + '/omta-update.json');
    });

    it('apply happy path: probe order, patch payloads, omtc LAST, everything lands', async () => {
        const app = makeApp();
        const calls = mountShellBridge(app, DESKTOP_SHELL, {
            'omta_update_get_config': () => ({ allow_http: true, manifest_url: '' }),
            'omtn_update_check_set': () => ({ catalog_url: 'x', catalog_url_configured: true }),
        });
        app._applyOmtaUpdateConfig = vi.fn();
        app._refillOmtnFromSettings = vi.fn();
        app._refreshOmtcDerivedUi = vi.fn();
        mountPanel(app);
        document.querySelector('[data-mirror-id="builtin:gitee"]').checked = true;
        await app._applyDefaultMirror('builtin:gitee');
        expect(calls.map((c) => c[0])).toEqual([
            'omta_update_get_config',
            'omta_update_channel_validate',
            'omtn_update_channel_validate',
            'omta_update_set_config',
            'omtn_update_check_set',
        ]);
        // probe payloads: no pin (empty unified field), allow_http ECHOES the
        // shell's value
        expect(calls[1][1]).toEqual({
            manifestUrl: GITEE_LATEST('release-omta') + '/omta-update.json',
            pubkeyB64: null,
            allowHttp: true,
        });
        expect(calls[2][1]).toEqual({
            catalogUrl: GITEE_LATEST('release-omtn') + '/metainfo.json',
            pubkeyB64: null,
        });
        // omta write: explicit manifest, the pin converges to the empty field
        // ('' = unpin, so every Apply is idempotent), http flag echoed
        expect(calls[3][1]).toEqual({
            config: {
                update_enabled: true,
                manifest_url: GITEE_LATEST('release-omta') + '/omta-update.json',
                allow_http: true,
                pinned_pubkey_b64: '',
            },
        });
        // omtn write: the same convergence ('' = unpin to the builtin key)
        expect(calls[4][1]).toEqual({
            catalogUrl: GITEE_LATEST('release-omtn') + '/metainfo.json',
            pubkeyB64: '',
        });
        expect(localStorage.getItem('omt_default_mirror')).toBe('builtin:gitee');
        expect(localStorage.getItem('omt_omtc_source')).toBe(GITEE_LATEST('release-omtc'));
        expect(localStorage.getItem('omt_mirror_pubkey')).toBeNull();

        // a filled unified pin rides ALL channels and migrates the legacy key
        const app2 = makeApp();
        const calls2 = mountShellBridge(app2, DESKTOP_SHELL, {
            'omtn_update_check_set': () => ({ catalog_url: 'x' }),
        });
        app2._applyOmtaUpdateConfig = vi.fn();
        app2._refillOmtnFromSettings = vi.fn();
        app2._refreshOmtcDerivedUi = vi.fn();
        mountPanel(app2);
        localStorage.setItem('omt_omtc_pubkey', 'LEGACYKEY');
        document.getElementById('settMirrorPubkey').value = 'NEWKEY';
        await app2._applyDefaultMirror('builtin:gitee');
        expect(calls2.find(([c]) => c === 'omta_update_channel_validate')[1].pubkeyB64).toBe('NEWKEY');
        expect(calls2.find(([c]) => c === 'omta_update_set_config')[1].config.pinned_pubkey_b64).toBe('NEWKEY');
        expect(calls2.find(([c]) => c === 'omtn_update_check_set')[1].pubkeyB64).toBe('NEWKEY');
        expect(localStorage.getItem('omt_mirror_pubkey')).toBe('NEWKEY');
        expect(localStorage.getItem('omt_omtc_pubkey')).toBeNull();
    });

    it('a failing probe writes NOTHING (side-effect-free probes)', async () => {
        const app = makeApp();
        const calls = mountShellBridge(app, DESKTOP_SHELL, {
            'omta_update_channel_validate': () => { throw new Error('unreachable host'); },
        });
        await app._applyDefaultMirror('builtin:gitee');
        expect(calls.map((c) => c[0])).toEqual([
            'omta_update_get_config', 'omta_update_channel_validate',
        ]);
        expect(localStorage.getItem('omt_default_mirror')).toBeNull();
        expect(localStorage.getItem('omt_omtc_source')).toBeNull();
    });

    it('a declined omta gate aborts the rest; a declined omtn gate still keeps omtc unwritten', async () => {
        const app = makeApp();
        const calls = mountShellBridge(app, DESKTOP_SHELL, {
            'omta_update_set_config': () => Promise.reject(new Error('declined')),
        });
        mountPanel(app);
        // a real pending selection (the radio the user tapped), not a bare
        // string — the post-decline radio state is part of the contract
        document.querySelector('[data-mirror-id="builtin:gitee"]').checked = true;
        await app._applyDefaultMirror('builtin:gitee');
        expect(calls.map((c) => c[0])).toEqual([
            'omta_update_get_config', 'omta_update_channel_validate',
            'omtn_update_channel_validate', 'omta_update_set_config',
        ]);
        expect(localStorage.getItem('omt_default_mirror')).toBeNull();
        expect(localStorage.getItem('omt_omtc_source')).toBeNull();
        // the PENDING selection survives a decline (retry needs it);
        // nothing silently snaps back to the applied default
        expect(document.querySelector('[data-mirror-id]:checked')
            .getAttribute('data-mirror-id')).toBe('builtin:gitee');

        // omtn gate declined: omta already switched (stays), omtc never moves
        const calls2 = mountShellBridge(app, DESKTOP_SHELL, {
            'omtn_update_check_set': () => Promise.reject(new Error('declined')),
        });
        await app._applyDefaultMirror('builtin:gitee');
        expect(calls2.map((c) => c[0])).toContain('omta_update_set_config');
        expect(localStorage.getItem('omt_omtc_source')).toBeNull();
        expect(localStorage.getItem('omt_default_mirror')).toBeNull();
    });

    it('an old desktop shell (contract<6) has no probes: direct writes at the Save trust level', async () => {
        const app = makeApp();
        const oldShell = { ...DESKTOP_SHELL, contract_version: 5 };
        const calls = mountShellBridge(app, oldShell);
        await app._applyDefaultMirror('builtin:gitee');
        // no channel_validate anywhere; get_config still runs (the
        // allow_http echo is not probe-gated)
        expect(calls.map((c) => c[0])).toEqual([
            'omta_update_get_config', 'omta_update_set_config', 'omtn_update_check_set',
        ]);
        expect(calls[1][1].config.manifest_url).toBe(GITEE_LATEST('release-omta') + '/omta-update.json');
        expect(localStorage.getItem('omt_default_mirror')).toBe('builtin:gitee');
    });

    it('allow_http fallback: a get_config failure falls back to false (no checkbox anymore)', async () => {
        const app = makeApp();
        const calls = mountShellBridge(app, DESKTOP_SHELL, {
            'omta_update_get_config': () => { throw new Error('storage glitch'); },
        });
        document.body.innerHTML = `
            <div><input type="radio" data-mirror-id="builtin:ghproxy" checked></div>`;
        await app._applyDefaultMirror('builtin:ghproxy');
        // no checkbox to echo — the fallback is plain false and the https
        // mirror does not force the flag on
        expect(calls.find(([c]) => c === 'omta_update_channel_validate')[1].allowHttp).toBe(false);
        expect(calls.find(([c]) => c === 'omta_update_set_config')[1].config.allow_http).toBe(false);
    });

    it('an http (loopback) mirror forces allow_http on — the flag is that mirror\'s own policy', async () => {
        const app = makeApp();
        app._writeCustomMirrors([{ id: 'clocal', base: 'http://127.0.0.1:8080/dist' }]);
        const calls = mountShellBridge(app, DESKTOP_SHELL, {
            'omta_update_get_config': () => ({ allow_http: false }),
        });
        await app._applyDefaultMirror('clocal');
        expect(calls.find(([c]) => c === 'omta_update_channel_validate')[1].allowHttp).toBe(true);
        expect(calls.find(([c]) => c === 'omta_update_set_config')[1].config.allow_http).toBe(true);
        // https mirrors keep echoing the stored value instead
        const calls2 = mountShellBridge(app, DESKTOP_SHELL, {
            'omta_update_get_config': () => ({ allow_http: false }),
        });
        await app._applyDefaultMirror('builtin:gitee');
        expect(calls2.find(([c]) => c === 'omta_update_set_config')[1].config.allow_http).toBe(false);
    });

    it('mobile shell: the omtn step is skipped entirely; browser: only local keys move', async () => {
        const app = makeApp();
        const calls = mountShellBridge(app, { ...DESKTOP_SHELL, mobile_shell: true });
        await app._applyDefaultMirror('builtin:gitee');
        expect(calls.find((c) => c[0].startsWith('omtn_'))).toBeUndefined();
        expect(localStorage.getItem('omt_omtc_source')).toBe(GITEE_LATEST('release-omtc'));

        const browser = makeApp();
        browser._shellInfo = {};
        const localCalls = [];
        browser._applyDefaultMirror('builtin:ghproxy');
        await Promise.resolve();
        // no bridge at all: no shell writes, only the local declaration
        expect(localCalls).toEqual([]);
        expect(browser._readDefaultMirrorId()).toBe('builtin:ghproxy');
        expect(browser._readOmtcSource()).toBe('https://gh-proxy.com/' + GH_LATEST('release-omtc'));
    });

    it('drift hint appears when the stored omtc source diverges from the default mirror', () => {
        const app = makeApp();
        app._shellInfo = DESKTOP_SHELL;
        localStorage.setItem('omt_default_mirror', 'builtin:gitee');
        localStorage.setItem('omt_omtc_source', 'https://hand.entered.example/dist');
        mountPanel(app);
        app._syncMirrorPanel();
        const drift = document.querySelector('[data-mirror-drift]');
        expect(drift.style.display).toBe('block');
        expect(drift.textContent).toContain('hand.entered.example');
    });
});

describe('custom mirror add/remove', () => {
    function mountAddForm(app) {
        document.body.innerHTML = `<div>${app._renderMirrorPanel()}</div>`;
    }

    it('rejects invalid URLs, duplicates and over-limit, stores verified ones', async () => {
        const app = makeApp();
        app._shellInfo = DESKTOP_SHELL;
        const calls = mountShellBridge(app, DESKTOP_SHELL, {
            'omta_update_channel_validate': () => ({ latest_version: '9.9.9' }),
        });
        mountAddForm(app);
        const status = () => document.getElementById('settMirrorAddMsg');

        document.getElementById('settMirrorBase').value = 'notaurl';
        await app._addCustomMirror();
        expect(status().classList.contains('error')).toBe(true);
        expect(app._readCustomMirrors()).toEqual([]);

        document.getElementById('settMirrorBase').value = 'http://mirror.example/d';
        await app._addCustomMirror();
        expect(app._readCustomMirrors()).toEqual([]);

        document.getElementById('settMirrorBase').value = 'https://github.com/oh-my-term/release-omtc/releases/latest/download';
        await app._addCustomMirror();
        expect(status().textContent).toContain('settings_mirror_add_dup');
        expect(app._readCustomMirrors()).toEqual([]);

        document.getElementById('settMirrorBase').value = 'https://mirror.example/omt/dist/';
        document.getElementById('settMirrorLabel').value = 'office';
        await app._addCustomMirror();
        expect(app._readCustomMirrors()).toEqual([
            { id: app._readCustomMirrors()[0].id, label: 'office', base: 'https://mirror.example/omt/dist' },
        ]);
        // the probe saw the manifest URL under the NORMALIZED base (the
        // omtn catalog probe fires after it — same bridge, different payload)
        expect(calls.find(([c]) => c === 'omta_update_channel_validate')[1].manifestUrl)
            .toBe('https://mirror.example/omt/dist/omta-update.json');
        // the fresh row is rendered selected, ready for Apply — and shows the
        // pending-apply reminder until Apply is clicked.
        expect(document.querySelector('[data-mirror-id]:checked')
            .getAttribute('data-mirror-id')).toBe(app._readCustomMirrors()[0].id);
        const pending = document.querySelector('[data-mirror-pending]');
        expect(pending.style.display).toBe('block');
        expect(pending.textContent).toContain('settings_mirror_pending_apply');
        expect(document.getElementById('settingsMirrorBlock').textContent)
            .toContain('settings_mirror_active_badge');

        // limit: 8 customs max
        app._writeCustomMirrors(
            Array.from({ length: 8 }, (_, i) => ({ id: 'cx' + i, base: 'https://m' + i + '.example' })));
        document.getElementById('settMirrorBase').value = 'https://another.example';
        await app._addCustomMirror();
        expect(status().textContent).toContain('settings_mirror_add_limit');
        expect(app._readCustomMirrors()).toHaveLength(8);
    });

    it('an unverified mirror never enters the list', async () => {
        const app = makeApp();
        app._shellInfo = DESKTOP_SHELL;
        mountShellBridge(app, DESKTOP_SHELL, {
            'omta_update_channel_validate': () => { throw new Error('signature invalid'); },
        });
        mountAddForm(app);
        document.getElementById('settMirrorBase').value = 'https://evil.example/dist';
        await app._addCustomMirror();
        expect(app._readCustomMirrors()).toEqual([]);
        expect(document.getElementById('settMirrorAddMsg').textContent).toContain('signature invalid');
    });

    it('removing works, but the applied default refuses to be removed', () => {
        const app = makeApp();
        app._shellInfo = DESKTOP_SHELL;
        app._writeCustomMirrors([{ id: 'c1', base: 'https://a.example' }, { id: 'c2', base: 'https://b.example' }]);
        localStorage.setItem('omt_default_mirror', 'c1');
        document.body.innerHTML = `<div>${app._renderMirrorPanel()}</div>`;
        // the default's remove button renders disabled
        const blocked = document.querySelector('[data-act="mirror-remove"][data-arg-id="c1"]');
        expect(blocked.disabled).toBe(true);
        // even a forced call refuses and re-renders
        app._removeCustomMirror('c1');
        expect(app._readCustomMirrors()).toHaveLength(2);
        // a non-default mirror goes away cleanly
        app._removeCustomMirror('c2');
        expect(app._readCustomMirrors()).toEqual([{ id: 'c1', base: 'https://a.example' }]);
    });
});

describe('+Device mirror picker & first-run choice dialog', () => {
    it('picker options and default order: default mirror → custom:stored → github; a pick re-renders the command', () => {
        const app = makeApp();
        document.body.innerHTML = '<select id="setupMirror"></select>';
        const fill = loadMethod(dialogSource, '_fillSetupMirrorSelect() {', 'function() {');
        const base = loadMethod(dialogSource, '_selectedAddClientMirrorBase() {', 'function() {');
        app._resolveInstallMirrorUrl = loadMethod(
            dialogSource,
            "_resolveInstallMirrorUrl(baseUrl, customUrl = '', version = '') {",
            "function(baseUrl, customUrl = '', version = '') {",
        );

        // fresh: the applied default wins — the picker follows the Sources
        // & Updates mirror (the retired memory key no longer overrides it)
        localStorage.setItem('omt_default_mirror', 'builtin:gitee');
        localStorage.setItem('omt_addclient_last_mirror', 'builtin:ghproxy');
        fill.call(app);
        const select = document.getElementById('setupMirror');
        expect(Array.from(select.options).map((o) => o.value)).toEqual([
            'builtin:auto', 'builtin:github', 'builtin:gitee', 'builtin:ghproxy',
        ]);
        expect(select.value).toBe('builtin:gitee');
        expect(base.call(app)).toBe(GITEE_LATEST('release-omtc'));

        // a hand-entered source survives as custom:stored and defaults when
        // nothing else is chosen — never silently dropped
        localStorage.removeItem('omt_default_mirror');
        localStorage.removeItem('omt_addclient_last_mirror');
        localStorage.setItem('omt_omtc_source', 'https://hand.entered.example/dist');
        fill.call(app);
        expect(Array.from(select.options).map((o) => o.value)).toEqual([
            'builtin:auto', 'builtin:github', 'builtin:gitee', 'builtin:ghproxy', 'custom:stored',
        ]);
        expect(select.value).toBe('custom:stored');
        expect(base.call(app)).toBe('https://hand.entered.example/dist');

        // switching the pick inside the popup re-renders the command with
        // the same token and NEVER writes the retired memory key
        const rendered = [];
        app._setupToken = 'tok';
        app._setupOrigin = 'https://s.example';
        app._setupAuthorizedPubkey = 'pk';
        app._renderSetupCommandBlock = () => { rendered.push(base.call(app)); };
        select.value = 'builtin:ghproxy';
        select.onchange();
        expect(rendered).toEqual(['https://gh-proxy.com/' + GH_LATEST('release-omtc')]);
        expect(localStorage.getItem('omt_addclient_last_mirror')).toBeNull();

        // a stored source that matches a builtin needs NO custom:stored row
        localStorage.setItem('omt_omtc_source', GITEE_LATEST('release-omtc'));
        fill.call(app);
        expect(Array.from(select.options).map((o) => o.value)).not.toContain('custom:stored');

        // no picker in the DOM (older page): '' so the old fallbacks rule
        document.body.innerHTML = '';
        expect(base.call(app)).toBe('');
    });

    it('first run keeps all three choices visible until the selected mirror is saved', async () => {
        const app = makeApp();
        let confirm;
        const confirmation = new Promise((resolve) => { confirm = resolve; });
        const calls = mountShellBridge(app, DESKTOP_SHELL, {
            omtn_update_check_set: () => confirmation,
        });
        document.body.innerHTML = app._renderMirrorPanel();
        app._maybePromptChannelChoice();
        const modal = document.getElementById('_mirrorChoiceModal');
        expect(modal).toBeTruthy();
        const cards = modal.querySelectorAll('[data-mirror-choice]');
        expect(Array.from(cards).map((c) => c.getAttribute('data-mirror-choice')))
            .toEqual(['builtin:github', 'builtin:gitee', 'builtin:ghproxy']);
        // backdrop clicks never dismiss (an accidental dismissal would
        // leave the mirror undecided forever)
        modal.click();
        expect(document.getElementById('_mirrorChoiceModal')).toBeTruthy();
        cards[2].click();
        await vi.waitFor(() => expect(calls.some(([cmd]) => cmd === 'omtn_update_check_set')).toBe(true));
        expect(modal.isConnected).toBe(true);
        expect(Array.from(cards).every((card) => card.disabled)).toBe(true);
        expect(localStorage.getItem('omt_default_mirror')).toBeNull();
        cards[1].click();
        confirm({});
        await vi.waitFor(() => expect(modal.isConnected).toBe(false));
        expect(localStorage.getItem('omt_default_mirror')).toBe('builtin:ghproxy');
        expect(localStorage.getItem('omt_omtc_source')).toBe('https://gh-proxy.com/' + GH_LATEST('release-omtc'));
        expect(app._selectedMirrorId()).toBe('builtin:ghproxy');

        const reopened = makeApp();
        document.body.innerHTML = reopened._renderMirrorPanel();
        reopened._maybePromptChannelChoice();
        expect(document.getElementById('_mirrorChoiceModal')).toBeNull();
        expect(reopened._selectedMirrorId()).toBe('builtin:ghproxy');
    });

    it.each([
        ['omta_update_channel_validate', 'unreachable mirror', 'settings_sources_validate_failed'],
        ['omtn_update_check_set', 'declined', 'settings_mirror_declined'],
    ])('first run exposes a failed %s and retries from the dialog', async (command, message, status) => {
        const app = makeApp();
        mountShellBridge(app, DESKTOP_SHELL, {
            [command]: () => { throw new Error(message); },
        });
        app._maybePromptChannelChoice();
        const modal = document.getElementById('_mirrorChoiceModal');
        const option = modal.querySelector('[data-mirror-choice="builtin:gitee"]');
        option.click();
        await vi.waitFor(() => expect(modal.querySelector('[role="status"]')?.textContent).toContain(status));
        expect(modal.isConnected).toBe(true);
        expect(option.disabled).toBe(false);
        expect(localStorage.getItem('omt_default_mirror')).toBeNull();
        expect(localStorage.getItem('omt_omtc_source')).toBeNull();

        mountShellBridge(app, DESKTOP_SHELL);
        option.click();
        await vi.waitFor(() => expect(modal.isConnected).toBe(false));
        expect(localStorage.getItem('omt_default_mirror')).toBe('builtin:gitee');
    });

    it('keeps the previous local mirror when saving the default runs out of storage', async () => {
        localStorage.setItem('omt_default_mirror', 'builtin:github');
        localStorage.setItem('omt_omtc_source', GH_LATEST('release-omtc'));
        localStorage.setItem('omt_mirror_pubkey', 'previous-key');
        const app = makeApp();
        document.body.innerHTML = app._renderMirrorPanel();
        const setItem = Storage.prototype.setItem;
        const spy = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(function (key, value) {
            if (key === 'omt_default_mirror' && value === 'builtin:gitee') throw new Error('storage full');
            return setItem.call(this, key, value);
        });
        try {
            expect(await app._applyDefaultMirror('builtin:gitee')).toBe(false);
            expect(app._readDefaultMirrorId()).toBe('builtin:github');
            expect(app._readOmtcSource()).toBe(GH_LATEST('release-omtc'));
            expect(app._readMirrorPubkey()).toBe('previous-key');
            expect(document.querySelector('[data-mirror-status]').textContent).toContain('storage full');
        } finally {
            spy.mockRestore();
        }
    });

    it('a recorded default or a matching stored source keeps the dialog silent', () => {
        const app = makeApp();
        app._applyDefaultMirror = vi.fn();
        localStorage.setItem('omt_default_mirror', 'builtin:gitee');
        app._maybePromptChannelChoice();
        expect(document.getElementById('_mirrorChoiceModal')).toBeNull();

        localStorage.removeItem('omt_default_mirror');
        localStorage.setItem('omt_omtc_source', GITEE_LATEST('release-omtc'));
        document.body.innerHTML = app._renderMirrorPanel();
        app._maybePromptChannelChoice();
        // silently recorded, no dialog
        expect(localStorage.getItem('omt_default_mirror')).toBe('builtin:gitee');
        expect(document.getElementById('_mirrorChoiceModal')).toBeNull();
        expect(app._selectedMirrorId()).toBe('builtin:gitee');

        // a custom source is respected and never rewritten
        localStorage.removeItem('omt_default_mirror');
        localStorage.setItem('omt_omtc_source', 'https://private.example/dist');
        app._maybePromptChannelChoice();
        expect(localStorage.getItem('omt_default_mirror')).toBeNull();
        expect(document.getElementById('_mirrorChoiceModal')).toBeNull();
    });
});

describe('mirror add entry rides the radio list (4.2.36 UX)', () => {
    it('the __mirror_add__ pseudo-row renders only when the validate bridge exists; it is never the applied default', () => {
        const app = makeApp();
        const mobile = { ...DESKTOP_SHELL, desktop_shell: false, mobile_shell: true };
        app._shellInfo = mobile;
        document.body.innerHTML = '<div>' + app._renderMirrorPanel() + '</div>';
        expect(document.querySelector('[data-mirror-id="__mirror_add__"]')).toBeNull();

        app._shellInfo = { ...mobile, omta_channel_validate: true };
        mountShellBridge(app, app._shellInfo);
        document.body.innerHTML = '<div>' + app._renderMirrorPanel() + '</div>';
        const pseudo = document.querySelector('[data-mirror-id="__mirror_add__"]');
        expect(pseudo).toBeTruthy();
        // The form exists but is hidden until the pseudo-row is picked.
        // Visibility is stylesheet-driven (:has on the pseudo-row radio;
        // jsdom cannot evaluate it). The div must carry NO inline display:
        // an inline display:none outranks the :has() reveal rule in the
        // cascade, so the form could never expand — the 4.2.37–4.2.38
        // bug this pins.
        expect(document.getElementById('settMirrorBase')).toBeTruthy();
        expect(document.getElementById('settMirrorAddForm').style.display).toBe('');
        // The applied-default radio is a real mirror, never the pseudo-row.
        expect(document.querySelector('[data-mirror-id="__mirror_add__"]:checked')).toBeNull();
    });

    it('apply on the pseudo-row is refused with a fill-it-in toast and no shell writes', async () => {
        const app = makeApp();
        const mobile = { ...DESKTOP_SHELL, desktop_shell: false, mobile_shell: true, omta_channel_validate: true };
        const calls = mountShellBridge(app, mobile);
        document.body.innerHTML = '<div>' + app._renderMirrorPanel() + '</div>';
        await app._applyDefaultMirror('__mirror_add__');
        expect(calls).toEqual([]);
        expect(app.showToast).toHaveBeenCalledWith(
            expect.stringContaining('settings_mirror_add_pending'), 4000);
    });
});
