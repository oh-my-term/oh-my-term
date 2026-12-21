// issue #16 W4-06: behaviour of the Trusted Types policy module and the CSP
// allow-list it has to match. jsdom implements no Trusted Types, so the
// policy factory is a small mock that enforces the two contract points the
// browser enforces: a policy name can be created once, and a rejected value
// throws.
import { describe, it, expect, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { installTrustedTypes, TRUSTED_TYPES_POLICY_NAMES } from '../trusted.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(__dirname, '..', '..', '..', '..');

function fakeTrustedTypes() {
    const policies = new Map();
    const createPolicy = vi.fn((name, rules) => {
        if (policies.has(name)) throw new TypeError(`duplicate policy: ${name}`);
        const policy = {
            name,
            createHTML: (v) => ({ kind: 'TrustedHTML', value: String(v) }),
            createScript: (v) => ({ kind: 'TrustedScript', value: String(v) }),
            createScriptURL: (v) => ({ kind: 'TrustedScriptURL', value: String(v) }),
            rules,
        };
        for (const [key, fn] of Object.entries(rules || {})) {
            policy[key] = (value) => ({ kind: key, value: fn(String(value)) });
        }
        policies.set(name, policy);
        return policy;
    });
    return { trustedTypes: { createPolicy }, policies, createPolicy };
}

describe('Trusted Types policy module (issue #16 W4-06)', () => {
    it('creates exactly the allow-listed policies, once', () => {
        const fake = fakeTrustedTypes();
        const scope = { trustedTypes: fake.trustedTypes, URL };
        const api = installTrustedTypes(scope);
        expect(api).toBeTruthy();
        expect([...fake.policies.keys()].sort()).toEqual([...TRUSTED_TYPES_POLICY_NAMES]
            .filter((name) => name !== 'dompurify').sort());
        // Second install is a no-op (no duplicate-name throw).
        expect(installTrustedTypes(scope)).toBe(api);
        expect(fake.createPolicy).toHaveBeenCalledTimes(TRUSTED_TYPES_POLICY_NAMES.length - 1);
    });

    it('degrades to plain strings when the engine has no Trusted Types', () => {
        const api = installTrustedTypes({ URL });
        expect(api.html('<b>x</b>')).toBe('<b>x</b>');
        expect(api.sandboxSrcdoc('<p>x</p>')).toBe('<p>x</p>');
        expect(api.debugScript('1 + 1')).toBe('1 + 1');
        const url = api.dataWorkerUrl('self.postMessage(1)');
        expect(url).toBe('data:text/javascript;charset=utf-8,' + encodeURIComponent('self.postMessage(1)'));
    });

    it('omt-html / srcdoc are identity policies (callers escape each value)', () => {
        const fake = fakeTrustedTypes();
        const api = installTrustedTypes({ trustedTypes: fake.trustedTypes, URL });
        expect(api.html('<i>already escaped</i>').value).toBe('<i>already escaped</i>');
        expect(api.sandboxSrcdoc('<meta>').value).toBe('<meta>');
    });

    it('the sandbox worker policy refuses a URL this module did not issue', () => {
        const fake = fakeTrustedTypes();
        const api = installTrustedTypes({ trustedTypes: fake.trustedTypes, URL });
        const issued = api.dataWorkerUrl('self.postMessage(1)');
        expect(issued.kind).toBe('createScriptURL');
        expect(issued.value).toBe('data:text/javascript;charset=utf-8,'
            + encodeURIComponent('self.postMessage(1)'));
        const workerPolicy = fake.policies.get('omt-sandbox-worker');
        // The policy rule — what the browser actually runs on createScriptURL
        // — rejects anything the module did not register.
        expect(() => workerPolicy.rules.createScriptURL('data:text/javascript,alert(1)'))
            .toThrow(/unissued sandbox worker URL/);
        expect(workerPolicy.rules.createScriptURL(issued.value)).toBe(issued.value);
    });

    it('the blob worker policy refuses a blob URL this module did not issue', () => {
        const fake = fakeTrustedTypes();
        const fakeUrl = {
            createObjectURL: vi.fn(() => 'blob:https://omt.test/issued-1'),
            revokeObjectURL: vi.fn(),
        };
        const api = installTrustedTypes({ trustedTypes: fake.trustedTypes, URL: fakeUrl });
        const blobPolicy = fake.policies.get('omt-blob-worker');
        expect(() => blobPolicy.rules.createScriptURL('blob:https://evil.example/x'))
            .toThrow(/unissued blob worker URL/);
        const blob = new Blob(['self.postMessage(1)'], { type: 'text/javascript' });
        const issued = api.blobWorkerUrl(blob);
        expect(issued.value.startsWith('blob:')).toBe(true);
        expect(blobPolicy.rules.createScriptURL(issued.value)).toBe(issued.value);
        api.revokeBlobWorkerUrl(issued.value);
        expect(() => blobPolicy.rules.createScriptURL(issued.value))
            .toThrow(/unissued blob worker URL/);
    });

    it('never creates a default policy', () => {
        const fake = fakeTrustedTypes();
        installTrustedTypes({ trustedTypes: fake.trustedTypes, URL });
        expect(fake.policies.has('default')).toBe(false);
        const src = readFileSync(join(repoRoot, 'web/src/js/trusted.js'), 'utf8');
        expect(src).not.toMatch(/create\(\s*'default'/);
        expect(src).not.toMatch(/['"]default['"]\s*,/);
    });

    it('the CSP allow-list matches the policy names the module declares', () => {
        const inject = readFileSync(join(repoRoot, 'scripts/inject-csp-meta.py'), 'utf8');
        const check = readFileSync(join(repoRoot, 'scripts/check-csp-policy.py'), 'utf8');
        const listed = /trusted-types ([^"\\]+)/.exec(inject);
        expect(listed, 'inject-csp-meta.py must carry a trusted-types directive').toBeTruthy();
        expect(listed[1].trim().split(/\s+/).sort()).toEqual([...TRUSTED_TYPES_POLICY_NAMES].sort());
        // Enforcement is the last switch: it must be present once the policy
        // list is (otherwise the allow-list is decoration).
        expect(inject).toContain("require-trusted-types-for 'script'");
        // The build gate's contract names the same set.
        const contract = /'trusted-types':\s*\{([^}]*)\}/.exec(check);
        expect(contract, 'check-csp-policy.py must pin trusted-types').toBeTruthy();
        expect([...contract[1].matchAll(/'([^']+)'/g)].map((m) => m[1]).sort())
            .toEqual([...TRUSTED_TYPES_POLICY_NAMES].sort());
        expect(check).toMatch(/'require-trusted-types-for':\s*\{"'script'"\}/);
    });
});
