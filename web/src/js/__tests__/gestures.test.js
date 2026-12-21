// Unit tests for the two-finger gesture classifier. The classifier is a
// pure function — given start and current touch points, it returns
// {mode: 'pending'|'scroll'|'zoom', ...metrics}.

import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const src = readSource('js/gestures.js');

// Extract the classifier function body via regex, then rebuild it as a
// callable function for testing. gestures.js declares `function
// classifyTwoFinger(...) { ... }` at the top of the file (before the class
// method section) — that top-level declaration is only used for tests;
// at assemble time the Makefile wraps this file differently to avoid
// placing a bare function inside the class body.
const m = src.match(/function classifyTwoFinger\s*\(([^)]*)\)\s*\{([\s\S]*?)\n\}/);
if (!m) throw new Error('classifyTwoFinger not found — has the file been created?');
const classify = new Function(m[1], m[2]);

function pt(x, y) { return { x, y }; }

describe('classifyTwoFinger — two-finger gesture classifier', () => {
    it('returns pending when movement is below threshold', () => {
        const r = classify(
            [pt(100, 100), pt(200, 100)],
            [pt(102, 101), pt(201, 99)],
            16,
        );
        expect(r.mode).toBe('pending');
    });

    it('classifies parallel vertical drag as scroll', () => {
        const r = classify(
            [pt(100, 100), pt(200, 100)],
            [pt(100, 150), pt(200, 148)],
            16,
        );
        expect(r.mode).toBe('scroll');
        expect(r.scrollLines).toBeLessThan(0);
        expect(Math.abs(r.scrollLines)).toBeGreaterThanOrEqual(3);
    });

    it('classifies fingers spreading apart as zoom (zoom in)', () => {
        const r = classify(
            [pt(100, 100), pt(200, 100)],
            [pt(60, 100), pt(240, 100)],
            16,
        );
        expect(r.mode).toBe('zoom');
        expect(r.scale).toBeGreaterThan(1);
    });

    it('classifies fingers pinching together as zoom (zoom out)', () => {
        const r = classify(
            [pt(100, 100), pt(200, 100)],
            [pt(140, 100), pt(160, 100)],
            16,
        );
        expect(r.mode).toBe('zoom');
        expect(r.scale).toBeLessThan(1);
    });

    it('prefers zoom when both scroll and pinch conditions are plausible', () => {
        const r = classify(
            [pt(100, 100), pt(200, 100)],
            [pt(60, 110), pt(250, 90)],
            16,
        );
        expect(r.mode).toBe('zoom');
    });

    it('ignores horizontal-dominant parallel drag', () => {
        const r = classify(
            [pt(100, 100), pt(200, 100)],
            [pt(160, 102), pt(260, 101)],
            16,
        );
        expect(r.mode).toBe('pending');
    });

    it('small pinch with vertical motion classifies as scroll, not zoom', () => {
        // start span = 100, end span = 90 → pinchMagnitude = |90/100 - 1| = 0.10.
        // avgDy = 50, dominance check 0.10 > 50/50 = 1.0 fails → not zoom → scroll.
        const r = classify(
            [pt(100, 100), pt(200, 100)],
            [pt(105, 150), pt(195, 150)],
            16,
        );
        expect(r.mode).toBe('scroll');
        expect(r.scrollLines).toBeLessThan(0);
    });

    it('deliberate pinch with minimal vertical motion classifies as zoom', () => {
        // start span = 100, end span = 80 → pinchMagnitude = |80/100 - 1| = 0.20.
        // 0.20 > new SCALE_DEADZONE 0.06 ✓; 0.20 > avgDy/50 = 2/50 = 0.04 ✓ → zoom.
        const r = classify(
            [pt(100, 100), pt(200, 100)],
            [pt(110, 102), pt(190, 102)],
            16,
        );
        expect(r.mode).toBe('zoom');
        expect(r.scale).toBeLessThan(1);
    });

    it('pinchMagnitude in the old/new SCALE_DEADZONE gap is now scroll (boundary)', () => {
        // Wide start span (1000) so 5%-pinch motion clears MOVE_PX=8.
        // start span = 1000, end span = 950 → pinchMagnitude = 0.05.
        // Pre-fix (SCALE_DEADZONE=0.03, divisor=100): 0.05>0.03 ✓ AND 0.05>4/100=0.04 ✓ → zoom.
        // Post-fix (SCALE_DEADZONE=0.06): 0.05 < 0.06 → not zoom → scroll.
        // lineHeight=2 lifts avgDy=4 above the lines!=0 quantization that would
        // otherwise return 'pending' at the realistic lineHeight=16.
        const r = classify(
            [pt(0, 100), pt(1000, 100)],
            [pt(25, 104), pt(975, 104)],
            2,
        );
        expect(r.mode).toBe('scroll');
    });
});
