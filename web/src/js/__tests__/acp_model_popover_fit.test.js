// @vitest-environment jsdom
import { expect, it, vi } from 'vitest';
import { AcpSessionView } from '../acp_view.js';

it('contains late quota rows and restores flyouts when space returns', () => {
    const host = document.createElement('div');
    document.body.appendChild(host);
    const view = new AcpSessionView(host, { agentId: 'codex', sendCommand: () => true });
    let resize;
    const disconnect = vi.fn();
    vi.stubGlobal('ResizeObserver', class {
        constructor(cb) { resize = cb; }
        observe() {}
        disconnect = disconnect;
    });
    try {
        view.modelWrap.getBoundingClientRect = () => ({ top: 380 });
        const panel = view.modelPopover;
        panel.style.padding = '10px';
        view.modelCtxBtn.click();
        const content = panel.querySelector('.acp-model-ctx-content');
        Object.defineProperty(panel, 'clientHeight', { get: () => parseInt(panel.style.maxHeight) - 2 });
        Object.defineProperty(content, 'offsetHeight', { value: 410 });
        resize();
        expect(panel.classList.contains('is-constrained')).toBe(true);
        view.modelWrap.getBoundingClientRect = () => ({ top: 700 });
        resize();
        expect(panel.classList.contains('is-constrained')).toBe(false);
        view._closePopup();
        expect(disconnect).toHaveBeenCalled();
    } finally {
        vi.unstubAllGlobals();
        view.destroy();
    }
});

it('separates provider limits from missing usage until actual usage arrives', () => {
    const host = document.createElement('div');
    document.body.appendChild(host);
    const view = new AcpSessionView(host, { session: { agent_id: 'antigravity' }, sendCommand: () => true });
    try {
        view.providerId = 'example';
        view.availableProviders = [{ id: 'example', max_context_window: 400000 }];
        view.modelCtxBtn.click();
        const meter = view.contextMeter;
        expect(meter.querySelector('summary strong').textContent).toBe('400k');
        expect(meter.querySelector('.acp-ctx-track')).toBeNull();
        const details = meter.querySelector('details');
        expect(details.open).toBe(false);
        details.querySelector('summary').click();
        expect(details.open).toBe(true);
        view.availableProviders = [];
        view.usage = { used: 244, size: 1000000 };
        view._renderComposerFooter();
        expect(meter.querySelector('summary strong')).toBeNull();
        expect(meter.querySelector('details').open).toBe(true);
        view.availableProviders = [{ id: 'example', max_context_window: 400000 }];
        view.usage = { usage_source: 'provider', used: 100000 };
        view._renderComposerFooter();
        expect(meter.querySelector('details')).toBeNull();
        expect(meter.querySelector('.acp-ctx-fill').style.width).toBe('25%');
    } finally {
        view.destroy();
        host.remove();
    }
});

it('retains the focused ID copy control across streaming status and provider changes', () => {
    const host = document.createElement('div');
    document.body.appendChild(host);
    const view = new AcpSessionView(host, { sessionId: 'example-session', sendCommand: () => true });
    try {
        view.agentLogoBtn.click();
        const copy = view.agentInfoCard.querySelector('.acp-omt-sid-copy-btn');
        copy.focus();
        for (const state of ['thinking', 'running', 'idle']) {
            view.agentState = state;
            view.providerId = state === 'running' ? 'example' : '';
            view._renderHeader();
            expect(document.activeElement).toBe(copy);
            expect(view.agentInfoCard.querySelector('.acp-omt-sid-copy-btn')).toBe(copy);
        }
        view.sessionId = 'changed';
        view._renderHeader();
        expect(copy.isConnected).toBe(false);
    } finally {
        view.destroy();
        host.remove();
    }
});
