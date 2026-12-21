import { webcrypto } from 'node:crypto';
import { beforeAll, afterAll, vi } from 'vitest';
import { fragmentClass, readSource } from './source.js';

// jsdom has localStorage and DOM events. Plugin and MCP fingerprints need real SHA-256.
export function setupAgentPanel() {
    beforeAll(() => vi.stubGlobal('crypto', webcrypto));
    afterAll(() => vi.unstubAllGlobals());

    return class PanelApp extends fragmentClass(readSource('js/agent_panel.js')) {
        // Echo both the key and its data. A bare key would trigger the English fallback.
        t(key, vars = {}) {
            return '<' + key + '>' + Object.entries(vars).map(([k, v]) => '|' + k + '=' + String(v)).join('');
        }
    };
}
