// @vitest-environment jsdom
// #3 三档 P2：「网络」页（原「来源与更新」页内的代理面板，2026-09-27 迁独立页）。钉住：contract 7 门控（§0a-8——
// 旧壳整块隐藏、不 invoke 新命令）、三档 radio 与 custom URL 回显、URL
// 前缀预检（对齐 proxy_policy 的 resolveDeviceProxy）、proxy_config_set
// 参数（非 custom 档 url=''）、restart_required 提示、webview_policy=
// system 的矩阵文案、「检查生效状态」的 egress 文案。构造方式对齐
// proxy_policy.test.js：mock invoke + 预置 localStorage。
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const settingsSource = readFileSync(join(__dirname, '..', 'settings.js'), 'utf8');
const downloadsSource = readFileSync(join(__dirname, '..', 'downloads.js'), 'utf8');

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
    return app;
}

// proxy_config_get/set 共用的 ProxyConfigView 形状（omtn proxy_tunnels）。
const VIEW = (over = {}) => ({
    mode: 'system', url: '', webview_policy: 'forced',
    restart_required: false, egress_active: false, ...over,
});

function mountShell(app, { contractVersion = 7, view, setError } = {}) {
    app._shellInfo = {
        desktop_shell: true, mobile_shell: false, local_assets: true,
        omtn_update_check: true, contract_version: contractVersion,
    };
    const calls = [];
    window.__omtShellBridge = {
        readShellInfo: () => app._shellInfo,
        invokeCommand: () => async (cmd, payload) => {
            calls.push([cmd, payload]);
            if (cmd === 'proxy_config_get') return view;
            if (cmd === 'proxy_config_set') {
                if (setError) throw new Error(setError);
                return view;
            }
            return {};
        },
    };
    return calls;
}

let app;
// 可变的 view：一次 mount，多次断言（保存前后 egress 变化等）。
let currentView;

function renderInstall() {
    const el = document.createElement('div');
    el.innerHTML = '<div id="content"></div>';
    document.body.appendChild(el);
    // 网络页独立后（2026-09-27 用户裁决）代理面板挂在 network tab
    app._renderNetworkSettings(document.getElementById('content'));
}

const flush = () => new Promise((r) => setTimeout(r, 0));
const radio = (value) => document.querySelector(`input[name="omtProxyMode"][value="${value}"]`);
const status = () => document.querySelector('[data-proxy-status]');
const saveViaAct = () => app._dataActSettings().click['proxy-save']
    (document.querySelector('[data-act="proxy-save"]'));

beforeEach(() => {
    document.body.innerHTML = '';
    localStorage.clear();
    // 有默认镜像 → _maybePromptChannelChoice 不弹选择框。
    localStorage.setItem('omt_default_mirror', 'builtin:github');
    delete window.__omtShellBridge;
    delete window.__omtProxyPolicy;
    app = makeApp();
    currentView = VIEW();
});

describe('contract 门控（§0a-8：旧壳整块隐藏，不 invoke 新命令）', () => {
    it('contract 6 或纯浏览器 → 无面板，也不发 proxy_config_get', async () => {
        for (const contractVersion of [0, 6]) {
            document.body.innerHTML = '';
            const calls = mountShell(app, { contractVersion });
            renderInstall();
            expect(document.getElementById('settingsProxyBlock')).toBeNull();
            await flush();
            expect(calls.filter(([cmd]) => cmd.startsWith('proxy_config'))).toEqual([]);
        }
        // 纯浏览器（无 shell bridge）同样不渲染
        document.body.innerHTML = '';
        renderInstall();
        expect(document.getElementById('settingsProxyBlock')).toBeNull();
    });

    it('contract 7 但命令被拒 → 整块移除（不展示会撒谎的表单）', async () => {
        mountShell(app, { view: null }); // handler 对 get 返回 null → 后续 paint 不崩
        window.__omtShellBridge.invokeCommand = () => async () => { throw new Error('no such command'); };
        renderInstall();
        expect(document.getElementById('settingsProxyBlock')).toBeTruthy();
        await flush();
        expect(document.getElementById('settingsProxyBlock')).toBeNull();
    });
});

describe('渲染与进面板回显', () => {
    it('三档 radio 齐全；进面板读一次 proxy_config_get 回显当前档与 URL', async () => {
        mountShell(app, { view: currentView = VIEW({ mode: 'custom', url: 'socks5://h:1080', egress_active: true }) });
        renderInstall();
        await flush();
        expect(radio('system')).toBeTruthy();
        expect(radio('none')).toBeTruthy();
        expect(radio('custom')).toBeTruthy();
        expect(radio('custom').checked).toBe(true);
        const field = document.querySelector('[data-proxy-url-field]');
        expect(field.style.display).toBe('');
        expect(document.getElementById('settProxyUrl').value).toBe('socks5://h:1080');
        expect(status().textContent).toContain('settings_proxy_egress_active');
    });

    it('非 custom 档回显：radio 选中但 URL 输入隐藏', async () => {
        mountShell(app, { view: currentView = VIEW({ mode: 'none' }) });
        renderInstall();
        await flush();
        expect(radio('none').checked).toBe(true);
        expect(document.querySelector('[data-proxy-url-field]').style.display).toBe('none');
    });
});

describe('三档切换与 URL 前缀预检', () => {
    it('切到 custom 展开 URL 输入，切回 system 收起', async () => {
        mountShell(app, { view: currentView });
        renderInstall();
        await flush();
        radio('custom').checked = true;
        radio('custom').dispatchEvent(new Event('change', { bubbles: true }));
        expect(document.querySelector('[data-proxy-url-field]').style.display).toBe('');
        radio('system').checked = true;
        radio('system').dispatchEvent(new Event('change', { bubbles: true }));
        expect(document.querySelector('[data-proxy-url-field]').style.display).toBe('none');
    });

    it('坏前缀（https 代理 / 非法串 / 空）不 invoke，状态行报 URL 无效', async () => {
        const calls = mountShell(app, { view: currentView });
        renderInstall();
        await flush();
        for (const bad of ['https://proxy:443', 'ftp://h:1', '   ', 'http://', 'socks5://']) {
            radio('custom').checked = true;
            radio('custom').dispatchEvent(new Event('change', { bubbles: true }));
            document.getElementById('settProxyUrl').value = bad;
            await saveViaAct();
            expect(calls.filter(([cmd]) => cmd === 'proxy_config_set')).toEqual([]);
            expect(status().textContent).toContain('settings_proxy_url_invalid');
            expect(status().classList.contains('error')).toBe(true);
        }
    });
});

describe('保存参数与返回 view', () => {
    it('非 custom 档：url 传空串', async () => {
        const calls = mountShell(app, { view: currentView });
        renderInstall();
        await flush();
        radio('none').checked = true;
        await saveViaAct();
        expect(calls.find(([cmd]) => cmd === 'proxy_config_set'))
            .toEqual(['proxy_config_set', { mode: 'none', url: '' }]);
        expect(status().textContent).toContain('settings_proxy_saved');
    });

    it('custom 档：传 trim 后的 URL；成功后刷新 P2P gate 的全局快照', async () => {
        const calls = mountShell(app, { view: currentView = VIEW({ mode: 'custom' }) });
        const refresh = vi.fn(async () => true);
        window.__omtProxyPolicy = { refreshGlobalProxy: refresh };
        renderInstall();
        await flush();
        radio('custom').checked = true;
        radio('custom').dispatchEvent(new Event('change', { bubbles: true }));
        document.getElementById('settProxyUrl').value = '  http://p.lan:3128  ';
        await saveViaAct();
        expect(calls.find(([cmd]) => cmd === 'proxy_config_set'))
            .toEqual(['proxy_config_set', { mode: 'custom', url: 'http://p.lan:3128' }]);
        expect(refresh).toHaveBeenCalledTimes(1);
    });

    it('TAB 夹在 HTTP 简写分隔符之间：页面原样提交，由壳拒绝（r3-l）', async () => {
        // 评审 omtn-p3d-r9：WHATWG 会先删 TAB 再认 authority，壳无法把解析器
        // 看到的凭据映射回原串时会拒绝。页面只做前缀预检，不得在这里改写
        // 字节——把原串如实交给壳，错误按 endpoint invalid 显示。
        const calls = mountShell(app, {
            view: currentView = VIEW({ mode: 'custom' }),
            setError: 'proxy endpoint invalid: the URL carries credentials that cannot be read back from the original bytes',
        });
        renderInstall();
        await flush();
        radio('custom').checked = true;
        radio('custom').dispatchEvent(new Event('change', { bubbles: true }));
        for (const raw of [
            'http://\\\t/demo:sample=@proxy.invalid',
            'http://\\\t/***:@proxy.invalid',
        ]) {
            document.getElementById('settProxyUrl').value = raw;
            await saveViaAct();
            expect(calls.filter(([cmd]) => cmd === 'proxy_config_set').at(-1))
                .toEqual(['proxy_config_set', { mode: 'custom', url: raw }]);
            expect(status().textContent).toContain('settings_proxy_endpoint_invalid');
            expect(status().textContent).not.toContain('settings_proxy_save_failed');
        }
    });

    it('restart_required=true → 显著的重启提示；false → 隐藏', async () => {
        mountShell(app, { view: currentView = VIEW({ mode: 'custom', url: 'socks5://***@h:1080', restart_required: true }) });
        renderInstall();
        await flush();
        document.getElementById('settProxyUrl').value = 'socks5://h:1080';
        await saveViaAct();
        const note = document.querySelector('[data-proxy-restart]');
        expect(note.style.display).toBe('block');
        expect(note.getAttribute('role')).toBe('alert');
        expect(note.textContent).toContain('settings_proxy_restart_note');

        currentView.restart_required = false;
        await saveViaAct();
        expect(note.style.display).toBe('none');
        // get 恒报 restart_required=false（那是保存时的差量）——「检查」
        // 不得顺手清掉仍待重启的提示
        currentView.restart_required = true;
        await saveViaAct();
        expect(note.style.display).toBe('block');
        currentView.restart_required = false;
        app._dataActSettings().click['proxy-check']
            (document.querySelector('[data-act="proxy-check"]'));
        await flush();
        expect(note.style.display).toBe('block');
    });

    it('needs_reentry=true → 重填提示；false 或缺字段（旧壳）→ 隐藏', async () => {
        mountShell(app, { view: currentView = VIEW({ mode: 'custom', url: 'http://***@proxy.lan', needs_reentry: true }) });
        renderInstall();
        await flush();
        const note = document.querySelector('[data-proxy-reentry]');
        expect(note.style.display).toBe('block');
        expect(note.getAttribute('role')).toBe('alert');
        expect(note.textContent).toContain('settings_proxy_needs_reentry');
        // 重新保存一个可用地址后壳报 false → 提示消失
        document.getElementById('settProxyUrl').value = 'http://p.lan:3128';
        currentView.needs_reentry = false;
        await saveViaAct();
        expect(note.style.display).toBe('none');
        // 旧壳没有这个字段：undefined 不得当成 true
        app._paintProxyResult(VIEW({ mode: 'custom' }));
        expect(note.style.display).toBe('none');
    });

    it('webview_policy=system 且档位 custom → 矩阵文案；forced 或非 custom → 不显示', async () => {
        mountShell(app, { view: currentView = VIEW({ mode: 'custom', url: 'socks5://***@h:1080', webview_policy: 'system' }) });
        renderInstall();
        await flush();
        document.getElementById('settProxyUrl').value = 'socks5://h:1080';
        await saveViaAct();
        const note = document.querySelector('[data-proxy-webview]');
        expect(note.style.display).toBe('block');
        expect(note.textContent).toContain('settings_proxy_webview_system_note');

        currentView.webview_policy = 'forced';
        await saveViaAct();
        expect(note.style.display).toBe('none');
        currentView.webview_policy = 'system';
        currentView.mode = 'none';
        await saveViaAct();
        expect(note.style.display).toBe('none');
    });

    it('保存失败按前缀分类：校验错误给 URL 文案，其余原样透出', async () => {
        let errorText = 'custom proxy needs a valid http:// or socks5:// URL: ***';
        mountShell(app, { view: currentView, setError: errorText });
        renderInstall();
        await flush();
        radio('custom').checked = true;
        document.getElementById('settProxyUrl').value = 'socks5://ok:1080';
        await saveViaAct();
        expect(status().textContent).toContain('settings_proxy_url_invalid');

        errorText = 'boom';
        window.__omtShellBridge.invokeCommand = () => async (cmd) => {
            if (cmd === 'proxy_config_set') throw new Error('boom');
            return currentView;
        };
        await saveViaAct();
        expect(status().textContent).toContain('settings_proxy_save_failed');
        expect(status().textContent).toContain('boom');
        expect(status().classList.contains('error')).toBe(true);
    });
});

describe('检查生效状态', () => {
    it('egress_active 语义 = 是否有代理在生效', async () => {
        mountShell(app, { view: currentView = VIEW({ egress_active: true }) });
        renderInstall();
        await flush();
        app._dataActSettings().click['proxy-check']
            (document.querySelector('[data-act="proxy-check"]'));
        await flush();
        expect(status().textContent).toContain('settings_proxy_egress_active');
        expect(status().classList.contains('error')).toBe(false);

        currentView.egress_active = false;
        app._dataActSettings().click['proxy-check']
            (document.querySelector('[data-act="proxy-check"]'));
        await flush();
        expect(status().textContent).toContain('settings_proxy_egress_inactive');
    });

    it('检查失败 → 错误文案带原始信息', async () => {
        mountShell(app, { view: currentView });
        renderInstall();
        await flush();
        window.__omtShellBridge.invokeCommand = () => async () => { throw new Error('rpc down'); };
        app._dataActSettings().click['proxy-check']
            (document.querySelector('[data-act="proxy-check"]'));
        await flush();
        expect(status().textContent).toContain('settings_proxy_check_failed');
        expect(status().textContent).toContain('rpc down');
    });
});

// issue #16 W9-04：桌面壳只把代理地址里的账号密码留在内存，不写进配置文件。
// proxy_config_get 回显时用 `***@` 占位；页面原样交回（壳沿用自己留着的那份）；
// 壳新增的一种拒绝（占位地址但壳手里已没有账号密码）要有翻译过的提示。
describe('账号密码只留在内存（issue #16 W9-04）', () => {
    it('地址框下方写明：账号密码只在运行期间保留，重启后要重填', async () => {
        // r2：桌面新壳报告 credential_storage:'memory'——只有这个值才允许
        // 显示「只留内存」的承诺（其余壳见下方 r2 的小节）。
        mountShell(app, { view: currentView = VIEW({ credential_storage: 'memory' }) });
        renderInstall();
        await flush();
        const hints = [...document.querySelectorAll('[data-proxy-url-field] .omta-update-hint')]
            .map((el) => el.textContent);
        expect(hints).toContain('settings_proxy_credentials_hint');
        // The pre-existing hint stays.
        expect(hints).toContain('settings_proxy_url_hint');
    });

    it('回显的 ***@ 占位地址原样交给壳——页面不掌握、也不拼回账号密码', async () => {
        const calls = mountShell(app, { view: currentView = VIEW({ mode: 'custom', url: 'http://***@proxy.lan:3128' }) });
        renderInstall();
        await flush();
        expect(document.getElementById('settProxyUrl').value).toBe('http://***@proxy.lan:3128');
        await saveViaAct();
        expect(calls.find(([cmd]) => cmd === 'proxy_config_set'))
            .toEqual(['proxy_config_set', { mode: 'custom', url: 'http://***@proxy.lan:3128' }]);
        expect(status().textContent).toContain('settings_proxy_saved');
    });

    it('壳说当前配置没有可用凭据 → 专门的提示，而不是带英文原文的「保存失败」', async () => {
        mountShell(app, {
            view: currentView = VIEW({ mode: 'custom' }),
            setError: 'proxy credentials unavailable: the current proxy configuration has no usable credentials — enter the username and password again if it needs them',
        });
        renderInstall();
        await flush();
        document.getElementById('settProxyUrl').value = 'http://***@proxy.lan:3128';
        await saveViaAct();
        expect(status().textContent).toContain('settings_proxy_credentials_missing');
        expect(status().textContent).not.toContain('proxy credentials unavailable');
        expect(status().classList.contains('error')).toBe(true);
    });

    it('Keep 回显对不上盘上配置 → 重新读取/重填提示，而不是「账号密码不在了」', async () => {
        mountShell(app, {
            view: currentView = VIEW({ mode: 'custom' }),
            setError: 'proxy credentials unverified: the current proxy address cannot keep the previous account — re-open Settings → Network, check the address, and enter the username and password again if it needs them',
        });
        renderInstall();
        await flush();
        radio('custom').checked = true;
        document.getElementById('settProxyUrl').value =
            'socks5://__omt_saved_credentials__@proxy.lan:1080';
        await saveViaAct();
        expect(status().textContent).toContain('settings_proxy_credentials_unverified');
        expect(status().textContent).not.toContain('settings_proxy_credentials_missing');
        expect(status().textContent).not.toContain('proxy credentials unverified');
        expect(status().classList.contains('error')).toBe(true);
    });

    it('相关词条中英文都有，说明里写明不会写进配置文件', () => {
        for (const lang of ['en', 'zh']) {
            const i18n = createOmtI18n(OMT_I18N_DICTIONARIES, {
                storage: null,
                navigator: { language: lang },
            });
            i18n.setLanguage(lang);
            const hint = i18n.t('settings_proxy_credentials_hint');
            expect(hint, `${lang}:hint`).not.toBe('settings_proxy_credentials_hint');
            expect(hint).toContain(lang === 'zh' ? '不会写进配置文件' : 'never written');
            const missing = i18n.t('settings_proxy_credentials_missing');
            expect(missing, `${lang}:missing`).not.toBe('settings_proxy_credentials_missing');
            expect(missing).toContain(lang === 'zh' ? '重新' : 'again');
            // r3-r：这条只陈述当前配置没有可用凭据——账号可能还在内存里，
            // 只是没被当前文件启用，不能说成「已经不在了」。
            expect(missing).toContain(
                lang === 'zh' ? '当前配置没有可用凭据' : 'no usable credentials');
            // r3-q：Keep 冲突与「账号没了」分开措辞；重填提示不再断言
            // 「地址已无法使用」（纯端点仍可能进 WS 认证）。
            const unverified = i18n.t('settings_proxy_credentials_unverified');
            expect(unverified, `${lang}:unverified`)
                .not.toBe('settings_proxy_credentials_unverified');
            expect(unverified).toContain(lang === 'zh' ? '重新' : 'again');
            // r3-r：冲突提示必须让用户核对当前设置，而不是说盘上设置变了/
            // 读不出来（文件可能完全可读且没变）；也不能退回旧的「账号没了」
            // 文案。真实词典（不是返回键名的测试替身）在这里把关。
            expect(unverified).toContain(lang === 'zh' ? '核对地址' : 'check the address');
            expect(unverified).not.toContain(lang === 'zh' ? '已经不在了' : 'no longer kept');
            expect(unverified).not.toContain(lang === 'zh' ? '变更' : 'changed');
            expect(unverified).not.toBe(missing);
            const reentry = i18n.t('settings_proxy_needs_reentry');
            expect(reentry, `${lang}:reentry`).not.toBe('settings_proxy_needs_reentry');
            expect(reentry).toContain(lang === 'zh' ? '重新填写' : 'entered again');
            // 不再作「地址一定已无法使用」的绝对断言（纯端点仍可能进 WS 认证）。
            expect(reentry).not.toContain(
                lang === 'zh' ? '已保存的代理地址已无法使用' : 'The saved proxy address can no longer be used');
        }
    });
});

// issue #16 W9-04（r2）：
// - 「只留内存」的说明按壳报告的能力位（credential_storage）显示——移动壳
//   把地址存进系统密钥库（platform）、旧壳不报告这个字段，都不能显示桌面
//   壳的承诺，只能给中性说明；
// - 保存成功后输入框用壳返回的脱敏地址覆盖，明文不留在页面里；
// - 端点带了路径 / 查询 / 片段的拒绝（proxy endpoint invalid 前缀）有专属
//   翻译文案。
describe('凭据存哪由壳的能力位决定 + 脱敏回填（issue #16 W9-04 r2）', () => {
    it('移动壳（credential_storage=platform，地址存系统密钥库）→ 中性说明，不承诺「只留内存」', async () => {
        mountShell(app, { view: currentView = VIEW({ mode: 'custom', url: 'http://proxy.lan:3128', credential_storage: 'platform' }) });
        renderInstall();
        await flush();
        const hint = document.querySelector('[data-proxy-cred-hint]').textContent;
        expect(hint).toContain('settings_proxy_credentials_generic');
        expect(hint).not.toContain('settings_proxy_credentials_hint');
    });

    it('旧壳（ProxyConfigView 没有 credential_storage 字段）→ 同样只给中性说明', async () => {
        mountShell(app, { view: currentView = VIEW({ mode: 'custom', url: 'http://proxy.lan:3128' }) });
        renderInstall();
        await flush();
        const hint = document.querySelector('[data-proxy-cred-hint]').textContent;
        expect(hint).toContain('settings_proxy_credentials_generic');
        expect(hint).not.toContain('settings_proxy_credentials_hint');
    });

    it('保存成功后输入框被壳返回的脱敏地址覆盖，明文不留在页面', async () => {
        mountShell(app, {
            view: currentView = VIEW({ mode: 'custom', url: 'http://***@proxy.lan:3128' }),
        });
        renderInstall();
        await flush();
        document.getElementById('settProxyUrl').value = 'http://alice:s3cret@proxy.lan:3128';
        await saveViaAct();
        expect(document.getElementById('settProxyUrl').value).toBe('http://***@proxy.lan:3128');
        expect(status().textContent).toContain('settings_proxy_saved');
    });

    it('端点带路径 / 查询 / 片段被壳拒绝 → 专属文案，说明地址只能到 host[:端口] 为止', async () => {
        mountShell(app, {
            view: currentView = VIEW({ mode: 'custom' }),
            setError: 'proxy endpoint invalid: a proxy endpoint must not carry a query',
        });
        renderInstall();
        await flush();
        document.getElementById('settProxyUrl').value = 'http://u:p@proxy.lan:3128/?token=x';
        await saveViaAct();
        expect(status().textContent).toContain('settings_proxy_endpoint_invalid');
        expect(status().textContent).not.toContain('settings_proxy_save_failed');
        expect(status().classList.contains('error')).toBe(true);
    });

    it('两条新词条中英文都有，中性说明不写死「内存」或「密钥库」承诺', () => {
        for (const lang of ['en', 'zh']) {
            const i18n = createOmtI18n(OMT_I18N_DICTIONARIES, {
                storage: null,
                navigator: { language: lang },
            });
            i18n.setLanguage(lang);
            const generic = i18n.t('settings_proxy_credentials_generic');
            expect(generic, `${lang}:generic`).not.toBe('settings_proxy_credentials_generic');
            expect(generic).toContain(lang === 'zh' ? '取决于' : 'depends on');
            const invalid = i18n.t('settings_proxy_endpoint_invalid', { message: 'x' });
            expect(invalid, `${lang}:invalid`).not.toBe('settings_proxy_endpoint_invalid');
            expect(invalid).toContain('x');
            expect(invalid).toContain(lang === 'zh' ? 'scheme://host' : 'scheme://host');
        }
    });
});
