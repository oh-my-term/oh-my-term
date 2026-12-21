// Pure helpers for the shared OS glyphs (Devices tab rows + new-session
// picker). Lives in its own file because dialog.js / devices.js are wrapped
// into the TerminalApp class body at assembly time (Makefile), which would
// make top-level function declarations invalid there.
// Exposed via window.__omtOsIcons — see Makefile registration.
//
// The glyph BODIES live once in body.html's inline SVG sprite
// (#omt-os-icon-<kind>) so a device-list rebuild (5s poll) doesn't inline a
// multi-KB path per row. The wrapper below only emits a <use> reference.
// Glyphs are single-color: CSS paints them via currentColor — palette in
// styles.css (.conn-os-icon-*). Linux/Apple marks: Simple Icons (CC0);
// Windows: flat four-pane drawn in-repo (Simple Icons dropped MS marks).

export function omtOsKind(clientOs) {
    const os = String(clientOs || '').trim().toLowerCase();
    if (/^(windows|win|win32|win64|mswin)/.test(os)) return 'windows';
    if (/^(darwin|mac|macos|osx)/.test(os)) return 'mac';
    if (/^(linux|ubuntu|debian|fedora|arch)/.test(os)) return 'linux';
    return 'unknown';
}

// `label` must already be HTML-attribute-escaped by the caller
// (this.escAttr) — this module stays DOM-agnostic like the other helpers.
export function omtOsIconSvg(kind, label) {
    const kindId = ['windows', 'mac', 'linux', 'unknown'].indexOf(kind) !== -1
        ? kind : 'unknown';
    const aria = label ? ` aria-label="${label}"` : '';
    return `<span class="conn-os-icon conn-os-icon-${kindId}" role="img"${aria}><svg viewBox="0 0 24 24" aria-hidden="true" focusable="false"><use href="#omt-os-icon-${kindId}"></use></svg></span>`;
}
