// @vitest-environment jsdom
// issue #16 W5-11（r2 重做）：剪贴板授权在原生层。壳注入的脚本不带任何秘密，
// 只做三件事：每个文档开始先上报 clipboard_document_start 撤销本窗口未消费
// 登记（r3-f：loader 的 document.open/write/close 重写不开第二个原生加载
// 事件，失效点只能由注入自己打开）、真实（isTrusted）Ctrl/Cmd+V 上报
// clipboard_note_paste_key、暴露固定不可替换的 window.__omtReadClipboardImage。
// 10 秒期限、一次授权只换一次读、别的窗口不能借用、拒绝后没有残留——这些
// 都在 Rust 单测里（原生侧）。本文件把脚本原文取出来在 jsdom 里跑：钉住
// 脚本形状、上报规则、二次注入按当前文档重挂监听（读取函数仍只定义一次），
// 并用真实 loader 文本（crates/omtn-loader.html）复现 document.open/write/
// close 之后的第二次注入。jsdom 复现不了 WebKitGTK 的文档重写时序与真实
// 按键（isTrusted 与「重写清空全部监听」），前者在用例里显式移除模拟
// （WebKitGTK 侧由 review/scratch/omtn-p3-r3-f.r3f 的 webkit-r3f rig 实测），
// 后者留真机，见 summary。
import { readSource } from './helpers/source.js';
import { describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join } from 'path';

const __dirname = import.meta.dirname;
const clipboardRs = readFileSync(
    join(__dirname, '..', '..', '..', '..', 'crates', 'omtn-desktop', 'src', 'clipboard.rs'), 'utf-8');
const loaderHtml = readFileSync(
    join(__dirname, '..', '..', '..', '..', 'crates', 'omtn-loader.html'), 'utf-8');
const terminalSource = readSource('js/terminal.js');

// The gate script exactly as main.rs appends it: the raw string literal,
// static — the first revision embedded a per-process ticket here, so the
// tests below read the text as-is. Empty for a shell without the gate —
// the tests fail on their own assertions (same technique as extractMethod
// returning null).
function gateScript() {
    const fn = clipboardRs.indexOf('pub fn paste_gate_init_script(');
    if (fn < 0) return '';
    const open = clipboardRs.indexOf('r#"', fn) + 3;
    const end = clipboardRs.indexOf('"#', open);
    return clipboardRs.slice(open, end);
}

function extractMethod(src, signature) {
    const start = src.indexOf(signature);
    if (start < 0) return null;
    let i = src.indexOf('{', start);
    let depth = 0;
    for (; i < src.length; i++) {
        const ch = src[i];
        if (ch === '{') depth++;
        else if (ch === '}') {
            depth--;
            if (depth === 0) return src.slice(start, i + 1);
        }
    }
    return null;
}

// A fresh pretend-window per test: the script only needs addEventListener,
// defineProperty on `window` and the invoke bridge. A fresh sandbox per test
// mirrors a fresh page (the injected reader is non-configurable, so tests
// cannot share one real window).
function makeSandbox() {
    const calls = [];
    const listeners = [];
    const sandbox = {
        addEventListener(type, listener) {
            listeners.push({ type, listener });
        },
        __TAURI__: {
            core: {
                invoke: (cmd, args) => {
                    calls.push([cmd, args]);
                    return Promise.resolve({ mime: 'image/png', data_base64: 'AAAA' });
                },
            },
        },
    };
    return { sandbox, calls, listeners };
}

function runIn(sandbox, script) {
    new Function('window', script)(sandbox);
}

// r3-g: the injection-time document-start revocation, the key report and the
// reader now share a deferred invalidation promise (a bridge may be late),
// so the report lands in a microtask rather than synchronously. One macrotask
// flush settles the whole chain.
function flush() {
    return new Promise((resolve) => setTimeout(resolve, 0));
}

// What page script can do: dispatch the key event itself (untrusted). The
// sandbox has no DOM dispatcher, so call the listener the way the browser
// would — with the isTrusted flag a script-dispatched event cannot carry.
function realKeyIn(sandbox, overrides) {
    const keydown = sandbox.listeners.filter((l) => l.type === 'keydown');
    expect(keydown.length, 'the gate must have installed a keydown listener').toBeGreaterThan(0);
    // 一次真实派发 = 一个事件对象依次递给每个监听（浏览器不会给每个监听
    // 克隆事件）——脚本的去重标记依赖这一点：同一次按键即使挂了两份监听
    // 也只上报一次。
    const event = {
        isTrusted: true, key: 'v', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false,
        ...overrides,
    };
    for (const { listener } of keydown) {
        listener(event);
    }
}

describe('shell-injected paste gate: no secret, native judgment (omtn-desktop)', () => {
    it('the script carries no secret a page could redeem', () => {
        const script = gateScript();
        expect(script, 'the gate script must exist').not.toBe('');
        expect(script.toLowerCase()).not.toContain('ticket');
        expect(script).not.toMatch(/[0-9a-f]{32,}/i);
        expect(script).not.toContain('Date.now');
        // The fixed reader, the payload-free keystroke report, and the
        // payload-free per-document invalidation (r3-f).
        expect(script).toContain('Object.defineProperty(window, \'__omtReadClipboardImage\'');
        expect(script).toContain("invoke('clipboard_document_start')");
        expect(script).toContain("invoke('clipboard_note_paste_key')");
        expect(script).toContain("invoke('clipboard_read_image')");
        expect(script).toContain('writable: false');
        expect(script).toContain('configurable: false');
    });

    it('a trusted Ctrl+V reports the keystroke — without any payload', async () => {
        const env = makeSandbox();
        runIn(env.sandbox, gateScript());
        realKeyIn(env, {});
        await flush();
        // The document-start invalidation fires first (once per injection),
        // then the trusted keystroke's report. Neither carries a payload.
        expect(env.calls).toEqual([
            ['clipboard_document_start', undefined],
            ['clipboard_note_paste_key', undefined],
        ]);
    });

    it('untrusted key events never reach the shell', () => {
        const env = makeSandbox();
        runIn(env.sandbox, gateScript());
        // What page JS can produce: dispatchEvent — isTrusted false there.
        env.listeners
            .filter((l) => l.type === 'keydown')
            .forEach(({ listener }) => listener({ isTrusted: false, key: 'v', ctrlKey: true }));
        // Only the document-start invalidation ran; the untrusted key
        // reported nothing.
        expect(env.calls).toEqual([['clipboard_document_start', undefined]]);
    });

    it('other keys and modifier combinations do not report', async () => {
        const env = makeSandbox();
        runIn(env.sandbox, gateScript());
        for (const overrides of [
            { key: 'c' },
            { key: 'V', ctrlKey: false },
            { altKey: true },
            { key: ' ' },
        ]) {
            realKeyIn(env, overrides);
        }
        await flush();
        expect(env.calls).toEqual([['clipboard_document_start', undefined]]);
    });

    it('reports Ctrl+Shift+V and a native paste menu event', async () => {
        const env = makeSandbox();
        runIn(env.sandbox, gateScript());
        realKeyIn(env, { key: 'V', shiftKey: true });
        const paste = env.listeners.find((listener) => listener.type === 'paste').listener;
        paste({ isTrusted: true });
        paste({ isTrusted: false });
        await flush();
        expect(env.calls).toEqual([
            ['clipboard_document_start', undefined],
            ['clipboard_note_paste_key', undefined],
            ['clipboard_note_paste_key', undefined],
        ]);
    });

    it('the reader is fixed once and non-writable, and carries no secret', () => {
        const env = makeSandbox();
        runIn(env.sandbox, gateScript());
        const own = Object.getOwnPropertyDescriptor(env.sandbox, '__omtReadClipboardImage');
        expect(own.writable).toBe(false);
        expect(own.configurable).toBe(false);
        // Page script cannot put its own function in that place.
        expect(() => Object.defineProperty(env.sandbox, '__omtReadClipboardImage', { value: null }))
            .toThrow(TypeError);
    });

    it('a second injection re-registers the listener but never redefines the reader', async () => {
        const script = gateScript();
        const env = makeSandbox();
        runIn(env.sandbox, script);
        const first = env.sandbox.__omtReadClipboardImage;
        // loader 的 document 重写清掉了 window 上的全部监听，而初始化脚本
        // 会再跑一次——第二次注入必须重新挂上 keydown 监听（r2 的提前
        // return 留住了读取函数、弄丢了监听：第二次 Ctrl+V 不上报）。
        const keydowns = () => env.listeners.filter((l) => l.type === 'keydown');
        expect(keydowns().length, 'the first injection installs exactly one keydown listener').toBe(1);
        expect(() => runIn(env.sandbox, script), 're-injection must not throw on the read-only entry')
            .not.toThrow();
        expect(env.sandbox.__omtReadClipboardImage).toBe(first);
        expect(keydowns().length, 'the re-injection must re-register the keydown listener').toBe(2);
        // 同一次按键只上报一次（同一事件对象上的去重标记）；两次注入各自
        // 开了一次失效点。
        realKeyIn(env, {});
        await flush();
        expect(env.calls).toEqual([
            ['clipboard_document_start', undefined],
            ['clipboard_document_start', undefined],
            ['clipboard_note_paste_key', undefined],
        ]);
    });
});

// r3-g（review omtn-p3d-r4 [P2]）：注入早于桥就绪。旧脚本在注入时只取一次
// `__TAURI__.core.invoke`，桥晚到时拿到 null，此后这个文档里的每次真实
// Ctrl+V 都不上报（评审 late-bridge rig：上一版一次 note，本版零次）。桥
// 必须在按键/读取时查找；注入时没能执行的 clipboard_document_start 要在这
// 两条路径各自完成「先失效旧登记，再做自己的事」。
describe('a bridge that arrives after injection (late bridge)', () => {
    function makeLateSandbox() {
        const calls = [];
        const listeners = [];
        const sandbox = {
            addEventListener(type, listener) {
                listeners.push({ type, listener });
            },
        };
        return { sandbox, calls, listeners };
    }

    function installBridge(sandbox, calls, handler) {
        sandbox.__TAURI__ = {
            core: {
                invoke: handler || ((cmd, args) => {
                    calls.push([cmd, args]);
                    return Promise.resolve({});
                }),
            },
        };
    }

    it('the key report resolves the bridge at key time and invalidates first', async () => {
        const env = makeLateSandbox();
        runIn(env.sandbox, gateScript());
        // 注入时没有桥：失效点做不了，但也绝不能把 null 永久记下来。
        expect(env.calls).toEqual([]);
        installBridge(env.sandbox, env.calls);
        realKeyIn(env, {});
        await flush();
        expect(env.calls).toEqual([
            ['clipboard_document_start', undefined],
            ['clipboard_note_paste_key', undefined],
        ]);
    });

    it('a read waits for the deferred invalidation before touching the clipboard', async () => {
        const env = makeLateSandbox();
        const gate = { documentStarts: 0, registered: false };
        const order = [];
        runIn(env.sandbox, gateScript());
        installBridge(env.sandbox, env.calls, async (cmd) => {
            order.push(cmd);
            if (cmd === 'clipboard_document_start') {
                gate.documentStarts += 1;
                gate.registered = false;
                return {};
            }
            if (cmd === 'clipboard_note_paste_key') {
                gate.registered = true;
                return {};
            }
            if (cmd === 'clipboard_read_image') {
                if (!gate.registered) throw new Error('paste gesture required');
                gate.registered = false;
                return { mime: 'image/png', data_base64: 'AAAA' };
            }
            return {};
        });
        // 没有按键：读取前先补做失效点，然后被门拒绝。
        await expect(env.sandbox.__omtReadClipboardImage()).rejects.toThrow(
            'paste gesture required',
        );
        expect(gate.documentStarts, '读取前补做了失效点').toBe(1);
        expect(order).toEqual(['clipboard_document_start', 'clipboard_read_image']);
    });

    it('a rejected invalidation does not latch: the next key retries it', async () => {
        const env = makeLateSandbox();
        let starts = 0;
        const noted = [];
        runIn(env.sandbox, gateScript());
        installBridge(env.sandbox, env.calls, async (cmd) => {
            env.calls.push([cmd, undefined]);
            if (cmd === 'clipboard_document_start') {
                starts += 1;
                if (starts === 1) throw new Error('invalidation refused');
                return {};
            }
            if (cmd === 'clipboard_note_paste_key') noted.push(cmd);
            return {};
        });
        // 第一次按键：失效点被原生拒绝，本次不上报（顺序无法确认）。
        realKeyIn(env, {});
        await flush();
        expect(noted, 'a failed invalidation must not be followed by a report').toEqual([]);
        // 第二次按键：重新尝试失效点，成功后才登记。
        realKeyIn(env, {});
        await flush();
        expect(starts, 'the failed invalidation must be retryable').toBe(2);
        expect(noted).toEqual(['clipboard_note_paste_key']);
        expect(env.calls).toEqual([
            ['clipboard_document_start', undefined],
            ['clipboard_document_start', undefined],
            ['clipboard_note_paste_key', undefined],
        ]);
    });

    // r3-h（review omtn-p3d-r5 [P1]）：读取函数只定义一次、能跨 loader 的
    // document 重写存活，所以它必须用「当前文档」的失效状态。旧实现把第一次
    // 注入的闭包固定进读取函数：第二次注入桥才就绪时，正常的一次粘贴先登记
    // 成功，读取函数随后补发第一份文档的 document-start，把刚登记的按键清掉，
    // 读取被拒（评审用同一 window 的两次注入复现）。
    it('a normal paste in the rewritten document is not revoked by the first document state', async () => {
        const env = makeLateSandbox();
        const gate = { registered: false };
        const order = [];
        // 第一份文档：桥还没到，注入时的失效点做不了。
        runIn(env.sandbox, gateScript());
        installBridge(env.sandbox, env.calls, async (cmd) => {
            order.push(cmd);
            if (cmd === 'clipboard_document_start') {
                gate.registered = false;
                return {};
            }
            if (cmd === 'clipboard_note_paste_key') {
                gate.registered = true;
                return {};
            }
            if (cmd === 'clipboard_read_image') {
                if (!gate.registered) throw new Error('paste gesture required');
                gate.registered = false;
                return { mime: 'image/png', data_base64: 'AAAA' };
            }
            return {};
        });
        // loader 重写：旧的 window 监听被清空，初始化脚本再跑一次（同一 window）。
        env.listeners.length = 0;
        runIn(env.sandbox, gateScript());
        realKeyIn(env, {});
        await flush();
        expect(gate.registered, '第二份文档的粘贴登记成功').toBe(true);
        const image = await env.sandbox.__omtReadClipboardImage();
        expect(image.mime).toBe('image/png');
        // 只有第二份文档自己的一次失效点；读取不得再补发第一份文档的状态。
        expect(order).toEqual([
            'clipboard_document_start',
            'clipboard_note_paste_key',
            'clipboard_read_image',
        ]);
    });

    it('a read waits for the current document invalidation while it is still pending', async () => {
        const env = makeLateSandbox();
        const order = [];
        let releaseSecond;
        // 第一份文档：无桥。
        runIn(env.sandbox, gateScript());
        installBridge(env.sandbox, env.calls, (cmd) => {
            order.push(cmd);
            if (cmd === 'clipboard_document_start') {
                // 第二份文档注入时的失效点：先挂起，读取必须等它。
                return new Promise((resolve) => {
                    releaseSecond = () => resolve({});
                });
            }
            return Promise.resolve({ mime: 'image/png', data_base64: 'AAAA' });
        });
        env.listeners.length = 0;
        runIn(env.sandbox, gateScript());
        const read = env.sandbox.__omtReadClipboardImage();
        await flush();
        expect(order, '失效点未完成前不得读取').toEqual(['clipboard_document_start']);
        releaseSecond();
        const image = await read;
        expect(image.mime).toBe('image/png');
        expect(order).toEqual(['clipboard_document_start', 'clipboard_read_image']);
    });

    it('a failed current document invalidation blocks the read and never touches the clipboard', async () => {
        const env = makeLateSandbox();
        const order = [];
        let rejectSecond;
        // 第一份文档：无桥。第二份文档注入后桥才到，注入时的失效点挂起。
        runIn(env.sandbox, gateScript());
        installBridge(env.sandbox, env.calls, (cmd) => {
            order.push(cmd);
            if (cmd === 'clipboard_document_start') {
                return new Promise((_, reject) => {
                    rejectSecond = () => reject(new Error('invalidation refused'));
                });
            }
            return Promise.resolve({ mime: 'image/png', data_base64: 'AAAA' });
        });
        env.listeners.length = 0;
        runIn(env.sandbox, gateScript());
        const read = env.sandbox.__omtReadClipboardImage();
        await flush();
        rejectSecond();
        await expect(read).rejects.toThrow('invalidation refused');
        // 失效未完成/失败时不得调用读取命令（旧实现会用第一份文档的状态
        // 补发一次失效并直接读）。
        expect(order).toEqual(['clipboard_document_start']);
    });
});

describe('terminal.js reads the clipboard image through the gated reader', () => {
    function makeApp() {
        const method = extractMethod(terminalSource, '\n    async _readClipboardImageFile()');
        expect(method, 'terminal.js must still define _readClipboardImageFile').not.toBeNull();
        const App = new Function(`
            return class App {
                ${method.trim()}
            };
        `)();
        return new App();
    }

    it('prefers the shell-injected reader and never falls back to the bare command', async () => {
        const calls2 = [];
        window.__TAURI__ = { core: { invoke: (cmd, args) => { calls2.push([cmd, args]); return Promise.resolve({}); } } };
        const readerFn = vi.fn(async () => ({ mime: 'image/png', data_base64: 'AAAA' }));
        window.__omtReadClipboardImage = readerFn;

        const file = await makeApp()._readClipboardImageFile();
        expect(readerFn).toHaveBeenCalledTimes(1);
        expect(file).not.toBeNull();
        expect(file.type).toBe('image/png');
        expect(file.size).toBe(3);
        // A refused read (no real paste keystroke behind it) must NOT be
        // retried as a bare command.
        readerFn.mockRejectedValueOnce(new Error('paste gesture required'));
        expect(await makeApp()._readClipboardImageFile()).toBeNull();
        expect(calls2).toEqual([]);
        delete window.__omtReadClipboardImage;
    });

    it('an older omtn without the reader keeps the bare command', async () => {
        const calls2 = [];
        window.__TAURI__ = { core: { invoke: (cmd, args) => { calls2.push([cmd, args]); return Promise.resolve({ mime: 'image/png', data_base64: 'AAAA' }); } } };
        const file = await makeApp()._readClipboardImageFile();
        expect(calls2).toEqual([['clipboard_read_image', undefined]]);
        expect(file.type).toBe('image/png');
    });
});

// Kept LAST on purpose: it mounts the gate on the real jsdom window, and
// the injected reader is non-configurable — nothing after this may want the
// property gone.
describe('the REAL loader document rewrite keeps the gate working', () => {
    it('gate survives document.open/write/close plus the second injection', () => {
        const script = gateScript();
        const calls3 = [];
        const addEventListener = window.addEventListener.bind(window);
        const removeEventListener = window.removeEventListener.bind(window);
        const caught = [];
        window.addEventListener = function (type, listener, options) {
            if (type === 'keydown') caught.push({ listener, options });
            return addEventListener(type, listener, options);
        };
        // The loader's own theme script needs matchMedia in jsdom — a stub
        // keeps its noise out of the way (it is not what is under test).
        window.matchMedia = () => ({ matches: false, addEventListener() {} });
        window.__TAURI__ = { core: { invoke: (cmd, args) => { calls3.push([cmd, args]); return Promise.resolve({ mime: 'image/png', data_base64: 'AAAA' }); } } };
        try {
            new Function('window', script)(window);
        } finally {
            window.addEventListener = addEventListener;
        }
        const first = window.__omtReadClipboardImage;
        expect(first, 'the shell must inject the gated reader').toBeTypeOf('function');
        expect(caught.length, 'the first injection installs one keydown listener').toBe(1);
        // WebKitGTK 4.1 的 document.open() 会清掉 window 与 document 上的
        // 全部监听（评审 rig 实测）；jsdom 复现不了这一步，这里显式移除——
        // 这是 loader 重写唯一需要手工模拟的行为差异。
        for (const { listener, options } of caught) {
            removeEventListener('keydown', listener, options);
        }
        // The loader (crates/omtn-loader.html) rewrites the document exactly
        // like this, and WebKit re-runs initialization scripts afterwards.
        document.open();
        document.write(loaderHtml);
        document.close();
        expect(window.__omtReadClipboardImage, 'the reader survives on window').toBe(first);
        // 重写后的第二次注入：必须重新挂上监听（重新装上捕获器计数）。
        window.addEventListener = function (type, listener, options) {
            if (type === 'keydown') caught.push({ listener, options });
            return addEventListener(type, listener, options);
        };
        try {
            new Function('window', script)(window);
        } finally {
            window.addEventListener = addEventListener;
        }
        expect(caught.length, 'the re-injection must re-register a keydown listener').toBe(2);
        caught[1].listener({ isTrusted: true, key: 'v', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false });
        return window.__omtReadClipboardImage().then((image) => {
            expect(image.mime).toBe('image/png');
            // 两次注入各自跑了一次失效点，然后是登记与读取。
            expect(calls3).toEqual([
                ['clipboard_document_start', undefined],
                ['clipboard_document_start', undefined],
                ['clipboard_note_paste_key', undefined],
                ['clipboard_read_image', undefined],
            ]);
        });
    });

    // r3-f（review omtn-p3d-r3 [P2]）：换文档的失效点。loader 重写不开第二个
    // 原生加载事件，所以销毁/导航钩子不会跑；每个注入文档的第一个动作是
    // clipboard_document_start（无载荷，撤销本窗口登记——伪造调用只会让
    // 伪造者自己的授权失效，方向安全）。替身门镜像真命令体语义。
    it('the swap revokes the first document\'s unconsumed registration', async () => {
        const script = gateScript();
        const gate = { registered: false, documentStarts: 0 };
        const addEventListener = window.addEventListener.bind(window);
        const removeEventListener = window.removeEventListener.bind(window);
        const caught = [];
        window.addEventListener = function (type, listener, options) {
            if (type === 'keydown') caught.push({ listener, options });
            return addEventListener(type, listener, options);
        };
        window.__TAURI__ = { core: { invoke: async (cmd) => {
            if (cmd === 'clipboard_document_start') { gate.documentStarts += 1; gate.registered = false; return {}; }
            if (cmd === 'clipboard_note_paste_key') { gate.registered = true; return {}; }
            if (cmd === 'clipboard_read_image') {
                if (!gate.registered) throw new Error('paste gesture required');
                gate.registered = false;
                return { mime: 'image/png', data_base64: 'AAAA' };
            }
            return {};
        } } };
        const inject = () => {
            window.addEventListener = function (type, listener, options) {
                if (type === 'keydown') caught.push({ listener, options });
                return addEventListener(type, listener, options);
            };
            try {
                new Function('window', script)(window);
            } finally {
                window.addEventListener = addEventListener;
            }
        };
        inject();
        // 第一份文档：一次可信 Ctrl+V 登记，未消费。
        caught[0].listener({ isTrusted: true, key: 'v', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false });
        await flush();
        expect(gate.registered, '第一份文档登记成功').toBe(true);
        // WebKitGTK 清掉全部 window 监听（jsdom 不做，手工摘掉——已知平台
        // 差异），loader 重写文档，第二份文档注入。
        for (const { listener, options } of caught.splice(0)) {
            removeEventListener('keydown', listener, options);
        }
        document.open();
        document.write(loaderHtml);
        document.close();
        inject();
        expect(gate.documentStarts, '两份文档各跑了一次失效点').toBe(2);
        // 失效点生效：第二份文档注入后、自己登记之前，第一份的登记已死。
        expect(gate.registered, '第一份文档的未消费登记不得跨文档存活').toBe(false);
        await expect(window.__omtReadClipboardImage()).rejects.toThrow('paste gesture required');
        // 第二份文档自己的 Ctrl+V 重新登记，读取成功——失效点不是把门焊死。
        caught[caught.length - 1].listener({ isTrusted: true, key: 'v', ctrlKey: true, metaKey: false, altKey: false, shiftKey: false });
        await flush();
        expect(gate.registered).toBe(true);
        const image = await window.__omtReadClipboardImage();
        expect(image.mime).toBe('image/png');
        expect(gate.registered, '读取消费掉登记').toBe(false);
    });
});
