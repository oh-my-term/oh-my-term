// Exposes the shared i18n module helpers to class-fragment test harnesses.
//
// TerminalApp fragments (files.js, e2e.js, ...) resolve translations through
// `globalThis.__omtI18n.omtModuleT(...)` — the same object the assembler
// installs on window in the built terminal.html. Standalone harnesses embed
// a single fragment, so the object is provided here once for every test.
import {
    createOmtI18n,
    escapeHtml,
    OMT_I18N_DICTIONARIES,
    omtFallbackT,
    omtModuleT,
    omtModuleTHtml,
} from '../../i18n.js';

globalThis.__omtI18n = {
    createOmtI18n,
    escapeHtml,
    OMT_I18N_DICTIONARIES,
    omtFallbackT,
    omtModuleT,
    omtModuleTHtml,
};

// jsdom does not always expose CSS.escape on the global a `new Function`
// harness sees; sessions.js/devices.js menu-anchor queries use it with a
// truthy guard, but the guard reads `CSS.escape` itself. Provide a
// conservative escaper so product code paths stay exercised.
if (typeof globalThis.CSS !== 'object' || !globalThis.CSS.escape) {
    globalThis.CSS = {
        escape: (s) => String(s).replace(/[^a-zA-Z0-9_-]/g, (c) => '\\' + c),
    };
}
