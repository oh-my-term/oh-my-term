// @vitest-environment jsdom
// 设置搜索（2026-09-27 用户裁决，feelime 方案移植）。钉住：
//   - 索引离屏渲染收割：走 _renderSettingsTabContent 唯一分发器（不建第二
//     份 tab 清单），行级条目带锚点，块级兜底在行命中时让位
//   - 匹配：小写子串（标题+说明+keywords 意图词），标题命中排前，上限 10
//   - 跳转：切 tab → 定位锚点 → 呼吸高亮类（2s 后摘除）；锚缺失落到首块；
//     离开确认被取消（settingsTab resolve undefined）时不定位
//   - 索引失效：语言切换（omt_lang 变化）触发重建
//   - network 页（独立 tab）的真实渲染器进得了索引（title+keywords）
//   - codex delta 复审补钉：并发构建去重；1.5s 未完成的 tab 当次结果不落
//     缓存；收割动了 identity 代际令牌且设置页开着 → 重放当前页（keep
//     MobileMenu）；块外嵌套字段（无类 div 里的 modal-field）进索引；查询
//     序号防旧查询晚归覆盖新查询
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const settingsSource = readSource('js/settings.js');
const downloadsSource = readSource('js/downloads.js');

function makeApp() {
    const app = new Function(`
        return new class {
            constructor() {
                this.escHtml = value => String(value).replace(/[&<>"]/g, c => ({
                    '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
                this.escAttr = this.escHtml;
                this.t = (key, vars = {}) => key + (Object.keys(vars || {}).length
                    ? ' ' + JSON.stringify(vars) : '');
                this.tHtml = this.t;
                this._deducedPrefix = () => '/omt';
            }
            ${settingsSource}
            ${downloadsSource}
        };
    `)();
    app.showToast = vi.fn();
    app.settingsTab = vi.fn(); // 跳转测试里替换为真调用的探针
    return app;
}

// 两个假 tab 覆盖收割逻辑（不拖 17 个真实渲染器进 jsdom；network 真渲染
// 器另有集成用例）。
function stubTabs(app) {
    app._settingsSearchTabs = ['alpha', 'network'];
    app._settingsSearchTabTitleKeys = () => ({ alpha: 'alpha_title_key', network: 'settings_network_tab' });
    app._renderSettingsTabContent = (tab, el) => {
        if (tab === 'alpha') {
            el.innerHTML = `
                <div class="settings-block" id="blockFonts">
                    <h4 class="settings-block-title">Font family</h4>
                    <p>Pick the terminal typeface.</p>
                    <div class="modal-field"><label for="fontSel">Family</label>
                        <select id="fontSel"></select></div>
                    <label class="settings-choice" data-keywords="字号 大小 size bigger"><input type="radio" id="fontSizeRadio"><strong>Font size</strong><small>12 - 20 px</small></label>
                </div>
                <div class="settings-block" id="blockWrap">
                    <h4 class="settings-block-title">Paragraph wrap</h4>
                    <p>Fold long rows by paragraphs.</p>
                </div>
                <div style="margin-bottom:24px">
                    <h4 class="settings-block-title">Change password</h4>
                    <div class="modal-field"><label for="settCurPassword">Current password</label>
                        <input id="settCurPassword" type="password"></div>
                </div>
                <section class="agent-settings-section">
                    <h4>Agent provider</h4>
                    <p class="agent-settings-section-description">API provider settings.</p>
                    <div class="agent-field"><label for="agentBaseUrl">Base URL</label>
                        <div class="agent-field-hint">Provider endpoint.</div></div>
                </section>
                <section class="agent-settings-section agent-enable-section">
                    <label class="st-toggle"><input type="checkbox" id="agentEnableToggle"><span>Enable agent</span></label>
                    <div class="agent-field-hint">Opt in to the experimental agent.</div>
                </section>
                <section class="agent-settings-section" id="settShortcutsInApp">
                    <div class="agent-settings-section-header"><h4>In-app shortcuts</h4></div>
                </section>`;
        } else {
            app._renderNetworkSettings(el);
        }
    };
}

const flush = () => new Promise((r) => setTimeout(r, 0));

describe('settings search', () => {
    let app;
    beforeEach(() => {
        document.body.innerHTML = '';
        localStorage.clear();
        app = makeApp();
        stubTabs(app);
        app._proxyBridge = () => null; // network 渲染器：纯浏览器无面板
    });

    it('离屏收割走唯一分发器；行级条目带锚点与意图词', async () => {
        const index = await app._settingsSearchBuild();
        const entries = index.entries;
        const fontRow = entries.find((e) => e.title === 'Font size');
        expect(fontRow).toBeTruthy();
        expect(fontRow.anchor).toBe('fontSizeRadio');
        expect(fontRow.keywords).toContain('字号');
        expect(fontRow.blockTitle).toBe('Font family');
        // 块级条目也在（无行命中时作兜底）
        const wrapBlock = entries.find((e) => e.title === 'Paragraph wrap' && !e.row);
        expect(wrapBlock).toBeTruthy();
        expect(wrapBlock.anchor).toBe('blockWrap');
        // 块外嵌套字段（无类 div 里的 modal-field——Security 密码字段的真实
        // 结构，:scope > 直接子级假设选不到）也进索引
        const pw = entries.find((e) => e.title === 'Current password');
        expect(pw).toBeTruthy();
        expect(pw.anchor).toBe('settCurPassword');
        // Agent 页的自有类名（section/field）也进索引（delta#6 P2：不加
        // 进来整个 tab 近乎搜不到）
        const agentBlock = entries.find((e) => e.title === 'Agent provider' && !e.row);
        expect(agentBlock).toBeTruthy();
        const agentRow = entries.find((e) => e.title === 'Base URL');
        expect(agentRow).toBeTruthy();
        expect(agentRow.desc).toContain('Provider endpoint');
        // 主开关（label.st-toggle + div.agent-field-hint，无 h4/p/agent-field）
        // 也能搜到且锚到开关本体（delta#7 P2）
        const enableRow = entries.find((e) => e.title === 'Enable agent');
        expect(enableRow).toBeTruthy();
        expect(enableRow.anchor).toBe('agentEnableToggle');
        // 搜索「agent」时无标题块（hint 作说明、与行共用开关锚）让位——
        // 不重复出现两条都指向开关的结果（delta#8 P3）
        const agentHits = await app._settingsSearchRun('agent');
        const enableHits = agentHits.filter((h) => h.anchor === 'agentEnableToggle');
        expect(enableHits.length).toBe(1);
        expect(enableHits[0].title).toBe('Enable agent');
        // 快捷键类 section 有 id，跳转锚得住（delta#7 P2）
        const scBlock = entries.find((e) => e.title === 'In-app shortcuts' && !e.row);
        expect(scBlock).toBeTruthy();
        expect(scBlock.anchor).toBe('settShortcutsInApp');
    });

    it('小写子串匹配标题/说明/意图词；标题命中排前；行命中让位块兜底', async () => {
        const hits = await app._settingsSearchRun('font size');
        expect(hits[0].title).toBe('Font size');
        // "font" 命中块级（Font family）也命中行级（Font size）——行让位块
        const fontHits = await app._settingsSearchRun('font');
        expect(fontHits.some((e) => e.title === 'Font size')).toBe(true);
        expect(fontHits.some((e) => e.title === 'Font family' && !e.row)).toBe(false);
        // 意图词（keywords）能搜到
        expect((await app._settingsSearchRun('字号'))[0]?.title).toBe('Font size');
        expect((await app._settingsSearchRun('WRAP'))[0]?.title).toBe('Paragraph wrap');
        // 空串 / 无命中
        expect(await app._settingsSearchRun('  ')).toEqual([]);
        expect(await app._settingsSearchRun('不存在项')).toEqual([]);
    });

    it('network 页真实渲染器进索引（纯浏览器：仅说明块+设备说明）', async () => {
        const hits = await app._settingsSearchRun('device');
        expect(hits.length).toBeGreaterThan(0);
        expect(hits[0].tab).toBe('network');
    });

    it('语言切换（omt_lang 变化）→ 索引重建', async () => {
        await app._settingsSearchBuild();
        const first = app._settingsSearchIndex;
        localStorage.setItem('omt_lang', 'zh');
        await app._settingsSearchRun('font');
        expect(app._settingsSearchIndex).not.toBe(first);
    });

    it('跳转：切 tab → 锚点滚动居中 + 呼吸类（2s 摘除）；锚缺失落首块', async () => {
        vi.useFakeTimers();
        try {
            const scrolled = [];
            Element.prototype.scrollIntoView = function () { scrolled.push(this); };
            document.body.innerHTML = '<div id="settingsContent"></div>';
            const content = document.getElementById('settingsContent');
            content.innerHTML = `
                <div class="settings-block" id="blockA">A</div>
                <div class="settings-block" id="blockFonts">F</div>`;
            const tabsSwitched = [];
            app.settingsTab = (tab) => tabsSwitched.push(tab);

            app._focusSettingsItem('alpha', 'blockFonts');
            expect(tabsSwitched).toEqual(['alpha']);
            await vi.advanceTimersByTimeAsync(50); // rAF + 类挂上
            expect(scrolled.length).toBeGreaterThan(0);
            expect(scrolled[scrolled.length - 1].id).toBe('blockFonts');
            expect(blockFonts().classList.contains('settings-search-flash')).toBe(true);
            await vi.advanceTimersByTimeAsync(2000);
            expect(blockFonts().classList.contains('settings-search-flash')).toBe(false);

            // 锚缺失 → 落到该 tab 第一个块
            scrolled.length = 0;
            app._focusSettingsItem('alpha', 'gone-anchor');
            await vi.advanceTimersByTimeAsync(50);
            expect(scrolled[scrolled.length - 1].id).toBe('blockA');
        } finally {
            vi.useRealTimers();
            delete Element.prototype.scrollIntoView;
        }
    });

    it('结果渲染：命中行带 tab 徽标与锚点；无命中显示空文案；空查询收起', async () => {
        const box = document.createElement('div');
        box.innerHTML = `
            <input class="settings-search-input">
            <div class="settings-search-results"></div>`;
        document.body.appendChild(box);
        const input = box.querySelector('input');
        const results = box.querySelector('.settings-search-results');

        input.value = 'size';
        await app._renderSettingsSearchResults(input, results);
        const btn = results.querySelector('button.settings-search-hit');
        expect(btn).toBeTruthy();
        expect(btn.getAttribute('data-tab')).toBe('alpha');
        expect(btn.getAttribute('data-anchor')).toBe('fontSizeRadio');
        expect(btn.querySelector('.settings-search-hit-tab').textContent)
            .toBe('alpha_title_key');
        expect(btn.querySelector('strong').textContent).toBe('Font size');

        input.value = '不存在';
        await app._renderSettingsSearchResults(input, results);
        expect(results.querySelector('.settings-search-empty').textContent)
            .toBe('settings_search_no_results');

        input.value = '';
        await app._renderSettingsSearchResults(input, results);
        expect(results.hidden).toBe(true);
        expect(results.children.length).toBe(0);
    });

    it('并发构建去重：索引未就绪时两次调用共享同一次构建', async () => {
        let renders = 0;
        const inner = app._renderSettingsTabContent;
        app._renderSettingsTabContent = (tab, el) => { renders += 1; return inner(tab, el); };
        const [a, b] = await Promise.all([app._settingsSearchBuild(), app._settingsSearchBuild()]);
        expect(a).toBe(b);
        expect(renders).toBe(app._settingsSearchTabs.length);
    });

    it('1.5s 未完成的 tab：当次结果可用但索引不缓存，下次搜索重建', async () => {
        const inner = app._renderSettingsTabContent;
        // alpha 返回永不 settle 的渲染——race 1.5s 后放弃该 tab
        app._renderSettingsTabContent = (tab, el) => tab === 'alpha'
            ? new Promise(() => { el.innerHTML = '<div class="settings-block" id="slowBlock"><h4>Slow</h4></div>'; })
            : inner(tab, el);
        vi.useFakeTimers();
        try {
            const job = app._settingsSearchBuild();
            const advance = vi.advanceTimersByTimeAsync(1600);
            const index = await Promise.race([job, advance.then(() => job)]);
            await job;
            expect(index.entries.some((e) => e.title === 'Slow')).toBe(true);
            expect(app._settingsSearchIndex).toBe(null); // 半成品不落缓存
        } finally {
            vi.useRealTimers();
            app._renderSettingsTabContent = inner;
        }
        // 下次搜索重建（恢复同步渲染器），这次落缓存
        app._settingsSearchIndex = null;
        await app._settingsSearchRun('font');
        expect(app._settingsSearchIndex).not.toBe(null);
    });

    it('收割动了 identity 代际令牌且设置页开着 → 重放当前页（keepMobileMenu）', async () => {
        document.body.innerHTML = '<div id="settingsContent"></div>';
        app._settingsTab = 'alpha';
        app._identityRenderToken = 3;
        const inner = app._renderSettingsTabContent;
        app._renderSettingsTabContent = (tab, el) => {
            // identity 类渲染器的行为：渲染时自增全局代际
            app._identityRenderToken = (app._identityRenderToken || 0) + 1;
            return inner(tab, el);
        };
        const calls = [];
        app.settingsTab = (...args) => { calls.push(args); return true; };
        await app._settingsSearchBuild();
        expect(calls.length).toBe(1);
        expect(calls[0][0]).toBe('alpha');
        expect(calls[0][3]).toBe(true); // keepMobileMenu：别把移动菜单收掉
        // 令牌不回退（单调前进），重放由 settingsTab 自己再自增
        expect(app._identityRenderToken).toBeGreaterThan(3);
    });

    it('收割没动令牌（或设置页关着）→ 不重放', async () => {
        await app._settingsSearchBuild();
        expect(app.settingsTab).not.toHaveBeenCalled();
    });

    it('当前页有未保存输入 → 跳过重放（丢输入不可恢复，断块可切页自愈）', async () => {
        document.body.innerHTML = '<div id="settingsContent"></div>';
        app._settingsTab = 'alpha';
        app._identityRenderToken = 3;
        const inner = app._renderSettingsTabContent;
        app._renderSettingsTabContent = (tab, el) => {
            app._identityRenderToken = (app._identityRenderToken || 0) + 1;
            return inner(tab, el);
        };
        const calls = [];
        app.settingsTab = (...args) => { calls.push(args); return true; };
        app._settingsHasUnsavedChanges = () => true; // 表单 dirty
        await app._settingsSearchBuild();
        expect(calls.length).toBe(0);
    });

    it('settingsTab 契约：异步渲染途中切页 → resolve false（不得在新页定位）', async () => {
        document.body.innerHTML = '<div id="settingsContent"></div>'
            + '<div id="settingsNav"></div><div id="settingsMobileMenu"></div>';
        delete app.settingsTab; // 恢复原型上的真实现（makeApp 里被 vi.fn() 覆盖）
        app._shellInfo = {}; // 非 mobile shell，agent tab 不回落
        let slowResolve;
        const inner = app._renderSettingsTabContent;
        app._renderSettingsTabContent = (tab, el) => {
            if (tab === 'alpha') return new Promise((r) => { slowResolve = r; });
            return inner(tab, el);
        };
        const p1 = app.settingsTab('alpha');
        const p2 = app.settingsTab('network'); // 慢渲染途中切走（代际推进）
        slowResolve?.();
        expect(await p1).toBe(false); // 旧页渲染完成但已不是当前页
        expect(await p2).toBe(true);  // 新页正常落定
    });

    it('Escape 清空推进查询序号：在途旧查询晚归不回填结果', async () => {
        const box = document.createElement('div');
        box.innerHTML = '<input class="settings-search-input"><div class="settings-search-results"></div>';
        document.body.appendChild(box);
        const input = box.querySelector('input');
        const results = box.querySelector('.settings-search-results');
        await app._settingsSearchBuild();
        const realRun = app._settingsSearchRun.bind(app);
        let gate = () => {};
        const gated = new Promise((r) => { gate = r; });
        app._settingsSearchRun = async (q) => { if (q === 'font') await gated; return realRun(q); };
        input.value = 'font';
        const slow = app._renderSettingsSearchResults(input, results);
        input.value = '';
        app._settingsSearchClear(input, results); // Escape 清空
        gate();
        await slow;
        expect(results.hidden).toBe(true); // 清空态保持，旧查询不回填
        expect(results.children.length).toBe(0);
        app._settingsSearchRun = realRun;
    });

    it('dirty 判定前置：收割把检测函数改坏也不影响跳过重放的决策', async () => {
        document.body.innerHTML = '<div id="settingsContent"></div>';
        app._settingsTab = 'alpha';
        app._identityRenderToken = 3;
        app._settingsHasUnsavedChanges = () => true; // 收割前 dirty
        const inner = app._renderSettingsTabContent;
        app._renderSettingsTabContent = (tab, el) => {
            app._identityRenderToken = (app._identityRenderToken || 0) + 1;
            // 渲染中途把检测改坏（colors 类渲染器无守卫时的行为）
            app._settingsHasUnsavedChanges = () => false;
            return inner(tab, el);
        };
        const calls = [];
        app.settingsTab = (...args) => { calls.push(args); return true; };
        await app._settingsSearchBuild();
        expect(calls.length).toBe(0); // 用前置快照，污染不影响
    });

    it('双搜索框序号隔离：点开一个框不废另一个框的在途查询', async () => {
        const mk = () => {
            const box = document.createElement('div');
            box.setAttribute('data-settings-search', '');
            box.innerHTML = '<input class="settings-search-input"><div class="settings-search-results"></div>';
            document.body.appendChild(box);
            return { box, input: box.querySelector('input'), results: box.querySelector('.settings-search-results') };
        };
        const a = mk();
        const b = mk();
        app._bindSettingsSearch();
        await app._settingsSearchBuild();
        const realRun = app._settingsSearchRun.bind(app);
        let gate = () => {};
        const gated = new Promise((r) => { gate = r; });
        app._settingsSearchRun = async (q) => { if (q === 'font') await gated; return realRun(q); };
        a.input.value = 'font';
        const slow = a.input.dispatchEvent(new Event('input')) && app._renderSettingsSearchResults(a.input, a.results);
        // 用户点击另一个搜索框：b 的 focus 查询 + a 的 outside-click 只收 a？——
        // 修正场景：点击 b.input，a 的 outside handler collapse(a.results)（bump a 的序号）
        // 在 codex 的反例里误废的是「被点击框」的在途查询（全局序号）；
        // 隔离后各管各的。此处直接验证 collapse(b) 不影响 a 的在途渲染。
        app._settingsSearchCollapse(b.results);
        gate();
        await slow;
        expect(a.results.hidden).toBe(false); // a 的查询照常出结果
        expect(a.results.querySelectorAll('.settings-search-hit').length).toBeGreaterThan(0);
        app._settingsSearchRun = realRun;
    });

    it('移动菜单 focusout：初始焦点搜索框；去向 trigger 不抢先关；整体离开收起', () => {
        document.body.innerHTML = `
            <button id="settingsMobileTrigger"></button>
            <div id="settingsMobileMenu" hidden><div class="settings-search-mobile"><input class="settings-search-input"></div>
                <button data-tab="alpha">A</button></div>`;
        app.toggleSettingsMobileMenu();
        const menu = document.getElementById('settingsMobileMenu');
        const trigger = document.getElementById('settingsMobileTrigger');
        expect(menu.hasAttribute('hidden')).toBe(false);
        // 初始焦点给搜索框（正向 Tab 可达性的根修）
        expect(document.activeElement?.className).toContain('settings-search-input');
        // 焦点去向是 trigger：不抢先关（点击 trigger 的开/关交给 click）
        menu.dispatchEvent(new FocusEvent('focusout', { relatedTarget: trigger }));
        expect(menu.hasAttribute('hidden')).toBe(false);
        // 焦点从 trigger 整体离开（Tab 停在 trigger 再走）：兜底收起
        trigger.dispatchEvent(new FocusEvent('focusout', { relatedTarget: document.body }));
        expect(menu.hasAttribute('hidden')).toBe(true);
    });

    it('收割期间变 dirty：重放前二次检查兜住（不丢新输入）', async () => {
        document.body.innerHTML = '<div id="settingsContent"></div>';
        app._settingsTab = 'alpha';
        app._identityRenderToken = 3;
        app._settingsHasUnsavedChanges = () => false; // 快照时干净
        const inner = app._renderSettingsTabContent;
        app._renderSettingsTabContent = (tab, el) => {
            app._identityRenderToken = (app._identityRenderToken || 0) + 1;
            app._settingsHasUnsavedChanges = () => true; // 收割中用户开始输入
            return inner(tab, el);
        };
        const calls = [];
        app.settingsTab = (...args) => { calls.push(args); return true; };
        await app._settingsSearchBuild();
        expect(calls.length).toBe(0); // 二次检查兜住，不重放
    });

    it('移动菜单 Arrow 导航不混入搜索结果按钮', () => {
        document.body.innerHTML = `
            <button id="settingsMobileTrigger"></button>
            <div id="settingsMobileMenu" hidden>
                <div class="settings-search settings-search-mobile"><input class="settings-search-input">
                    <div class="settings-search-results">
                        <button type="button" data-tab="terminal">hit terminal</button></div></div>
                <button data-tab="alpha">A</button>
                <button data-tab="network">N</button>
            </div>`;
        app.toggleSettingsMobileMenu();
        const menu = document.getElementById('settingsMobileMenu');
        menu.querySelector('button[data-tab="alpha"]').focus();
        menu.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
        // 从 alpha 到 network，而不是跳进搜索结果的 terminal
        expect(document.activeElement.dataset.tab).toBe('network');
        menu.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
        expect(document.activeElement.dataset.tab).toBe('alpha'); // 环回
    });

    it('跳转取消路径：settingsTab resolve undefined（离开确认被取消）→ 不定位', async () => {
        vi.useFakeTimers();
        try {
            const scrolled = [];
            Element.prototype.scrollIntoView = function () { scrolled.push(this); };
            document.body.innerHTML = '<div id="settingsContent"><div class="settings-block" id="b1">A</div></div>';
            app.settingsTab = () => Promise.resolve(undefined);
            await app._focusSettingsItem('alpha', 'b1');
            await vi.advanceTimersByTimeAsync(50);
            expect(scrolled.length).toBe(0);

            app.settingsTab = () => Promise.resolve(true);
            await app._focusSettingsItem('alpha', 'b1');
            await vi.advanceTimersByTimeAsync(50);
            expect(scrolled.length).toBe(1);
        } finally {
            vi.useRealTimers();
            delete Element.prototype.scrollIntoView;
        }
    });

    it('查询序号防乱序：慢的旧查询晚归不覆盖新查询', async () => {
        const box = document.createElement('div');
        box.innerHTML = '<input class="settings-search-input"><div class="settings-search-results"></div>';
        document.body.appendChild(box);
        const input = box.querySelector('input');
        const results = box.querySelector('.settings-search-results');
        await app._settingsSearchBuild(); // 索引就绪，避开构建耗时差

        const realRun = app._settingsSearchRun.bind(app);
        let gate = () => {};
        const gated = new Promise((r) => { gate = r; });
        app._settingsSearchRun = async (q) => {
            if (q === 'font') await gated; // 旧查询挂起
            return realRun(q);
        };
        const slow = app._renderSettingsSearchResults(input, results);
        input.value = 'wrap';
        const fast = app._renderSettingsSearchResults(input, results);
        await fast;
        expect(results.querySelectorAll('.settings-search-hit').length).toBeGreaterThan(0);
        expect(results.querySelector('strong').textContent).toBe('Paragraph wrap');
        gate();
        await slow;
        // 旧查询晚归：仍是新查询的结果，不被覆盖回 font
        expect(results.querySelector('strong').textContent).toBe('Paragraph wrap');
        app._settingsSearchRun = realRun;
    });

    function blockFonts() {
        return document.getElementById('blockFonts');
    }
});
