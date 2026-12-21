// Play Billing bridge layer (issue #229): the tauri_ws shim maps the native
// quota rejection marker to a dedicated close code, and the shell_bridge
// billing wrappers degrade to "no billing here" (null/false) instead of
// throwing on hosts without the commands.

import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';
import {
    billingCapable,
    fetchBillingEntitlement,
    launchBillingPurchase,
    restoreBillingPurchases,
    onBillingChanged,
    BILLING_PRODUCT_YEARLY,
    BILLING_PRODUCT_LIFETIME,
} from '../shell_bridge.js';

const tauriWsSource = readSource('js/tauri_ws.js');

async function waitFor(predicate, attempts = 20) {
    for (let i = 0; i < attempts; i++) {
        if (predicate()) return;
        await new Promise((resolve) => setTimeout(resolve, 0));
    }
    throw new Error('condition not met');
}

function loadShim(invoke) {
    const window = {
        __OMT_SHELL__: { platform: 'android' },
        __TAURI__: {
            core: { invoke },
            event: { listen: async () => () => {} },
        },
        navigator: { userAgent: 'Mozilla/5.0 (Linux; Android 15)' },
    };
    const loader = new Function(
        'window',
        'navigator',
        'WebSocket',
        'Blob',
        'DOMException',
        'TextEncoder',
        'TextDecoder',
        'Uint8Array',
        'ArrayBuffer',
        'atob',
        'btoa',
        'console',
        `${tauriWsSource}; return { factory: window.__omtNewWebSocket, TauriWebSocket: window.TauriWebSocket };`,
    );
    return loader(window, window.navigator, class NativeWS {}, class Blob {},
        globalThis.DOMException, TextEncoder, TextDecoder, Uint8Array, ArrayBuffer,
        globalThis.atob, globalThis.btoa, console);
}

describe('TauriWebSocket quota rejection mapping (issue #229)', () => {
    it('maps the omt-quota: marker to close 4400 "terminal-stream-quota"', async () => {
        const loaded = loadShim(async () => {
            throw new Error('omt-quota: terminal-stream-limit (free tier allows 1 concurrent terminal stream(s))');
        });
        const events = { error: null, close: null };
        const ws = loaded.factory('wss://omts.example.test/omt/ws/terminal/s1');
        ws.onerror = (e) => { events.error = e; };
        ws.onclose = (e) => { events.close = e; };
        await waitFor(() => events.close !== null);

        expect(events.close.code).toBe(4400);
        expect(events.close.reason).toBe('terminal-stream-quota');
        expect(events.close.wasClean).toBe(false);
        expect(events.error.message).toBe('terminal-stream-quota');
        expect(ws.readyState).toBe(3);
    });

    it('keeps the generic 1006 for ordinary connect failures (no quota marker)', async () => {
        const loaded = loadShim(async () => {
            throw new Error('ws_proxy only accepts wss:// URLs');
        });
        const closes = [];
        const ws = loaded.factory('wss://omts.example.test/omt/api/v1/ws');
        ws.onclose = (e) => closes.push(e);
        await waitFor(() => closes.length === 1);

        expect(closes[0].code).toBe(1006);
        expect(closes[0].reason).toContain('wss://');
    });
});

const PLAY_SHELL = { contract_version: 5, platform: 'android', mobile_shell: true, billing: true };
const NO_BILLING_SHELL = { contract_version: 5, platform: 'android', mobile_shell: true };
const DESKTOP_SHELL = { contract_version: 5, platform: 'windows', desktop_shell: true, billing: false };

describe('shell_bridge billing capability (disabled in v5.5.0)', () => {
    it('is always false across all shells while billing gates are disabled', () => {
        expect(billingCapable(undefined, PLAY_SHELL)).toBe(false);
        expect(billingCapable(undefined, NO_BILLING_SHELL)).toBe(false);
        expect(billingCapable(undefined, DESKTOP_SHELL)).toBe(false);
        expect(billingCapable(undefined, null)).toBe(false);
    });

    it('exposes the two sold product ids', () => {
        expect(BILLING_PRODUCT_YEARLY).toBe('omt_pro_yearly_v1');
        expect(BILLING_PRODUCT_LIFETIME).toBe('omt_pro_lifetime_v1');
    });
});

describe('billing wrappers degrade to "no billing" across all hosts (v5.5.0)', () => {
    it('fetchBillingEntitlement returns null without invoking on all shells', async () => {
        let invoked = 0;
        const win = { __TAURI__: { core: { invoke: async () => { invoked += 1; } } } };
        await expect(fetchBillingEntitlement(win, PLAY_SHELL)).resolves.toBeNull();
        await expect(fetchBillingEntitlement(win, NO_BILLING_SHELL)).resolves.toBeNull();
        await expect(fetchBillingEntitlement(win, DESKTOP_SHELL)).resolves.toBeNull();
        expect(invoked).toBe(0);
    });

    it('launchBillingPurchase and restoreBillingPurchases are disabled on all shells', async () => {
        let invoked = 0;
        const win = { __TAURI__: { core: { invoke: async () => { invoked += 1; return null; } } } };
        await expect(launchBillingPurchase(win, PLAY_SHELL, { productId: BILLING_PRODUCT_YEARLY })).resolves.toBe(false);
        await expect(restoreBillingPurchases(win, PLAY_SHELL)).resolves.toBeNull();
        expect(invoked).toBe(0);
    });

    it('onBillingChanged delivers payloads and returns an unsubscribe', async () => {
        let handler = null;
        let unsubbed = false;
        const win = { __TAURI__: { event: { listen: async (name, h) => {
            expect(name).toBe('omt-billing:changed');
            handler = h;
            return () => { unsubbed = true; };
        } } } };
        const seen = [];
        const un = await onBillingChanged(win, (payload) => seen.push(payload));
        handler({ payload: { tier: 'yearly' } });
        expect(seen).toEqual([{ tier: 'yearly' }]);
        un();
        expect(unsubbed).toBe(true);
    });

    it('onBillingChanged reports not-subscribed (false) without the Tauri event API', async () => {
        // gitea #10: false is the recognizable "did not subscribe" result —
        // a no-op unsubscribe made the caller mark a dead listener installed.
        await expect(onBillingChanged({}, () => {})).resolves.toBe(false);
    });
});
