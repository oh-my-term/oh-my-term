    // --- View switching (Terminal / Files) ---
    _filesHost() {
        return document.getElementById('filesView');
    }

    _fileT(key, vars = {}) {
        const mod = globalThis.__omtI18n;
        return mod ? mod.omtModuleT(this, key, vars) : key;
    }

    _fileTHtml(key, vars = {}) {
        const mod = globalThis.__omtI18n;
        return mod ? mod.omtModuleTHtml(this, key, vars) : key;
    }

    _ensureFilesTemplate() {
        if (this._filesTemplateRoot) return;
        // The template source is ALWAYS the in-main #filesView markup —
        // never the floating panel body. A panel-first open that adopted the
        // (empty) panel body would brick every later instance with an empty
        // template.
        const host = document.getElementById('filesView');
        if (!host) return;
        const root = document.createElement('div');
        root.className = 'files-instance';
        root.style.cssText = 'display:flex;flex:1;min-height:0;flex-direction:column';
        while (host.firstChild) root.appendChild(host.firstChild);
        this._filesTemplateRoot = root.cloneNode(true);
        host.appendChild(root);
        this._activeFilesSessionId = null;
        this._unclaimedFilesRoot = root;
    }

    _newFilesInstanceRoot() {
        this._ensureFilesTemplate();
        return this._filesTemplateRoot.cloneNode(true);
    }

    _fileSurfaceSessionId() {
        return this._filesScope?.sid || this._splitFilePanel()?.sid || this.currentSessionId;
    }

    _splitFilePanel(sid = this._activeFilesSessionId) {
        if (!this._splitView && this._splitNormalView?.visible && sid === this.currentSessionId) return null;
        const owner = this._splitViewForSession?.(sid) || this._splitView;
        return owner?.filePanels?.get(sid);
    }

    // Replies from a background Files window keep their own state and DOM.
    // Only synchronous work runs in this scope; async callers re-enter it
    // when applying a result.
    _withFilesScope(scope, run) {
        if (!scope) return run();
        const previous = this._filesScope;
        this._filesScope = scope;
        try { return run(); }
        finally { this._filesScope = previous; }
    }

    _fileState() {
        return (this._filesScope || this._splitFilePanel())?.files || this;
    }

    _filesElement(id) {
        const scope = this._filesScope || this._splitFilePanel();
        if (!scope) return document.getElementById(id);
        return scope.files.root.querySelector('[data-file-id="' + id + '"]');
    }

    _fileSurfaceWs(sessionId = this._fileSurfaceSessionId()) {
        return this.terminals?.[sessionId]?.ws || (this._splitView ? null : this.ws);
    }

    // Keep file dialogs with the instance that started the operation,
    // even if a different pane has since gained focus.
    _fileDialogHost(sid = this._fileSurfaceSessionId()) {
        const root = this._splitFilePanel(sid)?.files?.root || this._getFilesInstance(sid)?.root;
        return root?.isConnected && root.closest('.files-panel-body') ? root : null;
    }

    _fileMessage(...args) {
        const [title, message, type, sid = this._fileSurfaceSessionId()] = args;
        const host = this._fileDialogHost(sid);
        if (!host) return this.showMessage(...args);
        return this.showMessage(title, message, type, sid, host);
    }

    _fileConfirm(...args) {
        const [title, message, confirm, cancel, sid = this._fileSurfaceSessionId(), alternative] = args;
        const host = this._fileDialogHost(sid);
        if (!host) return this.showConfirm(...args);
        return this.showConfirm(title, message, confirm, cancel, sid, alternative, host);
    }

    _closeFileDialogs(root) {
        for (const dialog of root?.querySelectorAll?.(':scope > .split-session-dialog') || []) {
            dialog._closeSessionPopup?.();
        }
    }

    _fileSurfaceContext() {
        const view = this._splitView;
        const sessionId = this._fileSurfaceSessionId();
        const ws = this._fileSurfaceWs(sessionId);
        const panel = this._splitFilePanel(sessionId);
        const epoch = this.terminals?.[sessionId]?.observer?.connectionEpoch;
        return { sessionId, ws, stillCurrent: () =>
            this._splitView === view && this._fileSurfaceSessionId() === sessionId
                && (!panel || this._splitFilePanel(sessionId) === panel)
                && this._fileSurfaceWs(sessionId) === ws
                && this.terminals?.[sessionId]?.observer?.connectionEpoch === epoch };
    }

    _getFilesInstance(sessionId = this.currentSessionId) {
        return sessionId && this.terminals?.[sessionId]?.files || null;
    }

    _isFilesViewActive(sessionId = this.currentSessionId) {
        const files = this._getFilesInstance(sessionId);
        return !!(files && files.activeView === 'files');
    }

    _getOrCreateFilesInstance(sessionId = this.currentSessionId) {
        if (!sessionId || !this.terminals?.[sessionId]) return null;
        const entry = this.terminals[sessionId];
        if (!entry.files) {
            let root;
            if (this._unclaimedFilesRoot && !this._unclaimedFilesRoot.dataset.sessionId) {
                root = this._unclaimedFilesRoot;
            } else {
                root = this._newFilesInstanceRoot();
            }
            root.dataset.sessionId = sessionId;
            this._initFilesFilterOnce(root);
            entry.files = {
                root,
                initialized: false,
                activeView: 'terminal',
                fileManagerPath: '/',
                fileManagerEditing: null,
                fileViewMode: 'view',
                fileRawContent: null,
                currentFileItems: {},
            };
        }
        return entry.files;
    }

    _syncCurrentFilesInstance() {
        const scope = this._filesScope || this._splitFilePanel();
        const files = scope?.files || this._getFilesInstance(this._activeFilesSessionId);
        if (!files) return;
        const state = this._fileState();
        files.fileManagerPath = state.fileManagerPath ?? '/';
        files.fileManagerEditing = state.fileManagerEditing ?? null;
        files.fileViewMode = state._fileViewMode ?? 'view';
        files.fileRawContent = state._fileRawContent ?? null;
        files.currentFileItems = state._currentFileItems ?? {};
        files._lastFileListItems = state._lastFileListItems;
        files._lastFileListPath = state._lastFileListPath;
        files._multiSelectMode = Boolean(state._multiSelectMode);
        files._selectedPaths = state._selectedPaths instanceof Set ? new Set(state._selectedPaths) : new Set();
        files._visibleFilePaths = Array.isArray(state._visibleFilePaths) ? state._visibleFilePaths.slice() : [];
        files._lastSelectedPath = state._lastSelectedPath ?? null;
        files._breadcrumbExpanded = Boolean(state._breadcrumbExpanded);
        files._breadcrumbLastPath = state._breadcrumbLastPath ?? null;
        files._breadcrumbSpec = state._breadcrumbSpec ? { ...state._breadcrumbSpec } : null;
    }

    _applyFilesInstance(files) {
        this.fileManagerPath = files.fileManagerPath ?? '/';
        this.fileManagerEditing = files.fileManagerEditing ?? null;
        this._fileViewMode = files.fileViewMode ?? 'view';
        this._fileRawContent = files.fileRawContent ?? null;
        this._currentFileItems = files.currentFileItems ?? {};
        this._lastFileListItems = files._lastFileListItems;
        this._lastFileListPath = files._lastFileListPath;
        this._multiSelectMode = Boolean(files._multiSelectMode);
        this._selectedPaths = files._selectedPaths instanceof Set ? new Set(files._selectedPaths) : new Set();
        this._visibleFilePaths = Array.isArray(files._visibleFilePaths) ? files._visibleFilePaths.slice() : [];
        this._lastSelectedPath = files._lastSelectedPath ?? null;
        this._breadcrumbExpanded = Boolean(files._breadcrumbExpanded);
        this._breadcrumbLastPath = files._breadcrumbLastPath ?? null;
        this._breadcrumbSpec = files._breadcrumbSpec ? { ...files._breadcrumbSpec } : null;
        // The filter query is PER SESSION (user feedback 2026-10-18): every
        // Files root is a template clone whose #fileFilterInput kept its
        // value across the unmount — seed the app-level mirror FROM it, not
        // the other way round. The old direction (app-level stash written
        // into the input) leaked session A's query into session B.
        const filterInput = files.root && files.root.querySelector('#fileFilterInput');
        this._filesFilterText = filterInput ? filterInput.value : '';
    }

    // Mount host of the floating Files panel (#filesPanelBody). Only
    // meaningful while _filesPanelOpen — every other surface uses #filesView.
    _filesPanelHost() {
        return document.getElementById('filesPanelBody');
    }

    _filesActiveHost() {
        if (this._filesPanelOpen) {
            const panelBody = this._filesPanelHost();
            if (panelBody) return panelBody;
        }
        return this._filesHost();
    }

    // The Files DOM (fileList / fileEditor / breadcrumb …) lives inside the
    // ACTIVE instance's root, which is mounted only while its surface is
    // visible (full-page Files view or the floating panel). A close or
    // session switch mid-request detaches that root — from then on the
    // global getElementById lookups return null and every DOM write below
    // must be skipped (state still lands in entry.files; the next activation
    // re-renders via needsRefresh).
    _filesDomAlive() {
        const scope = this._filesScope || this._splitFilePanel();
        if (scope) return this._splitFilePanel(scope.sid) === scope && scope.files.root.isConnected;
        const active = this._getFilesInstance(this._activeFilesSessionId);
        return !!active?.root?.isConnected;
    }

    _markFilesNeedsRefresh(sessionId = this._activeFilesSessionId) {
        // Session-scoped on purpose: the request's own session may have been
        // deactivated (panel closed / session switched) while its callback
        // was in flight — _activeFilesSessionId is then null or points
        // elsewhere, and only the OWNING instance must carry the refresh.
        const files = this._getFilesInstance(sessionId);
        if (files) files.needsRefresh = true;
    }

    _readCachedFilesSessionState(sessionId) {
        if (!sessionId || typeof localStorage === 'undefined') return null;
        try {
            const raw = localStorage.getItem('omt_files_session_state_v1');
            if (!raw) return null;
            const map = JSON.parse(raw);
            if (!map || typeof map !== 'object') return null;
            const rec = map[sessionId];
            if (!rec || typeof rec !== 'object') return null;
            const dir = typeof rec.dir === 'string' && rec.dir.trim() ? rec.dir.trim() : null;
            const file = typeof rec.file === 'string' && rec.file.trim() ? rec.file.trim() : null;
            if (!dir && !file) return null;
            return { dir: dir || (file ? this._fileDirName(file) : null), file };
        } catch (_) {
            return null;
        }
    }

    _saveCachedFilesSessionState(sessionId, { dir, file = null } = {}) {
        if (!sessionId || typeof localStorage === 'undefined') return;
        const cleanDir = typeof dir === 'string' && dir.trim() ? dir.trim() : null;
        const cleanFile = typeof file === 'string' && file.trim() ? file.trim() : null;
        if (!cleanDir && !cleanFile) return;
        try {
            let map = {};
            const raw = localStorage.getItem('omt_files_session_state_v1');
            if (raw) {
                const parsed = JSON.parse(raw);
                if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) map = parsed;
            }
            map[sessionId] = {
                dir: cleanDir || this._fileDirName(cleanFile),
                file: cleanFile,
                ts: Date.now(),
            };
            const keys = Object.keys(map);
            if (keys.length > 64) {
                keys.sort((a, b) => Number(map[a]?.ts || 0) - Number(map[b]?.ts || 0));
                for (const oldKey of keys.slice(0, keys.length - 64)) {
                    delete map[oldKey];
                }
            }
            localStorage.setItem('omt_files_session_state_v1', JSON.stringify(map));
        } catch (_) {
            // Storage unavailable or quota exceeded — skip silently.
        }
    }

    _clearCachedFilesSessionState(sessionId) {
        if (!sessionId || typeof localStorage === 'undefined') return;
        try {
            const raw = localStorage.getItem('omt_files_session_state_v1');
            if (!raw) return;
            const map = JSON.parse(raw);
            if (!map || typeof map !== 'object' || !(sessionId in map)) return;
            delete map[sessionId];
            localStorage.setItem('omt_files_session_state_v1', JSON.stringify(map));
        } catch (_) {}
    }

    // First-open path seeding, shared by the full-page Files view and the
    // floating panel (extracted from switchView): seed the listing start
    // directory from the local per-session cache (or session cwd), initialize
    // once, and honor a refresh marked while the surface was closed.
    _seedFilesInstanceCwd(files) {
        // A read dropped while its surface was closed re-issues here — AFTER
        // the list refresh (which clears fileManagerEditing, the rename
        // flow's list→open order) but captured BEFORE it, so the directory
        // refresh can't erase the re-read target.
        const pendingRead = files.pendingReadPath || null;
        files.pendingReadPath = null;
        this._syncFilesHideDotfilesControl();
        this._paintFileWindowDownloadBar(this._fileSurfaceSessionId());
        // Whether this activation actually got its list request out. Only
        // an explicit false = the send never left (no E2E key yet) — the
        // work is retried on the next data-plane-ready hook instead of
        // sticking on an empty list.
        let listSent = true;
        let restoreFile = null;
        let fromCache = false;
        let fallbackDir = '~';
        if (files.needsRefresh) {
            files.needsRefresh = false;
            if (this.fileListDir(this._fileState().fileManagerPath) === false) {
                files.needsRefresh = true;
                listSent = false;
            } else {
                // The completed refresh also completes initialization: a
                // first seeding that lost its frame retries here, and the
                // next open must not re-run the first-open flow (it would
                // reload the listing and drop the editor).
                files.initialized = true;
            }
        } else {
            if (!files.initialized && this._fileState().fileManagerPath === '/') {
                const sid = this._fileSurfaceSessionId();
                const session = this.sessions.find(s => s.id === sid);
                fallbackDir = (session && session.cwd) ? session.cwd : '~';
                const cached = this._readCachedFilesSessionState(sid);
                if (cached?.dir) {
                    this._fileState().fileManagerPath = cached.dir;
                    fromCache = true;
                    if (!pendingRead && cached.file) {
                        restoreFile = cached.file;
                    }
                } else {
                    // Initialize file manager path from session's cwd on first open
                    this._fileState().fileManagerPath = fallbackDir;
                }
            }
            if (!files.initialized) {
                const revealName = restoreFile ? this._fileBaseName(restoreFile) : null;
                const listResult = fromCache
                    ? this.fileListDir(this._fileState().fileManagerPath, revealName, { fromCache: true, fallbackDir })
                    : this.fileListDir(this._fileState().fileManagerPath);
                if (listResult === false) {
                    files.needsRefresh = true;
                    listSent = false;
                } else {
                    files.initialized = true;
                }
            }
        }
        this._syncCurrentFilesInstance();
        const targetRead = pendingRead || restoreFile;
        if (!targetRead) return;
        const openOpts = !pendingRead && restoreFile ? { fromRestore: true } : undefined;
        if (listSent) this.fileOpen(targetRead, false, openOpts);
        // The list frame never left, so a re-issued read would be dropped
        // too — keep the target pending for the next ready point.
        else files.pendingReadPath = targetRead;
    }

    _activateFilesInstance(sessionId = this.currentSessionId) {
        const host = this._filesActiveHost();
        if (!host || !sessionId) return null;
        this._ensureFilesTemplate();
        if (this._activeFilesSessionId === sessionId) {
            const current = this._getOrCreateFilesInstance(sessionId);
            if (current) {
                // Same-session re-activation may need to MIGRATE the root
                // (full-page view ↔ floating panel); the early return must
                // not skip the re-parent.
                if (current.root.parentNode !== host) host.appendChild(current.root);
                this._applyFilesInstance(current);
            }
            return current;
        }
        this._syncCurrentFilesInstance();
        const current = this._getFilesInstance(this._activeFilesSessionId);
        // Unconditional detach: a root left stranded in the OTHER host would
        // keep serving getElementById (hidden, wrong surface) — the guard
        // must not be "is it in the host I'm about to use".
        if (current?.root?.parentNode) {
            this._closeFilesPathEditor();
            this._closeFileDialogs(current.root);
            current.root.remove();
            this._fileState()._filesPathNavSeq = (this._fileState()._filesPathNavSeq || 0) + 1;
        }
        const next = this._getOrCreateFilesInstance(sessionId);
        if (!next) return null;
        if (this._splitNormalView?.visible && this._splitPane(sessionId)) this._splitFilesControlIds(next.root);
        if (next.root.parentNode !== host) host.appendChild(next.root);
        this._activeFilesSessionId = sessionId;
        this._applyFilesInstance(next);
        return next;
    }

    _deactivateFilesInstance() {
        this._cancelFileLongPress?.(); // a pending press targets a dying surface
        this._closeFilesPathEditor();
        this._syncCurrentFilesInstance();
        const current = this._getFilesInstance(this._activeFilesSessionId);
        this._closeFileDialogs(current?.root);
        if (current?.root?.parentNode) current.root.remove();
        this._activeFilesSessionId = null;
        // Invalidate in-flight terminal→Files path navigations: their probe
        // callbacks would otherwise route into a surface that just closed.
        this._fileState()._filesPathNavSeq = (this._fileState()._filesPathNavSeq || 0) + 1;
    }

    _removeFilesInstance(sessionId) {
        const files = this._getFilesInstance(sessionId);
        if (!files) return;
        // A destroyed session cancels its still-running download task (a
        // collapsed download must not outlive its session row). Terminal
        // badges are reaped by their own lifetime timers.
        const task = this._downloadTasks && this._downloadTasks.get(sessionId);
        if (task && this._downloadTaskActive(task)) {
            task.controller.abort();
            if (task.modal) this._collapseDownloadTask(task);
        } else if (task && task.partial) {
            this._discardDownloadPartial(task);
        }
        if (this._splitFilePanel(sessionId)) this.closeFilesPanel(sessionId);
        const wasActive = this._activeFilesSessionId === sessionId;
        if (files.root?.parentNode) files.root.remove();
        if (this.terminals?.[sessionId]) delete this.terminals[sessionId].files;
        if (wasActive) {
            this._activeFilesSessionId = null;
            // A destroyed session must not leave an empty floating panel
            // hovering over the placeholder.
            if (this._filesPanelOpen) this.closeFilesPanel();
        }
    }

    switchView(view) {
        // Leaving the terminal view dismisses any open copy overlay.
        this._hideTerminalSelectionOverlay?.();
        this._cancelFileLongPress?.(); // leaving Files kills a pending press
        if (view !== 'files' && !this._filesPanelOpen) {
            this._closeFilesPathEditor();
            this._fileState()._filesPathNavSeq = (this._fileState()._filesPathNavSeq || 0) + 1;
        }
        if (view === 'agent') {
            // The agent panel manages its own show/hide (it also needs to
            // restore terminal visibility when switching back). Optional-call:
            // switchView is exercised by standalone harnesses (kb-harness,
            // vitest fragments) that do not include agent_panel.js.
            // Docked beside the terminal, the tab is a toggle.
            if (this._agentDocked) {
                this.switchAgentView?.(false);
                return;
            }
            if (this._agentOpenPreferredWindow?.()) return;
            this.switchAgentView?.(true);
            return;
        }
        // A docked Osan stays where it is while the terminal area changes view.
        if (!this._agentDocked) this.switchAgentView?.(false);
        const termEl = document.getElementById('terminal');
        const placeholder = document.getElementById('terminalPlaceholder');
        const filesView = document.getElementById('filesView');
        const tabTerm = document.getElementById('viewTabTerminal');
        const tabFiles = document.getElementById('viewTabFiles');

        if (view === 'files') {
            if (!this.currentSessionId || !this.ws || this.ws.readyState !== WebSocket.OPEN) return;
            // Any caller that reaches the full-page Files view while the
            // floating panel is open would strand the instance root in the
            // panel body (empty flex + hidden rendering). The panel owns the
            // desktop Files surface — fold into it.
            if (this._filesPanelOpen) this.closeFilesPanel();
            const files = this._activateFilesInstance(this.currentSessionId);
            if (!files) return;
            termEl.style.display = 'none';
            placeholder.style.display = 'none';
            filesView.style.display = 'flex';
            tabTerm.classList.remove('active');
            tabFiles.classList.add('active');
            this._seedFilesInstanceCwd(files);
            files.activeView = 'files';
            this._syncTerminalAreaGeometry?.();
            this._syncMobileLandscapeHeader?.();
        } else {
            const files = this._getFilesInstance(this.currentSessionId);
            if (files) {
                files.activeView = 'terminal';
                files._openedFromSession = false;
            }
            this._syncCurrentFilesInstance();
            termEl.style.display = '';
            // _showSession leaves the current session's per-session element
            // display:none when the session was entered in files view. The
            // tab click path runs only this function — without restoring the
            // element here the term area stays completely blank (the fit
            // scheduler also refuses to flush while the element is hidden).
            const entry = this.currentSessionId && this.terminals?.[this.currentSessionId];
            if (entry?.el && entry.el.style.display === 'none') {
                entry.el.style.display = 'block';
            }
            placeholder.style.display = '';
            if (this.currentSessionId) {
                placeholder.style.display = 'none';
            }
            filesView.style.display = 'none';
            tabTerm.classList.add('active');
            tabFiles.classList.remove('active');
            this._syncTerminalAreaGeometry?.();
            this._syncMobileLandscapeHeader?.();
            // Refit terminal to reclaim space after hiding files view.
            setTimeout(() => this._requestTerminalFit(this.currentSessionId, 'files-view-switch'), 50);
        }
    }

    // --- File manager ---
    _fileSend(msg, callback, ws, { quiet = false, onSettled } = {}) {
        // ws override: the paste flow pins its OWN session's transport —
        // this._fileSurfaceWs() tracks the CURRENT session and would silently retarget the
        // request when the user switches sessions mid-paste.
        const conn = ws || this._fileSurfaceWs(msg.session_id);
        if (!conn || conn.readyState !== WebSocket.OPEN) {
            if (!quiet) this._fileMessage(this._fileT('error_title'), this._fileT('files_not_connected'), 'error');
            return false;
        }
        const id = Date.now() + '_' + Math.random().toString(36).substr(2, 6);
        msg._req_id = id;
        if (callback) {
            const scope = this._splitFilePanel(msg.session_id);
            this._fileCallbacks[msg.type + '_resp'] = this._fileCallbacks[msg.type + '_resp'] || {};
            let deadline = Date.now() + 30000;
            const callbacks = this._fileCallbacks[msg.type + '_resp'];
            const wrapped = (reply) => {
                if (this._splitView && (this._fileSurfaceWs(msg.session_id) !== conn
                    || (reply.session_id && reply.session_id !== msg.session_id))) return;
                deadline = Date.now() + 30000;
                this._withFilesScope(scope, () => callback(reply));
            };
            callbacks[id] = wrapped;
            const expire = () => {
                if (callbacks[id] !== wrapped) return;
                const remaining = deadline - Date.now();
                if (remaining > 0) setTimeout(expire, remaining);
                else {
                    delete callbacks[id];
                    if (msg._notifyOnTimeout) {
                        wrapped({ error: this._fileT('files_op_timeout'), _timeout: true });
                    }
                }
            };
            setTimeout(expire, 30000);
        }
        // Build file op frame
        const P = this._Proto;
        const fileBody = P.FileOpBody.encode(P.FileOpBody.create({
            op: msg.type,
            path: msg.cwd || '',
            data: msg.data ? new TextEncoder().encode(msg.data) : new Uint8Array(0),
        })).finish();
        // Surface the send result: ONLY an explicit false means the frame
        // never left (no E2E key yet, socket gone) — callers that track
        // request state (the needsRefresh machinery) key off exactly that.
        return this._sendFrame(conn, {
            sid: msg.session_id || '',
            type: this.MsgType.TYPE_FILE_OP,
            reqId: msg._req_id || '',
            name: msg.name || '',
        }, fileBody, onSettled) !== false;
    }

    _handleFileMessage(msg) {
        // Chunked file transfer (sprint: file-transfer-chunking) — these
        // msg_types do NOT live in _fileCallbacks; they route per-transfer-id
        // through dedicated callback maps. MUST run before the legacy
        // _fileCallbacks lookup, which has no entry for them.
        if (this._handleChunkedTransferMessage(msg)) return true;

        // Normalize error from Go backend: status="error", data="msg" → msg.error="msg"
        if (msg.status === 'error' && !msg.error) {
            msg.error = msg.data || 'unknown error';
        }
        const respType = msg.type;
        if (!this._fileCallbacks[respType]) return false;
        const callbacks = this._fileCallbacks[respType];
        // Match by _req_id if present
        const reqId = msg._req_id;
        if (reqId) {
            if (!callbacks[reqId]) return false;
            const cb = callbacks[reqId];
            if (msg.status !== 'more') delete callbacks[reqId];
            cb(msg);
            return true;
        }
        // Legacy fallback for older responders that omitted _req_id: only
        // safe when exactly one callback is pending.
        const keys = Object.keys(callbacks);
        if (keys.length === 1) {
            const cb = callbacks[keys[0]];
            if (msg.status !== 'more') delete callbacks[keys[0]];
            cb(msg);
            return true;
        }
        return false;
    }

    /**
     * Dispatch a chunked-file-transfer reply (file_upload_chunk_resp,
     * file_download_start_resp, file_download_chunk) to the per-transfer-id
     * callback registered in _uploadAckCallbacks / _downloadStartCallbacks /
     * _downloadChunkCallbacks. Returns true iff msg.type matched a chunked
     * type (regardless of whether a callback was found — the legacy dispatch
     * has no entry for these types either way).
     *
     * Body: this expects msg._rawBody to hold raw protobuf bytes, populated
     * by proto.js _decodeMessage / _decodeMessageBody for the chunked types.
     * NOTE: the omtc reply path goes via TerminalMessage in Rust, but
     * terminal_msg_to_parts base64-decodes msg.data back to raw bytes before
     * frame assembly — so on the wire it's a real protobuf frame, and the
     * browser side never needs to base64-decode here.
     *
     * Callback lifetime contract (the dispatcher does NOT manage it):
     *   - _uploadAckCallbacks[transferId]      — SINGLE-SHOT. The caller's
     *     callback MUST self-delete from the map on invocation. The caller
     *     also arms a per-chunk watchdog timer that deletes the entry and
     *     surfaces a timeout error if no ack arrives.
     *   - _downloadStartCallbacks[transferId]  — SINGLE-SHOT, same rule.
     *   - _downloadChunkCallbacks[transferId]  — MULTI-SHOT. The caller's
     *     callback handles N chunks; the final invocation (when the body
     *     carries is_final = true) self-deletes the entry. A watchdog still
     *     guards the stream as a whole.
     *
     * On decode failure the dispatcher logs and does NOT invoke the callback,
     * leaving it in the map — the caller's watchdog will surface the failure
     * as a timeout. This keeps "decode error" and "lost frame" on the same
     * recovery path and avoids inventing a synthetic body to feed callers.
     */
    _handleChunkedTransferMessage(msg) {
        if (!msg || !msg.type) return false;
        const t = msg.type;
        if (t !== 'file_upload_chunk_resp'
            && t !== 'file_download_start_resp'
            && t !== 'file_download_chunk') {
            return false;
        }
        const P = this._Proto;
        const bodyBytes = msg._rawBody;
        if (!bodyBytes) {
            console.warn('chunked transfer: missing _rawBody for', t);
            return true;
        }

        if (t === 'file_upload_chunk_resp') {
            try {
                const body = P.FileUploadChunkRespBody.decode(bodyBytes);
                const cb = this._uploadAckCallbacks && this._uploadAckCallbacks[body.transferId];
                if (cb) cb(body);
            } catch (e) {
                // Caller's watchdog will surface the failure after timeout — don't fire callback with bad data.
                console.warn('chunked transfer: decode FileUploadChunkRespBody failed:', e);
            }
            return true;
        }
        if (t === 'file_download_start_resp') {
            try {
                const body = P.FileDownloadStartRespBody.decode(bodyBytes);
                const cb = this._downloadStartCallbacks && this._downloadStartCallbacks[body.transferId];
                if (cb) cb(body);
            } catch (e) {
                // Caller's watchdog will surface the failure after timeout — don't fire callback with bad data.
                console.warn('chunked transfer: decode FileDownloadStartRespBody failed:', e);
            }
            return true;
        }
        // t === 'file_download_chunk'
        try {
            const body = P.FileDownloadChunkBody.decode(bodyBytes);
            const cb = this._downloadChunkCallbacks && this._downloadChunkCallbacks[body.transferId];
            if (cb) cb(body);
        } catch (e) {
            // Caller's watchdog will surface the failure after timeout — don't fire callback with bad data.
            console.warn('chunked transfer: decode FileDownloadChunkBody failed:', e);
        }
        return true;
    }

    /**
     * Called by the WS-close handler when a session WS terminates unexpectedly.
     * Clears the in-flight transfer state so the user can retry immediately
     * instead of waiting for the 30s chunk watchdog. omtc-side state is
     * already cleaned up by TransferStore::drop_all on its end of the
     * disconnect; this is purely a browser UX cleanup.
     */
    _abortPendingTransferOnDisconnect(sessionId, reason) {
        // Session-scoped disconnect cleanup. Downloads/previews register
        // their pull per session (_filePullsBySession) — abort ONLY that
        // session's pulls through their own finish() (watchdog, callbacks,
        // signal listener all release; the awaiting promise resolves now
        // instead of riding the 30s watchdog). Other sessions' background
        // downloads are untouched.
        const errMsg = reason || 'Connection lost';
        if (sessionId && this._filePullsBySession && this._filePullsBySession.has(sessionId)) {
            const pulls = this._filePullsBySession.get(sessionId);
            this._filePullsBySession.delete(sessionId);
            for (const pull of pulls.values()) {
                try { pull.finish({ error: errMsg }); } catch (e) { console.warn('abort pull error:', e); }
            }
        }
        if (!this._pendingTransfer) return;
        // Uploads stay on the global single-flight lock, but the lock now
        // records ITS session: a background session's disconnect must not
        // abort an upload running on the foreground session's transport.
        const lock = this._pendingTransfer;
        if (lock.kind === 'upload' && lock.sessionId && lock.sessionId !== sessionId) return;
        // Synthesize an error response on every pending upload callback so
        // the awaiting loop resolves immediately. (The lock itself is
        // released by the upload try/finally once the loop observes the
        // error.) Download callbacks need no synthetic sweep here — every
        // download registers its pull in _filePullsBySession, and the block
        // above released it through its own finish().
        this._uploadCancelled = true;
        lock.connectionLost = true;
        for (const xfer of Object.keys(this._uploadAckCallbacks || {})) {
            const cb = this._uploadAckCallbacks[xfer];
            delete this._uploadAckCallbacks[xfer];
            try { cb({ transferId: xfer, error: errMsg }); } catch (e) { console.warn('abort cb error:', e); }
        }
    }

    fileListDir(path, revealName = null, opts = {}) {
        this._closeFilesPathEditor();
        this._fileState()._openedFromSession = false;
        this._fileState()._filesPathNavSeq = (this._fileState()._filesPathNavSeq || 0) + 1;
        const sessionId = this._fileSurfaceSessionId();
        if (sessionId) {
            this._fileListReqSeqBySession = this._fileListReqSeqBySession || {};
            this._fileListReqSeqBySession[sessionId] = (this._fileListReqSeqBySession[sessionId] || 0) + 1;
            this._fileListPendingPathBySession = this._fileListPendingPathBySession || {};
            this._fileListPendingPathBySession[sessionId] = path;
        }
        const reqSeq = sessionId ? this._fileListReqSeqBySession[sessionId] : 0;
        // A fresh directory is a fresh intent — clear a filter left over
        // from the previous listing (a same-path refresh keeps it).
        if (path !== this._fileState().fileManagerPath) {
            this._clearFilesFilter();
            this._exitFilesMultiSelect(false);
        }
        if (path !== this._fileState().fileManagerPath || this._fileState().fileManagerEditing) {
            this._pushFilesNavHistory();
            this._updateFilesNavBack();
        }
        this._fileState().fileManagerPath = path;
        this._fileState().fileManagerEditing = null;
        if (this._filesDomAlive()) {
            this._filesElement('fileEditor').style.display = 'none';
            this._filesElement('fileList').style.display = 'block';
            // Entering the DIRECTORY view means the toolbar is in its home
            // state. fileOpen hides it for the file view, but it is not
            // fileEditorBack's private job to bring it back: the breadcrumb
            // links and the nav-back button also leave a file view through
            // here, and skipping this restore left the toolbar and the
            // filter input gone for the rest of the session (2026-10-10
            // report on the new back button).
            const toolbar = this._filesElement('fileToolbar');
            if (toolbar) toolbar.style.display = 'flex';
            this._filesElement('fileList').innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="padding:20px;color:var(--omt-subtle);font-size:13px;text-align:center">' + this._fileTHtml('loading') + '</div>');
        }

        // Return the send result so seeding can distinguish "in flight"
        // from "dropped before send" (see _seedFilesInstanceCwd).
        return this._fileSend({
            type: 'file_list',
            session_id: sessionId,
            cwd: path
        }, (msg) => {
            if (sessionId && this._fileListReqSeqBySession?.[sessionId] !== reqSeq) return;
            if (sessionId && this._fileListPendingPathBySession) {
                delete this._fileListPendingPathBySession[sessionId];
            }
            // A response may settle for a session whose surface is no longer
            // active (panel closed, or the user switched sessions). It must
            // still land in the OWNING instance — dropping it here stranded
            // that instance's Loading state (and its pending path) forever.
            // DOM/mirror writes stay exclusive to the active surface.
            const isActiveSurface = !!sessionId
                && sessionId === this._fileSurfaceSessionId()
                && (this._filesScope?.sid || this._activeFilesSessionId) === sessionId
                && this._filesDomAlive();
            if (!isActiveSurface) {
                if (msg.error) {
                    if (path === '~') {
                        // The "~" fallback cannot re-issue for a background
                        // session (fileListDir targets the current one) —
                        // record the fallback path instead.
                        const owning = this._getFilesInstance(sessionId);
                        if (owning) owning.fileManagerPath = '/';
                    }
                } else {
                    let items = null;
                    try { items = JSON.parse(msg.data); } catch (e) { /* handled below */ }
                    const owning = this._getFilesInstance(sessionId);
                    if (owning && Array.isArray(items)) {
                        owning.currentFileItems = {};
                        (items || []).forEach(item => {
                            if (!item || typeof item.name !== 'string') return;
                            owning.currentFileItems[this._fileJoin(msg.cwd || path, item.name)] = item;
                        });
                        owning.fileManagerPath = msg.cwd || path;
                        this._saveCachedFilesSessionState(sessionId, {
                            dir: owning.fileManagerPath,
                            file: owning.fileManagerEditing || null,
                        });
                    }
                }
                this._markFilesNeedsRefresh(sessionId);
                return;
            }
            if (msg.error) {
                // If a locally cached directory no longer exists, drop the
                // stale cache and fall back to the session's live cwd / "~".
                if (opts?.fromCache) {
                    const fallback = opts.fallbackDir || '~';
                    this._clearCachedFilesSessionState(sessionId);
                    if (fallback !== path) {
                        this._fileState().fileManagerPath = fallback;
                        this.fileListDir(fallback);
                        return;
                    }
                }
                // If "~" failed (old client), fall back to "/"
                if (path === '~') {
                    this._fileState().fileManagerPath = '/';
                    this.fileListDir('/');
                    return;
                }
                this._filesElement('fileList').innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="padding:20px;color:var(--omt-danger);font-size:13px;text-align:center">' + this.escHtml(msg.error) + '</div>');
                return;
            }
            let items;
            try {
                items = JSON.parse(msg.data);
            } catch (e) {
                this._filesElement('fileList').innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="padding:20px;color:var(--omt-danger);font-size:13px;text-align:center">' + this._fileTHtml('files_failed_parse_list') + '</div>');
                return;
            }
            if (!Array.isArray(items)) {
                this._filesElement('fileList').innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="padding:20px;color:var(--omt-danger);font-size:13px;text-align:center">' + this._fileTHtml('files_invalid_response') + '</div>');
                return;
            }
            // Update path from server-resolved cwd (e.g. "~" → "/home/user")
            const resolvedPath = msg.cwd || path;
            if (resolvedPath !== path) {
                this._fileState().fileManagerPath = resolvedPath;
            }
            // The listing can finish behind a file preview on first open.
            if (!this._fileState().fileManagerEditing) {
                this._renderBreadcrumb(resolvedPath);
                this._saveCachedFilesSessionState(sessionId, { dir: resolvedPath, file: null });
            }
            this._renderFileList(items, resolvedPath, revealName);
            this._syncCurrentFilesInstance();
            // Broadcast CWD change to other observers (skip if triggered by incoming sync)
            if (!this._fileState()._suppressCwdBroadcast) {
                this._broadcastFilesCwd(resolvedPath);
            }
            this._fileState()._suppressCwdBroadcast = false;
        });
    }

    // Minimal device-side directory chooser for the paste-confirm dialog:
    // browse-only listing over the same file_list / file_list_drives ops the
    // Files tab uses, but modal-local — it never touches the Files panel
    // state (fileManagerPath / breadcrumb / CWD broadcast). Resolves the
    // chosen directory path, or null on cancel. Pinned to sessionId so a
    // Files panel open on another session is never consulted.
    pickDirectory(startDir, sessionId, _ws, dialogHost = null) {
        sessionId = sessionId || this.currentSessionId;
        // The `ws` referenced by the listing calls below was never defined
        // — a classic (non-module) script throws ReferenceError on the read,
        // so the picker's first listing never fired and Browse hung on the
        // spinner (2026-09-18 audit A5). Pin THIS session's transport like
        // the paste flow does; this.ws alone would retarget the picker when
        // the user switches sessions mid-browse.
        const ws = (this.terminals && this.terminals[sessionId]
            && this.terminals[sessionId].ws) || this.ws;
        return new Promise((resolve) => {
            const overlay = document.createElement('div');
            overlay.className = 'modal-overlay';
            overlay.style.display = 'flex';
            overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div class="modal-content omt-dir-picker">'
                + '<h3>' + this.escHtml(this._fileT('files_dir_picker_title')) + '</h3>'
                + '<div class="omt-dir-picker-path" data-dp-path></div>'
                + '<div class="omt-dir-picker-list" data-dp-list></div>'
                + '<div class="omt-dir-picker-status" data-dp-error hidden></div>'
                + '<div class="omt-dir-picker-actions">'
                + '<button type="button" class="modal-btn" data-dp-cancel>' + this.escHtml(this._fileT('cancel')) + '</button>'
                + '<button type="button" class="modal-btn primary" data-dp-select disabled>' + this.escHtml(this._fileT('files_dir_picker_select')) + '</button>'
                + '</div>'
                + '</div>');
            if (this._mountSessionPopup) {
                if (!this._mountSessionPopup(overlay, sessionId, dialogHost || this._fileDialogHost(sessionId))) return resolve(null);
            } else document.body.appendChild(overlay);
            let cwd = String(startDir || '/').trim() || '/';
            let loadedOk = false;
            let initialLoadStarted = false;
            const pathEl = overlay.querySelector('[data-dp-path]');
            const listEl = overlay.querySelector('[data-dp-list]');
            const errorEl = overlay.querySelector('[data-dp-error]');
            const selectBtn = overlay.querySelector('[data-dp-select]');
            const close = (value) => { unreg(); overlay.remove(); resolve(value); };
            // Popup-ESC router: ESC cancels the picker; the paste dialog
            // underneath stays open (one press, one popup).
            const unreg = (typeof this._registerPopupEscape === 'function')
                ? this._registerPopupEscape(overlay, () => close(null))
                : () => {};  // bare-app rig: no ESC router, pre-router behavior
            overlay._closeSessionPopup = () => close(null);
            overlay.querySelector('[data-dp-cancel]').addEventListener('click', () => close(null));
            overlay.addEventListener('click', (e) => { if (e.target === overlay) close(null); });
            // Selecting is only meaningful for a directory that actually
            // listed — a failed probe (permission, gone) must not resolve.
            selectBtn.addEventListener('click', () => { if (loadedOk) close(cwd); });

            // Single-root platforms (unix) answer ['/'] — nothing to switch.
            this._fileSend({ type: 'file_list_drives', session_id: sessionId, cwd }, (msg) => {
                if (this._pickerGone(overlay)) return;
                let roots = [];
                try { roots = JSON.parse(msg.data || '[]'); } catch { roots = []; }
                overlay._dpRoots = Array.isArray(roots) ? roots : [];
                renderChrome();
                // The drives answer also starts the initial listing — the
                // 2.5s fallback below only covers devices that never send
                // one (the hook was lost with the A5 breakage: every device
                // waited the full fallback for its FIRST listing).
                if (!initialLoadStarted) {
                    initialLoadStarted = true;
                    load(cwd);
                }
            });

            const row = (label, cls, onClick) => {
                const el = document.createElement('button');
                el.type = 'button';
                el.className = 'omt-dir-picker-row ' + cls;
                el.textContent = label;
                el.addEventListener('click', onClick);
                listEl.appendChild(el);
            };
            // Clickable path segments double as the breadcrumb: navigation
            // stays possible even when the current dir failed to list.
            const renderPath = () => {
                pathEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('');
                const parts = [];
                if (/^[A-Za-z]:/.test(cwd)) {
                    parts.push({ label: cwd.slice(0, 2), path: cwd.slice(0, 2) + '\\' });
                    cwd.slice(2).split('\\').filter(Boolean).forEach((seg, i, all) => {
                        parts.push({ label: seg, path: cwd.slice(0, 2) + '\\' + all.slice(0, i + 1).join('\\') });
                    });
                } else {
                    parts.push({ label: '/', path: '/' });
                    cwd.split('/').filter(Boolean).forEach((seg, i, all) => {
                        parts.push({ label: seg, path: '/' + all.slice(0, i + 1).join('/') });
                    });
                }
                parts.forEach((part, i) => {
                    if (i > 0) {
                        const sep = document.createElement('span');
                        sep.className = 'omt-dir-picker-sep';
                        sep.textContent = '/';
                        pathEl.appendChild(sep);
                    }
                    const seg = document.createElement('button');
                    seg.type = 'button';
                    seg.className = 'omt-dir-picker-crumb' + (i === parts.length - 1 ? ' omt-dir-picker-crumb-cur' : '');
                    seg.textContent = part.label;
                    seg.addEventListener('click', () => load(part.path));
                    pathEl.appendChild(seg);
                });
            };
            const renderChrome = () => {
                renderPath();
                listEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('');
                const roots = overlay._dpRoots || [];
                if (roots.length > 1) {
                    for (const root of roots) {
                        if (root === cwd) continue;
                        row('💿 ' + root, 'omt-dir-picker-drive', () => load(root));
                    }
                }
                const parent = this._fileParentPath(cwd);
                if (parent && parent !== cwd) {
                    row('..', 'omt-dir-picker-up', () => load(parent));
                }
            };
            const load = (path) => {
                cwd = path;
                loadedOk = false;
                selectBtn.disabled = true;
                errorEl.hidden = true;
                renderChrome();
                const spinner = document.createElement('div');
                spinner.className = 'omt-dir-picker-status';
                spinner.textContent = this._fileT('loading');
                listEl.appendChild(spinner);
                this._fileSend({ type: 'file_list', session_id: sessionId, cwd: path }, (msg) => {
                    if (this._pickerGone(overlay)) return;
                    // Drop the spinner only; roots/up rows stay navigable on
                    // errors so a failed probe never strands the picker.
                    spinner.remove();
                    if (msg.error) {
                        errorEl.textContent = msg.error;
                        errorEl.hidden = false;
                        return;
                    }
                    let items;
                    try { items = JSON.parse(msg.data); } catch {
                        errorEl.textContent = this._fileT('files_invalid_response');
                        errorEl.hidden = false;
                        return;
                    }
                    if (!Array.isArray(items)) {
                        errorEl.textContent = this._fileT('files_invalid_response');
                        errorEl.hidden = false;
                        return;
                    }
                    // The device resolves ~ and symlinks — adopt its answer.
                    const resolved = msg.cwd || path;
                    if (resolved !== cwd) {
                        cwd = resolved;
                        renderChrome();
                    }
                    loadedOk = true;
                    selectBtn.disabled = false;
                    const dirs = items
                        .filter((it) => it && it.name && (it.is_dir || it.symlink_target_is_dir))
                        .sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }));
                    if (!dirs.length) {
                        const empty = document.createElement('div');
                        empty.className = 'omt-dir-picker-status';
                        empty.textContent = this._fileT('files_empty_directory');
                        listEl.appendChild(empty);
                        return;
                    }
                    for (const d of dirs) {
                        row(d.name, 'omt-dir-picker-dir', () => load(this._fileJoin(path, d.name)));
                    }
                }, ws);
            };
            // Initial listing normally starts from the file_list_drives
            // callback; the fallback covers devices that never answer it.
            setTimeout(() => {
                if (!this._pickerGone(overlay) && !initialLoadStarted) {
                    initialLoadStarted = true;
                    load(cwd);
                }
            }, 2500);
        });
    }

    _pickerGone(overlay) {
        return !overlay.isConnected;
    }

    // Navigation history for the Files back button: one stack per session
    // (the floating panel and the full view share a session's stack). The
    // OUTGOING location is recorded when a navigation intent starts, so
    // back replays it exactly — a directory listing or a file view.
    _pushFilesNavHistory() {
        if (this._fileState()._filesNavBackSuppress) return;
        const sid = this._fileSurfaceSessionId();
        if (!sid) return;
        const history = ((this._filesNavHistoryBySession ||= {})[sid] ||= []);
        const location = this._fileState().fileManagerEditing
            ? { file: this._fileState().fileManagerEditing }
            : { dir: this._fileState().fileManagerPath };
        const last = history[history.length - 1];
        if (last && (last.file || null) === (location.file || null)
            && (last.dir || null) === (location.dir || null)) return;
        history.push(location);
        if (history.length > 50) history.shift();
    }

    _updateFilesNavBack() {
        const button = this._filesElement('filesNavBack');
        if (!button) return;
        const sid = this._fileSurfaceSessionId();
        const history = sid && this._filesNavHistoryBySession && this._filesNavHistoryBySession[sid];
        const has = !!(this._fileState().fileManagerEditing || history?.length);
        const narrowPage = !this._filesPanelOpen && this.isNarrowViewport?.();
        button.style.display = has || narrowPage || this._filesPanelOpen || this._splitView ? '' : 'none';
        button.disabled = !has;
    }

    _filesNavBack() {
        if (this._fileState().fileManagerEditing) return this.fileEditorBack();
        const sid = this._fileSurfaceSessionId();
        const history = sid && this._filesNavHistoryBySession && this._filesNavHistoryBySession[sid];
        if (!history || !history.length) return;
        const location = history.pop();
        // Replaying a location must not record itself as a new outgoing one.
        this._fileState()._filesNavBackSuppress = true;
        try {
            if (location.file) this.fileOpen(location.file);
            else this.fileListDir(location.dir);
        } finally {
            this._fileState()._filesNavBackSuppress = false;
        }
        this._updateFilesNavBack();
    }

    _buildBreadcrumbSegments(path, fileName) {
        const winPath = this._fileWindowsParts(path);
        const fullPath = fileName ? this._fileJoin(path, fileName) : path;
        if (winPath) {
            const segments = [{
                kind: 'drive',
                label: winPath.drive,
                path: winPath.drive + '\\',
                sep: '\\',
                html: '<a class="fb-root-drive" data-act="files-switch-drive" title="' + this.escAttr(this._fileT('files_switch_drive_title')) + '" aria-label="' + this.escAttr(this._fileT('files_switch_drive_title')) + '"><span class="fb-root-drive-icon" aria-hidden="true">&#128190;</span><span>' + this.escHtml(winPath.drive) + '</span></a>',
            }];
            const cumulative = [];
            winPath.parts.forEach((part, i) => {
                cumulative.push(part);
                const p = this._fileBuildWindowsPath(winPath.drive, cumulative);
                const isLastDir = i === winPath.parts.length - 1 && !fileName;
                segments.push({
                    kind: isLastDir ? 'cur' : 'dir',
                    label: part,
                    path: p,
                    sep: '\\',
                    html: isLastDir
                        ? '<span class="fb-cur">' + this.escHtml(part) + '</span>'
                        : '<a data-act="files-goto" data-path="' + this.escAttr(p) + '">' + this.escHtml(part) + '</a>',
                });
            });
            if (fileName) {
                segments.push({
                    kind: 'file',
                    label: fileName,
                    path: fullPath,
                    sep: '\\',
                    html: '<span class="fb-file">' + this.escHtml(fileName) + '</span>',
                });
            }
            return { segments, sep: '\\', fullPath };
        }

        const parts = String(path || '/').split('/').filter(Boolean);
        if (parts.length === 0 && !fileName) {
            return {
                segments: [{ kind: 'cur', label: '/', path: '/', sep: '/', html: '<span class="fb-cur">/</span>' }],
                sep: '/',
                fullPath: '/',
            };
        }
        // A leading "~" segment is the user's home, not a directory named ~.
        const homeRelative = parts[0] === '~';
        const segments = [{
            kind: 'root',
            label: homeRelative ? '~' : '/',
            path: homeRelative ? '~' : '/',
            sep: '/',
            html: homeRelative
                ? '<a data-act="files-goto" data-path="~" title="' + this.escAttr(this._fileT('files_home')) + '">~</a>'
                : '<a data-act="files-goto" data-path="/" title="' + this.escAttr(this._fileT('files_root')) + '">\ud83d\udcc1</a>',
        }];
        let cumulative = '';
        parts.forEach((part, i) => {
            cumulative += i === 0 && homeRelative ? '~' : '/' + part;
            if (i === 0 && homeRelative) return;
            const isLastDir = i === parts.length - 1 && !fileName;
            const p = cumulative;
            segments.push({
                kind: isLastDir ? 'cur' : 'dir',
                label: part,
                path: p,
                sep: '/',
                html: isLastDir
                    ? '<span class="fb-cur">' + this.escHtml(part) + '</span>'
                    : '<a data-act="files-goto" data-path="' + this.escAttr(p) + '">' + this.escHtml(part) + '</a>',
            });
        });
        if (fileName) {
            segments.push({
                kind: 'file',
                label: fileName,
                path: fullPath,
                sep: '/',
                html: '<span class="fb-file">' + this.escHtml(fileName) + '</span>',
            });
        }
        return { segments, sep: '/', fullPath };
    }

    _formatBreadcrumbHtml(segments, sep, { collapsedRange = null, expanded = false, fullPath = '' } = {}) {
        const sepHtml = '<span class="fb-sep">' + this.escHtml(sep) + '</span>';
        let html = '';
        for (let i = 0; i < segments.length; i++) {
            if (collapsedRange && i === collapsedRange.start) {
                html += sepHtml;
                html += '<button type="button" class="fb-ellipsis" data-act="files-bc-expand" title="' + this.escAttr(this._fileT('files_bc_expand')) + '" aria-label="' + this.escAttr(this._fileT('files_bc_expand')) + '">…</button>';
                i = collapsedRange.end - 1;
                continue;
            }
            if (i > 0) html += sepHtml;
            html += segments[i].html;
        }
        if (expanded) {
            html += '<span class="fb-expanded-actions">'
                + '<button type="button" class="fb-action-btn fb-copy-btn" data-act="files-bc-copy" data-path="' + this.escAttr(fullPath) + '" title="' + this.escAttr(this._fileT('files_copy_path')) + '" aria-label="' + this.escAttr(this._fileT('files_copy_path')) + '">'
                + '<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>'
                + '</button>'
                + '<button type="button" class="fb-action-btn fb-collapse-btn" data-act="files-bc-collapse" title="' + this.escAttr(this._fileT('files_bc_collapse')) + '" aria-label="' + this.escAttr(this._fileT('files_bc_collapse')) + '">'
                + '<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polyline points="18 15 12 9 6 15"/></svg>'
                + '<span>' + this._fileTHtml('files_bc_collapse') + '</span>'
                + '</button>'
                + '</span>';
        }
        return html;
    }

    _installBreadcrumbResizeObserver(bc) {
        if (!bc || bc._omtBcResizeObserved || typeof ResizeObserver === 'undefined') return;
        bc._omtBcResizeObserved = true;
        const ro = new ResizeObserver(() => {
            const state = this._fileState();
            if (!state._breadcrumbSpec || state._breadcrumbExpanded) return;
            const { path, fileName } = state._breadcrumbSpec;
            this._renderBreadcrumb(path, fileName, { preserveExpanded: true });
        });
        ro.observe(bc);
    }

    _renderBreadcrumb(path, fileName, { preserveExpanded = false } = {}) {
        this._updateFilesNavBack();
        const bc = this._filesElement('fileBreadcrumb');
        if (!bc) return;
        const parent = this._filesElement('filesParentDir');
        if (parent) {
            parent.disabled = !fileName && (this._fileIsRootPath(path) || path === '~');
            parent.dataset.path = fileName ? path : this._fileParentPath(path);
        }
        const fullPath = fileName ? this._fileJoin(path, fileName) : path;
        bc.dataset.dir = path;
        bc.dataset.path = fullPath;
        const state = this._fileState();
        if (!preserveExpanded && state._breadcrumbLastPath !== fullPath) {
            state._breadcrumbExpanded = false;
        }
        state._breadcrumbLastPath = fullPath;
        state._breadcrumbSpec = { path, fileName };
        this._installBreadcrumbResizeObserver(bc);

        const { segments, sep } = this._buildBreadcrumbSegments(path, fileName);
        const setHtml = (html) => {
            bc.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
        };

        if (state._breadcrumbExpanded) {
            bc.classList.add('is-expanded');
            bc.classList.remove('is-collapsed');
            bc.parentElement?.classList?.add('is-bc-expanded');
            setHtml(this._formatBreadcrumbHtml(segments, sep, { expanded: true, fullPath }));
            return;
        }

        bc.classList.remove('is-expanded');
        bc.classList.remove('is-collapsed');
        bc.parentElement?.classList?.remove('is-bc-expanded');
        setHtml(this._formatBreadcrumbHtml(segments, sep, { expanded: false, fullPath }));

        const measured = bc.clientWidth > 0;
        const overflows = () => measured ? bc.scrollWidth > bc.clientWidth + 1 : false;
        const fallbackOverflow = !measured && (segments.length > 5 || fullPath.length > 42);
        if (!overflows() && !fallbackOverflow) return;

        if (segments.length <= 3) {
            bc.classList.add('is-collapsed');
            // Even with <=3 segments (e.g. a very long directory or filename on narrow screens),
            // append an expand button so the user can reveal/copy the full path.
            const expandBtnHtml = '<button type="button" class="fb-ellipsis" data-act="files-bc-expand" title="'
                + this.escAttr(this._fileT('files_bc_expand')) + '" aria-label="' + this.escAttr(this._fileT('files_bc_expand')) + '">…</button>';
            setHtml(this._formatBreadcrumbHtml(segments, sep, { expanded: false, fullPath }) + expandBtnHtml);
            return;
        }
        if (fallbackOverflow) {
            bc.classList.add('is-collapsed');
            const end = Math.max(2, segments.length - 2);
            setHtml(this._formatBreadcrumbHtml(segments, sep, { collapsedRange: { start: 1, end }, fullPath }));
            return;
        }
        // Collapse whole middle segments into a single `…` before enabling tail-only
        // ellipsis so ancestor segments never shrink into 1-char stubs like `o / f.`.
        let stillOverflows = true;
        for (let end = 2; end <= segments.length - 1; end++) {
            setHtml(this._formatBreadcrumbHtml(segments, sep, { collapsedRange: { start: 1, end }, fullPath }));
            if (!overflows()) {
                stillOverflows = false;
                break;
            }
        }
        if (stillOverflows) {
            bc.classList.add('is-collapsed');
        }
    }

    _toggleFilesBreadcrumbExpanded(expanded) {
        const state = this._fileState();
        if (!state._breadcrumbSpec) return;
        state._breadcrumbExpanded = Boolean(expanded);
        this._renderBreadcrumb(state._breadcrumbSpec.path, state._breadcrumbSpec.fileName, { preserveExpanded: true });
    }

    _copyFilesBreadcrumbPath(el) {
        const path = el?.getAttribute('data-path') || this._filesElement('fileBreadcrumb')?.dataset?.path || '';
        if (!path) return;
        if (typeof this._copyTipTextValue === 'function') {
            this._copyTipTextValue(path, el);
        } else {
            this.copyFilePath(path);
        }
    }

    _editFilesPath() {
        const editor = this._filesElement('filePathEditor');
        if (!editor?.hidden) return;
        const breadcrumb = this._filesElement('fileBreadcrumb');
        const pencil = this._filesElement('filePathEdit');
        const input = this._filesElement('filePathInput');
        input.value = breadcrumb.dataset.path || this._fileState().fileManagerEditing || this._fileState().fileManagerPath;
        breadcrumb.hidden = true;
        pencil.hidden = true;
        editor.hidden = false;
        const sid = this._fileSurfaceSessionId();
        const baseDir = breadcrumb.dataset.dir || this._fileState().fileManagerPath || '~';
        let requestedHome = false;
        editor.oninput = (event) => {
            if (requestedHome || event.isComposing || !sid || !input.value.startsWith('~/')
                || !(baseDir.startsWith('/') || baseDir.startsWith('~'))) return;
            requestedHome = true;
            const editing = editor.oninput;
            this._fileSend({ type: 'file_list', session_id: sid, cwd: '~' }, msg => {
                if (editor.oninput !== editing || editor.hidden || !input.value.startsWith('~/')
                    || msg?.error || !msg?.cwd?.startsWith('/')) return;
                const home = msg.cwd.replace(/\/+$/, '');
                const start = input.selectionStart;
                const end = input.selectionEnd;
                input.value = home + input.value.slice(1);
                const shift = pos => pos > 0 ? pos + home.length - 1 : 0;
                input.setSelectionRange(shift(start), shift(end));
            }, undefined, { quiet: true });
        };
        editor.onsubmit = (event) => {
            event.preventDefault();
            if (!input.value.trim()) return;
            const scope = this._splitFilePanel(breadcrumb.closest('.files-instance')?.dataset.sessionId);
            if (scope) this._focusSplitFilesPanel(scope);
            const paths = window.__omtTerminalPathLinks;
            const base = breadcrumb.dataset.dir || this._fileState().fileManagerPath || '~';
            const target = paths.resolveFilesPath(input.value, base);
            this._closeFilesPathEditor();
            paths.navigateFilesPath(this, target);
        };
        editor.onkeydown = (event) => {
            if (event.isComposing || event.keyCode === 229 || event.key !== 'Escape') return;
            event.preventDefault();
            event.stopPropagation();
            this._closeFilesPathEditor({ restoreFocus: true });
        };
        input.focus();
        input.select();
    }

    _closeFilesPathEditor({ restoreFocus = false } = {}) {
        const editor = this._filesElement('filePathEditor');
        if (!editor || editor.hidden) return;
        editor.hidden = true;
        editor.onsubmit = null;
        editor.oninput = null;
        editor.onkeydown = null;
        this._filesElement('fileBreadcrumb').hidden = false;
        const pencil = this._filesElement('filePathEdit');
        pencil.hidden = false;
        if (restoreFocus) pencil.focus();
    }

    _renderFileList(items, path, revealName = null) {
        const list = this._filesElement('fileList');
        if (!this._filesScope || this._filesScope.sid === this._activeFilesSessionId) {
            this._cancelFileLongPress?.(); // the pressed row is being replaced
        }
        this._syncFilesHideDotfilesControl();
        // Raw listing — the filter input re-renders from this on every
        // keystroke, no new file_list round-trip.
        this._fileState()._lastFileListItems = items;
        this._fileState()._lastFileListPath = path;
        // Entries arrive over the wire from omtc; one with a non-string name
        // is malformed (or hostile) — skip it instead of throwing mid-render
        // and leaving the whole panel blank (R13c).
        items = items.filter(item => {
            if (item && typeof item.name === 'string') return true;
            console.warn('omta: skipping file entry with non-string name', item);
            return false;
        });
        // Name filter (toolbar input): client-side substring on the CURRENT
        // listing — re-renders on each keystroke from the stored items, no
        // new file_list round-trip.
        const q = String(this._fileState()._filesFilterText || '').trim().toLowerCase();
        if (q) {
            items = items.filter(item => item.name === revealName || item.name.toLowerCase().includes(q));
        } else if (this._filesHideDotfiles()) {
            items = items.filter(item => item.name === revealName || !item.name.startsWith('.'));
        }
        const sortOwner = this._filesScope?.files || this._getFilesInstance(this._activeFilesSessionId) || this;
        const { key, direction } = sortOwner.listSort || { key: 'name', direction: 1 };
        const sortValue = item => key === 'size'
            ? (Number.isFinite(item.size) ? item.size : NaN)
            : (typeof item.mod_time === 'string' ? Date.parse(item.mod_time) : NaN);
        items.sort((a, b) => {
            const kind = Number(this._fileItemActsAsDir(b)) - Number(this._fileItemActsAsDir(a));
            if (kind) return kind;
            const name = a.name.localeCompare(b.name);
            if (key === 'name') return direction * name;
            const first = sortValue(a), second = sortValue(b);
            // Missing values stay below known metadata in either direction.
            const missing = Number(!Number.isFinite(first)) - Number(!Number.isFinite(second));
            return missing || direction * (first - second) || name;
        });

        let html = this._fileListHeader(key, direction);
        if (items.length === 0) {
            const emptyKey = q ? 'files_filter_empty' : 'files_empty_directory';
            html += '<div style="padding:20px;color:var(--omt-subtle);font-size:13px;text-align:center">' + this._fileTHtml(emptyKey) + '</div>';
        }

        const state = this._fileState();
        const multiSelect = Boolean(state._multiSelectMode);
        const selected = state._selectedPaths instanceof Set ? state._selectedPaths : (state._selectedPaths = new Set());
        list.classList.toggle('is-multiselect', multiSelect);

        const dateFormat = new Intl.DateTimeFormat(undefined, { year: '2-digit', month: '2-digit', day: '2-digit' });
        const clockFormat = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23' });
        // Store items for context menu / info / range selection
        state._currentFileItems = {};
        state._visibleFilePaths = [];
        items.forEach(item => {
            const fullPath = this._fileJoin(path, item.name);
            state._currentFileItems[fullPath] = item;
            state._visibleFilePaths.push(fullPath);
        });
        // Prune stale selected paths no longer present in the current directory
        for (const p of Array.from(selected)) {
            if (!state._currentFileItems[p]) selected.delete(p);
        }

        items.forEach(item => {
            const actsAsDir = this._fileItemActsAsDir(item);
            const brokenLink = this._fileItemIsBrokenSymlink(item);
            const kindClass = actsAsDir ? 'is-dir' : 'is-file';
            const fullPath = this._fileJoin(path, item.name);
            const isSelected = multiSelect && selected.has(fullPath);
            const extraClasses = [
                item.is_symlink ? 'is-symlink' : '',
                brokenLink ? 'is-broken-link' : '',
                isSelected ? 'is-selected' : '',
                item.name === revealName ? 'is-revealed' : '',
            ].filter(Boolean).join(' ');
            const size = actsAsDir ? '-' : this._formatSize(item.size);
            const modified = new Date(typeof item.mod_time === 'string' ? item.mod_time : '');
            const validTime = !Number.isNaN(modified.getTime());
            const time = validTime ? '<span>' + this.escHtml(dateFormat.format(modified)) + '</span>'
                + '<span>' + this.escHtml(clockFormat.format(modified)) + '</span>' : '—';
            const timeTitle = validTime ? modified.toLocaleString() : '';
            // data-kind carries the click target the inline handler used to
            // encode: broken symlinks show info, dirs navigate, files open.
            const clickKind = brokenLink ? 'info' : actsAsDir ? 'dir' : 'open';
            const checkHtml = multiSelect
                ? '<span class="fi-check' + (isSelected ? ' is-checked' : '') + '" role="checkbox" aria-checked="' + String(isSelected) + '" aria-label="' + this.escAttr(item.name) + '">'
                    + (isSelected ? '<svg viewBox="0 0 24 24" width="12" height="12" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polyline points="20 6 9 17 4 12"/></svg>' : '')
                    + '</span>'
                : '';

            const nameVisualLen = this._fileNameVisualLen(item.name);
            const nameClasses = [
                'fi-name',
                nameVisualLen >= 18 ? 'is-long-name' : '',
                nameVisualLen >= 30 ? 'is-very-long-name' : '',
            ].filter(Boolean).join(' ');

            html += '<div class="file-item ' + kindClass + ' ' + extraClasses + '" data-act="file-item" data-kind="' + clickKind + '" data-path="' + this.escAttr(fullPath) + '">' +
                checkHtml +
                this._fileIconHtml(actsAsDir, item) +
                '<span class="' + nameClasses + '" title="' + this.escAttr(item.name) + '">' + this.escHtml(item.name) + '</span>' +
                '<span class="fi-size">' + size + '</span>' +
                '<span class="fi-time" title="' + this.escAttr(timeTitle) + '">' + time + '</span>' +
                '</div>';
        });

        list.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
        this._renderFilesBulkBar();
        if (revealName) list.querySelector('.file-item.is-revealed')?.scrollIntoView?.({ block: 'center' });
    }

    _fileNameVisualLen(name) {
        const s = String(name || '');
        let w = 0;
        for (let i = 0; i < s.length; i++) {
            w += s.charCodeAt(i) > 0x7f ? 1.8 : 1;
        }
        return w;
    }

    _ensureFilesBulkBar() {
        let bar = this._filesElement('fileBulkBar');
        if (bar) return bar;
        const list = this._filesElement('fileList');
        if (!list || !list.parentElement) return null;
        bar = document.createElement('div');
        bar.className = 'files-bulk-bar';
        bar.dataset.fileId = 'fileBulkBar';
        bar.hidden = true;
        list.parentElement.insertBefore(bar, list);
        return bar;
    }

    _renderFilesBulkBar() {
        const state = this._fileState();
        const bar = this._ensureFilesBulkBar();
        if (!bar) return;
        if (!state._multiSelectMode) {
            bar.hidden = true;
            bar.textContent = '';
            return;
        }
        const selected = state._selectedPaths instanceof Set ? state._selectedPaths : new Set();
        const visible = Array.isArray(state._visibleFilePaths) ? state._visibleFilePaths : [];
        const count = selected.size;
        const allSelected = visible.length > 0 && visible.every(p => selected.has(p));
        bar.hidden = false;
        const html = '<span class="files-bulk-count">' + this.escHtml(this._fileT('files_selected_count', { count })) + '</span>'
            + '<div class="files-bulk-actions">'
            + '<button type="button" class="header-btn" data-act="files-bulk-select-all">'
            + this._fileTHtml(allSelected ? 'files_deselect_all' : 'files_select_all') + '</button>'
            + '<button type="button" class="header-btn" data-act="files-bulk-copy"' + (count ? '' : ' disabled') + '>'
            + this._fileMenuIconSvg('copy') + '<span>' + this._fileTHtml('files_copy_to') + '</span></button>'
            + '<button type="button" class="header-btn" data-act="files-bulk-move"' + (count ? '' : ' disabled') + '>'
            + this._fileMenuIconSvg('move') + '<span>' + this._fileTHtml('files_move_to') + '</span></button>'
            + '<button type="button" class="header-btn file-del-btn" data-act="files-bulk-delete"' + (count ? '' : ' disabled') + '>'
            + this._fileMenuIconSvg('delete') + '<span>' + this._fileTHtml('delete') + '</span></button>'
            + '<button type="button" class="header-btn" data-act="files-bulk-cancel">'
            + this._fileTHtml('cancel') + '</button>'
            + '</div>';
        bar.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
    }

    _enterFilesMultiSelect(initialPath = null) {
        const state = this._fileState();
        state._multiSelectMode = true;
        if (!(state._selectedPaths instanceof Set)) state._selectedPaths = new Set();
        if (initialPath) {
            state._selectedPaths.add(initialPath);
            state._lastSelectedPath = initialPath;
        }
        if (Array.isArray(state._lastFileListItems)) {
            this._renderFileList(state._lastFileListItems, state._lastFileListPath);
        } else {
            this._renderFilesBulkBar();
        }
    }

    _exitFilesMultiSelect(rerender = true) {
        const state = this._fileState();
        const wasActive = Boolean(state._multiSelectMode);
        state._multiSelectMode = false;
        state._lastSelectedPath = null;
        if (state._selectedPaths instanceof Set) state._selectedPaths.clear();
        if (rerender && wasActive && Array.isArray(state._lastFileListItems)) {
            this._renderFileList(state._lastFileListItems, state._lastFileListPath);
        } else {
            this._renderFilesBulkBar();
        }
    }

    _toggleFileSelection(path, shiftKey = false) {
        const state = this._fileState();
        if (!(state._selectedPaths instanceof Set)) state._selectedPaths = new Set();
        const visible = Array.isArray(state._visibleFilePaths) ? state._visibleFilePaths : [];
        if (shiftKey && state._lastSelectedPath && visible.includes(state._lastSelectedPath) && visible.includes(path)) {
            const a = visible.indexOf(state._lastSelectedPath);
            const b = visible.indexOf(path);
            const [lo, hi] = a <= b ? [a, b] : [b, a];
            for (let i = lo; i <= hi; i++) state._selectedPaths.add(visible[i]);
        } else if (state._selectedPaths.has(path)) {
            state._selectedPaths.delete(path);
        } else {
            state._selectedPaths.add(path);
        }
        state._lastSelectedPath = path;
        if (Array.isArray(state._lastFileListItems)) {
            this._renderFileList(state._lastFileListItems, state._lastFileListPath);
        } else {
            this._renderFilesBulkBar();
        }
    }

    _toggleFilesSelectAll() {
        const state = this._fileState();
        if (!(state._selectedPaths instanceof Set)) state._selectedPaths = new Set();
        const visible = Array.isArray(state._visibleFilePaths) ? state._visibleFilePaths : [];
        const allSelected = visible.length > 0 && visible.every(p => state._selectedPaths.has(p));
        if (allSelected) {
            for (const p of visible) state._selectedPaths.delete(p);
        } else {
            for (const p of visible) state._selectedPaths.add(p);
        }
        if (Array.isArray(state._lastFileListItems)) {
            this._renderFileList(state._lastFileListItems, state._lastFileListPath);
        } else {
            this._renderFilesBulkBar();
        }
    }

    _fileListHeader(key, direction) {
        return '<div class="file-list-header">' + ['name', 'size', 'updated'].map(column => {
            const caption = this._fileT('files_sort_' + column);
            const current = column === key;
            const sortLabel = current
                ? this._fileT(direction === 1 ? 'files_sort_ascending' : 'files_sort_descending', { column: caption })
                : caption;
            const indicator = current ? (direction === 1 ? ' ↑' : ' ↓') : '';
            return '<button type="button" data-act="files-sort" data-sort="' + column
                + '" aria-label="' + this.escAttr(sortLabel)
                + '" aria-pressed="' + current + '" title="' + this.escAttr(sortLabel) + '">'
                + this.escHtml(caption) + '<span aria-hidden="true">' + indicator + '</span></button>';
        }).join('') + '</div>';
    }

    _sortFileList(button) {
        const key = button.dataset.sort;
        const state = this._fileState();
        if (state.fileManagerEditing || !Array.isArray(state._lastFileListItems)) return;
        const owner = this._filesScope?.files || this._getFilesInstance(this._activeFilesSessionId) || this;
        const previous = owner.listSort || { key: 'name', direction: 1 };
        owner.listSort = { key, direction: previous.key === key ? -previous.direction : 1 };
        const hadFocus = document.activeElement === button;
        this._renderFileList(state._lastFileListItems, state._lastFileListPath);
        if (hadFocus) this._filesElement('fileList')?.querySelector('[data-sort="' + key + '"]')?.focus({ preventScroll: true });
    }

    _fileWindowsParts(path) {
        const match = String(path || '').match(/^([A-Za-z]):[\\/]?(.*)$/);
        if (!match) return null;
        return {
            drive: match[1].toUpperCase() + ':',
            parts: (match[2] || '').split(/[\\/]+/).filter(Boolean),
        };
    }

    _fileBuildWindowsPath(drive, parts) {
        const rest = (parts || []).filter(Boolean).join('\\');
        return drive + '\\' + rest;
    }

    _fileIsRootPath(path) {
        const winPath = this._fileWindowsParts(path);
        if (winPath) return winPath.parts.length === 0;
        return String(path || '/') === '/';
    }

    _fileJoin(base, name) {
        const winPath = this._fileWindowsParts(base);
        if (winPath) return this._fileBuildWindowsPath(winPath.drive, winPath.parts.concat(String(name)));
        return (base === '/' ? '' : base) + '/' + name;
    }

    _fileParentPath(path) {
        const winPath = this._fileWindowsParts(path);
        if (winPath) return this._fileBuildWindowsPath(winPath.drive, winPath.parts.slice(0, -1));
        return String(path || '/').split('/').slice(0, -1).join('/') || '/';
    }

    _fileBaseName(path) {
        const winPath = this._fileWindowsParts(path);
        if (winPath) return winPath.parts[winPath.parts.length - 1] || winPath.drive;
        return String(path || '').split('/').pop();
    }

    _fileDirName(path) {
        const winPath = this._fileWindowsParts(path);
        if (winPath) return this._fileBuildWindowsPath(winPath.drive, winPath.parts.slice(0, -1));
        return String(path || '/').substring(0, String(path || '/').lastIndexOf('/')) || '/';
    }

    _fileTrimTrailingSep(path) {
        const winPath = this._fileWindowsParts(path);
        if (winPath) return this._fileBuildWindowsPath(winPath.drive, winPath.parts);
        return String(path || '/').replace(/\/+$/, '') || '/';
    }

    async fileSwitchWindowsDrive(anchorEl, event) {
        if (event?.preventDefault) event.preventDefault();
        if (event?.stopPropagation) event.stopPropagation();
        this._hideFileDriveMenu();
        const context = this._fileSurfaceContext();
        this._fileSend({
            type: 'file_list_drives',
            session_id: this._fileSurfaceSessionId(),
            cwd: this._fileState().fileManagerPath,
        }, (msg) => {
            if (!context.stillCurrent()) return;
            if (msg.error) {
                this._fileMessage(this._fileT('error_title'), this._errorCodeLine('FILES_OP_FAILED', this._fileT('files_error_prefix', { message: msg.error })), 'error');
                return;
            }
            let drives;
            try {
                drives = JSON.parse(msg.data || '[]');
            } catch {
                this._fileMessage(this._fileT('error_title'), this._fileT('files_invalid_response'), 'error');
                return;
            }
            if (!Array.isArray(drives) || drives.length === 0) {
                this._fileMessage(this._fileT('files_switch_drive'), this._fileT('files_switch_drive_none'), 'error');
                return;
            }
            this._showFileDriveMenu(anchorEl, drives);
        });
    }

    _showFileDriveMenu(anchorEl, drives) {
        const menu = this._filesElement('fileDriveMenu');
        if (!menu) return;
        const normalized = drives
            .map(drive => String(drive || '').trim())
            .filter(Boolean)
            .map(drive => {
                const winPath = this._fileWindowsParts(drive);
                return winPath ? `${winPath.drive}\\` : drive;
            })
            .sort((a, b) => a.localeCompare(b));
        menu.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(normalized.map(drive => {
            const label = this._fileWindowsParts(drive)?.drive || drive;
            return `<div class="ctx-item" data-icon-key="file-drive" data-drive-root="${this.escAttr(drive)}">${this.escHtml(label)}</div>`;
        }).join(''));
        this._hydrateContextMenuIcons?.(menu, ['commonContextIcons']);
        menu.querySelectorAll('[data-drive-root]').forEach(item => {
            item.addEventListener('click', () => {
                this._hideFileDriveMenu();
                this.fileListDir(item.getAttribute('data-drive-root'));
            });
        });
        const rect = anchorEl?.getBoundingClientRect
            ? anchorEl.getBoundingClientRect()
            : { left: 0, bottom: 0 };
        menu.style.display = 'block';
        menu.style.left = rect.left + 'px';
        menu.style.top = (rect.bottom + 4) + 'px';
        const bounds = menu.getBoundingClientRect();
        if (bounds.right > window.innerWidth) {
            menu.style.left = Math.max(4, window.innerWidth - bounds.width - 4) + 'px';
        }
        if (bounds.bottom > window.innerHeight) {
            menu.style.top = Math.max(4, rect.top - bounds.height - 4) + 'px';
        }
        setTimeout(() => {
            const handler = (e) => {
                if (!menu.contains(e.target) && !(anchorEl && anchorEl.contains && anchorEl.contains(e.target))) {
                    this._hideFileDriveMenu();
                    document.removeEventListener('click', handler, true);
                    document.removeEventListener('contextmenu', handler, true);
                    document.removeEventListener('touchstart', handler, true);
                }
            };
            document.addEventListener('click', handler, true);
            document.addEventListener('contextmenu', handler, true);
            document.addEventListener('touchstart', handler, true);
            this._fileDriveMenuCloser = handler;
        }, 0);
    }

    _hideFileDriveMenu() {
        const menu = this._filesElement('fileDriveMenu');
        if (menu) menu.style.display = 'none';
        if (this._fileDriveMenuCloser) {
            document.removeEventListener('click', this._fileDriveMenuCloser, true);
            document.removeEventListener('contextmenu', this._fileDriveMenuCloser, true);
            document.removeEventListener('touchstart', this._fileDriveMenuCloser, true);
            this._fileDriveMenuCloser = null;
        }
    }

    _filesHideDotfiles() {
        try {
            return localStorage.getItem('files_hide_dotfiles') === '1';
        } catch (e) {
            return false;
        }
    }

    _syncFilesHideDotfilesControl() {
        const enabled = this._filesHideDotfiles();
        const btn = this._filesElement('filesHideDotfilesToggle');
        if (btn) {
            btn.classList.toggle('is-active', enabled);
            btn.setAttribute('aria-pressed', enabled ? 'true' : 'false');
            const label = enabled ? this._fileT('files_show_dotfiles') : this._fileT('files_hide_dotfiles');
            btn.setAttribute('aria-label', label);
            btn.setAttribute('title', label);
        }
    }

    // Name filter input (toolbar): keystrokes re-render the current listing
    // from the stored raw items; navigation clears the filter — a fresh
    // directory is a fresh intent. Bound PER INSTANCE ROOT: every session's
    // Files DOM is a template clone carrying its own #fileFilterInput, so a
    // one-time global getElementById bind only ever reached the first
    // mounted root — the filter looked dead in every other session.
    _initFilesFilterOnce(root) {
        const input = root && root.querySelector(':is(#fileFilterInput, [data-file-id="fileFilterInput"])');
        if (!input) return;
        if (!this._filesFilterBoundInputs) this._filesFilterBoundInputs = new WeakSet();
        if (this._filesFilterBoundInputs.has(input)) return;
        this._filesFilterBoundInputs.add(input);
        const apply = () => {
            this._fileState()._filesFilterText = input.value;
            if (Array.isArray(this._fileState()._lastFileListItems)) {
                this._renderFileList(this._fileState()._lastFileListItems, this._fileState()._lastFileListPath);
            }
        };
        input.addEventListener('input', apply);
        input.addEventListener('keydown', (e) => {
            if (e.key === 'Enter' && !e.isComposing && input.value.startsWith('~/')
                && this._fileState().fileManagerPath?.startsWith('/')) {
                e.preventDefault();
                const path = input.value;
                input.value = '';
                apply();
                window.__omtTerminalPathLinks.navigateFilesPath(this, path);
                return;
            }
            if (e.key === 'Escape') {
                input.value = '';
                apply();
                input.blur();
                // Collapse the mobile filter bar if this input was opened via
                // the magnifier toggle (no-op on desktop: no open class).
                const bar = input.closest(':is(#fileToolbar, [data-file-id="fileToolbar"])');
                if (bar && bar.classList.contains('files-filter-open')) {
                    bar.classList.remove('files-filter-open');
                    const toggle = bar.querySelector('.files-filter-toggle');
                    if (toggle) toggle.setAttribute('aria-expanded', 'false');
                }
            }
        });
    }

    // Mobile: the name-filter input collapses behind the magnifier toggle
    // (pure CSS media query swaps visibility — see .files-filter-toggle).
    // Opening focuses the input; closing empties it so no invisible query is
    // left narrowing the list. Desktop is unaffected: the icon is
    // display:none there and the input always shows.
    toggleFilesFilterBar(btn) {
        const bar = btn.closest(':is(#fileToolbar, [data-file-id="fileToolbar"])');
        if (!bar) return;
        const open = !bar.classList.contains('files-filter-open');
        bar.classList.toggle('files-filter-open', open);
        btn.setAttribute('aria-expanded', open ? 'true' : 'false');
        const input = bar.querySelector(':is(#fileFilterInput, [data-file-id="fileFilterInput"])');
        if (!input) return;
        if (open) {
            input.focus();
        } else {
            // Route through the per-root input binding: it updates
            // _filesFilterText and re-renders the current listing.
            input.value = '';
            input.dispatchEvent(new Event('input', { bubbles: true }));
        }
    }

    _clearFilesFilter() {
        this._fileState()._filesFilterText = '';
        const input = this._filesElement('fileFilterInput');
        if (input && input.value) input.value = '';
    }

    toggleFilesHideDotfiles() {        const enabled = !this._filesHideDotfiles();
        try {
            if (enabled) localStorage.setItem('files_hide_dotfiles', '1');
            else localStorage.removeItem('files_hide_dotfiles');
        } catch (e) {}
        this._syncFilesHideDotfilesControl();
        this.fileListDir(this._fileState().fileManagerPath);
    }

    refreshFiles() {
        this.fileListDir(this._fileState().fileManagerPath || '/');
    }

    _formatSize(bytes) {
        if (bytes == null) return '-';
        if (bytes === 0) return '0 B';
        const units = ['B', 'KB', 'MB', 'GB', 'TB'];
        const i = Math.floor(Math.log(bytes) / Math.log(1024));
        const val = bytes / Math.pow(1024, i);
        return val.toFixed(i === 0 ? 0 : 1) + ' ' + units[i];
    }

    _formatTime(ts) {
        if (!ts) return '';
        try {
            const d = new Date(ts);
            const now = new Date();
            const diffMs = now - d;
            const diffMin = Math.floor(diffMs / 60000);
            if (diffMin < 1) return this._fileT('time_just_now');
            if (diffMin < 60) return this._fileT('time_minutes_ago', { count: diffMin });
            const diffHr = Math.floor(diffMin / 60);
            if (diffHr < 24) return this._fileT('time_hours_ago', { count: diffHr });
            const diffDay = Math.floor(diffHr / 24);
            if (diffDay < 30) return this._fileT('time_days_ago', { count: diffDay });
            return d.toLocaleDateString('en-US', { month: 'short', day: 'numeric' });
        } catch {
            return '';
        }
    }

    _isTextFile(name) {
        const textExts = ['.txt','.json','.yaml','.yml','.toml','.md','.sh','.bash','.zsh',
            '.conf','.cfg','.ini','.env','.csv','.log','.xml','.html','.htm','.css','.js',
            '.ts','.jsx','.tsx','.go','.py','.rs','.rb','.java','.c','.cpp','.h','.hpp',
            '.sql','.properties','.gitignore','.dockerignore','.editorconfig','.Makefile',
            '.Dockerfile','.tf','.hcl','.vue','.svelte','.scss','.less','.php','.pl',
            '.lua','.r','.R','.m','.mm','.swift','.kt','.kts','.dart','.gradle',
            '.cmake','.mk','.proto','.graphql','.gql','.tfvars','.jsonnet','.libsonnet',
            '.markdown','.mdown'];
        // Check extension
        const dotIdx = name.lastIndexOf('.');
        if (dotIdx !== -1) {
            const ext = name.substring(dotIdx).toLowerCase();
            if (textExts.includes(ext)) return true;
        }
        // Check exact filename matches
        const exactNames = ['Makefile','Dockerfile','Vagrantfile','.gitignore','.dockerignore',
            '.editorconfig','.env','.env.local','.env.production','.env.development',
            '.env.staging','.env.test','.gitmodules','.gitattributes','LICENSE','README'];
        if (exactNames.includes(name)) return true;
        // Dotfiles without extension are typically config files (text)
        if (name.startsWith('.') && dotIdx === 0) return true;
        return false;
    }

    _fileExt(name) {
        const dotIdx = name.lastIndexOf('.');
        return dotIdx !== -1 ? name.substring(dotIdx + 1).toLowerCase() : '';
    }

    _isMarkdownFile(name) {
        const ext = this._fileExt(name);
        return ext === 'md' || ext === 'markdown' || ext === 'mdown';
    }

    _isJsonFile(name) {
        return this._fileExt(name) === 'json';
    }

    _isPdfFile(name) {
        return this._fileExt(name) === 'pdf';
    }

    // Extension → Blob type for the media preview. Also the allow-list of
    // types a device-reported MIME may select (see _previewMime).
    _mediaTypeTable() {
        this._fileMediaTypeTable = this._fileMediaTypeTable || {
            jpg: 'image/jpeg',
            jpeg: 'image/jpeg',
            png: 'image/png',
            gif: 'image/gif',
            webp: 'image/webp',
            bmp: 'image/bmp',
            svg: 'image/svg+xml',
            mp4: 'video/mp4',
            webm: 'video/webm',
            mov: 'video/quicktime',
            m4v: 'video/mp4',
            mp3: 'audio/mpeg',
            wav: 'audio/wav',
            ogg: 'audio/ogg',
            flac: 'audio/flac',
            m4a: 'audio/mp4',
        };
        return this._fileMediaTypeTable;
    }

    _mediaMimeType(name) {
        return this._mediaTypeTable()[this._fileExt(name)] || '';
    }

    // Media type without parameters, lowercased:
    // 'IMAGE/SVG+XML; charset=utf-8' → 'image/svg+xml'.
    _mimeEssence(mime) {
        return String(mime || '').split(';')[0].trim().toLowerCase();
    }

    // Chromium/Android WebView often rejects 'video/quicktime' even when the
    // .mov container carries standard H.264/AAC playable as 'video/mp4'.
    _resolvePlayableVideoMime(mime) {
        const essence = this._mimeEssence(mime);
        if (essence !== 'video/quicktime') return essence;
        try {
            const probeEl = typeof document !== 'undefined' ? document.createElement('video') : null;
            if (probeEl && typeof probeEl.canPlayType === 'function'
                && !probeEl.canPlayType('video/quicktime')
                && probeEl.canPlayType('video/mp4')) {
                return 'video/mp4';
            }
        } catch (e) {}
        return essence;
    }

    // The Blob type a device-reported MIME may select in the preview, or ''.
    // The probe result is attacker-controlled (a compromised device answers
    // anything; issue #16 W4-01). Handed through verbatim it turned the
    // "SVG previews inline but never opens top-level" guard into an exact-
    // string match that 'image/svg+xml;charset=utf-8' walked past. Only the
    // types the extension table already renders are accepted, so a probe can
    // make the page render what a file of that type renders — nothing else.
    _previewMime(mime) {
        const essence = this._mimeEssence(mime);
        return essence && Object.values(this._mediaTypeTable()).includes(essence) ? essence : '';
    }

    _isMediaFile(name) {
        return !!this._mediaMimeType(name);
    }

    _viewerKindForName(name) {
        if (this._isTextFile(name)) return 'text';
        if (this._isMediaFile(name)) return 'media';
        if (this._isPdfFile(name)) return 'pdf';
        return 'unknown';
    }

    _viewerKindFromMime(mime) {
        // Decided on the normalized type: a stray parameter must not turn a
        // previewable type into "unsupported" (or the other way round).
        const normalized = this._mimeEssence(mime);
        if (!normalized) return 'unsupported-binary';
        if (normalized.startsWith('text/') || normalized === 'application/json' || normalized === 'application/xml') return 'text';
        if (normalized === 'application/pdf') return 'pdf';
        // Only media types the preview can render (see _previewMime); any
        // other image/*, video/*, audio/* is an unknown binary.
        return this._previewMime(normalized) ? 'media' : 'unsupported-binary';
    }

    _renderUnsupportedFile(path, name, mime) {
        const state = this._fileState();
        const host = this._filesElement('fileViewContent');
        const card = document.createElement('section');
        card.className = 'file-download-card';
        const ext = (name.match(/\.([a-z0-9]{1,10})$/i)?.[1] || '').toUpperCase();
        const group = this._fileGroup(ext);
        const badge = document.createElement('div');
        badge.className = 'file-download-icon ' + group;
        badge.setAttribute('aria-hidden', 'true');
        badge.textContent = ext.slice(0, 5) || 'FILE';
        const title = document.createElement('strong');
        title.textContent = name;
        const meta = document.createElement('dl');
        const row = (key, value) => {
            const label = document.createElement('dt');
            label.textContent = this._fileT(key);
            const field = document.createElement('dd');
            field.textContent = value;
            meta.append(label, field);
            return field;
        };
        row('files_info_type', ext || mime || 'application/octet-stream');
        const size = row('files_info_size', '—');
        const hint = document.createElement('span');
        hint.textContent = this._fileT('files_no_preview');
        const download = document.createElement('button');
        download.type = 'button';
        download.className = 'modal-btn primary';
        const sessionId = this._fileSurfaceSessionId();
        const scope = this._filesScope || this._splitFilePanel(sessionId);
        download.addEventListener('click', () => this._withFilesScope(scope, () => {
            if (sessionId === this._fileSurfaceSessionId() && state.fileManagerEditing === path
                && host.contains(card)) void this.fileDownload(path);
        }));
        download.textContent = this._fileT('files_download');
        card.append(badge, title, meta, hint, download);
        host.replaceChildren(card);
        state._fileRawContent = null;
        state._filePreviewSize = null;
        this._filesElement('fileEditorStatus').textContent = '';
        this._filesElement('fileEditorEncoding').style.display = 'none';
        this._updateFileEditorMeta();
        const fill = item => {
            if (!item || !host.contains(card) || this._fileState() !== state || state.fileManagerEditing !== path) return;
            if (item.size != null) {
                size.textContent = this._formatSize(item.size);
                state._filePreviewSize = item.size;
                this._updateFileEditorMeta();
            }
            const modified = Date.parse(item.mod_time);
            if (Number.isFinite(modified)) row('files_info_modified', new Date(modified).toLocaleString());
        };
        const item = state._currentFileItems?.[path];
        if (item?.size != null) fill(item);
        else {
            // Chat links can open a file without first visiting its directory.
            this._fileSend({ type: 'file_list', session_id: sessionId, cwd: this._fileDirName(path) }, msg => {
                if (msg.error || sessionId !== this._fileSurfaceSessionId()) return;
                let items;
                try { items = JSON.parse(msg.data); } catch { return; }
                if (Array.isArray(items)) fill(items.find(entry => entry?.name === name));
            }, undefined, { quiet: true });
        }
    }

    _revokeFilePreviewUrl() {
        const state = this._fileState();
        if (typeof state._fileVideoCleanup === 'function') {
            const cleanup = state._fileVideoCleanup;
            state._fileVideoCleanup = null;
            try { cleanup(); } catch (e) {}
        }
        if (state._fileMediaStreamId) {
            const streamId = state._fileMediaStreamId;
            state._fileMediaStreamId = null;
            this._activeMediaStreams?.delete(streamId);
            const viewEl = this._filesElement('fileViewContent');
            const mediaEl = viewEl?.querySelector('video.file-media-preview, audio.file-media-preview');
            if (mediaEl) {
                try { mediaEl.pause?.(); } catch (e) {}
                try { mediaEl.removeAttribute('src'); mediaEl.load?.(); } catch (e) {}
            }
            const bridge = this._mediaStreamBridge?.();
            if (bridge?.invoke) {
                Promise.resolve(bridge.invoke('media_stream_close', { streamId })).catch(() => {});
            }
        }
        if (!state._filePreviewUrl) return;
        try {
            URL.revokeObjectURL(state._filePreviewUrl);
        } catch (e) {}
        state._filePreviewUrl = null;
    }

    _mediaStreamBridge() {
        const tauri = typeof window !== 'undefined' ? window.__TAURI__ : null;
        const invoke = tauri?.core?.invoke;
        const listen = tauri?.event?.listen;
        if (typeof invoke === 'function' && typeof listen === 'function') {
            return { invoke, listen };
        }
        return null;
    }

    _omtcSupportsFileReadRange(sid) {
        const entry = sid && this.terminals?.[sid];
        const sessionRec = (this.sessions || []).find(s => s && s.id === sid);
        const deviceId = entry?.deviceId || sessionRec?.device_id || '';
        const ver = deviceId && typeof this._deviceOmtcVersion === 'function'
            ? this._deviceOmtcVersion(deviceId)
            : '';
        if (!ver) return true;
        const m = String(ver).match(/^v?(\d+)\.(\d+)\.(\d+)/);
        if (!m) return true;
        const [maj, min, pat] = [Number(m[1]), Number(m[2]), Number(m[3])];
        if (maj !== 5) return maj > 5;
        if (min !== 13) return min > 13;
        return pat >= 3;
    }

    _fileReadRange(sid, ws, path, offset, length, timeoutMs = 15000) {
        return new Promise((resolve) => {
            let settled = false;
            const finish = (res) => {
                if (settled) return;
                settled = true;
                clearTimeout(timer);
                resolve(res);
            };
            const timer = setTimeout(() => {
                finish({ ok: false, error: 'range read timed out', timeout: true });
            }, timeoutMs);
            const sent = this._fileSend({
                type: 'file_read_range',
                session_id: sid,
                cwd: path,
                data: JSON.stringify({ offset, length }),
            }, (msg) => {
                if (msg.error || msg.status === 'error') {
                    finish({ ok: false, error: msg.error || msg.data || 'range read failed' });
                    return;
                }
                let meta = {};
                try { meta = JSON.parse(msg.env || '{}'); } catch (e) {}
                finish({
                    ok: true,
                    dataB64: msg.data || '',
                    offset: Number(meta.offset ?? offset),
                    length: Number(meta.length ?? 0),
                    totalSize: Number(meta.total_size ?? 0),
                });
            }, ws, { quiet: true });
            if (sent === false) {
                finish({ ok: false, error: 'transport not connected' });
            }
        });
    }

    async _ensureMediaStreamListener(bridge) {
        if (!this._activeMediaStreams) this._activeMediaStreams = new Map();
        if (!this._mediaStreamListenPromise) {
            this._mediaStreamListenPromise = Promise.resolve(
                bridge.listen('omt-media-range-req', (event) => {
                    const p = event?.payload || {};
                    const streamId = p.stream_id;
                    const reqId = p.req_id;
                    const offset = Number(p.offset);
                    const length = Number(p.length);
                    const stream = this._activeMediaStreams?.get(streamId);
                    if (!stream || !reqId || !Number.isFinite(offset) || !Number.isFinite(length) || length <= 0) {
                        Promise.resolve(bridge.invoke('media_stream_respond', {
                            streamId: String(streamId || ''),
                            reqId: String(reqId || ''),
                            dataB64: null,
                            error: 'stream closed',
                        })).catch(() => {});
                        return;
                    }
                    void this._fileReadRange(stream.sid, stream.ws, stream.path, offset, length, 18000).then((res) => {
                        if (!this._activeMediaStreams?.has(streamId)) return;
                        return bridge.invoke('media_stream_respond', {
                            streamId,
                            reqId,
                            dataB64: res.ok ? res.dataB64 : null,
                            error: res.ok ? null : (res.error || 'range read failed'),
                        });
                    }).catch(() => {});
                })
            ).catch((err) => {
                this._mediaStreamListenPromise = null;
                throw err;
            });
        }
        return this._mediaStreamListenPromise;
    }

    async _tryOpenMediaStreamPreview({ sid, ws, scope, seq, path, name, mime, statusEl }) {
        const bridge = this._mediaStreamBridge();
        if (!bridge) return false;
        if (!this._omtcSupportsFileReadRange(sid)) return false;
        // Remote/FUSE mounts (e.g. cloud drives) may take several seconds to
        // warm up on first open; allow 8s before giving up on streaming.
        const probe = await this._fileReadRange(sid, ws, path, 0, 1, 8000);
        if (!probe.ok || !Number.isFinite(probe.totalSize) || probe.totalSize <= 0) {
            return false;
        }
        const stale = () => this._withFilesScope(scope, () => {
            if (scope && !this._filesDomAlive()) return true;
            if (this._fileState()._filePreviewSeq !== seq || this._fileState().fileManagerEditing !== path) return true;
            return this._fileSurfaceSessionId() !== sid || (this._filesScope?.sid || this._activeFilesSessionId) !== sid;
        });
        if (stale()) return true;
        try {
            await this._ensureMediaStreamListener(bridge);
        } catch (e) {
            return false;
        }
        const streamMime = mime.startsWith('video/')
            ? (this._resolvePlayableVideoMime(mime) || mime)
            : mime;
        let opened;
        try {
            opened = await bridge.invoke('media_stream_open', {
                totalSize: probe.totalSize,
                mime: streamMime,
            });
        } catch (e) {
            return false;
        }
        if (!opened?.stream_id || !opened?.url) return false;
        if (stale()) {
            Promise.resolve(bridge.invoke('media_stream_close', { streamId: opened.stream_id })).catch(() => {});
            return true;
        }
        this._withFilesScope(scope, () => {
            this._revokeFilePreviewUrl();
            this._activeMediaStreams.set(opened.stream_id, { sid, ws, path });
            this._fileState()._fileMediaStreamId = opened.stream_id;
            this._fileState()._filePreviewSize = probe.totalSize;
            this._updateFileEditorMeta();
            if (statusEl) statusEl.textContent = '';
            this._filesElement('fileEditorContent').value = '';
            this._filesElement('fileEditorEncoding').style.display = 'none';
            const viewEl = this._filesElement('fileViewContent');
            if (!viewEl) return;
            const onPreMetaError = (mediaErr) => {
                // Skip blind full-file RAM fallback for large files when the
                // browser explicitly reports a decode/codec error (codes 3/4):
                // downloading 60+ MB into a Blob won't make an unsupported
                // codec playable and only stalls before showing the error.
                const errCode = mediaErr?.code || 0;
                if ((errCode === 3 || errCode === 4) && probe.totalSize > 32 * 1024 * 1024) {
                    return false;
                }
                let triggered = false;
                this._withFilesScope(scope, () => {
                    if (this._fileState()._fileMediaStreamId !== opened.stream_id) return;
                    triggered = true;
                    this._revokeFilePreviewUrl();
                    void this._loadPreviewBytes(path, name, 'media', mime, { disableStream: true });
                });
                return triggered;
            };
            const onRetry = () => {
                this._withFilesScope(scope, () => {
                    void this._loadPreviewBytes(path, name, 'media', mime);
                });
            };
            if (mime.startsWith('video/')) {
                this._mountVideoPlayer(viewEl, {
                    src: opened.url,
                    name,
                    path,
                    mime: streamMime,
                    isStream: true,
                    onPreMetaError,
                    onRetry,
                });
            } else {
                viewEl.className = '';
                viewEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(
                    '<div class="file-media-wrap file-audio-wrap"><audio class="file-media-preview" controls'
                    + ' preload="metadata" src="' + this.escAttr(opened.url) + '"></audio></div>'
                );
                const mediaEl = viewEl.querySelector('audio.file-media-preview');
                if (mediaEl) {
                    let metaLoaded = false;
                    mediaEl.addEventListener('loadedmetadata', () => { metaLoaded = true; }, { once: true });
                    mediaEl.addEventListener('error', () => {
                        if (!metaLoaded) onPreMetaError();
                    }, { once: true });
                }
            }
        });
        return true;
    }

    _rememberFilePreviewUrl(url) {
        this._revokeFilePreviewUrl();
        this._fileState()._filePreviewUrl = url || null;
    }

    _decodeBase64ToText(b64) {
        return new TextDecoder().decode(this._decodeBase64ToBytes(b64));
    }

    _decodeBase64ToBytes(b64) {
        if (Uint8Array.fromBase64) return Uint8Array.fromBase64(b64 || '');
        const binStr = atob(b64 || '');
        const bytes = new Uint8Array(binStr.length);
        for (let i = 0; i < binStr.length; i++) bytes[i] = binStr.charCodeAt(i);
        return bytes;
    }

    _fileItemActsAsDir(item) {
        return !!item?.is_dir;
    }

    _fileItemIsBrokenSymlink(item) {
        return !!(item?.is_symlink && item?.symlink_broken);
    }

    _fileSymlinkTypeLabel(item, name) {
        if (this._fileItemIsBrokenSymlink(item)) return this._fileT('files_info_symlink_broken');
        if (this._fileItemActsAsDir(item) || item?.symlink_target_is_dir) return this._fileT('files_info_symlink_directory');
        if (item?.is_symlink) return this._fileT('files_info_symlink_file');
        return this._fileItemActsAsDir(item)
            ? this._fileT('files_info_directory')
            : (this._isTextFile(name) ? this._fileT('files_info_text_file') : this._fileT('files_info_detecting'));
    }

    _fileGroup(ext) {
        return /^(ZIP|RAR|TAR|GZ|TGZ|XZ|7Z|BZ2|ZST)$/.test(ext) ? 'archive'
            : /^(DOCX?|ODT|RTF|PAGES)$/.test(ext) ? 'document'
            : /^(XLSX?|ODS|NUMBERS)$/.test(ext) ? 'sheet'
            : /^(PPTX?|ODP|KEY)$/.test(ext) ? 'slides'
            : /^(APK|AAB|IPA|HAP|HPA|DMG|EXE|MSI|DEB|RPM|PKG)$/.test(ext) ? 'package' : 'other';
    }

    _fileIconHtml(folder, item) {
        const ext = this._fileExt(item.name).toUpperCase();
        const group = this._fileGroup(ext);
        let tone = 'text';
        let path = 'M7 8h5M7 12h10M7 16h7';
        if (folder) {
            tone = 'folder';
            path = 'M2 9h20';
        } else if (/^(PNG|JPE?G|WEBP|SVG|BMP|GIF|AVIF|HEIC)$/.test(ext)) {
            tone = 'image';
            path = 'M5 18l5-6 3 3 2-2 4 5M9 8h.1';
        } else if (/^(MP[34]|MOV|OGG|WAV|WEBM|FLAC|M4A|MKV)$/.test(ext)) {
            tone = 'media';
            path = 'M10 10l5 3-5 3z';
        } else if (group === 'archive' || group === 'package') {
            tone = 'archive';
            path = 'M9 3v2h2v2H9v2h2v2H9v2h2v4H9v-2';
        } else if (group === 'sheet' || /^(CSV|TSV)$/.test(ext)) {
            tone = 'sheet';
            path = 'M7 10h10v7H7zM7 13h10M11 10v7';
        } else if (ext === 'PDF' || group === 'slides') {
            tone = 'pdf';
            path = 'M7 15h10M7 18h6M7 12h10';
        } else if (this._isMarkdownFile(item.name)) {
            tone = 'doc';
            path = 'M7 16v-5l2.5 3 2.5-3v5M16 11v5m-1.6-1.6L16 16l1.6-1.6';
        } else if (/^(JSX?|TSX?|MJS|CJS|PY|GO|RS|C|CPP|H|JAVA|KT|SWIFT|SH|CSS|HTML?|JSON|YAML|YML|TOML|SQL|PHP|RB|VUE)$/.test(ext)) {
            tone = 'code';
            path = 'M9 11l-2.5 2.5L9 16m6-5 2.5 2.5L15 16m-2-6-2 7';
        } else if (group === 'document') tone = 'doc';
        const shape = folder ? 'M2 6a2 2 0 0 1 2-2h5l2 2h9a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2z'
            : 'M4 4a2 2 0 0 1 2-2h8l6 6v12a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2zM14 2v6h6';
        let html = '<span class="fi-icon fi-icon-wrap" aria-hidden="true"><span class="fi-icon-base fi-' + tone + '">'
            + '<svg width="21" height="21" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linejoin="round" stroke-linecap="round">'
            + '<path fill="currentColor" fill-opacity=".14" d="' + shape + '"/><path d="' + path + '"/></svg></span>';
        if (item?.is_symlink) {
            html += '<span class="fi-icon-link-badge" aria-hidden="true">&#x21AA;</span>';
        }
        html += '</span>';
        return html;
    }

    // --- Right-click context menu ---
    // Touch long-press → context menu (gitea #10 Files batch): iOS touch
    // long-press does NOT produce a DOM contextmenu event (WebKit), so the
    // rows were dead on iPad/iPhone — only Android (system contextmenu) and
    // desktop right-click had an entry. Single-finger stationary 500ms opens
    // the menu; movement ≥6px (list scroll), lift, cancel, a second finger,
    // or the row set going away (rerender/session switch/view switch)
    // cancels. The fired gesture marks _longPressClickPending so the
    // release's synthesized click cannot click-away the menu or open the
    // file, and the release's touchend is cancelled outright (non-passive)
    // for the same reason. The touchstart itself is never prevented — taps
    // and scrolls must keep working.
    _startFileLongPress(el, ev) {
        if (!el || !ev) return;
        // Cancel any live gesture FIRST, whatever this event is: a new
        // single-finger press replaces it, and a second finger landing (a
        // multi-touch start, touches.length !== 1) kills it (review P2:
        // a stationary second finger must cancel too, not just a moving one).
        this._cancelFileLongPress?.();
        const touches = ev.touches || [];
        if (touches.length !== 1) return;
        const startX = touches[0].clientX;
        const startY = touches[0].clientY;
        const path = el.getAttribute('data-path');
        const sessionId = this._activeFilesSessionId;
        let fired = false;
        let timer = null;
        const removeListeners = () => {
            document.removeEventListener('touchstart', onSecondTouch);
            document.removeEventListener('touchmove', onMove);
            document.removeEventListener('touchend', onEnd);
            document.removeEventListener('touchcancel', onCancel);
        };
        const cancel = () => {
            clearTimeout(timer);
            timer = null;
            removeListeners();
        };
        // A second finger ANYWHERE (not just on file rows, which the delegate
        // covers) turns this into a multi-touch gesture — never a press.
        const onSecondTouch = (e) => {
            if ((e.touches || []).length > 1) cancel();
        };
        const onMove = (e) => {
            const ts = e.touches || [];
            if (ts.length > 1) { cancel(); return; }
            const t = ts[0];
            if (!t || Math.hypot(t.clientX - startX, t.clientY - startY) >= 6) cancel();
        };
        const onEnd = (e) => {
            if (fired) {
                // The menu is open for THIS row; the release's click would
                // click-away the menu and then re-open the file. Cancel the
                // release (non-passive listener) and let the global
                // one-shot click guard catch anything still synthesized.
                if (e.cancelable) e.preventDefault();
            }
            cancel();
        };
        const onCancel = () => cancel();
        document.addEventListener('touchstart', onSecondTouch, { passive: true });
        document.addEventListener('touchmove', onMove, { passive: true });
        document.addEventListener('touchend', onEnd, { passive: false });
        document.addEventListener('touchcancel', onCancel, { passive: true });
        this._fileLongPressCancel = cancel;
        timer = setTimeout(() => {
            timer = null;
            if (this._fileLongPressCancel !== cancel) return; // superseded
            // Scroll tracking is done once the menu is up, but the release
            // swallow and the teardown handle STAY: a touchcancel after the
            // menu opens (system gesture steals the touch) must still clean
            // up, or the stale touchend listener preventDefaults the NEXT
            // gesture's release (review P2).
            document.removeEventListener('touchmove', onMove);
            document.removeEventListener('touchstart', onSecondTouch);
            // Revalidate the target: the row must still be live (a rerender
            // mid-press cancels via _cancelFileLongPress, but check anyway).
            // Direct checks — an HTML-escaped selector breaks on &, ', ",
            // and backslash paths (review P2: /tmp/a&b.txt, C:\Users\...).
            if (!el.isConnected || el.getAttribute('data-path') !== path
                || this._activeFilesSessionId !== sessionId) {
                cancel();
                return;
            }
            fired = true;
            this._fileLongPressCtxAt = Date.now();
            this._fileLongPressCtxPath = path;
            this._longPressClickPending = true; // the app-level one-shot click swallow
            this.showFileContextMenu(
                { clientX: startX, clientY: startY, preventDefault() {}, stopPropagation() {} },
                path);
        }, 500);
    }

    _cancelFileLongPress() {
        // NOTE: _fileLongPressCtxAt is deliberately NOT cleared here — after
        // a FIRED press the release/cancel teardown runs while the Android
        // contextmenu echo may still be in flight; wiping the dedupe stamp
        // would let that echo close+reopen the menu it came from.
        if (this._fileLongPressCancel) {
            try { this._fileLongPressCancel(); } catch (e) { /* gesture teardown */ }
            this._fileLongPressCancel = null;
        }
    }

    _fileMenuIconSvg(kind) {
        const paths = {
            open: '<path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/>',
            view: '<path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7-10-7-10-7z"/><circle cx="12" cy="12" r="3"/>',
            edit: '<path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4z"/>',
            download: '<path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" y1="15" x2="12" y2="3"/>',
            rename: '<path d="M17 3a2.8 2.8 0 1 1 4 4L7.5 20.5 3 21l.5-4.5z"/>',
            copy: '<rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/>',
            move: '<path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/><path d="M12 11l3 3-3 3"/><path d="M9 14h6"/>',
            multiselect: '<rect x="3" y="3" width="18" height="18" rx="3"/><polyline points="8.5 12.5 11 15 16 9.5"/>',
            info: '<circle cx="12" cy="12" r="9"/><path d="M12 16v-4"/><path d="M12 8h.01"/>',
            copypath: '<rect x="8" y="2" width="8" height="4" rx="1"/><path d="M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2"/>',
            insertpath: '<polyline points="4 17 10 11 4 5"/><line x1="12" y1="19" x2="20" y2="19"/>',
            delete: '<path d="M3 6h18"/><path d="M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/><path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6"/>',
        };
        return '<svg class="ctx-item-icon" viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' + (paths[kind] || '') + '</svg>';
    }

    showFileContextMenu(event, path) {
        if (event) {
            if (event.preventDefault) event.preventDefault();
            if (event.stopPropagation) event.stopPropagation();
        }
        try {
            const sel = window.getSelection && window.getSelection();
            if (sel && sel.removeAllRanges) sel.removeAllRanges();
        } catch (e) {}
        this._closeContextMenu();
        const item = this._fileState()._currentFileItems && this._fileState()._currentFileItems[path];
        const isDir = this._fileItemActsAsDir(item);
        const brokenLink = this._fileItemIsBrokenSymlink(item);
        const menu = this._filesElement('fileContextMenu');
        const ctxRow = (act, iconKind, labelKey, extraCls = '') =>
            '<div class="ctx-item' + (extraCls ? ' ' + extraCls : '') + '" data-act="' + act + '" data-path="' + this.escAttr(path) + '">'
            + this._fileMenuIconSvg(iconKind)
            + '<span class="ctx-item-label">' + this._fileTHtml(labelKey) + '</span></div>';

        const baseName = this._fileBaseName(path) || path;
        let html = '';
        if (baseName) {
            html += '<div class="ctx-file-header" title="' + this.escAttr(baseName) + '">'
                + '<span class="ctx-file-name">' + this.escHtml(baseName) + '</span>'
                + '</div><div class="ctx-sep"></div>';
        }
        let primaryHtml = '';
        if (brokenLink) {
            primaryHtml += '';
        } else if (isDir) {
            primaryHtml += ctxRow('file-ctx-open-dir', 'open', 'files_open');
        } else {
            const viewerKind = this._viewerKindForName(this._fileBaseName(path));
            primaryHtml += ctxRow('file-ctx-view', 'view', 'files_view');
            if (viewerKind !== 'media' && viewerKind !== 'pdf') {
                primaryHtml += ctxRow('file-ctx-edit', 'edit', 'files_edit');
            }
            primaryHtml += ctxRow('file-ctx-download', 'download', 'files_download');
        }
        if (primaryHtml) html += primaryHtml + '<div class="ctx-sep"></div>';
        html += ctxRow('file-ctx-multiselect', 'multiselect', 'files_multi_select');
        html += ctxRow('file-ctx-rename', 'rename', 'files_rename');
        html += ctxRow('file-ctx-copy', 'copy', 'files_copy_to');
        html += ctxRow('file-ctx-move', 'move', 'files_move_to');
        html += '<div class="ctx-sep"></div>';
        html += ctxRow('file-ctx-info', 'info', 'files_info');
        html += '<div class="ctx-item" data-act="file-ctx-copypath" data-path="' + this.escAttr(path) + '">'
            + this._fileMenuIconSvg('copypath')
            + '<span class="ctx-item-label">' + this._fileTHtml('files_copy_path') + '</span></div>';
        const owner = this._fileSurfaceSessionId();
        const entry = this.terminals?.[owner];
        const shell = this._shellInfo?.desktop_shell === true || this._shellInfo?.mobile_shell === true;
        if (entry?.isAcp ? entry.acpView?.textarea : shell && owner && this._fileSurfaceWs()?.readyState === WebSocket.OPEN) {
            html += ctxRow('file-ctx-insertpath', 'insertpath', 'files_insert_path');
        }
        menu.dataset.insertOwner = owner || '';
        html += '<div class="ctx-sep"></div>';
        html += ctxRow('file-ctx-delete', 'delete', 'delete', 'danger');

        menu.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
        menu.style.display = 'block';

        // Position: ensure menu stays within viewport
        const rect = menu.getBoundingClientRect();
        let x = event.clientX;
        let y = event.clientY;
        // Temporarily show to measure
        menu.style.left = '0px';
        menu.style.top = '0px';
        const menuW = menu.offsetWidth;
        const menuH = menu.offsetHeight;
        if (x + menuW > window.innerWidth) x = window.innerWidth - menuW - 4;
        if (y + menuH > window.innerHeight) y = window.innerHeight - menuH - 4;
        if (x < 4) x = 4;
        if (y < 4) y = 4;
        menu.style.left = x + 'px';
        menu.style.top = y + 'px';

        // Close on click outside. A contextmenu in the long-press dedupe
        // window is the Android echo of the SAME touch gesture that opened
        // this menu (gitea #10 review P1): the capture-phase closer runs
        // BEFORE the delegate's dedupe, so without this exclusion the echo
        // first CLOSES the menu it originated from.
        const closer = (e) => {
            if (e.type === 'contextmenu' && this._fileLongPressCtxAt
                && Date.now() - this._fileLongPressCtxAt < 800) return;
            if (!menu.contains(e.target)) {
                this._closeContextMenu();
                document.removeEventListener('click', closer, true);
                document.removeEventListener('contextmenu', closer, true);
            }
        };
        setTimeout(() => {
            document.addEventListener('click', closer, true);
            document.addEventListener('contextmenu', closer, true);
        }, 0);
    }

    _closeContextMenu() {
        const menu = this._filesElement('fileContextMenu');
        if (menu) menu.style.display = 'none';
        this._hideFileDriveMenu();
    }

    // --- File open (view mode by default) ---
    fileOpen(path, forceEdit, opts) {
        this._closeFilesPathEditor();
        const navSeq = this._fileState()._filesPathNavSeq = (this._fileState()._filesPathNavSeq || 0) + 1;
        this._fileState()._pendingJumpLine = Number.isInteger(opts?.line) && opts.line > 0 ? opts.line : null;
        this._fileState()._pendingJumpEndLine = Number.isInteger(opts?.endLine) && opts.endLine > 0 ? opts.endLine : null;
        const sessionId = this._fileSurfaceSessionId();
        if (path !== this._fileState().fileManagerEditing) {
            this._pushFilesNavHistory();
            this._updateFilesNavBack();
        }
        const name = this._fileBaseName(path);
        const viewerKind = this._viewerKindForName(name);

        const fromRestore = Boolean(opts?.fromRestore);
        const openOpts = fromRestore ? { fromRestore: true } : undefined;
        if ((viewerKind === 'media' || viewerKind === 'pdf') && !forceEdit) {
            if (openOpts) this._doFileOpen(path, false, viewerKind, '', openOpts);
            else this._doFileOpen(path, false, viewerKind);
            return;
        }

        // For unknown files, probe first
        if (viewerKind === 'unknown' && !forceEdit) {
            let responded = false;
            const stale = () => this._fileSurfaceSessionId() !== sessionId || this._fileState()._filesPathNavSeq !== navSeq;
            const scope = this._filesScope || this._splitFilePanel(sessionId);
            const fallback = setTimeout(() => this._withFilesScope(scope, () => {
                if (responded || stale() || (scope && !this._filesDomAlive())) return;
                responded = true;
                if (openOpts) this._doFileOpen(path, false, 'unsupported-binary', '', openOpts);
                else this._doFileOpen(path, false, 'unsupported-binary');
            }), 1500);
            this._fileSend({
                type: 'file_probe',
                session_id: sessionId,
                cwd: path
            }, (msg) => {
                if (responded) return;
                responded = true;
                clearTimeout(fallback);
                if (stale()) return;
                if (msg.error) {
                    if (fromRestore) {
                        this._saveCachedFilesSessionState(sessionId, {
                            dir: this._fileState().fileManagerPath,
                            file: null,
                        });
                        return;
                    }
                    // A failed probe (missing path, permission, ...) is not a
                    // preview-kind question. An empty mime here would read as
                    // "unsupported binary" and offer a download of a file that
                    // cannot even be opened — surface the real error instead.
                    this._fileMessage(this._fileT('error_title'), this._errorCodeLine('FILES_OP_FAILED', msg.error));
                    return;
                }
                const probedMime = String(msg.data || '');
                const probedKind = this._viewerKindFromMime(probedMime);
                if (probedKind === 'unsupported-binary') {
                    if (openOpts) this._doFileOpen(path, false, probedKind, probedMime, openOpts);
                    else this._doFileOpen(path, false, probedKind, probedMime);
                } else {
                    // A probed media type travels on only in its allow-listed
                    // form (issue #16 W4-01); text keeps its charset parameter.
                    const mimeArg = probedKind === 'media' ? this._previewMime(probedMime) : probedMime;
                    if (openOpts) this._doFileOpen(path, false, probedKind, mimeArg, openOpts);
                    else this._doFileOpen(path, false, probedKind, mimeArg);
                }
            });
            return;
        }

        if (openOpts) this._doFileOpen(path, !!forceEdit, viewerKind, '', openOpts);
        else this._doFileOpen(path, !!forceEdit, viewerKind, '');
    }

    _doFileOpen(path, editMode, viewerKind, viewerMime, opts = {}) {
        const fromRestore = Boolean(opts?.fromRestore);
        const name = this._fileBaseName(path);
        const effectiveViewerKind = viewerKind || this._viewerKindForName(name);
        const supportsEdit = effectiveViewerKind === 'text' || effectiveViewerKind === 'unknown';
        const effectiveViewerMime = viewerMime || '';
        this._fileState().fileManagerEditing = path;
        this._fileState()._fileViewerKind = effectiveViewerKind;
        this._fileState()._fileRawContent = null;
        this._filesElement('fileViewContent').dataset.source = this._fileState()._pendingJumpLine ? 'true' : 'false';
        this._fileState()._fileViewerMime = effectiveViewerMime;
        this._fileState()._fileViewMode = editMode && supportsEdit ? 'edit' : 'view';

        // Update breadcrumb to show directory + filename
        const dir = this._fileDirName(path);
        this._saveCachedFilesSessionState(this._fileSurfaceSessionId(), {
            dir: dir || this._fileState().fileManagerPath,
            file: path,
        });
        this._renderBreadcrumb(dir, name);
        this._filesElement('fileEditorStatus').textContent = this._fileT('loading');
        this._filesElement('fileEditorStatus').style.color = 'var(--omt-muted)';
        this._filesElement('fileEditorContent').value = '';
        this._filesElement('fileViewContent').innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('');
        this._revokeFilePreviewUrl();
        this._filesElement('fileList').style.display = 'none';
        const fileToolbar = this._filesElement('fileToolbar');
        if (fileToolbar) fileToolbar.style.display = 'none';
        this._filesElement('fileEditor').style.display = 'flex';
        this._syncFileEditorBackButton();

        // Toggle button always visible for text files
        const toggleBtn = this._filesElement('fileEditorToggleView');
        toggleBtn.style.display = supportsEdit ? '' : 'none';
        if (this._fileViewWrap === undefined) {
            let storedWrap = null;
            try { storedWrap = localStorage.getItem('files_view_wrap'); } catch (e) { /* ignore */ }
            this._fileViewWrap = storedWrap !== '0';
        }
        this._applyTextWrap();
        this._applyFileViewMode();
        this._updateFileEditorMeta();

        if (effectiveViewerKind === 'unsupported-binary') {
            this._renderUnsupportedFile(path, name, effectiveViewerMime);
            return;
        }

        // Media/pdf bytes can exceed the omts WS message limit when returned
        // as one base64 file_read_resp — fetch them through the chunked
        // channel instead (see _fetchFileBytes).
        if (effectiveViewerKind === 'media' || effectiveViewerKind === 'pdf') {
            if (fromRestore) this._loadPreviewBytes(path, name, effectiveViewerKind, effectiveViewerMime, { fromRestore: true });
            else this._loadPreviewBytes(path, name, effectiveViewerKind, effectiveViewerMime);
            return;
        }

        // Request bounded replies after device-side encoding conversion.
        // Older omtc ignores the opt-in and can still return a small file.
        const readChunks = [];
        let readBytes = 0;
        let readSettled = false;
        // Bind the response to the session and path that requested it. A
        // late reply must never cross into another session's instance or
        // another file's editor: the floating panel widens both windows
        // (surface closed or session switched while the read is in flight).
        // When the read is no longer deliverable it is dropped — unless the
        // owning instance still has exactly this file open, in which case
        // its editor would be stuck on a request that can never land:
        // arm pendingReadPath so the next activation re-issues it.
        const readSid = this._fileSurfaceSessionId();
        const readWs = this.terminals?.[readSid]?.ws || this._fileSurfaceWs();
        const armPendingRead = () => {
            const files = this._getFilesInstance(readSid);
            if (!files) return;
            // Same-session: the live mirror decides (an instance field can
            // be stale until the next deactivate). Background session: the
            // live mirror belongs to whichever session is active NOW — it
            // must never arm this session's pending read (a same-path file
            // opened elsewhere would clobber this session's real draft on
            // return); the owning instance's own state decides.
            const editing = readSid === this._fileSurfaceSessionId()
                ? this._fileState().fileManagerEditing
                : files.fileManagerEditing;
            if (editing === path) {
                files.pendingReadPath = path;
            }
        };
        const scope = this._splitFilePanel(readSid);
        const readStillWanted = () => {
            if (readSettled) return false;
            if (readSid !== (this._filesScope?.sid || this._activeFilesSessionId) || !this._filesDomAlive()) return false;
            return this._fileState().fileManagerEditing === path;
        };
        const onReadTimeout = () => this._withFilesScope(scope, () => {
            const wanted = readStillWanted();
            if (readSettled) return;
            readSettled = true;
            if (wanted) {
                const statusEl = this._filesElement('fileEditorStatus');
                statusEl.textContent = this._fileT('files_read_timeout');
                statusEl.style.color = 'var(--omt-danger)';
                return;
            }
            armPendingRead();
        });
        let readTimeout = setTimeout(onReadTimeout, 20000);
        this._fileSend({
            type: 'file_read',
            session_id: readSid,
            cwd: path,
            data: 'chunked-v1'
        }, (msg) => {
            if (!readStillWanted()) {
                if (!readSettled) {
                    readSettled = true;
                    clearTimeout(readTimeout);
                    armPendingRead();
                }
                return;
            }
            if (!msg.error && msg.data) {
                const bytes = this._decodeBase64ToBytes(msg.data);
                readChunks.push(bytes);
                readBytes += bytes.length;
                if (readBytes > 30 * 1024 * 1024) msg.error = this._fileT('files_decode_error');
            }
            if (!msg.error && msg.status === 'more') {
                clearTimeout(readTimeout);
                readTimeout = setTimeout(onReadTimeout, 20000);
                return;
            }
            if (!msg.error && readChunks.length) {
                const bytes = new Uint8Array(readBytes);
                let offset = 0;
                for (const part of readChunks) { bytes.set(part, offset); offset += part.length; }
                msg.data = this._bytesToBase64(bytes);
            }
            readChunks.length = 0;
            readSettled = true;
            clearTimeout(readTimeout);
            // Encoding metadata and in-place chunk saves shipped together.
            // Bind capability evidence to this transport, since an older
            // agent may reconnect before the next save.
            const reader = this.terminals?.[readSid];
            if (reader && reader.ws === readWs && msg.env) reader.fileEditorWriteWs = readWs;
            if (msg.error) {
                if (fromRestore) {
                    this._saveCachedFilesSessionState(readSid, {
                        dir: this._fileDirName(path) || this._fileState().fileManagerPath,
                        file: null,
                    });
                    this.fileEditorBack({ forceList: true });
                    return;
                }
                this._filesElement('fileEditorStatus').textContent = this._fileT('files_error_prefix', { message: msg.error });
                this._filesElement('fileEditorStatus').style.color = 'var(--omt-danger)';
                return;
            }
            try {
                if (effectiveViewerKind === 'media') {
                    this._fileState()._fileRawContent = msg.data || '';
                    this._renderMediaContent(msg.data || msg._rawData || '', name, effectiveViewerMime);
                    this._filesElement('fileEditorContent').value = '';
                    this._filesElement('fileEditorEncoding').style.display = 'none';
                    this._filesElement('fileEditorStatus').textContent = '';
                    return;
                }
                if (effectiveViewerKind === 'pdf') {
                    this._fileState()._fileRawContent = msg.data || '';
                    this._renderPdfContent(msg.data || msg._rawData || '', name);
                    this._filesElement('fileEditorContent').value = '';
                    this._filesElement('fileEditorEncoding').style.display = 'none';
                    this._filesElement('fileEditorStatus').textContent = '';
                    return;
                }
                const content = this._decodeBase64ToText(msg.data);
                this._fileState()._fileRawContent = content;
                this._filesElement('fileEditorContent').value = content;
                this._syncFileTextActions();

                // Show encoding badge if not UTF-8
                const encEl = this._filesElement('fileEditorEncoding');
                const encoding = msg.env || '';
                if (encoding && encoding !== 'UTF-8' && encoding !== 'binary') {
                    encEl.textContent = encoding;
                    encEl.style.display = '';
                } else {
                    encEl.style.display = 'none';
                }
                // Remember the RAW payload for a following "download" so it
                // doesn't re-pull from the device (omta#2a). The base64
                // decodes to the file's actual bytes — the decoded TEXT must
                // never be cached instead: TextDecoder strips the BOM and
                // replaces invalid sequences, so re-encoding would silently
                // change the downloaded file.
                if (!encoding || encoding === 'UTF-8' || encoding === 'binary') {
                    const item = this._fileState()._currentFileItems && this._fileState()._currentFileItems[path];
                    this._rememberPreviewBytes(readSid, path, this._decodeBase64ToBytes(msg.data), {
                        size: item && typeof item.size === 'number' ? item.size : null,
                        modTime: item && item.mod_time ? item.mod_time : null,
                    });
                }

                // Render view content
                if (this._fileState()._fileViewMode === 'view') {
                    this._renderViewContent(content, name);
                }

                this._filesElement('fileEditorStatus').textContent = '';
            } catch (e) {
                this._filesElement('fileEditorStatus').textContent = this._fileT('files_decode_error');
                this._filesElement('fileEditorStatus').style.color = 'var(--omt-danger)';
            }
        });
    }

    // Fetch media/pdf preview bytes via the chunked channel. Progress is
    // rendered IN PLACE in the preview area (bar + size + speed — not the
    // download modal), and the fetched payload is remembered so a following
    // "download" of the same file doesn't re-pull it from the device
    // (omta#2). A sequence number guards against stale results after the
    // user navigates away mid-fetch.
    async _loadPreviewBytes(path, name, viewerKind, viewerMime, opts = {}) {
        // NOTE: the sequence is bumped BELOW, after the busy refusals — a
        // refused request used to consume the sequence, which invalidated
        // the IN-FLIGHT preview's staleness guard and left a blank viewer
        // stuck on the busy label (codex round-2 #8).
        let seq;
        // Capture the owning session NOW: the fetch outlives session/instance
        // switches, and completing while another session is active must never
        // attribute THIS session's bytes to the other one. The ws travels
        // WITH the capture — the pull registers under this session so a
        // disconnect aborts exactly its own preview.
        const sid = this._fileSurfaceSessionId();
        const sidEntry = sid && this.terminals && this.terminals[sid];
        const sidWs = (sidEntry && sidEntry.ws) || this._fileSurfaceWs();
        const scope = this._splitFilePanel(sid);
        const statusEl = this._filesElement('fileEditorStatus');
        const resolvedMime = viewerKind === 'media'
            ? (this._previewMime(viewerMime) || this._mediaMimeType(name) || '')
            : '';

        // Prefer in-process `omt-media://` HTTP Range streaming for audio/video
        // when running inside an upgraded omtn shell against an omtc that
        // supports `file_read_range`. Falls back seamlessly to the full-file
        // chunked preview on older omtn, older omtc, or plain web browsers.
        if (!opts.disableStream && viewerKind === 'media'
            && (resolvedMime.startsWith('video/') || resolvedMime.startsWith('audio/'))) {
            seq = (this._fileState()._filePreviewSeq = (this._fileState()._filePreviewSeq || 0) + 1);
            const streamed = await this._tryOpenMediaStreamPreview({
                sid,
                ws: sidWs,
                scope,
                seq,
                path,
                name,
                mime: resolvedMime,
                statusEl,
            });
            if (streamed) return;
        }

        // Session-scope transfer mutex (restored at session level after the
        // per-session migration): another pull (preview or download) still
        // running on THIS session means busy — the old global lock enforced
        // the same for the whole app.
        if (this._filePullsBySession && this._filePullsBySession.has(sid)) {
            const busyEl = this._filesElement('fileEditorStatus');
            if (busyEl) {
                busyEl.textContent = this._fileT('files_transfer_busy');
                busyEl.style.color = 'var(--omt-danger)';
            }
            return;
        }
        const activeDl = this._downloadTasks && this._downloadTasks.get(sid);
        if (activeDl && this._downloadTaskActive(activeDl)) {
            const busyEl2 = this._filesElement('fileEditorStatus');
            if (busyEl2) {
                busyEl2.textContent = this._fileT('files_transfer_busy');
                busyEl2.style.color = 'var(--omt-danger)';
            }
            return;
        }
        // And the reverse direction (codex round-3 B): an upload batch
        // holding the transfer lock on THIS session means busy too — the
        // mutex must hold from every entry point.
        if (this._pendingTransfer && this._pendingTransfer.sessionId === sid) {
            const busyEl3 = this._filesElement('fileEditorStatus');
            if (busyEl3) {
                busyEl3.textContent = this._fileT('files_transfer_busy');
                busyEl3.style.color = 'var(--omt-danger)';
            }
            return;
        }
        seq = (this._fileState()._filePreviewSeq = (this._fileState()._filePreviewSeq || 0) + 1);
        this._renderPreviewProgress(seq);
        const result = await this._fetchFileBytes(path, {
            sessionId: sid,
            ws: sidWs,
            onProgress: (percent, receivedBytes, totalSize) => this._withFilesScope(scope, () => {
                if ((scope && !this._filesDomAlive()) || this._fileState()._filePreviewSeq !== seq) return;
                this._fileState()._filePreviewSize = totalSize;
                this._updateFileEditorMeta();
                this._updatePreviewProgress(seq, percent, receivedBytes, totalSize);
            }),
        });
        this._withFilesScope(scope, () => {
            if (scope && !this._filesDomAlive()) return;
            this._removePreviewProgress(seq);
            if (this._fileState()._filePreviewSeq !== seq || this._fileState().fileManagerEditing !== path) return;
            // The instance must still belong to the session the fetch started
            // on — a preview that lands after a session switch belongs to neither.
            if (this._fileSurfaceSessionId() !== sid || (this._filesScope?.sid || this._activeFilesSessionId) !== sid) return;
            if (result.error) {
                if (opts?.fromRestore) {
                    this._saveCachedFilesSessionState(sid, {
                        dir: this._fileDirName(path) || this._fileState().fileManagerPath,
                        file: null,
                    });
                    this.fileEditorBack({ forceList: true });
                    return;
                }
                statusEl.textContent = this._fileT('files_error_prefix', { message: result.error });
                statusEl.style.color = 'var(--omt-danger)';
                return;
            }
            this._fileState()._filePreviewSize = result.totalSize;
            this._updateFileEditorMeta();
            statusEl.textContent = '';
            this._filesElement('fileEditorContent').value = '';
            this._filesElement('fileEditorEncoding').style.display = 'none';
            {
                const item = this._fileState()._currentFileItems && this._fileState()._currentFileItems[path];
                this._rememberPreviewBytes(sid, path, result.bytes, {
                    size: result.totalSize,
                    modTime: item && item.mod_time ? item.mod_time : null,
                });
            }
            if (viewerKind === 'media') {
                this._renderMediaContent(result.bytes, name, viewerMime);
            } else {
                this._renderPdfContent(result.bytes, name);
            }
        });
    }

    // --- In-preview loading progress (omta#2b) ---

    // Rendered into the preview area while the chunked fetch runs — the
    // space the actual preview will occupy, so no extra modal appears.
    _renderPreviewProgress(seq) {
        const viewEl = this._filesElement('fileViewContent');
        if (!viewEl) return;
        // The centered progress card carries the loading status; clearing the
        // toolbar status prevents a cramped/truncated "Loading…" badge next to
        // the file size on narrow mobile widths.
        const statusEl = this._filesElement('fileEditorStatus');
        if (statusEl) statusEl.textContent = '';
        viewEl.className = '';
        viewEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="file-preview-progress" data-file-preview-progress role="status">
                <div class="file-preview-progress-head">
                    <div class="file-preview-progress-title">${this._fileTHtml('files_fetching_preview')}</div>
                    <div class="file-preview-progress-speed" data-file-preview-speed></div>
                </div>
                <div class="file-preview-progress-bar"><div class="file-preview-progress-fill" data-file-preview-fill></div></div>
                <div class="file-preview-progress-meta" data-file-preview-meta>
                    <span class="file-preview-progress-bytes" data-file-preview-bytes></span>
                    <span class="file-preview-progress-pct" data-file-preview-pct></span>
                </div>
            </div>`);
        this._fileState()._previewProgressState = { seq, lastT: 0, lastBytes: 0, speed: 0 };
    }

    // Speed is an EMA over the onProgress deltas — the chunked channel gives
    // no timing, so this is client-side derived. Before start_resp lands
    // (totalSize still 0) the bar runs its indeterminate animation.
    _updatePreviewProgress(seq, percent, receivedBytes, totalSize) {
        const state = this._fileState()._previewProgressState;
        if (!state || state.seq !== seq) return;
        const viewEl = this._filesElement('fileViewContent');
        const wrap = viewEl && viewEl.querySelector('[data-file-preview-progress]');
        if (!wrap) return;
        const now = Date.now();
        if (state.lastT && now > state.lastT && receivedBytes >= state.lastBytes) {
            const inst = (receivedBytes - state.lastBytes) / (now - state.lastT) * 1000;
            state.speed = state.speed ? state.speed * 0.7 + inst * 0.3 : inst;
        }
        state.lastT = now;
        state.lastBytes = receivedBytes;
        const fill = wrap.querySelector('[data-file-preview-fill]');
        if (fill) {
            const known = totalSize > 0;
            fill.classList.toggle('indeterminate', !known);
            if (known) fill.style.width = Math.max(0, Math.min(100, percent)).toFixed(1) + '%';
        }
        const mb = (n) => this._formatSize(n || 0);
        const bytesEl = wrap.querySelector('[data-file-preview-bytes]');
        const pctEl = wrap.querySelector('[data-file-preview-pct]');
        const speedEl = wrap.querySelector('[data-file-preview-speed]');
        if (bytesEl && pctEl) {
            bytesEl.textContent = mb(receivedBytes) + ' / ' + (totalSize > 0 ? mb(totalSize) : '—');
            pctEl.textContent = totalSize > 0 ? Math.round(percent) + '%' : '…';
            if (speedEl) {
                speedEl.textContent = state.speed > 0
                    ? this._fileT('files_fetching_preview_speed', { speed: mb(state.speed) })
                    : '';
            }
        } else {
            const meta = wrap.querySelector('[data-file-preview-meta]');
            if (meta) {
                let text = this._fileT('files_fetching_preview_meta', {
                    received: mb(receivedBytes),
                    total: totalSize > 0 ? mb(totalSize) : '—',
                    percent: totalSize > 0 ? Math.round(percent) : '…',
                });
                if (state.speed > 0) {
                    text += ' · ' + this._fileT('files_fetching_preview_speed', { speed: mb(state.speed) });
                }
                meta.textContent = text;
            }
        }
    }

    _removePreviewProgress(seq) {
        // Seq-gated: a stale load's completion must not strip the progress
        // block a newer load just rendered into the same container.
        const state = this._fileState()._previewProgressState;
        if (state && state.seq !== seq) return;
        this._fileState()._previewProgressState = null;
        const viewEl = this._filesElement('fileViewContent');
        const wrap = viewEl && viewEl.querySelector('[data-file-preview-progress]');
        if (wrap) wrap.remove();
    }

    // --- Preview download reuse (omta#2a) ---

    // The last fully-fetched preview payload for THIS session + path. The
    // staleness check at download time requires a CURRENT list entry whose
    // size AND mod_time match what was seen at fetch time — same-size
    // overwrites change mod_time, and a missing entry means the list never
    // vouched for this file, so no reuse in either case.
    _rememberPreviewBytes(sid, path, bytes, meta) {
        this._fileState()._filePreviewCache = { sid, path, bytes, size: meta ? meta.size : null, modTime: meta ? meta.modTime : null };
    }

    _getPreviewBytes(sid, path) {
        const cache = this._fileState()._filePreviewCache;
        if (!cache || cache.sid !== sid || cache.path !== path) return null;
        const item = this._fileState()._currentFileItems && this._fileState()._currentFileItems[path];
        if (!item) return null;
        if (typeof item.size === 'number' && cache.size != null && item.size !== cache.size) {
            return null;
        }
        if (item.mod_time && cache.modTime && item.mod_time !== cache.modTime) {
            return null;
        }
        return cache.bytes;
    }

    _clearPreviewBytes() {
        this._fileState()._filePreviewCache = null;
    }

    // "name • size" label in the editor toolbar. Size comes from the preview
    // fetch when available, falling back to the file-list entry.
    _updateFileEditorMeta() {
        const metaEl = this._filesElement('fileEditorMeta');
        if (!metaEl) return;
        const path = this._fileState().fileManagerEditing;
        if (!path) {
            metaEl.style.display = 'none';
            return;
        }
        const mime = this._mediaMimeType(this._fileBaseName(path));
        if (mime && mime.startsWith('image/')) {
            // Breadcrumb shows the filename and image toolbar shows dimensions & size.
            metaEl.textContent = '';
            metaEl.style.display = 'none';
            return;
        }
        let size = this._fileState()._filePreviewSize;
        if (size == null && this._fileState()._currentFileItems && this._fileState()._currentFileItems[path]) {
            size = this._fileState()._currentFileItems[path].size;
        }
        if (size == null) {
            metaEl.textContent = '';
            metaEl.style.display = 'none';
            return;
        }
        metaEl.textContent = this._formatSize(size);
        metaEl.style.display = '';
    }

    _openFileImageFullscreen({ src, name, mime }) {
        if (!src) return;
        this._closeFileImageFullscreen?.();
        const overlay = document.createElement('div');
        overlay.className = 'file-image-fullscreen-overlay';
        overlay.setAttribute('role', 'dialog');
        overlay.setAttribute('aria-modal', 'true');
        overlay.setAttribute('aria-label', name || this._fileT('files_fullscreen') || 'Fullscreen');
        let zoom = 1;
        let baseW = null;
        overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(''
            + '<div class="file-image-fs-bar">'
            + '  <button type="button" class="file-image-fs-btn" data-fs-act="zoom-out" title="' + this.escAttr(this._fileT('files_zoom_out')) + '" aria-label="' + this.escAttr(this._fileT('files_zoom_out')) + '"><svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M5 12h14"/></svg></button>'
            + '  <span class="file-image-fs-zoom">100%</span>'
            + '  <button type="button" class="file-image-fs-btn" data-fs-act="zoom-in" title="' + this.escAttr(this._fileT('files_zoom_in')) + '" aria-label="' + this.escAttr(this._fileT('files_zoom_in')) + '"><svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M12 5v14"/><path d="M5 12h14"/></svg></button>'
            + '  <button type="button" class="file-image-fs-btn" data-fs-act="zoom-reset" title="' + this.escAttr(this._fileT('files_zoom_reset')) + '" aria-label="' + this.escAttr(this._fileT('files_zoom_reset')) + '"><svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="3" y="5" width="18" height="14" rx="2"/><rect x="8" y="9" width="8" height="6" rx="1"/></svg></button>'
            + '  <button type="button" class="file-image-fs-btn file-image-fs-close" data-fs-act="close" title="' + this.escAttr(this._fileT('files_exit_fullscreen') || this._fileT('close')) + '" aria-label="' + this.escAttr(this._fileT('files_exit_fullscreen') || this._fileT('close')) + '">×</button>'
            + '</div>'
            + '<div class="file-image-fs-stage">'
            + '  <img class="file-image-fs-img" alt="' + this.escAttr(name || '') + '" src="' + src + '">'
            + '</div>');
        const stage = overlay.querySelector('.file-image-fs-stage');
        const img = overlay.querySelector('.file-image-fs-img');
        const label = overlay.querySelector('.file-image-fs-zoom');
        const applyZoom = (next) => {
            zoom = Math.max(0.2, Math.min(10, next));
            if (zoom === 1) {
                img.style.width = '';
                img.style.maxWidth = '';
                img.style.maxHeight = '';
                img.classList.remove('is-zoomed');
                stage.classList.remove('is-zoomed');
            } else {
                if (!baseW && img.clientWidth > 0) baseW = img.clientWidth;
                if (!baseW && img.naturalWidth > 0) baseW = img.naturalWidth;
                if (baseW) img.style.width = Math.round(baseW * zoom) + 'px';
                img.style.maxWidth = 'none';
                img.style.maxHeight = 'none';
                img.classList.add('is-zoomed');
                stage.classList.add('is-zoomed');
            }
            if (label) label.textContent = Math.round(zoom * 100) + '%';
        };
        const close = () => {
            if (this._fileImageFsClose !== close) return;
            this._fileImageFsClose = null;
            if (unregEsc) {
                try { unregEsc(); } catch (_) {}
            }
            if (keyHandler) document.removeEventListener('keydown', keyHandler, true);
            overlay.remove();
        };
        let keyHandler = null;
        let unregEsc = null;
        if (typeof this._registerPopupEscape === 'function') {
            unregEsc = this._registerPopupEscape(overlay, close);
        } else {
            keyHandler = (ev) => {
                if (ev.key === 'Escape') {
                    ev.preventDefault();
                    ev.stopPropagation();
                    close();
                }
            };
            document.addEventListener('keydown', keyHandler, true);
        }
        this._fileImageFsClose = close;
        overlay.querySelector('[data-fs-act="close"]')?.addEventListener('click', close);
        overlay.querySelector('[data-fs-act="zoom-in"]')?.addEventListener('click', () => applyZoom(zoom * 1.25));
        overlay.querySelector('[data-fs-act="zoom-out"]')?.addEventListener('click', () => applyZoom(zoom / 1.25));
        overlay.querySelector('[data-fs-act="zoom-reset"]')?.addEventListener('click', () => applyZoom(1));
        stage.addEventListener('click', (ev) => {
            if (ev.target === stage) close();
        });
        stage.addEventListener('wheel', (ev) => {
            ev.preventDefault();
            applyZoom(zoom * (ev.deltaY < 0 ? 1.2 : 1 / 1.2));
        }, { passive: false });
        img.addEventListener('dblclick', () => {
            if (zoom === 1) {
                const bw = baseW || img.clientWidth || img.naturalWidth;
                if (bw > 0 && img.naturalWidth > 0) applyZoom(img.naturalWidth / bw);
            } else {
                applyZoom(1);
            }
        });
        img.addEventListener('contextmenu', (e) => {
            e.preventDefault();
            e.stopPropagation();
            this._showImageContextMenu?.({
                img,
                x: e.clientX,
                y: e.clientY,
                name: name || 'image.png',
                mime: mime || 'image/png',
                src,
            });
        });
        document.body.appendChild(overlay);
        overlay.querySelector('[data-fs-act="close"]')?.focus?.();
    }

    _closeFileImageFullscreen() {
        if (typeof this._fileImageFsClose === 'function') {
            this._fileImageFsClose();
        }
    }

    _renderMediaContent(mediaData, name, mimeOverride) {
        const viewEl = this._filesElement('fileViewContent');
        // The Blob type is enforced here, at the sink: a caller-supplied type
        // counts only when the preview allow-lists it (issue #16 W4-01),
        // otherwise the file's own extension decides.
        const mime = this._previewMime(mimeOverride) || this._mediaMimeType(name);
        const blobMime = mime.startsWith('video/')
            ? (this._resolvePlayableVideoMime(mime) || mime)
            : mime;
        const filePath = this._fileState().fileManagerEditing;
        const scope = this._filesScope;
        let src = '';
        if (mediaData instanceof Uint8Array) {
            src = URL.createObjectURL(new Blob([mediaData], { type: blobMime }));
        } else {
            src = URL.createObjectURL(new Blob([this._decodeBase64ToBytes(mediaData || '')], { type: blobMime }));
        }
        this._rememberFilePreviewUrl(src);
        viewEl.className = 'file-media-view';
        // className assignment wipes the wrap toggle state — re-apply.
        this._applyTextWrap();
        if (mime.startsWith('image/')) {
            this._fileState()._fileImageZoom = 1;
            this._fileState()._fileImageBaseW = null;
            viewEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(''
                + '<div class="file-media-shell file-media-shell-image">'
                + '  <div class="file-media-toolbar">'
                + '    <div class="file-media-meta" hidden></div>'
                + '    <div class="file-media-actions">'
                + '      <button type="button" class="file-media-btn file-media-zoom-btn" data-file-media-action="zoom-out" title="' + this.escAttr(this._fileT('files_zoom_out')) + '" aria-label="' + this.escAttr(this._fileT('files_zoom_out')) + '"><svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M5 12h14"/></svg></button>'
                + '      <span class="file-media-zoom-label">100%</span>'
                + '      <button type="button" class="file-media-btn file-media-zoom-btn" data-file-media-action="zoom-in" title="' + this.escAttr(this._fileT('files_zoom_in')) + '" aria-label="' + this.escAttr(this._fileT('files_zoom_in')) + '"><svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M12 5v14"/><path d="M5 12h14"/></svg></button>'
                + '      <button type="button" class="file-media-btn file-media-zoom-btn" data-file-media-action="zoom-reset" title="' + this.escAttr(this._fileT('files_zoom_reset')) + '" aria-label="' + this.escAttr(this._fileT('files_zoom_reset')) + '"><svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="3" y="5" width="18" height="14" rx="2"/><rect x="8" y="9" width="8" height="6" rx="1"/></svg></button>'
                + '      <button type="button" class="file-media-btn file-media-zoom-btn" data-file-media-action="fullscreen" title="' + this.escAttr(this._fileT('files_fullscreen') || 'Fullscreen') + '" aria-label="' + this.escAttr(this._fileT('files_fullscreen') || 'Fullscreen') + '"><svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M8 3H5a2 2 0 00-2 2v3"/><path d="M16 3h3a2 2 0 012 2v3"/><path d="M3 16v3a2 2 0 002 2h3"/><path d="M21 16v3a2 2 0 01-2 2h-3"/></svg></button>'
                + '      <button type="button" class="file-media-btn" data-file-media-action="open">' + this._fileTHtml('files_open') + '</button>'
                + '      <button type="button" class="file-media-btn" data-file-media-action="download">' + this._fileTHtml('files_download') + '</button>'
                + '    </div>'
                + '  </div>'
                + '  <div class="file-media-stage">'
                + '    <img class="file-media-preview" alt="' + this.escAttr(name) + '" src="' + src + '">'
                + '  </div>'
                + '</div>');
            const img = viewEl.querySelector('img.file-media-preview');
            const stage = viewEl.querySelector('.file-media-stage');
            const meta = viewEl.querySelector('.file-media-meta');
            const openBtn = viewEl.querySelector('[data-file-media-action="open"]');
            const downloadBtn = viewEl.querySelector('[data-file-media-action="download"]');
            const zoomInBtn = viewEl.querySelector('[data-file-media-action="zoom-in"]');
            const zoomOutBtn = viewEl.querySelector('[data-file-media-action="zoom-out"]');
            const zoomResetBtn = viewEl.querySelector('[data-file-media-action="zoom-reset"]');
            const fullscreenBtn = viewEl.querySelector('[data-file-media-action="fullscreen"]');
            const sizePart = this._fileState()._filePreviewSize != null
                ? this._formatSize(this._fileState()._filePreviewSize)
                : (this._fileState()._currentFileItems && this._fileState()._currentFileItems[filePath] ? this._formatSize(this._fileState()._currentFileItems[filePath].size) : '');
            const state = this._fileState();
            const updateMeta = () => {
                const parts = [];
                if (img && img.naturalWidth > 0 && img.naturalHeight > 0) {
                    parts.push(img.naturalWidth + ' × ' + img.naturalHeight);
                }
                if (sizePart) parts.push(sizePart);
                meta.textContent = parts.join(' • ');
                meta.hidden = parts.length === 0;
            };
            updateMeta();
            if (fullscreenBtn) {
                fullscreenBtn.addEventListener('click', () => {
                    this._openFileImageFullscreen({ src, name, mime });
                });
            }
            if (img) {
                img.addEventListener('load', () => {
                    // New image laid out at fit width — forget any previous zoom basis.
                    state._fileImageBaseW = null;
                    updateMeta();
                });
                img.addEventListener('contextmenu', (e) => {
                    e.preventDefault();
                    e.stopPropagation();
                    this._showImageContextMenu({
                        img,
                        x: e.clientX,
                        y: e.clientY,
                        name: name || 'image.png',
                        mime: mime || 'image/png',
                        src,
                    });
                });
                if (img.complete) updateMeta();
            }
            if (openBtn) {
                openBtn.addEventListener('click', () => {
                    // A blob:-URL SVG opened top-level runs its inline scripts
                    // with omta's origin — force it down the download path.
                    if (mime === 'image/svg+xml') {
                        if (filePath) this.fileDownload(filePath);
                        return;
                    }
                    if (typeof window.open === 'function') {
                        window.open(src, '_blank', 'noopener');
                    }
                });
            }
            if (downloadBtn) {
                downloadBtn.addEventListener('click', () => {
                    if (filePath) this.fileDownload(filePath);
                });
            }
            if (zoomInBtn) zoomInBtn.addEventListener('click', () => this._setImageZoom(this._fileState()._fileImageZoom * 1.25));
            if (zoomOutBtn) zoomOutBtn.addEventListener('click', () => this._setImageZoom(this._fileState()._fileImageZoom / 1.25));
            if (zoomResetBtn) zoomResetBtn.addEventListener('click', () => this._setImageZoom(1));
            // Wheel zoom over the stage (panning while zoomed is drag-based).
            if (stage) {
                stage.addEventListener('wheel', (e) => {
                    e.preventDefault();
                    this._setImageZoom(this._fileState()._fileImageZoom * (e.deltaY < 0 ? 1.2 : 1 / 1.2));
                }, { passive: false });
                // Drag-pan when zoomed (pointer events cover mouse + touch).
                let panLast = null;
                img.addEventListener('pointerdown', (e) => {
                    if (this._fileState()._fileImageZoom === 1 || this._fileState()._fileImagePinching) return;
                    panLast = { x: e.clientX, y: e.clientY };
                    stage.classList.add('dragging');
                    try { img.setPointerCapture(e.pointerId); } catch (err) { /* ignore */ }
                });
                img.addEventListener('pointermove', (e) => {
                    if (!panLast) return;
                    stage.scrollLeft -= e.clientX - panLast.x;
                    stage.scrollTop -= e.clientY - panLast.y;
                    panLast = { x: e.clientX, y: e.clientY };
                });
                const endPan = () => {
                    panLast = null;
                    stage.classList.remove('dragging');
                };
                img.addEventListener('pointerup', endPan);
                img.addEventListener('pointercancel', endPan);
                // Pinch zoom (two fingers) — track the distance ratio.
                let pinchDist0 = 0;
                let pinchZoom0 = 1;
                const pinchDist = (t) => Math.hypot(t[0].clientX - t[1].clientX, t[0].clientY - t[1].clientY);
                stage.addEventListener('touchstart', (e) => {
                    if (e.touches.length !== 2) return;
                    this._fileState()._fileImagePinching = true;
                    pinchDist0 = pinchDist(e.touches);
                    pinchZoom0 = this._fileState()._fileImageZoom;
                }, { passive: true });
                stage.addEventListener('touchmove', (e) => {
                    if (!this._fileState()._fileImagePinching || e.touches.length !== 2 || !pinchDist0) return;
                    e.preventDefault();
                    this._setImageZoom(pinchZoom0 * pinchDist(e.touches) / pinchDist0);
                }, { passive: false });
                const endPinch = () => { this._fileState()._fileImagePinching = false; pinchDist0 = 0; };
                stage.addEventListener('touchend', endPinch);
                stage.addEventListener('touchcancel', endPinch);
            }
            if (img) {
                // Double-click toggles between fit and 1:1 (pixel-perfect).
                img.addEventListener('dblclick', () => {
                    if (this._fileState()._fileImageZoom === 1) {
                        const baseW = this._fileState()._fileImageBaseW || img.clientWidth || img.naturalWidth;
                        if (baseW > 0 && img.naturalWidth > 0) {
                            this._setImageZoom(img.naturalWidth / baseW);
                        }
                    } else {
                        this._setImageZoom(1);
                    }
                });
            }
        } else if (mime.startsWith('video/')) {
            this._mountVideoPlayer(viewEl, {
                src,
                name,
                path: filePath,
                mime: blobMime,
                isStream: false,
                onRetry: () => {
                    this._withFilesScope(scope, () => {
                        void this._loadPreviewBytes(filePath, name, 'media', mime);
                    });
                },
            });
        } else if (mime.startsWith('audio/')) {
            viewEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div class="file-media-wrap file-audio-wrap"><audio class="file-media-preview" controls src="' + this.escAttr(src) + '"></audio></div>');
        } else {
            this.fileDownload(this._fileState().fileManagerEditing);
        }
    }

    _formatMediaTime(sec) {
        const s = Number.isFinite(sec) && sec > 0 ? Math.floor(sec) : 0;
        const h = Math.floor(s / 3600);
        const m = Math.floor((s % 3600) / 60);
        const r = s % 60;
        const pad = (n) => (n < 10 ? '0' + n : String(n));
        return h > 0 ? `${h}:${pad(m)}:${pad(r)}` : `${m}:${pad(r)}`;
    }

    _mountVideoPlayer(viewEl, { src, name, path, mime, isStream, onPreMetaError, onRetry } = {}) {
        if (!viewEl || !src) return;
        const state = this._fileState();
        if (typeof state._fileVideoCleanup === 'function') {
            const prevCleanup = state._fileVideoCleanup;
            state._fileVideoCleanup = null;
            try { prevCleanup(); } catch (e) {}
        }
        viewEl.className = 'file-media-view file-video-view';
        this._applyTextWrap?.();

        const targetPath = path || state.fileManagerEditing || '';
        const t = (key, fallback) => {
            const v = this._fileT?.(key);
            return v && v !== key ? v : fallback;
        };
        const rates = [0.5, 0.75, 1, 1.25, 1.5, 2];
        const playSvg = '<svg width="16" height="16" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M8 5.14v14l11-7-11-7z"/></svg>';
        const pauseSvg = '<svg width="16" height="16" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><rect x="6" y="5" width="4" height="14" rx="1"/><rect x="14" y="5" width="4" height="14" rx="1"/></svg>';
        const volSvg = '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/></svg>';
        const muteSvg = '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><line x1="23" y1="9" x2="17" y2="15"/><line x1="17" y1="9" x2="23" y2="15"/></svg>';
        const rotateSvg = '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="6" width="12" height="15" rx="2"/><path d="M18 3a4 4 0 0 1 3 3.87V10"/><polyline points="19 8 21 10 23 8"/></svg>';
        const fsEnterSvg = '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 3H5a2 2 0 0 0-2 2v3"/><path d="M16 3h3a2 2 0 0 1 2 2v3"/><path d="M3 16v3a2 2 0 0 0 2 2h3"/><path d="M21 16v3a2 2 0 0 1-2 2h-3"/></svg>';
        const fsExitSvg = '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 14h6v6"/><path d="M20 10h-6V4"/><path d="M14 10l7-7"/><path d="M3 21l7-7"/></svg>';
        const speedOptsHtml = rates.map((r) => (
            '<button type="button" class="file-video-speed-opt' + (r === 1 ? ' is-active' : '')
            + '" data-video-rate="' + r + '">' + r + '×</button>'
        )).join('');

        viewEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(''
            + '<div class="file-media-shell file-video-shell is-loading" data-file-video-shell>'
            + '  <div class="file-video-stage" data-file-video-stage>'
            + '    <video class="file-media-preview file-video-el" playsinline preload="metadata" src="' + this.escAttr(src) + '"></video>'
            + '    <button type="button" class="file-video-center-play" data-video-act="toggle-play" title="' + this.escAttr(t('files_video_play', 'Play')) + '" aria-label="' + this.escAttr(t('files_video_play', 'Play')) + '">'
            + '      <svg width="28" height="28" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M8 5.14v14l11-7-11-7z"/></svg>'
            + '    </button>'
            + '    <div class="file-video-loading" data-file-video-loading>'
            + '      <span class="file-video-spinner" aria-hidden="true"></span>'
            + '      <span data-file-video-loading-text>' + this.escHtml(t('files_video_loading', 'Loading video…')) + '</span>'
            + '    </div>'
            + '    <div class="file-video-error" data-file-video-error hidden>'
            + '      <div class="file-video-error-msg" data-file-video-error-msg></div>'
            + '      <div class="file-video-error-detail" data-file-video-error-detail hidden></div>'
            + '      <div class="file-video-error-actions">'
            + '        <button type="button" class="file-video-btn file-video-text-btn" data-video-act="retry">' + this.escHtml(t('files_video_retry', 'Retry')) + '</button>'
            + (targetPath ? ('        <button type="button" class="file-video-btn file-video-text-btn" data-video-act="download">' + this.escHtml(t('files_video_download_play', 'Download & play locally')) + '</button>') : '')
            + '      </div>'
            + '    </div>'
            + '    <div class="file-video-hud" data-file-video-hud hidden></div>'
            + '    <div class="file-video-fs-top" data-file-video-fs-top>'
            + '      <span class="file-video-fs-title">' + this.escHtml(name || '') + '</span>'
            + '      <button type="button" class="file-video-btn file-video-fs-exit" data-video-act="fullscreen" title="' + this.escAttr(t('files_exit_fullscreen', 'Exit fullscreen')) + '" aria-label="' + this.escAttr(t('files_exit_fullscreen', 'Exit fullscreen')) + '">×</button>'
            + '    </div>'
            + '  </div>'
            + '  <div class="file-video-controls" data-file-video-controls>'
            + '    <div class="file-video-progress-row">'
            + '      <span class="file-video-time" data-video-time-cur>0:00</span>'
            + '      <div class="file-video-scrubber" data-video-scrubber>'
            + '        <div class="file-video-track">'
            + '          <div class="file-video-buffered" data-video-buffered></div>'
            + '          <div class="file-video-played" data-video-played></div>'
            + '        </div>'
            + '        <div class="file-video-thumb" data-video-thumb aria-hidden="true"></div>'
            + '        <input type="range" class="file-video-seek" data-video-seek min="0" max="1000" step="1" value="0" aria-label="' + this.escAttr(t('files_video_seek', 'Seek timeline')) + '">'
            + '      </div>'
            + '      <span class="file-video-time" data-video-time-dur>0:00</span>'
            + '    </div>'
            + '    <div class="file-video-actions-row">'
            + '      <div class="file-video-group file-video-group-play">'
            + '        <button type="button" class="file-video-btn" data-video-act="toggle-play" data-video-play-btn title="' + this.escAttr(t('files_video_play', 'Play')) + '" aria-label="' + this.escAttr(t('files_video_play', 'Play')) + '">' + playSvg + '</button>'
            + '        <button type="button" class="file-video-btn file-video-text-btn" data-video-act="seek-back" title="' + this.escAttr(t('files_video_seek_back', 'Rewind 10s')) + '" aria-label="' + this.escAttr(t('files_video_seek_back', 'Rewind 10s')) + '">-10s</button>'
            + '        <button type="button" class="file-video-btn file-video-text-btn" data-video-act="seek-fwd" title="' + this.escAttr(t('files_video_seek_fwd', 'Forward 10s')) + '" aria-label="' + this.escAttr(t('files_video_seek_fwd', 'Forward 10s')) + '">+10s</button>'
            + '        <button type="button" class="file-video-btn" data-video-act="mute" data-video-mute-btn title="' + this.escAttr(t('files_video_mute', 'Mute')) + '" aria-label="' + this.escAttr(t('files_video_mute', 'Mute')) + '">' + volSvg + '</button>'
            + '        <input type="range" class="file-video-volume" data-video-volume min="0" max="1" step="0.05" value="1" aria-label="' + this.escAttr(t('files_video_volume', 'Volume')) + '">'
            + '      </div>'
            + '      <div class="file-video-group file-video-group-view">'
            + '        <div class="file-video-speed-wrap">'
            + '          <button type="button" class="file-video-btn file-video-text-btn file-video-speed-btn" data-video-act="speed-toggle" title="' + this.escAttr(t('files_video_speed', 'Playback speed')) + '" aria-label="' + this.escAttr(t('files_video_speed', 'Playback speed')) + '">1×</button>'
            + '          <div class="file-video-speed-menu" data-video-speed-menu hidden>' + speedOptsHtml + '</div>'
            + '        </div>'
            + '        <button type="button" class="file-video-btn file-video-text-btn" data-video-act="fit-toggle" data-video-fit-btn title="' + this.escAttr(t('files_video_fit_toggle', 'Toggle fit / fill')) + '" aria-label="' + this.escAttr(t('files_video_fit_toggle', 'Toggle fit / fill')) + '">' + this.escHtml(t('files_video_fit', 'Fit')) + '</button>'
            + '        <button type="button" class="file-video-btn file-video-zoom-btn" data-video-act="zoom-out" title="' + this.escAttr(t('files_zoom_out', 'Zoom out')) + '" aria-label="' + this.escAttr(t('files_zoom_out', 'Zoom out')) + '">−</button>'
            + '        <button type="button" class="file-video-btn file-video-zoom-label" data-video-act="zoom-reset" title="' + this.escAttr(t('files_zoom_reset', 'Reset zoom')) + '" aria-label="' + this.escAttr(t('files_zoom_reset', 'Reset zoom')) + '">100%</button>'
            + '        <button type="button" class="file-video-btn file-video-zoom-btn" data-video-act="zoom-in" title="' + this.escAttr(t('files_zoom_in', 'Zoom in')) + '" aria-label="' + this.escAttr(t('files_zoom_in', 'Zoom in')) + '">+</button>'
            + '        <button type="button" class="file-video-btn" data-video-act="rotate" data-video-rotate-btn title="' + this.escAttr(t('files_video_rotate', 'Rotate video (landscape / portrait)')) + '" aria-label="' + this.escAttr(t('files_video_rotate', 'Rotate video (landscape / portrait)')) + '" aria-pressed="false">' + rotateSvg + '</button>'
            + '        <button type="button" class="file-video-btn" data-video-act="fullscreen" data-video-fs-btn title="' + this.escAttr(t('files_fullscreen', 'Fullscreen')) + '" aria-label="' + this.escAttr(t('files_fullscreen', 'Fullscreen')) + '" aria-pressed="false">' + fsEnterSvg + '</button>'
            + '      </div>'
            + '    </div>'
            + '  </div>'
            + '</div>');

        const shell = viewEl.querySelector('[data-file-video-shell]');
        const stage = viewEl.querySelector('[data-file-video-stage]');
        const video = viewEl.querySelector('video.file-media-preview');
        const loadingEl = viewEl.querySelector('[data-file-video-loading]');
        const loadingTextEl = viewEl.querySelector('[data-file-video-loading-text]');
        const errorEl = viewEl.querySelector('[data-file-video-error]');
        const errorMsgEl = viewEl.querySelector('[data-file-video-error-msg]');
        const errorDetailEl = viewEl.querySelector('[data-file-video-error-detail]');
        const hudEl = viewEl.querySelector('[data-file-video-hud]');
        const scrubberEl = viewEl.querySelector('[data-video-scrubber]');
        const seekInput = viewEl.querySelector('[data-video-seek]');
        const playedBar = viewEl.querySelector('[data-video-played]');
        const thumbEl = viewEl.querySelector('[data-video-thumb]');
        const bufferedBar = viewEl.querySelector('[data-video-buffered]');
        const curTimeEl = viewEl.querySelector('[data-video-time-cur]');
        const durTimeEl = viewEl.querySelector('[data-video-time-dur]');
        const playBtn = viewEl.querySelector('[data-video-play-btn]');
        const muteBtn = viewEl.querySelector('[data-video-mute-btn]');
        const volInput = viewEl.querySelector('[data-video-volume]');
        const speedBtn = viewEl.querySelector('[data-video-act="speed-toggle"]');
        const speedMenu = viewEl.querySelector('[data-video-speed-menu]');
        const fitBtn = viewEl.querySelector('[data-video-fit-btn]');
        const zoomLabel = viewEl.querySelector('[data-video-act="zoom-reset"]');
        const rotateBtn = viewEl.querySelector('[data-video-rotate-btn]');
        const fsBtn = viewEl.querySelector('[data-video-fs-btn]');
        if (!shell || !stage || !video) return;

        const MIN_ZOOM = 0.5;
        const MAX_ZOOM = 4;
        let metaLoaded = false;
        let hasError = false;
        let scrubbing = false;
        let zoom = 1;
        let panX = 0;
        let panY = 0;
        let fitMode = 'contain';
        let isRotated = false;
        let isFullscreen = false;
        let enteredNativeFs = false;
        let unregEsc = null;
        let hudTimer = null;
        let loadWatchdogTimer = null;
        let tapTimer = null;
        let lastTapAt = 0;
        let lastTapZone = '';
        let stageResizeObserver = null;

        const setTrusted = (el, html) => {
            if (el) el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
        };
        const showHud = (text, { sticky = false } = {}) => {
            if (!hudEl || !text) return;
            hudEl.textContent = text;
            hudEl.hidden = false;
            clearTimeout(hudTimer);
            if (!sticky) {
                hudTimer = setTimeout(() => { hudEl.hidden = true; }, 750);
            }
        };
        const hideHud = () => {
            clearTimeout(hudTimer);
            if (hudEl) {
                hudEl.hidden = true;
                hudEl.classList.remove('is-hold-boost');
            }
        };
        const showLoading = (msg) => {
            if (hasError) return;
            shell.classList.add('is-loading');
            if (loadingTextEl && msg) loadingTextEl.textContent = msg;
            if (loadingEl) loadingEl.hidden = false;
        };
        const clearLoading = () => {
            clearTimeout(loadWatchdogTimer);
            loadWatchdogTimer = null;
            shell.classList.remove('is-loading');
            if (loadingEl) loadingEl.hidden = true;
        };
        const showVideoError = (mediaErr) => {
            hasError = true;
            clearLoading();
            shell.classList.add('is-error');
            const code = mediaErr?.code || 0;
            const codeNames = { 1: 'ABORTED', 2: 'NETWORK', 3: 'DECODE', 4: 'SRC_NOT_SUPPORTED' };
            let msg;
            if (code === 4) msg = t('files_video_err_unsupported', 'Cannot play this video in the built-in player.');
            else if (code === 3) msg = t('files_video_err_decode', 'Video decode failed.');
            else if (code === 2) msg = t('files_video_err_network', 'Failed to load video stream.');
            else msg = t('files_video_err_generic', 'Unable to load this video.');
            if (errorMsgEl) errorMsgEl.textContent = msg;
            const detailParts = [];
            if (code) detailParts.push('MEDIA_ERR_' + (codeNames[code] || code));
            if (mediaErr?.message) detailParts.push(String(mediaErr.message));
            if (mime) detailParts.push(mime);
            if (errorDetailEl) {
                errorDetailEl.textContent = detailParts.join(' · ');
                errorDetailEl.hidden = detailParts.length === 0;
            }
            if (errorEl) errorEl.hidden = false;
        };
        const syncInlineRotationSize = () => {
            if (isRotated && !isFullscreen) {
                const w = stage.clientWidth;
                const h = stage.clientHeight;
                if (w > 0 && h > 0) {
                    stage.style.setProperty('--video-rot-w', h + 'px');
                    stage.style.setProperty('--video-rot-h', w + 'px');
                }
            } else {
                stage.style.removeProperty('--video-rot-w');
                stage.style.removeProperty('--video-rot-h');
            }
        };
        const syncRotationUi = () => {
            shell.classList.toggle('is-rotated', isRotated && isFullscreen);
            stage.classList.toggle('is-inline-rotated', isRotated && !isFullscreen);
            rotateBtn?.classList.toggle('is-active', isRotated);
            rotateBtn?.setAttribute('aria-pressed', isRotated ? 'true' : 'false');
            syncInlineRotationSize();
        };
        const toggleRotate = () => {
            isRotated = !isRotated;
            syncRotationUi();
            applyTransform(false);
            const vw = window.innerWidth || 0;
            const vh = window.innerHeight || 0;
            const nowLandscape = isRotated ? (vh >= vw) : (vw >= vh);
            showHud(nowLandscape
                ? t('files_video_rotate_landscape', 'Landscape')
                : t('files_video_rotate_portrait', 'Portrait'));
        };
        const clampPan = () => {
            if (zoom <= 1) {
                panX = 0;
                panY = 0;
                return;
            }
            const maxX = Math.max(0, (stage.clientWidth * (zoom - 1)) / 2);
            const maxY = Math.max(0, (stage.clientHeight * (zoom - 1)) / 2);
            panX = Math.max(-maxX, Math.min(maxX, panX));
            panY = Math.max(-maxY, Math.min(maxY, panY));
        };
        const applyTransform = (announce = false) => {
            if (Math.abs(zoom - 1) < 0.04) zoom = 1;
            zoom = Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, zoom));
            clampPan();
            const inlineRot = isRotated && !isFullscreen;
            const parts = [];
            if (zoom > 1 && (panX !== 0 || panY !== 0)) {
                parts.push('translate3d(' + Math.round(panX) + 'px, ' + Math.round(panY) + 'px, 0)');
            }
            if (zoom !== 1) {
                parts.push('scale(' + zoom.toFixed(3) + ')');
            }
            if (inlineRot) {
                parts.push('rotate(90deg)');
            }
            video.style.transform = parts.join(' ');
            stage.classList.toggle('is-zoomed', zoom > 1);
            const pct = Math.round(zoom * 100) + '%';
            if (zoomLabel) zoomLabel.textContent = pct;
            if (announce) showHud(pct);
        };
        const setFitMode = (next) => {
            fitMode = next === 'cover' ? 'cover' : 'contain';
            video.classList.toggle('is-cover', fitMode === 'cover');
            const label = fitMode === 'cover' ? t('files_video_fill', 'Fill') : t('files_video_fit', 'Fit');
            if (fitBtn) fitBtn.textContent = label;
            showHud(label);
        };
        const syncPlayUi = () => {
            const playing = !video.paused && !video.ended;
            shell.classList.toggle('is-playing', playing);
            setTrusted(playBtn, playing ? pauseSvg : playSvg);
            const label = playing ? t('files_video_pause', 'Pause') : t('files_video_play', 'Play');
            playBtn?.setAttribute('title', label);
            playBtn?.setAttribute('aria-label', label);
        };
        const syncMuteUi = () => {
            const muted = !!video.muted || video.volume === 0;
            setTrusted(muteBtn, muted ? muteSvg : volSvg);
            const label = muted ? t('files_video_unmute', 'Unmute') : t('files_video_mute', 'Mute');
            muteBtn?.setAttribute('title', label);
            muteBtn?.setAttribute('aria-label', label);
            if (volInput) volInput.value = String(muted ? 0 : (Number.isFinite(video.volume) ? video.volume : 1));
        };
        const syncProgressUi = () => {
            const dur = Number.isFinite(video.duration) && video.duration > 0 ? video.duration : 0;
            const cur = Number.isFinite(video.currentTime) && video.currentTime > 0 ? video.currentTime : 0;
            if (curTimeEl) curTimeEl.textContent = this._formatMediaTime(cur);
            if (durTimeEl) durTimeEl.textContent = this._formatMediaTime(dur);
            const pct = dur > 0 ? Math.max(0, Math.min(100, (cur / dur) * 100)) : 0;
            if (playedBar) playedBar.style.width = pct.toFixed(2) + '%';
            if (thumbEl) thumbEl.style.left = pct.toFixed(2) + '%';
            if (seekInput && !scrubbing) seekInput.value = String(Math.round(pct * 10));
            if (bufferedBar && dur > 0 && video.buffered && video.buffered.length > 0) {
                try {
                    const end = video.buffered.end(video.buffered.length - 1);
                    const bPct = Math.max(0, Math.min(100, (end / dur) * 100));
                    bufferedBar.style.width = bPct.toFixed(2) + '%';
                } catch (e) {}
            }
        };
        const togglePlay = () => {
            if (video.paused || video.ended) {
                const p = video.play?.();
                if (p && typeof p.catch === 'function') p.catch(() => {});
            } else {
                video.pause?.();
            }
            syncPlayUi();
        };
        const seekBy = (delta) => {
            const dur = Number.isFinite(video.duration) && video.duration > 0 ? video.duration : Infinity;
            const next = Math.max(0, Math.min(dur, (Number.isFinite(video.currentTime) ? video.currentTime : 0) + delta));
            try { video.currentTime = next; } catch (e) {}
            syncProgressUi();
            showHud((delta > 0 ? '+' : '') + delta + 's');
        };
        const setSpeed = (rate, { silent = false } = {}) => {
            const next = Number(rate) || 1;
            try { video.playbackRate = next; } catch (e) {}
            if (speedBtn) {
                speedBtn.textContent = next + '×';
                speedBtn.classList.toggle('is-boosted', Math.abs(next - 1) > 0.001);
            }
            speedMenu?.querySelectorAll('[data-video-rate]').forEach((btn) => {
                btn.classList.toggle('is-active', Number(btn.getAttribute('data-video-rate')) === next);
            });
            if (speedMenu) speedMenu.hidden = true;
            if (!silent) showHud(next + '×');
        };
        const getTauriWindow = () => {
            try {
                const winApi = window.__TAURI__?.window;
                if (winApi && typeof winApi.getCurrentWindow === 'function') {
                    return winApi.getCurrentWindow();
                }
            } catch (_) {}
            return null;
        };
        let enteredTauriWindowFs = false;
        let wasWindowFullscreenBeforeVideo = false;
        let fsTransitionToken = 0;
        const setFullscreen = (next) => {
            const want = !!next;
            if (want === isFullscreen) return;
            isFullscreen = want;
            const myToken = ++fsTransitionToken;
            shell.classList.toggle('is-pseudo-fullscreen', isFullscreen);
            shell.classList.remove('is-controls-hidden');
            setTrusted(fsBtn, isFullscreen ? fsExitSvg : fsEnterSvg);
            fsBtn?.setAttribute('aria-pressed', isFullscreen ? 'true' : 'false');
            const fsLabel = isFullscreen
                ? t('files_exit_fullscreen', 'Exit fullscreen')
                : t('files_fullscreen', 'Fullscreen');
            fsBtn?.setAttribute('title', fsLabel);
            fsBtn?.setAttribute('aria-label', fsLabel);
            const requestDomFullscreen = () => {
                const reqFs = shell.requestFullscreen || shell.webkitRequestFullscreen;
                if (typeof reqFs === 'function') {
                    Promise.resolve(reqFs.call(shell)).catch(() => {});
                }
            };
            if (isFullscreen) {
                if (typeof this._registerPopupEscape === 'function') {
                    unregEsc = this._registerPopupEscape(shell, () => setFullscreen(false));
                }
                const tauriWin = getTauriWindow();
                if (tauriWin && typeof tauriWin.setFullscreen === 'function') {
                    Promise.resolve(
                        typeof tauriWin.isFullscreen === 'function' ? tauriWin.isFullscreen() : false
                    ).then((alreadyFs) => {
                        if (myToken !== fsTransitionToken || !isFullscreen) return;
                        wasWindowFullscreenBeforeVideo = Boolean(alreadyFs);
                        if (!wasWindowFullscreenBeforeVideo) {
                            return Promise.resolve(tauriWin.setFullscreen(true)).then(() => {
                                if (myToken === fsTransitionToken && isFullscreen) {
                                    enteredTauriWindowFs = true;
                                } else {
                                    Promise.resolve(tauriWin.setFullscreen(false)).catch(() => {});
                                }
                            });
                        }
                    }).catch(() => {
                        if (myToken === fsTransitionToken && isFullscreen) requestDomFullscreen();
                    });
                } else {
                    requestDomFullscreen();
                }
            } else {
                if (unregEsc) {
                    try { unregEsc(); } catch (e) {}
                    unregEsc = null;
                }
                if (enteredTauriWindowFs && !wasWindowFullscreenBeforeVideo) {
                    enteredTauriWindowFs = false;
                    const tauriWin = getTauriWindow();
                    if (tauriWin && typeof tauriWin.setFullscreen === 'function') {
                        Promise.resolve(tauriWin.setFullscreen(false)).catch(() => {});
                    }
                }
                wasWindowFullscreenBeforeVideo = false;
                const fsEl = document.fullscreenElement || document.webkitFullscreenElement;
                const exitFs = document.exitFullscreen || document.webkitExitFullscreen;
                if (enteredNativeFs && fsEl === shell && typeof exitFs === 'function') {
                    Promise.resolve(exitFs.call(document)).catch(() => {});
                }
                enteredNativeFs = false;
            }
            syncRotationUi();
            applyTransform(false);
        };

        const onFullscreenChange = () => {
            const fsEl = document.fullscreenElement || document.webkitFullscreenElement;
            if (fsEl === shell) {
                enteredNativeFs = true;
                if (!isFullscreen) setFullscreen(true);
            } else if (enteredNativeFs && isFullscreen) {
                enteredNativeFs = false;
                setFullscreen(false);
            }
        };
        document.addEventListener('fullscreenchange', onFullscreenChange);
        document.addEventListener('webkitfullscreenchange', onFullscreenChange);

        const onDocClick = (ev) => {
            if (speedMenu && !speedMenu.hidden && !ev.target.closest?.('.file-video-speed-wrap')) {
                speedMenu.hidden = true;
            }
        };
        document.addEventListener('click', onDocClick);

        const onKeyDown = (ev) => {
            if (!document.contains(shell)) return;
            const tag = ev.target?.tagName;
            if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || ev.target?.isContentEditable) {
                if (ev.key === 'Escape' && isFullscreen) {
                    ev.preventDefault();
                    setFullscreen(false);
                }
                return;
            }
            if (ev.key === 'Escape' && isFullscreen) {
                ev.preventDefault();
                ev.stopPropagation();
                setFullscreen(false);
            } else if (ev.key === ' ' || ev.key === 'k' || ev.key === 'K') {
                ev.preventDefault();
                togglePlay();
            } else if (ev.key === 'ArrowLeft' || ev.key === 'j' || ev.key === 'J') {
                ev.preventDefault();
                seekBy(-10);
            } else if (ev.key === 'ArrowRight' || ev.key === 'l' || ev.key === 'L') {
                ev.preventDefault();
                seekBy(10);
            } else if (ev.key === 'm' || ev.key === 'M') {
                ev.preventDefault();
                video.muted = !video.muted;
                syncMuteUi();
            } else if (ev.key === 'f' || ev.key === 'F') {
                ev.preventDefault();
                setFullscreen(!isFullscreen);
            } else if (ev.key === 'r' || ev.key === 'R') {
                ev.preventDefault();
                toggleRotate();
            } else if (ev.key === '+' || ev.key === '=') {
                ev.preventDefault();
                zoom = Math.min(MAX_ZOOM, zoom * 1.25);
                applyTransform(true);
            } else if (ev.key === '-') {
                ev.preventDefault();
                zoom = Math.max(MIN_ZOOM, zoom / 1.25);
                applyTransform(true);
            } else if (ev.key === '0') {
                ev.preventDefault();
                zoom = 1;
                applyTransform(true);
            }
        };
        document.addEventListener('keydown', onKeyDown, true);

        const onWindowResize = () => {
            if (isRotated && !isFullscreen) syncInlineRotationSize();
        };
        window.addEventListener('resize', onWindowResize);
        if (typeof ResizeObserver === 'function') {
            stageResizeObserver = new ResizeObserver(() => {
                if (isRotated && !isFullscreen) syncInlineRotationSize();
            });
            try { stageResizeObserver.observe(stage); } catch (e) {}
        }

        if (video.readyState >= 1) {
            metaLoaded = true;
            clearLoading();
        } else {
            loadWatchdogTimer = setTimeout(() => {
                if (!metaLoaded && !hasError && loadingTextEl) {
                    loadingTextEl.textContent = t('files_video_stalled', 'Video is taking a long time to load.');
                }
            }, 20000);
        }

        video.addEventListener('loadedmetadata', () => {
            metaLoaded = true;
            clearLoading();
            syncProgressUi();
            syncPlayUi();
            syncMuteUi();
        });
        video.addEventListener('loadeddata', clearLoading);
        video.addEventListener('canplay', clearLoading);
        video.addEventListener('playing', clearLoading);
        video.addEventListener('seeked', clearLoading);
        video.addEventListener('waiting', () => {
            if (!video.paused && !video.ended) {
                showLoading(t('files_video_loading', 'Loading video…'));
            }
        });
        video.addEventListener('play', syncPlayUi);
        video.addEventListener('pause', syncPlayUi);
        video.addEventListener('ended', syncPlayUi);
        video.addEventListener('timeupdate', syncProgressUi);
        video.addEventListener('durationchange', syncProgressUi);
        video.addEventListener('progress', syncProgressUi);
        video.addEventListener('volumechange', syncMuteUi);
        video.addEventListener('error', () => {
            if (!metaLoaded && typeof onPreMetaError === 'function') {
                const handled = onPreMetaError(video.error);
                if (handled) return;
            }
            showVideoError(video.error);
        });

        const applyScrubFraction = (frac) => {
            if (!Number.isFinite(frac)) return;
            const clamped = Math.max(0, Math.min(1, frac));
            const pctStr = (clamped * 100).toFixed(2) + '%';
            if (playedBar) playedBar.style.width = pctStr;
            if (thumbEl) thumbEl.style.left = pctStr;
            if (seekInput) seekInput.value = String(Math.round(clamped * 1000));
            const dur = Number.isFinite(video.duration) && video.duration > 0 ? video.duration : 0;
            if (dur > 0) {
                const target = clamped * dur;
                try { video.currentTime = target; } catch (e) {}
                if (curTimeEl) curTimeEl.textContent = this._formatMediaTime(target);
            }
        };
        if (scrubberEl) {
            let activeScrubPointerId = null;
            const fractionFromPointer = (ev) => {
                const rect = scrubberEl.getBoundingClientRect();
                if (!rect) return null;
                if (isFullscreen && isRotated) {
                    if (rect.height <= 0) return null;
                    return Math.max(0, Math.min(1, (ev.clientY - rect.top) / rect.height));
                }
                if (rect.width <= 0) return null;
                return Math.max(0, Math.min(1, (ev.clientX - rect.left) / rect.width));
            };
            const finishScrub = (ev) => {
                if (!scrubbing) return;
                if (activeScrubPointerId !== null && ev?.pointerId !== undefined && ev.pointerId !== activeScrubPointerId) return;
                scrubbing = false;
                scrubberEl.classList.remove('is-scrubbing');
                if (activeScrubPointerId !== null) {
                    try { scrubberEl.releasePointerCapture?.(activeScrubPointerId); } catch (e) {}
                    activeScrubPointerId = null;
                }
                syncProgressUi();
            };
            scrubberEl.addEventListener('pointerdown', (ev) => {
                if (ev.button !== undefined && ev.button !== 0) return;
                ev.preventDefault();
                ev.stopPropagation();
                scrubbing = true;
                activeScrubPointerId = ev.pointerId ?? null;
                scrubberEl.classList.add('is-scrubbing');
                if (activeScrubPointerId !== null) {
                    try { scrubberEl.setPointerCapture?.(activeScrubPointerId); } catch (e) {}
                }
                const frac = fractionFromPointer(ev);
                if (frac !== null) applyScrubFraction(frac);
            });
            scrubberEl.addEventListener('pointermove', (ev) => {
                if (!scrubbing) return;
                if (activeScrubPointerId !== null && ev.pointerId !== activeScrubPointerId) return;
                const frac = fractionFromPointer(ev);
                if (frac !== null) applyScrubFraction(frac);
            });
            scrubberEl.addEventListener('pointerup', finishScrub);
            scrubberEl.addEventListener('pointercancel', finishScrub);
            scrubberEl.addEventListener('click', (ev) => {
                ev.stopPropagation();
                const frac = fractionFromPointer(ev);
                if (frac !== null) applyScrubFraction(frac);
            });
        }
        if (seekInput) {
            seekInput.addEventListener('input', () => {
                applyScrubFraction(Number(seekInput.value) / 1000);
            });
            seekInput.addEventListener('change', () => {
                syncProgressUi();
            });
        }
        if (volInput) {
            volInput.addEventListener('input', () => {
                const v = Math.max(0, Math.min(1, Number(volInput.value)));
                video.volume = v;
                video.muted = v === 0;
                syncMuteUi();
            });
        }

        shell.addEventListener('click', (ev) => {
            const rateBtn = ev.target.closest?.('[data-video-rate]');
            if (rateBtn) {
                ev.stopPropagation();
                setSpeed(rateBtn.getAttribute('data-video-rate'));
                return;
            }
            const actBtn = ev.target.closest?.('[data-video-act]');
            if (!actBtn) return;
            ev.stopPropagation();
            const act = actBtn.getAttribute('data-video-act');
            if (act === 'toggle-play') togglePlay();
            else if (act === 'seek-back') seekBy(-10);
            else if (act === 'seek-fwd') seekBy(10);
            else if (act === 'mute') {
                video.muted = !video.muted;
                if (!video.muted && video.volume === 0) video.volume = 1;
                syncMuteUi();
            } else if (act === 'speed-toggle') {
                if (speedMenu) speedMenu.hidden = !speedMenu.hidden;
            } else if (act === 'fit-toggle') {
                setFitMode(fitMode === 'contain' ? 'cover' : 'contain');
            } else if (act === 'zoom-in') {
                zoom = Math.min(MAX_ZOOM, zoom * 1.25);
                applyTransform(true);
            } else if (act === 'zoom-out') {
                zoom = Math.max(MIN_ZOOM, zoom / 1.25);
                applyTransform(true);
            } else if (act === 'zoom-reset') {
                zoom = 1;
                applyTransform(true);
            } else if (act === 'rotate') {
                toggleRotate();
            } else if (act === 'fullscreen') {
                setFullscreen(!isFullscreen);
            } else if (act === 'retry') {
                if (typeof onRetry === 'function') {
                    onRetry();
                } else {
                    hasError = false;
                    shell.classList.remove('is-error');
                    if (errorEl) errorEl.hidden = true;
                    showLoading(t('files_video_loading', 'Loading video…'));
                    try { video.load?.(); } catch (e) {}
                }
            } else if (act === 'download') {
                if (targetPath && typeof this.fileDownload === 'function') {
                    this.fileDownload(targetPath);
                }
            }
        });

        // Stage gestures: wheel zoom, pinch-to-zoom, drag-to-pan when zoomed,
        // long-press (>=320ms) for temporary 2x fast-forward,
        // single tap (play/pause in inline, toggle chrome in fullscreen),
        // double tap left/right (-10s / +10s) or center (toggle 2x zoom).
        let panLast = null;
        let dragMoved = 0;
        let pinching = false;
        let pinchDist0 = 0;
        let pinchZoom0 = 1;
        let holdTimer = null;
        let holdActive = false;
        let holdPointerId = null;
        let holdStartPos = null;
        let holdPrevRate = 1;
        let holdWasPaused = false;
        let suppressNextStageClick = false;
        const cancelHoldTimer = () => {
            if (holdTimer) {
                clearTimeout(holdTimer);
                holdTimer = null;
            }
        };
        const endHoldBoost = () => {
            cancelHoldTimer();
            holdPointerId = null;
            holdStartPos = null;
            if (!holdActive) return;
            holdActive = false;
            shell.classList.remove('is-hold-speed');
            try { video.playbackRate = holdPrevRate; } catch (e) {}
            if (speedBtn) {
                speedBtn.textContent = holdPrevRate + '×';
                speedBtn.classList.toggle('is-boosted', Math.abs(holdPrevRate - 1) > 0.001);
            }
            if (holdWasPaused) {
                try { video.pause?.(); } catch (e) {}
            }
            hideHud();
            syncPlayUi();
        };
        const pinchDist = (touches) => Math.hypot(
            touches[0].clientX - touches[1].clientX,
            touches[0].clientY - touches[1].clientY,
        );
        stage.addEventListener('wheel', (ev) => {
            ev.preventDefault();
            zoom = Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, zoom * (ev.deltaY < 0 ? 1.15 : 1 / 1.15)));
            applyTransform(true);
        }, { passive: false });
        stage.addEventListener('contextmenu', (ev) => {
            if (holdActive || holdTimer) ev.preventDefault();
        });
        stage.addEventListener('pointerdown', (ev) => {
            if (hasError || ev.target.closest?.('button') || pinching) return;
            if (ev.button !== undefined && ev.button !== 0) return;
            dragMoved = 0;
            holdPointerId = ev.pointerId ?? null;
            holdStartPos = { x: ev.clientX, y: ev.clientY };
            cancelHoldTimer();
            holdTimer = setTimeout(() => {
                holdTimer = null;
                if (pinching || !document.contains(shell)) return;
                holdActive = true;
                suppressNextStageClick = true;
                holdPrevRate = Number.isFinite(video.playbackRate) && video.playbackRate > 0 ? video.playbackRate : 1;
                holdWasPaused = Boolean(video.paused && !video.ended);
                shell.classList.add('is-hold-speed');
                try { video.playbackRate = 2; } catch (e) {}
                if (holdWasPaused) {
                    const p = video.play?.();
                    if (p && typeof p.catch === 'function') p.catch(() => {});
                }
                if (speedBtn) {
                    speedBtn.textContent = '2×';
                    speedBtn.classList.add('is-boosted');
                }
                if (hudEl) hudEl.classList.add('is-hold-boost');
                showHud('2× »', { sticky: true });
                syncPlayUi();
            }, 320);
            if (zoom <= 1) return;
            panLast = { x: ev.clientX, y: ev.clientY };
            stage.classList.add('dragging');
            try { stage.setPointerCapture(ev.pointerId); } catch (e) {}
        });
        stage.addEventListener('pointermove', (ev) => {
            if (holdStartPos && holdTimer && (holdPointerId === null || ev.pointerId === holdPointerId)) {
                const moved = Math.hypot(ev.clientX - holdStartPos.x, ev.clientY - holdStartPos.y);
                if (moved > 10) cancelHoldTimer();
            }
            if (!panLast || pinching) return;
            const rawDx = ev.clientX - panLast.x;
            const rawDy = ev.clientY - panLast.y;
            const dx = (isFullscreen && isRotated) ? rawDy : rawDx;
            const dy = (isFullscreen && isRotated) ? -rawDx : rawDy;
            dragMoved += Math.hypot(rawDx, rawDy);
            panX += dx;
            panY += dy;
            panLast = { x: ev.clientX, y: ev.clientY };
            applyTransform(false);
        });
        const endPan = () => {
            panLast = null;
            stage.classList.remove('dragging');
            endHoldBoost();
        };
        stage.addEventListener('pointerup', endPan);
        stage.addEventListener('pointercancel', endPan);
        window.addEventListener('blur', endHoldBoost);
        stage.addEventListener('touchstart', (ev) => {
            if (ev.touches.length !== 2) return;
            endHoldBoost();
            pinching = true;
            panLast = null;
            pinchDist0 = pinchDist(ev.touches);
            pinchZoom0 = zoom;
        }, { passive: true });
        stage.addEventListener('touchmove', (ev) => {
            if (!pinching || ev.touches.length !== 2 || !pinchDist0) return;
            ev.preventDefault();
            zoom = Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, pinchZoom0 * (pinchDist(ev.touches) / pinchDist0)));
            applyTransform(true);
        }, { passive: false });
        const endPinch = () => { pinching = false; pinchDist0 = 0; };
        stage.addEventListener('touchend', endPinch);
        stage.addEventListener('touchcancel', endPinch);

        stage.addEventListener('click', (ev) => {
            if (hasError) return;
            if (suppressNextStageClick) {
                suppressNextStageClick = false;
                dragMoved = 0;
                return;
            }
            if (ev.target.closest?.('button') || dragMoved >= 6) {
                dragMoved = 0;
                return;
            }
            const rect = stage.getBoundingClientRect();
            const relX = (isFullscreen && isRotated)
                ? (rect.height > 0 ? (ev.clientY - rect.top) / rect.height : 0.5)
                : (rect.width > 0 ? (ev.clientX - rect.left) / rect.width : 0.5);
            const zone = relX < 0.3 ? 'left' : (relX > 0.7 ? 'right' : 'center');
            const now = Date.now();
            if (now - lastTapAt < 260 && zone === lastTapZone) {
                clearTimeout(tapTimer);
                lastTapAt = 0;
                if (zone === 'left') seekBy(-10);
                else if (zone === 'right') seekBy(10);
                else {
                    zoom = zoom > 1.05 ? 1 : 2;
                    applyTransform(true);
                }
                return;
            }
            lastTapAt = now;
            lastTapZone = zone;
            clearTimeout(tapTimer);
            tapTimer = setTimeout(() => {
                if (isFullscreen) {
                    shell.classList.toggle('is-controls-hidden');
                } else {
                    togglePlay();
                }
            }, 220);
        });

        syncPlayUi();
        syncMuteUi();
        syncProgressUi();

        state._fileVideoCleanup = () => {
            endHoldBoost();
            clearTimeout(hudTimer);
            clearTimeout(loadWatchdogTimer);
            clearTimeout(tapTimer);
            if (stageResizeObserver) {
                try { stageResizeObserver.disconnect(); } catch (e) {}
                stageResizeObserver = null;
            }
            window.removeEventListener('resize', onWindowResize);
            window.removeEventListener('blur', endHoldBoost);
            document.removeEventListener('fullscreenchange', onFullscreenChange);
            document.removeEventListener('webkitfullscreenchange', onFullscreenChange);
            document.removeEventListener('click', onDocClick);
            document.removeEventListener('keydown', onKeyDown, true);
            if (isFullscreen) setFullscreen(false);
            try { video.pause?.(); } catch (e) {}
        };
    }

    // Width-based zoom: at z=1 the img falls back to the CSS fit rules; any
    // other factor sets an explicit width so the stage becomes scrollable
    // (native scrollbar + drag pan) instead of needing hand-rolled panning.
    _setImageZoom(z) {
        this._fileState()._fileImageZoom = Math.max(0.2, Math.min(10, z));
        this._applyImageZoom();
    }

    _applyImageZoom() {
        const viewEl = this._filesElement('fileViewContent');
        const img = viewEl ? viewEl.querySelector('img.file-media-preview') : null;
        const stage = viewEl ? viewEl.querySelector('.file-media-stage') : null;
        const label = viewEl ? viewEl.querySelector('.file-media-zoom-label') : null;
        if (!img) return;
        const z = this._fileState()._fileImageZoom;
        if (z === 1) {
            img.style.width = '';
            img.style.maxWidth = '';
            img.style.maxHeight = '';
            img.classList.remove('is-zoomed');
            if (stage) stage.classList.remove('is-zoomed');
        } else {
            // Capture the fit width once, before the inline style lands.
            if (!this._fileState()._fileImageBaseW && img.clientWidth > 0) this._fileState()._fileImageBaseW = img.clientWidth;
            if (!this._fileState()._fileImageBaseW && img.naturalWidth > 0) this._fileState()._fileImageBaseW = img.naturalWidth;
            if (this._fileState()._fileImageBaseW) img.style.width = Math.round(this._fileState()._fileImageBaseW * z) + 'px';
            img.style.maxWidth = 'none';
            img.style.maxHeight = 'none';
            img.classList.add('is-zoomed');
            if (stage) stage.classList.add('is-zoomed');
        }
        if (label) label.textContent = Math.round(z * 100) + '%';
    }

    _renderPdfContent(pdfData, name) {
        const viewEl = this._filesElement('fileViewContent');
        let src = '';
        if (pdfData instanceof Uint8Array) {
            src = URL.createObjectURL(new Blob([pdfData], { type: 'application/pdf' }));
        } else {
            src = URL.createObjectURL(new Blob([this._decodeBase64ToBytes(pdfData || '')], { type: 'application/pdf' }));
        }
        this._rememberFilePreviewUrl(src);
        viewEl.className = '';
        viewEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div class="file-media-wrap"><iframe class="file-pdf-preview" title="' + this.escAttr(name) + '" src="' + src + '"></iframe></div>');
    }

    _renderFileMarkdown(viewEl, content) {
        viewEl.className = 'markdown-body';
        if (typeof marked !== 'undefined' && typeof DOMPurify !== 'undefined') {
            // File content is attacker-controlled (the user is viewing
            // a file from a remote device that might be compromised).
            // Sanitize before assigning to innerHTML. DOMPurify's default
            // profile still lets forms and styling through, which is
            // enough to draw a fake dialog over the app or ship typed
            // text off-site (issue #16 W4-02). So: no form controls, no
            // <style>, no top-layer <dialog>, and no style / id / name /
            // class attributes — class would let the content borrow the
            // app's own modal styling. The preview's CSS only targets
            // elements, so markdown loses nothing. No data-* attributes
            // either (codex r1): the app dispatches clicks on
            // `closest('[data-act]')` at document level, so file content
            // must not be able to address the app's own actions.
            // marked draws a task item as a disabled checkbox <input>,
            // which the profile removes — done and not-done items then
            // looked the same (codex r1). The box becomes inert text
            // first. This is done on the parsed elements, never on the
            // markup as text (codex r2): a hand-written `<input
            // type="checkbox" data-checked="no">` is NOT done, a
            // `title="<input type=checkbox>"` is not an element at all,
            // and an `<input>` written by hand becomes the same text.
            // The elements are the tree DOMPurify has itself parsed
            // (codex r3): parsing marked's output a second time, in a
            // detached <template> that was then serialised and parsed
            // again, lost content — a stray `<col>` took the rest of the
            // preview with it, a hand-written <pre> one more newline.
            // The mark goes in just before the checkbox; DOMPurify then
            // removes the <input> as it always did, so its walk of the
            // content carries on from the next node.
            // `doc.createElement` of the document being sanitised can be
            // the form named "createElement" in it (WebKit, codex r5):
            // the method is read off that document's prototype chain,
            // which file content cannot shadow. (Its depth differs
            // between engines, so it is looked up, not counted.)
            const createElementOf = (doc) => {
                for (let proto = Object.getPrototypeOf(doc); proto; proto = Object.getPrototypeOf(proto)) {
                    if (typeof proto.createElement === 'function') return proto.createElement;
                }
                return null;
            };
            const markCheckbox = (node) => {
                // A file with `<form><input name="matches">` makes the
                // form's `matches` that control (named form fields shadow
                // what the element inherits, in browsers): not callable,
                // and nothing to mark either (codex r4).
                if (typeof node.matches !== 'function' || !node.matches('input[type="checkbox" i]')) return;
                const doc = node.ownerDocument;
                const createElement = createElementOf(doc);
                if (!createElement) return;
                const done = node.hasAttribute('checked');
                const mark = createElement.call(doc, 'span');
                mark.setAttribute('role', 'checkbox');
                mark.setAttribute('aria-checked', done ? 'true' : 'false');
                mark.setAttribute('aria-disabled', 'true');
                mark.textContent = done ? '☑' : '☐';
                node.before(mark);
            };
            DOMPurify.addHook('beforeSanitizeElements', markCheckbox);
            try {
                // issue #16 W4-06: DOMPurify produces the TrustedHTML
                // itself under require-trusted-types-for 'script'
                // (RETURN_TRUSTED_TYPE + its own `dompurify` policy,
                // listed in the CSP); without Trusted Types the option is
                // ignored and a plain string comes back, as before.
                const renderedMarkdown = globalThis.__omtMathRender?.renderMarkdownWithMath
                    ? globalThis.__omtMathRender.renderMarkdownWithMath(content, (md) => marked.parse(md))
                    : marked.parse(content);
                viewEl.innerHTML = DOMPurify.sanitize(renderedMarkdown, {
                    FORBID_TAGS: ['form', 'input', 'button', 'select', 'option', 'textarea', 'style', 'dialog'],
                    FORBID_ATTR: ['style', 'id', 'name', 'class'],
                    ALLOW_DATA_ATTR: false,
                    RETURN_TRUSTED_TYPE: true,
                });
            } finally {
                DOMPurify.removeHook('beforeSanitizeElements', markCheckbox);
            }
            // Open links in new tab
            viewEl.querySelectorAll('a').forEach(a => {
                a.setAttribute('target', '_blank');
                a.setAttribute('rel', 'noopener noreferrer');
            });
        } else {
            // Fail-closed: if either library is missing, fall back to
            // the safe escaped <pre> path rather than the unsafe
            // marked-only path.
            viewEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<pre>' + this.escHtml(content) + '</pre>');
        }
    }

    _syncFileTextActions() {
        const state = this._fileState();
        const view = state._fileViewMode === 'view';
        const text = view && ['text', 'unknown'].includes(state._fileViewerKind) && typeof state._fileRawContent === 'string';
        const md = text && this._isMarkdownFile(state.fileManagerEditing || '');
        const source = this._filesElement('fileViewContent')?.dataset.source === 'true';
        const label = (btn, key) => {
            if (!btn) return;
            btn.dataset.i18n = key;
            btn.textContent = this._fileT(key);
        };
        label(this._filesElement('fileEditorToggleView'), view ? 'files_edit' : 'files_view');
        label(this._filesElement('fileCopyText')?.querySelector('span'), md ? 'files_plain' : 'files_copy');
        label(this._filesElement('fileMarkdownToggle'), source ? 'files_md_preview' : 'files_md_source');
        for (const id of ['fileCopyText', 'fileCopyRich', 'fileMarkdownToggle']) {
            const el = this._filesElement(id);
            if (el) el.style.display = (id === 'fileCopyText' ? text : md) ? '' : 'none';
        }
    }

    fileToggleMarkdown() {
        const state = this._fileState();
        if (state._fileViewMode !== 'view' || !this._isMarkdownFile(state.fileManagerEditing || '')) return;
        const el = this._filesElement('fileViewContent');
        const fraction = el.scrollTop / Math.max(1, el.scrollHeight - el.clientHeight);
        el.dataset.source = String(el.dataset.source !== 'true');
        this._renderViewContent(state._fileRawContent, this._fileBaseName(state.fileManagerEditing));
        el.scrollTop = fraction * Math.max(0, el.scrollHeight - el.clientHeight);
        this._syncFileTextActions();
    }

    async fileCopyContent(rich) {
        const state = this._fileState();
        const text = state._fileRawContent;
        if (state._fileViewMode !== 'view' || typeof text !== 'string' || !['text', 'unknown'].includes(state._fileViewerKind)) return;
        try {
            if (rich && this._isMarkdownFile(state.fileManagerEditing) && typeof marked !== 'undefined' && typeof DOMPurify !== 'undefined') {
                const preview = document.createElement('div');
                this._renderFileMarkdown(preview, text);
                if (await globalThis.__omtAcpView?.AcpSessionView?.writeRichClipboard(document, preview.innerHTML, text)) {
                    this.showToast(this._fileT('acp_copied_rich_text'), 1800);
                    return;
                }
            }
            const bridge = window.__omtShellBridge;
            if (bridge?.writeClipboardText) await bridge.writeClipboardText(window, this._shellInfo, { text });
            else await navigator.clipboard.writeText(text);
            this.showToast(this._fileT(rich ? 'files_plain_fallback' : 'copied'), 1800);
        } catch {
            this.showToast(this._fileT('copy_failed'), 2400);
        }
    }

    // --- View rendering by file type ---
    _renderViewContent(content, name) {
        const viewEl = this._filesElement('fileViewContent');
        const jumpLine = this._fileState()._pendingJumpLine;
        const jumpEnd = this._fileState()._pendingJumpEndLine || jumpLine;
        if (jumpLine) {
            // Explicit line jump (#L123 / file:line): always open line-numbered
            // source view (including for Markdown and JSON) so the target line
            // is accurately highlighted and scrolled into view.
            viewEl.className = '';
            const lines = String(content || '').split('\n');
            const html = lines.map((ln, idx) => {
                const num = idx + 1;
                const hl = num >= jumpLine && num <= jumpEnd ? ' is-highlighted' : '';
                return '<span class="file-code-line' + hl + '" data-line="' + num + '">'
                    + this.escHtml(ln) + '</span>';
            }).join('\n');
            viewEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<pre>' + html + '</pre>');
            this._fileState()._pendingJumpLine = null;
            this._fileState()._pendingJumpEndLine = null;
            const target = viewEl.querySelector('.file-code-line[data-line="' + jumpLine + '"]');
            if (target && typeof target.scrollIntoView === 'function') {
                requestAnimationFrame(() => {
                    try { target.scrollIntoView({ block: 'center' }); } catch (_) {}
                });
            }
            this._applyTextWrap();
            return;
        }
        if (this._isMarkdownFile(name) && viewEl.dataset.source !== 'true') {
            this._renderFileMarkdown(viewEl, content);
            viewEl.querySelectorAll('table').forEach(table => {
                const scroll = document.createElement('div');
                scroll.className = 'file-table-scroll';
                table.replaceWith(scroll);
                scroll.append(table);
            });
        } else if (this._isJsonFile(name)) {
            viewEl.className = '';
            try {
                const obj = JSON.parse(content);
                const formatted = JSON.stringify(obj, null, 2);
                viewEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<pre>' + this._highlightJson(formatted) + '</pre>');
            } catch (e) {
                // Invalid JSON — show raw with error note
                viewEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="color:var(--omt-danger);font-size:12px;margin-bottom:8px">' + this._fileTHtml('files_invalid_json', { message: e.message }) + '</div><pre>' + this.escHtml(content) + '</pre>');
            }
        } else {
            // Plain text view — read-only monospace
            viewEl.className = '';
            const jumpLine = this._fileState()._pendingJumpLine;
            const jumpEnd = this._fileState()._pendingJumpEndLine || jumpLine;
            if (jumpLine) {
                const lines = String(content || '').split('\n');
                const html = lines.map((ln, idx) => {
                    const num = idx + 1;
                    const hl = num >= jumpLine && num <= jumpEnd ? ' is-highlighted' : '';
                    return '<span class="file-code-line' + hl + '" data-line="' + num + '">'
                        + this.escHtml(ln) + '</span>';
                }).join('\n');
                viewEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<pre>' + html + '</pre>');
                this._fileState()._pendingJumpLine = null;
                this._fileState()._pendingJumpEndLine = null;
                const target = viewEl.querySelector('.file-code-line[data-line="' + jumpLine + '"]');
                if (target && typeof target.scrollIntoView === 'function') {
                    requestAnimationFrame(() => {
                        try { target.scrollIntoView({ block: 'center' }); } catch (_) {}
                    });
                }
            } else {
                viewEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<pre>' + this.escHtml(content) + '</pre>');
            }
        }
        // className assignments above wipe the wrap toggle state — re-apply.
        this._applyTextWrap();
    }

    _highlightJson(json) {
        // Simple JSON syntax highlighting via regex. Keys and string values
        // must be tokenized in ONE pass: a second string pass would re-match
        // the injected class="json-key" attribute and shred the markup into
        // visible text.
        return json.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
            .replace(/"([^"\\]*(\\.[^"\\]*)*)"(\s*:)?/g, (m, body, _esc, colon) => colon !== undefined
                ? '<span class="json-key">"' + body + '"</span>' + colon
                : '<span class="json-str">"' + body + '"</span>')
            .replace(/\b(-?\d+\.?\d*([eE][+-]?\d+)?)\b/g, '<span class="json-num">$1</span>')
            .replace(/\b(true|false)\b/g, '<span class="json-bool">$1</span>')
            .replace(/\bnull\b/g, '<span class="json-null">null</span>');
    }

    _applyFileViewMode() {
        const textarea = this._filesElement('fileEditorContent');
        const viewEl = this._filesElement('fileViewContent');
        const saveBtn = this._filesElement('fileEditorSaveBtn');
        if (this._fileState()._fileViewMode === 'view') {
            textarea.style.display = 'none';
            viewEl.style.display = '';
            saveBtn.style.display = 'none';
        } else {
            textarea.style.display = '';
            viewEl.style.display = 'none';
            saveBtn.style.display = '';
        }
        // Preview actions live in the editor toolbar and only make sense in
        // view mode; the wrap toggle additionally only applies to text kinds.
        const isView = this._fileState()._fileViewMode === 'view';
        this._syncFileTextActions();
        const previewBtnIds = ['fileEditorRefreshBtn', 'fileEditorDownloadBtn', 'fileEditorInfoBtn', 'fileEditorRenameBtn', 'fileEditorDeleteBtn'];
        for (const id of previewBtnIds) {
            const btn = this._filesElement(id);
            if (btn) btn.style.display = isView ? '' : 'none';
        }
        const wrapBtn = this._filesElement('fileEditorWrapBtn');
        if (wrapBtn) wrapBtn.style.display = (isView && this._fileState()._fileViewerKind === 'text') ? '' : 'none';
    }

    // --- Preview toolbar actions ---
    filePreviewReload() {
        if (!this._fileState().fileManagerEditing) return;
        this._fileState()._filePreviewSize = null;
        this.fileOpen(this._fileState().fileManagerEditing, this._fileState()._fileViewMode === 'edit');
    }

    fileEditorDownload() {
        if (this._fileState().fileManagerEditing) this.fileDownload(this._fileState().fileManagerEditing);
    }

    fileEditorShowInfo() {
        if (this._fileState().fileManagerEditing) this.showFileInfo(this._fileState().fileManagerEditing);
    }

    fileEditorRename() {
        if (this._fileState().fileManagerEditing) this.fileRename(this._fileState().fileManagerEditing);
    }

    fileEditorDelete() {
        if (this._fileState().fileManagerEditing) this.fileDelete(this._fileState().fileManagerEditing);
    }

    fileEditorToggleWrap() {
        this._fileViewWrap = this._fileViewWrap === false;
        try {
            if (this._fileViewWrap) localStorage.removeItem('files_view_wrap');
            else localStorage.setItem('files_view_wrap', '0');
        } catch (e) { /* storage unavailable — session-only toggle */ }
        this._applyTextWrap();
    }

    _applyTextWrap() {
        const wrap = this._fileViewWrap !== false;
        const viewEl = this._filesElement('fileViewContent');
        if (viewEl) viewEl.classList.toggle('no-wrap', !wrap);
        const btn = this._filesElement('fileEditorWrapBtn');
        if (btn) btn.setAttribute('aria-pressed', wrap ? 'true' : 'false');
    }

    fileEditorToggleView() {
        if (this._fileState()._fileViewMode === 'view') {
            // Switching to edit: sync textarea from stored content (in case view was rendered)
            this._fileState()._fileViewMode = 'edit';
        } else {
            // Switching to view: update stored content from textarea
            this._fileState()._fileRawContent = this._filesElement('fileEditorContent').value;
            this._fileState()._fileViewMode = 'view';
        }
        this._applyFileViewMode();
        if (this._fileState()._fileViewMode === 'view' && this._fileState().fileManagerEditing) {
            const name = this._fileBaseName(this._fileState().fileManagerEditing);
            this._renderViewContent(this._fileState()._fileRawContent || this._filesElement('fileEditorContent').value, name);
        }
    }

    _syncFileEditorBackButton() {
        const btn = this._filesElement('fileEditorBackBtn');
        if (!btn) return;
        const returnToSession = !!(this._fileState()._openedFromSession && !this._filesPanelOpen && !this._splitView);
        const key = returnToSession ? 'files_back_to_session' : 'files_back';
        const label = this._fileT(key);
        btn.classList.toggle('is-session-return', returnToSession);
        btn.setAttribute('aria-label', label);
        btn.title = label;
        const span = btn.querySelector('.file-editor-back-label');
        if (span) {
            span.dataset.i18n = key;
            span.textContent = label;
        }
    }

    fileEditorBack(opts = {}) {
        const state = this._fileState();
        const returnToSession = !opts?.forceList
            && !!(state._openedFromSession && !this._filesPanelOpen && !this._splitView);
        state._openedFromSession = false;
        const file = state.fileManagerEditing;
        const dir = file ? this._fileParentPath(file) : state.fileManagerPath;
        const history = this._filesNavHistoryBySession?.[this._fileSurfaceSessionId()];
        if (history?.at(-1)?.dir === dir) history.pop();
        state.fileManagerEditing = null;
        this._saveCachedFilesSessionState(this._fileSurfaceSessionId(), { dir, file: null });
        state._fileViewMode = 'view';
        state._fileRawContent = null;
        // Drop any in-flight preview fetch and reset viewer state.
        state._filePreviewSeq = (state._filePreviewSeq || 0) + 1;
        state._filePreviewSize = null;
        state._fileViewerKind = null;
        state._fileViewerMime = '';
        state._fileImageZoom = 1;
        state._fileImageBaseW = null;
        this._revokeFilePreviewUrl?.();
        const backMeta = this._filesElement('fileEditorMeta');
        if (backMeta) backMeta.style.display = 'none';
        this._filesElement('fileEditor').style.display = 'none';
        const view = this._filesElement('fileViewContent');
        if (view) {
            view.style.display = '';
            view.replaceChildren();
        }
        const editor = this._filesElement('fileEditorContent');
        if (editor) {
            editor.style.display = 'none';
            editor.value = '';
        }
        for (const id of ['fileEditorToggleView', 'fileEditorSaveBtn', 'fileEditorEncoding']) {
            const el = this._filesElement(id);
            if (el) el.style.display = id === 'fileEditorToggleView' ? '' : 'none';
        }
        this._syncFileEditorBackButton();
        if (returnToSession && typeof this.switchView === 'function') {
            const fileList = this._filesElement('fileList');
            if (fileList) fileList.style.display = '';
            const fileToolbar = this._filesElement('fileToolbar');
            if (fileToolbar) fileToolbar.style.display = 'flex';
            this._updateFilesNavBack();
            this.switchView('terminal');
            return;
        }
        state._filesNavBackSuppress = true;
        try {
            this.fileListDir(dir, file ? this._fileBaseName(file) : null);
        } finally {
            state._filesNavBackSuppress = false;
        }
        this._updateFilesNavBack();
    }

    async fileEditorSave() {
        const path = this._fileState().fileManagerEditing;
        if (!path) return;
        const scope = this._splitFilePanel(this._fileSurfaceSessionId());
        const context = this._fileSurfaceContext();
        const content = this._filesElement('fileEditorContent').value;
        const name = this._fileBaseName(path);
        const ext = this._fileExt(name);

        // Validate content
        const err = this._validateContent(content, ext);
        if (err) {
            if (!await this._fileConfirm(this._fileT('files_validation_warning'), this._fileT('files_save_anyway', { error: err }))) return;
        }

        if (!context.stillCurrent() || this._fileState().fileManagerEditing !== path) return;
        const statusEl = this._filesElement('fileEditorStatus');
        statusEl.textContent = this._fileT('files_saving');
        statusEl.style.color = 'var(--omt-warm)';

        const { sessionId, ws } = context;
        if (!ws || ws.readyState !== WebSocket.OPEN) {
            statusEl.textContent = this._fileT('files_not_connected');
            statusEl.style.color = 'var(--omt-danger)';
            return;
        }
        const bytes = new TextEncoder().encode(content);
        if (bytes.length > 10 * 1024 * 1024 || this._pendingTransfer) {
            statusEl.textContent = this._fileT(bytes.length > 10 * 1024 * 1024 ? 'files_save_failed' : 'files_transfer_busy');
            statusEl.style.color = 'var(--omt-danger)';
            return;
        }
        const canStreamSave = this.terminals?.[sessionId]?.fileEditorWriteWs === ws;
        if (!canStreamSave && bytes.length > 512 * 1024) {
            statusEl.textContent = this._fileT('files_editor_upgrade_required');
            statusEl.style.color = 'var(--omt-danger)';
            return;
        }
        this._pendingTransfer = { kind: 'upload', sessionId };
        let saved = false;
        try {
            if (canStreamSave) {
                saved = await this._fileUploadOne(new File([bytes], name), {
                    sessionId, ws, destDir: this._fileDirName(path), refreshAfter: false, writeInPlace: true,
                });
            } else {
                // Preserve legacy file_write semantics on older agents;
                // they would ignore the upload's write_in_place field.
                saved = await new Promise((resolve) => {
                    const timer = setTimeout(() => resolve(false), 20000);
                    const sent = this._fileSend({ type: 'file_write', session_id: sessionId, cwd: path,
                        data: this._bytesToBase64(bytes) }, (reply) => {
                        clearTimeout(timer);
                        resolve(!reply.error && reply.status !== 'error');
                    }, ws);
                    if (sent === false) { clearTimeout(timer); resolve(false); }
                });
            }
        } catch (_) {
            saved = false;
        } finally { this._pendingTransfer = null; }
        this._withFilesScope(scope, () => {
            if (!context.stillCurrent() || this._fileState().fileManagerEditing !== path) {
                this._markFilesNeedsRefresh(sessionId);
                return;
            }
            if (saved) {
                this._fileState()._fileRawContent = content;
                this._clearPreviewBytes();
                this._syncCurrentFilesInstance();
            }
            statusEl.textContent = this._fileT(saved ? 'files_saved' : 'files_save_failed');
            statusEl.style.color = saved ? 'var(--omt-accent)' : 'var(--omt-danger)';
        });
    }

    _validateContent(content, ext) {
        if (ext === 'json') {
            try { JSON.parse(content); return null; }
            catch (e) { return this._fileT('files_invalid_json', { message: e.message }); }
        }
        return null;
    }

    // --- File info popup ---
    showFileInfo(path) {
        const item = this._fileState()._currentFileItems && this._fileState()._currentFileItems[path];
        const name = this._fileBaseName(path);
        if (!item) {
            this._fileMessage(this._fileT('warning_title'), this._fileT('files_file_info_unavailable'), 'info');
            return;
        }
        const actsAsDir = this._fileItemActsAsDir(item);
        const sizeStr = actsAsDir ? '-' : this._formatSize(item.size) + ' (' + (item.size || 0).toLocaleString() + ' bytes)';
        const modTime = item.mod_time ? new Date(item.mod_time).toLocaleString() : '-';
        const mode = item.mode || '-';
        const typeLabel = this._fileSymlinkTypeLabel(item, name);

        const host = this._fileDialogHost();
        const existing = host ? host.querySelector('.file-info-overlay') : document.getElementById('fileInfoPopup');
        if (existing) existing.remove();
        const popup = document.createElement('div');
        if (!host) popup.id = 'fileInfoPopup';
        popup.className = 'file-info-overlay';
        popup.style.cssText = 'position:fixed;top:0;left:0;right:0;bottom:0;background:var(--omt-overlay);display:flex;align-items:center;justify-content:center;z-index:9999';
        popup.onclick = (e) => { if (e.target === popup) popup.remove(); };
        popup.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div class="file-info-dialog">' +
            '<div class="file-info-name">' + this.escHtml(name) + '</div>' +
            '<table class="file-info-table">' +
            '<tr><td class="file-info-label">' + this._fileTHtml('files_info_path') + '</td><td class="file-info-value">' + this.escHtml(path) + '</td></tr>' +
            '<tr><td class="file-info-label">' + this._fileTHtml('files_info_type') + '</td><td id="fileInfoType" data-file-info-type class="file-info-value">' + this.escHtml(typeLabel) + '</td></tr>' +
            (item.is_symlink ? '<tr><td class="file-info-label">' + this._fileTHtml('files_info_target') + '</td><td class="file-info-value file-info-mono">' + this.escHtml(item.symlink_target || '-') + '</td></tr>' : '') +
            '<tr><td class="file-info-label">' + this._fileTHtml('files_info_size') + '</td><td class="file-info-value">' + this.escHtml(sizeStr) + '</td></tr>' +
            '<tr><td class="file-info-label">' + this._fileTHtml('files_info_permissions') + '</td><td class="file-info-value file-info-mono">' + this.escHtml(mode) + '</td></tr>' +
            '<tr><td class="file-info-label">' + this._fileTHtml('files_info_modified') + '</td><td class="file-info-value">' + this.escHtml(modTime) + '</td></tr>' +
            '</table>' +
            '<div class="file-info-actions">' +
            '<button class="header-btn" data-act="file-info-close">' + this._fileTHtml('close') + '</button>' +
            '</div></div>');
        if (host) {
            popup.style.position = 'absolute';
            popup.querySelector('#fileInfoType').removeAttribute('id');
            popup._closeSessionPopup = () => popup.remove();
            this._placeSessionDialog(popup, host);
        } else document.body.appendChild(popup);

        if (!actsAsDir && !this._fileItemIsBrokenSymlink(item)) {
            this._fileSend({
                type: 'file_probe',
                session_id: this._fileSurfaceSessionId(),
                cwd: path
            }, (msg) => {
                const el = popup.querySelector('[data-file-info-type]');
                if (!popup.isConnected) return;
                if (!el) return;
                const probed = msg.data || this._fileT('files_info_unknown');
                if (item.is_symlink) {
                    el.textContent = this._fileT('files_info_symlink_file') + ' • ' + probed;
                    return;
                }
                el.textContent = probed;
            });
        }
    }

    // --- File operations ---
    async fileMkdir(panel) {
        const context = this._fileSurfaceContext();
        const dir = this._fileState().fileManagerPath;
        const navSeq = this._fileState()._filesPathNavSeq;
        const stillInDirectory = () => context.stillCurrent()
            && this._fileState()._filesPathNavSeq === navSeq
            && this._fileState().fileManagerPath === dir;
        const name = await this.showPrompt(this._fileT('files_new_folder'), this._fileT('files_folder_name'), {
            dialogHost: this._fileDialogHost(context.sessionId),
            centerWithin: panel,
        });
        if (!name || !name.trim()) return;
        if (!stillInDirectory()) return;
        const path = this._fileJoin(dir, name.trim());
        this._fileSend({
            type: 'file_mkdir',
            session_id: this._fileSurfaceSessionId(),
            cwd: path
        }, (msg) => {
            if (!stillInDirectory()) {
                this._markFilesNeedsRefresh(context.sessionId);
                return;
            }
            if (msg.error) {
                this._fileMessage(this._fileT('error_title'), this._errorCodeLine('FILES_OP_FAILED', this._fileT('files_create_folder_failed', { message: msg.error })), 'error');
            } else {
                this.fileListDir(dir);
            }
        });
    }

    async fileNewFile(panel) {
        const context = this._fileSurfaceContext();
        const dir = this._fileState().fileManagerPath;
        const navSeq = this._fileState()._filesPathNavSeq;
        const edit = { labelHtml: this.escHtml(this._fileT('files_edit_after_create')), checked: true };
        const name = await this.showPrompt(this._fileT('files_new_file'), this._fileT('files_file_name'), {
            checkbox: edit,
            dialogHost: this._fileDialogHost(context.sessionId),
            centerWithin: panel,
        });
        if (!name || !name.trim()) return;
        if (!context.stillCurrent() || this._fileState()._filesPathNavSeq !== navSeq) return;
        const path = this._fileJoin(dir, name.trim());
        this._fileSend({
            type: 'file_write',
            session_id: this._fileSurfaceSessionId(),
            cwd: path,
            data: ''
        }, (msg) => {
            if (!context.stillCurrent()) { this._markFilesNeedsRefresh(context.sessionId); return; }
            if (msg.error) {
                this._fileMessage(this._fileT('error_title'), this._errorCodeLine('FILES_OP_FAILED', this._fileT('files_create_file_failed', { message: msg.error })), 'error');
            } else if (this._fileState()._filesPathNavSeq !== navSeq) {
                this._markFilesNeedsRefresh(context.sessionId);
            } else if (edit.checked) {
                this.fileOpen(path, true);
            } else {
                this.fileListDir(dir);
            }
        });
    }

    async fileUpload(file) {
        return this.fileUploadFiles(file ? [file] : []);
    }

    async fileUploadFiles(files) {
        const selected = Array.from(files || []).filter(Boolean);
        if (selected.length === 0) return;
        const upSid = this._fileSurfaceSessionId();
        if (this._pendingTransfer) {
            this._fileMessage(this._fileT('busy_title'), this._fileT('files_transfer_busy'), 'error', upSid);
            const input = this._filesElement('fileUploadInput');
            if (input) input.value = '';
            return;
        }
        if (!this._fileSurfaceWs() || this._fileSurfaceWs().readyState !== WebSocket.OPEN) {
            this._fileMessage(this._fileT('error_title'), this._fileT('files_not_connected'), 'error', upSid);
            const input = this._filesElement('fileUploadInput');
            if (input) input.value = '';
            return;
        }
        // Same-session transfer mutex (codex round-2 #8): an active
        // download task or preview pull on THIS session means busy — the
        // download side already checks both directions.
        const scope = this._splitFilePanel(upSid);
        const uploadInput = this._filesElement('fileUploadInput');
        const upTask = this._downloadTasks && this._downloadTasks.get(upSid);
        if ((upTask && this._downloadTaskActive(upTask))
            || (this._filePullsBySession && this._filePullsBySession.has(upSid))) {
            this._fileMessage(this._fileT('busy_title'), this._fileT('files_transfer_busy'), 'error', upSid);
            const input = this._filesElement('fileUploadInput');
            if (input) input.value = '';
            return;
        }
        this._pendingTransfer = { kind: 'upload', sessionId: upSid };
        this._mobileUploads = true;
        try {
            // Pin the WHOLE batch to the session/ws/directory that started
            // it (codex round-1 P1): a user switching sessions mid-batch
            // must not retarget the remaining files onto the new session's
            // transport or directory listing.
            const batchSid = upSid;
            const batchWs = (this.terminals && this.terminals[batchSid] && this.terminals[batchSid].ws) || this._fileSurfaceWs();
            const batchDestDir = this._fileState().fileManagerPath;
            for (let i = 0; i < selected.length; i++) {
                const ok = await this._fileUploadOne(selected[i], {
                    refreshAfter: false,
                    batchIndex: i,
                    batchTotal: selected.length,
                    sessionId: batchSid,
                    ws: batchWs,
                    destDir: batchDestDir,
                });
                if (!ok) return;
            }
            // Refresh ONLY the batch's session (codex round-2): the user
            // may have switched away mid-batch — refreshing the CURRENT
            // listing would hit the wrong session, and the batch's session
            // would never see its new files until a manual refresh.
            this._withFilesScope(scope, () => {
                if (this._fileSurfaceSessionId() === batchSid && (!scope || this._filesDomAlive())) {
                    this.fileListDir(this._fileState().fileManagerPath);
                } else {
                    this._markFilesNeedsRefresh(batchSid);
                }
            });
        } finally {
            this._pendingTransfer = null;
            this._mobileUploads = false;
            this._mobileParkAfterTransfer?.();
            if (uploadInput) uploadInput.value = '';
        }
    }

    async _fileUploadOne(file, opts = {}) {
        if (!file) return;
        // No client-side size ceiling: the DEVICE enforces its own
        // client.conf limit (file_max_upload_size, default unlimited) and
        // answers chunk 0 with a typed error; omts may additionally deny or
        // shape the relayed transfer per user. A browser pre-check here
        // could never know either policy.
        const MIN_CHUNK = 64 * 1024;
        const INITIAL_CHUNK = 256 * 1024;
        const MAX_CHUNK = 512 * 1024;
        const FAST_ACK_MS = 250;
        const SLOW_ACK_MS = 2000;
        let chunkSize = INITIAL_CHUNK;
        const transferId = (crypto.randomUUID && crypto.randomUUID()) || ('xfer-' + Date.now() + '-' + Math.random().toString(36).slice(2, 10));
        // Paste-bridge callers pin their session/ws explicitly: reading
        // currentSessionId would retarget the upload when the user switches
        // sessions mid-transfer (the path then injects into the ORIGINAL
        // terminal while bytes land on another device).
        const sessionId = opts.sessionId || this._fileSurfaceSessionId();
        const uploadWs = opts.ws
            || (this.terminals && this.terminals[sessionId] && this.terminals[sessionId].ws)
            || this._fileSurfaceWs();
        // destDir override: the paste bridge uploads into its target dir,
        // independent of the Files-tab CWD.
        const path = opts.destDir || this._fileState().fileManagerPath;
        const name = file.name;
        const totalBytes = file.size;
        const batchPrefix = opts.batchTotal > 1 ? ` (${opts.batchIndex + 1}/${opts.batchTotal})` : '';

        let cancelledByUser = false;
        const uploadEntry = this.terminals?.[sessionId];
        const transportLost = () => opts.retryOnDisconnect && !cancelledByUser
            && (uploadWs?.readyState !== WebSocket.OPEN || uploadEntry?.ws !== uploadWs
                || this._pendingTransfer?.connectionLost
                || (uploadEntry?.deviceOffline && !this._p2pDataPlaneAlive?.(sessionId)));
        const onCancel = () => {
            cancelledByUser = true;
            this._uploadCancelled = true;
            this._sendTransferCancel(sessionId, transferId, 'user cancel', uploadWs);
        };
        const progress = typeof opts.createProgress === 'function'
            ? opts.createProgress({
                filename: name,
                sessionId,
                totalBytes,
                onCancel,
            })
            : this.showProgress(this._fileT('files_uploading', { suffix: batchPrefix }), {
                filename: name,
                sessionId,
                totalBytes,
                onCancel,
                dialogHost: opts.dialogHost,
            });
        this._uploadCancelled = false;

        progress.update(0, this._fileT('files_reading'));
        let bytes;
        try {
            bytes = new Uint8Array(await file.arrayBuffer());
        } catch (error) {
            progress.error(this._fileT('files_upload_failed', { message: error.message || String(error) }));
            return false;
        }
        let offset = 0;
        let chunkIdx = 0;
        do {
            if (this._uploadCancelled) {
                if (transportLost()) {
                    progress.close();
                    return 'connection_lost';
                }
                progress.error(this._fileT('cancelled'));
                return false;
            }
            const start = offset;
            const end = totalBytes === 0 ? 0 : Math.min(start + chunkSize, totalBytes);
            const slice = bytes.slice(start, end);
            const isFinal = totalBytes === 0 || end >= totalBytes;
            const isFirst = chunkIdx === 0;

            // Per-chunk ack with 30s watchdog.
            const sentAt = Date.now();
            const ack = await new Promise((resolve) => {
                const timer = setTimeout(() => {
                    delete this._uploadAckCallbacks[transferId];
                    resolve({ error: chunkIdx === 0
                        ? this._fileT('files_upload_outdated')
                        : this._fileT('files_upload_timeout', { chunk: chunkIdx + 1 }) });
                }, 30000);
                this._uploadAckCallbacks[transferId] = (resp) => {
                    // Error responses (e.g. WS disconnect via
                    // _abortPendingTransferOnDisconnect, or device-offline
                    // synthesized by omts) bypass the chunkIdx guard so the
                    // outer Promise resolves immediately instead of waiting
                    // for the 30s watchdog.
                    if (!resp.error && resp.chunkIdx !== chunkIdx) return;  // ignore stragglers
                    clearTimeout(timer);
                    delete this._uploadAckCallbacks[transferId];
                    resolve(resp);
                };
                const sent = this._sendUploadChunk(
                    sessionId,
                    transferId,
                    chunkIdx,
                    isFinal,
                    isFirst ? totalBytes : 0,
                    isFirst ? name : '',
                    isFirst ? path : '',
                    slice,
                    uploadWs,
                    isFirst && opts.writeInPlace === true,
                );
                if (sent === false) {
                    this._uploadAckCallbacks[transferId]?.({ error: this._fileT('files_not_connected') });
                }
            });

            if (ack.error) {
                this._sendTransferCancel(sessionId, transferId, ack.error, uploadWs);
                if (transportLost()) {
                    progress.close();
                    return 'connection_lost';
                }
                let message = this._fileT('files_upload_failed', { message: ack.error });
                // Older omtc versions return the filesystem error as text.
                // Only classify write-path errors so relay or account quotas
                // cannot be mistaken for storage quotas on the device.
                if (/^(?:cannot create partial file|write error|fsync error|rename error):/i.test(ack.error)) {
                    if (/\b(?:quota exceeded|EDQUOT|os error 122)\b/i.test(ack.error)) {
                        message = this._fileT('files_upload_disk_quota', { path });
                    } else if (/\b(?:no space left on device|not enough space on the disk|ENOSPC|os error 28)\b/i.test(ack.error)) {
                        message = this._fileT('files_upload_disk_full', { path });
                    }
                }
                progress.error(message);
                return false;
            }
            const ackMs = Date.now() - sentAt;
            offset = end;
            const uploadedBytes = totalBytes === 0 ? 0 : offset;
            const percent = totalBytes === 0 ? 100 : (uploadedBytes / totalBytes) * 100;
            progress.update(percent, this._fileT('files_uploaded_percent', { percent: percent.toFixed(2) }), { transferred: uploadedBytes, total: totalBytes });
            if (ackMs < FAST_ACK_MS && chunkSize < MAX_CHUNK) {
                chunkSize = Math.min(MAX_CHUNK, chunkSize * 2);
            } else if (ackMs > SLOW_ACK_MS && chunkSize > MIN_CHUNK) {
                chunkSize = Math.max(MIN_CHUNK, Math.floor(chunkSize / 2));
            }
            chunkIdx++;
        } while (offset < totalBytes);
        progress.done(this._fileT('progress_done'));
        if (opts.refreshAfter !== false) this.fileListDir(this._fileState().fileManagerPath);
        return true;
    }

    // Chunked file fetch over the file_download_* channel. Shared by the
    // download flow and media/pdf preview — a single-shot file_read response
    // is capped by the omts WS message limit (~4MB after base64), so anything
    // larger must come through the chunked path. Resolves {error} or
    // {bytes: Uint8Array, name, totalSize}; DOM/UX is owned by the caller
    // via opts.onProgress(percent, receivedBytes, totalSize) and
    // opts.onTransfer(transferId, ws) once the transfer id exists.
    async _fetchFileBytes(path, opts = {}) {
        // Session-scoped byte pull (chunked download channel). Ownership is
        // EXPLICIT: the caller captures its sessionId/ws so a background
        // download keeps receiving after the user switches sessions, and a
        // disconnect aborts only ITS session's pulls. Cancellation rides an
        // AbortSignal (opts.signal) — the old global _downloadCancelled flag
        // made two concurrent pulls fight over one bit.
        const sessionId = opts.sessionId || this._fileSurfaceSessionId();
        const entry = sessionId && this.terminals && this.terminals[sessionId];
        const downloadWs = opts.ws || (entry && entry.ws)
            || (sessionId === this._fileSurfaceSessionId() ? this._fileSurfaceWs() : null);
        if (!downloadWs || downloadWs.readyState !== WebSocket.OPEN) {
            return { error: this._fileT('files_not_connected') };
        }
        const signal = opts.signal || null;
        this._filePullsBySession = this._filePullsBySession || new Map();
        let pulls = this._filePullsBySession.get(sessionId);
        if (!pulls) {
            pulls = new Map();
            this._filePullsBySession.set(sessionId, pulls);
        }
        const transferId = (crypto.randomUUID && crypto.randomUUID()) || ('xfer-' + Date.now() + '-' + Math.random().toString(36).slice(2, 10));
        const STALL_MS = 30000;
        if (typeof opts.onTransfer === 'function') opts.onTransfer(transferId, downloadWs);

        // Phase 1 + 2 are wired up synchronously: we register BOTH the start
        // callback and the chunk callback before any await, so chunks can race
        // ahead of the awaited start_resp microtask without being dropped.
        // (The completion logic lives inside the chunk callback regardless;
        // `totalChunks` is captured from the start_resp via a shared closure.)
        let totalSize = 0;
        let totalChunks = 1;
        let name = this._fileBaseName(path);
        let startReceived = false;

        // Compute contiguous prefix from an optional previous partial attempt
        // so we can ask omtc to resume cleanly at a CHUNK_SIZE boundary.
        const streamSink = opts.streamSink || null;
        const resumeSrc = opts.resume && (
            (streamSink && opts.resume.streamed && opts.resume.saveHandle && Number(opts.resume.receivedBytes) > 0)
            || (Array.isArray(opts.resume.chunks) && opts.resume.chunks.length)
        ) ? opts.resume : null;
        let resumePrefixChunks = [];
        let resumePrefixBytes = 0;
        let resumePrefixCount = 0;
        let resumeSaveHandle = null;
        if (resumeSrc && Number(resumeSrc.totalSize) > 0) {
            if (streamSink && resumeSrc.streamed && resumeSrc.saveHandle) {
                const rb = Number(resumeSrc.receivedBytes || 0);
                const rc = Number(resumeSrc.receivedCount || 0);
                if (rb > 0 && rc > 0 && rb < Number(resumeSrc.totalSize)) {
                    resumePrefixBytes = rb;
                    resumePrefixCount = rc;
                    resumeSaveHandle = resumeSrc.saveHandle;
                }
            } else if (Array.isArray(resumeSrc.chunks)) {
                for (let i = 0; i < resumeSrc.chunks.length; i++) {
                    const c = resumeSrc.chunks[i];
                    if (!c || !(c instanceof Uint8Array)) break;
                    resumePrefixChunks.push(c);
                    resumePrefixBytes += c.length;
                }
                resumePrefixCount = resumePrefixChunks.length;
                if (resumePrefixBytes >= Number(resumeSrc.totalSize)) {
                    resumePrefixChunks = [];
                    resumePrefixBytes = 0;
                    resumePrefixCount = 0;
                }
            }
        }

        const chunks = [];
        let received = 0;
        let receivedBytes = 0;
        let stallTimer = null;
        const pendingChunks = [];

        // Streaming native-bridge writer state (active only when streamSink is provided).
        let saveHandle = null;
        let beginPromise = null;
        let nextFlushIdx = 0;
        let flushedBytes = 0;
        let flushedChunks = 0;
        let bufferedReadyBytes = 0;
        let activeWindowBytes = 0;
        let lastAckedBytes = 0;
        let allChunksReceived = false;
        let writeRunning = false;
        let writePromise = null;
        let flushTimer = null;
        const abortedHandles = new Set();
        const minFlushBytes = streamSink ? Number(streamSink.minBatchBytes || 512 * 1024) : 0;
        const maxFlushBytes = streamSink ? Number(streamSink.maxBatchBytes || 2 * 1024 * 1024) : 0;
        const abortStagedHandle = (h) => {
            if (!streamSink || !h || abortedHandles.has(h)) return;
            abortedHandles.add(h);
            try { Promise.resolve(streamSink.abort(h)).catch(() => {}); } catch (_) {}
        };

        const buildPartial = () => {
            if (!startReceived || !totalSize) return null;
            if (streamSink) {
                if (!saveHandle || abortedHandles.has(saveHandle) || flushedBytes <= 0 || flushedBytes >= totalSize) return null;
                return {
                    streamed: true,
                    saveHandle,
                    receivedCount: flushedChunks,
                    receivedBytes: flushedBytes,
                    totalSize,
                    totalChunks,
                    name,
                };
            }
            if (receivedBytes <= 0 || receivedBytes >= totalSize) return null;
            const prefix = [];
            let bytes = 0;
            for (let i = 0; i < totalChunks; i++) {
                if (!(chunks[i] instanceof Uint8Array)) break;
                prefix.push(chunks[i]);
                bytes += chunks[i].length;
            }
            if (!prefix.length || bytes <= 0 || bytes >= totalSize) return null;
            return { chunks: prefix, receivedCount: prefix.length, receivedBytes: bytes, totalSize, totalChunks, name };
        };

        const result = await new Promise((resolve) => {
            // Single exit point: watchdog, both callbacks, the signal
            // listener and the per-session pull registry all clean up HERE,
            // and resolve fires exactly once. `sendCancel` tells omtc to
            // abort so the transfer doesn't leak on the device.
            let settled = false;
            let sendCancel = false;
            const onAbort = () => { finish({ error: this._fileT('cancelled'), cancel: true }); };
            const finalize = (value) => {
                if (value && value.error && !value.cancel && !value.noResume) {
                    const partial = buildPartial();
                    if (partial) {
                        value = { ...value, partial };
                    } else if (streamSink && saveHandle) {
                        abortStagedHandle(saveHandle);
                    }
                } else if (value && value.error && streamSink) {
                    if (saveHandle) {
                        abortStagedHandle(saveHandle);
                    } else if (beginPromise) {
                        beginPromise.then((h) => { if (h) abortStagedHandle(h); }).catch(() => {});
                    }
                }
                resolve(value);
            };
            const finish = (value) => {
                if (settled) return;
                settled = true;
                if (stallTimer) clearTimeout(stallTimer);
                if (flushTimer) { clearTimeout(flushTimer); flushTimer = null; }
                delete this._downloadStartCallbacks[transferId];
                delete this._downloadChunkCallbacks[transferId];
                if (signal) signal.removeEventListener('abort', onAbort);
                pulls.delete(transferId);
                if (!pulls.size) this._filePullsBySession.delete(sessionId);
                if (sendCancel || (value && value.error)) {
                    this._sendTransferCancel(sessionId, transferId, 'cancelled', downloadWs);
                }
                // In streaming mode, if a single save_file_write IPC is currently
                // in flight during an unexpected disconnect, wait for it to settle
                // before snapping flushedBytes into `partial` (or aborting on cancel).
                if (streamSink && writePromise && value && value.error) {
                    writePromise.finally(() => finalize(value));
                } else {
                    finalize(value);
                }
            };
            pulls.set(transferId, { finish, ws: downloadWs, signal });
            if (signal) signal.addEventListener('abort', onAbort);
            const resetWatchdog = () => {
                if (stallTimer) clearTimeout(stallTimer);
                stallTimer = setTimeout(() => {
                    finish({ error: startReceived
                        ? this._fileT('files_download_stalled')
                        : this._fileT('files_download_start_timeout') });
                }, STALL_MS);
            };
            const drainStreamQueue = () => {
                if (!streamSink || writeRunning || settled) return;
                if (flushTimer) { clearTimeout(flushTimer); flushTimer = null; }
                writeRunning = true;
                writePromise = (async () => {
                    try {
                        if (!saveHandle && beginPromise) {
                            saveHandle = await beginPromise;
                            beginPromise = null;
                        }
                        if (settled || (signal && signal.aborted)) return;
                        while (!settled && !(signal && signal.aborted)) {
                            // Gather contiguous ready chunks up to maxFlushBytes.
                            const batch = [];
                            let batchBytes = 0;
                            let scanIdx = nextFlushIdx;
                            while (scanIdx < totalChunks && chunks[scanIdx] instanceof Uint8Array) {
                                const c = chunks[scanIdx];
                                if (batch.length > 0 && batchBytes + c.length > maxFlushBytes) break;
                                batch.push(c);
                                batchBytes += c.length;
                                scanIdx++;
                            }
                            if (!batch.length) break;
                            // Wait for more bytes only if below threshold and not yet done.
                            if (!allChunksReceived && batchBytes < minFlushBytes && scanIdx < totalChunks) {
                                break;
                            }
                            // Detach chunks from the JS array immediately so GC can reclaim them.
                            for (let i = nextFlushIdx; i < scanIdx; i++) chunks[i] = null;
                            nextFlushIdx = scanIdx;
                            bufferedReadyBytes = Math.max(0, bufferedReadyBytes - batchBytes);
                            if (batchBytes > 0) {
                                await streamSink.writeBatch(saveHandle, batch, batchBytes);
                            }
                            flushedBytes += batchBytes;
                            flushedChunks += batch.length;
                            if (typeof streamSink.onWritten === 'function') {
                                streamSink.onWritten(flushedBytes, totalSize, allChunksReceived);
                            }
                            // Advance omtc sliding window credit once enough bytes are on disk.
                            if (activeWindowBytes > 0 && typeof this._sendDownloadAck === 'function') {
                                const ackStep = Math.max(1024 * 1024, Math.floor(activeWindowBytes / 4));
                                if (flushedBytes - lastAckedBytes >= ackStep || (allChunksReceived && flushedBytes > lastAckedBytes)) {
                                    lastAckedBytes = flushedBytes;
                                    this._sendDownloadAck(sessionId, transferId, flushedBytes, downloadWs);
                                }
                            }
                            resetWatchdog();
                        }
                        if (!settled && !(signal && signal.aborted) && allChunksReceived && nextFlushIdx === totalChunks) {
                            if (flushedBytes !== totalSize) {
                                finish({ error: this._fileT('files_size_mismatch', { got: flushedBytes, expected: totalSize }), noResume: true });
                                return;
                            }
                            finish({ streamed: true, saveHandle, name, totalSize });
                        }
                    } catch (err) {
                        if (!settled) {
                            finish({ error: (err && err.message) ? err.message : String(err), noResume: true });
                        }
                    } finally {
                        writeRunning = false;
                        writePromise = null;
                        // Re-check if more chunks arrived while the last IPC was in flight.
                        if (!settled && !(signal && signal.aborted) && chunks[nextFlushIdx] instanceof Uint8Array) {
                            if (allChunksReceived || bufferedReadyBytes >= minFlushBytes) {
                                drainStreamQueue();
                            } else if (!flushTimer) {
                                flushTimer = setTimeout(() => { flushTimer = null; drainStreamQueue(); }, 120);
                            }
                        } else if (!settled && !(signal && signal.aborted) && allChunksReceived && nextFlushIdx === totalChunks) {
                            drainStreamQueue();
                        }
                    }
                })();
            };
            const scheduleStreamFlush = () => {
                if (!streamSink || settled) return;
                if (allChunksReceived || bufferedReadyBytes >= minFlushBytes) {
                    drainStreamQueue();
                } else if (!writeRunning && !flushTimer) {
                    flushTimer = setTimeout(() => { flushTimer = null; drainStreamQueue(); }, 120);
                }
            };
            const processChunk = (chunk) => {
                if (signal && signal.aborted) {
                    finish({ error: this._fileT('cancelled'), cancel: true });
                    return;
                }
                if (chunk.chunkIdx >= totalChunks || chunks[chunk.chunkIdx] !== undefined) return;
                const chunkBytes = chunk.data instanceof Uint8Array ? chunk.data : new Uint8Array(chunk.data);
                chunks[chunk.chunkIdx] = chunkBytes;
                received++;
                receivedBytes += chunkBytes.length;
                if (streamSink) bufferedReadyBytes += chunkBytes.length;
                const percent = (received / totalChunks) * 100;
                if (typeof opts.onProgress === 'function') opts.onProgress(percent, receivedBytes, totalSize);
                if (chunk.isFinal && received === totalChunks) {
                    // Integrity check happens HERE (before resolving ok), not after the
                    // promise — `resolve({ok: true})` returns to the caller before any
                    // post-await code runs, so a check after `await` would be dead code.
                    if (receivedBytes !== totalSize) {
                        finish({ error: this._fileT('files_size_mismatch', { got: receivedBytes, expected: totalSize }), noResume: true });
                        return;
                    }
                    if (streamSink) {
                        allChunksReceived = true;
                        if (typeof streamSink.onAllReceived === 'function') {
                            streamSink.onAllReceived(flushedBytes, totalSize);
                        }
                        scheduleStreamFlush();
                        return;
                    }
                    const bytes = new Uint8Array(receivedBytes);
                    let off = 0;
                    for (let i = 0; i < totalChunks; i++) {
                        bytes.set(chunks[i], off);
                        off += chunks[i].length;
                    }
                    finish({ bytes, name, totalSize });
                    return;
                }
                if (streamSink) scheduleStreamFlush();
                resetWatchdog();
            };
            this._downloadStartCallbacks[transferId] = (resp) => {
                if (resp && resp.error) {
                    if (resumeSaveHandle) abortStagedHandle(resumeSaveHandle);
                    finish({ error: resp.error });
                    return;
                }
                startReceived = true;
                totalSize = Number(resp.totalSize || 0);
                totalChunks = resp.totalChunks || 1;
                name = resp.name || name;
                activeWindowBytes = Number(resp.windowBytes || 0);
                const honoredOffset = Number(resp.resumeOffset || 0);
                const canResume = resumePrefixBytes > 0
                    && honoredOffset === resumePrefixBytes
                    && totalSize === Number(resumeSrc.totalSize)
                    && totalChunks === Number(resumeSrc.totalChunks);
                if (canResume) {
                    if (streamSink && resumeSaveHandle) {
                        saveHandle = resumeSaveHandle;
                        nextFlushIdx = resumePrefixCount;
                        flushedBytes = honoredOffset;
                        flushedChunks = resumePrefixCount;
                        lastAckedBytes = honoredOffset;
                        for (let i = 0; i < resumePrefixCount; i++) chunks[i] = null;
                    } else {
                        for (let i = 0; i < resumePrefixChunks.length; i++) {
                            chunks[i] = resumePrefixChunks[i];
                        }
                    }
                    received = resumePrefixCount;
                    receivedBytes = resumePrefixBytes;
                    if (typeof opts.onResumeConfirmed === 'function') opts.onResumeConfirmed(honoredOffset, totalSize);
                    const percent = totalChunks ? (received / totalChunks) * 100 : 0;
                    if (typeof opts.onProgress === 'function') opts.onProgress(percent, receivedBytes, totalSize);
                } else {
                    if (resumeSaveHandle) abortStagedHandle(resumeSaveHandle);
                    if (streamSink) {
                        beginPromise = Promise.resolve(streamSink.begin(name));
                    }
                    if (resumePrefixBytes > 0 && typeof opts.onResumeConfirmed === 'function') {
                        opts.onResumeConfirmed(0, totalSize);
                    }
                }
                resetWatchdog();
                // Drain any chunks that arrived before start_resp.
                while (pendingChunks.length) processChunk(pendingChunks.shift());
            };
            this._downloadChunkCallbacks[transferId] = (chunk) => {
                if (!startReceived) {
                    pendingChunks.push(chunk);
                    return;
                }
                processChunk(chunk);
            };
            resetWatchdog();
            const startOpts = {};
            if (resumePrefixBytes > 0) {
                startOpts.offset = resumePrefixBytes;
                startOpts.expectedSize = Number(resumeSrc.totalSize);
            }
            if (streamSink && Number(streamSink.windowBytes) > 0) {
                startOpts.windowBytes = Number(streamSink.windowBytes);
            }
            this._sendDownloadStart(
                sessionId,
                transferId,
                path,
                downloadWs,
                Object.keys(startOpts).length ? startOpts : undefined,
            );
        });

        return result;
    }

    // --- Per-session download tasks (user feedback 2026-10-19) ---
    //
    // The Downloading modal used to BLOCK the whole app: one global
    // single-flight lock, one modal, no way to keep working. Downloads are
    // now TASKS (one ACTIVE task per session, sessions independent); the
    // modal is just one VIEW of the task and can collapse to a progress
    // indicator on the session row. Collapse/X/ESC keep the task running —
    // only the explicit "cancel download" action stops it.

    _downloadTaskActive(task) {
        return !!task && !task.terminalState;
    }

    _downloadTaskPresentation(task) {
        // Shared shape for the row indicator and the aria labels: the row
        // renders FROM this on full list rebuilds, and the fast tick path
        // writes the same strings without rebuilding.
        if (!task) return null;
        if (task.state === 'connecting') {
            return { value: this._fileT('files_download_row_connecting'), label: this._fileT('files_download_row_connecting'), percent: 0, tone: 'active' };
        }
        if (task.state === 'pulling') {
            const pct = task.totalBytes ? Math.floor((task.receivedBytes / task.totalBytes) * 100) : 0;
            return { value: pct + '%', label: this._fileT('files_download_row', { percent: String(pct) }), percent: pct, tone: 'active' };
        }
        if (task.state === 'saving') {
            if (task.savePhase === 'committing') {
                return { value: this._fileT('files_save_committing'), label: this._fileT('files_save_committing'), percent: 100, tone: 'active' };
            }
            const pct = task.saveTotal ? Math.floor((task.savedBytes / task.saveTotal) * 100) : 0;
            return { value: pct + '%', label: this._fileT('files_download_row_saving', { percent: String(pct) }), percent: pct, tone: 'active' };
        }
        if (task.terminalState === 'done') {
            return { value: this._fileT('files_download_row_done'), label: this._fileT('files_download_row_done'), percent: 100, tone: 'done' };
        }
        if (task.terminalState === 'cancelled') {
            return { value: this._fileT('cancelled'), label: this._fileT('cancelled'), percent: 0, tone: 'muted' };
        }
        return { value: this._fileT('files_download_row_error'), label: this._fileT('files_download_row_error'), percent: 0, tone: 'error' };
    }

    // Full-render shape for _renderSessionItem: null = no indicator.
    _sessionDownloadIndicatorHtml(sessionId) {
        const task = this._downloadTasks && this._downloadTasks.get(sessionId);
        const p = this._downloadTaskPresentation(task);
        if (!p) return '';
        return `<button type="button" class="session-download tone-${p.tone}" data-act="session-download-open" data-arg-id="${this.escAttr(sessionId)}"`
            + ` aria-label="${this.escAttr(this._fileT('files_download_view_progress', { name: task.name, status: p.label }))}">`
            + `<span class="session-download-value" data-download-value>${this.escHtml(p.value)}</span>`
            + (p.tone === 'active'
                ? `<span class="session-download-track" aria-hidden="true"><span class="session-download-fill" data-download-fill style="width:${Math.max(0, Math.min(100, p.percent))}%"></span></span>`
                : '')
            + '</button>';
    }

    _paintSessionDownloadRow(sessionId, immediate = false) {
        // Fast path between full list rebuilds: write the value/fill of the
        // row's indicator directly (no innerHTML rebuild). Throttled to one
        // DOM write per task per 200ms with a trailing flush so the last
        // tick always lands; phase flips and terminal states pass
        // immediate=true.
        const task = this._downloadTasks && this._downloadTasks.get(sessionId);
        if (!task) return;
        const now = Date.now();
        if (!immediate && task.paintTimer) return;
        if (!immediate && now - (task.lastPaintAt || 0) < 200) {
            task.paintTimer = setTimeout(() => {
                task.paintTimer = null;
                this._paintSessionDownloadRow(sessionId, true);
            }, 200 - (now - (task.lastPaintAt || 0)));
            return;
        }
        task.lastPaintAt = now;
        this._paintFileWindowDownloadBar(sessionId);
        const row = document.querySelector(`.session-item[data-session-id="${(window.CSS && window.CSS.escape) ? window.CSS.escape(sessionId) : sessionId}"]`);
        if (!row) return; // filtered out / hidden sidebar — next rebuild renders it
        const btn = row.querySelector('.session-download');
        const p = this._downloadTaskPresentation(task);
        if (!p) { if (btn) btn.remove(); return; }
        if (!btn) {
            // The row predates the task (a download starting on an already
            // rendered list never rebuilds it): INSERT the indicator now —
            // without it a collapsed task has no re-open/cancel affordance
            // until some unrelated event rebuilds the list (codex round-1
            // P1). Inserted before the pending/activity badges, matching
            // _renderSessionItem's order.
            const holder = document.createElement('div');
            holder.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(this._sessionDownloadIndicatorHtml(sessionId));
            const created = holder.firstElementChild;
            if (created) {
                const anchor = row.querySelector('.session-activity-indicator, .session-pending-indicator, .drag-handle');
                row.insertBefore(created, anchor || null);
            }
            return;
        }
        const valueEl = btn.querySelector('[data-download-value]');
        if (valueEl && valueEl.textContent !== p.value) valueEl.textContent = p.value;
        const fill = btn.querySelector('[data-download-fill]');
        if (fill) fill.style.width = Math.max(0, Math.min(100, p.percent)) + '%';
        btn.className = 'session-download tone-' + p.tone;
        const hasTrack = !!btn.querySelector('.session-download-track');
        if (p.tone === 'active' && !hasTrack) {
            const track = document.createElement('span');
            track.className = 'session-download-track';
            track.setAttribute('aria-hidden', 'true');
            track.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<span class="session-download-fill" data-download-fill style="width:${Math.max(0, Math.min(100, p.percent))}%"></span>`);
            btn.appendChild(track);
        }
        btn.setAttribute('aria-label', this._fileT('files_download_view_progress', { name: task.name, status: p.label }));
    }

    _recordDownloadSpeedSample(task, receivedBytes, now = Date.now()) {
        if (!task) return;
        if (!task.attemptStartedAt) {
            task.attemptStartedAt = now;
            task.attemptStartBytes = receivedBytes;
            task.speedSamples = [{ t: now, b: receivedBytes }];
            task.instantBps = 0;
            task.avgBps = 0;
            task.displayInstantBps = 0;
            task.displayAvgBps = 0;
            task.speedDisplayAt = 0;
            return;
        }
        const samples = task.speedSamples || (task.speedSamples = []);
        const last = samples[samples.length - 1];
        if (!last || now - last.t >= 120 || receivedBytes !== last.b) {
            samples.push({ t: now, b: receivedBytes });
        }
        const windowMs = 2500;
        while (samples.length > 2 && now - samples[0].t > windowMs) {
            samples.shift();
        }
        const elapsedSec = Math.max(0.05, (now - task.attemptStartedAt) / 1000);
        const totalDelta = Math.max(0, receivedBytes - (task.attemptStartBytes || 0));
        task.avgBps = totalDelta / elapsedSec;
        const oldest = samples[0];
        const winSec = oldest ? (now - oldest.t) / 1000 : 0;
        const rawInstant = winSec >= 0.15
            ? Math.max(0, receivedBytes - oldest.b) / winSec
            : task.avgBps;
        // Mild EMA smoothing keeps real-time throughput steady without hiding
        // genuine speed ramps.
        task.instantBps = task.instantBps > 0
            ? (0.35 * rawInstant + 0.65 * task.instantBps)
            : rawInstant;
        // Refresh the user-visible speed readout at most once every 800ms
        // (after the first non-zero sample) so fast links stay readable.
        const SPEED_DISPLAY_INTERVAL_MS = 800;
        if ((task.avgBps > 0 || task.instantBps > 0)
            && (!task.speedDisplayAt || now - task.speedDisplayAt >= SPEED_DISPLAY_INTERVAL_MS)) {
            task.displayInstantBps = task.instantBps;
            task.displayAvgBps = task.avgBps;
            task.speedDisplayAt = now;
        }
    }

    _downloadSpeedText(task) {
        if (!task || task.state !== 'pulling') return '';
        const fmt = (bps) => (typeof this._formatSpeed === 'function'
            ? this._formatSpeed(bps)
            : ((bps / (1024 * 1024)).toFixed(2) + ' MB/s'));
        const instant = task.speedDisplayAt ? (task.displayInstantBps || 0) : (task.instantBps || 0);
        const avg = task.speedDisplayAt ? (task.displayAvgBps || 0) : (task.avgBps || 0);
        if (!(avg > 0 || instant > 0)) return '';
        return this._fileT('files_download_speed', {
            instant: fmt(instant),
            avg: fmt(avg),
        });
    }

    _fileWindowDownloadBars(sessionId) {
        const bars = [];
        const addRoot = (root) => {
            if (!root || !root.querySelector) return;
            const bar = root.querySelector('#fileDownloadBar');
            if (bar && !bars.includes(bar)) bars.push(bar);
        };
        const inst = this._getFilesInstance && this._getFilesInstance(sessionId);
        if (inst && inst.root) addRoot(inst.root);
        const splitPanel = this._splitFilePanel && this._splitFilePanel(sessionId);
        if (splitPanel && splitPanel.files && splitPanel.files.root) addRoot(splitPanel.files.root);
        if (this._activeFilesSessionId === sessionId) {
            const host = this._filesActiveHost && this._filesActiveHost();
            if (host) addRoot(host);
        }
        return bars;
    }

    _paintFileWindowDownloadBar(sessionId) {
        if (!sessionId) return;
        const bars = this._fileWindowDownloadBars(sessionId);
        if (!bars.length) return;
        const task = this._downloadTasks && this._downloadTasks.get(sessionId);
        const show = !!task && (this._downloadTaskActive(task) || task.terminalState === 'error');
        for (const bar of bars) {
            if (!show) {
                bar.hidden = true;
                bar.replaceChildren();
                bar._dlBarTask = null;
                bar._dlBarMode = null;
                bar._dlRefs = null;
                continue;
            }
            const p = this._downloadTaskPresentation(task) || { value: '', percent: 0, tone: 'active' };
            const isError = task.terminalState === 'error';
            const canResume = isError && !!task.partial;
            const speedText = this._downloadSpeedText(task);
            const fmtBytes = (n) => (typeof this._formatBytes === 'function' ? this._formatBytes(n) : String(n) + ' B');
            const detail = isError
                ? (canResume
                    ? this._fileT('files_download_resumable_status', {
                        received: fmtBytes(task.partial.receivedBytes),
                        total: fmtBytes(task.partial.totalSize),
                    })
                    : (task.error || this._fileT('files_download_row_error')))
                : (speedText ? `${p.value} · ${speedText}` : p.value);
            const mode = isError
                ? (canResume ? 'err-resume' : 'err')
                : (task.savePhase === 'committing' ? 'committing' : 'active');
            const pctWidth = Math.max(0, Math.min(100, p.percent)) + '%';
            bar.hidden = false;
            bar.className = 'files-download-bar tone-' + p.tone;

            // Fast in-place patch: keep buttons & DOM nodes alive across ticks
            // so rapid progress updates never flicker or swallow user clicks.
            if (bar._dlBarTask === task && bar._dlBarMode === mode && bar._dlRefs && bar._dlRefs.meta.isConnected) {
                if (bar._dlRefs.meta.textContent !== detail) bar._dlRefs.meta.textContent = detail;
                if (bar._dlRefs.fill && bar._dlRefs.fill.style.width !== pctWidth) {
                    bar._dlRefs.fill.style.width = pctWidth;
                }
                continue;
            }

            bar.replaceChildren();
            const main = document.createElement('div');
            main.className = 'files-download-bar-main';
            const title = document.createElement('div');
            title.className = 'files-download-bar-name';
            title.textContent = task.name;
            title.title = task.path || task.name;
            const meta = document.createElement('div');
            meta.className = 'files-download-bar-meta';
            meta.textContent = detail;
            main.append(title, meta);
            let fill = null;
            if (!isError) {
                const track = document.createElement('div');
                track.className = 'files-download-bar-track';
                fill = document.createElement('div');
                fill.className = 'files-download-bar-fill';
                fill.style.width = pctWidth;
                track.appendChild(fill);
                main.appendChild(track);
            }
            const actions = document.createElement('div');
            actions.className = 'files-download-bar-actions';
            const addBtn = (label, cls, attr, onClick) => {
                const btn = document.createElement('button');
                btn.type = 'button';
                btn.className = 'header-btn files-download-bar-btn' + (cls ? ' ' + cls : '');
                if (attr) btn.setAttribute(attr, '1');
                btn.textContent = label;
                btn.onclick = onClick;
                actions.appendChild(btn);
            };
            if (isError) {
                if (canResume) {
                    addBtn(this._fileT('files_download_resume'), 'primary', 'data-file-dl-resume', () => this._resumeDownloadTask(task, false));
                }
                addBtn(this._fileT(canResume ? 'files_download_restart' : 'files_download_retry'), '', 'data-file-dl-restart', () => this._resumeDownloadTask(task, true));
                addBtn(this._fileT('files_download_dismiss'), '', 'data-file-dl-dismiss', () => this._dismissDownloadTask(task));
            } else {
                addBtn(this._fileT('files_download_show_progress'), 'primary', 'data-file-dl-restore', () => this._showDownloadTaskModal(task));
                if (task.savePhase !== 'committing') {
                    addBtn(this._fileT('cancel'), '', 'data-file-dl-cancel', () => this._cancelDownloadTask(task));
                }
            }
            bar.append(main, actions);
            bar._dlBarTask = task;
            bar._dlBarMode = mode;
            bar._dlRefs = { title, meta, fill };
        }
    }

    _discardDownloadPartial(task) {
        if (!task || !task.partial) return;
        const partial = task.partial;
        task.partial = null;
        if (partial.streamed && partial.saveHandle) {
            const invoke = this._fileSaveBridgeInvoke?.();
            if (invoke) {
                try { Promise.resolve(invoke('save_file_abort', { handle: partial.saveHandle })).catch(() => {}); } catch (_) {}
            }
        }
    }

    _dismissDownloadTask(task) {
        if (!task || this._downloadTaskActive(task)) return;
        if (task.clearTimer) { clearTimeout(task.clearTimer); task.clearTimer = null; }
        this._discardDownloadPartial(task);
        if (task.modal) { task.modal.close(); task.modal = null; }
        if (this._downloadTasks && this._downloadTasks.get(task.sessionId) === task) {
            this._downloadTasks.delete(task.sessionId);
        }
        const row = document.querySelector(`.session-item[data-session-id="${(window.CSS && window.CSS.escape) ? window.CSS.escape(task.sessionId) : task.sessionId}"]`);
        const btn = row && row.querySelector('.session-download');
        if (btn) btn.remove();
        this._paintFileWindowDownloadBar(task.sessionId);
    }

    _resumeDownloadTask(task, forceRestart = false) {
        if (!task || this._downloadTaskActive(task)) return;
        const sessionId = task.sessionId;
        const entry = sessionId && this.terminals && this.terminals[sessionId];
        const ws = (entry && entry.ws) || (sessionId === this._fileSurfaceSessionId() ? this._fileSurfaceWs() : null);
        if (!ws || ws.readyState !== WebSocket.OPEN) {
            this._fileMessage(this._fileT('error_title'), this._fileT('files_not_connected'), 'error', sessionId);
            return;
        }
        if (this._filePullsBySession && this._filePullsBySession.has(sessionId)) {
            this._fileMessage(this._fileT('busy_title'), this._fileT('files_transfer_busy'), 'error', sessionId);
            return;
        }
        if (this._pendingTransfer && this._pendingTransfer.sessionId === sessionId) {
            this._fileMessage(this._fileT('busy_title'), this._fileT('files_transfer_busy'), 'error', sessionId);
            return;
        }
        if (task.clearTimer) { clearTimeout(task.clearTimer); task.clearTimer = null; }
        if (task.modal) { task.modal.close(); task.modal = null; }
        const resumeState = !forceRestart && task.partial ? task.partial : null;
        if (forceRestart && task.partial) {
            this._discardDownloadPartial(task);
        } else {
            // Ownership of any staged handle transfers into nextTask.resumeFrom.
            task.partial = null;
        }
        const bridgeInvoke = this._fileSaveBridgeInvoke();
        const nextTask = {
            sessionId,
            path: task.path,
            name: task.name,
            ws,
            state: 'connecting',
            terminalState: null,
            collapsed: false,
            modal: null,
            controller: new AbortController(),
            cancelRequested: false,
            transferId: null,
            receivedBytes: resumeState ? resumeState.receivedBytes : 0,
            totalBytes: resumeState ? resumeState.totalSize : null,
            savedBytes: 0,
            saveTotal: null,
            savePhase: null,
            error: null,
            saved: null,
            doneText: null,
            partial: null,
            resumeFrom: resumeState,
            attemptStartedAt: 0,
            attemptStartBytes: resumeState ? resumeState.receivedBytes : 0,
            speedSamples: [],
            instantBps: 0,
            avgBps: 0,
            displayInstantBps: 0,
            displayAvgBps: 0,
            speedDisplayAt: 0,
            paintTimer: null,
            modalPaintTimer: null,
            clearTimer: null,
            lastPaintAt: 0,
            lastModalPaintAt: 0,
        };
        this._downloadTasks.set(sessionId, nextTask);
        this._runDownloadTask(nextTask, bridgeInvoke);
    }

    _showDownloadTaskModal(task) {
        // A finished NATIVE save re-opens as its result modal (open/reveal
        // actions) — the generic progress view has no way to show them.
        if (task.terminalState === 'done' && task.saved) {
            this._showFileSavedModal(task.saved.handle, task.saved.path, task.name, task.saved.size || 0, task.sessionId);
            return;
        }
        // At most one download detail is expanded: expanding B collapses A.
        if (!this._splitView && this._downloadModalSessionId && this._downloadModalSessionId !== task.sessionId) {
            const other = this._downloadTasks.get(this._downloadModalSessionId);
            if (other && other.modal) this._collapseDownloadTask(other);
        }
        if (task.modal) return;
        if (!this._splitView) this._downloadModalSessionId = task.sessionId;
        task.collapsed = false;
        task.modal = this.showProgress(this._fileT('files_downloading'), {
            filename: task.name,
            sessionId: task.sessionId,
            totalBytes: 0,
            stickyDone: true,
            // The modal is a VIEW of the task: Collapse (button/X/overlay/
            // ESC while running) drops the view and keeps the task; every
            // removal path notifies onClose so task.modal never goes stale
            // (a stale reference blocked re-expansion from the row badge).
            onCollapse: () => this._collapseDownloadTask(task),
            onClose: () => {
                if (task.modalPaintTimer) { clearTimeout(task.modalPaintTimer); task.modalPaintTimer = null; }
                task.modal = null;
                if (this._downloadModalSessionId === task.sessionId) this._downloadModalSessionId = null;
            },
            onCancel: () => this._cancelDownloadTask(task),
        });
        if (task.savePhase === 'committing' && task.modal.disableCancel) task.modal.disableCancel();
        this._updateDownloadModal(task, true);
        this._paintSessionDownloadRow(task.sessionId, true);
        this._paintFileWindowDownloadBar(task.sessionId);
    }

    _collapseDownloadTask(task) {
        // Collapse/X/ESC: drop the VIEW, keep the task. Collapsed state is
        // exactly the row indicator.
        if (!task.modal) return;
        task.modal.close();
        task.modal = null;
        task.collapsed = true;
        if (this._downloadModalSessionId === task.sessionId) this._downloadModalSessionId = null;
        this._paintSessionDownloadRow(task.sessionId, true);
        this._paintFileWindowDownloadBar(task.sessionId);
    }

    _cancelDownloadTask(task) {
        // The ONLY way a running task stops (collapse keeps it going).
        // The AbortSignal fires _fetchFileBytes' finish() immediately, even
        // mid-connect; the native save phase checks it between IPC calls —
        // EXCEPT past the commit boundary: a commit that already left the
        // frontend cannot be revoked, and a success must not be reported as
        // cancelled afterwards (codex round-1 P1).
        if (task.savePhase === 'committing') return;
        task.cancelRequested = true;
        task.controller.abort();
        this._paintSessionDownloadRow(task.sessionId, true);
    }

    _updateDownloadModal(task, force = false) {
        if (!task.modal) return;
        const p = this._downloadTaskPresentation(task);
        if (!p) return;
        const isTerminal = !!task.terminalState;
        if (!force && !isTerminal) {
            const now = Date.now();
            const MODAL_PAINT_INTERVAL_MS = 150;
            if (task.modalPaintTimer) return;
            const elapsed = now - (task.lastModalPaintAt || 0);
            if (elapsed < MODAL_PAINT_INTERVAL_MS) {
                task.modalPaintTimer = setTimeout(() => {
                    task.modalPaintTimer = null;
                    this._updateDownloadModal(task, true);
                }, MODAL_PAINT_INTERVAL_MS - elapsed);
                return;
            }
        } else if (task.modalPaintTimer) {
            clearTimeout(task.modalPaintTimer);
            task.modalPaintTimer = null;
        }
        task.lastModalPaintAt = Date.now();
        if (task.terminalState === 'error') {
            const canResume = !!task.partial;
            const actions = [];
            if (canResume) {
                actions.push({
                    label: this._fileT('files_download_resume'),
                    kind: 'primary',
                    attr: 'data-progress-resume',
                    onClick: () => this._resumeDownloadTask(task, false),
                });
            }
            actions.push({
                label: this._fileT(canResume ? 'files_download_restart' : 'files_download_retry'),
                kind: canResume ? '' : 'primary',
                attr: 'data-progress-restart',
                onClick: () => this._resumeDownloadTask(task, true),
            });
            actions.push({
                label: this._fileT('close'),
                attr: 'data-progress-ok',
            });
            task.modal.error(this._fileT('files_download_failed', { message: task.error || '' }), { actions });
            return;
        }
        if (task.terminalState === 'cancelled') {
            task.modal.error(this._fileT('cancelled'));
            return;
        }
        if (task.terminalState === 'done') {
            // A native (bridge) save gets exactly ONE completion surface:
            // the saved-file modal the caller opens right after this — no
            // sticky done view on top of it (oh-my-term#30 review).
            if (task.saved) return;
            task.modal.done(task.doneText || this._fileT('files_download_done'), { sticky: true });
            return;
        }
        let status;
        let bytes;
        if (task.state === 'pulling') {
            status = this._fileT('files_downloaded_percent', {
                percent: task.totalBytes ? ((task.receivedBytes / task.totalBytes) * 100).toFixed(2) : '0.00',
            });
            bytes = { transferred: task.receivedBytes, total: task.totalBytes || 0 };
        } else if (task.state === 'saving') {
            status = task.savePhase === 'committing'
                ? this._fileT('files_save_committing')
                : this._fileT('files_saving_percent', {
                    percent: task.saveTotal ? Math.floor((task.savedBytes / task.saveTotal) * 100) : 0,
                });
            bytes = { transferred: task.savedBytes, total: task.saveTotal || 0 };
        } else {
            status = this._fileT('files_connecting');
        }
        const speedText = task.state === 'pulling' ? this._downloadSpeedText(task) : '';
        task.modal.update(p.percent, status, bytes, speedText ? { speedText } : undefined);
    }

    _finishDownloadTask(task, terminalState, details = {}) {
        // Terminal transition + row-badge lifetime. The slot frees HERE: a
        // new download in the same session may start immediately and
        // replaces the old badge.
        if (task.terminalState) return;
        task.terminalState = terminalState;
        task.state = 'done_' + terminalState;
        this._mobileParkAfterTransfer?.();
        task.error = details.error || null;
        task.doneText = details.doneText || null;
        task.partial = terminalState === 'error' ? (details.partial || null) : null;
        task.resumeFrom = null;
        if (details.saved) task.saved = details.saved;
        if (task.modal) {
            this._updateDownloadModal(task, true);
            // Keep the expanded result view until the user closes it; the
            // modal no longer owns the "one expanded" slot once terminal.
            if (this._downloadModalSessionId === task.sessionId) this._downloadModalSessionId = null;
        }
        const lifetime = terminalState === 'done' ? 4000 : terminalState === 'error' ? 8000 : 2000;
        if (task.clearTimer) clearTimeout(task.clearTimer);
        if (!task.partial) {
            task.clearTimer = setTimeout(() => {
                // Guard: a NEWER task for this session must not be reaped by an
                // older task's timer.
                if (this._downloadTasks.get(task.sessionId) === task) {
                    this._downloadTasks.delete(task.sessionId);
                    this._paintSessionDownloadRow(task.sessionId, true);
                    this._paintFileWindowDownloadBar(task.sessionId);
                    const row = document.querySelector(`.session-item[data-session-id="${(window.CSS && window.CSS.escape) ? window.CSS.escape(task.sessionId) : task.sessionId}"]`);
                    const btn = row && row.querySelector('.session-download');
                    if (btn) btn.remove();
                }
            }, lifetime);
        }
        this._paintSessionDownloadRow(task.sessionId, true);
        this._paintFileWindowDownloadBar(task.sessionId);
        // Collapsed completion: non-blocking toast so a background finish is
        // still visible even when the row is filtered out.
        if (!task.modal && (terminalState === 'done' || terminalState === 'error')) {
            const session = (this.sessions || []).find((s) => s.id === task.sessionId);
            const label = (session && this._sessionDisplayName && this._sessionDisplayName(session)) || task.name;
            this.showToast?.(this._fileT('files_download_background_result', {
                session: label,
                status: terminalState === 'done' ? this._fileT('files_download_row_done') : this._fileT('files_download_row_error'),
            }));
        }
    }

    async fileDownload(path, opts = {}) {
        const sessionId = this._fileSurfaceSessionId();
        const entry = sessionId && this.terminals && this.terminals[sessionId];
        const ws = (entry && entry.ws) || this._fileSurfaceWs();
        if (!ws || ws.readyState !== WebSocket.OPEN) {
            this._fileMessage(this._fileT('error_title'), this._fileT('files_not_connected'), 'error', sessionId);
            return;
        }
        // One ACTIVE download per session; other sessions are unaffected.
        // (The task map keeps TERMINAL tasks around for a few seconds as
        // row badges — those don't hold the slot.)
        // Lazy init (_filePullsBySession parity): the app constructor owns
        // this map on real hosts; bare single-method test rigs reach
        // fileDownload without it.
        this._downloadTasks = this._downloadTasks || new Map();
        const existing = this._downloadTasks.get(sessionId);
        if (existing && this._downloadTaskActive(existing)) {
            if (existing.collapsed) {
                this._showDownloadTaskModal(existing);
                return;
            }
            this._fileMessage(this._fileT('busy_title'), this._fileT('files_transfer_busy'), 'error', sessionId);
            return;
        }
        if (existing && existing.terminalState === 'error' && existing.partial && existing.path === path) {
            this._resumeDownloadTask(existing, false);
            return;
        }
        if (!opts || opts.forceRedownload !== true) {
            const prior = this._findDownloadedFile(sessionId, path);
            if (prior) {
                const probeInvoke = this._fileSaveBridgeInvoke();
                let canOpen = Boolean(probeInvoke && prior.liveHandle);
                let canReveal = Boolean(probeInvoke && prior.liveHandle);
                let resolvedPath = prior.savedPath;
                let stillExists = true;
                if (probeInvoke && prior.handle && this._shellInfo?.files_save_exists === true) {
                    const st = await probeInvoke('save_file_exists', { handle: prior.handle }).catch(() => null);
                    if (st && st.exists === false) {
                        this._forgetDownloadedFile(sessionId, path);
                        stillExists = false;
                    } else if (st && st.exists === true) {
                        canOpen = Boolean(st.can_open);
                        canReveal = Boolean(st.can_reveal);
                        if (st.path) resolvedPath = st.path;
                    }
                }
                if (stillExists) {
                    const item = this._fileState(sessionId)?._currentFileItems?.[path] || null;
                    const remoteSize = item && Number.isFinite(Number(item.size)) ? Number(item.size) : null;
                    const remoteMod = item && item.mod_time != null ? String(item.mod_time) : null;
                    const remoteChanged = Boolean(
                        (remoteSize !== null && prior.size != null && remoteSize !== prior.size)
                        || (remoteMod !== null && prior.modTime != null && remoteMod !== prior.modTime)
                    );
                    this._showAlreadyDownloadedModal(
                        { ...prior, savedPath: resolvedPath },
                        { sessionId, path, remoteChanged, canOpen, canReveal },
                    );
                    return;
                }
            }
        }
        if (existing && existing.clearTimer) {
            clearTimeout(existing.clearTimer);
            existing.clearTimer = null;
            this._discardDownloadPartial(existing);
        } else if (existing && existing.partial) {
            this._discardDownloadPartial(existing);
        }
        // A media/pdf preview still PULLING on this session occupies the
        // same channel (codex round-1 P2: the per-session migration dropped
        // the old global mutex — restore it at session scope).
        if (this._filePullsBySession && this._filePullsBySession.has(sessionId)) {
            this._fileMessage(this._fileT('busy_title'), this._fileT('files_transfer_busy'), 'error', sessionId);
            return;
        }
        // Upload/download stay mutually exclusive PER SESSION (the upload
        // lock records its session).
        if (this._pendingTransfer && this._pendingTransfer.sessionId === sessionId) {
            this._fileMessage(this._fileT('busy_title'), this._fileT('files_transfer_busy'), 'error', sessionId);
            return;
        }
        // An omtn mobile shell WITHOUT the save bridge drops a blob download
        // silently (WebView has no DownloadListener) — reject BEFORE pulling
        // any bytes instead of making the user wait for a doomed transfer.
        // (Older DESKTOP shells keep the blob path: WebView2 downloads work
        // natively there.)
        const bridgeInvoke = this._fileSaveBridgeInvoke();
        if (this._shellInfo && this._shellInfo.mobile_shell === true && !bridgeInvoke) {
            this._fileMessage(this._fileT('error_title'), this._fileT('files_save_bridge_missing'), 'error', sessionId);
            return;
        }
        const task = {
            sessionId,
            path,
            name: this._fileBaseName(path),
            ws,
            state: 'connecting',
            terminalState: null,
            collapsed: false,
            modal: null,
            controller: new AbortController(),
            cancelRequested: false,
            transferId: null,
            receivedBytes: 0,
            totalBytes: null,
            savedBytes: 0,
            saveTotal: null,
            savePhase: null,
            error: null,
            saved: null,
            doneText: null,
            partial: null,
            resumeFrom: null,
            attemptStartedAt: 0,
            attemptStartBytes: 0,
            speedSamples: [],
            instantBps: 0,
            avgBps: 0,
            displayInstantBps: 0,
            displayAvgBps: 0,
            speedDisplayAt: 0,
            paintTimer: null,
            modalPaintTimer: null,
            clearTimer: null,
            lastPaintAt: 0,
            lastModalPaintAt: 0,
        };
        this._downloadTasks.set(sessionId, task);
        // Fire-and-forget: the task drives its own views; fileDownload
        // returns immediately so the app stays fully usable.
        this._runDownloadTask(task, bridgeInvoke);
    }

    _downloadStreamConfig() {
        const raw = this._saveFileRawSupported();
        const mobile = this._shellInfo?.mobile_shell === true;
        return {
            minBatchBytes: 512 * 1024,
            maxBatchBytes: mobile
                ? (raw ? 2 * 1024 * 1024 : 768 * 1024)
                : (raw ? 4 * 1024 * 1024 : 2 * 1024 * 1024),
            windowBytes: mobile ? 8 * 1024 * 1024 : 16 * 1024 * 1024,
        };
    }

    async _runDownloadTask(task, bridgeInvoke) {
        this._showDownloadTaskModal(task);
        try {
            // Preview reuse (omta#2a): a file whose bytes were just fetched
            // for the preview doesn't re-pull from the device. The
            // staleness check (session + path + list size + mod_time) lives
            // in _getPreviewBytes.
            const cachedBytes = !task.resumeFrom ? this._getPreviewBytes(task.sessionId, task.path) : null;
            let result;
            if (cachedBytes) {
                result = { bytes: cachedBytes, name: task.name, totalSize: cachedBytes.length };
                task.state = 'saving';
                task.saveTotal = cachedBytes.length;
            } else {
                const streamCfg = bridgeInvoke ? this._downloadStreamConfig() : null;
                const streamSink = bridgeInvoke ? {
                    minBatchBytes: streamCfg.minBatchBytes,
                    maxBatchBytes: streamCfg.maxBatchBytes,
                    windowBytes: streamCfg.windowBytes,
                    begin: (fileName) => bridgeInvoke('save_file_begin', {
                        name: fileName,
                        mime: this._saveMimeFor(fileName),
                    }),
                    writeBatch: (handle, batch, totalBytes) => this._writeSaveBridgeBatch(bridgeInvoke, handle, batch, totalBytes),
                    abort: (handle) => bridgeInvoke('save_file_abort', { handle }),
                    onWritten: (writtenBytes, totalSize, draining) => {
                        task.savedBytes = writtenBytes;
                        task.saveTotal = totalSize;
                        if (draining && task.state === 'saving') {
                            this._updateDownloadModal(task);
                            this._paintSessionDownloadRow(task.sessionId);
                        }
                    },
                    onAllReceived: (writtenBytes, totalSize) => {
                        // Only switch to 'saving' if a tail is still flushing;
                        // when writes kept up with the network this skips straight
                        // to save_file_commit without a second 0%→100% loop.
                        if (writtenBytes < totalSize) {
                            task.state = 'saving';
                            task.savedBytes = writtenBytes;
                            task.saveTotal = totalSize;
                            this._updateDownloadModal(task, true);
                            this._paintSessionDownloadRow(task.sessionId, true);
                        }
                    },
                } : null;
                result = await this._fetchFileBytes(task.path, {
                    sessionId: task.sessionId,
                    ws: task.ws,
                    signal: task.controller.signal,
                    resume: task.resumeFrom || null,
                    streamSink,
                    onResumeConfirmed: (offset) => {
                        task.attemptStartedAt = Date.now();
                        task.attemptStartBytes = offset;
                        task.speedSamples = [{ t: task.attemptStartedAt, b: offset }];
                        task.instantBps = 0;
                        task.avgBps = 0;
                        task.displayInstantBps = 0;
                        task.displayAvgBps = 0;
                        task.speedDisplayAt = 0;
                    },
                    onTransfer: (transferId) => { task.transferId = transferId; },
                    onProgress: (percent, receivedBytes, totalSize) => {
                        task.state = 'pulling';
                        task.receivedBytes = receivedBytes;
                        task.totalBytes = totalSize;
                        this._recordDownloadSpeedSample(task, receivedBytes);
                        this._updateDownloadModal(task);
                        this._paintSessionDownloadRow(task.sessionId);
                    },
                });
            }
            if (task.controller.signal.aborted) {
                if (result && result.streamed && result.saveHandle && bridgeInvoke) {
                    try { await bridgeInvoke('save_file_abort', { handle: result.saveHandle }); } catch (_) {}
                }
                this._finishDownloadTask(task, 'cancelled');
                return;
            }
            if (result.error) {
                this._finishDownloadTask(task, 'error', { error: result.error, partial: result.partial || null });
                return;
            }
            // Phase 3: place the bytes. A shell advertising the `files_save`
            // capability takes them natively — a blob `a[download]` click is
            // a silent no-op inside a WebView (omtn-android WebView has no
            // DownloadListener; oh-my-term#30).
            if (bridgeInvoke) {
                let saved;
                if (result.streamed && result.saveHandle) {
                    // Bytes were streamed to disk during download; just commit.
                    task.state = 'saving';
                    task.saveTotal = result.totalSize;
                    task.savedBytes = result.totalSize;
                    task.savePhase = 'committing';
                    if (task.modal && task.modal.disableCancel) task.modal.disableCancel();
                    this._updateDownloadModal(task, true);
                    this._paintSessionDownloadRow(task.sessionId, true);
                    try {
                        const committedPath = await bridgeInvoke('save_file_commit', { handle: result.saveHandle });
                        saved = { handle: result.saveHandle, path: committedPath };
                    } catch (commitErr) {
                        try { await bridgeInvoke('save_file_abort', { handle: result.saveHandle }); } catch (_) {}
                        throw commitErr;
                    }
                } else {
                    task.state = 'saving';
                    task.saveTotal = result.bytes.length;
                    this._updateDownloadModal(task, true);
                    this._paintSessionDownloadRow(task.sessionId, true);
                    saved = await this._saveFileViaBridge(bridgeInvoke, result.bytes, result.name, {
                        signal: task.controller.signal,
                        onProgress: (savedBytes) => {
                            task.savedBytes = savedBytes;
                            this._updateDownloadModal(task);
                            this._paintSessionDownloadRow(task.sessionId);
                        },
                        onCommitting: () => {
                            task.savePhase = 'committing';
                            // The commit IPC has left: cancel can no longer
                            // revoke it, and its button must not promise it can.
                            if (task.modal && task.modal.disableCancel) task.modal.disableCancel();
                            this._updateDownloadModal(task, true);
                            this._paintSessionDownloadRow(task.sessionId, true);
                        },
                    });
                }
                // NO aborted re-check here: past the commit boundary the
                // save is irrevocable — a click that raced the commit must
                // not re-label a SUCCEEDED save as cancelled (codex round-1
                // P1). _cancelDownloadTask refuses the committing phase for
                // the same reason.
                saved.size = result.totalSize;
                this._recordDownloadedFile({
                    sessionId: task.sessionId,
                    path: task.path,
                    name: result.name,
                    savedPath: saved.path,
                    handle: saved.handle,
                    size: result.totalSize,
                });
                this._finishDownloadTask(task, 'done', { saved });
                // Native save completion: only the EXPANDED view gets the
                // result modal right away — a collapsed task gets its toast
                // (in _finishDownloadTask) and the row badge re-opens the
                // saved-file modal (with open/reveal) on click.
                if (task.modal) {
                    task.modal.close();
                    this._showFileSavedModal(saved.handle, saved.path, result.name, result.totalSize, task.sessionId);
                }
                return;
            }
            // Phase 3 (browser / bridge-less desktop): assemble blob,
            // trigger the browser download.
            const blob = new Blob([result.bytes]);
            const url = URL.createObjectURL(blob);
            const a = document.createElement('a');
            try {
                a.href = url;
                a.download = result.name;
                document.body.appendChild(a);
                a.click();
            } finally {
                if (a.parentNode) a.parentNode.removeChild(a);
                URL.revokeObjectURL(url);
            }
            this._recordDownloadedFile({
                sessionId: task.sessionId,
                path: task.path,
                name: result.name,
                savedPath: '',
                handle: '',
                size: result.totalSize || (result.bytes ? result.bytes.length : 0),
            });
            // Completion must be acknowledged explicitly, not
            // auto-dismissed — the browser save prompt may still be pending.
            this._finishDownloadTask(task, 'done', {
                doneText: this._fileT('files_download_browser_started'),
            });
        } catch (err) {
            if (task.controller.signal.aborted) {
                this._finishDownloadTask(task, 'cancelled');
                return;
            }
            this._finishDownloadTask(task, 'error', { error: err && err.message ? err.message : String(err) });
        }
    }

    // --- Shell save bridge (oh-my-term#30) ---

    // The invoke bridge for save_file_* — only when THIS shell advertises
    // the capability. Null in browsers and on shells older than the bridge.
    _fileSaveBridgeInvoke() {
        if (!(this._shellInfo && this._shellInfo.files_save === true)) return null;
        return this._shellDownloadInvoke();
    }

    _saveFileRawSupported() {
        return !!(
            this._shellInfo
            && this._shellInfo.files_save_raw === true
            && this._shellInfo.mobile_shell !== true
        );
    }

    // Build a single `[u16 BE handle_len][handle utf-8][chunks...]` raw IPC
    // buffer with one allocation and zero Base64 / JSON overhead.
    async _writeSaveBridgeBatch(invoke, handle, chunks, totalBytes) {
        if (!(totalBytes > 0) || !chunks || !chunks.length) return;
        if (this._saveFileRawSupported()) {
            const handleBytes = new TextEncoder().encode(String(handle));
            const frame = new Uint8Array(2 + handleBytes.length + totalBytes);
            frame[0] = (handleBytes.length >>> 8) & 0xff;
            frame[1] = handleBytes.length & 0xff;
            frame.set(handleBytes, 2);
            let off = 2 + handleBytes.length;
            for (const c of chunks) {
                frame.set(c, off);
                off += c.length;
            }
            await invoke('save_file_write', frame);
            return;
        }
        let merged;
        if (chunks.length === 1) {
            merged = chunks[0];
        } else {
            merged = new Uint8Array(totalBytes);
            let off = 0;
            for (const c of chunks) {
                merged.set(c, off);
                off += c.length;
            }
        }
        await invoke('save_file_write', { handle, chunkB64: this._bytesToBase64(merged) });
    }

    // begin → write* → commit. Uses raw binary IPC when the shell advertises
    // `files_save_raw` (up to 4 MiB desktop / 2 MiB mobile) and falls back to
    // 768 KiB Base64 JSON on older shells.
    async _saveFileViaBridge(invoke, bytes, name, opts = {}) {
        const signal = opts.signal || null;
        const handle = await invoke('save_file_begin', { name, mime: opts.mime || this._saveMimeFor(name) });
        try {
            const CHUNK = this._saveFileRawSupported()
                ? (this._shellInfo?.mobile_shell === true ? 2 * 1024 * 1024 : 4 * 1024 * 1024)
                : 768 * 1024;
            let saved = 0;
            if (opts.onProgress) opts.onProgress(saved);
            for (let off = 0; off < bytes.length; off += CHUNK) {
                if (signal && signal.aborted) {
                    throw new Error(this._fileT('cancelled'));
                }
                const slice = bytes.subarray(off, Math.min(off + CHUNK, bytes.length));
                await this._writeSaveBridgeBatch(invoke, handle, [slice], slice.length);
                saved += slice.length;
                if (opts.onProgress) opts.onProgress(saved);
            }
            if (signal && signal.aborted) {
                throw new Error(this._fileT('cancelled'));
            }
            if (opts.onCommitting) opts.onCommitting();
            const path = await invoke('save_file_commit', { handle });
            return { handle, path };
        } catch (err) {
            try { await invoke('save_file_abort', { handle }); } catch (_) { /* ignore */ }
            throw err;
        }
    }

    _bytesToBase64(bytes) {
        if (bytes.toBase64) return bytes.toBase64();
        let binary = '';
        const STEP = 0x8000;
        for (let i = 0; i < bytes.length; i += STEP) {
            binary += String.fromCharCode.apply(null, bytes.subarray(i, i + STEP));
        }
        return btoa(binary);
    }

    _saveMimeFor(name) {
        return this._mediaMimeType(name) || 'application/octet-stream';
    }

    async _readImageSourceBytes({ file, src, img } = {}) {
        if (file && typeof file.arrayBuffer === 'function') {
            return new Uint8Array(await file.arrayBuffer());
        }
        const url = src || img?.currentSrc || img?.src || '';
        if (url && typeof fetch === 'function') {
            const resp = await fetch(url);
            if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
            return new Uint8Array(await resp.arrayBuffer());
        }
        throw new Error('image source unavailable');
    }

    async _imageToPngBlobAndB64({ img, file, src, mime } = {}) {
        const lowerMime = String(mime || file?.type || '').toLowerCase();
        const isPngBytes = (u8) => u8 && u8.length >= 8
            && u8[0] === 0x89 && u8[1] === 0x50 && u8[2] === 0x4e && u8[3] === 0x47
            && u8[4] === 0x0d && u8[5] === 0x0a && u8[6] === 0x1a && u8[7] === 0x0a;
        try {
            const raw = await this._readImageSourceBytes({ file, src, img });
            if (lowerMime === 'image/png' || isPngBytes(raw)) {
                return {
                    pngBlob: new Blob([raw], { type: 'image/png' }),
                    pngB64: this._bytesToBase64(raw),
                };
            }
        } catch (_) {
            // Fall through to canvas rasterization below.
        }
        if (!img || !img.naturalWidth || !img.naturalHeight) {
            throw new Error('image not loaded');
        }
        const canvas = document.createElement('canvas');
        canvas.width = img.naturalWidth;
        canvas.height = img.naturalHeight;
        const ctx = canvas.getContext('2d');
        if (!ctx) throw new Error('canvas unavailable');
        ctx.drawImage(img, 0, 0);
        const pngBlob = await new Promise((resolve, reject) => {
            canvas.toBlob((blob) => {
                if (blob) resolve(blob);
                else reject(new Error('canvas encode failed'));
            }, 'image/png');
        });
        const pngBytes = new Uint8Array(await pngBlob.arrayBuffer());
        return {
            pngBlob,
            pngB64: this._bytesToBase64(pngBytes),
        };
    }

    async _copyImageToClipboard(opts = {}) {
        try {
            const { pngBlob, pngB64 } = await this._imageToPngBlobAndB64(opts);
            const bridge = window.__omtShellBridge;
            if (bridge && typeof bridge.writeClipboardImage === 'function') {
                await bridge.writeClipboardImage(window, this._shellInfo, { pngBlob, pngB64 });
            } else if (navigator.clipboard && typeof navigator.clipboard.write === 'function' && typeof ClipboardItem === 'function') {
                await navigator.clipboard.write([new ClipboardItem({ 'image/png': pngBlob })]);
            } else {
                throw new Error('clipboard image write unavailable');
            }
            this.showToast?.(this._fileT('image_copied'), 1600);
            return true;
        } catch (err) {
            console.warn('copyImageToClipboard:', err);
            this.showToast?.(this._fileT('image_copy_failed'), 2600);
            return false;
        }
    }

    async _saveFileViaBridgeAs(invoke, bytes, name, opts = {}) {
        const handle = await invoke('save_file_begin', { name, mime: opts.mime || this._saveMimeFor(name) });
        try {
            const CHUNK = this._saveFileRawSupported()
                ? (this._shellInfo?.mobile_shell === true ? 2 * 1024 * 1024 : 4 * 1024 * 1024)
                : 768 * 1024;
            for (let off = 0; off < bytes.length; off += CHUNK) {
                const slice = bytes.subarray(off, Math.min(off + CHUNK, bytes.length));
                await this._writeSaveBridgeBatch(invoke, handle, [slice], slice.length);
            }
            const path = await invoke('save_file_commit_as', { handle });
            if (!path) return { cancelled: true };
            return { handle, path };
        } catch (err) {
            try { await invoke('save_file_abort', { handle }); } catch (_) {}
            throw err;
        }
    }

    async _saveImageAs(opts = {}) {
        const rawName = String(opts.name || 'image.png').trim() || 'image.png';
        const mime = String(opts.mime || opts.file?.type || this._saveMimeFor(rawName) || 'image/png');
        try {
            const bytes = await this._readImageSourceBytes(opts);
            const invoke = this._fileSaveBridgeInvoke?.();
            if (invoke && this._shellInfo?.files_save_as === true) {
                const res = await this._saveFileViaBridgeAs(invoke, bytes, rawName, { mime });
                if (res?.cancelled) return false;
                this.showToast?.(this._fileT('image_saved'), 1800);
                return true;
            }
            if (typeof window.showSaveFilePicker === 'function') {
                const extMatch = /\.([a-zA-Z0-9]{1,8})$/.exec(rawName);
                const ext = extMatch ? `.${extMatch[1].toLowerCase()}` : '.png';
                try {
                    const fileHandle = await window.showSaveFilePicker({
                        suggestedName: rawName,
                        types: [{ description: 'Image', accept: { [mime.startsWith('image/') ? mime : 'image/png']: [ext] } }],
                    });
                    const writable = await fileHandle.createWritable();
                    await writable.write(bytes);
                    await writable.close();
                    this.showToast?.(this._fileT('image_saved'), 1800);
                    return true;
                } catch (pickerErr) {
                    if (pickerErr && pickerErr.name === 'AbortError') return false;
                    throw pickerErr;
                }
            }
            if (invoke) {
                await this._saveFileViaBridge(invoke, bytes, rawName, { mime });
                this.showToast?.(this._fileT('image_saved'), 1800);
                return true;
            }
            const blob = new Blob([bytes], { type: mime });
            const url = URL.createObjectURL(blob);
            const a = document.createElement('a');
            a.href = url;
            a.download = rawName;
            document.body.appendChild(a);
            a.click();
            a.remove();
            setTimeout(() => URL.revokeObjectURL(url), 1000);
            return true;
        } catch (err) {
            const msg = (err && err.message) || String(err || 'unknown error');
            this.showToast?.(this._fileT('image_save_failed', { message: msg }), 3000);
            return false;
        }
    }

    _hideImageContextMenu() {
        if (this._imageCtxCleanup) {
            this._imageCtxCleanup();
            this._imageCtxCleanup = null;
        }
        document.getElementById('omtImageContextMenu')?.remove();
    }

    _showImageContextMenu(opts = {}) {
        this._hideImageContextMenu();
        const menu = document.createElement('div');
        menu.id = 'omtImageContextMenu';
        menu.className = 'context-menu omt-image-ctx-menu';
        menu.setAttribute('role', 'menu');
        const makeItem = (iconSvg, label, onClick) => {
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'context-menu-item omt-image-ctx-item';
            btn.setAttribute('role', 'menuitem');
            const iconWrap = document.createElement('span');
            iconWrap.className = 'omt-image-ctx-icon';
            iconWrap.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(iconSvg);
            const textSpan = document.createElement('span');
            textSpan.textContent = label;
            btn.append(iconWrap, textSpan);
            btn.addEventListener('click', (ev) => {
                ev.preventDefault();
                ev.stopPropagation();
                this._hideImageContextMenu();
                void onClick();
            });
            return btn;
        };
        const copyIcon = '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V5a2 2 0 0 1 2-2h10"/></svg>';
        const saveIcon = '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M19 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h11l5 5v11a2 2 0 0 1-2 2z"/><polyline points="17 21 17 13 7 13 7 21"/><polyline points="7 3 7 8 15 8"/></svg>';
        menu.append(
            makeItem(copyIcon, this._fileT('image_ctx_copy'), () => this._copyImageToClipboard(opts)),
            makeItem(saveIcon, this._fileT('image_ctx_save_as'), () => this._saveImageAs(opts)),
        );
        menu.style.display = 'block';
        menu.style.visibility = 'hidden';
        document.body.appendChild(menu);
        const w = menu.offsetWidth || 156;
        const h = menu.offsetHeight || 76;
        const margin = 8;
        const left = Math.max(margin, Math.min(Number(opts.x) || margin, (window.innerWidth || 1024) - w - margin));
        const top = Math.max(margin, Math.min(Number(opts.y) || margin, (window.innerHeight || 768) - h - margin));
        menu.style.left = `${Math.round(left)}px`;
        menu.style.top = `${Math.round(top)}px`;
        menu.style.visibility = '';

        const onOutside = (ev) => {
            if (!menu.contains(ev.target)) this._hideImageContextMenu();
        };
        const onKey = (ev) => {
            if (ev.key === 'Escape') {
                ev.preventDefault();
                ev.stopPropagation();
                this._hideImageContextMenu();
            }
        };
        const onDismiss = () => this._hideImageContextMenu();
        document.addEventListener('pointerdown', onOutside, true);
        document.addEventListener('keydown', onKey, true);
        window.addEventListener('resize', onDismiss);
        this._imageCtxCleanup = () => {
            document.removeEventListener('pointerdown', onOutside, true);
            document.removeEventListener('keydown', onKey, true);
            window.removeEventListener('resize', onDismiss);
        };
    }

    _downloadHistoryStorageKey() {
        return 'omt_file_downloads_v1';
    }

    _downloadRecordKey(sessionId, path) {
        const sess = (this.sessions || []).find(s => s && s.id === sessionId);
        const scope = (sess && sess.device_id) || sessionId || 'default';
        return `${scope}\0${path}`;
    }

    _loadDownloadHistory() {
        try {
            const raw = globalThis.localStorage?.getItem(this._downloadHistoryStorageKey());
            if (!raw) return [];
            const parsed = JSON.parse(raw);
            return Array.isArray(parsed) ? parsed : [];
        } catch (_) {
            return [];
        }
    }

    _saveDownloadHistory(entries) {
        try {
            globalThis.localStorage?.setItem(
                this._downloadHistoryStorageKey(),
                JSON.stringify(entries.slice(0, 200)),
            );
        } catch (_) { /* ignore storage quota / private mode */ }
    }

    _recordDownloadedFile({ sessionId, path, name, savedPath, handle, size, modTime } = {}) {
        if (!path) return;
        const key = this._downloadRecordKey(sessionId, path);
        const item = this._fileState?.(sessionId)?._currentFileItems?.[path] || null;
        const resolvedSize = Number.isFinite(Number(size))
            ? Number(size)
            : (item && Number.isFinite(Number(item.size)) ? Number(item.size) : null);
        const resolvedMod = modTime != null
            ? String(modTime)
            : (item && item.mod_time != null ? String(item.mod_time) : null);
        const now = Date.now();
        const entry = {
            key,
            path,
            name: name || this._fileBaseName(path),
            savedPath: savedPath || '',
            handle: handle || '',
            size: resolvedSize,
            modTime: resolvedMod,
            savedAt: now,
        };
        const list = this._loadDownloadHistory().filter(row => row && row.key !== key);
        list.unshift(entry);
        this._saveDownloadHistory(list);
        this._downloadSavedHandles = this._downloadSavedHandles || new Map();
        if (handle) {
            this._downloadSavedHandles.set(key, {
                handle,
                savedPath: entry.savedPath,
                size: entry.size,
                modTime: entry.modTime,
                savedAt: now,
            });
        } else {
            this._downloadSavedHandles.delete(key);
        }
    }

    _forgetDownloadedFile(sessionId, path) {
        if (!path) return;
        const key = this._downloadRecordKey(sessionId, path);
        const list = this._loadDownloadHistory().filter(row => row && row.key !== key);
        this._saveDownloadHistory(list);
        this._downloadSavedHandles?.delete(key);
    }

    _findDownloadedFile(sessionId, path) {
        if (!path) return null;
        const key = this._downloadRecordKey(sessionId, path);
        const persisted = this._loadDownloadHistory().find(row => row && row.key === key) || null;
        const live = this._downloadSavedHandles?.get(key) || null;
        if (!persisted && !live) return null;
        return {
            key,
            path,
            name: (persisted && persisted.name) || this._fileBaseName(path),
            savedPath: (live && live.savedPath) || (persisted && persisted.savedPath) || '',
            handle: (live && live.handle) || (persisted && persisted.handle) || '',
            liveHandle: Boolean(live && live.handle),
            size: (live && live.size != null) ? live.size : (persisted ? persisted.size : null),
            modTime: (live && live.modTime != null) ? live.modTime : (persisted ? persisted.modTime : null),
            savedAt: (live && live.savedAt) || (persisted && persisted.savedAt) || 0,
        };
    }

    _showAlreadyDownloadedModal(record, { sessionId, path, remoteChanged = false, canOpen = false, canReveal = false } = {}) {
        const overlay = document.createElement('div');
        overlay.className = 'modal-overlay';
        overlay.setAttribute('data-file-redownload-modal', '1');
        const invoke = this._fileSaveBridgeInvoke();
        const allowOpen = Boolean(invoke && record.handle && canOpen);
        const allowReveal = Boolean(invoke && record.handle && canReveal);
        const hasAnyNativeAction = allowOpen || allowReveal;
        const sizeLabel = record.size
            ? `<div class="download-complete-meta">${this.tHtml('download_complete_size', { size: this._formatDownloadSize(record.size) })}</div>`
            : '';
        const timeLabel = record.savedAt
            ? `<div class="download-complete-meta">${this.tHtml('files_already_downloaded_at', { time: new Date(record.savedAt).toLocaleString() })}</div>`
            : '';
        const pathLabel = record.savedPath
            ? `<div class="download-complete-meta">${this.tHtml('download_complete_path', { path: record.savedPath })}</div>`
            : '';
        const changedHint = remoteChanged
            ? `<div class="download-complete-warn">${this.tHtml('files_already_downloaded_remote_changed')}</div>`
            : '';
        const earlierHint = !hasAnyNativeAction
            ? `<div class="download-complete-hint">${this.tHtml('files_already_downloaded_earlier_session')}</div>`
            : '';
        const openPrimary = allowOpen && !remoteChanged;
        const revealPrimary = !allowOpen && allowReveal && !remoteChanged;
        const redownloadPrimary = !hasAnyNativeAction || remoteChanged;
        const actionsHtml = [
            allowOpen
                ? `<button type="button" class="modal-btn${openPrimary ? ' primary' : ''}" data-file-redownload-open>${this.tHtml('files_saved_open')}</button>`
                : '',
            allowReveal
                ? `<button type="button" class="modal-btn${revealPrimary ? ' primary' : ''}" data-file-redownload-reveal>${this.tHtml('files_saved_reveal')}</button>`
                : '',
            !hasAnyNativeAction && record.savedPath
                ? `<button type="button" class="modal-btn" data-file-redownload-copy>${this.tHtml('files_already_downloaded_copy_path')}</button>`
                : '',
            `<button type="button" class="modal-btn${redownloadPrimary ? ' primary' : ''}" data-file-redownload-again>${this.tHtml('files_already_downloaded_redownload')}</button>`,
            `<button type="button" class="modal-btn" data-file-redownload-cancel>${this.tHtml('cancel')}</button>`,
        ].filter(Boolean).join('');
        overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="modal-content download-complete-modal" role="dialog" aria-modal="true">
                <div class="download-complete-title">${this.tHtml('files_already_downloaded_title')}</div>
                <div class="download-complete-meta">${this.tHtml('download_complete_file', { file: record.name || this._fileBaseName(path) })}</div>
                ${sizeLabel}
                ${timeLabel}
                ${pathLabel}
                ${changedHint}
                ${earlierHint}
                <div class="download-complete-actions">${actionsHtml}</div>
            </div>`);
        if (this._mountSessionPopup) {
            if (!this._mountSessionPopup(overlay, sessionId, this._fileDialogHost(sessionId))) return;
        } else document.body.appendChild(overlay);
        const unreg = (typeof this._registerPopupEscape === 'function')
            ? this._registerPopupEscape(overlay, () => close())
            : () => {};
        const close = () => { unreg(); overlay.remove(); };
        overlay._closeSessionPopup = close;
        overlay.addEventListener('click', (event) => {
            if (event.target === overlay) close();
        });
        overlay.querySelector('[data-file-redownload-cancel]')?.addEventListener('click', close);
        overlay.querySelector('[data-file-redownload-again]')?.addEventListener('click', () => {
            close();
            void this.fileDownload(path, { forceRedownload: true });
        });
        overlay.querySelector('[data-file-redownload-copy]')?.addEventListener('click', () => {
            if (!record.savedPath) return;
            const copied = () => this.showToast?.(this._fileT('files_already_downloaded_path_copied'), 1800);
            if (typeof this._copyText === 'function') {
                Promise.resolve(this._copyText(record.savedPath)).then(copied).catch(() => {});
            } else if (navigator.clipboard?.writeText) {
                navigator.clipboard.writeText(record.savedPath).then(copied).catch(() => {});
            }
        });
        overlay.querySelector('[data-file-redownload-open]')?.addEventListener('click', () => {
            if (!invoke || !record.handle) return;
            invoke('save_file_open', { handle: record.handle }).then(() => {
                close();
            }).catch((err) => {
                const raw = typeof err === 'string' ? err : String((err && err.message) || err);
                const blocked = String(raw || '').startsWith('save_file_open_blocked');
                this.showToast?.(this.t(blocked ? 'files_saved_open_blocked' : 'files_already_downloaded_open_missing'), 4000);
            });
        });
        overlay.querySelector('[data-file-redownload-reveal]')?.addEventListener('click', () => {
            if (!invoke || !record.handle) return;
            invoke('save_file_reveal', { handle: record.handle }).then(() => {
                close();
            }).catch(() => {
                this.showToast?.(this.t('files_already_downloaded_open_missing'), 4000);
            });
        });
    }

    // Completion dialog for a shell-saved download: what landed where, plus
    // the platform actions — open file (system viewer) and open folder
    // (file manager / system Downloads on Android). Same visual family as
    // the release-channel download-complete modal; tHtml escapes the
    // interpolated name/path, so raw values go in.
    _showFileSavedModal(handle, savedPath, name, size, sessionId) {
        const overlay = document.createElement('div');
        overlay.className = 'modal-overlay';
        overlay.setAttribute('data-file-saved-modal', '1');
        const sizeLabel = size
            ? `<div class="download-complete-meta">${this.tHtml('download_complete_size', { size: this._formatDownloadSize(size) })}</div>`
            : '';
        overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="modal-content download-complete-modal">
                <div class="download-complete-title">${this.tHtml('files_saved_title')}</div>
                <div class="download-complete-meta">${this.tHtml('download_complete_file', { file: name })}</div>
                ${sizeLabel}
                <div class="download-complete-meta">${this.tHtml('download_complete_path', { path: savedPath })}</div>
                <div class="download-complete-actions">
                    <button type="button" class="modal-btn primary" data-file-saved-open>${this.tHtml('files_saved_open')}</button>
                    <button type="button" class="modal-btn" data-file-saved-reveal>${this.tHtml('files_saved_reveal')}</button>
                    <button type="button" class="modal-btn" data-file-saved-close>${this.tHtml('download_complete_close')}</button>
                </div>
            </div>`);
        if (this._mountSessionPopup) {
            if (!this._mountSessionPopup(overlay, sessionId, this._fileDialogHost(sessionId))) return;
        } else document.body.appendChild(overlay);
        // Popup-ESC router (codex round-2 P6): the saved-file result is a
        // real popup — with another download's detail underneath, an
        // unregistered result modal made ESC collapse the WRONG popup.
        const unregSaved = (typeof this._registerPopupEscape === 'function')
            ? this._registerPopupEscape(overlay, () => close())
            : () => {};
        const close = () => { unregSaved(); overlay.remove(); };
        overlay._closeSessionPopup = close;
        overlay.addEventListener('click', (event) => {
            if (event.target === overlay) close();
        });
        overlay.querySelector('[data-file-saved-close]').addEventListener('click', close);
        const invoke = this._fileSaveBridgeInvoke();
        overlay.querySelector('[data-file-saved-open]').addEventListener('click', () => {
            if (!invoke) return;
            // issue #16 W5-07: the desktop shell refuses file types the
            // system would run as code (stable prefix save_file_open_blocked).
            // Say so — the file IS saved, the user just has to open it from
            // the folder — instead of the generic "action failed".
            invoke('save_file_open', { handle }).catch((err) => {
                const raw = typeof err === 'string' ? err : String((err && err.message) || err);
                const blocked = String(raw || '').startsWith('save_file_open_blocked');
                this.showToast(this.t(blocked ? 'files_saved_open_blocked' : 'files_saved_action_failed'));
            });
            close();
        });
        overlay.querySelector('[data-file-saved-reveal]').addEventListener('click', () => {
            if (!invoke) return;
            invoke('save_file_reveal', { handle }).catch(() => this.showToast(this.t('files_saved_action_failed')));
            close();
        });
    }

    async fileDelete(path) {
        const context = this._fileSurfaceContext();
        const name = this._fileBaseName(path);
        const item = this._fileState()._currentFileItems && this._fileState()._currentFileItems[path];
        if (item && item.is_dir) {
            if (!await this._fileConfirm(this._fileT('delete'), this._fileT('files_delete_folder_confirm', { name }))) return;
        } else {
            if (!await this._fileConfirm(this._fileT('delete'), this._fileT('files_delete_file_confirm', { name }))) return;
        }
        if (!context.stillCurrent()) return;
        this._fileSend({
            type: 'file_delete',
            session_id: this._fileSurfaceSessionId(),
            cwd: path
        }, (msg) => {
            if (!context.stillCurrent()) { this._markFilesNeedsRefresh(context.sessionId); return; }
            if (msg.error) {
                this._fileMessage(this._fileT('error_title'), this._errorCodeLine('FILES_OP_FAILED', this._fileT('files_delete_failed', { message: msg.error })), 'error');
            } else {
                // If we were editing this file, close editor
                if (this._fileState().fileManagerEditing === path) {
                    this.fileEditorBack();
                }
                this.fileListDir(this._fileState().fileManagerPath);
            }
        });
    }

    async fileRename(path) {
        const context = this._fileSurfaceContext();
        const name = this._fileBaseName(path);
        const newName = await this.showPrompt(this._fileT('files_rename'), this._fileT('files_rename_to'), { defaultValue: name, clearable: true, dialogHost: this._fileDialogHost(context.sessionId) });
        if (!newName || !newName.trim() || newName.trim() === name) return;
        if (!context.stillCurrent()) return;
        this._fileSend({
            type: 'file_rename',
            session_id: this._fileSurfaceSessionId(),
            cwd: path,
            name: newName.trim()
        }, (msg) => {
            if (!context.stillCurrent()) { this._markFilesNeedsRefresh(context.sessionId); return; }
            if (msg.error) {
                this._fileMessage(this._fileT('error_title'), this._errorCodeLine('FILES_OP_FAILED', this._fileT('files_rename_failed', { message: msg.error })), 'error');
            } else {
                // Refresh the listing first: fileListDir() closes the editor
                // and nulls fileManagerEditing, so the follow-to-new-path
                // open must come after it, never before.
                const wasEditing = this._fileState().fileManagerEditing === path;
                const newPath = wasEditing ? this._fileJoin(this._fileDirName(path), newName.trim()) : null;
                this.fileListDir(this._fileState().fileManagerPath);
                if (wasEditing && newPath) {
                    this.fileOpen(newPath, this._fileState()._fileViewMode === 'edit');
                }
            }
        });
    }

    _fileSendAsync(payload, timeoutMs = 30500) {
        return new Promise((resolve) => {
            let settled = false;
            const done = (msg) => {
                if (settled) return;
                settled = true;
                clearTimeout(timer);
                resolve(msg);
            };
            const timer = setTimeout(() => {
                done({ error: this._fileT('files_op_timeout') });
            }, timeoutMs);
            const ok = this._fileSend({ ...payload, _notifyOnTimeout: true }, (msg) => done(msg));
            if (ok === false) done({ error: this._fileT('files_not_connected') });
        });
    }

    _splitDestPathForAutocomplete(rawInput) {
        const raw = String(rawInput || '').trim();
        if (!raw) return null;
        const winPath = this._fileWindowsParts(raw);
        if (winPath) {
            const trailingSep = /[\\/]$/.test(raw);
            if (trailingSep) {
                return {
                    dir: this._fileBuildWindowsPath(winPath.drive, winPath.parts),
                    prefix: '',
                    sep: '\\',
                };
            }
            if (winPath.parts.length === 0) {
                return { dir: winPath.drive + '\\', prefix: '', sep: '\\' };
            }
            return {
                dir: this._fileBuildWindowsPath(winPath.drive, winPath.parts.slice(0, -1)),
                prefix: winPath.parts[winPath.parts.length - 1],
                sep: '\\',
            };
        }
        if (raw === '/' || raw === '~' || raw === '~/') {
            return { dir: raw === '~/' ? '~' : raw, prefix: '', sep: '/' };
        }
        if (raw.endsWith('/')) {
            return { dir: raw.replace(/\/+$/, '') || '/', prefix: '', sep: '/' };
        }
        const idx = raw.lastIndexOf('/');
        if (idx < 0) return { dir: this._fileState().fileManagerPath || '~', prefix: raw, sep: '/' };
        const dir = idx === 0 ? '/' : raw.slice(0, idx);
        return { dir, prefix: raw.slice(idx + 1), sep: '/' };
    }

    _openFileDestinationModal(mode, sourcePaths, context = this._fileSurfaceContext()) {
        const paths = Array.isArray(sourcePaths) ? sourcePaths.filter(Boolean) : [];
        if (!paths.length) return Promise.resolve(null);
        const isCopy = mode === 'copy';
        const currentDir = this._fileDirName(paths[0]) || this._fileState().fileManagerPath || '~';
        const title = this._fileT(isCopy ? 'files_copy_to' : 'files_move_to');
        const subtitle = paths.length === 1
            ? this._fileBaseName(paths[0])
            : this._fileT('files_selected_count', { count: paths.length });
        const confirmLabel = this._fileT(isCopy ? 'files_copy_confirm' : 'files_move_confirm');
        const INITIAL_CANDIDATES = 8;
        const targetSessionId = context?.sessionId || this._fileSurfaceSessionId();

        return new Promise((resolve) => {
            const overlay = document.createElement('div');
            overlay.className = 'modal-overlay';
            overlay.style.display = 'flex';
            const useLegacyIds = !document.getElementById('_promptInput') && !document.getElementById('_promptOk');
            const inputIdAttr = useLegacyIds ? ' id="_promptInput"' : '';
            const okIdAttr = useLegacyIds ? ' id="_promptOk"' : '';
            overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(
                '<div class="modal-content file-dest-modal" role="dialog" aria-modal="true">'
                + '<h3 class="file-dest-title">' + this.escHtml(title) + '</h3>'
                + '<div class="file-dest-sub">' + this.escHtml(subtitle) + '</div>'
                + '<div class="file-dest-input-row">'
                + '<input type="text"' + inputIdAttr + ' class="file-dest-input" autocomplete="off" autocapitalize="off" spellcheck="false" value="' + this.escAttr(currentDir) + '" placeholder="' + this.escAttr(this._fileT('files_dest_placeholder')) + '">'
                + '<button type="button" class="modal-btn file-dest-browse-btn">' + this._fileTHtml('cwd_browser_btn') + '</button>'
                + '</div>'
                + '<div class="file-dest-suggestions" hidden></div>'
                + '<div class="file-dest-browser" hidden>'
                + '<div class="file-dest-browser-bar">'
                + '<button type="button" class="modal-btn file-dest-up-btn" title="' + this.escAttr(this._fileT('files_parent')) + '">↑</button>'
                + '<span class="file-dest-browser-path"></span>'
                + '</div>'
                + '<div class="file-dest-browser-list"></div>'
                + '</div>'
                + '<div class="file-dest-actions">'
                + '<button type="button" class="modal-btn file-dest-cancel">' + this._fileTHtml('cancel') + '</button>'
                + '<button type="button"' + okIdAttr + ' class="modal-btn primary file-dest-ok">' + this.escHtml(confirmLabel) + '</button>'
                + '</div>'
                + '</div>',
            );
            const host = this._fileDialogHost(targetSessionId);
            if (host) this._placeSessionDialog(overlay, host);
            else document.body.appendChild(overlay);

            const input = overlay.querySelector('.file-dest-input');
            const browseBtn = overlay.querySelector('.file-dest-browse-btn');
            const sugBox = overlay.querySelector('.file-dest-suggestions');
            const browserBox = overlay.querySelector('.file-dest-browser');
            const browserPathEl = overlay.querySelector('.file-dest-browser-path');
            const browserUpBtn = overlay.querySelector('.file-dest-up-btn');
            const browserList = overlay.querySelector('.file-dest-browser-list');
            const cancelBtn = overlay.querySelector('.file-dest-cancel');
            const okBtn = overlay.querySelector('.file-dest-ok');

            const dirCache = new Map();
            let reqSeq = 0;
            let browserOpen = false;
            let browserPath = currentDir;
            let shownLimit = INITIAL_CANDIDATES;
            let activeIdx = -1;
            let lastRenderedMatches = [];
            let closed = false;

            const finish = (val) => {
                if (closed) return;
                closed = true;
                unregister?.();
                overlay.remove();
                resolve(val);
            };
            overlay._closeSessionPopup = () => finish(null);
            const unregister = this._registerPopupEscape?.(overlay, () => finish(null));

            const fetchDirs = async (dirPath) => {
                if (context && !context.stillCurrent()) return { path: dirPath || '', dirs: [], error: '' };
                const key = String(dirPath || '').trim() || '~';
                if (dirCache.has(key)) return dirCache.get(key);
                const msg = await this._fileSendAsync({
                    type: 'file_list',
                    session_id: targetSessionId,
                    cwd: key,
                });
                if (msg?.error) return { path: key, dirs: [], error: msg.error };
                let entries = [];
                try {
                    const parsed = typeof msg.data === 'string' && msg.data ? JSON.parse(msg.data) : [];
                    entries = Array.isArray(parsed) ? parsed : [];
                } catch (_) {}
                const resolved = (typeof msg.cwd === 'string' && msg.cwd) ? msg.cwd : key;
                const dirs = entries
                    .filter(e => e && typeof e.name === 'string' && this._fileItemActsAsDir(e))
                    .sort((a, b) => a.name.localeCompare(b.name));
                const result = { path: resolved, dirs, error: '' };
                dirCache.set(key, result);
                dirCache.set(resolved, result);
                return result;
            };

            const renderSuggestions = (baseDir, sep, matches) => {
                lastRenderedMatches = matches;
                if (!matches.length) {
                    sugBox.hidden = true;
                    sugBox.textContent = '';
                    activeIdx = -1;
                    return;
                }
                const visible = matches.slice(0, shownLimit);
                const remaining = matches.length - visible.length;
                if (activeIdx >= visible.length) activeIdx = visible.length - 1;
                sugBox.hidden = false;
                sugBox.textContent = '';
                visible.forEach((entry, idx) => {
                    const target = this._fileJoin(baseDir, entry.name);
                    const btn = document.createElement('button');
                    btn.type = 'button';
                    btn.className = 'file-dest-sug-item' + (idx === activeIdx ? ' is-active' : '');
                    btn.dataset.destPath = target;
                    btn.textContent = '📁 ' + entry.name + sep;
                    btn.title = target;
                    btn.addEventListener('click', () => {
                        input.value = target + (target.endsWith(sep) ? '' : sep);
                        shownLimit = INITIAL_CANDIDATES;
                        activeIdx = -1;
                        void updateAutocomplete();
                        input.focus();
                    });
                    sugBox.appendChild(btn);
                });
                if (remaining > 0) {
                    const moreBtn = document.createElement('button');
                    moreBtn.type = 'button';
                    moreBtn.className = 'file-dest-more-btn';
                    moreBtn.textContent = '……';
                    moreBtn.title = this._fileT('files_dest_show_more', { count: remaining });
                    moreBtn.setAttribute('aria-label', moreBtn.title);
                    moreBtn.addEventListener('click', () => {
                        shownLimit += 16;
                        renderSuggestions(baseDir, sep, matches);
                        input.focus();
                    });
                    sugBox.appendChild(moreBtn);
                }
            };

            const updateAutocomplete = async () => {
                const parsed = this._splitDestPathForAutocomplete(input.value);
                if (!parsed) {
                    sugBox.hidden = true;
                    return;
                }
                const seq = ++reqSeq;
                const listing = await fetchDirs(parsed.dir);
                if (closed || seq !== reqSeq) return;
                const prefixLower = parsed.prefix.toLowerCase();
                const matches = listing.dirs.filter(d => !prefixLower || d.name.toLowerCase().startsWith(prefixLower));
                matches.sort((a, b) => {
                    const aExact = parsed.prefix && a.name.startsWith(parsed.prefix) ? 0 : 1;
                    const bExact = parsed.prefix && b.name.startsWith(parsed.prefix) ? 0 : 1;
                    return aExact - bExact || a.name.localeCompare(b.name);
                });
                renderSuggestions(listing.path || parsed.dir, parsed.sep, matches);
            };

            const loadBrowser = async (dirPath) => {
                browserPath = dirPath || currentDir;
                browserPathEl.textContent = browserPath;
                browserPathEl.title = browserPath;
                browserUpBtn.disabled = this._fileIsRootPath(browserPath) || browserPath === '~';
                browserList.textContent = '';
                const loading = document.createElement('div');
                loading.className = 'file-dest-browser-note';
                loading.textContent = this._fileT('loading');
                browserList.appendChild(loading);
                const listing = await fetchDirs(browserPath);
                if (closed) return;
                browserPath = listing.path || browserPath;
                browserPathEl.textContent = browserPath;
                browserPathEl.title = browserPath;
                browserUpBtn.disabled = this._fileIsRootPath(browserPath) || browserPath === '~';
                browserList.textContent = '';
                if (listing.error) {
                    const err = document.createElement('div');
                    err.className = 'file-dest-browser-note is-error';
                    err.textContent = listing.error;
                    browserList.appendChild(err);
                    return;
                }
                if (!listing.dirs.length) {
                    const empty = document.createElement('div');
                    empty.className = 'file-dest-browser-note';
                    empty.textContent = this._fileT('cwd_browser_no_subdirs');
                    browserList.appendChild(empty);
                    return;
                }
                for (const entry of listing.dirs) {
                    const target = this._fileJoin(browserPath, entry.name);
                    const btn = document.createElement('button');
                    btn.type = 'button';
                    btn.className = 'file-dest-dir-btn';
                    btn.textContent = '📁 ' + entry.name;
                    btn.title = target;
                    btn.addEventListener('click', () => {
                        input.value = target;
                        sugBox.hidden = true;
                        void loadBrowser(target);
                    });
                    browserList.appendChild(btn);
                }
            };

            input.addEventListener('input', () => {
                shownLimit = INITIAL_CANDIDATES;
                activeIdx = -1;
                void updateAutocomplete();
            });
            input.addEventListener('keydown', (ev) => {
                if (ev.key === 'Escape') {
                    ev.preventDefault();
                    ev.stopPropagation();
                    finish(null);
                    return;
                }
                if (!sugBox.hidden && lastRenderedMatches.length) {
                    const visCount = Math.min(lastRenderedMatches.length, shownLimit);
                    if (ev.key === 'ArrowDown') {
                        ev.preventDefault();
                        activeIdx = (activeIdx + 1) % visCount;
                        const parsed = this._splitDestPathForAutocomplete(input.value);
                        if (parsed) renderSuggestions(parsed.dir, parsed.sep, lastRenderedMatches);
                        return;
                    }
                    if (ev.key === 'ArrowUp') {
                        ev.preventDefault();
                        activeIdx = (activeIdx - 1 + visCount) % visCount;
                        const parsed = this._splitDestPathForAutocomplete(input.value);
                        if (parsed) renderSuggestions(parsed.dir, parsed.sep, lastRenderedMatches);
                        return;
                    }
                    if (ev.key === 'Tab' && visCount > 0) {
                        ev.preventDefault();
                        const pick = lastRenderedMatches[Math.max(0, activeIdx)];
                        const parsed = this._splitDestPathForAutocomplete(input.value);
                        if (pick && parsed) {
                            const target = this._fileJoin(parsed.dir, pick.name);
                            input.value = target + (target.endsWith(parsed.sep) ? '' : parsed.sep);
                            shownLimit = INITIAL_CANDIDATES;
                            activeIdx = -1;
                            void updateAutocomplete();
                        }
                        return;
                    }
                }
                if (ev.key === 'Enter') {
                    ev.preventDefault();
                    const val = input.value.trim();
                    if (val) finish(val);
                }
            });
            browseBtn.addEventListener('click', () => {
                browserOpen = !browserOpen;
                browserBox.hidden = !browserOpen;
                if (browserOpen) {
                    const seed = input.value.trim() || currentDir;
                    const parsed = this._splitDestPathForAutocomplete(seed);
                    void loadBrowser(parsed ? parsed.dir : currentDir);
                }
            });
            browserUpBtn.addEventListener('click', () => {
                const up = this._fileParentPath(browserPath);
                if (up && up !== browserPath) {
                    input.value = up;
                    void loadBrowser(up);
                }
            });
            cancelBtn.addEventListener('click', () => finish(null));
            okBtn.addEventListener('click', () => {
                const val = input.value.trim();
                finish(val || null);
            });
            overlay.addEventListener('keydown', (ev) => {
                if (ev.key === 'Tab') {
                    const focusables = [...overlay.querySelectorAll('input, button:not([disabled]):not([hidden])')]
                        .filter(el => !el.closest('[hidden]'));
                    if (focusables.length) {
                        const idx = focusables.indexOf(document.activeElement);
                        if (ev.shiftKey && (idx <= 0)) {
                            ev.preventDefault();
                            focusables[focusables.length - 1].focus();
                        } else if (!ev.shiftKey && (idx === -1 || idx >= focusables.length - 1)) {
                            ev.preventDefault();
                            focusables[0].focus();
                        }
                    }
                }
            });
            overlay.addEventListener('click', (e) => {
                if (e.target === overlay) finish(null);
            });
            input.focus();
            try { input.select(); } catch (_) {}
        });
    }

    _resolveDestinationDir(rawInput, baseDir) {
        const trimmed = String(rawInput || '').trim();
        if (!trimmed) return '';
        if (trimmed.startsWith('/') || trimmed.startsWith('~') || this._fileWindowsParts(trimmed)) {
            return this._fileTrimTrailingSep(trimmed);
        }
        const paths = typeof window !== 'undefined' ? window.__omtTerminalPathLinks : null;
        if (paths && typeof paths.resolveFilesPath === 'function') {
            return this._fileTrimTrailingSep(paths.resolveFilesPath(trimmed, baseDir || '~'));
        }
        return this._fileTrimTrailingSep(this._fileJoin(baseDir || '~', trimmed));
    }

    _refreshFilesAfterBackgroundOp(context) {
        if (!context.stillCurrent()) {
            this._markFilesNeedsRefresh(context.sessionId);
            return;
        }
        this._exitFilesMultiSelect(false);
        // Never close an active file editor (which would drop unsaved edits);
        // defer directory refresh until the user exits the editor.
        if (this._fileState().fileManagerEditing) {
            this._markFilesNeedsRefresh(context.sessionId);
            return;
        }
        this.fileListDir(this._fileState().fileManagerPath);
    }

    async _runBatchFileTransfer(mode, sourcePaths, destDir, context = this._fileSurfaceContext()) {
        if (!context.stillCurrent()) {
            this._markFilesNeedsRefresh(context.sessionId);
            return;
        }
        const op = mode === 'copy' ? 'file_copy' : 'file_move';
        const failKey = mode === 'copy' ? 'files_copy_failed' : 'files_move_failed';
        const baseDir = this._fileState().fileManagerPath || this._fileDirName(sourcePaths[0]) || '~';
        const targetDir = this._resolveDestinationDir(destDir, baseDir);
        const targetSessionId = context.sessionId || this._fileSurfaceSessionId();
        if (sourcePaths.length === 1) {
            const src = sourcePaths[0];
            const newPath = this._fileJoin(targetDir, this._fileBaseName(src));
            this._fileSend({
                type: op,
                session_id: targetSessionId,
                cwd: src,
                name: newPath,
                _notifyOnTimeout: true,
            }, (msg) => {
                if (msg.error) {
                    this._fileMessage(this._fileT('error_title'), this._errorCodeLine('FILES_OP_FAILED', this._fileT(failKey, { message: msg.error })), 'error');
                } else {
                    this._refreshFilesAfterBackgroundOp(context);
                }
            });
            return;
        }
        // For multi-file move, pre-check destination directory so older omtc
        // servers without server-side overwrite rejection never clobber files.
        let existingNames = null;
        if (mode === 'move') {
            const listing = await this._fileSendAsync({
                type: 'file_list',
                session_id: targetSessionId,
                cwd: targetDir,
            });
            if (!listing?.error && typeof listing?.data === 'string' && listing.data) {
                try {
                    const parsed = JSON.parse(listing.data);
                    if (Array.isArray(parsed)) {
                        existingNames = new Set(parsed.map(e => e && typeof e.name === 'string' ? e.name : '').filter(Boolean));
                    }
                } catch (_) {}
            }
        }
        const failures = [];
        for (const src of sourcePaths) {
            const name = this._fileBaseName(src);
            if (existingNames && existingNames.has(name)) {
                failures.push({ name, error: `destination already exists: ${this._fileJoin(targetDir, name)}` });
                continue;
            }
            const newPath = this._fileJoin(targetDir, name);
            const msg = await this._fileSendAsync({
                type: op,
                session_id: targetSessionId,
                cwd: src,
                name: newPath,
            });
            if (msg?.error) {
                failures.push({ name, error: msg.error });
            } else if (existingNames) {
                existingNames.add(name);
            }
        }
        this._refreshFilesAfterBackgroundOp(context);
        if (failures.length > 0) {
            const detail = failures.slice(0, 5).map(f => `${f.name}: ${f.error}`).join('\n');
            this._fileMessage(
                this._fileT('error_title'),
                this._errorCodeLine('FILES_OP_FAILED', this._fileT(failKey, { message: detail })),
                'error',
            );
        }
    }

    async fileCopy(path) {
        const context = this._fileSurfaceContext();
        const dest = await this._openFileDestinationModal('copy', [path], context);
        if (!dest || !dest.trim() || !context.stillCurrent()) return;
        await this._runBatchFileTransfer('copy', [path], dest, context);
    }

    async fileMove(path) {
        const context = this._fileSurfaceContext();
        const currentDir = this._fileDirName(path);
        const dest = await this._openFileDestinationModal('move', [path], context);
        if (!dest || !dest.trim() || dest.trim() === currentDir || !context.stillCurrent()) return;
        await this._runBatchFileTransfer('move', [path], dest, context);
    }

    async fileBulkCopy() {
        const context = this._fileSurfaceContext();
        const paths = Array.from(this._fileState()._selectedPaths || []);
        if (!paths.length) return;
        const dest = await this._openFileDestinationModal('copy', paths, context);
        if (!dest || !dest.trim() || !context.stillCurrent()) return;
        await this._runBatchFileTransfer('copy', paths, dest, context);
    }

    async fileBulkMove() {
        const context = this._fileSurfaceContext();
        const paths = Array.from(this._fileState()._selectedPaths || []);
        if (!paths.length) return;
        const dest = await this._openFileDestinationModal('move', paths, context);
        if (!dest || !dest.trim() || !context.stillCurrent()) return;
        await this._runBatchFileTransfer('move', paths, dest, context);
    }

    async fileBulkDelete() {
        const context = this._fileSurfaceContext();
        const paths = Array.from(this._fileState()._selectedPaths || []);
        if (!paths.length) return;
        const sample = paths.slice(0, 3).map(p => this._fileBaseName(p)).join(', ')
            + (paths.length > 3 ? '…' : '');
        const confirmed = await this._fileConfirm(
            this._fileT('delete'),
            this._fileT('files_bulk_delete_confirm', { count: paths.length, names: sample }),
        );
        if (!confirmed || !context.stillCurrent()) return;
        const targetSessionId = context.sessionId || this._fileSurfaceSessionId();
        const failures = [];
        for (const p of paths) {
            const msg = await this._fileSendAsync({
                type: 'file_delete',
                session_id: targetSessionId,
                cwd: p,
            });
            if (msg?.error) failures.push({ name: this._fileBaseName(p), error: msg.error });
            else if (context.stillCurrent() && this._fileState().fileManagerEditing === p) this.fileEditorBack();
        }
        this._refreshFilesAfterBackgroundOp(context);
        if (failures.length) {
            const detail = failures.slice(0, 5).map(f => `${f.name}: ${f.error}`).join('\n');
            this._fileMessage(
                this._fileT('error_title'),
                this._errorCodeLine('FILES_OP_FAILED', this._fileT('files_delete_failed', { message: detail })),
                'error',
            );
        }
    }

    // --- Files CWD sync across observers ---
    _broadcastFilesCwd(path) {
        if (!this._fileSurfaceSessionId()) return;
        this._sendFrame(this._fileSurfaceWs(), {
            sid: this._fileSurfaceSessionId(),
            type: this.MsgType.TYPE_FILES_CWD,
        }, new TextEncoder().encode(path));
    }

    _handleFilesCwd(msg) {
        const scope = this._splitFilePanel(msg.session_id);
        if (scope && this._filesScope !== scope) {
            return this._withFilesScope(scope, () => this._handleFilesCwd(msg));
        }
        const newPath = msg.cwd;
        const pendingPath = this._fileListPendingPathBySession && this._fileListPendingPathBySession[msg.session_id];
        if (pendingPath && pendingPath !== newPath) return;
        if (!newPath) return;
        if (msg.session_id !== this._fileSurfaceSessionId()) {
            // Background session: an observer moved its CWD — record it in
            // the OWNING instance (dropping the message here meant the next
            // activation browsed a stale directory). No mirror/DOM writes.
            const owning = this._getFilesInstance(msg.session_id);
            if (owning && owning.fileManagerPath !== newPath) {
                owning.fileManagerPath = newPath;
                owning.needsRefresh = true;
            }
            return;
        }
        if (newPath === this._fileState().fileManagerPath) return;
        this._fileState().fileManagerPath = newPath;
        // The instance state is authoritative while the surface is closed —
        // without this write the stored path goes stale and the next open
        // would browse the outdated directory.
        const files = this._getFilesInstance(this._fileSurfaceSessionId());
        if (files) files.fileManagerPath = newPath;
        // If the Files surface (full-page view or floating panel) is showing,
        // refresh the listing (suppress broadcast to avoid loop).
        const filesView = document.getElementById('filesView');
        const surfaceVisible = this._filesPanelOpen || !!scope
            || (filesView && filesView.style.display !== 'none');
        if (surfaceVisible) {
            this._fileState()._suppressCwdBroadcast = true;
            this.fileListDir(newPath);
        } else if (files) {
            files.needsRefresh = true;
        }
    }

    // #223: copy a file row's absolute path. Desktop shells go through the
    // bridge (native-first — the WKWebView clipboard-hang precedent);
    // browser and mobile fall through to navigator.clipboard inside the
    // bridge, or use it directly when no shell bridge exists.
    async copyFilePath(path) {
        const value = String(path || '');
        if (!value) return;
        const bridge = window.__omtShellBridge;
        try {
            if (bridge && typeof bridge.writeClipboardText === 'function') {
                await bridge.writeClipboardText(window, this._shellInfo, { text: value });
            } else if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
                await navigator.clipboard.writeText(value);
            } else {
                throw new Error('clipboard unavailable');
            }
            // Non-blocking toast — the blocking showMessage modal demanded a
            // second click for a fire-and-forget copy.
            this.showToast(this._fileT('copied') + ' ' + value, 3000);
        } catch (e) {
            console.error('copyFilePath:', e);
            this._fileMessage(this._fileT('error_title'), String((e && e.message) || e), 'error');
        }
    }

    // Insert a file row's absolute path into the terminal WITHOUT executing
    // it: same injection shape the #232 File Paste flow uses (per-OS quoting
    // wrapped in bracketed-paste markers when the host enabled them), no
    // trailing newline. The path goes to whatever program owns the terminal
    // foreground — every gate below exists so that program can't be tricked
    // or corrupted:
    //   - control characters (CR/LF/ESC …) are refused outright: an
    //     arbitrary filesystem path is untrusted input for a terminal write
    //     (Copy Path is the raw-text alternative);
    //   - unknown device OS → no quoting model, refuse;
    //   - alt-screen TUI without bracketed paste → the bytes would land as
    //     bare keys in e.g. vim normal mode; the user decides via a confirm
    //     dialog that first copies the path to the clipboard (best-effort)
    //     so it can be pasted at the right moment instead — "Insert anyway"
    //     falls through to the raw, unbracketed injection;
    //   - ws/E2E re-checked at CLICK time (the menu only plausibility-gated
    //   at open), and a refused queue (proto _sendFrame false) is an error,
    //   never a success toast.
    async insertFilePath(path, sid = this._fileSurfaceSessionId()) {
        const value = String(path || '');
        if (!value) return;
        const entry = sid && this.terminals?.[sid];
        // eslint-disable-next-line no-control-regex
        if (/[\u0000-\u001f\u007f]/.test(value)) {
            console.warn('insertFilePath: refusing control characters in', value);
            this._fileMessage(this._fileT('error_title'), this._fileT('files_insert_path_ctrl_chars'), 'error');
            return;
        }
        if (entry?.isAcp) {
            const input = entry.acpView?.textarea;
            if (!input || input.disabled || input.readOnly) {
                this._fileMessage(this._fileT('error_title'), this._fileT('files_not_connected'), 'error');
                return;
            }
            input.setRangeText(value, input.selectionStart, input.selectionEnd, 'end');
            input.dispatchEvent(new Event('input', { bubbles: true }));
            if (this._shellInfo?.mobile_shell) this.switchView('terminal');
            input.focus({ preventScroll: true });
            return true;
        }
        if (!entry || !entry.ws || entry.ws.readyState !== WebSocket.OPEN) {
            this._fileMessage(this._fileT('error_title'), this._fileT('files_not_connected'), 'error');
            return;
        }
        const ws = entry.ws;
        try { await this._ensurePasteDevicesLoaded(); } catch (e) { console.warn('insertFilePath: device list load failed', e); }
        const osKind = this._deviceOsKindForSession ? this._deviceOsKindForSession(sid) : null;
        const pi = window.__omtPasteFile;
        if (!osKind || !pi || typeof pi.buildPasteInjection !== 'function') {
            console.warn('insertFilePath: no quoting model', { sid, osKind, hasPasteModule: !!pi });
            this._fileMessage(this._fileT('error_title'), this._fileT('files_insert_path_unknown_os'), 'error');
            return;
        }
        // Windows double quotes are NOT a literal: cmd %VAR% and PowerShell
        // $()/backticks inside a filename would execute when the user runs
        // the line. Same refusal rule the File Paste dialog applies to
        // directories — here the whole path is untrusted (remote listing).
        if (typeof pi.dirNeedsLiteralCheck === 'function' && pi.dirNeedsLiteralCheck(osKind)
            && typeof pi.dirHasShellMetachars === 'function' && pi.dirHasShellMetachars(value)) {
            this._fileMessage(this._fileT('error_title'), this._fileT('files_insert_path_metachars'), 'error');
            return;
        }
        const bracketed = !!entry.term?.modes?.bracketedPasteMode;
        const altScreen = !!(entry.term && entry.term.buffer
            && entry.term.buffer.active === entry.term.buffer.alternate);
        if (!bracketed && altScreen) {
            console.warn('insertFilePath: alt-screen without bracketed paste — asking the user', { sid });
            if (!(await this._confirmRawKeystrokeInsert(value, sid))) return;
        }
        const data = pi.buildPasteInjection([value], osKind, bracketed);
        const queued = this.terminals?.[sid] === entry && entry.ws === ws ? this._sendInput(sid, data, ws) : false;
        if (queued === false) {
            this._fileMessage(this._fileT('error_title'), this._fileT('files_not_connected'), 'error', sid);
            return;
        }
        // Non-blocking toast (same dialect as the #232 File Paste success
        // notice): showMessage is a blocking modal and would gate the very
        // terminal workflow this path was inserted into. Term-area-top anchor
        // (showTermToast) — the bottom-center band is the inputbox/soft
        // keyboard's, and the toast must not cover it.
        this.showTermToast(this._fileT('files_insert_path_toast') + ': ' + value, 4000);
        // Mobile: the full-page Files view REPLACED the terminal surface —
        // jump back so the user sees the insertion land and keeps working.
        if (this._shellInfo?.mobile_shell === true) {
            try { this.switchView('terminal'); } catch { /* best-effort UX */ }
        }
        return true;
    }

    // Alt-screen TUI without bracketed paste: inserting would land the path
    // as bare keystrokes (e.g. vim normal-mode commands), so the user
    // decides. The dialog leads with the risk and the full path, and copies
    // the path to the clipboard (best-effort, same bridge chain as
    // copyFilePath) so the safe alternative — pasting it at the right
    // moment — needs no extra step. "Insert now" falls through to the raw,
    // unbracketed injection.
    async _confirmRawKeystrokeInsert(value, sessionId) {
        const targetSessionId = sessionId || this._fileSurfaceSessionId?.() || this.currentSessionId;
        let copied = false;
        const bridge = window.__omtShellBridge;
        try {
            if (bridge && typeof bridge.writeClipboardText === 'function') {
                await bridge.writeClipboardText(window, this._shellInfo, { text: value });
                copied = true;
            } else if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
                await navigator.clipboard.writeText(value);
                copied = true;
            }
        } catch (e) {
            console.warn('insertFilePath: clipboard copy for TUI confirm failed', e);
        }
        return this._fileConfirm(
            this._fileT('files_insert_path_tui_confirm_title'),
            this._fileT(copied ? 'files_insert_path_tui_confirm_copied' : 'files_insert_path_tui_confirm_plain', { path: value }),
            this._fileT('files_insert_path_tui_confirm_yes'),
            this._fileT('close'),
            targetSessionId,
        );
    }

    // data-act handlers for files.js-rendered markup (breadcrumbs, file
    // rows, context menus, info popup). Registered from app.js
    // _dataActTables(); file rows carry data-kind to reproduce the click
    // target the inline handler used to encode per row.
    _dataActFiles() {
        const ctxThen = (fn) => (el) => { this._closeContextMenu(); fn(el.getAttribute('data-path')); };
        return {
            click: {
                'files-panel-collapse': () => this.toggleFilesPanelCollapse(),
                'files-panel-maximize': () => this.toggleFilesPanelMaximize(),
                'files-panel-close': () => this.closeFilesPanel(),
                'toggle-sub-term': (el) => this.toggleSubTermPanel(this.currentSessionId, el),
                'sub-term-freeze': (el) => this.toggleSubTermFreeze(this._subTermSessionFromEl(el)),
                'sub-term-nav': (el) => this.openSubTermNavDropdown(el),
                'sub-term-restart': (el) => this.restartSubTerm(this._subTermSessionFromEl(el)),
                'sub-term-kill': (el) => this.stopSubTerm(this._subTermSessionFromEl(el)),
                'sub-term-maximize': () => this.toggleSubTermPanelMaximize(),
                'sub-term-close': (el) => this.closeSubTermPanel(this._subTermSessionFromEl(el)),
                'files-filter-toggle': (el) => this.toggleFilesFilterBar(el),
                'files-switch-drive': (el, ev) => this.fileSwitchWindowsDrive(el, ev),
                'files-edit-path': () => this._editFilesPath(),
                'files-cancel-edit-path': () => this._closeFilesPathEditor({ restoreFocus: true }),
                'files-goto': (el) => this.fileListDir(el.getAttribute('data-path')),
                'files-bc-expand': () => this._toggleFilesBreadcrumbExpanded(true),
                'files-bc-collapse': () => this._toggleFilesBreadcrumbExpanded(false),
                'files-bc-copy': (el) => this._copyFilesBreadcrumbPath(el),
                'files-bulk-select-all': () => this._toggleFilesSelectAll(),
                'files-bulk-copy': () => this.fileBulkCopy(),
                'files-bulk-move': () => this.fileBulkMove(),
                'files-bulk-delete': () => this.fileBulkDelete(),
                'files-bulk-cancel': () => this._exitFilesMultiSelect(true),
                'files-nav-back': () => this._filesNavBack(),
                'files-parent': el => this.fileListDir(el.dataset.path),
                'files-sort': el => this._sortFileList(el),
                'file-item': (el, ev) => {
                    const kind = el.getAttribute('data-kind');
                    const path = el.getAttribute('data-path');
                    if (this._fileState()._multiSelectMode) {
                        this._toggleFileSelection(path, Boolean(ev?.shiftKey));
                        return;
                    }
                    if (kind === 'info') this.showFileInfo(path);
                    else if (kind === 'dir') this.fileListDir(path);
                    else this.fileOpen(path);
                },
                'file-ctx-open-dir': ctxThen((p) => this.fileListDir(p)),
                'file-ctx-view': ctxThen((p) => this.fileOpen(p)),
                'file-ctx-edit': ctxThen((p) => this.fileOpen(p, true)),
                'file-ctx-download': ctxThen((p) => this.fileDownload(p)),
                'file-ctx-multiselect': ctxThen((p) => this._enterFilesMultiSelect(p)),
                'file-ctx-rename': ctxThen((p) => this.fileRename(p)),
                'file-ctx-copy': ctxThen((p) => this.fileCopy(p)),
                'file-ctx-move': ctxThen((p) => this.fileMove(p)),
                'file-ctx-info': ctxThen((p) => this.showFileInfo(p)),
                'file-ctx-copypath': ctxThen((p) => this.copyFilePath(p)),
                'file-ctx-insertpath': (el) => {
                    const sid = el.closest('[data-insert-owner]')?.dataset.insertOwner || this._fileSurfaceSessionId();
                    this._closeContextMenu();
                    return this.insertFilePath(el.getAttribute('data-path'), sid);
                },
                'file-ctx-delete': ctxThen((p) => this.fileDelete(p)),
                'file-info-close': (el) => el.closest('.file-info-overlay')?.remove(),
            },
            contextmenu: {
                'file-item': (el, ev) => {
                    ev.preventDefault();
                    // Dedupe the Android double-fire (gitea #10 Files batch):
                    // the touch long-press timer already opened this menu —
                    // the system contextmenu that follows would close+reopen
                    // it in place (visible flicker).
                    if (this._fileLongPressCtxAt && Date.now() - this._fileLongPressCtxAt < 800
                        && this._fileLongPressCtxPath === el.getAttribute('data-path')) return;
                    this.showFileContextMenu(ev, el.getAttribute('data-path'));
                },
            },
            touchstart: {
                'file-item': (el, ev) => this._startFileLongPress(el, ev),
            },
        };
    }
