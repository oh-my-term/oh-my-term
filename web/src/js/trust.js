// Trust-domain UX: onboarding, TOFU prompt, trusted-devices list.
// All functions take explicit inputs and write to an explicit document so
// the module is unit-testable under jsdom without a running TerminalApp.
// Wire protocol and spec reference: §6.4 of the shell-on-server threat model.
//
// This file is class-method-fragment style: its contents are concatenated
// inside `class TerminalApp { ... }` by `make assemble`.
_hostFromOrigin(s) {
    if (typeof s !== 'string') return null;
    try { return new URL(s).host; } catch { return null; }
}

// Show the first-run onboarding dialog. Returns a Promise<boolean> that
// resolves to true when user clicks "I understand. Continue."
// Copy is verbatim from spec §6.4 — DO NOT paraphrase; users grep docs for
// the exact text they see. Any edit here MUST be accompanied by a spec edit.
showOnboardingDialog(doc, input) {
    return new Promise(resolve => {
        const codeHost = this._hostFromOrigin(input.codeOrigin) || input.codeOrigin || 'unknown';
        const serverHost = this._hostFromOrigin(input.serverOrigin) || input.serverOrigin || 'unknown';
        const codePath = input.codePath || '';
        const serverPath = input.serverPath || '';
        const esc = (s) => String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
        // Concatenate host + path so the user can distinguish two instances
        // mounted under different prefixes on the same host (spec §6.4).
        const codeDisplay   = esc(codeHost) + esc(codePath);
        const serverDisplay = esc(serverHost) + esc(serverPath);
        const modal = doc.createElement('div');
        modal.setAttribute('data-dialog', 'onboarding');
        modal.className = 'modal-overlay';
        modal.style.cssText = 'position:fixed;inset:0;background:var(--omt-overlay);z-index:10000;display:flex;align-items:center;justify-content:center';
        // i18n: en copy stays verbatim to spec \u00a76.4 (users grep docs for the
        // exact text); zh ships an equivalent translation via trust_ob_* keys.
        // Standalone harnesses (trust_onboarding.test.js) build a bare class
        // without t/tHtml \u2014 fall back through the module table, then to keys.
        const mod = globalThis.__omtI18n;
        const T = (key, vars) => {
            if (mod && typeof mod.omtModuleTHtml === 'function') return mod.omtModuleTHtml(this, key, vars);
            if (typeof this.tHtml === 'function') return this.tHtml(key, vars);
            return esc(key);
        };
        modal.innerHTML =
            (globalThis.__omtTrustedHtml || ((v) => v))('<div class="modal-content" style="background:var(--omt-surface);border:1px solid var(--omt-border);border-radius:4px;padding:24px;max-width:620px;font-family:\'Fira Code\',monospace;color:var(--omt-text);font-size:13px;line-height:1.55">' +
            '<h2 style="color:var(--omt-accent);margin:0 0 16px 0;font-size:16px">' + T('trust_ob_title') + '</h2>' +
            '<div style="margin-bottom:12px">' +
                '<div>' + T('trust_ob_code_host') + '   <b>' + codeDisplay + '</b>   ' +
                '<button data-action="change-code-host" class="modal-btn" style="padding:2px 8px;font-size:11px">' + T('trust_ob_change') + '</button></div>' +
                '<div>' + T('trust_ob_server_host') + '   <b>' + serverDisplay + '</b>   ' +
                '<button data-action="change-server-host" class="modal-btn" style="padding:2px 8px;font-size:11px">' + T('trust_ob_change') + '</button></div>' +
            '</div>' +
            '<p style="margin:12px 0 6px 0">' + T('trust_ob_what') + '</p>' +
            '<ul style="margin:0 0 12px 18px;padding:0;list-style:disc">' +
                '<li style="margin-bottom:8px">' +
                    '<b>' + T('trust_ob_code_li') + '</b> ' + T('trust_ob_code_li_body') + '<br>' +
                    '<span style="color:var(--omt-muted)">' + T('trust_ob_code_mitigation') + '</span>' +
                '</li>' +
                '<li style="margin-bottom:8px">' +
                    '<b>' + T('trust_ob_server_li') + '</b> ' + T('trust_ob_server_li_body') +
                '</li>' +
            '</ul>' +
            '<div style="display:flex;justify-content:flex-end;margin-top:16px">' +
                '<button data-action="continue" class="modal-btn primary" style="padding:6px 16px;font-size:12px;border:1px solid var(--omt-accent);color:var(--omt-accent);background:transparent;cursor:pointer;font-family:inherit">' + T('trust_ob_continue') + '</button>' +
            '</div>' +
            '</div>');
        doc.body.appendChild(modal);
        const cont = modal.querySelector('[data-action="continue"]');
        cont.onclick = () => { modal.remove(); resolve(true); };
        // Change buttons: emit custom events so the outer app can open the
        // host-picker UI. Test doesn't need to exercise those handlers.
        const win = doc.defaultView;
        const CEvt = (win && win.CustomEvent) || (typeof CustomEvent !== 'undefined' ? CustomEvent : null);
        modal.querySelector('[data-action="change-code-host"]').onclick = () => {
            if (CEvt) modal.dispatchEvent(new CEvt('trust:change-code-host', { bubbles: true }));
        };
        modal.querySelector('[data-action="change-server-host"]').onclick = () => {
            if (CEvt) modal.dispatchEvent(new CEvt('trust:change-server-host', { bubbles: true }));
        };
    });
}

// Show the TOFU fingerprint-change prompt. Returns Promise<boolean>:
// true  = user clicked "Accept and update"
// false = user clicked "Reject (safe default)" OR dismissed
//
// old_entry: { device_name, hostname, fingerprint, first_seen (ISO), signed (bool) }
//            Device name + hostname MUST come from signed_meta (spec §6.4);
//            the `signed` flag is false when P1-A data is not yet populated —
//            in that case the UI surfaces an "unverified" warning but still
//            shows the values (they are all we have).
// new_entry: { fingerprint, first_seen (ISO — should be ~now) }
//
// REJECT is default focus per spec §6.4. ACCEPT requires a deliberate click.
//
// Spec §6.8 awareness: TOFU rate limiting (browser IndexedDB, 24h window,
// 3-accepts-per-24h cap) is owned by P1-C. We expose a [data-slot="oob-code-entry"]
// element that P1-C can populate; this function itself does NOT hard-code any
// rate-limit logic.
showTofuPrompt(doc, oldEntry, newEntry) {
    return new Promise(resolve => {
        const esc = (s) => String(s == null ? '' : s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
        const datePart = (iso) => {
            if (!iso) return 'unknown';
            // Just the YYYY-MM-DD portion — users don't need ms precision.
            const s = String(iso);
            const m = s.match(/^(\d{4}-\d{2}-\d{2})/);
            return m ? m[1] : s;
        };
        const unverifiedBanner = oldEntry.signed
            ? ''
            : '<div style="padding:6px 8px;margin-bottom:10px;border:1px solid var(--omt-danger);color:var(--omt-danger);font-size:11px;border-radius:2px">\u{1F6A8} unverified \u2014 device name and hostname could not be verified against a signed source</div>';
        const modal = doc.createElement('div');
        modal.setAttribute('data-dialog', 'tofu');
        modal.className = 'modal-overlay';
        modal.style.cssText = 'position:fixed;inset:0;background:var(--omt-overlay);z-index:10000;display:flex;align-items:center;justify-content:center';
        modal.innerHTML =
            (globalThis.__omtTrustedHtml || ((v) => v))('<div class="modal-content" style="background:var(--omt-surface);border:1px solid var(--omt-danger);border-radius:4px;padding:22px;max-width:580px;font-family:\'Fira Code\',monospace;color:var(--omt-text);font-size:13px;line-height:1.5">' +
            '<h3 style="color:var(--omt-danger);margin:0 0 12px 0;font-size:15px">Device identity changed</h3>' +
            unverifiedBanner +
            '<p style="margin:0 0 10px 0">Device "<b>' + esc(oldEntry.device_name) + '</b>" ' +
            '(hostname: ' + esc(oldEntry.hostname) + ') presented<br>a NEW identity key.</p>' +
            '<pre style="margin:10px 0;padding:8px;background:var(--omt-bg);border:1px solid var(--omt-border);border-radius:2px;font-size:12px;white-space:pre-wrap">' +
                'Previous fingerprint: ' + esc(oldEntry.fingerprint) + '   first seen ' + esc(datePart(oldEntry.first_seen)) + '\n' +
                'New fingerprint:      ' + esc(newEntry.fingerprint) + '   just now' +
            '</pre>' +
            '<p style="margin:10px 0 4px 0">This happens when:</p>' +
            '<ul style="margin:0 0 10px 18px;padding:0;list-style:none">' +
                '<li>\u2713 You reinstalled omtc on this device         \u2192 accept</li>' +
                '<li>\u2713 You rotated the device key intentionally    \u2192 accept</li>' +
                '<li>\u2717 Someone is impersonating your device        \u2192 REJECT</li>' +
            '</ul>' +
            '<p style="margin:10px 0;color:var(--omt-danger)"><b>If you did not initiate this change, REJECT and investigate.</b></p>' +
            // P1-C OOB 8-digit code-entry slot. Intentionally empty — P1-C owns
            // the DOM that gets attached here and the rate-limit/challenge logic.
            // Do NOT populate or hard-code logic here (spec §6.8 owns enforcement).
            '<div data-slot="oob-code-entry"></div>' +
            '<div style="display:flex;gap:8px;justify-content:flex-end;margin-top:14px">' +
                '<button data-action="reject" autofocus class="modal-btn primary" ' +
                    'style="padding:8px 16px;border:1px solid var(--omt-danger);color:var(--omt-danger);background:transparent;cursor:pointer;font-family:inherit;font-size:12px">' +
                    'Reject (safe default)</button>' +
                '<button data-action="accept" class="modal-btn" ' +
                    'style="padding:8px 16px;border:1px solid var(--omt-border);color:var(--omt-muted);background:transparent;cursor:pointer;font-family:inherit;font-size:12px">' +
                    'Accept and update</button>' +
            '</div>' +
            '</div>');
        doc.body.appendChild(modal);
        const done = (val) => { modal.remove(); resolve(val); };
        modal.querySelector('[data-action="reject"]').onclick = () => done(false);
        modal.querySelector('[data-action="accept"]').onclick = () => done(true);
    });
}

// Pure decision function: decides what _knownHostsCheck should do.
// Separated out so unit tests can exercise the state machine without a DOM
// or mutable localStorage. Caller is responsible for persistence and for
// any rate-limit checks (spec §6.8 — browser IndexedDB owned by P1-C).
// Returns one of:
//   { action: 'first_seen', entry: <new known_hosts row> }
//   { action: 'match',      entry: <updated known_hosts row with refreshed last_seen> }
//   { action: 'changed',    oldEntry: ..., newEntry: ... }
resolveKnownHostsDecision(known, incoming, nowIso) {
    if (!known) {
        return {
            action: 'first_seen',
            entry: {
                fingerprint: incoming.fingerprint,
                device_name: incoming.device_name || null,
                hostname: incoming.hostname || null,
                first_seen: nowIso,
                last_seen: nowIso,
                signed: !!incoming.signed,
            },
        };
    }
    if (known.fingerprint === incoming.fingerprint) {
        return {
            action: 'match',
            entry: {
                ...known,
                last_seen: nowIso,
                // Refresh name/hostname from incoming ONLY if incoming is signed;
                // otherwise trust the persisted signed copy.
                device_name: incoming.signed ? (incoming.device_name || known.device_name) : known.device_name,
                hostname: incoming.signed ? (incoming.hostname || known.hostname) : known.hostname,
            },
        };
    }
    return {
        action: 'changed',
        oldEntry: {
            fingerprint: known.fingerprint,
            device_name: known.device_name,
            hostname: known.hostname,
            first_seen: known.first_seen,
            signed: !!known.signed,
        },
        newEntry: {
            fingerprint: incoming.fingerprint,
            first_seen: nowIso,
        },
    };
}

// Render the /settings/trusted-devices list. Inputs:
//   doc   — target Document
//   hosts — the localStorage['omt_known_hosts'] map: { [device_id]: row }
// Writes rows into <tbody id="trustedDevicesBody">. Click wiring (revoke)
// emits a CustomEvent("trust:revoke") from the button so this function is
// testable without a full TerminalApp; the caller handles confirm + storage.
renderTrustedDevicesList(doc, hosts) {
    const tbody = doc.getElementById('trustedDevicesBody');
    if (!tbody) return;
    // Full attribute-context escape (incl. quotes): device_id is the map key
    // of known_hosts and lands inside data-device-id="…" attributes. A
    // compromised omts controls session.device_id, so quote escaping is
    // mandatory — &<> alone lets `" onmouseover="…` break out (issue #128).
    const esc = (s) => String(s == null ? '' : s)
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;')
        .replace(/"/g, '&quot;')
        .replace(/'/g, '&#39;');
    const datePart = (iso) => {
        if (!iso) return '\u2014';
        const m = String(iso).match(/^(\d{4}-\d{2}-\d{2})/);
        return m ? m[1] : String(iso);
    };

    const ids = Object.keys(hosts || {});
    if (ids.length === 0) {
        tbody.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<tr><td colspan="7" style="padding:16px;text-align:center;color:var(--omt-subtle)">No trusted devices \u2014 first connection will appear here.</td></tr>');
        return;
    }

    // Verification-status cell. 'skipped' gets a visible warning marker so the
    // user can spot low-assurance trust at a glance; 'bootstrap' / 'rotation'
    // render as plain status labels. Missing field defaults to 'bootstrap'
    // (see migrateKnownHostsEntry — this is defensive, so the renderer stays
    // correct even if upstream migration is skipped for any reason).
    const verificationCell = (v) => {
        const vv = v || 'bootstrap';
        if (vv === 'skipped') {
            return '<span data-col="verification" style="color:var(--omt-warm)">\u26A0\uFE0F skipped</span>';
        }
        if (vv === 'rotation') {
            return '<span data-col="verification" style="color:var(--omt-muted)">rotation</span>';
        }
        return '<span data-col="verification" style="color:var(--omt-muted)">bootstrap</span>';
    };

    tbody.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(ids.map(id => {
        const r = hosts[id];
        const unverified = r.signed ? '' : ' <span style="color:var(--omt-warm);font-size:10px">(unverified)</span>';
        // "Upgrade" button: shown only for verification:'skipped' entries so the
        // user can post-hoc anchor a trust-without-verifying row back to a
        // physical-access-verified commit. Non-skipped rows get no button —
        // re-upgrading a bootstrap entry has no benefit and would only risk
        // silently rewriting verified_at on a typo.
        const upgradeBtn = r.verification === 'skipped'
            ? '<button data-action="upgrade" data-device-id="' + esc(id) + '" class="admin-btn" style="margin-right:4px">Upgrade</button>'
            : '';
        return '<tr data-device-id="' + esc(id) + '">' +
            '<td>' + esc(r.device_name || '\u2014') + unverified + '</td>' +
            '<td>' + esc(r.hostname || '\u2014') + '</td>' +
            '<td style="font-family:monospace;font-size:11px">' + esc(r.fingerprint) + '</td>' +
            '<td>' + verificationCell(r.verification) + '</td>' +
            '<td>' + esc(datePart(r.first_seen)) + '</td>' +
            '<td>' + esc(datePart(r.last_seen)) + '</td>' +
            '<td>' + upgradeBtn +
                '<button data-action="revoke" data-device-id="' + esc(id) + '" class="admin-btn danger">Revoke</button>' +
            '</td>' +
            '</tr>';
    }).join(''));

    // Wire the revoke + upgrade buttons to emit events. Caller handles
    // confirmation, storage, and (for upgrade) the bootstrap-commit ceremony.
    const win = doc.defaultView;
    const CEvt = (win && win.CustomEvent) || (typeof CustomEvent !== 'undefined' ? CustomEvent : null);
    tbody.querySelectorAll('[data-action="revoke"]').forEach(btn => {
        btn.onclick = () => {
            if (!CEvt) return;
            btn.dispatchEvent(new CEvt('trust:revoke', {
                bubbles: true,
                detail: { deviceId: btn.getAttribute('data-device-id') },
            }));
        };
    });
    tbody.querySelectorAll('[data-action="upgrade"]').forEach(btn => {
        btn.onclick = () => {
            if (!CEvt) return;
            btn.dispatchEvent(new CEvt('trust:upgrade', {
                bubbles: true,
                detail: { deviceId: btn.getAttribute('data-device-id') },
            }));
        };
    });
}

// Pure: tag a known_hosts entry as trusted without verification
// (user chose the "Trust without verifying" escape hatch at first connect).
// Non-destructive — returns a new object. verified_at is null by design: we
// do NOT stamp a timestamp here because no physical-access anchor was checked.
applySkipVerification(entry) {
    return { ...entry, verification: 'skipped', verified_at: null };
}

// Pure: tag a known_hosts entry as trust-anchored through the normal ceremony.
// Mode defaults to 'bootstrap' (first-connection SHA-256 commit). Pass
// 'rotation' for post-rotation challenge-response acceptance — we keep both in
// one function so the renderer doesn't need to care which flow produced it.
applyBootstrapVerification(entry, nowIso, mode) {
    const m = mode === 'rotation' ? 'rotation' : 'bootstrap';
    return { ...entry, verification: m, verified_at: nowIso || null };
}

// Pure: upgrade a `verification:'skipped'` entry to `'bootstrap'` after the
// user supplies a matching 16-hex bootstrap commit (or the 3.40 compatibility
// identity code). Guards:
//   - entry must exist AND currently be `verification:'skipped'` (we refuse to
//     "upgrade" an already-verified entry — it has nothing to gain from the
//     ceremony and repeating it would silently rewrite `verified_at`).
//   - both codes must parse as 26 Crockford Base32 chars after removing
//     whitespace and hyphens.
// Returns a NEW entry object on success with verification flipped to
// 'bootstrap' and `verified_at` stamped to `nowIso`; otherwise returns null
// and the caller MUST leave the stored entry untouched.
upgradeSkippedEntry(entry, enteredAnchor, expectedAnchor, nowIso) {
    if (entry == null) return null;
    if (entry.verification !== 'skipped') return null;
    const norm = (s) => {
        if (typeof s !== 'string') return null;
        const raw = s.trim();
        if (/^[0-9a-f]{16}$/i.test(raw)) return raw.toLowerCase();
        const code = raw.toUpperCase().replace(/[\s-]/g, '');
        return /^[0-9A-HJKMNP-TV-Z]{26}$/.test(code) ? code : null;
    };
    const a = norm(enteredAnchor);
    const b = norm(expectedAnchor);
    if (a === null || b === null) return null;
    if (a !== b) return null;
    return { ...entry, verification: 'bootstrap', verified_at: nowIso || null };
}

// Pure: in-place migration for legacy entries stored before the verification
// field existed. Historic entries went through a bootstrap ceremony
// (that was the only path available), so default to 'bootstrap'. We use
// first_seen as the best-effort verified_at to avoid falsely refreshing the
// timestamp on every app load. Null/undefined input returns null (caller may
// have entries keyed to absent rows).
migrateKnownHostsEntry(entry) {
    if (entry == null) return null;
    // Backfill pubkey_raw_b64:null for entries written before Task 5 (issue
    // #53). Done BEFORE the verification-field short-circuit so already-
    // migrated entries (`verification` set, but pre-Task-5) still get the
    // field — otherwise a null pin on disk would stay `undefined` in memory
    // and downgrade detection in _verifyAuthReplySignature couldn't tell
    // "never pinned" from "pinned but lost".
    const withPubkeyRaw = Object.prototype.hasOwnProperty.call(entry, 'pubkey_raw_b64')
        ? entry
        : { ...entry, pubkey_raw_b64: null };
    if (withPubkeyRaw.verification) return withPubkeyRaw;
    return {
        ...withPubkeyRaw,
        verification: 'bootstrap',
        verified_at: withPubkeyRaw.first_seen || null,
    };
}

// Pure: return a new hosts map without the given device_id.
revokeTrustedDevice(hosts, deviceId) {
    const out = {};
    for (const k of Object.keys(hosts || {})) {
        if (k !== deviceId) out[k] = hosts[k];
    }
    return out;
}
