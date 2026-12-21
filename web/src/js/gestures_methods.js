    // --- Two-finger touch gestures (scroll + pinch-zoom) ---
    initGestures() {
        const container = document.getElementById('terminal');
        if (!container) return;
        let state = null;

        const getTouches = (e) => {
            const rect = container.getBoundingClientRect();
            const out = [];
            for (let i = 0; i < Math.min(2, e.touches.length); i++) {
                out.push({
                    x: e.touches[i].clientX - rect.left,
                    y: e.touches[i].clientY - rect.top,
                });
            }
            return out;
        };

        const classify = (sp, cp, lh) => {
            const fn = window.__omtGestures && window.__omtGestures.classifyTwoFinger;
            return fn ? fn(sp, cp, lh) : { mode: 'pending' };
        };

        const start = (e) => {
            if (e.touches.length !== 2) { state = null; return; }
            const pts = getTouches(e);
            const { fontSize } = this._readFontSettings();
            const lineHeight = fontSize * 1.2;
            state = {
                startPts: pts,
                startFontSize: fontSize,
                lineHeight,
                committedMode: 'pending',
                lastScale: 1,
                gestureStartedAt: Date.now(),
            };
            e.preventDefault();
            e.stopPropagation();
        };

        const move = (e) => {
            if (!state || e.touches.length !== 2) return;
            const pts = getTouches(e);
            const result = classify(state.startPts, pts, state.lineHeight);
            if (result.mode === 'pending') { e.preventDefault(); e.stopPropagation(); return; }

            // Allow the committed mode to change during the first ~150ms so a
            // stray pinch-then-scroll hand-off doesn't lock the gesture into
            // the wrong mode (spec §4.6 / item 6).
            if (result.mode !== 'pending' &&
                (state.committedMode === 'pending' ||
                 Date.now() - state.gestureStartedAt < 150)) {
                state.committedMode = result.mode;
            }

            if (state.committedMode === 'scroll' && result.mode === 'scroll') {
                const entry = this.currentSessionId && this.terminals[this.currentSessionId];
                const activeTerm = entry && entry.term;
                if (activeTerm && entry.scrollState) {
                    try {
                        entry.scrollState.scrollLines(activeTerm, result.scrollLines);
                        // Rebase start so subsequent frames produce incremental deltas.
                        // (Zoom, by contrast, always multiplies the initial startFontSize.)
                        state.startPts = pts;
                    } catch (ex) {}
                }
            } else if (state.committedMode === 'zoom' && result.mode === 'zoom') {
                const newSize = Math.max(10, Math.min(24, Math.round(state.startFontSize * result.scale)));
                state.lastScale = result.scale;
                for (const sid of Object.keys(this.terminals || {})) {
                    const entry = this.terminals[sid];
                    if (!entry || !entry.term) continue;
                    try {
                        entry.term.options.fontSize = newSize;
                        this._requestTerminalFit(sid, 'pinch-zoom');
                    } catch (ex) {}
                }
            }

            e.preventDefault();
            e.stopPropagation();
        };

        const end = (e) => {
            if (!state) return;
            if (state.committedMode === 'zoom') {
                const finalSize = Math.max(10, Math.min(24, Math.round(state.startFontSize * state.lastScale)));
                this._writeFontSettings({ fontSize: finalSize });
            } else if (state.committedMode === 'scroll') {
                try { this.sendResize(); } catch (ex) {}
            }
            state = null;
        };

        container.addEventListener('touchstart', start, { passive: false, capture: true });
        container.addEventListener('touchmove', move, { passive: false, capture: true });
        container.addEventListener('touchend', end, { passive: false, capture: true });
        container.addEventListener('touchcancel', end, { passive: false, capture: true });
    }
