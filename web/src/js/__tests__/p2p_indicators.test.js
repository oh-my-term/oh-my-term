// #208 P2P explicit indicators (user feedback 2026-09-08: the connDot ring
// was too subtle). The session status badge gains an accent ring + hover
// tooltip while this browser's channel is active, and the Devices tab marks
// reachable devices "online (p2p)".

import { afterEach, describe, it, expect, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { terminal, termSrc } from './helpers/terminal.js';

const sessionsSrc = readSource('js/sessions.js');
const devicesSrc = readSource('js/devices.js');
const i18nSrc = readSource('js/i18n.js');
const stylesSrc = readSource('styles.css');
const bodySrc = readSource('body.html');

describe('P2P explicit indicators', () => {
    afterEach(() => vi.unstubAllGlobals());

    it('session badge carries the p2p-live marker only while the channel is active', () => {
        const marker = sessionsSrc.indexOf('const p2pLive = this._p2p ? this._p2p.isActive(s.id) : false;');
        expect(marker).toBeGreaterThan(-1);
        // badge class wiring + always-present info tip inside the badge (#237)
        expect(sessionsSrc).toContain("${p2pLive ? ' p2p-live' : ''}");
        // 2026-09-23: the badge-scoped statusTip moved to the row-level info card —
        // the p2p-live marker itself still rides the badge class.
        expect(sessionsSrc).not.toContain('${statusTip}</span>');
        expect(sessionsSrc).toContain("attachedClass}${p2pLive ? ' p2p-live' : ''}");
    });

    it('device list marks online devices with (p2p) when a live channel reaches them', () => {
        expect(devicesSrc).toContain('devices_status_online_p2p');
        // mapping must go through isActive (active channels only), not raw state
        expect(devicesSrc).toContain('this._p2p.isActive(s.id)');
    });

    it('i18n covers both markers in en and zh', () => {
        expect(i18nSrc).toContain("devices_status_online_p2p: { en: 'online (p2p)', zh: '在线 (p2p)' }");
        expect(i18nSrc).toContain("session_p2p_tooltip:");
    });

    it('styles keep the badge marker in the shared token dialect (both themes)', () => {
        expect(stylesSrc).toMatch(/\.status-badge\.p2p-live \{[^}]*--omt-accent/);
        expect(stylesSrc).toMatch(/\.session-p2p-tooltip \{[^}]*--omt-surface/);
    });

    it('phase flips re-render the sidebar and device list', () => {
        const app = { renderSessionList: vi.fn(), renderDeviceList: vi.fn() };
        terminal._updateP2pIndicator.call(app, 'background', 'active');
        expect(app.renderSessionList).toHaveBeenCalledOnce();
        expect(app.renderDeviceList).not.toHaveBeenCalled();
        app.allDevices = [];
        terminal._updateP2pIndicator.call(app, 'background', 'closed');
        expect(app.renderSessionList).toHaveBeenCalledTimes(2);
        expect(app.renderDeviceList).toHaveBeenCalledOnce();
    });

    it('connDot title is state-driven: active outranks the pin, pin outranks bare', () => {
        // The unstable pin remains set until the 90s stable proof. An active probe wins.
        const fn = terminal._connDotTitleText;
        const fake = (p2p) => ({
            connected: true,
            currentSessionId: 'sid',
            _terminalT: (key) => `t:${key}`,
            _p2p: p2p,
        });
        // active channel (pin irrelevant): "· P2P"
        expect(fn.call(fake({ isActive: () => true, isUnstable: () => true })))
            .toBe('t:connected · P2P');
        // pinned, no active channel: retry suffix
        expect(fn.call(fake({ isActive: () => false, isUnstable: () => true })))
            .toBe('t:connected · relay (p2p retry)');
        // healthy/unpinned: bare
        expect(fn.call(fake({ isActive: () => false, isUnstable: () => false })))
            .toBe('t:connected');
        // no p2p client at all: bare
        expect(fn.call(fake(null))).toBe('t:connected');
    });

    it('the stable proof refreshes the title (the pin lifting fires no state event)', () => {
        const dot = { title: 'retry' };
        vi.stubGlobal('document', { getElementById: id => id === 'connDot' ? dot : null });
        const app = {
            currentSessionId: 'sid',
            _connDotTitleText: () => 'connected',
            _terminalT: key => key,
            showToast: vi.fn(),
        };
        terminal._onP2pStableResumed.call(app, 'background');
        expect(dot.title).toBe('retry');
        terminal._onP2pStableResumed.call(app, 'sid');
        expect(dot.title).toBe('connected');
        expect(app.showToast).toHaveBeenCalledWith('p2p_stable_resumed_toast');
    });
});

// #215 item 2 (user feedback: a toast is wrong for a persistent, high-content
// state): a relay-denied grant must surface as a persistent banner over the
// live terminal — never silently dropped input, never the blocking reconnect
// overlay (the WS and output stream are still alive).
describe('P2P relay-blocked banner', () => {
    it('renders the banner in the shared watchdog-banner dialect', () => {
        expect(bodySrc).toContain('id="p2pRelayBlockedBanner"');
        expect(bodySrc).toContain('class="output-watchdog-banner p2p-relay-blocked-banner"');
        expect(bodySrc).toContain('data-i18n="p2p_relay_blocked"');
    });

    it('tracks the state of each Split View pane or the current Normal View session', () => {
        const body = terminal._updateP2pRelayBlockedBanner.toString();
        expect(body).toContain("state.relayAllowed === false && state.phase !== 'active' && !state.closed");
        expect(body).toContain("'p2p_relay_blocked_ios'");
        expect(body).toContain('for (const pane of this._splitView.panes.values()) render(pane.sid, pane)');
        expect(body).toContain('render(this.currentSessionId)');
        // The unstable variant (2026-09-20): a pinned session shows the
        // carrier-NAT copy instead of the generic guidance.
        expect(body).toContain("'p2p_unstable_relay_blocked'");
    });

    it('is refreshed on phase flips, the blocked-epoch hook, and session switches', () => {
        expect(termSrc).toContain('onRelayBlocked: () => this._updateP2pRelayBlockedBanner()');
        // onStateChange handler (ctor call site) refreshes the banner per flip
        expect(termSrc).toMatch(
            /onStateChange: \(sessionId, phase, detail\) => \{\s*\n\s*this\._updateP2pIndicator\(sessionId, phase, detail\);\s*\n\s*this\._updateP2pRelayBlockedBanner\(\);/,
        );
        // connectTerminal refreshes after switching currentSessionId
        expect(termSrc).toMatch(
            /this\._showE2eFailureOverlay\(sessionId\);\s*\n\s*\}\s*\n\s*\/\/ The relay-blocked banner tracks the current session[\s\S]*?this\._updateP2pRelayBlockedBanner\(\);/,
        );
    });

    it('the toast path is gone — no silent drops, no leftover notice method', () => {
        expect(termSrc).not.toContain('_showP2pRelayBlockedNotice');
        expect(termSrc).not.toContain("showToast(this._terminalT('p2p_relay_blocked");
    });

    it('i18n carries both banner variants in en and zh', () => {
        expect(i18nSrc).toContain('p2p_relay_blocked: { en:');
        expect(i18nSrc).toContain('p2p_relay_blocked_ios: { en:');
    });
});
