import { describe, it, expect, vi, afterEach } from 'vitest';
import { readSource } from './helpers/source.js';

const src = readSource('js/sessions.js');

afterEach(() => {
    vi.unstubAllGlobals();
});

function loadApp() {
    const harnessSrc = `
        class Harness {
            ${src}
        }
        return new Harness();
    `;
    const app = new Function(harnessSrc)();
    app.hideContextMenu = vi.fn();
    app.showPrompt = vi.fn(async () => 'renamed');
    app.showMessage = vi.fn();
    app.fetchSessions = vi.fn();
    app.setSessionLabel = vi.fn();
    app.isRenameIntentReady = vi.fn(() => true);
    app.contextSessionId = 'sess-1';
    app.currentSessionId = 'sess-1';
    app.sessions = [{ id: 'sess-1', name: 'old' }];
    // renameSession's attach gate calls _isSessionAttached, which reads
    // this.terminals[sessionId] — the bare fragment class has no field
    // initializers, so the harness must provide the map itself.
    app.terminals = {};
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

describe('renameSession uses signed POST endpoint', () => {
    it('calls POST /api/v1/terminal/sessions/:id/rename (not legacy PATCH)', () => {
        const start = src.indexOf('async _submitSessionRename(');
        expect(start).toBeGreaterThan(-1);
        const end = src.indexOf('\n    }', start);
        expect(end).toBeGreaterThan(start);
        const body = src.slice(start, end);
        // Positive: POST + new endpoint suffix.
        expect(body).toMatch(/['"`]POST['"`]/);
        expect(body).toContain('/api/v1/terminal/sessions/');
        expect(body).toContain('/rename');
        // Negative: must NOT still PATCH the bare session resource with a name
        // (the legacy unsigned path was removed; PATCH now only accepts
        // group_name and returns 410 if name is passed).
        expect(body).not.toMatch(/['"`]PATCH['"`][^}]*name:/);
    });

    it('retries once with stored_rev when omts reports stale_rev', async () => {
        vi.stubGlobal('document', { title: '' });
        const app = loadApp();
        let postCount = 0;
        app.api = vi.fn(async (method, path, body) => {
            if (method === 'GET' && path === '/api/v1/terminal/sessions') return [];
            expect(method).toBe('POST');
            expect(path).toBe('/api/v1/terminal/sessions/sess-1/rename');
            postCount += 1;
            if (postCount === 1) {
                expect(body.intent_b64).toBe('intent-at-rev-0');
                throw new Error('{"error":"signed_meta rejected: [SignedMetaRejection { scope: \\"session\\", scope_id: \\"sess-1\\", field: \\"name\\", reason: \\"stale_rev\\", stored_rev: 1 }]"}');
            }
            expect(body.intent_b64).toBe('intent-at-rev-1');
            return { status: 'renamed' };
        });

        await app.renameSession();

        expect(postCount).toBe(2);
        expect(app._buildSignedRenameIntent.mock.calls.map(call => call[3])).toEqual([0, 1]);
        expect(app.fetchSessions).toHaveBeenCalledOnce();
        expect(app.showMessage).not.toHaveBeenCalled();
    });

    it('refreshes signed_name rev before signing after a page reload', async () => {
        vi.stubGlobal('document', { title: '' });
        const app = loadApp();
        app._signedMetaCache.lookup = vi.fn(() => (
            app._cacheRev > 0 ? { rev: app._cacheRev } : null
        ));
        let postCount = 0;
        app.api = vi.fn(async (method, path, body) => {
            if (method === 'GET' && path === '/api/v1/terminal/sessions') {
                return [{
                    id: 'sess-1',
                    name: 'old',
                    signed_name: { value: 'old', rev: 4, signer_fp: 'SHA256:aa' },
                }];
            }
            if (method === 'POST') {
                postCount += 1;
                expect(body.intent_b64).toBe('intent-at-rev-4');
                return { status: 'renamed' };
            }
            throw new Error(`unexpected ${method} ${path}`);
        });

        await app.renameSession();

        expect(app.api.mock.calls[0].slice(0, 2)).toEqual(['GET', '/api/v1/terminal/sessions']);
        expect(app._buildSignedRenameIntent).toHaveBeenCalledWith('session', 'sess-1', 'renamed', 4);
        expect(postCount).toBe(1);
        expect(app.showMessage).not.toHaveBeenCalled();
    });

    it('retries using rawMessage when api localizes the stale_rev error', async () => {
        vi.stubGlobal('document', { title: '' });
        const app = loadApp();
        let postCount = 0;
        app.api = vi.fn(async (method, path, body) => {
            if (method === 'GET' && path === '/api/v1/terminal/sessions') return [];
            postCount += 1;
            if (postCount === 1) {
                expect(body.intent_b64).toBe('intent-at-rev-0');
                const err = new Error('签名元数据版本过旧。请刷新后重试。');
                err.status = 409;
                err.backendCode = 'stale_revision';
                err.rawMessage = '{"error":"signed_meta rejected: [SignedMetaRejection { scope: \\"session\\", scope_id: \\"sess-1\\", field: \\"name\\", reason: \\"stale_rev\\", stored_rev: 3 }]"}';
                throw err;
            }
            expect(body.intent_b64).toBe('intent-at-rev-3');
            return { status: 'renamed' };
        });

        await app.renameSession();

        expect(postCount).toBe(2);
        expect(app._buildSignedRenameIntent.mock.calls.map(call => call[3])).toEqual([0, 3]);
        expect(app.fetchSessions).toHaveBeenCalledOnce();
        expect(app.showMessage).not.toHaveBeenCalled();
    });
});
