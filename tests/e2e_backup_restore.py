#!/usr/bin/env python3
"""Configuration backup & restore (#222) — real-browser lane.

jsdom has no CSP, no WebAssembly sandbox and no download stack, so the
crypto/backup layer can only be trusted once a real Chromium drives the
test WebView. This lane exists because exactly that layer broke twice
before it existed: the shipped CSP denied WebAssembly.compile (Argon2id
CompileError — invisible to every jsdom test), and the codex review round-1
trust-gate findings needed live-DOM modal behavior.

Journeys covered:
  BKP-1  settings → Backup & restore renders on the deployed page
  BKP-2  plaintext export: envelope shape, seeded keys present, credentials
         absent
  BKP-3  encrypted export under the REAL CSP header (Argon2id wasm), wrong
         password fails clean, right password decrypts and restores
  BKP-4  a large configuration (300 KB) survives the encrypted roundtrip
         (chunked base64)
  BKP-5  selective restore leaves an unchecked section untouched
  BKP-6  device-pin gate: missing pin restores without a modal and the live
         known_hosts decision then matches (no first_seen ceremony); a
         conflicting pin opens the tofu modal (Reject default, keeps local),
         Accept adopts
  BKP-7  an OAuth trust record conflicting with the local one is KEPT local
         (requiresOAuthTrustConfirmation compares the stored record)
  BKP-8  a crafted file cannot write omt_identity; identity/jwt untouched

The lane never connects a session and never writes the server-synced pref
keys (session_order / group_order / device_ui), so the omts account state is
untouched; everything it plants lives in its own throwaway browser context.

Usage:
  python3 tests/e2e_backup_restore.py <family>/<env>
"""

from contextlib import ExitStack
import json
import os
from pathlib import Path
import re
import sys
import tempfile

os.environ.setdefault("NO_PROXY", "localhost,127.0.0.1,.example.com")
os.environ.setdefault("no_proxy", os.environ["NO_PROXY"])

from e2e_browser_pty import new_authed_page, ok
from e2e_script_helpers import browser_test_env
from playwright.sync_api import expect, sync_playwright

# A device id that never exists on any server: the pin gate is exercised
# through the real decision function and the real modal, no device required.
PIN_DEVICE = "e2e-backup-pin"
PIN = {
    "fingerprint": "ed25519:" + "1" * 64,
    "pubkey_raw_b64": "AAAA",
    "device_name": "backup-lane",
    "hostname": "e2e",
    "first_seen": "2026-08-01T00:00:00.000Z",
    "last_seen": "2026-08-02T00:00:00.000Z",
    "signed": True,
    "verification": "bootstrap",
    "verified_at": "2026-08-01T00:00:00.000Z",
}
PIN_ALT_FP = "ed25519:" + "2" * 64

# Only NON-synced keys (nothing here triggers a /user/prefs PUT).
SEED = {
    "theme": "light",
    "term_font_size": "17",
    "terminal_snippets": json.dumps([{"id": 1, "label": "lane", "content": "echo hi"}]),
    "terminal_kb_haptic": "0",
    "omt_agent_enabled": "1",
    "omt_known_hosts": json.dumps({PIN_DEVICE: PIN}),
}

# Chromium logs an [error] for the "omt-csp-v1" MARKER directive at the head
# of the meta policy — unknown directives are ignored per spec and the rest
# of the policy is enforced (this lane IS blocked by it when the wasm
# allowance regresses). Pre-existing cosmetic noise, not a lane failure.
CSP_MARKER_NOISE = "Unrecognized Content-Security-Policy directive 'omt-csp-v1'"

CHECKS = []

PROTECTED_STORAGE_DIGESTS = """() => Promise.all(['omt_identity', 'omt_jwt_token'].map(async key => {
    const stored = localStorage.getItem(key);
    if (stored === null) return null;
    const hash = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(stored));
    return Array.from(new Uint8Array(hash));
}))"""


def check(name, ok_, detail=""):
    CHECKS.append((name, bool(ok_)))
    print(("  ✓ " if ok_ else "  ✗ FAIL: ") + name + (f" — {detail}" if detail else ""))


def open_backup_tab(page):
    if not page.is_visible("#settingsNav"):
        page.evaluate("() => window.app.toggleSettings()")
    page.click('#settingsNav button[data-tab="backup"]')
    page.wait_for_selector("#configBackupImportFile", state="attached", timeout=10000)


def export_file(page, out_path, password=None):
    with page.expect_download(timeout=30000) as dl:
        page.click("[data-settings-config-export]")
        page.wait_for_selector("#_promptOk", timeout=10000)
        if password:
            page.fill("#_promptInput", password)
        page.click("#_promptOk")
    dl.value.save_as(out_path)
    return out_path


def import_file(page, path, password=None, expect_preview=True):
    page.set_input_files("#configBackupImportFile", path)
    if password is not None:
        page.wait_for_selector("#_promptOk", timeout=15000)
        if password:
            page.fill("#_promptInput", password)
        page.click("#_promptOk")
    if expect_preview:
        page.wait_for_selector("#configImportPreview:not([hidden])", timeout=15000)


def wait_for_backup_status(page, key):
    template = page.evaluate("(key) => app.t(key, {count: '__COUNT__'})", key)
    text = re.escape(template).replace("__COUNT__", r"\d+")
    expect(page.locator("#configBackupMsg[role=status]")).to_have_text(
        re.compile("^" + text + "$"), timeout=15000,
    )


def apply_import(page, *, confirms_pin=False):
    page.click('[data-act="config-backup-apply"]')
    if not confirms_pin:
        wait_for_backup_status(page, "settings_backup_import_done")


def main():
    env = browser_test_env()
    base = env["OMT_ENV_PUBLIC_URL"].rstrip("/")
    test_token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")
    tmp_root = os.getenv("OMT_E2E_TMP") or os.getenv("TMPDIR")
    if tmp_root:
        Path(tmp_root).mkdir(parents=True, exist_ok=True)
    print("# config backup & restore e2e")

    with ExitStack() as cleanup:
        directory = Path(cleanup.enter_context(tempfile.TemporaryDirectory(
            prefix="omt-backup-", dir=tmp_root,
        )))
        pw = cleanup.enter_context(sync_playwright())
        browser, _, page = new_authed_page(
            pw, base, env["OMT_ENV_URL_PREFIX"], os.getenv("OMT_ADMIN_PASSWORD"),
            test_token=test_token,
        )
        cleanup.callback(browser.close)
        console_errors = []
        page.on("console", lambda m: console_errors.append(m.type)
                if m.type == "error" and CSP_MARKER_NOISE not in m.text else None)
        ok("logged in, test UI loaded")

        # The account's real trust state must survive the whole lane untouched.
        protected_before = page.evaluate(PROTECTED_STORAGE_DIGESTS)

        # ---- BKP-1: the tab renders -------------------------------------
        open_backup_tab(page)
        check("BKP-1 backup tab renders",
              page.is_visible("[data-settings-config-export]"))

        # ---- BKP-2: plaintext export shape ------------------------------
        page.evaluate("(seed) => Object.entries(seed).forEach(([k, v]) => localStorage.setItem(k, v))", SEED)
        plain_path = directory / "plain.json"
        export_file(page, plain_path)
        envelope = json.loads(plain_path.read_text(encoding="utf-8"))
        exported = {k for body in envelope.get("sections", {}).values() for k in body}
        check("BKP-2 plaintext export: envelope + seeds, no credentials",
              envelope.get("kind") == "omt-config-backup" and envelope.get("version") == 1
              and bool(envelope.get("created_at")) and bool(envelope.get("app_version"))
              and set(SEED).issubset(exported)
              and not ({"omt_identity", "omt_jwt_token", "omt_agent_profiles"} & exported))

        # ---- BKP-5: selective restore -----------------------------------
        page.evaluate("""(seed) => {
            Object.keys(seed).forEach((k) => localStorage.removeItem(k));
        }""", SEED)
        import_file(page, plain_path)
        page.uncheck('#configImportPreview input[data-arg-section="softkb"]')
        apply_import(page)
        restored = page.evaluate(
            "(seed) => Object.fromEntries(Object.keys(seed).map((k) => [k, localStorage.getItem(k)]))", SEED)
        check("BKP-5 selective restore: selected sections land, unchecked untouched",
              restored["theme"] == SEED["theme"] and restored["terminal_snippets"] == SEED["terminal_snippets"]
              and restored["terminal_kb_haptic"] is None)
        decision = page.evaluate("""(deviceId) => {
            const hosts = window.app._knownHostsLoad();
            return window.app.resolveKnownHostsDecision(
                hosts[deviceId], { fingerprint: hosts[deviceId].fingerprint },
                new Date().toISOString()).action;
        }""", PIN_DEVICE)
        check("BKP-6a restored pin satisfies the live decision (no first_seen)",
              decision == "match", str(decision))

        # ---- BKP-3: encrypted roundtrip under the real CSP --------------
        page.reload(wait_until="domcontentloaded")
        page.locator("#terminalView").wait_for(state="visible", timeout=20000)
        # BKP-5 deliberately left the softkb section unrestored, so re-seed
        # the full set: the encrypted file must carry every SEED key for the
        # "restores everything" comparison below to be meaningful.
        page.evaluate("(seed) => Object.entries(seed).forEach(([k, v]) => localStorage.setItem(k, v))", SEED)
        open_backup_tab(page)
        enc_path = directory / "encrypted.json"
        export_file(page, enc_path, password="hunter2")
        enc = json.loads(enc_path.read_text(encoding="utf-8"))
        check("BKP-3a encrypted export: argon2id envelope, no plaintext",
              enc.get("encrypted") is True and enc.get("kdf") == "argon2id"
              and enc.get("salt") and enc.get("iv") and enc.get("ciphertext")
              and "echo hi" not in json.dumps(enc))
        page.evaluate("(seed) => Object.keys(seed).forEach((k) => localStorage.removeItem(k))", SEED)
        import_file(page, enc_path, password="wrong-password", expect_preview=False)
        wait_for_backup_status(page, "settings_backup_import_err_decrypt")
        check("BKP-3b wrong password fails cleanly, storage untouched",
              page.evaluate("(seed) => Object.keys(seed).every((k) => localStorage.getItem(k) === null)", SEED)
              and not page.locator("#configImportPreview").is_visible())
        import_file(page, enc_path, password="hunter2")
        apply_import(page)
        restored2 = page.evaluate(
            "(seed) => Object.fromEntries(Object.keys(seed).map((k) => [k, localStorage.getItem(k)]))", SEED)
        check("BKP-3c right password restores everything",
              all(restored2[k] == v for k, v in SEED.items() if k != "omt_known_hosts")
              and json.loads(restored2["omt_known_hosts"])[PIN_DEVICE]["fingerprint"] == PIN["fingerprint"])

        # ---- BKP-4: large config ----------------------------------------
        big = "x" * (300 * 1024)
        page.evaluate("(v) => localStorage.setItem('terminal_snippets', "
                      "JSON.stringify([{id: 1, label: 'big', content: v}]))", big)
        big_path = directory / "big.json"
        export_file(page, big_path, password="hunter2")
        big_env = json.loads(big_path.read_text(encoding="utf-8"))
        page.evaluate("() => localStorage.removeItem('terminal_snippets')")
        import_file(page, big_path, password="hunter2")
        apply_import(page)
        back = page.evaluate("() => (JSON.parse(localStorage.getItem('terminal_snippets') || '[{}]')[0].content || '')")
        check("BKP-4 large config (300 KB) encrypted roundtrip",
              big_env.get("ciphertext") and len(big_env["ciphertext"]) > 200 * 1024 and back == big,
              f"roundtrip_len={len(back)}")

        # ---- BKP-6b/c: pin conflict gate --------------------------------
        page.evaluate("""(args) => {
            const hosts = JSON.parse(localStorage.getItem('omt_known_hosts'));
            hosts[args.id].fingerprint = args.fp;
            localStorage.setItem('omt_known_hosts', JSON.stringify(hosts));
        }""", {"id": PIN_DEVICE, "fp": PIN_ALT_FP})
        import_file(page, plain_path)
        apply_import(page, confirms_pin=True)
        page.wait_for_selector('[data-dialog="tofu"]', timeout=10000)
        modal = page.text_content('[data-dialog="tofu"]')
        check("BKP-6b pin conflict asks, shows both fingerprints, Reject default",
              PIN["fingerprint"] in modal and PIN_ALT_FP in modal
              and page.eval_on_selector('[data-dialog="tofu"] [data-action="reject"]',
                                        "el => el.hasAttribute('autofocus')"))
        page.click('[data-dialog="tofu"] [data-action="reject"]')
        wait_for_backup_status(page, "settings_backup_import_done")
        kept = page.evaluate("(id) => JSON.parse(localStorage.getItem('omt_known_hosts'))[id].fingerprint", PIN_DEVICE)
        check("BKP-6c Reject keeps the local pin", kept == PIN_ALT_FP, kept)
        import_file(page, plain_path)
        apply_import(page, confirms_pin=True)
        page.wait_for_selector('[data-dialog="tofu"]', timeout=10000)
        page.click('[data-dialog="tofu"] [data-action="accept"]')
        wait_for_backup_status(page, "settings_backup_import_done")
        adopted = page.evaluate("(id) => JSON.parse(localStorage.getItem('omt_known_hosts'))[id].fingerprint", PIN_DEVICE)
        check("BKP-6d Accept adopts the imported pin", adopted == PIN["fingerprint"], adopted)

        # ---- BKP-7: OAuth trust keep-local ------------------------------
        trust_key = "omt_oauth_trust:https://omts.e2e.invalid:github"
        page.evaluate("(k) => localStorage.setItem(k, JSON.stringify({providerId: 'github', clientId: 'local-client'}))",
                      trust_key)
        trust_path = directory / "oauth.json"
        trust_path.write_text(json.dumps({
            "kind": "omt-config-backup", "version": 1,
            "sections": {"oauth": {trust_key: json.dumps(
                {"providerId": "github", "clientId": "impostor"})}},
        }), encoding="utf-8")
        open_backup_tab(page)
        import_file(page, trust_path)
        apply_import(page)
        client_id = page.evaluate("(k) => (JSON.parse(localStorage.getItem(k) || '{}').clientId)", trust_key)
        check("BKP-7 conflicting OAuth trust record keeps the local one",
              client_id == "local-client", str(client_id))

        # ---- BKP-8: crafted credential key ------------------------------
        forged_path = directory / "forged.json"
        forged_path.write_text(json.dumps({
            "kind": "omt-config-backup", "version": 1,
            "sections": {"devices": {
                "omt_identity": '{"private_key_jwk":{"d":"ATTACKER"}}',
                "omt_known_hosts": json.dumps({PIN_DEVICE: PIN}),
            }},
        }), encoding="utf-8")
        open_backup_tab(page)
        import_file(page, forged_path)
        apply_import(page)
        protected_after = page.evaluate(PROTECTED_STORAGE_DIGESTS)
        check("BKP-8 crafted file drops the credential key; identity/jwt untouched",
              protected_after == protected_before)
        check("no console errors", not console_errors, f"errors={len(console_errors)}")

    failed = [name for name, ok_ in CHECKS if not ok_]
    print(f"\n{len(CHECKS) - len(failed)}/{len(CHECKS)} checks passed")
    if failed:
        for name in failed:
            print(f"  FAILED: {name}")
        sys.exit(1)


if __name__ == "__main__":
    main()
