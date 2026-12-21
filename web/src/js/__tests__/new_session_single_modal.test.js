import { describe, it, expect } from 'vitest';
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { sessionHttp } from './helpers/session_http.js';
import { readSource } from './helpers/source.js';

describe('Single New-Terminal-Session modal (spec item #9)', () => {
    it('only #newSessionModal exists as a session-launch overlay', () => {
        const offenders = [];
        const entries = readdirSync(join(import.meta.dirname, '../..'), { recursive: true, withFileTypes: true });
        for (const entry of entries) {
            if (!entry.isFile() || !/\.(html|js)$/.test(entry.name)) continue;
            const f = join(entry.parentPath, entry.name);
            if (/[\\/](?:__tests__|node_modules)[\\/]/.test(f)) continue;
            const content = readFileSync(f, 'utf-8');
            const re = /id\s*=\s*"(quickSessionModal|deviceSessionModal|connectSessionModal)"/gi;
            const hits = [...content.matchAll(re)].map(m => m[1]);
            if (hits.length > 0) offenders.push({ file: f, ids: hits });
        }
        expect(offenders).toEqual([]);
    });

    it('opens parameters for the exact device and its freshest connection on mobile', async () => {
        const { app, document } = await sessionHttp([
            { device_id: 'dev-10', client_key: 'prefix' },
            { device_id: 'dev-1', client_key: 'old', last_seen_at: '2026-01-10' },
            { device_id: 'dev-1', client_key: 'fresh', last_seen_at: '2026-05-31' },
        ]);
        app.isMobile = true;
        app._deviceContextId = 'dev-1';
        const item = document.createElement('button');
        item.dataset.act = 'ctx-device-new-session';
        document.body.appendChild(item);
        item.click();
        await expect.poll(() => document.getElementById('newDeviceId').value).toBe('dev-1:fresh');
        expect(document.getElementById('newSessionKind').value).toBe('terminal');
        expect(document.getElementById('tabSessions').classList.contains('tab-active')).toBe(true);
        expect(document.getElementById('newSessionModal').dataset.mobileStep).toBe('params');
        expect(document.getElementById('newDeviceId').value).toBe('dev-1:fresh');
    });

    it('body.html has exactly one session-launch modal', () => {
        const html = readSource('body.html');
        expect(html.match(/\bid\s*=\s*["']newSessionModal["']/gi)).toHaveLength(1);
    });

    it('new sessions default their group to the selected device name', async () => {
        const { app, document } = await sessionHttp([
            { device_id: 'd1', client_key: 'c1', device_name: 'Alpha' },
            { device_id: 'd2', client_key: 'c2', device_name: 'Beta' },
        ]);
        await app.openNewSessionDialog('d2');
        const group = document.getElementById('newGroupName');
        expect(group.value).toBe('Beta');
        document.querySelector('[data-val="d1:c1"]').click();
        expect(group.value).toBe('Alpha');
    });
});
