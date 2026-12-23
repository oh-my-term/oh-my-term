import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { JSDOM } from 'jsdom';

// Commands, paths, hosts and user names are case-sensitive literals. Mobile
// keyboards capitalise the first letter and autocorrect words unless told
// not to, turning `zsh` into `Zsh` or `root` into `Root`.
const body = JSDOM.fragment(readFileSync(fileURLToPath(new URL('../../body.html', import.meta.url)), 'utf8'));
const LITERAL_INPUTS = [
    'newCmd', 'newArgs', 'newCwd', 'newAcpCwd',
    'sshHost', 'sshUser', 'sshJumpHost', 'sshJumpUser',
    'setupDirectAddr', 'setupDirectDerpSni', 'setupDirectListen',
    'filePathInput',
];

describe('literal text inputs', () => {
    it.each(LITERAL_INPUTS)('#%s turns off capitalisation, autocorrect and spellcheck', (id) => {
        const input = body.querySelector('#' + id);
        expect(input, id).not.toBeNull();
        expect(input.getAttribute('autocapitalize')).toBe('off');
        expect(input.getAttribute('spellcheck')).toBe('false');
        expect(input.getAttribute('autocomplete')).toBe('off');
    });

    it.each(LITERAL_INPUTS.filter(id => id !== 'filePathInput'))('#%s turns off iOS autocorrect', (id) => {
        expect(body.querySelector('#' + id).getAttribute('autocorrect')).toBe('off');
    });
});
