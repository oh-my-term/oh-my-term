// Compile-time-pinned allow-list of project-operated code distribution hosts.
// Adding a new host requires a code change and release (spec §6.4).
// Each entry MUST be a lowercase origin string (scheme://host[:port]) with no
// path and no trailing slash. The JS bundle compares window.location.origin
// against these entries verbatim.
(function() {
    const hosts = [
        'https://app.omt.xxx',
    ];
    // Expose for standalone loading in tests AND for use inside TerminalApp
    // after the bundle is concatenated by `make assemble`.
    if (typeof globalThis !== 'undefined') {
        globalThis.VERIFIED_CODE_HOSTS = hosts;
    }
})();
