import { describe, it, expect, vi, afterEach } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';
import { SignedMetaCache } from '../signed_meta_cache.js';

const src = readSource('js/devices.js');
const styles = readSource('styles.css');

function loadApp() {
    const harnessSrc = `
        class Harness {
            _setMenuAnchor() {} _clearMenuAnchor() {}
            escHtml(s) { return String(s); }
            escAttr(s) { return String(s); }
            jsArg(s) { return this.escAttr(JSON.stringify(String(s ?? ''))); }
            ${src}
        }
        return new Harness();
    `;
    return new Function(harnessSrc)();
}

function b64(bytes) {
    return Buffer.from(bytes).toString('base64');
}

describe('Devices: signed device-name preference (spec §6 B5)', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('renderDeviceList reads signed names through the cache-backed helper', () => {
        const start = src.indexOf('_deviceSignedState(d) {');
        expect(start).toBeGreaterThan(-1);
        const end = src.indexOf('\n    }', start + 100);
        expect(end).toBeGreaterThan(start);
        const body = src.slice(start, end);
        expect(body).toMatch(/_signedMetaCache/);
        expect(src.indexOf('_deviceSignedState(d)')).toBeGreaterThan(-1);
        expect(src.slice(src.indexOf('renderDeviceList() {'))).toContain('this._deviceSignedState(d)');
    });

    it('fetchAllDevices seeds signed-name revs from the devices payload before rendering', () => {
        const start = src.indexOf('async fetchAllDevices() {');
        expect(start).toBeGreaterThan(-1);
        const end = src.indexOf('\n    }', start + 100);
        const body = src.slice(start, end);
        expect(body).toContain('_seedDeviceSignedNames');
        expect(body.indexOf('_seedDeviceSignedNames')).toBeLessThan(body.indexOf('renderDeviceList'));
    });

    it('device signed-name seeding uses signed_name.rev from /api/v1/devices', () => {
        const start = src.indexOf('_seedDeviceSignedNames(devices)');
        expect(start).toBeGreaterThan(-1);
        const end = src.indexOf('\n    }', start + 100);
        const body = src.slice(start, end);
        expect(body).toContain('d.signed_name');
        expect(body).toContain('seedRecord');
        expect(body).toContain("scope: 'device'");
        expect(body).toContain("field: 'name'");
        expect(body).toContain('rev: meta.rev');
    });

    it('signed-name lookup uses (scope=device, scope_id=d.id, field=name)', () => {
        const start = src.indexOf('_deviceSignedState(d) {');
        const end = src.indexOf('\n    }', start + 100);
        const body = src.slice(start, end);
        expect(body).toMatch(/lookup\s*\(\s*['"]device['"]/);
        expect(body).toMatch(/['"]name['"]/);
    });

    it('falls back to d.name when signed entry is absent', () => {
        const start = src.indexOf('_deviceDisplayNameOf(d) {');
        const end = src.indexOf('\n    }', start + 100);
        const body = src.slice(start, end);
        expect(body).toMatch(/d\.name/);
        expect(body).toMatch(/\|\||\?\?/);
    });

    it('device actions use the signed display name instead of the unsigned DB name', () => {
        // The row carries the signed display name as data-arg-name data, and
        // the context-menu handlers resolve actions through the same helper.
        const start = src.indexOf('_renderDeviceItem(d, group, p2pLive, p2pOff) {');
        expect(start).toBeGreaterThan(-1);
        const end = src.indexOf('\n    }', start + 100);
        const body = src.slice(start, end);
        expect(body).toContain('data-arg-name="${this.escAttr(displayName)}"');
        const actBody = src.slice(src.indexOf('_dataActDevices() {'));
        expect(actBody).toContain('this._deviceDisplayNameOf(d)');
        expect(actBody).toContain("this.renameDevice(d.id, this._deviceDisplayNameOf(d))");
        expect(actBody).toContain("this.deleteDevice(d.id, this._deviceDisplayNameOf(d))");
    });

    it('normal signed device-name rendering requires a verified cache entry', () => {
        const start = src.indexOf('_deviceSignedState(d) {');
        expect(start).toBeGreaterThan(-1);
        const end = src.indexOf('\n    }', start + 100);
        const body = src.slice(start, end);
        expect(body).toMatch(/rec\.state\s*===\s*['"]verified['"]/);
    });

    it('unverified signed device names render with warning styling and a rename hint', () => {
        const start = src.indexOf('_deviceUnverifiedNameTitle(reason) {');
        expect(start).toBeGreaterThan(-1);
        const end = src.indexOf('\n    }', start + 100);
        const body = src.slice(start, end);
        // The English fallback copy lives in the central dictionary; the
        // helper must route every reason through those keys.
        expect(body).toContain('device_name_unverified_no_tofu');
        expect(body).toContain('device_name_unverified_bad_sig');
        expect(body).toContain('device_name_unverified_missing');
        expect(body).toContain("this._deviceT('device_name_unverified')");
        const itemBody = src.slice(src.indexOf('_renderDeviceItem(d, group, p2pLive, p2pOff) {'));
        expect(itemBody).toContain('device-name-unverified');
        expect(itemBody).toContain('title="${this.escAttr(unverifiedNameTitle)}"');
        expect(styles).toContain('.device-item .device-name-unverified');
        expect(styles).toMatch(/\.device-name-unverified[\s\S]*text-decoration[^;]*line-through/);
        expect(styles).toMatch(/\.device-name-unverified[\s\S]*background:/);
    });

    it('unverified device name with no TOFU pin shows question marker and connection advice', () => {
        const dom = new JSDOM('<!DOCTYPE html><div id="deviceList"></div>');
        vi.stubGlobal('document', dom.window.document);
        vi.stubGlobal('window', dom.window);
        const app = loadApp();
        app._signedMetaCache = new SignedMetaCache();
        app._signedMetaCache.seedRecord({
            scope: 'device',
            scope_id: 'dev-oneplus',
            field: 'name',
            value: 'OnePlus15',
            rev: 4,
            signer_fp: 'SHA256:oneplus',
            state: 'unverified',
            reason: 'no_tofu',
        });
        app.allDevices = [{
            id: 'dev-oneplus',
            name: 'OnePlus15',
            status: 'active',
            connected: true,
            client_version: '3.38.2',
        }];

        app.renderDeviceList();

        const marker = dom.window.document.querySelector('.device-name-unverified-help');
        expect(marker).not.toBeNull();
        expect(marker.querySelector('svg.unverified-badge-icon')).not.toBeNull();
        expect(marker.getAttribute('data-act')).toBe('device-unverified-info');
        const title = marker.getAttribute('title');
        expect(title).toContain("has not yet confirmed this machine's public key");
        expect(title).toContain('Open a terminal session');
    });

    it('unverified device name with bad signature shows distrust reason and re-sign advice', () => {
        const dom = new JSDOM('<!DOCTYPE html><div id="deviceList"></div>');
        vi.stubGlobal('document', dom.window.document);
        vi.stubGlobal('window', dom.window);
        const app = loadApp();
        app._signedMetaCache = new SignedMetaCache();
        app._signedMetaCache.seedRecord({
            scope: 'device',
            scope_id: 'dev-bad-sig',
            field: 'name',
            value: 'Suspect Name',
            rev: 4,
            signer_fp: 'SHA256:device',
            state: 'unverified',
            reason: 'bad_sig',
        });
        app.allDevices = [{
            id: 'dev-bad-sig',
            name: 'Fallback',
            status: 'active',
            connected: true,
            client_version: '3.38.2',
        }];

        app.renderDeviceList();

        const marker = dom.window.document.querySelector('.device-name-unverified-help');
        expect(marker).not.toBeNull();
        const title = marker.getAttribute('title');
        expect(title).toContain('signature check failed');
        expect(title).toContain('Do not trust this name');
        expect(title).toContain('Rename');
    });

    it('device signed-name seeding records no_tofu when signer has no local pubkey pin', async () => {
        vi.stubGlobal('window', {
            __omtSignedMeta: { verifyEntry: vi.fn(async () => true) },
        });
        const app = loadApp();
        app._signedMetaCache = new SignedMetaCache();
        app._tofuPubkey = vi.fn(async () => null);

        await app._seedDeviceSignedNames([{
            id: 'dev-1',
            signed_name: {
                value: 'OnePlus15',
                rev: 4,
                issued_at: 1_700_000_000,
                signer_fp: 'SHA256:device',
                sig_b64: b64(new Uint8Array(64).fill(7)),
            },
        }]);

        const got = app._signedMetaCache.lookup('device', 'dev-1', 'name');
        expect(got).toMatchObject({
            state: 'unverified',
            reason: 'no_tofu',
            value: 'OnePlus15',
        });
    });

    it('device signed-name seeding records bad_sig when verifier rejects signature', async () => {
        const verifyEntry = vi.fn(async () => false);
        vi.stubGlobal('window', {
            __omtSignedMeta: { verifyEntry },
        });
        const app = loadApp();
        app._signedMetaCache = new SignedMetaCache();
        app._tofuPubkey = vi.fn(async () => new Uint8Array(32));

        await app._seedDeviceSignedNames([{
            id: 'dev-1',
            signed_name: {
                value: 'OnePlus15',
                rev: 4,
                issued_at: 1_700_000_000,
                signer_fp: 'SHA256:device',
                sig_b64: b64(new Uint8Array(64).fill(7)),
            },
        }]);

        const got = app._signedMetaCache.lookup('device', 'dev-1', 'name');
        expect(got).toMatchObject({
            state: 'unverified',
            reason: 'bad_sig',
            value: 'OnePlus15',
        });
    });

    it('verifies signed_name.sig_b64 from /api/v1/devices when the omtc pubkey is pinned', async () => {
        const verifyEntry = vi.fn(async () => true);
        vi.stubGlobal('window', {
            __omtSignedMeta: { verifyEntry },
        });
        const app = loadApp();
        app._signedMetaCache = new SignedMetaCache();
        app._tofuPubkey = vi.fn(async () => new Uint8Array(32));

        await app._seedDeviceSignedNames([{
            id: 'dev-1',
            signed_name: {
                value: 'bt-wsl',
                rev: 3,
                issued_at: 1_700_000_000,
                signer_fp: 'SHA256:device',
                sig_b64: b64(new Uint8Array(64).fill(7)),
            },
        }]);

        const got = app._signedMetaCache.lookup('device', 'dev-1', 'name');
        expect(got).toMatchObject({
            value: 'bt-wsl',
            rev: 3,
            signer_fp: 'SHA256:device',
            state: 'verified',
        });
        expect(app._tofuPubkey).toHaveBeenCalledWith('SHA256:device');
        expect(verifyEntry).toHaveBeenCalledOnce();
    });
});
