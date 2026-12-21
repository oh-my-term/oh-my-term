import { JSDOM } from 'jsdom';
import xterm from '@xterm/xterm';
import { describe, it, expect, beforeAll, afterAll, beforeEach, afterEach } from 'vitest';
import { createPinyinLookup } from '../kb_pinyin.js';
import { readSource } from './helpers/source.js';
import { keyboardClasses, keyboardTransport } from './helpers/soft_keyboard.js';

const kbSrc = readSource('js/soft_keyboard.js');
const bodySrc = readSource('body.html');
const stylesSrc = readSource('styles.css');
const lookupPinyin = createPinyinLookup(readSource('kb-pinyin-dict.txt'));
const inputLookup = createPinyinLookup("ni 你\nhao 好\nni'hao 你好");
const template = new JSDOM(bodySrc).window.document.getElementById('softKeyboard');
const terminal = new xterm.Terminal();

let channel, window, document, localStorage, KeyboardApp, SoftKeyboard;
let sessionStart, app;

beforeAll(async () => { channel = await keyboardTransport(); });
afterAll(async () => {
    terminal.dispose();
    await channel.close();
});

beforeEach(() => {
    ({ window } = new JSDOM('', { url: 'http://127.0.0.1/' }));
    ({ document, localStorage } = window);
    ({ KeyboardApp, SoftKeyboard } = keyboardClasses(window, channel.root));
    sessionStart = channel.session.sendSeq;
});

afterEach(async () => {
    await channel.session._sendQueue;
    window.close();
});

function makeKb({ mobile = true, lookup = null, setup = true } = {}) {
    const input = document.createElement('textarea');
    const el = document.createElement('div');
    el.append(input);
    document.body.replaceChildren(el, document.importNode(template, true));
    app = Object.create(KeyboardApp.prototype);
    app.isMobile = mobile;
    app.currentSessionId = 'keyboard';
    app.term = terminal;
    app.terminals = { keyboard: { ws: channel.ws, el } };
    app._e2e.keyboard = channel.session;
    const kb = app._kb = new SoftKeyboard(app._kbHost(), lookup);
    if (setup) kb.setup();
    return { kb, input, app };
}

async function received() {
    return channel.read(app, sessionStart);
}

it('restores the docked keyboard and terminal input mode across cold starts', () => {
    function start() {
        const { app, input } = makeKb({ setup: false });
        app._syncNormalFloatingKeyboard(true);
        return { app, input };
    }

    start().app._kb.expandSoftKeyboard();
    const expanded = start();
    expect(document.getElementById('kbFull').style.display).toBe('block');
    expect(expanded.input.getAttribute('inputmode')).toBe('none');
    expanded.app.collapseSoftKeyboard();

    const collapsed = start();
    expect(document.getElementById('kbFull').style.display).toBe('none');
    collapsed.app._syncInputMode(collapsed.input);
    expect(collapsed.input.getAttribute('inputmode')).toBe('');
});

it('initializes the complete desktop floating board when it is first opened', () => {
    const { kb, app } = makeKb({ mobile: false });
    app._floatingKeyboard = { panel: document.getElementById('softKeyboard'), state: {} };
    kb.setup({ floating: true });
    kb.showClipboardPanel();
    expect(document.getElementById('kbFull').style.display).toBe('block');
    expect(document.getElementById('kbClipboardPanel').hidden).toBe(false);
    expect(document.querySelector('#qwertyLayer [data-key="m"]')).not.toBeNull();
});

describe('offline Pinyin keyboards', () => {
    it('uses the current app language when rendering keyboard preferences', () => {
        const { app, kb } = makeKb({ lookup: inputLookup });
        const { createOmtI18n, OMT_I18N_DICTIONARIES } = globalThis.__omtI18n;
        app._i18n = createOmtI18n(OMT_I18N_DICTIONARIES, { storage: localStorage, document });
        app._i18n.setLanguage('zh');
        const panel = document.querySelector('#kbSettingsPanel .kb-input-layouts');
        kb.renderLayoutSettings(panel);
        expect(panel.querySelector('[data-i18n="kb_input_default"]').textContent).toBe('默认打开');
    });

    it.each([
        ['pinyin', "xi'an", '西安'],
        ['pinyin', 'nver', '女儿'],
        ['pinyin', 'nihaoma', '你好吗'],
        ['flypy', 'xnhe', '小鹤'],
        ['ziranma', 'zirjma', '自然码'],
        ['ziranma', 'vfxy', '真行', true],
        ['sogou', 'j;', '经'],
        ['sogou', 'ou', '欧'],
        ['ziguang', 'q;', '请'],
        ['ziguang', 'ow', '恩'],
    ])('%s 使用完整词库解码 %s', (layout, input, candidate, first) => {
        const results = lookupPinyin(layout, input);
        const match = { text: candidate, end: input.length };
        if (first) expect(results[0]).toMatchObject(match);
        else expect(results).toContainEqual(expect.objectContaining(match));
    });

    it('switches the chosen pair, keeps the full menu, and opens the saved default', () => {
        const { kb, input } = makeKb({ lookup: inputLookup });
        const globe = () => document.getElementById('skGlobe');
        expect(globe().textContent).toBe('En');
        globe().click();
        expect(globe().textContent).toBe('全');
        kb.toggleSettingsPanel();
        const select = (setting, value) => {
            const control = document.querySelector(`#kbSettingsPanel [data-kb-layout="${setting}"]`);
            control.click();
            const options = control.parentElement.querySelector('.kb-layout-choices');
            expect(options.hidden).toBe(false);
            options.querySelector(`[data-kb-value="${value}"]`).click();
        };
        select('default', 'shuangpin');
        select('switch', 'pinyin');
        select('scheme', 'ziguang');
        expect(document.querySelector('#kbSettingsPanel select')).toBeNull();
        kb.toggleSettingsPanel();
        kb.expandSoftKeyboard();
        expect(globe().textContent).toBe('双');
        expect(document.querySelector('#qwertyLayer [data-key=";"]')).toBeTruthy();
        globe().click();
        expect(globe().textContent).toBe('全');
        expect(document.querySelector('#qwertyLayer .kb-space').textContent).toBe('Space');
        globe().click();
        expect(globe().textContent).toBe('双');
        kb.toggleLayoutMenu(globe());
        const menu = [...document.querySelectorAll('#layoutMenu .lm-item:not([aria-pressed])')];
        expect(menu).toHaveLength(4);
        expect(menu.at(-1).textContent).toBe('System keyboard');
        menu.at(-1).click();
        expect(document.activeElement).toBe(input);
        kb.toggleLayoutMenu(globe());
        const english = [...document.querySelectorAll('#layoutMenu .lm-item:not([aria-pressed])')].find(item => item.textContent.includes('English'));
        english.click();
        expect(globe().textContent).toBe('En');
        globe().click();
        expect(globe().textContent).toBe('双');
        globe().click();
        kb.collapseSoftKeyboard();
        kb.expandSoftKeyboard();
        expect(globe().textContent).toBe('双');
        const { kb: restored } = makeKb({ lookup: inputLookup });
        expect(restored._layout).toBe('shuangpin');
        expect(restored._pinyinMode()).toBe('ziguang');
        globe().click();
        expect(restored._layout).toBe('pinyin');
    });

    it('filters the keyboard list, saves its order, and replaces a hidden tap target', () => {
        const { kb } = makeKb({ lookup: inputLookup });
        kb.toggleSettingsPanel();
        document.querySelector('#kbSettingsPanel .kb-layout-list-link').click();
        const rows = () => [...document.querySelectorAll('#kbSettingsPanel [data-kb-list-id]')];
        const find = id => rows().find(row => row.dataset.kbListId === id);
        const shown = () => rows().filter(row => row.querySelector('input').checked).map(row => row.dataset.kbListId);
        expect(shown()).toEqual(['qwerty', 'pinyin', 'shuangpin', 'system']);
        expect(find('qwerty').querySelector('input').disabled).toBe(true);
        find('pinyin').querySelector('input').click();
        find('azerty').querySelector('input').click();
        find('shuangpin').querySelector('button').dispatchEvent(new window.KeyboardEvent('keydown', { key: 'ArrowUp' }));
        find('shuangpin').querySelector('button').dispatchEvent(new window.KeyboardEvent('keydown', { key: 'ArrowUp' }));
        expect(shown()).toEqual(['shuangpin', 'qwerty', 'system', 'azerty']);
        document.querySelector('#kbSettingsPanel .kb-list-heading button').click();
        const target = document.querySelector('#kbSettingsPanel [data-kb-layout="switch"]');
        expect(target.dataset.kbValue).toBe('shuangpin');
        target.click();
        expect([...target.parentElement.querySelector('.kb-layout-choices').children].map(option => option.dataset.kbValue))
            .toEqual(['shuangpin', 'qwerty', 'azerty']);

        const { kb: restored } = makeKb({ lookup: inputLookup });
        restored.toggleLayoutMenu(document.getElementById('skGlobe'));
        expect([...document.querySelectorAll('#layoutMenu .lm-item:not([aria-pressed])')].map(item => item.textContent))
            .toEqual(['Shuangpin', 'English', 'System keyboard', 'AZERTY (French)']);
    });

    it('defaults to unique half-width symbols in both input modes and toggles on another Common tap', async () => {
        const { kb } = makeKb({ lookup: inputLookup });
        const common = document.querySelector('[data-sym="common"]');
        const width = common.querySelector('.sym-width');
        const rows = () => [...document.querySelectorAll('#symGrid .kb-row')].map(row => [...row.children].map(key => key.textContent));
        expect(rows()[0].join('')).toBe('1234567890');
        expect(rows().slice(1, 3).flat()).toEqual(expect.arrayContaining([...'$<>|=+-%[]`{}&^']));
        expect(rows().slice(3).flat()).toEqual(expect.arrayContaining([...',.\'"()']));
        expect(rows()[2][8]).toBe('$');
        expect(new Set(rows().flat()).size).toBe(rows().flat().length);
        kb.setLayout('pinyin');
        expect(rows()[2][8]).toBe('$');
        expect(common.firstChild.textContent).toBe('Common');
        expect(width.textContent).toBe('Half');
        width.click();
        expect(common.firstChild.textContent).toBe('Common');
        expect(width.textContent).toBe('Full');
        expect(rows()[0].join('')).toBe('1234567890');
        expect(rows().slice(1, 3).flat()).toEqual(expect.arrayContaining([...'［］｀｛｝＆＾']));
        expect(rows().slice(3).flat()).toEqual(expect.arrayContaining([...'，。‘’“”（）']));
        expect(rows()[2][8]).toBe('＄');
        expect(new Set(rows().flat()).size).toBe(rows().flat().length);
        [...document.querySelectorAll('#symGrid button')].find(key => key.textContent === '＄').click();
        expect(await received()).toEqual(['＄']);
        kb.setSymLayout('terminal');
        expect(rows()[0][0]).toBe('~/');
        common.click();
        expect(rows()[2][8]).toBe('＄');
        common.click();
        expect(rows()[2][8]).toBe('$');
    });

    it('learns a confirmed automatic composition and handles long double-pinyin phrases', async () => {
        const lookup = createPinyinLookup('qu 去\nma 吗');
        const { kb } = makeKb({ lookup });
        kb.setLayout('pinyin');
        for (const key of 'quma ') kb.sendSoftKey(key);
        expect(await received()).toEqual(['去吗']);
        expect(JSON.parse(localStorage.getItem('terminal_kb_user_phrases'))).toEqual([{ text: '去吗', spelling: "qu'ma" }]);
        const phrase = { spelling: Array(30).fill('qu').join("'"), text: '去'.repeat(30) };
        expect(lookup('flypy', 'qv'.repeat(30), [phrase])[0]).toMatchObject({ text: phrase.text, learned: true });
    });

    it('moves among control rows, compact candidates, and an expanded list', async () => {
        const { kb } = makeKb({ lookup: inputLookup });
        kb.expandSoftKeyboard();
        kb.switchLayout();
        const full = document.getElementById('kbFull');
        const expand = document.getElementById('kbImeExpand');
        const clear = document.getElementById('kbImeClear');
        const type = reading => Array.from(reading).forEach(letter => kb.sendSoftKey(letter));
        expect(full.dataset.kbSurface).toBe('controls');
        type('ni');
        expect(full.dataset.kbSurface).toBe('ime');
        expand.click();
        expect(full.dataset.kbSurface).toBe('ime-expanded');
        expect(expand.getAttribute('aria-expanded')).toBe('true');
        expand.click();
        expect(full.dataset.kbSurface).toBe('ime');
        clear.click();
        expect(full.dataset.kbSurface).toBe('controls');
        expect(await received()).toEqual([]);
        type('nihao');
        expand.click();
        document.querySelector('#kbIme .kb-ime-candidates button').click();
        expect(full.dataset.kbSurface).toBe('controls');
        expect(await received()).toEqual(['你好']);
    });

    it('separates recognized syllables with spaces in preedit and guesses half-syllables in pinyin and shuangpin', () => {
        const { kb } = makeKb({ lookup: lookupPinyin });
        kb.setLayout('pinyin');
        const preedit = () => document.querySelector('#kbIme .kb-ime-input').textContent;
        const texts = () => [...document.querySelectorAll('#kbIme .kb-ime-candidates button')].map(b => b.textContent);
        const type = reading => Array.from(reading).forEach(ch => kb.sendSoftKey(ch));

        // Half-syllable completion in 全拼
        type('zh');
        expect(preedit()).toBe('zh');
        expect(texts().slice(0, 5)).toEqual(expect.arrayContaining(['这', '中']));
        kb._clearComposition();

        type('womend');
        expect(preedit()).toBe('wo men d');
        expect(texts()[0]).toBe('我们的');
        kb._clearComposition();

        type('chongmingm');
        expect(preedit()).toBe('chong ming m');
        expect(texts()[0]).toBe('重命名');
        kb._clearComposition();

        // Explicit apostrophe + partial syllable keeps valid syllables intact
        type("jian'tie'b");
        expect(preedit()).toBe('jian tie b');
        expect(texts()[0]).toBe('剪贴板');
        kb._clearComposition();

        // 双拼: 2-key syllable spacing + odd-length half-syllable completion
        kb.setLayout('shuangpin');
        type('v');
        expect(preedit()).toBe('v');
        expect(texts().slice(0, 5)).toEqual(expect.arrayContaining(['这', '中']));
        kb._clearComposition();

        type('vsg');
        expect(preedit()).toBe('vs g');
        expect(texts()[0]).toBe('中国');
        kb._clearComposition();

        type('ulpb');
        expect(preedit()).toBe('ul pb');
        expect(texts()[0]).toBe('双拼');
    });

    it('commits raw pinyin directly when entering a symbol or switching IME', async () => {
        const { kb, input } = makeKb({ lookup: inputLookup });
        kb.setLayout('pinyin');
        const type = reading => Array.from(reading).forEach(ch => kb.sendSoftKey(ch));

        // Punctuation key commits raw pinyin + symbol directly
        type('nihao.');
        expect(await received()).toEqual(['nihao.']);
        expect(kb._pinyinInput).toBe('');

        // Symbol layer key commits raw pinyin + symbol directly
        type('git');
        kb.sendSymKey('-', '-');
        expect(await received()).toEqual(['nihao.', 'git-']);
        expect(kb._pinyinInput).toBe('');

        // Flick-up alternate symbol commits raw pinyin + symbol directly
        type('abc');
        kb._sendAlternate('/');
        expect(await received()).toEqual(['nihao.', 'git-', 'abc/']);
        expect(kb._pinyinInput).toBe('');

        // Switching layout commits raw pinyin directly
        type('hello');
        kb.setLayout('qwerty');
        expect(await received()).toEqual(['nihao.', 'git-', 'abc/', 'hello']);
        expect(kb._pinyinInput).toBe('');

        // Switching to system keyboard commits raw pinyin directly
        kb.setLayout('shuangpin');
        type('nihc');
        kb.toggleLayoutMenu(document.getElementById('skGlobe'));
        [...document.querySelectorAll('#layoutMenu .lm-item:not([aria-pressed])')].at(-1).click();
        expect(await received()).toEqual(['nihao.', 'git-', 'abc/', 'hello', 'nihc']);
        expect(document.activeElement).toBe(input);
    });

});

describe('render & layouts', () => {
    it('setup renders the qwerty layer from LAYOUTS with uppercase labels', () => {
        const { kb } = makeKb();
        const letters = [...document.querySelectorAll('#qwertyLayer .kb-key[data-key]')];
        expect(letters.length).toBe(27); // 26 letters + merged '.'
        expect(letters.every(b => b.querySelector('.kb-main').textContent === b.dataset.key.toUpperCase())).toBe(true);
        expect(document.getElementById('skShift')).toBeTruthy();
        expect(document.getElementById('skGlobe')).toBeTruthy();
        // '.' 合并键:, 为 alt
        expect(document.querySelector('#qwertyLayer .kb-key[data-key="."] .kb-alt').textContent).toBe(',');
    });

    it('setLayout changes the current layout while retaining the saved default', () => {
        localStorage.setItem('terminal_kb_layout', 'qwerty');
        const { kb } = makeKb({ setup: false });
        kb.setLayout('azerty');
        expect(localStorage.getItem('terminal_kb_layout')).toBe('qwerty');
        expect(document.querySelector('#qwertyLayer .kb-key[data-key]')?.dataset.key).toBe('a');
        expect(() => kb.setLayout('nope')).not.toThrow();
        expect(kb._layout).toBe('azerty');
    });

    it('French alts: e popup candidates [3,é,è,ê,ë] + upper + lower, default sel = upper', () => {
        const { kb } = makeKb({ setup: false });
        kb.setLayout('qwerty-fr');
        kb.openPopup(document.querySelector('#qwertyLayer .kb-key[data-key="e"]'));
        expect([...document.querySelectorAll('#keyPopup .kp-item')].map(e => e.textContent))
            .toEqual(['3', 'é', 'è', 'ê', 'ë', 'E', 'e']);
        expect(document.querySelector('#keyPopup .kp-item.sel').textContent).toBe('E');
        kb.closePopup();
    });

    it('opens a separate number pad with digit, editing, and return keys', async () => {
        const { kb } = makeKb({ setup: false });
        kb.renderQwerty();
        const letters = document.getElementById('qwertyLayer');
        const symbols = document.getElementById('symbolLayer');
        const numbers = document.getElementById('numPadLayer');
        const [symbolsKey, numbersKey] = letters.lastChild.children;
        expect(symbolsKey.textContent).toBe('Sym');
        expect(numbersKey.textContent).toBe('123');
        symbolsKey.click();
        expect(symbols.style.display).toBe('block');
        expect(numbers.style.display).toBe('none');
        kb.toggleSymbolLayer();

        numbersKey.click();
        expect(numbers.style.display).toBe('block');
        expect(letters.style.display).toBe('none');
        expect(symbols.style.display).toBe('none');
        expect([...numbers.querySelectorAll('.kb-number')].map(key => key.textContent))
            .toEqual(['1', '2', '3', '4', '5', '6', '7', '8', '9', '0', '.']);
        for (const label of ['1', '0', '.', '+', '−', '⌫']) {
            [...numbers.querySelectorAll('button')].find(key => key.textContent === label).click();
        }
        numbers.querySelector('button[aria-label="Enter"]').click();
        expect(await received()).toEqual(['1', '0', '.', '+', '-', '\x7f', '\r']);
        numbers.querySelector('.kb-numpad-back').click();
        expect(letters.style.display).toBe('block');
        expect(numbers.style.display).toBe('none');
    });

    it('long-press Ctrl: 3×3 combo grid, center default ^C, 8-direction slide select', async () => {
        const { kb } = makeKb({ setup: false });
        const ctrl = document.getElementById('skCtrl');
        expect(ctrl.dataset.lp).toBe('combos');
        kb.openComboPopup(ctrl);
        const items = [...document.querySelectorAll('#keyPopup .kp-item')];
        expect(items.map(e => e.textContent))
            .toEqual(['^U', '^L', '^K', '^A', '^C', '^E', '^W', '^D', '^Z']);
        // 中心格 = 默认选中;原位松开(死区内)发送默认 ^C
        expect(document.querySelector('#keyPopup .kp-item.sel').textContent).toBe('^C');
        kb.closePopup();
        expect(await received()).toEqual(['\x03']);
        // 八方位拖选:位移方向定位格cell(含斜向),手指无需滑到格子上
        const dir = (dx, dy) => {
            kb._touchOrigin = { x: 100, y: 100 };
            kb.openComboPopup(ctrl);
            kb._popupMove({ clientX: 100 + dx, clientY: 100 + dy });
            const t = document.querySelector('#keyPopup .kp-item.sel').textContent;
            kb.closePopup(true);
            return t;
        };
        expect(dir(60, 0)).toBe('^E');    // 右
        expect(dir(-60, 0)).toBe('^A');   // 左
        expect(dir(0, -60)).toBe('^L');   // 上
        expect(dir(0, 60)).toBe('^D');    // 下
        expect(dir(-50, -50)).toBe('^U'); // 左上(斜向,距离 70.7px < 80 取消线)
        expect(dir(50, 50)).toBe('^Z');   // 右下(斜向)
        expect(dir(10, 5)).toBe('^C');    // 死区内回中心
        // 拖远渐变取消:一出 SHRINK_START(80px)即取消 — 清高亮、说明块
        // 显示、松手不发送;GONE_RADIUS(170)只是视觉完全消失点
        kb._touchOrigin = { x: 100, y: 100 };
        kb.openComboPopup(ctrl);
        kb._popupMove({ clientX: 160, clientY: 100 }); // 60px:选择区内,未缩小
        expect(document.getElementById('keyPopupInner').style.transform).toBe('');
        expect(kb._popup.cancelled).toBeFalsy();
        kb._popupMove({ clientX: 230, clientY: 100 }); // 130px:缩小中,已取消
        expect(document.getElementById('keyPopupInner').style.transform).toMatch(/scale\(0\.\d+\)/);
        expect(kb._popup.cancelled).toBe(true);
        expect(document.querySelector('#keyPopup .kp-item.sel')).toBeNull();
        expect(document.getElementById('keyPopup').classList.contains('kp-cancel')).toBe(true);
        kb._popupMove({ clientX: 300, clientY: 100 }); // 200px:完全消失(语义不变)
        expect(kb._popup.cancelled).toBe(true);
        kb.closePopup();
        expect(await received()).toEqual(['\x03']); // 仅此前的默认 ^C,取消未新增
        // 拖回范围内:取消态解除,恢复方位选择
        kb.openComboPopup(ctrl);
        kb._popupMove({ clientX: 160, clientY: 100 }); // 60px → 右
        expect(!kb._popup.cancelled).toBe(true);
        expect(document.querySelector('#keyPopup .kp-item.sel').textContent).toBe('^E');
        expect(document.getElementById('keyPopup').classList.contains('kp-cancel')).toBe(false);
        kb.closePopup(true);
    });

    it('letter popup drag-out cancels commit (same rule as combo grid)', async () => {
        const { kb } = makeKb({ setup: false });
        kb.renderQwerty();
        const e = document.querySelector('#qwertyLayer .kb-key[data-key="e"]');
        kb.openPopup(e);
        kb._touchOrigin = { x: 100, y: 100 };
        kb._popupMove({ clientX: 330, clientY: 130 }); // ~232px > 170(完全消失)
        expect(kb._popup.cancelled).toBe(true);
        kb.closePopup();
        expect(await received()).toEqual([]); // 原本原位松开会提交默认大写 E
    });

    it('layout menu lists all layouts, marks current, dismiss installed once', () => {
        const { kb } = makeKb({ setup: false });
        kb.setLayout('cyrillic');
        kb.toggleLayoutMenu(document.getElementById('skGlobe'));
        const items = [...document.querySelectorAll('#layoutMenu .lm-item:not([aria-pressed])')];
        expect(items.map(item => item.textContent)).toContain('System keyboard');
        expect(items.length).toBe(Object.keys(kb.LAYOUTS).length + 1);
        expect(items.find(i => i.classList.contains('active')).textContent).toBe('Cyrillic');
    });

    it('kb-config.json (independent config) loads via loadLayoutConfig; invalid rejected', () => {
        const cfg = JSON.parse(readSource('kb-config.json'));
        const { kb } = makeKb({ setup: false });
        // 完整真实配置整体换装 + 即时重渲染
        expect(kb.loadLayoutConfig(cfg)).toBe(true);
        expect(Object.keys(kb.LAYOUTS)).toEqual(Object.keys(cfg.layouts));
        expect(kb.SYM_TABS).toEqual(cfg.symTabs);
        expect(kb.SYM_LAYOUTS).toEqual(cfg.symLayouts);
        expect(kb.CTRL_COMBO_GRID).toEqual(cfg.ctrlComboGrid);
        expect(document.querySelectorAll('#qwertyLayer .kb-key[data-key]').length).toBeGreaterThan(0);
        // 增量换装:只注入新布局,其余段保持
        expect(kb.loadLayoutConfig({ layouts: { mini: { label: 'kb_layout_qwerty', rows: ['abc'] } } })).toBe(true);
        expect(Object.keys(kb.LAYOUTS)).toEqual(['mini']);
        expect(kb.SYM_TABS).toEqual(cfg.symTabs); // 未动的段保持
        expect(kb._layout).toBe('mini'); // 失效的当前布局回退到第一个
        // 非法配置拒绝且保持现值
        const before = kb.LAYOUTS;
        expect(kb.loadLayoutConfig(null)).toBe(false);
        expect(kb.loadLayoutConfig({ layouts: { bad: { label: 1, rows: 'x' } } })).toBe(false);
        expect(kb.loadLayoutConfig({ ctrlComboGrid: [[{}, {}, {}]] })).toBe(false); // 非 3×3
        expect(kb.LAYOUTS).toBe(before);
    });
});

describe('input semantics', () => {
    it('letters, shift one-shot, sticky caps, ctrl/alt combos', async () => {
        const { kb } = makeKb({ setup: false });
        kb.renderQwerty();
        kb.sendSoftKey('a');
        kb.toggleShiftOneShot();
        kb.sendSoftKey('a'); // one-shot: 大写后自动清除
        kb.sendSoftKey('a'); // 回到小写
        kb.lockShift();
        kb.sendSoftKey('b');
        kb.sendSoftKey('b'); // caps 粘滞:持续大写
        kb.toggleModifier('ctrl');
        kb.sendSoftKey('c');
        kb.toggleModifier('alt');
        kb.sendSoftKey('x');
        kb.sendCtrlKey('c');
        // caps 粘滞:alt+x 实际输出 ESC+X(大写)——与物理键盘 CapsLock 行为一致
        expect(await received()).toEqual(['a', 'A', 'a', 'B', 'B', '\x03', '\x1bX', '\x03']);
        // caps 不被 clearModifiers 清除
        kb.clearModifiers();
        expect(kb.modifiers.caps).toBe(true);
    });

    it('special keys produce exact escape sequences', async () => {
        const { kb } = makeKb({ setup: false });
        for (const k of ['Escape', 'Tab', 'Enter', 'Backspace', 'Delete', 'Home', 'End', 'PageUp', 'PageDown', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight']) kb.sendSoftKey(k);
        kb.toggleModifier('shift');
        kb.sendSoftKey('Tab'); // Shift+Tab = 反向 Tab
        kb.toggleModifier('ctrl');
        kb.sendSoftKey('Enter'); // Ctrl+Enter = LF
        expect(await received()).toEqual([
            '\x1b', '\t', '\r', '\x7f', '\x1b[3~', '\x1b[H', '\x1b[F', '\x1b[5~', '\x1b[6~',
            '\x1b[A', '\x1b[B', '\x1b[D', '\x1b[C', '\x1b[Z', '\n',
        ]);
    });

    it('modifier buttons toggle active class; caps shows locked style', () => {
        const { kb } = makeKb({ setup: false });
        kb.renderQwerty();
        kb.toggleModifier('ctrl');
        expect(document.getElementById('skCtrl').classList.contains('active')).toBe(true);
        expect(document.getElementById('skCtrl2').classList.contains('active')).toBe(true);
        kb.lockShift();
        expect(document.getElementById('skShift').classList.contains('locked')).toBe(true);
        kb.toggleShiftOneShot(); // 锁定态单击 = 解锁
        expect(document.getElementById('skShift').classList.contains('locked')).toBe(false);
    });

    it('host.canSend()=false swallows input silently', async () => {
        const { kb, app } = makeKb({ setup: false });
        app.ws = null;
        kb.sendSoftKey('a');
        kb.sendSymKey('x', 'x');
        kb.sendCtrlKey('c');
        expect(await received()).toEqual([]);
    });

});

describe('symbol layer & recent', () => {
    it('tabs render from SYM_TABS; vim tab labels are i18n keys, sequences via hint', () => {
        const { kb } = makeKb();
        kb.toggleSymbolLayer();
        const tabs = [...document.querySelectorAll('#symbolLayer .sym-tab')].map(tab => tab.dataset.sym);
        expect(tabs).toEqual(kb.SYM_TABS.map(tab => tab.id));
        expect(tabs.slice(0, 6)).toEqual(['common', 'recent', 'url', 'script', 'vim', 'terminal']);
        expect(tabs).not.toContain('sym');
        expect(tabs).toEqual(expect.arrayContaining([
            'quotes', 'currency', 'math', 'special', 'box', 'directions', 'numbers', 'pinyin', 'hiragana', 'katakana', 'greek',
        ]));
        kb.setSymLayout('vim');
        // _keyboardT 经 host.t;无 t 时回退英文中心词典(omtFallbackT)
        const hl = [...document.querySelectorAll('#symGrid .kb-key')].find(b => b.textContent === 'Hl Off');
        expect(hl).toBeTruthy();
        expect(hl.dataset.hint).toBe('<Esc>:noh<CR>');
        expect(hl.dataset.lp).toBe('hint');
    });

    it('recent tab: newest first, dedup, capped at 15, persisted', async () => {
        const { kb } = makeKb();
        kb.toggleSymbolLayer();
        for (let i = 0; i < 18; i++) kb.sendSymKey('k' + i, 'k' + i);
        kb.sendSymKey('k3', 'k3'); // 重复点击置顶
        expect((await received()).length).toBe(19);
        kb.setSymLayout('recent');
        const cells = [...document.querySelectorAll('#symGrid .kb-key')].map(b => b.textContent);
        expect(cells[0]).toBe('k3');
        expect(cells.length).toBe(15);
        expect(cells).not.toContain('k0');
    });

    it('recent tab keeps the 3-row panel height when empty (no term resize on tab switch)', () => {
        const { kb } = makeKb();
        kb.toggleSymbolLayer();
        localStorage.removeItem('terminal_kb_recent');
        kb.setSymLayout('recent');
        const grid = document.getElementById('symGrid');
        expect(grid.classList.contains('kb-symbol-recent')).toBe(true);
        expect(grid.style.getPropertyValue('--kb-symbol-rows')).toBe('3');
        expect(grid.querySelector('.sym-empty')).toBeTruthy();
        expect(grid.querySelectorAll('.kb-key')).toHaveLength(0);
    });

    it('recent skips common half-width keys in new and saved history and only widens multi-character labels', async () => {
        const { kb } = makeKb();
        kb.toggleSymbolLayer();
        kb.setSymLayout('common'); // 即使当前常用表已经切换为全角，也按半角表排除。
        const legacy = ['$', { t: '2', seq: '2' }, ',', { t: '＄', seq: '＄' }, '★', 'if'];
        localStorage.setItem('terminal_kb_recent', JSON.stringify(legacy));
        const leading = kb.SYM_LAYOUTS.common.slice(0, 3).flat();
        leading.forEach(char => kb.sendSymKey(char, char));
        expect(await received()).toEqual(leading);
        expect(JSON.parse(localStorage.getItem('terminal_kb_recent'))).toEqual(legacy);
        kb.setSymLayout('recent');
        expect([...document.querySelectorAll('#symGrid .kb-key')].map(b => b.textContent)).toEqual([',', '＄', '★', 'if']);
        kb.sendSymKey('↑', '↑');
        const keys = [...document.querySelectorAll('#symGrid .kb-key')];
        expect(keys.map(b => b.textContent)).toEqual(['↑', ',', '＄', '★', 'if']);
        expect(keys.filter(b => b.classList.contains('sym-recent-wide')).map(b => b.textContent)).toEqual(['if']);
        expect(document.querySelector('#symGrid .sym-empty')).toBeNull();
    });

    it('symbol mode final tab row matches the letter mode bottom-row height', () => {
        const { kb } = makeKb();
        kb.toggleSymbolLayer();
        const letterBottom = document.querySelector('#qwertyLayer > .kb-row:last-child');
        const symbolBottom = document.getElementById('symTabRow');
        expect(letterBottom.classList.contains('kb-letters')).toBe(true);
        expect(symbolBottom.querySelector('.sym-tab')).toBeTruthy();
        expect(symbolBottom.lastElementChild.dataset).toMatchObject({
            act: 'soft-key', argKey: 'Backspace', lp: 'repeat',
        });

        // jsdom does not lay out the full stylesheet, so compare the
        // declarations that drive the two rendered final rows.
        const letterRule = stylesSrc.match(
            /#softKeyboard \.kb-row\.kb-letters \.kb-key\s*\{([^}]*)\}/
        )?.[1];
        const symbolRule = stylesSrc.match(/#softKeyboard \.sym-tab\s*\{([^}]*)\}/)?.[1];
        const letterHeight = letterRule?.match(/\bheight\s*:\s*([^;]+)/)?.[1];
        const symbolHeight = symbolRule?.match(/\bheight\s*:\s*([^;]+)/)?.[1];
        expect(letterHeight).toBe('var(--kb-expanded-key-height)');
        expect(symbolHeight).toBe(letterHeight);
    });

    it('pads symbol mode to the active Kana layout height', () => {
        const { kb } = makeKb();
        kb.setLayout('kana');
        expect(document.querySelectorAll('#qwertyLayer > .kb-row')).toHaveLength(6);
        expect(document.getElementById('symGrid').style.getPropertyValue('--kb-symbol-rows')).toBe('5');
        kb.setSymLayout('terminal');
        expect(document.querySelectorAll('#symGrid > .kb-row')).toHaveLength(5);
        expect(document.querySelectorAll('#symbolLayer > .kb-row')).toHaveLength(1);

        kb.toggleSymbolLayer();
        expect(document.getElementById('qwertyLayer').style.display).toBe('none');
        expect(document.getElementById('symbolLayer').style.display).toBe('block');
    });

    it('bottom row: enter key renders the SVG corner-arrow icon (kb-enter)', () => {
        // U+21A9 文本符号在部分平台渲染过细/成豆腐,与 Shift 同策略改 SVG。
        const { kb } = makeKb({ setup: false });
        kb.renderQwerty();
        const enter = [...document.querySelectorAll('#qwertyLayer .kb-key')].pop();
        expect(enter.classList.contains('kb-enter')).toBe(true);
        expect(enter.querySelector('svg path')).toBeTruthy();
    });

    it('collapsed-layer enter key renders the SVG icon and is not overridden by i18n (data-i18n removed)', () => {
        const collapsedEnter = template.querySelector('#kbCollapsed .kb-key[data-arg-key="Enter"]');
        expect(collapsedEnter).toBeTruthy();
        expect(collapsedEnter.classList.contains('kb-enter')).toBe(true);
        expect(collapsedEnter.querySelector('svg path')).toBeTruthy();
        expect(collapsedEnter.hasAttribute('data-i18n')).toBe(false);
        expect(collapsedEnter.hasAttribute('data-i18n-title')).toBe(true);
    });

    it('shift key renders the SVG icon (outline + lockline)', () => {
        const { kb } = makeKb({ setup: false });
        kb.renderQwerty();
        const shift = document.getElementById('skShift');
        expect(shift).toBeTruthy();
        expect(shift.querySelector('svg path')).toBeTruthy();
        expect(shift.querySelector('svg .lockline')).toBeTruthy();
        expect(kbSrc).not.toContain('&#x21E7;'); // 旧的 U+21E7 字符 icon 已移除
    });

    it('escape sequences use \\x1b, never the silent-e \\e escape (regression)', () => {
        expect(kbSrc).not.toContain("'\\e");
        expect(kbSrc).not.toContain('"\\e');
        expect(kbSrc).toContain("'\\x1b:noh\\r'");
        expect((kbSrc.match(/\\x1b/g) || []).length).toBeGreaterThan(10);
    });
});

describe('soft-input suppression', () => {
    it('suppressed host → inputmode=none + readOnly + blur', () => {
        const { kb, app, input: ta } = makeKb({ setup: false });
        app._frozen = true;
        ta.focus();
        kb._syncInputMode(ta);
        expect(ta.getAttribute('inputmode')).toBe('none');
        expect(ta.readOnly).toBe(true);
        expect(document.activeElement).not.toBe(ta);
    });

    it.each(['browser', 'ios'])('enables system input only when collapsed on %s', (platform) => {
        if (platform === 'ios') window.__OMT_SHELL__ = { platform, mobile_shell: true };
        const { kb } = makeKb({ setup: false });
        const ta = document.createElement('textarea');
        document.body.appendChild(ta);
        kb._syncInputMode(ta);
        expect(ta.getAttribute('inputmode')).toBe('');
        kb.toggleSoftKeyboard();
        kb._syncInputMode(ta);
        expect(ta.getAttribute('inputmode')).toBe('none');
        expect(ta.readOnly).toBe(false);
        kb.toggleSoftKeyboard();
        kb._syncInputMode(ta);
        expect(ta.getAttribute('inputmode')).toBe('');
    });

    it('blurs the terminal before re-enabling the system keyboard on collapse', () => {
        const { kb, input: ta } = makeKb({ setup: false });
        kb.expandSoftKeyboard();
        ta.focus();
        let modeAtBlur;
        ta.addEventListener('blur', () => { modeAtBlur = ta.getAttribute('inputmode'); });
        kb.collapseSoftKeyboard();
        expect(modeAtBlur).toBe('none');
        expect(ta.getAttribute('inputmode')).toBe('');
        expect(document.activeElement).not.toBe(ta);
        ta.focus();
        expect(document.activeElement).toBe(ta);
    });

    it('移动端同步终端输入模式，桌面端不修改', () => {
        const { kb, app, input } = makeKb({ setup: false });
        kb._syncAllInputModes();
        expect(input.getAttribute('inputmode')).toBe('');
        app.isMobile = false;
        input.removeAttribute('inputmode');
        kb._syncAllInputModes();
        expect(input.hasAttribute('inputmode')).toBe(false);
    });
});

describe('snippets', () => {
    it('escape/unescape round-trips \\n \\t and ESC', () => {
        const { kb } = makeKb({ setup: false });
        const raw = 'a\nb\tc\x1bd';
        expect(kb._snipUnescape(kb._snipEscape(raw))).toBe(raw);
        expect(kb._snipEscape(raw)).toBe('a\\nb\\tc\\ed');
    });

    it('sort mode: pin moves to top; order saved from DOM', () => {
        const { kb } = makeKb({ setup: false });
        kb.toggleSnippetPanel();
        const first = kb._loadSnippets()[0];
        kb.pinSnippet(first.id);
        expect(kb._loadSnippets()[0].id).toBe(first.id);
        kb.toggleSortMode();
        expect(document.getElementById('snippetPanel').classList.contains('sorting')).toBe(true);
        // 手动反转 DOM 顺序后落盘
        const list = document.getElementById('spList');
        [...list.querySelectorAll('.sp-item')].reverse().forEach(el => list.appendChild(el));
        kb._saveSnippetsOrderFromDom();
        const ids = kb._loadSnippets().map(s => s.id);
        const domIds = [...list.querySelectorAll('.sp-item')].map(el => Number(el.dataset.id));
        expect(ids).toEqual(domIds);
    });

    it('skips malformed snippet entries from localStorage instead of rendering them (R13b)', () => {
        const { kb } = makeKb({ setup: false });
        localStorage.setItem('terminal_snippets', JSON.stringify([
            { id: 1, label: 'ok', content: 'fine' },
            null,
            'not-an-object',
            { id: 2, label: 123, content: 'label not a string' },
            { id: 3, label: 'no content' },
            { id: '4"', label: 'string id', content: 'x' },
            { id: Number.NaN, label: 'nan id', content: 'x' },
            { id: 5, label: 'also ok', content: 'good' },
        ]));
        const loaded = kb._loadSnippets();
        expect(loaded.map(s => s.label)).toEqual(['ok', 'also ok']);
        kb.toggleSnippetPanel();
        const items = [...document.querySelectorAll('#spList .sp-item')];
        expect(items.map(el => el.dataset.id)).toEqual(['1', '5']);
    });

    it('keeps an intentionally empty snippet list empty (no default resurrection)', () => {
        const { kb } = makeKb({ setup: false });
        localStorage.setItem('terminal_snippets', '[]');
        expect(kb._loadSnippets()).toEqual([]);
        kb.toggleSnippetPanel();
        expect(document.querySelector('#spList .sp-empty')).toBeTruthy();
    });

    it('canonicalizes snippet ids so a quote-laden id cannot break out of the data-id attribute (R13b)', () => {
        const { kb } = makeKb({ setup: false });
        // Shape-valid entry with a number id that still renders safely; then a
        // hostile id smuggled past validation via a numeric-looking object.
        localStorage.setItem('terminal_snippets', JSON.stringify([
            { id: 6, label: 'legit', content: 'x' },
        ]));
        kb.toggleSnippetPanel();
        const el = document.querySelector('#spList .sp-item');
        expect(el.getAttribute('data-id')).toBe('6');
        // Direct render call with a quote-carrying id: attribute must stay intact.
        const hostile = [{ id: 7.5, label: 'a" onmouseover="alert(1)', content: '"><img src=x>' }];
        localStorage.setItem('terminal_snippets', JSON.stringify(hostile));
        kb._renderSnippets();
        const hEl = document.querySelector('#spList .sp-item');
        expect(hEl.getAttribute('data-id')).toBe('7.5');
        // The hostile label renders as TEXT (escaped), never as attributes.
        expect([...hEl.attributes].map(a => a.name).sort()).toEqual(['class', 'data-id']);
        expect(hEl.getAttribute('onmouseover')).toBe(null);
        expect(hEl.querySelector('.sp-label').textContent).toBe('a" onmouseover="alert(1)');
    });
});

describe('integration fragment contract', () => {
    it('keyboard.js delegates to the component and adapts the host', () => {
        const { kb, app } = makeKb({ lookup: lookupPinyin });
        expect(app._kb).toBeInstanceOf(SoftKeyboard);
        expect(kb._lookupPinyin).toBe(lookupPinyin);
        for (const entry of [
            'sendSoftKey', 'sendCtrlKey', 'toggleModifier', 'toggleSoftKeyboard',
            'collapseSoftKeyboard', 'toggleSymbolLayer', 'toggleSettingsPanel',
            'clearModifiers', '_syncAllInputModes', '_terminalSoftInputSuppressed',
            'switchToNativeKeyboard', 'toggleSnippetPanel', 'toggleSortMode',
            'startAddSnippet', 'startEditSnippet', 'saveSnippet', 'cancelSnippetForm',
            'deleteSnippet', 'pinSnippet', 'sendSnippet', 'insertSnippetChar',
            'setFlickGesture', 'setHaptic', 'setLpDelay', 'setScrubGain', 'setSlopGain',
        ]) {
            expect(app[entry], entry).toBeTypeOf('function');
        }
        expect(app.modifiers).toBe(app._kb.modifiers);
        expect(Object.getOwnPropertyDescriptor(KeyboardApp.prototype, 'modifiers').set).toBeUndefined();
    });

    it('uses the first available xterm cell width and rejects invalid sizes', () => {
        const { app, kb } = makeKb({ setup: false });
        const host = app._kbHost();
        expect(host.cursorCellWidth()).toBeUndefined();
        expect(kb._cursorCellWidth()).toBe(22);
        const dimensions = { css: { cell: { width: 10 } }, actualCellWidth: 11, cellWidth: 12 };
        app.term = { _core: { _renderService: { dimensions } } };
        expect(host.cursorCellWidth()).toBe(10);
        delete dimensions.css;
        expect(host.cursorCellWidth()).toBe(11);
        delete dimensions.actualCellWidth;
        expect(host.cursorCellWidth()).toBe(12);
        dimensions.cellWidth = 12.5;
        expect(kb._cursorCellWidth()).toBe(12.5);
        dimensions.cellWidth = 0;
        expect(host.cursorCellWidth()).toBeUndefined();
        expect(kb._cursorCellWidth()).toBe(22);
    });

    it('routes static keyboard actions and generated snippet actions to handlers', () => {
        const { app } = makeKb({ setup: false });
        const handlers = Object.assign({}, ...Object.values(app._dataActBody()), ...Object.values(app._dataActSoftKeyboard()));
        const actions = new Set([...template.querySelectorAll('[data-act]')].map(el => el.dataset.act));
        for (const [, action] of kbSrc.matchAll(/data-act="([a-z0-9-]+)"/g)) actions.add(action);
        expect(actions.size).toBeGreaterThan(0);
        for (const action of actions) expect(handlers[action], action).toBeTypeOf('function');

    });

    it('no fragment assigns this.modifiers (keyboard.js exposes a getter-only delegate)', () => {
        // An assignment to the getter-only delegate would break app initialization.
        const fragments = ['app.js', 'proto.js', 'crypto.js', 'e2e.js', 'trust.js', 'sessions.js',
            'dialog.js', 'terminal.js', 'sidebar.js', 'gestures_methods.js', 'devices.js',
            'files.js', 'downloads.js', 'help.js', 'settings.js', 'utils.js'];
        for (const f of fragments) {
            const src = readSource('js/' + f);
            expect(src.match(/this\.modifiers\s*=[^=]/), f).toBeNull();
        }
    });

    it('collapsed rows stay static with full labels (no Hm/PU/PD abbreviations)', () => {
        const collapsed = template.querySelector('#kbCollapsed');
        expect(collapsed).toBeTruthy();
        expect(collapsed.querySelector('[data-i18n="softkey_page_up"]')).toBeTruthy();
        expect(collapsed.querySelector('[data-i18n="softkey_page_down"]')).toBeTruthy();
        for (const short of ['Hm', 'PU', 'PD']) {
            expect([...collapsed.querySelectorAll('button')].map(b => b.textContent)).not.toContain(short);
        }
    });
});

describe('Alt combo grid & expand-key menu', () => {
    it('long-press Alt: 3×3 M-x grid, center default M-., ESC-prefixed sequences', async () => {
        const { kb } = makeKb({ setup: false });
        const alt = document.getElementById('skAlt');
        expect(alt.dataset.lp).toBe('combos');
        expect(alt.dataset.grid).toBe('alt'); // data-grid 选 Alt 网格
        kb.openComboPopup(alt);
        const items = [...document.querySelectorAll('#keyPopup .kp-item')];
        expect(items.map(e => e.textContent))
            .toEqual(['M-⌫', 'M-u', 'M-d', 'M-b', 'M-.', 'M-f', 'M-l', 'M-c', 'M-t']);
        // 中心格 = 默认(松手未滑动发送 M-.:上一命令末参数)
        expect(document.querySelector('#keyPopup .kp-item.sel').textContent).toBe('M-.');
        kb.closePopup();
        expect(await received()).toEqual(['\x1b.']);
        // 左中格 M-b(词←):readline Alt+b 的终端编码 = ESC 前缀
        kb._touchOrigin = { x: 100, y: 100 };
        kb.openComboPopup(alt);
        kb._popupMove({ clientX: 40, clientY: 100 });
        expect(document.querySelector('#keyPopup .kp-item.sel').textContent).toBe('M-b');
        kb.closePopup();
        expect(await received()).toEqual(['\x1b.', '\x1bb']);
        kb.closePopup(true);
        // 折叠/展开两层的 Alt 都走 alt 网格;Ctrl 不受 data-grid 影响
        expect(document.getElementById('skAlt2').dataset.grid).toBe('alt');
        kb.openComboPopup(document.getElementById('skCtrl'));
        expect([...document.querySelectorAll('#keyPopup .kp-item')].map(e => e.textContent)[4]).toBe('^C');
        kb.closePopup(true);
    });

    it('altComboGrid loads via kb-config and rejects non-3×3 shapes', () => {
        const cfg = JSON.parse(readSource('kb-config.json'));
        const { kb } = makeKb({ setup: false });
        expect(kb.loadLayoutConfig({ altComboGrid: cfg.altComboGrid })).toBe(true);
        expect(kb.ALT_COMBO_GRID).toEqual(cfg.altComboGrid);
        expect(kb.loadLayoutConfig({ altComboGrid: [['x']] })).toBe(false);
        expect(kb.loadLayoutConfig({ altComboGrid: 'nope' })).toBe(false);
    });

    it('shows the Normal View floating toggle above the layouts on both chooser buttons', () => {
        const { kb, app } = makeKb({ lookup: inputLookup });
        const menu = document.getElementById('layoutMenu');
        kb.toggleLayoutMenu(document.querySelector('#kbCollapsed [data-act="expand-soft-keyboard"]'));
        let toggle = menu.firstElementChild;
        expect(toggle.textContent).toBe('Floating mode');
        expect(toggle.getAttribute('aria-pressed')).toBe('false');
        expect(toggle.nextElementSibling.tagName).toBe('HR');
        toggle.click();
        expect(app._normalKeyboardFloats()).toBe(true);
        expect(menu.classList.contains('open')).toBe(false);
        kb.expandSoftKeyboard();
        kb.toggleLayoutMenu(document.getElementById('skGlobe'));
        toggle = menu.firstElementChild;
        expect(toggle.getAttribute('aria-pressed')).toBe('true');
        expect(toggle.querySelector('.lm-check').textContent).toBe('✓');
        expect(toggle.nextElementSibling.nextElementSibling.textContent).toBe('English');
    });

    it('expandKeyAction branches on _expandNative; tunable restores from localStorage', () => {
        const { kb, input } = makeKb();
        // 默认:短按 = 展开软键盘
        expect(kb._expandNative).toBe(false);
        kb.expandKeyAction();
        expect(document.getElementById('kbFull').style.display).toBe('block');
        expect(document.activeElement).not.toBe(input);
        // 开关后:短按 = 唤起系统键盘
        kb.setExpandNative(true);
        kb.collapseSoftKeyboard();
        kb.expandKeyAction();
        expect(document.activeElement).toBe(input);
        // host 未实现 switchToNativeKeyboard 时不抛错(可选契约)
        const bare = new SoftKeyboard({ isMobile: kb.host.isMobile });
        bare.setExpandNative(true);
        expect(() => bare.expandKeyAction()).not.toThrow();
        // 恢复:localStorage 置 1 → setup 后 _expandNative=true 且勾选框同步
        localStorage.setItem('terminal_kb_expand_native', '1');
        const restored = makeKb();
        expect(restored.kb._expandNative).toBe(true);
        expect(document.getElementById('setExpandNative').checked).toBe(true);
        restored.kb.setExpandNative(false);
        expect(document.getElementById('setExpandNative').checked).toBe(false);
        expect(localStorage.getItem('terminal_kb_expand_native')).toBe('0');
    });

    it('only combo shortcuts in the control rows and Shift show the long-press dot', () => {
        expect(stylesSrc).toContain('#softKeyboard :is(#kbCollapsed, #kbControls) > .kb-row .kb-key[data-lp="combos"]::after');
        expect(stylesSrc).toContain('#softKeyboard .kb-shift[data-lp]::after');
    });

    it('sends modified Tab from either control row', async () => {
        const { kb } = makeKb({ setup: false });
        kb.sendSoftKey('Tab');
        for (const layer of ['kbCollapsed', 'kbFull']) {
            const tab = document.querySelector(`#${layer} [data-arg-key="Tab"]`);
            expect(tab.dataset.lp).toBe('combos');
            kb._touchOrigin = { x: 100, y: 100 };
            for (const [x, y, label] of [[100, 100, 'Shift+Tab'], [100, 60, 'Ctrl+Tab'], [140, 100, 'Win+Tab'], [140, 60, 'Ctrl+Shift+Tab']]) {
                kb.openComboPopup(tab);
                expect(document.querySelectorAll('#keyPopup .kp-item')).toHaveLength(4);
                expect(document.querySelector('#keyPopup .sel')).toBe(document.querySelectorAll('#keyPopup .kp-item')[2]);
                kb._popupMove({ clientX: x, clientY: y });
                expect(document.querySelector('#keyPopup .sel').textContent).toBe(label);
                kb.closePopup();
            }
        }
        expect(await received()).toEqual(['\t', '\x1b[Z', '\x1b[27;5;9~', '\x1b[9;9u', '\x1b[27;6;9~',
            '\x1b[Z', '\x1b[27;5;9~', '\x1b[9;9u', '\x1b[27;6;9~']);
    });

    it('an intervening key ends a Shift tap sequence', async () => {
        const { kb } = makeKb({ setup: false });
        kb.renderQwerty();
        const shift = document.getElementById('skShift');
        shift.click();
        kb.sendSoftKey('a');
        shift.click();
        expect(await received()).toEqual(['A']);
        expect(kb.modifiers.caps).toBe(false);
        expect(kb.modifiers.shift).toBe(true);
    });
});
