export function buildTerminalDebugSnapshot(app, sessionId) {
    const sid = sessionId || app?.currentSessionId;
    const entry = app?.terminals?.[sid];
    const term = entry?.term;
    const viewport = entry?.el?.querySelector?.('.xterm-viewport');
    const visibleRows = [...(entry?.el?.querySelectorAll?.('.xterm:not(.replay-shield) .xterm-rows > div') || [])]
        .map((row, domIndex) => ({ domIndex, text: row.textContent }));
    const buffer = term?.buffer?.active;
    const bufferRows = [];
    if (buffer && Number.isFinite(buffer.viewportY) && Number.isFinite(term?.rows)) {
        for (let i = 0; i < term.rows; i += 1) {
            const bufferIndex = buffer.viewportY + i;
            bufferRows.push({
                bufferIndex,
                text: buffer.getLine(bufferIndex)?.translateToString(true) || '',
            });
        }
    }
    return {
        sessionId: entry?.sessionId,
        renderer: entry?.rendererKind,
        phase: entry?.snapshotReplay?.phase,
        autoFollow: entry?.scrollState?.autoFollow,
        cols: term?.cols,
        rowsCount: term?.rows,
        viewportY: buffer?.viewportY,
        baseY: buffer?.baseY,
        viewportScrollTop: viewport?.scrollTop,
        visibleRows,
        bufferRows,
    };
}

export function installTerminalDebugSnapshot({ target, app }) {
    target.__omtTermDebugSnapshot = (sessionId) => buildTerminalDebugSnapshot(app, sessionId);
}
