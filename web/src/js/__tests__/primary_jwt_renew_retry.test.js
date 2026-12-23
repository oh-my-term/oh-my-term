import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';

// A failed renewal used to stamp the 6h throttle before the request, so the
// "next foreground resume will retry" promise never held: a resume that
// fired before the network was back blocked renewal for six hours.
const client = fragmentClass(readSource('js/app.js')).prototype;
const MINUTE = 60 * 1000;
const HOUR = 60 * MINUTE;

describe('primary JWT renewal throttle', () => {
    let app;

    beforeEach(() => {
        vi.useFakeTimers();
        vi.setSystemTime(new Date('2026-01-01T00:00:00Z'));
        app = Object.assign(Object.create(client), {
            _userId: 7,
            _jwtToken: 'old-token',
            _usesNativeJwtAuth: () => true,
            _fetch: vi.fn(),
            _persistPrimaryToken: vi.fn(),
            _syncWorkspaceAuth: vi.fn(),
            testAuth: vi.fn(),
        });
        vi.stubGlobal('sessionStorage', { getItem: () => null, setItem: vi.fn() });
    });

    afterEach(() => {
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it('retries a minute after a network failure instead of six hours later', async () => {
        app._fetch.mockRejectedValueOnce(new TypeError('Failed to fetch'));
        await app._maybeRenewPrimaryJwt();
        expect(app._fetch).toHaveBeenCalledTimes(1);

        // Coalesced resume events right after the failure stay throttled.
        vi.advanceTimersByTime(30 * 1000);
        await app._maybeRenewPrimaryJwt();
        expect(app._fetch).toHaveBeenCalledTimes(1);

        vi.advanceTimersByTime(31 * 1000);
        app._fetch.mockResolvedValueOnce({ ok: true, json: async () => ({ token: 'new-token' }) });
        await app._maybeRenewPrimaryJwt();
        expect(app._fetch).toHaveBeenCalledTimes(2);
        expect(app._jwtToken).toBe('new-token');
    });

    it('retries soon after a server error response', async () => {
        app._fetch.mockResolvedValueOnce({ ok: false, status: 503 });
        await app._maybeRenewPrimaryJwt();
        vi.advanceTimersByTime(2 * MINUTE);
        app._fetch.mockResolvedValueOnce({ ok: true, json: async () => ({}) });
        await app._maybeRenewPrimaryJwt();
        expect(app._fetch).toHaveBeenCalledTimes(2);
    });

    it('keeps the six hour throttle once the server has answered', async () => {
        app._fetch.mockResolvedValue({ ok: true, json: async () => ({}) });
        await app._maybeRenewPrimaryJwt();
        vi.advanceTimersByTime(5 * HOUR);
        await app._maybeRenewPrimaryJwt();
        expect(app._fetch).toHaveBeenCalledTimes(1);

        vi.advanceTimersByTime(HOUR + MINUTE);
        await app._maybeRenewPrimaryJwt();
        expect(app._fetch).toHaveBeenCalledTimes(2);
    });

    it('applies the same rule to cookie sessions', async () => {
        app._usesNativeJwtAuth = () => false;
        app.testAuth.mockResolvedValueOnce(false).mockResolvedValue(true);
        await app._maybeRenewPrimaryJwt();
        vi.advanceTimersByTime(2 * MINUTE);
        await app._maybeRenewPrimaryJwt();
        expect(app.testAuth).toHaveBeenCalledTimes(2);

        vi.advanceTimersByTime(5 * HOUR);
        await app._maybeRenewPrimaryJwt();
        expect(app.testAuth).toHaveBeenCalledTimes(2);
    });
});
