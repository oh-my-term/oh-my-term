    // --- New session dialog ---
    async _openCodexHandoff(view, providerId, name) {
        const deviceId = view.session.device_id;
        const start = view.items.findLastIndex(item => item.kind === 'user');
        const recent = start < 0 ? [] : view.items.slice(start)
            .filter(item => ['user', 'assistant'].includes(item.kind) && item.text)
            .map(item => (item.kind === 'user' ? this.t('codex_handoff_user') : 'Codex') + '：' + item.text);
        const message = this.t('codex_handoff_message', { name });
        const choice = await this.showConfirm(this.t('codex_handoff_title'), message,
            this.t('codex_handoff_new'), this.t('cancel'), view.sessionId, recent.length ? {
                label: this.t('codex_handoff_include'),
                message: message + ' ' + this.t('codex_handoff_review', { name }),
                confirmLabel: this.t('codex_handoff_preview'),
            } : null);
        if (!choice || !deviceId) return;
        const forkSource = view.acpSessionId ? {
            session_id: view.acpSessionId,
            title: (view.session?.name || '').trim() || view.cwd || view.acpSessionId,
            cwd: view.cwd || '',
        } : null;
        const handoff = {
            providerId,
            cwd: view.cwd,
            prompt: choice === 'alternative' ? recent.join('\n\n') : '',
            ...(forkSource ? { forkSource } : {}),
        };
        await this.openNewSessionDialog(deviceId, {
            agentId: 'codex',
            handoff,
        });
    }

    _handoffAgentSuffix(agentId) {
        const norm = String(agentId || '').trim().toLowerCase();
        if (norm === 'claude' || norm === 'claude-code') return 'claude';
        if (norm === 'codex') return 'codex';
        if (norm === 'pi') return 'pi';
        if (norm === 'opencode') return 'opencode';
        if (norm === 'antigravity' || norm === 'agy') return 'agy';
        if (norm === 'qoder') return 'qoder';
        return norm.replace(/[^a-z0-9_-]+/g, '') || 'handoff';
    }

    _nativeAgentSessionHint(agentId, agentSessionId, isZh) {
        const norm = String(agentId || '').trim().toLowerCase();
        const sid = agentSessionId || '<session_id>';
        if (norm === 'claude' || norm === 'claude-code') {
            return isZh
                ? `未直接定位到文件，可检查 ~/.claude/projects/*/${sid}.jsonl`
                : `Not resolved automatically; check ~/.claude/projects/*/${sid}.jsonl`;
        }
        if (norm === 'codex') {
            return isZh
                ? `未直接定位到文件，可检查 ~/.codex/sessions/*/*/*/*${sid}*.jsonl`
                : `Not resolved automatically; check ~/.codex/sessions/*/*/*/*${sid}*.jsonl`;
        }
        if (norm === 'pi') {
            return isZh
                ? `未直接定位到文件，可检查 ~/.pi/agent/sessions/*/*${sid}*.jsonl`
                : `Not resolved automatically; check ~/.pi/agent/sessions/*/*${sid}*.jsonl`;
        }
        if (norm === 'antigravity' || norm === 'agy') {
            return isZh
                ? `未直接定位到文件，可检查 ~/.gemini/antigravity-cli/brain/${sid}/.system_generated/logs/transcript_full.jsonl`
                : `Not resolved automatically; check ~/.gemini/antigravity-cli/brain/${sid}/.system_generated/logs/transcript_full.jsonl`;
        }
        if (norm === 'opencode') {
            return isZh
                ? '未直接定位到文件，可检查 ~/.local/share/opencode/'
                : 'Not resolved automatically; check ~/.local/share/opencode/';
        }
        return '';
    }

    _buildAgentHandoffPrompt({ sourceAgentId, sourceAgentName, sourceName, cwd, agentSessionId, agentSessionFile, omtHistoryFile }) {
        const lang = (typeof this._getLang === 'function' ? this._getLang() : (window.__omtLang || 'zh'));
        const isZh = String(lang || '').toLowerCase().startsWith('zh');
        const agentLabel = sourceAgentName && sourceAgentId && sourceAgentName.toLowerCase() !== sourceAgentId.toLowerCase()
            ? `${sourceAgentName} (${sourceAgentId})`
            : (sourceAgentName || sourceAgentId || 'Agent');
        const fileLine = agentSessionFile || this._nativeAgentSessionHint(sourceAgentId, agentSessionId, isZh);

        if (isZh) {
            const lines = [
                `你正在接手一个由 ${agentLabel} 进行到一半的任务，请先还原上下文再继续推进。`,
                '',
                '## 原会话信息',
                `- 原 Agent：${agentLabel}`,
                ...(sourceName ? [`- 原会话名称：${sourceName}`] : []),
                `- 原 Agent Session ID：${agentSessionId || '（未获取到，请直接查看下方记录文件）'}`,
                ...(fileLine ? [`- 原 Agent 会话文件：${fileLine}`] : []),
                ...(omtHistoryFile ? [`- OMT 归档历史（JSONL，含完整对话与工具记录，可作补充/兜底）：${omtHistoryFile}`] : []),
                ...(cwd ? [`- 项目目录：${cwd}`] : []),
                '',
                '## 接手注意事项',
                '1. **不要把大日志文件全量塞进上下文**：会话 JSONL 文件可能很大，切勿直接整文件 `cat`/全量读入；请先用脚本（如 `python3` / `jq` / `tail`）提取最近几轮的用户需求、助手最终结论、未完成步骤和关键报错，再按需回溯早期的关键决策。',
                '2. **以磁盘和 Git 现状为准**：先检查 `git status`、`git diff`、`git log -n 5` 以及相关文件实际内容，核实原 Agent 已经改了什么、哪些改到一半、有没有未提交改动或残留进程，不要盲信旧会话记忆，避免重复修改或覆盖已有成果。',
                '3. **只读参考原会话**：原会话文件仅供读取上下文，不要修改或删除旧 Agent 的 session 文件。',
                '4. **先简短同步再推进**：读完记录并核对现场后，先用简短几行向我汇报：① 当前任务目标；② 已完成进展；③ 剩余待办与阻塞点；④ 下一步计划。若原会话最后的指令明确且无破坏性风险，汇报后可直接继续执行；若存在未决分歧、风险操作或方向不明确，先向我确认再动手。',
                '5. **延续原会话约定**：遵循项目里的 `AGENTS.md` / `CLAUDE.md` 以及原会话中用户明确提出过的约束与偏好。',
            ];
            return lines.join('\n');
        }

        const lines = [
            `You are taking over an in-progress task previously handled by ${agentLabel}. Restore context accurately before continuing.`,
            '',
            '## Previous Session',
            `- Previous Agent: ${agentLabel}`,
            ...(sourceName ? [`- Previous Session Name: ${sourceName}`] : []),
            `- Previous Agent Session ID: ${agentSessionId || '(unavailable; inspect the log file below)'}`,
            ...(fileLine ? [`- Previous Agent Session File: ${fileLine}`] : []),
            ...(omtHistoryFile ? [`- OMT Archived History (JSONL fallback/supplement with messages & tool calls): ${omtHistoryFile}`] : []),
            ...(cwd ? [`- Project Directory: ${cwd}`] : []),
            '',
            '## Handoff Guidelines',
            '1. **Do not dump huge logs into context**: Session JSONL files can be very large. Avoid `cat`/reading the entire file; use a small script (`python3`/`jq`/`tail`) to extract recent user requests, final conclusions, pending steps, and errors, then inspect earlier decisions only as needed.',
            '2. **Trust disk & Git state over session memory**: Check `git status`, `git diff`, `git log -n 5`, and the relevant files first to verify what was already changed, left half-done, or uncommitted so you do not duplicate or clobber completed work.',
            '3. **Treat old session files as read-only**: Never modify or delete the previous agent session files.',
            '4. **Sync a brief handoff summary before acting**: Report in a few concise lines: (1) current goal, (2) completed work, (3) remaining items / blockers, and (4) next step. Proceed directly if the latest user instruction is unambiguous and non-destructive; otherwise confirm with me first.',
            '5. **Keep existing conventions**: Follow `AGENTS.md` / `CLAUDE.md` and any explicit constraints or preferences established in the prior session.',
        ];
        return lines.join('\n');
    }

    _pickHandoffTargetAgent(deviceId, sourceAgentId) {
        const norm = (id) => {
            const s = String(id || '').trim().toLowerCase();
            if (s === 'claude-code') return 'claude';
            if (s === 'agy') return 'antigravity';
            return s;
        };
        const src = norm(sourceAgentId);
        const list = (this._deviceAcpAgents?.get(deviceId) || []).filter((a) => a && a.available !== false && a.id);
        const others = list.filter((a) => norm(a.id) !== src);
        if (!others.length) return list[0]?.id || '';
        const preferred = src === 'codex'
            ? ['claude', 'pi', 'opencode', 'antigravity', 'qoder']
            : (src === 'claude'
                ? ['codex', 'pi', 'opencode', 'antigravity', 'qoder']
                : ['claude', 'codex', 'pi', 'opencode', 'antigravity', 'qoder']);
        for (const want of preferred) {
            const hit = others.find((a) => norm(a.id) === want);
            if (hit) return hit.id;
        }
        return others[0].id;
    }

    async handoffAgentSession(sessionId, anchor, { targetAgentId = '' } = {}) {
        const listed = (this.sessions || []).find((s) => s.id === sessionId);
        const session = this._sessionWithMetadata?.(listed) || listed;
        if (!session || session.session_kind !== 'acp') return;
        const deviceId = String(session.device_id || '').trim();
        if (!deviceId) return;
        const blocked = this._cachedSessionReason?.(deviceId);
        if (blocked) return this.showToast?.(blocked, 3500);

        const entry = this.terminals?.[sessionId];
        const acpView = entry?.acpView;
        const rawOmtSid = String(session.session_id || session.raw_id || sessionId.split('~').pop() || '').trim();

        const baseSourceAgentId = String(acpView?.agentId || session.agent_id || '').trim();
        const baseSourceAgentName = String(acpView?.agentName || session.agent_name || baseSourceAgentId).trim();
        const baseSourceName = String(session.name || acpView?.session?.name || '').trim();
        const baseCwd = String(acpView?.cwd || session.cwd || '').trim();
        const baseAgentSessionId = String(acpView?.acpSessionId || session.acp_session_id || '').trim();
        const resolvedTargetAgentId = String(targetAgentId || '').trim()
            || this._pickHandoffTargetAgent(deviceId, baseSourceAgentId);

        const initialPrompt = this._buildAgentHandoffPrompt({
            sourceAgentId: baseSourceAgentId,
            sourceAgentName: baseSourceAgentName,
            sourceName: baseSourceName,
            cwd: baseCwd,
            agentSessionId: baseAgentSessionId,
            agentSessionFile: '',
            omtHistoryFile: '',
        });

        let infoPromise = null;
        if (rawOmtSid && typeof this.getAcpSessionHandoffInfo === 'function') {
            infoPromise = Promise.race([
                this.getAcpSessionHandoffInfo(deviceId, rawOmtSid).catch(() => null),
                new Promise((resolve) => setTimeout(() => resolve(null), 4000)),
            ]);
        }

        const agentHandoff = {
            sourceName: baseSourceName || this._acpDirBasename(baseCwd),
            sourceAgentId: baseSourceAgentId,
            sourceAgentName: baseSourceAgentName,
            cwd: baseCwd,
            agentSessionId: baseAgentSessionId,
            prompt: initialPrompt,
            infoPromise,
        };

        await this.openNewSessionDialog(deviceId, {
            anchor,
            sessionKind: 'acp',
            agentId: resolvedTargetAgentId,
            groupName: session.group_name || '',
            agentHandoff,
        });
    }

    _seedNewSessionClientsFromDevices(preselectedDeviceId) {
        if (!preselectedDeviceId) return false;
        const existing = Array.isArray(this.clients) ? this.clients : [];
        if (existing.some(c => c && c.device_id === preselectedDeviceId)) return true;
        const devices = Array.isArray(this.devices) ? this.devices : [];
        const matched = devices.find(d => d && d.id === preselectedDeviceId && !d._cachedAt);
        if (!matched) return false;
        const seeded = devices
            .filter(d => d && !d._cachedAt && !this._cachedSessionReason?.(d.id)
                && (d.connected || d.direct_endpoint || d.direct_profile || d.id === preselectedDeviceId))
            .map(d => ({
                device_id: d.id,
                device_name: d.name || d.raw_name || d.id,
                client_key: 'device',
                profile_id: d.profile_id,
                profile_name: d.profile_name,
                raw_device_name: d.raw_name || d.configured_name || d.name,
                connected: d.connected !== false,
                client_os: d.client_os,
            }));
        if (!seeded.some(c => c.device_id === preselectedDeviceId)) return false;
        this.clients = seeded;
        return true;
    }

    _setNewSessionHandoffStatus(loading, text = '') {
        if (this._nsCreatingActive) return;
        const statusBox = document.getElementById('newSessionStatus');
        const statusText = document.getElementById('newSessionStatusText');
        if (!statusBox || !statusText) return;
        if (loading && text) {
            statusText.textContent = text;
            statusBox.hidden = false;
        } else {
            statusText.textContent = '';
            statusBox.hidden = true;
        }
    }

    async openNewSessionDialog(preselectedDeviceId = '', { anchor, origin, sessionKind = 'acp', agentId = '', groupName = '', handoff, agentHandoff } = {}) {
        const blocked = preselectedDeviceId ? this._cachedSessionReason?.(preselectedDeviceId)
            : this._newSessionOfflineReason?.();
        if (blocked) return this.showToast(blocked, 3500);
        const split = this._splitView;
        const slot = split ? await this._splitReserveCreateSlot(split, origin, anchor) : null;
        if (split && !slot) return;
        preselectedDeviceId = String(preselectedDeviceId || '').trim();
        const explicitDevicePreselected = Boolean(preselectedDeviceId);
        if (!preselectedDeviceId && this.currentSessionId) {
            const current = this.sessions?.find(item => item.id === this.currentSessionId);
            preselectedDeviceId = String(current?.device_id || '').trim();
        }
        const modal = document.getElementById('newSessionModal');
        const generation = (this._newSessionDialogGen || 0) + 1;
        this._newSessionDialogGen = generation;
        this._closeNsCwdBrowser?.();
        this._resetNsAcpResume?.();
        this._setNewSessionCreatingUi?.(false);
        document.getElementById('newSessionError').style.display = 'none';
        const searchInput = document.getElementById('newDeviceSearch');
        if (searchInput) searchInput.value = '';
        this._setNewSessionSortMode('recent');
        this._closeNewSessionSortMenu();
        const warmSeeded = this._seedNewSessionClientsFromDevices(preselectedDeviceId);
        let bgFetchClients = null;
        if (warmSeeded) {
            bgFetchClients = Promise.resolve(this.fetchClients(generation)).catch(() => {});
        } else {
            await this.fetchClients(generation);
            if (this._newSessionDialogGen !== generation
                || (split && (this._splitView !== split || split.createSlot !== slot))) return;
        }

        for (const id of ['newArgs', 'newCwd', 'newName', 'newAcpCwd', 'newAcpInitialPrompt']) {
            const input = document.getElementById(id);
            if (input) input.value = '';
        }
        this._nsUserEditedName = false;
        this._nsUserEditedPrompt = false;
        this._nsUserEditedGroup = Boolean(groupName);
        document.getElementById('newGroupName').value = groupName;
        this._nsUserPickedPermMode = '';
        this._nsCwdShowHidden = false;
        this._nsAgentHandoff = agentHandoff || null;
        this._nsExplicitAgentId = String(agentId || '').trim();
        const agentInput = document.getElementById('newAcpAgentId');
        if (agentInput) agentInput.value = this._nsExplicitAgentId;
        this._newSessionAutoFill = null;
        this._nsLastDeviceId = null;
        const matchedPreselected = this.renderNewSessionConnections(preselectedDeviceId);
        this._setNewSessionKind(sessionKind);
        if (handoff) {
            const provider = document.getElementById('newAcpProvider');
            if (!matchedPreselected || this._selectedNewSessionDeviceId() !== preselectedDeviceId
                || document.getElementById('newAcpAgentSelect').value !== 'codex'
                || !Array.from(provider.options).some(opt => opt.value === handoff.providerId && !opt.disabled)) {
                this.closeNewSessionDialog();
                this.showToast(this.t('codex_handoff_unavailable'), 3500);
                return;
            }
            this._nsUserPickedProvider = true;
            provider.value = handoff.providerId;
            this._renderNewSessionAcpProviders(preselectedDeviceId);
            document.getElementById('newAcpCwd').value = handoff.cwd || '';
            document.getElementById('newAcpInitialPrompt').value = handoff.prompt;
            this._autoResizeNewSessionPrompt();
            if (handoff.forkSource?.session_id) {
                this._selectNsAcpResumeItem?.(handoff.forkSource, { closePicker: true });
                if (this._nsAcpResume) {
                    this._nsAcpResume.fork = true;
                    this._renderNsAcpResumeUi?.();
                }
            }
            this._updateAutoAcpSessionName();
        } else if (agentHandoff) {
            if (agentHandoff.cwd) {
                const cwdEl = document.getElementById('newAcpCwd');
                if (cwdEl) cwdEl.value = agentHandoff.cwd;
            }
            const promptEl = document.getElementById('newAcpInitialPrompt');
            if (promptEl) {
                promptEl.value = agentHandoff.prompt || '';
                this._autoResizeNewSessionPrompt(promptEl);
            }
            this._updateAutoAcpSessionName({ force: true });
            if (agentHandoff.infoPromise) {
                this._setNewSessionHandoffStatus(true, this.t('session_handoff_loading_info'));
                Promise.resolve(agentHandoff.infoPromise).then((remoteInfo) => {
                    if (this._newSessionDialogGen !== generation || this._nsAgentHandoff !== agentHandoff) return;
                    if (remoteInfo) {
                        const nextAgentId = String(remoteInfo.agent_id || agentHandoff.sourceAgentId || '').trim();
                        const nextAgentName = String(remoteInfo.agent_name || agentHandoff.sourceAgentName || nextAgentId).trim();
                        const nextSourceName = String(remoteInfo.name || agentHandoff.sourceName || '').trim();
                        const nextCwd = String(remoteInfo.cwd || agentHandoff.cwd || '').trim();
                        const nextAgentSid = String(remoteInfo.acp_session_id || agentHandoff.agentSessionId || '').trim();
                        const nextAgentFile = String(remoteInfo.agent_session_file || '').trim();
                        const nextOmtFile = String(remoteInfo.omt_history_file || '').trim();
                        const nextPrompt = this._buildAgentHandoffPrompt({
                            sourceAgentId: nextAgentId,
                            sourceAgentName: nextAgentName,
                            sourceName: nextSourceName,
                            cwd: nextCwd,
                            agentSessionId: nextAgentSid,
                            agentSessionFile: nextAgentFile,
                            omtHistoryFile: nextOmtFile,
                        });
                        agentHandoff.sourceAgentId = nextAgentId;
                        agentHandoff.sourceAgentName = nextAgentName;
                        agentHandoff.sourceName = nextSourceName || this._acpDirBasename(nextCwd);
                        agentHandoff.cwd = nextCwd;
                        agentHandoff.agentSessionId = nextAgentSid;
                        agentHandoff.prompt = nextPrompt;
                        const cwdInput = document.getElementById('newAcpCwd');
                        if (cwdInput && !cwdInput.value && nextCwd) cwdInput.value = nextCwd;
                        const pEl = document.getElementById('newAcpInitialPrompt');
                        if (pEl && !this._nsUserEditedPrompt) {
                            pEl.value = nextPrompt;
                            this._autoResizeNewSessionPrompt(pEl);
                        }
                        if (!this._nsUserEditedName) this._updateAutoAcpSessionName({ force: true });
                    }
                    this._setNewSessionHandoffStatus(false);
                }).catch(() => {
                    if (this._newSessionDialogGen === generation) this._setNewSessionHandoffStatus(false);
                });
            }
        }

        const datalist = document.getElementById('groupNameList');
        const existingGroups = this._getGroupNames().filter(g => g !== '');
        datalist.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(existingGroups.map(g => `<option value="${this.escAttr(g)}">`).join(''));
        const placement = document.getElementById('newSessionSplitPlacement');
        if (placement) {
            placement.hidden = !slot;
            placement.textContent = slot ? this.t('split_cell_location', this._splitCellLabel(slot)) : '';
            modal.classList.toggle('split-create-session', !!slot);
            modal.setAttribute('aria-labelledby', slot ? 'newSessionSplitHeading' : 'newSessionRegularHeading');
        }
        const startOnParams = explicitDevicePreselected && matchedPreselected;
        modal.style.display = 'flex';
        this._setNewSessionMobileStep(startOnParams ? 'params' : 'device');
        document.body.classList.add('omt-new-session-open');
        this._wireNewSessionDialog(modal);
        this._autoResizeNewSessionPrompt();
        if (typeof requestAnimationFrame === 'function') {
            requestAnimationFrame(() => this._autoResizeNewSessionPrompt());
        }
        if (bgFetchClients) {
            void bgFetchClients.then(() => {
                if (this._newSessionDialogGen !== generation || this._nsCreatingActive
                    || typeof document === 'undefined' || !document
                    || !modal?.isConnected || modal.style.display === 'none') return;
                const currentVal = document.getElementById('newDeviceId')?.value || '';
                this.renderNewSessionConnections();
                if (currentVal && document.getElementById('newDeviceId') && !document.getElementById('newDeviceId').value) {
                    this.renderNewSessionConnections(preselectedDeviceId);
                }
            }).catch(() => {});
        }
        if (!this._isCompactDeviceDetailView()) document.getElementById('newName')?.focus({ preventScroll: true });
        else if (startOnParams) modal.querySelector('.ns-kind-tab.active')?.focus({ preventScroll: true });
    }

    _wireNewSessionDialog(modal) {
        this._newSessionEscUnreg?.();
        this._newSessionEscUnreg = this._registerPopupEscape?.(modal, () => {
            if (document.getElementById('newDeviceSortMenu')?.hidden === false) {
                this._closeNewSessionSortMenu();
                document.getElementById('newDeviceSort')?.focus();
            } else if (this._hasOpenRecentCwdDropdown?.()) {
                this._closeRecentCwdDropdowns();
            } else if (this._nsCwdBrowser) {
                this._closeNsCwdBrowser();
            } else {
                this.closeNewSessionDialog();
            }
        });
        this._newSessionUntrap?.();
        this._newSessionUntrap = this._trapModalFocus?.(modal);
        if (modal._omtWired) return;
        modal._omtWired = true;
        const editGroup = () => { this._nsUserEditedGroup = true; };
        const groupInput = modal.querySelector('#newGroupName');
        groupInput?.addEventListener('input', editGroup);
        groupInput?.addEventListener('change', editGroup);
        modal.querySelector('#newAcpInitialPrompt')?.addEventListener('input', (ev) => {
            this._nsUserEditedPrompt = true;
            this._autoResizeNewSessionPrompt(ev.currentTarget);
        });
        for (const input of modal.querySelectorAll('.ns-cwd-input-box > input')) {
            const menu = document.getElementById(input.getAttribute('aria-controls'));
            input.addEventListener('click', () => {
                if (!window.matchMedia?.('(pointer: coarse)').matches) {
                    this._openRecentCwdDropdown(input.id, menu.id);
                }
            });
            input.addEventListener('input', event => {
                if (!event.isComposing) this._suggestCwdPaths(input, menu, event.inputType === 'insertText');
            });
            input.addEventListener('keydown', event => {
                if (event.isComposing || event.shiftKey || event.ctrlKey || event.metaKey || event.altKey) return;
                if (event.key === 'Escape' && this._nsCwdSuggestTimer && menu.hidden) {
                    event.preventDefault();
                    this._closeRecentCwdDropdowns();
                    return;
                }
                if (menu.hidden && event.key === 'ArrowDown') this._openRecentCwdDropdown(input.id, menu.id);
                if (menu.hidden) return;
                const items = [...menu.children];
                const i = items.findIndex(item => item.classList.contains('is-active'));
                if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
                    event.preventDefault();
                    const next = event.key === 'ArrowDown' ? (i + 1) % items.length
                        : (i <= 0 ? items.length : i) - 1;
                    this._highlightCwdOption(input, menu, next);
                    items[next].scrollIntoView?.({ block: 'nearest' });
                } else if ((event.key === 'Enter' && i >= 0) || event.key === 'Tab'
                    || (event.key === 'ArrowRight' && input.selectionStart === input.value.length)) {
                    const choice = items[Math.max(i, 0)];
                    if (i < 0 || (event.key !== 'Enter' && choice.dataset.argPath === input.value
                        && input.selectionStart === input.selectionEnd)) return;
                    event.preventDefault();
                    choice.click();
                }
            });
        }
        let lastCompositionEnd = 0;
        modal.addEventListener('compositionend', () => {
            lastCompositionEnd = Date.now();
        });
        modal.addEventListener('keydown', (event) => {
            if ((event.ctrlKey || event.metaKey)
                && (event.key === 'k' || event.key === 'K')) {
                event.preventDefault();
                if (this._newSessionUsesSteps()) this._setNewSessionMobileStep('device');
                const search = document.getElementById('newDeviceSearch');
                if (search) { search.focus(); search.select?.(); }
                return;
            }
            if (event.defaultPrevented || event.isComposing || event.keyCode === 229) return;
            if (lastCompositionEnd && Date.now() - lastCompositionEnd < 100) return;
            if (this._nsCwdBrowser && event.target.closest('#newCwdBrowserPanel')) {
                this._handleCwdBrowserKey(event);
                return;
            }
            if (event.key !== 'Enter' || event.target.closest?.('button, summary, textarea, select') || this._nsCwdBrowser) return;
            if (this._newSessionUsesSteps() && modal.dataset.mobileStep === 'device') {
                event.preventDefault();
                const next = modal.querySelector('[data-new-session-next]');
                if (next && !next.disabled) this._nextNewSessionStep(true);
                return;
            }
            const createBtn = modal.querySelector('[data-new-session-create]');
            if (!createBtn || createBtn.disabled) return;
            event.preventDefault();
            this.createSession(createBtn);
        });
        const closeSort = event => {
            if (!event.target.closest?.('.new-session-sort')) this._closeNewSessionSortMenu();
            if (!event.target.closest?.('.ns-cwd-picker-wrap')) this._closeRecentCwdDropdowns?.();
        };
        modal.addEventListener('click', closeSort);
        modal.addEventListener('focusin', closeSort);
        const narrow = window.matchMedia?.('(max-width: 640px)');
        const onResize = () => {
            if (modal.style.display !== 'none') this._setNewSessionMobileStep(modal.dataset.mobileStep);
        };
        if (narrow?.addEventListener) narrow.addEventListener('change', onResize);
        else narrow?.addListener?.(onResize);
    }

    renderNewSessionConnections(preselectedDeviceId = null) {
        const connList = document.getElementById('newConnectionList');
        const hiddenInput = document.getElementById('newDeviceId');
        if (!connList || !hiddenInput) return false;
        const initial = preselectedDeviceId !== null;
        const rows = this._filteredSortedNewSessionDevices();
        if (!rows.length) {
            const empty = document.createElement('div');
            empty.className = 'new-session-empty';
            empty.textContent = this.t(this.clients?.length ? 'devices_no_matches' : 'devices_empty');
            connList.replaceChildren(empty);
            hiddenInput.value = '';
            this._syncNewSessionDeviceExtras(null, initial);
            if (initial) this._applyNewSessionDeviceDefaults(null);
            return false;
        }

        const previous = hiddenInput.value;
        const selectedValue = preselectedDeviceId ? this._preferredNewSessionConnectionValue(preselectedDeviceId)
            : rows.some(c => this._newSessionConnectionValue(c) === previous)
                ? previous : this._newSessionConnectionValue(rows[0]);

        const renderDevice = (c) => {
            const val = this._newSessionConnectionValue(c);
            const state = this._newSessionTrustState(c.device_id);
            const label = this._newSessionDeviceLabel(c) + (state ? ' · ' + this.t(state) : '');
            const os = c.client_os || '';
            const title = this.escAttr(this._newSessionDeviceDetails(c) + (state ? ' · ' + this.t(state) : ''));
            const group = this.escAttr(this._sessionDefaultGroupName(c));
            return `<button type="button" class="conn-item${val === selectedValue ? ' selected' : ''}" role="option" aria-selected="${val === selectedValue}" tabindex="4" data-val="${this.escAttr(val)}" data-os="${this.escAttr(os)}" data-group="${group}" data-act="conn-item" title="${title}" aria-label="${title}" aria-expanded="false">
                <span class="conn-summary">${this._newSessionOsIcon(c)}<span class="conn-name">${this.escHtml(label)}</span></span>
            </button>`;
        };
        const ui = this._deviceUiPrefs();
        const groups = new Map();
        for (const row of rows) {
            const group = this._deviceGroupOf({ ...row, id: row.device_id }, ui);
            if (!groups.has(group)) groups.set(group, []);
            groups.get(group).push(row);
        }
        const markup = [...groups.keys()]
            .sort((a, b) => this._deviceGroupOrderSort(a, b, ui.groupOrder))
            .map(group => {
                const items = groups.get(group).map(renderDevice).join('');
                if (!group && groups.size === 1) return items;
                const label = group || this.t('default_group');
                return `<div class="conn-profile" role="group" aria-label="${this.escAttr(label)}">
                    <div class="conn-profile-label">${this.escHtml(label)}</div>
                    ${items}
                </div>`;
            }).join('');
        connList.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(markup);
        const selected = connList.querySelector('.conn-item.selected');
        hiddenInput.value = selected?.dataset.val || '';
        this._syncNewSessionDeviceExtras(selected, initial);
        this._applyNewSessionDeviceDefaults(selected);
        if (preselectedDeviceId && selected) this._toggleNewSessionDeviceDetails(selected);
        return Boolean(selected);
    }

    _preferredNewSessionConnectionValue(deviceId) {
        const target = String(deviceId || '').trim();
        if (!target) return '';
        const matches = (this.clients || []).filter(row => String(row.device_id || '').trim() === target);
        if (matches.length === 0) return '';
        matches.sort((a, b) => {
            const timeDiff = this._newSessionDeviceFreshnessTimestamp(b) - this._newSessionDeviceFreshnessTimestamp(a);
            if (timeDiff !== 0) return timeDiff;
            const bCreated = this._newSessionDeviceCreatedTimestamp(b);
            const aCreated = this._newSessionDeviceCreatedTimestamp(a);
            if (bCreated !== aCreated) return bCreated - aCreated;
            return this._newSessionConnectionValue(a).localeCompare(this._newSessionConnectionValue(b));
        });
        return this._newSessionConnectionValue(matches[0]);
    }

    _newSessionDeviceFreshnessTimestamp(row) {
        const parsed = Date.parse(row?.last_seen_at || '');
        return Number.isFinite(parsed) ? parsed : 0;
    }

    _newSessionDeviceCreatedTimestamp(row) {
        const parsed = Date.parse(row?.created_at || '');
        return Number.isFinite(parsed) ? parsed : 0;
    }

    _filteredSortedNewSessionDevices() {
        const query = (document.getElementById('newDeviceSearch')?.value || '').trim().toLowerCase();
        const sortMode = this._newSessionSortMode();
        const recent = this._readNewSessionRecentDevices();
        const rows = (this.clients || []).filter(c => {
            if (!query) return true;
            return this._newSessionSearchText(c).includes(query);
        });
        rows.sort((a, b) => {
            const aName = this._newSessionDeviceLabel(a).toLowerCase();
            const bName = this._newSessionDeviceLabel(b).toLowerCase();
            if (sortMode === 'name_asc') return aName.localeCompare(bName);
            if (sortMode === 'name_desc') return bName.localeCompare(aName);
            const aRecent = recent[this._newSessionConnectionValue(a)] || 0;
            const bRecent = recent[this._newSessionConnectionValue(b)] || 0;
            if (aRecent !== bRecent) return bRecent - aRecent;
            return aName.localeCompare(bName);
        });
        return rows;
    }

    _newSessionConnectionValue(row) {
        return (row.device_id || '') + ':' + (row.client_key || '');
    }

    _newSessionTrustState(id) {
        if (this._catalogNeedsAuthorization?.has(id)) return 'device_state_needs_authorization';
        if (this._untrustedCatalogDeviceIds?.has(id) || this._isDeviceTofuRejected?.(id)) return 'device_state_untrusted';
        return '';
    }

    _newSessionDeviceLabel(row) {
        return this._sessionDeviceName(row) || row.device_id?.substring(0, 8) || 'Unnamed';
    }

    _newSessionProfileLabel(row) {
        if (row.profile_name) return row.profile_name;
        if (this._shellInfo?.profile?.name) return this._shellInfo.profile.name;
        if (this._shellInfo?.mobile_workspace_accounts && this._serverUrl) {
            const name = localStorage.getItem('omt_legacy_profile_name');
            if (name) return name;
        }
        if (this._serverUrl) return new URL(this._serverUrl).host;
        return this.t('add_device_direct');
    }

    _newSessionOsKind(row) {
        const icons = (typeof window !== 'undefined' && window.__omtOsIcons) || null;
        return icons ? icons.omtOsKind(row && row.client_os) : 'unknown';
    }

    _newSessionOsIcon(row) {
        const icons = (typeof window !== 'undefined' && window.__omtOsIcons) || null;
        if (!icons) return '';
        const kind = this._newSessionOsKind(row);
        const labelKeys = {
            windows: 'new_session_os_windows',
            mac: 'new_session_os_mac',
            linux: 'new_session_os_linux',
            unknown: 'new_session_os_unknown',
        };
        const fallbackLabels = {
            windows: 'Windows',
            mac: 'macOS',
            linux: 'Linux',
            unknown: 'Unknown operating system',
        };
        const label = typeof this.t === 'function' ? this.t(labelKeys[kind]) : fallbackLabels[kind];
        return icons.omtOsIconSvg(kind, this.escAttr(label));
    }

    _newSessionDeviceDetailPairs(row) {
        if (!row) return [];
        const pairs = [];
        const add = (label, value, mono = false) => {
            const clean = String(value ?? '').trim();
            if (!clean || clean === '-') return;
            pairs.push({ label, value: clean, mono });
        };
        add('Account', row.profile_name);
        add('Device ID', row.device_id, true);
        add('OS', row.client_os);
        add('Version', row.client_version, true);
        if (row.created_at) {
            const dt = new Date(row.created_at);
            if (!Number.isNaN(dt.getTime())) add('Registered', dt.toLocaleString());
        }
        if (row.last_seen_at) {
            const dt = new Date(row.last_seen_at);
            if (!Number.isNaN(dt.getTime())) add('Last seen', dt.toLocaleString());
        }
        add('IP', row.registered_ip, true);
        add('Remote', row.remote_addr, true);
        return pairs;
    }

    _newSessionDeviceDetails(row) {
        const label = this._newSessionDeviceLabel(row);
        const lines = ['Name: ' + label];
        for (const p of this._newSessionDeviceDetailPairs(row)) {
            lines.push(`${p.label}: ${p.value}`);
        }
        return lines.join('\n');
    }

    _newSessionSearchText(row) {
        return [
            this._newSessionDeviceLabel(row),
            row.profile_name,
            this._deviceGroupOf({ ...row, id: row.device_id }),
            row.device_id,
            row.client_key,
            row.client_os,
            row.client_version,
            row.registered_ip,
            row.remote_addr,
            row.created_at,
            row.last_seen_at,
            this._newSessionDeviceDetails(row),
        ].filter(Boolean).join(' ').toLowerCase();
    }

    _readNewSessionRecentDevices() {
        try {
            const parsed = JSON.parse(localStorage.getItem('omt_recent_terminal_devices') || '{}');
            return parsed && typeof parsed === 'object' ? parsed : {};
        } catch {
            return {};
        }
    }

    _rememberNewSessionDevice(value) {
        if (!value) return;
        const recent = this._readNewSessionRecentDevices();
        recent[value] = Date.now();
        localStorage.setItem('omt_recent_terminal_devices', JSON.stringify(recent));
    }

    _applyNewSessionDeviceDefaults(el) {
        const autoFill = this._newSessionAutoFill ||= {};
        const deviceId = el?.dataset.val?.split(':')[0] || '';
        const defaults = this._resolveNewSessionDefaults({ client_os: el?.dataset.os || '' }, deviceId);
        const { cmd, args, cwd } = defaults;
        const acpDefaultCwd = this.getDeviceAcpDefaultCwd?.(deviceId) || '';
        const fields = {
            newCmd: cmd,
            newArgs: args,
            newCwd: cwd,
            newAcpCwd: acpDefaultCwd,
            newGroupName: el?.dataset.group || deviceId,
        };
        for (const [id, value] of Object.entries(fields)) {
            const input = document.getElementById(id);
            if (!input || (id === 'newGroupName' && this._nsUserEditedGroup)
                || (Object.hasOwn(autoFill, id) && input.value !== autoFill[id])) continue;
            input.value = value;
            autoFill[id] = value;
        }
        const name = document.getElementById('newName');
        if (name) {
            name.dataset.origPlaceholder ??= name.placeholder;
            name.placeholder = this._defaultSessionName(cmd, defaults) || name.dataset.origPlaceholder;
        }
    }

    _sessionDefaultGroupName(client) {
        return this._sessionDeviceName(client) || client?.device_id || '';
    }

    _newSessionUsesSteps() {
        return window.matchMedia?.('(max-width: 640px)')?.matches ?? Boolean(this.isMobile);
    }

    _setNewSessionMobileStep(step) {
        const modal = document.getElementById('newSessionModal');
        if (!modal) return;
        const params = step === 'params';
        modal.dataset.mobileStep = params ? 'params' : 'device';
        const paramsPanel = modal.querySelector('.new-session-parameters');
        if (paramsPanel) paramsPanel.scrollTop = 0;
        this._closeNewSessionSortMenu();
        if (!params && this._nsCwdBrowser) this._closeNsCwdBrowser();
        const next = modal.querySelector('[data-new-session-next]');
        if (next) {
            next.hidden = params || !this._newSessionUsesSteps();
            next.disabled = !this._selectedNewSessionDeviceId();
        }
        if (params) {
            this._autoResizeNewSessionPrompt();
            if (typeof requestAnimationFrame === 'function') {
                requestAnimationFrame(() => this._autoResizeNewSessionPrompt());
            }
        }
    }

    _autoResizeNewSessionPrompt(el = null) {
        const textarea = el || document.getElementById('newAcpInitialPrompt');
        if (!textarea) return;
        const maxLines = 10;
        const minLines = 2;
        const cs = typeof window !== 'undefined' && typeof window.getComputedStyle === 'function'
            ? window.getComputedStyle(textarea)
            : null;
        const fontSize = parseFloat(cs?.fontSize) || 14;
        const parsedLineHeight = parseFloat(cs?.lineHeight);
        const lineHeight = Number.isFinite(parsedLineHeight) && parsedLineHeight > 0
            ? parsedLineHeight
            : Math.round(fontSize * 1.45);
        const padY = (parseFloat(cs?.paddingTop) || 8) + (parseFloat(cs?.paddingBottom) || 8);
        const borderY = (parseFloat(cs?.borderTopWidth) || 1) + (parseFloat(cs?.borderBottomWidth) || 1);
        const minHeight = Math.ceil(lineHeight * minLines + padY + borderY);
        const maxHeight = Math.ceil(lineHeight * maxLines + padY + borderY);

        textarea.style.height = 'auto';
        const rawScroll = textarea.scrollHeight || 0;
        const estimatedLines = Math.max(minLines, String(textarea.value || '').split('\n').length);
        const naturalHeight = rawScroll > 0
            ? rawScroll + borderY
            : Math.ceil(lineHeight * estimatedLines + padY + borderY);
        const nextHeight = Math.max(minHeight, Math.min(naturalHeight, maxHeight));
        textarea.style.height = `${nextHeight}px`;
        textarea.style.overflowY = naturalHeight > maxHeight ? 'auto' : 'hidden';
    }

    _nextNewSessionStep(keyboard) {
        if (!this._selectedNewSessionDeviceId()) {
            this.showModalError(this.t('new_session_required'));
            return;
        }
        const error = document.getElementById('newSessionError');
        if (error) error.style.display = 'none';
        this._setNewSessionMobileStep('params');
        if (keyboard) document.getElementById('newName')?.focus();
        else document.querySelector('#newSessionModal .ns-kind-tab.active')?.focus({ preventScroll: true });
    }

    _getDeviceLastAcpAgent(deviceId) {
        if (!deviceId) return '';
        try {
            const map = JSON.parse(localStorage.getItem('omt_device_last_acp_agent_v1') || '{}');
            return typeof map?.[deviceId] === 'string' ? map[deviceId].trim() : '';
        } catch (_) {
            return '';
        }
    }

    _setDeviceLastAcpAgent(deviceId, agentId) {
        const clean = String(agentId || '').trim();
        if (!deviceId || !clean) return;
        try {
            const map = JSON.parse(localStorage.getItem('omt_device_last_acp_agent_v1') || '{}') || {};
            map[deviceId] = clean;
            localStorage.setItem('omt_device_last_acp_agent_v1', JSON.stringify(map));
        } catch (_) {}
    }

    _acpDirBasename(rawCwd) {
        const trimmed = String(rawCwd || '').trim();
        if (!trimmed || trimmed === '~') return '~';
        const stripped = trimmed.replace(/[\\/]+$/, '');
        if (!stripped) return '/';
        const parts = stripped.split(/[\\/]/).filter(Boolean);
        return parts.length ? parts[parts.length - 1] : '/';
    }

    _updateAutoAcpSessionName({ force = false } = {}) {
        const kind = document.getElementById('newSessionKind')?.value;
        const nameEl = document.getElementById('newName');
        if (!nameEl) return;
        if (kind !== 'acp') {
            if (!this._nsUserEditedName && this._nsLastAutoAcpName && nameEl.value === this._nsLastAutoAcpName) {
                nameEl.value = '';
                this._nsLastAutoAcpName = '';
            }
            return;
        }
        if (this._nsUserEditedName && !force) return;
        const agentId = (document.getElementById('newAcpAgentSelect')?.value
            || document.getElementById('newAcpAgentId')?.value || '').trim();
        if (!agentId) return;
        const selectedTitle = this._nsAcpResume?.selected
            ? this._sanitizeHistoricalSessionTitle(this._nsAcpResume.selected.title)
            : '';
        let autoName;
        if (selectedTitle) {
            const chars = Array.from(selectedTitle);
            autoName = chars.length > 64 ? `${chars.slice(0, 63).join('')}…` : selectedTitle;
        } else if (this._nsAgentHandoff?.sourceName) {
            const suffix = this._handoffAgentSuffix(agentId);
            const base = String(this._nsAgentHandoff.sourceName).trim()
                || this._acpDirBasename(document.getElementById('newAcpCwd')?.value || '');
            const candidate = base.toLowerCase().endsWith(`-${suffix}`) ? base : `${base}-${suffix}`;
            const chars = Array.from(candidate);
            autoName = chars.length > 64 ? `${chars.slice(0, 63).join('')}…` : candidate;
        } else {
            const cwd = document.getElementById('newAcpCwd')?.value || '';
            autoName = this._acpDirBasename(cwd);
        }
        nameEl.value = autoName;
        this._nsLastAutoAcpName = autoName;
    }

    _bindNewSessionAutoNameInputs() {
        const nameEl = document.getElementById('newName');
        if (nameEl && !nameEl.dataset.acpAutoNameBound) {
            nameEl.dataset.acpAutoNameBound = '1';
            nameEl.addEventListener('input', () => {
                const val = nameEl.value;
                this._nsUserEditedName = val.trim() !== '' && val !== this._nsLastAutoAcpName;
            });
        }
        const acpCwd = document.getElementById('newAcpCwd');
        if (acpCwd && !acpCwd.dataset.acpAutoNameBound) {
            acpCwd.dataset.acpAutoNameBound = '1';
            acpCwd.addEventListener('input', () => this._updateAutoAcpSessionName());
        }
        const agentSel = document.getElementById('newAcpAgentSelect');
        if (agentSel && !agentSel.dataset.acpAgentBound) {
            agentSel.dataset.acpAgentBound = '1';
            agentSel.addEventListener('change', () => this._selectNewAcpAgent(agentSel));
        }
        const permSel = document.getElementById('newAcpPermissionMode');
        if (permSel && !permSel.dataset.acpPermBound) {
            permSel.dataset.acpPermBound = '1';
            permSel.addEventListener('change', () => {
                const val = (permSel.value || '').trim();
                if (val === 'ask' || val === 'auto_edit' || val === 'yolo') {
                    this._nsUserPickedPermMode = val;
                }
            });
        }
        const provSel = document.getElementById('newAcpProvider');
        if (provSel && !provSel.dataset.acpProvBound) {
            provSel.dataset.acpProvBound = '1';
            provSel.addEventListener('change', () => {
                this._nsUserPickedProvider = true;
            });
        }
    }

    _renderNewSessionAcpPermMode(deviceId, { preserveExplicit = false } = {}) {
        const select = document.getElementById('newAcpPermissionMode');
        const field = document.getElementById('newAcpPermField');
        if (!select) return;
        const tr = (k, fb) => (typeof this.t === 'function' ? this.t(k) : fb);
        const eff = (preserveExplicit && this._nsUserPickedPermMode)
            || this.getEffectiveDeviceAcpPermissionMode?.(deviceId)
            || 'ask';
        const options = [
            { value: 'ask', label: tr('acp_perm_mode_ask', 'Ask every time') },
            { value: 'auto_edit', label: tr('acp_perm_mode_auto_edit', 'Auto-edit (workspace files)') },
            { value: 'yolo', label: tr('acp_perm_mode_yolo', 'Full auto (YOLO)') },
        ];
        select.textContent = '';
        for (const o of options) {
            const opt = document.createElement('option');
            opt.value = o.value;
            opt.textContent = o.label;
            select.appendChild(opt);
        }
        select.value = options.some(o => o.value === eff) ? eff : 'ask';
        window.__omtDropdowns?.mountOmtDropdownsIn?.(field || select.parentElement);
    }

    _loadDeviceRecentCwds(deviceId) {
        if (!deviceId) return [];
        try {
            const map = JSON.parse(localStorage.getItem('omt_recent_cwds') || '{}');
            return Array.isArray(map?.[deviceId]) ? map[deviceId].filter(p => typeof p === 'string' && p.trim()) : [];
        } catch (_) {
            return [];
        }
    }

    _rememberDeviceRecentCwd(deviceId, cwd) {
        const clean = String(cwd || '').trim();
        if (!deviceId || !clean) return;
        try {
            const map = JSON.parse(localStorage.getItem('omt_recent_cwds') || '{}') || {};
            const prev = Array.isArray(map[deviceId]) ? map[deviceId] : [];
            map[deviceId] = [clean, ...prev.filter(p => p !== clean)].slice(0, 8);
            localStorage.setItem('omt_recent_cwds', JSON.stringify(map));
        } catch (_) {}
    }

    _hasOpenRecentCwdDropdown() {
        return ['newAcpRecentCwds', 'newTermRecentCwds'].some((id) => {
            const box = document.getElementById(id);
            return Boolean(box && !box.hidden);
        });
    }

    _closeRecentCwdDropdowns() {
        clearTimeout(this._nsCwdSuggestTimer);
        this._nsCwdSuggestTimer = null;
        for (const input of document.querySelectorAll('.ns-cwd-input-box > input')) {
            input.setAttribute('aria-expanded', 'false');
            input.removeAttribute('aria-activedescendant');
        }
        for (const [menuId, btnId] of [
            ['newAcpRecentCwds', 'newAcpRecentCwdBtn'],
            ['newTermRecentCwds', 'newTermRecentCwdBtn'],
        ]) {
            const box = document.getElementById(menuId);
            if (box) box.hidden = true;
            const btn = document.getElementById(btnId);
            if (btn) btn.setAttribute('aria-expanded', 'false');
        }
    }

    _toggleRecentCwdDropdown(inputId, menuId) {
        const box = document.getElementById(menuId);
        if (!box) return;
        const wasOpen = !box.hidden;
        this._closeRecentCwdDropdowns();
        if (wasOpen) return;
        this._openRecentCwdDropdown(inputId, menuId);
    }

    _openRecentCwdDropdown(inputId, menuId) {
        this._closeRecentCwdDropdowns();
        const input = document.getElementById(inputId);
        const menu = document.getElementById(menuId);
        const paths = this._loadDeviceRecentCwds(this._selectedNewSessionDeviceId());
        if (input && menu) this._showCwdOptions(input, menu, paths);
    }

    _highlightCwdOption(input, menu, index) {
        [...menu.children].forEach((item, i) => {
            item.classList.toggle('is-active', i === index);
            item.setAttribute('aria-selected', String(i === index));
        });
        if (index < 0) input.removeAttribute('aria-activedescendant');
        else input.setAttribute('aria-activedescendant', menu.children[index].id);
    }

    _showCwdOptions(input, menu, paths, completing = false) {
        this._fillCwdOptions(menu, input.id, paths);
        menu.hidden = !paths.length;
        input.setAttribute('aria-expanded', String(!menu.hidden));
        const btn = document.getElementById(menu.id === 'newAcpRecentCwds' ? 'newAcpRecentCwdBtn' : 'newTermRecentCwdBtn');
        btn?.setAttribute('aria-expanded', String(!menu.hidden));
        if (!paths.length) return;
        this._highlightCwdOption(input, menu, completing ? 0 : paths.indexOf(input.value));
        const panel = input.closest('.new-session-parameters')?.getBoundingClientRect();
        if (panel?.height) {
            const rect = input.getBoundingClientRect();
            const below = panel.bottom - rect.bottom;
            const above = rect.top - panel.top;
            const up = below < 208 && above > below;
            menu.classList.toggle('opens-up', up);
            menu.style.maxHeight = Math.min(200, Math.max(40, (up ? above : below) - 8)) + 'px';
        }
    }

    _suggestCwdPaths(input, menu, typing) {
        this._closeRecentCwdDropdowns();
        const deviceId = this._selectedNewSessionDeviceId();
        const prefix = input.value;
        const recent = this._loadDeviceRecentCwds(deviceId).filter(path => path.startsWith(prefix));
        this._showCwdOptions(input, menu, recent, !!prefix);
        const split = Math.max(prefix.lastIndexOf('/'), prefix.lastIndexOf('\\')) + 1;
        const complete = paths => {
            if (!typing || paths.length !== 1 || prefix.length <= split || paths[0] === prefix
                || document.activeElement !== input || input.selectionStart !== prefix.length
                || input.selectionEnd !== prefix.length || window.matchMedia?.('(pointer: coarse)').matches) return;
            // Keep the suffix selected so another keystroke replaces it, and
            // deletion, paste and IME composition never re-insert it.
            input.value = paths[0];
            input.setSelectionRange(prefix.length, paths[0].length);
            this._updateAutoAcpSessionName();
        };
        if (!split || this._newSessionTrustState(deviceId) || !this._deviceViewerTarget?.(deviceId)) {
            complete(recent);
            return;
        }
        const parent = prefix.slice(0, split);
        const timer = this._nsCwdSuggestTimer = setTimeout(async () => {
            try {
                const listing = await this._listDeviceDirectory(deviceId, parent);
                if (this._nsCwdSuggestTimer !== timer || input.value !== prefix
                    || this._selectedNewSessionDeviceId() !== deviceId) return;
                const paths = new Set(recent);
                for (const entry of listing.entries || []) {
                    if (!entry.is_dir || !entry.name.startsWith(prefix.slice(split))) continue;
                    if (entry.name.startsWith('.') && !prefix.slice(split).startsWith('.')) continue;
                    paths.add(parent + entry.name);
                    if (paths.size >= 24) break;
                }
                const candidates = [...paths];
                this._showCwdOptions(input, menu, candidates, true);
                complete(candidates);
            } catch (_) {
                // History remains usable when directory listing is unavailable.
            } finally {
                if (this._nsCwdSuggestTimer === timer) this._nsCwdSuggestTimer = null;
            }
        }, 240);
    }

    _fillCwdOptions(box, inputId, paths) {
        box.replaceChildren();
        for (const dir of paths) {
            const chip = document.createElement('button');
            chip.type = 'button';
            chip.id = box.id + '-' + box.childElementCount;
            chip.tabIndex = -1;
            chip.className = 'ns-recent-cwd-chip';
            chip.setAttribute('role', 'option');
            chip.dataset.act = 'select-ns-recent-cwd';
            chip.dataset.argTarget = inputId;
            chip.dataset.argPath = dir;
            chip.title = dir;
            chip.textContent = dir;
            box.appendChild(chip);
        }
    }

    _renderNewSessionRecentCwds(deviceId) {
        this._closeRecentCwdDropdowns();
        const recent = this._loadDeviceRecentCwds(deviceId);
        for (const [id, btnId] of [
            ['newAcpRecentCwds', 'newAcpRecentCwdBtn'],
            ['newTermRecentCwds', 'newTermRecentCwdBtn'],
        ]) {
            const box = document.getElementById(id);
            const btn = document.getElementById(btnId);
            if (btn) {
                btn.hidden = recent.length === 0;
                btn.setAttribute('aria-expanded', 'false');
                btn.closest('.ns-cwd-input-box')?.classList.toggle('has-recent', recent.length > 0);
            }
            if (!box) continue;
            box.hidden = true;
            this._fillCwdOptions(box, id === 'newAcpRecentCwds' ? 'newAcpCwd' : 'newCwd', recent);
        }
    }

    _llmProviderMatchesAgent(provider, agentId) {
        const agents = Array.isArray(provider?.agents) ? provider.agents : [];
        if (agents.length === 0) return true;
        const norm = String(agentId || '').trim().toLowerCase();
        if (!norm) return true;
        const isClaude = norm === 'claude-code' || norm === 'claude' || norm.startsWith('claude-');
        const isQoder = norm === 'qoder' || norm === 'qodercli' || norm === 'qcoder';
        return agents.some((a) => {
            const al = String(a || '').trim().toLowerCase();
            return al === norm
                || (isClaude && (al === 'claude-code' || al === 'claude'))
                || (isQoder && (al === 'qoder' || al === 'qodercli' || al === 'qcoder'));
        });
    }

    _renderNewSessionAcpProviders(deviceId) {
        const select = document.getElementById('newAcpProvider');
        const field = document.getElementById('newAcpProviderField');
        if (!select) return;
        const tr = (k, fb) => (typeof this.t === 'function' ? this.t(k) : fb);
        const allProviders = (deviceId && this._deviceLlmProviders?.get(deviceId)) || [];
        const activeAgentId = (document.getElementById('newAcpAgentSelect')?.value
            || document.getElementById('newAcpAgentId')?.value
            || this._nsExplicitAgentId || '').trim();
        const providers = allProviders.filter((p) => this._llmProviderMatchesAgent(p, activeAgentId));
        const activeAgentLower = activeAgentId.toLowerCase();
        const requiresModel = ['pi', 'opencode', 'qoder', 'qodercli', 'qcoder'].includes(activeAgentLower);
        const prev = select.value;
        select.textContent = '';
        const defOpt = document.createElement('option');
        defOpt.value = '';
        defOpt.textContent = tr('acp_provider_default', 'Default (device environment)');
        select.appendChild(defOpt);
        for (const p of providers) {
            const opt = document.createElement('option');
            opt.value = p.id;
            const parts = [p.name || p.id];
            const model = String(p.default_model || p.models?.[0]?.id || '').trim();
            if (model) parts.push(model);
            if (requiresModel && !model) {
                opt.disabled = true;
                parts.push(tr('acp_provider_needs_model', 'Set default_model on the device'));
            }
            if (p.max_context_window) parts.push(`${Math.round(p.max_context_window / 1000)}k`);
            opt.textContent = parts.join(' · ');
            select.appendChild(opt);
        }
        const effDefaults = (deviceId && activeAgentId && this.getEffectiveDeviceAcpAgentDefaults)
            ? this.getEffectiveDeviceAcpAgentDefaults(deviceId, activeAgentId)
            : { provider_id: '', model_id: '' };
        const desired = this._nsUserPickedProvider ? prev : (effDefaults.provider_id || '');
        select.value = [...select.options].some(opt => opt.value === desired && !opt.disabled) ? desired : '';
        if (field) field.hidden = providers.length === 0;
        window.__omtDropdowns?.mountOmtDropdownsIn?.(field || select.parentElement);
    }

    _syncNewSessionDeviceExtras(el, initial = false) {
        const deviceId = this._selectedNewSessionDeviceId();
        const prevDeviceId = this._nsLastDeviceId ?? null;
        const deviceChanged = prevDeviceId !== deviceId;
        this._nsLastDeviceId = deviceId;
        const chip = document.getElementById('newSessionSelectedDeviceChip');
        if (chip) {
            chip.textContent = el ? (el.querySelector('.conn-name')?.textContent?.trim() || '') : '';
        }
        if (deviceChanged || !deviceId) {
            this._closeNsCwdBrowser();
            this._resetNsAcpResume?.();
            const acpDefaultCwd = deviceId ? (this.getDeviceAcpDefaultCwd?.(deviceId) || '') : '';
            const termCwdEl = document.getElementById('newCwd');
            if (termCwdEl) termCwdEl.value = '';
            const acpCwdEl = document.getElementById('newAcpCwd');
            if (acpCwdEl) acpCwdEl.value = acpDefaultCwd;
            if (this._newSessionAutoFill) {
                this._newSessionAutoFill.newCwd = '';
                this._newSessionAutoFill.newAcpCwd = acpDefaultCwd;
            }
            this._nsUserPickedPermMode = '';
            this._nsUserPickedProvider = false;
            if (!initial) {
                this._nsExplicitAgentId = '';
                const acpAgentInput = document.getElementById('newAcpAgentId');
                if (acpAgentInput) acpAgentInput.value = '';
            }
            this._renderNewSessionAcpPermMode?.(deviceId);
        }
        const nextBtn = document.querySelector('#newSessionModal [data-new-session-next]');
        if (nextBtn) nextBtn.disabled = !deviceId;
        this._bindNewSessionAutoNameInputs?.();
        this._renderNewSessionRecentCwds(deviceId);
        if (!initial && document.getElementById('newSessionKind')?.value === 'acp') {
            this._renderNewSessionAcpAgents?.();
        }
        this._updateAutoAcpSessionName?.();
    }

    _setNsCwdPathDisplay(pathEl, value) {
        if (!pathEl) return;
        const text = String(value || '');
        if ('value' in pathEl) pathEl.value = text;
        else pathEl.textContent = text;
        pathEl.title = text;
    }

    _getNsCwdPathDisplay(pathEl) {
        if (!pathEl) return '';
        return String(('value' in pathEl ? pathEl.value : pathEl.textContent) || '');
    }

    _setNsCwdMkdirOpen(open) {
        const row = document.getElementById('newCwdBrowserMkdirRow');
        const btn = document.getElementById('newCwdBrowserMkdirBtn');
        const input = document.getElementById('newCwdBrowserMkdirInput');
        if (row) row.hidden = !open;
        if (btn) btn.setAttribute('aria-expanded', open ? 'true' : 'false');
        if (open && input) {
            input.value = '';
            input.focus();
        }
    }

    _normalizeNsCwdPath(raw) {
        const path = String(raw || '').trim();
        if (!/^[a-z]:([\\/]|$)|^\\\\/i.test(path)) return path;
        return path.replace(/\//g, '\\').replace(/^\\\\\?\\UNC\\/i, '\\\\')
            .replace(/^\\\\\?\\(?=[a-z]:\\)/i, '').replace(/^([a-z]:)$/i, '$1\\');
    }

    _wireNsCwdBrowserInputs() {
        const drive = document.getElementById('newCwdBrowserDrive');
        if (drive) {
            drive.parentElement.hidden = true;
            drive.onchange = () => { if (drive.value) void this._loadNsCwdBrowser(drive.value); };
        }
        const pathEl = document.getElementById('newCwdBrowserPath');
        if (pathEl && 'value' in pathEl && !pathEl._omtCwdWired) {
            pathEl._omtCwdWired = true;
            pathEl.addEventListener('input', () => {
                this._handleNsCwdPathInput(pathEl.value);
            });
        }
    }

    _splitNsCwdInputPath(rawValue, currentCwd) {
        const trimmed = this._normalizeNsCwdPath(rawValue);
        const cwd = this._normalizeNsCwdPath(currentCwd);
        const isWin = (cwd.includes('\\') && !cwd.includes('/'))
            || /^[a-zA-Z]:\\/.test(trimmed);
        const sep = isWin ? '\\' : '/';
        if (!trimmed) return { mode: 'filter', filter: '' };
        if (cwd) {
            const cwdPrefix = cwd.endsWith(sep) ? cwd : cwd + sep;
            if (trimmed === cwd || trimmed === cwdPrefix) {
                return { mode: 'filter', filter: '' };
            }
            if (trimmed.startsWith(cwdPrefix)) {
                const rest = trimmed.slice(cwdPrefix.length);
                if (!rest.includes('/') && !rest.includes('\\')) {
                    return { mode: 'filter', filter: rest };
                }
            }
        }
        const looksRelativeLeaf = !trimmed.startsWith('/')
            && !trimmed.startsWith('~')
            && !trimmed.startsWith('\\')
            && !/^[a-zA-Z]:/.test(trimmed)
            && !trimmed.includes('/')
            && !trimmed.includes('\\');
        if (looksRelativeLeaf) {
            return { mode: 'filter', filter: trimmed };
        }
        if (trimmed === '~' || trimmed === '/' || trimmed.endsWith('/') || trimmed.endsWith('\\')) {
            return { mode: 'navigate', targetDir: trimmed, filter: '' };
        }
        const lastSep = Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\'));
        if (lastSep >= 0) {
            const parentDir = lastSep === 0 ? '/' : this._normalizeNsCwdPath(trimmed.slice(0, lastSep));
            const leaf = trimmed.slice(lastSep + 1);
            if (parentDir === cwd) {
                return { mode: 'filter', filter: leaf };
            }
            return { mode: 'navigate', targetDir: parentDir, filter: leaf };
        }
        return { mode: 'navigate', targetDir: trimmed, filter: '' };
    }

    _handleNsCwdPathInput(rawValue) {
        const browser = this._nsCwdBrowser;
        if (!browser) return;
        if (this._nsCwdPathDebounceTimer) {
            clearTimeout(this._nsCwdPathDebounceTimer);
            this._nsCwdPathDebounceTimer = null;
        }
        browser.manualChoice = false;
        if (!browser.listing) browser.preserveTyped = true;
        const parsed = this._splitNsCwdInputPath(rawValue, browser.listing?.cwd || browser.path || '');
        if (parsed.mode === 'filter' && browser.listing) {
            browser.filter = parsed.filter;
            this._renderNsCwdBrowserEntries();
            return;
        }
        this._nsCwdPathDebounceTimer = setTimeout(() => {
            this._nsCwdPathDebounceTimer = null;
            if (!this._nsCwdBrowser || this._nsCwdBrowser !== browser) return;
            void this._loadNsCwdBrowser(parsed.targetDir ?? browser.path, {
                initialFilter: parsed.filter,
                preserveInputValue: rawValue,
                keepPathFocus: true,
            });
        }, 240);
    }

    _openNsCwdBrowser(trigger) {
        const deviceId = this._selectedNewSessionDeviceId();
        const create = document.querySelector('#newSessionModal [data-new-session-create]');
        if (!deviceId || create.disabled || this._nsCwdBrowser) return;
        this._closeRecentCwdDropdowns?.();
        const acp = document.getElementById('newSessionKind').value === 'acp';
        const input = document.getElementById(acp ? 'newAcpCwd' : 'newCwd');
        this._nsCwdBrowser = { deviceId, input, original: input.value, trigger, create, filter: '' };
        create.dataset.i18n = 'cwd_browser_select_here';
        create.textContent = this.t('cwd_browser_select_here');
        document.getElementById('newSessionParamsBody').hidden = true;
        document.getElementById('newCwdBrowserUndo').hidden = true;
        const backBtn = document.getElementById('newCwdBrowserBackBtn');
        if (backBtn) backBtn.hidden = false;
        this._setNsCwdMkdirOpen(false);
        document.getElementById('newCwdBrowserPanel').hidden = false;
        this._wireNsCwdBrowserInputs();
        const pathEl = document.getElementById('newCwdBrowserPath');
        if (pathEl && 'value' in pathEl) pathEl.focus();
        else backBtn?.focus();
        const startPath = input.value.trim() || (acp ? (this.getDeviceAcpDefaultCwd?.(deviceId) || '') : '');
        return this._loadNsCwdBrowser(startPath);
    }

    _closeNsCwdBrowser() {
        const browser = this._nsCwdBrowser;
        if (!browser) return;
        if (this._nsCwdPathDebounceTimer) {
            clearTimeout(this._nsCwdPathDebounceTimer);
            this._nsCwdPathDebounceTimer = null;
        }
        this._nsCwdBrowser = null;
        browser.create.disabled = false;
        browser.create.dataset.i18n = 'create';
        browser.create.textContent = this.t('create');
        const backBtn = document.getElementById('newCwdBrowserBackBtn');
        if (backBtn) backBtn.hidden = true;
        this._setNsCwdMkdirOpen(false);
        document.getElementById('newCwdBrowserPanel').hidden = true;
        document.getElementById('newSessionParamsBody').hidden = false;
        browser.trigger?.focus({ preventScroll: true });
    }

    _moveNsCwdActiveItem(delta) {
        const rows = Array.from(document.querySelectorAll('#newCwdBrowserList button.ns-cwd-dir-item'));
        if (!rows.length) return null;
        let idx = rows.findIndex(r => r.classList.contains('is-active'));
        if (idx < 0) idx = delta > 0 ? 0 : rows.length - 1;
        else idx = Math.max(0, Math.min(idx + delta, rows.length - 1));
        rows.forEach((r, i) => {
            const active = i === idx;
            r.classList.toggle('is-active', active);
            r.setAttribute('aria-selected', active ? 'true' : 'false');
        });
        rows[idx]?.scrollIntoView?.({ block: 'nearest' });
        return rows[idx] || null;
    }

    _handleCwdBrowserKey(event) {
        const browser = this._nsCwdBrowser;
        if (!browser) return;
        const { create, listing } = browser;
        const target = event.target;
        if (target?.id === 'newCwdBrowserMkdirInput') {
            if (event.key === 'Enter') {
                event.preventDefault();
                void this._submitNsCwdBrowserMkdir();
            } else if (event.key === 'Escape') {
                event.preventDefault();
                this._setNsCwdMkdirOpen(false);
                document.getElementById('newCwdBrowserPath')?.focus();
            }
            return;
        }
        if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) {
            event.preventDefault();
            create.click();
            return;
        }
        if (event.altKey || event.ctrlKey || event.metaKey) return;
        if (target?.id === 'newCwdBrowserPath') {
            if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
                event.preventDefault();
                browser.manualChoice = true;
                this._moveNsCwdActiveItem(event.key === 'ArrowUp' ? -1 : 1);
                return;
            }
            if (event.key === 'Enter') {
                event.preventDefault();
                if (this._nsCwdPathDebounceTimer) {
                    clearTimeout(this._nsCwdPathDebounceTimer);
                    this._nsCwdPathDebounceTimer = null;
                }
                const typed = this._getNsCwdPathDisplay(target).trim();
                const activeRow = document.querySelector('#newCwdBrowserList button.ns-cwd-dir-item.is-active')
                    || document.querySelector('#newCwdBrowserList button.ns-cwd-dir-item');
                if ((browser.manualChoice || (browser.filter && !/^[a-z]:|^\\\\/i.test(typed))) && activeRow?.dataset?.argPath) {
                    void this._loadNsCwdBrowser(activeRow.dataset.argPath, { keepPathFocus: true });
                    return;
                }
                if (typed && typed !== listing?.cwd) {
                    void this._loadNsCwdBrowser(typed, { keepPathFocus: true });
                    return;
                }
                if (!create.disabled) create.click();
                return;
            }
            if (event.key === 'Escape') {
                event.preventDefault();
                if (browser.filter && listing?.cwd) {
                    browser.filter = '';
                    this._setNsCwdPathDisplay(target, listing.cwd);
                    this._renderNsCwdBrowserEntries();
                } else {
                    this._closeNsCwdBrowser();
                }
                return;
            }
            return;
        }
        if (event.key === 'Backspace') {
            event.preventDefault();
            if (listing?.parent) void this._loadNsCwdBrowser(listing.parent);
            return;
        }
        if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
        const rows = Array.from(document.querySelectorAll('#newCwdBrowserList button'));
        if (!rows.length) return;
        event.preventDefault();
        const next = rows.indexOf(target) + (event.key === 'ArrowUp' ? -1 : 1);
        rows[Math.max(0, Math.min(next, rows.length - 1))].focus();
    }

    _buildNsCwdDirLabel(name, query) {
        const span = document.createElement('span');
        span.className = 'ns-cwd-dir-name';
        const q = String(query || '').trim();
        if (!q) {
            span.textContent = name;
            return span;
        }
        const idx = name.toLowerCase().indexOf(q.toLowerCase());
        if (idx < 0) {
            span.textContent = name;
            return span;
        }
        if (idx > 0) span.appendChild(document.createTextNode(name.slice(0, idx)));
        const mark = document.createElement('mark');
        mark.className = 'ns-cwd-match';
        mark.textContent = name.slice(idx, idx + q.length);
        span.appendChild(mark);
        if (idx + q.length < name.length) {
            span.appendChild(document.createTextNode(name.slice(idx + q.length)));
        }
        return span;
    }

    _renderNsCwdBrowserEntries() {
        const listing = this._nsCwdBrowser?.listing;
        if (!listing) return;
        const list = document.getElementById('newCwdBrowserList');
        const showHidden = Boolean(this._nsCwdShowHidden);
        const query = String(this._nsCwdBrowser?.filter || '').trim();
        const queryLower = query.toLowerCase();
        const includeHidden = showHidden || query.startsWith('.');
        document.getElementById('newCwdBrowserHiddenBtn')?.setAttribute('aria-pressed', String(showHidden));

        const matched = [];
        for (const entry of listing.entries || []) {
            if (!entry?.is_dir || (!includeHidden && entry.name.startsWith('.'))) continue;
            if (queryLower) {
                const lowerName = entry.name.toLowerCase();
                const pos = lowerName.indexOf(queryLower);
                if (pos < 0) continue;
                matched.push({ entry, rank: pos === 0 ? 0 : 1 });
            } else {
                matched.push({ entry, rank: 0 });
            }
        }
        if (queryLower) {
            matched.sort((a, b) => a.rank - b.rank || a.entry.name.toLowerCase().localeCompare(b.entry.name.toLowerCase()));
        }

        const svgNS = 'http://www.w3.org/2000/svg';
        const makeFolderIcon = (isHidden) => {
            const svg = document.createElementNS(svgNS, 'svg');
            svg.setAttribute('viewBox', '0 0 16 16');
            svg.setAttribute('width', '15');
            svg.setAttribute('height', '15');
            svg.setAttribute('aria-hidden', 'true');
            svg.setAttribute('class', 'ns-cwd-dir-icon' + (isHidden ? ' is-hidden' : ''));
            const p = document.createElementNS(svgNS, 'path');
            p.setAttribute('d', 'M1.75 3.5A1.25 1.25 0 0 1 3 2.25h3.1c.42 0 .82.2 1.07.55l.68.95H13A1.25 1.25 0 0 1 14.25 5v7.25A1.25 1.25 0 0 1 13 13.5H3a1.25 1.25 0 0 1-1.25-1.25V3.5Z');
            p.setAttribute('fill', 'currentColor');
            p.setAttribute('fill-opacity', isHidden ? '0.16' : '0.24');
            p.setAttribute('stroke', 'currentColor');
            p.setAttribute('stroke-width', '1.15');
            p.setAttribute('stroke-linejoin', 'round');
            svg.appendChild(p);
            return svg;
        };
        const makeChevronIcon = () => {
            const svg = document.createElementNS(svgNS, 'svg');
            svg.setAttribute('viewBox', '0 0 16 16');
            svg.setAttribute('width', '13');
            svg.setAttribute('height', '13');
            svg.setAttribute('aria-hidden', 'true');
            svg.setAttribute('class', 'ns-cwd-dir-chevron');
            const p = document.createElementNS(svgNS, 'path');
            p.setAttribute('d', 'M6 3.75 10.25 8 6 12.25');
            p.setAttribute('fill', 'none');
            p.setAttribute('stroke', 'currentColor');
            p.setAttribute('stroke-width', '1.5');
            p.setAttribute('stroke-linecap', 'round');
            p.setAttribute('stroke-linejoin', 'round');
            svg.appendChild(p);
            return svg;
        };

        const entries = document.createDocumentFragment();
        matched.forEach(({ entry }, index) => {
            const isHidden = entry.name.startsWith('.');
            const button = document.createElement('button');
            button.type = 'button';
            button.className = 'ns-cwd-dir-item'
                + (isHidden ? ' is-hidden' : '')
                + (queryLower && index === 0 ? ' is-active' : '');
            button.setAttribute('role', 'option');
            button.setAttribute('aria-selected', queryLower && index === 0 ? 'true' : 'false');
            button.dataset.act = 'ns-cwd-browser-open';
            button.dataset.argPath = entry.path;
            button.title = entry.path;
            button.append(
                makeFolderIcon(isHidden),
                this._buildNsCwdDirLabel(entry.name, query),
                makeChevronIcon(),
            );
            entries.appendChild(button);
        });
        if (!entries.childElementCount) {
            const empty = document.createElement('div');
            empty.className = 'ns-cwd-empty';
            empty.textContent = queryLower
                ? this.t('cwd_browser_no_matches')
                : this.t('cwd_browser_no_subdirs');
            entries.appendChild(empty);
        }
        list.replaceChildren(entries);
    }

    async _submitNsCwdBrowserMkdir() {
        const browser = this._nsCwdBrowser;
        if (!browser) return;
        const input = document.getElementById('newCwdBrowserMkdirInput');
        const confirmBtn = document.getElementById('newCwdBrowserMkdirConfirm');
        const status = document.getElementById('newCwdBrowserStatus');
        const rawName = String(input?.value || '').trim();
        if (!rawName || rawName === '.' || rawName === '..' || rawName.includes('/') || rawName.includes('\\')) {
            if (status) {
                status.textContent = this.t('cwd_browser_mkdir_invalid');
                status.hidden = false;
            }
            input?.focus();
            return;
        }
        const parentPath = browser.listing?.cwd || browser.path || '';
        if (confirmBtn) confirmBtn.disabled = true;
        if (status) status.hidden = true;
        try {
            const listing = await this._createDeviceDirectory(browser.deviceId, parentPath, rawName);
            if (this._nsCwdBrowser !== browser) return;
            this._setNsCwdMkdirOpen(false);
            browser.path = listing.cwd;
            browser.listing = listing;
            browser.filter = '';
            browser.input.value = listing.cwd;
            this._updateAutoAcpSessionName();
            const pathEl = document.getElementById('newCwdBrowserPath');
            this._setNsCwdPathDisplay(pathEl, listing.cwd);
            document.getElementById('newCwdBrowserUndo').hidden = browser.original === listing.cwd;
            const up = document.getElementById('newCwdBrowserUpBtn');
            if (up) up.disabled = !listing.parent;
            browser.create.disabled = false;
            this._renderNsCwdBrowserEntries();
            pathEl?.focus?.();
        } catch (error) {
            if (this._nsCwdBrowser !== browser) return;
            if (status) {
                status.textContent = error?.message || this.t('cwd_browser_mkdir_unsupported');
                status.hidden = false;
            }
            input?.focus();
        } finally {
            if (confirmBtn) confirmBtn.disabled = false;
        }
    }

    async _loadNsCwdBrowser(path, { initialFilter = '', preserveInputValue = null, keepPathFocus = false } = {}) {
        if (!this._nsCwdBrowser) return;
        path = this._normalizeNsCwdPath(path);
        const browser = this._nsCwdBrowser = { ...this._nsCwdBrowser, path, listing: null, manualChoice: false, preserveTyped: false, filter: initialFilter };
        const list = document.getElementById('newCwdBrowserList');
        const moveFocus = !keepPathFocus && list.contains(document.activeElement);
        const pathEl = document.getElementById('newCwdBrowserPath');
        const status = document.getElementById('newCwdBrowserStatus');
        const retry = document.getElementById('newCwdBrowserRetry');
        const up = document.getElementById('newCwdBrowserUpBtn');
        const hidden = document.getElementById('newCwdBrowserHiddenBtn');
        const mkdirBtn = document.getElementById('newCwdBrowserMkdirBtn');
        browser.create.disabled = up.disabled = hidden.disabled = true;
        if (mkdirBtn) mkdirBtn.disabled = true;
        retry.hidden = true;
        if (preserveInputValue === null) {
            this._setNsCwdPathDisplay(pathEl, path || '~');
        }
        status.textContent = this.t('loading');
        status.hidden = false;
        list.replaceChildren();
        try {
            const listing = await this._listDeviceDirectory(browser.deviceId, path);
            if (this._nsCwdBrowser !== browser) return;
            if (!listing?.cwd) throw new Error(this.t('cwd_browser_unsupported'));
            browser.listing = listing;
            const drive = document.getElementById('newCwdBrowserDrive');
            if (drive) {
                const roots = Array.isArray(listing.drives) ? listing.drives : [];
                drive.parentElement.hidden = roots.length === 0;
                drive.replaceChildren(...roots.map(root => new Option(root, root)));
                drive.value = roots.find(root => listing.cwd.toUpperCase().startsWith(root.toUpperCase())) || '';
                if (roots.length) window.__omtDropdowns?.mountOmtDropdownsIn(drive.parentElement);
            }
            this._renderNsCwdBrowserEntries();
            browser.input.value = listing.cwd;
            this._updateAutoAcpSessionName();
            if (preserveInputValue === null && !browser.preserveTyped) {
                this._setNsCwdPathDisplay(pathEl, listing.cwd);
            }
            document.getElementById('newCwdBrowserUndo').hidden = browser.original === listing.cwd;
            status.hidden = true;
            up.disabled = !listing.parent;
            if (mkdirBtn) mkdirBtn.disabled = false;
            browser.create.disabled = hidden.disabled = false;
            if (moveFocus) (list.querySelector('button') || browser.create).focus();
            return browser;
        } catch (error) {
            if (this._nsCwdBrowser !== browser) return;
            browser.listing = null;
            const message = error.message;
            status.textContent = message === 'busy' ? this.t('cwd_browser_busy')
                : !message || message === 'session_catalog_unavailable' ? this.t('cwd_browser_read_error')
                    : message;
            retry.hidden = false;
            if (moveFocus) retry.focus();
        }
    }

    selectConnection(el) {
        if (document.getElementById('newSessionModal')?.classList.contains('is-creating')) return;
        const list = el.closest('.ns-conn-list') || el.parentElement;
        const previous = list.querySelector('.conn-item.selected');
        if (previous && previous !== el) {
            previous.classList.remove('selected');
            previous.setAttribute('aria-selected', 'false');
        }
        el.classList.add('selected');
        el.setAttribute('aria-selected', 'true');
        document.getElementById('newDeviceId').value = el.dataset.val;
        this._syncNewSessionDeviceExtras?.(el);
        this._applyNewSessionDeviceDefaults(el);
        this._toggleNewSessionDeviceDetails(el);
    }

    _selectedNewSessionDeviceId() {
        const val = String(document.getElementById('newDeviceId')?.value || '');
        const idx = val.indexOf(':');
        return idx >= 0 ? val.substring(0, idx) : val;
    }

    _setNewSessionKind(kind) {
        this._closeRecentCwdDropdowns();
        const next = kind === 'acp' ? 'acp' : 'terminal';
        const panel = document.querySelector('#newSessionModal .new-session-parameters');
        if (panel) panel.scrollTop = 0;
        const kindInput = document.getElementById('newSessionKind');
        if (kindInput) kindInput.value = next;
        this._closeNsCwdBrowser?.();
        document.querySelectorAll('#newSessionModal .ns-kind-tab').forEach(btn => {
            const active = btn.dataset.sessionKind === next;
            btn.classList.toggle('active', active);
            btn.setAttribute('aria-selected', active ? 'true' : 'false');
        });
        const acpPanel = document.getElementById('newAcpPanel');
        const promptField = document.getElementById('newAcpInitialPromptField');
        const adv = document.getElementById('newSessionAdvanced');
        if (acpPanel) acpPanel.hidden = next !== 'acp';
        if (promptField) promptField.hidden = next !== 'acp';
        if (adv) adv.hidden = next === 'acp';
        if (next === 'acp') {
            this._bindNewSessionAutoNameInputs?.();
            this._renderNewSessionAcpAgents();
            const devId = this._selectedNewSessionDeviceId();
            this._renderNewSessionAcpPermMode(devId, { preserveExplicit: true });
            this._autoResizeNewSessionPrompt();
        }
        this._updateAutoAcpSessionName();
    }

    _deviceSupportsAcp(deviceId) {
        if (!deviceId) return false;
        const hasCatalogTarget = typeof this._deviceViewerTarget === 'function'
            && !!this._deviceViewerTarget(deviceId);
        return hasCatalogTarget && !!this._deviceAcpAgents?.has(deviceId);
    }

    async _refreshAcpAgentsIfNeeded(deviceId) {
        if (!deviceId || this._newSessionTrustState(deviceId) || this._deviceAcpAgents?.has(deviceId)) return;
        const target = typeof this._deviceViewerTarget === 'function' ? this._deviceViewerTarget(deviceId) : null;
        if (!target || typeof this._requestDeviceCatalog !== 'function') return;
        const reqKey = `${deviceId}:${this._newSessionDialogGen || 0}`;
        if (this._acpCatalogProbeInFlight === reqKey && this._acpCatalogProbePromise) {
            return this._acpCatalogProbePromise;
        }
        this._acpCatalogProbeInFlight = reqKey;
        const dialogGen = this._newSessionDialogGen;
        const job = (async () => {
            try {
                await this._requestDeviceCatalog(target, null);
            } catch (err) {
                if (err?.e2eRejectDetails?.kind === 'authorized_keys_missing') {
                    (this._catalogNeedsAuthorization ||= new Set()).add(deviceId);
                    this.renderDeviceList?.();
                }
            } finally {
                if (this._acpCatalogProbeInFlight === reqKey) {
                    this._acpCatalogProbeInFlight = null;
                    this._acpCatalogProbePromise = null;
                }
                const modal = document.getElementById('newSessionModal');
                if (modal && modal.style.display !== 'none'
                    && this._newSessionDialogGen === dialogGen
                    && this._selectedNewSessionDeviceId() === deviceId) {
                    this._renderNewSessionAcpAgents({ skipProbe: true });
                }
            }
        })();
        this._acpCatalogProbePromise = job;
        return job;
    }

    _renderNewSessionAcpAgents({ skipProbe = false } = {}) {
        const select = document.getElementById('newAcpAgentSelect');
        const agentInput = document.getElementById('newAcpAgentId');
        const noticeEl = document.getElementById('newAcpAgentNotice');
        const field = document.getElementById('newAcpAgentField');
        if (!select || !agentInput) return;
        const tr = (k, fb) => (typeof this.t === 'function' ? this.t(k) : fb);
        const deviceId = this._selectedNewSessionDeviceId();
        const hasCatalogTarget = Boolean(deviceId && typeof this._deviceViewerTarget === 'function'
            && this._deviceViewerTarget(deviceId));
        const hasCachedAgents = Boolean(deviceId && this._deviceAcpAgents?.has(deviceId));
        const discovered = deviceId ? (this._deviceAcpAgents?.get(deviceId) || null) : null;
        const fallbackAgents = [
            { id: 'antigravity', name: 'Antigravity', available: true, source: 'native', install_hint: '' },
            { id: 'claude', name: 'Claude Code', available: true, source: 'adapter', install_hint: '' },
            { id: 'codex', name: 'Codex', available: true, source: 'adapter', install_hint: '' },
            { id: 'pi', name: 'Pi', available: true, source: 'adapter', install_hint: '' },
            { id: 'opencode', name: 'OpenCode', available: true, source: 'native', install_hint: '' },
            { id: 'qoder', name: 'Qoder', available: true, source: 'native', install_hint: '' },
        ];
        const choices = (discovered && discovered.length) ? discovered : fallbackAgents;
        const agents = this._orderedAgents?.(choices) ?? choices;
        const preferred = (this._nsExplicitAgentId || agentInput.value || '').trim()
            || (deviceId ? this._getDeviceLastAcpAgent(deviceId) : '');
        const chosen = (this._nsExplicitAgentId && agents.find(a => a.id === this._nsExplicitAgentId))
            || agents.find(a => a.id === preferred && a.available)
            || agents.find(a => a.available)
            || agents.find(a => a.id === preferred)
            || agents[0];

        select.textContent = '';
        for (const agent of agents) {
            const opt = document.createElement('option');
            opt.value = agent.id;
            const srcLabel = agent.available
                ? (agent.adapter_upgrade_recommended
                    ? tr('acp_agent_upgrade_short', 'Upgrade')
                    : (agent.source === 'native'
                        ? tr('acp_source_native', 'Native ACP')
                        : agent.source === 'custom'
                            ? tr('acp_source_custom', 'Custom')
                            : tr('acp_source_adapter', 'Adapter')))
                : tr('acp_agent_missing', 'Click to enable');
            opt.textContent = `${agent.name || agent.id} · ${srcLabel}`;
            opt.dataset.agentId = agent.id;
            opt.dataset.agentName = agent.name || agent.id;
            opt.dataset.available = agent.available ? '1' : '0';
            if (agent.adapter_upgrade_recommended) {
                opt.dataset.adapterUpgrade = '1';
                if (agent.adapter_upgrade_hint) opt.title = agent.adapter_upgrade_hint;
            }
            if (agent.install_hint) {
                opt.dataset.installHint = agent.install_hint;
                if (!agent.available) opt.title = agent.install_hint;
            }
            select.appendChild(opt);
        }
        const selectedId = chosen ? chosen.id : '';
        select.value = selectedId;
        // Do not overwrite the hidden agent ID with a cold-cache placeholder
        // before the device's real catalog arrives — otherwise a remembered
        // custom agent gets clobbered by the first fallback entry.
        if (hasCachedAgents || this._nsExplicitAgentId) {
            agentInput.value = selectedId;
        } else {
            agentInput.value = '';
        }
        select.disabled = Boolean(deviceId && !hasCatalogTarget);

        if (noticeEl) {
            const state = this._newSessionTrustState(deviceId);
            const loading = !state && hasCatalogTarget && !hasCachedAgents && !skipProbe;
            noticeEl.hidden = !deviceId || (!state && hasCatalogTarget && hasCachedAgents);
            // Untrusted device is an informational inline-trust cue, not a hard blocker.
            noticeEl.classList.toggle('is-error', !loading && !state && !noticeEl.hidden);
            noticeEl.textContent = noticeEl.hidden ? '' : state === 'device_state_untrusted'
                ? tr('new_session_inline_trust_hint', 'This device is not trusted yet. Clicking Create will open an inline trust check and continue automatically.')
                : state ? this.t(state)
                : loading ? tr('acp_agent_loading', 'Loading available agents from device…')
                : tr('acp_requires_device_catalog', 'ACP agents require omtc 5.3+ with device catalog enabled.');
            if (loading) void this._refreshAcpAgentsIfNeeded(deviceId);
        }
        window.__omtDropdowns?.mountOmtDropdownsIn?.(field || select.parentElement);
        this._renderNewSessionAcpProviders(deviceId);
        this._renderNewSessionAcpInstallPrompt();
        this._updateAutoAcpSessionName?.();
        const selectedAgentId = (document.getElementById('newAcpAgentSelect')?.value
            || document.getElementById('newAcpAgentId')?.value || '').trim();
        const selectedOpt = document.getElementById('newAcpAgentSelect')?.selectedOptions?.[0];
        if (deviceId && selectedAgentId && selectedOpt?.dataset?.available !== '0') {
            this._prefetchNsAcpResumeSessions?.(deviceId, selectedAgentId);
        }
    }

    _acpAgentUsesNpm(agentId, clientOs = '') {
        const id = String(agentId || '').trim().toLowerCase();
        const isWin = String(clientOs || '').toLowerCase().startsWith('win');
        if (id === 'claude' || id === 'codex' || id === 'pi' || id === 'qoder') return true;
        if (id === 'opencode') return isWin;
        return false;
    }

    _readAcpInstallNpmMirrorPref() {
        try {
            return localStorage.getItem('omt_acp_install_npmmirror') === '1';
        } catch (_) {
            return false;
        }
    }

    _writeAcpInstallNpmMirrorPref(enabled) {
        try {
            localStorage.setItem('omt_acp_install_npmmirror', enabled ? '1' : '0');
        } catch (_) {}
    }

    _readAcpInstallNpmRegistryPref() {
        try {
            const raw = (localStorage.getItem('omt_acp_install_npm_registry') || '').trim();
            return raw || 'https://registry.npmjs.org';
        } catch (_) {
            return 'https://registry.npmjs.org';
        }
    }

    _writeAcpInstallNpmRegistryPref(url) {
        try {
            const clean = String(url || '').trim();
            if (clean) localStorage.setItem('omt_acp_install_npm_registry', clean);
            else localStorage.removeItem('omt_acp_install_npm_registry');
        } catch (_) {}
    }

    _validateNpmRegistryUrl(raw) {
        const clean = String(raw || '').trim();
        if (!clean) return { ok: true, url: '' };
        if (clean.length > 256 || !/^https?:\/\/[^\s@?#]+$/i.test(clean)) {
            return { ok: false, url: '' };
        }
        try {
            const parsed = new URL(clean);
            if (!parsed.hostname || parsed.username || parsed.password || parsed.search || parsed.hash) {
                return { ok: false, url: '' };
            }
            if (/^registry\.npmjs\.org$/i.test(parsed.hostname)) {
                return { ok: true, url: '' };
            }
            return { ok: true, url: clean.replace(/\/+$/, '') };
        } catch (_) {
            return { ok: false, url: '' };
        }
    }

    _npmMirrorPresetList() {
        if (typeof this._acpInstallMirrorCandidates === 'function') {
            return this._acpInstallMirrorCandidates();
        }
        const tr = (k, fb) => (typeof this.t === 'function' ? this.t(k) : fb);
        return [
            { label: tr('acp_install_mirror_official', 'Official npm'), region: tr('acp_install_mirror_region_global', 'Global default'), url: 'https://registry.npmjs.org' },
            { label: tr('acp_install_mirror_npmmirror', 'npmmirror (Aliyun)'), region: tr('acp_install_mirror_region_cn', 'China mainland'), url: 'https://registry.npmmirror.com' },
            { label: tr('acp_install_mirror_tencent', 'Tencent Cloud'), region: tr('acp_install_mirror_region_cn', 'China mainland'), url: 'https://mirrors.cloud.tencent.com/npm/' },
            { label: tr('acp_install_mirror_huawei', 'Huawei Cloud'), region: tr('acp_install_mirror_region_cn', 'China mainland'), url: 'https://repo.huaweicloud.com/repository/npm/' },
        ];
    }

    _buildNpmMirrorPicker({ initialRegistry = '', showConfirm = true, confirmLabel = '', onSelect = null, onConfirm = null, onCancel = null } = {}) {
        const presets = this._npmMirrorPresetList();
        const wrap = document.createElement('div');
        wrap.className = 'omt-npm-mirror-picker';
        const header = document.createElement('div');
        header.className = 'omt-npm-mirror-header';
        header.textContent = this.t('acp_install_npm_mirror');

        const chips = document.createElement('div');
        chips.className = 'acp-install-mirror-candidates';
        chips.setAttribute('role', 'listbox');
        chips.setAttribute('aria-label', this.t('acp_install_mirror_candidates_label'));

        const row = document.createElement('div');
        row.className = 'acp-install-mirror-row';
        const input = document.createElement('input');
        input.type = 'url';
        input.className = 'acp-install-mirror-input';
        input.autocomplete = 'off';
        input.spellcheck = false;
        input.placeholder = this.t('acp_install_mirror_placeholder');
        input.setAttribute('aria-label', this.t('acp_install_mirror_custom_label'));
        input.value = String(initialRegistry || this._readAcpInstallNpmRegistryPref() || 'https://registry.npmjs.org');

        const errEl = document.createElement('div');
        errEl.className = 'omt-npm-mirror-error';
        errEl.hidden = true;

        const norm = (u) => String(u || '').trim().replace(/\/+$/, '').toLowerCase();
        const chipBtns = presets.map((item) => {
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'acp-install-mirror-chip';
            btn.dataset.mirrorUrl = item.url;
            btn.setAttribute('role', 'option');
            const nameSpan = document.createElement('span');
            nameSpan.textContent = item.label;
            btn.appendChild(nameSpan);
            if (item.region) {
                const regionSpan = document.createElement('span');
                regionSpan.className = 'omt-npm-mirror-region';
                regionSpan.textContent = item.region;
                btn.appendChild(regionSpan);
            }
            btn.addEventListener('click', () => {
                input.value = item.url;
                errEl.hidden = true;
                syncActive();
                const check = this._validateNpmRegistryUrl(input.value);
                if (check.ok) {
                    this._writeAcpInstallNpmRegistryPref(check.url || 'https://registry.npmjs.org');
                    this._writeAcpInstallNpmMirrorPref(Boolean(check.url));
                    onSelect?.(check.url);
                }
            });
            chips.appendChild(btn);
            return btn;
        });

        const syncActive = () => {
            const cur = norm(input.value);
            for (const btn of chipBtns) {
                const active = norm(btn.dataset.mirrorUrl) === cur;
                btn.classList.toggle('is-active', active);
                btn.setAttribute('aria-selected', String(active));
            }
        };
        syncActive();

        input.addEventListener('input', () => {
            errEl.hidden = true;
            syncActive();
            const check = this._validateNpmRegistryUrl(input.value);
            if (check.ok) {
                this._writeAcpInstallNpmRegistryPref(check.url || 'https://registry.npmjs.org');
                this._writeAcpInstallNpmMirrorPref(Boolean(check.url));
                onSelect?.(check.url);
            }
        });

        const readValidated = () => {
            const check = this._validateNpmRegistryUrl(input.value);
            if (!check.ok) {
                errEl.textContent = this.t('acp_install_mirror_invalid');
                errEl.hidden = false;
                input.focus();
                return null;
            }
            this._writeAcpInstallNpmRegistryPref(check.url || 'https://registry.npmjs.org');
            this._writeAcpInstallNpmMirrorPref(Boolean(check.url));
            return check.url;
        };

        row.appendChild(input);
        if (showConfirm) {
            const applyBtn = document.createElement('button');
            applyBtn.type = 'button';
            applyBtn.className = 'acp-restart-btn primary';
            applyBtn.textContent = confirmLabel || this.t('acp_install_apply_mirror');
            applyBtn.addEventListener('click', () => {
                const url = readValidated();
                if (url !== null) onConfirm?.(url);
            });
            row.appendChild(applyBtn);
            if (typeof onCancel === 'function') {
                const cancelBtn = document.createElement('button');
                cancelBtn.type = 'button';
                cancelBtn.className = 'acp-restart-btn';
                cancelBtn.textContent = this.t('cancel');
                cancelBtn.addEventListener('click', onCancel);
                row.appendChild(cancelBtn);
            }
            input.addEventListener('keydown', (ev) => {
                if (ev.key === 'Enter' && !ev.isComposing) {
                    ev.preventDefault();
                    const url = readValidated();
                    if (url !== null) onConfirm?.(url);
                }
            });
        }
        wrap.append(header, chips, row, errEl);
        return { el: wrap, input, readValidated };
    }

    _showNpmUpgradeMirrorDialog({ title, desc, confirmLabel }) {
        return new Promise((resolve) => {
            const overlay = document.createElement('div');
            overlay.className = 'modal-overlay';
            overlay.style.display = 'flex';
            const card = document.createElement('div');
            card.className = 'modal-content';
            card.setAttribute('role', 'dialog');
            card.setAttribute('aria-modal', 'true');
            const heading = document.createElement('h3');
            heading.textContent = title;
            const body = document.createElement('div');
            body.className = 'omt-npm-mirror-modal-body';
            const descEl = document.createElement('div');
            descEl.className = 'omt-npm-mirror-modal-desc';
            descEl.textContent = desc;
            const initialReg = this._readAcpInstallNpmMirrorPref()
                ? this._readAcpInstallNpmRegistryPref()
                : 'https://registry.npmjs.org';
            const picker = this._buildNpmMirrorPicker({
                initialRegistry: initialReg,
                showConfirm: false,
            });
            body.append(descEl, picker.el);
            const actions = document.createElement('div');
            actions.className = 'modal-actions';
            const cancelBtn = document.createElement('button');
            cancelBtn.type = 'button';
            cancelBtn.className = 'modal-btn';
            cancelBtn.textContent = this.t('cancel');
            const okBtn = document.createElement('button');
            okBtn.type = 'button';
            okBtn.className = 'modal-btn primary';
            okBtn.textContent = confirmLabel || this.t('acp_runtime_upgrade');
            actions.append(cancelBtn, okBtn);
            card.append(heading, body, actions);
            overlay.appendChild(card);
            document.body.appendChild(overlay);

            const finish = (res) => {
                overlay.remove();
                resolve(res);
            };
            cancelBtn.addEventListener('click', () => finish(null));
            overlay.addEventListener('click', (ev) => {
                if (ev.target === overlay) finish(null);
            });
            overlay.addEventListener('keydown', (ev) => {
                if (ev.key === 'Escape') finish(null);
            });
            okBtn.addEventListener('click', () => {
                const registry = picker.readValidated();
                if (registry !== null) finish({ registry });
            });
            picker.input.addEventListener('keydown', (ev) => {
                if (ev.key === 'Enter' && !ev.isComposing) {
                    ev.preventDefault();
                    const registry = picker.readValidated();
                    if (registry !== null) finish({ registry });
                }
            });
            okBtn.focus();
        });
    }

    _applyNpmMirrorToCommand(cmd, registryOrToggle) {
        const text = String(cmd || '').trim();
        if (!text || !/\bnpm\s+(?:install|i)\b/i.test(text)) return text;
        const stripped = text
            .replace(/\s+--registry(?:=|\s+)\S+/gi, '')
            .replace(/\s{2,}/g, ' ')
            .trim();
        let targetRegistry = '';
        if (typeof registryOrToggle === 'string') {
            targetRegistry = registryOrToggle.trim();
        } else if (registryOrToggle === true) {
            const pref = this._readAcpInstallNpmRegistryPref();
            targetRegistry = (!pref || /^https?:\/\/registry\.npmjs\.org\/?$/i.test(pref))
                ? 'https://registry.npmmirror.com'
                : pref;
        }
        if (!targetRegistry || /^https?:\/\/registry\.npmjs\.org\/?$/i.test(targetRegistry)) {
            return stripped;
        }
        return stripped.replace(/(\bnpm\s+(?:install|i)\b(?:\s+-g)?)/i, `$1 --registry=${targetRegistry}`);
    }

    _acpAgentInstallCommand(agentId, clientOs = '', installHint = '', { useNpmMirror = false, registry = '' } = {}) {
        const id = String(agentId || '').trim().toLowerCase();
        const isWin = String(clientOs || '').toLowerCase().startsWith('win');
        const npmFlags = '--no-audit --no-fund --fetch-retries=5 --loglevel=info';
        let base = '';
        switch (id) {
            case 'antigravity':
                return isWin
                    ? 'irm https://antigravity.google/cli/install.ps1 | iex'
                    : 'curl -fL --progress-bar --retry 3 --retry-delay 2 --connect-timeout 15 https://antigravity.google/cli/install.sh | bash';
            case 'claude':
                base = `npm install -g ${npmFlags} @anthropic-ai/claude-code @agentclientprotocol/claude-agent-acp`;
                break;
            case 'codex':
                base = `npm install -g ${npmFlags} @openai/codex @agentclientprotocol/codex-acp`;
                break;
            case 'pi':
                base = `npm install -g ${npmFlags} @earendil-works/pi-coding-agent@1 @openma/pi-acp`;
                break;
            case 'opencode':
                if (!isWin) {
                    return 'curl -fL --progress-bar --retry 3 --retry-delay 2 --connect-timeout 15 https://opencode.ai/install | bash';
                }
                base = `npm install -g ${npmFlags} opencode-ai`;
                break;
            case 'qoder':
                base = `npm install -g ${npmFlags} @qoder-ai/qodercli`;
                break;
            default: {
                const hint = String(installHint || '').trim();
                const m = hint.match(/`([^`]+)`/);
                base = m ? m[1].trim() : '';
                break;
            }
        }
        if (registry) return this._applyNpmMirrorToCommand(base, registry);
        return useNpmMirror ? this._applyNpmMirrorToCommand(base, true) : base;
    }

    _acpAdapterInstallCommand(agentId, { useMirror = false, registry = '' } = {}) {
        const id = String(agentId || '').trim().toLowerCase();
        const npmFlags = '--no-audit --no-fund --fetch-retries=5 --loglevel=info';
        const pkgMap = {
            claude: '@agentclientprotocol/claude-agent-acp',
            codex: '@agentclientprotocol/codex-acp',
            pi: '@openma/pi-acp',
        };
        const pkg = pkgMap[id];
        if (!pkg) return '';
        const base = `npm install -g ${npmFlags} ${pkg}`;
        if (registry) return this._applyNpmMirrorToCommand(base, registry);
        const shouldMirror = useMirror || this._readAcpInstallNpmMirrorPref();
        return shouldMirror ? this._applyNpmMirrorToCommand(base, true) : base;
    }

    _deviceOmtcVersion(deviceId) {
        const lists = [this.allDevices, this.devices, this.clients];
        for (const list of lists) {
            if (!Array.isArray(list)) continue;
            const found = list.find(d => d && (d.id === deviceId || d.device_id === deviceId));
            const ver = String(found?.client_version || '').trim();
            if (ver) return ver;
        }
        return '';
    }

    _omtcSupportsModernClaudeAdapter(deviceId) {
        const ver = this._deviceOmtcVersion(deviceId);
        if (!ver) return true;
        const m = ver.match(/^v?(\d+)\.(\d+)\.(\d+)/);
        if (!m) return true;
        const [maj, min, pat] = [Number(m[1]), Number(m[2]), Number(m[3])];
        if (maj !== 5) return maj > 5;
        if (min !== 13) return min > 13;
        return pat >= 2;
    }

    async _installOnDevice({
        deviceId,
        agentId,
        agentName,
        host,
        adapter = false,
        mirror = false,
        registry = '',
        create = false,
        mode = '',
        onStateChange = null,
        onRestartAdapter = null,
    }) {
        const target = () => this._deviceViewerTarget?.(deviceId, this.allDevices) || this._deviceViewerTarget?.(deviceId, this.devices);
        const device = target();
        if (!device || !host) {
            this.showToast?.(this.t('device_upgrade_omtc_offline'), 'error');
            return;
        }
        if (agentId === 'claude' && !this._omtcSupportsModernClaudeAdapter(deviceId)) {
            const ver = this._deviceOmtcVersion(deviceId);
            this.showToast?.(this.t('acp_legacy_adapter_omtc_upgrade_required', { version: ver }), 'error');
            return;
        }
        const regCheck = this._validateNpmRegistryUrl(registry);
        if (!regCheck.ok) {
            this.showToast?.(this.t('acp_install_mirror_invalid'), 'error');
            return;
        }
        const effectiveRegistry = regCheck.url;
        const effectiveMirror = Boolean(effectiveRegistry || mirror);
        const key = JSON.stringify([device.profileId, deviceId, agentId]);
        const jobs = this._deviceInstallerJobs ||= new Map();
        if (jobs.has(key)) {
            this.showToast?.(this.t('acp_install_bar_running', { name: agentName }));
            return;
        }
        const job = { id: crypto.randomUUID() };
        const offline = this._cachedSessionReason?.(deviceId);
        if (offline) return this.showToast?.(offline, 'error');
        jobs.set(key, job);
        const isAdapterUpgrade = mode === 'adapter_upgrade';
        const panel = document.createElement('div');
        panel.className = 'acp-restart-bar acp-runtime-install is-running';
        const head = document.createElement('div');
        head.className = 'acp-runtime-install-head';
        const icon = document.createElement('span');
        icon.className = 'acp-runtime-install-icon';
        icon.setAttribute('aria-hidden', 'true');
        const status = document.createElement('span');
        status.className = 'acp-runtime-install-status';
        status.setAttribute('role', 'status');
        head.append(icon, status);
        const actionsWrap = document.createElement('div');
        actionsWrap.className = 'acp-runtime-install-actions';
        const log = document.createElement('details');
        const summary = document.createElement('summary');
        const lines = document.createElement('pre');
        summary.textContent = this.t('acp_runtime_log');
        log.append(summary, lines);
        log.hidden = true;
        panel.append(head, actionsWrap, log);
        panel.dataset.deviceId = deviceId;
        panel.dataset.agentId = agentId;
        for (const prev of host.querySelectorAll('.acp-runtime-install')) {
            if (prev.dataset.deviceId === deviceId && prev.dataset.agentId === agentId) prev.remove();
            else prev.hidden = true;
        }
        const installBox = host.querySelector('#newAcpInstallBox');
        if (installBox) {
            if (installBox.hidden) installBox.after(panel);
            else installBox.append(panel);
        } else {
            host.prepend(panel);
        }
        const setVisualState = (stateName) => {
            panel.classList.remove('is-running', 'is-succeeded', 'is-failed', 'is-cancelled');
            panel.classList.add(`is-${stateName}`);
            icon.textContent = stateName === 'succeeded' ? '✓'
                : stateName === 'failed' ? '!'
                : stateName === 'cancelled' ? '–' : '';
        };
        const action = (label, fn, { primary = false } = {}) => {
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = primary ? 'acp-restart-btn primary' : 'acp-restart-btn';
            btn.textContent = this.t(label, { name: agentName });
            btn.addEventListener('click', fn);
            actionsWrap.appendChild(btn);
            return btn;
        };
        const query = async op => {
            const live = target();
            if (!live || live.profileId !== device.profileId || live.wireDeviceId !== device.wireDeviceId) throw new Error(this.t('device_upgrade_omtc_offline'));
            const reqPayload = {
                kind: 'runtime',
                action: op,
                agent: agentId,
                adapter,
                mirror: effectiveMirror,
                job_id: job.id,
            };
            if (effectiveRegistry) reqPayload.registry = effectiveRegistry;
            const page = await this._requestDeviceCatalog(live, { op: 'agent_resources', request: reqPayload });
            const data = page?.agent_resources;
            if (!data || data.error === 'Unsupported resource type') return { error: this.t('acp_runtime_update') };
            return data;
        };
        let cancelling = false;
        const cancel = action('cancel', async () => {
            cancelling = true;
            cancel.disabled = true;
            try {
                const result = await query('cancel');
                if (result.error) throw new Error(result.error);
            } catch (e) {
                cancelling = false;
                cancel.disabled = false;
                this.showToast?.(e.message, 'error');
            }
        });
        cancel.disabled = true;
        onStateChange?.('running');
        const running = this.t(isAdapterUpgrade ? 'acp_adapter_upgrade_running' : 'acp_install_bar_running', { name: agentName });
        status.textContent = running;
        const generation = this._newSessionDialogGen;
        const inDialog = () => host.id === 'newAcpPanel' && generation === this._newSessionDialogGen
            && document.getElementById('newSessionModal')?.style.display !== 'none'
            && this._selectedNewSessionDeviceId() === deviceId && document.getElementById('newAcpAgentSelect')?.value === agentId;
        let succeeded = false;
        let mirrorPickerEl = null;
        const addSwitchMirrorAction = () => {
            if (!this._acpAgentUsesNpm?.(agentId, '')) return;
            action('acp_install_switch_mirror', () => {
                if (mirrorPickerEl) {
                    mirrorPickerEl.remove();
                    mirrorPickerEl = null;
                    return;
                }
                const picker = this._buildNpmMirrorPicker({
                    initialRegistry: effectiveRegistry || this._readAcpInstallNpmRegistryPref(),
                    confirmLabel: this.t('acp_install_apply_mirror'),
                    onConfirm: (nextReg) => {
                        void this._installOnDevice({
                            deviceId,
                            agentId,
                            agentName,
                            host,
                            adapter,
                            mirror: Boolean(nextReg),
                            registry: nextReg,
                            create,
                            mode,
                            onStateChange,
                            onRestartAdapter,
                        });
                    },
                    onCancel: () => {
                        mirrorPickerEl?.remove();
                        mirrorPickerEl = null;
                    },
                });
                mirrorPickerEl = picker.el;
                panel.insertBefore(mirrorPickerEl, log);
                picker.input.focus();
            });
        };
        try {
            let op = 'start';
            const deadline = Date.now() + 16 * 60 * 1000;
            let misses = 0;
            while (Date.now() < deadline) {
                let data;
                try {
                    data = await query(op);
                    misses = 0;
                    cancel.disabled = cancelling;
                } catch (e) {
                    if (++misses >= 3 && target() && !this._cachedSessionReason?.(deviceId)) throw e;
                    status.textContent = this.t('acp_runtime_wait');
                    await new Promise(resolve => setTimeout(resolve, 3500));
                    op = 'status';
                    continue;
                }
                if (data.error) throw new Error(data.error);
                if (data.id !== job.id) throw new Error(this.t('acp_runtime_update'));
                lines.textContent = (data.log || []).join('\n');
                log.hidden = !lines.textContent;
                if (data.state === 'running') {
                    status.textContent = running;
                    op = 'status';
                    await new Promise(resolve => setTimeout(resolve, 1500));
                    continue;
                }
                if (data.state === 'cancelled') {
                    setVisualState('cancelled');
                    status.textContent = this.t('acp_install_bar_cancelled', { name: agentName });
                    action('retry', () => this._installOnDevice({ deviceId, agentId, agentName, host, adapter, mirror: effectiveMirror, registry: effectiveRegistry, create, mode, onStateChange, onRestartAdapter }));
                    addSwitchMirrorAction();
                    return;
                }
                if (data.state !== 'succeeded') {
                    const code = data.state === 'not_found' ? this.t('acp_runtime_missing')
                        : data.state === 'timeout' ? this.t('acp_runtime_timeout') : data.failure || data.state;
                    throw new Error(this.t('acp_runtime_failed', { name: agentName, code }));
                }
                succeeded = true;
                setVisualState('succeeded');
                status.textContent = this.t(
                    isAdapterUpgrade ? 'acp_adapter_upgrade_succeeded' : 'acp_install_bar_succeeded',
                    { name: agentName },
                );
                this._deviceAcpAgents?.delete(deviceId);
                onStateChange?.('succeeded');
                this.showToast?.(status.textContent, 'success');
                if (inDialog()) {
                    await this._recheckNewSessionAcpAgents();
                    if (create && inDialog() && document.getElementById('newAcpAgentSelect')?.selectedOptions[0]?.dataset.available === '1') {
                        await this.createSession().catch(error => this.showModalError(error.message));
                    }
                } else {
                    const live = target();
                    if (live && live.profileId === device.profileId) await this._requestDeviceCatalog(live, null).catch(() => {});
                    if (isAdapterUpgrade) {
                        if (typeof onRestartAdapter === 'function') {
                            action('acp_adapter_restart_now', () => {
                                panel.remove();
                                onRestartAdapter();
                            }, { primary: true });
                            action('acp_adapter_upgrade_continue', () => panel.remove());
                        } else {
                            action('acp_adapter_upgrade_continue', () => panel.remove(), { primary: true });
                            action('acp_install_create_now', () => this.openNewSessionDialog(deviceId, { sessionKind: 'acp', agentId }));
                        }
                    } else {
                        action('acp_install_create_now', () => this.openNewSessionDialog(deviceId, { sessionKind: 'acp', agentId }));
                    }
                }
                return;
            }
            throw new Error(this.t('acp_runtime_timeout'));
        } catch (e) {
            setVisualState('failed');
            status.textContent = e.message;
            this.showToast?.(e.message, 'error');
            action('retry', () => this._installOnDevice({ deviceId, agentId, agentName, host, adapter, mirror: effectiveMirror, registry: effectiveRegistry, create, mode, onStateChange, onRestartAdapter }));
            addSwitchMirrorAction();
        } finally {
            jobs.delete(key);
            cancel.remove();
            if (!(succeeded && isAdapterUpgrade)) {
                action('close', () => {
                    panel.remove();
                    if (!succeeded) onStateChange?.('dismissed_incomplete');
                });
            }
        }
    }

    async _launchAcpHelperTerminal({
        deviceId,
        agentId,
        agentName,
        rawCmd,
        sessionName,
        trackInstall = false,
        usesNpm = false,
        cwd = '',
    }) {
        const cmdText = String(rawCmd || '').trim();
        if (!deviceId || !cmdText) return;
        return this._runExclusiveUiAction(`acpHelperTerminal:${deviceId}:${agentId || 'agent'}`, {}, async () => {
            const client = (this.clients || []).find(
                c => c && (c.device_id === deviceId || c.id === deviceId),
            ) || null;
            const defaults = this._resolveNewSessionDefaults(client || {}, deviceId);
            const body = {
                device_id: deviceId,
                client_key: client?.client_key || '',
                name: sessionName,
            };
            if (this.term) {
                body.cols = this.term.cols;
                body.rows = this.term.rows;
            }
            if (!await this._localCreateStorageWritable()) {
                this.showToast?.(this._sessionT('session_create_storage_unavailable'), 'error');
                return;
            }
            const session = await this.api('POST', '/api/v1/terminal/sessions', body);
            if (!session) return;
            const clientOs = String(client?.client_os || client?.os || '');
            const bootstrapCmd = trackInstall
                ? (this._wrapInstallCommandWithSentinel(cmdText, defaults.cmd, clientOs) || cmdText)
                : cmdText;
            this._registerLocalCreate(session.id, {
                cmd: defaults.cmd,
                args: defaults.args,
                cwd: cwd || defaults.cwd,
                name: sessionName,
                deviceId,
            });
            if (trackInstall) {
                this._startAcpInstallJob?.({
                    sessionId: session.id,
                    deviceId,
                    agentId,
                    agentName: agentName || agentId || 'Agent',
                    rawCmd: cmdText,
                    shellCmd: defaults.cmd || '',
                    clientOs,
                    usesNpm: Boolean(usesNpm),
                });
            }
            this._queueSessionBootstrapInput?.(session.id, bootstrapCmd, deviceId);
            this._deviceAcpAgents?.delete(deviceId);
            await this.fetchSessions();
            if (!Array.isArray(this.sessions)) this.sessions = [];
            if (!this.sessions.some(item => item && item.id === session.id)) {
                this.sessions.push({ device_id: deviceId, ...session });
            }
            this.connectTerminal(session.id);
        }).catch((e) => {
            this.showToast?.(e?.message || this.t('acp_send_failed'), 'error');
        });
    }

    async _launchAcpAdapterInstallerFromSession({
        host,
        deviceId,
        agentId,
        agentName,
        useMirror = false,
        registry = '',
        upgradePi = false,
        cwd = '',
        fromLegacyBanner = false,
        onStateChange = null,
        onRestartAdapter = null,
    }) {
        if (upgradePi && agentId !== 'pi') return;
        const explicitReg = String(registry || '').trim();
        const effectiveRegistry = explicitReg
            ? (this._validateNpmRegistryUrl(explicitReg).url)
            : (useMirror ? this._validateNpmRegistryUrl(this._readAcpInstallNpmRegistryPref()).url || 'https://registry.npmmirror.com' : '');
        const rawCmd = upgradePi
            ? this._acpAgentInstallCommand('pi', '', '', { useNpmMirror: this._readAcpInstallNpmMirrorPref() })
            : this._acpAdapterInstallCommand(agentId, { useMirror: Boolean(effectiveRegistry || useMirror), registry: effectiveRegistry });
        if (!rawCmd) return;
        if (host) {
            return this._installOnDevice({
                deviceId,
                agentId,
                agentName,
                host,
                adapter: !upgradePi,
                mirror: Boolean(effectiveRegistry || rawCmd.includes('--registry=')),
                registry: effectiveRegistry,
                mode: fromLegacyBanner ? 'adapter_upgrade' : '',
                onStateChange,
                onRestartAdapter,
            });
        }
        const sessionName = this.t('acp_install_session_name', { name: agentName || agentId || 'Agent' });
        return this._launchAcpHelperTerminal({
            deviceId,
            agentId,
            agentName,
            rawCmd,
            sessionName,
            trackInstall: true,
            usesNpm: true,
            cwd,
        });
    }

    // Run the built-in npm command in a child shell, keeping the user's shell
    // and npm configuration unchanged. omtc probes ~/.npm-global/bin on each scan.
    _userNpmInstallCommand(cmd) {
        if (!/^npm install -g (?:--registry=https:\/\/[\w./:-]+ )?--no-audit --no-fund --fetch-retries=5 --loglevel=info [@\w./ -]+$/.test(cmd)) return cmd;
        const mirror = cmd.includes('--registry=');
        // nodejs.org/dist/v24.24.0/SHASUMS256.txt
        const script = [
            'prefix="${HOME:?HOME is required}/.npm-global";',
            'export PATH="$prefix/bin:$PATH";',
            'if ! npm --version >/dev/null 2>&1; then',
            'case "$(uname -s)-$(uname -m)" in',
            'Linux-x86_64) arch=linux-x64; hash=dde10a3a9dc4b3a942ecd0aef322dd9ed3ad869eebe7988cfba8101efd6ea937;;',
            'Linux-aarch64|Linux-arm64) arch=linux-arm64; hash=b6f6681e3560e4d61ffbcd6686e25640624276f4b6b28015647bbeee0fb9a5a8;;',
            'Darwin-x86_64) arch=darwin-x64; hash=584e8ea7a28ae61bd74d550c23883026b6febf7c0def35588a0ff62128875272;;',
            'Darwin-arm64) arch=darwin-arm64; hash=a729e07b7a04780eaf657544ab0a6d6c25a64a06f835cbc4caf50d9fe4126e14;;',
            '*) echo "Unsupported Node.js platform: $(uname -sm)" >&2; exit 1;; esac;',
            'echo "Installing Node.js v24.24.0 and npm in $prefix";',
            'mkdir -p "$prefix/bin"; tmp=$(mktemp -d "$prefix/.node.XXXXXXXX");',
            String.raw`trap "rm -rf \"\$tmp\"" EXIT;`,
            'name=node-v24.24.0-$arch; file="$tmp/node.tar.gz";',
            'download() { url="$1/v24.24.0/$name.tar.gz"; if command -v curl >/dev/null; then curl -fL --retry 2 --connect-timeout 15 -o "$file" "$url"; else wget -O "$file" "$url"; fi; };',
            mirror ? 'download https://npmmirror.com/mirrors/node || download https://nodejs.org/dist;' : 'download https://nodejs.org/dist;',
            'if command -v sha256sum >/dev/null; then digest=$(sha256sum < "$file"); else digest=$(shasum -a 256 < "$file"); fi;',
            '[ "${digest%% *}" = "$hash" ] || { echo "Node.js SHA-256 mismatch" >&2; exit 1; };',
            'tar -xzf "$file" -C "$tmp"; "$tmp/$name/bin/node" --version;',
            'if [ ! -d "$prefix/$name" ]; then mv "$tmp/$name" "$prefix/"; fi;',
            'for tool in node npm npx; do if [ ! -e "$prefix/bin/$tool" ]; then ln -s "../$name/bin/$tool" "$prefix/bin/$tool"; fi; done;',
            'export npm_config_prefix="$prefix";',
            'elif [ ! -w "$(npm root -g)" ] || [ ! -w "$(npm prefix -g)/bin" ]; then',
            'export npm_config_prefix="$prefix"; fi;',
            'exec "$@"',
        ].join(' ');
        return `sh -ec '${script}' omt ${cmd}`;
    }

    _wrapInstallCommandWithSentinel(rawCmd, shellCmd = '', clientOs = '') {
        let clean = String(rawCmd || '').trim();
        if (!clean) return '';
        const os = String(clientOs || '').toLowerCase();
        const shell = String(shellCmd || '').trim().toLowerCase();
        if (os.startsWith('win') || /(?:powershell|pwsh|cmd)(?:\.exe)?$/i.test(shell)) {
            if (/\bcmd(?:\.exe)?$/i.test(shell)) {
                return `${clean} && echo OMT_AGENT_INSTALL_^EXIT:0 || echo OMT_AGENT_INSTALL_^EXIT:1`;
            }
            return `${clean}; $omtEc = if ($LASTEXITCODE -ne $null) { $LASTEXITCODE } elseif ($?) { 0 } else { 1 }; Write-Host ("OMT_AGENT_INSTALL_EXIT:" + $omtEc)`;
        }
        clean = this._userNpmInstallCommand(clean);
        if (/\bfish$/i.test(shell)) {
            return `${clean}; set __omt_ec $status; printf '\\nOMT_AGENT_INSTALL_EXIT:%s\\n' $__omt_ec`;
        }
        return `${clean}; __omt_ec=$?; printf '\\nOMT_AGENT_INSTALL_EXIT:%s\\n' "$__omt_ec"`;
    }

    _toggleNewSessionAcpInstallMirror(enabled) {
        this._writeAcpInstallNpmMirrorPref(enabled);
        const cmdInput = document.getElementById('newAcpInstallCmd');
        if (!cmdInput) return;
        const updated = this._applyNpmMirrorToCommand(cmdInput.value, enabled);
        if (updated) cmdInput.value = updated;
    }

    _selectNewSessionAcpRegistry(registryUrl) {
        const check = this._validateNpmRegistryUrl(registryUrl);
        if (!check.ok) return;
        this._writeAcpInstallNpmRegistryPref(check.url || 'https://registry.npmjs.org');
        this._writeAcpInstallNpmMirrorPref(Boolean(check.url));
        const inputEl = document.getElementById('newAcpInstallRegistryInput');
        if (inputEl && document.activeElement !== inputEl) {
            inputEl.value = check.url || 'https://registry.npmjs.org';
        }
        const cmdInput = document.getElementById('newAcpInstallCmd');
        if (cmdInput) {
            const updated = this._applyNpmMirrorToCommand(cmdInput.value, check.url || 'https://registry.npmjs.org');
            if (updated) cmdInput.value = updated;
        }
        this._renderNewSessionAcpMirrorCandidates();
    }

    _renderNewSessionAcpMirrorCandidates() {
        const listEl = document.getElementById('newAcpInstallMirrorCandidates');
        const inputEl = document.getElementById('newAcpInstallRegistryInput');
        if (!listEl) return;
        const norm = (u) => String(u || '').trim().replace(/\/+$/, '').toLowerCase();
        const currentUrl = norm(inputEl?.value || (this._readAcpInstallNpmMirrorPref() ? this._readAcpInstallNpmRegistryPref() : 'https://registry.npmjs.org'));
        listEl.textContent = '';
        for (const item of this._npmMirrorPresetList()) {
            const btn = document.createElement('button');
            btn.type = 'button';
            const active = norm(item.url) === currentUrl;
            btn.className = 'acp-install-mirror-chip' + (active ? ' is-active' : '');
            btn.dataset.mirrorUrl = item.url;
            btn.setAttribute('role', 'option');
            btn.setAttribute('aria-selected', String(active));
            const nameSpan = document.createElement('span');
            nameSpan.textContent = item.label;
            btn.appendChild(nameSpan);
            if (item.region) {
                const regionSpan = document.createElement('span');
                regionSpan.className = 'omt-npm-mirror-region';
                regionSpan.textContent = item.region;
                btn.appendChild(regionSpan);
            }
            btn.addEventListener('click', () => {
                if (inputEl) inputEl.value = item.url;
                this._selectNewSessionAcpRegistry(item.url);
            });
            listEl.appendChild(btn);
        }
        if (inputEl && !inputEl.dataset.omtMirrorBound) {
            inputEl.dataset.omtMirrorBound = '1';
            inputEl.addEventListener('input', () => {
                this._selectNewSessionAcpRegistry(inputEl.value);
            });
        }
    }

    _selectedNewSessionClientOs() {
        const selectedVal = document.getElementById('newDeviceId')?.value || '';
        const client = (this.clients || []).find(c => this._newSessionConnectionValue(c) === selectedVal);
        return String(client?.client_os || client?.os || '');
    }

    _renderNewSessionAcpInstallPrompt() {
        const box = document.getElementById('newAcpInstallBox');
        if (!box) return;
        const select = document.getElementById('newAcpAgentSelect');
        const selectedOpt = select?.selectedOptions?.[0] || null;
        const deviceId = this._selectedNewSessionDeviceId();
        const missing = Boolean(deviceId && selectedOpt && selectedOpt.dataset?.available === '0');
        for (const progress of document.querySelectorAll('#newAcpPanel .acp-runtime-install')) {
            progress.hidden = progress.dataset.deviceId !== deviceId || progress.dataset.agentId !== select?.value;
            if (progress.hidden) continue;
            // Rechecking after installation can hide the prompt while the result is still useful.
            if (missing && progress.parentElement !== box) box.append(progress);
            if (!missing && progress.parentElement === box) box.after(progress);
        }
        const upgrade = document.getElementById('newAcpUpgradeBtn');
        if (upgrade) {
            upgrade.hidden = missing || !this._deviceAcpAgents?.has(deviceId) || !selectedOpt || !this._acpAgentInstallCommand(select.value, this._selectedNewSessionClientOs());
            upgrade.classList.toggle('is-recommended', !upgrade.hidden && selectedOpt?.dataset?.adapterUpgrade === '1');
        }
        box.hidden = !missing;
        if (!missing) return;

        const agentId = (selectedOpt.dataset.agentId || selectedOpt.value || '').trim();
        const agentName = (selectedOpt.dataset.agentName || agentId || 'Agent').trim();
        const installHint = (selectedOpt.dataset.installHint || selectedOpt.title || '').trim();
        const clientOs = this._selectedNewSessionClientOs();
        const usesNpm = this._acpAgentUsesNpm(agentId, clientOs);
        const useNpmMirror = usesNpm && this._readAcpInstallNpmMirrorPref();
        const savedReg = useNpmMirror ? this._readAcpInstallNpmRegistryPref() : 'https://registry.npmjs.org';
        const regClean = this._validateNpmRegistryUrl(savedReg).url;
        const cmd = this._acpAgentInstallCommand(agentId, clientOs, installHint, { useNpmMirror: Boolean(regClean), registry: regClean });
        const textEl = document.getElementById('newAcpInstallText');
        const cmdInput = document.getElementById('newAcpInstallCmd');
        const mirrorRow = document.getElementById('newAcpInstallMirrorRow');
        const registryInput = document.getElementById('newAcpInstallRegistryInput');
        if (mirrorRow) mirrorRow.hidden = !usesNpm;
        if (usesNpm) {
            if (registryInput && document.activeElement !== registryInput) {
                registryInput.value = regClean || 'https://registry.npmjs.org';
            }
            this._renderNewSessionAcpMirrorCandidates();
        }
        if (textEl) {
            textEl.textContent = (!cmd && installHint)
                ? this.t('acp_install_prompt_hint', { name: agentName, hint: installHint })
                : this.t('acp_install_prompt', { name: agentName });
        }
        if (cmdInput) {
            const key = `${deviceId}:${agentId}:${clientOs}`;
            if (cmdInput.dataset.agentKey !== key) {
                cmdInput.value = cmd;
                cmdInput.dataset.agentKey = key;
            }
        }
    }

    async _recheckNewSessionAcpAgents() {
        const deviceId = this._selectedNewSessionDeviceId();
        if (!deviceId) return;
        const select = document.getElementById('newAcpAgentSelect');
        const curAgent = (select?.value || document.getElementById('newAcpAgentId')?.value || '').trim();
        if (curAgent) this._nsExplicitAgentId = curAgent;
        this._deviceAcpAgents?.delete(deviceId);
        this._renderNewSessionAcpAgents({ skipProbe: false });
        await this._refreshAcpAgentsIfNeeded(deviceId);
    }

    async _launchAcpAgentInstaller({
        deviceId,
        clientKey,
        selectedVal,
        agentId,
        agentName,
        installCmd,
        createAfterInstall = false,
        cwd,
        groupName,
        split,
        slot,
        triggerBtn,
    }) {
        const cmdText = String(installCmd || '').trim();
        if (!cmdText) {
            this.showModalError(this.t('acp_install_cmd_required'));
            document.getElementById('newAcpInstallCmd')?.focus?.();
            return;
        }
        const clientOs = this._selectedNewSessionClientOs();
        const regMatch = cmdText.match(/\s--registry=(\S+)/);
        const parsedReg = regMatch ? this._validateNpmRegistryUrl(regMatch[1]) : { ok: true, url: '' };
        const effectiveRegistry = parsedReg.ok ? parsedReg.url : '';
        const expectedCmd = this._acpAgentInstallCommand(agentId, clientOs, '', {
            useNpmMirror: Boolean(effectiveRegistry),
            registry: effectiveRegistry,
        });
        if (parsedReg.ok && cmdText === expectedCmd && typeof this._requestDeviceCatalog === 'function') {
            return this._installOnDevice({
                deviceId,
                agentId,
                agentName,
                mirror: Boolean(effectiveRegistry),
                registry: effectiveRegistry,
                create: createAfterInstall,
                host: document.getElementById('newAcpPanel'),
            });
        }
        const dialogGen = this._newSessionDialogGen;
        return this._runExclusiveUiAction('newSession:installAcpAgent', {
            button: triggerBtn || '#newAcpInstallBtn',
        }, async () => {
            this._setNewSessionCreatingUi?.(true, 'session_creating_request');
            try {
                const client = (this.clients || []).find(c => this._newSessionConnectionValue(c) === selectedVal);
                const defaults = this._resolveNewSessionDefaults(client || {}, deviceId);
                const sessionName = this.t('acp_install_session_name', { name: agentName || agentId || 'Agent' });
                const body = { device_id: deviceId, client_key: clientKey, name: sessionName };
                if (groupName && Array.from(groupName).length <= 256) body.group_name = groupName;
                if (this.term) {
                    body.cols = this.term.cols;
                    body.rows = this.term.rows;
                } else {
                    const el = document.getElementById('terminalArea');
                    if (el && el.offsetWidth > 0 && el.offsetHeight > 0) {
                        body.cols = Math.max(80, Math.floor((el.offsetWidth - 8) / 8.4));
                        body.rows = Math.max(24, Math.floor((el.offsetHeight - 8) / 17));
                    }
                }
                if (!await this._localCreateStorageWritable()) {
                    const err = new Error(this._sessionT('session_create_storage_unavailable'));
                    err.omtCode = 'OMT-S101';
                    throw err;
                }
                const session = await this.api('POST', '/api/v1/terminal/sessions', body);
                if (!session) return;
                if (this._newSessionDialogGen === dialogGen) {
                    this._setNewSessionCreatingUi?.(true, 'session_creating_connecting');
                }
                const clientOs = String(client?.client_os || client?.os || '');
                const wrappedCmd = this._wrapInstallCommandWithSentinel(cmdText, defaults.cmd, clientOs);
                this._registerLocalCreate(session.id, {
                    cmd: defaults.cmd,
                    args: defaults.args,
                    cwd: cwd || defaults.cwd,
                    name: sessionName,
                    deviceId,
                });
                this._startAcpInstallJob?.({
                    sessionId: session.id,
                    deviceId,
                    agentId,
                    agentName: agentName || agentId || 'Agent',
                    rawCmd: cmdText,
                    shellCmd: defaults.cmd || '',
                    clientOs,
                    usesNpm: this._acpAgentUsesNpm(agentId, clientOs) || /\bnpm\s+(?:install|i)\b/i.test(cmdText),
                });
                this._queueSessionBootstrapInput?.(session.id, wrappedCmd || cmdText, deviceId);
                this._deviceAcpAgents?.delete(deviceId);
                this._rememberNewSessionDevice(selectedVal);
                if (split && (this._splitView !== split || split.createSlot !== slot)) {
                    await this.fetchSessions();
                    return;
                }
                await this.fetchSessions();
                const stillOwnsDialog = (this._newSessionDialogGen === dialogGen)
                    && (!split || (this._splitView === split && split.createSlot === slot));
                this._emitCdpEvent?.('session_created', { id: session.id, name: session.name, status: session.status || 'starting' });
                if (!stillOwnsDialog) return;
                this.closeNewSessionDialog({ keepSplitSlot: true });
                if (split) await this._splitPlaceCreated(split, slot, { device_id: deviceId, ...session });
                else {
                    if (!Array.isArray(this.sessions)) this.sessions = [];
                    if (!this.sessions.some(item => item && item.id === session.id)) {
                        this.sessions.push({ device_id: deviceId, ...session });
                    }
                    this.connectTerminal(session.id);
                }
            } finally {
                if (this._newSessionDialogGen === dialogGen) {
                    this._setNewSessionCreatingUi?.(false);
                }
            }
        }).catch((e) => {
            if (this._newSessionDialogGen !== dialogGen) return;
            this.showModalError(this._errorCodeLine(e.omtCode || 'CONNECT_SESSION_CREATE_FAILED', e.message));
        });
    }

    async _installSelectedMissingAcpAgent(triggerBtn) {
        const selectedVal = document.getElementById('newDeviceId')?.value || '';
        if (!selectedVal) {
            this.showModalError(this.t('new_session_required'));
            return;
        }
        const colonIdx = selectedVal.indexOf(':');
        const deviceId = selectedVal.substring(0, colonIdx);
        const clientKey = selectedVal.substring(colonIdx + 1);
        const select = document.getElementById('newAcpAgentSelect');
        const selectedOpt = select?.selectedOptions?.[0] || null;
        const agentId = (select?.value || document.getElementById('newAcpAgentId')?.value || '').trim();
        const agentName = (selectedOpt?.dataset?.agentName || agentId || 'Agent').trim();
        const installHint = (selectedOpt?.dataset?.installHint || selectedOpt?.title || '').trim();
        const cmdInput = document.getElementById('newAcpInstallCmd');
        const clientOs = this._selectedNewSessionClientOs();
        const useNpmMirror = this._acpAgentUsesNpm(agentId, clientOs) && this._readAcpInstallNpmMirrorPref();
        const installCmd = (cmdInput?.value || '').trim()
            || this._acpAgentInstallCommand(agentId, clientOs, installHint, { useNpmMirror });
        const cwd = (document.getElementById('newAcpCwd')?.value || '').trim()
            || this.getDeviceAcpDefaultCwd?.(deviceId) || '';
        const groupName = (document.getElementById('newGroupName')?.value || '').trim();
        const split = this._splitView;
        const slot = split?.createSlot;
        return this._launchAcpAgentInstaller({
            deviceId,
            clientKey,
            selectedVal,
            agentId,
            agentName,
            installCmd,
            cwd,
            groupName,
            split,
            slot,
            triggerBtn,
        });
    }

    _selectNewAcpAgent(el) {
        const select = document.getElementById('newAcpAgentSelect');
        const input = document.getElementById('newAcpAgentId');
        const id = (el?.dataset?.agentId || el?.value || '').trim();
        if (!id) return;
        if (input) input.value = id;
        if (select) select.value = id;
        this._nsExplicitAgentId = id;
        this._nsUserPickedProvider = false;
        const devId = this._selectedNewSessionDeviceId();
        if (devId) {
            this._setDeviceLastAcpAgent(devId, id);
            this._renderNewSessionAcpProviders(devId);
        }
        this._renderNewSessionAcpInstallPrompt();
        this._resetNsAcpResume?.();
        this._updateAutoAcpSessionName?.();
        const selectedOpt = select?.selectedOptions?.[0];
        if (devId && selectedOpt?.dataset?.available !== '0') {
            this._prefetchNsAcpResumeSessions?.(devId, id);
        }
    }

    _resetNsAcpResume({ keepOpen = false } = {}) {
        const prevGen = this._nsAcpResume?.gen || 0;
        this._nsAcpResume = {
            open: Boolean(keepOpen),
            loading: false,
            items: [],
            nextCursor: null,
            supportsFork: true,
            error: '',
            selected: null,
            lastCleared: null,
            deselectedId: null,
            fork: false,
            filter: '',
            activeIdx: -1,
            loadedKey: '',
            gen: prevGen + 1,
        };
        const filterEl = document.getElementById('newAcpResumeFilter');
        if (filterEl) filterEl.value = '';
        this._renderNsAcpResumeUi();
    }

    _ensureNsAcpResumeState() {
        return this._nsAcpResume || (this._nsAcpResume = {
            open: false,
            loading: false,
            items: [],
            nextCursor: null,
            supportsFork: true,
            error: '',
            selected: null,
            lastCleared: null,
            deselectedId: null,
            fork: false,
            filter: '',
            activeIdx: -1,
            loadedKey: '',
            gen: 0,
        });
    }

    _bindNsAcpResumeKeys() {
        const filterEl = document.getElementById('newAcpResumeFilter');
        if (!filterEl || filterEl.dataset.resumeKeysBound) return;
        filterEl.dataset.resumeKeysBound = '1';
        filterEl.addEventListener('keydown', (ev) => {
            const st = this._ensureNsAcpResumeState();
            if (!st.open) return;
            const list = this._filteredNsAcpResumeItems(st);
            if (ev.key === 'ArrowDown' || ev.key === 'ArrowUp') {
                if (!list.length) return;
                ev.preventDefault();
                if (st.activeIdx < 0) {
                    st.activeIdx = ev.key === 'ArrowDown' ? 0 : list.length - 1;
                } else {
                    const step = ev.key === 'ArrowDown' ? 1 : -1;
                    st.activeIdx = (st.activeIdx + step + list.length) % list.length;
                }
                this._renderNsAcpResumeUi();
                document.querySelector('#newAcpResumeList .is-focused')?.scrollIntoView?.({ block: 'nearest' });
            } else if (ev.key === 'Enter') {
                ev.preventDefault();
                const picked = (st.activeIdx >= 0 ? list[st.activeIdx] : null) || list[0];
                if (picked) {
                    this._selectNsAcpResumeItem(picked);
                }
            } else if (ev.key === 'Escape') {
                ev.preventDefault();
                ev.stopPropagation();
                st.open = false;
                this._renderNsAcpResumeUi();
                document.getElementById('newAcpResumeToggleBtn')?.focus?.({ preventScroll: true });
            }
        });
    }

    _filteredNsAcpResumeItems(st) {
        const q = String(st?.filter || '').trim().toLowerCase();
        const items = st?.items || [];
        return q ? items.filter(s => `${s.title || ''} ${s.cwd || ''} ${s.session_id || ''}`.toLowerCase().includes(q)) : items;
    }

    _getFreshNsAcpResumeCache(key) {
        const entry = this._nsAcpResumeCache?.get?.(key);
        if (!entry) return null;
        if (Date.now() - entry.fetchedAt > 60_000) {
            this._nsAcpResumeCache.delete(key);
            return null;
        }
        return entry.page;
    }

    _prefetchNsAcpResumeSessions(deviceId, agentId) {
        if (!deviceId || !agentId || this._newSessionTrustState(deviceId) || typeof this._listDeviceAcpSessions !== 'function') return;
        if (this._deviceCatalogRequests?.get?.(deviceId)?.mutating) return;
        const key = `${deviceId}:${agentId}`;
        if (this._getFreshNsAcpResumeCache(key)) return;
        const inflight = this._nsAcpResumeInFlight ||= new Map();
        if (inflight.has(key)) return;
        const job = Promise.resolve(this._listDeviceAcpSessions(deviceId, agentId, { cursor: '' }))
            .then((page) => {
                if (page && typeof page === 'object') {
                    (this._nsAcpResumeCache ||= new Map()).set(key, { fetchedAt: Date.now(), page });
                }
                return page;
            })
            .catch(() => null)
            .finally(() => {
                if (inflight.get(key) === job) inflight.delete(key);
            });
        inflight.set(key, job);
    }

    _toggleNsAcpResumePicker() {
        const st = this._ensureNsAcpResumeState();
        this._bindNsAcpResumeKeys();
        st.open = !st.open;
        if (st.open) {
            const devId = this._selectedNewSessionDeviceId();
            const agentId = (document.getElementById('newAcpAgentSelect')?.value
                || document.getElementById('newAcpAgentId')?.value || '').trim();
            const key = `${devId}:${agentId}`;
            const cached = devId && agentId ? this._getFreshNsAcpResumeCache?.(key) : null;
            if (cached && st.loadedKey !== key) {
                st.items = Array.isArray(cached.sessions) ? cached.sessions.slice() : [];
                st.nextCursor = typeof cached.next_cursor === 'string' && cached.next_cursor ? cached.next_cursor : null;
                st.supportsFork = cached.supports_fork !== false;
                if (!st.supportsFork) st.fork = false;
                st.loadedKey = key;
                st.loading = false;
                st.error = '';
                st.activeIdx = -1;
            }
            this._renderNsAcpResumeUi();
            if (!st.loading && st.loadedKey !== key) {
                void this._loadNsAcpResumeSessions({ append: false });
            }
            setTimeout(() => document.getElementById('newAcpResumeFilter')?.focus?.({ preventScroll: true }), 0);
            return;
        }
        this._renderNsAcpResumeUi();
    }

    async _loadNsAcpResumeSessions({ append = false, force = false } = {}) {
        const st = this._ensureNsAcpResumeState();
        st.open = true;
        const deviceId = this._selectedNewSessionDeviceId();
        const agentId = (document.getElementById('newAcpAgentSelect')?.value
            || document.getElementById('newAcpAgentId')?.value || '').trim();
        const tr = (k, fb) => (typeof this.t === 'function' ? this.t(k) : fb);
        if (!deviceId || !agentId) {
            st.error = tr('acp_agent_required', 'Select an agent first.');
            st.loading = false;
            this._renderNsAcpResumeUi();
            return;
        }
        if (typeof this._listDeviceAcpSessions !== 'function') {
            st.error = tr('acp_resume_unsupported', 'Target device does not support listing historical ACP sessions yet.');
            st.loading = false;
            this._renderNsAcpResumeUi();
            return;
        }
        const key = `${deviceId}:${agentId}`;
        if (force) {
            this._nsAcpResumeCache?.delete?.(key);
        }
        const reqGen = ++st.gen;
        const cursor = append ? (st.nextCursor || '') : '';
        st.loading = true;
        st.error = '';
        if (!append) {
            st.items = [];
            st.nextCursor = null;
            st.activeIdx = -1;
        }
        this._renderNsAcpResumeUi();
        try {
            let page = null;
            if (!append && !force) {
                const inflight = this._nsAcpResumeInFlight?.get?.(key);
                if (inflight) {
                    page = await inflight;
                }
            }
            if (!page) {
                const opts = force ? { cursor, forceRefresh: true } : { cursor };
                page = await this._listDeviceAcpSessions(deviceId, agentId, opts);
            }
            if (this._nsAcpResume !== st || st.gen !== reqGen) return;
            const incoming = Array.isArray(page?.sessions) ? page.sessions : [];
            if (append) {
                const seen = new Set(st.items.map(s => s.session_id));
                for (const item of incoming) {
                    if (item?.session_id && !seen.has(item.session_id)) {
                        seen.add(item.session_id);
                        st.items.push(item);
                    }
                }
            } else {
                st.items = incoming.slice();
                if (page && typeof page === 'object') {
                    (this._nsAcpResumeCache ||= new Map()).set(key, { fetchedAt: Date.now(), page });
                }
            }
            st.nextCursor = typeof page?.next_cursor === 'string' && page.next_cursor ? page.next_cursor : null;
            st.supportsFork = page?.supports_fork !== false;
            if (!st.supportsFork) st.fork = false;
            st.loadedKey = key;
            st.loading = false;
        } catch (err) {
            if (this._nsAcpResume !== st || st.gen !== reqGen) return;
            st.loading = false;
            st.error = err?.message || tr('acp_resume_unsupported', 'Failed to list historical sessions.');
        }
        this._renderNsAcpResumeUi();
    }

    _selectNsAcpResumeItem(sessionObj, { toggle = false, closePicker = false } = {}) {
        if (!sessionObj || !sessionObj.session_id) return;
        const st = this._ensureNsAcpResumeState();
        const sid = String(sessionObj.session_id);
        if (toggle && st.selected?.session_id === sid) {
            st.lastCleared = {
                selected: st.selected,
                fork: Boolean(st.fork),
            };
            st.selected = null;
            st.fork = false;
            st.deselectedId = sid;
            this._updateAutoAcpSessionName?.();
            this._renderNsAcpResumeUi();
            return;
        }
        st.selected = {
            session_id: sid,
            title: String(sessionObj.title || ''),
            cwd: String(sessionObj.cwd || ''),
            updated_at: String(sessionObj.updated_at || ''),
        };
        st.lastCleared = null;
        st.deselectedId = null;
        st.activeIdx = -1;
        if (closePicker) st.open = false;
        if (st.selected.cwd) {
            const acpCwd = document.getElementById('newAcpCwd');
            if (acpCwd) acpCwd.value = st.selected.cwd;
        }
        this._updateAutoAcpSessionName?.();
        this._renderNsAcpResumeUi();
    }

    _formatNsAcpResumeTime(iso) {
        if (!iso) return '';
        const ms = Date.parse(iso);
        if (!Number.isFinite(ms)) return '';
        const diffSec = Math.max(0, Math.floor((Date.now() - ms) / 1000));
        if (diffSec < 60) return '<1m';
        if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m`;
        if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h`;
        if (diffSec < 86400 * 30) return `${Math.floor(diffSec / 86400)}d`;
        return iso.slice(0, 10);
    }

    _sanitizeHistoricalSessionTitle(raw) {
        const s = String(raw || '').trim();
        if (!s) return '';
        let droppedTrailing = false;
        const cleaned = s.replace(/\uFFFD+([.\u2026\s]*)$/u, (_, tail) => {
            droppedTrailing = true;
            return tail;
        }).replace(/\uFFFD+/gu, '').trim();
        if (droppedTrailing && cleaned && !cleaned.endsWith('...') && !cleaned.endsWith('…')) {
            return `${cleaned}…`;
        }
        return cleaned;
    }

    _renderNsAcpResumeUi() {
        const st = this._ensureNsAcpResumeState();
        const tr = (k, fb) => (typeof this.t === 'function' ? this.t(k) : fb);
        const toggleBtn = document.getElementById('newAcpResumeToggleBtn');
        const undoBtn = document.getElementById('newAcpResumeUndoBtn');
        const selectedEl = document.getElementById('newAcpResumeSelected');
        const selTitle = document.getElementById('newAcpResumeSelectedTitle');
        const selMeta = document.getElementById('newAcpResumeSelectedMeta');
        const modeBtn = document.getElementById('newAcpResumeModeBtn');
        const pickerEl = document.getElementById('newAcpResumePicker');
        const statusEl = document.getElementById('newAcpResumeStatus');
        const listEl = document.getElementById('newAcpResumeList');
        const moreBtn = document.getElementById('newAcpResumeMoreBtn');
        const manualBtn = document.getElementById('newAcpResumeManualBtn');

        const filtered = st.open ? this._filteredNsAcpResumeItems(st) : [];
        if (st.open && !st.loading && filtered.length === 1 && !st.selected
            && st.deselectedId !== filtered[0].session_id) {
            const only = filtered[0];
            st.selected = {
                session_id: String(only.session_id),
                title: String(only.title || ''),
                cwd: String(only.cwd || ''),
                updated_at: String(only.updated_at || ''),
            };
            st.lastCleared = null;
            if (st.selected.cwd) {
                const acpCwd = document.getElementById('newAcpCwd');
                if (acpCwd) acpCwd.value = st.selected.cwd;
            }
            this._updateAutoAcpSessionName?.();
        }

        if (toggleBtn) {
            toggleBtn.textContent = st.open
                ? tr('acp_resume_hide_btn', 'Hide history')
                : tr('acp_resume_browse_btn', 'Browse history');
        }
        if (undoBtn) {
            undoBtn.hidden = !st.lastCleared || Boolean(st.selected);
        }
        const selectedInList = Boolean(
            st.open && st.selected && filtered.some(item => item.session_id === st.selected.session_id)
        );
        if (selectedEl) {
            selectedEl.hidden = !st.selected || selectedInList;
            if (st.selected) {
                if (selTitle) {
                    const cleanSelectedTitle = this._sanitizeHistoricalSessionTitle(st.selected.title);
                    selTitle.textContent = cleanSelectedTitle || st.selected.session_id;
                    selTitle.title = st.selected.session_id;
                }
                if (selMeta) {
                    const tail = st.selected.cwd ? st.selected.cwd.split(/[\\/]/).filter(Boolean).slice(-2).join('/') : '';
                    selMeta.textContent = [tail, st.selected.session_id.slice(0, 12)].filter(Boolean).join(' · ');
                    selMeta.title = st.selected.cwd || st.selected.session_id;
                }
                if (modeBtn) {
                    modeBtn.hidden = !st.supportsFork;
                    modeBtn.textContent = st.fork
                        ? tr('acp_resume_mode_fork', 'Fork')
                        : tr('acp_resume_mode_resume', 'Resume');
                    modeBtn.classList.toggle('is-fork', Boolean(st.fork));
                    modeBtn.setAttribute('aria-pressed', st.fork ? 'true' : 'false');
                }
            }
        }
        if (pickerEl) pickerEl.hidden = !st.open;
        if (!st.open) return;

        if (st.activeIdx >= filtered.length) st.activeIdx = -1;

        if (statusEl) {
            if (st.loading) {
                statusEl.textContent = tr('acp_resume_loading', 'Loading historical sessions…');
                statusEl.className = 'ns-acp-resume-status';
                statusEl.hidden = false;
            } else if (st.error) {
                statusEl.textContent = st.error;
                statusEl.className = 'ns-acp-resume-status is-error';
                statusEl.hidden = false;
            } else {
                statusEl.textContent = '';
                statusEl.hidden = true;
            }
        }

        if (listEl) {
            listEl.textContent = '';
            if (!st.loading && !filtered.length && !st.error) {
                const empty = document.createElement('div');
                empty.className = 'new-session-empty';
                empty.textContent = tr('acp_resume_empty', 'No historical sessions found for this agent.');
                listEl.appendChild(empty);
            } else {
                filtered.forEach((item, idx) => {
                    const isSelected = st.selected?.session_id === item.session_id;
                    const row = document.createElement('div');
                    row.className = 'ns-acp-resume-item'
                        + (isSelected ? ' is-selected' : '')
                        + (st.activeIdx >= 0 && idx === st.activeIdx ? ' is-focused' : '');
                    row.dataset.act = 'pick-ns-acp-resume';
                    row.dataset.argSid = item.session_id;
                    row.setAttribute('role', 'option');
                    row.setAttribute('tabindex', '0');
                    row.setAttribute('aria-selected', isSelected ? 'true' : 'false');
                    row.addEventListener('keydown', (ev) => {
                        if (ev.target !== row) return;
                        if (ev.key === 'Enter' || ev.key === ' ') {
                            ev.preventDefault();
                            this._selectNsAcpResumeItem(item, { toggle: true, closePicker: false });
                        }
                    });
                    const cleanTitle = this._sanitizeHistoricalSessionTitle(item.title);
                    row.title = `${cleanTitle || item.session_id}\n${item.cwd || ''}\n${item.session_id}`;
                    const top = document.createElement('div');
                    top.className = 'ns-acp-resume-item-top';
                    const titleSpan = document.createElement('span');
                    titleSpan.className = 'ns-acp-resume-item-title';
                    titleSpan.textContent = cleanTitle || tr('acp_history_untitled', 'Untitled session');
                    const topMeta = document.createElement('span');
                    topMeta.className = 'ns-acp-resume-item-meta';
                    const timeSpan = document.createElement('span');
                    timeSpan.className = 'ns-acp-resume-item-time';
                    timeSpan.textContent = this._formatNsAcpResumeTime(item.updated_at);
                    topMeta.appendChild(timeSpan);
                    if (isSelected) {
                        if (st.supportsFork) {
                            const inlineModeBtn = document.createElement('button');
                            inlineModeBtn.type = 'button';
                            inlineModeBtn.className = 'ns-acp-resume-mode-btn ns-acp-resume-item-mode-btn'
                                + (st.fork ? ' is-fork' : '');
                            inlineModeBtn.dataset.act = 'toggle-ns-acp-resume-mode';
                            inlineModeBtn.setAttribute('aria-pressed', st.fork ? 'true' : 'false');
                            inlineModeBtn.textContent = st.fork
                                ? tr('acp_resume_mode_fork', 'Fork')
                                : tr('acp_resume_mode_resume', 'Resume');
                            topMeta.appendChild(inlineModeBtn);
                        }
                        const check = document.createElement('span');
                        check.className = 'ns-acp-resume-item-check';
                        check.setAttribute('aria-hidden', 'true');
                        check.textContent = '✓';
                        topMeta.appendChild(check);
                    }
                    top.append(titleSpan, topMeta);
                    const sub = document.createElement('div');
                    sub.className = 'ns-acp-resume-item-sub';
                    sub.textContent = item.cwd || item.session_id;
                    row.append(top, sub);
                    listEl.appendChild(row);
                });
            }
        }

        if (moreBtn) {
            moreBtn.hidden = !st.nextCursor || st.loading;
        }
        if (manualBtn) {
            const rawFilter = String(st.filter || '').trim();
            manualBtn.hidden = !rawFilter || filtered.length > 0;
        }
    }

    _isCompactDeviceDetailView() {
        if (this.isMobile) return true;
        try {
            return !!window.matchMedia && (
                window.matchMedia('(max-width: 640px)').matches
                || window.matchMedia('(pointer: coarse) and (hover: none)').matches
            );
        } catch {
            return false;
        }
    }

    _renderConnItemDetail(el, row) {
        el.querySelector('.conn-detail')?.remove();
        let pairs = row ? this._newSessionDeviceDetailPairs(row) : [];
        if (!pairs.length && !row && el.title) {
            for (const line of String(el.title).split('\n')) {
                const idx = line.indexOf(':');
                if (idx <= 0) continue;
                const label = line.slice(0, idx).trim();
                const value = line.slice(idx + 1).trim();
                if (!value || value === '-' || label === 'Name') continue;
                pairs.push({
                    label,
                    value,
                    mono: label === 'Device ID' || label === 'Version' || label === 'IP' || label === 'Remote',
                });
            }
        }
        if (!pairs.length) return;
        const detail = document.createElement('span');
        detail.className = 'conn-detail';
        for (const p of pairs) {
            const rowEl = document.createElement('span');
            rowEl.className = 'conn-detail-row';
            const kEl = document.createElement('span');
            kEl.className = 'conn-detail-k';
            kEl.textContent = `${p.label}: `;
            const vEl = document.createElement('span');
            vEl.className = 'conn-detail-v' + (p.mono ? ' conn-detail-mono' : '');
            vEl.textContent = p.value;
            rowEl.append(kEl, vEl);
            detail.appendChild(rowEl);
        }
        el.appendChild(detail);
    }

    _toggleNewSessionDeviceDetails(el) {
        const list = el.closest('.ns-conn-list') || el.parentElement;
        list.querySelectorAll('.conn-item.expanded').forEach(item => {
            if (item === el) return;
            item.classList.remove('expanded');
            item.setAttribute('aria-expanded', 'false');
            item.querySelector('.conn-detail')?.remove();
        });
        if (el.classList.contains('expanded')) return;
        el.classList.add('expanded');
        el.setAttribute('aria-expanded', 'true');
        const val = el.dataset?.val || '';
        const row = (this.clients || []).find(c => this._newSessionConnectionValue(c) === val) || null;
        this._renderConnItemDetail(el, row);
        if (row?.device_id && !row.client_version && !this._newSessionTrustState(row.device_id)
            && typeof this._deviceViewerTarget === 'function' && typeof this._requestDeviceCatalog === 'function') {
            const target = this._deviceViewerTarget(row.device_id);
            if (target) {
                void Promise.resolve(this._requestDeviceCatalog(target, null)).then((page) => {
                    if (!page || !el.isConnected || !el.classList.contains('expanded')) return;
                    let changed = false;
                    if (page.client_version && page.client_version !== row.client_version) {
                        row.client_version = page.client_version;
                        changed = true;
                    }
                    if (page.client_os && !row.client_os) {
                        row.client_os = page.client_os;
                        changed = true;
                    }
                    if (changed) {
                        el.title = this._newSessionDeviceDetails(row);
                        this._renderConnItemDetail(el, row);
                    }
                }).catch(() => {});
            }
        }
    }

    _newSessionSortMode() {
        const mode = document.getElementById('newDeviceSort')?.dataset.sortMode || this._newSessionSortValue;
        return ['recent', 'name_asc', 'name_desc'].includes(mode) ? mode : 'recent';
    }

    _newSessionSortLabel(mode) {
        const fallback = {
            recent: 'Recent',
            name_asc: 'A-Z↑',
            name_desc: 'Z-A↓',
        };
        const option = document.querySelector(`#newDeviceSortMenu .new-session-sort-option[data-sort-mode="${mode}"]`);
        return option?.textContent?.trim() || fallback[mode] || fallback.recent;
    }

    _setNewSessionSortMode(mode) {
        const next = ['recent', 'name_asc', 'name_desc'].includes(mode) ? mode : 'recent';
        this._newSessionSortValue = next;
        const button = document.getElementById('newDeviceSort');
        if (button) button.dataset.sortMode = next;
        const label = document.getElementById('newDeviceSortLabel');
        if (label) {
            label.textContent = this._newSessionSortLabel(next);
            label.dataset.i18n = {
                recent: 'new_session_sort_recent',
                name_asc: 'new_session_sort_name_asc',
                name_desc: 'new_session_sort_name_desc',
            }[next];
        }
        document.querySelectorAll('#newDeviceSortMenu .new-session-sort-option').forEach(option => {
            const active = option.dataset.sortMode === next;
            option.classList.toggle('active', active);
            option.setAttribute('aria-selected', active ? 'true' : 'false');
        });
    }

    _closeNewSessionSortMenu() {
        const menu = document.getElementById('newDeviceSortMenu');
        const button = document.getElementById('newDeviceSort');
        if (menu) menu.hidden = true;
        if (button) button.setAttribute('aria-expanded', 'false');
    }

    toggleNewSessionSort(button) {
        const menu = document.getElementById('newDeviceSortMenu');
        if (!menu) return;
        const open = menu.hidden;
        menu.hidden = !open;
        button.setAttribute('aria-expanded', open ? 'true' : 'false');
    }

    selectNewSessionSort(option) {
        this._setNewSessionSortMode(option.dataset.sortMode);
        this._closeNewSessionSortMenu();
        this.renderNewSessionConnections();
    }

    async fetchClients(dialogGeneration) {
        let rows = null;
        try {
            const fetched = await this.api('GET', '/api/v1/terminal/clients');
            if (Array.isArray(fetched)) {
                rows = fetched.filter(row => !this._cachedSessionReason?.(row.device_id));
            }
        } catch (e) {
            console.error('fetchClients:', e);
        }
        if (rows !== null && (dialogGeneration == null || dialogGeneration === this._newSessionDialogGen)) {
            this.clients = rows;
        }
    }

    closeNewSessionDialog({ keepSplitSlot = false } = {}) {
        this._closeRecentCwdDropdowns();
        const split = this._splitView;
        if (split?.createSlot && !keepSplitSlot) this._splitReleaseCreateSlot(split, split.createSlot);
        this._newSessionDialogGen = (this._newSessionDialogGen || 0) + 1;
        this._nsLastDeviceId = null;
        this._nsAgentHandoff = null;
        this._closeNsCwdBrowser();
        this._setNewSessionCreatingUi(false);
        window.__omtDropdowns?.closeAll?.();
        document.getElementById('newSessionModal').style.display = 'none';
        document.body.classList.remove('omt-new-session-open');
        this._newSessionEscUnreg?.();
        this._newSessionEscUnreg = null;
        this._newSessionUntrap?.();
        this._newSessionUntrap = null;
    }

    _setNewSessionCreatingUi(busy, statusKey = '') {
        this._nsCreatingActive = !!busy;
        const modal = document.getElementById('newSessionModal');
        const statusBox = document.getElementById('newSessionStatus');
        const statusText = document.getElementById('newSessionStatusText');
        const createBtn = modal?.querySelector('[data-new-session-create]');
        const connList = document.getElementById('newConnectionList');
        const sortBtn = document.getElementById('newDeviceSort');
        if (modal) modal.classList.toggle('is-creating', !!busy);
        if (connList) {
            if ('inert' in connList) connList.inert = !!busy;
            connList.setAttribute('aria-disabled', busy ? 'true' : 'false');
        }
        if (sortBtn) sortBtn.disabled = !!busy;
        for (const panel of modal?.querySelectorAll('#newSessionParamsBody, .ns-kind-tabs, .ns-mobile-step-bar') || []) {
            panel.inert = !!busy;
        }
        for (const id of ['newName', 'newCmd', 'newArgs', 'newCwd', 'newGroupName', 'newDeviceSearch']) {
            const el = document.getElementById(id);
            if (el) el.disabled = !!busy;
        }
        if (createBtn) {
            if (busy) {
                if (createBtn.dataset.origLabel === undefined) {
                    createBtn.dataset.origLabel = createBtn.textContent || '';
                }
                createBtn.disabled = true;
                createBtn.setAttribute('aria-busy', 'true');
                createBtn.classList.add('is-loading');
                const label = typeof this.t === 'function' ? this.t('session_creating_btn') : 'Creating…';
                const spinner = document.createElement('span');
                spinner.className = 'omt-inline-spinner';
                spinner.setAttribute('aria-hidden', 'true');
                const textSpan = document.createElement('span');
                textSpan.textContent = label;
                createBtn.replaceChildren(spinner, textSpan);
            } else {
                createBtn.disabled = false;
                createBtn.removeAttribute('aria-busy');
                createBtn.classList.remove('is-loading');
                if (createBtn.dataset.origLabel !== undefined) {
                    createBtn.textContent = createBtn.dataset.origLabel;
                    delete createBtn.dataset.origLabel;
                }
            }
        }
        if (statusBox && statusText) {
            if (busy && statusKey) {
                const errEl = document.getElementById('newSessionError');
                if (errEl) {
                    errEl.textContent = '';
                    errEl.style.display = 'none';
                }
                statusText.textContent = typeof this.t === 'function' ? this.t(statusKey) : statusKey;
                statusBox.hidden = false;
            } else {
                statusText.textContent = '';
                statusBox.hidden = true;
            }
        }
    }

    _workspaceChooser(title) {
        const dialog = document.createElement('div');
        dialog.className = 'modal-overlay';
        dialog.style.display = 'flex';
        dialog.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="modal-content device-add-choices" role="dialog" aria-modal="true" aria-labelledby="deviceAddChoiceTitle">
                <div class="add-device-header choice-modal-header">
                    <h3 class="modal-title" id="deviceAddChoiceTitle">${this.escHtml(title)}</h3>
                    <button type="button" class="add-device-close-btn" data-choice-close aria-label="${this.escAttr(this.t('close'))}">×</button>
                </div>
                <div data-device-add-actions></div>
            </div>`);
        const originalFocus = document.activeElement;
        let untrap;
        const close = () => {
            untrap?.();
            unregister?.();
            dialog.remove();
            originalFocus?.focus?.();
        };
        const unregister = this._registerPopupEscape?.(dialog, close);
        dialog.addEventListener('click', event => { if (event.target === dialog) close(); });
        dialog.querySelector('[data-choice-close]')?.addEventListener('click', close);
        document.body.appendChild(dialog);
        untrap = this._trapModalFocus?.(dialog);
        const actions = dialog.querySelector('[data-device-add-actions]');
        const draw = (choices) => {
            actions.replaceChildren();
            for (const entry of choices) {
                const [label, run, variant] = entry;
                const button = document.createElement('button');
                button.type = 'button';
                button.className = 'modal-btn' + (variant ? ' choice-' + variant : '');
                if (variant === 'primary') button.classList.add('primary');
                if (variant === 'danger') button.classList.add('danger');
                button.textContent = label;
                button.addEventListener('click', run);
                actions.appendChild(button);
            }
            actions.querySelector('button')?.focus();
        };
        const then = (action) => () => {
            close();
            Promise.resolve().then(action).catch(error => {
                if (/cancelled by user|declined/i.test(String(error?.message || error))) return;
                this.showMessage(title, String(error?.message || error), 'error');
            });
        };
        return { draw, then, close, actions };
    }

    _addDeviceSupportsWorkspaceModes() {
        return !!(this._shellInfo?.workspace_first
            || this._shellInfo?.multi_profile
            || this._shellInfo?.local_direct_devices
            || this._shellInfo?.account_direct_devices);
    }

    _addDeviceHostOf(url) {
        if (!url) return '';
        try { return new URL(url).host; } catch { return ''; }
    }

    _addDeviceAccountOptions() {
        const list = [];
        const ownsAccount = !!(this._serverUrl && this._jwtToken && !this._workspacePrimaryUnavailable);
        if (ownsAccount) {
            list.push({
                id: '__primary__',
                name: this._newSessionProfileLabel({}),
                host: this._addDeviceHostOf(this._serverUrl),
                profile: null,
            });
        }
        const accounts = (this._workspaceProfiles || []).filter(profile =>
            !profile.direct_device && !profile.needs_sign_in);
        for (const profile of accounts) {
            list.push({
                id: profile.id,
                name: profile.name,
                host: profile.host || this._addDeviceHostOf(profile.web_base_url),
                profile,
            });
        }
        return list;
    }

    _defaultInstallOs() {
        const plat = String(this._shellInfo?.platform || '').toLowerCase();
        if (plat === 'windows' || plat === 'win32') return 'windows';
        const ua = (typeof navigator !== 'undefined' && navigator.userAgent) ? navigator.userAgent : '';
        return /Windows/i.test(ua) ? 'windows' : 'unix';
    }

    _activeContextAccountId(options) {
        if (!Array.isArray(options) || !options.length) return '';
        const sid = this.activeSessionId;
        const active = sid && Array.isArray(this.sessions)
            ? this.sessions.find(s => s && s.id === sid)
            : null;
        if (active) {
            if (active.profile_id) {
                const match = options.find(o => o.id === active.profile_id);
                if (match) return match.id;
            }
            if (active.profile_name) {
                const match = options.find(o => o.name === active.profile_name);
                if (match) return match.id;
            }
        }
        return options[0].id;
    }

    async openAddClient(opts = null) {
        this._closeSetupAccountPicker();
        this._addClientReturnFocus = document.activeElement;
        const modal = document.getElementById('addClientModal');
        const targetSection = document.getElementById('setupTargetSection');
        const accountFlow = document.getElementById('setupAccountFlow');
        const directFlow = document.getElementById('setupDirectFlow');
        this._wireAddClientKeyboardAndPaste(modal);
        if (!this._addDeviceSupportsWorkspaceModes()) {
            if (targetSection) targetSection.hidden = true;
            if (accountFlow) accountFlow.hidden = false;
            if (directFlow) directFlow.hidden = true;
            this._wireAddClientEscape(modal);
            return this._openRegisteredDeviceSetup(null);
        }

        if (targetSection) targetSection.hidden = false;
        this._setupAccountOptions = this._addDeviceAccountOptions();
        let chosenAccountId = this._activeContextAccountId(this._setupAccountOptions);
        if (opts && opts.accountId) {
            const byId = this._setupAccountOptions.find(o => o.id === opts.accountId);
            if (byId) chosenAccountId = byId.id;
        } else if (opts && opts.accountName) {
            const byName = this._setupAccountOptions.find(o => o.name === opts.accountName || o.host === opts.accountName);
            if (byName) chosenAccountId = byName.id;
        }
        this._setupSelectedAccountId = chosenAccountId;
        this._directSetupMode = (opts && opts.directMode === 'install') ? 'install' : 'installed';
        this._directSetupOs = this._defaultInstallOs();
        this._directNetMode = 'official';
        this._directAuthPubkey = '';
        this._directAuthPubkeyLoading = false;
        this._directAuthPubkeyError = '';
        this._directAuthPubkeyGen = 0;
        this._resetDirectDeviceForm();
        this._fillDirectSaveTargetSelect();
        this._fillDirectMirrorSelect();
        this._refreshDirectLocalButton();
        window.__omtDropdowns?.mountOmtDropdownsIn(modal);
        if (modal) {
            modal.style.display = 'flex';
            const body = modal.querySelector('.add-device-body');
            if (body) body.scrollTop = 0;
        }
        this._wireAddClientEscape(modal);

        const initialTarget = opts?.target || (opts?.accountId || opts?.accountName ? 'account' : 'direct');
        await this._switchSetupTarget(initialTarget);
    }

    _wireAddClientEscape(modal) {
        this._addClientEscUnreg?.();
        this._addClientFocusUntrap?.();
        this._addClientEscUnreg = (modal && typeof this._registerPopupEscape === 'function')
            ? this._registerPopupEscape(modal, () => this.closeAddClient())
            : null;
        this._addClientFocusUntrap = (modal && typeof this._trapModalFocus === 'function')
            ? this._trapModalFocus(modal)
            : null;
    }

    _wireAddClientKeyboardAndPaste(modal) {
        if (!modal || modal._omtAddClientKbWired) return;
        modal._omtAddClientKbWired = true;
        // WAI-ARIA Left/Right arrow navigation on all modal tablists
        modal.addEventListener('keydown', (event) => {
            const tab = event.target?.closest?.('[role="tab"]');
            if (tab && (event.key === 'ArrowLeft' || event.key === 'ArrowRight')) {
                const list = tab.closest('[role="tablist"]');
                if (!list) return;
                const tabs = [...list.querySelectorAll('[role="tab"]')].filter(el => !el.hidden && el.offsetParent !== null);
                const idx = tabs.indexOf(tab);
                if (idx < 0 || tabs.length < 2) return;
                event.preventDefault();
                const next = tabs[(idx + (event.key === 'ArrowRight' ? 1 : tabs.length - 1)) % tabs.length];
                next.focus();
                next.click();
                return;
            }
            const directPane = document.getElementById('setupDirectInstalledPane');
            if (directPane && !directPane.hidden && directPane.contains(event.target)) {
                if (this._directGuideStep !== 'review') {
                    if (this._directGuideStep === 'import' && event.target.id === 'setupDirectPasteBox'
                        && event.key === 'Enter' && (event.metaKey || event.ctrlKey)) {
                        event.preventDefault();
                        this._reviewDirectImport();
                    }
                    return;
                }
                if ((event.metaKey || event.ctrlKey) && event.key === 'Enter') {
                    event.preventDefault();
                    void this._submitDirectDeviceForm(document.getElementById('setupDirectSubmitBtn'));
                    return;
                }
                if (event.key === 'Enter' && event.target.tagName === 'INPUT') {
                    event.preventDefault();
                    const addrEl = document.getElementById('setupDirectAddr');
                    const fpEl = document.getElementById('setupDirectFp');
                    if (event.target === addrEl && fpEl && !fpEl.value.trim()) {
                        fpEl.focus();
                    } else {
                        void this._submitDirectDeviceForm(document.getElementById('setupDirectSubmitBtn'));
                    }
                }
            }
        });
        const pasteBox = document.getElementById('setupDirectPasteBox');
        if (pasteBox) {
            pasteBox.addEventListener('input', () => {
                if (this._directGuideStep === 'import') {
                    this._parseDirectFromPasteBox(true);
                    return;
                }
                this._showDirectSmartHint('');
                this._setDirectSetupError('');
            });
        }
        // Smart paste: pasting YAML from `omtc status` / `omtc tofu` (or an ip:port + fingerprint line)
        // into addr or fp fills all fields and prompts address choice when multiple addresses exist.
        for (const id of ['setupDirectAddr', 'setupDirectFp']) {
            const el = document.getElementById(id);
            if (!el) continue;
            el.addEventListener('paste', (event) => {
                const text = event.clipboardData?.getData('text') || '';
                if (!text) return;
                const parsed = this._parseDirectConfigPaste(text);
                const isRichPaste = parsed.isYaml
                    || parsed.addrs.length > 1
                    || (parsed.addr && parsed.fp)
                    || (parsed.name && (parsed.addr || parsed.fp));
                if (isRichPaste) {
                    event.preventDefault();
                    this._applyDirectConfigPaste(parsed);
                } else if (id === 'setupDirectFp' && parsed.fp && parsed.fp !== text.trim()) {
                    event.preventDefault();
                    el.value = parsed.fp;
                } else if (id === 'setupDirectAddr' && parsed.addr && parsed.addr !== text.trim()) {
                    event.preventDefault();
                    el.value = parsed.addr;
                    this._renderDirectAddrChoices([]);
                }
            });
        }
        const addrInput = document.getElementById('setupDirectAddr');
        if (addrInput) {
            addrInput.addEventListener('input', () => {
                const val = addrInput.value.trim();
                document.querySelectorAll('#setupDirectAddrChoices [data-direct-addr-choice]').forEach(btn => {
                    btn.classList.toggle('active', btn.getAttribute('data-direct-addr-choice') === val);
                });
            });
        }
        for (const id of ['setupDirectDerpUrl', 'setupDirectDerpSni', 'setupDirectIpDerp']) {
            const el = document.getElementById(id);
            if (!el) continue;
            const evt = el.type === 'checkbox' ? 'change' : 'input';
            el.addEventListener(evt, () => {
                this._clearDerpProbeResult();
                if (id === 'setupDirectDerpUrl') {
                    const firstUrl = (el.value || '').split(/[,\n]+/).map(s => s.trim()).filter(Boolean)[0] || '';
                    this._syncDerpNodeOptions(firstUrl);
                    if (this._directPrimaryDerpMeta && this._directPrimaryDerpMeta.url !== firstUrl) {
                        this._directPrimaryDerpMeta = null;
                    }
                    if (firstUrl && firstUrl !== this._directPrimaryFormUrl && this._directDerpMetaByUrl instanceof Map) {
                        const promoted = this._directDerpMetaByUrl.get(firstUrl);
                        if (promoted) {
                            const ipDerpEl = document.getElementById('setupDirectIpDerp');
                            const certEl = document.getElementById('setupDirectDerpCertSha256');
                            const sniEl = document.getElementById('setupDirectDerpSni');
                            if (ipDerpEl) ipDerpEl.checked = !!promoted.ip_derp;
                            if (certEl) certEl.value = promoted.cert_sha256 || '';
                            if (sniEl) sniEl.value = promoted.sni || '';
                            this._directPrimaryFormUrl = firstUrl;
                        }
                    }
                }
            });
        }
    }

    _syncDerpNodeOptions(url) {
        const discovery = /^txt:\/\//i.test(url);
        for (const id of ['setupDirectIpDerp', 'setupDirectDerpCertSha256', 'setupDirectDerpSni']) {
            const field = document.getElementById(id);
            if (!field) continue;
            const row = field.closest('.setup-ts-checkbox-row, .setup-mirror-adv-grid');
            if (row) row.hidden = discovery;
            if (discovery) {
                if (field.type === 'checkbox') field.checked = false;
                else field.value = '';
            }
        }
    }

    _clearDerpProbeResult() {
        this._derpProbeGen = (this._derpProbeGen || 0) + 1;
        const resultEl = document.getElementById('setupDirectDerpProbeResult');
        if (resultEl) {
            resultEl.hidden = true;
            resultEl.replaceChildren();
        }
    }

    _buildPrimaryDerpServerSpec(url, ipDerp, certSha256, sni) {
        const meta = (this._directDerpMetaByUrl instanceof Map ? this._directDerpMetaByUrl.get(url) : null)
            || ((this._directPrimaryDerpMeta && this._directPrimaryDerpMeta.url === url)
                ? this._directPrimaryDerpMeta
                : null);
        // TXT discovers multiple nodes. A pin from one probe cannot apply to the group.
        if (/^txt:\/\//i.test(url)) {
            return { url, ip_derp: false, ...(meta?.name ? { name: meta.name } : {}) };
        }
        const promotedFromSaved = !!(meta && this._directPrimaryFormUrl && this._directPrimaryFormUrl !== url);
        const effCert = certSha256 || (promotedFromSaved ? (meta.cert_sha256 || '') : '');
        const effSni = sni || (promotedFromSaved ? (meta.sni || '') : '');
        const effIpDerp = promotedFromSaved
            ? (ipDerp || !!meta.ip_derp || !!effCert)
            : (ipDerp || !!effCert);
        return {
            url,
            ...(meta?.name ? { name: meta.name } : {}),
            ip_derp: effIpDerp,
            ...(effCert ? { cert_sha256: effCert } : {}),
            ...(effSni ? { sni: effSni } : {}),
            ...(meta?.host_header ? { host_header: meta.host_header } : {}),
            ...(meta?.cert_name ? { cert_name: meta.cert_name } : {}),
            ...(meta?.ipv4 ? { ipv4: meta.ipv4 } : {}),
            ...(meta?.ipv6 ? { ipv6: meta.ipv6 } : {}),
            ...(typeof meta?.stun_port === 'number' ? { stun_port: meta.stun_port } : {}),
        };
    }

    _parseDirectSmartInput(raw) {
        const text = String(raw || '').trim();
        const fpMatch = text.match(/SHA256:[A-Za-z0-9+/=_-]{16,}/);
        const fp = fpMatch ? fpMatch[0] : '';
        let addr = '';
        const hostPortMatch = text.match(/(?:(?:https?|wss?):\/\/)?(\[[0-9a-fA-F:]+\]:\d{2,5}|(?:\d{1,3}\.){3}\d{1,3}:\d{2,5}|[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)+:\d{2,5})/);
        if (hostPortMatch) addr = hostPortMatch[1];
        return { addr, fp };
    }

    _parseDirectConfigPaste(raw) {
        const text = String(raw || '').trim();
        const isYaml = /(?:^|\n)\s*(?:omt_direct:|addresses:|identity_sha256:|tofu_fingerprint:|tailscale_derp:)/m.test(text);
        const unq = (v) => {
            const s = String(v || '').trim();
            if ((s.startsWith('"') && s.endsWith('"') && s.length >= 2)
                || (s.startsWith("'") && s.endsWith("'") && s.length >= 2)) {
                return s.slice(1, -1).trim();
            }
            return s;
        };
        const isValidSha256Fp = (v) => /^SHA256:[A-Za-z0-9+/=_-]{16,}$/.test(v);
        const addrRe = /(?:(?:https?|wss?):\/\/)?(\[[0-9a-fA-F:]+\]:\d{2,5}|(?:\d{1,3}\.){3}\d{1,3}:\d{2,5}|[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)+:\d{2,5})/g;
        const addrs = [];
        const addUnique = (candidate) => {
            const cleaned = unq(candidate);
            if (cleaned && !addrs.includes(cleaned)) addrs.push(cleaned);
        };

        if (!isYaml) {
            const base = this._parseDirectSmartInput(text);
            for (const m of text.matchAll(addrRe)) addUnique(m[1]);
            return {
                isYaml: false,
                name: '',
                addrs,
                addr: addrs[0] || base.addr || '',
                fp: base.fp || '',
                fpInvalid: false,
                tailscale: null,
            };
        }

        // If the user pasted full `omtc status` / `omtc tailscale status` output
        // including summary headers above `omt_direct:`, slice strictly from
        // `omt_direct:` onward so DERP relay URLs or TLS cert fingerprints from
        // the summary header never pollute direct TCP addresses or device identity.
        const lines = text.split(/\r?\n/);
        let startIdx = 0;
        let rootIndent = -1;
        for (let i = 0; i < lines.length; i++) {
            const m = lines[i].match(/^(\s*)omt_direct:\s*(?:#.*)?$/);
            if (m) {
                startIdx = i + 1;
                rootIndent = m[1].length;
                break;
            }
        }

        let childIndent = null;
        let name = '';
        let fp = '';
        let fpInvalid = false;
        let section = null; // 'addresses' | 'tailscale_derp' | null
        let tsIndent = -1;
        let tsNodeKey = '';
        let tsIp = '';
        let inTsServers = false;
        const tsServers = [];
        let curServer = null;

        for (let i = startIdx; i < lines.length; i++) {
            const rawLine = lines[i];
            const trimmed = rawLine.trim();
            if (!trimmed || trimmed.startsWith('#')) continue;
            const indent = rawLine.match(/^(\s*)/)[1].length;
            if (rootIndent >= 0 && indent <= rootIndent) break;
            if (childIndent === null) childIndent = indent;

            if (indent <= childIndent) {
                if (curServer) { tsServers.push(curServer); curServer = null; }
                section = null;
                inTsServers = false;
                const kv = trimmed.match(/^([a-zA-Z0-9_]+):(?:\s*(.*))?$/);
                if (!kv) continue;
                const key = kv[1];
                const rawVal = (kv[2] || '').trim();
                if (key === 'name') {
                    name = unq(rawVal);
                } else if (key === 'identity_sha256') {
                    const val = unq(rawVal);
                    if (!val || val === '~' || val === 'null') {
                        fp = '';
                        fpInvalid = false;
                    } else if (isValidSha256Fp(val)) {
                        fp = val;
                        fpInvalid = false;
                    } else {
                        // Explicit identity_sha256 present but invalid: keep raw value & flag error
                        // so we never silently downgrade pinned identity to unpinned TOFU.
                        fp = val;
                        fpInvalid = true;
                    }
                } else if (key === 'addresses') {
                    if (/^\[\s*\]$/.test(rawVal)) {
                        section = null;
                    } else if (rawVal) {
                        for (const m of rawVal.matchAll(addrRe)) addUnique(m[1]);
                    } else {
                        section = 'addresses';
                    }
                } else if (key === 'tailscale_derp') {
                    section = 'tailscale_derp';
                    tsIndent = indent;
                }
                continue;
            }

            if (section === 'addresses') {
                if (/^-\s+/.test(trimmed)) {
                    const item = trimmed.replace(/^-\s+/, '');
                    for (const m of item.matchAll(addrRe)) addUnique(m[1]);
                }
            } else if (section === 'tailscale_derp' && indent > tsIndent) {
                const urlItem = trimmed.match(/^-\s*url:\s*(.+)$/);
                if (urlItem) {
                    if (curServer) tsServers.push(curServer);
                    curServer = { url: unq(urlItem[1]), ip_derp: false };
                    inTsServers = true;
                    continue;
                }
                const kv = trimmed.match(/^([a-zA-Z0-9_]+):(?:\s*(.*))?$/);
                if (!kv) continue;
                const k = kv[1];
                const v = unq(kv[2] || '');
                if (k === 'servers' && !curServer) {
                    inTsServers = true;
                    continue;
                }
                if (inTsServers && curServer) {
                    if (k === 'name' && v) curServer.name = v;
                    else if (k === 'ip_derp') curServer.ip_derp = (v === 'true' || v === '1' || v === 'yes');
                    else if (k === 'cert_sha256' && v) curServer.cert_sha256 = v;
                    else if (k === 'sni' && v) curServer.sni = v;
                    else if (k === 'host_header' && v) curServer.host_header = v;
                    else if (k === 'cert_name' && v) curServer.cert_name = v;
                    else if (k === 'ipv4' && v) curServer.ipv4 = v;
                    else if (k === 'ipv6' && v) curServer.ipv6 = v;
                    else if (k === 'stun_port' && /^\d+$/.test(v)) curServer.stun_port = Number(v);
                    else if (k === 'node_key' && v) {
                        tsServers.push(curServer);
                        curServer = null;
                        inTsServers = false;
                        tsNodeKey = v;
                    } else if (k === 'tailscale_ip' && v) {
                        tsServers.push(curServer);
                        curServer = null;
                        inTsServers = false;
                        tsIp = v;
                    }
                } else {
                    if (k === 'node_key' && v) tsNodeKey = v;
                    else if (k === 'tailscale_ip' && v) tsIp = v;
                }
            }
        }
        if (curServer) tsServers.push(curServer);

        const tailscale = (tsNodeKey || tsServers.length > 0)
            ? { node_key: tsNodeKey, tailscale_ip: tsIp, derp_servers: tsServers }
            : null;

        return {
            isYaml: true,
            name,
            addrs,
            addr: addrs[0] || '',
            fp,
            fpInvalid,
            tailscale,
        };
    }

    _applyDirectConfigPaste(parsed, replace = parsed.isYaml) {
        const addrEl = document.getElementById('setupDirectAddr');
        const fpEl = document.getElementById('setupDirectFp');
        this._directParsedName = parsed.name || '';
        this._directFpInvalid = !!parsed.fpInvalid;
        if (addrEl) {
            if (parsed.addr) addrEl.value = parsed.addr;
            else if (replace) addrEl.value = '';
        }
        if (fpEl) {
            if (parsed.fp) fpEl.value = parsed.fp;
            else if (replace) fpEl.value = '';
        }
        if (parsed.fpInvalid) {
            this._setDirectSetupError('invalid SHA256 device fingerprint (expected SHA256:... or leave empty for TOFU)');
        }
        if (parsed.tailscale) {
            if (this._shellInfo && this._shellInfo.tailscale_derp !== true) {
                this._setDirectSetupError(this.t('add_device_ts_shell_upgrade_required'));
            } else {
                this._applyTailscaleFields(parsed.tailscale);
            }
        } else if (replace) {
            // A complete import without tailscale_derp replaces any previous device's
            // Tailscale/DERP fields so Device B never inherits Device A's relay.
            this._applyTailscaleFields({ node_key: '', derp_servers: [], tailscale_ip: '' });
            const details = document.getElementById('setupDirectTailscaleDetails');
            if (details) details.open = false;
        }
        if (parsed.addrs && parsed.addrs.length > 1) {
            this._renderDirectAddrChoices(parsed.addrs, parsed.addr);
            this._showDirectSmartHint(this.t('add_device_direct_multi_addr_hint', { count: parsed.addrs.length }));
        } else if (parsed.tailscale) {
            this._renderDirectAddrChoices([]);
            this._showDirectSmartHint(this.t('add_device_ts_yaml_parsed'));
        } else {
            this._renderDirectAddrChoices([]);
            this._showDirectSmartHint(this.t('add_device_direct_smart_parsed'));
        }
    }

    _applyTailscaleFields(ts) {
        const nkEl = document.getElementById('setupDirectDerpNodeKey');
        const urlEl = document.getElementById('setupDirectDerpUrl');
        const ipDerpEl = document.getElementById('setupDirectIpDerp');
        const certEl = document.getElementById('setupDirectDerpCertSha256');
        const sniEl = document.getElementById('setupDirectDerpSni');
        const details = document.getElementById('setupDirectTailscaleDetails');
        const badge = document.getElementById('setupDirectTailscaleAdvBadge');
        if (nkEl) nkEl.value = ts.node_key || '';
        const servers = Array.isArray(ts.derp_servers) ? ts.derp_servers : [];
        this._directParsedDerpServers = servers.slice(1);
        this._directDerpMetaByUrl = new Map();
        for (const srv of servers) {
            const u = String(srv?.url || '').trim();
            if (!u || this._directDerpMetaByUrl.has(u)) continue;
            this._directDerpMetaByUrl.set(u, { ...srv, url: u });
        }
        this._directParsedTailscaleIp = ts.tailscale_ip || '';
        const first = servers[0];
        this._directPrimaryFormUrl = first?.url ? String(first.url).trim() : '';
        this._directPrimaryDerpMeta = first && first.url
            ? {
                url: first.url,
                name: first.name || undefined,
                host_header: first.host_header || undefined,
                cert_name: first.cert_name || undefined,
                ipv4: first.ipv4 || undefined,
                ipv6: first.ipv6 || undefined,
                stun_port: typeof first.stun_port === 'number' ? first.stun_port : undefined,
            }
            : null;
        if (urlEl) {
            if (servers.length > 0) {
                urlEl.value = servers.map(s => s?.url).filter(Boolean).join(', ');
            } else {
                urlEl.value = 'txt://stun.ohmyterm.com';
            }
        }
        if (ipDerpEl) ipDerpEl.checked = !!first?.ip_derp;
        if (certEl) certEl.value = first?.cert_sha256 || '';
        if (sniEl) sniEl.value = first?.sni || '';
        this._syncDerpNodeOptions(urlEl?.value || '');
        this._clearDerpProbeResult();
        const configured = !!(ts.node_key || servers.length > 0);
        if (details && configured) details.open = this._directGuideStep !== 'import';
        if (badge) badge.hidden = !configured;
    }

    _toggleDerpMapImport() {
        const panel = document.getElementById('setupDirectDerpMapPanel');
        if (!panel) return;
        panel.hidden = !panel.hidden;
        if (!panel.hidden) document.getElementById('setupDirectDerpMapBox')?.focus();
    }

    async _parseDerpMapImport() {
        const box = document.getElementById('setupDirectDerpMapBox');
        const raw = (box?.value || '').trim();
        if (!raw) return;
        this._setDirectSetupError('');
        try {
            let servers = [];
            if (this._hostInvoke) {
                servers = await this._hostInvoke('tailscale_parse_derp_map', { raw });
            } else {
                const parsed = JSON.parse(raw);
                if (Array.isArray(parsed)) {
                    servers = parsed;
                } else {
                    const regions = parsed?.Regions || parsed?.regions || {};
                    for (const r of Object.values(regions)) {
                        for (const n of (r?.Nodes || r?.nodes || [])) {
                            if (n.STUNOnly || n.stunOnly) continue;
                            if (typeof n.DERPPort === 'number' && n.DERPPort < 0) continue;
                            const host = (n.HostName || n.hostName || '').trim();
                            const ipv4 = (n.IPv4 || n.ipv4 || '').trim();
                            const ipv6 = (n.IPv6 || n.ipv6 || '').trim();
                            const primaryHost = host || (ipv4 && ipv4.toLowerCase() !== 'none' ? ipv4 : '')
                                || (ipv6 && ipv6.toLowerCase() !== 'none' ? `[${ipv6.replace(/^\[|\]$/g, '')}]` : '');
                            if (!primaryHost) continue;
                            const port = n.DERPPort && n.DERPPort !== 443 ? `:${n.DERPPort}` : '';
                            const certName = (n.CertName || n.certName || '').trim();
                            const isPin = /^(?:sha256-raw:|sha256:|[0-9a-f]{64}$)/i.test(certName);
                            const rawStun = n.STUNPort !== undefined ? n.STUNPort : n.stunPort;
                            let stunPort;
                            if (typeof rawStun === 'number' && Number.isInteger(rawStun)) {
                                if (rawStun < 0) stunPort = 0;
                                else if (rawStun > 0 && rawStun <= 65535 && rawStun !== 3478) stunPort = rawStun;
                            }
                            servers.push({
                                url: `https://${primaryHost}${port}`,
                                name: n.Name || r.RegionName || undefined,
                                ip_derp: !!(n.InsecureForTests || isPin),
                                ...(isPin ? { cert_sha256: certName } : {}),
                                ...(!isPin && certName && certName.toLowerCase() !== host.toLowerCase() ? { cert_name: certName } : {}),
                                ...(ipv4 ? { ipv4 } : {}),
                                ...(ipv6 ? { ipv6 } : {}),
                                ...(stunPort !== undefined ? { stun_port: stunPort } : {}),
                            });
                        }
                    }
                }
            }
            if (!Array.isArray(servers) || servers.length === 0) {
                throw new Error('No DERP servers found in derpMap JSON');
            }
            const nk = (document.getElementById('setupDirectDerpNodeKey')?.value || '').trim();
            this._applyTailscaleFields({ node_key: nk, derp_servers: servers });
            const panel = document.getElementById('setupDirectDerpMapPanel');
            if (panel) panel.hidden = true;
            this._showDirectSmartHint(this.t('add_device_ts_import_map_ok', { count: servers.length }));
        } catch (err) {
            this._setDirectSetupError(String(err?.message || err));
        }
    }

    async _probeDirectDerp(btn) {
        const rawUrlField = (document.getElementById('setupDirectDerpUrl')?.value || '').trim();
        const url = rawUrlField.split(/[,\n]+/).map(s => s.trim()).filter(Boolean)[0] || '';
        const ipDerp = !!document.getElementById('setupDirectIpDerp')?.checked;
        const certSha256 = (document.getElementById('setupDirectDerpCertSha256')?.value || '').trim();
        const sni = (document.getElementById('setupDirectDerpSni')?.value || '').trim();
        const resultEl = document.getElementById('setupDirectDerpProbeResult');
        this._setDirectSetupError('');
        if (!url) {
            this._setDirectSetupError(this.t('add_device_ts_derp_url_required'));
            document.getElementById('setupDirectDerpUrl')?.focus();
            return;
        }
        if (!this._hostInvoke) {
            this._setDirectSetupError(this.t('direct_device_action_unavailable'));
            return;
        }
        const orig = btn ? btn.textContent : '';
        if (btn) { btn.disabled = true; btn.textContent = this.t('add_device_ts_probing'); }
        this._clearDerpProbeResult();
        const probeGen = this._derpProbeGen;
        const probeTarget = { url, sni };
        try {
            const spec = this._buildPrimaryDerpServerSpec(url, ipDerp, certSha256, sni);
            const res = await this._hostInvoke('tailscale_probe_derp', { spec });
            if (!resultEl || this._derpProbeGen !== probeGen) return;
            resultEl.hidden = false;
            if (res && res.ok) {
                resultEl.className = 'setup-ts-probe-result is-ok';
                const mode = res.ip_derp ? 'IP-DERP' : 'DERP';
                const summary = document.createElement('div');
                summary.textContent = this.t('add_device_ts_probe_ok', { mode, rtt: res.rtt_ms ?? 0 });
                resultEl.appendChild(summary);
                if (res.cert_sha256 && !/^txt:\/\//i.test(url)) {
                    const row = document.createElement('div');
                    row.className = 'setup-ts-probe-cert-row';
                    const code = document.createElement('code');
                    code.textContent = res.cert_sha256;
                    row.appendChild(code);
                    const pinBtn = document.createElement('button');
                    pinBtn.type = 'button';
                    pinBtn.className = 'setup-copy-btn';
                    pinBtn.textContent = this.t('add_device_ts_probe_pin_btn');
                    pinBtn.addEventListener('click', () => {
                        const curUrl = (document.getElementById('setupDirectDerpUrl')?.value || '').trim();
                        const curSni = (document.getElementById('setupDirectDerpSni')?.value || '').trim();
                        if (this._derpProbeGen !== probeGen
                            || curUrl !== probeTarget.url
                            || curSni !== probeTarget.sni) {
                            this._clearDerpProbeResult();
                            return;
                        }
                        const certInput = document.getElementById('setupDirectDerpCertSha256');
                        const ipCb = document.getElementById('setupDirectIpDerp');
                        if (certInput) certInput.value = res.cert_sha256;
                        if (ipCb && res.ip_derp) ipCb.checked = true;
                    });
                    row.appendChild(pinBtn);
                    resultEl.appendChild(row);
                }
            } else {
                resultEl.className = 'setup-ts-probe-result is-error';
                resultEl.textContent = this.t('add_device_ts_probe_fail', { error: res?.error || 'unknown error' });
            }
        } catch (err) {
            if (resultEl && this._derpProbeGen === probeGen) {
                resultEl.hidden = false;
                resultEl.className = 'setup-ts-probe-result is-error';
                resultEl.textContent = this.t('add_device_ts_probe_fail', { error: String(err?.message || err) });
            }
        } finally {
            if (btn) { btn.disabled = false; btn.textContent = orig; }
        }
    }

    async _loadLocalTailscalePeers(btn) {
        const chips = document.getElementById('setupDirectTsPeerChips');
        if (!this._hostInvoke || !chips) return;
        if (btn) btn.disabled = true;
        try {
            const peers = await this._hostInvoke('tailscale_local_peers', {});
            chips.replaceChildren();
            if (!Array.isArray(peers) || peers.length === 0) {
                chips.hidden = false;
                const empty = document.createElement('span');
                empty.className = 'setup-direct-field-hint';
                empty.textContent = this.t('add_device_ts_peers_empty');
                chips.appendChild(empty);
                return;
            }
            for (const peer of peers) {
                const ip = (peer.ips || [])[0];
                if (!ip) continue;
                const chip = document.createElement('button');
                chip.type = 'button';
                chip.className = 'setup-addr-chip';
                chip.textContent = `${peer.hostname || ip} (${ip})${peer.online ? '' : ' • offline'}`;
                chip.addEventListener('click', () => {
                    const addrEl = document.getElementById('setupDirectAddr');
                    const fpEl = document.getElementById('setupDirectFp');
                    // Selecting a different Tailscale peer replaces the target device:
                    // clear previous device's fingerprint and DERP relay fields so
                    // Happy Eyeballs can never fall back to a previously pasted device.
                    if (addrEl) addrEl.value = ip;
                    if (fpEl) fpEl.value = '';
                    this._directParsedName = peer.hostname || '';
                    this._directFpInvalid = false;
                    this._lastParsedPasteText = '';
                    this._renderDirectAddrChoices([]);
                    this._applyTailscaleFields({ node_key: '', derp_servers: [], tailscale_ip: '' });
                    const details = document.getElementById('setupDirectTailscaleDetails');
                    if (details) details.open = false;
                    this._setDirectSetupError('');
                    chips.querySelectorAll('.setup-addr-chip').forEach(c => c.classList.toggle('active', c === chip));
                });
                chips.appendChild(chip);
            }
            chips.hidden = false;
        } catch (_) {
            chips.hidden = true;
        } finally {
            if (btn) btn.disabled = false;
        }
    }

    _renderDirectAddrChoices(addrs, selected = '') {
        const box = document.getElementById('setupDirectAddrChoices');
        if (!box) return;
        const list = box.querySelector('[data-direct-addr-chips]');
        if (!list) return;
        list.replaceChildren();
        if (!Array.isArray(addrs) || addrs.length <= 1) {
            box.hidden = true;
            return;
        }
        const activeAddr = selected || addrs[0];
        for (const candidate of addrs) {
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'setup-addr-chip' + (candidate === activeAddr ? ' active' : '');
            btn.setAttribute('data-direct-addr-choice', candidate);
            btn.textContent = candidate;
            btn.addEventListener('click', () => {
                const addrEl = document.getElementById('setupDirectAddr');
                if (addrEl) addrEl.value = candidate;
                this._renderDirectSummary();
                list.querySelectorAll('.setup-addr-chip').forEach(item => {
                    item.classList.toggle('active', item === btn);
                });
            });
            list.appendChild(btn);
        }
        box.hidden = false;
    }

    _normalizeDirectAddress(raw) {
        let addr = String(raw || '').trim();
        addr = addr.replace(/^(?:https?|wss?):\/\//i, '').replace(/\/.*$/, '').trim();
        let defaultedPort = false;
        let bareHost = '';
        if (!addr) return { addr, defaultedPort, bareHost };
        // Bracketed IPv6 without port: `[240e::1]` -> `[240e::1]:4222`
        const bracketOnly = addr.match(/^\[([0-9a-fA-F:]+)\]$/);
        if (bracketOnly) {
            bareHost = bracketOnly[1];
            addr = `[${bareHost}]:4222`;
            defaultedPort = true;
            return { addr, defaultedPort, bareHost };
        }
        // Bare IPv6 literal (contains >=2 colons, no brackets): `240e::1` -> `[240e::1]:4222`
        if (!addr.startsWith('[') && (addr.match(/:/g) || []).length >= 2 && /^[0-9a-fA-F:]+$/.test(addr)) {
            bareHost = addr;
            addr = `[${bareHost}]:4222`;
            defaultedPort = true;
            return { addr, defaultedPort, bareHost };
        }
        // Bare IPv4 or hostname without port: `192.0.2.10` -> `192.0.2.10:4222`
        if (!addr.includes(':') && /^[\d.]+$|^[a-zA-Z0-9.-]+$/.test(addr)) {
            bareHost = addr;
            addr += ':4222';
            defaultedPort = true;
        }
        return { addr, defaultedPort, bareHost };
    }

    _renderDirectSummary() {
        const summary = document.getElementById('setupDirectSummary');
        if (!summary) return;
        summary.replaceChildren();
        summary.hidden = !this._lastParsedPasteText || this._directGuideStep === 'auth'
            || (this._directGuideStep === 'review' && !document.getElementById('setupDirectManualFields').hidden);
        if (summary.hidden) return;
        const value = id => document.getElementById(id).value.trim();
        const row = (label, text) => {
            if (!text) return;
            const dt = document.createElement('dt');
            const dd = document.createElement('dd');
            dt.textContent = label;
            dd.textContent = text;
            summary.append(dt, dd);
        };
        row(this.t('ssh_form_device_name'), this._directParsedName);
        row(this.t('device_detail_direct_addr'), this._normalizeDirectAddress(value('setupDirectAddr')).addr);
        row(this.t('direct_summary_fp'), value('setupDirectFp') || this.t('direct_verify_later'));
        const node = value('setupDirectDerpNodeKey');
        if (node) {
            row('DERP', value('setupDirectDerpUrl'));
            row(this.t('add_device_ts_node_key_label'), node);
            row('Tailscale IP', this._directParsedTailscaleIp);
        }
    }

    _showDirectGuideStep(step, focus = true, manual = false) {
        this._directGuideStep = step;
        const pane = document.getElementById('setupDirectInstalledPane');
        if (!pane) return;
        const summary = document.getElementById('setupDirectSummary');
        if (summary) {
            document.getElementById('setupDirectManualFields').hidden = !manual;
            document.getElementById('directEditBtn').hidden = manual;
            document.getElementById('directDeferredHint').hidden = !this._directAuthDeferred;
            const anchor = step === 'review' ? document.getElementById('setupDirectAddrChoices')
                : document.getElementById('setupDirectParseBtn').parentElement;
            anchor.before(summary);
            this._renderDirectSummary();
        }
        for (const item of pane.querySelectorAll('[data-guide-step]')) {
            if (item.dataset.guideStep === step) item.setAttribute('aria-current', 'step');
            else item.removeAttribute('aria-current');
        }
        for (const panel of pane.querySelectorAll('[data-guide-panel]')) {
            panel.hidden = panel.dataset.guidePanel !== step;
            if (!panel.hidden && focus) panel.focus({ preventScroll: true });
        }
        if (focus) {
            const body = pane.closest('.add-device-body');
            if (body) body.scrollTop = 0;
        }
        if (step !== 'review') {
            this._showDirectSmartHint('');
            this._setDirectSetupError('');
        }
    }

    _reviewDirectImport() {
        const text = document.getElementById('setupDirectPasteBox').value.trim();
        // Returning to the same import must not undo edits made on the review screen.
        if ((text && text === this._lastParsedPasteText) || this._parseDirectFromPasteBox()) {
            this._showDirectGuideStep('review');
        }
    }

    _parseDirectFromPasteBox(fromInput = false) {
        const pasteEl = document.getElementById('setupDirectPasteBox');
        const text = (pasteEl?.value || '').trim();
        this._setDirectSetupError('');
        const parsed = this._parseDirectConfigPaste(text);
        const unsupported = parsed.tailscale && this._shellInfo && this._shellInfo.tailscale_derp !== true;
        if (parsed.fpInvalid || unsupported || !(parsed.addr || parsed.tailscale?.node_key)) {
            if (this._lastParsedPasteText) this._applyDirectConfigPaste({}, true);
            this._lastParsedPasteText = '';
            this._renderDirectSummary();
            const error = parsed.fpInvalid ? 'add_device_err_invalid_fp' : unsupported
                ? 'add_device_ts_shell_upgrade_required' : text ? 'add_device_direct_parse_none' : 'add_device_direct_paste_empty';
            this._showDirectSmartHint(!text && fromInput ? '' : this.t(error));
            if (!fromInput) pasteEl?.focus();
            return false;
        }
        this._applyDirectConfigPaste(parsed, true);
        this._lastParsedPasteText = text;
        this._showDirectSmartHint('');
        this._renderDirectSummary();
        return true;
    }

    async _pasteAndParseDirectBox() {
        const pasteEl = document.getElementById('setupDirectPasteBox');
        let text = '';
        try {
            if (this._hostInvoke) {
                text = String(await this._hostInvoke('clipboard_read_text') || '');
            } else if (navigator.clipboard && typeof navigator.clipboard.readText === 'function') {
                text = String(await navigator.clipboard.readText() || '');
            }
        } catch (_) {}
        if (this._directGuideStep !== 'import' || this._setupTargetMode !== 'direct'
            || this._directSetupMode !== 'installed' || document.getElementById('addClientModal')?.style.display === 'none') return;
        if (text.trim() && pasteEl) {
            pasteEl.value = text.trim();
            this._parseDirectFromPasteBox();
        } else {
            this._showDirectSmartHint(this.t('add_device_direct_paste_empty'));
            pasteEl?.focus();
        }
    }

    _showDirectSmartHint(msg) {
        const el = document.getElementById('setupDirectSmartHint');
        if (!el) return;
        el.textContent = msg || '';
        el.hidden = !msg;
    }

    _refreshAddDeviceAccountsIfOpen() {
        const modal = document.getElementById('addClientModal');
        if (!modal || modal.style.display === 'none' || !this._addDeviceSupportsWorkspaceModes()) return;
        const prevCount = (this._setupAccountOptions || []).length;
        this._setupAccountOptions = this._addDeviceAccountOptions();
        this._fillDirectSaveTargetSelect();
        window.__omtDropdowns?.mountOmtDropdownsIn(modal);
        if (this._setupTargetMode === 'account') {
            const exists = this._setupAccountOptions.some(item => item.id === this._setupSelectedAccountId);
            if (!exists) {
                this._setupSelectedAccountId = this._setupAccountOptions[0]?.id || '';
            }
            this._syncSetupAccountPickerButton();
            const hasAccounts = this._setupAccountOptions.length > 0;
            const targetSection = document.getElementById('setupTargetSection');
            const pickerRow = document.getElementById('setupAccountPickerRow');
            const noAccounts = document.getElementById('setupNoAccountsNotice');
            const accountFlow = document.getElementById('setupAccountFlow');
            if (pickerRow) pickerRow.hidden = !hasAccounts;
            if (noAccounts) noAccounts.hidden = hasAccounts;
            if (accountFlow) accountFlow.hidden = !hasAccounts;
            if (targetSection) targetSection.classList.toggle('is-empty', !hasAccounts);
            if (hasAccounts && (!exists || prevCount === 0)) {
                const chosen = this._setupAccountOptions.find(item => item.id === this._setupSelectedAccountId);
                if (chosen) void this._openRegisteredDeviceSetup(chosen.profile);
            }
        }
    }

    async _switchSetupTarget(target) {
        const next = target === 'direct' ? 'direct' : 'account';
        this._setupTargetMode = next;
        this._closeSetupAccountPicker();
        document.querySelectorAll('#setupTargetTabs [data-setup-target]').forEach(btn => {
            const active = btn.dataset.setupTarget === next;
            btn.classList.toggle('active', active);
            btn.setAttribute('aria-selected', active ? 'true' : 'false');
        });
        const targetHint = document.getElementById('setupTargetHint');
        if (targetHint) {
            targetHint.textContent = this.t(next === 'direct'
                ? 'add_device_mode_direct_hint'
                : 'add_device_mode_account_hint');
        }
        const targetSection = document.getElementById('setupTargetSection');
        const pickerRow = document.getElementById('setupAccountPickerRow');
        const noAccounts = document.getElementById('setupNoAccountsNotice');
        const accountFlow = document.getElementById('setupAccountFlow');
        const directFlow = document.getElementById('setupDirectFlow');

        if (next === 'direct') {
            this._startSetupWizardGeneration();
            if (targetSection) targetSection.classList.remove('is-empty');
            if (pickerRow) pickerRow.hidden = true;
            if (noAccounts) noAccounts.hidden = true;
            if (accountFlow) accountFlow.hidden = true;
            if (directFlow) {
                directFlow.hidden = false;
                directFlow.classList.remove('setup-pane-enter');
                void directFlow.offsetWidth;
                directFlow.classList.add('setup-pane-enter');
            }
            this._renderDirectSetupPane();
            await this._loadDirectPublicKey();
            return;
        }

        if (directFlow) directFlow.hidden = true;
        this._setupAccountOptions = this._addDeviceAccountOptions();
        const hasAccounts = this._setupAccountOptions.length > 0;
        if (targetSection) targetSection.classList.toggle('is-empty', !hasAccounts);
        if (pickerRow) pickerRow.hidden = !hasAccounts;
        if (noAccounts) noAccounts.hidden = hasAccounts;
        if (accountFlow) {
            accountFlow.hidden = !hasAccounts;
            if (hasAccounts) {
                accountFlow.classList.remove('setup-pane-enter');
                void accountFlow.offsetWidth;
                accountFlow.classList.add('setup-pane-enter');
            }
        }

        if (!hasAccounts) {
            this._setupSelectedAccountId = '';
            this._syncSetupAccountPickerButton();
            this._startSetupWizardGeneration();
            return;
        }

        let selected = this._setupAccountOptions.find(item => item.id === this._setupSelectedAccountId);
        if (!selected) {
            selected = this._setupAccountOptions[0];
            this._setupSelectedAccountId = selected.id;
        }
        this._syncSetupAccountPickerButton();
        await this._openRegisteredDeviceSetup(selected.profile);
    }

    _syncSetupAccountPickerButton() {
        const labelEl = document.getElementById('setupAccountPickerLabel');
        const hostEl = document.getElementById('setupAccountPickerHost');
        const selected = (this._setupAccountOptions || []).find(item => item.id === this._setupSelectedAccountId);
        if (labelEl) {
            labelEl.textContent = selected ? selected.name : this.t('add_device_select_account_placeholder');
        }
        if (hostEl) {
            hostEl.textContent = selected && selected.host && selected.host !== selected.name ? selected.host : '';
            hostEl.hidden = !hostEl.textContent;
        }
    }

    _closeSetupAccountPicker() {
        const menu = this._setupAccountPickerMenu;
        if (!menu) return;
        this._setupAccountPickerMenu = null;
        this._setupAccountPickerEsc?.();
        this._setupAccountPickerEsc = null;
        this._setupAccountPickerCleanup?.();
        this._setupAccountPickerCleanup = null;
        menu.remove();
        const btn = document.getElementById('setupAccountPickerBtn');
        if (btn) btn.setAttribute('aria-expanded', 'false');
    }

    _toggleSetupAccountPicker(anchorBtn) {
        const btn = anchorBtn || document.getElementById('setupAccountPickerBtn');
        if (!btn) return;
        if (this._setupAccountPickerMenu) {
            this._closeSetupAccountPicker();
            return;
        }
        window.__omtDropdowns?.closeAll?.();
        const isTouchMobile = Boolean(
            this.isMobile
            || (typeof window !== 'undefined' && window.matchMedia?.('(pointer: coarse)')?.matches),
        );
        if (isTouchMobile && document.activeElement && typeof document.activeElement.blur === 'function') {
            try { document.activeElement.blur(); } catch (_) {}
        }
        const menu = document.createElement('div');
        menu.className = 'omt-dd-menu omt-dd-menu-modal add-device-account-menu';
        menu.setAttribute('role', 'listbox');
        menu.dataset.open = '1';

        const search = document.createElement('input');
        search.type = 'search';
        search.className = 'add-device-account-search';
        search.placeholder = this.t('add_device_filter_accounts');
        search.autocomplete = 'off';
        search.spellcheck = false;
        menu.appendChild(search);

        const listEl = document.createElement('div');
        listEl.className = 'add-device-account-list';
        menu.appendChild(listEl);

        const divider = document.createElement('div');
        divider.className = 'add-device-account-divider';
        menu.appendChild(divider);

        const newItem = document.createElement('div');
        newItem.className = 'omt-dd-item add-device-account-new';
        newItem.setAttribute('role', 'option');
        newItem.textContent = '+ ' + this.t('add_device_new_account');
        newItem.addEventListener('click', () => {
            this._closeSetupAccountPicker();
            this._openNewAccountFromAddDevice();
        });
        menu.appendChild(newItem);

        const renderOptions = (filterText = '') => {
            const q = String(filterText || '').trim().toLowerCase();
            listEl.replaceChildren();
            const matches = (this._setupAccountOptions || []).filter(item => {
                if (!q) return true;
                return (item.name || '').toLowerCase().includes(q)
                    || (item.host || '').toLowerCase().includes(q);
            });
            if (!matches.length) {
                const empty = document.createElement('div');
                empty.className = 'add-device-account-empty';
                empty.textContent = this.t('add_device_no_matching_accounts');
                listEl.appendChild(empty);
                return;
            }
            for (const opt of matches) {
                const row = document.createElement('div');
                const isSelected = opt.id === this._setupSelectedAccountId;
                row.className = 'omt-dd-item add-device-account-item' + (isSelected ? ' omt-dd-item-selected' : '');
                row.setAttribute('role', 'option');
                row.setAttribute('aria-selected', String(isSelected));
                row.dataset.accountId = opt.id;
                const nameSpan = document.createElement('span');
                nameSpan.className = 'add-device-account-item-name';
                nameSpan.textContent = opt.name;
                row.appendChild(nameSpan);
                if (opt.host && opt.host !== opt.name) {
                    const hostSpan = document.createElement('span');
                    hostSpan.className = 'add-device-account-item-host';
                    hostSpan.textContent = opt.host;
                    row.appendChild(hostSpan);
                }
                row.addEventListener('click', () => {
                    this._selectSetupAccount(opt);
                });
                listEl.appendChild(row);
            }
        };

        renderOptions('');
        search.addEventListener('input', () => renderOptions(search.value));
        search.addEventListener('keydown', (event) => {
            if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
                event.preventDefault();
                event.stopPropagation();
                const rows = Array.from(listEl.querySelectorAll('.add-device-account-item'));
                if (!rows.length) return;
                const cur = rows.findIndex(r => r.classList.contains('omt-dd-item-active'));
                const sel = rows.findIndex(r => r.classList.contains('omt-dd-item-selected'));
                const delta = event.key === 'ArrowDown' ? 1 : -1;
                const idx = Math.max(0, Math.min(rows.length - 1, (cur === -1 ? sel : cur) + delta));
                rows.forEach((r, i) => r.classList.toggle('omt-dd-item-active', i === idx));
                rows[idx].scrollIntoView({ block: 'nearest' });
            } else if (event.key === 'Enter') {
                event.preventDefault();
                event.stopPropagation();
                const target = listEl.querySelector('.omt-dd-item-active')
                    || listEl.querySelector('.add-device-account-item');
                if (target) {
                    const chosen = (this._setupAccountOptions || []).find(o => o.id === target.dataset.accountId);
                    if (chosen) this._selectSetupAccount(chosen);
                }
            }
        });

        document.body.appendChild(menu);
        menu.style.minWidth = Math.max(240, btn.offsetWidth) + 'px';
        if (window.__omtDropdowns?.placeMenu) {
            window.__omtDropdowns.placeMenu(menu, btn, { maxHeight: 300 });
        } else {
            const rect = btn.getBoundingClientRect();
            menu.style.left = rect.left + 'px';
            menu.style.top = (rect.bottom + 4) + 'px';
        }
        btn.setAttribute('aria-expanded', 'true');
        this._setupAccountPickerMenu = menu;
        this._setupAccountPickerEsc = (typeof this._registerPopupEscape === 'function')
            ? this._registerPopupEscape(menu, () => {
                this._closeSetupAccountPicker();
                btn.focus();
            })
            : null;

        const onPointerDown = (event) => {
            if (menu.contains(event.target) || btn.contains(event.target)) return;
            this._closeSetupAccountPicker();
        };
        const onScroll = (event) => {
            const target = event.target;
            if (menu.contains(target)) return;
            if (target && target !== document && target !== window
                && typeof target.contains === 'function' && !target.contains(btn)) {
                return;
            }
            this._closeSetupAccountPicker();
        };
        const onResize = () => {
            // On mobile, opening/closing the IME fires window.resize. Never
            // auto-close the account picker because of a keyboard resize —
            // simply re-place it relative to the anchor button.
            if (isTouchMobile || menu.contains(document.activeElement)) {
                if (window.__omtDropdowns?.placeMenu) {
                    window.__omtDropdowns.placeMenu(menu, btn, { maxHeight: 300 });
                }
                return;
            }
            this._closeSetupAccountPicker();
        };
        document.addEventListener('pointerdown', onPointerDown, true);
        document.addEventListener('scroll', onScroll, true);
        window.addEventListener('resize', onResize);
        this._setupAccountPickerCleanup = () => {
            document.removeEventListener('pointerdown', onPointerDown, true);
            document.removeEventListener('scroll', onScroll, true);
            window.removeEventListener('resize', onResize);
        };
        if (!isTouchMobile) {
            search.focus();
        }
    }

    _selectSetupAccount(opt) {
        this._closeSetupAccountPicker();
        if (!opt) return;
        const changed = this._setupSelectedAccountId !== opt.id;
        this._setupSelectedAccountId = opt.id;
        this._syncSetupAccountPickerButton();
        const noAccounts = document.getElementById('setupNoAccountsNotice');
        const accountFlow = document.getElementById('setupAccountFlow');
        if (noAccounts) noAccounts.hidden = true;
        if (accountFlow) accountFlow.hidden = false;
        if (changed) {
            void this._openRegisteredDeviceSetup(opt.profile);
        }
    }

    _openNewAccountFromAddDevice() {
        this._closeSetupAccountPicker();
        void this._openProfileSetup('account');
    }

    _resetDirectDeviceForm() {
        this._directAuthDeferred = false;
        this._showDirectGuideStep('auth', false);
        this._directParsedName = '';
        this._directParsedDerpServers = [];
        this._directDerpMetaByUrl = new Map();
        this._directPrimaryDerpMeta = null;
        this._directPrimaryFormUrl = '';
        this._directParsedTailscaleIp = '';
        this._directFpInvalid = false;
        this._lastParsedPasteText = '';
        this._clearDerpProbeResult();
        for (const id of [
            'setupDirectPasteBox', 'setupDirectAddr', 'setupDirectFp',
            'setupDirectListen', 'setupDirectInstallDerp', 'setupDirectStunDomain',
            'setupDirectDerpNodeKey', 'setupDirectDerpCertSha256',
            'setupDirectDerpSni', 'setupDirectDerpMapBox',
        ]) {
            const el = document.getElementById(id);
            if (el) el.value = '';
        }
        const derpUrlEl = document.getElementById('setupDirectDerpUrl');
        if (derpUrlEl) derpUrlEl.value = 'txt://stun.ohmyterm.com';
        this._syncDerpNodeOptions(derpUrlEl?.value || '');
        const ipDerpEl = document.getElementById('setupDirectIpDerp');
        if (ipDerpEl) ipDerpEl.checked = false;
        const tsDetails = document.getElementById('setupDirectTailscaleDetails');
        if (tsDetails) {
            tsDetails.open = false;
            tsDetails.hidden = !this._shellInfo?.tailscale_derp;
        }
        const tsBadge = document.getElementById('setupDirectTailscaleAdvBadge');
        if (tsBadge) tsBadge.hidden = true;
        const tsMapPanel = document.getElementById('setupDirectDerpMapPanel');
        if (tsMapPanel) tsMapPanel.hidden = true;
        const tsProbe = document.getElementById('setupDirectDerpProbeResult');
        if (tsProbe) { tsProbe.hidden = true; tsProbe.replaceChildren(); }
        const tsChips = document.getElementById('setupDirectTsPeerChips');
        if (tsChips) { tsChips.hidden = true; tsChips.replaceChildren(); }
        const tsPeersRow = document.getElementById('setupDirectTsPeersRow');
        if (tsPeersRow) tsPeersRow.hidden = !!this._shellInfo?.mobile_shell;
        const err = document.getElementById('setupDirectError');
        if (err) { err.textContent = ''; err.style.display = 'none'; }
        this._renderDirectAddrChoices([]);
        this._showDirectSmartHint('');
        const stunDetails = document.getElementById('setupDirectStunDetails');
        if (stunDetails) stunDetails.open = false;
        const advBadge = document.getElementById('setupDirectAdvBadge');
        if (advBadge) advBadge.hidden = true;
        const pubDetails = document.getElementById('setupPubkeyDetails');
        if (pubDetails) pubDetails.open = false;
    }

    _fillDirectSaveTargetSelect() {
        // Direct devices added from the Direct tab are always saved locally on this client;
        // account-bound devices are enrolled via the Account tab.
    }

    _fillDirectMirrorSelect() {
        const select = document.getElementById('setupDirectMirror');
        if (!select) return;
        const mirrors = (typeof this._allMirrors === 'function') ? this._allMirrors() : [];
        const source = this._readOmtcSource ? this._readOmtcSource() : '';
        const stored = mirrors.find((m) => m.omtc === source);
        const options = mirrors.map((m) => ({
            value: m.id,
            label: (typeof this._mirrorDisplayName === 'function')
                ? this._mirrorDisplayName(m) : (m.label || m.id),
        }));
        if (source && !stored) {
            options.push({ value: 'custom:stored', label: this.t('add_device_mirror_custom_stored', { url: source }) });
        }
        select.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('');
        for (const opt of options) {
            const el = document.createElement('option');
            el.value = opt.value;
            el.textContent = opt.label;
            select.appendChild(el);
        }
        let chosen = '';
        {
            let explicit = '';
            try { explicit = localStorage.getItem('omt_default_mirror') || ''; } catch (_) {}
            if (explicit && options.some((o) => o.value === explicit)) chosen = explicit;
        }
        if (!chosen && options.some((o) => o.value === 'custom:stored')) chosen = 'custom:stored';
        if (!chosen) {
            const def = (typeof this._readDefaultMirrorId === 'function')
                ? this._readDefaultMirrorId() : 'builtin:github';
            if (options.some((o) => o.value === def)) chosen = def;
        }
        if (!chosen) chosen = 'builtin:github';
        select.value = chosen;
        select.onchange = () => this._renderDirectInstallCommands();
    }

    _refreshDirectLocalButton() {
        const btn = document.getElementById('setupDirectLocalBtn');
        if (!btn) return;
        if (!this._shellInfo?.local_omtc_setup) {
            btn.hidden = true;
            return;
        }
        btn.hidden = false;
        btn.disabled = false;
        this._localOmtcInstalledState = null;
        btn.textContent = this.t('add_device_this_computer');
        if (typeof this._hostInvoke === 'function') {
            this._hostInvoke('local_omtc_installed').then((installed) => {
                this._localOmtcInstalledState = !!installed;
                btn.textContent = this.t(installed ? 'add_device_this_computer' : 'add_device_local_install_and_add');
            }).catch(() => {
                this._localOmtcInstalledState = null;
                btn.textContent = this.t('add_device_this_computer');
            });
        }
    }

    _formatDirectSetupError(error) {
        const raw = String(error?.message || error || '').trim();
        if (!raw) return '';
        if (/declined|cancelled by user|canceled by user/i.test(raw)) return '';
        if (/port is already in use|no free local port/i.test(raw)) return this.t('add_device_err_port_busy');
        if (/version needs an upgrade/i.test(raw)) return this.t('add_device_err_omtc_upgrade');
        if (/finish or close the current profile sign-in/i.test(raw)) return this.t('add_device_err_signin_pending');
        if (/identity changed/i.test(raw)) return this.t('add_device_err_identity_changed');
        if (/enter a device IP address/i.test(raw)) return this.t('add_device_err_invalid_addr');
        if (/invalid .*fingerprint/i.test(raw)) return this.t('add_device_err_invalid_fp');
        return raw;
    }

    _setDirectSetupError(msg) {
        const errEl = document.getElementById('setupDirectError');
        if (!errEl) return;
        errEl.textContent = msg || '';
        errEl.style.display = msg ? 'block' : 'none';
        if (msg && typeof errEl.scrollIntoView === 'function') {
            try { errEl.scrollIntoView({ block: 'nearest' }); } catch (_) {}
        }
    }

    async _setupAddLocalOmtc(btn) {
        if (!this._shellInfo?.local_omtc_setup) return;
        if (typeof this._hostInvoke !== 'function' || this._localOmtcInstalledState === null) {
            this.closeAddClient();
            await this._openProfileSetup('local');
            return;
        }
        const origDisabled = btn ? btn.disabled : false;
        if (btn) btn.disabled = true;
        this._setDirectSetupError('');
        try {
            const created = await this._hostInvoke('local_omtc_add', { install: !this._localOmtcInstalledState });
            await this._syncOwnShellProfile?.();
            await this._loadWorkspaceProfiles?.();
            await this.fetchDevices?.(false);
            void this.fetchSessions?.();
            await this.fetchAllDevices?.();
            const addedDev = (this.devices || []).find((d) => created?.id && d.profile_id === created.id)
                || (this.devices || []).find((d) => d.direct_endpoint?.address === created?.direct_device?.address);
            const addedName = String(addedDev?.name || created?.name || '').trim();
            if (addedDev?.id) {
                this._showSetupSuccessModal({
                    deviceId: addedDev.id,
                    deviceName: addedName,
                    headingText: addedName
                        ? this.t('add_device_direct_ready_named', { name: addedName })
                        : this.t('add_device_ready_unnamed'),
                    showBootstrapGuide: false,
                });
            } else {
                this.closeAddClient();
                this.showToast?.(this.t('add_device_local_added'));
            }
        } catch (error) {
            const raw = String(error?.message || error || '');
            if (/unavailable in this window/i.test(raw)) {
                this.closeAddClient();
                await this._openProfileSetup('local');
                return;
            }
            const formatted = this._formatDirectSetupError(error);
            if (!formatted) return;
            if (document.getElementById('setupDirectError')) {
                this._setDirectSetupError(formatted);
            } else {
                this.showMessage?.(this.t('add_device_this_computer'), formatted, 'error');
            }
        } finally {
            if (btn) btn.disabled = origDisabled;
        }
    }

    _switchDirectSetupMode(mode) {
        this._setDirectSetupError('');
        this._directSetupMode = mode === 'install' ? 'install' : 'installed';
        this._renderDirectSetupPane();
        const activePane = document.getElementById(
            this._directSetupMode === 'install' ? 'setupDirectInstallPane' : 'setupDirectInstalledPane');
        if (activePane) {
            activePane.classList.remove('setup-pane-enter');
            void activePane.offsetWidth;
            activePane.classList.add('setup-pane-enter');
        }
        if (this._directSetupMode === 'install') {
            if (!this._directAuthPubkey
                && !(this._directAuthPubkeyLoading && this._directAuthPubkeyGen === this._setupGeneration)) {
                void this._loadDirectPublicKey();
            } else {
                this._renderDirectInstallCommands();
            }
        }
    }

    _goDirectConnectFromInstall() {
        const listen = (document.getElementById('setupDirectListen')?.value || '').trim();
        const portMatch = listen.match(/:(\d{2,5})$/);
        const addrEl = document.getElementById('setupDirectAddr');
        if (addrEl && portMatch && !addrEl.value.trim()) {
            addrEl.placeholder = '192.168.1.10:' + portMatch[1];
        }
        this._switchDirectSetupMode('installed');
        this._showDirectGuideStep('import');
    }

    _switchDirectSetupOs(os) {
        this._directSetupOs = os === 'windows' ? 'windows' : 'unix';
        this._renderDirectSetupPane();
    }

    _switchDirectNetMode(mode) {
        const next = (mode === 'custom' || mode === 'trial') ? mode : 'official';
        this._directNetMode = next;
        this._renderDirectNetModeUi();
        this._renderDirectInstallCommands(true);
    }

    _renderDirectNetModeUi() {
        const mode = (this._directNetMode === 'custom' || this._directNetMode === 'trial')
            ? this._directNetMode
            : 'official';
        document.querySelectorAll('#setupDirectNetModeTabs [data-direct-net]').forEach(btn => {
            const active = btn.dataset.directNet === mode;
            btn.classList.toggle('active', active);
            btn.setAttribute('aria-selected', active ? 'true' : 'false');
        });
        const hintEl = document.getElementById('setupDirectNetModeHint');
        if (hintEl) {
            const key = mode === 'custom'
                ? 'add_device_direct_net_custom_hint'
                : (mode === 'trial' ? 'add_device_direct_net_trial_hint' : 'add_device_direct_net_official_hint');
            hintEl.textContent = this.t(key);
        }
        const customRow = document.getElementById('setupDirectCustomDerpRow');
        if (customRow) customRow.hidden = mode !== 'custom';
    }

    _renderDirectSetupPane() {
        const mode = this._directSetupMode === 'install' ? 'install' : 'installed';
        const os = this._directSetupOs === 'windows' ? 'windows' : 'unix';
        document.querySelectorAll('#setupDirectSubTabs [data-direct-mode]').forEach(btn => {
            const active = btn.dataset.directMode === mode;
            btn.classList.toggle('active', active);
            btn.setAttribute('aria-selected', active ? 'true' : 'false');
        });
        const installedPane = document.getElementById('setupDirectInstalledPane');
        const installPane = document.getElementById('setupDirectInstallPane');
        if (installedPane) installedPane.hidden = mode !== 'installed';
        if (installPane) installPane.hidden = mode !== 'install';

        document.querySelectorAll('#setupDirectOsTabs [data-direct-os]').forEach(btn => {
            const active = btn.dataset.directOs === os;
            btn.classList.toggle('active', active);
            btn.setAttribute('aria-selected', active ? 'true' : 'false');
        });
        const hasPubkey = Boolean(this._directAuthPubkey);
        const unixPane = document.getElementById('setupDirectPaneUnix');
        const winPane = document.getElementById('setupDirectPaneWindows');
        if (unixPane) unixPane.style.display = hasPubkey && os === 'unix' ? 'block' : 'none';
        if (winPane) winPane.style.display = hasPubkey && os === 'windows' ? 'block' : 'none';
        this._renderDirectNetModeUi();
        this._syncDirectInstallPubkeyNotice();
    }

    _syncDirectInstallPubkeyNotice() {
        const notice = document.getElementById('setupDirectInstallPubkeyNotice');
        const statusEl = document.getElementById('setupDirectInstallPubkeyStatus');
        const retryBtn = document.getElementById('setupDirectInstallPubkeyRetry');
        if (!notice) return;
        if (this._directAuthPubkey) {
            notice.hidden = true;
            if (retryBtn) retryBtn.hidden = true;
            return;
        }
        const loading = Boolean(this._directAuthPubkeyLoading && this._directAuthPubkeyGen === this._setupGeneration);
        notice.hidden = false;
        if (statusEl) {
            statusEl.textContent = loading
                ? this.t('add_device_direct_pubkey_loading')
                : (this._directAuthPubkeyError || this.t('add_device_direct_install_pubkey_missing'));
        }
        if (retryBtn) retryBtn.hidden = loading;
    }

    _formatDirectPubkeyError(error) {
        const raw = String(error?.message || error || '').trim();
        const code = String(error?.code || '').trim();
        if (code === 'cancelled' || /^cancelled$/i.test(raw)) {
            return this.t('add_device_pubkey_err_cancelled');
        }
        if (/not bound to an active profile/i.test(raw)) {
            return this.t('add_device_pubkey_err_unbound_profile');
        }
        if (code === 'passphrase_invalid' || /passphrase_invalid/i.test(raw)) {
            return this.t('add_device_pubkey_err_passphrase_invalid');
        }
        if (/^key_file_(?:unavailable|invalid):/i.test(raw)) {
            const detail = raw.replace(/^key_file_(?:unavailable|invalid):\s*/i, '').trim() || raw;
            return this.t('add_device_pubkey_err_key_unavailable', { detail });
        }
        if (this._isIdentityUnlockError?.(error) && raw) {
            return raw;
        }
        if (raw) {
            return this.t('add_device_pubkey_err_generic', { message: raw });
        }
        return this.t('add_device_direct_pubkey_missing');
    }

    async _loadDirectPublicKey() {
        const generation = this._setupGeneration;
        const retryBtn = document.querySelector('[data-act="direct-guide-retry"]');
        let failure = '';
        const statusEl = document.getElementById('setupDirectAuthPubkeyStatus');
        const row = document.getElementById('setupDirectAuthPubkeyRow');
        const code = document.getElementById('setupDirectAuthPubkey');
        const copyBtn = document.getElementById('setupDirectCopyPubkeyBtn');
        const nextBtn = document.querySelector('[data-act="direct-guide-next"]');
        let publicKey = this._directAuthPubkey || '';
        if (!publicKey) {
            if (this._directAuthPubkeyLoading && this._directAuthPubkeyGen === generation) {
                return '';
            }
            this._directAuthPubkeyLoading = true;
            this._directAuthPubkeyGen = generation;
            this._directAuthPubkeyError = '';
            if (row) row.hidden = true;
            if (copyBtn) copyBtn.hidden = true;
            if (retryBtn) retryBtn.hidden = true;
            if (nextBtn) {
                nextBtn.hidden = false;
                nextBtn.disabled = true;
            }
            if (statusEl) {
                statusEl.textContent = this.t('add_device_direct_pubkey_loading');
                statusEl.hidden = false;
            }
            this._renderDirectInstallCommands();
            if (this._nativeIdentityBridge || this._isTauri) {
                try {
                    publicKey = await this._getIdentityPublicKeySSH({ global: true }, { key: 'unlock_identity_action_add_device' }) || '';
                } catch (e) {
                    failure = this._formatDirectPubkeyError(e);
                }
            } else if (this.cryptoReady && this._identity) {
                publicKey = this._identityPublicKeyWithClientName() || '';
            }
            if (!this._isActiveSetupWizardGeneration(generation)) return '';
            this._directAuthPubkeyLoading = false;
            this._directAuthPubkey = String(publicKey || '').trim();
            this._directAuthPubkeyError = this._directAuthPubkey ? '' : failure;
        }
        if (code) code.textContent = this._directAuthPubkey;
        if (row) row.hidden = !this._directAuthPubkey;
        if (copyBtn) copyBtn.hidden = !this._directAuthPubkey;
        if (retryBtn) retryBtn.hidden = !!this._directAuthPubkey;
        if (nextBtn) {
            nextBtn.disabled = !this._directAuthPubkey;
            nextBtn.hidden = !this._directAuthPubkey;
        }
        if (statusEl) {
            if (this._directAuthPubkey) {
                statusEl.hidden = true;
            } else {
                statusEl.textContent = failure || this.t('add_device_direct_pubkey_missing');
                statusEl.hidden = false;
            }
        }
        this._renderDirectInstallCommands();
        return this._directAuthPubkey;
    }

    _resolveInstallMirrorUrl(baseUrl, customUrl = '', version = '') {
        let base = String(customUrl || baseUrl || '').trim().replace(/\/+$/, '');
        if (!base) return '';
        const tag = String(version || '').trim();
        if (!tag || /^latest$/i.test(tag)) return base;
        if (/\/releases\/latest\/download$/i.test(base)) {
            return base.replace(/\/releases\/latest\/download$/i, '/releases/download/' + encodeURIComponent(tag));
        }
        if (/\/releases\/download\/latest$/i.test(base)) {
            return base.replace(/\/releases\/download\/latest$/i, '/releases/download/' + encodeURIComponent(tag));
        }
        if (base.endsWith('/' + tag) || base.endsWith('/' + encodeURIComponent(tag))) {
            return base;
        }
        const isPrerelease = /-(?:alpha|beta|rc)\b/i.test(tag);
        if (isPrerelease && /\/dist$/i.test(base)) {
            return base.replace(/\/dist$/i, '/beta/' + encodeURIComponent(tag));
        }
        if (isPrerelease && /\/omtd$/i.test(base)) {
            return base + '/beta/' + encodeURIComponent(tag);
        }
        return base + '/' + encodeURIComponent(tag);
    }

    _needsInsecureReleaseHostEnv(url) {
        const s = String(url || '').trim();
        if (!/^http:\/\//i.test(s)) return false;
        return !/^http:\/\/(?:localhost|127\.0\.0\.1|\[::1\])(?:[:/]|$)/i.test(s);
    }

    _hasCustomMirrorOverride(scope = 'account') {
        const urlId = scope === 'direct' ? 'setupDirectMirrorCustomUrl' : 'setupMirrorCustomUrl';
        const verId = scope === 'direct' ? 'setupDirectMirrorVersion' : 'setupMirrorVersion';
        const customUrl = (document.getElementById(urlId)?.value || '').trim();
        const version = (document.getElementById(verId)?.value || '').trim();
        return !!(customUrl || (version && !/^latest$/i.test(version)));
    }

    _syncMirrorAdvancedPreview(scope = 'account') {
        const isDirect = scope === 'direct';
        const urlEl = document.getElementById(isDirect ? 'setupDirectMirrorCustomUrl' : 'setupMirrorCustomUrl');
        const verEl = document.getElementById(isDirect ? 'setupDirectMirrorVersion' : 'setupMirrorVersion');
        const badgeEl = document.getElementById(isDirect ? 'setupDirectMirrorAdvBadge' : 'setupMirrorAdvBadge');
        const previewEl = document.getElementById(isDirect ? 'setupDirectMirrorResolvedPreview' : 'setupMirrorResolvedPreview');
        const customUrl = (urlEl?.value || '').trim();
        const version = (verEl?.value || '').trim();
        const active = !!(customUrl || (version && !/^latest$/i.test(version)));
        if (badgeEl) badgeEl.hidden = !active;
        const resolved = isDirect ? this._selectedDirectMirrorBase() : this._selectedAddClientMirrorBase();
        if (previewEl) {
            previewEl.hidden = !active || !resolved;
            if (active && resolved) {
                previewEl.textContent = this.t('add_device_mirror_resolved_preview', { url: resolved });
            }
        }
    }

    _onMirrorAdvancedInput(scope) {
        const isDirect = scope === 'direct';
        const srcUrl = (document.getElementById(isDirect ? 'setupDirectMirrorCustomUrl' : 'setupMirrorCustomUrl')?.value || '');
        const srcVer = (document.getElementById(isDirect ? 'setupDirectMirrorVersion' : 'setupMirrorVersion')?.value || '');
        // Mirror edits across Account & Direct tabs so users only type a test mirror/tag once.
        const peerUrlEl = document.getElementById(isDirect ? 'setupMirrorCustomUrl' : 'setupDirectMirrorCustomUrl');
        const peerVerEl = document.getElementById(isDirect ? 'setupMirrorVersion' : 'setupDirectMirrorVersion');
        if (peerUrlEl && peerUrlEl.value !== srcUrl) peerUrlEl.value = srcUrl;
        if (peerVerEl && peerVerEl.value !== srcVer) peerVerEl.value = srcVer;
        this._syncMirrorAdvancedPreview('account');
        this._syncMirrorAdvancedPreview('direct');
        if (this._setupToken && this._setupAuthorizedPubkey) {
            this._renderSetupCommandBlock();
        }
        this._renderDirectInstallCommands(true);
    }

    _selectedDirectMirrorBase() {
        const select = document.getElementById('setupDirectMirror');
        let base = '';
        if (select && select.value) {
            if (select.value === 'custom:stored') {
                base = this._readOmtcSource ? this._readOmtcSource() : '';
            } else {
                const mirror = (typeof this._resolveMirror === 'function')
                    ? this._resolveMirror(select.value) : null;
                base = mirror ? mirror.omtc : '';
            }
        }
        if (!base) {
            base = (this._readOmtcSource ? this._readOmtcSource() : '')
                || 'https://github.com/oh-my-term/release-omtc/releases/latest/download';
        }
        const customUrl = (document.getElementById('setupDirectMirrorCustomUrl')?.value || '').trim();
        const version = (document.getElementById('setupDirectMirrorVersion')?.value || '').trim();
        return this._resolveInstallMirrorUrl(base, customUrl, version);
    }

    _renderDirectInstallCommands(fromUserEdit = false) {
        const linuxEl = document.getElementById('setupDirectLinuxCmd');
        const winEl = document.getElementById('setupDirectWindowsCmd');
        if (!linuxEl && !winEl) return;
        this._syncMirrorAdvancedPreview('direct');
        const installShHost = this._selectedDirectMirrorBase()
            || (this._readOmtcSource ? this._readOmtcSource() : '')
            || 'https://github.com/oh-my-term/release-omtc/releases/latest/download';
        const omtcPubkey = this._hasCustomMirrorOverride('direct')
            ? ''
            : ((this._readMirrorPubkey ? this._readMirrorPubkey() : '')
                || (this._readOmtcPubkey ? this._readOmtcPubkey() : ''));
        const insecureHost = this._needsInsecureReleaseHostEnv(installShHost);
        const listen = (document.getElementById('setupDirectListen')?.value || '').trim();
        const netMode = (this._directNetMode === 'custom' || this._directNetMode === 'trial')
            ? this._directNetMode
            : 'official';
        const customDerp = (document.getElementById('setupDirectInstallDerp')?.value || '').trim();
        const hasCustomDerp = Boolean(netMode === 'custom' && customDerp && customDerp !== 'txt://stun.ohmyterm.com');
        const stunDomain = (document.getElementById('setupDirectStunDomain')?.value || '').trim();
        const advBadge = document.getElementById('setupDirectAdvBadge');
        if (advBadge) advBadge.hidden = !(listen || stunDomain);
        const authorizedPubkey = this._directAuthPubkey || '';
        if (!authorizedPubkey) {
            if (linuxEl) {
                delete linuxEl.dataset.fullCmd;
                linuxEl.textContent = '';
            }
            if (winEl) {
                delete winEl.dataset.fullCmd;
                winEl.textContent = '';
            }
            this._renderDirectSetupPane();
            return;
        }
        const installShUrl = installShHost.replace(/\/+$/, '') + '/install-v3.sh?nocache=' + Date.now();
        const envParts = [
            'OMT_DIRECT=1',
            'OMT_TAILSCALE_MODE=' + netMode,
            'OMT_RELEASE_HOST=' + this._shellQuote(installShHost),
        ];
        if (insecureHost) envParts.push('OMT_ALLOW_INSECURE_RELEASE_HOST=1');
        if (omtcPubkey) envParts.push('OMT_RELEASE_PUBKEY_B64=' + this._shellQuote(omtcPubkey));
        if (listen) envParts.push('OMT_DIRECT_LISTEN=' + this._shellQuote(listen));
        if (hasCustomDerp) envParts.push('OMT_DERP_URL=' + this._shellQuote(customDerp));
        if (stunDomain) envParts.push('OMTC_STUN_DOMAIN=' + this._shellQuote(stunDomain));
        envParts.push('OMT_AUTHORIZED_PUBKEY=' + this._shellQuote(authorizedPubkey));
        if (linuxEl) {
            this._setInstallCmdBox(
                'setupDirectLinuxCmd',
                `curl -fsSL ${this._shellQuote(installShUrl)} | ${envParts.join(' ')} bash`,
            );
        }
        if (winEl) {
            const psQuote = (s) => "'" + String(s).replace(/'/g, "''") + "'";
            const installPs1Url = installShHost.replace(/\/+$/, '') + '/install-v3.ps1?nocache=' + Date.now();
            const psParts = [
                "$env:OMT_DIRECT='1'",
                '$env:OMT_TAILSCALE_MODE=' + psQuote(netMode),
                '$env:OMT_RELEASE_HOST=' + psQuote(installShHost),
                ...(insecureHost ? ["$env:OMT_ALLOW_INSECURE_RELEASE_HOST='1'"] : []),
                ...(omtcPubkey ? ['$env:OMT_RELEASE_PUBKEY_B64=' + psQuote(omtcPubkey)] : []),
                ...(listen ? ['$env:OMT_DIRECT_LISTEN=' + psQuote(listen)] : []),
                ...(hasCustomDerp ? ['$env:OMT_DERP_URL=' + psQuote(customDerp)] : []),
                ...(stunDomain ? ['$env:OMTC_STUN_DOMAIN=' + psQuote(stunDomain)] : []),
                '$env:OMT_AUTHORIZED_PUBKEY=' + psQuote(authorizedPubkey),
                "$p=Join-Path $env:TEMP 'omt-install-v3.ps1'",
                'for($i=1;$i -le 3;$i++){try{Invoke-WebRequest -UseBasicParsing '
                    + psQuote(installPs1Url) + ' -OutFile $p -ErrorAction Stop;break}'
                    + 'catch{if($i -lt 3){Start-Sleep 2}}}',
                "if(Test-Path $p){powershell -NoProfile -ExecutionPolicy Bypass -File $p}"
                    + "else{Write-Host 'ERROR: failed to download install-v3.ps1 after 3 attempts (file missing or quarantined by security software)'}",
            ];
            this._setInstallCmdBox('setupDirectWindowsCmd', psParts.join('; '));
        }
        this._renderDirectSetupPane();
        if (fromUserEdit) {
            for (const id of ['setupDirectUnixUpdated', 'setupDirectWinUpdated']) {
                const pill = document.getElementById(id);
                if (!pill) continue;
                pill.hidden = false;
                clearTimeout(pill._omtHideTimer);
                pill._omtHideTimer = setTimeout(() => { pill.hidden = true; }, 1600);
            }
        }
    }

    async _submitDirectDeviceForm(btn) {
        const addrEl = document.getElementById('setupDirectAddr');
        const fpEl = document.getElementById('setupDirectFp');
        // Only submit the values visible on the review screen.
        const rawAddr = (addrEl?.value || '').trim();
        const rawFp = (fpEl?.value || '').trim();
        // If user pasted YAML directly and hit Enter without triggering paste event:
        if (/(?:^|\n)\s*(?:omt_direct:|addresses:|identity_sha256:)/m.test(rawAddr)) {
            const pasted = this._parseDirectConfigPaste(rawAddr);
            this._applyDirectConfigPaste(pasted);
            if (pasted.addrs.length > 1) return;
        }
        const effectiveRawAddr = (addrEl?.value || '').trim();
        let { addr, defaultedPort, bareHost } = this._normalizeDirectAddress(effectiveRawAddr);
        const parsedFp = this._parseDirectSmartInput((fpEl?.value || '').trim()).fp || (fpEl?.value || '').trim();
        if (addrEl && addr && addr !== effectiveRawAddr) addrEl.value = addr;
        if (fpEl && parsedFp && parsedFp !== rawFp) fpEl.value = parsedFp;
        const fp = parsedFp;
        const derpNodeKey = (document.getElementById('setupDirectDerpNodeKey')?.value || '').trim();
        const derpUrlRaw = (document.getElementById('setupDirectDerpUrl')?.value || '').trim();
        const derpUrls = derpUrlRaw.split(/[,\n]+/).map(s => s.trim()).filter(Boolean);
        const derpUrl = derpUrls[0] || '';
        const ipDerp = !!document.getElementById('setupDirectIpDerp')?.checked;
        const derpCertSha256 = (document.getElementById('setupDirectDerpCertSha256')?.value || '').trim();
        const derpSni = (document.getElementById('setupDirectDerpSni')?.value || '').trim();
        const wantsTailscale = !!(derpNodeKey || (derpUrlRaw && derpUrlRaw !== 'txt://stun.ohmyterm.com'));
        const showErr = (msg) => this._setDirectSetupError(msg);
        showErr('');
        if (fp && !/^SHA256:[A-Za-z0-9+/=_-]{16,}$/.test(fp)) {
            showErr('invalid SHA256 device fingerprint (expected SHA256:... or leave empty for TOFU)');
            fpEl?.focus();
            return;
        }
        if (wantsTailscale) {
            if (this._shellInfo && this._shellInfo.tailscale_derp !== true) {
                showErr(this.t('add_device_ts_shell_upgrade_required'));
                return;
            }
            if (!derpNodeKey) {
                const panel = document.getElementById('setupDirectTailscaleDetails');
                if (panel) panel.open = true;
                showErr(this.t('add_device_ts_node_key_required'));
                document.getElementById('setupDirectDerpNodeKey')?.focus();
                return;
            }
            if (!derpUrl) {
                const panel = document.getElementById('setupDirectTailscaleDetails');
                if (panel) panel.open = true;
                showErr(this.t('add_device_ts_derp_url_required'));
                document.getElementById('setupDirectDerpUrl')?.focus();
                return;
            }
        }
        if (!addr && !wantsTailscale) {
            showErr(this.t('add_device_direct_addr_required'));
            addrEl?.focus();
            return;
        }
        const origLabel = btn ? btn.textContent : '';
        if (btn) {
            btn.disabled = true;
            btn.textContent = defaultedPort && bareHost && this._hostInvoke
                ? this.t('add_device_direct_probing')
                : this.t('add_device_direct_submitting');
        }
        try {
            if (addr && defaultedPort && bareHost && this._hostInvoke) {
                try {
                    const discovered = await this._hostInvoke('local_direct_device_probe', { host: bareHost });
                    if (discovered) {
                        addr = discovered;
                        if (addrEl) addrEl.value = addr;
                        const port = addr.split(':').pop();
                        if (port && port !== '4222') {
                            this._showDirectSmartHint(this.t('add_device_direct_probed_port_hint', { port }));
                        }
                    } else {
                        this._showDirectSmartHint(this.t('add_device_direct_default_port_hint'));
                    }
                } catch (_) {
                    this._showDirectSmartHint(this.t('add_device_direct_default_port_hint'));
                }
            } else if (addr && defaultedPort) {
                this._showDirectSmartHint(this.t('add_device_direct_default_port_hint'));
            }
            if (btn) btn.textContent = this.t('add_device_direct_submitting');
            // Fingerprint is optional: if provided it is verified directly on connect;
            // if left empty, standard TOFU confirmation prompts on first connect.
            // Device name is owned by omtc and synced automatically once connected;
            // use pasted YAML name or host only as initial fallback before first sync.
            const effectiveAddr = addr || '0.0.0.0:0';
            let defaultName = addr || derpUrl;
            try {
                defaultName = addr
                    ? (new URL('ws://' + addr).hostname || addr)
                    : (new URL(derpUrl).hostname || derpUrl);
            } catch (_) {}
            const name = String(this._directParsedName || '').trim() || defaultName;
            const endpoint = { address: effectiveAddr, fingerprint: fp };
            if (wantsTailscale) {
                const primaryServer = this._buildPrimaryDerpServerSpec(
                    derpUrl,
                    ipDerp,
                    derpCertSha256,
                    derpSni,
                );
                // Membership and order come strictly from the URL input box;
                // look up preserved metadata (ip_derp, cert_sha256, stun_port,
                // etc.) by URL so backup nodes keep their pins while deleted
                // URLs are never resurrected.
                const metaByUrl = this._directDerpMetaByUrl instanceof Map
                    ? this._directDerpMetaByUrl
                    : new Map(
                        (Array.isArray(this._directParsedDerpServers) ? this._directParsedDerpServers : [])
                            .filter(s => s && s.url)
                            .map(s => [String(s.url).trim(), s]),
                    );
                const seenUrls = new Set([derpUrl]);
                const extraServers = [];
                for (const u of derpUrls.slice(1)) {
                    if (!u || seenUrls.has(u)) continue;
                    seenUrls.add(u);
                    const saved = metaByUrl.get(u);
                    extraServers.push(saved ? { ...saved, url: u } : { url: u, ip_derp: false });
                }
                endpoint.tailscale = {
                    node_key: derpNodeKey,
                    derp_servers: [primaryServer, ...extraServers],
                    ...(this._directParsedTailscaleIp ? { tailscale_ip: this._directParsedTailscaleIp } : {}),
                };
            }

            let createdLocal = null;
            if ((this._shellInfo?.local_direct_devices || this._shellInfo?.desktop_shell) && this._hostInvoke) {
                createdLocal = await this._hostInvoke('local_direct_device_add', { name, endpoint });
                await this._syncOwnShellProfile?.();
                await this._loadWorkspaceProfiles?.();
            } else {
                throw new Error(this.t('direct_device_action_unavailable'));
            }
            await this.fetchDevices?.(false);
            await this.fetchAllDevices?.();
            const addedDev = (this.devices || []).find((d) =>
                (createdLocal?.id && d.profile_id === createdLocal.id)
                || (d.direct_endpoint?.address === effectiveAddr && d.name === name)
                || (wantsTailscale && d.direct_endpoint?.tailscale?.node_key === derpNodeKey)
            );
            const addedId = String(addedDev?.id || '').trim();
            const addedName = String(addedDev?.name || name || '').trim();
            if (addedId && this._catalogNeedsAuthorization?.has(addedId)) {
                // A workspace refresh may have reported the rejection during setup.
                this.closeAddClient();
            } else if (addedId) {
                this._showSetupSuccessModal({
                    deviceId: addedId,
                    deviceName: addedName,
                    headingText: addedName
                        ? this.t('add_device_direct_ready_named', { name: addedName })
                        : this.t('add_device_ready_unnamed'),
                    showBootstrapGuide: !fp,
                });
            } else {
                this.closeAddClient();
                this.showToast?.(this.t('add_device_direct_added'));
            }
            void this.fetchSessions?.();
        } catch (error) {
            const formatted = this._formatDirectSetupError(error);
            if (formatted) showErr(formatted);
        } finally {
            if (btn) {
                btn.disabled = false;
                btn.textContent = origLabel;
            }
        }
    }

    async _openRegisteredDeviceSetup(profile = null) {
        const generation = this._resetSetupWizardUi();
        this._setupProfile = profile;
        document.getElementById('setupCmdBox').style.display = 'none';
        document.getElementById('setupLoading').style.display = '';
        document.getElementById('setupError').style.display = 'none';
        document.getElementById('setupKeyWarning').style.display = 'none';
        const pubkeyEl = document.getElementById('setupPubkey');
        pubkeyEl.textContent = '';
        const pubDetails = document.getElementById('setupPubkeyDetails');
        if (pubDetails) pubDetails.style.display = 'none';
        else if (pubkeyEl.parentElement) pubkeyEl.parentElement.style.display = 'none';
        this._fillSetupMirrorSelect?.();
        // The modal is a top-level overlay — the shared dropdown mounter
        // (settings/agent contexts) never sees it, so the omt-dd mirror
        // picker would stay a raw UA select. Mount it here (SAR B3 MF-2).
        window.__omtDropdowns?.mountOmtDropdownsIn(
            document.getElementById('addClientModal'));
        this._setupOs = this._defaultInstallOs();
        this._setupMethod = 'copy';
        this._sshBeginSession();
        this._sshResetWizardDom();
        this._renderSetupWizard();
        this._sshBindInvalidation();
        document.getElementById('addClientModal').style.display = 'flex';

        // Get public key if available (Tauri native or browser crypto), but don't require it
        let publicKey = '';
        if (this._nativeIdentityBridge || this._isTauri) {
            try {
                // B2-a §2 (r1 F8): adding a device displays the GLOBAL
                // default identity — the explicit sentinel keeps this flow
                // working once device bindings exist.
                publicKey = await this._getIdentityPublicKeySSH({
                    global: true,
                    ...(profile ? { profileId: profile.id } : {}),
                }, { key: 'unlock_identity_action_add_device' }) || '';
            } catch (e) {
                // #227: say why there is no pubkey instead of silently falling
                // into the browser-mode "create identity" branch below. Old
                // omtn + wrong passphrase yields an unclassified error string —
                // surface it visibly too instead of stranding the wizard in
                // its loading state.
                const message = this._isIdentityUnlockError(e)
                    ? e.message
                    : this.t('add_device_key_failed', { message: String(e && e.message ? e.message : e) });
                this.showMessage(this.t('unlock_identity_title'), message, 'error');
            }
        } else if (this.cryptoReady && this._identity) {
            publicKey = this._identityPublicKeyWithClientName();
        }
        if (!this._isActiveSetupWizardGeneration(generation)) return;

        pubkeyEl.textContent = publicKey;
        pubkeyEl.parentElement.style.display = publicKey ? '' : 'none';

        // Show warning + inline unlock/create when no key in browser mode
        const warningEl = document.getElementById('setupKeyWarning');
        if (!this._nativeIdentityBridge && !this._isTauri && !publicKey) {
            const stored = localStorage.getItem('omt_identity');
            const hasIdentity = stored && !JSON.parse(stored)._pending;
            const isEncrypted = this._isIdentityEncrypted();
            const actionEl = document.getElementById('setupKeyAction');
            if (hasIdentity && isEncrypted) {
                actionEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(this._pwFieldHtml('setupUnlockPw', this.t('add_device_unlock_password_prompt')) +
                    '<div style="margin-top:6px"><button class="modal-btn primary" style="padding:4px 12px;font-size:11px" data-act="setup-unlock-key">' + this.tHtml('add_device_unlock') + '</button>' +
                    ' <span style="font-size:10px;color:var(--omt-subtle);cursor:pointer;text-decoration:underline" data-act="setup-delete-and-create">' + this.tHtml('add_device_create_new_key') + '</span></div>' +
                    '<div id="setupKeyMsg" style="font-size:11px;margin-top:4px;display:none"></div>');
            } else {
                const defName = (this._username || 'user') + '@browser';
                actionEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="display:flex;gap:6px;align-items:center;margin-bottom:6px">' +
                    '<input id="setupKeyName" type="text" placeholder="' + this.escAttr(defName) + '" style="flex:1;font-size:11px;background:var(--omt-bg);border:1px solid var(--omt-border);border-radius:2px;padding:5px 8px;color:var(--omt-text);font-family:\'Fira Code\',monospace">' +
                    '<button class="modal-btn primary" style="padding:4px 12px;font-size:11px;white-space:nowrap" data-act="setup-quick-create">' + this.tHtml('add_device_create_key') + '</button></div>' +
                    '<div style="font-size:10px;color:var(--omt-subtle)">' + this.tHtml('add_device_password_protection_hint') + '</div>' +
                    '<div id="setupKeyMsg" style="font-size:11px;margin-top:4px;display:none"></div>');
            }
            warningEl.style.display = '';
        } else {
            warningEl.style.display = 'none';
        }
        this._setupGenerateToken(publicKey);
    }

    async _setupUnlockKey(triggerBtn) {
        const pw = document.getElementById('setupUnlockPw').value;
        const msg = document.getElementById('setupKeyMsg');
        if (!pw) { msg.style.color = 'var(--omt-danger)'; msg.textContent = this.t('add_device_key_password_required'); msg.style.display = 'block'; return; }
        return this._runExclusiveUiAction('addClient:unlockKey', { button: triggerBtn }, async () => {
            msg.style.color = 'var(--omt-muted)'; msg.textContent = this.t('settings_identity_unlocking'); msg.style.display = 'block';
            try {
                await this._unlockIdentity(pw);
                this._setupKeyDone();
            } catch (e) {
                msg.style.color = 'var(--omt-danger)'; msg.textContent = this.t(this._unlockFailureKey(e) || 'settings_identity_wrong_password'); msg.style.display = 'block';
            }
        });
    }

    async _setupQuickCreate(triggerBtn) {
        const revision = this._browserIdentityVersion();
        const stale = () => this._browserIdentityVersion() !== revision;
        const msg = document.getElementById('setupKeyMsg');
        const nameInput = document.getElementById('setupKeyName');
        const keyName = (nameInput ? nameInput.value.trim() : '') || (this._username || 'user') + '@browser';
        // A1 (2026-09-18 audit): the unprotected path is one tap away and
        // the key it mints equals the authorized_keys entry — explicit
        // informed consent before minting it unencrypted.
        if (!(await this._confirmUnprotectedIdentity()) || stale()) return;
        return this._runExclusiveUiAction('addClient:quickCreate', { button: triggerBtn }, async () => {
            msg.style.color = 'var(--omt-muted)'; msg.textContent = this.t('add_device_key_generating'); msg.style.display = 'block';
            try {
                await this._createIdentity(keyName, stale);
                this._setupKeyDone();
            } catch (e) {
                msg.style.color = 'var(--omt-danger)'; msg.textContent = this.t('add_device_key_failed', { message: e.message }); msg.style.display = 'block';
            }
        });
    }

    // Shared informed-consent gate for creating an UNENCRYPTED identity
    // (A1): a modal spelling out what the key is worth, an explicit risk
    // acknowledgement checkbox, and a Continue button that stays disabled
    // until the box is ticked. Cancel resolves false and nothing is minted.
    _confirmUnprotectedIdentity() {
        return new Promise((resolve) => {
            const overlay = document.createElement('div');
            overlay.className = 'modal-overlay';
            overlay.style.display = 'flex';
            overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div class="modal-content" role="dialog" aria-modal="true">'
                + '<h3>' + this.escHtml(this.t('identity_unprotected_title')) + '</h3>'
                + '<p class="identity-unprotected-warning" style="color: var(--omt-danger); white-space: pre-wrap;">'
                + this.escHtml(this.t('identity_unprotected_body')) + '</p>'
                + '<label style="display:flex; gap:8px; align-items:flex-start; margin:12px 0;">'
                + '<input type="checkbox" data-identity-unprotected-ack style="margin-top:3px;">'
                + '<span>' + this.escHtml(this.t('identity_unprotected_ack')) + '</span></label>'
                + '<div class="modal-actions" style="display:flex; gap:8px; justify-content:flex-end;">'
                + '<button type="button" class="modal-btn" data-identity-unprotected-cancel>' + this.escHtml(this.t('cancel')) + '</button>'
                + '<button type="button" class="modal-btn primary" data-identity-unprotected-continue disabled>' + this.escHtml(this.t('identity_unprotected_continue')) + '</button>'
                + '</div></div>');
            document.body.appendChild(overlay);
            const ack = overlay.querySelector('[data-identity-unprotected-ack]');
            const cont = overlay.querySelector('[data-identity-unprotected-continue]');
            const close = (v) => { overlay.remove(); resolve(v); };
            overlay.querySelector('[data-identity-unprotected-cancel]').addEventListener('click', () => close(false));
            overlay.addEventListener('click', (e) => { if (e.target === overlay) close(false); });
            ack.addEventListener('change', () => { cont.disabled = !ack.checked; });
            cont.addEventListener('click', () => close(true));
        });
    }

    _setupKeyDone() {
        const publicKey = this._identityPublicKeyWithClientName();
        document.getElementById('setupKeyWarning').style.display = 'none';
        const pubkeyEl = document.getElementById('setupPubkey');
        pubkeyEl.textContent = publicKey;
        const pubDetails = document.getElementById('setupPubkeyDetails');
        if (pubDetails) pubDetails.style.display = '';
        else if (pubkeyEl.parentElement) pubkeyEl.parentElement.style.display = '';
        this._setupGenerateToken(publicKey);
    }

    async _setupDeleteAndCreate() {
        if (!await this.showConfirm(this.t('add_device_reset_identity_title'), this.t('add_device_reset_identity_confirm'))) return;
        localStorage.removeItem('omt_identity');
        this._identity = null;
        this._cryptoReady = false;
        this._identityKey = null;
        this._credentialKey = null;
        sessionStorage.removeItem('omt_crypto_ready');
        // Re-render the warning with create form
        this.openAddClient({ target: 'account' });
    }

    // +Device mirror picker (2026-09-24): populate #setupMirror. Options:
    // builtins, customs, then custom:stored when the stored omtc
    // declaration matches NO mirror (a hand-entered source must stay
    // reachable, never silently dropped). Default selection order
    // (sources simplification 2026-09-26): the Sources & Updates page's
    // mirror → custom:stored → GitHub — the picker follows the global
    // default, and switching it inside the popup re-renders the command
    // for THIS run only (devices sit in different networks, so a one-off
    // override stays useful).
    _fillSetupMirrorSelect() {
        const select = document.getElementById('setupMirror');
        if (!select) return;
        const mirrors = (typeof this._allMirrors === 'function') ? this._allMirrors() : [];
        const source = this._readOmtcSource ? this._readOmtcSource() : '';
        const stored = mirrors.find((m) => m.omtc === source);
        const options = mirrors.map((m) => ({
            value: m.id,
            label: (typeof this._mirrorDisplayName === 'function')
                ? this._mirrorDisplayName(m) : (m.label || m.id),
        }));
        if (source && !stored) {
            options.push({ value: 'custom:stored', label: this.t('add_device_mirror_custom_stored', { url: source }) });
        }
        select.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('');
        for (const opt of options) {
            const el = document.createElement('option');
            el.value = opt.value;
            el.textContent = opt.label;
            select.appendChild(el);
        }
        let chosen = '';
        {
            // Only an EXPLICIT default-mirror key counts here: the reader's
            // fallback (github) must not bury a hand-entered source — the
            // custom:stored entry exists precisely to keep it reachable.
            let explicit = '';
            try { explicit = localStorage.getItem('omt_default_mirror') || ''; } catch (_) {}
            if (explicit && options.some((o) => o.value === explicit)) chosen = explicit;
        }
        if (!chosen && options.some((o) => o.value === 'custom:stored')) chosen = 'custom:stored';
        if (!chosen) {
            const def = (typeof this._readDefaultMirrorId === 'function')
                ? this._readDefaultMirrorId() : 'builtin:github';
            if (options.some((o) => o.value === def)) chosen = def;
        }
        if (!chosen) chosen = 'builtin:github';
        select.value = chosen;
        select.onchange = () => {
            // Re-render the command with the SAME token and poll — the user
            // just picked a different network path, not a new device.
            if (this._setupToken && this._setupAuthorizedPubkey) {
                this._renderSetupCommandBlock();
            }
        };
    }

    // The selected mirror's omtc base for THIS run's command; '' when the
    // picker is absent so the stored declaration and the GitHub fallback
    // stay in charge (older assembled pages).
    _selectedAddClientMirrorBase() {
        const select = document.getElementById('setupMirror');
        let base = '';
        if (select && select.value) {
            if (select.value === 'custom:stored') {
                base = this._readOmtcSource ? this._readOmtcSource() : '';
            } else {
                const mirror = (typeof this._resolveMirror === 'function')
                    ? this._resolveMirror(select.value) : null;
                base = mirror ? mirror.omtc : '';
            }
        }
        const customUrl = (document.getElementById('setupMirrorCustomUrl')?.value || '').trim();
        const version = (document.getElementById('setupMirrorVersion')?.value || '').trim();
        if (!base && (customUrl || version)) {
            base = (this._readOmtcSource ? this._readOmtcSource() : '')
                || 'https://github.com/oh-my-term/release-omtc/releases/latest/download';
        }
        return this._resolveInstallMirrorUrl(base, customUrl, version);
    }

    _setupApi(method, path, body) {
        return this._setupProfile
            ? this._workspaceServerRequest(this._setupProfile, method, path, body)
            : this.api(method, path, body);
    }

    async _setupGenerateToken(publicKey) {
        const generation = this._startSetupWizardGeneration();
        document.getElementById('setupCmdBox').style.display = 'none';
        document.getElementById('setupLoading').style.display = '';
        document.getElementById('setupError').style.display = 'none';
        const authorizedPubkey = String(publicKey || '').trim();
        if (!authorizedPubkey) {
            document.getElementById('setupLoading').style.display = 'none';
            return;
        }
        try {
            const data = await this._setupApi('POST', '/api/v1/devices/setup-token', {});
            if (!this._isActiveSetupWizardGeneration(generation)) return;
            const token = data.setup_token;
            this._setupSetupId = data.setup_id || '';
            this._setupExpiresAt = data.expires_at || '';
            // Prefix-aware server root: e.g. https://example.com/omt-prod (browser
            // mode via _deducedPrefix) or whatever _serverUrl says (Tauri mode).
            // This is the URL the installer needs to register the device back to.
            const origin = this._setupProfile?.web_base_url?.replace(/\/+$/, '') || this._serverUrl
                || (window.location.origin + (this._deducedPrefix ? this._deducedPrefix() : ''));
            // Kept for the mirror picker's onchange re-render (same token,
            // new network path).
            this._setupToken = token;
            this._sshSetupTokenSpent = false;
            this._setupOrigin = origin;
            this._setupAuthorizedPubkey = authorizedPubkey;
            this._renderSetupCommandBlock();
            document.getElementById('setupLoading').style.display = 'none';
            document.getElementById('setupCmdBox').style.display = '';
            this._renderSetupStatus({ state: 'issued', expires_at: this._setupExpiresAt });
            this._pollSetupStatus(this._setupSetupId, generation);
        } catch (e) {
            if (!this._isActiveSetupWizardGeneration(generation)) return;
            document.getElementById('setupLoading').style.display = 'none';
            document.getElementById('setupError').textContent = this.t('add_device_setup_failed', { message: e.message });
            document.getElementById('setupError').style.display = 'block';
        }
    }

    // Render the install commands from the CURRENT token + mirror picker.
    // Split out of _setupGenerateToken (sources simplification 2026-09-26)
    // so switching the picker mid-dialog re-renders the command with the
    // SAME token and poll — the user picked a different network path, not
    // a new device.
    _renderSetupCommandBlock() {
        const token = this._setupToken;
        const origin = this._setupOrigin;
        const authorizedPubkey = this._setupAuthorizedPubkey;
        if (!token || !origin || !authorizedPubkey) return;
        // Install mirror (2026-09-24): the +Device picker owns THIS
        // command — devices sit in different networks (abroad → GitHub,
        // mainland → Gitee, office → self-hosted), so the popup can pick
        // per run. The picker defaults to the Sources & Updates mirror and
        // overrides the stored omtc declaration; its custom:stored entry
        // preserves a hand-entered source instead of silently dropping it.
        // The source is still pinned on the device at install time and
        // never pushed; the official omtc channel repo is the default
        // (flat layout), a custom source keeps the dist/ tree shape.
        this._syncMirrorAdvancedPreview('account');
        const installShHost = (this._selectedAddClientMirrorBase && this._selectedAddClientMirrorBase())
            || (this._readOmtcSource ? this._readOmtcSource() : '')
            || 'https://github.com/oh-my-term/release-omtc/releases/latest/download';
        const omtcPubkey = this._hasCustomMirrorOverride('account')
            ? ''
            : ((this._readMirrorPubkey ? this._readMirrorPubkey() : '')
                || (this._readOmtcPubkey ? this._readOmtcPubkey() : ''));
        const insecureHost = this._needsInsecureReleaseHostEnv(installShHost);
        // Cache-bust the wrapper fetch so any intermediate proxy that
        // saw an earlier `Cache-Control: immutable` response (the
        // pre-3.39.10 nginx config) is forced into a cache miss. The
        // server now serves install-v3.sh as `no-store`; the query
        // string is belt-and-suspenders for already-poisoned caches in
        // the user's network path. nginx ignores unknown query strings
        // on static files. Internal fetches inside install-v3.sh do
        // their own cache-bust, but the OUTER fetch is what the user
        // copy-pastes — it has to bust here.
        const installShUrl = installShHost + '/install-v3.sh?nocache=' + Date.now();
        const cmd = `curl -fsSL ${this._shellQuote(installShUrl)} | `
            + `OMT_SETUP_TOKEN=${this._shellQuote(token)} `
            + `OMT_SERVER_URL=${this._shellQuote(origin)} `
            + `OMT_RELEASE_HOST=${this._shellQuote(installShHost)} `
            + (insecureHost ? 'OMT_ALLOW_INSECURE_RELEASE_HOST=1 ' : '')
            + (omtcPubkey ? `OMT_RELEASE_PUBKEY_B64=${this._shellQuote(omtcPubkey)} ` : '')
            + `OMT_AUTHORIZED_PUBKEY=${this._shellQuote(authorizedPubkey)} bash`;
        this._setInstallCmdBox('setupLinuxCmd', cmd);
        this._setInstallCmdBox(
            'setupWindowsCmd',
            this._buildWindowsSetupCommand(token, origin, installShHost, authorizedPubkey, omtcPubkey, insecureHost),
        );
    }

    // Mint a fresh one-time setup token in place (retry path). Unlike
    // _setupGenerateToken this does not go through the identity/public-key
    // flow — the retry re-runs against the SAME SSH session and only needs
    // a token the server has not consumed yet. Starting a new wizard
    // generation is required to restart the status poll.
    async _setupMintToken() {
        const data = await this._setupApi('POST', '/api/v1/devices/setup-token', {});
        const token = data && data.setup_token;
        if (!token) throw new Error('setup_token missing in the response');
        const generation = this._startSetupWizardGeneration();
        this._setupToken = token;
        this._sshSetupTokenSpent = false;
        this._setupSetupId = data.setup_id || '';
        this._setupExpiresAt = data.expires_at || '';
        if (this._setupAuthorizedPubkey) this._renderSetupCommandBlock();
        this._renderSetupStatus({ state: 'issued', expires_at: this._setupExpiresAt });
        this._pollSetupStatus(this._setupSetupId, generation);
        return token;
    }

    _startSetupWizardGeneration() {
        this._stopSetupPolling();
        this._setupGeneration = (this._setupGeneration || 0) + 1;
        this._setupSetupId = '';
        this._setupExpiresAt = '';
        this._setupOnlineDeviceId = '';
        this._setupOnlineDeviceName = '';
        this._clearSetupSuccess();
        const errorEl = document.getElementById('setupError');
        if (errorEl) errorEl.style.display = 'none';
        return this._setupGeneration;
    }

    _isActiveSetupWizardGeneration(generation) {
        return this._setupGeneration === generation;
    }

    _stopSetupPolling() {
        if (!this._setupPollTimer) return;
        clearTimeout(this._setupPollTimer);
        this._setupPollTimer = null;
    }

    _resetSetupWizardUi() {
        const generation = this._startSetupWizardGeneration();
        const statusEl = document.getElementById('setupStatusArea');
        if (statusEl) {
            statusEl.textContent = '';
            statusEl.style.display = 'none';
        }
        const regenerateBtn = document.getElementById('setupRegenerateBtn');
        if (regenerateBtn) regenerateBtn.style.display = 'none';
        return generation;
    }

    _clearSetupSuccess() {
        this._setupSuccessEscUnreg?.();
        this._setupSuccessEscUnreg = null;
        this._setupSuccessFocusUntrap?.();
        this._setupSuccessFocusUntrap = null;
        const modal = document.getElementById('setupSuccessModal');
        if (modal) modal.style.display = 'none';
        const successEl = document.getElementById('setupSuccessArea');
        if (successEl) successEl.style.display = 'none';
        const headingEl = document.getElementById('setupSuccessHeading');
        if (headingEl) headingEl.textContent = '';
        const createBtn = document.getElementById('setupCreateSessionBtn');
        if (createBtn) createBtn.style.display = 'none';
        const guide = document.getElementById('setupBootstrapGuide');
        if (guide) {
            guide.open = false;
            guide.hidden = false;
        }
    }

    _showSetupSuccessModal({ deviceId = '', deviceName = '', headingText = '', showBootstrapGuide = true } = {}) {
        this._setupOnlineDeviceId = String(deviceId || '').trim();
        this._setupOnlineDeviceName = String(deviceName || '').trim();
        this.closeAddClient({ keepSuccess: true });
        const modal = document.getElementById('setupSuccessModal');
        const successEl = document.getElementById('setupSuccessArea');
        const headingEl = document.getElementById('setupSuccessHeading');
        const createBtn = document.getElementById('setupCreateSessionBtn');
        const guide = document.getElementById('setupBootstrapGuide');
        if (headingEl) {
            headingEl.textContent = headingText
                || (this._setupOnlineDeviceName
                    ? this.t('add_device_ready_named', { name: this._setupOnlineDeviceName })
                    : this.t('add_device_ready_unnamed'));
        }
        if (guide) {
            guide.open = false;
            guide.hidden = !showBootstrapGuide;
        }
        if (successEl) successEl.style.display = 'block';
        if (createBtn) createBtn.style.display = this._setupOnlineDeviceId ? '' : 'none';
        if (modal) {
            modal.style.display = 'flex';
            this._setupSuccessEscUnreg?.();
            this._setupSuccessEscUnreg = (typeof this._registerPopupEscape === 'function')
                ? this._registerPopupEscape(modal, () => this.closeSetupSuccess())
                : null;
            this._setupSuccessFocusUntrap?.();
            this._setupSuccessFocusUntrap = (typeof this._trapModalFocus === 'function')
                ? this._trapModalFocus(modal)
                : null;
            if (createBtn && createBtn.style.display !== 'none') {
                try { createBtn.focus(); } catch (_) {}
            }
        }
    }

    closeSetupSuccess() {
        this._setupOnlineDeviceId = '';
        this._setupOnlineDeviceName = '';
        this._clearSetupSuccess();
    }

    _setupDisplayName(status) {
        const deviceName = String(status?.device_name || '').trim();
        if (deviceName) return deviceName;
        const deviceId = String(status?.device_id || '').trim();
        if (deviceId) return deviceId;
        return '';
    }

    _renderSetupStatus(status) {
        const state = String(status?.state || 'issued');
        const statusEl = document.getElementById('setupStatusArea');
        const regenerateBtn = document.getElementById('setupRegenerateBtn');
        if (!statusEl || !regenerateBtn) return true;

        let message = this.t('add_device_setup_waiting');
        let terminal = false;
        const errorEl = document.getElementById('setupError');
        if (errorEl) errorEl.style.display = 'none';
        this._clearSetupSuccess();
        regenerateBtn.style.display = 'none';

        if (state === 'consumed') {
            message = this.t('add_device_setup_consumed');
        } else if (state === 'registered') {
            message = this.t('add_device_setup_registered');
        } else if (state === 'online') {
            message = this.t('add_device_setup_online');
            terminal = true;
            const onlineDeviceId = String(status?.device_id || '').trim();
            const onlineDeviceName = this._setupDisplayName(status);
            statusEl.textContent = message;
            statusEl.style.display = 'block';
            this._showSetupSuccessModal({
                deviceId: onlineDeviceId,
                deviceName: onlineDeviceName,
                headingText: onlineDeviceName
                    ? this.t('add_device_ready_named', { name: onlineDeviceName })
                    : this.t('add_device_ready_unnamed'),
                showBootstrapGuide: true,
            });
            void this.fetchDevices?.(false);
            void this.fetchAllDevices?.();
            return true;
        } else if (state === 'expired') {
            message = this.t('add_device_setup_expired');
            terminal = true;
            regenerateBtn.style.display = '';
        }

        statusEl.textContent = message;
        statusEl.style.display = 'block';
        return terminal;
    }

    async _pollSetupStatus(setupId, generation) {
        if (!setupId || !this._isActiveSetupWizardGeneration(generation)) return;
        try {
            const status = await this._setupApi('GET', '/api/v1/devices/setup-token/' + encodeURIComponent(setupId) + '/status');
            if (!this._isActiveSetupWizardGeneration(generation) || this._setupSetupId !== setupId) return;
            if (this._renderSetupStatus(status)) {
                this._stopSetupPolling();
                return;
            }
            this._stopSetupPolling();
            this._setupPollTimer = setTimeout(() => {
                this._pollSetupStatus(setupId, generation);
            }, 1000);
        } catch (e) {
            if (!this._isActiveSetupWizardGeneration(generation) || this._setupSetupId !== setupId) return;
            this._stopSetupPolling();
            if (typeof document === 'undefined') return;
            const errorEl = document.getElementById('setupError');
            if (errorEl) {
                errorEl.textContent = this.t('add_device_setup_failed', { message: e.message });
                errorEl.style.display = 'block';
            }
            this._setupPollTimer = setTimeout(() => {
                this._pollSetupStatus(setupId, generation);
            }, 1000);
        }
    }

    _setupRegenerate() {
        const publicKey = String(document.getElementById('setupPubkey')?.textContent || '').trim();
        this._resetSetupWizardUi();
        this._setupGenerateToken(publicKey);
    }

    async _setupCreateSession() {
        const deviceId = String(this._setupOnlineDeviceId || '').trim();
        if (!deviceId) return;
        this.closeSetupSuccess();
        this.closeAddClient();
        await this.openNewSessionDialog(deviceId);
    }

    _shellQuote(value) {
        return "'" + String(value).replace(/'/g, "'\\''") + "'";
    }

    _buildWindowsSetupCommand(token, origin, releaseHost, authorizedPubkey = '', releasePubkeyB64 = '', insecureReleaseHost = false) {
        const psQuote = (s) => "'" + String(s).replace(/'/g, "''") + "'";
        // Same cache-bust rationale as the Linux command — see comment in
        // _buildSetupCommand. Forces a fresh fetch even if a downstream proxy
        // poisoned its cache before nginx switched to no-store.
        const installPs1Url = String(releaseHost).replace(/\/+$/, '')
            + '/install-v3.ps1?nocache=' + Date.now();
        return [
            "$env:OMT_SETUP_TOKEN=" + psQuote(token),
            "$env:OMT_SERVER_URL=" + psQuote(origin),
            "$env:OMT_RELEASE_HOST=" + psQuote(releaseHost),
            ...(insecureReleaseHost ? ["$env:OMT_ALLOW_INSECURE_RELEASE_HOST='1'"] : []),
            ...(releasePubkeyB64 ? ["$env:OMT_RELEASE_PUBKEY_B64=" + psQuote(releasePubkeyB64)] : []),
            "$env:OMT_AUTHORIZED_PUBKEY=" + psQuote(authorizedPubkey),
            "$p=Join-Path $env:TEMP 'omt-install-v3.ps1'",
            // Bootstrap download retries 3x: this is the one step with no
            // in-script protection (install-v3.ps1 itself retries everything
            // after this), and flaky direct routes / mid-handshake TLS drops
            // are the #1 field failure at this exact spot. Plain `for` (not
            // ForEach-Object: `break` inside its script block would exit the
            // whole pipeline and skip the install) + -ErrorAction Stop so
            // HTTP errors are catchable and retried. The last failure is
            // swallowed on purpose so the Test-Path guard below prints the
            // actionable error (a rethrow would bypass it entirely).
            "for($i=1;$i -le 3;$i++){try{Invoke-WebRequest -UseBasicParsing "
                + psQuote(installPs1Url) + " -OutFile $p -ErrorAction Stop;break}"
                + "catch{if($i -lt 3){Start-Sleep 2}}}",
            "if(Test-Path $p){powershell -NoProfile -ExecutionPolicy Bypass -File $p}"
                + "else{Write-Host 'ERROR: failed to download install-v3.ps1 after 3 attempts (file missing or quarantined by security software)'}",
        ].join('; ');
    }

    // Wizard v2: installation method first (SSH | copy-paste), and the OS
    // sub-choice exists only inside copy-paste. The SSH form carries no
    // OS/arch input — the probe detects the target (see sshProbe).
    switchSetupMethod(method) {
        const next = (method === 'ssh' && this._sshInstallV2Available()) ? 'ssh' : 'copy';
        this._setupMethod = next;
        this._renderSetupWizard();
    }

    switchSetupOs(os) {
        this._setupOs = os === 'windows' ? 'windows' : 'unix';
        this._renderSetupWizard();
    }

    _renderSetupWizard() {
        const v2 = this._sshInstallV2Available();
        const method = (this._setupMethod === 'ssh' && v2) ? 'ssh' : 'copy';
        const os = this._setupOs || 'unix';
        const methodRow = document.getElementById('setupMethodRow');
        if (methodRow) methodRow.hidden = !v2;
        const methodTabs = document.getElementById('setupMethodTabs');
        if (methodTabs) methodTabs.style.display = v2 ? '' : 'none';
        document.querySelectorAll('#setupMethodTabs [data-setup-method]').forEach(btn => {
            const active = btn.dataset.setupMethod === method;
            btn.classList.toggle('active', active);
            btn.setAttribute('aria-selected', active ? 'true' : 'false');
        });
        const sshPane = document.getElementById('setupPaneSsh');
        if (sshPane) sshPane.style.display = method === 'ssh' ? 'block' : 'none';
        const hint = document.getElementById('setupSshHint');
        if (hint) hint.style.display = method === 'ssh' ? '' : 'none';
        const copyPane = document.getElementById('setupPaneCopy');
        if (copyPane) copyPane.style.display = method === 'copy' ? 'block' : 'none';
        if (method === 'copy') {
            document.querySelectorAll('#setupPaneCopy [data-setup-tab]').forEach(btn => {
                const active = btn.dataset.setupTab === os;
                btn.classList.toggle('active', active);
                btn.setAttribute('aria-selected', active ? 'true' : 'false');
            });
            const unix = document.getElementById('setupPaneUnix');
            const windows = document.getElementById('setupPaneWindows');
            if (unix) unix.style.display = os === 'unix' ? 'block' : 'none';
            if (windows) windows.style.display = os === 'windows' ? 'block' : 'none';
        }
    }

    // --- SSH install channel (gitea oh-my-term#5) -------------------------

    _sshInstallAvailable() {
        return !!(this._shellInfo && this._shellInfo.ssh_install === true
            && window.__omtShellBridge && window.__omtShellBridge.invokeCommand);
    }

    // Wizard v2 gate: the shell must report the ssh_install capability at
    // revision ≥ 2 (platform-free probe + wizard sessions + key-file
    // picking). An older omtn leaves the field absent — omta hides the SSH
    // method entirely rather than rendering a wizard the shell cannot back.
    _sshInstallV2Available() {
        return this._sshInstallAvailable()
            && Number(this._shellInfo.ssh_install_version || 0) >= 2;
    }

    // Connection-params view of the SSH form (shared by probe and run).
    // No platform field — the target is detected on connect.
    _sshConnectionFromForm() {
        const host = (document.getElementById('sshHost').value || '').trim();
        const port = parseInt(document.getElementById('sshPort').value || '22', 10);
        const username = (document.getElementById('sshUser').value || '').trim();
        const jumpHost = (document.getElementById('sshJumpHost').value || '').trim();
        const jumpPort = parseInt(document.getElementById('sshJumpPort').value || '22', 10);
        const jumpUser = (document.getElementById('sshJumpUser').value || '').trim();
        if (!host) throw new Error(this.t('ssh_form_host'));
        if (!username) throw new Error(this.t('ssh_form_user'));
        const topology = {};
        if (jumpHost) {
            topology.jump = { host: jumpHost, port: jumpPort };
        }
        return {
            spec: {
                target: { host, port },
                username,
                topology,
                jumpUsername: jumpHost ? jumpUser : undefined,
            },
            // Which connection-detail inputs the probe result depends on.
            fields: [host, port, username, jumpHost, jumpPort, jumpUser].join('|'),
        };
    }

    // Run spec = connection + the DETECTED platform (kept from the last
    // successful probe) + the macOS autostart mode when relevant.
    _sshSpecFromForm() {
        const conn = this._sshConnectionFromForm();
        const detected = this._sshProbeReport
            && this._sshProbeReport.detected_platform;
        if (!detected) {
            throw new Error(this.t('ssh_probe_required'));
        }
        return Object.assign({}, conn.spec, {
            platform: detected,
            macosAutostart: detected === 'macos/arm64'
                ? (document.getElementById('sshMacAutostart')?.value || '') : undefined,
        });
    }

    _sshInvoke(cmd, args) {
        const invoke = window.__omtShellBridge.invokeCommand(window);
        return invoke(cmd, args || {});
    }

    _sshMakeChannel() {
        if (!(window.__TAURI__ && window.__TAURI__.core
            && typeof window.__TAURI__.core.Channel === 'function')) {
            throw new Error('shell channel transport unavailable');
        }
        return new window.__TAURI__.core.Channel();
    }

    async sshProbe() {
        if (!this._sshInstallV2Available()) return;
        const resultEl = document.getElementById('sshProbeResult');
        const hintEl = document.getElementById('sshProbeHint');
        const runBtn = document.getElementById('sshRunBtn');
        const btn = document.getElementById('sshProbeBtn');
        let conn;
        try { conn = this._sshConnectionFromForm(); } catch (e) { return; }
        btn.disabled = true;
        resultEl.style.display = 'block';
        resultEl.textContent = this.t('ssh_probe_running');
        hintEl.style.display = 'none';
        runBtn.style.display = 'none';
        const channel = this._sshMakeChannel();
        channel.onmessage = () => {};
        // Stale-result guard: an edit swaps the session id, a close clears
        // it — either way a probe resolve belonging to an older operation
        // must not resurrect a ready state for the NEW inputs (codex P2).
        const opSession = this._sshSessionId;
        const opFields = conn.fields;
        try {
            const report = await this._sshInvoke('ssh_install_probe', {
                spec: conn.spec,
                sessionId: opSession,
                onEvent: channel,
            });
            if (this._sshSessionId !== opSession) {
                // Wizard closed or connection edited meanwhile — the
                // invalidation path (or the reopen reset) already owns the
                // DOM; a stale resolve must not resurrect anything here
                // (codex round-3).
                return;
            }
            void opFields;
            this._sshProbeReport = report;
            this._sshProbeFields = conn.fields;
            const bits = [];
            const os = (report.uname_os || '?') + ' ' + (report.uname_arch || '?');
            bits.push((report.platform_matches ? '✓ ' : '✗ ') + os);
            bits.push(report.resume_mode ? '↻ resume' : '＋ fresh');
            // Only the Windows push path needs SFTP; POSIX targets get the
            // package over the exec channel.
            const requiresSftp = /^windows\//.test(report.detected_platform || '');
            if (requiresSftp && !report.sftp_available) bits.push('✗ sftp');
            if ((report.tools_missing || []).length) bits.push('✗ ' + report.tools_missing.join(','));
            resultEl.textContent = bits.join('  ·  ');
            // The Install button EXISTS only once the probe passed (gitea
            // #9) — no disabled button begging to be clicked, and the hint
            // line spells out the next step either way.
            const installable = report.platform_matches
                && (!requiresSftp || report.sftp_available);
            this._sshSetHint(hintEl, installable ? 'ssh_probe_ok_next' : 'ssh_probe_failed_next');
            runBtn.style.display = installable ? 'block' : 'none';
            if (installable) this._sshRunLabel(runBtn, null);
            document.getElementById('sshResumeNote').style.display = report.resume_mode ? 'block' : 'none';
            // The macOS autostart question only exists once the target is
            // KNOWN to be macOS — it appears after detection, not from a
            // user-picked platform.
            document.getElementById('sshMacAutostartRow').style.display =
                report.detected_platform === 'macos/arm64' ? 'block' : 'none';
        } catch (e) {
            // A rejection belonging to a PREVIOUS wizard state (closed /
            // connection edited mid-probe) must not paint this one with
            // the old target's error (codex round-2).
            if (this._sshSessionId !== opSession) return;
            this._sshProbeReport = null;
            resultEl.textContent = '✗ ' + String((e && e.message) || e);
            this._sshSetHint(hintEl, 'ssh_probe_failed_next');
            runBtn.style.display = 'none';
            // Probe-derived rows from an earlier successful probe do not
            // survive a failed re-probe of a different target.
            document.getElementById('sshResumeNote').style.display = 'none';
            document.getElementById('sshMacAutostartRow').style.display = 'none';
        } finally {
            btn.disabled = false;
        }
    }

    // The one-line "what to do next" under the probe result (gitea #9).
    _sshSetHint(hintEl, key) {
        if (!hintEl) return;
        hintEl.textContent = this.t(key);
        hintEl.style.display = 'block';
    }

    // Fresh wizard session: a random id the native side scopes cached
    // credentials to (see ssh_install_probe/run/forget).
    _sshBeginSession() {
        this._sshSessionId = (window.crypto && crypto.randomUUID)
            ? crypto.randomUUID()
            : ('ssh-' + Date.now() + '-' + Math.random().toString(16).slice(2));
        this._sshProbeReport = null;
        this._sshProbeFields = '';
        this._sshTaskId = null;
    }

    // A fresh wizard open must not show the previous open's probe result,
    // hint, buttons or log (gitea #9) — including the probe-DERIVED rows
    // (macOS autostart option, resume note, fingerprint box).
    _sshResetWizardDom() {
        const resultEl = document.getElementById('sshProbeResult');
        if (resultEl) { resultEl.style.display = 'none'; resultEl.textContent = ''; }
        const hintEl = document.getElementById('sshProbeHint');
        if (hintEl) { hintEl.style.display = 'none'; hintEl.textContent = ''; }
        const runBtn = document.getElementById('sshRunBtn');
        if (runBtn) { runBtn.style.display = 'none'; delete runBtn.dataset.installing; }
        const cancelBtn = document.getElementById('sshCancelBtn');
        if (cancelBtn) cancelBtn.style.display = 'none';
        const progressArea = document.getElementById('sshProgressArea');
        if (progressArea) progressArea.style.display = 'none';
        const macRow = document.getElementById('sshMacAutostartRow');
        if (macRow) macRow.style.display = 'none';
        const resume = document.getElementById('sshResumeNote');
        if (resume) resume.style.display = 'none';
        const bootstrap = document.getElementById('sshBootstrapBox');
        if (bootstrap) bootstrap.style.display = 'none';
        const logEl = document.getElementById('sshProgressLog');
        if (logEl) logEl.textContent = '';
    }

    // One-shot binding: connection-detail edits invalidate the probe.
    // onchange (assignment, not addEventListener) keeps this idempotent.
    _sshBindInvalidation() {
        const fields = ['sshHost', 'sshPort', 'sshUser', 'sshJumpHost', 'sshJumpPort', 'sshJumpUser'];
        for (const id of fields) {
            const el = document.getElementById(id);
            if (el) el.onchange = () => this._sshInvalidateProbe();
        }
    }

    // Any connection-detail edit invalidates the probe result and its
    // wizard session: the cached credentials belong to the OLD target.
    _sshInvalidateProbe() {
        if (!this._sshSessionId) return;
        const conn = (() => { try { return this._sshConnectionFromForm(); } catch (e) { return null; } })();
        if (conn && this._sshProbeFields && conn.fields === this._sshProbeFields) return;
        // Fire-and-forget: the native side also drops the session if the
        // params no longer match (params_key check), this is belt and
        // suspenders for the credentials.
        const old = this._sshSessionId;
        this._sshInvoke('ssh_install_forget', { sessionId: old }).catch(() => {});
        this._sshSessionId = (window.crypto && crypto.randomUUID)
            ? crypto.randomUUID() : ('ssh-' + Date.now() + '-' + Math.random().toString(16).slice(2));
        this._sshProbeReport = null;
        this._sshProbeFields = '';
        const runBtn = document.getElementById('sshRunBtn');
        if (runBtn && !runBtn.dataset.installing) runBtn.style.display = 'none';
        // Both probe-derived rows belong to the OLD target's report.
        const macRow = document.getElementById('sshMacAutostartRow');
        if (macRow) macRow.style.display = 'none';
        const resumeNote = document.getElementById('sshResumeNote');
        if (resumeNote) resumeNote.style.display = 'none';
        const resultEl = document.getElementById('sshProbeResult');
        // Visible = a probe completed OR one is still running ("Probing…"):
        // either way the old connection's output is on screen and must be
        // replaced here — the stale probe's own resolve now stays silent
        // (codex round-3), so this path owns the notice entirely.
        if (resultEl && resultEl.style.display === 'block') {
            resultEl.textContent = this.t('ssh_connection_changed');
            // The hint must not keep saying "ready to install" for the
            // stale result above (codex P2).
            this._sshSetHint(document.getElementById('sshProbeHint'), 'ssh_connection_changed');
        }
    }

    async sshRun() {
        if (!this._sshInstallV2Available()) return;
        const runBtn = document.getElementById('sshRunBtn');
        const cancelBtn = document.getElementById('sshCancelBtn');
        const progressArea = document.getElementById('sshProgressArea');
        const logEl = document.getElementById('sshProgressLog');
        const bootstrapBox = document.getElementById('sshBootstrapBox');
        let spec;
        try { spec = this._sshSpecFromForm(); } catch (e) {
            const resultEl = document.getElementById('sshProbeResult');
            if (resultEl) { resultEl.style.display = 'block'; resultEl.textContent = String(e.message || e); }
            this._sshSetHint(document.getElementById('sshProbeHint'), 'ssh_probe_failed_next');
            return;
        }
        if (!this._setupToken || !this._setupAuthorizedPubkey) {
            // The wizard generated the token at open; if it went missing,
            // make the user reopen instead of half-initializing.
            document.getElementById('setupError').style.display = '';
            document.getElementById('setupError').textContent = this.t('add_device_regenerate');
            return;
        }
        // A retry after a run that already exchanged the setup token needs
        // a fresh one (single-use server side). Do it BEFORE the operation
        // snapshot below: minting starts a new wizard generation, and the
        // snapshot must describe the run that is actually starting.
        if (this._sshSetupTokenSpent) {
            try {
                await this._setupMintToken();
            } catch (e) {
                const errEl = document.getElementById('setupError');
                if (errEl) {
                    errEl.textContent = this.t('add_device_setup_failed', {
                        message: this._nativeErrorText(e),
                    });
                    errEl.style.display = 'block';
                }
                return;
            }
        }
        runBtn.style.display = 'none';
        runBtn.dataset.installing = '1';
        cancelBtn.style.display = '';
        cancelBtn.disabled = true; // armed once ssh_install_run returns a task id
        progressArea.style.display = 'block';
        bootstrapBox.style.display = 'none';
        logEl.textContent = '';
        const append = (line) => {
            logEl.textContent += line + '\n';
            logEl.scrollTop = logEl.scrollHeight;
        };
        const self = this;
        // v2 operation snapshot: the wizard session and generation this
        // install belongs to. Every await below can race a wizard close
        // (session forgotten) or a connection edit (session replaced) — a
        // drifted result must abort, never fall into the legacy
        // no-session path and install against stale parameters (codex P1).
        // Terminal events and rejections from a drifted operation are
        // dropped HERE too: they must not repaint a wizard that was closed
        // and reopened meanwhile (codex round-2).
        const opSession = this._sshSessionId;
        const opGeneration = this._setupGeneration;
        const opValid = () => this._sshSessionId === opSession
            && this._setupGeneration === opGeneration;
        const channel = this._sshMakeChannel();
        channel.onmessage = (ev) => {
            const kind = ev && ev.kind;
            const data = (ev && ev.data) || {};
            if (kind === 'channel-output') {
                append(data.line || '');
            } else if (kind === 'auto-authenticated') {
                append('· ' + self.t('ssh_auto_authed', { source: data.source || '?' }));
            } else if (kind === 'awaiting-input') {
                append('⏳ ' + (data.what || ''));
            } else if (kind === 'register-exchanged') {
                // The one-time setup token was spent at the server; a retry
                // must mint a new one before re-running.
                self._sshSetupTokenSpent = true;
            } else if (kind === 'stage') {
                append('· ' + (data.name || '') + ' ' + (data.result || ''));
            } else if (kind === 'device-fingerprint') {
                bootstrapBox.style.display = 'block';
                document.getElementById('sshBootstrapValue').textContent = data.fingerprint || '';
            } else if (kind === 'failed') {
                if (!opValid()) return;
                append('✗ ' + (data.error || ''));
                // The native side keeps the wizard session on failure, so
                // the same button retries the install without another probe.
                self._sshResetRunButtons(runBtn, cancelBtn, 'ssh_install_failed_retry', { retry: true });
            } else if (kind === 'done') {
                if (!opValid()) return;
                append('✓ done');
                self._sshResetRunButtons(runBtn, cancelBtn);
            }
        };
        this._sshTaskId = null;
        if (!opSession) {
            append('✗ ' + this.t('ssh_connection_changed'));
            this._sshResetRunButtons(runBtn, cancelBtn);
            return;
        }
        try {
            // 1. Verify the official omtc channel natively and download the
            //    platform package (bytes never leave the shell unverified —
            //    the signed metainfo sha256 gates the staging file).
            append('· fetching verified metainfo');
            const customMirrorBase = this._hasCustomMirrorOverride('account')
                ? this._selectedAddClientMirrorBase()
                : '';
            const metainfoUrl = customMirrorBase
                ? customMirrorBase.replace(/\/+$/, '') + '/metainfo.json'
                : this._downloadCatalogUrl();
            const meta = await this._sshInvoke('installer_metainfo_verify', {
                metainfoUrl,
            });
            if (!opValid()) throw new Error('wizard changed during the install — aborted');
            const prefixByPlatform = {
                'linux/amd64': 'omtc-linux-amd64-',
                'linux/arm64': 'omtc-linux-arm64-',
                'windows/amd64': 'omtc-windows-amd64-',
                'windows/arm64': 'omtc-windows-arm64-',
                'macos/arm64': 'omtc-darwin-arm64-',
            };
            const prefix = prefixByPlatform[spec.platform];
            const entry = ((meta && meta.binaries) || [])
                .filter((b) => b.key && b.key.startsWith(prefix) && b.key.endsWith('.gz'))
                .sort()
                .pop();
            if (!entry) throw new Error('no omtc package for ' + spec.platform + ' in the verified channel');
            append('· downloading ' + entry.key);
            const dlChannel = this._sshMakeChannel();
            const downloadId = await new Promise((resolve, reject) => {
                let settled = false;
                dlChannel.onmessage = (ev) => {
                    if (settled || !ev) return;
                    if (ev.state === 'done') { settled = true; resolve(ev.download_id); }
                    else if (ev.state === 'failed' || ev.state === 'cancelled') {
                        settled = true; reject(new Error('download ' + ev.state + (ev.error ? ': ' + ev.error : '')));
                    }
                };
                this._sshInvoke('installer_download_start', {
                    token: meta.token, artifactKey: entry.key, onProgress: dlChannel,
                }).catch((e) => { if (!settled) { settled = true; reject(e); } });
            });
            append('· package verified (sha256 ok)');
            if (!opValid()) throw new Error('wizard changed during the install — aborted');
            // 2. Run the install. Credentials, host-key trust and the final
            //    authorization happen in native windows — never in this page.
            const taskId = await this._sshInvoke('ssh_install_run', {
                spec,
                sessionId: opSession,
                plan: {
                    serverUrl: this._setupOrigin,
                    setupToken: this._setupToken,
                    authorizedPubkey: this._setupAuthorizedPubkey,
                    deviceName: (document.getElementById('sshDeviceName').value || '').trim()
                        || (document.getElementById('sshHost').value || '').trim(),
                    downloadId,
                    insecureServerTls: !!(document.getElementById('sshInsecureTls') || {}).checked,
                },
                onEvent: channel,
            });
            if (!opValid()) {
                // The wizard was closed/changed while the task started —
                // stop it immediately (the native forget already armed the
                // session's cancel flag; this also clears the task entry).
                // The reopened wizard owns the DOM now: repaint nothing.
                try { await this._sshInvoke('ssh_install_cancel', { taskId }); } catch (e) {}
                return;
            }
            this._sshTaskId = taskId;
            // The setup-token status area keeps polling (issued → online)
            // exactly like the copy-paste flow.
            document.getElementById('setupStatusArea').style.display = '';
            // Cancel only becomes real once the task exists; the run
            // button stays disabled until a terminal event arrives — the
            // install itself runs in the background now (codex review P2).
            cancelBtn.disabled = false;
        } catch (e) {
            // A rejection of an operation the wizard already left (closed /
            // reopened / connection edited) belongs to the OLD wizard — the
            // reopened one keeps its own state (codex round-2).
            if (!opValid()) return;
            const msg = this._nativeErrorText(e);
            append('✗ ' + msg);
            // A dead/edited native session can only be fixed by a fresh
            // probe; every other failure here (metainfo/download/network)
            // retries against the same session.
            const sessionGone = /unknown SSH session|connection details changed/i.test(msg);
            this._sshResetRunButtons(
                runBtn, cancelBtn,
                sessionGone ? 'ssh_install_failed_next' : 'ssh_install_failed_retry',
                { retry: !sessionGone },
            );
        }
    }

    _sshResetRunButtons(runBtn, cancelBtn, hintKey, opts) {
        // Terminal state. Success tears the wizard session down natively;
        // cancel/close does too. A FAILED run keeps it (credentials and
        // probe report stay valid), so the same Install button comes back
        // as Retry — the user no longer has to re-test the connection for
        // a transient install failure.
        const retry = !!(opts && opts.retry) && !!this._sshSessionId;
        delete runBtn.dataset.installing;
        cancelBtn.style.display = 'none';
        cancelBtn.disabled = true;
        this._sshTaskId = null;
        if (retry) {
            this._sshRunLabel(runBtn, 'ssh_retry_install');
            runBtn.style.display = 'block';
            this._sshSetHint(
                document.getElementById('sshProbeHint'),
                hintKey || 'ssh_install_failed_retry',
            );
            return;
        }
        this._sshRunLabel(runBtn, null);
        runBtn.style.display = 'none';
        if (hintKey) this._sshSetHint(document.getElementById('sshProbeHint'), hintKey);
        this._sshProbeReport = null;
        this._sshProbeFields = '';
        // The ready-state UI must go with the report it reflected: a null
        // report with a visible "✓ …" row / macOS option / resume note
        // lies about what the next install will do (codex P2).
        const macRow = document.getElementById('sshMacAutostartRow');
        if (macRow) macRow.style.display = 'none';
        const resume = document.getElementById('sshResumeNote');
        if (resume) resume.style.display = 'none';
    }

    // The Install button doubles as Retry after a failed run; remember the
    // assembled page's default label before swapping it.
    _sshRunLabel(runBtn, key) {
        if (!runBtn.dataset.defaultLabel) runBtn.dataset.defaultLabel = runBtn.textContent;
        runBtn.textContent = key ? this.t(key) : runBtn.dataset.defaultLabel;
    }

    async sshCancel() {
        if (!this._sshTaskId) return;
        try { await this._sshInvoke('ssh_install_cancel', { taskId: this._sshTaskId }); } catch (_) {}
    }

    closeAddClient(opts = {}) {
        const keepSuccess = !!opts?.keepSuccess;
        this._closeSetupAccountPicker();
        this._addClientEscUnreg?.();
        this._addClientEscUnreg = null;
        this._addClientFocusUntrap?.();
        this._addClientFocusUntrap = null;
        if (keepSuccess) {
            this._stopSetupPolling();
            this._setupGeneration = (this._setupGeneration || 0) + 1;
            this._setupSetupId = '';
            this._setupExpiresAt = '';
        } else {
            this._startSetupWizardGeneration();
        }
        document.getElementById('addClientModal').style.display = 'none';
        const ret = this._addClientReturnFocus;
        this._addClientReturnFocus = null;
        if (!keepSuccess && ret && ret.isConnected && typeof ret.focus === 'function') {
            try { ret.focus(); } catch (_) {}
        }
        // The wizard session (cached probe credentials) dies with the
        // dialog — forget it natively; the idle sweep and window
        // destruction are backstops, not the primary path.
        if (this._sshSessionId) {
            const sid = this._sshSessionId;
            this._sshSessionId = null;
            try { this._sshInvoke('ssh_install_forget', { sessionId: sid }).catch(() => {}); } catch (e) {}
        }
        this._sshProbeReport = null;
        this._sshProbeFields = '';
        this._sshTaskId = null;
        this._sshResetWizardDom();
    }

    _setInstallCmdBox(elemId, fullCmd) {
        const el = document.getElementById(elemId);
        if (!el) return;
        const text = String(fullCmd || '');
        el.dataset.fullCmd = text;
        el.dataset.expanded = '0';
        this._renderInstallCmdBox(el);
    }

    _toggleInstallCmdCollapse(elemId) {
        const el = document.getElementById(elemId);
        if (!el || !el.dataset.fullCmd) return;
        el.dataset.expanded = el.dataset.expanded === '1' ? '0' : '1';
        this._renderInstallCmdBox(el);
    }

    _renderInstallCmdBox(el) {
        const full = el.dataset.fullCmd || '';
        const tr = (k, fb) => (typeof this.t === 'function' ? this.t(k) : fb);
        const lines = full.split('\n');
        const needsCollapse = lines.length > 2 || full.length > 108;
        el.textContent = '';
        if (!needsCollapse) {
            el.textContent = full;
            return;
        }
        const expanded = el.dataset.expanded === '1';
        const twoLines = lines.slice(0, 2).join('\n');
        const splitAt = twoLines.length > 104 ? 104 : twoLines.length;
        const headText = full.slice(0, splitAt);
        const tailText = full.slice(splitAt);

        el.appendChild(document.createTextNode(headText));
        const tailSpan = document.createElement('span');
        tailSpan.className = 'setup-cmd-tail';
        tailSpan.textContent = tailText;
        tailSpan.hidden = !expanded;
        el.appendChild(tailSpan);

        const ellipsis = document.createElement('span');
        ellipsis.className = 'setup-cmd-ellipsis';
        ellipsis.textContent = '… ';
        ellipsis.hidden = expanded;
        el.appendChild(ellipsis);

        if (expanded) el.appendChild(document.createTextNode(' '));

        const toggle = document.createElement('button');
        toggle.type = 'button';
        toggle.className = 'setup-cmd-inline-toggle';
        toggle.dataset.act = 'toggle-install-cmd';
        toggle.dataset.argId = el.id;
        toggle.textContent = expanded
            ? tr('install_cmd_collapse', 'Collapse')
            : tr('install_cmd_expand', 'Expand');
        el.appendChild(toggle);
    }

    copyInstallCmd(elemId, btn) {
        const el = document.getElementById(elemId);
        const text = el ? (el.dataset.fullCmd ?? el.textContent) : '';
        navigator.clipboard.writeText(text).then(() => {
            const orig = btn.dataset.origLabel || btn.textContent;
            btn.dataset.origLabel = orig;
            btn.textContent = this.t('copied');
            btn.classList.add('is-copied');
            clearTimeout(btn._omtCopiedTimer);
            btn._omtCopiedTimer = setTimeout(() => {
                btn.textContent = orig;
                btn.classList.remove('is-copied');
            }, 1600);
        });
    }

    // The server bounds both fields at 256 Unicode code points when a
    // session is created (issue #16 W2-07; a group rename on the page keeps
    // to the same bound — session and device renames elsewhere are bounded
    // in UTF-8 bytes by omtc). Returns the message key of the first field
    // over the limit, or null.
    _createFieldLengthError(name, groupName) {
        if (Array.from(name).length > 256) return 'session_name_too_long';
        if (Array.from(groupName).length > 256) return 'group_name_too_long';
        return null;
    }

    async createSession(triggerBtn) {
        if (document.getElementById('newSessionModal')?.classList.contains('is-creating')) return;
        if (this._nsCwdBrowser) {
            const browser = this._nsCwdBrowser;
            if (!browser.listing) return;
            const pathEl = document.getElementById('newCwdBrowserPath');
            const typed = this._normalizeNsCwdPath(this._getNsCwdPathDisplay(pathEl));
            if (typed && typed !== browser.listing.cwd) {
                const exact = (browser.listing.entries || []).find(
                    e => e?.is_dir && (e.path === typed || e.name === typed),
                );
                if (exact) {
                    browser.input.value = exact.path;
                    this._updateAutoAcpSessionName();
                } else if (/^[a-z]:\\|^\\\\/i.test(typed)) {
                    const loaded = await this._loadNsCwdBrowser(typed);
                    if (!loaded || loaded.preserveTyped || this._nsCwdBrowser !== loaded) return;
                }
            }
            this._closeNsCwdBrowser();
            return;
        }
        const split = this._splitView;
        const slot = split?.createSlot;
        if (split && !slot) return;
        const selectedVal = document.getElementById('newDeviceId').value;
        const sessionKind = document.getElementById('newSessionKind')?.value === 'acp' ? 'acp' : 'terminal';
        const isAcp = sessionKind === 'acp';
        if (!selectedVal) {
            this.showModalError(this.t('new_session_required'));
            return;
        }
        // Parse "deviceId:clientKey" from dropdown value
        const colonIdx = selectedVal.indexOf(':');
        const deviceId = selectedVal.substring(0, colonIdx);
        const clientKey = selectedVal.substring(colonIdx + 1);
        const blocked = this._cachedSessionReason?.(deviceId);
        if (blocked) return this.showModalError(blocked);
        const preProbeGen = this._newSessionDialogGen;
        const trustActionLabel = () => {
            let devLabel = deviceId;
            try { devLabel = (Array.isArray(this.devices) && this.getDeviceName?.(deviceId)) || deviceId; } catch (_) {}
            return this.t(isAcp ? 'tofu_action_create_acp' : 'tofu_action_create_terminal', { name: devLabel });
        };
        if (this._newSessionTrustState(deviceId)) {
            this._setNewSessionCreatingUi(true, 'acp_history_connecting');
            let trusted = false;
            try {
                trusted = Boolean(await this._trustAndLoadDeviceCatalog(deviceId, {
                    actionLabel: trustActionLabel(),
                    onAuthorized: () => {
                        const modalEl = document.getElementById('newSessionModal');
                        if (modalEl && modalEl.style.display !== 'none'
                            && this._newSessionDialogGen === preProbeGen) {
                            void this.createSession(triggerBtn);
                        }
                    },
                }));
            } finally {
                if (this._newSessionDialogGen === preProbeGen) this._setNewSessionCreatingUi(false);
            }
            if (!trusted) return;
            const modalEl = document.getElementById('newSessionModal');
            if (!modalEl || modalEl.style.display === 'none'
                || this._newSessionDialogGen !== preProbeGen
                || document.getElementById('newDeviceId')?.value !== selectedVal) {
                return;
            }
            // Trust succeeded inline — continue straight into creating the
            // requested session instead of making the user click Create again.
            if (isAcp) {
                this._renderNewSessionAcpAgents({ skipProbe: true });
            }
        }
        if (isAcp && !this._deviceSupportsAcp(deviceId)) {
            if (typeof this._deviceViewerTarget === 'function' && this._deviceViewerTarget(deviceId)) {
                this._setNewSessionCreatingUi(true, 'acp_agent_loading');
                try {
                    await this._refreshAcpAgentsIfNeeded(deviceId);
                } finally {
                    if (this._newSessionDialogGen === preProbeGen) this._setNewSessionCreatingUi(false);
                }
                const modalEl = document.getElementById('newSessionModal');
                if (!modalEl || modalEl.style.display === 'none'
                    || this._newSessionDialogGen !== preProbeGen
                    || document.getElementById('newDeviceId')?.value !== selectedVal
                    || document.getElementById('newSessionKind')?.value !== 'acp') {
                    return;
                }
            }
            if (this._newSessionTrustState(deviceId)) {
                const trusted = Boolean(await this._trustAndLoadDeviceCatalog(deviceId, {
                    actionLabel: trustActionLabel(),
                    onAuthorized: () => {
                        const modalEl = document.getElementById('newSessionModal');
                        if (modalEl && modalEl.style.display !== 'none'
                            && this._newSessionDialogGen === preProbeGen) {
                            void this.createSession(triggerBtn);
                        }
                    },
                }));
                if (!trusted) return;
                this._renderNewSessionAcpAgents({ skipProbe: true });
            }
            if (!this._deviceSupportsAcp(deviceId)) {
                this.showModalError(this.t('acp_requires_device_catalog'));
                return;
            }
        }
        const acpAgentSelect = document.getElementById('newAcpAgentSelect');
        const acpAgentId = (acpAgentSelect?.value || document.getElementById('newAcpAgentId')?.value || '').trim();
        const acpSelectedOpt = acpAgentSelect?.selectedOptions?.[0] || null;
        const acpAgentName = (acpSelectedOpt?.dataset?.agentName || acpAgentId || 'Agent').trim();
        const acpInitialPrompt = (document.getElementById('newAcpInitialPrompt')?.value || '').trim();
        const rawPermMode = (document.getElementById('newAcpPermissionMode')?.value || 'ask').trim();
        const acpPermMode = ['ask', 'auto_edit', 'yolo'].includes(rawPermMode) ? rawPermMode : 'ask';
        const acpYolo = acpPermMode === 'yolo';
        const acpProviderId = (document.getElementById('newAcpProvider')?.value || '').trim();
        const acpEffDefaults = (isAcp && deviceId && acpAgentId && this.getEffectiveDeviceAcpAgentDefaults)
            ? this.getEffectiveDeviceAcpAgentDefaults(deviceId, acpAgentId)
            : { provider_id: '', model_id: '' };
        const acpDefaultModelId = (acpEffDefaults.model_id && (acpProviderId === (acpEffDefaults.provider_id || '')))
            ? acpEffDefaults.model_id
            : '';
        const acpResumeSel = this._nsAcpResume?.selected || null;
        const acpResumeId = acpResumeSel?.session_id ? String(acpResumeSel.session_id).trim() : '';
        const acpForkSession = Boolean(acpResumeId && this._nsAcpResume?.fork && this._nsAcpResume?.supportsFork !== false);
        const rawName = document.getElementById('newName').value.trim();
        const userSetName = Boolean(
            isAcp
            && rawName
            && (this._nsUserEditedName || (this._nsLastAutoAcpName && rawName !== this._nsLastAutoAcpName))
        );
        const cmd = isAcp ? '__omt_acp__' : document.getElementById('newCmd').value.trim();
        const args = isAcp
            ? JSON.stringify({
                v: 1,
                agent_id: acpAgentId,
                history_page_size: globalThis.__omtAcpView?.ACP_HISTORY_PAGE_SIZE,
                initial_prompt: acpInitialPrompt,
                permission_mode: acpPermMode,
                yolo: acpYolo,
                provider_id: acpProviderId || undefined,
                model_id: (!acpResumeId && acpDefaultModelId) ? acpDefaultModelId : undefined,
                resume_session_id: acpResumeId || undefined,
                fork_session: acpForkSession || undefined,
                user_set_name: userSetName || undefined,
            })
            : document.getElementById('newArgs').value.trim();
        const cwd = isAcp
            ? ((document.getElementById('newAcpCwd')?.value || '').trim() || this.getDeviceAcpDefaultCwd?.(deviceId) || '')
            : document.getElementById('newCwd').value.trim();
        const name = (isAcp && !rawName && acpAgentId)
            ? this._acpDirBasename(cwd)
            : rawName;
        const groupName = document.getElementById('newGroupName').value.trim();
        const tooLong = this._createFieldLengthError(name, groupName);

        if (!isAcp && !cmd) {
            this.showModalError(this.t('new_session_required'));
            return;
        }
        if (isAcp && !acpAgentId) {
            this.showModalError(this.t('acp_agent_required'));
            return;
        }
        if (isAcp && acpSelectedOpt?.dataset?.available === '0') {
            const installHint = (acpSelectedOpt.dataset.installHint || acpSelectedOpt.title || '').trim();
            const clientOs = this._selectedNewSessionClientOs();
            const useNpmMirror = this._acpAgentUsesNpm(acpAgentId, clientOs) && this._readAcpInstallNpmMirrorPref();
            const installCmd = (document.getElementById('newAcpInstallCmd')?.value || '').trim()
                || this._acpAgentInstallCommand(acpAgentId, clientOs, installHint, { useNpmMirror });
            if (!installCmd) {
                this.showModalError(installHint || this.t('acp_agent_not_installed'));
                return;
            }
            const confirmed = await this.showConfirm(
                this.t('acp_install_confirm_title', { name: acpAgentName }),
                this.t('acp_install_confirm_body', { name: acpAgentName, cmd: installCmd }),
            );
            if (!confirmed) return;
            return this._launchAcpAgentInstaller({
                deviceId,
                clientKey,
                selectedVal,
                agentId: acpAgentId,
                agentName: acpAgentName,
                createAfterInstall: true,
                installCmd,
                cwd,
                groupName,
                split,
                slot,
                triggerBtn,
            });
        }
        if (isAcp && deviceId && acpAgentId) {
            this._setDeviceLastAcpAgent(deviceId, acpAgentId);
            this.recordDeviceAcpLastSelection?.(deviceId, acpAgentId, {
                provider_id: acpProviderId,
                model_id: acpDefaultModelId || undefined,
            });
        }
        if (tooLong) {
            // The inputs carry no maxlength on purpose: that attribute counts
            // UTF-16 code units and silently cut a name of astral characters
            // in half (codex relay-p3-r2). The limit is checked here, by code
            // points like the server does, and the input stays for editing.
            this.showModalError(this.t(tooLong, { max: 256 }));
            return;
        }

        const dialogGen = this._newSessionDialogGen;
        return this._runExclusiveUiAction('newSession:create', {
            button: triggerBtn || '[data-new-session-create]',
        }, async () => {
            this._setNewSessionCreatingUi?.(true, 'session_creating_request');
            try {
                // SECURITY (#2): the HTTP create carries routing + display fields
                // only — no cmd/args/cwd. The name is the user-typed one; when it
                // is empty and the command is exactly the resolved default shell,
                // the bare shell name is the display name (#236). A customized
                // command never derives a name (that would leak the command back
                // to omts in the clear). The executable parameters ride the
                // encrypted TYPE_CREATE sent from this browser's local create
                // intent, registered below right after the session id comes back.
                const client = (this.clients || []).find(c => this._newSessionConnectionValue(c) === selectedVal);
                const defaults = this._resolveNewSessionDefaults(client || {}, deviceId);
                const defaultName = isAcp ? acpAgentName : this._defaultSessionName(cmd, defaults);
                const body = { device_id: deviceId, client_key: clientKey };
                if (isAcp) {
                    body.session_kind = 'acp';
                    body.agent_id = acpAgentId;
                    body.agent_name = acpAgentName;
                    if (cwd) body.cwd = cwd;
                }
                if (name) body.name = name;
                else if (defaultName) body.name = defaultName;
                if (groupName) body.group_name = groupName;
                // Send terminal dimensions so the PTY starts at the correct size.
                // Critical for Windows where conhost.exe --headless uses a fixed
                // buffer size set at creation time (no runtime resize).
                if (this.term) {
                    body.cols = this.term.cols;
                    body.rows = this.term.rows;
                } else {
                    // No xterm.js instance yet — estimate from #terminalArea which
                    // is always visible (flex:1), unlike #terminal which is hidden
                    // until a session connects.
                    const el = document.getElementById('terminalArea');
                    if (el && el.offsetWidth > 0 && el.offsetHeight > 0) {
                        // Typical monospace char: ~8.4px wide, ~17px tall at 14px font
                        body.cols = Math.max(80, Math.floor((el.offsetWidth - 8) / 8.4));
                        body.rows = Math.max(24, Math.floor((el.offsetHeight - 8) / 17));
                    }
                }
                // Same pre-flight as quick-create: a wedged local store would
                // lose the create intent, so refuse before creating the row.
                if (!await this._localCreateStorageWritable()) {
                    const err = new Error(this._sessionT('session_create_storage_unavailable'));
                    err.omtCode = 'OMT-S101';
                    throw err;
                }
                const session = await this.api('POST', '/api/v1/terminal/sessions', body);
                // api() answers a 401 with showLogin() and `undefined` — stop
                // here instead of tripping over `session.id` (which would land in
                // the catch below and read as a failed session creation).
                if (!session) return;
                if (this._newSessionDialogGen === dialogGen) {
                    this._setNewSessionCreatingUi?.(true, 'session_creating_connecting');
                }
                this._registerLocalCreate(session.id, { cmd, args, cwd, name: name || defaultName, deviceId });
                if (cwd) this._rememberDeviceRecentCwd?.(deviceId, cwd);
                this._rememberNewSessionDevice(selectedVal);
                if (split && (this._splitView !== split || split.createSlot !== slot)) {
                    await this.fetchSessions();
                    return;
                }
                await this.fetchSessions();
                const stillOwnsDialog = (this._newSessionDialogGen === dialogGen)
                    && (!split || (this._splitView === split && split.createSlot === slot));
                this._emitCdpEvent('session_created', { id: session.id, name: session.name, status: session.status || 'starting' });
                if (!stillOwnsDialog) return;
                this.closeNewSessionDialog({ keepSplitSlot: true });
                if (split) await this._splitPlaceCreated(split, slot, { device_id: deviceId, ...session });
                else {
                    if (!Array.isArray(this.sessions)) this.sessions = [];
                    if (!this.sessions.some(item => item && item.id === session.id)) {
                        this.sessions.push({ device_id: deviceId, ...session });
                    }
                    this.connectTerminal(session.id);
                }
            } finally {
                if (this._newSessionDialogGen === dialogGen) {
                    this._setNewSessionCreatingUi?.(false);
                }
            }
        }).catch((e) => {
            if (this._newSessionDialogGen !== dialogGen) return;
            const details = e?.e2eRejectDetails;
            if (details && (details.kind === 'authorized_keys_missing' || details.kind === 'password_rejected')) {
                this._showE2eAuthorizePubkeyModal(details.sessionId || null, details, () => {
                    void this.createSession(triggerBtn);
                });
                return;
            }
            // Same C101 scope as sessions.js createSessionOnDeviceOf: the
            // create request dominates this flow.
            this.showModalError(this._errorCodeLine(e.omtCode || 'CONNECT_SESSION_CREATE_FAILED', e.message));
        });
    }

    // `options.server === false` runs the local teardown only. The agent
    // tool `session_close` already sent (and error-checked) the DELETE; a
    // second request here used to land on the now-`pending_close` row and
    // hard-delete it while the PTY was still exiting.
    async deleteSession(sessionId, options = {}) {
        if (this._isPageSession?.(sessionId)) {
            await this.deletePageSession(sessionId);
            return;
        }
        try {
            if (options.server !== false) {
                await this.api('DELETE', '/api/v1/terminal/sessions/' + sessionId);
            }
            const draftKey = this._acpDraftKey?.(sessionId);
            try { if (draftKey) localStorage.removeItem(draftKey); } catch (_) {}
            try { if (draftKey) void window.__omtAcpView?.removeAcpDraftAttachments?.(draftKey); } catch (_) {}
            // A deleted session must not keep a spawnable local intent around.
            this._forgetLocalCreate?.(sessionId);
            this._clearSessionBootstrapInput?.(sessionId);
            this._clearAcpInstallJob?.(sessionId);
            // Disable ACP cache writes BEFORE _destroyTerminal() runs destroy() so
            // a buffered flush can never resurrect deleted history in IndexedDB.
            let pendingAcpFlush = null;
            try {
                const acpView = this.terminals?.[sessionId]?.acpView;
                if (acpView && typeof acpView.disableCacheWrites === 'function') {
                    pendingAcpFlush = acpView.disableCacheWrites();
                }
            } catch (_) {}
            this._emitCdpEvent('session_deleted', { id: sessionId });
            if (this._splitViewForSession?.(sessionId)) {
                this._splitRemovePane(sessionId);
            } else if (this.currentSessionId === sessionId) {
                // Reset view state without tearing down OTHER sessions' WSes.
                // _destroyTerminal(sessionId) below detaches this session's WS.
                this.currentSessionId = null;
                this.term = null;
                this.fitAddon = null;
                this.setConnected(false);
                document.getElementById('offlineInput').style.display = 'none';
                document.getElementById('terminal').style.display = 'none';
                document.getElementById('terminalPlaceholder').style.display = 'flex';
                document.getElementById('disconnectedOverlay').style.display = 'none';
                this.setSessionLabel('');
            }
            this._destroyTerminal(sessionId);
            try {
                if (pendingAcpFlush) await pendingAcpFlush;
                await window.__omtAcpView?.AcpSessionView?.deleteCachedHistory?.(sessionId);
            } catch (_) {}
            await this.fetchSessions();
            // If no sessions left in the drawer layout, show the sidebar
            if (!this._splitView && this.isNarrowViewport() && !this.currentSessionId && this.sidebarCollapsed) {
                this.toggleSidebar();
            }
        } catch (e) {
            console.error('deleteSession:', e);
        }
    }

    showModalError(msg) {
        const el = document.getElementById('newSessionError');
        el.textContent = msg;
        el.style.display = 'block';
        if (typeof el.scrollIntoView === 'function') {
            try { el.scrollIntoView({ block: 'nearest' }); } catch (_) {}
        }
    }

    // data-act handlers for dialog.js-rendered markup (new-session device
    // picker rows, add-client identity fallback actions). Registered from
    // app.js _dataActTables().
    _dataActDialog() {
        return {
            click: {
                'conn-item': (el) => this.selectConnection(el),
                'new-session-step-back': () => this._setNewSessionMobileStep('device'),
                'new-session-step-next': (_el, event) => this._nextNewSessionStep(event?.detail === 0),
                'select-new-session-kind': (el) => this._setNewSessionKind(el.getAttribute('data-arg-kind')),
                'select-new-acp-agent': (el) => this._selectNewAcpAgent(el),
                'install-ns-acp-agent': (el) => { void this._installSelectedMissingAcpAgent(el); },
                'upgrade-ns-acp-agent': async () => {
                    const select = document.getElementById('newAcpAgentSelect');
                    const agentId = select.value;
                    const agentName = select.selectedOptions[0]?.dataset.agentName || agentId;
                    const deviceId = this._selectedNewSessionDeviceId();
                    const clientOs = this._selectedNewSessionClientOs();
                    const usesNpm = this._acpAgentUsesNpm(agentId, clientOs);
                    if (usesNpm) {
                        const picked = await this._showNpmUpgradeMirrorDialog({
                            title: this.t('acp_runtime_upgrade'),
                            desc: this.t('acp_runtime_upgrade_confirm', { name: agentName }),
                            confirmLabel: this.t('acp_runtime_upgrade'),
                        });
                        if (picked && deviceId === this._selectedNewSessionDeviceId() && agentId === select.value) {
                            await this._installOnDevice({
                                deviceId,
                                agentId,
                                agentName,
                                mirror: Boolean(picked.registry),
                                registry: picked.registry,
                                host: document.getElementById('newAcpPanel'),
                            });
                        }
                        return;
                    }
                    const cmd = this._acpAgentInstallCommand(agentId, clientOs, '');
                    if (cmd && await this.showConfirm(this.t('acp_runtime_upgrade'), this.t('acp_runtime_confirm', { name: agentName, cmd }))
                        && deviceId === this._selectedNewSessionDeviceId() && agentId === select.value) {
                        await this._installOnDevice({ deviceId, agentId, agentName, mirror: false, host: document.getElementById('newAcpPanel') });
                    }
                },
                'recheck-ns-acp-agents': () => { void this._recheckNewSessionAcpAgents(); },
                'toggle-ns-acp-resume': () => this._toggleNsAcpResumePicker(),
                'refresh-ns-acp-resume': () => { void this._loadNsAcpResumeSessions({ append: false, force: true }); },
                'more-ns-acp-resume': () => { void this._loadNsAcpResumeSessions({ append: true }); },
                'clear-ns-acp-resume': () => {
                    if (this._nsAcpResume?.selected) {
                        const prevSid = this._nsAcpResume.selected.session_id;
                        this._nsAcpResume.lastCleared = {
                            selected: this._nsAcpResume.selected,
                            fork: Boolean(this._nsAcpResume.fork),
                        };
                        this._nsAcpResume.selected = null;
                        this._nsAcpResume.deselectedId = prevSid;
                        this._nsAcpResume.fork = false;
                        this._updateAutoAcpSessionName?.();
                        this._renderNsAcpResumeUi();
                    }
                },
                'undo-ns-acp-resume': () => {
                    if (this._nsAcpResume?.lastCleared) {
                        this._nsAcpResume.selected = this._nsAcpResume.lastCleared.selected;
                        this._nsAcpResume.fork = this._nsAcpResume.lastCleared.fork;
                        this._nsAcpResume.lastCleared = null;
                        this._nsAcpResume.deselectedId = null;
                        this._updateAutoAcpSessionName?.();
                        this._renderNsAcpResumeUi();
                    }
                },
                'toggle-ns-acp-resume-mode': (_el, ev) => {
                    ev?.stopPropagation?.();
                    if (this._nsAcpResume?.selected) {
                        this._nsAcpResume.fork = !this._nsAcpResume.fork;
                        this._renderNsAcpResumeUi();
                    }
                },
                'pick-ns-acp-resume': (el) => {
                    const sid = el.getAttribute('data-arg-sid') || '';
                    const found = (this._nsAcpResume?.items || []).find(s => s.session_id === sid);
                    if (found) this._selectNsAcpResumeItem(found, { toggle: true, closePicker: false });
                },
                'manual-ns-acp-resume': () => {
                    const raw = String(this._nsAcpResume?.filter || '').trim();
                    if (raw) {
                        this._selectNsAcpResumeItem({ session_id: raw, title: raw, cwd: '' }, { closePicker: true });
                    }
                },
                'toggle-ns-recent-cwds': (el, ev) => {
                    ev?.stopPropagation?.();
                    this._toggleRecentCwdDropdown(
                        el.getAttribute('data-arg-input') || 'newAcpCwd',
                        el.getAttribute('data-arg-menu') || 'newAcpRecentCwds',
                    );
                },
                'select-ns-recent-cwd': (el) => {
                    const targetId = el.getAttribute('data-arg-target');
                    const path = el.getAttribute('data-arg-path') || '';
                    const input = targetId && document.getElementById(targetId);
                    if (input) {
                        input.value = path;
                        input.setSelectionRange(path.length, path.length);
                        input.focus();
                    }
                    this._closeRecentCwdDropdowns?.();
                    this._updateAutoAcpSessionName?.();
                },
                'open-ns-cwd-browser': el => this._openNsCwdBrowser(el),
                'ns-cwd-browser-close': () => this._closeNsCwdBrowser(),
                'ns-cwd-browser-toggle-hidden': () => {
                    this._nsCwdShowHidden = !this._nsCwdShowHidden;
                    this._renderNsCwdBrowserEntries();
                },
                'ns-cwd-browser-up': () => {
                    const parent = this._nsCwdBrowser?.listing?.parent;
                    if (parent) return this._loadNsCwdBrowser(parent);
                },
                'ns-cwd-browser-open': el => this._loadNsCwdBrowser(el.dataset.argPath),
                'ns-cwd-browser-retry': () => this._loadNsCwdBrowser(this._nsCwdBrowser.path),
                'ns-cwd-browser-toggle-mkdir': () => {
                    const row = document.getElementById('newCwdBrowserMkdirRow');
                    this._setNsCwdMkdirOpen(Boolean(row?.hidden));
                },
                'ns-cwd-browser-mkdir-submit': () => this._submitNsCwdBrowserMkdir(),
                'ns-cwd-browser-mkdir-cancel': () => {
                    this._setNsCwdMkdirOpen(false);
                    document.getElementById('newCwdBrowserPath')?.focus();
                },
                'ns-cwd-browser-undo': () => {
                    const browser = this._nsCwdBrowser;
                    browser.input.value = browser.original;
                    this._updateAutoAcpSessionName();
                    this._closeNsCwdBrowser();
                },
                'toggle-new-session-sort': (el) => this.toggleNewSessionSort(el),
                'select-new-session-sort': (el) => this.selectNewSessionSort(el),
                'setup-unlock-key': (el) => this._setupUnlockKey(el),
                'setup-delete-and-create': () => this._setupDeleteAndCreate(),
                'setup-quick-create': (el) => this._setupQuickCreate(el),
                'switch-setup-target': (el) => { void this._switchSetupTarget(el.getAttribute('data-arg-target')); },
                'toggle-setup-account-picker': (el) => this._toggleSetupAccountPicker(el),
                'setup-new-account': () => this._openNewAccountFromAddDevice(),
                'switch-direct-mode': (el) => this._switchDirectSetupMode(el.getAttribute('data-arg-mode')),
                'setup-direct-go-connect': () => this._goDirectConnectFromInstall(),
                'setup-add-local-omtc': (el) => { void this._setupAddLocalOmtc(el); },
                'setup-direct-paste-parse': () => { void this._pasteAndParseDirectBox(); },
                'direct-guide-retry': () => this._loadDirectPublicKey(),
                'direct-guide-next': () => {
                    this._directAuthDeferred = false;
                    this._showDirectGuideStep('import');
                },
                'direct-guide-later': () => {
                    this._directAuthDeferred = true;
                    this._showDirectGuideStep('import');
                },
                'direct-guide-back': () => this._showDirectGuideStep(this._directGuideStep === 'review' ? 'import' : 'auth'),
                'direct-guide-manual': () => {
                    this._showDirectSmartHint('');
                    this._setDirectSetupError('');
                    this._showDirectGuideStep('review', true, true);
                },
                'setup-direct-parse': () => this._reviewDirectImport(),
                'setup-direct-submit': (el) => { void this._submitDirectDeviceForm(el); },
                'setup-tailscale-probe-derp': (el) => { void this._probeDirectDerp(el); },
                'setup-tailscale-toggle-derpmap': () => this._toggleDerpMapImport(),
                'setup-tailscale-parse-derpmap': () => { void this._parseDerpMapImport(); },
                'setup-tailscale-load-peers': (el) => { void this._loadLocalTailscalePeers(el); },
                'switch-direct-os': (el) => this._switchDirectSetupOs(el.getAttribute('data-arg-os')),
                'switch-direct-net-mode': (el) => this._switchDirectNetMode(el.getAttribute('data-arg-net')),
                'setup-open-downloads': () => { this.closeAddClient(); this.openVersionModal?.(); },
            },
            input: {
                'filter-ns-acp-resume': (el) => {
                    if (this._nsAcpResume) {
                        this._nsAcpResume.filter = el.value || '';
                        this._nsAcpResume.deselectedId = null;
                        this._nsAcpResume.activeIdx = -1;
                        this._renderNsAcpResumeUi();
                    }
                },
                'direct-install-field-input': () => this._renderDirectInstallCommands(true),
                'setup-mirror-adv-input': () => this._onMirrorAdvancedInput('account'),
                'setup-direct-mirror-adv-input': () => this._onMirrorAdvancedInput('direct'),
            },
            dblclick: {
                'conn-item': (el, ev) => {
                    ev.preventDefault();
                    ev.stopPropagation();
                    this.selectConnection(el);
                    if (!this._isCompactDeviceDetailView()) void this.createSession(el);
                },
            },
        };
    }
