import { describe, it, expect, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const devicesSource = readSource('js/devices.js');

function loadApp() {
    const src = `
        class Harness {
            escHtml(s) { return String(s); }
            escAttr(s) { return String(s); }
            showMessage() {}
            ${devicesSource}
        }
        return new Harness();
    `;
    const app = new Function(src)();
    app.renderDeviceList = vi.fn();
    app.showPrompt = vi.fn(async () => 'next-name');
    app.showMessage = vi.fn();
    app.isRenameIntentReady = vi.fn(() => true);
    app._cacheRev = 0;
    app._signedMetaCache = {
        lookup: vi.fn(() => ({ rev: app._cacheRev })),
        seedRecord: vi.fn((record) => {
            app._cacheRev = Number(record.rev);
            return true;
        }),
    };
    app._buildSignedRenameIntent = vi.fn(async (_scope, _id, _value, priorRev) => {
        return `intent-at-rev-${priorRev}`;
    });
    return app;
}

describe('renameDevice signed-name rev refresh', () => {
    it('refreshes /api/v1/devices before signing so reconnects use the stored rev', async () => {
        const app = loadApp();
        app.api = vi.fn(async (method, path) => {
            if (method === 'GET' && path === '/api/v1/devices') {
                return {
                    devices: [{
                        id: 'dev-1',
                        name: 'old',
                        signed_name: { value: 'old', rev: 1, signer_fp: 'SHA256:aa' },
                    }],
                };
            }
            if (method === 'POST') return { ok: true };
            throw new Error(`unexpected ${method} ${path}`);
        });

        await app.renameDevice('dev-1', 'old');

        expect(app._buildSignedRenameIntent).toHaveBeenCalledWith('device', 'dev-1', 'next-name', 1);
        const post = app.api.mock.calls.find(([method]) => method === 'POST');
        expect(post[2].intent_b64).toBe('intent-at-rev-1');
    });

    it('refreshes revs and retries once when omts reports stale_rev', async () => {
        const app = loadApp();
        let getCount = 0;
        let postCount = 0;
        app.api = vi.fn(async (method, path) => {
            if (method === 'GET' && path === '/api/v1/devices') {
                getCount += 1;
                const rev = getCount === 1 ? 1 : 2;
                return {
                    devices: [{
                        id: 'dev-1',
                        name: 'old',
                        signed_name: { value: 'old', rev, signer_fp: 'SHA256:aa' },
                    }],
                };
            }
            if (method === 'POST') {
                postCount += 1;
                if (postCount === 1) {
                    throw new Error('{"error":"signed_meta rejected: stale_rev stored_rev: 2"}');
                }
                return { ok: true };
            }
            throw new Error(`unexpected ${method} ${path}`);
        });

        await app.renameDevice('dev-1', 'old');

        expect(app._buildSignedRenameIntent.mock.calls.map(call => call[3])).toEqual([1, 2]);
        expect(postCount).toBe(2);
        expect(app.showMessage).not.toHaveBeenCalled();
    });

    it('retries when api localizes stale_rev but keeps rawMessage', async () => {
        const app = loadApp();
        let getCount = 0;
        let postCount = 0;
        app.api = vi.fn(async (method, path) => {
            if (method === 'GET' && path === '/api/v1/devices') {
                getCount += 1;
                const rev = getCount === 1 ? 1 : 3;
                return {
                    devices: [{
                        id: 'dev-1',
                        name: 'old',
                        signed_name: { value: 'old', rev, signer_fp: 'SHA256:aa' },
                    }],
                };
            }
            if (method === 'POST') {
                postCount += 1;
                if (postCount === 1) {
                    const err = new Error('签名元数据版本过旧。请刷新后重试。');
                    err.status = 409;
                    err.backendCode = 'stale_revision';
                    err.rawMessage = '{"error":"signed_meta rejected: stale_rev stored_rev: 3"}';
                    throw err;
                }
                return { ok: true };
            }
            throw new Error(`unexpected ${method} ${path}`);
        });

        await app.renameDevice('dev-1', 'old');

        expect(app._buildSignedRenameIntent.mock.calls.map(call => call[3])).toEqual([1, 3]);
        expect(postCount).toBe(2);
        expect(app.showMessage).not.toHaveBeenCalled();
    });

    it('still sends a signed rename when an unverified device name is submitted unchanged', async () => {
        const app = loadApp();
        app.showPrompt = vi.fn(async () => 'old');
        app._signedMetaCache.lookup = vi.fn(() => ({
            value: 'old',
            rev: 4,
            signer_fp: 'SHA256:aa',
            state: 'unverified',
        }));
        let postedBody = null;
        app.api = vi.fn(async (method, path, body) => {
            if (method === 'GET' && path === '/api/v1/devices') {
                return {
                    devices: [{
                        id: 'dev-1',
                        name: 'old',
                        signed_name: { value: 'old', rev: 4, signer_fp: 'SHA256:aa' },
                    }],
                };
            }
            if (method === 'POST') {
                postedBody = body;
                return { ok: true };
            }
            throw new Error(`unexpected ${method} ${path}`);
        });

        await app.renameDevice('dev-1', 'old');

        expect(app._buildSignedRenameIntent).toHaveBeenCalledWith('device', 'dev-1', 'old', 4);
        expect(postedBody).toMatchObject({
            name: 'old',
            intent_b64: 'intent-at-rev-4',
        });
    });
});
