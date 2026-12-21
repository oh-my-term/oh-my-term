import { JSDOM } from 'jsdom';
import { webcrypto } from 'node:crypto';
import { onTestFinished } from 'vitest';
import * as errorCodes from '../../error_codes.js';
import * as osIcons from '../../os_icons.js';
import * as pasteFile from '../../paste_file.js';
import { readSource } from './source.js';

const body = readSource('body.html');
const i18nSource = `${readSource('js/i18n.js').replace(/^export /gm, '')}
    window.__omtI18n = { createOmtI18n, escapeHtml, OMT_I18N_DICTIONARIES, omtFallbackT, omtModuleT, omtModuleTHtml };
`;
const assembly = readSource('../../Makefile').match(/class TerminalApp \{\\n';([\s\S]+?)printf '\}\\n';/);
const fragments = [...assembly[1].matchAll(/cat \$\(JS_DIR\)\/(\w+\.js);/g)]
    .map(([, file]) => readSource(`js/${file}`)).join('\n');
const appSource = `
    ${readSource('js/stall_detector.js')}
    return class TerminalApp { ${fragments} };
`;
let protocolSource;

function fetchFromDom(url, { signal, ...options } = {}) {
    if (!signal) return fetch(url, options);
    const request = new AbortController();
    const cancel = () => request.abort(signal.reason);
    if (signal.aborted) cancel();
    else signal.addEventListener('abort', cancel, { once: true });
    return fetch(url, { ...options, signal: request.signal });
}

export function appDom(serverUrl, { token, lang = 'en', wire = false, ...options } = {}) {
    const { window } = new JSDOM(body, { url: 'https://omta.example/', runScripts: 'outside-only' });
    onTestFinished(() => window.close());
    Object.assign(window, {
        __omtErrorCodes: errorCodes.OMT_ERROR_CODES,
        __omtErrorLookup: errorCodes,
        __omtOsIcons: osIcons,
        __omtPasteFile: pasteFile,
    });
    window.eval(i18nSource);
    window.eval(readSource('js/dropdown.js'));
    window.localStorage.setItem('omt_lang', lang);
    if (serverUrl) window.localStorage.setItem('omt_server_url', serverUrl);
    if (token) window.localStorage.setItem('omt_jwt_token', token);
    if (wire) protocolSource ??= readSource('js/proto_gen.js') + '\n' + readSource('js/lz4.js');
    const source = wire ? protocolSource + '\n' + appSource : appSource;
    const App = new window.Function('fetch', 'Headers', 'Response', 'crypto', source)(
        fetchFromDom, Headers, Response, webcrypto,
    );
    const app = new App(options);
    app._installDataActDelegation();
    return { app, window, document: window.document };
}
