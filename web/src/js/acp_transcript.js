function applyDetail(item, ev) {
    if (ev.detail_expired) item.detailExpired = true;
    if (item.kind === 'thought') {
        item.text += ev.text || '';
        return;
    }
    if (ev.locations?.length) item.locations = ev.locations;
    if (ev.raw_input != null) item.rawInput = ev.raw_input;
    if (ev.raw_output != null) item.rawOutput = ev.raw_output;
    if (ev.content?.length) item.content = ev.content;
}

export class AcpTranscript {
    constructor(translate) {
        this.translate = translate;
        this.records = [];
        this.items = [];
        this.turnStartedAt = new Map();
        this.toolMap = new Map();
        this.permMap = new Map();
        this.pendingPerms = new Map();
        this.afterHistoryGap = false;
    }

    _appendDetail(item, envelope) {
        if (envelope.event.detail_deferred && !item.parts) {
            // 同一条目可能先接收一段实时正文，再从恢复快照收到摘要。
            const event = item.kind === 'thought' ? { text: item.text } : {
                locations: item.locations, raw_input: item.rawInput, raw_output: item.rawOutput, content: item.content,
            };
            item.parts = [{ seq: item.endSeq, event }];
        }
        item.endSeq = envelope.seq;
        if (item.parts) item.parts.push(envelope);
        applyDetail(item, envelope.event);
    }

    restoreDetails(item) {
        if (item.parts.some(part => part.event.detail_deferred)) return false;
        if (item.kind === 'thought') item.text = '';
        for (const part of item.parts) applyDetail(item, part.event);
        delete item.parts;
        return true;
    }

    prepend(events, gap) {
        const next = new AcpTranscript(this.translate);
        for (const event of events) next.append(event);
        if (gap) next._appendGap(gap);
        for (const event of this.records) {
            if (event.event) next.append(event);
            else next._appendGap(event.gap);
        }

        // 按末尾序号匹配跨页的消息，保留原 DOM、键盘焦点和待处理的审批。
        const known = new Map(this.items.map(item => [item.endSeq || item, item]));
        next.pendingPerms.clear();
        for (const [i, item] of next.items.entries()) {
            const previousPermission = item.kind === 'permission' && next.permMap.get(item.requestId) === item
                ? this.permMap.get(item.requestId) : null;
            const old = known.get(item.endSeq) || (previousPermission
                && (!previousPermission.endSeq || !item.endSeq) ? previousPermission : null);
            if (!old) continue;
            item.key = old.key;
            if (old.expanded != null) item.expanded = old.expanded;
            if (old.userToggled) item.userToggled = true;
            if (old.submitting && !item.resolved) item.submitting = true;
            if (!item.parts) delete old.parts;
            if (!item.parts && !item.missingStart) delete old.detailError;
            next.items[i] = Object.assign(old, item);
            if (item.kind === 'tool' && next.toolMap.get(item.toolCallId) === item) {
                next.toolMap.set(item.toolCallId, old);
            }
            if (previousPermission) next.permMap.set(item.requestId, old);
        }
        next.pendingPerms = this.pendingPerms;
        return next;
    }

    _appendGap(gap) {
        const last = this.items.at(-1);
        if (last?.kind === 'thought') last.sealed = true;
        this.records.push({ gap });
        this.items.push({ kind: 'history_gap', gap });
        this.afterHistoryGap = true;
        this.turnStartedAt.clear();
        this.toolMap.clear();
        this.permMap.clear();
        this.pendingPerms.clear();
    }

    append(envelope) {
        const { event: ev, seq } = envelope;
        const unknownTs = ev.timestamp_unknown === true;
        const rawTs = Number(envelope.ts);
        const ts = unknownTs ? 0 : (Number.isFinite(rawTs) && rawTs > 0 ? rawTs : 0);
        const count = this.items.length;
        switch (ev.type) {
            case 'session_ready':
                // Snapshot metadata replays the last cached ready_event with seq=0 even
                // while an inline login / keychain unlock turn_error is still unresolved;
                // only a real post-auth session_ready (seq > 0) resolves earlier prompts.
                if (seq > 0) {
                    for (const item of this.items) {
                        if (item.inlineLogin) item.loginResolved = true;
                    }
                }
                return false;
            case 'system_banner':
                this.items.push({ kind: 'system', level: ev.level, text: ev.text, ts });
                break;

            case 'system_notice': {
                const renamed = ev.kind === 'session_renamed' && typeof ev.name === 'string' && ev.name.trim();
                const forked = ev.kind === 'session_forked';
                const forkParentName = forked && typeof ev.parent_name === 'string' ? ev.parent_name.trim() : '';
                const text = renamed
                    ? this.translate('acp_session_renamed_notice', 'Session renamed to "{name}".', { name: ev.name.trim() })
                    : forked
                        ? (forkParentName
                            ? this.translate('acp_session_forked_from_notice', 'Branched from "{name}".', { name: forkParentName })
                            : this.translate('acp_session_forked_notice', 'Branched from previous session.'))
                        : String(ev.text || '').trim();
                if (text) {
                    this.items.push({
                        kind: 'system',
                        level: 'muted',
                        text,
                        autoRetry: ev.auto_retry === true,
                        retryAttempt: Number(ev.attempt) > 0 ? Number(ev.attempt) : 0,
                        prevCwd: typeof ev.prev_cwd === 'string' && ev.prev_cwd ? ev.prev_cwd : '',
                        nextCwd: typeof ev.cwd === 'string' && ev.cwd ? ev.cwd : '',
                        ts,
                    });
                }
                break;
            }

            case 'agent_status':
                if (ev.state !== 'exited') return false;
                this.items.push({
                    kind: 'system', level: 'muted', ts,
                    text: this.translate('acp_agent_exited', 'Agent process exited (code {code}).', { code: ev.exit_code ?? 0 }),
                });
                break;

            case 'user_message': {
                const createdAt = unknownTs ? 0 : Number(ev.created_at_ms || ts || 0);
                const turnId = ev.turn_id || '';
                if (turnId && createdAt > 0 && !this.turnStartedAt.has(turnId)) this.turnStartedAt.set(turnId, createdAt);
                this.items.push({
                    kind: 'user',
                    steering: ev.steering === true,
                    autoRetryAttempt: Number(ev.auto_retry_attempt) > 0 ? Number(ev.auto_retry_attempt) : 0,
                    autoRetryContinuation: ev.auto_retry_continuation === true,
                    turnId,
                    clientReqId: typeof ev.client_req_id === 'string' ? ev.client_req_id : '',
                    text: String(ev.text || ''),
                    attachments: Array.isArray(ev.attachments) ? ev.attachments : [],
                    ts: createdAt,
                    completedAt: createdAt,
                });
                break;
            }

            case 'agent_thought_chunk': {
                const last = this.items[this.items.length - 1];
                const turnId = ev.turn_id || '';
                let item = last;
                if (last?.kind !== 'thought' || last.turnId !== turnId || last.sealed) {
                    item = { kind: 'thought', turnId, text: '', expanded: false, sealed: false, ts };
                    this.items.push(item);
                }
                this._appendDetail(item, envelope);
                break;
            }

            case 'agent_message_chunk': {
                const last = this.items[this.items.length - 1];
                if (last && last.kind === 'thought') last.sealed = true;
                const explicitCompletedAt = unknownTs ? 0 : Number(ev.completed_at_ms || 0);
                const chunkCompletedAt = Number.isFinite(explicitCompletedAt) && explicitCompletedAt > 0
                    ? explicitCompletedAt
                    : null;
                if (last && last.kind === 'assistant' && last.turnId === (ev.turn_id || '')) {
                    last.text += String(ev.text || '');
                    last.endSeq = seq;
                    if (chunkCompletedAt) {
                        last.completedAt = chunkCompletedAt;
                        if (!last.ts) last.ts = chunkCompletedAt;
                    }
                } else {
                    const turnId = ev.turn_id || '';
                    this.items.push({
                        kind: 'assistant',
                        turnId,
                        text: String(ev.text || ''),
                        startedAt: this.turnStartedAt.get(turnId) || ts,
                        completedAt: chunkCompletedAt,
                        durationMs: null,
                        ts: chunkCompletedAt || ts,
                    });
                }
                break;
            }

            case 'tool_call':
            case 'tool_call_update': {
                const last = this.items[this.items.length - 1];
                if (last && last.kind === 'thought') last.sealed = true;
                const tcid = ev.tool_call_id || `tc-${seq}`;
                let item = this.toolMap.get(tcid);
                if (!item) {
                    item = {
                        kind: 'tool',
                        toolCallId: tcid,
                        missingStart: ev.type === 'tool_call_update' && !this.turnStartedAt.has(ev.turn_id),
                        turnId: ev.turn_id || '',
                        title: ev.title || 'Tool call',
                        toolKind: ev.kind || 'other',
                        status: ev.status || 'in_progress',
                        locations: [],
                        rawInput: null,
                        rawOutput: null,
                        content: [],
                        expanded: false,
                        userToggled: false,
                        ts,
                    };
                    this.toolMap.set(tcid, item);
                    this.items.push(item);
                }
                if (ev.type === 'tool_call') item.missingStart = false;
                if (ev.title) item.title = ev.title;
                if (ev.kind) item.toolKind = ev.kind;
                if (ev.tool_summary) item.toolSummary = ev.tool_summary;
                if (['completed', 'failed', 'cancelled', 'canceled', 'error', 'rejected'].includes(ev.status)) item.endedAt = ts;
                if (ev.status) item.status = ev.status;
                this._appendDetail(item, envelope);
                if (!item.parts && !item.userToggled && (item.status === 'failed' || item.content.some(c => c.type === 'diff'))) {
                    item.expanded = true;
                }
                break;
            }

            case 'permission_request': {
                const rid = ev.request_id || `perm-${seq}`;
                const existing = this.permMap.get(rid);
                if (existing) {
                    if (!seq && !existing.resolved) this.pendingPerms.set(rid, existing);
                    break;
                }
                const item = {
                    kind: 'permission',
                    requestId: rid,
                    toolCallId: ev.tool_call_id || '',
                    title: ev.title || this.translate('acp_perm_default_title', 'Tool approval requested'),
                    toolKind: ev.kind || 'other',
                    locations: Array.isArray(ev.locations) ? ev.locations : [],
                    rawInput: ev.raw_input ?? null,
                    content: Array.isArray(ev.content) ? ev.content : [],
                    options: Array.isArray(ev.options) ? ev.options : [],
                    resolved: false,
                    expanded: true,
                    autoApproved: false,
                    submitting: false,
                    outcome: null,
                    optionName: '',
                    ts,
                };
                this.permMap.set(rid, item);
                this.pendingPerms.set(rid, item);
                this.items.push(item);
                break;
            }

            case 'permission_resolved': {
                const rid = ev.request_id || '';
                const item = this.permMap.get(rid);
                if (item) {
                    item.resolved = true;
                    item.expanded = false;
                    item.autoApproved = !!ev.auto_approved;
                    item.autoApprovedMode = typeof ev.auto_approved_mode === 'string' ? ev.auto_approved_mode : '';
                    item.submitting = false;
                    item.outcome = ev.outcome || 'cancelled';
                    item.optionId = ev.option_id || '';
                    item.optionName = ev.option_name || ev.option_id || '';
                    const chosenOpt = (item.options || []).find(o => o.option_id === item.optionId);
                    item.rejected = item.outcome !== 'selected'
                        || String(chosenOpt?.kind || '').startsWith('reject');
                }
                this.pendingPerms.delete(rid);
                break;
            }

            case 'turn_done': {
                for (const item of this.items) {
                    if (item.authIssue) item.loginResolved = true;
                }
                const last = this.items[this.items.length - 1];
                if (last && last.kind === 'thought') last.sealed = true;
                const turnId = ev.turn_id || '';
                const completedAt = unknownTs ? 0 : Number(ev.completed_at_ms || ts || 0);
                const startedAt = this.turnStartedAt.get(turnId);
                const durationMs = typeof ev.duration_ms === 'number'
                    ? ev.duration_ms
                    : (startedAt > 0 && completedAt > 0 ? Math.max(0, completedAt - startedAt) : null);
                let stamped = false;
                const latest = this.items.findLast(it => it.turnId === turnId && (it.kind === 'assistant' || it.kind === 'user'));
                // Older omtc versions recorded agy executor failures as successful turns.
                if (ev.stop_reason === 'end_turn' && latest === last && last?.kind === 'assistant'
                    && /^⚠ agent executor error: .+, Status: [^,]+, Details: .*$/u.test(last.text.trim())) {
                    Object.assign(last, { kind: 'system', level: 'error', completedAt, durationMs, ts: completedAt });
                    break;
                }
                if (ev.stop_reason === 'end_turn' && latest?.steering) {
                    this.items.push({ kind: 'system', level: 'muted', ts,
                        text: this.translate('acp_steer_no_reply', 'The agent ended this turn without replying to the inserted message. Send “Continue” to follow up.') });
                }
                for (let idx = this.items.length - 1; idx >= 0; idx--) {
                    const it = this.items[idx];
                    if (it.kind === 'history_gap') break;
                    if (it.kind === 'assistant' && (!turnId || it.turnId === turnId)) {
                        it.completedAt = completedAt;
                        it.durationMs = durationMs;
                        stamped = true;
                        break;
                    }
                }
                if (!stamped && (completedAt || durationMs !== null)) {
                    for (let idx = this.items.length - 1; idx >= 0; idx--) {
                        const it = this.items[idx];
                        if (it.kind === 'history_gap') break;
                        if (it.kind === 'tool' && (!turnId || it.turnId === turnId)) {
                            it.completedAt = completedAt;
                            it.durationMs = durationMs;
                            break;
                        }
                    }
                }
                break;
            }

            case 'turn_rewound': {
                let lastUserIdx = -1;
                for (let idx = this.items.length - 1; idx >= 0; idx--) {
                    if (this.items[idx].kind === 'user') {
                        lastUserIdx = idx;
                        break;
                    }
                }
                if (lastUserIdx >= 0) {
                    const removed = this.items.splice(lastUserIdx);
                    for (const it of removed) {
                        if (it.kind === 'tool' && it.toolCallId) this.toolMap.delete(it.toolCallId);
                        if (it.kind === 'permission' && it.requestId) {
                            this.permMap.delete(it.requestId);
                            this.pendingPerms.delete(it.requestId);
                        }
                    }
                }
                break;
            }

            case 'turn_error': {
                const completedAt = Number(ev.completed_at_ms || ts);
                const durationMs = typeof ev.duration_ms === 'number' ? ev.duration_ms : null;
                const message = String(ev.message || 'Unknown error');
                const last = this.items.at(-1);
                if (ev.turn_id && last?.kind === 'assistant' && last.turnId === ev.turn_id
                    && message.startsWith('⚠ agent executor error:') && last.text.trim() === message) {
                    Object.assign(last, { kind: 'system', level: 'error', completedAt, durationMs, ts: completedAt });
                    break;
                }
                const dependencyIssue = ev.dependency_issue
                    || (/^ACP 'initialize' error: ACP agent stdout closed \(category: missing_optional_dependency\)$/.test(message)
                        ? 'legacy'
                        : (/^ACP request 'initialize' timed out\b/.test(message) ? 'legacy_timeout' : ''));
                const authIssue = ev.auth_issue
                    || (/^ACP '(?:initialize|session\/(?:new|load|fork|prompt))' error:.*(?:authentication required|not authenticated|failed to authenticate|oauth session expired|oauth token expired|login required|not logged in|please login|please sign in|sign in required|re-authenticate)/i.test(message)
                        ? 'legacy_auth'
                        : '');
                this.items.push({
                    kind: 'system',
                    level: 'error',
                    turnId: typeof ev.turn_id === 'string' ? ev.turn_id : '',
                    clientReqId: typeof ev.client_req_id === 'string' ? ev.client_req_id : '',
                    text: message,
                    // Older omtc releases only supplied sanitized error strings.
                    dependencyIssue,
                    authIssue,
                    inlineLogin: ev.inline_login === true,
                    ts: completedAt,
                    completedAt,
                    durationMs,
                });
                break;
            }

            default:
                return false;
        }
        if (this.items.length > count) {
            const item = this.items[count];
            item.key = seq ? String(seq) : item.requestId || 'local-' + this.records.length;
            item.endSeq = seq;
            item.afterHistoryGap = this.afterHistoryGap;
        }
        this.records.push(envelope);
        return true;
    }
}
