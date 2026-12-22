
    // --- iOS omtn trackpad input (codex v3 A+C, real-data rework) ---
    // Field state across 4.3.30→4.3.32 and the 2026-11-12 real-device dump
    // (214 events, /tmp/omtc/exampleuser/omt-wheel-*.json):
    //  - every trackpad wheel REACHES the page JS, fully cancelable, with
    //    real deltas — the JS layer has full control;
    //  - but WKWebView ships RAW deltas: small drags arrive as dy=0..3 px
    //    per event with NO acceleration curve. Chrome amplifies the same
    //    physical gesture by an order of magnitude and adds momentum —
    //    which is why the same page feels native in Chrome and "dead" in
    //    the shell. This also retro-explains 4.3.31's "large flicks
    //    scroll, small drags don't".
    // So the takeover layer now owns the whole scroll feel:
    //  (A) root overscroll back to auto (WebKit #258016 family);
    //  (C) cancel every trusted wheel synchronously from event #1, then:
    //      - session list / plain scrollables: scrollTop += dy*GAIN;
    //      - terminal (normal buffer, no mouse reporting): scrollLines
    //        with pixel remainder, stopPropagation so xterm's own 1-px
    //        path does not double-apply;
    //      - alternate screen / mouse reporting: leave xterm's input
    //        dispatch untouched (arrow keys / mouse reports);
    //      - media preview: keep its own wheel behavior (files.js zoom);
    //  (M) momentum: when the event stream goes idle the last velocity
    //      keeps scrolling with exponential decay, like every native
    //      scroller on the platform. Scope: iOS omtn shell only.
    installIosTrackpadInput() {
        const si = this._shellInfo;
        if (!si || si.mobile_shell !== true || si.platform !== 'ios') return;
        if (this._iosTrackpadInputInstalled) return;
        this._iosTrackpadInputInstalled = true;

        const GAIN = 4;               // raw dy 0-3 px/event (measured) × 4 ≈ Chrome feel
        const MOMENTUM_DECAY = 0.92;  // per animation frame
        const MOMENTUM_STOP_PX = 0.4;
        const IDLE_MS = 80;           // event silence ⇒ gesture ended, start momentum

        try {
            document.documentElement.style.overscrollBehavior = 'auto';
        } catch (_) {}

        this._iosWheelTakeover = true;
        const ring = [];
        window.__omtWheelDiag = {
            dump: () => ring.slice(-60),
            clear: () => { ring.length = 0; },
        };
        window.__omtDiagSources = window.__omtDiagSources || {};
        window.__omtDiagSources.wheel = () => {
            const env = {};
            try {
                const meta = document.querySelector('meta[name="viewport"]');
                env.viewport = meta ? meta.content : null;
                env.rootOverscroll =
                    getComputedStyle(document.documentElement).overscrollBehavior || null;
                env.webAssets = (typeof window.__OMT_WEB_ASSETS_VERSION__ === 'string'
                    ? window.__OMT_WEB_ASSETS_VERSION__ : null);
                env.takeover = this._iosWheelTakeover === true;
                env.gain = GAIN;
                env.path = location.pathname;
                try {
                    env.orient = (screen.orientation && screen.orientation.type)
                        || (window.innerWidth > window.innerHeight ? 'landscape?' : 'portrait?');
                    env.orientAngle = screen.orientation ? screen.orientation.angle : null;
                    env.vp = window.innerWidth + 'x' + window.innerHeight;
                    env.dpr = window.devicePixelRatio;
                } catch (_) {}
            } catch (_) {}
            return { v: 2, ts: Date.now(), env, entries: ring.slice() };
        };

        const entryAt = (target) => {
            for (const sid of Object.keys(this.terminals || {})) {
                const entry = this.terminals[sid];
                if (entry && entry.term && entry.term.element
                    && entry.term.element.contains(target)) {
                    return entry;
                }
            }
            return null;
        };

        const findScrollable = (target) => {
            for (let n = target; n && n !== document.documentElement; n = n.parentElement) {
                const cs = window.getComputedStyle(n);
                if ((cs.overflowY === 'auto' || cs.overflowY === 'scroll')
                    && n.scrollHeight > n.clientHeight + 1) {
                    return n;
                }
                if (n.classList?.contains('acp-popup')) break;
            }
            return null;
        };

        // ---- scroll targets: one applyDelta(dy-px) per kind, clamped ----
        // Sub-pixel accumulation lives on the node (WeakMap): re-basing on
        // the INTEGER scrollTop every event silently ate same-sign deltas
        // (+0.4 → 100, -0.4 → 99) — a systematic direction bias that read
        // as "scroll direction is random" (codex axis round, 147/147 dump
        // positions predicted by floor(scrollTop + dy·gain); fixed 2026-11-13).
        // codex trackpad round 2 (2026-11-13): the remainder itself had two
        // verified defects — (a) out-of-bounds distance was kept as remainder
        // (wanted - next WITHOUT clamping wanted), so after an edge hit the
        // reverse direction repaid up to ~100 events of debt before moving,
        // and a later size change could dump that debt as real displacement;
        // (b) the REQUESTED scrollTop was recorded as lastSet instead of the
        // read-back, so a coerced write mis-flagged the next event as
        // external movement. Both fixed here; this does NOT claim to fix the
        // one-directional field report — the dx/dy axis question needs
        // tagged dumps from the device (tmp/trackpad-followup/codex-report).
        let nodeRemainders = new WeakMap();
        const nodeTarget = (node) => ({
            kind: 'node',
            node,
            apply: (dy) => {
                // External movement (touch scroll, programmatic settle)
                // invalidates the leftover fraction — rebase instead of
                // stacking a stale remainder onto a moved list.
                if (node.__omtWheelLastSet !== undefined && node.scrollTop !== node.__omtWheelLastSet) {
                    nodeRemainders.set(node, 0);
                }
                const max = Math.max(0, node.scrollHeight - node.clientHeight);
                const base = Math.max(0, Math.min(max,
                    node.scrollTop + (nodeRemainders.get(node) || 0)));
                const wanted = Math.max(0, Math.min(max, base + dy));
                const next = Math.floor(wanted);
                const before = node.scrollTop;
                nodeRemainders.set(node, wanted - next);
                node.scrollTop = next;
                // Anchor on the read-back position, not the request.
                node.__omtWheelLastSet = node.scrollTop;
                return node.scrollTop !== before;
            },
        });
        const termTarget = (entry) => ({
            kind: 'term',
            apply: (dy) => {
                const term = entry.term;
                if (typeof term?.scrollLines !== 'function') return false;
                entry._iosWheelRemainder = (entry._iosWheelRemainder || 0) + dy;
                const lineHeight = term._core?._renderService?.dimensions?.css?.cell?.height
                    || (term.rows > 0 && entry.term.element
                        ? entry.term.element.clientHeight / term.rows : 0) || 18;
                let lines = entry._iosWheelRemainder > 0
                    ? Math.floor(entry._iosWheelRemainder / lineHeight)
                    : Math.ceil(entry._iosWheelRemainder / lineHeight);
                entry._iosWheelRemainder -= lines * lineHeight;
                if (lines === 0) return true; // accumulating sub-pixel drift, still alive
                term.scrollLines(lines);
                entry.scrollState?.handleXtermScroll?.(term);
                return true;
            },
        });

        // ---- momentum: one active glide per gesture ----
        let momentum = null;
        const stopMomentum = () => {
            if (momentum) cancelAnimationFrame(momentum.raf);
            momentum = null;
        };
        const startMomentum = (target, vyPerFrame) => {
            stopMomentum();
            let v = vyPerFrame;
            const step = () => {
                v *= MOMENTUM_DECAY;
                if (Math.abs(v) < MOMENTUM_STOP_PX || !target.apply(v)) {
                    momentum = null;
                    return;
                }
                momentum.raf = requestAnimationFrame(step);
            };
            momentum = { raf: requestAnimationFrame(step) };
        };

        let lastEventAt = 0;
        let lastVy = 0;
        let lastTarget = null;
        // codex axis round: the synthetic glide-on-idle is OFF for the
        // verification builds — a second displacement source muddied every
        // dump (takeover off did NOT stop an armed glide either). Re-enable
        // only with dedicated validation.
        const ENABLE_MOMENTUM = false;

        // Full teardown used by takeover-off and the touchstart kill: cancel
        // the glide, the arm timer, and every per-gesture carry (codex:
        // switching modes must not leave JS writes running). A fresh WeakMap
        // drops all node remainders (stale `__omtWheelLastSet` node props
        // are harmless: they only rebase the next event's remainder to 0,
        // which the fresh map already did); terminal sub-line remainders are
        // cleared per entry.
        const stopAllJsScrolling = () => {
            stopMomentum();
            clearTimeout(this._iosWheelMomentumTimer);
            lastVy = 0;
            lastTarget = null;
            nodeRemainders = new WeakMap();
            for (const sid of Object.keys(this.terminals || {})) {
                const entry = this.terminals[sid];
                if (entry) entry._iosWheelRemainder = 0;
            }
        };
        window.__omtWheelDiag.stop = stopAllJsScrolling;
        window.__omtWheelDiag.mark = (label) => {
            ring.push({ t: Date.now(), mark: String(label).slice(0, 40) });
        };

        const onWheel = (e) => {
            if (!e.isTrusted) return;
            const takeover = this._iosWheelTakeover === true;
            const note = (routed, extra) => {
                if (ring.length >= 240) ring.splice(0, 120);
                ring.push({
                    // Raw floats to 3 decimals — Math.round collapsed the
                    // real sub-pixel deltas to 0 and destroyed the sign,
                    // which mis-led the whole "dead input vector" theory
                    // (codex native-round finding, 2026-11-12).
                    t: Date.now(),
                    dy: Math.round(e.deltaY * 1000) / 1000,
                    dx: Math.round((e.deltaX || 0) * 1000) / 1000,
                    mode: e.deltaMode, cancelable: e.cancelable, takeover, routed,
                    st: extra,
                });
            };
            if (!takeover) {
                // An armed glide/timer may still be running from before the
                // switch — kill it so an off-run is provably JS-write-free.
                stopAllJsScrolling();
                note('takeover-off');
                return;
            }

            const sessionList = document.getElementById('sessionList');
            const inSessionList = !!(sessionList
                && (sessionList === e.target || sessionList.contains(e.target)));
            // L1 (codex post-a1): on A1 shells (omtn >= 4.3.33, scene
            // manifest fixed the wheel axis) the session list scrolls
            // natively and cleanly — the JS scrollTop takeover there caused
            // a double-write ghost (field-verified: takeover off removed
            // it). Route the list back to native BEFORE the global
            // preventDefault; pre-A1 shells keep the JS path (their native
            // list scroll is still axis-broken).
            if (inSessionList && this._a1NativeListShell()) {
                note('native-list');
                return;
            }
            const entry = inSessionList || e.target.closest?.('.acp-popup') ? null : entryAt(e.target);
            const stage = (!inSessionList && !entry && e.target.closest)
                ? e.target.closest('.file-media-stage') : null;
            const scroller = (!inSessionList && !entry && !stage) ? findScrollable(e.target) : null;

            if (e.cancelable) e.preventDefault();
            const dy = e.deltaMode === 1 ? e.deltaY * 18
                : e.deltaMode === 2 ? e.deltaY * window.innerHeight
                : e.deltaY;
            if (!Number.isFinite(dy) || dy === 0) {
                note('consumed-flat');
                return;
            }
            const boosted = dy * GAIN;

            let target = null;
            if (inSessionList) {
                target = nodeTarget(sessionList);
            } else if (entry) {
                this._splitActivateFromWheel?.(entry.sessionId);
                const term = entry.term;
                const alt = term?.buffer?.active?.type === 'alternate';
                const mouseReport = !!(term?.element
                    && term.element.classList.contains('enable-mouse-events'));
                if (alt || mouseReport) {
                    // xterm converts wheels into arrow keys / mouse reports;
                    // that path stays native (delta granularity is input
                    // events, not pixels).
                    note(alt ? 'xterm-alt' : 'xterm-mouse');
                    return;
                }
                // Take over normal-buffer scrollback: xterm's own path
                // consumes the same raw 1-px deltas (dead slow) — cut it
                // off and scroll with gain here.
                e.stopPropagation();
                target = termTarget(entry);
                note('xterm');
            } else if (stage) {
                note('media-stage');
                return;
            } else if (scroller) {
                target = nodeTarget(scroller);
                note('scroller');
            } else {
                note('nowhere');
                return;
            }

            const before = target.node ? target.node.scrollTop : undefined;
            stopMomentum();
            target.apply(boosted);
            const after = target.node ? target.node.scrollTop : undefined;
            note(target.kind === 'node' ? 'scrolled' : 'term-applied',
                before === undefined ? undefined : before + '→' + after);
            const now = performance.now();
            lastVy = boosted;
            lastEventAt = now;
            lastTarget = target;
            if (!ENABLE_MOMENTUM) return;
            // Arm momentum on gesture end (no more events): a timer lets
            // the LAST velocity glide on.
            clearTimeout(this._iosWheelMomentumTimer);
            this._iosWheelMomentumTimer = setTimeout(() => {
                if (lastTarget === target && Math.abs(lastVy) > MOMENTUM_STOP_PX) {
                    ring.push({ t: Date.now(), momentum: 'start', v: Math.round(lastVy * 100) / 100 });
                    startMomentum(target, lastVy * 0.9);
                }
                lastTarget = null;
                lastVy = 0;
            }, IDLE_MS);
        };

        // Any touch on the page kills the glide AND the per-gesture carries
        // (native behavior: a new interaction cancels scrolling momentum).
        // codex round 2: this was wired to the old killGlide (glide+velocity
        // only), so touch-interrupted sessions kept sub-pixel remainders.
        window.addEventListener('touchstart', stopAllJsScrolling, { passive: true, capture: true });
        window.addEventListener('wheel', onWheel, { passive: false, capture: true });
    }

    // Shells from 4.3.33 carry the A1 scene manifest (UIApplicationScene-
    // Manifest): WKWebView's wheel axis is correct there, so native list
    // scrolling works and the L1 route sends the session list back to it.
    // Older shells must keep the JS takeover for the list — their native
    // scroll is still axis-broken (vertical lands in deltaX).
    _a1NativeListShell() {
        const v = this._shellInfo?.omtn_version;
        if (typeof v !== 'string' || !/^\d+\.\d+\.\d+$/.test(v)) return false;
        const [a, b, c] = v.split('.').map(Number);
        return a > 4 || (a === 4 && (b > 3 || (b === 3 && c >= 33)));
    }
