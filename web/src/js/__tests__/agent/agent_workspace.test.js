import { describe, it, expect } from 'vitest';
import {
    parseSkillDoc, fsRead, fsList, resolveWorkspace, loadWorkspaceContext, encodeText,
} from '../../agent/workspace.js';

function b64(text) {
    return Buffer.from(String(text), 'utf-8').toString('base64');
}

describe('parseSkillDoc', () => {
    it('parses frontmatter name/description and keeps the body', () => {
        const doc = parseSkillDoc('---\nname: pve-harden\ndescription: Harden a PVE host after a scan\n---\n\n## Steps\n1. apply fixes');
        expect(doc.name).toBe('pve-harden');
        expect(doc.description).toContain('Harden');
        expect(doc.body).toContain('## Steps');
    });

    it('returns null without usable frontmatter', () => {
        expect(parseSkillDoc('no frontmatter at all')).toBeNull();
        expect(parseSkillDoc('---\nname: x\n---\nbody without description')).toBeNull();
    });

    it('caps name/description lengths', () => {
        const doc = parseSkillDoc('---\nname: ' + 'a'.repeat(100) + '\ndescription: ' + 'd'.repeat(900) + '\n---\nbody');
        expect(doc.name.length).toBeLessThanOrEqual(64);
        expect(doc.description.length).toBeLessThanOrEqual(500);
    });
});

describe('fs bridge', () => {
    it('fsRead decodes base64 payloads and surfaces native errors', async () => {
        const okInvoke = async () => ({ data_b64: b64('hello 世界') });
        expect(await fsRead(okInvoke, 'r1', 'a.txt')).toBe('hello 世界');
        const badInvoke = async () => ({ error: 'path escapes root' });
        await expect(fsRead(badInvoke, 'r1', '../etc/passwd')).rejects.toThrow(/escapes root/);
    });

    it('fsList returns entries and rejects error payloads', async () => {
        const invoke = async (cmd, args) => {
            expect(cmd).toBe('agent_fs_list');
            expect(args.rel_path).toBe('.agents/skills');
            // Native shape: a BARE Vec<FsListEntry> (real-device lesson —
            // the wrapped {entries} form is what broke fs on real shells).
            return [{ name: 'pve-harden', is_dir: true, size: 0 }];
        };
        expect((await fsList(invoke, 'r1', '.agents/skills'))[0].name).toBe('pve-harden');
        await expect(fsList(async () => ({ error: 'nope' }), 'r1', '')).rejects.toThrow('agent_fs_list');
    });

    it('resolveWorkspace picks the first read_write grant and caches on state', async () => {
        let calls = 0;
        const invoke = async () => {
            calls += 1;
            // Native shape: a BARE Vec<FsGrantInfo> — res.grants is always
            // undefined on a real shell (this exact bug shipped in P2).
            return [
                { root_id: 'ro', path: '/tmp/ro', mode: 'read' },
                { root_id: 'rw', path: '/tmp/ws', mode: 'read_write' },
            ];
        };
        const state = {};
        const ws = await resolveWorkspace(invoke, state);
        expect(ws).toEqual({ root_id: 'rw', path: '/tmp/ws', mode: 'read_write' });
        await resolveWorkspace(invoke, state); // cached
        expect(calls).toBe(1);
    });

    it('resolveWorkspace uses the first read grant by path when no read_write exists', async () => {
        const invoke = async () => [
            { root_id: 'ro-z', path: '/tmp/z', mode: 'read' },
            { root_id: 'ro-a', path: '/tmp/a', mode: 'read' },
        ];
        expect(await resolveWorkspace(invoke, null)).toEqual({
            root_id: 'ro-a', path: '/tmp/a', mode: 'read',
        });
    });

    it('resolveWorkspace returns null without any grants', async () => {
        const invoke = async () => [];
        expect(await resolveWorkspace(invoke, null)).toBeNull();
    });
});

describe('loadWorkspaceContext (system-prompt layer 1)', () => {
    function fakeInvoke() {
        return async (cmd, args) => {
            if (cmd === 'agent_fs_grant_list') {
                return [{ root_id: 'rw', path: '/ws', mode: 'read_write' }];
            }
            if (cmd === 'agent_fs_read') {
                if (args.rel_path === 'AGENTS.md') return { data_b64: b64('# Team workspace\nbe careful') };
                if (args.rel_path === '.agents/skills/harden/SKILL.md') {
                    return { data_b64: b64('---\nname: harden\ndescription: harden hosts\n---\nsteps…') };
                }
                return { error: 'not found' };
            }
            if (cmd === 'agent_fs_list') {
                if (args.rel_path === '.agents/skills') {
                    return [
                        { name: 'harden', is_dir: true, size: 0 },
                        { name: 'notes.txt', is_dir: false, size: 5 },
                    ];
                }
                return { error: 'not found' };
            }
            return { error: 'unknown command' };
        };
    }

    it('collects workspace path, AGENTS.md and skill frontmatters', async () => {
        const ctx = await loadWorkspaceContext(fakeInvoke());
        expect(ctx.workspace.path).toBe('/ws');
        expect(ctx.agents_md).toContain('Team workspace');
        expect(ctx.skills).toEqual([{ name: 'harden', description: 'harden hosts' }]);
    });

    it('degrades gracefully without a workspace', async () => {
        const invoke = async () => ([]);
        const ctx = await loadWorkspaceContext(invoke);
        expect(ctx.workspace).toBeNull();
        expect(ctx.skills).toEqual([]);
        expect(ctx.agents_md).toBeNull();
    });

    it('encodeText is UTF-8 safe base64', () => {
        expect(encodeText('a')).toBe('YQ==');
        expect(encodeText('中')).toBe(Buffer.from('中', 'utf-8').toString('base64'));
    });
});
