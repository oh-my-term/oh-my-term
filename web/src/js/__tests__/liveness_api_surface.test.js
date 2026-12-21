// Reflection test that locks down the StallDetector (liveness detector)
// public API surface per docs/mistakes.md "Client liveness must be
// client-driven": the detector MUST NOT accept any server-reported signal.
// If a future contributor adds a method whose name matches
// /server|connected|online|status/i, this test breaks on purpose.
//
// The security invariant (docs/mistakes.md):
//   "The detector's public API must contain NO method that accepts a
//    server-reported state (e.g. markServerConnected). Enforce with a
//    reflection test: iterate the prototype and fail on any method
//    matching /server|connected|online|status/i."
//
// This file is deliberately separate from stall_detector.test.js so the
// guardrail survives future refactors of the behavioral tests.

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const src = readFileSync(join(__dirname, '..', 'stall_detector.js'), 'utf-8');

function loadModule() {
    const fn = new Function(`${src}; return { StallDetector };`);
    return fn();
}

const FORBIDDEN = /server|connected|online|status/i;

describe('liveness detector API surface (StallDetector)', () => {
    it('exposes only the expected public methods', () => {
        const { StallDetector } = loadModule();
        const d = new StallDetector({ timeoutMs: 30000 });
        const expected = ['arm', 'bump', 'disarm', 'onStall'];
        for (const name of expected) {
            expect(typeof d[name]).toBe('function');
        }
    });

    it('prototype contains NO method matching /server|connected|online|status/i', () => {
        const { StallDetector } = loadModule();
        const d = new StallDetector({ timeoutMs: 30000 });
        const proto = Object.getPrototypeOf(d);
        const offenders = Object.getOwnPropertyNames(proto)
            .filter(n => n !== 'constructor')
            .filter(n => FORBIDDEN.test(n));
        expect(
            offenders,
            'StallDetector must not expose any server-reported state method ' +
            '(matches /server|connected|online|status/i). Offenders: ' +
            JSON.stringify(offenders)
        ).toEqual([]);
    });

    it('instance own properties contain NO forbidden accessor name', () => {
        // Guard against `this.markServerConnected = ...` assignments in the
        // constructor that would bypass a prototype-only check.
        const { StallDetector } = loadModule();
        const d = new StallDetector({ timeoutMs: 30000 });
        const offenders = Object.getOwnPropertyNames(d).filter(n => FORBIDDEN.test(n));
        expect(offenders, 'No own-property may match ' + FORBIDDEN).toEqual([]);
    });

    it('source file does NOT reference any server-reported state sink', () => {
        // Final belt-and-suspenders: scan the source for obvious offender
        // identifiers. Catches a dormant method defined outside the class
        // or a commented-out TODO that someone might later uncomment.
        const offenders = [
            'markServerConnected',
            'setServerStatus',
            'onServerConnected',
            'setOnline',
            'setStatus',
        ];
        for (const name of offenders) {
            expect(
                src.includes(name),
                `stall_detector.js must not define or reference ${name}`
            ).toBe(false);
        }
    });
});
