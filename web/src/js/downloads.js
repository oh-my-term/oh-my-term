    // Each component publishes its own signed catalog. The artifacts sit
    // in their own per-component repos (gitea#14 channel split). Mirror
    // list (2026-09-24): the DEFAULT mirror's per-component downloads table
    // drives the URL — an unset or unresolvable default falls back to the
    // GitHub channels below (canonical), whose prefix→repo table mirrors
    // omtn-installer's layout derivation; keep it in lockstep.
    _officialChannelBase(prefix) {
        if (prefix !== 'omtc' && prefix !== 'omtn' && prefix !== 'omts') return null;
        const mirror = (typeof this._resolveMirror === 'function')
            ? this._resolveMirror(this._readDefaultMirrorId()) : null;
        const base = mirror && mirror.downloads ? mirror.downloads[prefix] : '';
        if (base) return base;
        return 'https://github.com/oh-my-term/release-' + prefix + '/releases/latest/download';
    }

    _downloadCatalogUrl() {
        // Sources rewrite: the retired self-hosted /dist install source no
        // longer feeds the download modal — official component channels only.
        return this._officialChannelBase('omtc') + '/metainfo.json?nocache=' + Date.now();
    }

    // A client-only release may rebuild unpublished shell artifacts with
    // the same version. Never verify an app download against that catalog.
    _appDownloadCatalogUrl() {
        return this._officialChannelBase('omtn') + '/metainfo.json?nocache=' + Date.now();
    }

    _downloadBinaryUrl(binaryKey) {
        // Cache-bust with the (versioned) key so no intermediate cache —
        // browser, WebView, or proxy — can hand back an older artifact for a
        // URL the user has visited before.
        const cacheBust = '?v=' + encodeURIComponent(binaryKey);
        const key = String(binaryKey || '');
        const base = (key.startsWith('omtn-desktop-') || key.startsWith('omtn-android-') || key.startsWith('omtn-ios-'))
            ? this._officialChannelBase('omtn')
            : key.startsWith('omtc-') ? this._officialChannelBase('omtc')
            : null;
        // Unknown prefix: no URL, so _buildDownloadCards renders the
        // card unavailable — never guess a repo.
        return base ? base + '/' + encodeURIComponent(binaryKey) + cacheBust : '';
    }

    _downloadCardVersion(projectVersion, binaryKey) {
        const match = String(binaryKey || '').match(/-v(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)(?:\.zip|\.app\.tar\.gz|\.apk|\.ipa)$/);
        return match ? match[1] : String(projectVersion || '').trim();
    }

    _compareVersions(a, b) {
        const split = (value) => {
            const raw = String(value || '').trim().replace(/^v/, '');
            const dash = raw.indexOf('-');
            const coreStr = dash === -1 ? raw : raw.slice(0, dash);
            const preStr = dash === -1 ? '' : raw.slice(dash + 1);
            const core = coreStr.split('.').map((part) => parseInt(part, 10) || 0);
            const pre = preStr ? preStr.split('.') : [];
            return { core, pre };
        };
        const left = split(a);
        const right = split(b);
        for (let i = 0; i < Math.max(left.core.length, right.core.length); i++) {
            const diff = (left.core[i] || 0) - (right.core[i] || 0);
            if (diff) return diff;
        }
        if (left.pre.length === 0 && right.pre.length === 0) return 0;
        if (left.pre.length === 0) return 1;
        if (right.pre.length === 0) return -1;
        for (let i = 0; i < Math.max(left.pre.length, right.pre.length); i++) {
            const lp = left.pre[i];
            const rp = right.pre[i];
            if (lp === undefined) return -1;
            if (rp === undefined) return 1;
            const lNum = /^\d+$/.test(lp);
            const rNum = /^\d+$/.test(rp);
            if (lNum && rNum) {
                const diff = parseInt(lp, 10) - parseInt(rp, 10);
                if (diff) return diff;
            } else if (lNum !== rNum) {
                return lNum ? -1 : 1;
            } else if (lp !== rp) {
                return lp < rp ? -1 : 1;
            }
        }
        return 0;
    }

    // Platform key matching the download cards ('windows' | 'macos' | 'android'),
    // from what the shell reports about itself ('' outside omtn).
    _shellPlatform() {
        const platform = String((this._shellInfo && this._shellInfo.platform) || '').toLowerCase();
        return ['windows', 'macos', 'android'].includes(platform) ? platform : '';
    }

    // Default download platform: inside omtn the shell reports its OS directly;
    // in a plain browser fall back to the user agent, defaulting to Windows.
    // Returns null inside omtn on an OS the catalog has no artifact for
    // (linux, ios) — no UA guessing there, the popup must say "not available"
    // instead of offering a wrong-platform download.
    _detectDownloadPlatform() {
        const shellPlatform = this._shellPlatform();
        if (shellPlatform) return shellPlatform;
        if (this._shellInfo && this._shellInfo.platform) return null;
        const ua = String((window.navigator && window.navigator.userAgent) || '');
        if (/android/i.test(ua)) return 'android';
        if (/macintosh|mac os x/i.test(ua)) return 'macos';
        return 'windows';
    }

    _formatDownloadGeneratedAt(value) {
        if (!value) return '';
        const parsed = new Date(value);
        return Number.isNaN(parsed.getTime()) ? '' : parsed.toLocaleString();
    }

    _buildDownloadCards(metainfo) {
        const projectVersion = metainfo && typeof metainfo.project_version === 'string'
            ? metainfo.project_version.trim()
            : '';
        const metainfoGeneratedAt = metainfo && typeof metainfo.generated_at === 'string'
            ? metainfo.generated_at.trim()
            : '';
        const binaries = metainfo && metainfo.binaries && typeof metainfo.binaries === 'object'
            ? metainfo.binaries
            : {};
        const appBinaryKey = (...candidates) => candidates.find((key) => !!binaries[key]) || '';
        const mappings = [
            [
                'windows',
                'download_platform_windows',
                appBinaryKey(
                    'omtn-desktop-windows-amd64-v' + projectVersion + '.zip',
                    'omtn-desktop-windows-amd64.zip',
                ),
            ],
            [
                'macos',
                'download_platform_macos',
                appBinaryKey(
                    'omtn-desktop-macos-arm64-v' + projectVersion + '.app.tar.gz',
                    'omtn-desktop-macos-arm64.app.tar.gz',
                ),
            ],
            [
                'android',
                'download_platform_android',
                appBinaryKey('omtn-android-v' + projectVersion + '.apk'),
            ],
        ];
        return mappings.map(([platform, titleKey, binaryKey]) => {
            const binary = binaryKey ? binaries[binaryKey] || {} : {};
            const version = this._downloadCardVersion(projectVersion, binaryKey);
            const generatedAt = binary && typeof binary.generated_at === 'string' && binary.generated_at.trim()
                ? binary.generated_at.trim()
                : metainfoGeneratedAt;
            // An unknown artifact prefix has no repo mapping: no URL and the
            // card renders unavailable — never guess a download target.
            const url = this._downloadBinaryUrl(binaryKey);
            return {
                platform,
                titleKey,
                available: !!binaryKey && !!url,
                binaryKey,
                version,
                generatedAt,
                generatedAtLabel: this._formatDownloadGeneratedAt(generatedAt),
                url,
            };
        });
    }

    async _probeDownloadCards(cards) {
        // The probe is skipped entirely (sources rewrite): the only channel
        // left is the official one, whose per-component release assets are
        // cross-origin (302 to the CDN) and ship no CORS headers — a HEAD
        // would always reject and mark every card unavailable. Existence is
        // the release pipeline's verify job instead (latest/download and
        // metainfo.json publish in the same train).
        return cards;
    }

    // (_omtnUpdateState removed 2026-09-20: the update verdict now comes
    // from the shell's omtn_update_check_now result — one check, one
    // network path; the fetched-catalog path has no shell version to
    // compare against anyway.)

    async _fetchDownloadMetainfo() {
        const resp = await fetch(this._appDownloadCatalogUrl(), { cache: 'no-store' });
        if (!resp.ok) throw new Error('metainfo HTTP ' + resp.status);
        return resp.json();
    }

    async _fetchDownloadCards() {
        return this._probeDownloadCards(this._buildDownloadCards(await this._fetchDownloadMetainfo()));
    }

    // Downloads live INSIDE the version popup now (no separate modal): one
    // card for the CURRENT platform only — the deployment's omtd catalog,
    // filtered by the shell report (omtn) or the user agent (browser).
    // Inside a desktop shell with the update-check bridge the card is
    // rendered by the BRIDGE check instead (see _omtnBridgeCheck) — this
    // loader is the browser / bridge-less path.
    async _loadVersionDownloads(overlay) {
        const host = overlay.querySelector('[data-version-downloads]');
        if (!host) return;
        const platform = this._detectDownloadPlatform();
        if (!platform) {
            this._renderVersionDownloadsNote(overlay, this.tHtml('download_not_available'));
            return;
        }
        try {
            const cards = await this._fetchDownloadCards();
            const card = cards.find((entry) => entry.platform === platform);
            if (!card) {
                this._renderVersionDownloadsNote(overlay, this.tHtml('download_not_available'));
                return;
            }
            this._renderVersionDownloadCard(overlay, card, '');
        } catch (err) {
            this._renderVersionDownloadsNote(overlay, this.tHtml('download_load_failed', { message: err && err.message ? err.message : String(err) }));
        }
    }

    _hideVersionDownloads(overlay) {
        const host = overlay.querySelector('[data-version-downloads]');
        if (!host) return;
        host.hidden = true;
        host.textContent = '';
    }

    _renderVersionDownloadsNote(overlay, html) {
        const host = overlay.querySelector('[data-version-downloads]');
        if (!host) return;
        host.hidden = false;
        host.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="version-downloads-note">${html}</div>`);
    }

    // Shared card renderer for both data sources (the bridge check inside
    // a shell, the fetched catalog everywhere else). updateState is
    // 'update_available' | 'current' | 'older' | 'target' | '' — only the
    // bridge/target paths know the running shell's verdict, so the badge
    // appears there alone.
    _renderVersionDownloadCard(overlay, card, updateState) {
        const host = overlay.querySelector('[data-version-downloads]');
        if (!host) return;
        host.hidden = false;
        const url = card.available && window.__omtShellBridge?.validateExternalUrl?.(card.url);
        const generatedAtLabel = card.generatedAtLabel || this._formatDownloadGeneratedAt(card.generatedAt);
        const badgeMeta = updateState === 'update_available'
            ? { cls: 'available', key: 'download_update_available' }
            : updateState === 'current'
                ? { cls: 'current', key: 'download_up_to_date' }
                : updateState === 'older'
                    ? { cls: 'older', key: 'download_older_than_current' }
                    : updateState === 'target'
                        ? { cls: 'target', key: 'download_target_version' }
                        : null;
        const badge = badgeMeta
            ? `<span class="download-modal-badge ${badgeMeta.cls}">${this.tHtml(badgeMeta.key)}</span>`
            : '';
        host.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="version-downloads-title">${this.tHtml('version_downloads_title', { platform: this.tHtml(card.titleKey) })}</div>
            <section class="download-modal-card version-downloads-card${url ? '' : ' unavailable'}" data-download-card="${this.escAttr(card.platform)}">
                <div class="download-modal-card-title">${this.tHtml(card.titleKey)}</div>
                <div class="download-modal-meta">${card.binaryKey ? this.escHtml(card.binaryKey) : this.tHtml('download_not_available')}</div>
                ${card.version ? `<div class="download-modal-meta">${this.tHtml('download_version_label', { version: card.version })}${badge}</div>` : ''}
                ${generatedAtLabel ? `<div class="download-modal-meta">${this.tHtml('download_generated_at_label', { time: generatedAtLabel })}</div>` : ''}
                ${url
                    ? `<a class="modal-btn primary download-modal-link" data-download-link href="${this.escAttr(url)}"${this._shellMode ? '' : ' target="_blank" rel="noopener"'}>${this.tHtml('download_action')}</a>`
                    : `<button class="modal-btn download-modal-link" disabled>${this.tHtml('download_unavailable_action')}</button>`}
            </section>`);
        // Native pipeline contract: desktop omtn and feature-flagged
        // omtn-android download + verify + save natively; android without
        // the capability and older omtn builds hand off to the external
        // browser.
        if (!this._shellMode) return;
        const cardEl = host.querySelector('.version-downloads-card');
        const link = cardEl ? cardEl.querySelector('a.download-modal-link') : null;
        if (!cardEl || !link) return;
        link.addEventListener('click', (event) => {
            event.preventDefault();
            event.stopPropagation();
            // Android WebView can echo one tap as two click events on
            // anchors — swallow repeats so the same artifact is never
            // downloaded twice.
            if (link.dataset.omtDownloadTriggered === '1') return;
            link.dataset.omtDownloadTriggered = '1';
            setTimeout(() => { delete link.dataset.omtDownloadTriggered; }, 1200);
            if (this._shellDownloadCapable() && this._shellDownloadInvoke()) {
                this._downloadInstallerNatively(card, cardEl, link).catch(() => {});
                return;
            }
            // Read the bridge at click time: it can be (re)injected
            // after the popup rendered.
            const shellBridge = window.__omtShellBridge;
            if (shellBridge && typeof shellBridge.openExternalUrl === 'function') {
                shellBridge.openExternalUrl(window, this._shellInfo, { url });
            } else {
                // Neither the native pipeline nor the browser handoff
                // exists — a silent no-op here reads as a dead button.
                this.showToast(this.t('download_handoff_unavailable'));
            }
        });
    }

    // The native installer pipeline (omtn mechanism, omta policy): desktop
    // shells, plus omtn-android builds carrying the `apk-installer` feature
    // (our omtd channel — a future Google Play build ships without it and
    // keeps the browser handoff below; TODO(play-store): a store-listing
    // handoff replaces it once the Play release exists).
    _shellDownloadCapable() {
        if (!(this._shellMode && this._shellInfo)) return false;
        if (this._shellInfo.desktop_shell === true) return true;
        return this._shellInfo.mobile_shell === true && this._shellInfo.installer_apk === true;
    }

    _shellDownloadInvoke() {
        if (typeof window.__OMT_SHELL_INVOKE__ === 'function') return window.__OMT_SHELL_INVOKE__;
        const bridge = window.__omtShellBridge;
        if (bridge && typeof bridge.invokeCommand === 'function') return bridge.invokeCommand(window);
        const invoke = window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke;
        return typeof invoke === 'function' ? invoke : null;
    }

    // Verify the release channel natively, download with progress events,
    // then hand the VERIFIED file to the omtn save dialog. Older omtn
    // builds lack the commands: their absence falls back to the legacy
    // external-browser handoff below.
    async _downloadInstallerNatively(card, cardEl, link) {
        const invoke = this._shellDownloadInvoke();
        let unlisten = null;
        let finished = false;
        const finish = () => {
            finished = true;
            if (unlisten) { try { unlisten(); } catch (_) {} unlisten = null; }
            this._renderInstallerCardIdle(cardEl, link);
        };
        try {
            const meta = await invoke('installer_metainfo_verify', {
                metainfoUrl: card.catalogUrl || this._appDownloadCatalogUrl(),
            });
            if (finished) return;
            const entry = ((meta && meta.binaries) || []).find((b) => b.key === card.binaryKey);
            if (!entry) throw new Error('artifact missing from the verified metainfo');
            const progress = this._renderInstallerProgress(cardEl);
            const onProgressPayload = (p) => {
                p = p || {};
                if (p.artifact_key !== card.binaryKey) return;
                this._updateInstallerProgress(progress, p);
                if (!finished && (p.state === 'failed' || p.state === 'cancelled')) {
                    this.showToast(this.t(p.state === 'failed'
                        ? 'download_native_failed'
                        : 'download_native_cancelled', { message: p.error || '' }));
                    finish();
                }
            };
            const startArgs = { token: meta.token, artifactKey: card.binaryKey };
            if (this._shellInfo && this._shellInfo.installer_channel
                && window.__TAURI__ && window.__TAURI__.core
                && typeof window.__TAURI__.core.Channel === 'function') {
                // Tauri v2 keeps __TAURI__.event behind the (uninstalled)
                // event plugin — the Channel argument is the supported
                // progress transport (omtn advertises it via the
                // installer_channel capability bit).
                const channel = new window.__TAURI__.core.Channel();
                channel.onmessage = onProgressPayload;
                startArgs.onProgress = channel;
            } else if (window.__TAURI__ && window.__TAURI__.event
                && typeof window.__TAURI__.event.listen === 'function') {
                // Legacy path for event-plugin builds.
                unlisten = await window.__TAURI__.event.listen('installer-download-progress', (event) => {
                    onProgressPayload((event && event.payload) || {});
                });
            }
            const downloadId = await invoke('installer_download_start', startArgs);
            const cancelBtn = progress.querySelector('[data-download-progress-cancel]');
            if (cancelBtn) {
                cancelBtn.onclick = () => {
                    invoke('installer_download_cancel', { downloadId }).catch(() => {});
                };
            }
            const saved = await invoke('installer_download_save', { downloadId });
            if (finished) return;
            if (saved === 'cancelled') {
                this.showToast(this.t('download_native_cancelled'));
            } else {
                this._showDownloadCompleteModal(card, entry, saved, downloadId);
            }
            finish();
        } catch (err) {
            const message = typeof err === 'string' ? err : (err && err.message) || String(err);
            if (!finished && /not found|not allowed/i.test(message)) {
                // Older omtn: no native pipeline — hand off to the host browser.
                this._handOffToBrowser(card);
                finish();
                return;
            }
            if (!finished && /Android 10\+/.test(message)) {
                // API < 29 has no permission-free MediaStore Downloads write —
                // the download itself was fine, the platform just cannot take
                // the direct save. Hand off to the host browser.
                this._handOffToBrowser(card);
                finish();
                return;
            }
            if (!finished) {
                // Native refusals carry a stable code: show the translated
                // sentence (issue #16, codex round 3).
                this.showToast(this.t('download_native_failed', {
                    message: this._nativeErrorText(err),
                }));
                finish();
            }
        }
    }

    _handOffToBrowser(card) {
        const bridge = window.__omtShellBridge;
        if (bridge && typeof bridge.openExternalUrl === 'function') {
            bridge.openExternalUrl(window, this._shellInfo, { url: card.url });
        } else {
            this.showToast(this.t('download_handoff_unavailable'));
        }
    }

    // Download-complete dialog: what landed where, and the fact that the
    // release channel verified — replaces the old one-line toast. The
    // "open directory" action only exists on omtn builds advertising the
    // installer_reveal bit; failure (or old omtn) falls back to a toast.
    _showDownloadCompleteModal(card, entry, savedPath, downloadId) {
        const overlay = document.createElement('div');
        overlay.className = 'modal-overlay';
        overlay.setAttribute('data-download-complete', '1');
        const sizeLabel = entry && entry.size
            ? `<div class="download-complete-meta">${this.tHtml('download_complete_size', { size: this._formatDownloadSize(entry.size) })}</div>`
            : '';
        const revealBtn = this._shellInfo && this._shellInfo.installer_reveal === true
            ? `<button type="button" class="modal-btn primary" data-download-complete-reveal>${this.tHtml('download_complete_reveal')}</button>`
            : '';
        overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="modal-content download-complete-modal">
                <div class="download-complete-title">${this.tHtml('download_complete_title')}</div>
                <div class="download-complete-verified">${this.tHtml('download_complete_verified')}</div>
                <div class="download-complete-meta">${this.tHtml('download_complete_file', { file: card.binaryKey })}</div>
                ${sizeLabel}
                <div class="download-complete-meta">${this.tHtml('download_complete_path', { path: savedPath })}</div>
                <div class="download-complete-actions">
                    ${revealBtn}
                    <button type="button" class="modal-btn" data-download-complete-close>${this.tHtml('download_complete_close')}</button>
                </div>
            </div>`);
        document.body.appendChild(overlay);
        const close = () => overlay.remove();
        overlay.addEventListener('click', (event) => {
            if (event.target === overlay) close();
        });
        overlay.querySelector('[data-download-complete-close]').addEventListener('click', close);
        const revealBtnEl = overlay.querySelector('[data-download-complete-reveal]');
        if (revealBtnEl) {
            revealBtnEl.addEventListener('click', async () => {
                const invoke = this._shellDownloadInvoke();
                if (!invoke) return;
                try {
                    await invoke('installer_download_reveal', { downloadId });
                } catch (_) {
                    this.showToast(this.t('download_native_saved', { path: savedPath }));
                }
                close();
            });
        }
    }

    _formatDownloadSize(bytes) {
        const n = Number(bytes) || 0;
        if (n >= 1024 * 1024 * 1024) return (n / (1024 * 1024 * 1024)).toFixed(2) + ' GB';
        if (n >= 1024 * 1024) return (n / (1024 * 1024)).toFixed(1) + ' MB';
        if (n >= 1024) return (n / 1024).toFixed(0) + ' KB';
        return n + ' B';
    }

    _renderInstallerProgress(cardEl) {
        const link = cardEl.querySelector('a.download-modal-link, [data-download-progress]');
        if (link) link.remove();
        const wrap = document.createElement('div');
        wrap.className = 'download-modal-progress';
        wrap.setAttribute('data-download-progress', '1');
        wrap.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="download-modal-progress-bar"><div class="download-modal-progress-fill" style="width:0%"></div></div>
            <div class="download-modal-progress-text">${this.tHtml('download_native_verifying')}</div>
            <button type="button" class="modal-btn" data-download-progress-cancel>${this.tHtml('cancel')}</button>`);
        cardEl.appendChild(wrap);
        return wrap;
    }

    _updateInstallerProgress(wrap, p) {
        if (!wrap) return;
        const fill = wrap.querySelector('.download-modal-progress-fill');
        const text = wrap.querySelector('.download-modal-progress-text');
        if (fill && typeof p.percent === 'number') {
            fill.style.width = Math.max(0, Math.min(100, p.percent)).toFixed(1) + '%';
        }
        if (!text) return;
        if (p.state === 'downloading') {
            const mb = (n) => ((n || 0) / (1024 * 1024)).toFixed(1);
            text.textContent = this.t('download_progress_label', {
                received: mb(p.received),
                total: mb(p.total),
                percent: Math.round(p.percent || 0),
            }) + (p.speed_bps ? ' · ' + this.t('download_progress_speed', { speed: mb(p.speed_bps) }) : '');
        } else if (p.state === 'done') {
            text.textContent = this.t('download_native_save_prompt');
        } else if (p.state === 'failed') {
            text.textContent = this.t('download_native_failed', { message: p.error || '' });
        } else if (p.state === 'cancelled') {
            text.textContent = this.t('download_native_cancelled');
        }
    }

    _renderInstallerCardIdle(cardEl, link) {
        const progress = cardEl.querySelector('[data-download-progress]');
        if (progress) progress.remove();
        if (link && !cardEl.contains(link)) cardEl.appendChild(link);
    }

    async openVersionModal() {
        this._closeVersionModal();
        const overlay = document.createElement('div');
        overlay.className = 'modal-overlay';
        overlay.setAttribute('data-version-modal', '1');
        overlay.style.display = 'flex';
        // gitea#19 P2 遗留：版本弹窗要报当前激活的 omta 版本，不能直接信
        // build 期注入的 __OMT_WEB_ASSETS_VERSION__ —— 壳 OTA 激活新页面后
        // 它仍是旧值（同 notifyOmtaReady 的根因）。优先问 native 的
        // omta_update_get_status（current_version 是当前页面的唯一权威），
        // 注入全局仅作无该 command 老壳的 fallback（老壳不 OTA，不会 stale）。
        let omtaVersion = '';
        const versionInvoke = this._omtaUpdateBridge?.() || null;
        if (versionInvoke) {
            try {
                const status = await versionInvoke('omta_update_get_status');
                omtaVersion = String((status && status.current_version) || '').trim();
            } catch (_) { /* 老壳无该 command —— 落到注入全局 */ }
        }
        if (!omtaVersion) {
            omtaVersion = String(window.__OMT_WEB_ASSETS_VERSION__ || '').trim()
                || this.t('version_unknown');
        }
        const shellContract = Number(this._shellInfo?.contract_version || 0);
        const showOmtn = shellContract >= 1;
        const appStoreManaged = this._shellInfo?.app_store_managed === true;
        const canUpdateOmta = showOmtn
            && !appStoreManaged
            && this._shellInfo?.local_assets === true
            && shellContract >= 3;
        const storeKind = this._omtnStoreKind();
        const omtnVersion = String(this._shellInfo?.omtn_version || '').trim()
            || this.t('version_unknown');
        // omtn itself only updates by reinstall (or through the app store on
        // store-managed builds): when the shell reports a real version and a
        // known platform/store, auto-check and offer a download or store jump.
        const canCheckOmtn = showOmtn
            && String(this._shellInfo?.omtn_version || '').trim() !== ''
            && (this._shellPlatform() !== '' || storeKind !== '');
        const hasSourceBar = (canUpdateOmta || canCheckOmtn) && typeof this._allMirrors === 'function';
        const hasSourceSettings = typeof this.openOmtSourceSettings === 'function';
        const iconSource = '<svg class="version-action-icon" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="5.8"/><path d="M2.5 8h11M8 2.2c1.7 1.8 1.7 9.8 0 11.6M8 2.2c-1.7 1.8-1.7 9.8 0 11.6"/></svg>';
        const iconSettings = '<svg class="version-action-icon" viewBox="0 0 16 16" aria-hidden="true"><path d="M3 3v10m5-10v10m5-10v10M1.5 6h3m2 4h3m2-5h3"/></svg>';
        const iconCopy = '<svg class="version-action-icon" viewBox="0 0 16 16" aria-hidden="true"><rect x="5.5" y="5.5" width="7.5" height="7.5" rx="1.2"/><path d="M3.5 10.5H3A1.2 1.2 0 0 1 1.8 9.3V3A1.2 1.2 0 0 1 3 1.8h6.3A1.2 1.2 0 0 1 10.5 3v.5"/></svg>';
        const iconClose = '<svg class="version-action-icon" viewBox="0 0 16 16" aria-hidden="true"><path d="m4 4 8 8M12 4l-8 8"/></svg>';
        overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="modal-content version-modal" role="dialog" aria-modal="true" aria-labelledby="versionModalTitle">
                <div class="version-modal-header">
                    <h3 id="versionModalTitle">${this.tHtml('version_title')}</h3>
                    <div class="version-modal-actions">
                        ${hasSourceBar ? `<button type="button" class="modal-btn version-action-btn" data-version-source-toggle aria-expanded="false"
                            title="${this.tHtml('version_source_label')}" aria-label="${this.tHtml('version_source_label')}">${iconSource}<span class="version-action-label">${this.tHtml('version_source_label')}</span></button>` : ''}
                        ${hasSourceSettings ? `<button type="button" class="modal-btn version-action-btn" data-version-source-settings
                            title="${this.tHtml('version_source_manage')}" aria-label="${this.tHtml('version_source_manage')}">${iconSettings}<span class="version-action-label">${this.tHtml('settings')}</span></button>` : ''}
                        <button type="button" class="modal-btn version-action-btn" data-version-copy-all
                            title="${this.tHtml('version_copy_all_title')}" aria-label="${this.tHtml('version_copy_all_title')}">${iconCopy}<span class="version-action-label">${this.tHtml('copy')}</span></button>
                        <button type="button" class="modal-btn version-action-btn" data-version-close
                            title="${this.tHtml('close')}" aria-label="${this.tHtml('close')}">${iconClose}<span class="version-action-label">${this.tHtml('close')}</span></button>
                    </div>
                </div>
                ${hasSourceBar ? this._renderVersionSourceBar() : ''}
                <dl class="version-modal-list">
                    <div class="version-modal-row">
                        <dt class="version-modal-label">
                            ${this.tHtml('version_omts_label')}
                            <span class="version-help-anchor">
                                <button type="button" class="version-help-button" data-version-help="omts"
                                    aria-expanded="false" aria-controls="versionHelpOmts" aria-describedby="versionHelpOmts"
                                    aria-label="${this.tHtml('version_omts_help_label')}">?</button>
                                <span id="versionHelpOmts" class="version-help-popover" data-version-help-copy="omts" role="tooltip" hidden>
                                    ${this.tHtml('version_omts_help')}
                                </span>
                            </span>
                        </dt>
                        <dd class="version-modal-value" data-version-value="omts"><span class="version-number" data-version-omts>${this.tHtml('loading')}</span></dd>
                    </div>
                    <div class="version-modal-row">
                        <dt class="version-modal-label">
                            ${this.tHtml('version_omta_label')}
                            <span class="version-help-anchor">
                                <button type="button" class="version-help-button" data-version-help="omta"
                                    aria-expanded="false" aria-controls="versionHelpOmta" aria-describedby="versionHelpOmta"
                                    aria-label="${this.tHtml('version_omta_help_label')}">?</button>
                                <span id="versionHelpOmta" class="version-help-popover" data-version-help-copy="omta" role="tooltip" hidden>
                                    ${this.tHtml('version_omta_help')}
                                </span>
                            </span>
                        </dt>
                        <dd class="version-modal-value" data-version-value="omta">
                            <span class="version-number">${this.escHtml(omtaVersion)}</span>
                            ${canUpdateOmta ? '<span class="version-omta-status" data-version-omta-status role="status"></span>' : ''}
                            ${canUpdateOmta ? this._omtaVersionPicker?.() || '' : ''}
                        </dd>
                    </div>
                    ${showOmtn ? `
                    <div class="version-modal-row">
                        <dt class="version-modal-label">
                            ${this.tHtml('version_omtn_label')}
                            <span class="version-help-anchor">
                                <button type="button" class="version-help-button" data-version-help="omtn"
                                    aria-expanded="false" aria-controls="versionHelpOmtn" aria-describedby="versionHelpOmtn"
                                    aria-label="${this.tHtml('version_omtn_help_label')}">?</button>
                                <span id="versionHelpOmtn" class="version-help-popover" data-version-help-copy="omtn" role="tooltip" hidden>
                                    ${this.tHtml('version_omtn_help')}
                                </span>
                            </span>
                        </dt>
                        <dd class="version-modal-value" data-version-value="omtn">
                            <span class="version-number">${this.escHtml(omtnVersion)}</span>
                            ${canCheckOmtn ? '<span class="version-omtn-status" data-version-omtn-status role="status"></span>' : ''}
                            ${canCheckOmtn && !storeKind ? this._omtnVersionPicker?.() || '' : ''}
                        </dd>
                    </div>` : ''}
                </dl>
                <div class="version-downloads" data-version-downloads${showOmtn ? ' hidden' : ''}>
                    ${showOmtn ? '' : `<div class="version-downloads-note">${this.tHtml('loading')}</div>`}
                </div>
            </div>`);
        document.body.appendChild(overlay);
        this._bindVersionSourceBar(overlay, { canUpdateOmta, canCheckOmtn });
        overlay.querySelectorAll('[data-version-source-settings]').forEach((btn) => {
            btn.addEventListener('click', () => {
                this._closeVersionModal();
                this.openOmtSourceSettings?.();
            });
        });

        const closeHelpPopovers = () => {
            let closedTrigger = null;
            overlay.querySelectorAll('[data-version-help]').forEach((button) => {
                if (button.getAttribute('aria-expanded') === 'true') closedTrigger = button;
                button.setAttribute('aria-expanded', 'false');
            });
            overlay.querySelectorAll('[data-version-help-copy]').forEach((copy) => {
                copy.hidden = true;
            });
            return closedTrigger;
        };
        const positionHelpPopover = (button, copy) => {
            const margin = 12;
            const gap = 8;
            const triggerRect = button.getBoundingClientRect();
            const copyRect = copy.getBoundingClientRect();
            const maxLeft = Math.max(margin, window.innerWidth - copyRect.width - margin);
            const left = Math.min(Math.max(margin, triggerRect.left), maxLeft);
            let top = triggerRect.bottom + gap;
            if (top + copyRect.height > window.innerHeight - margin) {
                top = triggerRect.top - copyRect.height - gap;
            }
            copy.style.left = Math.round(left) + 'px';
            copy.style.top = Math.round(Math.max(margin, top)) + 'px';
        };
        overlay.addEventListener('click', (event) => {
            if (event.target === overlay) this._closeVersionModal();
        });
        this._bindOmtaVersionPicker?.(overlay);
        this._bindOmtnVersionPicker?.(overlay);
        overlay.querySelector('[data-version-close]').onclick = () => this._closeVersionModal();
        // Copy affordances: tap a version number to copy "name version" for
        // that component; the header button copies every listed component,
        // one per line. Rows still resolving their version (loading /
        // unknown placeholders) copy nothing — feedback says so.
        overlay.querySelectorAll('.version-number').forEach((el) => {
            el.title = this.t('version_copy_hint');
        });
        overlay.querySelector('[data-version-copy-all]').onclick = () => {
            const lines = this._versionRows(overlay)
                .filter((row) => this._isVersionText(row.version))
                .map((row) => `${this._versionCopyLabel(row.key)} ${row.version}`);
            if (!lines.length) {
                this.showToast(this.t('copy_failed'));
                return;
            }
            void this._copyVersionText(lines.join('\n'));
        };
        overlay.querySelector('.version-modal-list').addEventListener('click', (event) => {
            const numberEl = event.target.closest?.('.version-number');
            if (!numberEl) return;
            const key = numberEl.closest('[data-version-value]')?.getAttribute('data-version-value');
            const version = (numberEl.textContent || '').trim();
            if (!key || !this._isVersionText(version)) {
                this.showToast(this.t('copy_failed'));
                return;
            }
            void this._copyVersionText(`${this._versionCopyLabel(key)} ${version}`);
        });
        overlay.querySelectorAll('[data-version-help]').forEach((button) => {
            button.addEventListener('click', () => {
                const component = button.getAttribute('data-version-help');
                const copy = overlay.querySelector(`[data-version-help-copy="${component}"]`);
                if (!copy) return;
                const expanded = button.getAttribute('aria-expanded') === 'true';
                closeHelpPopovers();
                if (!expanded) {
                    button.setAttribute('aria-expanded', 'true');
                    copy.hidden = false;
                    positionHelpPopover(button, copy);
                }
            });
        });
        overlay._versionOutsideClick = (event) => {
            if (!overlay.isConnected) {
                document.removeEventListener('click', overlay._versionOutsideClick);
                return;
            }
            if (event.target.closest?.('[data-version-help], [data-version-help-copy]')) return;
            closeHelpPopovers();
        };
        overlay._versionKeydown = (event) => {
            if (!overlay.isConnected) {
                document.removeEventListener('keydown', overlay._versionKeydown);
                return;
            }
            if (event.key !== 'Escape') return;
            const trigger = closeHelpPopovers();
            if (trigger) {
                event.preventDefault();
                event.stopPropagation();
                trigger.focus();
                return;
            }
            this._closeVersionModal();
        };
        overlay._versionResize = () => {
            if (!overlay.isConnected) {
                window.removeEventListener('resize', overlay._versionResize);
                return;
            }
            closeHelpPopovers();
        };
        overlay._versionScrollTarget = overlay.querySelector('.version-modal');
        overlay._versionScroll = () => closeHelpPopovers();
        document.addEventListener('click', overlay._versionOutsideClick);
        document.addEventListener('keydown', overlay._versionKeydown);
        window.addEventListener('resize', overlay._versionResize);
        overlay._versionScrollTarget.addEventListener('scroll', overlay._versionScroll);

        // The popup checks for updates on open — no check buttons. Both checks
        // run in parallel and fill the status line under the respective
        // version as soon as they resolve.
        if (canUpdateOmta) void this._omtaAutoCheck(overlay);
        if (canCheckOmtn) void this._omtnAutoCheck(overlay);
        // Inside a desktop shell the download card renders from the SAME
        // bridge check above (one network path — the page never fetches
        // the catalog there; release assets are CORS-blocked in WebKit).
        // Everywhere else the section loads its own catalog copy.
        if (storeKind) {
            this._hideVersionDownloads(overlay);
        } else if (!showOmtn) {
            void this._loadVersionDownloads(overlay);
        } else if (!this._omtnUpdateBridge?.()) {
            void this._loadVersionDownloads(overlay);
        }

        const omtsValue = overlay.querySelector('[data-version-omts]');
        try {
            const resolved = await this._fetchOmtsVersion();
            const omtsVersion = resolved?.version || '';
            omtsValue.textContent = omtsVersion || this.t('version_unknown');
            if (omtsVersion) this._serverVersion = omtsVersion;
            const distinctVersions = new Set((resolved?.entries || []).map((item) => item.version).filter(Boolean));
            const omtsCell = overlay.querySelector('[data-version-value="omts"]');
            if (omtsCell && distinctVersions.size > 1) {
                const sub = document.createElement('span');
                sub.className = 'version-omts-sub';
                sub.textContent = resolved.entries
                    .map((item) => `${item.label} ${item.version}`)
                    .join(' · ');
                omtsCell.appendChild(sub);
            }
        } catch (_) {
            omtsValue.textContent = this.t('version_unknown');
        }
    }

    _workspaceOmtsProfiles() {
        const raw = Array.isArray(this._workspaceProfiles) ? this._workspaceProfiles : [];
        const activeSession = this.activeSession
            && Array.isArray(this.sessions)
            ? this.sessions.find((s) => s && s.id === this.activeSession)
            : null;
        const preferredIds = [activeSession?.profile_id, this._settingsProfileId].filter(Boolean);
        const candidates = raw.filter((p) =>
            p && !p.direct_device && typeof p.web_base_url === 'string' && /^https?:\/\//i.test(p.web_base_url.trim())
        );
        candidates.sort((a, b) => {
            const ai = preferredIds.indexOf(a.id);
            const bi = preferredIds.indexOf(b.id);
            if (ai !== -1 || bi !== -1) {
                if (ai === -1) return 1;
                if (bi === -1) return -1;
                if (ai !== bi) return ai - bi;
            }
            const aSigned = a.needs_sign_in ? 1 : 0;
            const bSigned = b.needs_sign_in ? 1 : 0;
            return aSigned - bSigned;
        });
        const deduped = [];
        const seenBases = new Set();
        for (const profile of candidates) {
            const base = profile.web_base_url.trim().replace(/\/+$/, '');
            if (!base || seenBases.has(base)) continue;
            seenBases.add(base);
            deduped.push({ profile, base });
        }
        return deduped;
    }

    async _fetchProfileOmtsVersion(profile, base) {
        let info = null;
        if (typeof this._workspaceServerRequest === 'function' && !profile.needs_sign_in && profile.id) {
            try {
                info = await this._workspaceServerRequest(profile, 'GET', '/api/v1/version');
            } catch (_) {
                info = null;
            }
        }
        if (!info || typeof info.project_version !== 'string' || !info.project_version.trim()) {
            try {
                const resp = await fetch(base + '/api/v1/version', {
                    cache: 'no-store',
                    credentials: 'omit',
                });
                info = resp && resp.ok ? await resp.json() : null;
            } catch (_) {
                info = null;
            }
        }
        const version = info && typeof info.project_version === 'string'
            ? info.project_version.trim()
            : '';
        if (!version) return null;
        let host = base;
        try {
            host = new URL(base).host || base;
        } catch (_) {}
        return {
            version,
            base,
            label: String(profile.name || host).trim() || host,
            info,
        };
    }

    async _fetchOmtsVersion() {
        const canPrimary = !this._workspacePrimaryUnavailable && !this._shellInfo?.profile?.direct;
        if (canPrimary && typeof this._fetch === 'function') {
            try {
                const resp = await this._fetch('/api/v1/version');
                const info = resp && resp.ok ? await resp.json() : null;
                const version = info && typeof info.project_version === 'string'
                    ? info.project_version.trim()
                    : '';
                if (version) {
                    const base = String(this._serverUrl || '').trim().replace(/\/+$/, '');
                    this._serverVersion = version;
                    if (base) this._serverVersionBase = base;
                    return {
                        version,
                        base,
                        entries: [{ version, base, label: base || 'omts', info }],
                        info,
                    };
                }
            } catch (_) {}
        }
        const profiles = this._workspaceOmtsProfiles();
        if (!profiles.length) return null;
        const settled = await Promise.all(
            profiles.map(({ profile, base }) => this._fetchProfileOmtsVersion(profile, base))
        );
        const entries = settled.filter(Boolean);
        if (!entries.length) return null;
        this._serverVersion = entries[0].version;
        if (entries[0].base) this._serverVersionBase = entries[0].base;
        return {
            version: entries[0].version,
            base: entries[0].base,
            entries,
            info: entries[0].info,
        };
    }

    _closeVersionModal() {
        document.querySelectorAll('.modal-overlay[data-version-modal]').forEach((el) => {
            if (el._versionOutsideClick) document.removeEventListener('click', el._versionOutsideClick);
            if (el._versionKeydown) document.removeEventListener('keydown', el._versionKeydown);
            if (el._versionResize) window.removeEventListener('resize', el._versionResize);
            if (el._versionScroll && el._versionScrollTarget) {
                el._versionScrollTarget.removeEventListener('scroll', el._versionScroll);
            }
            el.remove();
        });
    }

    _versionRows(overlay) {
        return Array.from(overlay.querySelectorAll('[data-version-value]')).map((row) => ({
            key: row.getAttribute('data-version-value'),
            version: (row.querySelector('.version-number')?.textContent || '').trim(),
        }));
    }

    // Only a resolved version string is copyable — the loading/unknown
    // placeholders must never leak into the clipboard as a "version".
    _isVersionText(text) {
        return /^\d+(?:\.\d+)+(?:-[0-9A-Za-z.-]+)?$/.test(String(text || '').trim());
    }

    _omtnVersionPicker() {
        if (!this._developerMode?.()) return '';
        const hasDesktopBridge = !!this._omtnUpdateBridge?.();
        const hasAndroidDirect = this._shellInfo?.mobile_shell === true
            && this._shellInfo?.installer_apk === true
            && this._shellPlatform() === 'android'
            && !!this._shellDownloadInvoke?.();
        if (!hasDesktopBridge && !hasAndroidDirect) return '';
        return `<details class="omta-target-disclosure">
            <summary class="omta-target-summary">${this.tHtml('target_omtn_version')}</summary>
            <div class="omta-target">
                <input data-omtn-version maxlength="80" autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="5.11.1-beta.2" aria-label="${this.escAttr(this.t('target_omtn_version'))}">
                <button class="modal-btn" type="button" data-omtn-fetch>${this.tHtml('target_omtn_fetch')}</button>
                <small>${this.tHtml('target_omtn_hint')}</small>
                <span role="status" data-omtn-target-status></span>
            </div>
        </details>`;
    }

    _omtnTargetCatalogUrlForAndroid(version) {
        const mirror = this._resolveMirror?.(this._readDefaultMirrorId());
        const baseCatalog = String(mirror?.omtnCatalog || (this._officialChannelBase('omtn') + '/metainfo.json'))
            .split(/[?#]/)[0];
        if (baseCatalog.endsWith('/releases/latest/download/metainfo.json')) {
            return baseCatalog.slice(0, -'/releases/latest/download/metainfo.json'.length)
                + '/releases/download/v' + version + '/metainfo.json';
        }
        if (baseCatalog.endsWith('/releases/download/latest/metainfo.json')) {
            return baseCatalog.slice(0, -'/releases/download/latest/metainfo.json'.length)
                + '/releases/download/v' + version + '/metainfo.json';
        }
        if (baseCatalog.endsWith('/metainfo.json')) {
            return baseCatalog.slice(0, -'/metainfo.json'.length) + '/metainfo-v' + version + '.json';
        }
        return baseCatalog;
    }

    _bindOmtnVersionPicker(overlay) {
        const button = overlay?.querySelector?.('[data-omtn-fetch]');
        if (!button) return;
        const field = overlay.querySelector('[data-omtn-version]');
        const statusEl = overlay.querySelector('[data-omtn-target-status]');
        const report = (message, error) => {
            if (!statusEl) return;
            statusEl.textContent = message;
            statusEl.classList.toggle('is-error', !!error);
        };
        button.onclick = async () => {
            if (!this._developerMode?.() || button.disabled) return;
            const version = field.value.trim().replace(/^v/, '');
            if (!/^\d+\.\d+\.\d+(?:-[\w-]+(?:\.[\w-]+)*)?$/.test(version)) {
                report(this.t('target_invalid'), true);
                return;
            }
            const platform = this._shellPlatform();
            const current = String(this._shellInfo?.omtn_version || '').trim();
            button.disabled = field.disabled = true;
            report(this.t('target_omtn_checking'));
            try {
                const bridgeInvoke = this._omtnUpdateBridge?.() || null;
                if (bridgeInvoke) {
                    const check = await bridgeInvoke('omtn_update_check_now', { version });
                    const actual = String((check && check.latest_version) || '').trim();
                    if (actual !== version) {
                        report(this.t('target_omtn_mismatch', { version, actual: actual || '?' }), true);
                        return;
                    }
                    const artifact = check && check.platform_artifact;
                    const cardPlatform = artifact ? this._cardPlatformForArtifact(artifact.platform) : '';
                    if (!artifact || cardPlatform !== platform || !artifact.url) {
                        report(this.t('target_omtn_no_artifact', { version }), true);
                        return;
                    }
                    const badgeState = current && this._compareVersions(version, current) === 0 ? 'current' : 'target';
                    this._renderVersionDownloadCard(overlay, {
                        platform: cardPlatform,
                        titleKey: this._downloadTitleKey(cardPlatform),
                        available: true,
                        binaryKey: artifact.key || '',
                        version: artifact.version || version,
                        generatedAt: artifact.generated_at || '',
                        generatedAtLabel: this._formatDownloadGeneratedAt(artifact.generated_at || ''),
                        url: artifact.url,
                        catalogUrl: (check && check.catalog_url) || '',
                    }, badgeState);
                    report(this.t('target_omtn_ready', { version }), false);
                    overlay.querySelector('[data-version-downloads]')?.scrollIntoView?.({ block: 'nearest', behavior: 'smooth' });
                    return;
                }
                const invoke = this._shellDownloadInvoke?.();
                if (!invoke || platform !== 'android') return;
                const catalogUrl = this._omtnTargetCatalogUrlForAndroid(version);
                const meta = await invoke('installer_metainfo_verify', { metainfoUrl: catalogUrl });
                const actual = String((meta && meta.project_version) || '').trim();
                if (actual !== version) {
                    report(this.t('target_omtn_mismatch', { version, actual: actual || '?' }), true);
                    return;
                }
                const key = 'omtn-android-v' + version + '.apk';
                if (!meta.binaries?.some((entry) => entry.key === key)) {
                    report(this.t('target_omtn_no_artifact', { version }), true);
                    return;
                }
                const base = catalogUrl.slice(0, catalogUrl.lastIndexOf('/'));
                const badgeState = current && this._compareVersions(version, current) === 0 ? 'current' : 'target';
                this._renderVersionDownloadCard(overlay, {
                    platform: 'android',
                    titleKey: 'download_platform_android',
                    available: true,
                    binaryKey: key,
                    version,
                    url: base + '/' + encodeURIComponent(key),
                    catalogUrl,
                }, badgeState);
                report(this.t('target_omtn_ready', { version }), false);
                overlay.querySelector('[data-version-downloads]')?.scrollIntoView?.({ block: 'nearest', behavior: 'smooth' });
            } catch (err) {
                report(String(err?.message || err), true);
            } finally {
                button.disabled = field.disabled = false;
            }
        };
    }

    // Copy label for a version row. The shell rows carry their OS — "omtn"
    // alone is ambiguous once the user pastes it into a bug report, so it
    // copies as "omtn-<platform>" (omtn-win / omtn-mac / omtn-linux / …),
    // falling back to the plain label when the platform is unknown.
    _versionCopyLabel(key) {
        const base = this.t('version_' + key + '_label');
        if (key === 'omtn') {
            const platform = String(this._shellInfo?.platform || '').trim().toLowerCase();
            if (platform) return `${base}-${platform}`;
        }
        return base;
    }

    async _copyVersionText(text) {
        const bridge = window.__omtShellBridge;
        try {
            if (bridge && typeof bridge.writeClipboardText === 'function') {
                await bridge.writeClipboardText(window, this._shellInfo, { text });
            } else if (navigator.clipboard && navigator.clipboard.writeText) {
                await navigator.clipboard.writeText(text);
            } else {
                throw new Error('clipboard write unavailable');
            }
            // Echo what landed in the clipboard — a bare "copied" tells the
            // user nothing about which component's version they just grabbed.
            this.showToast(text.split('\n').join(' / '));
        } catch (e) {
            console.warn('version copy failed:', e);
            this.showToast(this.t('copy_failed'));
        }
    }

    _formatUpdateError(raw) {
        const text = String(raw || '').trim();
        if (!text) return this.t('version_update_err_network');
        const httpMatch = text.match(/\bHTTP\s+([45]\d{2})\b/i);
        if (httpMatch) {
            return this.t('version_update_err_http', { status: httpMatch[1] });
        }
        if (/signature|pubkey|public key|verify|ed25519|digest|sha256|mismatch/i.test(text)) {
            return this.t('version_update_err_signature');
        }
        if (/error sending request|http request failed|timed?\s*out|dns|connect|network|fetch|offline|refused|reset|eof|tls|ssl|OMT-U101/i.test(text)) {
            return this.t('version_update_err_network');
        }
        // Strip raw URLs and redundant error-code wrappers so the notice stays concise.
        const cleaned = text
            .replace(/\(https?:\/\/[^)]+\)/g, '')
            .replace(/https?:\/\/\S+/g, '')
            .replace(/\s*\(OMT-[A-Z0-9]+\s*[—-][^)]*\)/g, '')
            .replace(/\s+/g, ' ')
            .trim();
        return cleaned.length > 120 ? cleaned.slice(0, 117) + '…' : (cleaned || this.t('version_update_err_network'));
    }

    _renderVersionSourceBar() {
        const mirrors = this._allMirrors?.() || [];
        if (!mirrors.length) return '';
        const current = this._readDefaultMirrorId?.() || 'builtin:auto';
        const options = mirrors.map((m) => {
            const label = this._mirrorDisplayName ? this._mirrorDisplayName(m) : (m.label || m.id);
            return `<option value="${this.escAttr(m.id)}"${m.id === current ? ' selected' : ''}>${this.escHtml(label)}</option>`;
        }).join('');
        return `<div class="version-source-bar" data-version-source-bar hidden>
            <div class="version-source-controls">
                <select id="versionMirrorSelect" class="omt-dd version-source-select" data-version-source-select aria-label="${this.escAttr(this.t('version_source_label'))}">${options}</select>
                <button type="button" class="modal-btn" data-version-source-apply>${this.tHtml('version_source_retry')}</button>
            </div>
            <div class="version-source-status" data-version-source-status role="status"></div>
        </div>`;
    }

    _bindVersionSourceBar(overlay, { canUpdateOmta, canCheckOmtn }) {
        const bar = overlay.querySelector('[data-version-source-bar]');
        if (!bar) return;
        window.__omtDropdowns?.mountOmtDropdownsIn?.(bar);
        const toggleBtn = overlay.querySelector('[data-version-source-toggle]');
        if (toggleBtn) {
            toggleBtn.addEventListener('click', () => {
                bar.hidden = !bar.hidden;
                toggleBtn.setAttribute('aria-expanded', String(!bar.hidden));
                toggleBtn.classList.toggle('is-active', !bar.hidden);
            });
        }
        const select = bar.querySelector('[data-version-source-select]');
        const applyBtn = bar.querySelector('[data-version-source-apply]');
        const statusEl = bar.querySelector('[data-version-source-status]');
        if (applyBtn && select) {
            applyBtn.addEventListener('click', async () => {
                const picked = select.value;
                if (!picked || typeof this._applyDefaultMirror !== 'function') return;
                const ok = await this._applyDefaultMirror(picked, applyBtn, statusEl);
                if (!ok || !overlay.isConnected) return;
                bar.classList.remove('is-attention');
                if (canUpdateOmta) void this._omtaAutoCheck(overlay);
                if (canCheckOmtn) void this._omtnAutoCheck(overlay);
            });
        }
    }

    // Fill a version-row status line: text below the version number, plus an
    // optional inline action button (更新 / 下载 / 切换源) and guidance note.
    _setVersionStatus(status, { text, detail, hint, error, actionLabel, onAction, changelog, changelogVersion } = {}) {
        if (!status || !status.isConnected) return;
        status.textContent = '';
        status.classList.toggle('error', !!error);
        if (text) {
            const label = document.createElement('span');
            label.className = 'version-status-text';
            label.textContent = text;
            if (detail) label.title = detail;
            status.appendChild(label);
        }
        if (hint) {
            const note = document.createElement('span');
            note.className = 'version-status-hint';
            note.textContent = hint;
            status.appendChild(note);
        }
        if (actionLabel && typeof onAction === 'function') {
            const action = document.createElement('button');
            action.type = 'button';
            action.className = 'modal-btn version-status-action';
            action.setAttribute('data-version-status-action', '');
            action.textContent = actionLabel;
            action.addEventListener('click', () => onAction());
            status.appendChild(action);
        }
        const clEl = changelog && typeof this._buildChangelogElement === 'function'
            ? this._buildChangelogElement(changelog, { version: changelogVersion || '' })
            : null;
        if (clEl) status.appendChild(clEl);
    }

    // Auto-check on popup open: probe the omta OTA channel (side-effect-free —
    // no download, no dialogs). When the current source fails, present a clean
    // concise error + guidance to switch mirrors, and automatically probe
    // official mirrors to offer a one-click fastest-mirror retry.
    async _omtaAutoCheck(overlay) {
        const status = overlay.querySelector('[data-version-omta-status]');
        const invoke = this._omtaUpdateBridge();
        if (!status || !invoke) return;
        this._setVersionStatus(status, { text: this.t('version_update_checking') });
        if (this._readDefaultMirrorId?.() === 'builtin:auto'
            && this._shellInfo?.official_mirror_auto === true
            && typeof this._ensureAutoMirrorReady === 'function') {
            await this._ensureAutoMirrorReady().catch(() => {});
        }
        let probe = null;
        let probeError = null;
        try {
            probe = await invoke('omta_update_probe');
        } catch (error) {
            probeError = error;
        }
        const state = String(probe && probe.state || '');
        if (!['available', 'update_ready', 'up_to_date', 'quarantined'].includes(state)) {
            const rawMessage = probeError
                ? (probeError && probeError.message ? probeError.message : String(probeError))
                : this._omtaResultMessage(probe);
            const friendly = this._formatUpdateError(rawMessage);
            const sourceBar = overlay.querySelector('[data-version-source-bar]');
            if (sourceBar) {
                sourceBar.hidden = false;
                sourceBar.classList.add('is-attention');
                const toggleBtn = overlay.querySelector('[data-version-source-toggle]');
                if (toggleBtn) {
                    toggleBtn.setAttribute('aria-expanded', 'true');
                    toggleBtn.classList.add('is-active');
                }
            }
            const hasMirrorPicker = Boolean(sourceBar);
            this._setVersionStatus(status, {
                text: this.t('version_omta_check_failed', { message: friendly }),
                detail: rawMessage || '',
                hint: hasMirrorPicker ? this.t('version_update_err_guide') : '',
                error: true,
            });
            // Side-effect-free probe to suggest the fastest reachable official
            // mirror (only on shells that support silent official-mirror probe).
            if (hasMirrorPicker
                && this._shellInfo?.official_mirror_auto === true
                && typeof this._detectFastestMirror === 'function'
                && this._omtaValidateBridge?.()) {
                const fastest = await this._detectFastestMirror();
                if (fastest && overlay.isConnected && status.classList.contains('error')) {
                    const name = this._mirrorDisplayName?.(fastest.mirror) || fastest.mirror?.label || fastest.id;
                    const select = sourceBar.querySelector('[data-version-source-select]');
                    if (select && Array.from(select.options).some((o) => o.value === fastest.id)) {
                        select.value = fastest.id;
                    }
                    this._setVersionStatus(status, {
                        text: this.t('version_omta_check_failed', { message: friendly }),
                        detail: rawMessage || '',
                        hint: this.t('version_update_err_guide'),
                        error: true,
                        actionLabel: this.t('version_source_fastest_cta', { name }),
                        onAction: async () => {
                            const statusEl = sourceBar.querySelector('[data-version-source-status]');
                            const ok = await this._applyDefaultMirror?.(fastest.id, null, statusEl);
                            if (ok && overlay.isConnected) {
                                sourceBar.classList.remove('is-attention');
                                void this._omtaAutoCheck(overlay);
                                if (overlay.querySelector('[data-version-omtn-status]')) {
                                    void this._omtnAutoCheck(overlay);
                                }
                            }
                        },
                    });
                }
            }
            return;
        }
        if (state === 'available' || state === 'update_ready') {
            this.setOmtaUpdateAvailable?.(probe, { silentGear: true });
            this._setVersionStatus(status, {
                text: this.t('version_update_available', { version: probe.latest_version || probe.current_version || '' }),
                actionLabel: this.t('version_omta_update_apply'),
                changelog: probe.changelog || null,
                changelogVersion: probe.latest_version || '',
                onAction: () => this._omtaCheckFlow({
                    setStatus: (msg, isError) => this._setVersionStatus(status, { text: msg, error: isError }),
                }),
            });
            return;
        }
        if (state === 'up_to_date') {
            this.setOmtaUpdateAvailable?.(null);
        }
        this._setVersionStatus(status, {
            text: state === 'quarantined'
                ? this._omtaResultMessage(probe)
                : this.t('version_update_up_to_date'),
            error: state === 'quarantined',
        });
    }

    // omtn cannot hot-swap like omta: a newer omtn means reinstalling the
    // app. Inside a desktop shell the check goes through the SAME bridge
    // command the Sources & Updates page uses (one network stack — native,
    // proxy-aware, signature-verified, reading the CONFIGURED catalog) and
    // the download card below renders from the same result. The popup used
    // to fetch the GitHub catalog page-side, which WebKit CORS-blocks
    // (release assets carry no ACAO header) — a second implementation that
    // failed even when the shell's own check worked (2026-09-20). Older
    // shells without the check command keep the page-side fetch; iOS routes
    // to the App Store check instead.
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

    _omtnStoreUrl(storeKind) {
        return storeKind === 'google_play'
            ? 'https://play.google.com/store/apps/details?id=com.ohmyterm.mobile'
            : 'https://apps.apple.com/app/id6812598428';
    }

    _openStoreUrl(url) {
        const bridge = (typeof window !== 'undefined' && window.__omtShellBridge) || null;
        if (bridge && typeof bridge.openExternalUrl === 'function') {
            void bridge.openExternalUrl(window, this._shellInfo, { url });
            return;
        }
        window.open(url, '_blank');
    }

    _storeOpenLabel(storeKind) {
        return this.t(storeKind === 'google_play' ? 'version_play_store_open' : 'version_ios_store_open');
    }

    _storeAbsentLabel(storeKind) {
        return this.t(storeKind === 'google_play' ? 'version_play_store_absent' : 'version_ios_store_absent');
    }

    _renderVersionStoreDownloadsNote(overlay, storeKind) {
        const tailKey = storeKind === 'google_play'
            ? 'settings_omtn_store_play'
            : (this._shellInfo?.app_store_managed === true ? 'settings_omtn_store_mac' : 'settings_omtn_store_ios');
        this._renderVersionDownloadsNote(
            overlay,
            this.tHtml('settings_omtn_store_managed') + ' ' + this.tHtml(tailKey),
        );
    }

    async _omtnAutoCheck(overlay) {
        const status = overlay.querySelector('[data-version-omtn-status]');
        if (!status) return;
        const current = String(this._shellInfo?.omtn_version || '').trim();
        if (!current) return;
        const storeKind = this._omtnStoreKind();
        if (storeKind) {
            const bridge = (typeof window !== 'undefined' && window.__omtShellBridge) || null;
            const invoke = this._shellInfo?.omtn_store_update_check === true
                ? bridge?.invokeCommand?.(window)
                : null;
            if (typeof invoke === 'function') {
                await this._omtnStoreBridgeCheck(overlay, status, invoke, storeKind);
                return;
            }
            if (storeKind === 'app_store') {
                await this._iosAppStoreCheck(status, current);
                this._renderVersionStoreDownloadsNote(overlay, 'app_store');
                return;
            }
            this._setVersionStatus(status, {
                text: this.t('version_omtn_android_store'),
                actionLabel: this._storeOpenLabel('google_play'),
                onAction: () => this._openStoreUrl(this._omtnStoreUrl('google_play')),
            });
            this._renderVersionStoreDownloadsNote(overlay, 'google_play');
            return;
        }
        if (this._shellInfo?.mobile_shell === true) {
            if (this._shellInfo.installer_apk !== true || this._shellPlatform() !== 'android') return;
            this._setVersionStatus(status, { text: this.t('version_update_checking') });
            try {
                const invoke = this._shellDownloadInvoke();
                const mirror = this._resolveMirror?.(this._readDefaultMirrorId());
                const catalogUrl = mirror?.omtnCatalog || this._officialChannelBase('omtn') + '/metainfo.json';
                const meta = await invoke('installer_metainfo_verify', { metainfoUrl: catalogUrl });
                const key = 'omtn-android-v' + meta.project_version + '.apk';
                if (!meta.project_version || !meta.binaries?.some(entry => entry.key === key)) {
                    this._setVersionStatus(status, { text: this.t('version_omtn_check_no_artifact') });
                    this._renderVersionDownloadsNote(overlay, this.tHtml('download_not_available'));
                    return;
                }
                const cmp = this._compareVersions(meta.project_version, current);
                const newer = cmp > 0;
                if (newer) {
                    this._renderVersionDownloadCard(overlay, {
                        platform: 'android', titleKey: 'download_platform_android', available: true,
                        binaryKey: key, version: meta.project_version, url: this._downloadBinaryUrl(key),
                        catalogUrl,
                    }, 'update_available');
                } else {
                    this._hideVersionDownloads(overlay);
                }
                this._setVersionStatus(status, newer ? {
                    text: this.t('version_update_available', { version: meta.project_version }),
                    actionLabel: this.t('version_omtn_update_download'),
                    changelog: meta.changelog || null,
                    changelogVersion: meta.project_version || '',
                    onAction: () => this._focusVersionDownloadCard(overlay),
                } : { text: this.t('version_update_up_to_date') });
            } catch (error) {
                const message = error?.message || String(error);
                this._setVersionStatus(status, { text: this.t('version_omtn_check_failed', { message }), error: true });
                this._hideVersionDownloads(overlay);
            }
            return;
        }
        const platform = this._shellPlatform();
        if (!platform) return;
        const bridgeInvoke = this._omtnUpdateBridge?.() || null;
        if (bridgeInvoke) {
            await this._omtnBridgeCheck(overlay, status, bridgeInvoke, platform);
            return;
        }
        this._setVersionStatus(status, { text: this.t('version_update_checking') });
        try {
            const cards = this._buildDownloadCards(await this._fetchDownloadMetainfo());
            const card = cards.find((entry) => entry.platform === platform);
            if (!card || !card.available || !card.version) {
                this._setVersionStatus(status, { text: this.t('version_omtn_check_no_artifact') });
                return;
            }
            if (this._compareVersions(card.version, current) > 0) {
                this._setVersionStatus(status, {
                    text: this.t('version_update_available', { version: card.version }),
                    actionLabel: this.t('version_omtn_update_download'),
                    onAction: () => this._focusVersionDownloadCard(overlay),
                });
                return;
            }
            this._setVersionStatus(status, { text: this.t('version_update_up_to_date') });
        } catch (error) {
            this._setVersionStatus(status, {
                text: this.t('version_omtn_check_failed', { message: error && error.message ? error.message : String(error) }),
                error: true,
            });
        }
    }

    // Catalog platform key ('macos/arm64') → the card platform the popup
    // renders ('macos'); anything without a card mapping (linux) is ''.
    _cardPlatformForArtifact(platformKey) {
        const key = String(platformKey || '');
        if (key.startsWith('macos/')) return 'macos';
        if (key.startsWith('windows/')) return 'windows';
        return '';
    }

    _downloadTitleKey(cardPlatform) {
        if (cardPlatform === 'macos') return 'download_platform_macos';
        if (cardPlatform === 'android') return 'download_platform_android';
        return 'download_platform_windows';
    }

    // The downloads section below already carries this platform's card with
    // the native pipeline wired — reuse its link instead of a separate
    // modal. It may still be loading, so wait briefly for the anchor; if
    // loading finishes without one (no artifact), scroll to the section so
    // the note is visible instead of silently doing nothing.
    _focusVersionDownloadCard(overlay) {
        const host = overlay.querySelector('[data-version-downloads]');
        const link = overlay.querySelector('[data-download-link]');
        if (link) {
            link.click();
            return;
        }
        const startedAt = Date.now();
        const timer = setInterval(() => {
            const ready = overlay.querySelector('[data-download-link]');
            if (ready) {
                clearInterval(timer);
                ready.click();
            } else if (!overlay.isConnected || Date.now() - startedAt > 8000) {
                clearInterval(timer);
                if (host && overlay.isConnected) host.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
            }
        }, 120);
    }

    // Bridge path (desktop shell): one omtn_update_check_now call feeds
    // BOTH the version status line and the download card below — the card
    // renders from the verified catalog's platform artifact and the page
    // fetches nothing.
    async _omtnBridgeCheck(overlay, status, invoke, platform) {
        this._setVersionStatus(status, { text: this.t('version_update_checking') });
        let check = null;
        try {
            check = await invoke('omtn_update_check_now');
        } catch (error) {
            const message = error && error.message ? error.message : String(error);
            this._setVersionStatus(status, {
                text: this.t('version_omtn_check_failed', { message }),
                error: true,
            });
            this._renderVersionDownloadsNote(overlay, this.tHtml('download_load_failed', { message }));
            return;
        }
        const state = String((check && check.state) || '');
        const artifact = check && check.platform_artifact;
        const cardPlatform = artifact ? this._cardPlatformForArtifact(artifact.platform) : '';
        const hasCard = !!(artifact && cardPlatform === platform && artifact.url);
        if (state === 'update_available') {
            this._setVersionStatus(status, {
                text: this.t('version_update_available', { version: (check && check.latest_version) || '' }),
                actionLabel: hasCard ? this.t('version_omtn_update_download') : '',
                changelog: (check && check.changelog) || null,
                changelogVersion: (check && check.latest_version) || '',
                onAction: hasCard ? () => this._focusVersionDownloadCard(overlay) : null,
            });
            if (hasCard) {
                this._renderVersionDownloadCard(overlay, {
                    platform: cardPlatform,
                    titleKey: this._downloadTitleKey(cardPlatform),
                    available: true,
                    binaryKey: artifact.key || '',
                    version: artifact.version || (check && check.latest_version) || '',
                    generatedAt: artifact.generated_at || '',
                    generatedAtLabel: this._formatDownloadGeneratedAt(artifact.generated_at || ''),
                    url: artifact.url,
                    catalogUrl: (check && check.catalog_url) || '',
                }, 'update_available');
                return;
            }
        } else {
            this._setVersionStatus(status, { text: this.t('version_update_up_to_date') });
            this._hideVersionDownloads(overlay);
            return;
        }
        // A missing platform_artifact means two different things and only
        // the shell version tells them apart: shells since 4.2.6 report the
        // artifact and omit it exactly when the catalog lists none for this
        // platform, while pre-4.2.6 shells predate the field entirely —
        // their check simply cannot carry download-card data however
        // complete the channel is (2026-09-21: a 4.2.5 desktop on the Gitee
        // channel rendered "no build for this platform" next to a perfectly
        // real 4.2.10 update verdict). Blaming the channel for an old shell
        // is a lie; say what is actually wrong and where to get the build.
        const shellVersion = String((check && check.current_version)
            || (this._shellInfo && this._shellInfo.omtn_version) || '').trim();
        if (!artifact && shellVersion && this._compareVersions(shellVersion, '4.2.6') < 0) {
            const legacyUrl = window.__omtShellBridge?.validateExternalUrl?.(check?.download_url);
            const note = this.tHtml('version_omtn_check_legacy');
            this._renderVersionDownloadsNote(overlay, legacyUrl
                ? `${note} <a href="${this.escAttr(legacyUrl)}"
                        target="_blank" rel="noopener"
                        style="color:var(--omt-accent,inherit)">${this.tHtml('version_omtn_check_legacy_link')}</a>`
                : note);
            return;
        }
        this._renderVersionDownloadsNote(overlay, this.tHtml('version_omtn_check_no_artifact'));
    }

    async _omtnStoreBridgeCheck(overlay, status, invoke, storeKind) {
        this._setVersionStatus(status, { text: this.t('version_update_checking') });
        let check = null;
        try {
            check = await invoke('omtn_store_update_check');
        } catch (error) {
            const message = error && error.message ? error.message : String(error);
            this._setVersionStatus(status, {
                text: this.t('version_omtn_check_failed', { message }),
                error: true,
            });
            this._renderVersionStoreDownloadsNote(overlay, storeKind);
            return;
        }
        const resolvedStore = check && check.store ? String(check.store) : storeKind;
        const state = String((check && check.state) || '');
        const storeUrl = check && typeof check.store_url === 'string' && check.store_url.trim()
            ? check.store_url.trim()
            : this._omtnStoreUrl(resolvedStore);
        if (state === 'update_available') {
            this._setVersionStatus(status, {
                text: this.t('version_update_available', { version: (check && check.latest_version) || '' }),
                actionLabel: this._storeOpenLabel(resolvedStore),
                onAction: () => this._openStoreUrl(storeUrl),
            });
        } else if (state === 'store_absent') {
            this._setVersionStatus(status, { text: this._storeAbsentLabel(resolvedStore) });
        } else {
            this._setVersionStatus(status, { text: this.t('version_update_up_to_date') });
        }
        this._renderVersionStoreDownloadsNote(overlay, resolvedStore);
    }

    // iOS has no omtd artifact and no self-update path: a newer omtn is an
    // App Store release. Query the public iTunes lookup API for our bundle
    // and, when the store ships a newer version, deep-link the store page —
    // never an in-app download. resultCount=0 (TestFlight builds, regions
    // without the app) is its own honest state, NOT "up to date"; a failed
    // lookup (offline, API denial) renders as a failure for the same reason.
    async _iosAppStoreCheck(status, current) {
        this._setVersionStatus(status, { text: this.t('version_update_checking') });
        let result = null;
        let lookupFailed = false;
        try {
            const resp = await fetch(
                'https://itunes.apple.com/lookup?bundleId=com.ohmyterm.mobile',
                { cache: 'no-store' },
            );
            if (resp.ok) result = await resp.json();
            else lookupFailed = true;
        } catch (_) {
            lookupFailed = true;
        }
        if (lookupFailed) {
            this._setVersionStatus(status, {
                text: this.t('version_omtn_check_failed', { message: 'lookup unavailable' }),
                error: true,
            });
            return;
        }
        const app = result && Array.isArray(result.results) ? result.results[0] : null;
        if (!app || typeof app.version !== 'string' || !app.version.trim()) {
            this._setVersionStatus(status, { text: this.t('version_ios_store_absent') });
            return;
        }
        const storeVersion = app.version.trim();
        if (this._compareVersions(storeVersion, current) <= 0) {
            this._setVersionStatus(status, { text: this.t('version_update_up_to_date') });
            return;
        }
        this._setVersionStatus(status, {
            text: this.t('version_update_available', { version: storeVersion }),
            actionLabel: this.t('version_ios_store_open'),
            onAction: () => {
                const url = Number.isFinite(app.trackId)
                    ? 'https://apps.apple.com/app/id' + app.trackId
                    : this._omtnStoreUrl('app_store');
                this._openStoreUrl(url);
            },
        });
    }
