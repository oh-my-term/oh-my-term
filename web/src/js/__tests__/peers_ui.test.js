// Peer transfer UI (gitea #19): pure helpers (short fingerprint, byte
// formatting, transfer labels) + the master-detail workspace skeleton + the
// slot-level event patchers that keep the composer focus / drafts alive.

import { describe, beforeEach, it, expect, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';
import { IDBFactory, IDBKeyRange } from 'fake-indexeddb';

const peersSrc = readSource('js/peers.js');

function loadApp() {
    const harnessSrc = `
        class Harness {
            constructor() {
                this._peerConnections = Object.create(null);
                this._peerMessages = Object.create(null);
                this._peerTransfers = Object.create(null);
                this._peerPaired = [];
                this._peerDrafts = Object.create(null);
                this._peerDiscovery = Object.create(null);
                this._peerInfo = null;
                this._peerMode = 'loading';
                this._peerView = 'roster';
                this._peerActiveSessionId = null;
                this._peerWorkspaceMounted = false;
                this._hostInvoke = () => Promise.resolve({});
            }
            escHtml(s) { return String(s); }
            escAttr(s) { return String(s); }
            t(key, vars) {
                const vs = Object.entries(vars || {}).map(([k, v]) => k + '=' + v).join(',');
                return vs ? key + '[' + vs + ']' : key;
            }
            showToast() {}
            ${peersSrc}
        }
        return new Harness();
    `;
    return new Function(harnessSrc)();
}

let dom;
let app;

beforeEach(() => {
    dom = new JSDOM('<!doctype html><html><body><div id="peersPanel"></div></body></html>', {
        url: 'https://example.test/',
    });
    globalThis.window = dom.window;
    globalThis.document = dom.window.document;
    globalThis.localStorage = dom.window.localStorage;
    globalThis.AbortController = dom.window.AbortController;
    globalThis.indexedDB = new IDBFactory();
    globalThis.IDBKeyRange = IDBKeyRange;
    window.__omtDropdowns = { closeAll: vi.fn(), placeMenu: vi.fn() };
    delete globalThis.__omtTrustedHtml;
    app = loadApp();
});

describe('peer helpers', () => {
    it('short fingerprint shows the first 8 bytes, grouped 4+4', () => {
        const hex = 'abcd0123ef45c789'.repeat(4); // 64 hex chars
        expect(app._peerShortFingerprint(hex)).toBe('ABCD0123 EF45C789');
    });

    it('short fingerprint leaves short values untouched', () => {
        expect(app._peerShortFingerprint('dead')).toBe('DEAD');
    });

    it('group fingerprint splits 64 hex into two rows of 8 groups', () => {
        const hex = 'abcd'.repeat(16); // 64 hex chars
        const out = app._peerGroupFingerprint(hex);
        const rows = out.split('\n');
        expect(rows).toHaveLength(2);
        expect(rows[0].split(' ')).toHaveLength(8);
        expect(rows[1].split(' ')).toHaveLength(8);
    });

    it('byte formatter covers B/KiB/MiB', () => {
        expect(app._peerBytesFmt(512)).toBe('512 B');
        expect(app._peerBytesFmt(1024)).toBe('1.0 KiB');
        expect(app._peerBytesFmt(5 * 1024 * 1024)).toBe('5.0 MiB');
    });

    it('transfer label prefers name, then basename, then direction fallback', () => {
        expect(app._peerTransferLabel({ name: 'a.pdf', path: '/x/a.pdf', transfer_id: 't1' })).toBe('a.pdf');
        expect(app._peerTransferLabel({ path: 'C:\\dir\\b.txt', transfer_id: 't2' })).toBe('b.txt');
        const out = app._peerTransferLabel({ direction: 'out', transfer_id: 't3deadbeef' });
        expect(out).toContain('peers_file_out_fallback');
        expect(out).toContain('id=t3dead');
    });
});

describe('workspace skeleton', () => {
    it('mounts roster + session views and fills the local drawer', () => {
        app._peerInfo = {
            device_name: 'my-laptop',
            fingerprint: 'abcd0123ef45c789'.repeat(4),
            listen_addrs: ['192.168.1.5:7451'],
            discovery_enabled: true,
        };
        app._ensurePeersWorkspace();

        expect(document.querySelector('#peersPanel .peers-workspace')).toBeTruthy();
        expect(document.querySelector('#peersPanel .peers-view-roster')).toBeTruthy();
        expect(document.querySelector('#peersPanel .peers-view-session')).toBeTruthy();
        expect(document.querySelector('#peersPanel [data-peers-slot="local-name"]').textContent).toBe('my-laptop');
        // Short fingerprint + per-address copy button in the drawer.
        expect(document.querySelector('#peersPanel [data-peers-slot="local-drawer"] .peers-fp-short').textContent)
            .toBe('ABCD0123 EF45C789');
        expect(document.querySelector('#peersPanel [data-act="peer-copy-addr"]')).toBeTruthy();
    });

    it('renders active, LAN and paired lists from their slots', () => {
        app._peerInfo = { device_name: 'me', fingerprint: 'ab'.repeat(32), listen_addrs: [], discovery_enabled: true };
        app._peerConnections['c1'] = { id: 'c1', name: 'Bob', addr: '10.0.0.2:7451', status: 'ready' };
        app._peerMessages['c1'] = [{ id: 'm1', from: 'peer', text: 'hi', time: '12:00' }];
        app._peerDiscovery['inst-1'] = { instance: 'inst-1', addrs: ['10.0.0.3'], port: 7451 };
        app._peerPaired = [{ pubkey: 'pk1', name: 'old-peer', fingerprint: 'ab'.repeat(32), last_addrs: ['10.0.0.4:7451'] }];
        app._ensurePeersWorkspace();

        expect(document.querySelectorAll('#peersPanel [data-peers-slot="active-list"] .peers-active-row')).toHaveLength(1);
        expect(document.querySelectorAll('#peersPanel [data-peers-slot="lan-list"] .peers-lan-row')).toHaveLength(1);
        expect(document.querySelectorAll('#peersPanel [data-peers-slot="paired-list"] .peers-paired-row')).toHaveLength(1);
        // Short fingerprint in the paired row.
        expect(document.querySelector('#peersPanel [data-peers-slot="paired-list"] .peers-row-sub').textContent)
            .toContain('ABABABAB ABABABAB');
    });

    it('shows nearby pairing off by default and turns discovery on in one step', async () => {
        app._peerInfo = { device_name: 'me', fingerprint: 'ab'.repeat(32), listen_addrs: [] };
        app._ensurePeersWorkspace();
        const toggle = document.querySelector('#peersPanel [data-peers-slot="lan-toggle"]');
        expect(toggle.checked).toBe(false);
        expect(document.querySelector('#peersPanel [data-peers-slot="lan-label"]').textContent).toBe('peers_pairing_off');
        expect(document.querySelector('#peersPanel [data-peers-slot="discovery-hint"]').textContent).toBe('peers_local_off_hint');
        expect(document.querySelector('#peersPanel [data-act="peer-choose-source"]')).toBeNull();

        app._hostInvoke = vi.fn(async command => command === 'peer_paired_list'
            ? []
            : { ...app._peerInfo, discovery_enabled: true, discovered: [] });
        toggle.checked = true;
        toggle.dispatchEvent(new window.Event('change', { bubbles: true }));
        await vi.waitFor(() => expect(toggle.disabled).toBe(false));
        expect(app._hostInvoke).toHaveBeenCalledWith('peer_discovery_set', { enabled: true });
        expect(toggle.checked).toBe(true);
        expect(document.querySelector('#peersPanel [data-peers-slot="lan-label"]').textContent).toBe('peers_pairing_on');
        expect(document.querySelector('#peersPanel [data-peers-slot="discovery-hint"]').textContent).toBe('peers_local_searching');
    });

    it('switches between roster and session view', () => {
        app._peerInfo = { device_name: 'me', fingerprint: 'ab'.repeat(32), listen_addrs: [], discovery_enabled: true };
        app._peerConnections['c1'] = { id: 'c1', name: 'Bob', addr: '10.0.0.2:7451', status: 'ready', sas: '123456' };
        app._peerMessages['c1'] = [];
        app._ensurePeersWorkspace();

        app.peerOpenSession('c1');
        expect(document.querySelector('#peersPanel .peers-view-session').hidden).toBe(false);
        expect(document.querySelector('#peersPanel .peers-view-roster').hidden).toBe(true);
        expect(document.querySelector('#peersPanel .peers-composer-input')).toBeTruthy();

        app.peerBackToRoster();
        expect(document.querySelector('#peersPanel .peers-view-session').hidden).toBe(true);
        expect(document.querySelector('#peersPanel .peers-view-roster').hidden).toBe(false);
    });

    it('keeps the draft editable and disables sending while disconnected', () => {
        app._peerInfo = { device_name: 'me', fingerprint: 'ab'.repeat(32), listen_addrs: [], discovery_enabled: true };
        app._peerConnections['c1'] = { id: 'c1', name: 'Bob', addr: '10.0.0.2:7451', status: 'closed' };
        app._peerMessages['c1'] = [];
        app._ensurePeersWorkspace();
        app.peerOpenSession('c1');

        expect(document.querySelector('#peersPanel .peers-closed-bar')).toBeTruthy();
        const input = document.querySelector('.peers-composer-input');
        input.value = 'offline draft';
        input.dispatchEvent(new window.Event('input', { bubbles: true }));
        expect(document.querySelector('.peers-send-btn').disabled).toBe(true);
        const invoke = app._hostInvoke = vi.fn();
        input.dispatchEvent(new window.KeyboardEvent('keydown', { bubbles: true, key: 'Enter', ctrlKey: true }));
        expect(invoke).not.toHaveBeenCalled();
        expect(input.value).toBe('offline draft');
    });
});

describe('slot-level event patchers', () => {
    it('patches a connected event into the active list without a full rebuild', () => {
        app._peerInfo = { device_name: 'me', fingerprint: 'ab'.repeat(32), listen_addrs: [], discovery_enabled: true };
        app._ensurePeersWorkspace();
        const roster = document.querySelector('#peersPanel .peers-view-roster');

        app._onPeerEvent({ kind: 'connected', connection_id: 'c1', name: 'Bob', fingerprint: 'cd'.repeat(32), sas: '111222', paired_now: false });
        expect(document.querySelectorAll('#peersPanel [data-peers-slot="active-list"] .peers-active-row')).toHaveLength(1);
        // The roster section node is the same element (slot patch, not replace).
        expect(document.querySelector('#peersPanel .peers-view-roster')).toBe(roster);
    });

    it('appends a text message to the open session timeline, keeping the composer node', () => {
        app._peerInfo = { device_name: 'me', fingerprint: 'ab'.repeat(32), listen_addrs: [], discovery_enabled: true };
        app._peerConnections['c1'] = { id: 'c1', name: 'Bob', addr: '10.0.0.2:7451', status: 'ready', sas: '123456' };
        app._peerMessages['c1'] = [];
        app._ensurePeersWorkspace();
        app.peerOpenSession('c1');
        const composer = document.querySelector('#peersPanel .peers-composer-input');

        app._onPeerEvent({ kind: 'text', connection_id: 'c1', from: 'peer', text: 'hello', id: 'm1' });
        expect(document.querySelector('#peersPanel [data-msg-id="m1"] .peers-msg-body').textContent).toBe('hello');
        // Composer is the same node — a full re-render would have replaced it.
        expect(document.querySelector('#peersPanel .peers-composer-input')).toBe(composer);
    });

    it('marks a delivered message and patches a done transfer with open actions', async () => {
        app._peerInfo = { device_name: 'me', fingerprint: 'ab'.repeat(32), listen_addrs: [], discovery_enabled: true };
        app._peerConnections['c1'] = { id: 'c1', name: 'Bob', addr: '10.0.0.2:7451', status: 'ready', sas: '123456' };
        app._ensurePeersWorkspace();
        app.peerOpenSession('c1');
        app._hostInvoke = vi.fn().mockResolvedValue('m1');
        document.querySelector('.peers-composer-input').value = 'hi';
        app.peerSendText('c1');
        await Promise.resolve();

        app._onPeerEvent({ kind: 'text_delivered', connection_id: 'c1', msg_id: 'm1' });
        expect(document.querySelector('#peersPanel .peers-msg-tick.is-delivered')).toBeTruthy();

        app._onPeerEvent({
            kind: 'file_done', connection_id: 'c1', transfer_id: 't1', direction: 'in',
            name: 'scan.pdf', total: 1234, path: '/home/u/Downloads/omt/scan.pdf', handle: 'sf-1',
        });
        const item = document.querySelector('#peersPanel [data-msg-id="file-t1"]');
        expect(item).toBeTruthy();
        expect(item.classList.contains('peers-saved-file')).toBe(true);
        expect(item.querySelector('.peers-saved-file-meta').textContent).toContain('1.2 KiB');
        expect(item.querySelector('time').dateTime).toBeTruthy();
        const buttons = document.querySelectorAll('.peers-saved-file-actions button');
        expect([...buttons].map(button => button.textContent))
            .toEqual(['peers_file_open', 'peers_file_open_dir', 'peers_insert_current_session']);
        buttons[0].click();
        buttons[1].click();
        expect(app._hostInvoke).toHaveBeenCalledWith('save_file_open', { handle: 'sf-1' });
        expect(app._hostInvoke).toHaveBeenCalledWith('save_file_reveal', { handle: 'sf-1' });
        item.querySelector('.peers-saved-file-meta').click();
        const detail = document.querySelector('.peers-saved-path');
        expect(detail.querySelector('code').textContent).toBe('/home/u/Downloads/omt/scan.pdf');
        expect(detail.querySelector('time').dateTime).toBe(item.querySelector('time').dateTime);
        expect(detail.querySelectorAll('.peers-saved-file-actions button')).toHaveLength(3);

        app._onPeerEvent({
            kind: 'file_done', connection_id: 'c1', transfer_id: 't2', direction: 'in',
            name: 'note.txt', path: '/home/u/Downloads/omt/note.txt',
        });
        expect(document.querySelector('.peers-saved-file:last-child .peers-saved-file-actions button').disabled).toBe(true);
    });

    it('puts outgoing progress in the timeline and updates the same message', () => {
        app._peerConnections.c1 = { id: 'c1', status: 'ready' };
        app._ensurePeersWorkspace();
        app.peerOpenSession('c1');
        expect(document.querySelector('.peers-composer-input').nextElementSibling.classList).toContain('peers-attach-btn');
        const file = { connection_id: 'c1', transfer_id: 't1', direction: 'out', name: 'report.txt', total: 1024 };
        app._onPeerEvent({ kind: 'file_progress', ...file, received: 0 });
        app._onPeerEvent({ kind: 'file_progress', ...file, received: 512 });
        expect(document.querySelector('.peers-timeline progress').value).toBe(512);
        expect(document.querySelector('[data-peers-slot="transfer-tray"]')).toBeNull();
        app._onPeerEvent({ kind: 'file_done', ...file });
        expect(document.querySelector('.peers-timeline progress')).toBeNull();
        expect(document.querySelectorAll('[data-msg-id="file-t1"]')).toHaveLength(1);
        expect(document.querySelector('[data-msg-id="file-t1"]').textContent).toContain('peers_file_sent');
    });
});

describe('mode switching', () => {
    it('renders an error state with a retry action', () => {
        app._setPeerMode('error', 'boom');
        expect(document.querySelector('#peersPanel .peers-error')).toBeTruthy();
        expect(document.querySelector('#peersPanel [data-act="peer-retry-start"]')).toBeTruthy();
    });

    it('shows upgrade guidance without retry or account fallback when shell lacks peer_local', async () => {
        app._shellInfo = { peer_transfer: true };
        const invoke = app._hostInvoke = vi.fn();
        app.openPeersTab();
        await Promise.resolve();
        expect(invoke).not.toHaveBeenCalled();
        expect(app._peerMode).toBe('error');
        expect(document.querySelector('#peersPanel .peers-error').dataset.peerError).toBe('peer_local_unsupported');
        expect(document.querySelector('#peersPanel .peers-error').textContent).toBe('peers_shell_upgrade_required');
        expect(document.querySelector('#peersPanel [data-act="peer-retry-start"]')).toBeNull();
    });

    it('starts local-only peer service without billing or account dependency', async () => {
        const fetchBillingEntitlement = vi.fn(async () => ({ tier: 'free' }));
        globalThis.window.__omtShellBridge = {
            billingCapable: () => true,
            fetchBillingEntitlement,
        };
        app._shellInfo = { peer_local: true };
        const invoke = vi.fn(async command => command === 'peer_paired_list'
            ? []
            : { device_name: 'iPhone', fingerprint: 'ab'.repeat(32), listen_addrs: [], discovered: [], connections: [] });
        app._hostInvoke = invoke;
        app.openPeersTab();
        await vi.waitFor(() => expect(app._peerMode).toBe('workspace'));
        expect(fetchBillingEntitlement).not.toHaveBeenCalled();
        expect(invoke.mock.calls[0]).toEqual(['peer_service_start', { jwt: '', sourceId: 'local' }]);
        expect(app.peerBuy).toBeUndefined();
        expect(app._applyPeerEntitlement).toBeUndefined();
        expect(document.querySelector('#peersPanel .peers-paywall')).toBeNull();
        expect(document.querySelector('#peersPanel [data-act="peer-buy"]')).toBeNull();
        expect(document.querySelector('#peersPanel [data-act="peer-restore"]')).toBeNull();
        expect(document.querySelector('#peersPanel [data-act="peer-choose-source"]')).toBeNull();
    });
});

describe('Peers connection controls', () => {
    beforeEach(() => {
        app._peerInfo = {
            device_name: 'Test peer',
            pubkey: 'ab'.repeat(32),
            listen_addrs: ['192.168.0.4:7451', '[fd00::4]:7452'],
            discovery_enabled: true,
        };
        app._ensurePeersWorkspace();
    });

    it('uses the Nearby pairing switch and keeps pairing errors in the connection tooltip', async () => {
        app._hostInvoke = vi.fn((command) => command === 'peer_connect_paired'
            ? Promise.reject('lan_unreachable')
            : Promise.resolve({ ...app._peerInfo, discovery_enabled: false }));
        const toggle = document.querySelector('[data-peers-slot="lan-toggle"]');
        toggle.checked = false;
        toggle.dispatchEvent(new window.Event('change', { bubbles: true }));
        await vi.waitFor(() => expect(toggle.disabled).toBe(false));
        expect(app._hostInvoke).toHaveBeenCalledWith('peer_discovery_set', { enabled: false });
        expect(toggle.checked).toBe(false);
        app._peerPaired = [{ pubkey: '12'.repeat(32), name: 'Alice' }];
        app.peerConnectPaired('12'.repeat(32));
        await vi.waitFor(() => expect(app._peerDials.size).toBe(0));
        expect(app._hostInvoke).toHaveBeenCalledWith('peer_connect_paired', { peer_pubkey: '12'.repeat(32) });
        expect(document.querySelector('#peersPanel [data-peers-slot="banner"]').hidden).toBe(true);
        const help = document.querySelector('.peers-status-help');
        help.getClientRects = () => [help.getBoundingClientRect()];
        app.peerShowConnectionHelp(help);
        expect(document.querySelector('[role="tooltip"] p').textContent).toBe('peers_error_unreachable');
        expect(document.querySelector('[role="tooltip"] code').textContent).toBe('lan_unreachable');
    });

    it('tries offline paired devices as Peers opens and keeps only two dials in flight', async () => {
        const [a, b, c] = ['aa', 'bb', 'cc'].map(key => key.repeat(32));
        app._activeTab = 'peers';
        app._peerBound = true;
        app._shellInfo = { peer_local: true };
        app._peerInfo.connections = [];
        const peers = [a, b, c].map(pubkey => ({ pubkey, name: pubkey.slice(0, 2) }));
        app._hostInvoke = vi.fn((command, args) => {
            if (command === 'peer_paired_list') return Promise.resolve(peers);
            if (command === 'peer_service_start') return Promise.resolve(app._peerInfo);
            if (command === 'peer_connect_paired') return Promise.resolve('dial-' + args.peer_pubkey.slice(0, 2));
            return Promise.resolve();
        });
        app.openPeersTab();
        await vi.waitFor(() => expect(app._peerDials?.get(a)?.id).toBe('dial-aa'));
        expect(app._peerDials.has(b)).toBe(true);
        expect(app._peerDials.has(c)).toBe(false);
        // A failed dial can arrive without the earlier connecting event.
        app._onPeerEvent({ kind: 'closed', connection_id: 'dial-aa', error: 'lan_unreachable' });
        await vi.waitFor(() => expect(app._peerDials.get(c)?.id).toBe('dial-cc'));
        expect(app._peerDials.has(a)).toBe(false);
        expect(app._peerConnectionErrors.get(a)).toBe('lan_unreachable');
        expect(app._hostInvoke.mock.calls.filter(([command]) => command === 'peer_connect_paired')).toHaveLength(3);
    });

    it('backs off until a dropped peer can reconnect and leaves clean closes alone', async () => {
        const interrupted = 'a1'.repeat(32);
        const closed = 'b2'.repeat(32);
        app._activeTab = 'peers';
        app._peerMode = 'workspace';
        app._peerPaired = [interrupted, closed].map(pubkey => ({ pubkey, name: 'Device' }));
        app._peerAttempted = new Set([interrupted, closed]);
        app._hostInvoke = vi.fn().mockRejectedValueOnce('lan_unreachable').mockResolvedValue('retry-id');
        for (const pubkey of [interrupted, closed]) {
            app._peerConnections[pubkey] = { id: pubkey, pubkey, status: 'ready' };
        }
        vi.useFakeTimers();
        try {
            app._onPeerEvent({ kind: 'closed', connection_id: closed });
            app._onPeerEvent({ kind: 'closed', connection_id: interrupted, error: 'connection reset' });
            await vi.advanceTimersByTimeAsync(1000);
            expect(app._hostInvoke).toHaveBeenCalledExactlyOnceWith('peer_connect_paired', { peer_pubkey: interrupted });
            await vi.advanceTimersByTimeAsync(2000);
            expect(app._hostInvoke).toHaveBeenCalledTimes(2);
            expect(app._peerDials.get(interrupted).id).toBe('retry-id');
            app._finishPeerDial(interrupted);
            await vi.advanceTimersByTimeAsync(30000);
            expect(app._hostInvoke).toHaveBeenCalledTimes(2);
        } finally {
            vi.useRealTimers();
        }
    });

    it('retries the first dial while a paired device publishes a new address', async () => {
        const pubkey = 'cd'.repeat(32);
        app._activeTab = 'peers';
        app._peerMode = 'workspace';
        app._peerPaired = [{ pubkey, name: 'Phone' }];
        app._peerAttempted = new Set();
        app._hostInvoke = vi.fn().mockRejectedValueOnce('peer_no_addresses').mockResolvedValue('rotated-port');
        vi.useFakeTimers();
        try {
            await app._dialPeer(pubkey);
            expect(app._peerConnectionErrors.get(pubkey)).toBe('peer_no_addresses');
            await vi.advanceTimersByTimeAsync(1000);
            expect(app._hostInvoke).toHaveBeenCalledTimes(2);
            expect(app._peerDials.get(pubkey).id).toBe('rotated-port');
        } finally {
            vi.useRealTimers();
        }
    });

    it('makes the whole discovery row actionable and reports a failed dial', async () => {
        app._peerDiscovery = { demo: { instance: 'demo', port: 7400, addrs: ['192.0.2.10'] } };
        app._hostInvoke = vi.fn().mockResolvedValue('lan-id');
        app._patchPeersLanList();
        const row = document.querySelector('.peers-lan-row');
        expect(row.tagName).toBe('BUTTON');
        expect(row.dataset.act).toBe('peer-connect-lan');
        const connecting = app.peerConnectLan(row.dataset.argInstance);
        expect(document.querySelector('.peers-lan-row').disabled).toBe(true);
        await connecting;
        app._onPeerEvent({ kind: 'closed', connection_id: 'lan-id', error: 'lan_unreachable' });
        expect(document.querySelector('.peers-lan-row').disabled).toBe(false);
        expect(document.querySelector('[data-peers-slot="banner"]').textContent).toContain('peers_error_unreachable');
    });

    it('closes the sharing QR when an incoming connection becomes ready', async () => {
        await app.peerOpenConnectModal();
        expect(document.querySelector('[data-peer-connect-modal]')).toBeTruthy();
        app._onPeerEvent({ kind: 'connected', connection_id: 'inbound', pubkey: 'ab'.repeat(32), addr: null });
        expect(document.querySelector('[data-peer-connect-modal]')).toBeNull();
    });

    it('shows all endpoints in the sharing QR and uses a port-only request for blank IP', async () => {
        app._hostInvoke = vi.fn(() => Promise.resolve(app._peerInfo));
        const addData = vi.fn();
        vi.stubGlobal('__omtQRCode', () => ({ addData, make() {}, createDataURL: () => 'data:image/gif;base64,AA==' }));
        try {
            await app.peerOpenConnectModal();
            const form = document.querySelector('#peersPanel .peers-connect-form');
            expect(JSON.parse(addData.mock.calls[0][0])).toMatchObject({
                omt_peer: 1, pubkey: app._peerInfo.pubkey, addrs: app._peerInfo.listen_addrs,
            });
            form.elements.ip.getClientRects = () => [form.elements.ip.getBoundingClientRect()];
            form.elements.ip.focus();
            expect(document.body.querySelector(':scope > .peers-ip-choices')).toBeTruthy();
            document.querySelector('.peers-ip-choices button:last-child').click();
            expect(form.elements.ip.value).toBe('fd00::4');
            form.elements.ip.value = '';
            form.elements.port.value = '7452';
            await app.peerSubmitConnectModal();
            expect(app._hostInvoke).toHaveBeenLastCalledWith('peer_connect', { port: 7452 });
            expect(document.querySelector('[data-peer-connect-modal]')).toBeNull();
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('opens the mobile scanner directly and requires the QR identity and all candidate addresses', async () => {
        app._shellInfo = { mobile_shell: true };
        const addrs = ['192.168.0.8:7451', '[fd00::8]:7452'];
        const pubkey = '12'.repeat(32);
        app._hostInvoke = vi.fn(command => Promise.resolve({
            peer_local_info: app._peerInfo,
            'plugin:barcode-scanner|request_permissions': { camera: 'granted' },
            'plugin:barcode-scanner|scan': { content: JSON.stringify({ omt_peer: 1, pubkey, addrs }) },
        }[command]));
        await app.peerOpenConnectModal();
        await app.peerScanQr();
        expect(app._hostInvoke).toHaveBeenCalledWith('plugin:barcode-scanner|scan', {
            windowed: true, formats: ['QR_CODE'],
        });
        expect(app._hostInvoke).toHaveBeenLastCalledWith('peer_connect', { addrs, peerPubkey: pubkey });
        expect(document.querySelector('.peers-camera')).toBeNull();
    });
});

describe('Peers message delivery', () => {
    beforeEach(() => {
        app._peerInfo = { discovery_enabled: true };
        app._peerConnections.c1 = { id: 'c1', name: 'Alice', pubkey: 'ab'.repeat(32), status: 'ready' };
        app._ensurePeersWorkspace();
        app.peerOpenSession('c1');
    });

    it('renders safe browser links and copy buttons as soon as a text event arrives', () => {
        const bridge = window.__omtShellBridge = {
            validateExternalUrl: url => /^https?:\/\//.test(url),
            openExternalUrl: vi.fn(),
        };
        const text = '(https://example.test/a?x=1&y=2). javascript:alert(1) <img src=x>';
        app._onPeerEvent({ kind: 'text', connection_id: 'c1', msg_id: 'remote1', text });
        const message = document.querySelector('[data-msg-id="remote1"]');
        expect(message.querySelector('.peers-msg-body').textContent).toBe(text);
        const links = message.querySelectorAll('a');
        expect(links).toHaveLength(1);
        links[0].click();
        expect(bridge.openExternalUrl).toHaveBeenCalledWith(window, undefined, { url: 'https://example.test/a?x=1&y=2' });
        expect(message.querySelector('[data-act="peer-copy-msg"]').dataset.argMsg).toBe('remote1');
        expect(message.querySelector('img')).toBeNull();
    });

    it('sends on both modifier Enter combinations, while Shift and native composition do not send', () => {
        const input = document.querySelector('.peers-composer-input');
        const key = options => input.dispatchEvent(new window.KeyboardEvent('keydown', {
            bubbles: true, cancelable: true, key: 'Enter', ...options,
        }));
        const invoke = app._hostInvoke = vi.fn().mockResolvedValue('wire');
        input.value = 'first';
        expect(key({ shiftKey: true })).toBe(true);
        expect(key({ isComposing: true, ctrlKey: true })).toBe(true);
        expect(invoke).not.toHaveBeenCalled();
        key({ ctrlKey: true });
        input.value = 'second';
        key({ metaKey: true });
        expect(invoke.mock.calls).toEqual([
            ['peer_send_text', { connection_id: 'c1', text: 'first' }],
            ['peer_send_text', { connection_id: 'c1', text: 'second' }],
        ]);
    });

    it('keeps text and saved-file messages across a restart and clears only the chosen device history', async () => {
        const serverId = '4f4d542d4c4f43414c2d504545525321';
        const pubkey = 'ab'.repeat(32);
        const info = { profile_id: '_lan', server_id: serverId, user_id: 'local-network', discovery_enabled: true };
        const scope = JSON.stringify(['_lan', serverId, 'local-network', pubkey]);
        app._peerInfo = info;
        expect(app._peerHistoryScope('c1')).toBe(scope);
        app._onPeerEvent({ kind: 'text', connection_id: 'c1', msg_id: 'm1', text: 'keep me' });
        app._onPeerEvent({
            kind: 'file_done', connection_id: 'c1', transfer_id: 't1', direction: 'in',
            name: 'scan.txt', path: '/received/scan.txt', receipt: 'saved-receipt',
        });
        expect(document.querySelector('.peers-saved-file')).toBeTruthy();
        const stored = await app._peerHistoryRequest('readonly', store => store.getAll());
        expect(stored.length).toBeGreaterThan(0);
        expect(stored.every(row => row.scope === scope)).toBe(true);
        await app._peerHistoryRequest('readwrite', store => store.put({
            scope, id: 'legacy1', text: 'legacy local message', time: 1, addedAt: 1,
            from: 'them', delivered: true, error: null, file: null,
        }));
        document.body.innerHTML = '<div id="peersPanel"></div>';
        const restarted = loadApp();
        restarted._peerInfo = info;
        restarted._peerConnections.reconnected = { ...app._peerConnections.c1, id: 'reconnected' };
        restarted._peerConnections.other = { id: 'other', pubkey: 'cd'.repeat(32), status: 'ready' };
        restarted._ensurePeersWorkspace();
        restarted.peerOpenSession('reconnected');
        await restarted._loadPeerHistory('reconnected');
        expect(document.querySelector('.peers-timeline').textContent).toContain('keep me');
        expect(document.querySelector('.peers-timeline').textContent).toContain('legacy local message');
        expect(document.querySelector('.peers-saved-file').textContent).toContain('scan.txt');
        restarted._hostInvoke = vi.fn().mockResolvedValue(undefined);
        document.querySelector('.peers-saved-file-actions button').click();
        expect(restarted._hostInvoke).toHaveBeenCalledWith('peer_saved_file_open', { receipt: 'saved-receipt', reveal: false });

        const foreignInfo = { ...info, profile_id: '_other-source' };
        const foreign = loadApp();
        foreign._peerInfo = foreignInfo;
        foreign._peerConnections.foreign = { id: 'foreign', name: 'Alice', pubkey, status: 'ready' };
        const foreignScope = foreign._peerHistoryScope('foreign');
        expect(foreignScope).toBe(JSON.stringify(['_other-source', serverId, 'local-network', pubkey]));
        await foreign._peerHistoryRequest('readwrite', store => store.put({
            scope: foreignScope, id: 'foreign1', text: 'foreign source', time: 1, addedAt: 1,
            from: 'them', delivered: true, error: null, file: null,
        }));
        foreign._ensurePeersWorkspace();
        foreign.peerOpenSession('foreign');
        await foreign._loadPeerHistory('foreign');
        expect(document.querySelector('.peers-timeline').textContent).toContain('foreign source');
        expect(document.querySelector('.peers-timeline').textContent).not.toContain('keep me');
        const localRows = await restarted._peerHistoryRequest('readonly', store => store.getAll(restarted._peerHistoryRange(scope)));
        expect(localRows.some(row => row.text === 'foreign source')).toBe(false);

        restarted._onPeerEvent({ kind: 'text', connection_id: 'other', msg_id: 'm2', text: 'another device' });
        restarted.showConfirm = vi.fn().mockResolvedValue(true);
        await restarted.peerClearMessages('reconnected');
        const remaining = await restarted._peerHistoryRequest('readonly', store => store.getAll());
        expect(remaining.map(row => row.text).sort()).toEqual(['another device', 'foreign source']);
        expect(remaining.find(row => row.text === 'foreign source').scope).toBe(foreignScope);
    });

    it('reuses the device chat when concurrent connections resolve to a single winner', () => {
        const pubkey = app._peerConnections.c1.pubkey;
        document.querySelector('.peers-composer-input').value = 'unsent draft';
        app._onPeerEvent({ kind: 'text', connection_id: 'c1', msg_id: 'm1', text: 'first hello' });
        app._onPeerEvent({ kind: 'connecting', connection_id: 'c2', pubkey });
        app._onPeerEvent({ kind: 'connected', connection_id: 'c3', replaces: 'c1', pubkey, name: 'Alice' });
        app._onPeerEvent({ kind: 'connection_reused', connection_id: 'c2', active_id: 'c3' });
        expect(document.querySelectorAll('.peers-active-row')).toHaveLength(1);
        expect(app._peerActiveSessionId).toBe('c3');
        expect(document.querySelector('.peers-composer-input').value).toBe('unsent draft');
        expect(document.querySelector('.peers-msg-body').textContent).toBe('first hello');
    });

    it('keeps the bubble on send failure and accepts an ACK arriving before resend invoke returns', async () => {
        app._hostInvoke = vi.fn()
            .mockRejectedValueOnce('send failed')
            .mockImplementationOnce(() => {
                app._onPeerEvent({ kind: 'text_delivered', connection_id: 'c1', msg_id: 'wire-2' });
                return Promise.resolve('wire-2');
            });
        document.querySelector('.peers-composer-input').value = 'hello';
        app.peerSendText('c1');
        await Promise.resolve();
        const resend = document.querySelector('.peers-msg-error [data-act="peer-retry-text"]');
        expect(resend).toBeTruthy();
        await app.peerRetryText('c1', resend.dataset.argMsg);
        expect(document.querySelectorAll('.peers-msg')).toHaveLength(1);
        expect(document.querySelector('.peers-msg-error')).toBeNull();
        expect(document.querySelector('.peers-msg-tick.is-delivered').textContent).toBe('✓✓');
    });

    it('ignores the old invoke result after reconnecting and resending to the same key', async () => {
        let resolveOld;
        let resolveDial;
        app._hostInvoke = vi.fn()
            .mockImplementationOnce(() => new Promise(resolve => { resolveOld = resolve; }))
            .mockImplementationOnce(() => new Promise(resolve => { resolveDial = resolve; }))
            .mockResolvedValueOnce('new-wire');
        document.querySelector('.peers-composer-input').value = 'still here';
        app.peerSendText('c1');
        app._onPeerEvent({ kind: 'closed', connection_id: 'c1' });
        const resend = document.querySelector('.peers-msg-error [data-act="peer-retry-text"]');
        const retry = app.peerRetryText('c1', resend.dataset.argMsg);
        const pubkey = 'ab'.repeat(32);
        app._peerConnections.c2 = { id: 'c2', pubkey, status: 'ready' };
        resolveDial('c2');
        await retry;
        resolveOld('old-wire');
        await Promise.resolve();
        app._onPeerEvent({ kind: 'text_delivered', connection_id: 'c2', msg_id: 'new-wire' });
        expect(app._hostInvoke).toHaveBeenNthCalledWith(2, 'peer_connect_paired', { peer_pubkey: pubkey });
        expect(document.querySelector('.peers-msg-tick.is-delivered')).toBeTruthy();
    });
});

describe('background online startup, red dot badge, and top-right message bubble', () => {
    it('auto-starts peer service at launch when online is enabled (default) without opening the Peers tab', async () => {
        document.body.innerHTML = '<button id="tabPeers" style="display:none"></button><div id="peersPanel"></div>';
        let listener = null;
        window.__omtListenEvent = vi.fn((name, cb) => {
            if (name === 'peer-event') listener = cb;
            return () => {};
        });
        const invoke = vi.fn((cmd) => {
            if (cmd === 'peer_service_start') {
                return Promise.resolve({ device_name: 'MacBook', fingerprint: 'ab'.repeat(32), listen_addrs: ['192.0.2.5:7451'], discovered: [], connections: [] });
            }
            if (cmd === 'peer_paired_list') return Promise.resolve([]);
            return Promise.resolve();
        });
        app._shellInfo = { peer_transfer: true, peer_local: true };
        app._activeTab = 'sessions';
        app._hostInvoke = invoke;

        app._initPeersTab();
        await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('peer_service_start', { jwt: '', sourceId: 'local' }));
        expect(document.getElementById('tabPeers').style.display).toBe('');
        expect(listener).toBeTypeOf('function');
        expect(app._activeTab).toBe('sessions');
        expect(app._peerMode).toBe('workspace');

        // Incoming peer connection + message while user is still on Sessions tab.
        const normalIcon = document.createElement('button');
        const splitIcon = document.createElement('button');
        app._normalWorkspaceButtons = { peers: normalIcon };
        app._splitView = { workspaceButtons: { peers: splitIcon }, sessionsWindow: { hidden: true } };
        app.switchTab = vi.fn((tab) => { app._activeTab = tab; app.openPeersTab(); });
        app._splitSetSessionsOpen = vi.fn((view, open) => { view.sessionsWindow.hidden = !open; });

        listener({ payload: { kind: 'connected', connection_id: 'c-phone', pubkey: 'cd'.repeat(32), name: 'My Phone' } });
        listener({ payload: { kind: 'text', connection_id: 'c-phone', from: 'peer', text: 'hello from phone', msg_id: 'm-1' } });

        // Red dot lights up on all Peers triggers.
        expect(document.getElementById('tabPeers').classList.contains('has-peer-unread-badge')).toBe(true);
        expect(normalIcon.classList.contains('has-peer-unread-badge')).toBe(true);
        expect(splitIcon.classList.contains('has-peer-unread-badge')).toBe(true);

        // Top-right bubble appears with sender + message preview.
        const bubble = document.getElementById('omtPeerNotifBubble');
        expect(bubble).not.toBeNull();
        expect(bubble.textContent).toContain('My Phone');
        expect(bubble.textContent).toContain('hello from phone');

        // Even if the phone disconnects before the user clicks, unread message is kept.
        listener({ payload: { kind: 'closed', connection_id: 'c-phone' } });
        expect(app._peerConnections['c-phone']).toBeTruthy();
        expect(app._peerMessages['c-phone']).toHaveLength(1);

        // Clicking the bubble switches to Peers, opens the conversation, dismisses bubble, and clears red dot.
        bubble.click();
        expect(app.switchTab).toHaveBeenCalledWith('peers');
        expect(app._splitSetSessionsOpen).toHaveBeenCalledWith(app._splitView, true);
        expect(app._peerActiveSessionId).toBe('c-phone');
        expect(document.getElementById('omtPeerNotifBubble')).toBeNull();
        expect(document.getElementById('tabPeers').classList.contains('has-peer-unread-badge')).toBe(false);
        expect(normalIcon.classList.contains('has-peer-unread-badge')).toBe(false);
    });

    it('respects turning Peers offline and stops auto-starting on next launch', async () => {
        document.body.innerHTML = '<button id="tabPeers"></button><div id="peersPanel"></div>';
        const invoke = vi.fn(() => Promise.resolve({ device_name: 'MacBook', fingerprint: 'ab'.repeat(32), listen_addrs: [], discovered: [], connections: [] }));
        app._shellInfo = { peer_transfer: true, peer_local: true };
        app._hostInvoke = invoke;

        app.peerToggleOnline(false);
        expect(localStorage.getItem('omt_peers_online_enabled')).toBe('0');
        expect(invoke).toHaveBeenCalledWith('peer_service_stop');
        expect(app._peerMode).toBe('offline');
        expect(document.querySelector('[data-act="peer-go-online"]')).toBeTruthy();

        // Fresh startup while offline does not invoke peer_service_start.
        const app2 = loadApp();
        const invoke2 = vi.fn(() => Promise.resolve({}));
        app2._shellInfo = { peer_transfer: true, peer_local: true };
        app2._hostInvoke = invoke2;
        app2._initPeersTab();
        await Promise.resolve();
        expect(invoke2).not.toHaveBeenCalled();
    });

    it('allows disabling bubble and red dot badge independently', async () => {
        document.body.innerHTML = '<button id="tabPeers"></button><div id="peersPanel"></div>';
        app._activeTab = 'sessions';
        app._peerConnections['c1'] = { id: 'c1', name: 'Phone', status: 'ready' };

        app.peerSetNotifyBubble(false);
        app._onPeerEvent({ kind: 'text', connection_id: 'c1', from: 'peer', text: 'first', msg_id: 'm1' });
        expect(document.getElementById('omtPeerNotifBubble')).toBeNull();
        expect(document.getElementById('tabPeers').classList.contains('has-peer-unread-badge')).toBe(true);

        app.peerSetNotifyBadge(false);
        expect(document.getElementById('tabPeers').classList.contains('has-peer-unread-badge')).toBe(false);

        app.peerSetNotifyBubble(true);
        app._onPeerEvent({ kind: 'file_done', connection_id: 'c1', transfer_id: 't1', direction: 'in', name: 'photo.png' });
        const bubble = document.getElementById('omtPeerNotifBubble');
        expect(bubble).not.toBeNull();
        expect(bubble.textContent).toContain('photo.png');
        expect(document.getElementById('tabPeers').classList.contains('has-peer-unread-badge')).toBe(false);

        // Mute button on the bubble disables future popups and shows a popup
        // informing the user where to re-enable it in Settings.
        app.showConfirm = vi.fn(async () => true);
        app.openSettingsTab = vi.fn();
        bubble.querySelector('.omt-peer-bubble-mute').click();
        expect(localStorage.getItem('omt_peers_notify_bubble')).toBe('0');
        expect(document.getElementById('omtPeerNotifBubble')).toBeNull();
        expect(app.showConfirm).toHaveBeenCalledWith(
            'peers_notify_muted_title',
            'peers_notify_muted_body',
            'peers_notify_open_settings',
            'peers_dismiss',
        );
        await vi.waitFor(() => expect(app.openSettingsTab).toHaveBeenCalledWith('network'));
    });

    it('proactively connects and keeps paired devices alive in the background without opening the Peers tab', async () => {
        document.body.innerHTML = '<button id="tabPeers"></button><div id="peersPanel"></div>';
        const peerKey = 'ef'.repeat(32);
        let listener = null;
        window.__omtListenEvent = vi.fn((event, handler) => {
            if (event === 'peer-event') listener = handler;
            return () => {};
        });
        const invoke = vi.fn((cmd, args) => {
            if (cmd === 'peer_service_start') {
                return Promise.resolve({ device_name: 'Phone', fingerprint: 'ab'.repeat(32), listen_addrs: [], discovered: [], connections: [] });
            }
            if (cmd === 'peer_paired_list') {
                return Promise.resolve([{ pubkey: peerKey, name: 'MacBook', os: 'macos' }]);
            }
            if (cmd === 'peer_connect_paired') return Promise.resolve('dial-bg-1');
            return Promise.resolve();
        });
        app._shellInfo = { peer_transfer: true, peer_local: true };
        app._activeTab = 'sessions'; // Never opened Peers tab
        app._hostInvoke = invoke;

        app._initPeersTab();
        await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('peer_connect_paired', { peer_pubkey: peerKey }));
        expect(app._activeTab).toBe('sessions');

        // Dropping a ready connection while still on Sessions tab schedules reconnect automatically.
        listener({ payload: { kind: 'connected', connection_id: 'dial-bg-1', pubkey: peerKey, name: 'MacBook' } });
        expect(app._peerReadyConnection(peerKey)?.id).toBe('dial-bg-1');

        vi.useFakeTimers();
        try {
            listener({ payload: { kind: 'closed', connection_id: 'dial-bg-1', error: 'connection reset' } });
            await vi.advanceTimersByTimeAsync(1100);
            expect(invoke.mock.calls.filter(([c]) => c === 'peer_connect_paired')).toHaveLength(2);
        } finally {
            app._cancelAllPeerReconnects();
            vi.useRealTimers();
        }
    });

    it('quick-sends selected text or links to a connected or offline paired device via showSendTextToPeerDialog', async () => {
        document.body.innerHTML = '<button id="tabPeers"></button><div id="peersPanel"></div>';
        const readyKey = '11'.repeat(32);
        const offlineKey = '22'.repeat(32);
        const invoke = vi.fn((cmd, args) => {
            if (cmd === 'peer_paired_list') {
                return Promise.resolve([
                    { pubkey: readyKey, name: 'MacBook' },
                    { pubkey: offlineKey, name: 'iPad' },
                ]);
            }
            if (cmd === 'peer_send_text') return Promise.resolve('wire-1');
            if (cmd === 'peer_connect_paired') return Promise.resolve('dial-ipad');
            return Promise.resolve();
        });
        app._shellInfo = { peer_transfer: true, peer_local: true };
        app._hostInvoke = invoke;
        app._peerInfo = { device_name: 'Phone', fingerprint: 'ab'.repeat(32) };
        app._peerMode = 'workspace';
        app._peerPaired = [
            { pubkey: readyKey, name: 'MacBook' },
            { pubkey: offlineKey, name: 'iPad' },
        ];
        app._peerConnections = {
            'c-mac': { id: 'c-mac', pubkey: readyKey, name: 'MacBook', status: 'ready' },
        };
        app.showToast = vi.fn();

        // 1) Sending to an already-connected device dispatches immediately.
        app.showSendTextToPeerDialog('https://example.test/hello');
        const modal = document.getElementById('peerQuickSendModal');
        expect(modal).toBeTruthy();
        expect(modal.querySelector('.peer-quick-send-preview').textContent).toBe('https://example.test/hello');
        const macRow = modal.querySelector(`[data-peer-pubkey="${readyKey}"]`);
        expect(macRow).toBeTruthy();
        macRow.click();
        await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('peer_send_text', {
            connection_id: 'c-mac',
            text: 'https://example.test/hello',
        }));
        expect(document.getElementById('peerQuickSendModal')).toBeNull();
        expect(app.showToast).toHaveBeenCalled();

        // 2) Clicking an offline paired device dials, waits for connected event, then sends.
        app.showSendTextToPeerDialog('selected snippet');
        const modal2 = document.getElementById('peerQuickSendModal');
        const ipadRow = modal2.querySelector(`[data-peer-pubkey="${offlineKey}"]`);
        ipadRow.click();
        await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('peer_connect_paired', { peer_pubkey: offlineKey }));
        app._onPeerEvent({ kind: 'connected', connection_id: 'dial-ipad', pubkey: offlineKey, name: 'iPad' });
        await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('peer_send_text', {
            connection_id: 'dial-ipad',
            text: 'selected snippet',
        }));
        expect(document.getElementById('peerQuickSendModal')).toBeNull();
        app._cancelAllPeerReconnects();
    });
});
