import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const termSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');
const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');

describe('reconnect attempt cap source contract', () => {
    it('defines reconnect-only timeout and overlay grace constants', () => {
        expect(termSrc).toMatch(/_reconnectAttemptTimeoutMs\s*=\s*15000/);
        expect(termSrc).toMatch(/_reconnectOverlayGraceMs\s*=\s*2000/);
    });

    it('tracks reconnect-owned timers and attempt identity on runtime entries', () => {
        expect(termSrc).toMatch(/reconnectAttemptId/);
        expect(termSrc).toMatch(/reconnectAttemptTimeoutTimer/);
        expect(termSrc).toMatch(/reconnectOverlayDelayTimer/);
        expect(termSrc).toMatch(/suppressGenericLoadingTimeout/);
    });

    it('defines reconnect attempt helpers', () => {
        expect(termSrc).toMatch(/_startReconnectAttempt\s*\(/);
        expect(termSrc).toMatch(/_abortReconnectAttempt\s*\(/);
        expect(termSrc).toMatch(/_maybeCompleteReconnectAttempt\s*\(/);
        expect(termSrc).toMatch(/_isCurrentReconnectAttempt\s*\(/);
        expect(termSrc).toMatch(/_armReconnectAttemptTimeout\s*\(/);
        expect(termSrc).toMatch(/_showSessionLoadingForReconnectAttempt\s*\(/);
    });

    it('routes e2e completion through reconnect-attempt completion checks', () => {
        expect(e2eSrc).toMatch(/_maybeCompleteReconnectAttempt\?\.\(/);
    });

    it('routes terminal loading completion through reconnect-attempt completion checks', () => {
        expect(termSrc).toMatch(/_syncSessionLoadingVisibility[\s\S]*_maybeCompleteReconnectAttempt/);
        expect(e2eSrc).toMatch(/_maybeCompleteReconnectAttempt\?\.\(\s*sessionId,\s*entry\s*\)/);
    });
});
