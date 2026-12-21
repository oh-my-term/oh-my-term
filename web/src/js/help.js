    openHelp() {
        // Help must open from BOTH the signed-out login view and the signed-in
        // gear menu. Record which view to restore on close instead of assuming
        // mainArea was visible.
        const mainArea = document.getElementById('mainArea');
        const settingsView = document.getElementById('settingsView');
        const loginView = document.getElementById('loginView');
        const helpView = this._ensureHelpView();
        this._helpReturnView = !loginView || loginView.style.display === 'none'
            ? 'main' : 'login';
        if (this._helpReturnView === 'main') {
            this._agentSettingsCancelProbe?.();
            if (mainArea) mainArea.style.display = 'none';
            if (settingsView) settingsView.style.display = 'none';
        }
        if (helpView) helpView.style.display = 'flex';
        this._settingsActive = false;
        this._helpActive = true;
        this._helpActiveTab = 'guide';
        this._helpErrorQuery = '';
        this._helpErrorCat = 'all';
        this._helpConceptsOpen = false;
        this._renderHelp();
        this._emitCdpEvent?.('navigation', { view: 'help' });
        this._updateSoftKeyboardVisibility?.();
    }

    closeHelp() {
        const mainArea = document.getElementById('mainArea');
        const helpView = document.getElementById('helpView');
        if (helpView) helpView.style.display = 'none';
        if (this._helpReturnView !== 'login' && mainArea && mainArea.style.display === 'none') {
            mainArea.style.display = 'flex';
        }
        this._helpReturnView = null;
        this._helpActive = false;
        this._emitCdpEvent?.('navigation', { view: 'terminal' });
        this._updateSoftKeyboardVisibility?.();
    }

    _helpLanguage() {
        if (this._i18n) return this._i18n.getLanguage();
        const nav = typeof navigator !== 'undefined' ? navigator : null;
        return ((nav && nav.language) || '').toLowerCase().startsWith('zh') ? 'zh' : 'en';
    }

    _helpToggleLanguage() {
        const next = this._helpLanguage() === 'zh' ? 'en' : 'zh';
        if (this._i18n && typeof this._i18n.setLanguage === 'function') {
            this._i18n.setLanguage(next);
        } else {
            try { localStorage.setItem('omt_lang', next); } catch (_) { /* ignore */ }
        }
        this._applyI18n?.(document);
        this._settingsSearchIndex = null;
        this._refreshInputboxPlaceholder?.();
        this._renderHelp();
    }

    _helpToggleTheme() {
        const isLight = document.body && document.body.classList.contains('theme-light');
        const next = isLight ? 'dark' : 'light';
        if (typeof this._setThemePref === 'function' && typeof this.applyTheme === 'function') {
            this._setThemePref(next);
            this.applyTheme();
        } else if (document.body) {
            document.body.classList.toggle('theme-light', next === 'light');
        }
        this._updateHelpTopbarControls();
    }

    _openHelpExternalUrl(url) {
        if (!url) return false;
        const sb = window.__omtShellBridge;
        if (sb && typeof sb.openExternalUrl === 'function') {
            sb.openExternalUrl(window, this._shellInfo, { url });
            return true;
        }
        return false;
    }

    _ensureHelpView() {
        let helpView = document.getElementById('helpView');
        if (!helpView) {
            helpView = document.createElement('div');
            helpView.id = 'helpView';
            helpView.style.display = 'none';
        }
        // Standalone full-viewport overlay on BODY so Help works signed-out
        // (when terminalView is hidden) while staying under agentView's z-index.
        helpView.style.position = 'fixed';
        helpView.style.inset = '0';
        helpView.style.zIndex = '90';
        helpView.style.overflow = 'hidden';
        helpView.style.flexDirection = 'column';
        helpView.style.background = 'var(--omt-bg)';
        if (helpView.parentElement !== document.body) {
            document.body.appendChild(helpView);
        }
        if (!document.getElementById('helpLangToggle') || !document.getElementById('helpContent')) {
            helpView.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
                <div class="help-topbar">
                    <button type="button" class="help-back" data-act="close-help" data-i18n-aria-label="back">
                        <span class="help-back-arrow" aria-hidden="true">←</span>
                        <span data-i18n="back">Back</span>
                    </button>
                    <h2 class="help-topbar-title" data-i18n="help">Help</h2>
                    <div class="help-topbar-actions">
                        <a class="help-ext-pill" href="https://ohmyterm.com/docs.html" target="_blank" rel="noopener noreferrer" data-help-ext>
                            <span data-i18n="help_official_docs">Full docs</span>
                            <span aria-hidden="true">↗</span>
                        </a>
                        <button type="button" class="help-util-btn" id="helpLangToggle" data-act="help-toggle-lang">EN</button>
                        <button type="button" class="help-util-btn" id="helpThemeToggle" data-act="help-toggle-theme"></button>
                    </div>
                </div>
                <div class="help-tabs" role="tablist" data-i18n-aria-label="help">
                    <button type="button" class="help-tab active" role="tab" aria-selected="true" data-help-tab="guide" data-i18n="help_tab_guide">Guide</button>
                    <button type="button" class="help-tab" role="tab" aria-selected="false" data-help-tab="errors"><span data-i18n="help_tab_errors">Error codes</span><span class="help-tab-badge" id="helpErrCountBadge"></span></button>
                </div>
                <div id="helpContent"></div>
            `);
        }
        if (!helpView._omtHelpExtBound) {
            helpView.addEventListener('click', (event) => {
                const link = event.target.closest('a[data-help-ext]');
                if (!link || !link.href) return;
                if (this._openHelpExternalUrl(link.href)) {
                    event.preventDefault();
                }
            });
            helpView._omtHelpExtBound = true;
        }
        return helpView;
    }

    _helpErrorEntries(query, cat = 'all') {
        const lang = this._helpLanguage();
        const resolve = window.__omtErrorLookup && window.__omtErrorLookup.resolveError;
        const q = String(query || '').trim().toLowerCase();
        const rawCodes = window.__omtErrorCodes || [];
        const entries = rawCodes
            .map((entry) => {
                if (typeof resolve !== 'function') return null;
                const resolved = resolve(entry.code, lang);
                if (!resolved) return null;
                return { ...resolved, category: entry.category || entry.code.slice(4, 5) };
            })
            .filter(Boolean)
            .filter((r) => cat === 'all' || String(cat).includes(r.category))
            .filter((r) => !q
                || r.code.toLowerCase().includes(q)
                || r.summary.toLowerCase().includes(q)
                || r.advice.toLowerCase().includes(q));
        // Well-formed unknown code (e.g. from a newer omts) still resolves
        // generically so the update advice stays reachable from Help.
        if (q && !entries.length && typeof resolve === 'function'
            && /^OMT-[A-Z][0-9]{3}$/.test(q.toUpperCase())) {
            const generic = resolve(q.toUpperCase(), lang);
            if (generic && !generic.known) {
                entries.push({ ...generic, category: 'U' });
            }
        }
        return entries;
    }

    _helpT(key, vars = {}) {
        const mod = globalThis.__omtI18n;
        return mod ? mod.omtModuleT(this, key, vars) : key;
    }

    _helpTHtml(key, vars = {}) {
        const mod = globalThis.__omtI18n;
        return mod ? mod.omtModuleTHtml(this, key, vars) : key;
    }

    _helpCopy(lang) {
        if (lang === 'zh') {
            return {
                heroTitle: 'Oh My Term 使用说明',
                heroDesc: '把 Codex、Claude Code、Antigravity 等命令行任务跑在自己的机器上。关掉客户端或设备断网都不会打断任务，换台手机或电脑打开即可接着看同一个会话。',
                heroDocsBtn: '打开官网完整文档 ↗',
                heroStartBtn: '查看快速上手指南 ↗',
                archClientK: '客户端 (omtn / omta)',
                archClientV: '你手上的桌面端、手机 App 或浏览器界面',
                archServerK: '服务端 (omts)',
                archServerV: '负责账号登录、设备发现与加密中继（不读明文）',
                archDeviceK: '目标机器 (omtc)',
                archDeviceV: '运行在你的电脑/服务器上，承载真实终端和文件',
                secStart: '三步快速上手',
                secStartMore: '完整上手与下载 ↗',
                steps: [
                    {
                        n: '1',
                        title: '选择连接方式',
                        bodyHtml: '<strong>无账号直连</strong>：无需部署服务端，在客户端选择「添加直连设备」即可通过局域网/VPN 或 P2P 直连目标机器。<div class="help-step-note">默认公共打洞节点通过 <code>txt://stun.ohmyterm.com</code> 自动发现，仅提供 STUN 与 P2P 打洞信令，<strong>不提供账号登录，也不中转终端流量</strong>。如需账号同步、第三方登录或加密中继，请自建 <code>omts</code> 服务端。</div>',
                        link: '查看自建部署说明 ↗',
                        href: 'https://ohmyterm.com/docs/omts.html#deploy',
                    },
                    {
                        n: '2',
                        title: '添加你的机器',
                        bodyHtml: '在「设备 → 添加设备」中，桌面端可直接通过 SSH 自动安装并注册 <code>omtc</code>；也可复制一行安装命令，粘贴到目标机器的终端里执行。',
                        link: '接入机器详细步骤 ↗',
                        href: 'https://ohmyterm.com/getting-started.html#pair',
                    },
                    {
                        n: '3',
                        title: '开终端与首次核验',
                        bodyHtml: '新建会话连接设备即可使用。首次连接某台机器时会要求核对一次 16 位设备指纹（TOFU），确认后自动记住，后续自动双向验证。',
                        link: '了解连接与信任机制 ↗',
                        href: 'https://ohmyterm.com/docs/omtn.html#omtn-trust',
                    },
                ],
                secFeat: '常用功能速览',
                secFeatMore: '客户端完整手册 ↗',
                features: [
                    {
                        icon: 'grid',
                        title: '分屏与广播（Split View）',
                        body: '把不同机器的会话排进同一张网格，支持拖动改布局、单格放大、保存命名分屏，以及勾选多个窗格同时广播同一条指令。',
                        link: '分屏使用指南 ↗',
                        href: 'https://ohmyterm.com/docs/omtn.html#omtn-split',
                    },
                    {
                        icon: 'folder',
                        title: '远端文件管理',
                        body: '在会话侧边直接打开文件面板，浏览、预览、编辑或上传下载文件，不用另开 scp；终端输出里的文件路径也可直接定位。',
                        link: '文件管理说明 ↗',
                        href: 'https://ohmyterm.com/docs/omtn.html#omtn-files',
                    },
                    {
                        icon: 'send',
                        title: '设备间直传（Peers）',
                        body: '在「直传」面板里把文字或文件直接发给同一账号下可达的另一台设备，全程端到端加密。',
                        link: '设备直传说明 ↗',
                        href: 'https://ohmyterm.com/docs/omtn.html#omtn-peers',
                    },
                    {
                        icon: 'kb',
                        title: '移动端终端软键盘',
                        body: '集成 Ctrl、Esc、方向键、常用片段与剪贴板历史，支持滑动微调光标，并内置离线全拼和双拼输入。',
                        link: '软键盘手势与设置 ↗',
                        href: 'https://ohmyterm.com/docs/omtn.html#omtn-kb',
                    },
                    {
                        icon: 'shield',
                        title: '端到端加密与 P2P 直连',
                        body: '终端与文件载荷全程 AES-256-GCM 加密，中继服务器读不到明文；网络允许时自动走 P2P 直连，不通时无缝回落到加密中继。',
                        link: '安全与架构说明 ↗',
                        href: 'https://ohmyterm.com/docs/overview.html#security',
                    },
                    {
                        icon: 'refresh',
                        title: '签名更新',
                        body: '界面（omta）与设备端（omtc）均内置发布公钥，升级前先验签并校验哈希；在「设置 → 更新」可随时手动检查。',
                        link: '更新与源设置 ↗',
                        href: 'https://ohmyterm.com/docs/omtn.html#omtn-update',
                    },
                ],
                conceptsTitle: '核心概念速查（omtn / omta / omts / omtc / TOFU）',
                concepts: [
                    { k: 'omtn / omta', v: 'omtn 是原生客户端外壳（桌面与手机 App），负责网络与原生能力；omta 是跑在里面的版本化产品界面，支持应用内验签热更新。' },
                    { k: 'omtc', v: '装在你自己电脑或服务器上的设备端代理，负责启动持久终端（PTY）、管理文件并与客户端建立加密连接。' },
                    { k: 'omts', v: '服务端与中继程序，负责账号登录、设备在线状态及加密中继转发，不持有你的端到端会话密钥。' },
                    { k: 'TOFU / 设备指纹', v: '首次连接新机器时核对一次 16 位设备指纹（类似 SSH 首次连主机确认），确认后保存在本地；若指纹变动会自动报警。' },
                ],
                secDocs: '更多进阶文档（官网）',
                secDocsMore: '全部文档索引 ↗',
                docs: [
                    { title: '客户端完整手册（omtn）', desc: '分屏、快捷键、会话管理、软键盘、桌面壳与移动端细节。', href: 'https://ohmyterm.com/docs/omtn.html' },
                    { title: '设备端 omtc 参考', desc: '安装注册、常用 CLI 命令、本地 attach 快捷键、配置文件与常见问题。', href: 'https://ohmyterm.com/docs/omtc.html' },
                    { title: '自建服务端（omts）', desc: 'Docker Compose 单机/集群部署、nginx 配置、P2P 网络与滚动升级。', href: 'https://ohmyterm.com/docs/omts.html' },
                    { title: '管理员手册', desc: '用户管理、OAuth 登录接入、系统设置、审计日志与集群诊断。', href: 'https://ohmyterm.com/docs/admin.html' },
                ],
                errCtaHtml: '<strong>遇到形如 <code>OMT-A101</code> / <code>OMT-C101</code> 的报错码？</strong> 可直接在「错误码排查」中离线查询原因与处理建议。',
                errCtaBtn: '查询错误码 →',
                searchPlaceholder: '搜索错误码或关键词（如 OMT-A101、登录、设备、超时）',
                cats: [
                    { id: 'all', label: '全部' },
                    { id: 'A', label: '登录与账号 (A)' },
                    { id: 'CD', label: '连接与设备 (C/D)' },
                    { id: 'FUS', label: '文件/存储/更新 (F/S/U)' },
                    { id: 'X', label: '服务端 (X)' },
                ],
                advicePrefix: '建议处理：',
                errFooterHtml: '仍未解决？前往官网查看 <a class="help-card-link help-inline-link" href="https://ohmyterm.com/docs/omtc.html#omtc-faq" target="_blank" rel="noopener noreferrer" data-help-ext>omtc 常见问题 ↗</a> 或 <a class="help-card-link help-inline-link" href="https://ohmyterm.com/docs/admin.html#admin-diag" target="_blank" rel="noopener noreferrer" data-help-ext>诊断指南 ↗</a>。',
            };
        }
        return {
            heroTitle: 'Using Oh My Term',
            heroDesc: 'Run CLI agents (Codex, Claude Code, Antigravity, and more) on your own machines. Closing the app or losing network never stops host tasks — open another device anytime to pick up the same session.',
            heroDocsBtn: 'Open full documentation ↗',
            heroStartBtn: 'Quick start guide ↗',
            archClientK: 'Client (omtn / omta)',
            archClientV: 'Your desktop app, mobile app, or web interface',
            archServerK: 'Server (omts)',
            archServerV: 'Sign-in, device registry, and encrypted relay (no plaintext)',
            archDeviceK: 'Host agent (omtc)',
            archDeviceV: 'Runs on your machine, owns persistent PTYs and files',
            secStart: 'Get started in 3 steps',
            secStartMore: 'Full setup & downloads ↗',
            steps: [
                {
                    n: '1',
                    title: 'Choose how to connect',
                    bodyHtml: '<strong>Direct mode (no account)</strong>: choose “Add direct device” in the client to reach your machine over LAN/VPN or P2P without hosting a server.<div class="help-step-note">Default public hole-punching nodes are discovered automatically via <code>txt://stun.ohmyterm.com</code>. They provide STUN and punch-only signaling with <strong>no account sign-in and no traffic relay</strong>. Self-host <code>omts</code> for account sync, OAuth sign-in, and encrypted relay.</div>',
                    link: 'Self-host deployment guide ↗',
                    href: 'https://ohmyterm.com/docs/omts.html#deploy',
                },
                {
                    n: '2',
                    title: 'Add a machine',
                    bodyHtml: 'Open Devices → Add device. On desktop, install and register <code>omtc</code> directly over SSH, or paste the one-line registration command on the target machine.',
                    link: 'Machine onboarding guide ↗',
                    href: 'https://ohmyterm.com/getting-started.html#pair',
                },
                {
                    n: '3',
                    title: 'Open a session & verify once',
                    bodyHtml: 'Create a session on the device. On first connect, confirm its 16-hex device fingerprint (TOFU) once; subsequent connections authenticate automatically.',
                    link: 'Connection & trust details ↗',
                    href: 'https://ohmyterm.com/docs/omtn.html#omtn-trust',
                },
            ],
            secFeat: 'Core features',
            secFeatMore: 'Client manual ↗',
            features: [
                {
                    icon: 'grid',
                    title: 'Split View & Broadcast',
                    body: 'Arrange sessions from multiple machines in one grid, drag to resize, zoom a single pane, save named layouts, and broadcast one prompt to selected panes.',
                    link: 'Split View guide ↗',
                    href: 'https://ohmyterm.com/docs/omtn.html#omtn-split',
                },
                {
                    icon: 'folder',
                    title: 'Remote Files',
                    body: 'Browse, preview, edit, upload, and download files directly beside your session without opening scp. Jump straight from paths in terminal output.',
                    link: 'Files manual ↗',
                    href: 'https://ohmyterm.com/docs/omtn.html#omtn-files',
                },
                {
                    icon: 'send',
                    title: 'Peer Transfer',
                    body: 'Send end-to-end encrypted text and files directly to another reachable device signed into the same account.',
                    link: 'Peer transfer guide ↗',
                    href: 'https://ohmyterm.com/docs/omtn.html#omtn-peers',
                },
                {
                    icon: 'kb',
                    title: 'Terminal Soft Keyboard',
                    body: 'Ctrl, Esc, arrows, snippets, clipboard history, cursor scrubbing, plus offline Pinyin and Shuangpin on phones and tablets.',
                    link: 'Soft keyboard guide ↗',
                    href: 'https://ohmyterm.com/docs/omtn.html#omtn-kb',
                },
                {
                    icon: 'shield',
                    title: 'E2E Encryption & P2P',
                    body: 'Terminal and file traffic are AES-256-GCM encrypted end to end. Connections prefer P2P direct paths and fall back seamlessly to encrypted relay.',
                    link: 'Security model ↗',
                    href: 'https://ohmyterm.com/docs/overview.html#security',
                },
                {
                    icon: 'refresh',
                    title: 'Signed Updates',
                    body: 'Both omta and omtc verify Ed25519 signatures and file hashes before updating. Trigger checks anytime under Settings → Updates.',
                    link: 'Updates & sources ↗',
                    href: 'https://ohmyterm.com/docs/omtn.html#omtn-update',
                },
            ],
            conceptsTitle: 'Key concepts (omtn / omta / omts / omtc / TOFU)',
            concepts: [
                { k: 'omtn / omta', v: 'omtn is the native shell (desktop/mobile app); omta is the versioned product UI running inside it with signed in-app updates.' },
                { k: 'omtc', v: 'The device agent installed on your machine. It hosts persistent PTY sessions, handles file operations, and terminates E2E encryption.' },
                { k: 'omts', v: 'The server and relay service handling sign-in, device registry, and encrypted relay forwarding without access to session keys.' },
                { k: 'TOFU / Fingerprint', v: 'Trust on first use: verify a machine’s 16-hex fingerprint once on first connect (like SSH). You are warned if it ever changes.' },
            ],
            secDocs: 'Advanced documentation (ohmyterm.com)',
            secDocsMore: 'All docs ↗',
            docs: [
                { title: 'Client manual (omtn)', desc: 'Split View, shortcuts, sessions, soft keyboard, desktop shell, and mobile details.', href: 'https://ohmyterm.com/docs/omtn.html' },
                { title: 'Device agent (omtc)', desc: 'Install & registration, CLI commands, local attach shortcuts, client.conf, and FAQ.', href: 'https://ohmyterm.com/docs/omtc.html' },
                { title: 'Self-host server (omts)', desc: 'Docker Compose deployment, nginx reverse proxy, P2P/STUN networking, and rolling upgrades.', href: 'https://ohmyterm.com/docs/omts.html' },
                { title: 'Admin manual', desc: 'User management, OAuth sign-in providers, system settings, audit logs, and diagnostics.', href: 'https://ohmyterm.com/docs/admin.html' },
            ],
            errCtaHtml: '<strong>Seeing an error like <code>OMT-A101</code> or <code>OMT-C101</code>?</strong> Look up its meaning and next steps offline in the Error codes tab.',
            errCtaBtn: 'Look up error codes →',
            searchPlaceholder: 'Search error code or keyword (e.g. OMT-A101, sign-in, device)',
            cats: [
                { id: 'all', label: 'All' },
                { id: 'A', label: 'Auth (A)' },
                { id: 'CD', label: 'Connect & Device (C/D)' },
                { id: 'FUS', label: 'Files / Storage / Update' },
                { id: 'X', label: 'Server (X)' },
            ],
            advicePrefix: 'Next step: ',
            errFooterHtml: 'Still stuck? Check the <a class="help-card-link help-inline-link" href="https://ohmyterm.com/docs/omtc.html#omtc-faq" target="_blank" rel="noopener noreferrer" data-help-ext>omtc FAQ ↗</a> or <a class="help-card-link help-inline-link" href="https://ohmyterm.com/docs/admin.html#admin-diag" target="_blank" rel="noopener noreferrer" data-help-ext>Diagnostics guide ↗</a> on ohmyterm.com.',
        };
    }

    _helpIcon(name) {
        const icons = {
            grid: '<svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.8"><rect x="3" y="3" width="7" height="7" rx="1.5"/><rect x="14" y="3" width="7" height="7" rx="1.5"/><rect x="3" y="14" width="7" height="7" rx="1.5"/><rect x="14" y="14" width="7" height="7" rx="1.5"/></svg>',
            folder: '<svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z"/></svg>',
            send: '<svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M22 2 11 13"/><path d="M22 2 15 22l-4-9-9-4 20-7Z"/></svg>',
            kb: '<svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.8"><rect x="2" y="5" width="20" height="14" rx="2"/><path d="M6 9h.01M10 9h.01M14 9h.01M18 9h.01M6 13h.01M18 13h.01M9 13h6"/></svg>',
            shield: '<svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10Z"/></svg>',
            refresh: '<svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M21 12a9 9 0 1 1-2.64-6.36"/><path d="M21 3v6h-6"/></svg>',
        };
        return icons[name] || '';
    }

    _updateHelpTopbarControls() {
        const lang = this._helpLanguage();
        const langBtn = document.getElementById('helpLangToggle');
        if (langBtn) {
            langBtn.textContent = lang === 'zh' ? 'EN' : '中文';
            langBtn.setAttribute('aria-label', lang === 'zh' ? '切换到英文' : 'Switch to Chinese');
        }
        const themeBtn = document.getElementById('helpThemeToggle');
        if (themeBtn) {
            const isLight = Boolean(document.body && document.body.classList.contains('theme-light'));
            const sunSvg = '<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M4.93 19.07l1.41-1.41M17.66 6.34l1.41-1.41"/></svg>';
            const moonSvg = '<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79Z"/></svg>';
            const label = lang === 'zh'
                ? (isLight ? '深色' : '浅色')
                : (isLight ? 'Dark' : 'Light');
            themeBtn.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(
                (isLight ? moonSvg : sunSvg) + '<span>' + this.escHtml(label) + '</span>'
            );
            themeBtn.setAttribute('aria-label', lang === 'zh'
                ? (isLight ? '切换到深色模式' : '切换到浅色模式')
                : (isLight ? 'Switch to dark theme' : 'Switch to light theme'));
        }
        const badge = document.getElementById('helpErrCountBadge');
        if (badge) {
            const count = (window.__omtErrorCodes || []).length;
            badge.textContent = count ? String(count) : '';
            badge.hidden = !count;
        }
    }

    _renderHelp() {
        this._ensureHelpView();
        const tabs = document.querySelector('#helpView .help-tabs');
        if (tabs && !tabs._omtHelpBound) {
            tabs.addEventListener('click', (event) => {
                const tab = event.target.closest('[data-help-tab]');
                if (!tab) return;
                this._helpActiveTab = tab.dataset.helpTab;
                this._syncHelpTabs();
                this._renderHelpList();
                const content = document.getElementById('helpContent');
                if (content) content.scrollTop = 0;
            });
            tabs._omtHelpBound = true;
        }
        this._syncHelpTabs();
        this._applyI18n?.(document.getElementById('helpView'));
        this._updateHelpTopbarControls();
        this._renderHelpList();
    }

    _syncHelpTabs() {
        const tabs = document.querySelector('#helpView .help-tabs');
        if (!tabs) return;
        const active = this._helpActiveTab || 'guide';
        tabs.querySelectorAll('.help-tab').forEach((el) => {
            const isActive = el.dataset.helpTab === active;
            el.classList.toggle('active', isActive);
            el.setAttribute('aria-selected', isActive ? 'true' : 'false');
        });
    }

    _renderHelpErrorRows() {
        const listEl = document.getElementById('helpErrList');
        if (!listEl) return;
        const lang = this._helpLanguage();
        const copy = this._helpCopy(lang);
        const entries = this._helpErrorEntries(this._helpErrorQuery, this._helpErrorCat);
        const html = entries.length
            ? entries.map((r) => `
                <article class="help-err-card" data-error-code="${this.escAttr(r.code)}" data-cat="${this.escAttr(r.category || '')}" data-known="${r.known ? 'true' : 'false'}">
                    <div class="help-err-head">
                        <span class="help-err-code">${this.escHtml(r.code)}</span>
                        <p class="help-err-summary">${this.escHtml(r.summary)}</p>
                    </div>
                    ${r.advice ? `<p class="help-err-advice"><strong>${this.escHtml(copy.advicePrefix)}</strong>${this.escHtml(r.advice)}</p>` : ''}
                </article>
            `).join('')
            : `<div class="help-empty">${this._helpTHtml('help_no_matches')}</div>`;
        listEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
    }

    _renderHelpList() {
        const content = document.getElementById('helpContent');
        if (!content) return;
        const lang = this._helpLanguage();
        const copy = this._helpCopy(lang);
        const activeTab = this._helpActiveTab || 'guide';

        if (activeTab === 'errors') {
            const html = `
                <div class="help-wrap" data-help-section="error-codes">
                    <div class="help-err-toolbar">
                        <div class="help-search-wrap">
                            <span class="help-search-ico" aria-hidden="true">
                                <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2"><circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/></svg>
                            </span>
                            <input id="helpSearch" type="search" value="${this.escAttr(this._helpErrorQuery || '')}" placeholder="${this.escAttr(copy.searchPlaceholder)}" autocomplete="off">
                        </div>
                        <div class="help-filter-row" role="group">
                            ${copy.cats.map((c) => `
                                <button type="button" class="help-chip${(this._helpErrorCat || 'all') === c.id ? ' active' : ''}" data-help-cat="${this.escAttr(c.id)}">${this.escHtml(c.label)}</button>
                            `).join('')}
                        </div>
                    </div>
                    <div class="help-err-list" id="helpErrList"></div>
                    <div class="help-err-cta">
                        <div class="help-err-cta-text">${copy.errFooterHtml}</div>
                    </div>
                </div>
            `;
            content.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
            this._renderHelpErrorRows();
            const search = document.getElementById('helpSearch');
            if (search) {
                search.addEventListener('input', () => {
                    this._helpErrorQuery = search.value;
                    this._renderHelpErrorRows();
                });
            }
            content.querySelectorAll('[data-help-cat]').forEach((btn) => {
                btn.addEventListener('click', () => {
                    this._helpErrorCat = btn.dataset.helpCat || 'all';
                    content.querySelectorAll('[data-help-cat]').forEach((b) => {
                        b.classList.toggle('active', b === btn);
                    });
                    this._renderHelpErrorRows();
                });
            });
            return;
        }

        const guideHtml = `
            <div class="help-wrap">
                <section class="help-hero">
                    <div class="help-hero-head">
                        <div>
                            <h3>${this.escHtml(copy.heroTitle)}</h3>
                            <p>${this.escHtml(copy.heroDesc)}</p>
                        </div>
                        <div class="help-hero-actions">
                            <a class="help-btn help-btn-primary" href="https://ohmyterm.com/docs.html" target="_blank" rel="noopener noreferrer" data-help-ext>${this.escHtml(copy.heroDocsBtn)}</a>
                            <a class="help-btn" href="https://ohmyterm.com/getting-started.html" target="_blank" rel="noopener noreferrer" data-help-ext>${this.escHtml(copy.heroStartBtn)}</a>
                        </div>
                    </div>
                    <div class="help-arch-strip" aria-label="Architecture">
                        <div class="help-arch-node">
                            <code>${this.escHtml(copy.archClientK)}</code>
                            <span>${this.escHtml(copy.archClientV)}</span>
                        </div>
                        <div class="help-arch-arrow" aria-hidden="true">↔</div>
                        <div class="help-arch-node">
                            <code>${this.escHtml(copy.archServerK)}</code>
                            <span>${this.escHtml(copy.archServerV)}</span>
                        </div>
                        <div class="help-arch-arrow" aria-hidden="true">↔</div>
                        <div class="help-arch-node">
                            <code>${this.escHtml(copy.archDeviceK)}</code>
                            <span>${this.escHtml(copy.archDeviceV)}</span>
                        </div>
                    </div>
                </section>

                <section data-help-section="getting-started">
                    <div class="help-sec-head">
                        <h4>${this.escHtml(copy.secStart)}</h4>
                        <a class="help-sec-more" href="https://ohmyterm.com/getting-started.html" target="_blank" rel="noopener noreferrer" data-help-ext>${this.escHtml(copy.secStartMore)}</a>
                    </div>
                    <div class="help-steps">
                        ${copy.steps.map((s) => `
                            <article class="help-step-card">
                                <div class="help-step-top">
                                    <span class="help-step-num">${this.escHtml(s.n)}</span>
                                    <h5>${this.escHtml(s.title)}</h5>
                                </div>
                                <div class="help-step-body">${s.bodyHtml}</div>
                                <a class="help-card-link" href="${this.escAttr(s.href)}" target="_blank" rel="noopener noreferrer" data-help-ext>${this.escHtml(s.link)}</a>
                            </article>
                        `).join('')}
                    </div>
                </section>

                <section data-help-section="features">
                    <div class="help-sec-head">
                        <h4>${this.escHtml(copy.secFeat)}</h4>
                        <a class="help-sec-more" href="https://ohmyterm.com/docs/omtn.html" target="_blank" rel="noopener noreferrer" data-help-ext>${this.escHtml(copy.secFeatMore)}</a>
                    </div>
                    <div class="help-feat-grid">
                        ${copy.features.map((f) => `
                            <article class="help-feat-card">
                                <div class="help-feat-title">
                                    <h5><span class="help-feat-ico" aria-hidden="true">${this._helpIcon(f.icon)}</span>${this.escHtml(f.title)}</h5>
                                </div>
                                <p>${this.escHtml(f.body)}</p>
                                <a class="help-card-link" href="${this.escAttr(f.href)}" target="_blank" rel="noopener noreferrer" data-help-ext>${this.escHtml(f.link)}</a>
                            </article>
                        `).join('')}
                    </div>
                </section>

                <section data-help-section="concepts">
                    <details class="help-concepts" id="helpConceptsDetails"${this._helpConceptsOpen ? ' open' : ''}>
                        <summary>
                            <span>${this.escHtml(copy.conceptsTitle)}</span>
                            <span class="help-concepts-chev" aria-hidden="true">▸</span>
                        </summary>
                        <dl class="help-concepts-list">
                            ${copy.concepts.map((c) => `
                                <div class="help-concept-item">
                                    <dt>${this.escHtml(c.k)}</dt>
                                    <dd>${this.escHtml(c.v)}</dd>
                                </div>
                            `).join('')}
                        </dl>
                    </details>
                </section>

                <section data-help-section="docs">
                    <div class="help-sec-head">
                        <h4>${this.escHtml(copy.secDocs)}</h4>
                        <a class="help-sec-more" href="https://ohmyterm.com/docs.html" target="_blank" rel="noopener noreferrer" data-help-ext>${this.escHtml(copy.secDocsMore)}</a>
                    </div>
                    <div class="help-docs-grid">
                        ${copy.docs.map((doc) => `
                            <a class="help-doc-link" href="${this.escAttr(doc.href)}" target="_blank" rel="noopener noreferrer" data-help-ext>
                                <div>
                                    <h5>${this.escHtml(doc.title)}</h5>
                                    <p>${this.escHtml(doc.desc)}</p>
                                </div>
                                <span class="help-doc-arrow" aria-hidden="true">↗</span>
                            </a>
                        `).join('')}
                    </div>
                </section>

                <div class="help-err-cta">
                    <div class="help-err-cta-text">${copy.errCtaHtml}</div>
                    <button type="button" class="help-btn" id="helpJumpErrorsBtn">${this.escHtml(copy.errCtaBtn)}</button>
                </div>
            </div>
        `;
        content.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(guideHtml);
        const det = document.getElementById('helpConceptsDetails');
        if (det) {
            det.addEventListener('toggle', () => {
                this._helpConceptsOpen = det.open;
            });
        }
        const jumpBtn = document.getElementById('helpJumpErrorsBtn');
        if (jumpBtn) {
            jumpBtn.addEventListener('click', () => {
                this._helpActiveTab = 'errors';
                this._syncHelpTabs();
                this._renderHelpList();
                content.scrollTop = 0;
            });
        }
    }
