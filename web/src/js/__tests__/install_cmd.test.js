// install_cmd.test.js — regression test for the Add-Client dialog's
// `curl | bash` command construction.
//
// Bug caught live on prod: the command used `${origin}/i/v3/sh?token=...`
// which (a) had no /omt-prod/ prefix → nginx 404 and (b) referenced a route
// that was deleted in PR 2's code-serving rip. The fix uses a prefix-aware
// origin + routes the fetch to `<base>/dist/install-v3.sh` under nginx.

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { JSDOM } from 'jsdom';

const __dirname = dirname(fileURLToPath(import.meta.url));
const bodySource = readFileSync(join(__dirname, '..', '..', 'body.html'), 'utf-8');
const dialogSource = readFileSync(join(__dirname, '..', 'dialog.js'), 'utf-8');
const i18nSource = readFileSync(join(__dirname, '..', 'i18n.js'), 'utf-8');
const DialogHarness = new Function(`return class DialogHarness { ${dialogSource} }`)();
const VALID_ED25519_KEY = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA';

// Reimplements the dialog.js:_setupGenerateToken command-building logic so
// the contract is pinned independent of the full TerminalApp bootstrap. If
// the production code drifts, this test won't catch it — but the live
// smoke (user_journey_smoke.sh + curl-against-prod) does. This test
// guarantees the SPEC of the command shape.
// Default install host is the official omtc channel repo (gitea#14 split,
// flat layout); the omtc block's local source declaration (sources
// rewrite: omt_omtc_source in localStorage) overrides the whole host.
const OFFICIAL_OMTC_CHANNEL = 'https://github.com/oh-my-term/release-omtc/releases/latest/download';
function buildSetupCmd({ serverUrl, browserOrigin, deducedPrefix, selfHost, token, publicKey = VALID_ED25519_KEY }) {
    const shellQuote = (s) => "'" + String(s).replace(/'/g, "'\\''") + "'";
    const origin = serverUrl
        || (browserOrigin + (deducedPrefix || ''));
    const installShHost = selfHost || OFFICIAL_OMTC_CHANNEL;
    const installShUrl = installShHost + '/install-v3.sh?nocache=' + Date.now();
    return `curl -fsSL ${shellQuote(installShUrl)} | `
         + `OMT_SETUP_TOKEN=${shellQuote(token)} `
         + `OMT_SERVER_URL=${shellQuote(origin)} `
         + `OMT_RELEASE_HOST=${shellQuote(installShHost)} `
         + `OMT_AUTHORIZED_PUBKEY=${shellQuote(publicKey)} bash`;
}

describe('Add-Client install command (dialog.js:_setupGenerateToken)', () => {
    it('default (no self-host) → the official omtc channel repo, device still registers to the deployment', () => {
        const cmd = buildSetupCmd({
            browserOrigin: 'https://example.com', deducedPrefix: '',
            selfHost: '', token: 'TOK',
        });
        expect(cmd).toMatch(new RegExp("curl -fsSL '" + OFFICIAL_OMTC_CHANNEL.replace(/\./g, '\\.') + "\\/install-v3\\.sh\\?nocache=\\d+'"));
        // The installer downloads from GitHub but the device registers back
        // to the deployment the dialog was opened on.
        expect(cmd).toContain("OMT_SERVER_URL='https://example.com'");
        expect(cmd).toContain("OMT_RELEASE_HOST='" + OFFICIAL_OMTC_CHANNEL + "'");
        expect(cmd).toContain(`OMT_AUTHORIZED_PUBKEY='${VALID_ED25519_KEY}'`);
        // Must NOT reference the deleted /i/v3/sh route.
        expect(cmd).not.toContain('/i/v3/sh');
    });

    it('browser under /omt-prod/ → server URL carries the prefix, install host stays official', () => {
        const cmd = buildSetupCmd({
            browserOrigin: 'https://example.com', deducedPrefix: '/omt-prod',
            selfHost: '', token: 'TOK',
        });
        expect(cmd).toContain("OMT_SERVER_URL='https://example.com/omt-prod'");
        expect(cmd).toContain("OMT_RELEASE_HOST='" + OFFICIAL_OMTC_CHANNEL + "'");
        expect(cmd).not.toContain('/i/v3/sh');
    });

    it('Tauri mode with explicit serverUrl (already prefix-bearing)', () => {
        const cmd = buildSetupCmd({
            serverUrl: 'https://host/omt-prod',
            browserOrigin: 'tauri://localhost', deducedPrefix: '/ignored',
            selfHost: '', token: 'T',
        });
        expect(cmd).toMatch(new RegExp("curl -fsSL '" + OFFICIAL_OMTC_CHANNEL.replace(/\./g, '\\.') + "\\/install-v3\\.sh\\?nocache=\\d+'"));
        expect(cmd).toContain("OMT_SERVER_URL='https://host/omt-prod'");
        expect(cmd).not.toContain('tauri://');
    });

    it('self-host override routes install fetch to mirror, server stays server', () => {
        const cmd = buildSetupCmd({
            browserOrigin: 'https://example.com', deducedPrefix: '/omt-prod',
            selfHost: 'https://mirror.example.com/omt', token: 'T',
        });
        expect(cmd).toMatch(/curl -fsSL 'https:\/\/mirror\.example\.com\/omt\/install-v3\.sh\?nocache=\d+'/);
        // OMT_SERVER_URL still points at the actual server, not the mirror.
        expect(cmd).toContain("OMT_SERVER_URL='https://example.com/omt-prod'");
        // RELEASE_HOST is the mirror (where omtc binary is fetched from).
        expect(cmd).toContain("OMT_RELEASE_HOST='https://mirror.example.com/omt'");
    });

    it('token is embedded verbatim (no double-encoding)', () => {
        const cmd = buildSetupCmd({
            browserOrigin: 'https://x.y', deducedPrefix: '',
            selfHost: '', token: 'abc123def456',
        });
        expect(cmd).toContain("OMT_SETUP_TOKEN='abc123def456'");
    });

    it('embeds the complete browser public key line in the install command', () => {
        const keyWithComment = VALID_ED25519_KEY + " mobile browser's key";
        const cmd = buildSetupCmd({
            browserOrigin: 'https://x.y', deducedPrefix: '',
            selfHost: '', token: 'tok', publicKey: keyWithComment,
        });
        expect(cmd).toContain(
            "OMT_AUTHORIZED_PUBKEY='ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA mobile browser'\\''s key'"
        );
    });

    it('Add Device modal: installation method first, OS tabs only inside copy-paste', () => {
        // Level 1: copy-paste by default; SSH is available on v2-capable shells.
        expect(bodySource).toMatch(/id="setupMethodTabs"[^>]*style="display:none"/);
        expect(bodySource).toContain('data-arg-method="ssh"');
        expect(bodySource).toMatch(/class="setup-tab active"[^>]*data-setup-method="copy"[^>]*aria-selected="true"/);
        // Level 2 (copy-paste only): the OS sub-choice and both commands.
        expect(bodySource).toContain('id="setupPaneCopy"');
        expect(bodySource).toContain('data-setup-tab="unix"');
        expect(bodySource).toContain('data-setup-tab="windows"');
        expect(bodySource).toContain('id="setupLinuxCmd"');
        expect(bodySource).toContain('id="setupWindowsCmd"');
        expect(bodySource).toMatch(/id="setupPaneUnix"[^>]*display:block/);
        expect(bodySource).toMatch(/id="setupPaneWindows"[^>]*display:none/);
        // The SSH pane carries NO OS/arch input — the target is detected
        // on connect (wizard v2).
        expect(bodySource).not.toContain('id="sshPlatform"');
    });

    it('Windows tab leads with an antivirus notice (daemon + reverse connection look trojan-like)', () => {
        expect(bodySource).toContain('setup-av-notice');
        expect(bodySource).toContain('data-i18n="add_device_av_warning"');
        // Notice sits inside the Windows pane, before the command element.
        expect(bodySource).toMatch(
            /id="setupPaneWindows"[\s\S]*?add_device_av_warning[\s\S]*?id="setupWindowsCmd"/
        );
        // Both languages shipped in the dictionary.
        expect(i18nSource).toMatch(/add_device_av_warning:\s*{\s*en:/);
        expect(i18nSource).toMatch(/add_device_av_warning:[\s\S]*?zh:/);
    });

    it('dialog.js populates a short Windows PowerShell command that runs install-v3.ps1', () => {
        const cmd = new DialogHarness()._buildWindowsSetupCommand(
            "tok'en",
            'https://server.example/omt',
            'https://release.example/omt/dist',
            VALID_ED25519_KEY + " mobile browser's key"
        );
        expect(cmd).toContain("$env:OMT_SETUP_TOKEN='tok''en'");
        expect(cmd).toContain("$env:OMT_SERVER_URL='https://server.example/omt'");
        expect(cmd).toContain("$env:OMT_RELEASE_HOST='https://release.example/omt/dist'");
        expect(cmd).toContain("$env:OMT_AUTHORIZED_PUBKEY='ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA mobile browser''s key'");
        expect(cmd).toMatch(/install-v3\.ps1\?nocache=\d+'/);
        expect(cmd).toContain('Invoke-WebRequest');
        expect(cmd).toContain('-UseBasicParsing');
        // Bootstrap download retries 3x before the inner script takes over.
        // Plain `for` statement: `break` inside a ForEach-Object script block
        // would exit the whole pipeline and skip the install (codex review
        // reproduced this live). -ErrorAction Stop makes HTTP errors catchable;
        // the last failure falls through to the Test-Path guard so its error
        // message actually prints (a rethrow would bypass it).
        expect(cmd).toContain('for($i=1;$i -le 3;$i++){try{Invoke-WebRequest');
        expect(cmd).toContain('-ErrorAction Stop;break}');
        expect(cmd).toContain('catch{if($i -lt 3){Start-Sleep 2}}}');
        expect(cmd).toContain('if(Test-Path $p){powershell');
        expect(cmd).toContain('quarantined by security software');
        expect(cmd).not.toMatch(/1\.\.3\|%/);
        expect(cmd).not.toContain('{throw}');
        // Command runs only when the bootstrap download actually landed.
        expect(cmd).toContain('if(Test-Path $p){powershell');
        expect(cmd).toContain('-ExecutionPolicy Bypass');
        expect(cmd).toContain('-File $p');
        expect(cmd.length).toBeLessThan(800);
        expect(cmd).not.toContain('\n');
        expect(cmd).not.toContain('omtc-windows-');
        expect(cmd).not.toContain('omtc-launcher-windows-');
        expect(cmd).not.toContain('& $OmtcPath register');
        expect(cmd).not.toMatch(/^powershell\s/i);
        expect(cmd).not.toContain('-Command "& {');
    });

    it('outer wrapper URL must include a cache-bust query string (manifest re-sign safety)', () => {
        // Regression for the "manifest signature verification failed" incident:
        // an intermediate proxy that cached install-v3.sh / *.manifest.json
        // under the pre-3.39.10 `Cache-Control: immutable` header would keep
        // serving the dev-key-signed body for a year. nginx is now no-store
        // for those, but caches that already saw the immutable response keep
        // honoring its TTL. The query string is what bypasses already-poisoned
        // intermediate caches; if this assertion regresses, the next mass
        // re-sign (key rotation, dev->prod migration) will silently break
        // installs for users behind those caches.
        const linuxCmd = buildSetupCmd({
            browserOrigin: 'https://example.com', deducedPrefix: '',
            selfHost: '', token: 'TOK',
        });
        expect(linuxCmd).toMatch(/install-v3\.sh\?nocache=\d+/);

        const windowsCmd = new DialogHarness()._buildWindowsSetupCommand(
            'tok', 'https://x', 'https://x/dist', VALID_ED25519_KEY
        );
        expect(windowsCmd).toMatch(/install-v3\.ps1\?nocache=\d+/);
    });

    it('shows setup-token errors instead of leaving the modal visually empty', async () => {
        const dom = new JSDOM('<!doctype html><html><body>' + bodySource + '</body></html>', {
            url: 'https://example.com',
        });
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;

        const App = new Function(`
            return class App {
                constructor() {
                    this.api = async () => { throw new Error('setup-token denied'); };
                    this._serverUrl = '';
                    this._readOmtcSource = () => '';
                    this._readOmtcPubkey = () => '';
                    this._deducedPrefix = () => '';
                    this.t = (key, vars = {}) => key === 'add_device_setup_failed'
                        ? 'Failed: ' + (vars.message || '')
                        : key;
                    this.tHtml = this.t;
                    this.escHtml = (s) => String(s);
                    this.escAttr = (s) => String(s);
                }
                ${dialogSource}
            }
        `)();
        const app = new App();

        await app._setupGenerateToken('ssh-ed25519 test-key');

        const err = document.getElementById('setupError');
        expect(document.getElementById('setupLoading').style.display).toBe('none');
        expect(document.getElementById('setupCmdBox').style.display).toBe('none');
        expect(err.textContent).toBe('Failed: setup-token denied');
        expect(err.style.display).toBe('block');
    });

    it('keeps browser public keys out of setup-token requests', async () => {
        const dom = new JSDOM('<!doctype html><html><body>' + bodySource + '</body></html>', {
            url: 'https://example.com',
        });
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;

        const App = new Function(`
            return class App {
                constructor() {
                    this.postedBody = null;
                    this.api = async (_method, _path, body) => {
                        if (_method === 'POST' && _path === '/api/v1/devices/setup-token') {
                            this.postedBody = body;
                        }
                        return {
                            setup_token: 'TOK',
                            setup_id: 'setup-123',
                            expires_at: '2026-05-22T12:00:00Z',
                        };
                    };
                    this._serverUrl = '';
                    this._readOmtcSource = () => '';
                    this._readOmtcPubkey = () => '';
                    this._deducedPrefix = () => '';
                    this.t = (key) => key;
                    this.tHtml = this.t;
                    this.escHtml = (s) => String(s);
                    this.escAttr = (s) => String(s);
                }
                ${dialogSource}
            }
        `)();
        const app = new App();

        await app._setupGenerateToken(VALID_ED25519_KEY + ' phone browser');

        expect(app.postedBody).toEqual({});
        expect(document.getElementById('setupLinuxCmd').textContent).toContain(
            `OMT_AUTHORIZED_PUBKEY='${VALID_ED25519_KEY} phone browser'`
        );
        expect(document.getElementById('setupCmdBox').style.display).toBe('');
    });

    it('a declared omtc source + pin feed the rendered Add-Device commands', async () => {
        // Sources rewrite: the omtc block stores a LOCAL declaration that
        // only feeds this dialog — the full DOM flow must route BOTH the
        // install host and the release pin env into the rendered commands.
        const dom = new JSDOM('<!doctype html><html><body>' + bodySource + '</body></html>', {
            url: 'https://example.com',
        });
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;

        const App = new Function(`
            return class App {
                constructor() {
                    this.api = async () => ({
                        setup_token: 'TOK',
                        setup_id: 'setup-123',
                        expires_at: '2026-05-22T12:00:00Z',
                    });
                    this._serverUrl = '';
                    this._readOmtcSource = () => 'https://mirror.example.com/omtd';
                    this._readOmtcPubkey = () => 'QUJDRA==';
                    this._deducedPrefix = () => '';
                    this.t = (key) => key;
                    this.tHtml = this.t;
                    this.escHtml = (s) => String(s);
                    this.escAttr = (s) => String(s);
                }
                ${dialogSource}
            }
        `)();
        const app = new App();

        await app._setupGenerateToken(VALID_ED25519_KEY + ' desktop');

        const linuxCmd = document.getElementById('setupLinuxCmd').textContent;
        expect(linuxCmd).toContain("curl -fsSL 'https://mirror.example.com/omtd/install-v3.sh");
        expect(linuxCmd).toContain("OMT_RELEASE_HOST='https://mirror.example.com/omtd'");
        expect(linuxCmd).toContain("OMT_RELEASE_PUBKEY_B64='QUJDRA=='");
        // The device still registers to the deployment, not the mirror.
        expect(linuxCmd).toContain("OMT_SERVER_URL='https://example.com'");
        const windowsCmd = document.getElementById('setupWindowsCmd').textContent;
        expect(windowsCmd).toContain("$env:OMT_RELEASE_HOST='https://mirror.example.com/omtd'");
        expect(windowsCmd).toContain("$env:OMT_RELEASE_PUBKEY_B64='QUJDRA=='");
    });

    it('without a declared pin the commands carry no pubkey env (builtin key stays implicit)', async () => {
        const dom = new JSDOM('<!doctype html><html><body>' + bodySource + '</body></html>', {
            url: 'https://example.com',
        });
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;

        const App = new Function(`
            return class App {
                constructor() {
                    this.api = async () => ({
                        setup_token: 'TOK',
                        setup_id: 'setup-123',
                        expires_at: '2026-05-22T12:00:00Z',
                    });
                    this._serverUrl = '';
                    this._readOmtcSource = () => '';
                    this._readOmtcPubkey = () => '';
                    this._deducedPrefix = () => '';
                    this.t = (key) => key;
                    this.tHtml = this.t;
                    this.escHtml = (s) => String(s);
                    this.escAttr = (s) => String(s);
                }
                ${dialogSource}
            }
        `)();
        const app = new App();

        await app._setupGenerateToken(VALID_ED25519_KEY);

        const linuxCmd = document.getElementById('setupLinuxCmd').textContent;
        expect(linuxCmd).toContain("OMT_RELEASE_HOST='" + OFFICIAL_OMTC_CHANNEL + "'");
        expect(linuxCmd).not.toContain('OMT_RELEASE_PUBKEY_B64');
        expect(document.getElementById('setupWindowsCmd').textContent)
            .not.toContain('OMT_RELEASE_PUBKEY_B64');
    });

    it('does not mint a setup-token until the browser public key is available', async () => {
        const dom = new JSDOM('<!doctype html><html><body>' + bodySource + '</body></html>', {
            url: 'https://example.com',
        });
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;

        const App = new Function(`
            return class App {
                constructor() {
                    this.apiCalls = 0;
                    this.api = async () => {
                        this.apiCalls += 1;
                        return {
                            setup_token: 'TOK',
                            setup_id: 'setup-123',
                            expires_at: '2026-05-22T12:00:00Z',
                        };
                    };
                    this._serverUrl = '';
                    this._readOmtcSource = () => '';
                    this._readOmtcPubkey = () => '';
                    this._deducedPrefix = () => '';
                    this.t = (key) => key;
                    this.tHtml = this.t;
                    this.escHtml = (s) => String(s);
                    this.escAttr = (s) => String(s);
                }
                ${dialogSource}
            }
        `)();
        const app = new App();

        await app._setupGenerateToken('');

        expect(app.apiCalls).toBe(0);
        expect(document.getElementById('setupLoading').style.display).toBe('none');
        expect(document.getElementById('setupCmdBox').style.display).toBe('none');
    });
});
