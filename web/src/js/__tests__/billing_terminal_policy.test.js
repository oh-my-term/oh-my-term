// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { OMT_I18N_DICTIONARIES } from '../i18n.js';
import { fragmentClass, readSource } from './helpers/source.js';
import { terminal } from './helpers/terminal.js';

const settings = fragmentClass(readSource('js/settings.js')).prototype;
const appMethods = fragmentClass(readSource('js/app.js'), readSource('js/sidebar.js')).prototype;
const utils = fragmentClass(readSource('js/utils.js')).prototype;
const template = new DOMParser().parseFromString(readSource('body.html'), 'text/html');
const { CONNECTING, OPEN, CLOSED } = WebSocket;

beforeEach(() => {
    document.body.replaceChildren();
    localStorage.clear();
    vi.stubGlobal('__omt_cdp', null);
    vi.stubGlobal('__omtShellBridge', null);
    vi.stubGlobal('__omtNewWebSocket', vi.fn());
});

afterEach(() => vi.unstubAllGlobals());

function makeEntry(overrides = {}) {
    return {
        ended: false,
        quotaBlocked: false,
        ws: null,
        ...overrides,
    };
}

function makeTerminalApp({ entries = {}, currentSessionId = null } = {}) {
    const app = {
        terminals: entries,
        currentSessionId,
        _shellInfo: { mobile_shell: true, billing: true },
        _scheduleReconnect: vi.fn(),
        renderSessionList: vi.fn(),
        _emitCdpEvent: vi.fn(),
        _showOverlay: vi.fn(),
        _setOverlayCopy: vi.fn(),
        _detachSession: vi.fn(),
        _resetSessionLoading: vi.fn(),
        _finishReconnectAttempt: vi.fn(),
        _openSessionWS: vi.fn(),
        _terminalT: (key) => `T:${key}`,
        _overlayCopyState: (prefix) => ({
            title: `T:${prefix}_title`, body: `T:${prefix}_body`, advice: `T:${prefix}_advice`,
        }),
        _handleQuotaRejectedClose: terminal._handleQuotaRejectedClose,
        _todayStamp: terminal._todayStamp,
        _paywallAutoDetachActive: terminal._paywallAutoDetachActive,
        _markPaywallAutoDetachToday: terminal._markPaywallAutoDetachToday,
        _liveTerminalStreams: terminal._liveTerminalStreams,
        _detachOtherLiveStreams: terminal._detachOtherLiveStreams,
        _handlePaywallBeforeConnect: terminal._handlePaywallBeforeConnect,
        _maybeShowPaywallModal: terminal._maybeShowPaywallModal,
        _billingTierUnderQuota: terminal._billingTierUnderQuota,
        _resumeBillingBlockedSessions: terminal._resumeBillingBlockedSessions,
    };
    const billing = Object.getOwnPropertyDescriptor(terminal, '_shellBillingActive');
    Object.defineProperty(app, '_shellBillingActive', billing);
    return app;
}

describe('terminal stream quota units', () => {
    it('_shellBillingActive is always false while in-app billing gates are disabled', () => {
        const app = makeTerminalApp();
        expect(app._shellBillingActive).toBe(false);
        app._shellInfo = { mobile_shell: true };
        expect(app._shellBillingActive).toBe(false);
        app._shellInfo = { mobile_shell: false, billing: true };
        expect(app._shellBillingActive).toBe(false);
        app._shellInfo = null;
        expect(app._shellBillingActive).toBe(false);
    });

    it('counts live streams excluding the target session and ended entries', () => {
        const app = makeTerminalApp({
            entries: {
                target: makeEntry({ ws: { readyState: OPEN } }),
                live: makeEntry({ ws: { readyState: OPEN } }),
                connecting: makeEntry({ ws: { readyState: CONNECTING } }),
                closed: makeEntry({ ws: { readyState: CLOSED } }),
                ended: makeEntry({ ended: true, ws: { readyState: OPEN } }),
            },
        });
        expect(app._liveTerminalStreams('target')).toBe(2);
        expect(app._liveTerminalStreams('live')).toBe(2);
        expect(app._liveTerminalStreams(null)).toBe(3);
    });

    it('_detachOtherLiveStreams only detaches other live, non-ended sessions', () => {
        const app = makeTerminalApp({
            entries: {
                keep: makeEntry({ ws: { readyState: OPEN } }),
                live: makeEntry({ ws: { readyState: OPEN } }),
                connecting: makeEntry({ ws: { readyState: CONNECTING } }),
                closed: makeEntry({ ws: { readyState: CLOSED } }),
                ended: makeEntry({ ended: true, ws: { readyState: OPEN } }),
            },
        });
        app._detachOtherLiveStreams('keep');
        expect(app._detachSession).toHaveBeenCalledWith('live');
        expect(app._detachSession).toHaveBeenCalledWith('connecting');
        expect(app._detachSession).not.toHaveBeenCalledWith('keep');
        expect(app._detachSession).not.toHaveBeenCalledWith('closed');
        expect(app._detachSession).not.toHaveBeenCalledWith('ended');
    });

    it('only parks live and connecting sessions on auto-detach', () => {
        const victims = {
            live: makeEntry({ ws: { readyState: OPEN }, reconnectAttemptActive: true }),
            connecting: makeEntry({ ws: { readyState: CONNECTING } }),
            closed: makeEntry({ ws: { readyState: CLOSED } }),
        };
        const app = makeTerminalApp({ entries: { keep: makeEntry({ ws: { readyState: OPEN } }), ...victims } });
        app._detachOtherLiveStreams('keep');
        expect(victims.live.paywallDetached).toBe(true);
        expect(victims.connecting.paywallDetached).toBe(true);
        // A non-live session is not a victim — never parked.
        expect(victims.closed.paywallDetached).toBeUndefined();
        expect(app._finishReconnectAttempt).toHaveBeenCalledWith('live', victims.live);
        expect(app._resetSessionLoading).toHaveBeenCalledWith('live', { hideOverlay: false });
    });

    it('manual detach finishes pending reconnects and clears loading on the parked sessions', () => {
        const victim = makeEntry({ ws: { readyState: OPEN }, reconnectAttemptActive: true });
        const app = makeTerminalApp({ entries: { sid: victim }, currentSessionId: 'sid' });
        app.hideContextMenu = vi.fn();
        app.contextSessionId = 'sid';
        terminal.detachSession.call(app);
        expect(app._detachSession).toHaveBeenCalledWith('sid');
        expect(victim.userDetached).toBe(true);
        expect(app._finishReconnectAttempt).toHaveBeenCalledWith('sid', victim);
        expect(app._resetSessionLoading).toHaveBeenCalledWith('sid', { hideOverlay: true });

        const other = makeEntry({ ws: { readyState: OPEN }, reconnectAttemptActive: true });
        app.terminals = { sid: victim, other };
        app.setConnected = vi.fn();
        app._logObserverDiagnostic = vi.fn();
        app._entryForSession = vi.fn();
        terminal._disconnectWS.call(app);
        expect(victim.userDetached).toBe(true);
        expect(other.userDetached).toBe(true);
        expect(app._finishReconnectAttempt).toHaveBeenCalledWith('other', other);
        expect(app._resetSessionLoading).toHaveBeenCalledWith('other', { hideOverlay: false });
    });

    it.each([false, true])('detach fences P2P reconnect callbacks and releases the fence (throws=%s)', fail => {
        const entry = makeEntry({ reconnectAttemptActive: true });
        const app = makeTerminalApp({ entries: { sid: entry } });
        app._logObserverDiagnostic = vi.fn();
        app._stopNodeRequery = vi.fn();
        app._detachSessionInner = terminal._detachSessionInner;
        app._e2eCleanup = () => {
            expect(entry.detaching).toBe(true);
            terminal._scheduleReconnect.call(app, 'sid');
            terminal._p2pRecheckDisconnectedUi.call(app, 'sid');
            if (fail) throw new Error('cleanup failed');
        };
        const detach = () => terminal._detachSession.call(app, 'sid');
        if (fail) expect(detach).toThrow('cleanup failed');
        else detach();
        expect(entry.detaching).toBe(false);
        expect(entry.reconnectTimer).toBeFalsy();
        expect(app._scheduleReconnect).not.toHaveBeenCalled();
        // A detach during transport replacement preserves the attempt budget.
        expect(app._finishReconnectAttempt).not.toHaveBeenCalled();
        expect(app._resetSessionLoading).not.toHaveBeenCalled();
    });

    it('the auto-detach preference expires with the calendar day', () => {
        const app = makeTerminalApp();
        expect(app._paywallAutoDetachActive()).toBe(false);
        app._markPaywallAutoDetachToday();
        expect(app._paywallAutoDetachActive()).toBe(true);
        // A stored date other than today must never read as active.
        localStorage.setItem('omt_paywall_autodetach_day', '2020-01-01');
        expect(app._paywallAutoDetachActive()).toBe(false);
    });

    it('_handlePaywallBeforeConnect silently frees the slot when the day preference is active', () => {
        const entry = makeEntry({ quotaBlocked: true });
        const app = makeTerminalApp({ entries: { sid: entry }, currentSessionId: 'sid' });
        vi.spyOn(app, '_paywallAutoDetachActive').mockReturnValue(true);
        vi.spyOn(app, '_maybeShowPaywallModal').mockImplementation(() => {});
        const openSpy = vi.fn();
        app._openSessionWS = openSpy;

        app._handlePaywallBeforeConnect('sid');

        // The auto-detach path frees the slot and reopens the target.
        expect(entry.quotaBlocked).toBe(false);
        expect(openSpy).toHaveBeenCalledWith('sid');
        expect(app._maybeShowPaywallModal).not.toHaveBeenCalled();
    });

    it.each([null, undefined])('does not show a paywall when gates are disabled, entitlement %s', entitlement => {
        const app = makeTerminalApp();
        app._billingEntitlement = entitlement;
        expect(app._billingTierUnderQuota()).toBe(true);
        app._showPlanUpgradeModal = vi.fn();
        app._maybeShowPaywallModal({ force: true });
        expect(app._showPlanUpgradeModal).not.toHaveBeenCalled();
    });

    it('close(4400) ends the session without reconnect and records the agent marker', () => {
        const fn = terminal._handleTerminalWsClosed;
        const ws = {
            readyState: CLOSED,
            _lastCloseEvent: { code: 4400, reason: 'terminal-stream-quota', wasClean: false },
        };
        const entry = makeEntry({ ws });
        const app = {
            terminals: { sid: entry },
            currentSessionId: 'sid',
            _p2p: null,
            _shouldIgnoreReconnectOwnedEvent: vi.fn(() => false),
            _startNodeRequery: vi.fn(),
            stallDetector: { disarm: vi.fn() },
            _e2eClearPendingAuth: vi.fn(),
            _e2eDropIncompleteSessionForWs: vi.fn(),
            _e2eClearPendingRekey: vi.fn(),
            _clearAttachSnapshotRefreshTimer: vi.fn(),
            _clearAttachSnapshotResizeTarget: vi.fn(),
            _logObserverDiagnostic: vi.fn(),
            _abortPendingTransferOnDisconnect: vi.fn(),
            setConnected: vi.fn(),
            _scheduleReconnect: vi.fn(),
            renderSessionList: vi.fn(),
            _emitCdpEvent: vi.fn(),
            _showOverlay: vi.fn(),
            _setOverlayCopy: vi.fn(),
            _terminalT: (key) => `T:${key}`,
            _overlayCopyState: (prefix) => ({ title: `T:${prefix}_title` }),
            _maybeShowPaywallModal: vi.fn(),
            _handleQuotaRejectedClose: terminal._handleQuotaRejectedClose,
        };

        const handled = fn.call(app, 'sid', entry, ws, null);

        expect(handled).toBe(true);
        expect(entry.quotaBlocked).toBe(true);
        expect(app._scheduleReconnect).not.toHaveBeenCalled();
        expect(app._terminalQuotaRejections.get('sid')).toBeTypeOf('number');
        expect(app._showOverlay).toHaveBeenCalledWith('T:quota_rejected_title', true);
        expect(app._setOverlayCopy).toHaveBeenCalledWith({ title: 'T:quota_rejected_title' });
        expect(app._maybeShowPaywallModal).toHaveBeenCalledWith({ contextSessionId: 'sid' });
        expect(app._emitCdpEvent).toHaveBeenCalledWith('ws_disconnected', { sessionId: 'sid', quota: true });
    });

    it.each([
        { blocked: true, busy: true, paid: false, allowed: false, prompt: false },
        { blocked: false, busy: true, paid: false, allowed: false, prompt: true },
        { blocked: true, busy: false, paid: false, allowed: true, prompt: false },
        { blocked: false, busy: true, paid: true, allowed: true, prompt: false },
    ])('opens a socket according to quota (blocked=$blocked, busy=$busy, paid=$paid)', ({ blocked, busy, paid, allowed, prompt }) => {
        const entry = makeEntry({ quotaBlocked: blocked });
        const app = makeTerminalApp({ entries: { sid: entry } });
        if (busy) app.terminals.busy = makeEntry({ ws: { readyState: OPEN } });
        Object.defineProperty(app, '_shellBillingActive', { value: true });
        app._billingEntitlement = { tier: paid ? 'yearly' : 'free' };
        app._getOrCreateTerminal = sid => app.terminals[sid];
        app._wsUrl = () => 'wss://example.test/ws';
        app.cryptoReady = true;
        app._handlePaywallBeforeConnect = vi.fn();
        window.__omtNewWebSocket.mockReturnValue({ readyState: CONNECTING });
        terminal._openSessionWS.call(app, 'sid');
        expect(window.__omtNewWebSocket).toHaveBeenCalledTimes(allowed ? 1 : 0);
        expect(app._handlePaywallBeforeConnect).toHaveBeenCalledTimes(prompt ? 1 : 0);
        if (prompt) expect(app._handlePaywallBeforeConnect).toHaveBeenCalledWith('sid');
        if (allowed) expect(entry.quotaBlocked).toBe(false);
    });
});

function makeSettingsApp({ shellBilling = true, entitlement = null, platform = 'android' } = {}) {
    const app = {
        _shellBillingActive: shellBilling,
        _billingEntitlement: entitlement,
        _settingsTab: 'plan',
        _shellInfo: { mobile_shell: true, platform },
        _openedUrls: [],
        openExternalUrl: vi.fn(async (_win, _info, { url } = {}) => { app._openedUrls.push(url); }),
        escHtml: (s) => String(s),
        escAttr: (s) => String(s),
        t: vi.fn((key) => `T:${key}`),
        tHtml: vi.fn((key, vars) => `H:${key}`),
        showToast: vi.fn(),
        showPrompt: vi.fn(async () => 'SAVE20'),
        _emitCdpEvent: vi.fn(),
        _detachOtherLiveStreams: vi.fn(),
        _openSessionWS: vi.fn(),
        _showOverlay: vi.fn(),
        _setOverlayCopy: vi.fn(),
        _terminalT: (key) => `T:${key}`,
        _overlayCopyState: (prefix) => ({ title: `T:${prefix}_title` }),
        terminals: {},
        _syncPlanTabVisibility: settings._syncPlanTabVisibility,
        _formatPlanDate: settings._formatPlanDate,
        _setPlanStatus: settings._setPlanStatus,
        _renderPlanSettings: vi.fn(settings._renderPlanSettings),
        _ensureBillingListener: vi.fn(settings._ensureBillingListener),
        _onBillingEntitlementChanged: settings._onBillingEntitlementChanged,
        _refreshBillingEntitlement: vi.fn(settings._refreshBillingEntitlement),
        _planPurchase: settings._planPurchase,
        _acceptBillingEntitlement: settings._acceptBillingEntitlement,
        _billingOpGen: settings._billingOpGen,
        _planRestore: settings._planRestore,
        _planClearBillingCache: settings._planClearBillingCache,
        _planManageSubscriptions: settings._planManageSubscriptions,
        _planRedeemCode: settings._planRedeemCode,
        _showPlanUpgradeModal: settings._showPlanUpgradeModal,
        showMessage: utils.showMessage,
        _todayStamp: terminal._todayStamp,
        _markPaywallAutoDetachToday: terminal._markPaywallAutoDetachToday,
        _resumeBillingBlockedSessions: terminal._resumeBillingBlockedSessions,
    };
    return app;
}

async function restoreAndDismiss(app, expectedMessage) {
    let displayed;
    app.showMessage = (...args) => {
        const pending = utils.showMessage.call(app, ...args);
        const text = document.body.textContent;
        document.getElementById('_msgOk').click();
        displayed = text;
        return pending;
    };
    await app._planRestore();
    expect(displayed).toContain(expectedMessage);
}

describe('settings plan tab', () => {
    beforeEach(() => {
        const ids = ['settingsPlanTab', 'settingsMobilePlanOpt', 'headerMenu'];
        document.body.replaceChildren(...ids.map(id => template.getElementById(id).cloneNode(true)));
    });

    it('hides both nav entries on non-billing shells', () => {
        const app = makeSettingsApp({ shellBilling: false });
        app._syncPlanTabVisibility();
        expect(document.getElementById('settingsPlanTab').style.display).toBe('none');
        expect(document.getElementById('settingsMobilePlanOpt').style.display).toBe('none');
        expect(document.getElementById('planUpgradeMenuItem').style.display).toBe('none');
        app._shellBillingActive = true;
        app._syncPlanTabVisibility();
        expect(document.getElementById('settingsPlanTab').style.display).toBe('');
        expect(document.getElementById('planUpgradeMenuItem').style.display).toBe('');
    });

    it('the gear-menu upgrade entry hides once a paid tier is active', () => {
        const app = makeSettingsApp({ entitlement: { tier: 'free', products: [] } });
        app._syncPlanTabVisibility();
        expect(document.getElementById('planUpgradeMenuItem').style.display).toBe('');
        app._billingEntitlement = { tier: 'lifetime', products: [] };
        app._onBillingEntitlementChanged();
        expect(document.getElementById('planUpgradeMenuItem').style.display).toBe('none');
        expect(document.getElementById('settingsPlanTab').style.display).toBe('');
        expect(document.getElementById('settingsMobilePlanOpt').style.display).toBe('');
    });

    it('manage/redeem deep links follow the shell platform (no Play URLs on iOS)', async () => {
        const urls = [];
        window.__omtShellBridge = {
            openExternalUrl: async (_win, _info, { url } = {}) => { urls.push(url); },
        };
        // Android keeps the Play deep links (prompt collects the code).
        const droid = makeSettingsApp({ platform: 'android' });
        await droid._planManageSubscriptions();
        await droid._planRedeemCode();
        expect(urls[0]).toContain('play.google.com/store/account/subscriptions');
        expect(urls[1]).toContain('play.google.com/redeem?code=');
        // iOS opens its own store pages — and redeem jumps straight to the
        // App Store redeem page without collecting a code just to drop it
        // (field report: an iOS build speaking Google Play everywhere).
        const ios = makeSettingsApp({ platform: 'ios' });
        await ios._planManageSubscriptions();
        expect(urls[2]).toContain('apps.apple.com/account/subscriptions');
        await ios._planRedeemCode();
        expect(urls[3]).toBe('https://apps.apple.com/redeem');
        expect(ios.showPrompt).not.toHaveBeenCalled();
        // Restore progress copy follows the platform too — with a working
        // bridge (a missing restoreBillingPurchases used to throw into the
        // catch and still "pass" this assertion via the failed path).
        window.__omtShellBridge.restoreBillingPurchases = async () => ({ tier: 'free' });
        await restoreAndDismiss(ios, 'T:plan_restore_none');
        expect(ios.tHtml).toHaveBeenCalledWith('plan_restore_running_ios');
        expect(ios.tHtml).not.toHaveBeenCalledWith('plan_restore_running');
        expect(ios._billingEntitlement).toEqual({ tier: 'free' });
    });

    it('the gear menu carries a Plan entry wired to the plan tab', () => {
        const item = document.getElementById('planUpgradeMenuItem');
        expect(item).not.toBeNull();
        expect(item.dataset.act).toBe('open-plan-tab');
        expect(item.style.display).toBe('none');
        expect(item.querySelector('[data-i18n="menu_plan"]')).not.toBeNull();
        expect(OMT_I18N_DICTIONARIES.common.menu_plan).toMatchObject({ en: expect.any(String), zh: expect.any(String) });
        const app = Object.assign(makeSettingsApp(), {
            _syncRemoteDebugIndicators: vi.fn(),
            _syncPasteFileMenuItem: vi.fn(),
            openSettingsTab: vi.fn(),
            closeMenu: appMethods.closeMenu,
        });
        appMethods.toggleMenu.call(app);
        expect(item.style.display).toBe('');
        appMethods._dataActBody.call(app).click[item.dataset.act](item);
        expect(app.openSettingsTab).toHaveBeenCalledExactlyOnceWith('plan');
        expect(document.getElementById('headerMenu').classList.contains('open')).toBe(false);
    });

    it('renders the free tier with buy buttons and restores over the bridge', async () => {
        const invocations = [];
        window.__omtShellBridge = {
            BILLING_PRODUCT_YEARLY: 'omt_pro_yearly_v1',
            BILLING_PRODUCT_LIFETIME: 'omt_pro_lifetime_v1',
            fetchBillingEntitlement: async () => ({
                tier: 'free', products: [], last_query_ms: 1757600000000, billing_supported: true,
            }),
            launchBillingPurchase: async (win, info, { productId }) => {
                invocations.push(productId);
                return true;
            },
            // Stamped newer than the fetch mock below: a restore that
            // just settled must not be overwritten by an older stamp in
            // the re-render it triggers (monotonic guard in render).
            restoreBillingPurchases: async () => ({ tier: 'yearly', products: [], last_query_ms: 1757600001000 }),
        };
        const content = document.createElement('div');
        content.id = 'settingsContent';
        document.body.appendChild(content);
        const app = makeSettingsApp();

        await app._renderPlanSettings(content);
        expect(content.innerHTML).toContain('plan-tier-free');
        expect(content.innerHTML).toContain('plan-buy-yearly');
        expect(content.innerHTML).toContain('plan-buy-lifetime');
        expect(content.innerHTML).not.toContain('plan-manage-sub');
        expect(content.innerHTML).not.toContain('modal-btn primary" data-act="plan-buy-yearly');
        expect(content.innerHTML).toContain('data-act="plan-restore"');

        await app._planPurchase('yearly');
        expect(invocations).toEqual(['omt_pro_yearly_v1']);
        expect(document.getElementById('settPlanStatus').textContent).toContain('H:plan_purchase_started');

        await restoreAndDismiss(app, 'T:plan_restore_done_popup');
        expect(app._billingEntitlement.tier).toBe('yearly');
        await app._renderPlanSettings.mock.results.at(-1).value;
        expect(content.innerHTML).toContain('plan-tier-yearly');
    });

    it('iOS shows a clear-purchase-cache button with confirm + rebuild hint', async () => {
        const invokes = [];
        const impl = async (cmd) => { invokes.push(cmd); return { tier: 'free', products: [], state_revision: 9 }; };
        window.__omtShellBridge = {
            invokeCommand: () => impl,
            BILLING_PRODUCT_YEARLY: 'omt_pro_yearly_v1',
            BILLING_PRODUCT_LIFETIME: 'omt_pro_lifetime_v1',
            // Post-reset truth: the shell's refreshed document is free.
            fetchBillingEntitlement: async () => ({ tier: 'free', products: [] }),
        };
        const confirms = [];
        const app = makeSettingsApp({ platform: 'ios', entitlement: { tier: 'lifetime', products: [] } });
        app.showConfirm = async (title, desc) => { confirms.push([title, desc]); return true; };
        const content = document.createElement('div');
        content.id = 'settingsContent';
        document.body.appendChild(content);
        await app._renderPlanSettings(content);
        expect(content.innerHTML).toContain('plan-clear-billing');
        await app._planClearBillingCache();
        expect(invokes).toEqual(['billing_debug_reset']);
        expect(confirms).toHaveLength(1); // the explicit second confirm
        expect(app._billingEntitlement.tier).toBe('free');
        // The confirm dialog explains the restore path (the safety copy).
        expect(confirms[0][0]).toBe('T:plan_clear_billing_title');
        expect(confirms[0][1]).toBe('T:plan_clear_billing_desc');
        // Android never sees the entry (no shell command behind it there).
        const droid = makeSettingsApp({ platform: 'android' });
        droid.showConfirm = async () => true;
        const c2 = document.createElement('div');
        document.body.appendChild(c2);
        await droid._renderPlanSettings(c2);
        expect(c2.innerHTML).not.toContain('plan-clear-billing');
    });

    it('a paid tier renders manage-subscription instead of buy buttons', async () => {
        const app = makeSettingsApp({ entitlement: { tier: 'lifetime', products: [] } });
        const content = document.createElement('div');
        document.body.appendChild(content);
        await app._renderPlanSettings(content);
        expect(content.innerHTML).toContain('plan-tier-lifetime');
        expect(content.innerHTML).toContain('plan-manage-sub');
        expect(content.innerHTML).not.toContain('plan-buy-yearly');
        expect(content.innerHTML).not.toContain('data-act="plan-restore"');
    });

    it('an ACCEPTED paid tier resumes parked sessions — no plan-page visit needed', () => {
        const blocked = makeEntry({ quotaBlocked: true });
        const victim = makeEntry({ paywallDetached: true });
        const manual = makeEntry({ userDetached: true, quotaBlocked: true });
        const gone = makeEntry({ ended: true, quotaBlocked: true });
        const clean = makeEntry({});
        const app = makeSettingsApp({ entitlement: { tier: 'free', products: [], state_revision: 1 } });
        app.terminals = { blocked, victim, manual, gone, clean };
        expect(app._acceptBillingEntitlement({ tier: 'yearly', products: [], state_revision: 2 })).toBe(true);
        expect(blocked.quotaBlocked).toBe(false);
        expect(victim.paywallDetached).toBe(false);
        expect(manual.userDetached).toBe(true);
        expect(manual.quotaBlocked).toBe(true); // a manual detach stays parked
        expect(gone.quotaBlocked).toBe(true); // ended stays parked
        expect(app._openSessionWS).toHaveBeenCalledWith('blocked');
        expect(app._openSessionWS).toHaveBeenCalledWith('victim');
        expect(app._openSessionWS).not.toHaveBeenCalledWith('manual');
        expect(app._openSessionWS).not.toHaveBeenCalledWith('gone');
        expect(app._openSessionWS).not.toHaveBeenCalledWith('clean');
        // A duplicate document (same revision) is rejected — no resume wave.
        app._openSessionWS.mockClear();
        expect(app._acceptBillingEntitlement({ tier: 'yearly', products: [], state_revision: 2 })).toBe(false);
        expect(app._openSessionWS).not.toHaveBeenCalled();
    });

    it('a free (or unknown) tier never resumes parked sessions', () => {
        const entry = makeEntry({ quotaBlocked: true });
        const app = makeSettingsApp({ entitlement: null });
        app.terminals = { sid: entry };
        app._acceptBillingEntitlement({ tier: 'free', products: [], state_revision: 1 });
        expect(entry.quotaBlocked).toBe(true);
        expect(app._openSessionWS).not.toHaveBeenCalled();
    });

    it('_refreshBillingEntitlement fetches through the accept gate and drops reset-crossed results', async () => {
        window.__omtShellBridge = {
            fetchBillingEntitlement: vi.fn(async () => ({ tier: 'yearly', products: [], state_revision: 3 })),
        };
        const app = makeSettingsApp({ entitlement: { tier: 'free', products: [], state_revision: 1 } });
        const entry = makeEntry({ quotaBlocked: true });
        app.terminals = { sid: entry };
        const out = await app._refreshBillingEntitlement();
        expect(out.tier).toBe('yearly');
        expect(entry.quotaBlocked).toBe(false); // acceptance resumed it
        // A reset lands mid-fetch → the stale result must be dropped.
        window.__omtShellBridge.fetchBillingEntitlement.mockImplementation(async () => {
            app._billingResetGen = 99;
            return { tier: 'lifetime', products: [], state_revision: 4 };
        });
        await app._refreshBillingEntitlement();
        expect(app._billingEntitlement.tier).toBe('yearly');
    });

    it('a successful purchase triggers the compensation fetch (paywall path has no listener yet on old flows)', async () => {
        window.__omtShellBridge = {
            BILLING_PRODUCT_LIFETIME: 'omt_pro_lifetime_v1',
            launchBillingPurchase: vi.fn(async () => true),
            fetchBillingEntitlement: vi.fn(async () => ({ tier: 'lifetime', products: [], state_revision: 5 })),
        };
        const app = makeSettingsApp({ entitlement: { tier: 'free', products: [], state_revision: 4 } });
        await app._planPurchase('lifetime');
        await app._refreshBillingEntitlement.mock.results.at(-1).value;
        expect(window.__omtShellBridge.fetchBillingEntitlement).toHaveBeenCalledTimes(1);
        expect(app._billingEntitlement.tier).toBe('lifetime');
    });
});

describe('billing listener install', () => {
    it('a non-billing shell never subscribes and nothing is marked installed', async () => {
        window.__omtShellBridge = { onBillingChanged: vi.fn(async () => () => {}) };
        const app = makeSettingsApp({ shellBilling: false });
        await expect(app._ensureBillingListener()).resolves.toBe(false);
        expect(window.__omtShellBridge.onBillingChanged).not.toHaveBeenCalled();
        expect(app._billingListenerInstalled).toBeUndefined();
    });

    it('subscribes exactly once; false (no event API) and failures stay retryable', async () => {
        window.__omtShellBridge = { onBillingChanged: vi.fn(async () => () => {}) };
        const app = makeSettingsApp();
        await expect(app._ensureBillingListener()).resolves.toBe(true);
        await app._ensureBillingListener();
        expect(window.__omtShellBridge.onBillingChanged).toHaveBeenCalledTimes(1);

        const noApi = { onBillingChanged: vi.fn(async () => false) };
        window.__omtShellBridge = noApi;
        const app2 = makeSettingsApp();
        await expect(app2._ensureBillingListener()).resolves.toBe(false);
        expect(app2._billingListenerInstalled).toBeUndefined();
        await app2._ensureBillingListener();
        expect(noApi.onBillingChanged).toHaveBeenCalledTimes(2); // retried

        const failing = { onBillingChanged: vi.fn(async () => { throw new Error('boom'); }) };
        window.__omtShellBridge = failing;
        const app3 = makeSettingsApp();
        await expect(app3._ensureBillingListener()).resolves.toBe(false);
        await app3._ensureBillingListener();
        expect(failing.onBillingChanged).toHaveBeenCalledTimes(2);
    });

    it('a pending install is deduped (same promise)', async () => {
        let resolveSub;
        window.__omtShellBridge = { onBillingChanged: () => new Promise((r) => { resolveSub = r; }) };
        const app = makeSettingsApp();
        const p1 = app._ensureBillingListener();
        const p2 = app._ensureBillingListener();
        expect(p1).toBe(p2);
        await Promise.resolve(); // the subscription runs one tick later
        resolveSub(() => {});
        await expect(p1).resolves.toBe(true);
    });

    it('the installed callback accepts the doc and resumes parked sessions', async () => {
        let cb = null;
        window.__omtShellBridge = { onBillingChanged: vi.fn(async (_w, _cb) => { cb = _cb; return () => {}; }) };
        const app = makeSettingsApp({ entitlement: { tier: 'free', products: [], state_revision: 1 } });
        const blocked = makeEntry({ quotaBlocked: true });
        app.terminals = { sid: blocked };
        await app._ensureBillingListener();
        cb({ tier: 'lifetime', products: [], state_revision: 2 });
        expect(app._billingEntitlement.tier).toBe('lifetime');
        expect(blocked.quotaBlocked).toBe(false);
        expect(app._openSessionWS).toHaveBeenCalledWith('sid');
    });
});

describe('quota resume + pre-check parking', () => {
    it('_resumeBillingBlockedSessions is a no-op while billing gates are disabled', () => {
        const blocked = makeEntry({ quotaBlocked: true });
        const app = makeTerminalApp({ entries: { blocked } });
        app._billingEntitlement = { tier: 'lifetime' };
        app._resumeBillingBlockedSessions();
        expect(app._openSessionWS).not.toHaveBeenCalled();
    });

    it('_resumeBillingBlockedSessions is a no-op for free/unknown tiers and non-billing shells', () => {
        const entry = makeEntry({ quotaBlocked: true });
        const app = makeTerminalApp({ entries: { sid: entry } });
        app._billingEntitlement = { tier: 'free' };
        app._resumeBillingBlockedSessions();
        app._billingEntitlement = null;
        app._resumeBillingBlockedSessions();
        app._shellInfo = { mobile_shell: true }; // billing capability off
        app._billingEntitlement = { tier: 'lifetime' };
        app._resumeBillingBlockedSessions();
        expect(entry.quotaBlocked).toBe(true);
        expect(app._openSessionWS).not.toHaveBeenCalled();
    });

    it('the pre-check modal parks the waiting session so a direct purchase can resume it', () => {
        const entry = makeEntry({});
        const app = makeTerminalApp({ entries: { sid: entry }, currentSessionId: 'sid' });
        app._handlePaywallBeforeConnect('sid');
        expect(entry.quotaBlocked).toBe(true); // findable by the resume sweep
    });

    it('the auto-detach branch does not park — retryOpen reconnects immediately', () => {
        const entry = makeEntry({});
        const app = makeTerminalApp({ entries: { sid: entry } });
        globalThis.localStorage.setItem('omt_paywall_autodetach_day', app._todayStamp());
        app._handlePaywallBeforeConnect('sid');
        expect(app._openSessionWS).toHaveBeenCalledWith('sid'); // retryOpen ran
        expect(entry.quotaBlocked).toBe(false);
    });

    it('billing-disabled builds do not park or fire paywall modal on concurrent connect', () => {
        const parked = makeEntry({ quotaBlocked: true });
        const holder = makeEntry({ ws: { readyState: OPEN } });
        const app = makeTerminalApp({ entries: { parked, busy: holder } });
        app._getOrCreateTerminal = (sid) => app.terminals[sid];
        app.cryptoReady = true;
        app._wsUrl = () => 'wss://example.test/ws';
        window.__omtNewWebSocket.mockReturnValue({ readyState: CONNECTING });
        terminal._openSessionWS.call(app, 'parked');
        expect(app._paywallModalShownAt || 0).toBe(0);
        expect(window.__omtNewWebSocket).toHaveBeenCalledTimes(1);
    });

    it.each([true, false])('refreshes entitlement after the first shell subscription (installed=%s)', async installed => {
        const bridge = {
            readShellInfo: () => ({ billing: true }),
            onBillingChanged: vi.fn(async () => installed),
            fetchBillingEntitlement: vi.fn(async () => ({ tier: 'yearly', state_revision: 4 })),
        };
        window.__omtShellBridge = bridge;
        const app = Object.assign(makeSettingsApp(), {
            _installIosImeViewportBridge: vi.fn(),
            _installModalKeyboardAvoidance: vi.fn(),
            _installViewportScrollGuard: vi.fn(),
            installIosTrackpadInput: vi.fn(),
        });
        appMethods._refreshShellRuntimeState.call(app);
        expect(await app._ensureBillingListener.mock.results[0].value).toBe(installed);
        expect(bridge.onBillingChanged).toHaveBeenCalledTimes(1);
        expect(app._refreshBillingEntitlement).toHaveBeenCalledTimes(installed ? 1 : 0);
        if (installed) {
            await app._refreshBillingEntitlement.mock.results[0].value;
            expect(app._billingEntitlement.tier).toBe('yearly');
        }
    });

    it.each([
        { ws: { readyState: CONNECTING } },
        { ws: { readyState: OPEN } },
        { paywallDetached: true },
        { userDetached: true },
    ])('skips automatic opens for %j', state => {
        const entry = makeEntry(state);
        const app = makeTerminalApp({ entries: { sid: entry } });
        app._getOrCreateTerminal = sid => app.terminals[sid];
        app.cryptoReady = true;
        terminal._openSessionWS.call(app, 'sid');
        expect(window.__omtNewWebSocket).not.toHaveBeenCalled();
        expect(entry.ws).toBe(state.ws ?? null);
    });

    it('clears manual, auto-detach and quota parking before a human re-entry', () => {
        const entry = makeEntry({
            ws: { readyState: OPEN }, userDetached: true, paywallDetached: true, quotaBlocked: true,
        });
        const app = makeTerminalApp({ entries: { sid: entry }, currentSessionId: 'sid' });
        app.isNarrowViewport = () => false;
        app._updateInputboxVisibility = vi.fn();
        terminal.connectTerminal.call(app, 'sid');
        expect(entry.userDetached).toBe(false);
        expect(entry.paywallDetached).toBe(false);
        expect(entry.quotaBlocked).toBe(false);
    });
});

describe('purchase → resume timing', () => {
    let cb;
    beforeEach(() => { cb = null; });

    it('an event landing BEFORE the purchase returns resumes exactly once (iOS timing)', async () => {
        window.__omtShellBridge = {
            onBillingChanged: vi.fn(async (_w, _cb) => { cb = _cb; return () => {}; }),
            BILLING_PRODUCT_LIFETIME: 'omt_pro_lifetime_v1',
            launchBillingPurchase: vi.fn(async () => {
                cb({ tier: 'lifetime', products: [], state_revision: 6 });
                return true;
            }),
            fetchBillingEntitlement: vi.fn(async () => ({ tier: 'lifetime', products: [], state_revision: 6 })),
        };
        const app = makeSettingsApp({ entitlement: { tier: 'free', products: [], state_revision: 5 } });
        const blocked = makeEntry({ quotaBlocked: true });
        app.terminals = { sid: blocked };
        await app._ensureBillingListener();
        await app._planPurchase('lifetime');
        await app._refreshBillingEntitlement.mock.results.at(-1).value;
        expect(app._billingEntitlement.tier).toBe('lifetime');
        // The event resumed it; the compensation fetch's duplicate revision
        // must NOT fire a second resume wave.
        expect(app._openSessionWS).toHaveBeenCalledTimes(1);
        expect(blocked.quotaBlocked).toBe(false);
    });

    it('Android timing: purchase returns first (still free), the LATE paid event resumes', async () => {
        window.__omtShellBridge = {
            onBillingChanged: vi.fn(async (_w, _cb) => { cb = _cb; return () => {}; }),
            BILLING_PRODUCT_LIFETIME: 'omt_pro_lifetime_v1',
            launchBillingPurchase: vi.fn(async () => true),
            fetchBillingEntitlement: vi.fn(async () => ({ tier: 'free', products: [], state_revision: 2 })),
        };
        const app = makeSettingsApp({ entitlement: { tier: 'free', products: [], state_revision: 1 } });
        const blocked = makeEntry({ quotaBlocked: true });
        app.terminals = { sid: blocked };
        await app._ensureBillingListener();
        await app._planPurchase('lifetime');
        await app._refreshBillingEntitlement.mock.results.at(-1).value;
        // The compensation fetch truthfully answered free — still blocked.
        expect(app._billingEntitlement.tier).toBe('free');
        expect(blocked.quotaBlocked).toBe(true);
        expect(app._openSessionWS).not.toHaveBeenCalled();
        cb({ tier: 'lifetime', products: [], state_revision: 3 });
        expect(blocked.quotaBlocked).toBe(false);
        expect(app._openSessionWS).toHaveBeenCalledWith('sid');
    });

    it('a purchase that fails to launch never fetches or resumes', async () => {
        window.__omtShellBridge = {
            BILLING_PRODUCT_LIFETIME: 'omt_pro_lifetime_v1',
            launchBillingPurchase: vi.fn(async () => false),
            fetchBillingEntitlement: vi.fn(),
        };
        const app = makeSettingsApp({ entitlement: { tier: 'free', products: [] } });
        const blocked = makeEntry({ quotaBlocked: true });
        app.terminals = { sid: blocked };
        await app._planPurchase('lifetime');
        expect(app._refreshBillingEntitlement).not.toHaveBeenCalled();
        expect(window.__omtShellBridge.fetchBillingEntitlement).not.toHaveBeenCalled();
        expect(blocked.quotaBlocked).toBe(true);
    });

    it('a settled purchase whose status refresh fails says so — independent of the purchase result', async () => {
        window.__omtShellBridge = {
            BILLING_PRODUCT_LIFETIME: 'omt_pro_lifetime_v1',
            launchBillingPurchase: vi.fn(async () => true),
            fetchBillingEntitlement: vi.fn(async () => { throw new Error('network'); }),
        };
        const app = makeSettingsApp({ entitlement: { tier: 'free', products: [] } });
        await app._planPurchase('lifetime');
        await app._refreshBillingEntitlement.mock.results.at(-1).value;
        expect(app.showToast).toHaveBeenCalledWith('T:plan_refresh_failed');
    });

    it('the buy buttons carry a loading state while the flow starts', async () => {
        let release;
        const gate = new Promise((r) => { release = r; });
        window.__omtShellBridge = {
            BILLING_PRODUCT_LIFETIME: 'omt_pro_lifetime_v1',
            launchBillingPurchase: vi.fn(async () => { await gate; return true; }),
            fetchBillingEntitlement: vi.fn(async () => ({ tier: 'lifetime', products: [], state_revision: 2 })),
        };
        const app = makeSettingsApp({ entitlement: { tier: 'free', products: [], state_revision: 1 } });
        const btn = document.createElement('button');
        btn.textContent = 'Buy lifetime — $17.99';
        document.body.appendChild(btn);
        const purchase = app._planPurchase('lifetime', btn);
        expect(window.__omtShellBridge.launchBillingPurchase).toHaveBeenCalledTimes(1);
        expect(btn.disabled).toBe(true);
        expect(btn.textContent).toBe('T:plan_purchase_querying');
        release();
        await purchase;
        await app._refreshBillingEntitlement.mock.results.at(-1).value;
        // …and restores itself afterwards for a retry.
        expect(btn.disabled).toBe(false);
        expect(btn.textContent).toBe('Buy lifetime — $17.99');
    });

    it('a restore that RETURNS a paid doc resumes parked sessions (return value, not event)', async () => {
        window.__omtShellBridge = {
            restoreBillingPurchases: vi.fn(async () => ({ tier: 'yearly', products: [], state_revision: 7 })),
        };
        const app = makeSettingsApp({ entitlement: { tier: 'free', products: [], state_revision: 6 } });
        const blocked = makeEntry({ quotaBlocked: true });
        app.terminals = { sid: blocked };
        await restoreAndDismiss(app, 'T:plan_restore_done_popup');
        expect(app._billingEntitlement.tier).toBe('yearly');
        expect(blocked.quotaBlocked).toBe(false);
        expect(app._openSessionWS).toHaveBeenCalledWith('sid');
    });
});

describe('paywall modal', () => {
    beforeEach(() => {
        window.__omtShellBridge = {
            BILLING_PRODUCT_YEARLY: 'omt_pro_yearly_v1',
            launchBillingPurchase: async () => true,
        };
    });

    it('offers buy / continue-free / later and persists the today checkbox', () => {
        const app = makeSettingsApp();
        const onContinueFree = vi.fn();
        app._showPlanUpgradeModal({ contextSessionId: 'sid', onContinueFree });

        const overlay = document.getElementById('planUpgradeOverlay');
        expect(overlay).not.toBeNull();
        overlay.querySelector('#planUpgradeRemember').checked = true;
        overlay.querySelector('#planUpgradeContinue').onclick();

        expect(overlay.parentNode).toBeNull(); // dismissed
        expect(app._detachOtherLiveStreams).toHaveBeenCalledWith('sid');
        expect(onContinueFree).toHaveBeenCalledTimes(1);
        // The day preference was really written for today.
        expect(localStorage.getItem('omt_paywall_autodetach_day'))
            .toBe(app._todayStamp());
    });

    it('unchecking the box leaves the preference untouched', () => {
        const app = makeSettingsApp();
        app._showPlanUpgradeModal({});
        const overlay = document.getElementById('planUpgradeOverlay');
        overlay.querySelector('#planUpgradeRemember').checked = false;
        overlay.querySelector('#planUpgradeLater').onclick();
        expect(localStorage.getItem('omt_paywall_autodetach_day')).toBeNull();
    });

    it('"later" parks the triggering session — no re-fire modal loop', () => {
        const entry = makeEntry({});
        const app = makeSettingsApp();
        app.terminals = { sid: entry };
        app.currentSessionId = 'sid';
        app._showPlanUpgradeModal({ contextSessionId: 'sid' });
        const overlay = document.getElementById('planUpgradeOverlay');
        overlay.querySelector('#planUpgradeLater').onclick();
        // Parked: quotaBlocked set, agent marker recorded, plain quota
        // overlay instead of the modal again.
        expect(entry.quotaBlocked).toBe(true);
        expect(app._terminalQuotaRejections.get('sid')).toBeTypeOf('number');
        expect(app._showOverlay).toHaveBeenCalledWith('T:quota_rejected_title', true);
        // Without a context session (e.g. a manual open) later stays inert.
        const app2 = makeSettingsApp();
        app2.terminals = {};
        app2._showPlanUpgradeModal({});
        document.getElementById('planUpgradeOverlay').querySelector('#planUpgradeLater').onclick();
        expect(app2._terminalQuotaRejections).toBeUndefined();
    });

    it('buy launches the yearly purchase flow, closes, and runs the compensation fetch', async () => {
        const app = makeSettingsApp();
        app._showPlanUpgradeModal({});
        const purchases = [];
        window.__omtShellBridge.launchBillingPurchase = async (win, info, { productId }) => {
            purchases.push(productId);
            return true;
        };
        window.__omtShellBridge.fetchBillingEntitlement = vi.fn(async () => (
            { tier: 'yearly', products: [], state_revision: 2 }
        ));
        await document.getElementById('planUpgradeBuy').onclick();
        await app._refreshBillingEntitlement.mock.results[0].value;
        expect(purchases).toEqual(['omt_pro_yearly_v1']);
        expect(app.showToast).toHaveBeenCalledWith('T:plan_purchase_started');
        // The paywall path compensates for a missed event just like the
        // plan page — the fetch ran and the accepted doc landed.
        expect(window.__omtShellBridge.fetchBillingEntitlement).toHaveBeenCalledTimes(1);
        expect(app._billingEntitlement && app._billingEntitlement.tier).toBe('yearly');
    });

    it('buy surfaces a toast when the purchase attempt fails', async () => {
        const app = makeSettingsApp();
        app._showPlanUpgradeModal({});
        window.__omtShellBridge.launchBillingPurchase = async () => {
            throw new Error('product request timed out');
        };
        await document.getElementById('planUpgradeBuy').onclick();
        expect(app.showToast).toHaveBeenCalledWith('T:plan_purchase_failed');
    });

    it('buy surfaces a toast when billing is unavailable', async () => {
        const app = makeSettingsApp();
        app._showPlanUpgradeModal({});
        window.__omtShellBridge.launchBillingPurchase = async () => false;
        await document.getElementById('planUpgradeBuy').onclick();
        expect(app.showToast).toHaveBeenCalledWith('T:plan_purchase_unavailable');
    });

    it('never opens twice — the existing overlay wins', () => {
        const app = makeSettingsApp();
        app._showPlanUpgradeModal({});
        app._showPlanUpgradeModal({});
        expect(document.querySelectorAll('#planUpgradeOverlay')).toHaveLength(1);
    });
});
