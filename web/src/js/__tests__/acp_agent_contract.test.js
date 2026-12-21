// @vitest-environment jsdom
import fs from 'node:fs';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import {
    BUILTIN_ACP_AGENTS,
    makeAgentLogoSvg,
    renderAgentLogoHtml,
    resolveBuiltinAcpAgent,
} from '../acp_agents.js';
import { OMT_I18N_DICTIONARIES } from '../i18n.js';

const REPO_ROOT = path.resolve(import.meta.dirname, '../../../../');

describe('ACP built-in agent contract (Rust <-> JS parity & distinct icons)', () => {
    it('matches crates/omt-common/src/acp_agents.rs 1:1 with unique icons for every built-in agent', () => {
        const rustSrc = fs.readFileSync(path.join(REPO_ROOT, 'crates/omt-common/src/acp_agents.rs'), 'utf8');
        const rustSpecs = [];
        const re = /id:\s*"([^"]+)",\s*display_name:\s*"([^"]+)",\s*icon_key:\s*"([^"]+)"/g;
        let m;
        while ((m = re.exec(rustSrc)) !== null) {
            rustSpecs.push({ id: m[1], displayName: m[2], iconKey: m[3] });
        }
        expect(rustSpecs.length).toBeGreaterThanOrEqual(5);

        const jsIds = Object.keys(BUILTIN_ACP_AGENTS).sort();
        const rustIds = rustSpecs.map(s => s.id).sort();
        expect(jsIds).toEqual(rustIds);

        const iconKeys = new Set();
        const svgFingerprints = new Set();
        for (const spec of rustSpecs) {
            const jsSpec = BUILTIN_ACP_AGENTS[spec.id];
            expect(jsSpec).toBeDefined();
            expect(jsSpec.iconKey).toBe(spec.iconKey);
            expect(iconKeys.has(jsSpec.iconKey)).toBe(false);
            iconKeys.add(jsSpec.iconKey);

            const fp = JSON.stringify(jsSpec.svgPaths);
            expect(svgFingerprints.has(fp)).toBe(false);
            svgFingerprints.add(fp);

            const svg = makeAgentLogoSvg(document, spec.id, 15);
            expect(svg.getAttribute('data-agent-icon')).toBe(spec.iconKey);
            expect(svg.children.length).toBeGreaterThan(0);

            const html = renderAgentLogoHtml(spec.id, 13);
            expect(html).toContain(`data-agent-icon="${spec.iconKey}"`);
            expect(resolveBuiltinAcpAgent(spec.id)?.id).toBe(spec.id);
        }
        // Alias resolution
        expect(resolveBuiltinAcpAgent('agy')?.id).toBe('antigravity');
        expect(resolveBuiltinAcpAgent('claude-code')?.id).toBe('claude');
        expect(resolveBuiltinAcpAgent('qodercli')?.id).toBe('qoder');
        expect(resolveBuiltinAcpAgent('qcoder')?.id).toBe('qoder');
        // Codex uses its official blossom+prompt mark rather than a generic terminal box
        expect(BUILTIN_ACP_AGENTS.codex.svgPaths.some((p) => p.tag === 'rect')).toBe(false);
    });

    it('has complete en + zh translations for every _tr()/translate() key used in acp_view.js and acp_transcript.js', () => {
        const acpSrc = fs.readFileSync(path.join(REPO_ROOT, 'web/src/js/acp_view.js'), 'utf8')
            + '\n'
            + fs.readFileSync(path.join(REPO_ROOT, 'web/src/js/acp_transcript.js'), 'utf8');
        const keys = new Set();
        const re = /this\.(?:_tr|translate)\(\s*'([a-z0-9_]+)'/g;
        let m;
        while ((m = re.exec(acpSrc)) !== null) {
            keys.add(m[1]);
        }
        expect(keys.size).toBeGreaterThan(40);
        const flatDict = Object.assign({}, ...Object.values(OMT_I18N_DICTIONARIES));
        const missing = [];
        for (const key of keys) {
            const entry = flatDict[key];
            if (!entry || !entry.en || !entry.zh) {
                missing.push(key);
            }
        }
        expect(missing).toEqual([]);
    });
});
