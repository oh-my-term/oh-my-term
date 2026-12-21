// @vitest-environment jsdom
// issue #16 W5-06（r2）：页面不再持有 shell 插件权限，外链只有一条路——
// 注入脚本在捕获阶段接管 a[target=_blank] 的 http/https 点击，
// preventDefault + stopPropagation 后交原生 open_external_url（url::Url
// 解析 + 名单在原生侧）。本文件把脚本原文取出来在 jsdom 里跑行为用例；
// 原生 open_external_url 的正反例矩阵在 Rust 单测里
// （open_external_url_matrix_covers_the_review_samples）。
// 评审的正反例分歧（插件正则与原生解析各放行一半）随插件 IPC 一起消失：
// 「任一 capability 都不给页面 shell:*」由 Rust 用例
// no_capability_grants_the_shell_plugin_to_any_page 钉住（运行时枚举
// capabilities/ 目录 + tauri.conf.json 内联能力）。
//
// 接管脚本按当前文档重挂 click 监听（loader 的 document.open 会清掉 window
// 与 document 上的全部监听，初始化脚本会重跑）；beforeAll 先装监听捕获器
// 再注入一次，真实重写用例据此显式移除全部 window click 监听再重注入。
// 每个用例换新的 __TAURI__ 与 DOM。插件的 body 冒泡监听同样只挂一次，用
// 调用计数归零的方式断言「它不再被调到」。
import { describe, expect, it, beforeAll, beforeEach, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const mainRs = readFileSync(
    join(__dirname, '..', '..', '..', '..', 'crates', 'omtn-desktop', 'src', 'main.rs'), 'utf-8');
const loaderHtml = readFileSync(
    join(__dirname, '..', '..', '..', '..', 'crates', 'omtn-loader.html'), 'utf-8');

function takeoverScript() {
    const fn = mainRs.indexOf('fn external_link_takeover_script()');
    if (fn < 0) return '';
    const open = mainRs.indexOf('r#"', fn) + 3;
    const end = mainRs.indexOf('"#', open);
    return mainRs.slice(open, end);
}

let nativeCalls;
let pluginCalls;
let windowClickListeners;
let removeWindowClickListener;
let wrapWindowClicks;

beforeAll(() => {
    const addEventListener = window.addEventListener.bind(window);
    removeWindowClickListener = (listener, options) =>
        window.removeEventListener.bind(window)('click', listener, options);
    wrapWindowClicks = function () {
        window.addEventListener = function (type, listener, options) {
            if (type === 'click') windowClickListeners.push({ listener, options });
            return addEventListener(type, listener, options);
        };
    };
    windowClickListeners = [];
    wrapWindowClicks();
    const script = takeoverScript();
    new Function('window', script)(window);
    window.addEventListener = addEventListener;
    // 插件残留的 body 冒泡监听（真页面里它还在，只是 IPC 已无权限）：
    // 接管脚本 stopPropagation 之后它不得被调到。
    document.body.addEventListener('click', (event) => {
        pluginCalls.push(event.target.getAttribute('href'));
        event.preventDefault();
    });
});

function clearWindowClickListeners() {
    // 模拟 WebKitGTK 的 document.open()：window 上的全部监听被清掉
    // （jsdom 不会自己做这一步，评审 rig 实测过）。
    for (const { listener, options } of windowClickListeners.splice(0)) {
        removeWindowClickListener(listener, options);
    }
}

beforeEach(() => {
    document.body.innerHTML = '';
    nativeCalls = [];
    pluginCalls = [];
    window.__TAURI__ = {
        core: {
            invoke: (cmd, args) => { nativeCalls.push([cmd, args]); return Promise.resolve(); },
        },
    };
});

function dispatchClick(anchor) {
    const event = new MouseEvent('click', { bubbles: true, cancelable: true });
    // 监视器穿通真实行为：接管脚本调用的 stopPropagation 必须真的停掉传播，
    // 后面的冒泡监听才不会跑（与真实 DOM 一致）。先取真方法再替换，避免自指。
    const realPreventDefault = event.preventDefault.bind(event);
    const realStopPropagation = event.stopPropagation.bind(event);
    const preventDefault = vi.fn(() => realPreventDefault());
    const stopPropagation = vi.fn(() => realStopPropagation());
    Object.defineProperty(event, 'preventDefault', { value: preventDefault });
    Object.defineProperty(event, 'stopPropagation', { value: stopPropagation });
    anchor.dispatchEvent(event);
    return { preventDefault, stopPropagation };
}

describe('外链接管脚本（omtn-desktop open_external_url 唯一入口）', () => {
    it('http/https 的 target=_blank 点击被接管：preventDefault + stopPropagation，交原生 open_external_url', () => {
        expect(takeoverScript(), 'the takeover script must exist on this shell').not.toBe('');
        const anchor = document.createElement('a');
        anchor.href = 'https://example.com/console?a=1';
        anchor.target = '_blank';
        document.body.appendChild(anchor);
        const { preventDefault, stopPropagation } = dispatchClick(anchor);
        expect(preventDefault).toHaveBeenCalledTimes(1);
        expect(stopPropagation).toHaveBeenCalledTimes(1);
        expect(nativeCalls).toEqual([['open_external_url', { url: 'https://example.com/console?a=1' }]]);
        // 插件残留的冒泡监听不得再被调到。
        expect(pluginCalls).toEqual([]);
    });

    it('mailto: / tel: 不接管（壳内保持停用；插件残留监听仍会拦下默认行为，但 IPC 已无权限）', () => {
        for (const href of ['mailto:a@b.c', 'tel:+15551234567']) {
            const anchor = document.createElement('a');
            anchor.href = href;
            anchor.target = '_blank';
            document.body.appendChild(anchor);
            dispatchClick(anchor);
        }
        // 原生 open_external_url 没被调到；插件残留的冒泡监听照旧拦下默认
        // 行为（它发起的 plugin:shell|open 在没有权限的壳上会被拒）。
        expect(nativeCalls).toEqual([]);
        expect(pluginCalls).toEqual(['mailto:a@b.c', 'tel:+15551234567']);
    });

    it('非 _blank 的 http(s) 链接放行；嵌套在容器里的 _blank 锚点照样接管', () => {
        // 非 _blank：放行（浏览器默认行为），不调原生。
        const plain = document.createElement('a');
        plain.href = 'https://example.com/inline';
        document.body.appendChild(plain);
        dispatchClick(plain);
        expect(nativeCalls).toEqual([]);
        // 嵌套：点击落在锚点内的子元素上，向上找到锚点后接管。
        const outer = document.createElement('a');
        outer.href = 'http://example.com/rel';
        outer.target = '_blank';
        const inner = document.createElement('span');
        outer.appendChild(inner);
        document.body.appendChild(outer);
        dispatchClick(inner);
        expect(nativeCalls).toEqual([['open_external_url', { url: 'http://example.com/rel' }]]);
    });

    it('重复注入（同一文档上不正常的双重注册）不叠加打开：一次点击只开一次', () => {
        const added = windowClickListeners.length;
        // 先取原方法再装包装器，finally 才能真正还原（先装后取会把包装器
        // 自己留在 window 上，评审 r3 指出的顺手修正）。
        const restore = window.addEventListener;
        wrapWindowClicks();
        try {
            expect(() => new Function('window', takeoverScript())(window)).not.toThrow();
        } finally {
            window.addEventListener = restore;
        }
        const anchor = document.createElement('a');
        anchor.href = 'https://example.com/x';
        anchor.target = '_blank';
        document.body.appendChild(anchor);
        dispatchClick(anchor);
        expect(nativeCalls).toEqual([['open_external_url', { url: 'https://example.com/x' }]]);
        // 插件入口也没被走到（同一次点击）。
        expect(pluginCalls).toEqual([]);
        // 收尾：把这个用例额外注入的监听摘掉，不污染后面的真实重写用例。
        for (const { listener, options } of windowClickListeners.splice(added)) {
            removeWindowClickListener(listener, options);
        }
    });

    it('脚本只拦 http/https 的 _blank 锚点，事件已被别处 preventDefault 时不重复处理', () => {
        const script = takeoverScript();
        expect(script).toContain('/^https?:\\/\\//i.test(href)');
        expect(script).toContain("node.target !== '_blank'");
        expect(script).toContain('if (event.defaultPrevented) return;');
        // 接管脚本自己不碰插件的 IPC。
        expect(script).not.toContain('plugin:shell|open');
    });

    // 放最后：这个用例会把真实 loader 文本写进 document（与 clipboard 门
    // 用例同一手法），之后文件里不应再有依赖旧 DOM/旧监听的用例。
    // r3-f（review omtn-p3d-r3，W5-06 收尾）：把「文档重写后可信点击只走
    // 一次原生打开」从「手工清监听」的模拟升级为真实 loader 重写——用
    // crates/omtn-loader.html 的原文 document.open/write/close（WebKit 随后
    // 重跑初始化脚本）。jsdom 不复现「重写清掉 window 监听」这一步（评审
    // rig 实测 WebKitGTK 会），仍需手工摘掉——这是用例里仅剩的一处模拟，
    // 名字据实标注；WebKitGTK 侧的行为证据见
    // review/scratch/omtn-p3-r3-f.r3f 的 webkit-r3f rig（重写后 XTest 真实
    // 点击 → open_external_url 恰一次）。
    it('真实 loader 重写（document.open/write/close，window 监听仍需手工清）后再次注入：可信点击重新被接管，且只开一次', () => {
        clearWindowClickListeners();
        // loader 自己的主题脚本要 matchMedia；桩掉它，噪音不入断言。
        window.matchMedia = () => ({ matches: false, addEventListener() {} });
        document.open();
        document.write(loaderHtml);
        document.close();
        // WebKit 随后重跑初始化脚本——第二次注入必须重新挂上 click 监听
        // （r2 的提前 return 留住了 window 标记、弄丢了监听：重写后正常
        // HTTPS _blank 点击只落到已撤权的插件入口）。
        const restore = window.addEventListener;
        wrapWindowClicks();
        try {
            new Function('window', takeoverScript())(window);
        } finally {
            window.addEventListener = restore;
        }
        expect(windowClickListeners.length, '重注入必须重新挂上 click 监听').toBe(1);
        const anchor = document.createElement('a');
        anchor.href = 'https://example.com/rewritten';
        anchor.target = '_blank';
        document.body.appendChild(anchor);
        const { preventDefault, stopPropagation } = dispatchClick(anchor);
        expect(preventDefault).toHaveBeenCalledTimes(1);
        expect(stopPropagation).toHaveBeenCalledTimes(1);
        expect(nativeCalls).toEqual([['open_external_url', { url: 'https://example.com/rewritten' }]]);
        // 一次点击、一次打开——即使重写把监听清过一遍。
        expect(nativeCalls.filter(([cmd]) => cmd === 'open_external_url').length).toBe(1);
    });
});
