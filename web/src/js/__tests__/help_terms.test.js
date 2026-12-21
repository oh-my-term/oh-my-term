import { describe, it, expect } from 'vitest';
import { OMT_HELP_TERMS, searchHelpTerms } from '../help_terms.js';

describe('Help terminology data', () => {
    it('contains required terms', () => {
        const names = OMT_HELP_TERMS.map(t => t.term);
        for (const term of [
            'TOFU',
            'Device Fingerprint',
            'E2E Identity',
            'authorized_keys',
            'Known Hosts',
            'Session Key',
            'Reconnect Token',
            'Key Confirmation',
            'Release Manifest',
            'Setup Token',
            'PTY',
            'CDP',
            'Inputbox',
            'omtc slot bootstrap',
            'pty-holder',
            'Trusted Login Devices',
            'Trusted User Device',
            'omts',
            'omtc',
            'WebSocket Relay',
            'Fingerprint',
            'Takeover',
            'Remote Debug',
        ]) {
            expect(names).toContain(term);
        }
        expect(OMT_HELP_TERMS.length).toBeGreaterThanOrEqual(24);
    });

    it('keeps precise technical terms in English for Chinese mode', () => {
        for (const term of OMT_HELP_TERMS.filter(t => t.translateTerm === false)) {
            expect(term.note.zh).toContain('保留英文');
        }
    });

    it('searches English and Chinese text', () => {
        expect(searchHelpTerms(OMT_HELP_TERMS, 'tofu').map(t => t.term)).toContain('TOFU');
        expect(searchHelpTerms(OMT_HELP_TERMS, '身份信任码').map(t => t.term)).toContain('Device Fingerprint');
        expect(searchHelpTerms(OMT_HELP_TERMS, '设备指纹').map(t => t.term)).toContain('Device Fingerprint');
        expect(searchHelpTerms(OMT_HELP_TERMS, '远程调试').map(t => t.term)).toContain('Remote Debug');
        expect(searchHelpTerms(OMT_HELP_TERMS, 'takeover').map(t => t.term)).toContain('Takeover');
        expect(searchHelpTerms(OMT_HELP_TERMS, 'authorized_keys').map(t => t.term)).toContain('authorized_keys');
        expect(searchHelpTerms(OMT_HELP_TERMS, '会话密钥').map(t => t.term)).toContain('Session Key');
        expect(searchHelpTerms(OMT_HELP_TERMS, '发布清单').map(t => t.term)).toContain('Release Manifest');
    });
});
