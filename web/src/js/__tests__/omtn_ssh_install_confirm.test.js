// issue #16 W5-01 / W5-02 — the native SSH install authorization confirm
// (crates/omtn-desktop/src/ssh_install/mod.rs::install_authorize_request).
//
// Property: everything the install will do that the PAGE chose must be in the
// confirm the user approves.
// - W5-01: `insecureServerTls` comes from the wizard plan and decides whether the
//   target skips server certificate verification during registration — before the
//   fix the insecure and the verified install produced identical prompts.
// - W5-02: `authorizedPubkey` is page-supplied and lands in the target's
//   authorized_keys. Before the fix the confirm showed a 16-hex prefix of a hash
//   of the whole line and never compared the key with this machine's identity, so
//   an injected page could have a third-party key authorized under the normal
//   wording.
// The Rust unit tests pin the behaviour; this reflection test pins the wiring.

import { describe, test, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(__dirname, '..', '..', '..', '..');

const read = (rel) => readFileSync(join(repoRoot, rel), 'utf-8');
const hooksSrc = read('crates/omtn-desktop/src/ssh_install/hooks.rs');
const sshInstallSrc = read('crates/omtn-desktop/src/ssh_install/mod.rs');
const engineSrc = read('crates/omtn-desktop/src/ssh_install/engine.rs');
const identitySrc = read('crates/omtn-desktop/src/identity.rs');
const scriptSrc = read('crates/omtn-desktop/src/ssh_install/script.rs');
const confirmModule = read('crates/omtn-confirm.rs');
const desktopSrc = read('crates/omtn-desktop/src/main.rs');

function dictionary() {
    const source = read('web/src/js/i18n.js').replace(/^export\s+/gm, '');
    const full = new Function(source + '\nreturn OMT_I18N_DICTIONARIES;')();
    return Object.assign({}, ...Object.values(full));
}

/** Source of one top-level item, from its marker to the first line that is a lone `}`. */
function itemBody(src, marker) {
    const start = src.indexOf(marker);
    expect(start, `${marker} not found`).toBeGreaterThan(-1);
    const indent = src.slice(src.lastIndexOf('\n', start) + 1, start).match(/^ */)[0];
    const end = src.indexOf('\n' + indent + '}\n', start);
    expect(end, `${marker} closing brace not found`).toBeGreaterThan(start);
    return src.slice(start, end + indent.length + 3);
}

function fieldLabels(requestSrc) {
    // `field("label", …)` / `key_field("label", …)` first arguments.
    return [...requestSrc.matchAll(/\b(?:key_)?field\(\s*"([a-z_]+)"/g)].map((m) => m[1]);
}

describe('issue #16 W5-01: SSH install confirm shows and binds insecureServerTls', () => {
    const request = itemBody(sshInstallSrc, 'fn install_authorize_request(');

    test('the hook shows exactly what the request builder returns (no second field list)', () => {
        const hook = itemBody(hooksSrc, 'async fn authorize_install(&self, ctx: &InstallContext)');
        expect(hook).toMatch(/install_authorize_request\(ctx,\s*own_key\)/);
        expect(hook).toContain('request.fields,');
        expect(hook).toContain('request.payload,');
        // The pre-fix shape: a hand-written field list inside the hook.
        expect(hook).not.toContain('field("ssh_field_target"');
    });

    test('the engine carries the plan flag into the authorization context', () => {
        expect(sshInstallSrc).toContain('.get("insecureServerTls")');
        const run = itemBody(engineSrc, 'pub async fn run_install<H: Hooks + \'static>(');
        expect(run).toContain('insecure_server_tls: spec.insecure_server_tls,');
        // The same spec flag is what switches off verification in the engine.
        expect(engineSrc).toContain('if spec.insecure_server_tls {');
    });

    test('the request binds the flag into the confirm payload and adds a TLS row', () => {
        expect(request).toContain('"insecureServerTls": ctx.insecure_server_tls');
        expect(request).toContain('key_field("ssh_field_tls_verify", "ssh_tls_verify_off")');
        expect(request).toContain('if ctx.insecure_server_tls {');
        // The warning variants are selected by the flag, not by anything else.
        expect(request).toContain('"ssh_confirm_authorize_title_insecure"');
        expect(request).toContain('"ssh_confirm_authorize_message_insecure"');
    });

    test('every label / title / message key the request names exists in en and zh', () => {
        const dict = dictionary();
        const keys = new Set([
            ...fieldLabels(request),
            ...[...request.matchAll(/"(ssh_confirm_authorize_(?:title|message)[a-z_]*)"/g)].map((m) => m[1]),
            // value keys of key_field rows (owner / TLS rows)
            ...[...request.matchAll(/key_field\("[a-z_]+",\s*"([a-z_]+)"\)/g)].map((m) => m[1]),
            ...[...request.matchAll(/"(ssh_pubkey_owner_(?:own|foreign))"/g)].map((m) => m[1]),
        ]);
        expect(keys.size).toBeGreaterThan(5);
        expect(keys.has('ssh_field_tls_verify')).toBe(true);
        expect(keys.has('ssh_field_pubkey_fp')).toBe(true);
        expect(keys.has('ssh_field_pubkey_owner')).toBe(true);
        // codex round 2: a registered NON-default key of this machine gets
        // this warning too, so the copy states what was actually compared —
        // the default identity key — in the owner row and the title.
        expect(dict.ssh_pubkey_owner_foreign.en, 'the foreign wording must warn')
            .toMatch(/does not match the default identity key/i);
        expect(dict.ssh_pubkey_owner_foreign.zh).toContain('与本机默认身份公钥不匹配');
        expect(dict.ssh_pubkey_owner_own.zh).toContain('与本机默认身份公钥一致');
        expect(dict.ssh_confirm_authorize_title_foreign_key.en).toMatch(/does not match this app's default identity/);
        expect(dict.ssh_confirm_authorize_title_foreign_key.zh).toContain('与本机默认身份公钥不匹配');
        for (const key of [
            'ssh_confirm_authorize_message_foreign_key', 'ssh_confirm_authorize_message_foreign_key_insecure',
            'ssh_confirm_authorize_message_foreign_key_plain_http', 'ssh_confirm_authorize_title_foreign_key_insecure',
            'ssh_confirm_authorize_title_foreign_key_plain_http',
        ]) {
            expect(dict[key].en, `${key}.en`).toMatch(/does not match the default identity/);
            expect(dict[key].zh, `${key}.zh`).toContain('与本机默认身份公钥不匹配');
            // No longer claims the key is (or is not) "from this app".
            expect(dict[key].en, `${key}.en`).not.toMatch(/NOT an identity key|is not from this app/);
            expect(dict[key].zh, `${key}.zh`).not.toContain('不是本应用的身份公钥');
        }
        for (const key of keys) {
            expect(dict[key], `${key} missing from i18n`).toBeTypeOf('object');
            expect(dict[key].en, `${key}.en`).toBeTypeOf('string');
            expect(dict[key].en.length, `${key}.en`).toBeGreaterThan(0);
            expect(dict[key].zh, `${key}.zh`).toBeTypeOf('string');
            expect(dict[key].zh.length, `${key}.zh`).toBeGreaterThan(0);
        }
        // The row's value is a key too (valueIsKey) — the warning copy itself.
        const row = request.match(/key_field\("ssh_field_tls_verify", "([a-z_]+)"\)/);
        expect(dict[row[1]].en, `${row[1]}.en`).toBeTypeOf('string');
        expect(dict[row[1]].zh, `${row[1]}.zh`).toBeTypeOf('string');
    });
});

describe('issue #16 W5-02: SSH install confirm shows the whole authorized key and names its origin', () => {
    const request = itemBody(sshInstallSrc, 'fn install_authorize_request(');

    test('the authorized-key row is the full page-supplied line, plus the standard fingerprint', () => {
        // The old row: sha256(whole line)[..16] + "…" — comparable with nothing.
        expect(sshInstallSrc).not.toContain('fn pubkey_fingerprint(');
        expect(request).toContain('field("ssh_field_pubkey", pubkey.to_string())');
        expect(request).toContain('field("ssh_field_pubkey_fp", fingerprint)');
        // Fingerprint of the KEY via ssh-key, not a hash of the rendered line.
        expect(request).toContain('parse_pubkey_material(pubkey)');
        expect(request).toContain('k.fingerprint(ssh_key::HashAlg::Sha256).to_string()');
        // The payload binds the exact line the user saw.
        expect(request).toContain('"authorizedPubkey": pubkey');
    });

    test('the hook decides natively whether the key is one of this machine\'s identity keys', () => {
        const hook = itemBody(hooksSrc, 'async fn authorize_install(&self, ctx: &InstallContext)');
        expect(hook).toContain('identity::is_own_identity_pubkey(&state, &line)');
        // File / config reads stay off the async worker.
        expect(hook).toContain('tokio::task::spawn_blocking');
        // A failed lookup falls back to the stricter wording, never to "own".
        expect(hook).toMatch(/\.unwrap_or\(false\)/);
    });

    test('a key that is not ours never gets the normal kind or wording', () => {
        // kind, title and message are selected by the key's owner AND how the
        // server is reached, together (codex round 2 ⑥ added plain HTTP).
        expect(request).toMatch(/match\s*\(own_key,\s*transport\)/);
        expect(request).toContain('let transport = if ctx.plain_http_server {');
        expect(request).toContain('} else if ctx.insecure_server_tls {');
        const arms = [...request.matchAll(
            /\((true|false),\s*ServerTransport::(Secure|TlsOff|PlainHttp)\)\s*=>\s*\(\s*"([a-z-]+)",\s*"([a-z_]+)",\s*"([a-z_]+)",?\s*\)/g)];
        expect(arms.map((m) => `${m[1]},${m[2]}`).sort()).toEqual([
            'false,PlainHttp', 'false,Secure', 'false,TlsOff', 'true,PlainHttp', 'true,Secure', 'true,TlsOff']);
        for (const [, own, transport, kind, title, message] of arms) {
            const foreign = own === 'false';
            expect(kind).toBe(foreign ? 'ssh-install-authorize-foreign-key' : 'ssh-install-authorize');
            expect(title.startsWith('ssh_confirm_authorize_title_foreign_key')).toBe(foreign);
            expect(message.startsWith('ssh_confirm_authorize_message_foreign_key')).toBe(foreign);
            // Each way of reaching the server has its own copy; the plain
            // wording is reserved for a verified server.
            const suffix = transport === 'Secure' ? ''
                : transport === 'TlsOff' ? '_insecure' : '_plain_http';
            const owner = foreign ? '_foreign_key' : '';
            expect(title).toBe(`ssh_confirm_authorize_title${owner}${suffix}`);
            expect(message).toBe(`ssh_confirm_authorize_message${owner}${suffix}`);
        }
        // The owner row spells out which case it is.
        expect(request).toContain('"ssh_field_pubkey_owner"');
        expect(request).toContain('"ssh_pubkey_owner_own"');
        expect(request).toContain('"ssh_pubkey_owner_foreign"');
        expect(request).toContain('"ownKey": own_key');
    });

    // issue #16 codex round 1: the first cut matched ANY local key (every
    // registered entry, every loaded slot, both ~/.ssh candidates), so with A
    // as the default a plan carrying B still got the plain confirm.
    test('"own" means the app\'s GLOBAL identity key only — the one the wizard fetched', () => {
        // The wizard asks native for the global identity …
        expect(read('web/src/js/dialog.js')).toMatch(/_getIdentityPublicKeySSH\(\{\s*global: true,?\s*\}/);
        // … and the confirm compares against exactly that key.
        const lookup = itemBody(identitySrc, 'pub(crate) fn is_own_identity_pubkey(');
        expect(lookup).toContain('state.global_identity_pubkey()');
        expect(lookup).not.toContain('store.keys');
        expect(lookup).not.toContain('auto_candidate_list()');
        expect(lookup).not.toContain('state.slots');
        expect(lookup).toMatch(/let Some\(candidate\) = parse_pubkey_material\(candidate\) else \{\s*return false;/);
        // Same resolution as `keyRef: {global: true}`: explicit default →
        // lone registered entry → auto, and a registered entry IS its confirmed
        // key — path or no path (codex round 2: a path-less "auto marker" entry
        // used to fall through to whatever its candidate file holds now, while
        // the load path refuses that file with identity_key_changed).
        const global = itemBody(identitySrc, 'fn global_identity_pubkey(&self)');
        expect(global).toContain('resolve_implicit_target(&store)?');
        expect(global).toMatch(/TargetKey::Registered\(entry\) =>/);
        expect(global).not.toMatch(/Registered\(entry\) if /);
        expect(global).toContain('TargetKey::Auto => {');
        expect(global).not.toMatch(/_ => \{/);
        expect(global).toContain('parse_pubkey_material(&entry.pubkey_ssh)');
        // Only the pure-auto arm reads files: the FIRST existing candidate
        // only, never a generated key.
        const auto = global.slice(global.indexOf('TargetKey::Auto => {'));
        expect(auto).toContain('.find(|p| p.exists())');
        expect(auto).toContain('pubkey_of_private_file(&path)');
        expect(auto).not.toContain('entry.pubkey_ssh');
        expect(global).not.toContain('find_ed25519_key(');
        // Key material only (omta appends the client name as the comment).
        const core = itemBody(identitySrc, 'pub(crate) fn is_own_pubkey(');
        expect(core).toContain('identity_registry::same_public_key(own, candidate)');
    });

    test('the foreign-key kind is registered and resolves like the other ssh kinds', () => {
        // omtn_sensitive_confirm.test.js pins the list and the resolve arm in
        // detail; here only the two spellings the request emits.
        expect(confirmModule).toContain('"ssh-install-authorize-foreign-key"');
        expect(desktopSrc).toContain('| "ssh-install-authorize-foreign-key" | "ssh-hostkey-remove" => Ok(())');
    });
});

describe('issue #16 codex round 1: a pubkey that only looks like a key never reaches the confirm', () => {
    const validator = itemBody(scriptSrc, 'pub(crate) fn validate_authorized_pubkey(');
    const run = itemBody(sshInstallSrc, 'pub async fn ssh_install_run(');

    test('plan intake validates the authorized key for real, before any connection or upload', () => {
        const read = run.indexOf('.get("authorizedPubkey")');
        const intake = run.indexOf('script::validate_authorized_pubkey(&spec.authorized_pubkey)?;');
        const spawn = run.indexOf('tokio::spawn(async move {');
        for (const at of [read, intake, spawn]) expect(at).toBeGreaterThan(-1);
        // Order: the plan field is read → refused if bogus → only then the task starts.
        expect(intake).toBeGreaterThan(read);
        expect(spawn).toBeGreaterThan(intake);
    });

    test('the validator parses an actual Ed25519 key and bans template markers', () => {
        expect(validator).toContain('ssh_key::PublicKey::from_openssh(line)');
        expect(validator).toContain('"is not a valid Ed25519 public key');
        expect(validator).toContain("line.contains(\"@@\")");
        // The template validation delegates to the same validator.
        const plan = itemBody(scriptSrc, 'fn validate_plan(');
        expect(plan).toContain('validate_authorized_pubkey(&values.authorized_pubkey)');
        expect(plan).not.toMatch(/let mut parts = values\.authorized_pubkey\.split_whitespace/);
    });

    test('free-text slots that the templates substitute may not carry a slot marker', () => {
        const plan = itemBody(scriptSrc, 'fn validate_plan(');
        expect(plan).toContain('reject_template_markers("device_name", &values.device_name)?;');
        expect(itemBody(scriptSrc, 'fn reject_template_markers(')).toContain('value.contains("@@")');
        expect(run).toContain("if spec.device_name.contains(\"@@\")");
    });
});

describe('issue #16 codex round 2 ⑥: a plain-http registration is either refused or warned about', () => {
    const run = itemBody(sshInstallSrc, 'pub async fn ssh_install_run(');
    const policy = itemBody(sshInstallSrc, 'fn plan_server_url(');
    const request = itemBody(sshInstallSrc, 'pub(crate) fn install_authorize_request(');

    test('plan intake applies the server-root URL policy instead of accepting any http:// host', () => {
        // Before: any string starting with https:// or http:// was accepted, and a
        // plain-http server got the SAME confirm as a verified one while the setup
        // token was about to be sent to it in clear text.
        expect(run).toContain('let server_url = plan_server_url(');
        expect(run).toContain('cfg!(debug_assertions),');
        expect(run).not.toContain('s.starts_with("https://") || s.starts_with("http://")');
        expect(run).toContain('spec.plain_http_server = server_url.starts_with("http://");');
        // The policy is the app's own server-root one (release: https only; debug:
        // loopback http), and a refusal carries a stable code for the page.
        expect(policy).toContain('crate::shell_config::normalize_web_base_url(raw, allow_dev_http)');
        expect(policy).toContain('"server_url_not_allowed: {e}"');
    });

    test('the confirm names plain HTTP separately from certificate verification being off', () => {
        expect(request).toContain('ServerTransport::PlainHttp');
        for (const key of [
            'ssh_confirm_authorize_title_plain_http', 'ssh_confirm_authorize_message_plain_http',
            'ssh_confirm_authorize_title_foreign_key_plain_http', 'ssh_confirm_authorize_message_foreign_key_plain_http',
            'ssh_tls_plain_http',
        ]) {
            expect(request, `${key} is used by the confirm`).toContain(`"${key}"`);
            expect(dictionary()[key]?.en, `${key}.en`).toBeTypeOf('string');
            expect(dictionary()[key]?.zh, `${key}.zh`).toBeTypeOf('string');
        }
        expect(request).toContain('"plainHttpServer": ctx.plain_http_server');
        // The page's wizard passes the server address it was given, unmodified.
        expect(read('web/src/js/dialog.js')).toContain('serverUrl: this._setupOrigin,');
    });

    // codex round 3: the debug exception used to include 10.0.2.2 — the
    // Android emulator's alias for its host, an ordinary routable address on
    // a desktop — and plain http + "skip certificate verification" produced
    // two transport rows.
    test('the debug exception is true loopback on desktop; one transport row per confirm', () => {
        const hosts = itemBody(read('crates/omtn-desktop/src/shell_config.rs'), 'fn is_allowed_dev_http_host(');
        expect(hosts).toContain('Some("localhost" | "127.0.0.1")');
        expect(hosts).not.toMatch(/Some\([^)]*"10\.0\.2\.2"/);
        // The mobile rule keeps the emulator alias.
        expect(itemBody(read('crates/omtn-android/src/shell_config.rs'), 'fn is_allowed_dev_http_host('))
            .toContain('"10.0.2.2"');

        const rows = request.slice(request.indexOf('match transport {'), request.indexOf('match transport {') + 400);
        expect(rows).toContain('ServerTransport::TlsOff => fields.push(key_field("ssh_field_tls_verify", "ssh_tls_verify_off"))');
        expect(rows).toContain('ServerTransport::PlainHttp => {');
        expect(rows).toContain('"ssh_tls_plain_http"');
        // No second, independent condition can add another row.
        expect(request).not.toMatch(/if ctx\.insecure_server_tls \{\s*fields\.push/);
        expect(request).not.toMatch(/if ctx\.plain_http_server \{\s*fields\.push/);
    });
});
