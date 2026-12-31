    // TerminalApp translation helpers. Keep one class-level definition so
    // isolated settings surfaces also retain the shared English fallback.
    t(key, vars = {}) {
        if (this._i18n) return this._i18n.t(key, vars);
        const mod = globalThis.__omtI18n;
        return mod ? mod.omtFallbackT(key, vars) : key;
    }

    tHtml(key, vars) {
        const text = this.t(key, vars);
        return this.escHtml ? this.escHtml(text) : String(text);
    }

    setMsgTone(el, tone) {
        if (!el || !el.classList) return;
        el.classList.toggle('omt-msg-ok', tone === 'ok');
        el.classList.toggle('omt-msg-error', tone === 'error');
        el.classList.toggle('omt-msg-muted', tone === 'muted');
    }

    toggleSettingsMobileMenu(ev) {
        ev?.stopPropagation();
        ev?.preventDefault();
        const menu = document.getElementById('settingsMobileMenu');
        const trigger = document.getElementById('settingsMobileTrigger');
        if (!menu || !trigger) return;
        if (!menu.hidden) return this.closeSettingsMobileMenu();

        menu.hidden = false;
        menu.scrollTop = 0;
        trigger.setAttribute('aria-expanded', 'true');
        const inside = target => menu.contains(target) || trigger.contains(target);
        const onKey = event => {
            if (menu.hidden || event.defaultPrevented || event.isComposing) return;
            if (event.key === 'Escape') {
                event.preventDefault();
                this.closeSettingsMobileMenu();
                trigger.focus();
                return;
            }
            if (event.target?.tagName === 'INPUT' || !['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
            const items = [...menu.querySelectorAll('button[data-tab]:not(:disabled)')]
                .filter(btn => !btn.closest('.settings-search, [hidden]') && btn.style.display !== 'none');
            if (!items.length) return;
            event.preventDefault();
            const current = items.indexOf(document.activeElement);
            const last = items.length - 1;
            const next = event.key === 'Home' ? 0 : event.key === 'End' ? last
                : event.key === 'ArrowDown' ? (current + 1) % items.length
                    : current <= 0 ? last : current - 1;
            items[next].focus();
        };
        const focusOut = event => {
            if (event.relatedTarget && !inside(event.relatedTarget)) this.closeSettingsMobileMenu();
        };
        const clickOutside = event => {
            if (!inside(event.target)) this.closeSettingsMobileMenu();
        };
        const viewport = window.matchMedia?.('(max-width: 640px)');
        const close = () => this.closeSettingsMobileMenu();
        for (const el of [menu, trigger]) {
            el.addEventListener('keydown', onKey);
            el.addEventListener('focusout', focusOut);
        }
        document.addEventListener('click', clickOutside, true);
        viewport?.addEventListener?.('change', close);
        this._releaseSettingsMobileMenu = () => {
            for (const el of [menu, trigger]) {
                el.removeEventListener('keydown', onKey);
                el.removeEventListener('focusout', focusOut);
            }
            document.removeEventListener('click', clickOutside, true);
            viewport?.removeEventListener?.('change', close);
        };
        const touch = ev?.pointerType === 'touch' || (ev?.detail > 0 && window.matchMedia?.('(pointer: coarse)')?.matches);
        const target = touch ? trigger : menu.querySelector('.settings-search-input, button[data-tab]');
        target?.focus({ preventScroll: true });
    }

    closeSettingsMobileMenu() {
        this._releaseSettingsMobileMenu?.();
        this._releaseSettingsMobileMenu = null;
        const menu = document.getElementById('settingsMobileMenu');
        if (menu) menu.hidden = true;
        document.getElementById('settingsMobileTrigger')?.setAttribute('aria-expanded', 'false');
    }

    toggleSettings(skipLeaveCheck = false) {
        const settingsView = document.getElementById('settingsView');
        if (settingsView.style.display === 'none') {
            return this.openSettingsTab(this._hasSettingsAccount?.() === false ? 'terminal' : 'profile');
        }
        this._agentSettingsCancelProbe?.();
        if (!skipLeaveCheck && this._settingsHasUnsavedChanges()) {
            return this._confirmSettingsLeave(() => this.toggleSettings(true));
        }
        this.closeSettingsMobileMenu();
        this._identityRenderToken = (this._identityRenderToken || 0) + 1;
        settingsView.style.display = 'none';
        const mainArea = document.getElementById('mainArea');
        if (mainArea) mainArea.style.display = 'flex';
        this._settingsActive = false;
        this._settingsBaseline = null;
        this._settingsTab = null;
        const settingsContent = document.getElementById('settingsContent');
        if (settingsContent) settingsContent.textContent = '';
        this._emitCdpEvent?.('navigation', { view: 'terminal' });
        this._updateSoftKeyboardVisibility?.();
        this._syncSplitEntryPoint?.();
        if (this._settingsReturnToAgentDocked) {
            this._settingsReturnToAgentDocked = false;
            if (this._agentEnabled?.() !== false) this._agentShowDocked?.();
        } else if (this._settingsReturnToAgent) {
            this._settingsReturnToAgent = false;
            if (this._agentEnabled?.() !== false) this.switchAgentView?.(true);
        }
    }

    openSettingsTab(tab) {
        const settingsView = document.getElementById('settingsView');
        const mainArea = document.getElementById('mainArea');
        const terminalView = document.getElementById('terminalView');
        const opening = mainArea && settingsView?.style.display === 'none';
        if (opening) {
            const fromFullPage = document.body.classList.contains('agent-mode');
            const fromDocked = this._agentDocked === true;
            const fromOwnWindow = this._agentInOwnWindow?.() === true;
            this._settingsReturnToAgent = fromFullPage || fromOwnWindow;
            this._settingsReturnToAgentDocked = fromDocked;
            if (fromFullPage || fromDocked) this.switchAgentView?.(false);
            if (fromOwnWindow) document.body.classList.add('omt-agent-own-window');
            // Settings lives inside #terminalView; standalone Osan windows
            // start with #terminalView hidden and would otherwise go blank.
            if (terminalView && terminalView.style.display === 'none') {
                terminalView.style.display = 'block';
            }
            mainArea.style.display = 'none';
            const help = document.getElementById('helpView');
            if (help) help.style.display = 'none';
            settingsView.style.display = 'flex';
            this._settingsActive = true;
            this._helpActive = false;
            this._emitCdpEvent?.('navigation', { view: 'settings' });
        }
        const rendered = this.settingsTab(tab);
        if (opening) this._updateSoftKeyboardVisibility?.();
        this.closeMenu?.();
        return rendered;
    }

    openOmtSourceSettings() {
        return this.openSettingsTab('install');
    }

    settingsTab(tab, fromMobileMenu, skipLeaveCheck = false, keepMobileMenu = false) {
        this._bindSettingsSearch();
        if (tab === 'plan' && !this._shellBillingActive) tab = 'profile';
        this._agentSettingsCancelProbe?.();
        if (!skipLeaveCheck && this._settingsTab && tab !== this._settingsTab && this._settingsHasUnsavedChanges()) {
            return this._confirmSettingsLeave(() => this.settingsTab(tab, fromMobileMenu, true));
        }
        this._settingsTab = tab;
        this._syncPlanTabVisibility();
        this._syncAgentTabVisibility();
        this._syncSettingsProfileSelectors();
        const identityRenderToken = (this._identityRenderToken || 0) + 1;
        this._identityRenderToken = identityRenderToken;
        const current = document.getElementById('settingsMobileCurrent');
        for (const btn of document.querySelectorAll(':is(#settingsNav, #settingsMobileMenu) button[data-tab]')) {
            if (btn.closest('.settings-search')) continue;
            const active = btn.dataset.tab === tab;
            btn.classList.toggle('active', active);
            if (!active) {
                btn.removeAttribute('aria-current');
                continue;
            }
            const mobile = !!btn.closest('#settingsMobileMenu');
            btn.setAttribute('aria-current', mobile ? 'true' : 'page');
            if (mobile && current) current.textContent = btn.textContent;
        }
        if (!keepMobileMenu) this.closeSettingsMobileMenu();
        const content = document.getElementById('settingsContent');
        if (!content) return;
        content.scrollTop = 0;
        content.className = '';
        content.dataset.settingsTab = tab;
        this._settingsBaseline = null;
        if (tab === 'advanced') this._advancedSettingsDraft = {};
        const rendered = this._renderSettingsTabContent(tab, content, identityRenderToken);
        const ready = () => {
            if (identityRenderToken !== this._identityRenderToken) return;
            this._settingsRememberValues();
            window.__omtDropdowns?.mountOmtDropdownsIn(content);
            if (fromMobileMenu) {
                const heading = content.querySelector('h3');
                if (heading) { heading.tabIndex = -1; heading.focus({ preventScroll: true }); }
            }
        };
        // 返回值契约（codex delta P2，搜索跳转依赖）：渲染落定时该页仍是
        // 当前页 resolve true；离开确认被取消 resolve undefined；异步渲染
        // 期间用户切走（代际推进、ready 退出）resolve false——跳转不得在
        // 新页面上定位高亮。渲染慢就让调用方慢慢等——超时抢跑只会高亮到
        // 旧页/占位内容。
        if (rendered?.then) return rendered.then(ready)
            .then(() => identityRenderToken === this._identityRenderToken);
        ready();
        return identityRenderToken === this._identityRenderToken;
    }

    _renderSettingsTabContent(tab, content, identityRenderToken) {
        switch (tab) {
            case 'profile': return this._renderProfileSettings(content);
            case 'plan': return this._renderPlanSettings(content);
            case 'security': return this._renderSecuritySettings(content);
            case 'linked': return this._renderLinkedSettings(content);
            case 'trusted': return this._renderTrustedSettings(content);
            case 'identity': return this._renderIdentitySettings(content, identityRenderToken);
            case 'install': return this._renderInstallSettings(content);
            case 'network': return this._renderNetworkSettings(content);
            case 'terminal': return this._renderTerminalSettings(content);
            case 'session': return this._renderSessionSettings(content);
            case 'colors': return this._renderColorSchemeSettings(content);
            case 'softkb': return this._renderSoftKbSettings(content);
            case 'shortcuts': return this._renderShortcutsSettings(content);
            case 'advanced': return this._renderAdvancedSettings(content);
            case 'backup': return this._renderBackupSettings(content);
            case 'language': return this._renderLanguageSettings(content);
            case 'agent': return this._agentRenderAgentSettingsInto(content);
            default: console.warn('unknown settings tab', tab); return undefined;
        }
    }

    _settingsSearchIndex = null;
    _settingsSearchBound = false;
    _settingsSearchTabs = Object.keys(this._settingsSearchTabTitleKeys());

    _settingsSearchTabTitleKeys() {
        return {
            profile: 'profile', security: 'security', linked: 'linked_accounts',
            trusted: 'trusted_user_devices', identity: 'e2e_identity', agent: 'settings_agent_tab',
            plan: 'settings_nav_plan', install: 'omt_omts_source', network: 'settings_network_tab',
            terminal: 'terminal', session: 'settings_session_tab', softkb: 'settings_softkb_tab',
            colors: 'settings_colors_tab', shortcuts: 'settings_shortcuts_tab',
            advanced: 'settings_advanced', backup: 'settings_backup_tab', language: 'language',
        };
    }

    _settingsSearchLang() {
        try {
            return localStorage.getItem('omt_lang') || '';
        } catch (_) { return ''; }
    }

    _settingsSearchBuild() {
        if (this._settingsSearchBuildJob) return this._settingsSearchBuildJob;
        const job = this._settingsSearchBuildNow();
        const settle = () => { this._settingsSearchBuildJob = null; };
        job.then(settle, settle);
        this._settingsSearchBuildJob = job;
        return job;
    }

    async _settingsSearchBuildNow() {
        const lang = this._settingsSearchLang();
        const tabTitles = this._settingsSearchTabTitleKeys();
        const entries = [];
        let incomplete = false;
        this._settingsHarvestMode = true;
        const savedToken = this._identityRenderToken;
        const dirtyBeforeHarvest = this._settingsHasUnsavedChanges();
        try {
            for (const tab of this._settingsSearchTabs) {
                if (tab === 'plan' && !this._shellBillingActive) continue;
                try {
                    const holder = document.createElement('div');
                    const rendered = this._renderSettingsTabContent(tab, holder, null);
                    if (rendered && typeof rendered.then === 'function') {
                        let timer;
                        try {
                            await Promise.race([
                                Promise.resolve(rendered).catch(() => { incomplete = true; }),
                                new Promise(resolve => {
                                    timer = setTimeout(() => { incomplete = true; resolve(); }, 1500);
                                }),
                            ]);
                        } finally {
                            clearTimeout(timer);
                        }
                    }
                    await new Promise((r) => setTimeout(r, 0));
                    entries.push(...this._harvestSettingsEntries(holder, tab,
                        this.t(tabTitles[tab] || tab)));
                } catch (e) {
                    incomplete = true;
                    console.warn('settings search: harvest failed for tab', tab, e);
                }
            }
        } finally {
            this._settingsHarvestMode = false;
        }
        // Rebuild the visible tab only if a background renderer invalidated it and the form stayed clean.
        if (this._identityRenderToken !== savedToken
            && this._settingsTab && this._settingsActive !== false
            && document.getElementById('settingsContent')
            && !dirtyBeforeHarvest && !this._settingsHasUnsavedChanges()) {
            try { this.settingsTab(this._settingsTab, false, false, true); } catch (e) {
                console.warn('settings search: post-harvest replay failed', e);
            }
        }
        const result = { lang, entries };
        if (!incomplete) this._settingsSearchIndex = result;
        return result;
    }

    _harvestSettingsEntries(root, tab, tabTitle) {
        const out = [];
        const clean = (s) => String(s || '').replace(/\s+/g, ' ').trim();
        // codex delta P2：Security 的账户操作块用自有类名（settings-security-
        // block/-title/-desc），一并按块收；密码字段包在无类 div 里，由块外
        // 行收割兜住。delta#6 P2：Agent 页的 section/field 类名同样不匹配
        // settings-block 家族，不加进来整个 tab 近乎搜不到。
        const blocks = [...root.querySelectorAll(
            '.settings-block, .settings-security-block, .agent-settings-section')];
        blocks.forEach((block) => {
            const blockTitle = clean(block.querySelector(
                '.settings-block-title, .settings-security-block-title, h4')?.textContent);
            const blockDesc = clean(block.querySelector(
                'p, .settings-security-block-desc, .agent-field-hint')?.textContent).slice(0, 160);
            const blockKeywords = [...block.querySelectorAll('[data-keywords]')]
                .map((n) => n.getAttribute('data-keywords') || '').join(' ');
            const blockAnchor = block.id || block.querySelector('[id]')?.id || '';
            if (blockTitle || blockDesc || blockKeywords) {
                out.push({ tab, tabTitle, title: blockTitle, desc: blockDesc,
                    keywords: blockKeywords, anchor: blockAnchor, row: false, blockTitle });
            }
            // 行级条目：choice/字段/折叠面板——粒度到具体设置项（Agent 页
            // 的 .agent-field/.st-toggle 一并收，delta#6/#7 P2——主开关是
            // label.st-toggle，无 h4/p/agent-field，块级选择器够不着它）。
            block.querySelectorAll('.settings-choice, .modal-field, .settings-disclosure, details, .agent-field, .st-toggle').forEach((rowEl) => {
                // 标题优先取行内子元素（settings-choice 的 strong——纯标题），
                // 没有才落到行自身（st-toggle 整行就是 label，无子标题）。
                const titleEl = rowEl.querySelector('strong, label, summary')
                    || (rowEl.matches('strong, label, summary') ? rowEl : null);
                const title = clean(titleEl?.textContent);
                const desc = clean([...rowEl.querySelectorAll('small, .omta-update-hint, .st-row-desc, .agent-field-hint')]
                    .map((n) => n.textContent).join(' ')).slice(0, 160);
                const keywords = rowEl.getAttribute('data-keywords') || '';
                const anchor = rowEl.querySelector('[id]')?.id || blockAnchor;
                if (title || desc || keywords) {
                    out.push({ tab, tabTitle, title, desc, keywords, anchor, row: true, blockTitle });
                }
            });
        });
        // codex delta P2：块外行（Security 的密码字段等）不假设「直接子
        // 级」——真实页面把字段包在无类 div 里，:scope > 三个分支全选不
        // 到。全深度取行、按「不在任何块容器内」过滤。
        root.querySelectorAll('.modal-field, .settings-choice')
            .forEach((rowEl) => {
                if (rowEl.closest('.settings-block, .settings-security-block')) return;
                const title = clean(rowEl.querySelector('strong, label, summary')?.textContent);
                const desc = clean([...rowEl.querySelectorAll('small, .omta-update-hint')]
                    .map((n) => n.textContent).join(' ')).slice(0, 160);
                const keywords = rowEl.getAttribute('data-keywords') || '';
                const anchor = rowEl.querySelector('[id]')?.id || rowEl.id || '';
                if (title || desc || keywords) {
                    out.push({ tab, tabTitle, title, desc, keywords, anchor, row: true, blockTitle: '' });
                }
            });
        return out;
    }

    async _settingsSearchRun(query) {
        const q = String(query || '').trim().toLowerCase();
        if (!q) return [];
        const index = (this._settingsSearchIndex
            && this._settingsSearchIndex.lang === this._settingsSearchLang())
            ? this._settingsSearchIndex : await this._settingsSearchBuild();
        const matched = [];
        for (const e of index.entries) {
            const title = (e.title || '').toLowerCase();
            const text = [e.title, e.desc, e.keywords, e.blockTitle]
                .filter(Boolean).join(' ').toLowerCase();
            if (!text.includes(q)) continue;
            matched.push({ e, rank: title.includes(q) ? 1 : 0 });
        }
        matched.sort((a, b) => b.rank - a.rank);
        // 行命中的块不再出块级兜底条目（feelime 的 cardKey 让位）。无标题
        // 块（如 Agent 主开关 section，只有 hint 作说明）按锚让位——它与
        // 行命中共用同一锚点时不重复出现（codex delta#8 P3）。
        const rowBlockKeys = new Set(matched
            .filter((m) => m.e.row && m.e.blockTitle)
            .map((m) => m.e.tab + '|' + m.e.blockTitle));
        const rowAnchors = new Set(matched
            .filter((m) => m.e.row && m.e.anchor)
            .map((m) => m.e.tab + '|' + m.e.anchor));
        return matched
            .filter((m) => {
                if (m.e.row) return true;
                if (m.e.blockTitle && rowBlockKeys.has(m.e.tab + '|' + m.e.blockTitle)) return false;
                if (!m.e.blockTitle && m.e.anchor
                    && rowAnchors.has(m.e.tab + '|' + m.e.anchor)) return false;
                return true;
            })
            .slice(0, 10)
            .map((m) => m.e);
    }

    _bindSettingsSearch() {
        if (this._settingsSearchBound) return;
        const boxes = document.querySelectorAll('[data-settings-search]');
        if (!boxes.length) return;
        this._settingsSearchBound = true;
        boxes.forEach((box) => {
            const input = box.querySelector('.settings-search-input');
            const results = box.querySelector('.settings-search-results');
            if (!input || !results) return;
            input.addEventListener('input', () => {
                this._renderSettingsSearchResults(input, results);
            });
            input.addEventListener('focus', () => {
                if (input.value.trim()) this._renderSettingsSearchResults(input, results);
            });
            input.addEventListener('keydown', (e) => {
                if (e.isComposing || e.keyCode === 229) {
                    e.stopPropagation();
                    return;
                }
                if (['ArrowDown', 'ArrowUp', 'Enter'].includes(e.key)) {
                    e.stopPropagation();
                }
                const items = [...results.querySelectorAll('button')];
                if (e.key === 'Escape') {
                    if (input.value.trim()) {
                        e.stopPropagation();
                        this._settingsSearchClear(input, results);
                    }
                    return;
                }
                if (!items.length) return;
                const i = items.indexOf(document.activeElement);
                if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
                    e.preventDefault();
                    const next = e.key === 'ArrowDown'
                        ? (i + 1) % items.length : (i - 1 + items.length) % items.length;
                    items[next]?.focus();
                } else if (e.key === 'Enter') {
                    e.preventDefault();
                    (i >= 0 ? items[i] : items[0]).click();
                }
            });
            results.addEventListener('click', (e) => {
                const btn = e.target.closest('button[data-tab]');
                if (!btn) return;
                this._settingsSearchClear(input, results);
                // 移动端先收菜单再跳，避免呼吸高亮被菜单盖住。
                this.closeSettingsMobileMenu?.();
                this._focusSettingsItem(btn.getAttribute('data-tab'),
                    btn.getAttribute('data-anchor') || '');
            });
            document.addEventListener('click', (e) => {
                if (!box.contains(e.target)) this._settingsSearchCollapse(results);
            });
        });
    }

    async _renderSettingsSearchResults(input, results) {
        // codex delta P2：查询序号防乱序——慢的旧查询晚归不得覆盖新查询
        // 的结果（首次搜索构建慢，第二个字符的查询反而先出）。序号挂在
        // 各自 box 的 results 元素上（codex delta#4 P2）：桌面/移动两个实
        // 例共用全局序号时，点开一个框会触发另一个框的 collapse，把在途
        // 查询误废。
        const seq = (results.__omtSearchSeq = (results.__omtSearchSeq || 0) + 1);
        const value = input.value;
        const hits = await this._settingsSearchRun(value);
        if (seq !== results.__omtSearchSeq) return;
        input.setAttribute('aria-expanded', String(Boolean(value.trim())));
        if (!value.trim()) {
            results.hidden = true;
            results.textContent = '';
            return;
        }
        results.hidden = false;
        results.setAttribute('role', 'listbox');
        results.setAttribute('aria-label', this.t('settings_search_results_label'));
        results.textContent = '';
        if (!hits.length) {
            const empty = document.createElement('div');
            empty.className = 'settings-search-empty';
            empty.textContent = this.t('settings_search_no_results');
            results.appendChild(empty);
            return;
        }
        for (const h of hits) {
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'settings-search-hit';
            btn.setAttribute('data-tab', h.tab);
            if (h.anchor) btn.setAttribute('data-anchor', h.anchor);
            const main = document.createElement('span');
            main.className = 'settings-search-hit-main';
            const title = document.createElement('strong');
            title.textContent = h.title || h.blockTitle || h.tabTitle;
            main.appendChild(title);
            if (h.desc) {
                const desc = document.createElement('small');
                desc.textContent = h.desc.length > 90 ? h.desc.slice(0, 90) + '…' : h.desc;
                main.appendChild(desc);
            }
            const badge = document.createElement('span');
            badge.className = 'settings-search-hit-tab';
            badge.textContent = h.tabTitle;
            btn.appendChild(main);
            btn.appendChild(badge);
            results.appendChild(btn);
        }
    }

    _settingsSearchClear(input, results) {
        // 推进查询序号：清空后在途的旧查询晚归不得重新展开结果（codex
        // delta#3 P2）；序号按 box 隔离（delta#4 P2）。
        results.__omtSearchSeq = (results.__omtSearchSeq || 0) + 1;
        input.value = '';
        input.setAttribute('aria-expanded', 'false');
        results.hidden = true;
        results.textContent = '';
    }

    _settingsSearchCollapse(results) {
        results.__omtSearchSeq = (results.__omtSearchSeq || 0) + 1;
        results.hidden = true;
    }

    // 跳转 + 高亮：切 tab（复用离开确认等全套语义）→ 渲染后定位锚点 →
    // 滚动居中 → 呼吸动画。锚缺失时落到该 tab 第一个块。
    async _focusSettingsItem(tab, anchor) {
        // codex delta P2：settingsTab 可能走离开确认或异步渲染——await 完
        // 成、resolve true 后再定位。不再设 2s 抢跑超时：确认框等人点、
        // 慢渲染也会最终完成，超时后定位只会落到旧页/占位内容上；用户取
        // 消离开确认（resolve undefined）时什么都不高亮。
        const switched = this.settingsTab(tab);
        if (switched && typeof switched.then === 'function') {
            const ok = await switched;
            if (!ok) return;
        }
        const locate = () => {
            const content = document.getElementById('settingsContent');
            if (!content) return;
            let el = anchor ? document.getElementById(anchor) : null;
            if (!el && anchor) el = content.querySelector(`[data-settings-anchor="${anchor}"]`);
            const row = el || content.querySelector('.settings-block') || content;
            row.scrollIntoView?.({ block: 'center' });
            row.classList.add('settings-search-flash');
            setTimeout(() => row.classList.remove('settings-search-flash'), 2000);
        };
        if (typeof requestAnimationFrame === 'function') requestAnimationFrame(locate);
        else setTimeout(locate, 0);
    }

    _settingsFormValues() {
        const values = {};
        const ids = ['settDisplayName', 'settEmail', 'settCurPassword', 'settNewPassword', 'settConfirmPassword',
            'settOmtaAutoCheck',
            'settOmtnStartupCheck', 'settMirrorPubkey',
            'termFontFamily', 'termFontCustom', 'termFontSize', 'identityClientName', 'nativeIdentityComment',
            'identityName', 'identityPw', 'identityPwConfirm',
            'settGlobalAcpPerm',
            'settSessionLinuxCmd', 'settSessionLinuxArgs', 'settSessionLinuxCwd',
            'settSessionMacosCmd', 'settSessionMacosArgs', 'settSessionMacosCwd',
            'settSessionWindowsCmd', 'settSessionWindowsArgs', 'settSessionWindowsCwd'];
        for (const id of ids) {
            const input = document.getElementById(id);
            if (input) values[id] = input.type === 'checkbox' ? input.checked : input.value;
        }
        return values;
    }

    _settingsRememberValues(ids) {
        const values = this._settingsFormValues();
        if (!ids) this._settingsBaseline = values;
        else if (this._settingsBaseline) {
            for (const id of ids) if (id in values) this._settingsBaseline[id] = values[id];
        }
    }

    _settingsHasUnsavedChanges() {
        if (this._settingsActive === false) return false;
        if (this._settingsTab === 'agent') return this._agentSettingsHasUnsavedChanges?.() === true;
        if (this._settingsTab === 'advanced') {
            const saved = this._readTerminalAdvancedSettings?.();
            if (saved) return this._advancedSettingDefinitions().some(def => {
                const input = document.getElementById(def.inputId);
                const value = input ? input.value : this._advancedSettingsDraft?.[def.key];
                return value !== undefined && String(value) !== String(saved[def.key]);
            });
        }
        if (this._settingsTab === 'colors' && this._themeHasUnsavedChanges?.() === true) return true;
        const baseline = this._settingsBaseline;
        if (!baseline) return false;
        const values = this._settingsFormValues();
        return Object.keys(baseline).some(id => id in values && values[id] !== baseline[id]);
    }

    async _confirmSettingsLeave(proceed) {
        if (this._settingsLeavePromptOpen) return;
        this._settingsLeavePromptOpen = true;
        try {
            if (await this.showConfirm(this.t('settings_unsaved_title'), this.t('settings_unsaved_desc'))) return proceed();
        } finally {
            this._settingsLeavePromptOpen = false;
        }
    }

    // --- Sources & Updates ---
    // The page is organized as four independently titled blocks, one per
    // component (sources rewrite, 2026-09): ① omts connection (show the
    // relay URL, reconfigure through the shell's confirm flow), ② the omta
    // page OTA channel, ③ the omtc device-agent install source (a LOCAL
    // declaration that feeds the Add-Device command — never pushed to
    // already-installed devices), ④ the omtn shell's own update channel.
    // Blocks ②④ need the shell bridge and stay hidden in a plain browser;
    // ④'s source editing additionally feature-detects the settings payload
    // (older shells return only {enabled}).
    //
    // Mirror registry (2026-09-24; replaces the 2026-09-20 channel
    // presets) sits ABOVE the blocks: a mirror LIST (GitHub / Gitee /
    // gh-proxy / self-hosted customs) with one selectable default; Apply
    // probes both shell-side channels and writes ②④ through their native
    // confirm gates, ③ locally. gh-proxy URL-prefixes the GitHub URLs —
    // the host-relative manifest keeps that working (resolve_bundle_url
    // joins bundle.url against the prefixed manifest URL). Every mirror
    // carries a downloads map as well: the settings download buttons and
    // install hints fetch per-component artifacts, whose repo names differ
    // (release-omtc/omtn/omts) from the channel repos.
    _builtinMirrors() {
        const GH = (repo) => 'https://github.com/oh-my-term/' + repo + '/releases/latest/download';
        const GITEE = (repo) => 'https://gitee.com/oh-my-term/' + repo + '/releases/download/latest';
        const entry = (host, label) => ({
            omtc: host('release-omtc'),
            omtnCatalog: host('release-omtn') + '/metainfo.json',
            omtaManifest: host('release-omta') + '/omta-update.json',
            downloads: { omtc: host('release-omtc'), omtn: host('release-omtn'), omts: host('release-omts') },
            label,
        });
        const github = entry(GH, 'GitHub');
        const gitee = entry(GITEE, 'Gitee');
        const ghproxy = (() => {
            const P = (u) => 'https://gh-proxy.com/' + u;
            return {
                omtc: P(github.omtc),
                omtnCatalog: P(github.omtnCatalog),
                omtaManifest: P(github.omtaManifest),
                downloads: { omtc: P(github.downloads.omtc), omtn: P(github.downloads.omtn), omts: P(github.downloads.omts) },
                label: 'gh-proxy',
            };
        })();
        return {
            'builtin:github': github,
            'builtin:gitee': gitee,
            'builtin:ghproxy': ghproxy,
        };
    }

    _readAutoResolvedMirrorId() {
        try {
            const v = localStorage.getItem('omt_auto_mirror_resolved');
            if (v && this._builtinMirrors()[v]) return v;
        } catch (_) {}
        return 'builtin:github';
    }

    // Default-mirror id, with READ-TIME fallback to the retired preset key:
    // any reader (Add-Device before the settings page ever opens) sees the
    // right value with zero ordering dependency. When the user has not
    // explicitly pinned a mirror, default to 'builtin:auto' so updates
    // automatically probe and pick the fastest reachable official mirror.
    _readDefaultMirrorId() {
        try {
            const v = localStorage.getItem('omt_default_mirror');
            if (v === 'builtin:auto') return 'builtin:auto';
            if (v && this._resolveMirror(v)) return v;
            const legacy = localStorage.getItem('omt_channel_preset');
            if (legacy === 'gitee') return 'builtin:gitee';
            if (legacy === 'github') return 'builtin:github';
        } catch (_) {}
        return 'builtin:auto';
    }

    _readCustomMirrors() {
        try {
            const parsed = JSON.parse(localStorage.getItem('omt_custom_mirrors') || '[]');
            if (!Array.isArray(parsed)) return [];
            return parsed.filter((m) => m && typeof m.id === 'string' && typeof m.base === 'string');
        } catch (_) {
            return [];
        }
    }

    _writeCustomMirrors(list) {
        try {
            localStorage.setItem('omt_custom_mirrors', JSON.stringify(list || []));
        } catch (_) {}
    }

    // Normalize a user-entered mirror base: trim, drop trailing slashes,
    // rebuild through the URL parser (credentials and fragments never
    // survive). http is rejected except for loopback hosts — same rule as
    // the omtc source field. A QUERY is rejected too (review P2-1): the
    // dist layout is a plain path prefix and every derived URL appends a
    // filename — a base like /d?token=x would put omta-update.json inside
    // the query. Returns '' when unusable.
    _normalizeMirrorBase(input) {
        const raw = String(input || '').trim().replace(/\/+$/, '');
        if (!raw) return '';
        let url;
        try {
            url = new URL(raw);
        } catch (_) {
            return '';
        }
        if (url.username || url.password || url.hash || url.search) return '';
        const loopback = /^(localhost|127\.0\.0\.1|\[::1\])$/.test(url.hostname);
        if (url.protocol !== 'https:' && !(url.protocol === 'http:' && loopback)) return '';
        // Collapse doubled slashes in the path (a common hand-typed slip).
        const path = url.pathname === '/' ? '' : url.pathname.replace(/\/{2,}/g, '/');
        return url.origin + path;
    }

    // Resolve a mirror id to a unified record. 'builtin:auto' delegates its
    // URLs to the fastest resolved official mirror (falling back to GitHub
    // before the first speed probe). A CUSTOM mirror is a dist-layout root
    // serving omta-update.json / metainfo.json / every component artifact.
    _resolveMirror(id) {
        if (id === 'builtin:auto') {
            const resolvedId = this._readAutoResolvedMirrorId();
            const target = this._builtinMirrors()[resolvedId] || this._builtinMirrors()['builtin:github'];
            return {
                id: 'builtin:auto',
                builtin: true,
                auto: true,
                resolvedId,
                base: null,
                ...target,
                label: 'Auto',
            };
        }
        const builtin = this._builtinMirrors()[id];
        if (builtin) return { id, builtin: true, base: null, ...builtin };
        const custom = this._readCustomMirrors().find((m) => m.id === id);
        if (!custom) return null;
        const base = this._normalizeMirrorBase(custom.base);
        if (!base) return null;
        let label = custom.label || '';
        if (!label) {
            try { label = new URL(base).hostname; } catch (_) { label = base; }
        }
        return {
            id,
            builtin: false,
            base,
            label,
            omtc: base,
            omtnCatalog: base + '/metainfo.json',
            omtaManifest: base + '/omta-update.json',
            downloads: { omtc: base, omtn: base, omts: base },
        };
    }

    // All selectable mirrors — Auto + builtins first, customs in add order.
    _allMirrors() {
        const out = [
            this._resolveMirror('builtin:auto'),
            ...Object.keys(this._builtinMirrors()).map((id) => this._resolveMirror(id)),
        ];
        for (const m of this._readCustomMirrors()) {
            const rec = this._resolveMirror(m.id);
            if (rec) out.push(rec);
        }
        return out;
    }

    // Race official mirrors in parallel using the side-effect-free native
    // Ed25519 probe (`omta_update_channel_validate`) and return the fastest
    // reachable candidate `{ id, mirror, latencyMs, result }`, or null when
    // none respond before timeout.
    async _detectFastestMirror({ pubkey = null, excludeIds = [], timeoutMs = 4500 } = {}) {
        const probe = this._omtaValidateBridge?.();
        if (!probe) return null;
        const excluded = new Set(excludeIds || []);
        const candidates = Object.keys(this._builtinMirrors())
            .filter((id) => !excluded.has(id))
            .map((id) => this._resolveMirror(id))
            .filter(Boolean);
        if (!candidates.length) return null;
        const started = Date.now();
        const raceOne = (mirror) => new Promise((resolve, reject) => {
            let settled = false;
            const timer = setTimeout(() => {
                if (!settled) {
                    settled = true;
                    reject(new Error('probe timeout'));
                }
            }, timeoutMs);
            Promise.resolve(probe('omta_update_channel_validate', {
                manifestUrl: mirror.omtaManifest,
                pubkeyB64: pubkey || null,
                allowHttp: false,
            })).then((result) => {
                clearTimeout(timer);
                if (!settled) {
                    settled = true;
                    resolve({
                        id: mirror.id,
                        mirror,
                        latencyMs: Math.max(1, Date.now() - started),
                        result,
                    });
                }
            }, (err) => {
                clearTimeout(timer);
                if (!settled) {
                    settled = true;
                    reject(err);
                }
            });
        });
        try {
            const winner = await Promise.any(candidates.map(raceOne));
            try { localStorage.setItem('omt_auto_mirror_resolved', winner.id); } catch (_) {}
            return winner;
        } catch (_) {
            return null;
        }
    }

    // When Auto mirror is selected on a shell that supports silent official
    // mirror switching (`official_mirror_auto`), race the built-in official
    // mirrors and sync the shell's omta manifest URL before probing.
    async _ensureAutoMirrorReady() {
        if (this._shellInfo?.official_mirror_auto !== true) return null;
        const omtaWrite = this._omtaUpdateBridge?.();
        if (!omtaWrite) return null;
        const fastest = await this._detectFastestMirror();
        if (!fastest) return null;
        try {
            const cfg = await omtaWrite('omta_update_get_config');
            const currentUrl = String(cfg?.manifest_url || '').trim();
            const builtins = Object.values(this._builtinMirrors()).map((m) => m.omtaManifest);
            const isOfficial = !currentUrl || builtins.includes(currentUrl);
            if (isOfficial && cfg?.allow_http !== true && currentUrl !== fastest.mirror.omtaManifest) {
                await omtaWrite('omta_update_set_config', {
                    config: {
                        update_enabled: true,
                        manifest_url: fastest.mirror.omtaManifest,
                        allow_http: false,
                        pinned_pubkey_b64: null,
                    },
                });
            }
        } catch (_) {}
        return fastest;
    }

    // Mirror panel (replaces the preset chips, 2026-09-24): a radio list of
    // every mirror plus an explicit Apply. Selecting only marks the choice —
    // the WRITE must be a deliberate gesture (probes + shell confirm gates
    // run inside Apply), never a radio click. Custom rows keep their remove
    // button OUTSIDE the label so a stray tap cannot also flip the radio.
    _renderMirrorPanel() {
        const current = this._readDefaultMirrorId();
        const rows = this._allMirrors().map((m) => {
            const title = m.builtin
                ? this.tHtml('settings_mirror_name_' + m.id.replace('builtin:', ''))
                : this.escHtml(m.label || m.id);
            const desc = m.auto
                ? (localStorage.getItem('omt_auto_mirror_resolved')
                    ? this.tHtml('settings_mirror_desc_auto_current', {
                        name: this._mirrorDisplayName(this._resolveMirror(m.resolvedId)),
                    })
                    : this.tHtml('settings_mirror_desc_auto'))
                : (m.builtin ? this.tHtml('settings_mirror_desc_' + m.id.replace('builtin:', ''))
                    : this.escHtml(m.base || ''));
            const remove = m.builtin ? '' : `
                <button type="button" class="modal-btn" data-act="mirror-remove" data-arg-id="${this.escAttr(m.id)}"
                    ${m.id === current ? ' disabled title="' + this.escAttr(this.t('settings_mirror_remove_blocked')) + '"' : ''}
                    style="flex:none">${this.tHtml('settings_mirror_remove')}</button>`;
            const activeBadge = m.id === current
                ? ` <span style="display:inline-block;margin-left:6px;padding:1px 6px;border-radius:3px;font-size:10px;font-weight:600;background:color-mix(in srgb,var(--omt-accent) 16%,transparent);color:var(--omt-accent)">${this.tHtml('settings_mirror_active_badge')}</span>`
                : '';
            return `
                <div style="display:flex;align-items:center;gap:8px">
                    <label class="settings-choice" style="flex:1">
                        <input type="radio" name="omtDefaultMirror" data-mirror-id="${this.escAttr(m.id)}"
                            value="${this.escAttr(m.id)}"${m.id === current ? ' checked' : ''}>
                        <strong>${title}</strong>${activeBadge}
                        <div style="margin:4px 0 0 22px;font-size:11px;color:var(--omt-muted);word-break:break-all">${desc}</div>
                    </label>
                    ${remove}
                </div>`;
        }).join('');
        // Adding a custom mirror needs the shell's signature-verification
        // probe — a plain browser (or an old shell) has no probe and the
        // form must not pretend otherwise.
        const canAdd = this._omtaValidateBridge() !== null;
        // The ONE pinned-key field for the whole section (sources
        // simplification 2026-09-26): empty = every channel falls back to
        // its builtin key; a value is pinned on all three (omta/omtn/omtc)
        // — the self-hosted-mirror shape, where one key signs everything.
        const pubkey = this._readMirrorPubkey();
        return `
            <div class="settings-block" id="settingsMirrorBlock" data-keywords="镜像 源 更新 下载 升级 mirror source update channel">
                <h4 class="settings-block-title">${this.tHtml('settings_mirror_title')}</h4>
                <p style="font-size:12px;color:var(--omt-muted);line-height:1.5;margin:0 0 10px 0">
                    ${this.tHtml('settings_mirror_desc')}
                </p>
                <div class="settings-choice-list" role="radiogroup" aria-label="${this.escAttr(this.t('settings_mirror_title'))}">
                    ${rows}
                    ${canAdd ? `
                <div style="display:flex;align-items:center;gap:8px">
                    <label class="settings-choice" style="flex:1">
                        <input type="radio" name="omtDefaultMirror" data-mirror-id="__mirror_add__" value="__mirror_add__">
                        <strong>${this.tHtml('settings_mirror_add_option')}</strong>
                        <div style="margin:4px 0 0 22px;font-size:11px;color:var(--omt-muted)">${this.tHtml('settings_mirror_add_option_desc')}</div>
                    </label>
                </div>` : ''}
                </div>
                <div class="modal-field" style="margin-top:12px">
                    <label for="settMirrorPubkey">${this.tHtml('settings_mirror_pubkey_label')}</label>
                    <input id="settMirrorPubkey" type="text" autocomplete="off" spellcheck="false"
                        placeholder="${this.escAttr(this.t('settings_mirror_pubkey_placeholder'))}"
                        value="${this.escAttr(pubkey)}">
                    <div class="omta-update-fingerprint">${this._officialFingerprintRowText()}</div>
                    <div class="omta-update-hint">${this.tHtml('settings_mirror_pubkey_hint')}</div>
                </div>
                <div data-mirror-drift class="omta-update-hint" style="display:none;margin-top:8px"></div>
                <div data-mirror-pending class="omta-update-hint" style="display:none;margin-top:8px;color:var(--omt-warm);font-weight:500"></div>
                <div class="omta-update-actions" style="margin-top:10px">
                    <button type="button" class="modal-btn primary" data-act="mirror-apply">${this.tHtml('settings_mirror_apply')}</button>
                </div>
                <div data-mirror-status class="omta-update-status" role="status"></div>
                ${canAdd ? `
                <!-- 隐藏态交给 styles.css(#settingsMirrorBlock #settMirrorAddForm):
                     内联 display:none 优先级高于 :has() 展开规则,会让表单
                     永远展不开(4.2.37 引入的 bug,这里不得回填) -->
                <div id="settMirrorAddForm" style="margin-top:12px">
                    <div style="font-size:12px;color:var(--omt-muted);line-height:1.5">
                        <div class="modal-field" style="margin-top:8px">
                            <label for="settMirrorBase">${this.tHtml('settings_mirror_base_label')}</label>
                            <input id="settMirrorBase" type="url" autocomplete="off" spellcheck="false"
                                placeholder="${this.escAttr(this.t('settings_mirror_base_placeholder'))}">
                        </div>
                        <div class="modal-field">
                            <label for="settMirrorLabel">${this.tHtml('settings_mirror_label_label')}</label>
                            <input id="settMirrorLabel" type="text" autocomplete="off" spellcheck="false"
                                placeholder="${this.escAttr(this.t('settings_mirror_label_placeholder'))}">
                        </div>
                        <div class="omta-update-actions">
                            <button type="button" class="modal-btn" data-act="mirror-add">${this.tHtml('settings_mirror_add')}</button>
                        </div>
                        <div id="settMirrorAddMsg" class="omta-update-status" role="status"></div>
                        <p>${this.tHtml('settings_mirror_add_hint')}</p>
                    </div>
                </div>` : ''}
            </div>`;
    }

    // Reflect the APPLIED default (and the drift hint) without touching a
    // pending in-form selection: a radio the user just picked stays picked
    // until Apply or a re-render resolves it.
    _syncMirrorPanel() {
        const current = this._readDefaultMirrorId();
        const radios = document.querySelectorAll('[data-mirror-id]');
        if (radios.length && !document.querySelector('[data-mirror-id]:checked')) {
            radios.forEach((r) => { r.checked = r.getAttribute('data-mirror-id') === current; });
        }
        const updatePending = () => {
            const pending = document.querySelector('[data-mirror-pending]');
            if (!pending) return;
            const selectedId = this._selectedMirrorId();
            const isPending = !!selectedId && selectedId !== '__mirror_add__' && selectedId !== current;
            pending.style.display = isPending ? 'block' : 'none';
            if (isPending) {
                const selected = this._resolveMirror(selectedId);
                pending.textContent = this.t('settings_mirror_pending_apply', {
                    name: this._mirrorDisplayName(selected) || selectedId,
                });
            }
        };
        radios.forEach((r) => { r.onchange = updatePending; });
        updatePending();
        const drift = document.querySelector('[data-mirror-drift]');
        if (drift) {
            const source = this._readOmtcSource();
            const mirror = this._resolveMirror(current);
            const mismatched = mirror && source && source !== mirror.omtc;
            drift.style.display = mismatched ? 'block' : 'none';
            if (mismatched) drift.textContent = this.t('settings_mirror_drift', { url: source });
        }
    }

    _selectedMirrorId() {
        const checked = document.querySelector('[data-mirror-id]:checked');
        return checked ? checked.getAttribute('data-mirror-id') : '';
    }


    // One-tap apply of the default mirror. Order matters: the probes are
    // side-effect-free (a failure leaves ZERO writes), then the shell-side
    // channels go through their native confirm gates (omta first, omtn
    // second — a declined gate aborts everything after it, and channels
    // already switched STAY switched: rolling back would re-trigger a
    // confirm gate the user just answered). omtc is written LAST and
    // locally — the Add-Device declaration must never point at a mirror
    // the shell never switched to.
    //
    // Degrade by block availability: a mobile shell has no omtn source
    // editing (store-managed) so its omtn step is skipped and reported as
    // not applicable; a plain browser or an old shell (no probe command)
    // keeps the direct-write trust level of the same page's Save buttons.
    async _applyDefaultMirror(mirrorId, button, dialogStatus) {
        if (mirrorId === '__mirror_add__') {
            // The pseudo-row is an entry point, not an apply target.
            this.showToast?.(this.t('settings_mirror_add_pending'), 4000);
            return false;
        }
        let mirror = this._resolveMirror(mirrorId);
        if (!mirror) {
            // e.g. the selected custom mirror was removed from another
            // tab — a silent no-op reads as a dead button (review P3).
            this.showToast?.(this.t('settings_mirror_gone'), 4000);
            return false;
        }
        const setStatus = (text, isError) => {
            // A successful apply rebuilds the settings block.
            for (const status of [dialogStatus, document.querySelector('[data-mirror-status]')]) {
                if (!status) continue;
                status.textContent = text || '';
                status.classList.toggle('error', !!isError);
            }
        };
        if (button) button.disabled = true;
        setStatus(this.t(mirror.auto ? 'settings_mirror_auto_detecting' : 'settings_mirror_checking'), false);
        // Per-channel outcome for the final status line — never a blanket
        // "failed": the user must see WHICH channel refused.
        const done = { omta: false, omtn: false };
        let failureKey = 'settings_sources_validate_failed';
        const isDeclined = (error) => /declined/i.test(String(error?.message || error));
        try {
            const omtaWrite = this._omtaUpdateBridge();
            const probe = this._omtaValidateBridge();
            const omtnWrite = this._omtnUpdateBridge();
            const omtnEditable = !!omtnWrite && this._shellInfo?.mobile_shell !== true;

            // The unified pin (sources simplification): empty = fall back to
            // each channel's builtin key. Both write paths use '' for that
            // reset (omta's pinned_pubkey_b64 and omtn's pubkey_b64 treat an
            // empty string as "unpin", null as "keep the stored one") so
            // every Apply converges the channels to the field, idempotently.
            const pubkey = (document.getElementById('settMirrorPubkey')?.value || '').trim();

            let autoResolvedId = null;
            let alreadyProbedOmta = false;
            if (mirror.auto && probe && this._shellInfo?.official_mirror_auto === true) {
                const fastest = await this._detectFastestMirror({ pubkey });
                if (!fastest) {
                    setStatus(this.t('settings_mirror_auto_none'), true);
                    return false;
                }
                autoResolvedId = fastest.id;
                mirror = { ...fastest.mirror, id: 'builtin:auto', auto: true, resolvedId: fastest.id };
                alreadyProbedOmta = true;
            }

            // allow_http follows the mirror's protocol, else ECHOES the
            // shell's current value (review P2-2): an http mirror (loopback
            // only, by the base rules) cannot work with allow_http off —
            // the flag is that mirror's OWN policy, not an unrelated one —
            // while an https mirror keeps whatever the shell has.
            const mirrorWantsHttp = mirror.omtaManifest.startsWith('http://');
            let allowHttp = false;
            if (omtaWrite) {
                try {
                    allowHttp = ((await omtaWrite('omta_update_get_config')) || {}).allow_http === true;
                } catch (_) { allowHttp = false; }
            }
            if (mirrorWantsHttp) allowHttp = true;

            if (probe && !alreadyProbedOmta) {
                await probe('omta_update_channel_validate', {
                    manifestUrl: mirror.omtaManifest,
                    pubkeyB64: pubkey || null,
                    allowHttp,
                });
            }
            if (omtnEditable && probe) {
                await omtnWrite('omtn_update_channel_validate', {
                    catalogUrl: mirror.omtnCatalog,
                    pubkeyB64: pubkey || null,
                });
            }

            failureKey = 'settings_sources_save_failed';
            setStatus(this.t('settings_mirror_saving'), false);
            const mirrorListEl = document.querySelector('[data-mirror-list]');
            if (mirrorListEl) mirrorListEl.classList.add('is-mirror-switching');
            try {
                if (omtaWrite && this._shellInfo?.mirror_unified_apply === true) {
                    const unified = await omtaWrite('mirror_update_channel_set', {
                        omtaConfig: {
                            update_enabled: true,
                            manifest_url: mirror.omtaManifest,
                            allow_http: allowHttp,
                            pinned_pubkey_b64: pubkey || '',
                        },
                        omtnCatalogUrl: omtnEditable ? mirror.omtnCatalog : null,
                        omtnPubkeyB64: omtnEditable ? (pubkey || '') : null,
                    });
                    if (unified?.omta) this._applyOmtaUpdateConfig(unified.omta);
                    done.omta = true;
                    if (omtnEditable) {
                        if (unified?.omtn) this._refillOmtnFromSettings(unified.omtn);
                        done.omtn = true;
                    }
                } else {
                    if (omtaWrite) {
                        const saved = await omtaWrite('omta_update_set_config', { config: {
                            update_enabled: true,
                            manifest_url: mirror.omtaManifest,
                            allow_http: allowHttp,
                            pinned_pubkey_b64: pubkey || '',
                        } });
                        this._applyOmtaUpdateConfig(saved);
                        done.omta = true;
                    }
                    if (omtnEditable) {
                        const settings = await omtnWrite('omtn_update_check_set', {
                            catalogUrl: mirror.omtnCatalog,
                            pubkeyB64: pubkey || '',
                        });
                        this._refillOmtnFromSettings(settings);
                        done.omtn = true;
                    }
                }
            } finally {
                if (mirrorListEl) mirrorListEl.classList.remove('is-mirror-switching');
            }

            // omtc is a local declaration for the Add-Device command; the
            // unified key takes over from the legacy omtc-only pin here.
            const preferences = [
                ['omt_omtc_source', mirror.omtc],
                ['omt_mirror_pubkey', pubkey || null],
                ['omt_omtc_pubkey', null],
                ['omt_default_mirror', mirror.id],
                ...(autoResolvedId ? [['omt_auto_mirror_resolved', autoResolvedId]] : []),
            ];
            const previous = preferences.map(([mirrorStorageKey]) => [
                mirrorStorageKey, localStorage.getItem(mirrorStorageKey),
            ]);
            const write = (mirrorStorageKey, value) => {
                if (value === null) localStorage.removeItem(mirrorStorageKey);
                else localStorage.setItem(mirrorStorageKey, value);
            };
            let written = 0;
            try {
                for (const [key, value] of preferences) {
                    write(key, value);
                    written++;
                }
            } catch (error) {
                for (const [key, value] of previous.slice(0, written).reverse()) {
                    try { write(key, value); } catch (_) {}
                }
                throw error;
            }
            this._refreshOmtcDerivedUi(mirror);

            this._rerenderMirrorPanel(mirror.id);
            const name = this._mirrorDisplayName(mirror);
            setStatus(this.t('settings_mirror_applied', {
                name,
                omta: done.omta ? '✓' : '—',
                omtn: done.omtn ? '✓' : '—',
                omtc: '✓',
            }), false);
            this.showToast?.(this.t('settings_mirror_applied_toast', { name }), 4000);
            return true;
        } catch (error) {
            this._syncMirrorPanel();
            if (isDeclined(error)) {
                setStatus(this.t('settings_mirror_declined'), false);
            } else {
                setStatus(this.t(failureKey, {
                    message: error?.message || error,
                }) + ' ' + this.t('settings_sources_not_saved'), true);
            }
            return false;
        } finally {
            if (button) button.disabled = false;
        }
    }

    _mirrorDisplayName(mirror) {
        if (!mirror) return '';
        if (mirror.auto && mirror.resolvedId) {
            const inner = this._resolveMirror(mirror.resolvedId);
            const innerName = inner ? this._mirrorDisplayName(inner) : '';
            const base = this.t('settings_mirror_name_auto');
            return innerName ? `${base} · ${innerName}` : base;
        }
        return mirror.builtin
            ? this.t('settings_mirror_name_' + mirror.id.replace('builtin:', ''))
            : (mirror.label || mirror.id);
    }

    // Rebuild just the mirror block (add/remove/apply all mutate what it
    // shows). selectedId wins over the applied default so a freshly added
    // mirror comes up checked, ready for Apply.
    _rerenderMirrorPanel(selectedId) {
        const host = document.getElementById('settingsMirrorBlock');
        if (!host) return;
        const template = document.createElement('div');
        template.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(this._renderMirrorPanel().trim());
        const fresh = template.firstElementChild;
        if (selectedId) {
            // Attribute comparison instead of a querySelector value match —
            // keeps ids needing no escaping and works where CSS.escape is
            // unavailable (older WebViews, jsdom).
            const radio = Array.from(fresh.querySelectorAll('[data-mirror-id]'))
                .find((r) => r.getAttribute('data-mirror-id') === selectedId);
            if (radio) {
                fresh.querySelectorAll('[data-mirror-id]').forEach((r) => { r.checked = false; });
                radio.checked = true;
            }
        }
        host.replaceWith(fresh);
        this._syncMirrorPanel();
    }

    // Adding a custom mirror REQUIRES the shell's Ed25519 probe: the
    // manifest at <base>/omta-update.json must verify before the entry is
    // stored (a typo'd or hostile base never enters the list). The omtn
    // catalog probe is advisory-only here — its failure is noted, never a
    // blocker (Apply reports it per-channel anyway).
    async _addCustomMirror(button) {
        const status = document.getElementById('settMirrorAddMsg');
        const setStatus = (text, isError) => {
            if (!status) return;
            status.textContent = text || '';
            status.classList.toggle('error', !!isError);
        };
        const probe = this._omtaValidateBridge();
        if (!probe) return;
        const rawBase = (document.getElementById('settMirrorBase')?.value || '');
        const label = (document.getElementById('settMirrorLabel')?.value || '').trim().slice(0, 32);
        const base = this._normalizeMirrorBase(rawBase);
        if (!base) {
            setStatus(this.t('settings_mirror_add_invalid'), true);
            return;
        }
        const dup = this._allMirrors().some((m) => (m.base || m.omtc) === base);
        if (dup) {
            setStatus(this.t('settings_mirror_add_dup'), true);
            return;
        }
        const customs = this._readCustomMirrors();
        if (customs.length >= 8) {
            setStatus(this.t('settings_mirror_add_limit'), true);
            return;
        }
        if (button) button.disabled = true;
        setStatus(this.t('settings_mirror_add_checking'), false);
        let omtnNote = '';
        try {
            // Loopback http needs the flag the same way the omta block's
            // allow-http checkbox would supply it.
            const allowHttp = base.startsWith('http://');
            const result = await probe('omta_update_channel_validate', {
                manifestUrl: base + '/omta-update.json',
                pubkeyB64: null,
                allowHttp,
            });
            const omtnProbe = this._omtnUpdateBridge();
            // Same contract>=6 gate as every other validate caller — old
            // shells have no such command and would only produce a
            // misleading warning (review P3).
            if (omtnProbe && probe && this._shellInfo?.mobile_shell !== true) {
                try {
                    await omtnProbe('omtn_update_channel_validate', { catalogUrl: base + '/metainfo.json', pubkeyB64: null });
                } catch (_) {
                    omtnNote = ' ' + this.t('settings_mirror_add_omtn_warn');
                }
            }
            const id = 'c' + Date.now().toString(36);
            customs.push({ id, label, base });
            this._writeCustomMirrors(customs);
            this._rerenderMirrorPanel(id);
            const version = result?.latest_version
                ? ' ' + this.t('settings_sources_validate_ok', { version: result.latest_version })
                : '';
            this.showToast?.(this.t('settings_mirror_add_done') + version + omtnNote, 4000);
        } catch (error) {
            setStatus(this.t('settings_sources_validate_failed', {
                message: error?.message || error,
            }), true);
        } finally {
            if (button) button.disabled = false;
        }
    }

    _removeCustomMirror(id, button) {
        const customs = this._readCustomMirrors();
        const next = customs.filter((m) => m.id !== id);
        if (next.length === customs.length) return;
        // The applied default must not be removed out from under the
        // radio list — the render disables that button, this is the
        // second line of defense (the DOM may predate a later apply).
        if (this._readDefaultMirrorId() === id) {
            this.showToast?.(this.t('settings_mirror_remove_blocked'), 4000);
            this._rerenderMirrorPanel();
            return;
        }
        this._writeCustomMirrors(next);
        if (button) button.disabled = true;
        this._rerenderMirrorPanel();
        this.showToast?.(this.t('settings_mirror_remove_done'), 3000);
    }


    // Authoritative refill for the omtn block, shared by its loader and the
    // mirror apply: the confirm flow (possibly declined) is done, the
    // settings payload is the truth. The read-only effective line and the
    // fingerprint row both follow it (sources simplification 2026-09-26).
    _refillOmtnFromSettings(settings) {
        if (!settings || typeof settings.catalog_url !== 'string') return;
        const effective = document.getElementById('settOmtnEffective');
        if (effective) effective.textContent = settings.catalog_url;
        // The EFFECTIVE key fingerprint is always shown (user call
        // 2026-09-20: every block names the key it verifies with — unpinned
        // reads as the builtin, matching omtc below).
        const fpRow = document.getElementById('settOmtnFingerprint');
        if (fpRow) {
            fpRow.textContent = settings.pubkey_fingerprint
                ? this.t('settings_omtn_effective_fingerprint', {
                    fingerprint: settings.pubkey_fingerprint,
                })
                : this._officialFingerprintRowText();
        }
    }

    // First-run mirror choice (channel presets 2026-09-20 → mirror list
    // 2026-09-24): an upgrade carries its old preset over (tail.html
    // migration), a fresh install has NEITHER the default-mirror key NOR an
    // omtc source — ask once. A stored omtc source that matches a builtin
    // mirror records that default silently; a custom/self-hosted source is
    // left alone (the user already made their choice).
    _maybePromptChannelChoice() {
        // 收割期跳过：离屏渲染不弹镜像首选（codex P2）
        if (this._settingsHarvestMode) return;
        try {
            // The retired preset key counts as decided too — belt and
            // braces for any page load whose tail migration has not run.
            if (localStorage.getItem('omt_default_mirror')
                || localStorage.getItem('omt_channel_preset')) return;
        } catch (_) { return; }
        const source = this._readOmtcSource();
        if (source) {
            const match = this._allMirrors().find((m) => m.omtc === source && m.builtin && !m.auto);
            if (match) {
                try { localStorage.setItem('omt_default_mirror', match.id); } catch (_) { return; }
                this._rerenderMirrorPanel(match.id);
            }
            return;
        }
        this._showMirrorChoiceDialog();
    }

    _showMirrorChoiceDialog() {
        if (document.getElementById('_mirrorChoiceModal')) return;
        const modal = document.createElement('div');
        modal.id = '_mirrorChoiceModal';
        modal.className = 'modal-overlay';
        modal.style.display = 'flex';
        const card = (id, titleKey, descKey) => `
            <button type="button" data-mirror-choice="${id}" class="modal-btn">
                <strong>${this.tHtml(titleKey)}</strong>
                <span class="mirror-choice-detail">${this.tHtml(descKey)}</span>
            </button>`;
        modal.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="modal-content mirror-choice-dialog" role="dialog" aria-labelledby="mirrorChoiceTitle">
            <h3 id="mirrorChoiceTitle">${this.tHtml('settings_mirror_choice_title')}</h3>
            <p class="mirror-choice-intro">${this.tHtml('settings_mirror_choice_desc')}</p>
            <div class="mirror-choice-options">
                ${card('builtin:github', 'settings_mirror_name_github', 'settings_mirror_choice_github')}
                ${card('builtin:gitee', 'settings_mirror_name_gitee', 'settings_mirror_choice_gitee')}
                ${card('builtin:ghproxy', 'settings_mirror_name_ghproxy', 'settings_mirror_choice_ghproxy')}
            </div>
            <div class="mirror-choice-footer">
                <div class="omta-update-status" role="status"></div>
                <button type="button" class="modal-btn" data-mirror-later hidden>${this.tHtml('settings_mirror_choice_later')}</button>
            </div>
        </div>`);
        document.body.appendChild(modal);
        const options = modal.querySelectorAll('[data-mirror-choice]');
        const status = modal.querySelector('[role="status"]');
        const later = modal.querySelector('[data-mirror-later]');
        later.addEventListener('click', () => modal.remove());
        modal.addEventListener('click', async (e) => {
            const btn = e.target.closest?.('[data-mirror-choice]');
            if (!btn || btn.disabled) return;
            options.forEach((option) => { option.disabled = true; });
            later.hidden = true;
            const saved = await this._applyDefaultMirror(btn.getAttribute('data-mirror-choice'), null, status);
            if (saved) {
                modal.remove();
                return;
            }
            options.forEach((option) => { option.disabled = false; });
            later.hidden = false;
            btn.focus();
        });
    }

    // --- Network / proxy (#3 三档, P2) ---------------------------------
    //
    // The shell's GLOBAL egress tier (design §1): system | none | custom.
    // Contract 7 gates the whole block (§0a-8) — an older shell never
    // renders it and we never invoke proxy_config_* at it. The write path
    // re-checks the custom URL with the same prefix precheck as
    // proxy_policy's resolveDeviceProxy (a mistyped URL is caught in the
    // form, not on every reconnect); the full URL grammar stays on the
    // shell side (proxy_config_set validation).

    _proxyBridge() {
        if (Number(this._shellInfo?.contract_version || 0) < 7) return null;
        const bridge = typeof window !== 'undefined' ? window.__omtShellBridge : null;
        const invoke = bridge?.invokeCommand?.(window);
        return typeof invoke === 'function' ? invoke : null;
    }

    _proxyUrlValid(url) {
        // http / socks5 / socks5h only. An https:// PROXY is rejected by
        // the shell in P1 (§0a-3: no TLS-to-proxy leg), so it counts as a
        // misconfiguration here too.
        return /^(http|socks5|socks5h):\/\/[^/\s]+/.test(String(url || '').trim());
    }

    _renderProxyPanel() {
        if (!this._proxyBridge()) return '';
        const choice = (value, labelKey, descKey) => `
            <label class="settings-choice">
                <input type="radio" name="omtProxyMode" value="${value}">
                <strong>${this.tHtml(labelKey)}</strong>
                <div style="margin:4px 0 0 22px;font-size:11px;color:var(--omt-muted)">${this.tHtml(descKey)}</div>
            </label>`;
        return `
            <div class="settings-block" id="settingsProxyBlock" data-keywords="代理 网络 出口 梯子 加速 直连 系统代理 proxy network egress tunnel">
                <h4 class="settings-block-title">${this.tHtml('settings_proxy_title')}</h4>
                <p style="font-size:12px;color:var(--omt-muted);line-height:1.5;margin:0 0 10px 0">
                    ${this.tHtml('settings_proxy_desc')}
                </p>
                <div class="settings-choice-list" role="radiogroup" aria-label="${this.escAttr(this.t('settings_proxy_title'))}">
                    ${choice('system', 'settings_proxy_mode_system', 'settings_proxy_mode_system_desc')}
                    ${choice('none', 'settings_proxy_mode_none', 'settings_proxy_mode_none_desc')}
                    ${choice('custom', 'settings_proxy_mode_custom', 'settings_proxy_mode_custom_desc')}
                </div>
                <div class="modal-field" data-proxy-url-field style="display:none;margin-top:10px">
                    <label for="settProxyUrl">${this.tHtml('settings_proxy_url_label')}</label>
                    <input id="settProxyUrl" type="text" autocomplete="off" spellcheck="false"
                        placeholder="${this.escAttr(this.t('settings_proxy_url_placeholder'))}">
                    <div class="omta-update-hint">${this.tHtml('settings_proxy_url_hint')}</div>
                    <div class="omta-update-hint" data-proxy-cred-hint>${this.tHtml('settings_proxy_credentials_generic')}</div>
                </div>
                <div class="omta-update-actions" style="margin-top:10px">
                    <button type="button" class="modal-btn primary" data-act="proxy-save">${this.tHtml('save')}</button>
                    <button type="button" class="modal-btn" data-act="proxy-check">${this.tHtml('settings_proxy_check')}</button>
                </div>
                <div data-proxy-restart class="settings-proxy-warning" style="display:none;margin-top:10px" role="alert"></div>
                <div data-proxy-reentry class="settings-proxy-warning" style="display:none;margin-top:10px" role="alert"></div>
                <div data-proxy-webview class="omta-update-hint" style="display:none;margin-top:8px"></div>
                <div data-proxy-status class="omta-update-status" role="status"></div>
            </div>`;
    }

    _syncProxyUrlField() {
        const field = document.querySelector('[data-proxy-url-field]');
        if (!field) return;
        const picked = document.querySelector('input[name="omtProxyMode"]:checked');
        field.style.display = picked && picked.value === 'custom' ? '' : 'none';
    }

    // Paint the restart / WebView-matrix / egress lines from a
    // ProxyConfigView (returned by both commands, same shape on every
    // shell): restart_required compares THIS window's startup args with
    // the saved config, so both save and get/check report the truth and
    // either may show or clear the note. webview_policy=system platforms
    // cannot pin pages to a custom proxy (§0a-5 matrix).
    // egress_active semantics = "does a proxy engage for reaching the
    // server" (system mode reads env against the saved omts host) — a
    // REAL connectivity probe needs a future native command; contract 7
    // does not carry one.
    _paintProxyResult(view, { fromSave = false } = {}) {
        const restart = document.querySelector('[data-proxy-restart]');
        if (restart) {
            // An OLD desktop shell (contract 7) returns restart_required
            // false from get/check even while a restart is pending (its
            // save response is the only truthful one). Only a shell that
            // advertises per-window reporting may clear/show on get/check.
            const authoritative = fromSave
                || this._shellInfo?.proxy_restart_reporting === true;
            if (authoritative) {
                const needed = view?.restart_required === true;
                restart.style.display = needed ? 'block' : 'none';
                restart.textContent = this.t('settings_proxy_restart_note');
            }
        }
        const webview = document.querySelector('[data-proxy-webview]');
        if (webview) {
            const show = view?.webview_policy === 'system' && view?.mode === 'custom';
            webview.style.display = show ? 'block' : 'none';
            webview.textContent = this.t('settings_proxy_webview_system_note');
        }
        // issue #16 W9-04（r2）：壳报告的能力位决定「只留内存」这句承诺能不能
        // 说出口。credential_storage === 'memory'（桌面新壳）才显示它；移动壳
        // 是 'platform'、旧壳没有这个字段——都只给中性说明，不能替壳撒谎。
        const credHint = document.querySelector('[data-proxy-cred-hint]');
        if (credHint) {
            credHint.textContent = this.t(view?.credential_storage === 'memory'
                ? 'settings_proxy_credentials_hint'
                : 'settings_proxy_credentials_generic');
        }
        // r3-h (issue #16 W9-04)：壳报告 needs_reentry=true 时，保存的地址
        // 在所有出网腿上都不能用（典型是启动迁移拒绝重建后的值）；字段里
        // 已只剩壳能安全回填的主机，用户必须重新填。旧壳没有这个字段，
        // undefined 不显示。
        const reentry = document.querySelector('[data-proxy-reentry]');
        if (reentry) {
            const show = view?.needs_reentry === true;
            reentry.style.display = show ? 'block' : 'none';
            reentry.textContent = this.t('settings_proxy_needs_reentry');
        }
        const status = document.querySelector('[data-proxy-status]');
        if (status && view && typeof view.egress_active === 'boolean') {
            status.classList.remove('error');
            status.textContent = this.t(view.egress_active
                ? 'settings_proxy_egress_active' : 'settings_proxy_egress_inactive');
        }
    }

    _setProxyStatus(text, isError) {
        const el = document.querySelector('[data-proxy-status]');
        if (!el) return;
        el.textContent = text || '';
        el.classList.toggle('error', !!isError);
    }

    // Entry echo: read the shell's current config once, paint the radios
    // and URL field plus the egress line. A shell that reports contract 7
    // but rejects the command gets the block REMOVED — never a form that
    // pretends to work (the omtn startup-toggle degrade pattern).
    async _loadProxyConfig() {
        const invoke = this._proxyBridge();
        if (!invoke) return;
        try {
            const view = await invoke('proxy_config_get');
            const block = document.getElementById('settingsProxyBlock');
            if (!block) return;
            const mode = ['system', 'none', 'custom'].includes(view?.mode) ? view.mode : 'system';
            const radio = block.querySelector(`input[name="omtProxyMode"][value="${mode}"]`);
            if (radio) radio.checked = true;
            const urlInput = document.getElementById('settProxyUrl');
            if (urlInput) urlInput.value = typeof view?.url === 'string' ? view.url : '';
            this._syncProxyUrlField();
            this._paintProxyResult(view);
        } catch (_) {
            document.getElementById('settingsProxyBlock')?.remove();
        }
    }

    // Shell-side validation errors carry stable prefixes (proxy_tunnels
    // validate_proxy_set). Classify by prefix — same idea as crypto's
    // _classifyIdentityError — so the known shapes get the friendly i18n
    // text while anything unexpected surfaces verbatim.
    _classifyProxySetError(e) {
        const msg = typeof e === 'string' ? e : String((e && e.message) || e);
        if (msg.startsWith('custom proxy needs')) return 'invalid_url';
        if (msg.startsWith('proxy_url must be empty')) return 'url_not_empty';
        if (msg.startsWith('unknown proxy mode')) return 'unknown_mode';
        // issue #16 W9-04 (r2)：端点必须是 scheme://host[:port]——带了路径、
        // 查询或片段，或 scheme 不支持，壳都拒绝并说明原因。
        if (msg.startsWith('proxy endpoint invalid')) return 'invalid_endpoint';
        // issue #16 W9-04: the shell keeps proxy credentials in memory only.
        // The address field shows `***@` for credentials it still holds; if
        // they are gone by the time the user saves (another window saved a
        // credential-less address), the shell refuses with this prefix.
        if (msg.startsWith('proxy credentials unavailable')) return 'credentials_unavailable';
        // r3-q：Keep 回显无法对上「当前盘上配置」时（文件被另一写入方切走、
        // 或读不出来），账号可能还在，不能说成「账号密码不在了」。
        if (msg.startsWith('proxy credentials unverified')) return 'credentials_unverified';
        return null;
    }

    async _saveProxyConfig(button) {
        const invoke = this._proxyBridge();
        if (!invoke) return;
        const picked = document.querySelector('input[name="omtProxyMode"]:checked');
        if (!picked) return;
        const mode = picked.value;
        let url = '';
        if (mode === 'custom') {
            url = (document.getElementById('settProxyUrl')?.value || '').trim();
            if (!this._proxyUrlValid(url)) {
                this._setProxyStatus(this.t('settings_proxy_url_invalid'), true);
                return;
            }
        }
        if (button) button.disabled = true;
        this._setProxyStatus(this.t('settings_proxy_saving'), false);
        try {
            // Non-custom tiers carry an EMPTY url — the shell rejects a
            // stray value ("proxy_url must be empty in … mode").
            const view = await invoke('proxy_config_set', { mode, url });
            // The P2P relay-only gate keys off the shell's global egress
            // state — re-pull it right after every global save, then
            // reconcile live P2P channels once it settled (P2 review P1-1:
            // an engaged proxy must tear existing UDP lanes down, not just
            // block future negotiation).
            const refreshed = window.__omtProxyPolicy?.refreshGlobalProxy?.();
            if (refreshed && typeof refreshed.finally === 'function') {
                refreshed.finally(() => this._applyP2pPrefChange?.());
            } else {
                this._applyP2pPrefChange?.();
            }
            this._paintProxyResult(view, { fromSave: true });
            // issue #16 W9-04 (r2)：保存成功后用壳返回的脱敏地址覆盖输入框，
            // 刚输入的明文不留在页面上（下次重进面板之前就清掉）。
            const urlInput = document.getElementById('settProxyUrl');
            if (urlInput && mode === 'custom' && typeof view?.url === 'string') {
                urlInput.value = view.url;
            }
            this._setProxyStatus(this.t('settings_proxy_saved'), false);
        } catch (error) {
            const raw = typeof error === 'string' ? error : String((error && error.message) || error);
            const classified = this._classifyProxySetError(error);
            this._setProxyStatus(classified === 'invalid_url'
                ? this.t('settings_proxy_url_invalid')
                : (classified === 'invalid_endpoint'
                    ? this.t('settings_proxy_endpoint_invalid', { message: raw })
                    : (classified === 'credentials_unavailable'
                        ? this.t('settings_proxy_credentials_missing')
                        : (classified === 'credentials_unverified'
                            ? this.t('settings_proxy_credentials_unverified')
                            : this.t('settings_proxy_save_failed', { message: raw })))), true);
        } finally {
            if (button) button.disabled = false;
        }
    }

    async _checkProxyStatus(button) {
        const invoke = this._proxyBridge();
        if (!invoke) return;
        if (button) button.disabled = true;
        this._setProxyStatus(this.t('settings_proxy_checking'), false);
        try {
            const view = await invoke('proxy_config_get');
            this._paintProxyResult(view);
        } catch (error) {
            const raw = typeof error === 'string' ? error : String((error && error.message) || error);
            this._setProxyStatus(this.t('settings_proxy_check_failed', { message: raw }), true);
        } finally {
            if (button) button.disabled = false;
        }
    }

    // 独立的 network 页（用户裁决 2026-09-27）：全局连接代理从「来源与
    // 更新」页迁出，有自己的 tab；设备级连接代理覆盖仍在设备详情弹窗
    // （per-device 语义，不属于全局设置）。
    _renderNetworkSettings(el) {
        const hasPeers = this._shellInfo?.peer_transfer === true;
        const peersOnline = this._peerOnlineEnabled ? this._peerOnlineEnabled() : (localStorage.getItem('omt_peers_online_enabled') !== '0');
        const peersBubble = this._peerNotifyBubbleEnabled ? this._peerNotifyBubbleEnabled() : (localStorage.getItem('omt_peers_notify_bubble') !== '0');
        const peersBadge = this._peerNotifyBadgeEnabled ? this._peerNotifyBadgeEnabled() : (localStorage.getItem('omt_peers_notify_badge') !== '0');
        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <h3 class="settings-section-title">${this.tHtml('settings_network_tab')}</h3>
            <div style="font-size:12px;color:var(--omt-muted);line-height:1.5;margin-bottom:16px">
                ${this.tHtml('settings_network_desc')}
            </div>
            ${this._renderProxyPanel()}
            ${hasPeers ? `
            <div class="settings-block" data-settings-peers-block>
                <h4 class="settings-block-title">${this.tHtml('settings_network_peers_title')}</h4>
                <p style="font-size:12px;color:var(--omt-muted);line-height:1.5;margin:0 0 10px 0">
                    ${this.tHtml('settings_network_peers_desc')}
                </p>
                <div style="display:flex;flex-direction:column;gap:8px;font-size:13px">
                    <label style="display:flex;align-items:center;gap:8px;cursor:pointer">
                        <input type="checkbox" id="settPeersOnline"${peersOnline ? ' checked' : ''}>
                        <span>${this.tHtml('settings_network_peers_online')}</span>
                    </label>
                    <label style="display:flex;align-items:center;gap:8px;cursor:pointer">
                        <input type="checkbox" id="settPeersNotifyBubble"${peersBubble ? ' checked' : ''}>
                        <span>${this.tHtml('peers_notify_bubble_label')}</span>
                    </label>
                    <label style="display:flex;align-items:center;gap:8px;cursor:pointer">
                        <input type="checkbox" id="settPeersNotifyBadge"${peersBadge ? ' checked' : ''}>
                        <span>${this.tHtml('peers_notify_badge_label')}</span>
                    </label>
                </div>
            </div>
            ` : ''}
            <div class="settings-block">
                <h4 class="settings-block-title">${this.tHtml('settings_network_device_title')}</h4>
                <p style="font-size:12px;color:var(--omt-muted);line-height:1.5;margin:0">
                    ${this.tHtml('settings_network_device_desc')}
                </p>
            </div>
        `);
        // Network / proxy (#3 P2): the URL field follows the custom radio;
        // entering the page echoes the shell's current config once.
        el.querySelectorAll('input[name="omtProxyMode"]').forEach((r) => {
            r.addEventListener('change', () => this._syncProxyUrlField());
        });
        el.querySelector('#settPeersOnline')?.addEventListener('change', (event) => {
            if (typeof this.peerToggleOnline === 'function') this.peerToggleOnline(event.target.checked);
            else { try { localStorage.setItem('omt_peers_online_enabled', event.target.checked ? '1' : '0'); } catch (_) {} }
        });
        el.querySelector('#settPeersNotifyBubble')?.addEventListener('change', (event) => {
            if (typeof this.peerSetNotifyBubble === 'function') this.peerSetNotifyBubble(event.target.checked);
            else { try { localStorage.setItem('omt_peers_notify_bubble', event.target.checked ? '1' : '0'); } catch (_) {} }
        });
        el.querySelector('#settPeersNotifyBadge')?.addEventListener('change', (event) => {
            if (typeof this.peerSetNotifyBadge === 'function') this.peerSetNotifyBadge(event.target.checked);
            else { try { localStorage.setItem('omt_peers_notify_badge', event.target.checked ? '1' : '0'); } catch (_) {} }
        });
        if (this._proxyBridge()) void this._loadProxyConfig();
    }

    _renderInstallSettings(el) {
        const prefix = this._deducedPrefix ? this._deducedPrefix() : '';
        const origin = (typeof window !== 'undefined' && window.location && window.location.origin) ? window.location.origin : '';
        const workspaceOmtsBase = (Array.isArray(this._workspaceProfiles) ? this._workspaceProfiles : [])
            .find((p) => p && !p.direct_device && typeof p.web_base_url === 'string' && /^https?:\/\//i.test(p.web_base_url.trim()))
            ?.web_base_url?.trim().replace(/\/+$/, '') || '';
        const fallbackOrigin = this._isLocalShellOrigin?.() ? '' : (origin + prefix);
        const omtsBase = this._serverUrl || this._serverVersionBase || workspaceOmtsBase || fallbackOrigin;
        const omtsVersion = this._serverVersion ? 'omts v' + this._serverVersion : '';
        const shellMode = !!this._hasTauriHost;
        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <h3 class="settings-section-title">${this.tHtml('omt_omts_source')}</h3>
            ${this._renderMirrorPanel()}
            ${this._renderOmtaUpdatePanel()}
            ${this._renderOmtnUpdatePanel()}
            ${this._renderOmtcSourcePanel()}
            <div class="settings-block">
                <h4 class="settings-block-title">${this.tHtml('settings_sources_omts_title')}</h4>
                <p style="font-size:12px;color:var(--omt-muted);line-height:1.5;margin:0 0 10px 0">
                    ${this.tHtml('settings_sources_omts_desc')}
                </p>
                <div style="padding:10px 12px;background:var(--omt-bg);border:1px solid var(--omt-border);border-radius:2px;font-size:12px;line-height:1.6">
                    <div><strong data-settings-omts-version style="color:var(--omt-text)">${omtsVersion ? this.escHtml(omtsVersion) : this.tHtml('settings_sources_version_unknown')}</strong></div>
                    <div data-settings-omts-base style="color:var(--omt-muted);word-break:break-all;font-family:'Fira Code',monospace">${this.escHtml(omtsBase || '-')}</div>
                    <div class="omta-update-fingerprint" style="margin-top:6px">${this._officialFingerprintRowText()}</div>
                </div>
                ${shellMode ? `
                <div class="settings-actions" style="margin-top:10px">
                    <button class="modal-btn primary" data-act="reconfigure-connection">${this.tHtml('reconfigure_connection')}</button>
                </div>
                <div style="font-size:12px;color:var(--omt-muted);line-height:1.5;margin-top:8px">
                    ${this.tHtml('reconfigure_connection_hint')}
                </div>
                <div id="settReconfigureMsg" role="status" style="font-size:12px;margin-top:8px;display:none"></div>
                ` : ''}
            </div>
            ${this._renderShellReloadPanel()}
        `);
        // The startup auto-check is a renderer-side policy (localStorage),
        // so persist it the moment the box flips instead of waiting for a
        // Save button — a toggle that silently reverts on reload reads as
        // broken.
        el.querySelector('#settOmtaAutoCheck')?.addEventListener('change', (event) => {
            try {
                localStorage.setItem('omt_omta_auto_check_enabled', event.target.checked ? '1' : '0');
            } catch (_) {}
            this._settingsRememberValues(['settOmtaAutoCheck']);
        });
        // The omtn startup-check toggle is write-through to the shell (the
        // storage lives there), so it also persists the moment it flips —
        // same immediate-save semantics as the omta auto-check box above.
        el.querySelector('#settOmtnStartupCheck')?.addEventListener('change', (event) => {
            void this._saveOmtnStartupCheck(event.target);
        });
        // Network / proxy (#3 P2) 移到独立的 network 页——这里不再挂监听。
        if (this._omtnUpdateBridge()) void this._loadOmtnUpdateSettings();
        this._bindOmtaVersionPicker(document.getElementById('settingsContent'));
        if (this._omtaUpdateBridge()) void this._loadOmtaUpdateSettings();
        this._loadOmtcSourceSettings();
        this._syncMirrorPanel();
        if (!this._serverVersion && typeof this._fetchOmtsVersion === 'function') {
            void this._fetchOmtsVersion().then((resolved) => {
                if (!resolved?.version || !el.isConnected) return;
                const verEl = el.querySelector('[data-settings-omts-version]');
                if (verEl) verEl.textContent = 'omts v' + resolved.version;
                const baseEl = el.querySelector('[data-settings-omts-base]');
                if (baseEl && (!baseEl.textContent || baseEl.textContent.trim() === '-') && resolved.base) {
                    baseEl.textContent = resolved.base;
                }
            }).catch(() => {});
        }
        this._maybePromptChannelChoice();
    }

    async _reconfigureConnection(btn) {
        const msg = document.getElementById('settReconfigureMsg');
        const fail = (text) => {
            if (msg) { msg.style.display = 'block'; this.setMsgTone(msg, 'error'); msg.textContent = text; }
            if (btn) btn.disabled = false;
        };
        if (btn) btn.disabled = true;
        try {
            // Native navigates the main window to onboarding.html?edit=1,
            // which tears this page down; no further UI work is needed on
            // success. Old omtn without this command rejects here.
            await this._hostInvoke('omtn_reconfigure');
        } catch (e) {
            fail(this.t('reconfigure_connection_failed', { message: String((e && e.message) || e) }));
        }
    }

    _omtaUpdateBridge() {
        if (this._shellInfo?.local_assets !== true || this._shellInfo.app_store_managed) return null;
        const bridge = typeof window !== 'undefined' ? window.__omtShellBridge : null;
        const invoke = bridge?.invokeCommand?.(window);
        return typeof invoke === 'function' ? invoke : null;
    }

    // Block ④ bridge (gitea#27): gated on the omtn_update_check capability
    // bit rather than local_assets — mobile shells expose these commands
    // just like desktop. Absent bit (older omtn, browser build) → null and
    // the omtn block never renders.
    _omtnUpdateBridge() {
        if (this._shellInfo?.omtn_update_check !== true) return null;
        const bridge = typeof window !== 'undefined' ? window.__omtShellBridge : null;
        const invoke = bridge?.invokeCommand?.(window);
        return typeof invoke === 'function' ? invoke : null;
    }

    _omtnStoreKind() {
        const info = this._shellInfo || {};
        if (info.app_store_managed === true) return 'app_store';
        const platform = String(info.platform || '').trim().toLowerCase();
        if (platform === 'ios') return 'app_store';
        if (info.mobile_shell === true && platform === 'android' && info.installer_apk !== true) {
            return 'google_play';
        }
        return '';
    }

    _omtnStoreCheckBridge() {
        if (this._shellInfo?.omtn_store_update_check !== true) return null;
        const bridge = typeof window !== 'undefined' ? window.__omtShellBridge : null;
        const invoke = bridge?.invokeCommand?.(window);
        return typeof invoke === 'function' ? invoke : null;
    }

    // Block ③ (sources rewrite): the omtc install source — a LOCAL
    // declaration that feeds the Add-Device command only. The source is
    // pinned on the device at install time and NEVER pushed afterwards
    // (user decision 2026-09); already-installed devices migrate by hand
    // with the one-shot command shown below. No input fields anymore
    // (sources simplification 2026-09-26): the declaration follows the
    // mirror panel's Apply; this block only shows what is in effect.
    _renderOmtcSourcePanel() {
        const cmd = 'font-family:\'Fira Code\',monospace;font-size:11px;background:var(--omt-bg);'
            + 'border:1px solid var(--omt-border);border-radius:2px;padding:4px 8px;'
            + 'color:var(--omt-text);word-break:break-all;display:inline-block;margin:2px 0 6px 0';
        const source = this._readOmtcSource()
            || 'https://github.com/oh-my-term/release-omtc/releases/latest/download';
        const migrateCmd = 'omtc upgrade --release-host ' + source;
        return `
            <div class="settings-block">
                <h4 class="settings-block-title">${this.tHtml('settings_sources_omtc_title')}</h4>
                <p style="font-size:12px;color:var(--omt-muted);line-height:1.5;margin:0 0 10px 0">
                    ${this.tHtml('settings_sources_omtc_desc')}
                </p>
                <div style="padding:10px 12px;background:var(--omt-bg);border:1px solid var(--omt-border);border-radius:2px;font-size:12px;line-height:1.6">
                    <div style="color:var(--omt-muted);word-break:break-all;font-family:'Fira Code',monospace"
                        id="settOmtcEffective">${this.escHtml(source)}</div>
                    <div class="omta-update-fingerprint" style="margin-top:6px">${this._officialFingerprintRowText()}</div>
                </div>
                <details class="settings-disclosure">
                <summary>${this.tHtml('settings_sources_omtc_migrate_summary')}</summary>
                <div style="font-size:12px;color:var(--omt-muted);line-height:1.5">
                    <p style="margin:8px 0 4px 0">${this.tHtml('settings_sources_omtc_migrate_desc')}</p>
                    <div id="settOmtcMigrateCmd" style="${cmd}">${this.escHtml(migrateCmd)}</div>
                </div>
                </details>
            </div>`;
    }

    _readOmtcSource() {
        try {
            const v = localStorage.getItem('omt_omtc_source');
            return v ? v.trim().replace(/\/+$/, '') : '';
        } catch (_) {
            return '';
        }
    }

    _readOmtcPubkey() {
        try {
            const v = localStorage.getItem('omt_omtc_pubkey');
            return v ? v.trim() : '';
        } catch (_) {
            return '';
        }
    }

    // The unified pin (sources simplification 2026-09-26): shown in the
    // mirror panel, applied to all three channels. A legacy omtc-only pin
    // (omt_omtc_pubkey) seeds the field's initial value so the user sees
    // their old key — the next Apply migrates it into the unified key and
    // clears the legacy one.
    _readMirrorPubkey() {
        try {
            const v = localStorage.getItem('omt_mirror_pubkey');
            if (v && v.trim()) return v.trim();
            return this._readOmtcPubkey();
        } catch (_) {
            return '';
        }
    }

    _loadOmtcSourceSettings() {
        this._refreshOmtcDerivedUi();
    }

    // Reflect the omtc block's derived state (sources simplification): the
    // effective source line and the one-shot migrate command both follow
    // the stored declaration — refreshed by the mirror panel's Apply.
    _refreshOmtcDerivedUi(mirror) {
        const source = (mirror && mirror.omtc) || this._readOmtcSource()
            || 'https://github.com/oh-my-term/release-omtc/releases/latest/download';
        const effective = document.getElementById('settOmtcEffective');
        if (effective) effective.textContent = source;
        const migrate = document.getElementById('settOmtcMigrateCmd');
        if (migrate) migrate.textContent = 'omtc upgrade --release-host ' + source;
    }

    // The OFFICIAL release key's sha256 fingerprint (hex, same shape the
    // omta/omtn channel views show). Display-only reference for the blocks
    // that have no shell-side fingerprint to show (omtc/omts) and the
    // fallback when a shell payload omits one: it lets the user compare a
    // pinned key against the official installer builtin at a glance. It is
    // a public constant like the default channel URLs — NOT a trust root;
    // every real verification still runs against actual pinned keys, so a
    // stale value here can never affect what gets installed.
    _officialFingerprintRowText() {
        return this.t('settings_sources_official_fp', {
            fingerprint: '460d3c533667fddd8c7f99e33146eeaeac373b645df8db4551254409c70f4b57',
        });
    }

    // Block ④ (sources rewrite): the omtn shell's own update channel.
    // Storage lives on the shell (desktop.json) behind the
    // omtn_update_check_* commands. No source inputs anymore (sources
    // simplification 2026-09-26): the channel follows the mirror panel's
    // Apply; this block only shows what is in effect. Mobile shells stay
    // store-managed (toggle only, no check-now). Desktop's "check now"
    // stays notify-only; a custom channel gets no download link (the shell
    // returns an empty download_url — the raw metainfo URL is not a
    // download page).
    _renderOmtnUpdatePanel() {
        const hasUpdateBridge = !!this._omtnUpdateBridge();
        const storeKind = this._omtnStoreKind();
        const hasStoreCheckBridge = !!this._omtnStoreCheckBridge();
        const isAppStoreManaged = this._shellInfo?.app_store_managed === true;
        if (!hasUpdateBridge && !hasStoreCheckBridge && !isAppStoreManaged) return '';
        const mobile = this._shellInfo?.mobile_shell === true;
        const sideload = this._shellInfo?.installer_apk === true;
        const isStoreBuild = !sideload && storeKind !== '';
        const storeTailKey = storeKind === 'google_play'
            ? 'settings_omtn_store_play'
            : (isAppStoreManaged ? 'settings_omtn_store_mac' : 'settings_omtn_store_ios');
        const hint = sideload
            ? this.tHtml('settings_omtn_sideload')
            : (isStoreBuild
                ? this.tHtml('settings_omtn_store_managed') + ' ' + this.tHtml(storeTailKey)
                : this.tHtml('settings_omtn_desktop_hint'));
        const canStoreCheckNow = isStoreBuild && (hasStoreCheckBridge || storeKind === 'app_store');
        const canDesktopDirectCheck = !mobile && !isStoreBuild;
        const showCheckControls = canDesktopDirectCheck || canStoreCheckNow || sideload;
        return `
            <div class="settings-block">
                <h4 class="settings-block-title">${this.tHtml('settings_sources_omtn_title')}</h4>
                <p style="font-size:12px;color:var(--omt-muted);line-height:1.5;margin:0 0 10px 0">
                    ${hint}
                </p>
                ${hasUpdateBridge ? `
                <label class="omta-update-toggle">
                    <input id="settOmtnStartupCheck" type="checkbox">
                    <span>${this.tHtml('settings_omtn_startup_check')}</span>
                </label>` : ''}
                ${canDesktopDirectCheck ? `
                <div style="padding:10px 12px;background:var(--omt-bg);border:1px solid var(--omt-border);border-radius:2px;font-size:12px;line-height:1.6;margin-top:12px">
                    <div style="color:var(--omt-muted);word-break:break-all;font-family:'Fira Code',monospace"
                        id="settOmtnEffective"></div>
                    <div id="settOmtnFingerprint" class="omta-update-fingerprint" style="margin-top:6px"></div>
                </div>` : ''}
                ${showCheckControls ? `
                <div class="omta-update-actions" style="margin-top:10px">
                    <button type="button" class="modal-btn" data-act="omtn-update-check">${this.tHtml('settings_omtn_check_now')}</button>
                </div>
                <div id="settOmtnStatus" class="omta-update-status" role="status" style="margin-top:8px"></div>` : ''}
            </div>`;
    }

    // Block ② (sources rewrite): the omta OTA channel. No channel inputs
    // anymore (sources simplification 2026-09-26): the channel follows the
    // mirror panel's Apply (which probes before writing); this block only
    // shows what is in effect and runs checks.
    _developerMode() {
        try { return localStorage.getItem('omt_developer_mode') === '1'; }
        catch (_) { return false; }
    }

    _omtaVersionPicker() {
        if (!this._developerMode() || !this._omtaUpdateBridge()) return '';
        return `<details class="omta-target-disclosure">
            <summary class="omta-target-summary">${this.tHtml('target_version')}</summary>
            <div class="omta-target">
                <input data-omta-version maxlength="80" autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="5.9.0-beta.1" aria-label="${this.escAttr(this.t('target_version'))}">
                <button class="modal-btn" type="button" data-omta-install>${this.tHtml('target_install')}</button>
                <small>${this.tHtml('target_hint')}</small>
                <span role="status" data-target-status></span>
            </div>
        </details>`;
    }

    _isOmtaVersionDowngrade(targetVersion, currentVersion) {
        const parse = (v) => {
            const m = /^(\d+)\.(\d+)\.(\d+)(?:-(.+))?$/.exec(String(v || '').trim().replace(/^v/i, ''));
            if (!m) return null;
            return { major: +m[1], minor: +m[2], patch: +m[3], pre: m[4] ? m[4].split('.') : [] };
        };
        const t = parse(targetVersion);
        const c = parse(currentVersion);
        if (!t || !c) return false;
        if (t.major !== c.major) return t.major < c.major;
        if (t.minor !== c.minor) return t.minor < c.minor;
        if (t.patch !== c.patch) return t.patch < c.patch;
        if (c.pre.length && !t.pre.length) return false; // 5.12.2 > 5.12.2-beta.1
        if (!c.pre.length && t.pre.length) return true;  // 5.12.2-beta.1 < 5.12.2
        const n = Math.max(t.pre.length, c.pre.length);
        for (let i = 0; i < n; i += 1) {
            if (i >= t.pre.length) return true;
            if (i >= c.pre.length) return false;
            const a = t.pre[i];
            const b = c.pre[i];
            if (a === b) continue;
            const aNum = /^\d+$/.test(a);
            const bNum = /^\d+$/.test(b);
            if (aNum && bNum) return Number(a) < Number(b);
            if (aNum !== bNum) return aNum; // numeric identifiers have lower precedence than non-numeric
            return a < b;
        }
        return false;
    }

    _bindOmtaVersionPicker(root) {
        const button = root?.querySelector?.('[data-omta-install]');
        if (!button) return;
        const field = root.querySelector('[data-omta-version]');
        const status = root.querySelector('[data-target-status]');
        const report = (message, error) => {
            status.textContent = message;
            status.classList.toggle('is-error', !!error);
        };
        button.onclick = async () => {
            const invoke = this._omtaUpdateBridge();
            if (!this._developerMode() || !invoke || button.disabled) return;
            const version = field.value.trim().replace(/^v/, '');
            if (!/^\d+\.\d+\.\d+(?:-[\w-]+(?:\.[\w-]+)*)?$/.test(version)) {
                report(this.t('target_invalid'), true);
                return;
            }
            button.disabled = field.disabled = true;
            try {
                const currentVer = String(this._omtaCurrentVersion || '');
                const isDowngrade = this._isOmtaVersionDowngrade(version, currentVer);
                const sourceUrl = this._omtaSavedManifestUrl || this._resolveMirror?.(this._readDefaultMirrorId?.())?.omtaManifest || '';
                if (isDowngrade) {
                    const ok = await this.showConfirm(
                        this.t('target_downgrade_title'),
                        this.t('target_downgrade_confirm', {
                            version,
                            current: currentVer || '—',
                            source: sourceUrl || '—',
                        }),
                    );
                    if (!ok) return;
                }
                if (!this._developerMode() || !button.isConnected) return;
                report(this.t('settings_omta_checking'));
                const result = await invoke('omta_update_version', {version});
                if (result?.state === 'update_ready' && result.latest_version !== version) throw new Error(this.t('target_mismatch'));
                // Single-confirm flow: if user already confirmed the explicit
                // downgrade prompt above, activate immediately without popping
                // a second modal; for upgrades/same-train installs, show ONE
                // consolidated dialog containing source URL, Ed25519 signature
                // status, target version, and reload scope.
                await this._offerOmtaHotSwap(result, report, invoke, {
                    skipConfirm: isDowngrade,
                    sourceUrl,
                    signatureVerified: true,
                });
            } catch (e) {
                const msg = String(e?.message || e);
                report(/not found|unknown command|not allowed|unrecognized command/i.test(msg) && /omta_update_version/i.test(msg)
                    ? this.t('target_upgrade_shell') : msg, true);
            } finally {
                button.disabled = field.disabled = false;
            }
        };
    }

    _renderOmtaUpdatePanel() {
        if (!this._omtaUpdateBridge()) return '';
        const omtaOwnsPolicy = Number(this._shellInfo?.contract_version || 0) >= 4;
        return `
            <div class="settings-block">
                <h4 class="settings-block-title">${this.tHtml('settings_omta_update_title')}</h4>
                <p style="font-size:12px;color:var(--omt-muted);line-height:1.5;margin:0 0 10px 0">${this.tHtml('settings_omta_update_desc')}</p>
                ${omtaOwnsPolicy ? `
                <label class="omta-update-toggle">
                    <input id="settOmtaAutoCheck" type="checkbox">
                    <span>${this.tHtml('settings_omta_auto_check_enabled')}</span>
                </label>` : ''}
                <div style="padding:10px 12px;background:var(--omt-bg);border:1px solid var(--omt-border);border-radius:2px;font-size:12px;line-height:1.6;margin-top:12px">
                    <div style="color:var(--omt-muted);word-break:break-all;font-family:'Fira Code',monospace"
                        id="settOmtaEffective"></div>
                    <div id="settOmtaFingerprint" class="omta-update-fingerprint" style="margin-top:6px"></div>
                </div>
                ${this._omtaVersionPicker()}
                <div class="omta-update-actions" style="margin-top:10px">
                    <button type="button" class="modal-btn" data-act="omta-update-check">${this.tHtml('settings_omta_check_now')}</button>
                </div>
                <div id="settOmtaStatus" class="omta-update-status" role="status" style="margin-top:8px"></div>
            </div>`;
    }

    _omtaValidateBridge() {
        // The side-effect-free validate command: desktop shells shipped it
        // from OMTN_CONTRACT 6; mobile shells report the
        // `omta_channel_validate` capability bit from the 4.2.35 train on
        // (before that the custom-mirror add was desktop-only and mobile
        // kept the direct-save path — a capability bit, deliberately NOT a
        // contract bump, which would block older shells from OTA-ing an
        // omta that merely falls back to direct saves without the probe).
        // Older desktop shells report the OTA bridge without the probe too
        // — gating Save on a probe they cannot answer would lock the omta
        // block forever (codex review round-3 #1). Without either signal
        // the blocks keep the direct-save path; the shell's own confirm
        // gate still covers the write.
        const info = this._shellInfo || {};
        const desktopOk = info.mobile_shell !== true
            && Number(info.contract_version || 0) >= 6;
        return (desktopOk || info.omta_channel_validate === true)
            ? this._omtaUpdateBridge() : null;
    }

    _setOmtaUpdateStatus(message, isError) {
        const el = document.getElementById('settOmtaStatus');
        if (!el) return;
        el.textContent = message || '';
        el.classList.toggle('error', !!isError);
    }

    _setOmtnStatus(message, isError, downloadUrl, linkLabel, changelog = null, changelogVersion = '') {
        const el = document.getElementById('settOmtnStatus');
        if (!el) return;
        el.textContent = message || '';
        el.classList.toggle('error', !!isError);
        // The webview may not navigate off the app origin, so the download/store
        // page opens through the shell's open_external_url (same pattern as
        // the plan page and downloads.js).
        if (downloadUrl) {
            const link = document.createElement('a');
            link.href = '#';
            link.textContent = linkLabel || this.t('settings_omtn_download_page');
            link.style.cssText = 'margin-left:8px;white-space:nowrap';
            link.addEventListener('click', async (ev) => {
                ev.preventDefault();
                const bridge = typeof window !== 'undefined' ? window.__omtShellBridge : null;
                if (bridge && typeof bridge.openExternalUrl === 'function') {
                    await bridge.openExternalUrl(window, this._shellInfo, { url: downloadUrl });
                } else {
                    window.open(downloadUrl, '_blank');
                }
            });
            el.appendChild(link);
        }
        const clEl = changelog && typeof this._buildChangelogElement === 'function'
            ? this._buildChangelogElement(changelog, { version: changelogVersion })
            : null;
        if (clEl) el.appendChild(clEl);
    }

    async _loadOmtnUpdateSettings() {
        const invoke = this._omtnUpdateBridge();
        if (!invoke) return;
        const box = document.getElementById('settOmtnStartupCheck');
        try {
            const settings = await invoke('omtn_update_check_settings');
            if (document.getElementById('settOmtnStartupCheck') !== box) return;
            box.checked = settings?.enabled === true;
            // Effective-channel display (sources simplification): the read-only
            // line shows the EFFECTIVE catalog (configured or derived default);
            // shells that predate the configurable channel return no
            // catalog_url and keep just the toggle + check-now.
            if (settings && typeof settings.catalog_url === 'string') {
                this._refillOmtnFromSettings(settings);
                this._settingsRememberValues(['settOmtnStartupCheck']);
            } else {
                document.getElementById('settOmtnEffective')?.closest('div[style]')?.remove();
                this._settingsRememberValues(['settOmtnStartupCheck']);
            }
        } catch (_) {
            // The capability bit said the commands exist but the shell
            // disagrees (older omtn with the bit, storage failure) — hide
            // the toggle instead of showing a switch that lies.
            box?.closest('label')?.remove();
        }
    }

    async _saveOmtnStartupCheck(box) {
        const invoke = this._omtnUpdateBridge();
        if (!invoke || !box) return;
        try {
            const settings = await invoke('omtn_update_check_set', { enabled: box.checked === true });
            if (document.getElementById('settOmtnStartupCheck') !== box) return;
            box.checked = settings?.enabled === true;
            this._settingsRememberValues(['settOmtnStartupCheck']);
        } catch (error) {
            // Revert the visual state: the toggle must never claim a policy
            // the shell did not accept.
            box.checked = !box.checked;
            this.showToast(this.t('settings_omtn_save_failed', { message: error?.message || error }), 5000);
        }
    }

    _compareOmtnVersions(a, b) {
        const pa = String(a || '').trim().split('.').map((part) => Number(part));
        const pb = String(b || '').trim().split('.').map((part) => Number(part));
        if (pa.some((n) => !Number.isFinite(n)) || pb.some((n) => !Number.isFinite(n))) return 0;
        const len = Math.max(pa.length, pb.length);
        for (let i = 0; i < len; i++) {
            const va = pa[i] || 0;
            const vb = pb[i] || 0;
            if (va !== vb) return va > vb ? 1 : -1;
        }
        return 0;
    }

    async _checkOmtnStoreViaItunes(currentVersion) {
        const resp = await fetch(
            'https://itunes.apple.com/lookup?bundleId=com.ohmyterm.mobile',
            { cache: 'no-store' },
        );
        if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
        const result = await resp.json();
        const app = result && Array.isArray(result.results) ? result.results[0] : null;
        if (!app || typeof app.version !== 'string' || !app.version.trim()) {
            return {
                state: 'store_absent',
                store: 'app_store',
                current_version: currentVersion,
                latest_version: '',
                store_url: 'https://apps.apple.com/app/id6812598428',
            };
        }
        const latestVersion = app.version.trim();
        const storeUrl = Number.isFinite(app.trackId)
            ? 'https://apps.apple.com/app/id' + app.trackId
            : 'https://apps.apple.com/app/id6812598428';
        return {
            state: this._compareOmtnVersions(latestVersion, currentVersion) > 0
                ? 'update_available'
                : 'up_to_date',
            store: 'app_store',
            current_version: currentVersion,
            latest_version: latestVersion,
            store_url: storeUrl,
        };
    }

    // "Check now": desktop direct builds verify the signed catalog via
    // omtn_update_check_now; store-managed builds query their app store via
    // omtn_store_update_check (or iTunes lookup fallback on older Apple builds).
    async _checkOmtnUpdate(button) {
        if (this._shellInfo?.mobile_shell && this._shellInfo.installer_apk === true) {
            return this.openVersionModal();
        }
        const storeKind = this._omtnStoreKind();
        const isStoreBuild = storeKind !== '' && this._shellInfo?.installer_apk !== true;
        const storeInvoke = isStoreBuild ? this._omtnStoreCheckBridge() : null;
        const directInvoke = !isStoreBuild ? this._omtnUpdateBridge() : null;
        if (!storeInvoke && !directInvoke && !(isStoreBuild && storeKind === 'app_store')) return;
        if (button) button.disabled = true;
        this._setOmtnStatus(this.t('settings_omta_checking'), false);
        try {
            if (isStoreBuild) {
                const current = String(this._shellInfo?.omtn_version || '').trim();
                const status = storeInvoke
                    ? await storeInvoke('omtn_store_update_check')
                    : await this._checkOmtnStoreViaItunes(current);
                const resolvedStore = String(status?.store || storeKind);
                const currentVersion = status?.current_version || current;
                if (status?.state === 'update_available') {
                    const storeUrl = status.store_url || (resolvedStore === 'google_play'
                        ? 'https://play.google.com/store/apps/details?id=com.ohmyterm.mobile'
                        : 'https://apps.apple.com/app/id6812598428');
                    const storeLinkLabel = this.t(resolvedStore === 'google_play'
                        ? 'settings_omtn_open_play_store'
                        : 'settings_omtn_open_app_store');
                    this._setOmtnStatus(
                        this.t('settings_omtn_update_available', {
                            latest: status.latest_version || '',
                            current: currentVersion,
                        }),
                        false,
                        storeUrl,
                        storeLinkLabel,
                    );
                    this.showToast(this.t('settings_omtn_update_toast', { latest: status.latest_version || '' }), 6000);
                } else if (status?.state === 'store_absent') {
                    this._setOmtnStatus(
                        this.t(resolvedStore === 'google_play' ? 'version_play_store_absent' : 'version_ios_store_absent'),
                        false,
                    );
                } else {
                    this._setOmtnStatus(this.t('settings_omtn_up_to_date', { current: currentVersion }), false);
                }
                return;
            }
            const status = await directInvoke('omtn_update_check_now');
            if (status?.state === 'update_available') {
                this._setOmtnStatus(
                    this.t('settings_omtn_update_available', {
                        latest: status.latest_version || '',
                        current: status.current_version || '',
                    }),
                    false,
                    status.download_url || '',
                    undefined,
                    status.changelog || null,
                    status.latest_version || '',
                );
                this.showToast(this.t('settings_omtn_update_toast', { latest: status.latest_version || '' }), 6000);
            } else {
                this._setOmtnStatus(this.t('settings_omtn_up_to_date', { current: status?.current_version || '' }), false);
            }
        } catch (error) {
            this._setOmtnStatus(this.t('settings_omtn_check_failed', { message: error?.message || error }), true);
        } finally {
            if (button) button.disabled = false;
        }
    }

    // ---- Pro 会员 (was Plan) — Play Billing dual track (issue #229) ----------
    // Rendered only on billing-capable Play shells; desktop and omtd
    // direct installs are the free funnel and never see this tab.

    _syncPlanTabVisibility() {
        const capable = this._shellBillingActive === true;
        const tier = String((this._billingEntitlement && this._billingEntitlement.tier) || 'free');
        const paid = tier === 'yearly' || tier === 'lifetime';
        for (const id of ['settingsPlanTab', 'settingsMobilePlanOpt']) {
            const el = document.getElementById(id);
            if (el) el.style.display = capable ? '' : 'none';
        }
        // planUpgradeMenuItem = the gear-menu shortcut (gitea #10): the
        // upgrade funnel entry hides once a paid tier is active — a Pro
        // user's gear menu should not advertise an upgrade.
        const gear = document.getElementById('planUpgradeMenuItem');
        if (gear) gear.style.display = capable && !paid ? '' : 'none';
    }

    // Settings → Osan is shown on every shell (desktop, web, mobile, store
    // builds); the experimental master switch itself stays off by default
    // until the user explicitly opts in.
    _syncAgentTabVisibility() {
        const desktop = document.getElementById('settingsAgentTab');
        if (desktop) desktop.style.display = '';
        document
            .querySelectorAll('#settingsMobileMenu button[data-tab="agent"]')
            .forEach(btn => { btn.style.display = ''; });
    }

    _formatPlanDate(ms) {
        const n = Number(ms);
        if (!Number.isFinite(n) || n <= 0) return '';
        try { return new Date(n).toLocaleString(); } catch (_) { return String(ms); }
    }

    _setPlanStatus(message, isError) {
        const el = document.getElementById('settPlanStatus');
        if (!el) return;
        el.textContent = message || '';
        el.classList.toggle('error', !!isError);
    }

    async _renderPlanSettings(content) {
        this._ensureBillingListener();
        const token = (this._planRenderToken || 0) + 1;
        this._planRenderToken = token;
        // Unified fetch path — op-gen + acceptance (incl. the quota
        // resume) live in _refreshBillingEntitlement (gitea #10).
        await this._refreshBillingEntitlement();
        // Render from the ACCEPTED state — never a pre-await snapshot (a
        // restore/reset that settled during the fetch owns the truth).
        const ent = this._billingEntitlement || null;
        // Store catalog for the free tier (gitea #10): show the
        // storefront's own titles/prices on the buy buttons instead of
        // bare labels. Shells without the command keep the static copy.
        let storeProducts = null;
        if (ent && ent.tier === 'free' && typeof window !== 'undefined'
            && window.__omtShellBridge && typeof window.__omtShellBridge.fetchBillingProducts === 'function') {
            try {
                storeProducts = await window.__omtShellBridge.fetchBillingProducts(window);
            } catch (e) {
                console.error('billing_products:', e);
            }
        }
        const priceFor = (id, suffix = '') => {
            const hit = (storeProducts || []).find((p) => p && p.id === id && p.price);
            return hit ? ` — ${hit.price}${suffix}` : '';
        };
        // The storefront strings are bare amounts ("NT$270.00"); the
        // yearly button gets the period suffix so both platforms read
        // the same "— NT$270.00/year" shape on the buy button.
        const yearlyPrice = priceFor('omt_pro_yearly_v1', this.t('plan_price_per_year'));
        const lifetimePrice = priceFor('omt_pro_lifetime_v1');
        // The fetched truth can differ from the value the last sync saw
        // (e.g. a delayed StoreKit delivery re-tiers a just-cleared
        // document) — resync so the gear entry and the badge agree.
        this._syncPlanTabVisibility();
        if (token !== this._planRenderToken) return; // tab switched while fetching
        const tier = ent ? String(ent.tier || 'free') : 'free';
        const tierKey = tier === 'yearly' ? 'plan_tier_yearly'
            : tier === 'lifetime' ? 'plan_tier_lifetime' : 'plan_tier_free';
        const meta = [];
        if (tier === 'yearly' && ent && ent.expiry_estimate_ms) {
            meta.push(this.tHtml('plan_expiry_hint', { date: this._formatPlanDate(ent.expiry_estimate_ms) }));
        }
        if (ent && ent.last_query_ms) {
            meta.push(this.tHtml('plan_last_verified', { date: this._formatPlanDate(ent.last_query_ms) }));
        }
        content.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <h3 class="settings-section-title">${this.tHtml('settings_plan_title')}</h3>
            <p class="settings-section-desc">${this.tHtml('settings_plan_desc')}</p>
            <div class="settings-block plan-tier-block">
                <h4 class="settings-block-title">${this.tHtml('settings_plan_current_tier')}</h4>
                <div class="plan-tier-row">
                    <span class="plan-tier-badge plan-tier-${this.escAttr(tier)}">${this.tHtml(tierKey)}</span>
                </div>
                ${meta.length ? `<div class="plan-tier-meta">${meta.map((m) => this.escHtml(m)).join('<br>')}</div>` : ''}
                ${tier === 'free' ? `<p class="plan-free-note">${this.tHtml('plan_free_note')}</p>` : ''}
                <div class="settings-actions plan-actions">
                    ${tier === 'free' ? `
                    <button class="modal-btn" data-act="plan-buy-yearly">${this.tHtml('plan_buy_yearly')}${yearlyPrice}</button>
                    <button class="modal-btn" data-act="plan-buy-lifetime">${this.tHtml('plan_buy_lifetime')}${lifetimePrice}</button>
                    <button class="modal-btn" data-act="plan-restore">${this.tHtml('plan_restore')}</button>` : `
                    <button class="modal-btn" data-act="plan-manage-sub">${this.tHtml('plan_manage_sub')}</button>`}
                    <button class="modal-btn" data-act="plan-redeem">${this.tHtml('plan_redeem')}</button>
                </div>
                <div id="settPlanStatus" class="omta-update-status" role="status"></div>
            </div>
            ${this._shellInfo?.platform === 'ios' ? `
            <div class="settings-block">
                <h4 class="settings-block-title">${this.tHtml('plan_billing_diagnostics_title')}</h4>
                <p class="settings-section-desc">${this.tHtml('plan_billing_diagnostics_desc')}</p>
                <div class="settings-actions">
                    <button class="modal-btn" data-act="plan-clear-billing">${this.tHtml('plan_clear_billing')}</button>
                </div>
            </div>` : ''}`);
    }

    // codex billing plan step 6: ONE acceptance gate for every
    // entitlement source (fetch, event, restore return, reset return).
    // Orders by the shell's monotonic state_revision when present and
    // falls back to last_query_ms for old shells; identical revisions are
    // idempotent. Returns true when the document was accepted, so callers
    // can skip redundant re-renders.
    _acceptBillingEntitlement(ent) {
        if (!ent || typeof ent !== 'object') return false;
        const cur = this._billingEntitlement;
        const rev = (e) => Number(e && e.state_revision) || 0;
        if (cur) {
            if (rev(ent) === rev(cur)) {
                if (rev(ent) === 0) {
                    // Both unrevisioned (old shell): fall back to the
                    // timestamp order, ties rejected — a reset's free doc
                    // and a pre-reset fetch can share a millisecond
                    // (codex review P2-7).
                    const nt = Number(ent.last_query_ms) || 0;
                    const ct = Number(cur.last_query_ms) || 0;
                    if (nt <= ct) return false;
                } else {
                    return false; // same revision — already have it
                }
            } else if (rev(ent) < rev(cur)) {
                return false; // older generation — discard
            }
        }
        this._billingEntitlement = ent;
        // gitea #10 (web-unblock plan): acceptance is the single hook that
        // lifts the free-plan parking — every source (event, restore
        // return, post-purchase fetch, plan render) funnels through here,
        // so the resume follows the truth wherever it landed from.
        if (typeof this._resumeBillingBlockedSessions === 'function') {
            this._resumeBillingBlockedSessions();
        }
        return true;
    }

    // Front-end operation generation (codex review P2-7): bumped by every
    // local reset; a fetch/restore that STARTED before the bump is stale
    // on old shells (zero-revision docs the revision gate cannot order).
    _billingOpGen() {
        this._billingResetGen = this._billingResetGen || 0;
        return this._billingResetGen;
    }

    // Unified entitlement fetch (gitea #10 web-unblock plan): op-gen
    // check + the single acceptance gate. Compensates for a missed shell
    // event (the purchase command can return before the native emit);
    // never optimistic — it only accepts what the shell actually returns.
    async _refreshBillingEntitlement() {
        if (typeof window === 'undefined' || !window.__omtShellBridge
            || typeof window.__omtShellBridge.fetchBillingEntitlement !== 'function') {
            return this._billingEntitlement || null;
        }
        const genAtStart = this._billingOpGen();
        try {
            const fresh = await window.__omtShellBridge.fetchBillingEntitlement(window);
            if (genAtStart === this._billingOpGen()) {
                this._acceptBillingEntitlement(fresh);
            }
            return this._billingEntitlement || null;
        } catch (e) {
            console.error('billing_entitlement:', e);
            // null = refresh FAILED (distinguishable from a free doc) so the
            // purchase paths can surface it independently (codex review P2:
            // "purchase started" + silent stuck sessions is a lie).
            return null;
        }
    }

    // Capability FIRST, then dedupe: a non-billing shell must not burn the
    // install marker, and a failed subscription must stay retryable — the
    // old code set installed before checking anything, so one pre-info or
    // failed call disabled the listener for the whole session (and it only
    // ever ran from the plan page, leaving paywall purchases with nobody
    // listening — gitea #10 field report). Returns Promise<true> only when
    // the shell event really subscribed.
    _ensureBillingListener() {
        if (!this._shellBillingActive) return Promise.resolve(false);
        if (this._billingListenerInstalled) return Promise.resolve(true);
        if (this._billingListenerPending) return this._billingListenerPending;
        const bridge = (typeof window !== 'undefined' && window.__omtShellBridge) || null;
        if (!bridge || typeof bridge.onBillingChanged !== 'function') return Promise.resolve(false);
        const pending = Promise.resolve()
            .then(() => bridge.onBillingChanged(window, (ent) => {
                this._acceptBillingEntitlement(ent);
                this._onBillingEntitlementChanged();
            }))
            .then((un) => {
                // onBillingChanged reports false when the host has no
                // event API — that is NOT an install (old shells keep
                // working through their own fetch paths).
                if (un === false) return false;
                this._billingListenerInstalled = true;
                return true;
            })
            .catch((e) => {
                console.error('billing listener:', e);
                return false;
            })
            .finally(() => {
                this._billingListenerPending = null;
            });
        this._billingListenerPending = pending;
        return pending;
    }

    _onBillingEntitlementChanged() {
        if (this._settingsTab === 'plan') {
            const content = document.getElementById('settingsContent');
            if (content) void this._renderPlanSettings(content);
        }
        this._syncPlanTabVisibility();
        // The quota-parking resume moved into _acceptBillingEntitlement
        // (gitea #10): this event is only ONE entitlement source — restore
        // returns and post-purchase fetches must unblock sessions too.
    }

    async _planPurchase(productKey, btn) {
        const bridge = (typeof window !== 'undefined' && window.__omtShellBridge) || null;
        if (!bridge) return;
        if (btn && btn.disabled) return; // a purchase flow is already up
        const productId = productKey === 'lifetime'
            ? bridge.BILLING_PRODUCT_LIFETIME
            : bridge.BILLING_PRODUCT_YEARLY;
        // "Querying products…" BEFORE the call (codex plan: the old copy
        // claimed the purchase page was up before StoreKit said anything;
        // a storefront without the products then flipped it to an error).
        // The BUTTON carries the loading state too (gitea #10 field
        // report round 2): a status line alone read as a dead tap for the
        // seconds before the store sheet took over.
        this._setPlanStatus(this.tHtml('plan_purchase_querying'), false);
        const label = btn ? btn.textContent : null;
        if (btn) {
            btn.disabled = true;
            btn.textContent = this.t('plan_purchase_querying');
        }
        try {
            const ok = await bridge.launchBillingPurchase(window, undefined, { productId });
            this._setPlanStatus(ok
                ? this.tHtml('plan_purchase_started')
                : this.tHtml('plan_purchase_unavailable'), !ok);
            // The command returns after the flow settles (iOS) or right
            // after launch (Android) — refresh to close the gap where the
            // change event was missed; the accept gate stays the only
            // writer, never an optimistic tier (gitea #10).
            if (ok) void this._refreshBillingEntitlement().then((ent) => {
                // The purchase itself settled — a failed status refresh is
                // its own honest failure (the listener may still deliver;
                // opening the plan page retries).
                if (!ent && typeof this.showToast === 'function') {
                    this.showToast(this.t('plan_refresh_failed'));
                }
            });
        } catch (e) {
            console.error('billing_purchase:', e);
            // Surface the shell's reason (products not configured in ASC,
            // storefront denial, network…) instead of a bare "failed".
            const detail = String((e && e.message) || e).slice(0, 120);
            this._setPlanStatus(this.tHtml('plan_purchase_failed') + ' — ' + detail, true);
        } finally {
            if (btn) {
                btn.disabled = false;
                if (label != null) btn.textContent = label;
            }
        }
    }

    async _planRestore(btn) {
        const bridge = (typeof window !== 'undefined' && window.__omtShellBridge) || null;
        if (!bridge) return;
        // The restore itself is platform-neutral (billing_restore runs
        // StoreKit on iOS, Play Billing on Android) — only the progress
        // copy was store-specific (gitea #10 field report: "why does my
        // iOS build say Google Play?").
        const ios = this._shellInfo?.platform === 'ios';
        this._setPlanStatus(this.tHtml(ios ? 'plan_restore_running_ios' : 'plan_restore_running'), false);
        const label = btn ? btn.textContent : null;
        if (btn) {
            btn.disabled = true;
            // Same platform branch as the status line (codex review P2:
            // the button alone said "Google Play" on iOS — the exact
            // field report this copy split fixed the first time).
            btn.textContent = this.t(ios ? 'plan_restore_running_ios' : 'plan_restore_running');
        }
        const genAtStart = this._billingOpGen();
        try {
            const ent = await bridge.restoreBillingPurchases(window);
            if (!ent) {
                this._setPlanStatus(this.tHtml('plan_purchase_unavailable'), true);
                return;
            }
            if (genAtStart !== this._billingOpGen()) {
                this._setPlanStatus(this.tHtml('plan_restore_failed'), true);
                return;
            }
            this._acceptBillingEntitlement(ent);
            this._setPlanStatus(this.tHtml('plan_restore_done'), false);
            // gitea #10 (field report round 2): the completion must be a
            // MODAL the user acknowledges — a toast/status line was easy
            // to miss and left them re-restoring "to be sure". The popup
            // names exactly what came back, including the nothing-found
            // case (a free result after restore is information, not an
            // error).
            const restoredTier = ent.tier === 'lifetime'
                ? this.t('plan_tier_lifetime') : ent.tier === 'yearly'
                    ? this.t('plan_tier_yearly') : null;
            // The shared single-button dialog (showMessage) — full CDP
            // respond()/ESC plumbing, not a hand-rolled overlay (codex
            // review P2: automation must be able to dismiss it too).
            const alert = typeof this.showMessage === 'function' ? this.showMessage : null;
            if (alert) {
                if (restoredTier) {
                    await alert.call(this,
                        this.t('plan_restore_done_title'),
                        this.t('plan_restore_done_popup', { tier: restoredTier }),
                        'success');
                } else {
                    await alert.call(this,
                        this.t('plan_restore_done_title'),
                        this.t('plan_restore_none'),
                        'success');
                }
            }
            this._syncPlanTabVisibility();
            if (this._settingsTab === 'plan') {
                const content = document.getElementById('settingsContent');
                if (content) void this._renderPlanSettings(content);
            }
        } catch (e) {
            console.error('billing_restore:', e);
            this._setPlanStatus(this.tHtml('plan_restore_failed'), true);
        } finally {
            if (btn) {
                btn.disabled = false;
                if (label != null) btn.textContent = label;
            }
        }
    }

    // gitea #10: a wrong local purchase state (e.g. a stale entitlement
    // blob) self-heals here — clear the shell's local cache, then the
    // user rebuilds with "Restore purchases". Zero risk: the App Store
    // account history is untouched; unpurchased users lose nothing.
    async _planClearBillingCache() {
        // codex plan P1-1: the bridge entry is __omtShellBridge.invokeCommand
        // (which resolves __OMT_SHELL_INVOKE__ / __TAURI__.core.invoke) —
        // probing window.__TAURI__.tauri.invoke found nothing on Tauri 2,
        // so the button silently returned before the confirm dialog and
        // the reset never ran (field report: "the confirm was swallowed").
        const bridge = (typeof window !== 'undefined' && window.__omtShellBridge) || null;
        const invoke = bridge && typeof bridge.invokeCommand === 'function'
            ? bridge.invokeCommand(window)
            : null;
        if (typeof invoke !== 'function') {
            this._setPlanStatus(this.tHtml('plan_purchase_unavailable'), true);
            return;
        }
        const confirmed = await this.showConfirm(
            this.t('plan_clear_billing_title'),
            this.t('plan_clear_billing_desc'),
            this.t('plan_clear_billing_confirm'),
        );
        if (!confirmed) return;
        this._setPlanStatus(this.tHtml('plan_clear_billing_running'), false);
        try {
            const ent = await invoke('billing_debug_reset');
            this._billingResetGen = (this._billingResetGen || 0) + 1;
            this._acceptBillingEntitlement(ent || { tier: 'free', products: [] });
            // Also clear the "don't ask again today" paywall preference —
            // the whole point of this diagnostics button is a clean re-test
            // of the free-plan funnel (field report: the day flag survived
            // the reset and silently kept the paywall from re-appearing).
            try {
                localStorage.removeItem('omt_paywall_autodetach_day');
            } catch (_) { /* storage unavailable — the reset itself ran */ }
            // The re-render below rebuilds the status node, wiping the
            // line — toast the completion so it survives (codex review
            // P2-9).
            if (typeof this.showToast === 'function') this.showToast(this.t('plan_clear_billing_done'));
            this._setPlanStatus(this.tHtml('plan_clear_billing_done'), false);
            // Re-render so the tier badge reflects the reset immediately.
            if (this._settingsTab === 'plan') {
                const content = document.getElementById('settingsContent');
                if (content) void this._renderPlanSettings(content);
            }
            this._syncPlanTabVisibility();
        } catch (e) {
            console.error('billing_debug_reset:', e);
            const detail = String((e && e.message) || e).slice(0, 120);
            this._setPlanStatus(this.tHtml('plan_clear_billing_failed') + ' — ' + detail, true);
        }
    }

    async _planManageSubscriptions() {
        const bridge = (typeof window !== 'undefined' && window.__omtShellBridge) || null;
        if (!bridge) return;
        // Store-specific management deep links (gitea #10: an iOS build
        // opening Play URLs was the field report).
        const url = this._shellInfo?.platform === 'ios'
            ? 'https://apps.apple.com/account/subscriptions'
            : 'https://play.google.com/store/account/subscriptions?package=com.ohmyterm.mobile';
        await bridge.openExternalUrl(window, undefined, { url });
    }

    async _planRedeemCode() {
        const bridge = (typeof window === 'undefined' ? null : window.__omtShellBridge) || null;
        if (!bridge) return;
        // iOS: the App Store redeem page takes the code inside its own UI —
        // no point collecting it here just to drop it (a codeless jump is
        // also one less wrong-place-to-paste). Android keeps the prompt →
        // Play redeem deep link.
        if (this._shellInfo?.platform === 'ios') {
            await bridge.openExternalUrl(window, undefined, {
                url: 'https://apps.apple.com/redeem',
            });
            return;
        }
        const code = await this.showPrompt(this.tHtml('plan_redeem'), this.tHtml('plan_redeem_prompt'), {});
        const trimmed = String(code || '').trim();
        if (!trimmed) return;
        if (!/^[A-Za-z0-9_-]{4,64}$/.test(trimmed)) {
            this._setPlanStatus(this.tHtml('plan_redeem_invalid'), true);
            return;
        }
        await bridge.openExternalUrl(window, undefined, {
            url: 'https://play.google.com/redeem?code=' + encodeURIComponent(trimmed),
        });
    }

    /**
     * Paywall modal (issue #229): shown when a free-tier shell would exceed
     * its 1 concurrent terminal stream. Copy states the free-tier limit
     * plainly, keeps the free path one tap away ("断开其他会话并继续"), and
     * offers the paid unlock. The "today" checkbox records the user's
     * auto-detach preference for the rest of the local calendar day.
     */
    _showPlanUpgradeModal({ contextSessionId = null, onContinueFree = null } = {}) {
        if (document.getElementById('planUpgradeOverlay')) return;
        const bridge = (typeof window !== 'undefined' && window.__omtShellBridge) || null;
        const overlay = document.createElement('div');
        overlay.id = 'planUpgradeOverlay';
        overlay.className = 'modal-overlay';
        overlay.style.display = 'flex';
        overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="modal-content version-modal plan-upgrade-modal" role="dialog" aria-modal="true" aria-labelledby="planUpgradeTitle">
                <h3 id="planUpgradeTitle">${this.tHtml('paywall_title')}</h3>
                <p class="plan-upgrade-body">${this.tHtml('paywall_body')}</p>
                <div class="plan-upgrade-actions">
                    <button class="modal-btn primary" id="planUpgradeBuy">${this.tHtml('paywall_buy')}</button>
                    <button class="modal-btn" id="planUpgradeContinue">${this.tHtml('paywall_continue')}</button>
                    <button class="modal-btn" id="planUpgradeLater">${this.tHtml('paywall_later')}</button>
                </div>
                <label class="plan-upgrade-remember">
                    <input type="checkbox" id="planUpgradeRemember">
                    <span>${this.tHtml('paywall_remember_today')}</span>
                </label>
            </div>`);
        document.body.appendChild(overlay);
        const dismiss = (chosen) => {
            if (overlay.parentNode) overlay.remove();
            const box = overlay.querySelector('#planUpgradeRemember');
            if (box && box.checked) this._markPaywallAutoDetachToday();
            if (chosen === 'later' && contextSessionId && this.terminals[contextSessionId]) {
                // "Later" parks THIS session too: mark it quota-blocked so
                // the connect pre-check stays quiet (no re-fire modal loop)
                // and show the plain quota overlay instead. An upgrade
                // event or a freed slot un-parks it.
                const entry = this.terminals[contextSessionId];
                entry.quotaBlocked = true;
                this._terminalQuotaRejections = this._terminalQuotaRejections || new Map();
                this._terminalQuotaRejections.set(contextSessionId, Date.now());
                if (this.currentSessionId === contextSessionId && typeof this._showOverlay === 'function') {
                    this._showOverlay(this._terminalT('quota_rejected_title'), true);
                    this._setOverlayCopy(this._overlayCopyState('quota_rejected'));
                }
            }
            const cdp = window.__omt_cdp;
            if (cdp) {
                cdp._dismiss = null;
                cdp.pending = null;
                this._emitCdpEvent('modal_dismissed', { type: 'plan_upgrade', response: chosen });
            }
        };
        overlay.querySelector('#planUpgradeBuy').onclick = async () => {
            if (!bridge) { dismiss('buy'); return; }
            // Keep the dialog ON SCREEN with an in-button loading state
            // (gitea #10 field report): dismissing first left a dead-feeling
            // gap, and closing before the flow settled let a fresh paywall
            // fire while the tier was still landing. The purchase command
            // returns only after the shell refreshed + emitted the new
            // entitlement, so closing here cannot re-trigger the funnel.
            const btn = overlay.querySelector('#planUpgradeBuy');
            const label = btn.textContent;
            btn.disabled = true;
            btn.textContent = this.t('plan_purchase_querying');
            try {
                const ok = await bridge.launchBillingPurchase(window, undefined, { productId: bridge.BILLING_PRODUCT_YEARLY });
                dismiss('buy');
                // Same compensation fetch as the plan page (gitea #10):
                // iOS already emitted the event during the await, Android
                // may not have — the accept gate sorts out duplicates.
                if (ok) void this._refreshBillingEntitlement().then((ent) => {
                    if (!ent && typeof this.showToast === 'function') {
                        this.showToast(this.t('plan_refresh_failed'));
                    }
                });
                if (typeof this.showToast === 'function') {
                    this.showToast(ok ? this.t('plan_purchase_started') : this.t('plan_purchase_unavailable'));
                }
            } catch (e) {
                console.error('billing_purchase:', e);
                // Restore the button — the user can retry or choose Later.
                btn.disabled = false;
                btn.textContent = label;
                if (typeof this.showToast === 'function') this.showToast(this.t('plan_purchase_failed'));
            }
        };
        overlay.querySelector('#planUpgradeContinue').onclick = () => {
            dismiss('continue');
            this._detachOtherLiveStreams(contextSessionId || this.currentSessionId);
            if (typeof onContinueFree === 'function') onContinueFree();
            else if (contextSessionId && this.terminals[contextSessionId]) this._openSessionWS(contextSessionId);
        };
        overlay.querySelector('#planUpgradeLater').onclick = () => dismiss('later');
        overlay.onclick = (e) => { if (e.target === overlay) dismiss('later'); };
        const cdp = window.__omt_cdp;
        if (cdp) {
            cdp.pending = { type: 'plan_upgrade', timestamp: Date.now() };
            cdp._dismiss = () => dismiss('later');
            this._emitCdpEvent('modal_shown', { type: 'plan_upgrade' });
        }
    }

    // Reload entry for the omtn shell — a recovery hatch for bugs that only a
    // full page reload fixes. Rendered ONLY in shell mode: in a browser the
    // reload is the browser's own business (address bar / Cmd+R), and this
    // button would be a second copy of it.
    _renderShellReloadPanel() {
        const info = this._shellInfo;
        if (!info || Number(info.contract_version || 0) < 1) return '';
        return `
            <div class="settings-block">
                <h4 class="settings-block-title">${this.tHtml('settings_reload_page_title')}</h4>
                <p style="font-size:12px;color:var(--omt-subtle);margin:0 0 10px 0;line-height:1.5">${this.tHtml('settings_reload_page_desc')}</p>
                <button class="modal-btn" data-act="reload-app-page">${this.tHtml('settings_reload_page_button')}</button>
            </div>`;
    }

    async _reloadAppPage() {
        if (this._shellReloadConfirmOpen) return; // re-entry guard (F10)
        this._shellReloadConfirmOpen = true;
        try {
            const confirmed = await this.showConfirm(
                this.t('settings_reload_page_confirm_title'),
                this.t('settings_reload_page_confirm_body'),
            );
            if (confirmed) {
                window.__omtReloadDiag?.navIntent('server-url-changed', 'reload');
                window.location.reload();
            }
        } finally {
            this._shellReloadConfirmOpen = false;
        }
    }

    _applyOmtaUpdateConfig(config) {
        if (!config || typeof config !== 'object') return;
        const autoCheck = document.getElementById('settOmtaAutoCheck');
        const effective = document.getElementById('settOmtaEffective');
        const fingerprint = document.getElementById('settOmtaFingerprint');
        if (autoCheck) {
            try {
                // Default ON (once per local day on startup); only an explicit
                // '0' disables the daily startup check. Matches shell_bridge.js.
                autoCheck.checked = localStorage.getItem('omt_omta_auto_check_enabled') !== '0';
            } catch (_) {
                // Storage unavailable: the startup policy cannot read the
                // preference either, so keep the checkbox conservative (OFF).
                autoCheck.checked = false;
            }
        }
        // The read-only effective line echoes the channel the shell actually
        // uses — an explicit mirror URL verbatim, the derived official
        // default resolved (sources simplification: no input, no
        // "unsaved form" divergence anymore).
        if (effective) {
            effective.textContent = config.manifest_url
                || 'https://github.com/oh-my-term/release-omta/releases/latest/download/omta-update.json';
        }
        // Remember the EFFECTIVE channel for failure reporting (the check
        // flow attributes failures to the channel that actually ran).
        this._omtaSavedManifestUrl = config.manifest_url || '';
        if (fingerprint) fingerprint.textContent = config.pubkey_fingerprint
            ? this.t('settings_omta_fingerprint', { fingerprint: config.pubkey_fingerprint })
            : this.t('settings_omta_no_pin');
        this._settingsRememberValues(['settOmtaAutoCheck']);
    }

    async _loadOmtaUpdateSettings() {
        const invoke = this._omtaUpdateBridge();
        if (!invoke) return;
        const statusRow = document.getElementById('settOmtaStatus');
        this._setOmtaUpdateStatus(this.t('loading'));
        try {
            const config = await invoke('omta_update_get_config');
            if (document.getElementById('settOmtaStatus') !== statusRow) return;
            this._applyOmtaUpdateConfig(config);
            // Migrate legacy "Allow omta updates = off": a configured channel
            // now implies updates are allowed. Older omtn still gates on
            // update_enabled, so flip it on once for a fully-configured
            // channel to avoid a permanent "disabled" status on those builds.
            // A derived (zero-config default) channel must NOT be migrated —
            // persisting it would re-root the default as if the user had
            // typed it.
            if (config.update_enabled === false
                && config.manifest_url && config.pubkey_fingerprint
                && config.manifest_url_derived !== true) {
                try {
                    const migrated = await invoke('omta_update_set_config', {
                        config: {
                            update_enabled: true,
                            manifest_url: config.manifest_url,
                            allow_http: config.allow_http === true,
                            pinned_pubkey_b64: null,
                        },
                    });
                    if (document.getElementById('settOmtaStatus') !== statusRow) return;
                    this._applyOmtaUpdateConfig(migrated);
                } catch (_) { /* best-effort; status below reflects native */ }
            }
            const status = await invoke('omta_update_get_status');
            if (status?.current_version) this._omtaCurrentVersion = String(status.current_version);
            if (status?.source) this._omtaSource = String(status.source);
            if (document.getElementById('settOmtaStatus') !== statusRow) return;
            this._setOmtaUpdateStatus(this._omtaResultMessage(status));
        } catch (error) {
            if (document.getElementById('settOmtaStatus') !== statusRow) return;
            this._setOmtaUpdateStatus(this.t('settings_load_failed', { message: error?.message || error }), true);
        }
    }

    async _checkOmtaUpdate(button) {
        return this._omtaCheckFlow({
            button,
            setStatus: (msg, isError) => this._setOmtaUpdateStatus(msg, isError),
        });
    }

    // Probe -> confirm -> apply, shared by the settings panel and the About
    // version popup. Probe is side-effect-free; only when a new version is
    // available do we ask the user, then download+stage via omta_update_check.
    // Older omtn without omta_update_probe falls back to the combined check
    // (which stages atomically and cannot confirm first). When the download
    // lands (update_ready), offer the hot swap: activate now + reload, with
    // the page-state-loss warning.
    async _omtaCheckFlow({ setStatus, button }) {
        const invoke = this._omtaUpdateBridge();
        if (!invoke) return;
        if (button) button.disabled = true;
        setStatus(this.t('settings_omta_checking'), false);
        try {
            let probe = null;
            try {
                probe = await invoke('omta_update_probe');
            } catch (_) {
                probe = null; // older omtn lacks the command — fall back below
            }
            const recognized = probe && ['available', 'update_ready', 'up_to_date', 'quarantined'].includes(probe.state);
            if (recognized) {
                if (probe.state === 'available') {
                    const clEl = probe.changelog && typeof this._buildChangelogElement === 'function'
                        ? this._buildChangelogElement(probe.changelog, { version: probe.latest_version || '' })
                        : null;
                    const confirmExtra = clEl ? { extraEl: clEl, primaryConfirm: true } : undefined;
                    const confirmed = await this.showConfirm(
                        this.t('settings_omta_confirm_title'),
                        this.t('settings_omta_confirm_download', {
                            latest: probe.latest_version || '',
                            current: probe.current_version || '',
                        }),
                        clEl ? this.t('version_omta_update_apply') : undefined,
                        undefined,
                        undefined,
                        confirmExtra,
                    );
                    if (!confirmed) {
                        setStatus(this.t('settings_omta_update_skipped'), false);
                        return;
                    }
                    const applied = await invoke('omta_update_check');
                    if (applied && !applied.changelog && probe.changelog) {
                        applied.changelog = probe.changelog;
                    }
                    await this._offerOmtaHotSwap(applied, setStatus, invoke);
                    return;
                }
                if (probe.state === 'update_ready') {
                    // Already staged (e.g. a prior download finished) — skip
                    // straight to the activate/restart offer.
                    await this._offerOmtaHotSwap(probe, setStatus, invoke);
                    return;
                }
                setStatus(this._omtaResultMessage(probe), false);
                return;
            }
            const result = await invoke('omta_update_check');
            await this._offerOmtaHotSwap(result, setStatus, invoke);
        } catch (error) {
            // Failures of this check flow surface through the same status
            // line, so it carries the OMT-U101 scenario (a staged download
            // that fails to verify is quarantined and reported separately by
            // _offerOmtaHotSwap).
            setStatus(this._errorCodeLine('UPDATE_CHECK_FAILED',
                this.t('settings_omta_check_failed', { message: error?.message || error })
                + (this._omtaSavedManifestUrl
                    ? ' ' + this.t('settings_omta_check_failed_channel', { url: this._omtaSavedManifestUrl })
                    : '')), true);
        } finally {
            if (button) button.disabled = false;
        }
    }

    // A finished download (update_ready) can go live immediately on omtn that
    // expose omta_update_activate_now: activate + reload (the user just
    // confirmed, so no second dialog). Older omtn reject the command — the
    // catch asks the shell for its real state, because a verify failure has
    // already QUARANTINED the download (telling the user "restart to apply"
    // would send them into a pointless restart).
    async _offerOmtaHotSwap(result, setStatus, invoke, opts = {}) {
        setStatus(this._omtaResultMessage(result), false);
        if (!result || result.state !== 'update_ready') return;
        const version = result.latest_version || result.current_version || '';
        if (!opts.skipConfirm) {
            const summaryLines = [];
            if (opts.sourceUrl) summaryLines.push(this.t('settings_omta_switch_meta_source', { source: opts.sourceUrl }));
            if (opts.signatureVerified) summaryLines.push(this.t('settings_omta_switch_meta_sig'));
            if (result.bundle_size) summaryLines.push(this.t('settings_omta_switch_meta_size', { size: `${(result.bundle_size / 1024 / 1024).toFixed(2)} MiB` }));
            summaryLines.push(this.t('settings_omta_switch_now_body', { version }));
            const confirmed = await this.showConfirm(
                this.t('settings_omta_switch_now_title', { version }),
                summaryLines.join('\n'),
                this.t('settings_omta_switch_now_label'),
            );
            if (!confirmed) return; // keep the "downloaded, activates on restart" status
        }
        try {
            await invoke('omta_update_activate_now');
            this._saveWorkspaceForReload?.();
            window.__omtReloadDiag?.navIntent('ota-activate', 'reload');
            // true = swapped here; false = nothing pending (typically
            // activated in another window). Either way the user just
            // consented to a reload that picks up the new bundle.
            window.location.reload();
        } catch (error) {
            // Old omtn without the command, or the activation failed. Ask the
            // shell what actually happened before picking the copy.
            try {
                const status = await invoke('omta_update_get_status');
                if (status && status.state === 'quarantined') {
                    setStatus(this._omtaResultMessage(status), true);
                    return;
                }
            } catch (_) { /* fall through to the restart copy */ }
            // A missing activate_now (omtn older than the hot-swap support)
            // rejects with "unknown command" — silently downgrading to the
            // status line made the confirmed "Reload & switch" click look
            // like a dead button. Tell the user what actually works.
            const msg = String(error?.message || error);
            if (/unknown command|not registered|unrecognized/i.test(msg)) {
                await this.showConfirm(
                    this.t('settings_omta_restart_needed_title', { version }),
                    this.t('settings_omta_restart_needed_body', { version }),
                );
            }
            setStatus(this.t('settings_omta_downloaded', { version }), false);
        }
    }

    _omtaResultMessage(result) {
        const state = String(result?.state || '');
        const current = result?.current_version || '';
        const latest = result?.latest_version || '';
        if (state === 'up_to_date') return this.t('settings_omta_up_to_date', { current });
        if (state === 'update_ready') return this.t('settings_omta_downloaded', { version: latest || current });
        if (state === 'quarantined') return this.t('settings_omta_quarantined', { version: latest });
        if (state === 'available') return this.t('settings_omta_latest_available', { latest, current });
        if (state === 'active') return ''; // idle: nothing to surface
        // Unknown state — be honest rather than showing a blank.
        return this.t('settings_omta_check_result', { state });
    }

    _renderAccountUnavailableNotice(el, titleKey) {
        const msg = this.tHtml('settings_account_unavailable_workspace');
        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <h3 class="settings-section-title">${this.tHtml(titleKey)}</h3>
            <div class="settings-section-desc">${msg}</div>
        `);
    }

    _getSettingsAccountProfiles() {
        const list = [];
        const seen = new Set();
        const profiles = Array.isArray(this._workspaceProfiles) ? this._workspaceProfiles : [];
        for (const p of profiles) {
            if (!p || p.direct_device || p.needs_sign_in || !p.id) continue;
            seen.add(p.id);
            list.push({
                id: p.id,
                label: (p.name || p.username || p.id) + (p.username && p.name && p.name !== p.username ? ` (${p.username})` : ''),
                username: p.username || '',
                role: p.role || 'user',
                origin: p.web_base_url || '',
                isPrimary: false,
                profile: p,
            });
        }
        const hasPrimary = typeof this._hasPrimaryAccount === 'function'
            ? this._hasPrimaryAccount()
            : Boolean(this._username || this._jwtToken);
        if (hasPrimary && !seen.has('__primary__')) {
            // Avoid duplicating primary if a workspace profile already carries the same origin + user
            const origin = this._serverOriginDisplay?.() || '';
            const dup = list.some(item =>
                item.username && this._username && item.username === this._username
                && origin && item.origin && item.origin.replace(/\/$/, '') === origin.replace(/\/$/, '')
            );
            if (!dup) {
                list.unshift({
                    id: '__primary__',
                    label: this._username || origin || 'Primary',
                    username: this._username || '',
                    role: this._role || 'user',
                    origin,
                    isPrimary: true,
                    profile: null,
                });
            }
        }
        return list;
    }

    _hasSettingsAccount() {
        if (this._getSettingsAccountProfiles().length > 0) return true;
        // Standalone test harnesses that omit `_hasPrimaryAccount` expect per-profile tabs to render.
        return typeof this._hasPrimaryAccount !== 'function';
    }

    _activeSettingsAccountProfile() {
        const list = this._getSettingsAccountProfiles();
        if (!list.length) return null;
        if (this._settingsProfileId) {
            const match = list.find(p => p.id === this._settingsProfileId);
            if (match) return match;
        }
        this._settingsProfileId = list[0].id;
        return list[0];
    }

    _syncSettingsProfileSelectors() {
        const list = this._getSettingsAccountProfiles();
        const active = this._activeSettingsAccountProfile();
        const pairs = [
            ['settingsProfileWrap', 'settingsProfileSelect'],
            ['settingsMobileProfileWrap', 'settingsMobileProfileSelect'],
        ];
        for (const [wrapId, selId] of pairs) {
            const wrap = document.getElementById(wrapId);
            const sel = document.getElementById(selId);
            if (!wrap || !sel) continue;
            if (!list.length) {
                wrap.hidden = true;
                continue;
            }
            wrap.hidden = false;
            const prevVal = active ? active.id : '';
            sel.textContent = '';
            for (const item of list) {
                const opt = document.createElement('option');
                opt.value = item.id;
                opt.textContent = item.label;
                if (item.id === prevVal) opt.selected = true;
                sel.appendChild(opt);
            }
            if (!sel._omtProfileBound) {
                sel._omtProfileBound = true;
                sel.addEventListener('change', () => {
                    this._settingsProfileId = sel.value;
                    this._syncSettingsProfileSelectors();
                    if (['profile', 'security', 'linked', 'trusted'].includes(this._settingsTab)) {
                        this.settingsTab(this._settingsTab, false, true);
                    }
                });
            }
            window.__omtDropdowns?.mountOmtDropdownsIn?.(wrap);
        }
    }

    _resolveSettingsAccountTarget(explicitProfileId) {
        const list = this._getSettingsAccountProfiles();
        const targetId = explicitProfileId || this._settingsRenderedProfileId || null;
        if (targetId) {
            const match = list.find(p => p.id === targetId);
            if (match) return match;
            // The form/tab was opened for a specific account that is no longer
            // signed in or was removed — fail closed instead of silently
            // redirecting the mutation to another account!
            if (list.length > 0 || typeof this._hasPrimaryAccount === 'function' || Array.isArray(this._workspaceProfiles)) {
                throw new Error(this.t('settings_account_session_expired'));
            }
        }
        return this._activeSettingsAccountProfile();
    }

    _settingsAccountApi(method, path, body, targetProfileId = null) {
        const active = this._resolveSettingsAccountTarget(targetProfileId);
        if (active && !active.isPrimary && active.profile && typeof this._workspaceServerRequest === 'function') {
            return this._workspaceServerRequest(active.profile, method, path, body);
        }
        return this.api(method, path, body);
    }

    _settingsAccountFetchJson(path, targetProfileId = null) {
        const active = this._resolveSettingsAccountTarget(targetProfileId);
        if (active && !active.isPrimary && active.profile && typeof this._workspaceServerRequest === 'function') {
            return this._workspaceServerRequest(active.profile, 'GET', path);
        }
        return this._fetch(path).then(r => r.json());
    }

    _renderActiveProfileHeaderHtml(activeOverride = null) {
        const active = activeOverride || this._activeSettingsAccountProfile();
        if (!active || this._getSettingsAccountProfiles().length <= 1) return '';
        return `<div class="settings-active-profile-bar">
            <span>${this.tHtml('settings_active_profile_label')}</span>
            <strong>${this.escHtml(active.label)}</strong>
            ${active.origin ? `<span class="profile-origin">${this.escHtml(active.origin)}</span>` : ''}
        </div>`;
    }

    async _renderProfileSettings(el) {
        if (!this._hasSettingsAccount()) {
            this._settingsRenderedProfileId = null;
            this._renderAccountUnavailableNotice(el, 'profile');
            return;
        }
        const renderToken = this._identityRenderToken;
        const active = this._activeSettingsAccountProfile();
        const targetId = active ? active.id : null;
        this._settingsRenderedProfileId = targetId;
        if (el?.dataset) el.dataset.settingsProfileId = targetId || '';
        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="color:var(--omt-subtle)">' + this.tHtml('loading') + '</div>');
        try {
            const profile = await this._settingsAccountApi('GET', '/api/v1/user/profile', undefined, targetId);
            if (renderToken !== this._identityRenderToken) return;
            const serverOrigin = active?.origin || this._serverOriginDisplay?.() || '';
            const roleVal = profile?.role || active?.role || this._role || 'user';
            const usernameVal = profile?.username || active?.username || this._username || '';
            const roleBadge = roleVal === 'admin'
                ? '<span style="display:inline-block;padding:1px 6px;border-radius:2px;font-size:10px;font-weight:600;background:var(--omt-info-soft);color:var(--omt-info)">admin</span>'
                : '<span style="display:inline-block;padding:1px 6px;border-radius:2px;font-size:10px;font-weight:600;background:var(--omt-surface-raised);color:var(--omt-subtle)">user</span>';
            el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
                <h3 class="settings-section-title">${this.tHtml('profile')}</h3>
                ${this._renderActiveProfileHeaderHtml(active)}
                <div class="modal-field">
                    <label for="settUsername">${this.tHtml('settings_profile_username')}</label>
                    <input id="settUsername" type="text" value="${this.escAttr(usernameVal)}" readonly aria-readonly="true">
                </div>
                <div class="modal-field">
                    <label>${this.tHtml('settings_profile_role')} ${roleBadge}</label>
                </div>
                <div class="modal-field">
                    <label for="settDisplayName">${this.tHtml('settings_profile_display_name')}</label>
                    <input id="settDisplayName" type="text" value="${this.escAttr(profile.display_name || '')}">
                </div>
                <div class="modal-field">
                    <label for="settEmail">${this.tHtml('settings_profile_email')}</label>
                    <input id="settEmail" type="email" value="${this.escAttr(profile.email || '')}">
                </div>
                <div id="settProfileMsg" role="status" style="font-size:12px;margin-bottom:8px;display:none"></div>
                <button class="modal-btn primary" data-settings-profile-save data-act="profile-save">${this.tHtml('save')}</button>
                ${serverOrigin ? `<div class="server-origin-footer server-origin-footer-left">${this.tHtml('server_origin_label')} <span>${this.escHtml(serverOrigin)}</span></div>` : ''}
            `);
        } catch (e) {
            if (renderToken !== this._identityRenderToken) return;
            el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="color:var(--omt-danger)">' + this.tHtml('settings_load_failed', { message: e.message }) + '</div>');
        }
    }

    async saveProfile(triggerBtn) {
        const msg = document.getElementById('settProfileMsg');
        const email = document.getElementById('settEmail');
        if (email && !email.reportValidity()) return;
        const targetId = this._settingsRenderedProfileId || null;
        return this._runExclusiveUiAction('settings:profileSave', {
            button: [triggerBtn || document.querySelector('[data-settings-profile-save]'),
                document.getElementById('settDisplayName'), email],
        }, async () => {
            try {
                await this._settingsAccountApi('PUT', '/api/v1/user/profile', {
                    display_name: document.getElementById('settDisplayName').value.trim(),
                    email: document.getElementById('settEmail').value.trim(),
                }, targetId);
                this.setMsgTone(msg, 'ok');
                msg.textContent = this.t('settings_profile_saved');
                msg.style.display = 'block';
                this._settingsRememberValues(['settDisplayName', 'settEmail']);
            } catch (e) {
                this.setMsgTone(msg, 'error');
                msg.textContent = this.t('files_error_prefix', { message: e.message });
                msg.style.display = 'block';
            }
        });
    }

    async _renderSecuritySettings(el) {
        const hasAccount = this._hasSettingsAccount();
        const active = hasAccount ? this._activeSettingsAccountProfile() : null;
        const targetId = active ? active.id : null;
        this._settingsRenderedProfileId = targetId;
        if (el?.dataset) el.dataset.settingsProfileId = targetId || '';
        const accountBlocksHtml = hasAccount ? `
            ${this._renderActiveProfileHeaderHtml(active)}
            <div style="margin-bottom:24px">
                <h4 class="settings-block-title">${this.tHtml('settings_security_change_password')}</h4>
                <div class="modal-field">
                    <label for="settCurPassword">${this.tHtml('settings_current_password')}</label>
                    <input id="settCurPassword" type="password" autocomplete="current-password">
                </div>
                <div class="modal-field">
                    <label for="settNewPassword">${this.tHtml('settings_new_password')}</label>
                    <input id="settNewPassword" type="password" autocomplete="new-password">
                </div>
                <div class="modal-field">
                    <label for="settConfirmPassword">${this.tHtml('settings_confirm_new_password')}</label>
                    <input id="settConfirmPassword" type="password" autocomplete="new-password">
                </div>
                <div id="settPasswordMsg" role="status" style="font-size:12px;margin-bottom:8px;display:none"></div>
                <button class="modal-btn primary" data-settings-password-change data-act="password-change">${this.tHtml('settings_security_change_password')}</button>
            </div>
            <div class="settings-security-block settings-security-sessions">
                <h4 class="settings-security-block-title">${this.tHtml('settings_logout_all_title')}</h4>
                <div class="settings-security-block-desc">${this.tHtml('settings_logout_all_desc')}</div>
                <button class="modal-btn settings-danger-btn" data-settings-logout-all data-act="logout-all">${this.tHtml('settings_logout_all_action')}</button>
            </div>
            <div class="settings-security-block settings-security-delete">
                <h4 class="settings-security-block-title">${this.tHtml('settings_delete_account_title')}</h4>
                <div class="settings-security-block-desc">${this.tHtml('settings_delete_account_desc')}</div>
                <button class="modal-btn settings-danger-btn" data-settings-delete-account data-act="delete-account">${this.tHtml('settings_delete_account_action')}</button>
                <div id="settDeleteArea" style="display:none;margin-top:12px"></div>
            </div>
            <div class="settings-block">
                <h4 class="settings-block-title">${this.tHtml('settings_totp')}</h4>
                <div id="settTotpArea"><span style="color:var(--omt-subtle);font-size:12px">${this.tHtml('loading')}</span></div>
            </div>` : `
            <div class="settings-section-desc" style="margin-bottom:16px">${this.tHtml('settings_account_unavailable_workspace')}</div>`;
        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <h3 class="settings-section-title">${this.tHtml('security')}</h3>
            ${accountBlocksHtml}
            <div class="settings-block">
                <h4 class="settings-block-title">${this.tHtml('paste_safety')}</h4>
                <div style="font-size:12px;color:var(--omt-subtle);margin-bottom:8px">
                    ${this.tHtml('settings_paste_safety_desc')}
                </div>
                <div id="settPasteSafetyRadios" style="display:flex;flex-direction:column;gap:6px">
                    <label class="settings-choice">
                        <input type="radio" name="pasteSafetyMode" value="strict"> <strong>${this.tHtml('settings_paste_safety_strict')}</strong> -
                        ${this.tHtml('settings_paste_safety_strict_desc')}
                    </label>
                    <label class="settings-choice">
                        <input type="radio" name="pasteSafetyMode" value="lenient"> <strong>${this.tHtml('settings_paste_safety_lenient')}</strong> -
                        ${this.tHtml('settings_paste_safety_lenient_desc')}
                    </label>
                    <label class="settings-choice">
                        <input type="radio" name="pasteSafetyMode" value="off"> <strong>${this.tHtml('settings_paste_safety_off')}</strong> -
                        ${this.tHtml('settings_paste_safety_off_desc')}
                    </label>
                </div>
                <div id="settPasteSafetyMsg" role="status" style="font-size:12px;margin-top:6px;display:none"></div>
            </div>
            <div class="settings-block" id="settP2pBlock">
                <h4 class="settings-block-title">${this.tHtml('settings_p2p_title')}</h4>
                <div style="font-size:12px;color:var(--omt-subtle);margin-bottom:8px">
                    ${this.tHtml('settings_p2p_desc')}
                </div>
                <div style="display:flex;flex-direction:column;gap:6px">
                    <label class="settings-choice">
                        <input type="checkbox" id="settP2pMaster" ${(typeof this.getP2pDisabled === 'function' && this.getP2pDisabled()) ? '' : 'checked'}>
                        <span>${this.tHtml('settings_p2p_master')}</span>
                    </label>
                    <label class="settings-choice">
                        <input type="checkbox" id="settP2pRelayFirst" ${(typeof this.getP2pRelayFirst === 'function' && this.getP2pRelayFirst()) ? 'checked' : ''}>
                        <span>${this.tHtml('settings_p2p_relay_first')}</span>
                    </label>
                    <div style="font-size:12px;color:var(--omt-subtle);margin:0 0 2px 24px">
                        ${this.tHtml('settings_p2p_relay_first_desc')}
                    </div>
                </div>
                <div id="settP2pMsg" role="status" style="font-size:12px;margin-top:6px;display:none"></div>
            </div>
        `);
        if (hasAccount) this._loadTotpStatus(targetId);

        // Wire paste-safety radio group
        const curMode = (typeof this.getPasteSafetyMode === 'function') ? this.getPasteSafetyMode() : 'strict';
        const radios = el.querySelectorAll('input[name="pasteSafetyMode"]');
        radios.forEach(r => {
            r.checked = (r.value === curMode);
            r.addEventListener('change', () => {
                if (r.checked) {
                    localStorage.setItem('omt_paste_safety_mode', r.value);
                    const msg = document.getElementById('settPasteSafetyMsg');
                    if (msg) {
                        this.setMsgTone(msg, 'ok');
                        msg.textContent = this.t('settings_paste_safety_mode', { mode: r.value });
                        msg.style.display = 'block';
                        setTimeout(() => { msg.style.display = 'none'; }, 2000);
                    }
                }
            });
        });

        // Wire the P2P opt-out master toggle (#208 §5). Per-device switches
        // moved to the Devices tab's per-device settings modal (devices.js
        // showDeviceSettingsModal) — one entry point per device scope.
        // Pref accessors live in terminal.js (same assembled class); the
        // typeof guards keep partial harnesses renderable.
        const master = document.getElementById('settP2pMaster');
        if (master && typeof this.setP2pDisabled === 'function') {
            master.addEventListener('change', () => {
                this.setP2pDisabled(!master.checked);
            });
        }
        // Relay-first defaults on for the mobile shell (opt-out-able). Keep
        // the actual pref unset until the user touches it so a future default
        // flip still reaches users who never edited it.
        const relayFirst = document.getElementById('settP2pRelayFirst');
        if (relayFirst && typeof this.setP2pRelayFirst === 'function') {
            relayFirst.addEventListener('change', () => {
                this.setP2pRelayFirst(relayFirst.checked);
            });
        }
    }

    async changePassword(triggerBtn) {
        const msg = document.getElementById('settPasswordMsg');
        const cur = document.getElementById('settCurPassword').value;
        const newPw = document.getElementById('settNewPassword').value;
        const confirm = document.getElementById('settConfirmPassword').value;
        if (!cur || !newPw) { this.setMsgTone(msg, 'error'); msg.textContent = this.t('settings_all_fields_required'); msg.style.display = 'block'; return; }
        if (newPw !== confirm) { this.setMsgTone(msg, 'error'); msg.textContent = this.t('settings_new_password_mismatch'); msg.style.display = 'block'; return; }
        const targetId = this._settingsRenderedProfileId || null;
        return this._runExclusiveUiAction('settings:passwordChange', {
            button: triggerBtn || '[data-settings-password-change]',
        }, async () => {
            try {
                await this._settingsAccountApi('PUT', '/api/v1/user/password', { current_password: cur, new_password: newPw }, targetId);
                this.setMsgTone(msg, 'ok');
                msg.textContent = this.t('settings_password_changed');
                msg.style.display = 'block';
                document.getElementById('settCurPassword').value = '';
                document.getElementById('settNewPassword').value = '';
                document.getElementById('settConfirmPassword').value = '';
            } catch (e) {
                this.setMsgTone(msg, 'error');
                msg.textContent = this.t('files_error_prefix', { message: e.message });
                msg.style.display = 'block';
            }
        });
    }

    async logoutAllDevices(triggerBtn) {
        const targetId = this._settingsRenderedProfileId || null;
        return this._runExclusiveUiAction('settings:logoutAllDevices', {
            button: triggerBtn || '[data-settings-logout-all]',
        }, async () => {
            let active;
            try {
                active = this._resolveSettingsAccountTarget(targetId);
            } catch (e) {
                await this.showMessage(this.t('error_title'), e.message, 'error');
                return;
            }
            if (active && !active.isPrimary && active.profile && typeof this._workspaceServerRequest === 'function') {
                if (!await this.showConfirm(this.t('settings_logout_all_title'), this.t('settings_logout_all_desc'))) return;
                try {
                    await this._settingsAccountApi('POST', '/api/v1/user/logout-all', undefined, targetId);
                    await this.showMessage(this.t('settings_logout_all_title'), this.t('settings_profile_saved'));
                } catch (e) {
                    await this.showMessage(this.t('error_title'), e.message, 'error');
                }
                return;
            }
            return this.doLogout(true);
        });
    }

    // Account deletion (#215-3): reveal the confirmation form, then delete
    // via password (+TOTP) or an OAuth reauth grant when the account has a
    // linked identity. On success the server has erased the account and the
    // local identity must go with it.
    async revealDeleteArea() {
        const area = document.getElementById('settDeleteArea');
        if (!area || area.style.display === 'block') return;
        const targetId = this._settingsRenderedProfileId || null;
        area.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="color:var(--omt-subtle);font-size:12px">' + this.tHtml('loading') + '</div>');
        area.style.display = 'block';
        try {
            const active = this._resolveSettingsAccountTarget(targetId);
            const isPrimaryProfile = !active || active.isPrimary;
            const [profile, linksRaw, providersResp] = await Promise.all([
                this._settingsAccountApi('GET', '/api/v1/user/profile', undefined, targetId),
                this._settingsAccountApi('GET', '/api/v1/user/oauth-links', undefined, targetId).catch(() => []),
                this._settingsAccountFetchJson('/auth/providers', targetId).catch(() => ({ providers: [] })),
            ]);
            const links = Array.isArray(linksRaw) ? linksRaw : [];
            const totpEnabled = !!(profile && profile.totp_enabled);
            const linkedProviderIds = new Set((links || []).map((l) => l.provider_id));
            const providers = (providersResp.providers || []).filter((p) => linkedProviderIds.has(p.id));
            const nativeShell = this._oauthCallbackTarget() !== 'browser';
            let html = '';
            html += '<div class="modal-field"><label for="settDeletePassword">' + this.tHtml('settings_delete_account_password') + '</label>'
                + '<input id="settDeletePassword" type="password" autocomplete="current-password"></div>';
            if (totpEnabled) {
                html += '<div class="modal-field"><label for="settDeleteTotp">' + this.tHtml('settings_delete_account_totp') + '</label>'
                    + '<input id="settDeleteTotp" type="text" inputmode="numeric" autocomplete="one-time-code"></div>';
            }
            this._deleteReauthGrant = null;
            if (isPrimaryProfile && providers.length > 0 && nativeShell) {
                html += '<div style="font-size:12px;color:var(--omt-muted);margin:4px 0 6px">' + this.tHtml('settings_delete_account_oauth') + '</div>';
                providers.forEach((p) => {
                    html += `<button type="button" class="modal-btn" style="margin-right:8px;margin-bottom:4px;padding:5px 10px;font-size:12px" data-delete-reauth-id="${this.escAttr(p.id)}" data-delete-reauth-type="${this.escAttr(p.provider_type)}" data-delete-reauth-name="${this.escAttr(p.display_name)}" data-delete-reauth-native-supported="${p.native_callback_supported === true}" data-delete-reauth-native-registered="${p.native_callback_registered === true}" data-act="delete-account-reauth">${this.escHtml(p.display_name)}</button>`;
                });
                html += '<div id="settDeleteReauthMsg" role="status" style="font-size:12px;color:var(--omt-accent);margin-bottom:6px;display:none"></div>';
            }
            html += '<button class="modal-btn settings-danger-btn" data-settings-delete-submit data-act="delete-account-submit">' + this.tHtml('settings_delete_account_submit') + '</button>';
            html += '<div id="settDeleteMsg" role="status" style="font-size:12px;margin-top:8px;display:none"></div>';
            area.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
            area.querySelectorAll('button[data-delete-reauth-id]').forEach((button) => {
                button.addEventListener('click', () => {
                    this.startDeleteReauth({
                        id: button.dataset.deleteReauthId,
                        provider_type: button.dataset.deleteReauthType,
                        display_name: button.dataset.deleteReauthName,
                        native_callback_supported: button.dataset.deleteReauthNativeSupported === 'true',
                        native_callback_registered: button.dataset.deleteReauthNativeRegistered === 'true',
                    });
                });
            });
        } catch (e) {
            area.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="color:var(--omt-danger);font-size:12px">' + this.tHtml('settings_load_failed', { message: e.message }) + '</div>');
        }
    }

    startDeleteReauth(provider) {
        const active = this._resolveSettingsAccountTarget(this._settingsRenderedProfileId || null);
        if (active && !active.isPrimary) return;
        // The grant arrives asynchronously via the OAuth popup callback
        // (_exchangeOAuthCallback resolves this resolver with the one-shot
        // grant). Until then the delete button simply lacks the grant leg.
        this._deleteReauthGrant = null;
        // Hide the PREVIOUS round's success copy in the same synchronous
        // step (codex r10 F2): a fresh verification underway while the old
        // grant is already cleared must not keep showing "verified".
        const staleMsg = document.getElementById('settDeleteReauthMsg');
        if (staleMsg) staleMsg.style.display = 'none';
        // Request generation (codex r9 N1): every start supersedes the
        // previous round. A STALE round's callback — the old flow's late
        // cancellation after this round already verified, or a replayed
        // success — must not touch the CURRENT round's grant or UI. (The
        // install order below is itself load-bearing: _oauthLogin binds the
        // resolver at initiation, codex r8 F2.)
        const round = (this._deleteReauthRound = (this._deleteReauthRound || 0) + 1);
        this._pendingDeleteReauthResolve = (grant) => {
            if (round !== (this._deleteReauthRound || 0)) return;
            this._deleteReauthGrant = grant;
            const msg = document.getElementById('settDeleteReauthMsg');
            if (msg) {
                // A cancelled round is not a verification (codex r9 N2):
                // only a real grant shows the success copy.
                if (grant) {
                    msg.textContent = this.t('settings_delete_account_grant_ok');
                    msg.style.display = 'block';
                } else {
                    msg.style.display = 'none';
                }
            }
        };
        this._oauthLogin(provider, 'reauth:account-delete').catch(() => {});
    }

    async submitDeleteAccount(triggerBtn) {
        const targetId = this._settingsRenderedProfileId || null;
        return this._runExclusiveUiAction('settings:deleteAccount', {
            button: triggerBtn || '[data-settings-delete-submit]',
        }, async () => {
            const passwordInput = document.getElementById('settDeletePassword');
            const totpInput = document.getElementById('settDeleteTotp');
            const msg = document.getElementById('settDeleteMsg');
            const showMsg = (text) => {
                if (!msg) return;
                this.setMsgTone(msg, 'error');
                msg.textContent = text;
                msg.style.display = 'block';
            };
            const password = passwordInput ? passwordInput.value : '';
            // The grant is one-shot server-side: consume it locally on the
            // first submit attempt so a failed confirmation (wrong TOTP)
            // falls back to the password leg or a fresh reauth instead of
            // replaying a dead grant (codex impl r1 P2-2).
            const grant = this._deleteReauthGrant || null;
            this._deleteReauthGrant = null;
            const reauthMsg = document.getElementById('settDeleteReauthMsg');
            if (reauthMsg) reauthMsg.style.display = 'none';
            if (!password && !grant) {
                showMsg(this.t('settings_delete_account_missing_password'));
                return;
            }
            const body = grant
                ? { reauth_grant: grant }
                : { password };
            if (totpInput && totpInput.value) body.totp_code = totpInput.value.trim();
            try {
                const active = this._resolveSettingsAccountTarget(targetId);
                await this._settingsAccountApi('DELETE', '/api/v1/user/account', body, targetId);
                if (active && !active.isPrimary && active.profile) {
                    await this.showMessage(this.t('settings_delete_account_title'), this.t('settings_profile_saved'));
                    this._refreshWorkspaceProfiles?.();
                    this.settingsTab('profile', false, true);
                    return;
                }
                // The server has erased the account: drop the local identity
                // and bounce to login (same cleanup as resetIdentity()).
                this.disconnectTerminal();
                if (this.refreshTimer) {
                    clearInterval(this.refreshTimer);
                    this.refreshTimer = null;
                }
                if (this._usesNativeJwtAuth()) {
                    this._jwtToken = null;
                    localStorage.removeItem('omt_jwt_token');
                    try { sessionStorage.removeItem('omt_oauth_jwt_token'); } catch (_) {}
                }
                try { localStorage.removeItem('omt_identity'); } catch (_) {}
                try { sessionStorage.removeItem('omt_crypto_ready'); } catch (_) {}
                try { localStorage.removeItem('omt_known_hosts'); } catch (_) {}
                this.showLogin();
            } catch (e) {
                showMsg(e.message || this.t('error_title'));
            }
        });
    }

    // OAuth-first accounts: set a first password, confirmed by a reauth
    // grant minted through a linked provider (server-side: POST
    // /api/v1/user/password). Kicks every session — the user signs back in
    // with the new password.
    async setOauthPassword(triggerBtn) {
        const targetId = this._settingsRenderedProfileId || null;
        return this._runExclusiveUiAction('settings:setOauthPassword', {
            button: triggerBtn || '[data-settings-oauth-set-password]',
        }, async () => {
            const active = this._resolveSettingsAccountTarget(targetId);
            if (active && !active.isPrimary) return;
            const password = await this.showPrompt(
                this.t('settings_oauth_set_password_title'),
                this.t('settings_oauth_set_password_prompt'),
                { type: 'password' },
            );
            if (!password) return;
            if (password.length < 8) {
                await this.showMessage(this.t('error_title'), this.t('settings_password_too_short'), 'error');
                return;
            }
            let profile = {};
            try {
                profile = await this.api('GET', '/api/v1/user/profile');
            } catch (_) { /* TOTP requirement falls back to the server's answer */ }
            const links = await this.api('GET', '/api/v1/user/oauth-links').catch(() => []);
            if (!links || links.length === 0) {
                await this.showMessage(this.t('error_title'), this.t('settings_delete_account_missing_password'), 'error');
                return;
            }
            const providersResp = await this._fetch('/auth/providers').then((r) => r.json()).catch(() => ({ providers: [] }));
            const linkedProviderIds = new Set(links.map((l) => l.provider_id));
            const provider = (providersResp.providers || []).find((p) => linkedProviderIds.has(p.id));
            if (!provider || this._oauthCallbackTarget() === 'browser') {
                await this.showMessage(this.t('error_title'), this.t('settings_delete_account_missing_password'), 'error');
                return;
            }
            const grant = await new Promise((resolve) => {
                this._pendingOauthSetPasswordResolve = resolve;
                this._oauthLogin(provider, 'reauth:set-password').catch(() => resolve(null));
            });
            if (!grant) {
                await this.showMessage(this.t('error_title'), this.t('login_failed'), 'error');
                return;
            }
            // TOTP is collected AFTER the OAuth round trip: the provider
            // leg can take minutes and the code would be stale by submit
            // time (codex impl r2). Cancelling here bails out; the minted
            // grant is discarded and expires server-side.
            let totpCode = null;
            if (profile && profile.totp_enabled) {
                // omts requires TOTP on every confirmation leg; without the
                // code the grant would be consumed and then rejected (codex
                // impl r1 P1-1).
                totpCode = await this.showPrompt(
                    this.t('settings_oauth_set_password_title'),
                    this.t('settings_delete_account_totp'),
                    { type: 'text' },
                );
                if (!totpCode) return;
            }
            const body = { password, reauth_grant: grant };
            if (totpCode) body.totp_code = totpCode.trim();
            try {
                await this.api('POST', '/api/v1/user/password', body);
                this.disconnectTerminal();
                if (this.refreshTimer) {
                    clearInterval(this.refreshTimer);
                    this.refreshTimer = null;
                }
                if (this._usesNativeJwtAuth()) {
                    this._jwtToken = null;
                    localStorage.removeItem('omt_jwt_token');
                    try { sessionStorage.removeItem('omt_oauth_jwt_token'); } catch (_) {}
                }
                await this.showMessage(this.t('settings_oauth_set_password_title'), this.t('settings_oauth_set_password_done'));
                this.showLogin();
            } catch (e) {
                await this.showMessage(this.t('error_title'), e.message, 'error');
            }
        });
    }

    async _loadTotpStatus(targetProfileId = null) {
        const area = document.getElementById('settTotpArea');
        const targetId = targetProfileId || this._settingsRenderedProfileId || null;
        try {
            const profile = await this._settingsAccountApi('GET', '/api/v1/user/profile', undefined, targetId);
            if (profile.totp_enabled) {
                area.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
                    <div style="color:var(--omt-accent);font-size:12px;margin-bottom:8px">${this.tHtml('settings_totp_enabled')}</div>
                    <button class="modal-btn" data-settings-totp-disable style="border-color:var(--omt-danger);color:var(--omt-danger)" data-act="totp-disable">${this.tHtml('settings_totp_disable')}</button>
                `);
            } else {
                area.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
                    <div style="color:var(--omt-subtle);font-size:12px;margin-bottom:8px">${this.tHtml('settings_totp_disabled')}</div>
                    <button class="modal-btn primary" data-settings-totp-setup data-act="totp-setup">${this.tHtml('settings_totp_setup')}</button>
                    <div id="settTotpSetup" style="display:none;margin-top:12px"></div>
                `);
            }
        } catch (e) {
            area.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="color:var(--omt-danger);font-size:12px">' + this.tHtml('settings_load_failed', { message: e.message }) + '</div>');
        }
    }

    async setupTotp(triggerBtn) {
        const targetId = this._settingsRenderedProfileId || null;
        return this._runExclusiveUiAction('settings:totpSetup', {
            button: triggerBtn || '[data-settings-totp-setup]',
        }, async () => {
            const password = await this.showPrompt(this.t('settings_totp_setup'), this.t('settings_totp_setup_password_prompt'), { type: 'password' });
            if (!password) return;
            const setupArea = document.getElementById('settTotpSetup');
            setupArea.style.display = 'block';
            setupArea.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<span style="color:var(--omt-subtle);font-size:12px">' + this.tHtml('settings_totp_generating') + '</span>');
            try {
                const data = await this._settingsAccountApi('POST', '/api/v1/user/totp/setup', { password }, targetId);
                setupArea.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
                <div style="margin-bottom:8px">
                    <div style="font-size:11px;color:var(--omt-muted);margin-bottom:4px">${this.tHtml('settings_totp_scan_qr')}</div>
                    <img src="${this.escAttr(data.qr_code || '')}" alt="${this.escAttr(this.t('settings_totp_qr_alt'))}" style="width:200px;height:200px;background:#fff;border-radius:4px;padding:8px;display:block;margin:0 auto 8px auto">
                </div>
                <div style="font-size:11px;color:var(--omt-muted);margin-bottom:4px">${this.tHtml('settings_totp_manual_secret')}</div>
                <div style="display:flex;align-items:center;gap:8px;margin-bottom:12px">
                    <div style="flex:1;background:var(--omt-bg);border:1px solid var(--omt-border);padding:8px;border-radius:2px;font-size:12px;color:var(--omt-text);word-break:break-all">${this.escHtml(data.secret || '')}</div>
                    <button class="modal-btn" style="padding:4px 8px;font-size:11px;white-space:nowrap" data-act="totp-copy-secret" data-secret="${this.escAttr(data.secret || '')}">${this.tHtml('copy')}</button>
                </div>
                <div class="modal-field">
                    <label for="settTotpVerifyCode">${this.tHtml('settings_totp_verify_code')}</label>
                    <input id="settTotpVerifyCode" type="text" inputmode="numeric" autocomplete="one-time-code" pattern="[0-9]{6}" maxlength="6" placeholder="000000" style="text-align:center;letter-spacing:4px">
                </div>
                <button class="modal-btn primary" data-settings-totp-enable data-act="totp-enable">${this.tHtml('settings_totp_enable')}</button>
                <div id="settTotpEnableMsg" role="status" style="font-size:12px;margin-top:8px;display:none"></div>
            `);
            } catch (e) {
                setupArea.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="color:var(--omt-danger);font-size:12px">' + this.tHtml('files_error_prefix', { message: e.message }) + '</div>');
            }
        });
    }

    async enableTotp(triggerBtn) {
        const msg = document.getElementById('settTotpEnableMsg');
        const code = document.getElementById('settTotpVerifyCode').value.trim();
        if (!/^[0-9]{6}$/.test(code)) { this.setMsgTone(msg, 'error'); msg.textContent = this.t('settings_totp_code_required'); msg.style.display = 'block'; return; }
        const targetId = this._settingsRenderedProfileId || null;
        return this._runExclusiveUiAction('settings:totpEnable', {
            button: triggerBtn || '[data-settings-totp-enable]',
        }, async () => {
            const password = await this.showPrompt(this.t('settings_totp_enable'), this.t('settings_totp_enable_password_prompt'), { type: 'password' });
            if (!password) return;
            try {
                await this._settingsAccountApi('POST', '/api/v1/user/totp/enable', { code, password }, targetId);
                this._loadTotpStatus(targetId);
            } catch (e) {
                this.setMsgTone(msg, 'error');
                msg.textContent = this.t('files_error_prefix', { message: e.message });
                msg.style.display = 'block';
            }
        });
    }

    async disableTotp(triggerBtn) {
        const targetId = this._settingsRenderedProfileId || null;
        return this._runExclusiveUiAction('settings:totpDisable', {
            button: triggerBtn || '[data-settings-totp-disable]',
        }, async () => {
            const password = await this.showPrompt(this.t('settings_totp_disable'), this.t('settings_totp_disable_prompt'), { type: 'password' });
            if (!password) return;
            try {
                await this._settingsAccountApi('DELETE', '/api/v1/user/totp', { password }, targetId);
                this._loadTotpStatus(targetId);
            } catch (e) {
                await this.showMessage(this.t('error_title'), e.message, 'error');
            }
        });
    }

    async _renderLinkedSettings(el) {
        if (!this._hasSettingsAccount()) {
            this._settingsRenderedProfileId = null;
            this._renderAccountUnavailableNotice(el, 'linked_accounts');
            return;
        }
        const renderToken = this._identityRenderToken;
        const active = this._activeSettingsAccountProfile();
        const targetId = active ? active.id : null;
        const isPrimaryProfile = !active || active.isPrimary;
        this._settingsRenderedProfileId = targetId;
        if (el?.dataset) el.dataset.settingsProfileId = targetId || '';
        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="color:var(--omt-subtle)">' + this.tHtml('loading') + '</div>');
        try {
            const [links, providersResp] = await Promise.all([
                this._settingsAccountApi('GET', '/api/v1/user/oauth-links', undefined, targetId),
                this._settingsAccountFetchJson('/auth/providers', targetId).catch(() => ({ providers: [] })),
            ]);
            if (renderToken !== this._identityRenderToken) return;
            const providers = providersResp.providers || [];
            let html = '<h3 class="settings-section-title">' + this.tHtml('linked_accounts') + '</h3>' + this._renderActiveProfileHeaderHtml(active) + '<p class="settings-section-desc">' + this.tHtml('settings_linked_desc') + '</p>';
            if (this._pendingLinkedAccountsBanner) {
                html += '<div class="linked-accounts-success-banner">'
                    + this.tHtml(this._pendingLinkedAccountsBanner === 'github_linked'
                        ? 'oauth_notice_github_linked_banner'
                        : 'oauth_notice_linked_banner')
                    + '</div>';
                this._pendingLinkedAccountsBanner = null;
            }
            if (links && links.length > 0) {
                html += links.map(l => {
                    const prov = providers.find(p => p.id === l.provider_id);
                    const provName = prov ? prov.display_name : l.provider_id;
                    return `<div class="settings-account-card">
                        <span style="flex:1;font-size:13px;color:var(--omt-text)">${this.escHtml(provName)} — ${this.escHtml(l.external_username || l.external_user_id)}</span>
                        <button class="modal-btn" data-settings-unlink-oauth="${this.escAttr(l.id)}" style="padding:4px 10px;font-size:11px;border-color:var(--omt-danger);color:var(--omt-danger)" data-act="oauth-unlink" data-arg-id="${this.escAttr(l.id)}">${this.tHtml('settings_unlink')}</button>
                    </div>`;
                }).join('');
            } else {
                html += '<div style="color:var(--omt-subtle);font-size:12px;margin-bottom:12px">' + this.tHtml('settings_linked_none') + '</div>';
            }
            // OAuth-first accounts sign in with a provider and have no known
            // password — offer the reauth-confirmed "set password" flow on the
            // primary account only (browser OAuth popup callbacks target the
            // primary session).
            if (isPrimaryProfile && links && links.length > 0) {
                html += '<div class="settings-security-block" style="margin-top:16px">'
                    + '<h4 class="settings-security-block-title">' + this.tHtml('settings_oauth_set_password_title') + '</h4>'
                    + '<div class="settings-security-block-desc">' + this.tHtml('settings_oauth_set_password_desc') + '</div>'
                    + '<button class="modal-btn" data-settings-oauth-set-password data-act="oauth-set-password">' + this.tHtml('settings_oauth_set_password_action') + '</button>'
                    + '</div>';
            }
            // Show link buttons for providers not yet linked (primary account only)
            const linkedProviderIds = new Set((links || []).map(l => l.provider_id));
            const unlinkable = isPrimaryProfile ? providers.filter(p => !linkedProviderIds.has(p.id)) : [];
            if (unlinkable.length > 0) {
                html += '<div style="margin-top:12px">';
                unlinkable.forEach(p => {
                    html += `<button type="button" data-link-oauth-id="${this.escAttr(p.id)}" data-link-oauth-type="${this.escAttr(p.provider_type)}" data-link-oauth-name="${this.escAttr(p.display_name)}" data-link-oauth-native-supported="${p.native_callback_supported === true}" data-link-oauth-native-registered="${p.native_callback_registered === true}" class="modal-btn primary" style="margin-right:8px;margin-bottom:4px;padding:6px 12px;font-size:12px">${this.tHtml('settings_link_provider', { provider: p.display_name })}</button>`;
                });
                html += '</div>';
            }
            el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
            el.querySelectorAll('button[data-link-oauth-id]').forEach(button => {
                button.addEventListener('click', () => {
                    // Same guard as the login view: double-clicks must not
                    // open several authorize windows.
                    if (button.disabled) return;
                    button.disabled = true;
                    this._oauthLogin({
                        id: button.dataset.linkOauthId,
                        provider_type: button.dataset.linkOauthType,
                        display_name: button.dataset.linkOauthName,
                        // The login view passes these too: without them the shell
                        // flow misclassifies the provider as non-native, then
                        // rejects the server's fixed tauri callback against the
                        // API origin — the link click dies silently.
                        native_callback_supported: button.dataset.linkOauthNativeSupported === 'true',
                        native_callback_registered: button.dataset.linkOauthNativeRegistered === 'true',
                    }, 'link').finally(() => { button.disabled = false; });
                });
            });
        } catch (e) {
            if (renderToken !== this._identityRenderToken) return;
            el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="color:var(--omt-danger)">' + this.tHtml('settings_load_failed', { message: e.message }) + '</div>');
        }
    }

    async unlinkOAuth(linkId, triggerBtn) {
        const targetId = this._settingsRenderedProfileId || null;
        return this._runExclusiveUiAction('settings:unlinkOAuth:' + linkId, {
            button: triggerBtn || `[data-settings-unlink-oauth="${this.escAttr(linkId)}"]`,
        }, async () => {
            if (!await this.showConfirm(this.t('settings_unlink_account_title'), this.t('settings_unlink_account_confirm'))) return;
            try {
                await this._settingsAccountApi('DELETE', '/api/v1/user/oauth-links/' + linkId, undefined, targetId);
                this.settingsTab('linked');
            } catch (e) {
                await this.showMessage(this.t('error_title'), e.message, 'error');
            }
        });
    }

    async _renderTrustedSettings(el) {
        if (!this._hasSettingsAccount()) {
            this._settingsRenderedProfileId = null;
            this._renderAccountUnavailableNotice(el, 'trusted_user_devices');
            return;
        }
        const renderToken = this._identityRenderToken;
        const active = this._activeSettingsAccountProfile();
        const targetId = active ? active.id : null;
        this._settingsRenderedProfileId = targetId;
        if (el?.dataset) el.dataset.settingsProfileId = targetId || '';
        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="color:var(--omt-subtle)">' + this.tHtml('loading') + '</div>');
        try {
            const devices = await this._settingsAccountApi('GET', '/api/v1/user/trusted-devices', undefined, targetId);
            if (renderToken !== this._identityRenderToken) return;
            let html = '<h3 class="settings-section-title">' + this.tHtml('trusted_user_devices') + '</h3>' + this._renderActiveProfileHeaderHtml(active) + '<p class="settings-section-desc">' + this.tHtml('settings_trusted_desc') + '</p>';
            if (devices && devices.length > 0) {
                html += devices.map(d => {
                    const expires = d.expires_at ? new Date(d.expires_at).toLocaleDateString() : 'N/A';
                    const created = d.created_at ? new Date(d.created_at).toLocaleDateString() : '';
                    const lastUsed = d.last_used_at ? new Date(d.last_used_at).toLocaleDateString() : '';
                    const summary = d.user_agent_summary || d.user_agent || d.description || '';
                    const displayName = (d.display_name || summary || this.t('settings_trusted_default_name')).trim();
                    const ip = d.ip || '-';
                    return `<div class="settings-account-card">
                        <div style="flex:1;min-width:0">
                            <div style="font-size:12px;color:var(--omt-text)">${this.escHtml(displayName)}</div>
                            <div style="font-size:10px;color:var(--omt-muted)">${this.escHtml(summary || this.t('settings_trusted_browser_login'))}</div>
                            <div style="font-size:10px;color:var(--omt-subtle)">${this.tHtml('settings_trusted_ip')}: ${this.escHtml(ip)} · ${this.tHtml('settings_trusted_added')}: ${this.escHtml(created)} · ${this.tHtml('settings_trusted_last_used')}: ${this.escHtml(lastUsed || '-')} · ${this.tHtml('settings_trusted_expires')}: ${this.escHtml(expires)}</div>
                        </div>
                        <button class="modal-btn" data-settings-trusted-rename="${this.escAttr(d.id)}" style="padding:4px 10px;font-size:11px" data-act="trusted-rename" data-arg-id="${this.escAttr(d.id)}" data-arg-name="${this.escAttr(displayName)}">${this.tHtml('files_rename')}</button>
                        <button class="modal-btn" data-settings-trusted-revoke="${this.escAttr(d.id)}" style="padding:4px 10px;font-size:11px;border-color:var(--omt-danger);color:var(--omt-danger)" data-act="trusted-revoke" data-arg-id="${this.escAttr(d.id)}">${this.tHtml('device_revoke_title')}</button>
                    </div>`;
                }).join('');
            } else {
                html += '<div style="color:var(--omt-subtle);font-size:12px">' + this.tHtml('settings_trusted_empty') + '</div>';
            }
            el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
        } catch (e) {
            if (renderToken !== this._identityRenderToken) return;
            el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div style="color:var(--omt-danger)">' + this.tHtml('settings_load_failed', { message: e.message }) + '</div>');
        }
    }

    async renameTrustedDevice(id, currentName, triggerBtn) {
        const targetId = this._settingsRenderedProfileId || null;
        return this._runExclusiveUiAction('settings:trustedRename:' + id, {
            button: triggerBtn || `[data-settings-trusted-rename="${this.escAttr(id)}"]`,
        }, async () => {
            const name = await this.showPrompt(this.t('settings_trusted_rename_title'), this.t('settings_trusted_rename_prompt'), { defaultValue: currentName });
            if (name == null || name.trim() === '') return;
            const displayName = name.trim();
            try {
                await this._settingsAccountApi('PATCH', '/api/v1/user/trusted-devices/' + encodeURIComponent(id), {
                    display_name: displayName,
                }, targetId);
                this.settingsTab('trusted');
            } catch (e) {
                await this.showMessage(this.t('error_title'), e.message, 'error');
            }
        });
    }

    async revokeTrustedDevice(id, triggerBtn) {
        const targetId = this._settingsRenderedProfileId || null;
        return this._runExclusiveUiAction('settings:trustedRevoke:' + id, {
            button: triggerBtn || `[data-settings-trusted-revoke="${this.escAttr(id)}"]`,
        }, async () => {
            if (!await this.showConfirm(this.t('settings_trusted_revoke_title'), this.t('settings_trusted_revoke_confirm'))) return;
            try {
                await this._settingsAccountApi('DELETE', '/api/v1/user/trusted-devices/' + encodeURIComponent(id), undefined, targetId);
                this.settingsTab('trusted');
            } catch (e) {
                await this.showMessage(this.t('error_title'), e.message, 'error');
            }
        });
    }

    _pwFieldHtml(id, placeholder) {
        return `<div class="settings-password-field modal-field">
            <label for="${this.escAttr(id)}">${this.escHtml(placeholder)}</label>
            <div class="settings-password-control">
                <input id="${this.escAttr(id)}" type="password" autocomplete="off">
                <button type="button" class="settings-password-toggle" data-act="pw-visibility" data-arg-input="${this.escAttr(id)}" aria-controls="${this.escAttr(id)}" aria-pressed="false">${this.tHtml('show')}</button>
            </div>
        </div>`;
    }

    _togglePwVis(inputId, toggle) {
        const input = document.getElementById(inputId);
        if (input.type === 'password') {
            input.type = 'text';
            toggle.textContent = this.t('hide');
        } else {
            input.type = 'password';
            toggle.textContent = this.t('show');
        }
        toggle.setAttribute('aria-pressed', String(input.type === 'text'));
    }

    _pwStrength(pw) {
        if (!pw) return { level: 0, label: '', color: 'var(--omt-border)' };
        let score = 0;
        if (pw.length >= 4) score++;
        if (pw.length >= 8) score++;
        if (pw.length >= 12) score++;
        if (/[a-z]/.test(pw) && /[A-Z]/.test(pw)) score++;
        if (/[0-9]/.test(pw)) score++;
        if (/[^a-zA-Z0-9]/.test(pw)) score++;
        if (score <= 1) return { level: 1, label: this.t('settings_password_strength_weak'), color: 'var(--omt-danger)' };
        if (score <= 2) return { level: 2, label: this.t('settings_password_strength_fair'), color: 'var(--omt-warm)' };
        if (score <= 4) return { level: 3, label: this.t('settings_password_strength_good'), color: 'var(--omt-warm)' };
        return { level: 4, label: this.t('settings_password_strength_strong'), color: 'var(--omt-accent)' };
    }

    _strengthBarHtml() {
        return `<div id="identityStrength" style="display:flex;align-items:center;gap:8px;margin-top:4px;height:14px">
            <div style="flex:1;display:flex;gap:2px">
                <div class="str-seg" style="flex:1;height:3px;border-radius:1px;background:var(--omt-border);transition:background 0.2s"></div>
                <div class="str-seg" style="flex:1;height:3px;border-radius:1px;background:var(--omt-border);transition:background 0.2s"></div>
                <div class="str-seg" style="flex:1;height:3px;border-radius:1px;background:var(--omt-border);transition:background 0.2s"></div>
                <div class="str-seg" style="flex:1;height:3px;border-radius:1px;background:var(--omt-border);transition:background 0.2s"></div>
            </div>
            <span id="identityStrLabel" style="font-size:10px;color:var(--omt-subtle);min-width:40px"></span>
        </div>`;
    }

    _updateStrengthBar() {
        const pw = document.getElementById('identityPw').value;
        const s = this._pwStrength(pw);
        const segs = document.querySelectorAll('#identityStrength .str-seg');
        segs.forEach((seg, i) => { seg.style.background = i < s.level ? s.color : 'var(--omt-border)'; });
        const label = document.getElementById('identityStrLabel');
        label.textContent = s.label;
        label.style.color = s.color;
    }

    _identityKeyName() {
        // The label now lives in a standalone client name (editable without regenerating the key).
        return this._getClientName();
    }

    _renderIdentityPublicKeyQr(pubkey) {
        try {
            const helper = globalThis.__omtAuthorizePubkey;
            const svg = helper?.renderAuthorizePubkeyQrSvg?.(pubkey, { cellSize: 4, margin: 1 });
            if (typeof svg === 'string' && svg.trim()) return svg;
        } catch (e) {
            console.warn('Settings: failed to render E2E identity public-key QR:', e);
        }
        const msg = this.t ? this.t('e2e_authorize_modal_qr_unavailable') : 'QR generator unavailable. Use the public key text instead.';
        return `<div class="identity-pubkey-qr-fallback">${this.escHtml(msg)}</div>`;
    }

    _identityUsesNativeKey() {
        return this._nativeIdentityBridge === true || this._isTauri === true;
    }

    _identityIsAndroidNative() {
        const info = this._shellInfo;
        if (info && (info.mobile_shell === true || info.platform === 'android')) return true;
        return typeof window !== 'undefined' && window.__omtMobileMode === true;
    }

    _identityCanResetNative() {
        return this._identityIsAndroidNative()
            && this._shellInfo?.mobile_shell === true
            && Number(this._shellInfo?.contract_version || 0) >= 5;
    }

    // Identity export uses the native export commands without a contract floor:
    // on older APKs the invoke fails and the flow shows an "upgrade the app"
    // notice (try/catch fallback, same policy as clipboard_write_text — bumping
    // OMTN_CONTRACT for this would block older APKs from OTA-ing the omta).
    _identityCanExportNative() {
        return this._identityIsAndroidNative()
            && this._shellInfo?.mobile_shell === true;
    }

    _identityRenderIsCurrent(el, token) {
        if (token !== this._identityRenderToken) return false;
        if (this._settingsTab != null && this._settingsTab !== 'identity') return false;
        return document.getElementById('settingsContent') === el;
    }

    _renderIdentitySettings(el, renderToken) {
        const token = renderToken == null
            ? (this._identityRenderToken = (this._identityRenderToken || 0) + 1)
            : renderToken;
        if (this._identityUsesNativeKey()) {
            return this._renderNativeIdentitySettings(el, token);
        }
        return this._renderBrowserIdentitySettings(el);
    }

    _nativeIdentityHeadingHtml() {
        return `<h3 class="settings-section-title">${this.tHtml('e2e_identity')}</h3><p class="settings-key-overview">${this.tHtml('settings_identity_overview')}</p>`;
    }

    // ── #227 B1: custom identity KEY FILE (omtn-desktop only) ──
    // omta owns the UX; native owns the path registration (issue #128 — the
    // renderer never passes key paths to signing commands) and the
    // sensitive-confirm gate. Older omtn lacks the commands: the block
    // silently stays empty.
    _identityKeyFileBridge() {
        if (this._shellInfo?.desktop_shell !== true) return null;
        const bridge = typeof window !== 'undefined' ? window.__omtShellBridge : null;
        const invoke = bridge?.invokeCommand?.(window);
        return typeof invoke === 'function' ? invoke : null;
    }

    // B2-a (gitea#5): global default key selection. Switching the default
    // bumps defaultVersion, which invalidates every follower snapshot in
    // all scopes — the native side enforces the forced confirm; this block
    // only paints the registry. Behind the release flag and a supported
    // registry probe (no version inference).
    // B2-b: with the mobile key-management gates open the same rows gain
    // per-key operations — export THIS key (keyId to the native export),
    // add/change/remove the local passphrase protection, remove an unbound
    // key. All confirms that matter stay native; refusal reasons (e.g. a
    // key still referenced by bindings) surface verbatim.
    async _renderIdentityDefaultKeyBlock(el) {
        const flag = typeof window !== 'undefined'
            && window.__omtIdentityKeys
            && window.__omtIdentityKeys.DEVICE_KEY_BINDING_UI_ENABLED === true;
        if (!flag || this._identityRegistryCapability !== 'supported') return;
        const host = el.querySelector('[data-identity-default-key]');
        if (!host) return;
        const invoke = this._shellInvoke();
        if (typeof invoke !== 'function') return;
        let registry;
        try {
            registry = await invoke('identity_key_registry', {});
        } catch (_) {
            return;
        }
        if (!host.isConnected) return;
        const keys = Array.isArray(registry.keys) ? registry.keys : [];
        // The manage gates need no key at all: an EMPTY registry is exactly
        // the fresh-install state where generate/import must stay reachable
        // (review P2: pointing at Settings from the device page is only
        // useful if Settings offers the actions on an empty list too).
        const manage = typeof this._mobileKeyMgmtUiAvailable === 'function'
            && this._mobileKeyMgmtUiAvailable()
            && typeof this._probeMobileKeyOps === 'function'
            && await this._probeMobileKeyOps(invoke);
        if (!host.isConnected) return;
        if (keys.length < 1 && !manage) {
            host.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="settings-section-desc">${this.escHtml(this.t('device_settings_keys_empty'))}</div>`);
            return;
        }
        // Rename rides its OWN probe (review P2): the generate probe passes
        // on shells that predate identity_key_set_comment (e.g. the 4.3.23
        // dev build) — a rename button that only ever errors is worse than
        // none. The probe is side-effect free: an unregistrarble keyId is
        // refused with identity_key_not_found BEFORE any write or dialog.
        const renameOk = manage
            && typeof this._probeIdentityKeyRename === 'function'
            && await this._probeIdentityKeyRename(invoke);
        if (!host.isConnected) return;
        const fp = (pub) => {
            try {
                const f = window.__omtAuthorizePubkey && window.__omtAuthorizePubkey.sshFingerprint;
                return typeof f === 'function' ? String(f(pub) || '') : '';
            } catch (_) { return ''; }
        };
        const isDefault = (k) => (registry.defaultKeyId === k.keyId)
            || (!registry.defaultKeyId && keys.length === 1);
        const opsHtml = (k) => manage ? `
            ${renameOk ? `<button type="button" class="modal-btn" style="padding:3px 8px;font-size:10px" data-identity-key-op="rename" data-identity-key-id="${this.escAttr(k.keyId)}">${this.tHtml('settings_identity_keys_rename')}</button>` : ''}
            <button type="button" class="modal-btn" style="padding:3px 8px;font-size:10px" data-identity-key-op="protect" data-identity-key-id="${this.escAttr(k.keyId)}">${this.tHtml('settings_identity_keys_protection')}</button>
            ${k.encrypted === true ? `<button type="button" class="modal-btn" style="padding:3px 8px;font-size:10px" data-identity-key-op="unprotect" data-identity-key-id="${this.escAttr(k.keyId)}">${this.tHtml('settings_identity_keys_protection_off')}</button>` : ''}
            <button type="button" class="modal-btn" style="padding:3px 8px;font-size:10px" data-identity-key-op="export" data-identity-key-id="${this.escAttr(k.keyId)}">${this.tHtml('device_settings_keys_export')}</button>
            <button type="button" class="modal-btn" style="padding:3px 8px;font-size:10px;border-color:var(--omt-danger);color:var(--omt-danger)" data-identity-key-op="remove" data-identity-key-id="${this.escAttr(k.keyId)}">${this.tHtml('settings_identity_keys_remove')}</button>` : '';
        // The ops buttons live OUTSIDE the <label>: a label's implicit
        // activation would forward any text-area click to its first
        // labelable descendant (the protect button) and surprise-fire the
        // passphrase flow. The label keeps only text + radio.
        const rows = keys.map((k) => `
            <div class="st-row-wide">
                <label style="display:flex;align-items:center;gap:16px;flex:1 1 auto;min-width:0;cursor:pointer">
                    <div class="st-row-text">
                        <div class="st-row-title">${this.escHtml(k.comment || this.t('device_settings_keys_unnamed'))}${isDefault(k) ? ` <span style="font-size:10px;color:var(--omt-accent)">[${this.escHtml(this.t('settings_identity_keys_default_tag'))}]</span>` : ''}</div>
                        <div class="st-row-desc">${this.escHtml(fp(k.pubkeySsh))}${k.source === 'auto' ? ' · ' + this.escHtml(this.t('device_settings_keys_tag_auto')) : ''}${k.encrypted ? ' · ' + this.escHtml(this.t('device_settings_keys_tag_encrypted')) : ' · ' + this.escHtml(this.t('device_settings_keys_tag_unprotected'))}</div>
                    </div>
                    <input type="radio" name="identityDefaultKeyPick" value="${this.escAttr(k.keyId)}"
                        ${isDefault(k) ? 'checked' : ''}>
                </label>
                <div style="display:flex;gap:4px;align-items:center;flex-wrap:wrap;justify-content:flex-end">${opsHtml(k)}</div>
            </div>`).join('');
        // Issue #13: the key lifecycle lives HERE (Settings), not on the
        // per-device page — generate/import moved over from devices.js and
        // import finally takes a display name (it used to hardcode
        // comment:null, leaving every pasted key stuck as "Unnamed").
        const manageHtml = manage ? `
            <div class="settings-actions" style="margin-top:8px;border-top:1px solid var(--omt-border);padding-top:8px">
                <button type="button" class="modal-btn" data-identity-keys-generate>${this.escHtml(this.t('device_settings_keys_generate'))}</button>
                <button type="button" class="modal-btn" data-identity-keys-import>${this.escHtml(this.t('device_settings_keys_import'))}</button>
            </div>
            <div data-identity-keys-genform hidden style="margin-top:8px">
                <div class="modal-field" style="margin-bottom:6px">
                    <label>${this.escHtml(this.t('device_settings_keys_gen_comment'))}</label>
                    <input type="text" data-ik-gen-comment spellcheck="false" maxlength="128"
                        placeholder="${this.escAttr(this.t('device_settings_keys_gen_comment_placeholder'))}">
                </div>
                <div class="modal-field" style="margin-bottom:6px">
                    <label>${this.escHtml(this.t('device_settings_keys_gen_passphrase'))}</label>
                    <input type="password" data-ik-gen-pw autocomplete="off">
                </div>
                <div class="modal-field" style="margin-bottom:6px">
                    <label>${this.escHtml(this.t('device_settings_keys_gen_passphrase_confirm'))}</label>
                    <input type="password" data-ik-gen-pw2 autocomplete="off">
                </div>
                <label style="display:flex;align-items:center;gap:6px;font-size:11px;color:var(--omt-muted);cursor:pointer;user-select:none">
                    <input type="checkbox" data-ik-gen-unprotected> ${this.escHtml(this.t('device_settings_keys_gen_unprotected'))}
                </label>
                <div class="settings-actions" style="margin-top:8px">
                    <button type="button" class="modal-btn primary" data-ik-gen-submit>${this.escHtml(this.t('device_settings_keys_gen_submit'))}</button>
                    <button type="button" class="modal-btn" data-ik-gen-cancel>${this.escHtml(this.t('cancel'))}</button>
                </div>
            </div>
            <div data-identity-keys-importform hidden style="margin-top:8px">
                <div class="modal-field" style="margin-bottom:6px">
                    <label>${this.escHtml(this.t('settings_identity_keys_import_name_label'))}</label>
                    <input type="text" data-ik-import-name spellcheck="false" maxlength="128"
                        placeholder="${this.escAttr(this.t('device_settings_keys_gen_comment_placeholder'))}">
                </div>
                <div class="modal-field" style="margin-bottom:6px">
                    <label>${this.escHtml(this.t('device_settings_keys_import_label'))}</label>
                    <textarea data-ik-import-text rows="4" spellcheck="false" style="width:100%;box-sizing:border-box;font-size:12px;font-family:'Fira Code',monospace;background:var(--omt-bg);border:1px solid var(--omt-border);border-radius:2px;padding:6px 8px;color:var(--omt-text)"></textarea>
                </div>
                <div class="modal-field" style="margin-bottom:6px">
                    <label>${this.escHtml(this.t('device_settings_keys_import_passphrase'))}</label>
                    <input type="password" data-ik-import-pass autocomplete="off"
                        placeholder="${this.escAttr(this.t('device_settings_keys_import_pass_hint'))}">
                </div>
                <div class="settings-actions">
                    <button type="button" class="modal-btn" data-ik-import-file>${this.escHtml(this.t('device_settings_keys_import_pick'))}</button>
                    <button type="button" class="modal-btn primary" data-ik-import-submit>${this.escHtml(this.t('device_settings_keys_import_submit'))}</button>
                    <button type="button" class="modal-btn" data-ik-import-cancel>${this.escHtml(this.t('cancel'))}</button>
                    <input type="file" data-ik-import-input accept=".pem,.key,.json,.txt,text/plain,application/json" hidden>
                </div>
            </div>` : '';
        host.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="settings-section-title" style="font-size:13px;margin:16px 0 4px">${this.escHtml(this.t('settings_identity_default_title'))}</div>
            <div class="settings-section-desc">${this.escHtml(this.t('settings_identity_default_desc'))}</div>
            ${keys.length ? `<div style="margin:8px 0">${rows}</div>
            <div class="settings-actions">
                <button type="button" class="modal-btn primary" data-identity-default-set>${this.escHtml(this.t('settings_identity_default_set'))}</button>
            </div>` : `<div class="settings-section-desc" style="margin:8px 0">${this.escHtml(this.t('device_settings_keys_empty'))}</div>`}
            ${manageHtml}
            <div data-identity-default-msg class="settings-section-desc" style="margin:4px 0 0"></div>`);
        const btn = host.querySelector('[data-identity-default-set]');
        const msg = () => host.querySelector('[data-identity-default-msg]');
        if (btn) {
            btn.addEventListener('click', async () => {
                const picked = host.querySelector('input[name="identityDefaultKeyPick"]:checked');
                if (!picked) return;
                btn.disabled = true;
                try {
                    if (msg()) msg().textContent = this.t('settings_keyfile_confirm_wait');
                    await invoke('identity_default_key_set', { keyId: picked.value });
                    if (msg()) msg().textContent = this.t('settings_identity_default_ok');
                } catch (e) {
                    if (msg()) msg().textContent = String((e && e.message) || e);
                    btn.disabled = false;
                }
            });
        }
        if (manage) {
            this._wireIdentityKeyOps(host, invoke);
            this._wireIdentityKeyForms(host, invoke);
        }
    }

    // Issue #13: generate/import forms for the key-management block —
    // moved from the per-device page (which is back to a pure binding
    // picker). Same contracts as before: native confirms and refuses
    // verbatim; import finally takes a display name; the passphrase only
    // unseals an encrypted OpenSSH arm at parse time.
    _wireIdentityKeyForms(host, invoke) {
        const say = (text, isError) => {
            const el = host.querySelector('[data-identity-default-msg]');
            if (!el) return;
            el.style.color = isError ? 'var(--omt-danger)' : 'var(--omt-accent)';
            el.textContent = text;
        };
        const genForm = host.querySelector('[data-identity-keys-genform]');
        const importForm = host.querySelector('[data-identity-keys-importform]');
        const rerender = () => this._renderIdentityDefaultKeyBlock(host.parentElement);
        host.querySelector('[data-identity-keys-generate]')?.addEventListener('click', () => {
            importForm.hidden = true;
            genForm.hidden = !genForm.hidden;
        });
        host.querySelector('[data-identity-keys-import]')?.addEventListener('click', () => {
            genForm.hidden = true;
            importForm.hidden = !importForm.hidden;
        });
        host.querySelector('[data-ik-gen-cancel]')?.addEventListener('click', () => { genForm.hidden = true; });
        host.querySelector('[data-ik-import-cancel]')?.addEventListener('click', () => { importForm.hidden = true; });
        const importInput = host.querySelector('[data-ik-import-input]');
        host.querySelector('[data-ik-import-file]')?.addEventListener('click', () => importInput?.click());
        importInput?.addEventListener('change', async (ev) => {
            const file = ev.target.files && ev.target.files[0];
            ev.target.value = '';
            if (!file) return;
            try {
                const text = await new Promise((resolve, reject) => {
                    const reader = new FileReader();
                    reader.onload = () => resolve(String(reader.result || ''));
                    reader.onerror = () => reject(reader.error || new Error('read failed'));
                    reader.readAsText(file);
                });
                const area = host.querySelector('[data-ik-import-text]');
                if (area) area.value = text;
            } catch (e) {
                say(String((e && e.message) || e), true);
            }
        });
        host.querySelector('[data-ik-gen-submit]')?.addEventListener('click', async (ev) => {
            const btn = ev.currentTarget;
            const comment = String(host.querySelector('[data-ik-gen-comment]')?.value || '').trim();
            const pw = host.querySelector('[data-ik-gen-pw]')?.value || '';
            const pw2 = host.querySelector('[data-ik-gen-pw2]')?.value || '';
            const unprotected = host.querySelector('[data-ik-gen-unprotected]')?.checked === true;
            // Native requires the choice to be EXPLICIT either way: an
            // absent passphrase is never "no protection by default".
            let protect;
            if (unprotected) {
                protect = { noneExplicit: true };
            } else if (!pw || !pw2) {
                say(this.t('device_settings_keys_gen_empty'), true);
                return;
            } else if (pw !== pw2) {
                say(this.t('device_settings_keys_gen_mismatch'), true);
                return;
            } else {
                protect = { passphrase: pw };
            }
            btn.disabled = true;
            try {
                await invoke('identity_key_generate', { comment: comment || null, protect });
                say(this.t('device_settings_keys_gen_done'));
                genForm.hidden = true;
                void rerender();
            } catch (e) {
                say(String((e && e.message) || e), true);
                btn.disabled = false;
            }
        });
        host.querySelector('[data-ik-import-submit]')?.addEventListener('click', async (ev) => {
            const btn = ev.currentTarget;
            const textEl = host.querySelector('[data-ik-import-text]');
            const passEl = host.querySelector('[data-ik-import-pass]');
            const nameEl = host.querySelector('[data-ik-import-name]');
            const text = String(textEl?.value || '').trim();
            if (!text) {
                say(this.t('device_settings_keys_import_empty'), true);
                return;
            }
            const name = String(nameEl?.value || '').trim();
            const pass = String(passEl?.value || '');
            btn.disabled = true;
            try {
                await invoke('identity_key_import', {
                    pemOrJwk: text,
                    comment: name || null,
                    ...(pass ? { passphrase: pass } : {}),
                });
                say(this.t('device_settings_keys_import_done'));
                importForm.hidden = true;
                if (textEl) textEl.value = '';
                if (passEl) passEl.value = '';
                if (nameEl) nameEl.value = '';
                void rerender();
            } catch (e) {
                const detail = String((e && e.message) || e);
                if (detail === 'passphrase_required') {
                    say(this.t('device_settings_keys_import_pass_required'), true);
                } else if (detail === 'passphrase_invalid') {
                    say(this.t('device_settings_keys_import_pass_invalid'), true);
                } else {
                    say(detail, true);
                }
                btn.disabled = false;
            }
        });
    }

    // B2-b: per-key operations for the global key list (mobile key
    // management; the commands exist only on the new omtn — the caller has
    // already probed). Export reuses the full native export flow with the
    // row's keyId; protection add/change needs the CURRENT passphrase only
    // when the key is already sealed, stripping shows an explicit page-side
    // warning before the native `identity-key-protection-off` confirm.
    _wireIdentityKeyOps(host, invoke) {
        const msg = () => host.querySelector('[data-identity-default-msg]');
        const say = (text, isError) => {
            const el = msg();
            if (!el) return;
            el.style.color = isError ? 'var(--omt-danger)' : 'var(--omt-accent)';
            el.textContent = text;
        };
        host.querySelectorAll('[data-identity-key-op]').forEach((opBtn) => {
            opBtn.addEventListener('click', async (ev) => {
                ev.preventDefault();
                ev.stopPropagation(); // the row is a <label> for the radio
                const keyId = opBtn.getAttribute('data-identity-key-id');
                const op = opBtn.getAttribute('data-identity-key-op');
                // The registry entry as rendered (protection state drives the
                // flows); a stale view fails loudly in the native plan phase.
                let registry = null;
                try { registry = await invoke('identity_key_registry', {}); } catch (_) { /* below */ }
                const k = registry && Array.isArray(registry.keys)
                    ? registry.keys.find((e) => e && e.keyId === keyId) : null;
                if (!k) {
                    say(this.t('settings_identity_keys_gone'), true);
                    return;
                }
                try {
                    if (op === 'rename') {
                        // Display-only rename (issue #13): no native dialog
                        // needed — nothing about the trust anchor changes.
                        const name = await this.showPrompt(
                            this.t('settings_identity_keys_rename_prompt_title'),
                            this.t('settings_identity_keys_rename_prompt_body'),
                            { defaultValue: k.comment || '' });
                        if (name === null) return; // cancel — nothing changes
                        await invoke('identity_key_set_comment', {
                            keyId: k.keyId,
                            comment: String(name).trim() || null,
                        });
                        say(this.t('settings_identity_keys_rename_done'));
                        void this._renderIdentityDefaultKeyBlock(host.parentElement);
                        return;
                    }
                    if (op === 'export') {
                        if (typeof this._identityExportNative === 'function') {
                            await this._identityExportNative(opBtn, keyId);
                        }
                        return;
                    }
                    if (op === 'remove') {
                        // Native refuses while any binding references the key
                        // or it is the effective default — its refusal names
                        // the reason; we only surface it.
                        await invoke('identity_key_remove', { keyId });
                        say(this.t('settings_identity_keys_remove_done'));
                        void this._renderIdentityDefaultKeyBlock(host.parentElement);
                        return;
                    }
                    if (op === 'protect' || op === 'unprotect') {
                        const changed = await this._identityKeyProtectionFlow(k, invoke, say, op === 'unprotect');
                        // codex P3: the row's protection state (tags, the
                        // remove-protection button) is stale until re-render —
                        // but only on a REAL change, so a refused flow's
                        // status message survives.
                        if (changed) void this._renderIdentityDefaultKeyBlock(host.parentElement);
                        return;
                    }
                } catch (e) {
                    say(String((e && e.message) || e), true);
                }
            });
        });
    }

    // Add / change / remove a key's LOCAL protection passphrase (b2b §3).
    // `strip` = the explicit "remove protection" button: a page-side confirm
    // spelling out the downgrade, then the current passphrase, then the
    // native `identity-key-protection-off` confirm still applies. The LOCAL
    // passphrase is independent of any BACKUP envelope passphrase (issue
    // 移动端节) — the copy says so at first mention. Cancelling any prompt
    // leaves the key untouched.
    // Returns true when the protection actually changed (applied); false
    // on any cancel/mismatch — callers re-render the list ONLY on a real
    // change, so status messages from a refused flow survive on screen.
    async _identityKeyProtectionFlow(k, invoke, say, strip) {
        // Only a SEALED key has a current passphrase to prove — a plaintext
        // key's `current` stays null WITHOUT any prompt, which must not be
        // confused with the user cancelling the prompt.
        const needsCurrent = k.encrypted === true;
        const current = needsCurrent
            ? await this.showPrompt(
                this.t('settings_identity_keys_protect_current_title'),
                this.t('settings_identity_keys_protect_current_body'),
                { type: 'password' })
            : null;
        if (needsCurrent && current === null) return false; // cancel — no change
        if (strip) {
            if (!await this.showConfirm(
                this.t('settings_identity_keys_protection_off_title'),
                this.t('settings_identity_keys_protection_off_confirm'))) return;
            await invoke('identity_key_set_protection', {
                keyId: k.keyId,
                protect: { noneExplicit: true },
                currentPassphrase: current,
            });
            say(this.t('settings_identity_keys_protection_done'));
            return true;
        }
        const pw = await this.showPrompt(
            this.t('settings_identity_keys_protect_new_title'),
            this.t('settings_identity_keys_protect_new_body'),
            { type: 'password' });
        if (pw === null || !pw) return; // cancel or empty — nothing changes
        const pw2 = await this.showPrompt(
            this.t('settings_identity_keys_protect_confirm_title'),
            this.t('settings_identity_keys_protect_confirm_body'),
            { type: 'password' });
        if (pw2 === null) return false;
        if (pw !== pw2) {
            say(this.t('device_settings_keys_gen_mismatch'), true);
            return false;
        }
        await invoke('identity_key_set_protection', {
            keyId: k.keyId,
            protect: { passphrase: pw },
            currentPassphrase: current,
        });
        say(this.t('settings_identity_keys_protection_done'));
        return true;
    }

    async _renderIdentityCustomKeyBlock(el) {
        const invoke = this._identityKeyFileBridge();
        if (!invoke) return;
        let status;
        try {
            status = await invoke('identity_custom_key_status');
        } catch (_) {
            return; // older omtn — keep today's single-key settings only
        }
        if (!el.isConnected) return;
        const host = el.querySelector('[data-identity-keyfile]');
        if (!host) return;
        const fileLine = status && status.path
            ? `${this.escHtml(status.path)}${status.live === false
                ? `<div style="color:var(--omt-warm);font-size:11px;margin-top:2px">${this.tHtml('settings_keyfile_problem')}</div>`
                : ''}`
            : this.tHtml('settings_keyfile_auto');
        host.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="settings-field-label">${this.tHtml('settings_keyfile_title')}</div>
            <div style="font-size:11px;color:var(--omt-subtle);margin-bottom:6px">${this.tHtml('settings_keyfile_desc')}</div>
            <div style="font-size:12px;font-family:'Fira Code',monospace;word-break:break-all;margin-bottom:6px">${fileLine}</div>
            <div style="display:flex;gap:8px;flex-wrap:wrap">
                <button type="button" class="modal-btn" style="padding:6px 12px;font-size:12px" data-act="identity-keyfile-pick">${this.tHtml('settings_keyfile_pick')}</button>
                ${status && status.path ? `<button type="button" class="modal-btn" style="padding:6px 12px;font-size:12px" data-act="identity-keyfile-clear">${this.tHtml('settings_keyfile_clear')}</button>` : ''}
            </div>
            <div data-identity-keyfile-msg style="font-size:11px;color:var(--omt-subtle);margin-top:4px"></div>`);

    }

    // data-act handlers (registered in _dataActSettings) — the buttons are
    // dispatched through the shared delegation, so no direct addEventListener
    // here (a direct binding would double-fire alongside the data-act one).
    async _identityKeyfilePick(btn) {
        // Same bridge acquisition as the render path — `invoke` is NOT a
        // global in the assembled bundle (real-device finding).
        const invoke = this._identityKeyFileBridge();
        if (!invoke) return;
        const host = btn.closest('[data-identity-keyfile]');
        if (!host) return;
        const msg = () => host.querySelector('[data-identity-keyfile-msg]');
        try {
            const picked = await invoke('identity_custom_key_pick');
            if (!picked) return;
            if (msg()) msg().textContent = this.t('settings_keyfile_confirm_wait');
            await invoke('identity_custom_key_set', { path: picked });
            if (msg()) msg().textContent = this.t('settings_keyfile_set_ok');
            void this._renderIdentityCustomKeyBlock(host.parentElement);
        } catch (e) {
            if (msg()) msg().textContent = this._nativeErrorText(e);
        }
    }

    async _identityKeyfileClear(btn) {
        const invoke = this._identityKeyFileBridge();
        if (!invoke) return;
        const host = btn.closest('[data-identity-keyfile]');
        if (!host) return;
        const msg = () => host.querySelector('[data-identity-keyfile-msg]');
        try {
            if (msg()) msg().textContent = this.t('settings_keyfile_confirm_wait');
            await invoke('identity_custom_key_clear');
            if (msg()) msg().textContent = this.t('settings_keyfile_clear_ok');
            void this._renderIdentityCustomKeyBlock(host.parentElement);
        } catch (e) {
            if (msg()) msg().textContent = this._nativeErrorText(e);
        }
    }

    _renderNativeIdentitySettings(el, token, initialPublicKey = null, noticeKey = null) {
        const canReset = this._identityCanResetNative();
        const canExport = this._identityCanExportNative();
        const heading = this._nativeIdentityHeadingHtml();
        const descriptionKey = canReset
            ? 'settings_identity_native_android_desc'
            : 'settings_identity_native_desc';
        const resetHtml = canReset
            ? `<button class="modal-btn" data-settings-native-identity-reset style="border-color:var(--omt-danger);color:var(--omt-danger)" data-act="identity-native-reset">${this.tHtml('settings_identity_native_reset')}</button>`
            : `<div class="settings-section-desc">${this.tHtml('settings_identity_native_read_only')}</div>`;
        const exportHtml = canExport
            ? `<button class="modal-btn" data-settings-native-identity-export style="padding:6px 12px;font-size:12px" data-act="identity-native-export">${this.tHtml('settings_identity_export')}</button>`
            : '';
        // Native identity import (parity with the browser branch): adopt a
        // backup's private key as this app's native identity. The omtn side
        // gates it behind the "import-identity" sensitive confirmation.
        const importHtml = `<button class="modal-btn" data-settings-native-identity-import style="padding:6px 12px;font-size:12px" data-act="identity-native-import">${this.tHtml('settings_identity_import')}</button>
                <input type="file" id="nativeIdentityImportFile" accept="application/json,.json,.pem,.key,text/plain" style="display:none">`;

        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`${heading}
            <div class="settings-section-desc">${this.tHtml(descriptionKey)}</div>
            <div data-settings-native-identity-state style="font-size:12px;color:var(--omt-subtle)">${this.tHtml('loading')}</div>`);

        const publicKeyPromise = initialPublicKey
            ? Promise.resolve(initialPublicKey)
            : Promise.resolve().then(() => {
                if (typeof this._getIdentityPublicKeySSH !== 'function') {
                    throw new Error('native identity bridge unavailable');
                }
                // B2-a §2: settings shows the GLOBAL default identity —
                // the explicit sentinel bypasses the device-binding guard.
                return this._getIdentityPublicKeySSH({ global: true });
            });

        return publicKeyPromise.then((rawPublicKey) => {
            if (!this._identityRenderIsCurrent(el, token)) return;
            const publicKey = String(rawPublicKey || '').trim();
            if (!publicKey) throw new Error(this.t('settings_identity_native_unavailable'));
            // The native layer appends the optional comment after the key b64
            // (`ssh-ed25519 <key> <comment>`). Pull it back out for the editor.
            const commentMatch = publicKey.match(/^(?:ssh-ed25519|ecdsa-sha2-nistp384)\s+\S+\s*(.*)$/);
            const currentComment = commentMatch ? commentMatch[1].trim() : '';
            const qrHtml = this._renderIdentityPublicKeyQr(publicKey);
            const noticeHtml = noticeKey
                ? `<div class="settings-section-desc" data-settings-native-identity-notice>${this.tHtml(noticeKey)}</div>`
                : '';
            const statusHtml = `<span style="color:var(--omt-accent)">${this.tHtml('settings_identity_ready')}</span>`;
            el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`${heading}
                <div class="identity-summary">
                    <div class="identity-key-main">
                        <div class="identity-key-head">
                            <strong>${this.tHtml('settings_identity_public_key')}</strong>
                            ${statusHtml}
                            <button type="button" class="modal-btn identity-pubkey-copy" data-settings-identity-copy>${this.tHtml('copy')}</button>
                        </div>
                        <div id="identityPubkey" class="identity-pubkey-text">${this.escHtml(publicKey)}</div>
                    <label for="nativeIdentityComment" class="settings-field-label">${this.tHtml('settings_identity_native_comment')}</label>
                    <div class="settings-inline-field">
                        <input id="nativeIdentityComment" type="text" spellcheck="false" value="${this.escAttr(currentComment)}" placeholder="${this.escAttr(this.t('settings_identity_native_comment_placeholder'))}" style="flex:1;font-size:12px;background:var(--omt-bg);border:1px solid var(--omt-border);border-radius:2px;padding:6px 8px;color:var(--omt-text);font-family:'Fira Code',monospace">
                        <button type="button" class="modal-btn primary" data-settings-native-identity-comment-save style="padding:6px 12px;font-size:12px;white-space:nowrap" data-act="identity-native-comment-save">${this.tHtml('save')}</button>
                    </div>
                    <div style="font-size:10px;color:var(--omt-subtle);margin-top:4px">${this.tHtml('settings_identity_native_comment_hint')}</div>
                </div>
                        <div class="identity-pubkey-qr" data-identity-pubkey-qr>
                            <div class="identity-pubkey-qr-label">${this.tHtml('settings_identity_public_key_qr')}</div>
                            <div class="identity-pubkey-qr-box">${qrHtml}</div>
                            <div class="identity-pubkey-qr-hint">${this.tHtml('settings_identity_public_key_qr_hint')}</div>
                        </div>
                </div>
                <details class="identity-more"><summary>${this.tHtml('identity_more')}</summary>
                    <p>${this.tHtml(descriptionKey)}</p>
                    ${noticeHtml}
                </details>
                <div class="settings-actions">
                    ${resetHtml}
                    ${exportHtml}
                    ${importHtml}
                    <div data-settings-native-identity-message class="settings-section-desc" style="margin:0"></div>
                </div>
                <div data-identity-keyfile style="margin-top:16px"></div>
                <div data-identity-default-key></div>
                ${canExport ? `<div class="settings-section-desc" style="margin-top:8px">${this.tHtml('settings_identity_export_native_hint')}</div>` : ''}`);

            const nativeImportInput = el.querySelector('#nativeIdentityImportFile');
            if (nativeImportInput) {
                nativeImportInput.addEventListener('change', (ev) => this._identityNativeImportFileChanged(ev));
            }
            this._renderIdentityCustomKeyBlock(el);
            void this._renderIdentityDefaultKeyBlock(el);
            this._settingsRememberValues(['nativeIdentityComment']);
            const copyButton = el.querySelector('[data-settings-identity-copy]');
            if (copyButton) {
                copyButton.addEventListener('click', async () => {
                    const clipboard = typeof navigator !== 'undefined' ? navigator.clipboard : null;
                    if (!clipboard || typeof clipboard.writeText !== 'function') {
                        copyButton.textContent = this.t('copy_failed');
                        return;
                    }
                    try {
                        await clipboard.writeText(publicKey);
                        copyButton.textContent = this.t('copied');
                        setTimeout(() => {
                            if (copyButton.isConnected) copyButton.textContent = this.t('copy');
                        }, 1500);
                    } catch (_) {
                        copyButton.textContent = this.t('copy_failed');
                    }
                });
            }
        }).catch((error) => {
            if (!this._identityRenderIsCurrent(el, token)) return;
            const detail = error && error.message ? error.message : String(error || '');
            // #227: a cancelled unlock / unreadable key file is not the same
            // as "no native identity" — show the actual reason instead.
            // Native error details can embed file names — escape them.
            const stateText = this._isIdentityUnlockError(error)
                ? this.escHtml(detail)
                : this.tHtml('settings_identity_native_unavailable');
            el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`${heading}
                <div class="settings-section-desc">${this.tHtml(descriptionKey)}</div>
                <div data-settings-native-identity-state class="settings-section-desc" style="color:var(--omt-danger)">${stateText}</div>
                <div data-settings-native-identity-message class="settings-section-desc">${this._isIdentityUnlockError(error) ? '' : this.escHtml(detail)}</div>
                ${canReset ? `<button class="modal-btn" data-settings-native-identity-reset style="border-color:var(--omt-danger);color:var(--omt-danger)" data-act="identity-native-reset">${this.tHtml('settings_identity_native_reset')}</button>` : `<div class="settings-section-desc">${this.tHtml('settings_identity_native_read_only')}</div>`}
                <div data-identity-keyfile style="margin-top:16px"></div>
                <div data-identity-default-key></div>`);
            // The Key file block must render even when the identity itself
            // fails to load (codex review 2026-09-13): a broken custom key
            // file is exactly the situation where the user needs the
            // re-pick / back-to-auto recovery buttons.
            this._renderIdentityCustomKeyBlock(el);
            void this._renderIdentityDefaultKeyBlock(el);
        });
    }

    _renderBrowserIdentitySettings(el) {
        const stored = localStorage.getItem('omt_identity');
        const data = stored ? JSON.parse(stored) : null;
        const hasIdentity = data && data.public_key && !data._pending;
        const isEncrypted = this._isIdentityEncrypted();
        const unlocked = this.cryptoReady && this._identity;

        let statusHtml;
        let actionsHtml;

        if (unlocked || (hasIdentity && !isEncrypted)) {
            // Auto-load if unprotected but not yet loaded
            if (!unlocked && !isEncrypted) this._loadIdentity();
            const pubkey = this._identityPublicKeyWithClientName();
            const keyName = this._identityKeyName();
            const protLabel = isEncrypted ? this.t('settings_identity_password_protected') : this.t('settings_identity_unprotected');
            const protColor = isEncrypted ? 'var(--omt-accent)' : 'var(--omt-warm)';
            const qrHtml = this._renderIdentityPublicKeyQr(pubkey);
            statusHtml = `<span style="color:var(--omt-accent)">${this.tHtml('settings_identity_ready')}</span>` +
                (keyName ? ` <span style="color:var(--omt-muted);font-size:11px">(${this.escHtml(keyName)})</span>` : '') +
                ` <span style="color:${protColor};font-size:10px">[${this.escHtml(protLabel)}]</span>`;
            actionsHtml = `
                <div style="margin-bottom:16px">
                    <div style="font-size:11px;color:var(--omt-muted);margin-bottom:4px">${this.tHtml('settings_identity_public_key')}</div>
                    <div class="identity-pubkey-layout">
                        <div class="identity-pubkey-text-row">
                            <div id="identityPubkey" class="identity-pubkey-text">${this.escHtml(pubkey)}</div>
                            <button class="modal-btn identity-pubkey-copy" data-act="identity-copy-pubkey">${this.tHtml('copy')}</button>
                        </div>
                        <div class="identity-pubkey-qr" data-identity-pubkey-qr>
                            <div class="identity-pubkey-qr-label">${this.tHtml('settings_identity_public_key_qr')}</div>
                            <div class="identity-pubkey-qr-box">${qrHtml}</div>
                            <div class="identity-pubkey-qr-hint">${this.tHtml('settings_identity_public_key_qr_hint')}</div>
                        </div>
                    </div>
                    <div style="margin-top:12px">
                        <label for="identityClientName" class="settings-field-label">${this.tHtml('settings_identity_client_name')}</label>
                        <div class="settings-inline-field">
                            <input id="identityClientName" type="text" spellcheck="false" value="${this.escAttr(keyName)}" placeholder="${this.escAttr((this._username || 'user') + '@browser')}" style="flex:1;font-size:12px;background:var(--omt-bg);border:1px solid var(--omt-border);border-radius:2px;padding:6px 8px;color:var(--omt-text);font-family:'Fira Code',monospace">
                            <button class="modal-btn primary" style="padding:6px 12px;font-size:12px;white-space:nowrap" data-act="identity-rename">${this.tHtml('settings_identity_rename')}</button>
                        </div>
                    </div>
                </div>
                <button class="modal-btn" style="border-color:var(--omt-danger);color:var(--omt-danger)" data-act="identity-delete">${this.tHtml('settings_identity_delete')}</button>
            `;
        } else if (hasIdentity && isEncrypted) {
            statusHtml = '<span style="color:var(--omt-warm)">' + this.tHtml('settings_identity_locked') + '</span> <span style="color:var(--omt-subtle);font-size:10px">[' + this.tHtml('settings_identity_password_protected') + ']</span>';
            actionsHtml = `
                <div style="margin-bottom:12px">${this._pwFieldHtml('identityPw', this.t('settings_identity_enter_password'))}</div>
                <div class="settings-actions">
                    <button class="modal-btn primary" data-settings-identity-unlock style="padding:6px 12px;font-size:12px" data-act="identity-unlock">${this.tHtml('unlock')}</button>
                    <button class="modal-btn" style="border-color:var(--omt-danger);color:var(--omt-danger);padding:6px 12px;font-size:12px" data-act="identity-delete">${this.tHtml('delete')}</button>
                </div>
                <div id="identityMsg" role="status" style="font-size:11px;margin-top:8px;display:none"></div>
            `;
        } else {
            statusHtml = '<span style="color:var(--omt-subtle)">' + this.tHtml('settings_identity_not_created') + '</span>';
            actionsHtml = `
                <div style="font-size:12px;color:var(--omt-muted);margin-bottom:12px">${this.tHtml('settings_identity_desc')}</div>
                <div class="modal-field" style="margin-bottom:8px">
                    <label for="identityName" class="settings-field-label">${this.tHtml('settings_identity_key_name')}</label>
                    <input id="identityName" type="text" placeholder="${this.escAttr(this._username || 'user')}@browser" value="" style="font-size:12px;background:var(--omt-bg);border:1px solid var(--omt-border);border-radius:2px;padding:6px 8px;color:var(--omt-text);font-family:'Fira Code',monospace">
                </div>
                <div style="margin-bottom:8px">
                    <label style="display:flex;align-items:center;gap:6px;font-size:11px;color:var(--omt-muted);cursor:pointer;user-select:none">
                        <input type="checkbox" id="identityProtect" data-act="identity-toggle-protect"> ${this.tHtml('settings_identity_password_protect')}
                    </label>
                </div>
                <button type="button" class="modal-btn" id="identityAlgorithm" data-act="identity-toggle-algorithm" aria-pressed="false">${this.tHtml('identity_use_legacy_algorithm')}</button>
                <div id="identityPwArea" style="display:none">
                    <div style="margin-bottom:4px">${this._pwFieldHtml('identityPw', this.t('login_password'))}</div>
                    ${this._strengthBarHtml()}
                    <div style="margin-top:8px;margin-bottom:12px">${this._pwFieldHtml('identityPwConfirm', this.t('login_confirm_password'))}</div>
                </div>
                <button class="modal-btn primary" data-settings-identity-create style="padding:6px 12px;font-size:12px" data-act="identity-create">${this.tHtml('settings_identity_create_key')}</button>
                <div id="identityMsg" role="status" style="font-size:11px;margin-top:8px;display:none"></div>
            `;
        }

        const noticeKey = this._identityBrowserNotice || '';
        this._identityBrowserNotice = '';
        const exportBtnHtml = hasIdentity
            ? `<button class="modal-btn" data-settings-identity-export style="padding:6px 12px;font-size:12px" data-act="identity-export">${this.tHtml('settings_identity_export')}</button>`
            : '';
        const backupHtml = `
            <div style="margin-top:20px;padding-top:12px;border-top:1px solid var(--omt-border)">
                <div style="font-size:11px;color:var(--omt-muted);margin-bottom:4px">${this.tHtml('settings_identity_backup_section')}</div>
                <div style="font-size:12px;color:var(--omt-muted);margin-bottom:8px">${this.tHtml('settings_identity_backup_desc')}</div>
                <div class="settings-actions">
                    ${exportBtnHtml}
                    <button class="modal-btn" data-settings-identity-import style="padding:6px 12px;font-size:12px" data-act="identity-import">${this.tHtml('settings_identity_import')}</button>
                    <input type="file" id="identityImportFile" accept="application/json,.json,.pem,.key,text/plain" style="display:none">
                </div>
                ${noticeKey ? `<div class="settings-section-desc" style="color:var(--omt-accent);margin-top:8px">${this.tHtml(noticeKey)}</div>` : ''}
                <div id="identityBackupMsg" role="status" style="font-size:11px;margin-top:8px;display:none"></div>
            </div>`;

        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <h3 class="settings-section-title">${this.tHtml('e2e_identity')}</h3>
            <p class="settings-key-overview">${this.tHtml('settings_identity_overview')}</p>
            <div style="margin-bottom:16px">
                <div style="font-size:11px;color:var(--omt-muted);margin-bottom:4px">${this.tHtml('settings_identity_status')}</div>
                <div style="font-size:13px">${statusHtml}</div>
            </div>
            ${actionsHtml}
            ${backupHtml}
        `);

        const importInput = document.getElementById('identityImportFile');
        if (importInput) importInput.addEventListener('change', (ev) => this._identityImportFileChanged(ev));

        const pwInput = document.getElementById('identityPw');
        if (pwInput && hasIdentity && isEncrypted) {
            pwInput.addEventListener('keydown', (e) => { if (e.key === 'Enter') app._identityUnlock(document.querySelector('[data-settings-identity-unlock]')); });
            if (!this.isMobile) setTimeout(() => { if (pwInput.isConnected) pwInput.focus(); }, 100);
        }
        const nameInput = document.getElementById('identityName');
        if (nameInput && !this.isMobile) setTimeout(() => { if (nameInput.isConnected) nameInput.focus(); }, 100);
    }

    // Keep only the expected PUBLIC key across Android's confirmation-page
    // navigation. The private key is held by omtn until its native confirmation
    // applies the import; it is never written to browser storage.
    async _identityNativeImportFileChanged(ev) {
        const input = ev.target;
        const file = input.files && input.files[0];
        input.value = '';
        if (!file || this._nativeIdentityImportBusy) return;
        this._nativeIdentityImportBusy = true;
        const button = document.querySelector('[data-settings-native-identity-import]');
        if (button) button.disabled = true;
        const msg = this._identityBackupMsg();
        try {
            msg('settings_identity_import_reading');
            const { record, clientName } = await this._parseIdentityBackup(await this._readIdentityBackupFile(file));
            let jwk = record.private_key_jwk;
            if (record.encrypted !== false) {
                const password = await this.showPrompt(
                    this.t('settings_identity_import_password_title'),
                    this.t('settings_identity_import_password_hint'),
                    { type: 'password' });
                if (password === null) { msg('cancelled'); return; }
                jwk = await this._verifyProtectedIdentityRecord(record, password);
            }
            const invoke = typeof this._shellInvoke === 'function' ? this._shellInvoke() : null;
            if (typeof invoke !== 'function') throw new Error(this.t('settings_identity_native_unavailable'));
            sessionStorage.setItem('omt_native_import_pending', JSON.stringify({
                publicKey: record.public_key, startedAt: Date.now(),
            }));
            msg('settings_identity_import_confirm_native');
            // The native gate shows the fingerprint and applies this exact key
            // on approval. No second file selection or broad import permission.
            await invoke('import_identity_private_jwk', { jwk, comment: clientName });
            await this._resumeNativeIdentityImport();
        } catch (error) {
            const detail = String(error?.message || error);
            if (detail.includes('confirmation required')) return;
            sessionStorage.removeItem('omt_native_import_pending');
            this._showIdentityImportError(error, msg);
        } finally {
            this._nativeIdentityImportBusy = false;
            if (button) button.disabled = false;
        }
    }

    async _resumeNativeIdentityImport() {
        if (!this._identityUsesNativeKey()) return;
        let pending;
        try {
            const text = sessionStorage.getItem('omt_native_import_pending');
            if (!text) return;
            pending = JSON.parse(text);
            sessionStorage.removeItem('omt_native_import_pending');
        } catch (_) { return; }
        if (!pending || typeof pending.publicKey !== 'string'
            || !Number.isFinite(pending.startedAt) || Date.now() - pending.startedAt > 300000) return;
        try {
            const actual = await this._getIdentityPublicKeySSH({ global: true });
            await this.openSettingsTab('identity');
            const matches = actual && actual.trim().split(/\s+/).slice(0, 2).join(' ')
                === pending.publicKey.trim().split(/\s+/).slice(0, 2).join(' ');
            this._identityBackupMsg()(matches ? 'settings_identity_import_verified' : 'settings_identity_import_not_applied', undefined, !matches);
        } catch (error) {
            // #227: cancelling the unlock during verification must not claim
            // the import failed — it may well have been applied.
            if (this._isIdentityUnlockError(error)) {
                this._identityBackupMsg()('settings_identity_verify_unavailable', undefined, true);
                return;
            }
            this._identityBackupMsg()('settings_identity_import_failed', { message: String(error?.message || error) }, true);
        }
    }

    _showIdentityImportError(error, msg) {
        const detail = String(error?.message || error || '');
        const reason = detail.startsWith('omt-import:') ? detail.slice('omt-import:'.length) : '';
        const keyByReason = {
            json: 'settings_identity_import_err_json',
            type: 'settings_identity_import_err_type',
            version: 'settings_identity_import_err_version',
            record: 'settings_identity_import_err_record',
            comment: 'settings_identity_import_err_comment',
            mismatch: 'settings_identity_import_err_mismatch',
            encrypted: 'settings_identity_import_err_encrypted',
            pem: 'settings_identity_import_err_pem',
        };
        if (detail.startsWith('omt:')) msg('settings_identity_kdf_unavailable', undefined, true);
        else if (reason && keyByReason[reason]) msg(keyByReason[reason], undefined, true);
        else if (detail.includes('decrypt') || detail.includes('OperationError')) msg('settings_identity_import_wrong_password', undefined, true);
        else msg('settings_identity_import_failed', { message: detail }, true);
    }

    async _identityExportNative(triggerBtn, keyId = null) {
        if (!this._identityCanExportNative()) return;
        const run = async () => {
            const message = document.querySelector('[data-settings-native-identity-message]');
            const say = (key, params, isError) => {
                if (!message) return;
                this.setMsgTone(message, isError ? 'error' : null);
                message.textContent = this.t(key, params);
            };
            const appTooOld = () => {
                const e = new Error('app too old');
                e._appTooOld = true;
                return e;
            };
            try {
                const invoke = typeof this._shellInvoke === 'function' ? this._shellInvoke() : null;
                if (typeof invoke !== 'function') throw new Error('native bridge unavailable');
                // B2-b: a keyId exports THAT registered key (the multi-key
                // management rows) — the pubkey line comes from the registry
                // entry because the pubkey command only understands keyRef
                // shapes and a bare keyId is not one. Without a keyId this is
                // the B2-a global-identity flow: the sentinel bypasses the
                // device-binding guard on new native and is ignored by old
                // native / mobile.
                let sshLine;
                if (keyId) {
                    let registry = null;
                    try { registry = await invoke('identity_key_registry', {}); } catch (_) { /* below */ }
                    const entry = registry && Array.isArray(registry.keys)
                        ? registry.keys.find((k) => k && k.keyId === keyId) : null;
                    if (!entry || !entry.pubkeySsh) {
                        throw new Error(this.t('settings_identity_native_unavailable'));
                    }
                    sshLine = String(entry.pubkeySsh || '').trim();
                } else {
                    sshLine = String(await invoke('get_identity_pubkey_ssh',
                        { keyRef: { global: true } }) || '').trim();
                }
                const parts = sshLine.split(/\s+/).filter(Boolean);
                if (parts.length < 2) throw new Error(this.t('settings_identity_native_unavailable'));
                let jwk;
                try {
                    // `purpose` is shown on the native confirm page (omtn
                    // gates private-key export behind a user approval).
                    jwk = await invoke('export_identity_private_jwk', {
                        purpose: this.t('settings_identity_native_export_purpose'),
                        ...(keyId ? { keyId } : {}),
                    });
                } catch (e) {
                    const detail = String((e && e.message) || e);
                    // omtn navigated to its confirmation page — this page is
                    // being replaced; nothing to report here.
                    if (detail.includes('confirmation required')) return;
                    // Native dialog shells answer in-call: a declined or
                    // timed-out confirmation is a normal outcome, not a
                    // missing-command (appTooOld) condition.
                    if (detail.includes('was declined') || detail.includes('timed out')
                        || detail.includes('already in progress')) {
                        say('settings_identity_export_declined', undefined, true);
                        return;
                    }
                    throw appTooOld();
                }
                let record = {
                    public_key: parts.slice(0, 2).join(' '),
                    private_key_jwk: jwk,
                    encrypted: false,
                };
                if (!this._identityJwkXMatchesPublicKey(record.public_key, jwk)) {
                    throw new Error(this.t('settings_identity_import_err_mismatch'));
                }
                const comment = parts.slice(2).join(' ');
                const format = await this._identityChooseExportFormat();
                if (!format) return;
                let text, filename, mime;
                if (format === 'openssh') {
                    if (!await this.showConfirm(
                        this.t('settings_identity_export_plaintext_title'),
                        this.t('settings_identity_export_openssh_confirm'))) return;
                    text = this._openSshPrivatePemFromJwk(jwk, comment);
                    filename = await this._identityOpenSshFileName(record.public_key);
                    mime = 'text/plain';
                } else {
                    let out = record;
                    const pw = await this.showPrompt(
                        this.t('settings_identity_export_password_title'),
                        this.t('settings_identity_export_password_hint'),
                        { type: 'password' });
                    if (pw === null) return;
                    if (pw) out = await this._protectIdentityRecordForExport(record, pw);
                    else if (!await this.showConfirm(
                        this.t('settings_identity_export_plaintext_title'),
                        this.t('settings_identity_export_plaintext_confirm'))) return;
                    text = JSON.stringify(this._identityBackupEnvelope(out, comment), null, 2);
                    filename = await this._identityBackupFileName(out, comment);
                    mime = 'application/json';
                }
                // Prefer the save bridge — the file lands directly in the
                // system Downloads collection (same path as Files-tab
                // downloads, no share-sheet detour). Shells without the
                // bridge keep the share sheet.
                const saveInvoke = (typeof this._fileSaveBridgeInvoke === 'function')
                    ? this._fileSaveBridgeInvoke() : null;
                if (saveInvoke && typeof this._saveFileViaBridge === 'function') {
                    try {
                        const bytes = new TextEncoder().encode(text);
                        const { handle, path } = await this._saveFileViaBridge(
                            saveInvoke, bytes, filename, { mime: mime });
                        if (typeof this._showFileSavedModal === 'function') {
                            this._showFileSavedModal(handle, path, filename, bytes.length);
                        } else {
                            say('settings_identity_export_done');
                        }
                        return;
                    } catch (_) { /* fall back to the share sheet below */ }
                }
                try {
                    await invoke('share_text', {
                        text: text,
                        title: filename,
                        mime: mime,
                    });
                } catch (_) { throw appTooOld(); }
                say('settings_identity_export_done');
            } catch (error) {
                if (error && error._appTooOld) {
                    say('settings_identity_export_app_too_old', undefined, true);
                    return;
                }
                const detail = error && error.message ? error.message : String(error || '');
                say('settings_identity_export_failed', { message: detail }, true);
            }
        };
        if (typeof this._runExclusiveUiAction === 'function') {
            return this._runExclusiveUiAction('settings:identityNativeExport', {
                button: triggerBtn || '[data-settings-native-identity-export]',
            }, run);
        }
        return run();
    }

    async _identityResetNative(triggerBtn) {
        if (!this._identityCanResetNative()) return;
        const run = async () => {
            if (typeof this.showConfirm === 'function') {
                const confirmed = await this.showConfirm(
                    this.t('settings_identity_native_reset_title'),
                    this.t('settings_identity_native_reset_confirm'),
                );
                if (!confirmed) return;
            }

            const message = document.querySelector('[data-settings-native-identity-message]');
            if (message) {
                this.setMsgTone(message, null);
                message.textContent = this.t('settings_identity_native_resetting');
            }

            try {
                const invoke = typeof this._shellInvoke === 'function' ? this._shellInvoke() : null;
                if (typeof invoke !== 'function') throw new Error('native identity bridge unavailable');
                const result = await invoke('reset_identity', {});
                const publicKey = String(result || '').trim();
                if (!publicKey) throw new Error(this.t('settings_identity_native_unavailable'));
                if (typeof this._ed25519RawFromOpenSshPublicKey === 'function') {
                    try { this._userKeyPub = this._connectionPublicKey(publicKey).raw; } catch (_) {}
                }

                const content = document.getElementById('settingsContent');
                if (!content || !this._identityRenderIsCurrent(content, this._identityRenderToken)) return;
                const token = (this._identityRenderToken || 0) + 1;
                this._identityRenderToken = token;
                return this._renderNativeIdentitySettings(
                    content,
                    token,
                    publicKey,
                    'settings_identity_native_reset_done',
                );
            } catch (error) {
                const detail = error && error.message ? error.message : String(error || '');
                const currentMessage = document.querySelector('[data-settings-native-identity-message]');
                if (currentMessage) {
                    this.setMsgTone(currentMessage, 'error');
                    currentMessage.textContent = this.t('settings_identity_native_reset_failed', { message: detail });
                }
            }
        };
        if (typeof this._runExclusiveUiAction === 'function') {
            return this._runExclusiveUiAction('settings:identityNativeReset', {
                button: triggerBtn || '[data-settings-native-identity-reset]',
            }, run);
        }
        return run();
    }

    async _saveNativeIdentityComment(triggerBtn) {
        const input = document.getElementById('nativeIdentityComment');
        if (!input) return;
        const value = String(input.value || '');
        const run = async () => {
            const message = document.querySelector('[data-settings-native-identity-message]');
            try {
                const invoke = typeof this._shellInvoke === 'function' ? this._shellInvoke() : null;
                if (typeof invoke !== 'function') throw new Error('native identity bridge unavailable');
                await invoke('set_identity_comment', { comment: value });
                // Re-fetch so the displayed pubkey + QR pick up the new comment.
                // #227: a cancelled re-unlock must not discard the saved
                // comment — surface a neutral note and keep the saved state.
                let publicKey = '';
                try {
                    publicKey = String((await this._getIdentityPublicKeySSH({ global: true })) || '').trim();
                } catch (e) {
                    if (!this._isIdentityUnlockError(e)) throw e;
                    const note = document.querySelector('[data-settings-native-identity-message]');
                    if (note) note.textContent = e.message;
                    return undefined;
                }
                if (!publicKey) throw new Error(this.t('settings_identity_native_unavailable'));
                if (typeof this._ed25519RawFromOpenSshPublicKey === 'function') {
                    try { this._userKeyPub = this._connectionPublicKey(publicKey).raw; } catch (_) {}
                }
                const content = document.getElementById('settingsContent');
                if (!content || !this._identityRenderIsCurrent(content, this._identityRenderToken)) return;
                const token = (this._identityRenderToken || 0) + 1;
                this._identityRenderToken = token;
                return this._renderNativeIdentitySettings(
                    content,
                    token,
                    publicKey,
                    'settings_identity_native_comment_saved',
                );
            } catch (error) {
                const detail = error && error.message ? error.message : String(error || '');
                const msg = document.querySelector('[data-settings-native-identity-message]');
                if (msg) {
                    this.setMsgTone(msg, 'error');
                    msg.textContent = detail;
                }
            }
        };
        if (typeof this._runExclusiveUiAction === 'function') {
            return this._runExclusiveUiAction('settings:identityNativeComment', {
                button: triggerBtn || '[data-settings-native-identity-comment-save]',
            }, run);
        }
        return run();
    }

    _identityToggleProtect() {
        const checked = document.getElementById('identityProtect').checked;
        document.getElementById('identityPwArea').style.display = checked ? '' : 'none';
        if (checked) {
            const pwInput = document.getElementById('identityPw');
            if (pwInput) {
                pwInput.addEventListener('input', () => app._updateStrengthBar());
                pwInput.addEventListener('keydown', (e) => { if (e.key === 'Enter') document.getElementById('identityPwConfirm')?.focus(); });
                document.getElementById('identityPwConfirm')?.addEventListener('keydown', (e) => { if (e.key === 'Enter') app._identityCreate(document.querySelector('[data-settings-identity-create]')); });
                setTimeout(() => pwInput.focus(), 50);
            }
        }
    }

    async _identityUnlock(triggerBtn) {
        const pw = document.getElementById('identityPw').value;
        const msg = document.getElementById('identityMsg');
        if (!pw) { this.setMsgTone(msg, 'error'); msg.textContent = this.t('settings_identity_password_required'); msg.style.display = 'block'; return; }
        return this._runExclusiveUiAction('settings:identityUnlock', {
            button: triggerBtn || '[data-settings-identity-unlock]',
        }, async () => {
            this.setMsgTone(msg, 'muted'); msg.textContent = this.t('settings_identity_unlocking'); msg.style.display = 'block';
            try {
                await this._unlockIdentity(pw);
                this.settingsTab('identity');
            } catch (e) {
                this.setMsgTone(msg, 'error'); msg.textContent = this.t(this._unlockFailureKey(e) || 'settings_identity_wrong_password'); msg.style.display = 'block';
            }
        });
    }

    async _identityCreate(triggerBtn) {
        const revision = this._browserIdentityVersion();
        const msg = document.getElementById('identityMsg');
        const nameInput = document.getElementById('identityName');
        const keyName = (nameInput ? nameInput.value.trim() : '') || (this._username || 'user') + '@browser';
        const protect = document.getElementById('identityProtect')?.checked;
        const algorithm = document.getElementById('identityAlgorithm')?.getAttribute('aria-pressed') === 'true' ? 'ed25519' : 'p384';

        if (protect) {
            const pw = document.getElementById('identityPw').value;
            const confirm = document.getElementById('identityPwConfirm').value;
            if (!pw) { this.setMsgTone(msg, 'error'); msg.textContent = this.t('settings_identity_password_required_protected'); msg.style.display = 'block'; return; }
            if (pw !== confirm) { this.setMsgTone(msg, 'error'); msg.textContent = this.t('settings_identity_password_mismatch'); msg.style.display = 'block'; return; }
            return this._runExclusiveUiAction('settings:identityCreate', {
                button: triggerBtn || '[data-settings-identity-create]',
            }, async () => {
                this.setMsgTone(msg, 'muted'); msg.textContent = this.t('settings_identity_generating'); msg.style.display = 'block';
                try {
                    await this._createProtectedIdentity(pw, keyName, () => this._browserIdentityVersion() !== revision, algorithm);
                    this.settingsTab('identity');
                } catch (e) {
                    this.setMsgTone(msg, 'error'); msg.textContent = this.t('settings_identity_failed', { message: e.message }); msg.style.display = 'block';
                }
            });
        } else {
            // A1 (2026-09-18 audit): same informed-consent gate as the
            // first-run setup dialog before minting an unencrypted key.
            if (!(await this._confirmUnprotectedIdentity()) || this._browserIdentityVersion() !== revision) return;
            return this._runExclusiveUiAction('settings:identityCreate', {
                button: triggerBtn || '[data-settings-identity-create]',
            }, async () => {
                this.setMsgTone(msg, 'muted'); msg.textContent = this.t('settings_identity_generating'); msg.style.display = 'block';
                try {
                    await this._createIdentity(keyName, () => this._browserIdentityVersion() !== revision, algorithm);
                    this.settingsTab('identity');
                } catch (e) {
                    this.setMsgTone(msg, 'error'); msg.textContent = this.t('settings_identity_failed', { message: e.message }); msg.style.display = 'block';
                }
            });
        }
    }

    _identityRename() {
        const input = document.getElementById('identityClientName');
        if (!input) return;
        this._setClientName(input.value);
        this.settingsTab('identity');
    }

    async _identityDelete() {
        if (!await this.showConfirm(this.t('settings_identity_delete_title'), this.t('settings_identity_delete_confirm'))) return;
        localStorage.removeItem('omt_identity');
        this._identity = null;
        this._cryptoReady = false;
        this._identityKey = null;
        this._credentialKey = null;
        sessionStorage.removeItem('omt_crypto_ready');
        this.settingsTab('identity');
    }

    // --- Identity backup (export / import) ---

    // Transient message line inside the browser identity "Backup & Migration"
    // section. Returns show(key, params?, isError?) for the async flows below.
    _identityBackupMsg() {
        const el = document.getElementById('identityBackupMsg') || document.querySelector('[data-settings-native-identity-message]');
        return (key, params, isError) => {
            if (!el) return;
            this.setMsgTone(el, isError ? 'error' : 'ok');
            el.textContent = this.t(key, params);
            el.setAttribute('role', 'status');
            el.style.display = 'block';
        };
    }

    _readIdentityBackupFile(file) {
        return new Promise((resolve, reject) => {
            const reader = new FileReader();
            reader.onload = () => resolve(String(reader.result || ''));
            reader.onerror = () => reject(reader.error || new Error('read failed'));
            reader.readAsText(file);
        });
    }

    _identitySaveBackupText(text, filename) {
        const blob = new Blob([text], { type: 'application/json' });
        const url = URL.createObjectURL(blob);
        const a = document.createElement('a');
        a.href = url;
        a.download = filename;
        document.body.appendChild(a);
        a.click();
        a.remove();
        setTimeout(() => URL.revokeObjectURL(url), 5000);
    }

    _identityImportPick() {
        const input = document.getElementById('identityImportFile');
        if (input) input.click();
    }

    // Format-chooser modal (mirrors showPrompt's structure): radio group with
    // OpenSSH (PEM) preselected, Export/Cancel buttons. Resolves 'openssh',
    // 'envelope', or null on cancel.
    _identityChooseExportFormat() {
        return new Promise(resolve => {
            const modal = document.createElement('div');
            modal.className = 'modal-overlay';
            modal.style.display = 'flex';
            const radioRow = (value, label, checked) => `
                <label style="display:flex;align-items:center;gap:8px;font-size:13px;padding:6px 0;cursor:pointer">
                    <input type="radio" name="identityExportFormat" value="${value}" ${checked ? 'checked' : ''}>
                    ${this.tHtml(label)}
                </label>`;
            modal.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="modal-content" style="padding:24px;max-width:440px">
                <h3 style="color:var(--omt-accent);font-size:16px;margin:0 0 12px 0">${this.tHtml('settings_identity_export_format_title')}</h3>
                <div style="margin-bottom:8px">
                    ${radioRow('openssh', 'settings_identity_export_format_openssh', true)}
                    ${radioRow('envelope', 'settings_identity_export_format_envelope', false)}
                </div>
                <p style="font-size:12px;color:var(--omt-muted);margin:0 0 16px 0">${this.tHtml('settings_identity_export_format_hint')}</p>
                <div style="display:flex;gap:8px;justify-content:flex-end">
                    <button class="modal-btn" id="_fmtCancel">${this.tHtml('cancel')}</button>
                    <button class="modal-btn primary" id="_fmtOk">${this.tHtml('settings_identity_export_format_button')}</button>
                </div>
            </div>`);
            document.body.appendChild(modal);
            const dismiss = (value) => { modal.remove(); resolve(value); };
            modal.querySelector('#_fmtOk').onclick = () => {
                const checked = modal.querySelector('input[name="identityExportFormat"]:checked');
                dismiss(checked ? checked.value : null);
            };
            modal.querySelector('#_fmtCancel').onclick = () => dismiss(null);
            modal.onclick = (e) => { if (e.target === modal) dismiss(null); };
        });
    }

    // OpenSSH export file name: id_ed25519_omt_<fingerprint16>.pem (extension
    // matches the format — the omt envelope keeps .json).
    async _identityOpenSshFileName(publicKey) {
        let stem = '';
        try {
            if (typeof this._ed25519RawFromOpenSshPublicKey === 'function'
                && typeof this._ed25519SshFingerprint === 'function') {
                const key = this._connectionPublicKey(publicKey);
                const fp = await this._connectionSshFingerprint(key.algorithm, key.raw);
                stem = String(fp || '').replace(/^SHA256:/, '').replace(/[^A-Za-z0-9]/g, '').slice(0, 16);
            }
        } catch (_) { /* cosmetic */ }
        const label = String(publicKey).startsWith('ecdsa-sha2-nistp384 ') ? 'id_ecdsa_omt' : 'id_ed25519_omt';
        return `${label}_${stem || 'key'}.pem`;
    }

    async _identityExport(triggerBtn) {
        return this._runExclusiveUiAction('settings:identityExport', {
            button: triggerBtn || '[data-settings-identity-export]',
        }, async () => {
            const msg = this._identityBackupMsg();
            try {
                const stored = localStorage.getItem('omt_identity');
                const record = stored ? JSON.parse(stored) : null;
                if (!record || !record.public_key || record._pending) {
                    msg('settings_identity_export_failed', { message: 'no identity' }, true);
                    return;
                }
                const format = await this._identityChooseExportFormat();
                if (!format) return;
                const clientName = this._getClientName();
                if (format === 'openssh') {
                    // The private key must be in memory: unprotected records carry
                    // it in storage; protected ones only after unlocking.
                    const jwk = record.encrypted === false
                        ? record.private_key_jwk
                        : (this._identity && this._identity.privateKeyJwk);
                    if (!jwk) {
                        msg('settings_identity_export_unlock_first', undefined, true);
                        return;
                    }
                    if (!await this.showConfirm(
                        this.t('settings_identity_export_plaintext_title'),
                        this.t('settings_identity_export_openssh_confirm'))) return;
                    const pem = this._openSshPrivatePemFromJwk(jwk, clientName);
                    const filename = await this._identityOpenSshFileName(record.public_key);
                    this._identitySaveBackupText(pem, filename);
                    msg('settings_identity_export_done');
                    return;
                }
                let out = record;
                if (record.encrypted === false) {
                    // Unprotected: offer an optional export password; empty password
                    // means a plaintext file, which needs an explicit confirmation.
                    const pw = await this.showPrompt(
                        this.t('settings_identity_export_password_title'),
                        this.t('settings_identity_export_password_hint'),
                        { type: 'password' });
                    if (pw === null) return;
                    if (pw) {
                        out = await this._protectIdentityRecordForExport(record, pw);
                    } else if (!await this.showConfirm(
                        this.t('settings_identity_export_plaintext_title'),
                        this.t('settings_identity_export_plaintext_confirm'))) {
                        return;
                    }
                }
                // Encrypted records export as-is — no unlock needed, same password applies.
                const envelope = this._identityBackupEnvelope(out, clientName);
                const filename = await this._identityBackupFileName(out, clientName);
                this._identitySaveBackupText(JSON.stringify(envelope, null, 2), filename);
                msg('settings_identity_export_done');
            } catch (error) {
                const detail = error && error.message ? error.message : String(error || '');
                msg('settings_identity_export_failed', { message: detail }, true);
            }
        });
    }

    async _identityImportFileChanged(ev) {
        const revision = this._browserIdentityVersion();
        const input = ev.target;
        const file = input.files && input.files[0];
        input.value = ''; // allow re-picking the same file
        if (!file) return;
        const msg = this._identityBackupMsg();
        try {
            const { record, clientName } = await this._parseIdentityBackup(await this._readIdentityBackupFile(file));
            // Verify the password BEFORE touching any state — a wrong password
            // must leave the current identity in localStorage untouched.
            let password = null;
            if (record.encrypted !== false) {
                password = await this.showPrompt(
                    this.t('settings_identity_import_password_title'),
                    this.t('settings_identity_import_password_hint'),
                    { type: 'password' });
                if (password === null) return;
                await this._verifyProtectedIdentityRecord(record, password);
            }
            let fingerprint = '';
            try {
                if (typeof this._ed25519RawFromOpenSshPublicKey === 'function'
                    && typeof this._ed25519SshFingerprint === 'function') {
                    const key = this._connectionPublicKey(record.public_key);
                    fingerprint = await this._connectionSshFingerprint(key.algorithm, key.raw);
                }
            } catch (_) { /* fingerprint display is cosmetic */ }
            let hasExisting = false;
            const stored = localStorage.getItem('omt_identity');
            if (stored) {
                try {
                    const data = JSON.parse(stored);
                    hasExisting = !!(data && data.public_key && !data._pending);
                } catch (_) {}
            }
            const confirmed = await this.showConfirm(
                this.t('settings_identity_import_confirm_title'),
                this.t(hasExisting ? 'settings_identity_import_confirm_replace' : 'settings_identity_import_confirm_new',
                    { fingerprint: fingerprint || '?', name: clientName || '—' }));
            if (!confirmed) return;
            const committed = await this._withBrowserIdentityLock(() => {
                if (this._browserIdentityVersion() !== revision) return false;
                this._resetBrowserIdentity();
                localStorage.setItem('omt_identity', JSON.stringify(record));
                if (clientName) this._setClientName(clientName);
                return true;
            });
            if (!committed) return;
            try {
                if (typeof this._ed25519RawFromOpenSshPublicKey === 'function') {
                    this._userKeyPub = this._connectionPublicKey(record.public_key).raw;
                }
            } catch (_) {}
            if (record.encrypted === false) this._loadIdentity();
            else await this._unlockIdentity(password);
            this._identityBrowserNotice = 'settings_identity_import_done';
            this.settingsTab('identity');
        } catch (error) {
            this._showIdentityImportError(error, msg);
        }
    }

    _renderTerminalColorEditor(container, scope, id, onSave) {
        const preference = this._readTerminalColorPreference(scope, id);
        const inheritLabel = scope === 'session' ? 'terminal_colors_inherit_device'
            : scope === 'device' ? 'terminal_colors_inherit_global' : 'terminal_colors_inherit_app';
        const tHtml = key => this.tHtml(key);
        container.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <form class="terminal-color-editor">
                <div class="settings-section-desc">${tHtml('terminal_colors_scope_hint')}</div>
                <div class="modal-field">
                    <label for="terminalColorMode-${scope}">${tHtml('settings_colors_tab')}</label>
                    <select class="omt-dd" id="terminalColorMode-${scope}" aria-label="${tHtml('settings_colors_tab')}">
                        <option value="inherit">${tHtml(inheritLabel)}</option>
                        <option value="light">${tHtml('terminal_colors_light')}</option>
                        <option value="dark">${tHtml('terminal_colors_dark')}</option>
                    </select>
                </div>
                <div data-terminal-palette></div>
                <details class="settings-disclosure terminal-color-custom">
                    <summary>${tHtml('terminal_palette_advanced')}</summary>
                    <label class="settings-section-desc" for="terminalColorCustom-${scope}">${tHtml('terminal_colors_custom_hint')}</label>
                    <textarea class="authorize-pubkey-text" id="terminalColorCustom-${scope}" rows="5"
                        spellcheck="false" autocapitalize="off" autocomplete="off" placeholder='{"background":"#101820","foreground":"#e7edf2"}'></textarea>
                </details>
                <div class="terminal-color-footer">
                    <div class="settings-actions terminal-color-preset-actions">
                        <button type="button" class="modal-btn" data-save-color-preset>${tHtml('terminal_colors_preset_save_as')}</button>
                        <button type="button" class="modal-btn" data-copy-color-preset>${tHtml('terminal_colors_preset_copy')}</button>
                        <button type="button" class="modal-btn" data-edit-color-preset>${tHtml('terminal_colors_preset_edit')}</button>
                        <button type="button" class="modal-btn" data-delete-color-preset>${tHtml('terminal_colors_preset_delete')}</button>
                    </div>
                    <div class="settings-actions">
                        ${onSave ? `<button type="button" class="modal-btn" data-color-close>${tHtml('cancel')}</button>` : ''}
                        <button type="submit" class="modal-btn primary">${tHtml('save')}</button>
                    </div>
                    <div class="settings-feedback" role="status"></div>
                </div>
            </form>
        `);
        const form = container.querySelector('form');
        const mode = form.querySelector('select');
        const details = form.querySelector('details');
        const custom = details.querySelector('textarea');
        const status = form.querySelector('[role="status"]');
        const actions = form.querySelector('.terminal-color-preset-actions');
        const savePreset = actions.querySelector('[data-save-color-preset]');
        const copyPreset = actions.querySelector('[data-copy-color-preset]');
        const editPreset = actions.querySelector('[data-edit-color-preset]');
        const deletePreset = actions.querySelector('[data-delete-color-preset]');
        let presets;
        let editingPreset = null;
        const loadPresets = (selected) => {
            presets = this._readTerminalColorPresets();
            for (const node of mode.querySelectorAll('[data-color-preset]')) node.remove();
            for (const preset of presets) {
                const option = document.createElement('option');
                option.dataset.colorPreset = '1';
                option.value = 'preset:' + preset.id;
                option.textContent = preset.name;
                mode.appendChild(option);
            }
            mode.value = selected;
            if (!mode.value) mode.value = 'inherit';
        };
        const initialLocalPreset = preference?.preset
            ? this._readTerminalColorPresets().find(item => item.id === preference.preset)
            : null;
        const localMatchesSyncedPreset = Boolean(
            initialLocalPreset
            && initialLocalPreset.mode === preference.mode
            && JSON.stringify(initialLocalPreset.custom || {}) === JSON.stringify(preference.custom || {})
        );
        const initialSelected = localMatchesSyncedPreset
            ? 'preset:' + preference.preset
            : (preference?.mode || 'inherit');
        loadPresets(initialSelected);
        if (preference && !localMatchesSyncedPreset && Object.keys(preference.custom || {}).length) {
            custom.value = JSON.stringify(preference.custom, null, 2);
        }

        const chosenPreset = () => presets.find(item => mode.value === 'preset:' + item.id);
        const draft = () => {
            const preset = chosenPreset();
            if (preset) return { preset: preset.id, mode: preset.mode, custom: preset.custom };
            return mode.value === 'inherit' ? null : this._normalizeTerminalColorPreference({
                mode: mode.value,
                custom: custom.value.trim() ? JSON.parse(custom.value) : {},
            });
        };
        const notify = (message, error = false) => {
            this.setMsgTone(status, error ? 'error' : 'ok');
            status.textContent = message;
        };
        const inheritedPreference = () => (scope === 'session' && this._readSessionDeviceColorPreference(id))
            || (scope !== 'global' ? this._readTerminalColorPreference('global') : null);
        const updatePreview = () => {
            const preset = chosenPreset();
            details.hidden = mode.value === 'inherit' || Boolean(preset);
            savePreset.hidden = Boolean(preset);
            savePreset.textContent = editingPreset
                ? this.t('terminal_colors_preset_update', { name: editingPreset.name })
                : this.t(mode.value === 'inherit' ? 'terminal_colors_preset_add' : 'terminal_colors_preset_save_as');
            copyPreset.hidden = !preset;
            editPreset.hidden = deletePreset.hidden = !preset || preset.builtIn;
            status.textContent = '';
            try {
                const theme = this._terminalThemeForPreference(draft() || inheritedPreference());
                if (theme.background.startsWith('rgba(')) {
                    const appMode = document.body.classList.contains('theme-light') ? 'light' : 'dark';
                    theme.background = this._terminalThemeForPreference({ mode: appMode, custom: {} }).background;
                }
                palette?.update(theme);
            } catch (_) {
                // Keep the last valid preview while the JSON is being edited.
            }
        };
        mode.addEventListener('change', () => {
            palette?.close();
            if (mode.value === 'inherit' || chosenPreset()) editingPreset = null;
            updatePreview();
        });
        custom.addEventListener('input', updatePreview);
        const validatedDraft = () => {
            try { return draft(); }
            catch (_) {
                notify(this.t('terminal_colors_invalid'), true);
                details.open = true;
                custom.focus();
                return undefined;
            }
        };
        const storePreset = async (copy) => {
            const value = validatedDraft();
            if (!value) return;
            const original = chosenPreset();
            const updating = copy ? null : editingPreset;
            const name = updating?.name ?? await this.showPrompt(
                this.t(copy ? 'terminal_colors_preset_copy' : 'terminal_colors_preset_save_as'),
                this.t('terminal_colors_preset_name_hint'),
                { defaultValue: original ? this.t('terminal_colors_preset_copy_name', { name: original.name.slice(0, 55) }) : '' },
            );
            if (name == null) return;
            try {
                const preset = this._saveTerminalColorPreset(name, value, updating?.id);
                editingPreset = null;
                loadPresets('preset:' + preset.id);
                updatePreview();
                notify(this.t('terminal_colors_preset_saved'));
                (mode._omtDdBtn || mode).focus();
            } catch (error) {
                notify(error.message || this.t('terminal_colors_save_failed'), true);
            }
        };
        const startDraft = (preference) => {
            mode.value = preference?.mode || (document.body.classList.contains('theme-light') ? 'light' : 'dark');
            custom.value = preference ? JSON.stringify(this._terminalThemeForPreference(preference), null, 2) : '';
        };
        const openDraft = (preference) => {
            startDraft(preference);
            updatePreview();
            palette?.focus();
        };
        savePreset.addEventListener('click', () => {
            if (mode.value === 'inherit') openDraft(inheritedPreference());
            else void storePreset(false);
        });
        copyPreset.addEventListener('click', () => void storePreset(true));
        editPreset.addEventListener('click', () => {
            const preset = chosenPreset();
            if (!preset || preset.builtIn) return;
            editingPreset = preset;
            openDraft({ ...preset, preset: preset.id });
        });
        deletePreset.addEventListener('click', async () => {
            const preset = chosenPreset();
            if (!preset || preset.builtIn || !await this.showConfirm(this.t('terminal_colors_preset_delete'),
                this.t('terminal_colors_preset_delete_hint', { name: preset.name }))) return;
            try {
                this._deleteTerminalColorPreset(preset.id);
                loadPresets('inherit');
                updatePreview();
                notify(this.t('terminal_colors_preset_deleted'));
                (mode._omtDdBtn || mode).focus();
            } catch (_) {
                notify(this.t('terminal_colors_save_failed'), true);
            }
        });
        form.addEventListener('submit', event => {
            event.preventDefault();
            const next = validatedDraft();
            if (next === undefined) return;
            let syncTask = null;
            try {
                syncTask = this._saveTerminalColorPreference(scope, id, next);
            } catch (_) {
                notify(this.t('terminal_colors_save_failed'), true);
                return;
            }
            if (syncTask && typeof syncTask.then === 'function') {
                syncTask.then(() => {
                    notify(this.t('terminal_colors_saved'));
                    onSave?.();
                }, () => {
                    notify(this.t('terminal_colors_save_failed'), true);
                });
                return;
            }
            notify(this.t('terminal_colors_saved'));
            onSave?.();
        });
        const palette = window.__omtTerminalPalette?.mountTerminalPalette(form.querySelector('[data-terminal-palette]'), {
            t: (key, vars) => this.t(key, vars),
            canEdit: () => validatedDraft() !== undefined,
            registerEscape: (popup, close) => this._registerPopupEscape?.(popup, close),
            onChange: (key, color) => {
                const preset = chosenPreset();
                if (preset || mode.value === 'inherit') {
                    startDraft(preset ? { ...preset, preset: preset.id } : inheritedPreference());
                }
                const current = draft();
                custom.value = JSON.stringify({ ...current.custom, [key]: color }, null, 2);
                updatePreview();
            },
        });
        window.__omtDropdowns?.mountOmtDropdownsIn(form);
        updatePreview();
        return mode._omtDdBtn || mode;
    }

    showSessionTerminalColors(sessionId, anchor = document.activeElement) {
        if (!sessionId) return;
        document.querySelector('[data-session-color-dialog] [data-color-close]')?.click();
        const session = this.sessions?.find(item => item.id === sessionId);
        const modal = document.createElement('div');
        modal.className = 'modal-overlay omt-modal-overlay';
        modal.style.display = 'flex';
        modal.dataset.sessionColorDialog = '1';
        modal.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="modal-content terminal-color-dialog" role="dialog" aria-modal="true" aria-labelledby="sessionColorTitle">
                <h3 id="sessionColorTitle">${this.tHtml('terminal_colors_session_title')}</h3>
                ${session ? `<div class="settings-section-desc">${this.escHtml(this._sessionDisplayName(session))}</div>` : ''}
                <div data-color-editor></div>
            </div>
        `);
        const close = () => {
            unregister?.();
            modal.remove();
            if (anchor?.isConnected) anchor.focus({ preventScroll: true });
        };
        const unregister = this._registerPopupEscape?.(modal, close);
        modal.addEventListener('click', event => { if (event.target === modal) close(); });
        modal.addEventListener('keydown', event => {
            if (event.key === 'Escape') {
                event.preventDefault();
                event.stopPropagation();
                close();
            } else if (event.key === 'Tab') {
                const controls = [...modal.querySelectorAll('button, select, textarea, summary')]
                    .filter(node => !node.disabled && node.getClientRects().length);
                if (event.shiftKey && document.activeElement === controls[0]) {
                    event.preventDefault();
                    controls.at(-1)?.focus();
                } else if (!event.shiftKey && document.activeElement === controls.at(-1)) {
                    event.preventDefault();
                    controls[0]?.focus();
                }
            }
        });
        document.body.appendChild(modal);
        const trigger = this._renderTerminalColorEditor(modal.querySelector('[data-color-editor]'), 'session', sessionId, close);
        modal.querySelector('[data-color-close]').addEventListener('click', close);
        trigger.focus();
    }

    // --- Terminal (font) ---
    // Color scheme settings — app-wide theme (light/dark, temperature,
    // custom palette, export). Split out of the Terminal page (which now
    // only owns fonts) because the scheme governs every view, not just the
    // terminal.
    _renderColorSchemeSettings(el) {
        const themeApi = typeof window !== 'undefined' ? window.__omtTheme : null;
        const defaultThemeConfig = () => ({
            light: { temperature: -100, custom: {} },
            dark: { temperature: -100, custom: {} },
        });
        const cloneThemeConfig = (value) => {
            try {
                if (typeof structuredClone === 'function') return structuredClone(value);
            } catch (_) {}
            return JSON.parse(JSON.stringify(value));
        };
        let themeConfig = defaultThemeConfig();
        let themeReadError = null;
        try {
            if (themeApi && typeof themeApi.read === 'function') {
                themeConfig = themeApi.read();
            }
        } catch (error) {
            themeReadError = error;
        }
        let themePreference = 'system';
        try {
            const pref = this._getThemePref();
            if (['light', 'dark', 'system'].includes(pref)) themePreference = pref;
        } catch (_) {}
        let editingThemeMode = 'dark';
        try {
            editingThemeMode = themeApi && typeof themeApi.mode === 'function'
                ? (themeApi.mode() === 'light' ? 'light' : 'dark')
                : (document.body.classList.contains('theme-light') ? 'light' : 'dark');
        } catch (_) {}
        const ansiKeys = [
            'black', 'red', 'green', 'yellow', 'blue', 'magenta', 'cyan', 'white',
            'brightBlack', 'brightRed', 'brightGreen', 'brightYellow',
            'brightBlue', 'brightMagenta', 'brightCyan', 'brightWhite',
        ];
        const terminalBaseFor = mode => {
            const method = mode === 'light' ? this._terminalThemeLight : this._terminalThemeDark;
            try {
                return typeof method === 'function' ? (method.call(this) || {}) : {};
            } catch (_) {
                return {};
            }
        };
        const paletteFor = mode => {
            try {
                return themeApi && typeof themeApi.palette === 'function'
                    ? (themeApi.palette(mode, themeConfig) || {}) : {};
            } catch (_) {
                return {};
            }
        };
        const terminalFor = mode => {
            const base = terminalBaseFor(mode);
            try {
                return themeApi && typeof themeApi.terminal === 'function'
                    ? (themeApi.terminal(base, mode) || base) : base;
            } catch (_) {
                return base;
            }
        };
        const normalizeExportText = value => {
            if (typeof value !== 'string') {
                try { return JSON.stringify(value || {}, null, 2); } catch (_) { return ''; }
            }
            try { return JSON.stringify(JSON.parse(value), null, 2); } catch (_) { return value; }
        };
        const exportFor = mode => {
            const base = terminalBaseFor(mode);
            try {
                if (themeApi && typeof themeApi.exportColors === 'function') {
                    return normalizeExportText(themeApi.exportColors(mode, base));
                }
            } catch (_) {}
            return normalizeExportText({ ui: paletteFor(mode), terminal: terminalFor(mode) });
        };
        const customDrafts = {
            light: JSON.stringify(themeConfig.light?.custom || {}, null, 2),
            dark: JSON.stringify(themeConfig.dark?.custom || {}, null, 2),
        };
        // Ambient glow level (0..100%) is stored outside the color config:
        // same settings page, but a display preference rather than palette data.
        const ambientPct = (() => {
            try {
                const raw = parseFloat(localStorage.getItem('omt_ambient_level'));
                if (Number.isFinite(raw) && raw >= 0 && raw <= 1) return Math.round(raw * 100);
            } catch (_) {}
            return 100;
        })();
        const terminalBackdrop = (() => {
            try { if (localStorage.getItem('omt_terminal_backdrop') === 'ambient') return 'ambient'; } catch (_) {}
            return 'solid';
        })();
        const contrastBoost = (() => {
            try { return localStorage.getItem('omt_terminal_contrast_boost') === '1'; } catch (_) { return false; }
        })();
        const exportDrafts = {
            light: exportFor('light'),
            dark: exportFor('dark'),
        };
        const exportBaselines = { ...exportDrafts };
        const exportDraftDirty = { light: false, dark: false };
        const persistedCustom = mode => JSON.stringify(themeConfig[mode]?.custom || {}, null, 2);
        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <h3 class="settings-section-title">${this.tHtml('settings_colors_tab')}</h3>
            <div class="settings-block">
                <h4 class="settings-block-title">${this.tHtml('terminal_colors_global_title')}</h4>
                <div data-global-terminal-colors></div>
            </div>
            <div class="settings-block" id="settThemeSettings">
                <h4 class="settings-block-title">${this.tHtml('settings_theme_title')}</h4>
                <div class="settings-section-desc">${this.tHtml('settings_theme_desc')}</div>
                <div class="settings-section-desc">${this.tHtml('settings_theme_scope_desc')}</div>
                <div class="modal-field">
                    <label for="settThemePreference">${this.tHtml('settings_theme_preference')}</label>
                    <select id="settThemePreference" class="omt-dd">
                        <option value="light" ${themePreference === 'light' ? 'selected' : ''}>${this.tHtml('theme_light')}</option>
                        <option value="dark" ${themePreference === 'dark' ? 'selected' : ''}>${this.tHtml('theme_dark')}</option>
                        <option value="system" ${themePreference === 'system' ? 'selected' : ''}>${this.tHtml('theme_system')}</option>
                    </select>
                    <div id="settThemeEditingMode" class="settings-section-desc"></div>
                </div>
                <div class="modal-field">
                    <label for="settThemeTemperature">${this.tHtml('settings_theme_temperature')}</label>
                    <div class="settings-inline-field">
                        <input id="settThemeTemperature" type="range" min="-100" max="100" step="1" value="${themeConfig[editingThemeMode]?.temperature ?? -100}">
                        <output id="settThemeTemperatureValue" for="settThemeTemperature" aria-live="polite">${themeConfig[editingThemeMode]?.temperature ?? -100}</output>
                    </div>
                    <div class="settings-actions">
                        <button type="button" class="modal-btn" data-theme-temperature="-100">${this.tHtml('settings_theme_cool')}</button>
                        <button type="button" class="modal-btn" data-theme-temperature="0">${this.tHtml('settings_theme_neutral')}</button>
                        <button type="button" class="modal-btn" id="settThemeWarm" data-theme-temperature="100">${this.tHtml('settings_theme_warm')}</button>
                        <button type="button" class="modal-btn" id="settThemeReset">${this.tHtml('settings_theme_reset')}</button>
                    </div>
                </div>
                <div class="modal-field">
                    <label for="settThemeAmbient">${this.tHtml('settings_theme_ambient')}</label>
                    <div class="settings-inline-field">
                        <input id="settThemeAmbient" type="range" min="0" max="100" step="5" value="${ambientPct}">
                        <output id="settThemeAmbientValue" for="settThemeAmbient" aria-live="polite">${ambientPct}%</output>
                    </div>
                    <div class="settings-section-desc">${this.tHtml('settings_theme_ambient_desc')}</div>
                </div>
                <div class="modal-field">
                    <label for="settThemeTerminalBackdrop">${this.tHtml('settings_theme_backdrop')}</label>
                    <select id="settThemeTerminalBackdrop" class="omt-dd">
                        <option value="ambient" ${terminalBackdrop === 'ambient' ? 'selected' : ''}>${this.tHtml('settings_theme_backdrop_ambient')}</option>
                        <option value="solid" ${terminalBackdrop === 'solid' ? 'selected' : ''}>${this.tHtml('settings_theme_backdrop_solid')}</option>
                    </select>
                    <div class="settings-section-desc">${this.tHtml('settings_theme_backdrop_desc')}</div>
                </div>
                <div class="modal-field">
                    <label class="omta-update-toggle">
                        <input id="settThemeContrastBoost" type="checkbox" ${contrastBoost ? 'checked' : ''}>
                        <span>${this.tHtml('settings_theme_contrast_boost')}</span>
                    </label>
                    <div class="settings-section-desc">${this.tHtml('settings_theme_contrast_boost_desc')}</div>
                </div>
                <div class="settings-block" id="settThemePreview">
                    <h4 class="settings-block-title">${this.tHtml('settings_theme_preview_title')}</h4>
                    <div class="settings-section-desc">${this.tHtml('settings_theme_preview_desc')}</div>
                    <div id="settThemeSemanticPreview" style="display:grid;grid-template-columns:repeat(auto-fit,minmax(150px,1fr));gap:8px">
                        <div class="settings-choice" data-theme-preview="normal">
                            <span class="settings-field-label" data-theme-preview-label></span>
                            <span data-theme-preview-text></span>
                        </div>
                        <div class="settings-choice" data-theme-preview="auxiliary">
                            <span class="settings-field-label" data-theme-preview-label></span>
                            <span data-theme-preview-text></span>
                        </div>
                        <div class="settings-choice" data-theme-preview="selected">
                            <span class="settings-field-label" data-theme-preview-label></span>
                            <span data-theme-preview-text></span>
                        </div>
                        <div class="settings-choice" data-theme-preview="error">
                            <span class="settings-field-label" data-theme-preview-label></span>
                            <span data-theme-preview-text></span>
                        </div>
                    </div>
                    <div class="settings-field-label" style="margin-top:14px">${this.tHtml('settings_theme_preview_agent')}</div>
                    <div id="settThemeAgentPreview" style="display:grid;grid-template-columns:repeat(auto-fit,minmax(150px,1fr));gap:8px">
                        <div class="settings-choice" data-theme-agent="agent-user">
                            <span class="settings-field-label" data-theme-agent-label></span>
                            <span data-theme-agent-text></span>
                        </div>
                        <div class="settings-choice" data-theme-agent="agent-assistant">
                            <span class="settings-field-label" data-theme-agent-label></span>
                            <span data-theme-agent-text></span>
                        </div>
                        <div class="settings-choice" data-theme-agent="agent-tool">
                            <span class="settings-field-label" data-theme-agent-label></span>
                            <span data-theme-agent-text></span>
                        </div>
                    </div>
                    <div class="settings-field-label" style="margin-top:14px">${this.tHtml('settings_theme_preview_ansi')}</div>
                    <div class="settings-section-desc">${this.tHtml('settings_theme_preview_ansi_hint')}</div>
                    <div id="settThemeAnsiPreview" style="display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:8px"></div>
                </div>
                <details class="settings-disclosure">
                    <summary>${this.tHtml('settings_theme_custom_colors')}</summary>
                    <div class="settings-section-desc">${this.tHtml('settings_theme_custom_desc')} ${this.tHtml('settings_theme_example_note')}</div>
                    <div class="modal-field">
                        <label for="settThemeCustom">${this.tHtml('settings_theme_custom_colors')}</label>
                        <textarea id="settThemeCustom" class="authorize-pubkey-text" rows="8" spellcheck="false">${this.escHtml(customDrafts[editingThemeMode])}</textarea>
                    </div>
                    <div class="settings-actions">
                        <button type="button" class="modal-btn" id="settThemeLoadExample">${this.tHtml('settings_theme_load_example')}</button>
                        <button type="button" class="modal-btn primary" id="settThemeApplyCustom">${this.tHtml('settings_theme_apply_custom')}</button>
                    </div>
                </details>
                <details class="settings-disclosure" id="settThemeExportDetails">
                    <summary>${this.tHtml('settings_theme_export_title')}</summary>
                    <div class="settings-section-desc">${this.tHtml('settings_theme_export_desc')}</div>
                    <div class="modal-field">
                        <label for="settThemeExport">${this.tHtml('settings_theme_export_label')}</label>
                        <textarea id="settThemeExport" class="authorize-pubkey-text" rows="14" spellcheck="false"></textarea>
                    </div>
                    <div class="settings-actions">
                        <button type="button" class="modal-btn" id="settThemeExportCopy">${this.tHtml('settings_theme_export_copy')}</button>
                        <button type="button" class="modal-btn" id="settThemeExportRefresh">${this.tHtml('settings_theme_export_refresh')}</button>
                        <button type="button" class="modal-btn primary" id="settThemeExportApply">${this.tHtml('settings_theme_export_apply')}</button>
                    </div>
                </details>
                <div id="settThemeMsg" class="settings-feedback" role="status" aria-live="polite"></div>
            </div>
            <div style="font-size:12px;color:var(--omt-muted);margin-bottom:16px;line-height:1.5">
                ${this.tHtml('settings_terminal_desc')}
            </div>
        `);
        this._renderTerminalColorEditor(el.querySelector('[data-global-terminal-colors]'), 'global');
        const themeRoot = el.querySelector('#settThemeSettings');
        const status = (message, isError = false) => {
            const msg = themeRoot?.querySelector('#settThemeMsg');
            if (!msg) return;
            this.setMsgTone(msg, isError ? 'error' : 'ok');
            msg.textContent = message || '';
        };
        const formatCustom = (custom) => {
            const text = JSON.stringify(custom || {}, null, 2);
            return text === undefined ? '{}' : text;
        };
        const previewColorPattern = /^#(?:[0-9a-f]{3}|[0-9a-f]{4}|[0-9a-f]{6}|[0-9a-f]{8})$/i;
        const setPreviewColor = (element, property, value, fallback = '') => {
            if (!element) return;
            const candidate = typeof value === 'string' && previewColorPattern.test(value)
                ? value : fallback;
            if (typeof candidate === 'string' && previewColorPattern.test(candidate)) {
                element.style[property] = candidate;
            } else {
                element.style.removeProperty(property);
            }
        };
        const translated = key => String(this.t(key) ?? key);
        const syncThemePreview = () => {
            const previewRoot = themeRoot?.querySelector('#settThemePreview');
            if (!previewRoot) return;
            const ui = paletteFor(editingThemeMode);
            const terminal = terminalFor(editingThemeMode);
            setPreviewColor(previewRoot, 'backgroundColor', ui.surface, ui.bg);
            setPreviewColor(previewRoot, 'color', ui.text);
            setPreviewColor(previewRoot, 'borderTopColor', ui.border);

            const semanticSamples = {
                normal: {
                    label: 'settings_theme_preview_normal',
                    sample: 'settings_theme_preview_normal_sample',
                    foreground: ui.text,
                    background: ui.bg,
                },
                auxiliary: {
                    label: 'settings_theme_preview_auxiliary',
                    sample: 'settings_theme_preview_auxiliary_sample',
                    foreground: ui.muted,
                    background: ui.surface,
                },
                selected: {
                    label: 'settings_theme_preview_selected',
                    sample: 'settings_theme_preview_selected_sample',
                    foreground: terminal.selectionForeground || ui.text,
                    background: terminal.selectionBackground || ui['accent-soft'] || ui.surface,
                },
                error: {
                    label: 'settings_theme_preview_error',
                    sample: 'settings_theme_preview_error_sample',
                    foreground: ui.danger,
                    background: ui['danger-soft'] || ui.surface,
                },
            };
            for (const [name, sample] of Object.entries(semanticSamples)) {
                const card = previewRoot.querySelector(`[data-theme-preview="${name}"]`);
                if (!card) continue;
                const label = card.querySelector('[data-theme-preview-label]');
                const text = card.querySelector('[data-theme-preview-text]');
                if (label) label.textContent = translated(sample.label);
                if (text) text.textContent = translated(sample.sample);
                setPreviewColor(card, 'backgroundColor', sample.background, ui.surface);
                setPreviewColor(card, 'borderColor', ui.border);
                setPreviewColor(card, 'color', sample.foreground, ui.text);
                setPreviewColor(label, 'color', ui.subtle, ui.muted);
                setPreviewColor(text, 'color', sample.foreground, ui.text);
            }

            const agentSamples = [
                ['agent-user', 'settings_theme_preview_agent_user', 'settings_theme_preview_agent_user_sample'],
                ['agent-assistant', 'settings_theme_preview_agent_assistant', 'settings_theme_preview_agent_assistant_sample'],
                ['agent-tool', 'settings_theme_preview_agent_tool', 'settings_theme_preview_agent_tool_sample'],
            ];
            for (const [name, labelKey, sampleKey] of agentSamples) {
                const card = previewRoot.querySelector(`[data-theme-agent="${name}"]`);
                if (!card) continue;
                const label = card.querySelector('[data-theme-agent-label]');
                const text = card.querySelector('[data-theme-agent-text]');
                const foreground = ui[name] || ui.text;
                if (label) label.textContent = translated(labelKey);
                if (text) text.textContent = translated(sampleKey);
                setPreviewColor(card, 'backgroundColor', ui.surface, ui.bg);
                setPreviewColor(card, 'borderColor', ui.border);
                setPreviewColor(card, 'color', foreground, ui.text);
                setPreviewColor(label, 'color', ui.subtle, ui.muted);
                setPreviewColor(text, 'color', foreground, ui.text);
            }

            const ansiRoot = previewRoot.querySelector('#settThemeAnsiPreview');
            if (!ansiRoot) return;
            ansiRoot.replaceChildren();
            for (const key of ansiKeys) {
                const card = document.createElement('div');
                card.className = 'settings-choice';
                card.dataset.themeAnsi = key;
                const label = document.createElement('span');
                label.className = 'settings-field-label';
                label.textContent = key;
                const text = document.createElement('span');
                text.dataset.themeAnsiText = key;
                text.textContent = 'Aa';
                setPreviewColor(card, 'backgroundColor', terminal.background, ui.bg);
                setPreviewColor(card, 'borderColor', ui.border);
                setPreviewColor(label, 'color', ui.subtle, ui.muted);
                setPreviewColor(text, 'color', terminal[key], ui.text);
                card.append(label, text);
                ansiRoot.append(card);
            }
        };
        const syncThemeEditor = () => {
            const entry = themeConfig[editingThemeMode] || { temperature: -100, custom: {} };
            const range = themeRoot?.querySelector('#settThemeTemperature');
            const output = themeRoot?.querySelector('#settThemeTemperatureValue');
            const custom = themeRoot?.querySelector('#settThemeCustom');
            const exportArea = themeRoot?.querySelector('#settThemeExport');
            const editingMode = themeRoot?.querySelector('#settThemeEditingMode');
            if (range) range.value = String(entry.temperature);
            if (output) output.textContent = String(entry.temperature);
            if (custom) custom.value = customDrafts[editingThemeMode] ?? formatCustom(entry.custom);
            if (exportArea) exportArea.value = exportDrafts[editingThemeMode] ?? exportFor(editingThemeMode);
            const warmButton = themeRoot?.querySelector('#settThemeWarm');
            if (warmButton) {
                warmButton.textContent = translated(editingThemeMode === 'dark'
                    ? 'settings_theme_warm_soft' : 'settings_theme_warm');
            }
            if (editingMode) {
                editingMode.textContent = this.t('settings_theme_editing_mode', {
                    mode: this.t(editingThemeMode === 'light'
                        ? 'settings_theme_light_scheme' : 'settings_theme_dark_scheme'),
                });
            }
            syncThemePreview();
        };
        const syncEditingModeToCurrent = () => {
            const custom = themeRoot?.querySelector('#settThemeCustom');
            if (custom) customDrafts[editingThemeMode] = custom.value;
            const exportArea = themeRoot?.querySelector('#settThemeExport');
            if (exportArea) {
                exportDrafts[editingThemeMode] = exportArea.value;
                exportDraftDirty[editingThemeMode] = exportArea.value !== exportBaselines[editingThemeMode];
            }
            let currentMode = editingThemeMode;
            try {
                currentMode = themeApi && typeof themeApi.mode === 'function'
                    ? (themeApi.mode() === 'light' ? 'light' : 'dark')
                    : (document.body.classList.contains('theme-light') ? 'light' : 'dark');
            } catch (_) {}
            if (currentMode !== editingThemeMode) {
                editingThemeMode = currentMode;
                syncThemeEditor();
            }
        };
        const readLatestThemeConfig = () => {
            if (!themeApi || typeof themeApi.read !== 'function') return themeConfig;
            try {
                const latest = themeApi.read();
                for (const mode of ['light', 'dark']) {
                    if (customDrafts[mode] === persistedCustom(mode)) {
                        customDrafts[mode] = JSON.stringify(latest[mode]?.custom || {}, null, 2);
                    }
                }
                themeConfig = latest;
                for (const mode of ['light', 'dark']) {
                    if (!exportDraftDirty[mode]) {
                        const text = exportFor(mode);
                        exportDrafts[mode] = text;
                        exportBaselines[mode] = text;
                    }
                }
                syncThemeEditor();
            } catch (_) {}
            return themeConfig;
        };
        // codex delta#4 P1：收割（搜索索引离屏渲染）时不得替换真实页面的
        // dirty 检测/同步闭包——新闭包的 themeRoot 指向离屏容器，真实页面
        // 的未保存状态会被读成 false（离开确认失效 + 收割后误判干净触发
        // 重放丢输入）。离屏渲染只为收条目，这两个函数保留上次真实渲染
        // 的闭包。
        if (!this._settingsHarvestMode) {
        this._themeHasUnsavedChanges = () => {
            if (this._settingsTab !== 'colors') return false;
            const custom = themeRoot?.querySelector('#settThemeCustom');
            if (custom) customDrafts[editingThemeMode] = custom.value;
            const exportArea = themeRoot?.querySelector('#settThemeExport');
            if (exportArea) {
                exportDrafts[editingThemeMode] = exportArea.value;
                exportDraftDirty[editingThemeMode] = exportArea.value !== exportBaselines[editingThemeMode];
            }
            return ['light', 'dark'].some(mode => customDrafts[mode] !== persistedCustom(mode)
                || exportDraftDirty[mode]);
        };
        this._syncThemeSettings = () => {
            if (!themeRoot?.isConnected) return;
            syncEditingModeToCurrent();
            readLatestThemeConfig();
            const preference = themeRoot.querySelector('#settThemePreference');
            if (preference) preference.value = this._getThemePref();
        };
        }
        const saveThemeConfig = (nextConfig, successKey = 'settings_theme_saved') => {
            if (!themeApi || typeof themeApi.save !== 'function') {
                status(this.t('settings_theme_unavailable'), true);
                return false;
            }
            const previous = themeConfig;
            const payload = cloneThemeConfig(nextConfig);
            const failed = (error) => {
                themeConfig = previous;
                syncThemeEditor();
                status(this.t('settings_theme_save_failed', {
                    message: String(error?.message || error || 'unknown error'),
                }), true);
                return false;
            };
            try {
                themeApi.save(payload);
                themeConfig = payload;
                for (const mode of ['light', 'dark']) {
                    if (!exportDraftDirty[mode]) {
                        const text = exportFor(mode);
                        exportDrafts[mode] = text;
                        exportBaselines[mode] = text;
                    }
                }
                syncThemeEditor();
                status(this.t(successKey));
                return true;
            } catch (error) {
                return failed(error);
            }
        };
        const setTemperature = (rawValue) => {
            const value = Number(rawValue);
            if (!Number.isFinite(value)) return;
            syncEditingModeToCurrent();
            const nextConfig = cloneThemeConfig(readLatestThemeConfig());
            nextConfig[editingThemeMode].temperature = Math.max(-100, Math.min(100, Math.round(value)));
            const range = themeRoot?.querySelector('#settThemeTemperature');
            const output = themeRoot?.querySelector('#settThemeTemperatureValue');
            if (range) range.value = String(nextConfig[editingThemeMode].temperature);
            if (output) output.textContent = String(nextConfig[editingThemeMode].temperature);
            void saveThemeConfig(nextConfig);
        };
        themeRoot?.querySelector('#settThemePreference')?.addEventListener('change', event => {
            const input = event.target;
            try {
                syncEditingModeToCurrent();
                this._setThemePref(input.value);
                this.applyTheme();
                const custom = themeRoot?.querySelector('#settThemeCustom');
                if (custom) customDrafts[editingThemeMode] = custom.value;
                const exportArea = themeRoot?.querySelector('#settThemeExport');
                if (exportArea) {
                    exportDrafts[editingThemeMode] = exportArea.value;
                    exportDraftDirty[editingThemeMode] = exportArea.value !== exportBaselines[editingThemeMode];
                }
                editingThemeMode = input.value === 'light' || input.value === 'dark'
                    ? input.value
                    : (themeApi && typeof themeApi.mode === 'function'
                        ? (themeApi.mode() === 'light' ? 'light' : 'dark')
                        : (document.body.classList.contains('theme-light') ? 'light' : 'dark'));
                syncThemeEditor();
            } catch (error) {
                status(this.t('settings_theme_save_failed', {
                    message: String(error?.message || error || 'unknown error'),
                }), true);
            }
        });
        themeRoot?.querySelector('#settThemeTemperature')?.addEventListener('input', event => {
            setTemperature(event.target.value);
        });
        themeRoot?.querySelectorAll('[data-theme-temperature]').forEach(button => {
            button.addEventListener('click', () => setTemperature(button.getAttribute('data-theme-temperature')));
        });
        themeRoot?.querySelector('#settThemeAmbient')?.addEventListener('input', event => {
            const value = Math.max(0, Math.min(100, Math.round(Number(event.target.value) || 0)));
            const output = themeRoot?.querySelector('#settThemeAmbientValue');
            if (output) output.textContent = value + '%';
            try {
                localStorage.setItem('omt_ambient_level', String(value / 100));
            } catch (_) {}
            try {
                if (themeApi && typeof themeApi.apply === 'function') themeApi.apply();
            } catch (_) {}
        });
        themeRoot?.querySelector('#settThemeTerminalBackdrop')?.addEventListener('change', event => {
            const value = event.target.value === 'ambient' ? 'ambient' : 'solid';
            try {
                localStorage.setItem('omt_terminal_backdrop', value);
            } catch (_) {}
            // body class (container transparency) + live xterm theme re-push
            try {
                if (themeApi && typeof themeApi.apply === 'function') themeApi.apply();
            } catch (_) {}
            try {
                if (typeof this.applyTerminalTheme === 'function') this.applyTerminalTheme();
            } catch (_) {}
        });
        themeRoot?.querySelector('#settThemeContrastBoost')?.addEventListener('change', event => {
            try {
                localStorage.setItem('omt_terminal_contrast_boost', event.target.checked ? '1' : '0');
            } catch (_) {}
            // Live: applyTerminalTheme pushes the ratio to every open term
            try {
                if (typeof this.applyTerminalTheme === 'function') this.applyTerminalTheme();
            } catch (_) {}
        });
        themeRoot?.querySelector('#settThemeCustom')?.addEventListener('input', event => {
            customDrafts[editingThemeMode] = event.target.value;
        });
        themeRoot?.querySelector('#settThemeExport')?.addEventListener('input', event => {
            exportDrafts[editingThemeMode] = event.target.value;
            exportDraftDirty[editingThemeMode] = event.target.value !== exportBaselines[editingThemeMode];
        });
        themeRoot?.querySelector('#settThemeLoadExample')?.addEventListener('click', () => {
            try {
                syncEditingModeToCurrent();
                const example = themeApi && typeof themeApi.example === 'function'
                    ? themeApi.example(editingThemeMode) : null;
                if (!example) throw Error('example unavailable');
                const text = typeof example === 'string' ? example : formatCustom(example);
                customDrafts[editingThemeMode] = text;
                const custom = themeRoot.querySelector('#settThemeCustom');
                if (custom) custom.value = text;
                status(this.t('settings_theme_example_loaded'));
            } catch (error) {
                status(this.t('settings_theme_save_failed', {
                    message: String(error?.message || error || 'unknown error'),
                }), true);
            }
        });
        themeRoot?.querySelector('#settThemeApplyCustom')?.addEventListener('click', () => {
            syncEditingModeToCurrent();
            const custom = themeRoot.querySelector('#settThemeCustom');
            let parsed;
            try {
                parsed = JSON.parse(custom?.value || '{}');
            } catch (_) {
                status(this.t('settings_theme_invalid_json'), true);
                return;
            }
            if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
                status(this.t('settings_theme_invalid_object'), true);
                return;
            }
            const nextConfig = cloneThemeConfig(readLatestThemeConfig());
            nextConfig[editingThemeMode].custom = parsed;
            customDrafts[editingThemeMode] = formatCustom(parsed);
            void saveThemeConfig(nextConfig);
        });
        themeRoot?.querySelector('#settThemeExportCopy')?.addEventListener('click', () => {
            const exportArea = themeRoot.querySelector('#settThemeExport');
            const text = exportArea?.value || '';
            const copy = async () => {
                let copied = false;
                try {
                    if (typeof navigator !== 'undefined' && navigator.clipboard
                        && typeof navigator.clipboard.writeText === 'function') {
                        await navigator.clipboard.writeText(text);
                        copied = true;
                    } else if (exportArea && typeof document.execCommand === 'function') {
                        exportArea.focus();
                        exportArea.select();
                        copied = document.execCommand('copy') === true;
                    }
                } catch (_) {}
                status(this.t(copied ? 'settings_theme_export_copied' : 'settings_theme_export_copy_failed'), !copied);
            };
            void copy();
        });
        themeRoot?.querySelector('#settThemeExportRefresh')?.addEventListener('click', () => {
            syncEditingModeToCurrent();
            readLatestThemeConfig();
            const text = exportFor(editingThemeMode);
            exportDrafts[editingThemeMode] = text;
            exportBaselines[editingThemeMode] = text;
            exportDraftDirty[editingThemeMode] = false;
            const exportArea = themeRoot.querySelector('#settThemeExport');
            if (exportArea) exportArea.value = text;
            status(this.t('settings_theme_export_refreshed'));
        });
        themeRoot?.querySelector('#settThemeExportApply')?.addEventListener('click', () => {
            syncEditingModeToCurrent();
            const exportArea = themeRoot.querySelector('#settThemeExport');
            let parsed;
            try {
                parsed = JSON.parse(exportArea?.value || '');
            } catch (_) {
                status(this.t('settings_theme_export_invalid_json'), true);
                return;
            }
            if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)
                || !parsed.ui || typeof parsed.ui !== 'object' || Array.isArray(parsed.ui)
                || !parsed.terminal || typeof parsed.terminal !== 'object' || Array.isArray(parsed.terminal)) {
                status(this.t('settings_theme_export_invalid'), true);
                return;
            }
            const nextConfig = cloneThemeConfig(readLatestThemeConfig());
            nextConfig[editingThemeMode].custom = {
                ui: parsed.ui,
                terminal: parsed.terminal,
            };
            try {
                if (themeApi && typeof themeApi.validate === 'function') themeApi.validate(nextConfig);
            } catch (_) {
                status(this.t('settings_theme_export_invalid'), true);
                return;
            }
            if (!saveThemeConfig(nextConfig, 'settings_theme_export_applied')) return;
            customDrafts[editingThemeMode] = formatCustom(nextConfig[editingThemeMode].custom);
            const text = exportFor(editingThemeMode);
            exportDrafts[editingThemeMode] = text;
            exportBaselines[editingThemeMode] = text;
            exportDraftDirty[editingThemeMode] = false;
            syncThemeEditor();
        });
        themeRoot?.querySelector('#settThemeReset')?.addEventListener('click', () => {
            syncEditingModeToCurrent();
            const nextConfig = cloneThemeConfig(readLatestThemeConfig());
            nextConfig[editingThemeMode] = { temperature: -100, custom: {} };
            customDrafts[editingThemeMode] = '{}';
            void saveThemeConfig(nextConfig, 'settings_theme_reset_done');
        });
        syncThemeEditor();
        if (themeReadError) {
            status(this.t('settings_theme_save_failed', {
                message: String(themeReadError?.message || themeReadError || 'unknown error'),
            }), true);
        } else if (!themeApi) {
            status(this.t('settings_theme_unavailable'), true);
        }
    }

    // Soft keyboard settings — mobile-shell behavior. The auto-show
    // toggle moved here from the Terminal page; future soft-keyboard
    // options land on this page.
    _renderSoftKbSettings(el) {
        const mobile = this._shellInfo && this._shellInfo.mobile_shell === true;
        const android = mobile && this._shellInfo.platform === 'android';
        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <h3 class="settings-section-title">${this.tHtml('settings_softkb_tab')}</h3>
            <div class="settings-section-desc">${this.tHtml('settings_softkb_desc')}</div>
            ${mobile ? `
            <fieldset class="settings-block kb-input-settings">
                <legend>${this.tHtml('kb_input_layouts')}</legend>
                <div class="kb-input-layouts"></div>
            </fieldset>
            <div class="settings-block">
                <div class="st-row-wide">
                    <div class="st-row-text">
                        <div class="st-row-title">${this.tHtml('settings_soft_kb_auto')}</div>
                        <div class="st-row-desc">${this.tHtml('settings_soft_kb_auto_desc')}</div>
                    </div>
                    <label class="st-switch">
                        <input type="checkbox" id="setSoftKbAuto" data-act="set-soft-kb-auto" ${this._softKbAutoShow() ? 'checked' : ''}>
                        <span></span>
                    </label>
                </div>
                <div class="st-row-wide">
                    <div class="st-row-text">
                        <div class="st-row-title" id="settingsFloatingKeyboardLabel">${this.tHtml('settings_soft_kb_floating')}</div>
                        <div class="st-row-desc">${this.tHtml('settings_soft_kb_floating_desc')}</div>
                    </div>
                    <label class="st-switch">
                        <input type="checkbox" data-act="set-normal-floating-keyboard" aria-labelledby="settingsFloatingKeyboardLabel" ${this._normalKeyboardFloats?.() ? 'checked' : ''}>
                        <span></span>
                    </label>
                </div>
                ${android ? `
                <div class="st-row-wide">
                    <div class="st-row-text">
                        <div class="st-row-title">${this.tHtml('settings_ime_pan_lift')}</div>
                        <div class="st-row-desc">${this.tHtml('settings_ime_pan_lift_desc')}</div>
                    </div>
                    <label class="st-switch">
                        <input type="checkbox" id="setImePanLift" data-act="set-ime-pan-lift" ${this._imePanLiftEnabled() ? 'checked' : ''}>
                        <span></span>
                    </label>
                </div>` : ''}
            </div>` : `<div class="settings-section-desc">${this.tHtml('settings_softkb_desktop_hint')}</div>`}
            <div class="settings-block modal-field kb-height-settings"></div>
        `);
        this._kb?.renderLayoutSettings(el.querySelector('.kb-input-layouts'), el);
        this._kb?.renderHeightSettings(el.querySelector('.kb-height-settings'), 'settingsKeyboardHeight');
    }

    _renderTerminalSettings(el) {
        const cur = this._readFontSettings();
        const presets = [
            ["'JetBrains Mono', 'Fira Code', 'Cascadia Code', 'Consolas', monospace", this.t('settings_terminal_default_font')],
            ["'Fira Code', monospace", 'Fira Code'],
            ["'Cascadia Code', monospace", 'Cascadia Code'],
            ["'Menlo', monospace", 'Menlo'],
            ["'Consolas', monospace", 'Consolas'],
            ["'Courier New', monospace", 'Courier New'],
            ["monospace", this.t('settings_terminal_system_font')],
        ];
        const presetMatch = presets.find(p => p[0] === cur.fontFamily);
        const isCustom = !presetMatch;
        const options = presets.map(([val, label]) => {
            const sel = (!isCustom && val === cur.fontFamily) ? 'selected' : '';
            return `<option value="${this.escAttr(val)}" ${sel}>${this.escHtml(label)}</option>`;
        }).join('') + `<option value="__custom__" ${isCustom ? 'selected' : ''}>${this.tHtml('settings_terminal_custom_option')}</option>`;
        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <h3 class="settings-section-title">${this.tHtml('terminal')}</h3>
            ${this._shellInfo?.split_view ? `
            <div class="modal-field">
                <label for="setSplitRestoreOnLogin">${this.tHtml('split_startup_view')}</label>
                <select id="setSplitRestoreOnLogin" class="omt-dd" aria-describedby="splitRestoreOnLoginDesc">
                    <option value="normal">${this.tHtml('split_startup_normal_view')}</option>
                    <option value="split" ${this._splitRestoreOnLoginEnabled() ? 'selected' : ''}>${this.tHtml('split_view')}</option>
                </select>
                <button type="button" class="modal-btn" id="splitHistory">${this.tHtml('split_history')}</button>
                <div class="st-row-desc" id="splitRestoreOnLoginDesc">${this.tHtml('split_startup_view_desc')}</div>
            </div>` : ''}
            <div class="modal-field">
                <label for="setToolbarPosition">${this.tHtml('settings_toolbar_position')}</label>
                <select id="setToolbarPosition" class="omt-dd" aria-describedby="toolbarPositionDesc">
                    <option value="top">${this.tHtml('settings_toolbar_top')}</option>
                    <option value="bottom" ${this._toolbarPosition?.() === 'bottom' ? 'selected' : ''}>${this.tHtml('settings_toolbar_bottom')}</option>
                </select>
                <div class="st-row-desc" id="toolbarPositionDesc">${this.tHtml('settings_toolbar_position_desc')}</div>
            </div>
            <div class="modal-field">
                <label for="termFontFamily">${this.tHtml('settings_terminal_font_family')}</label>
                <select id="termFontFamily" class="omt-dd">${options}</select>
            </div>
            <div class="modal-field" id="termFontCustomWrap" style="display:${isCustom ? 'block' : 'none'}">
                <label for="termFontCustom">${this.tHtml('settings_terminal_custom_font')}</label>
                <input id="termFontCustom" type="text" placeholder="'MyFont', monospace" value="${isCustom ? this.escAttr(cur.fontFamily) : ''}">
            </div>
            <div class="modal-field">
                <label for="termFontSize">${this.tHtml('settings_terminal_font_size')}</label>
                <div class="settings-font-size-stepper">
                    <button type="button" class="modal-btn settings-stepper-btn" data-font-step="-1" aria-label="${this.escAttr(this.t('split_font_smaller'))}">−</button>
                    <input id="termFontSize" type="number" required inputmode="numeric" min="10" max="24" step="1" value="${cur.fontSize}" class="settings-number-input">
                    <button type="button" class="modal-btn settings-stepper-btn" data-font-step="1" aria-label="${this.escAttr(this.t('split_font_larger'))}">+</button>
                </div>
            </div>
            <div class="settings-font-preview" id="termFontPreview" aria-hidden="true">${this.tHtml('settings_terminal_preview')}</div>
            <div id="settTerminalMsg" class="settings-feedback" role="status"></div>
            <div class="settings-actions">
                <button class="modal-btn primary" data-act="terminal-settings-save">${this.tHtml('settings_terminal_apply')}</button>
                <button class="modal-btn" data-act="terminal-settings-reset">${this.tHtml('reset_to_default')}</button>
            </div>
        `);
        const sel = document.getElementById('termFontFamily');
        const wrap = document.getElementById('termFontCustomWrap');
        if (sel && wrap) {
            sel.addEventListener('change', () => {
                wrap.style.display = sel.value === '__custom__' ? 'block' : 'none';
                this._terminalSettingsPreview();
            });
        }
        el.querySelectorAll('#termFontSize, #termFontCustom').forEach(input => {
            input.addEventListener('input', () => this._terminalSettingsPreview());
        });
        el.querySelectorAll('[data-font-step]').forEach(btn => {
            btn.addEventListener('click', () => {
                const sizeInput = document.getElementById('termFontSize');
                if (!sizeInput) return;
                const step = Number(btn.getAttribute('data-font-step')) || 0;
                const curVal = parseInt(sizeInput.value, 10);
                const base = Number.isFinite(curVal) ? curVal : 14;
                sizeInput.value = String(Math.max(10, Math.min(24, base + step)));
                sizeInput.dispatchEvent(new Event('input', { bubbles: true }));
            });
        });
        el.querySelector('#splitHistory')?.addEventListener('click', () => this._splitOpenHistory());
        el.querySelector('#setSplitRestoreOnLogin')?.addEventListener('change', event => {
            this._setSplitRestoreOnLogin(event.currentTarget);
            this._settingsRememberValues(['setSplitRestoreOnLogin']);
        });
        el.querySelector('#setToolbarPosition').addEventListener('change', event => {
            this._setToolbarPosition(event.currentTarget);
            this._settingsRememberValues(['setToolbarPosition']);
        });
        this._terminalSettingsPreview();
        this._settingsRememberValues();
    }

    _terminalSettingsPreview() {
        const preview = document.getElementById('termFontPreview');
        if (!preview) return;
        const selected = document.getElementById('termFontFamily')?.value;
        const family = selected === '__custom__' ? document.getElementById('termFontCustom')?.value : selected;
        const size = Number(document.getElementById('termFontSize')?.value);
        preview.style.fontFamily = family || 'monospace';
        if (size >= 10 && size <= 24) preview.style.fontSize = size + 'px';
    }

    _terminalSettingsSave() {
        const sel = document.getElementById('termFontFamily');
        const custom = document.getElementById('termFontCustom');
        const sizeEl = document.getElementById('termFontSize');
        if (sizeEl && !sizeEl.reportValidity()) return;
        let family;
        if (sel && sel.value === '__custom__') {
            family = (custom && custom.value.trim()) || "monospace";
        } else {
            family = sel ? sel.value : "monospace";
        }
        const size = parseInt(sizeEl ? sizeEl.value : '14', 10);
        const msg = document.getElementById('settTerminalMsg');
        if (this._writeFontSettings({ fontFamily: family, fontSize: size }) === false) {
            if (msg) { this.setMsgTone(msg, 'error'); msg.textContent = this.t('settings_local_save_failed'); }
            return;
        }
        this._settingsRememberValues(['termFontFamily', 'termFontCustom', 'termFontSize']);
        if (msg) { this.setMsgTone(msg, 'ok'); msg.textContent = this.t('settings_terminal_saved'); }
    }

    _terminalSettingsReset() {
        try {
            localStorage.removeItem('term_font_family');
            localStorage.removeItem('term_font_size');
        } catch (e) {}
        this.applyFontSettings();
        const content = document.getElementById('settingsContent');
        this._renderTerminalSettings(content);
        window.__omtDropdowns?.mountOmtDropdownsIn(content);
        const msg = document.getElementById('settTerminalMsg');
        if (msg) msg.textContent = this.t('settings_defaults_restored');
    }

    // --- Global new-session defaults, one group per target OS ---
    // LOCAL-ONLY by design (sessions.js): these values are executed on
    // devices, so they must never be server-controlled; per-device overrides
    // live in the device settings modal (also local).
    _renderSessionSettings(el) {
        const saved = this._sessionDefaultsDoc();
        const group = (osKey, osLabel, cmdPlaceholder) => `
            <div class="settings-block">
                <h4 class="settings-block-title">${osLabel}</h4>
                <div class="modal-field">
                    <label for="settSession${osKey}Cmd">${this.tHtml('settings_session_cmd_label')}</label>
                    <input id="settSession${osKey}Cmd" type="text" autocomplete="off" spellcheck="false" placeholder="${this.escAttr(cmdPlaceholder)}" value="${this.escAttr(saved[osKey.toLowerCase()].cmd)}">
                </div>
                <div class="modal-field">
                    <label for="settSession${osKey}Args">${this.tHtml('settings_session_args_label')}</label>
                    <input id="settSession${osKey}Args" type="text" autocomplete="off" spellcheck="false" placeholder='["-l"]' value="${this.escAttr(saved[osKey.toLowerCase()].args)}">
                </div>
                <div class="modal-field">
                    <label for="settSession${osKey}Cwd">${this.tHtml('settings_session_cwd_label')}</label>
                    <input id="settSession${osKey}Cwd" type="text" autocomplete="off" spellcheck="false" placeholder="/home/user" value="${this.escAttr(saved[osKey.toLowerCase()].cwd)}">
                </div>
            </div>`;
        const globalPerm = this.getGlobalAcpPermissionMode?.() || 'ask';
        const enterMode = this.getAcpEnterMode();
        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <h3 class="settings-section-title">${this.tHtml('settings_session_title')}</h3>
            <div class="settings-section-desc">${this.tHtml('settings_session_desc')}</div>
            <div class="settings-block">
                <h4 class="settings-block-title">${this.tHtml('new_session_kind_acp')}</h4>
                <div class="modal-field">
                    <label for="settGlobalAcpPerm">${this.tHtml('acp_perm_mode_label')}</label>
                    <select id="settGlobalAcpPerm" class="omt-dd ns-acp-perm-select">
                        <option value="ask"${globalPerm === 'ask' ? ' selected' : ''}>${this.tHtml('acp_perm_mode_ask')}</option>
                        <option value="auto_edit"${globalPerm === 'auto_edit' ? ' selected' : ''}>${this.tHtml('acp_perm_mode_auto_edit')}</option>
                        <option value="yolo"${globalPerm === 'yolo' ? ' selected' : ''}>${this.tHtml('acp_perm_mode_yolo')}</option>
                    </select>
                    <div style="font-size:11px;color:var(--omt-subtle);margin-top:4px">${this.tHtml('acp_perm_mode_desc')}</div>
                </div>
                <div class="modal-field">
                    <label for="settAcpEnterMode">${this.tHtml('acp_enter_mode_label')}</label>
                    <select id="settAcpEnterMode" class="omt-dd ns-acp-perm-select">
                        <option value="send"${enterMode === 'send' ? ' selected' : ''}>${this.tHtml('acp_enter_mode_send')}</option>
                        <option value="newline"${enterMode === 'newline' ? ' selected' : ''}>${this.tHtml('acp_enter_mode_newline')}</option>
                    </select>
                    <div style="font-size:11px;color:var(--omt-subtle);margin-top:4px">${this.tHtml('acp_enter_mode_desc')}</div>
                </div>
            </div>
            ${group('Macos', 'macOS', 'zsh')}
            ${group('Linux', 'Linux', 'bash')}
            ${group('Windows', 'Windows', 'cmd.exe')}
            <div style="font-size:11px;color:var(--omt-subtle);margin:0 0 12px 0;line-height:1.5">${this.tHtml('settings_session_empty_hint')}</div>
            <div class="settings-actions">
                <button class="modal-btn primary" data-act="session-defaults-save">${this.tHtml('save')}</button>
            </div>
            <div id="settSessionMsg" class="settings-feedback" role="status"></div>
        `);
        this._settingsRememberValues();
    }

    getAcpEnterMode() {
        try {
            return localStorage.getItem('omt_acp_enter_mode') === 'newline' ? 'newline' : 'send';
        } catch (_) {
            return 'send';
        }
    }

    setAcpEnterMode(mode) {
        const normalized = mode === 'newline' ? 'newline' : 'send';
        try {
            if (normalized === 'send') localStorage.removeItem('omt_acp_enter_mode');
            else localStorage.setItem('omt_acp_enter_mode', 'newline');
        } catch (_) {}
        window.__omtAcpView?.AcpSessionView?.setEnterModeAll?.(normalized);
    }

    _sessionSettingsSave() {
        const msg = document.getElementById('settSessionMsg');
        const group = (osKey) => ({
            cmd: document.getElementById(`settSession${osKey}Cmd`)?.value || '',
            args: document.getElementById(`settSession${osKey}Args`)?.value || '',
            cwd: document.getElementById(`settSession${osKey}Cwd`)?.value || '',
        });
        const globalPermEl = document.getElementById('settGlobalAcpPerm');
        if (globalPermEl && typeof this.setGlobalAcpPermissionMode === 'function') {
            this.setGlobalAcpPermissionMode(globalPermEl.value);
        }
        const enterModeEl = document.getElementById('settAcpEnterMode');
        if (enterModeEl) {
            this.setAcpEnterMode(enterModeEl.value);
        }
        this._saveSessionDefaults({ linux: group('Linux'), macos: group('Macos'), windows: group('Windows') });
        this._settingsRememberValues([
            'settGlobalAcpPerm', 'settAcpEnterMode',
            'settSessionLinuxCmd', 'settSessionLinuxArgs', 'settSessionLinuxCwd',
            'settSessionMacosCmd', 'settSessionMacosArgs', 'settSessionMacosCwd',
            'settSessionWindowsCmd', 'settSessionWindowsArgs', 'settSessionWindowsCwd',
        ]);
        if (msg) { this.setMsgTone(msg, 'ok'); msg.textContent = this.t('settings_session_saved'); }
    }

    // Mobile-shell soft keyboard auto-show (Settings → Terminal). Default is
    // ON; only the stored '0' switches it off (mirrors _updateSoftKeyboard-
    // Visibility's read so the two can never drift).
    _softKbAutoShow() {
        try { return localStorage.getItem('omt_soft_kb_auto') !== '0'; } catch (e) { return true; }
    }

    _setSoftKbAuto(on) {
        try {
            if (on) localStorage.removeItem('omt_soft_kb_auto');
            else localStorage.setItem('omt_soft_kb_auto', '0');
        } catch (e) {}
        this._updateSoftKeyboardVisibility();
    }

    // Android system-IME accommodation mode (see app.js _applyAndroidInsets):
    // default OFF = resize mode (the layout shrinks above the keyboard, the
    // terminal reflows and the shared PTY follows — bottom-anchored TUI input
    // like claude's stays visible). ON = pan mode: the view slides up over
    // the keyboard without changing rows.
    _imePanLiftEnabled() {
        // Experimental (2026-10-31 feedback): OFF by default on every
        // platform — opt in from Settings. When enabled, the cursor guard in
        // _applyAndroidInsets still declines the lift whenever it cannot
        // prove the active session's cursor stays on screen.
        const defaultOn = false;
        try {
            const preference = localStorage.getItem('omt_ime_pan_lift');
            return preference === null ? defaultOn : preference === '1';
        } catch (e) { return defaultOn; }
    }

    _setImePanLift(on) {
        try {
            localStorage.setItem('omt_ime_pan_lift', on ? '1' : '0');
        } catch (e) {}
        // Re-run the last insets payload so the gap/class flip applies now,
        // not on the next IME toggle.
        this._applyAndroidInsets(window.__OMT_ANDROID_INSETS__ || this._loadNativeAndroidInsets());
    }

    // --- Advanced parameters ---
    _agentOrderIds() {
        try {
            const ids = JSON.parse(localStorage.getItem('omt_agent_order'));
            if (Array.isArray(ids)) return [...new Set(ids.filter(id => typeof id === 'string' && id))];
        } catch (_) { /* unavailable storage or malformed preference */ }
        return [];
    }

    _orderedAgents(agents) {
        const rank = new Map(this._agentOrderIds().map((id, i) => [id, i]));
        if (!rank.size) return agents;
        return [...agents].sort((a, b) => (rank.get(a.id) ?? rank.size) - (rank.get(b.id) ?? rank.size));
    }

    _renderAgentOrder(el) {
        if (!el) return;
        const names = new Map([
            ['antigravity', 'Antigravity'], ['claude', 'Claude Code'], ['codex', 'Codex'],
            ['pi', 'Pi'], ['opencode', 'OpenCode'], ['qoder', 'Qoder'],
        ]);
        for (const agents of this._deviceAcpAgents?.values() || []) {
            for (const a of agents) if (a.id && !names.has(a.id)) names.set(a.id, a.name || a.id);
        }
        const ids = this._orderedAgents([...names.keys()].map(id => ({ id }))).map(a => a.id);
        const save = (order, focus) => {
            try {
                if (order) {
                    const absent = this._agentOrderIds().filter(id => !names.has(id));
                    localStorage.setItem('omt_agent_order', JSON.stringify([...order, ...absent]));
                } else localStorage.removeItem('omt_agent_order');
            } catch (_) {
                el.querySelector('[role="alert"]').hidden = false;
                return;
            }
            this._renderAgentOrder(el);
            el.querySelectorAll('.agent-order-row')[focus]?.focus();
        };
        el.replaceChildren();
        const reset = document.createElement('button');
        reset.type = 'button';
        reset.className = 'modal-btn';
        reset.textContent = this.t('reset_to_default');
        reset.disabled = !this._agentOrderIds().length;
        reset.onclick = () => save(null, 0);
        for (const [index, id] of ids.entries()) {
            const row = document.createElement('div');
            row.className = 'agent-order-row';
            row.tabIndex = -1;
            const icon = window.__omtAcpView?.makeAgentLogoSvg?.(document, id, 16);
            if (icon) row.append(icon);
            const name = document.createElement('span');
            name.textContent = names.get(id);
            row.append(name);
            for (const delta of [-1, 1]) {
                const button = document.createElement('button');
                button.type = 'button';
                button.className = 'modal-btn';
                button.textContent = delta < 0 ? '↑' : '↓';
                button.title = this.t(delta < 0 ? 'session_context_move_up' : 'session_context_move_down');
                button.setAttribute('aria-label', button.title + ' ' + name.textContent);
                const target = index + delta;
                button.disabled = target < 0 || target >= ids.length;
                button.onclick = () => {
                    const order = [...ids];
                    [order[index], order[target]] = [order[target], order[index]];
                    save(order, target);
                };
                row.append(button);
            }
            el.append(row);
        }
        const error = document.createElement('small');
        error.setAttribute('role', 'alert');
        error.hidden = true;
        error.textContent = this.t('agent_order_failed');
        el.append(reset, error);
    }

    _renderAdvancedSettings(el) {
        const cur = this._readTerminalAdvancedSettings
            ? this._readTerminalAdvancedSettings()
            : { renderFlushMs: 5, reconnectOverlayGraceMs: 2000 };
        this._advancedSettingsExpanded = this._advancedSettingsExpanded || {};
        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <h3 class="settings-section-title">${this.tHtml('settings_advanced')}</h3>
            <div class="settings-section-desc">
                ${this.tHtml('settings_advanced_desc')}
            </div>
            <details class="agent-order">
                <summary><strong>${this.tHtml('agent_order')}</strong><small>${this.tHtml('agent_order_hint')}</small></summary>
                <div id="settAgentOrder"></div>
            </details>
            <label class="dev-mode-row">
                <span><strong>${this.tHtml('developer_mode')}</strong><small>${this.tHtml('developer_hint')}</small></span>
                <input type="checkbox" role="switch" id="settDeveloperMode" ${this._developerMode() ? 'checked' : ''}>
            </label>
            <div class="settings-advanced-list">${this._advancedSettingDefinitions().map(def => this._renderAdvancedSettingItem(def, { ...cur, ...this._advancedSettingsDraft })).join('')}</div>
            <div id="settAdvancedMsg" role="status" style="font-size:12px;margin:8px 0;display:none"></div>
            <div class="settings-actions">
                <button class="modal-btn primary" data-act="advanced-settings-save">${this.tHtml('save')}</button>
                <button class="modal-btn" data-act="advanced-settings-reset">${this.tHtml('reset_to_default')}</button>
            </div>
        `);
        this._renderAgentOrder(el.querySelector?.('#settAgentOrder'));
        const toggle = el.querySelector?.('#settDeveloperMode');
        if (toggle) toggle.onchange = () => {
            try {
                if (toggle.checked) localStorage.setItem('omt_developer_mode', '1');
                else localStorage.removeItem('omt_developer_mode');
            } catch (_) { toggle.checked = this._developerMode(); }
        };
    }

    _advancedSettingDefinitions() {
        return [
            {
                key: 'renderFlushMs',
                inputId: 'termRenderFlushMs',
                storageKey: 'term_render_flush_ms',
                titleKey: 'settings_advanced_render_flush_ms',
                purposeKey: 'settings_advanced_render_flush_purpose',
                hintKey: 'settings_advanced_render_flush_hint',
                min: 0,
                max: 1000,
                step: 1,
                defaultValue: 5,
            },
            {
                key: 'reconnectOverlayGraceMs',
                inputId: 'termReconnectOverlayGraceMs',
                storageKey: 'term_reconnect_overlay_grace_ms',
                titleKey: 'settings_advanced_reconnect_overlay_grace_ms',
                purposeKey: 'settings_advanced_reconnect_overlay_grace_purpose',
                hintKey: 'settings_advanced_reconnect_overlay_grace_hint',
                min: 0,
                max: 5000,
                step: 1,
                defaultValue: 2000,
            },
        ];
    }

    _advancedSettingValueText(value) {
        return `${value} ms`;
    }

    _renderAdvancedSettingItem(def, values) {
        const expanded = this._advancedSettingsExpanded?.[def.key] === true;
        const value = values?.[def.key] ?? def.defaultValue;
        const toggleLabel = expanded ? this.tHtml('hide_details') : this.tHtml('show_details');
        return `
            <div class="settings-advanced-item">
                <button type="button" class="settings-advanced-summary" data-act="advanced-setting-expand" data-arg-key="${this.escAttr(def.key)}" aria-expanded="${expanded ? 'true' : 'false'}">
                    <span class="settings-advanced-summary-main">
                        <span class="settings-advanced-summary-title">${this.tHtml(def.titleKey)}</span>
                        <span class="settings-advanced-summary-purpose">${this.tHtml(def.purposeKey)}</span>
                    </span>
                    <span class="settings-advanced-summary-side">
                        <span class="settings-advanced-summary-value">${this.escHtml(this._advancedSettingValueText(value))}</span>
                        <span class="settings-advanced-summary-toggle">${toggleLabel}</span>
                    </span>
                </button>
                ${expanded ? `
                    <div class="settings-advanced-detail">
                        <div class="settings-advanced-detail-text">${this.tHtml(def.hintKey)}</div>
                        <label class="settings-advanced-input-label" for="${this.escAttr(def.inputId)}">${this.tHtml(def.titleKey)}</label>
                        <input
                            id="${this.escAttr(def.inputId)}"
                            class="settings-advanced-input"
                            type="number"
                            min="${def.min}"
                            max="${def.max}"
                            step="${def.step}"
                            value="${this.escAttr(value)}"
                            required>
                        <div class="settings-advanced-detail-meta">${this.tHtml('settings_advanced_detail_meta', {
                            defaultValue: def.defaultValue,
                            min: def.min,
                            max: def.max,
                        })}</div>
                    </div>
                ` : ''}
            </div>
        `;
    }

    _toggleAdvancedSettingExpanded(key) {
        this._advancedSettingsDraft = this._advancedSettingsDraft || {};
        this._advancedSettingDefinitions().forEach(def => {
            const input = document.getElementById(def.inputId);
            if (input) this._advancedSettingsDraft[def.key] = input.value;
        });
        this._advancedSettingsExpanded = this._advancedSettingsExpanded || {};
        this._advancedSettingsExpanded[key] = !this._advancedSettingsExpanded[key];
        this._renderAdvancedSettings(document.getElementById('settingsContent'));
    }

    _advancedSettingValueFromInput(def, currentValues) {
        const input = document.getElementById(def.inputId);
        const fallback = Number.isFinite(currentValues?.[def.key]) ? currentValues[def.key] : def.defaultValue;
        const raw = parseInt(input ? input.value : (this._advancedSettingsDraft?.[def.key] ?? String(fallback)), 10);
        return Number.isFinite(raw) ? Math.max(def.min, Math.min(def.max, raw)) : def.defaultValue;
    }

    _advancedSettingsSave() {
        const currentValues = this._readTerminalAdvancedSettings
            ? this._readTerminalAdvancedSettings()
            : { renderFlushMs: 5, reconnectOverlayGraceMs: 2000 };
        this._advancedSettingsDraft = this._advancedSettingsDraft || {};
        this._advancedSettingDefinitions().forEach(def => {
            const input = document.getElementById(def.inputId);
            if (input) this._advancedSettingsDraft[def.key] = input.value;
        });
        for (const def of this._advancedSettingDefinitions()) {
            const input = document.getElementById(def.inputId);
            const raw = input ? input.value : this._advancedSettingsDraft?.[def.key];
            if (raw === undefined) continue;
            if (raw === '' || !Number.isInteger(Number(raw)) || Number(raw) < def.min || Number(raw) > def.max) {
                this._advancedSettingsExpanded[def.key] = true;
                this._advancedSettingsDraft = { ...this._advancedSettingsDraft, [def.key]: raw };
                this._renderAdvancedSettings(document.getElementById('settingsContent'));
                document.getElementById(def.inputId)?.reportValidity();
                return;
            }
        }
        try {
            this._advancedSettingDefinitions().forEach(def => {
                const value = this._advancedSettingValueFromInput(def, currentValues);
                localStorage.setItem(def.storageKey, String(value));
            });
        } catch (e) {
            const msg = document.getElementById('settAdvancedMsg');
            if (msg) {
                this.setMsgTone(msg, 'error');
                msg.textContent = this.t('settings_sources_save_failed', { message: e.message });
                msg.style.display = 'block';
            }
            return;
        }
        this._advancedSettingsDraft = {};
        this._renderAdvancedSettings(document.getElementById('settingsContent'));
        const msg = document.getElementById('settAdvancedMsg');
        if (msg) {
            this.setMsgTone(msg, 'ok');
            msg.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(this.tHtml('settings_advanced_saved'));
            msg.style.display = 'block';
        }
    }

    _advancedSettingsReset() {
        try {
            localStorage.removeItem('omt_agent_order');
            localStorage.removeItem('omt_developer_mode');
            this._advancedSettingDefinitions().forEach(def => localStorage.removeItem(def.storageKey));
        } catch (e) {}
        this._advancedSettingsDraft = {};
        this._renderAdvancedSettings(document.getElementById('settingsContent'));
        const msg = document.getElementById('settAdvancedMsg');
        if (msg) { msg.textContent = this.t('settings_defaults_restored'); msg.style.display = 'block'; }
    }

    _renderLanguageSettings(el) {
        const nav = typeof navigator !== 'undefined' ? navigator : null;
        const fallback = ((nav && nav.language) || '').toLowerCase().startsWith('zh') ? 'zh' : 'en';
        const cur = this._i18n ? this._i18n.getLanguage() : fallback;
        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <h3 class="settings-section-title">${this.tHtml('language')}</h3>
            <div style="font-size:12px;color:var(--omt-muted);margin-bottom:16px;line-height:1.5">${this.tHtml('settings_language_desc')}</div>
            <div class="settings-choice-list">
                <label class="settings-choice">
                    <input type="radio" name="omtLanguage" value="en" ${cur === 'en' ? 'checked' : ''}> ${this.tHtml('english')}
                </label>
                <label class="settings-choice">
                    <input type="radio" name="omtLanguage" value="zh" ${cur === 'zh' ? 'checked' : ''}> ${this.tHtml('chinese')}
                </label>
            </div>
        `);
        el.querySelectorAll('input[name="omtLanguage"]').forEach(r => {
            r.addEventListener('change', () => {
                if (this._i18n) this._i18n.setLanguage(r.value);
                else localStorage.setItem('omt_lang', r.value);
                this._applyI18n?.(document);
                // 搜索索引钉的是当前语言的文案——切换即失效重建
                // （feelime 的坑：懒构建后不失效，新语言的词搜不到）。
                this._settingsSearchIndex = null;
                // The inputbox placeholder is composed dynamically (it embeds
                // the current shortcut), so it needs an explicit re-render.
                this._refreshInputboxPlaceholder?.();
                this.settingsTab('language');
            });
        });
    }

    // data-act handlers for settings.js-rendered panels. Registered from
    // app.js _dataActTables(). Clipboard buttons keep the transient
    // copied→copy label flip the inline handlers implemented with `this`.
    _dataActSettings() {
        const copyFlip = (text, el) => navigator.clipboard.writeText(text)
            .then(() => { el.textContent = this.t('copied'); })
            .then(() => { setTimeout(() => { el.textContent = this.t('copy'); }, 1500); });
        return {
            click: {
                'mirror-apply': (el) => this._applyDefaultMirror(this._selectedMirrorId() || this._readDefaultMirrorId(), el),
                'mirror-add': (el) => this._addCustomMirror(el),
                'mirror-remove': (el) => this._removeCustomMirror(el.getAttribute('data-arg-id'), el),
                'reconfigure-connection': (el) => this._reconfigureConnection(el),
                'omta-update-check': (el) => this._checkOmtaUpdate(el),
                'omtn-update-check': (el) => this._checkOmtnUpdate(el),
                'proxy-save': (el) => this._saveProxyConfig(el),
                'proxy-check': (el) => this._checkProxyStatus(el),
                'plan-buy-yearly': (el) => this._planPurchase('yearly', el),
                'plan-buy-lifetime': (el) => this._planPurchase('lifetime', el),
                'plan-restore': (el) => this._planRestore(el),
                'plan-clear-billing': () => this._planClearBillingCache(),
                'plan-manage-sub': () => this._planManageSubscriptions(),
                'plan-redeem': () => this._planRedeemCode(),
                'reload-app-page': (el) => this._reloadAppPage(el),
                'profile-save': (el) => this.saveProfile(el),
                'password-change': (el) => this.changePassword(el),
                'logout-all': (el) => this.logoutAllDevices(el),
                'delete-account': (el) => this.revealDeleteArea(el),
                'delete-account-reauth': () => {},
                'delete-account-submit': (el) => this.submitDeleteAccount(el),
                'oauth-set-password': (el) => this.setOauthPassword(el),
                'totp-disable': (el) => this.disableTotp(el),
                'totp-setup': (el) => this.setupTotp(el),
                'totp-copy-secret': (el) => copyFlip(el.getAttribute('data-secret'), el),
                'totp-enable': (el) => this.enableTotp(el),
                'oauth-unlink': (el) => this.unlinkOAuth(el.getAttribute('data-arg-id'), el),
                'trusted-rename': (el) => this.renameTrustedDevice(el.getAttribute('data-arg-id'), el.getAttribute('data-arg-name'), el),
                'trusted-revoke': (el) => this.revokeTrustedDevice(el.getAttribute('data-arg-id'), el),
                'pw-visibility': (el) => this._togglePwVis(el.getAttribute('data-arg-input'), el),
                'identity-native-reset': (el) => this._identityResetNative(el),
                'identity-native-export': (el) => this._identityExportNative(el),
                'identity-native-import': () => {
                    const input = document.getElementById('nativeIdentityImportFile');
                    if (input) input.click();
                },
                'identity-native-comment-save': () => this._saveNativeIdentityComment(),
                'identity-copy-pubkey': (el) => copyFlip(document.getElementById('identityPubkey').textContent, el),
                'identity-rename': (el) => this._identityRename(el),
                'identity-delete': () => this._identityDelete(),
                'identity-unlock': (el) => this._identityUnlock(el),
                'identity-create': (el) => this._identityCreate(el),
                'identity-toggle-algorithm': (el) => el.setAttribute('aria-pressed', String(el.getAttribute('aria-pressed') !== 'true')),
                'identity-keyfile-pick': (el) => this._identityKeyfilePick(el),
                'identity-keyfile-clear': (el) => this._identityKeyfileClear(el),
                'identity-export': (el) => this._identityExport(el),
                'identity-import': () => this._identityImportPick(),
                'terminal-settings-save': () => this._terminalSettingsSave(),
                'terminal-settings-reset': () => this._terminalSettingsReset(),
                'session-defaults-save': () => this._sessionSettingsSave(),
                'set-soft-kb-auto': (el) => this._setSoftKbAuto(el.checked),
                'set-ime-pan-lift': (el) => this._setImePanLift(el.checked),
                'advanced-settings-save': () => this._advancedSettingsSave(),
                'advanced-settings-reset': () => this._advancedSettingsReset(),
                'advanced-setting-expand': (el) => this._toggleAdvancedSettingExpanded(el.getAttribute('data-arg-key')),
                'config-backup-export': (el) => this._configBackupExport(el),
                'config-backup-import': () => this._configBackupPick(),
                'config-backup-apply': (el) => this._configBackupApply(el),
                'config-backup-cancel': () => this._configBackupCancelImport(),
                'config-backup-reload': () => {
                    window.__omtReloadDiag?.navIntent('config-backup-restore', 'reload');
                    window.location.reload();
                },
            },
            change: {
                'identity-toggle-protect': () => this._identityToggleProtect(),
            },
        };
    }
