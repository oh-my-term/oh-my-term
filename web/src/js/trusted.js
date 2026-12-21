// --- Trusted Types policies (issue #16 W4-06) ----------------------------
//
// The pages ship `require-trusted-types-for 'script'`, so every DOM sink that
// turns a string into markup or executable script takes a Trusted* object.
// This module is the single place those policies are created; the policy
// names are the contract, and the same names are listed in the CSP
// (`trusted-types …` in scripts/inject-csp-meta.py and the release nginx
// templates).
//
// `omt-html` / `omt-sandbox-srcdoc` are identity policies ON PURPOSE: every
// caller escapes each dynamic value before building the markup. Sanitizing
// here instead would re-parse every fragment in a body context (losing
// <tr>/<option> fragments) and parse large lists twice. The one place that
// renders untrusted rich text (the Markdown preview) goes through DOMPurify,
// which owns its own `dompurify` policy.
//
// The worker policies accept only URLs this module issued — a blob URL it
// created with URL.createObjectURL, or the data: URL it built for the agent
// sandbox worker. Anything else throws, so an injected string cannot become
// a script URL through these policies.
//
// Older engines without window.trustedTypes get the identity behavior
// (`String(value)`), exactly what the page did before this module existed.

export const TRUSTED_TYPES_POLICY_NAMES = [
    'omt-html',
    'omt-sandbox-srcdoc',
    'omt-sandbox-worker',
    'omt-blob-worker',
    'omt-debug-eval',
    // Created by DOMPurify itself (RETURN_TRUSTED_TYPE), not by this module.
    'dompurify',
];

export function installTrustedTypes(win) {
    const scope = win || (typeof globalThis !== 'undefined' ? globalThis : null);
    if (!scope) return null;
    if (scope.__omtTrustedTypes) return scope.__omtTrustedTypes;

    const tt = scope.trustedTypes
        || (typeof globalThis !== 'undefined' ? globalThis.trustedTypes : null)
        || null;
    const create = (name, rules) => (
        tt && typeof tt.createPolicy === 'function' ? tt.createPolicy(name, rules) : null
    );

    // A duplicate name throws here on purpose: no other code may claim these
    // policy names (the CSP allow-list is the only other gate).
    const htmlPolicy = create('omt-html', { createHTML: (value) => String(value) });
    const srcdocPolicy = create('omt-sandbox-srcdoc', { createHTML: (value) => String(value) });

    const issuedWorkerUrls = new Set();
    const workerPolicy = create('omt-sandbox-worker', {
        createScriptURL: (url) => {
            if (!issuedWorkerUrls.has(String(url))) {
                throw new TypeError('omt-trusted: unissued sandbox worker URL');
            }
            return String(url);
        },
    });

    const issuedBlobUrls = new Set();
    const blobWorkerPolicy = create('omt-blob-worker', {
        createScriptURL: (url) => {
            if (!issuedBlobUrls.has(String(url))) {
                throw new TypeError('omt-trusted: unissued blob worker URL');
            }
            return String(url);
        },
    });

    // The debug console's `js <expression>` command is an explicit evaluation
    // surface. Its own policy name says so; the CSP still has no
    // 'unsafe-eval', so the evaluation itself remains blocked in release
    // builds (the console reports that).
    const debugPolicy = create('omt-debug-eval', { createScript: (code) => String(code) });

    const urlApi = scope.URL || (typeof URL !== 'undefined' ? URL : null);

    const api = {
        policies: {
            html: htmlPolicy,
            sandboxSrcdoc: srcdocPolicy,
            sandboxWorker: workerPolicy,
            blobWorker: blobWorkerPolicy,
            debugEval: debugPolicy,
        },
        html(value) {
            return htmlPolicy ? htmlPolicy.createHTML(String(value)) : String(value);
        },
        sandboxSrcdoc(value) {
            return srcdocPolicy ? srcdocPolicy.createHTML(String(value)) : String(value);
        },
        // The agent sandbox compiles its worker source from a data: URL.
        dataWorkerUrl(source) {
            const url = 'data:text/javascript;charset=utf-8,' + encodeURIComponent(String(source));
            issuedWorkerUrls.add(url);
            return workerPolicy ? workerPolicy.createScriptURL(url) : url;
        },
        // Blob workers (OPAQUE PAKE): this module creates the URL, registers
        // it, and hands back the TrustedScriptURL. Revoke with the companion
        // helper so the registry does not grow across operations.
        blobWorkerUrl(blob) {
            if (!urlApi || typeof urlApi.createObjectURL !== 'function') {
                throw new TypeError('omt-trusted: URL.createObjectURL unavailable');
            }
            const url = urlApi.createObjectURL(blob);
            issuedBlobUrls.add(url);
            return blobWorkerPolicy ? blobWorkerPolicy.createScriptURL(url) : url;
        },
        revokeBlobWorkerUrl(url) {
            if (!urlApi || typeof urlApi.revokeObjectURL !== 'function') return;
            const text = String(url);
            issuedBlobUrls.delete(text);
            urlApi.revokeObjectURL(text);
        },
        debugScript(code) {
            return debugPolicy ? debugPolicy.createScript(String(code)) : String(code);
        },
    };

    scope.__omtTrustedTypes = api;
    // Global entry points used by the class fragments and the standalone
    // pages. Test harnesses that do not load this module fall back through
    // the `(globalThis.__omtTrusted… || (v) => v)` shape at each sink.
    scope.__omtTrustedHtml = api.html;
    scope.__omtTrustedSandboxSrcdoc = api.sandboxSrcdoc;
    scope.__omtTrustedDataWorkerUrl = api.dataWorkerUrl;
    scope.__omtTrustedBlobWorkerUrl = api.blobWorkerUrl;
    scope.__omtTrustedRevokeBlobWorkerUrl = api.revokeBlobWorkerUrl;
    scope.__omtTrustedDebugScript = api.debugScript;
    return api;
}
