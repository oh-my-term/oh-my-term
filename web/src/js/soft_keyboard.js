// Soft Keyboard v3 — 独立组件(可脱离 omta 在 harness/单测中迭代)。
//
// 通过 host 契约与宿主解耦(omta 的 TerminalApp 与 standalone harness 各自实现):
//   isMobile() -> bool        移动端判定(负责原生键盘与视口联动)
//   canSend() -> bool         输入通道就绪(omta: WS OPEN)
//   send(seq)                 把输入序列发往当前会话
//   requestFit(reason)        键盘布局变化后请求终端 refit
//   syncGeometry?()           visualViewport 变化时同步终端区域几何
//   syncNativeViewport?()     原生壳统一处理 viewport；返回 true 时跳过组件 refit
//   inputSuppressed() -> false|'freeze'|'selection' 终端拒输入态;
//                          'freeze' 可收起已打开的 IME,'selection' 不得收起
//                          (收起→viewport 重绘→选区漂移,见 _syncInputMode)
//   forEachTextarea(fn)       遍历各会话的 xterm textarea,fn(ta)
//   focusTerminal?()          发送后把焦点还给终端
//   cursorCellWidth()?        终端 cell 像素宽(左右滑跟手 scrub 的量化单位;
//                              缺省回退 22px)
//   switchToNativeKeyboard?() ▲ 展开键的"系统键盘"动作(omta: 收起软键盘并
//                              聚焦 textarea 唤起原生 IME);未实现则该格无动作
//   confirmDeletePinyinPhrase?(text) -> bool | Promise<bool>
//   t(key, vars)? / tHtml?    i18n(缺省回退英文中心词典,见 i18n.js omtModuleT)
//
// DOM 契约:#softKeyboard 及子结构见 body.html 的 "Soft Keyboard v3" 块;
// harness 页面由 scripts/gen-kb-harness.py 从同一 body.html/styles.css 切片,
// 保证组件看到的 DOM/CSS 与 omta 完全一致。

const PINYIN_LAYOUTS = {
    pinyin: 'kb_input_pinyin',
    shuangpin: 'kb_input_shuangpin',
};
const SHUANGPIN_SCHEMES = {
    flypy: 'kb_input_flypy',
    ziranma: 'kb_input_ziranma',
    sogou: 'kb_input_sogou',
    ziguang: 'kb_input_ziguang',
};
const LAYOUT_KEY_LABELS = {
    qwerty: 'En', pinyin: '全', shuangpin: '双',
    azerty: 'Fr', 'qwerty-fr': 'Fr', cyrillic: 'Ru', kana: 'Jp', dvorak: 'Dv',
};
const CLIPBOARD_HISTORY_LIMIT = 30;
const CLIPBOARD_TEXT_LIMIT = 16384;

const DEFAULT_KEYBOARD_LIST = ['qwerty', 'pinyin', 'shuangpin', 'system'];

const KEY_ROWS_HEIGHT = { min: 118, max: 222, step: 4, default: 158 };

export class SoftKeyboard {
    constructor(host, lookupPinyin = null) {
        this.host = host;
        this._lookupPinyin = lookupPinyin;
        this.modifiers = { ctrl: false, alt: false, shift: false, fn: false, caps: false };
        this._swiping = false;
        this._popup = null;
        this._touchOrigin = null;
        this._lpFired = false;
        this._lpConsumed = false;
        this._hintTimer = null;
        this._lastShiftTap = null;
        this._flickBadgeTimer = null;
        this._layoutMenuDismissInstalled = false;
        this._snipDragInstalled = false;
        this._snipDragging = false;
        this._editingSnippetId = null;
        // 组装页注入的 KB_CONFIG(闭包常量,Makefile assemble 把
        // web/src/kb-config.json 拼进本组件所在 script 块);独立环境
        // (vitest 直 import / 未注入的宿主)落到类内置默认。
        if (typeof KB_CONFIG !== 'undefined') this.loadLayoutConfig(KB_CONFIG, { rerender: false });
    }

    // 键盘布局配置:rows 驱动字母区(string = 纯键序列;{keys,indent,shift,bksp}
    // = 带缩进/Shift 位/退格位),alts = 本布局的上滑字符表。
    // alts 值:'x' = 简写(候选/上滑均为 x,下滑=大写);
    // { c, up, down } = 长按候选列表 + 上滑/下滑直出字符(down 缺省=大写)。
    // 新增布局只需在此加一项,底行与手势机制不变。
    LAYOUTS = {
        qwerty: {
            label: 'kb_layout_qwerty',
            rows: [
                'qwertyuiop',
                { keys: 'asdfghjkl', indent: true },
                { keys: 'zxcvbnm', shift: true, bksp: true },
            ],
            alts: {
                q: '1', w: '2', e: '3', r: '4', t: '5', y: '6', u: '7', i: '8', o: '9', p: '0',
                a: '-', s: '/', d: ':', f: ';', g: '(', h: ')', j: '~', k: "'", l: '"',
                z: '@', x: '_', c: '#', v: '&', b: '?', n: '!', m: '$',
                '.': ',',
            },
        },
        azerty: {
            label: 'kb_layout_azerty',
            rows: [
                'azertyuiop',
                { keys: 'qsdfghjklm', indent: true },
                { keys: 'wxcvbn', shift: true, bksp: true },
            ],
            alts: {
                a: '1', z: '2', r: '4', t: '5', y: '6',
                e: { c: ['3', 'é', 'è', 'ê', 'ë'], up: '3', down: 'é' },
                u: { c: ['7', 'ù', 'û', 'ü'], up: '7', down: 'ù' },
                i: { c: ['8', 'î', 'ï'], up: '8', down: 'î' },
                o: { c: ['9', 'œ', 'ô', 'ö'], up: '9', down: 'ô' },
                q: '-', s: '/', d: ':', f: ';', g: '(', h: ')', j: '~', k: "'", l: '"',
                w: 'é', x: 'è', v: 'à', b: 'ù', n: 'ô',
                c: { c: ['ç', 'Ç'], up: 'ç', down: 'Ç' },
                '.': ',',
            },
        },
        'qwerty-fr': {
            label: 'kb_layout_qwerty_fr',
            rows: [
                'qwertyuiop',
                { keys: 'asdfghjkl', indent: true },
                { keys: 'zxcvbnm', shift: true, bksp: true },
            ],
            alts: {
                q: '1', w: '2', r: '4', t: '5', y: '6',
                e: { c: ['3', 'é', 'è', 'ê', 'ë'], up: '3', down: 'é' }, // élève
                u: { c: ['7', 'ù', 'û', 'ü'], up: '7', down: 'ù' },
                i: { c: ['8', 'î', 'ï'], up: '8', down: 'î' },
                o: { c: ['9', 'œ', 'ô', 'ö'], up: '9', down: 'ô' }, // cœur / Noël
                a: { c: ['à', 'â', 'ä'], up: 'à', down: 'â' },
                s: 'è', d: 'ê', f: 'ë', g: 'à', h: 'â', j: 'ç', k: 'ù', l: 'û',
                z: 'î', x: 'ï',
                c: { c: ['#', 'ç', 'Ç'], up: '#', down: 'ç' }, // garçon
                v: 'ö', b: 'œ', n: 'É', m: 'Ç',
                '.': ',',
            },
        },
        cyrillic: {
            label: 'kb_layout_cyrillic',
            rows: [
                'йцукенгшщзхъ',
                { keys: 'фывапролджэ', indent: true },
                { keys: 'ячсмитьбю', shift: true, bksp: true },
            ],
            alts: {
                й: '1', ц: '2', у: '3', к: '4', е: '5', н: '6', г: '7', ш: '8', щ: '9', з: '0',
                ф: '-', ы: '/', в: ':', а: ';', п: '(', р: ')', о: '~', л: '"', д: 'э',
                я: '@', ч: '_', с: '#', м: '&', и: '?', т: '!', ь: '.',
                '.': ',',
            },
        },
        kana: {
            label: 'kb_layout_kana',
            rows: [
                'あいうえおかきくけこ',
                'さしすせそたちつてと',
                'なにぬねのはひふへほ',
                'まみむめもやゆよら',
                { keys: 'るれろわをんー、。', bksp: true },
            ],
            alts: { '.': ',' },
        }
    }

    // 符号层 tab 列表(详情见 SYM_LAYOUTS;recent 为动态组)
    SYM_TABS = [
        { id: 'common', t: 'sym_tab_common' },
        { id: 'recent', t: 'sym_tab_recent' },
        { id: 'url', t: 'sym_tab_url' },
        { id: 'script', t: 'sym_tab_script' },
        { id: 'vim', t: 'sym_tab_vim' },
        { id: 'terminal', t: 'sym_tab_terminal' },
        { id: 'quotes', t: 'sym_tab_quotes' },
        { id: 'currency', t: 'sym_tab_currency' },
        { id: 'math', t: 'sym_tab_math' },
        { id: 'special', t: 'sym_tab_special' },
        { id: 'box', t: 'sym_tab_box' },
        { id: 'directions', t: 'sym_tab_directions' },
        { id: 'numbers', t: 'sym_tab_numbers' },
        { id: 'pinyin', t: 'sym_tab_pinyin' },
        { id: 'hiragana', t: 'sym_tab_hiragana' },
        { id: 'katakana', t: 'sym_tab_katakana' },
        { id: 'greek', t: 'sym_tab_greek' },
    ]

    // Ctrl 长按候选:3×3 放射布局(纯数据结构,可随时外置为 JSON 配置)。
    // grid 为行数组 [row][col],中心 [1][1] = 默认值(^C);其余 8 格按
    // 八方位就近滑动选中(上下左右 + 斜向),每格都是一次短滑。
    // 列语义:左列=向行首方向(U 删到行首 / A 去行首 / W 删词),
    // 右列=向行尾方向(K 删到行尾 / E 去行尾);t = 键面,ch = 控制字符。
    CTRL_COMBO_GRID = [
        [{ t: '^U', ch: '\x15' }, { t: '^L', ch: '\x0c' }, { t: '^K', ch: '\x0b' }],
        [{ t: '^A', ch: '\x01' }, { t: '^C', ch: '\x03' }, { t: '^E', ch: '\x05' }],
        [{ t: '^W', ch: '\x17' }, { t: '^D', ch: '\x04' }, { t: '^Z', ch: '\x1a' }],
    ]

    // Alt 长按候选:与 Ctrl 网格同一套放射拖选机制(中心 = 松手默认值,
    // 此处 M-. 复用上一命令最后一个参数)。列语义沿用 Ctrl:左列=向行首
    // 方向(⌫ 删词← / b 词←),右列=向行尾方向(d 删词→ / f 词→),中列=
    // 词变换与参数复用。均为 readline/emacs 记法 M-x = Alt+x,终端编码为
    // ESC 前缀序列(Alt+Backspace = \x1b\x7f)。
    ALT_COMBO_GRID = [
        [{ t: 'M-⌫', ch: '\x1b\x7f' }, { t: 'M-u', ch: '\x1bu' }, { t: 'M-d', ch: '\x1bd' }],
        [{ t: 'M-b', ch: '\x1bb' }, { t: 'M-.', ch: '\x1b.' }, { t: 'M-f', ch: '\x1bf' }],
        [{ t: 'M-l', ch: '\x1bl' }, { t: 'M-c', ch: '\x1bc' }, { t: 'M-t', ch: '\x1bt' }],
    ]

    TAB_COMBO_GRID = [
        [{ t: 'Ctrl+Tab', ch: '\x1b[27;5;9~' }, { t: 'Ctrl+Shift+Tab', ch: '\x1b[27;6;9~' }],
        [{ t: 'Shift+Tab', ch: '\x1b[Z' }, { t: 'Win+Tab', ch: '\x1b[9;9u' }],
    ]

    // 符号层分组:字符串 = 显示即输入;对象 {t, seq} = 显示 t、发送 seq。
    // vim 组的 t 为 i18n 键(_keyboardT 对缺失键返回原文,序列键不受影响);
    // 全部序列以 ESC 开头(任意模式回 normal),:命令带 \r 执行。
    SYM_LAYOUTS = {
        // 常用的首行是数字，接着两行优先放终端常用标点。
        common: [
            ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"],
            ["-", "/", ":", ";", "[", "]", "|", "<", ">", "="],
            ["{", "}", "&", "^", "`", "*", "\\", "+", "$", "%"],
            [",", ".", "(", ")", "?", "!", "'", "\"", "@", "#"],
            ["_", "~"]
        ],
        'common-zh': [
            ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"],
            ["－", "／", "：", "；", "［", "］", "｜", "＜", "＞", "＝"],
            ["｛", "｝", "＆", "＾", "｀", "＊", "＼", "＋", "＄", "％"],
            ["，", "。", "（", "）", "？", "！", "‘", "’", "“", "”"],
            ["＠", "＃", "＿", "～", "、", "…", "—", "·", "￥"]
        ],
        quotes: [
            ["「", "」", "『", "』", "《", "》", "〈", "〉", "【", "】"],
            ["“", "”", "‘", "’", "〔", "〕", "〖", "〗", "«", "»"],
            ["(", ")", "[", "]", "{", "}", "<", ">", "\"", "'"],
            ["`", "〝", "〞", "‹", "›", "„", "‟", "‚", "‛"]
        ],
        currency: [
            ["$", "¥", "€", "£", "￥", "¢", "₩", "₹", "₽", "₿"],
            ["฿", "₫", "₱", "₪", "₺", "₴", "₦", "₲", "₡", "₭"],
            ["₮", "₵", "₸", "₾", "₼", "₢", "₣", "₤", "₥", "₧"],
            ["₨", "₳", "₠", "₯", "৳", "﷼", "ƒ", "¤"]
        ],
        math: [
            ["+", "-", "×", "÷", "=", "≠", "≈", "≤", "≥", "±"],
            ["∞", "√", "∛", "∑", "∏", "∫", "∂", "∇", "∆", "∈"],
            ["∉", "⊂", "⊃", "⊆", "⊇", "∩", "∪", "∅", "∧", "∨"],
            ["∀", "∃", "¬", "≡", "≅", "∝", "∠", "⊥", "⊕", "⊗"],
            ["⊙", "∴", "∵", "°", "′", "″", "‰", "‱", "−", "∓"],
            ["⋅", "∗", "⌈", "⌉", "⌊", "⌋", "≪", "≫", "∥", "∣"],
            ["µ", "℃", "℉"]
        ],
        special: [
            ["★", "☆", "✓", "✗", "✦", "✧", "✔", "✘", "☐", "☑"],
            ["○", "●", "□", "■", "◇", "◆", "◎", "◈", "▲", "▼"],
            ["◀", "▶", "◢", "◣", "◤", "◥", "♠", "♥", "♦", "♣"],
            ["♤", "♡", "♢", "♧", "♩", "♪", "♫", "♬", "☒", "✩"],
            ["♔", "♕", "♖", "♗", "♘", "♙", "♚", "♛", "♜", "♝"],
            ["♞", "♟", "▢", "▣", "▤", "▥", "▦", "▧", "▨", "▩"],
            ["◐", "◑", "◒", "◓", "©", "®", "™", "§", "¶", "†"],
            ["‡", "•", "ª", "º", "¨", "¦", "–", "々"]
        ],
        box: [
            ["─", "│", "┌", "┐", "└", "┘", "├", "┤", "┬", "┴"],
            ["┼", "╭", "╮", "╯", "╰", "═", "║", "╔", "╗", "╚"],
            ["╝", "╠", "╣", "╦", "╩", "╬", "━", "┃", "┄", "┅"],
            ["┆", "┇", "┈", "┉", "┊", "┋", "┍", "┎", "┏", "┑"],
            ["┒", "┓", "┕", "┖", "┗", "┙", "┚", "┛", "┝", "┞"],
            ["┟", "┠", "┡", "┢", "┣", "┥", "┦", "┧", "┨", "┩"],
            ["┪", "┫", "┭", "┮", "┯", "┰", "┱", "┲", "┳", "┵"],
            ["┶", "┷", "┸", "┹", "┺", "┻", "┽", "┾", "┿", "╀"],
            ["╁", "╂", "╃", "╄", "╅", "╆", "╇", "╈", "╉", "╊"],
            ["╋", "╌", "╍", "╎", "╏", "╒", "╓", "╕", "╖", "╘"],
            ["╙", "╛", "╜", "╞", "╟", "╡", "╢", "╤", "╥", "╧"],
            ["╨", "╪", "╫", "╱", "╲", "╳", "╴", "╵", "╶", "╷"],
            ["╸", "╹", "╺", "╻", "╼", "╽", "╾", "╿"]
        ],
        directions: [
            ["←", "↑", "→", "↓", "↔", "↕", "↖", "↗", "↘", "↙"],
            ["⇐", "⇑", "⇒", "⇓", "⇔", "⇕", "↩", "↪", "↰", "↱"],
            ["⇦", "⇧", "⇨", "⇩", "↲", "↳", "⇠", "⇡", "⇢", "⇣"]
        ],
        numbers: [
            ["①", "②", "③", "④", "⑤", "⑥", "⑦", "⑧", "⑨", "⑩"],
            ["⑪", "⑫", "⑬", "⑭", "⑮", "⑯", "⑰", "⑱", "⑲", "⑳"],
            ["⓪", "㉑", "㉒", "㉓", "㉔", "㉕", "㉖", "㉗", "㉘", "㉙"],
            ["㉚", "㉛", "㉜", "㉝", "㉞", "㉟", "㊱", "㊲", "㊳", "㊴"],
            ["㊵", "㊶", "㊷", "㊸", "㊹", "㊺", "㊻", "㊼", "㊽", "㊾"],
            ["㊿", "⑴", "⑵", "⑶", "⑷", "⑸", "⑹", "⑺", "⑻", "⑼"],
            ["⑽", "⑾", "⑿", "⒀", "⒁", "⒂", "⒃", "⒄", "⒅", "⒆"],
            ["⒇", "⒈", "⒉", "⒊", "⒋", "⒌", "⒍", "⒎", "⒏", "⒐"],
            ["⒑", "⒒", "⒓", "⒔", "⒕", "⒖", "⒗", "⒘", "⒙", "⒚"],
            ["⒛", "Ⅰ", "Ⅱ", "Ⅲ", "Ⅳ", "Ⅴ", "Ⅵ", "Ⅶ", "Ⅷ", "Ⅸ"],
            ["Ⅹ", "Ⅺ", "Ⅻ", "Ⅼ", "Ⅽ", "Ⅾ", "Ⅿ", "ⅰ", "ⅱ", "ⅲ"],
            ["ⅳ", "ⅴ", "ⅵ", "ⅶ", "ⅷ", "ⅸ", "ⅹ", "ⅺ", "ⅻ", "㈠"],
            ["㈡", "㈢", "㈣", "㈤", "㈥", "㈦", "㈧", "㈨", "㈩", "㊀"],
            ["㊁", "㊂", "㊃", "㊄", "㊅", "㊆", "㊇", "㊈", "㊉", "〇"],
            ["№"]
        ],
        pinyin: [
            ["ā", "á", "ǎ", "à", "ō", "ó", "ǒ", "ò", "ē", "é"],
            ["ě", "è", "ī", "í", "ǐ", "ì", "ū", "ú", "ǔ", "ù"],
            ["ǖ", "ǘ", "ǚ", "ǜ", "ü", "ê", "ń", "ň", "ǹ", "Ā"],
            ["Á", "Ǎ", "À", "Ō", "Ó", "Ǒ", "Ò", "Ē", "É", "Ě"],
            ["È", "Ī", "Í", "Ǐ", "Ì", "Ū", "Ú", "Ǔ", "Ù", "Ǖ"],
            ["Ǘ", "Ǚ", "Ǜ", "Ü", "Ê", "Ń", "Ň", "Ǹ", "â", "ä"],
            ["ë", "î", "ï", "ô", "ö", "û", "ç", "œ", "æ", "ÿ"],
            ["ø", "å", "ñ", "ã", "õ", "ý", "č", "š", "ž", "¿"],
            ["¡", "ř", "ź"]
        ],
        hiragana: [
            ["あ", "い", "う", "え", "お", "か", "き", "く", "け", "こ"],
            ["さ", "し", "す", "せ", "そ", "た", "ち", "つ", "て", "と"],
            ["な", "に", "ぬ", "ね", "の", "は", "ひ", "ふ", "へ", "ほ"],
            ["ま", "み", "む", "め", "も", "や", "ゆ", "よ", "ら", "り"],
            ["る", "れ", "ろ", "わ", "を", "ん", "ゐ", "ゑ"],
            ["ぁ", "ぃ", "ぅ", "ぇ", "ぉ", "ゃ", "ゅ", "ょ", "っ", "ゎ"],
            ["が", "ぎ", "ぐ", "げ", "ご", "ざ", "じ", "ず", "ぜ", "ぞ"],
            ["だ", "ぢ", "づ", "で", "ど", "ば", "び", "ぶ", "べ", "ぼ"],
            ["ぱ", "ぴ", "ぷ", "ぺ", "ぽ", "ゔ"],
            ["ー", "゛", "゜", "ゝ", "ゞ", "・"]
        ],
        katakana: [
            ["ア", "イ", "ウ", "エ", "オ", "カ", "キ", "ク", "ケ", "コ"],
            ["サ", "シ", "ス", "セ", "ソ", "タ", "チ", "ツ", "テ", "ト"],
            ["ナ", "ニ", "ヌ", "ネ", "ノ", "ハ", "ヒ", "フ", "ヘ", "ホ"],
            ["マ", "ミ", "ム", "メ", "モ", "ヤ", "ユ", "ヨ", "ラ", "リ"],
            ["ル", "レ", "ロ", "ワ", "ヲ", "ン", "ヰ", "ヱ"],
            ["ァ", "ィ", "ゥ", "ェ", "ォ", "ャ", "ュ", "ョ", "ッ", "ヮ"],
            ["ガ", "ギ", "グ", "ゲ", "ゴ", "ザ", "ジ", "ズ", "ゼ", "ゾ"],
            ["ダ", "ヂ", "ヅ", "デ", "ド", "バ", "ビ", "ブ", "ベ", "ボ"],
            ["パ", "ピ", "プ", "ペ", "ポ", "ヴ", "ヷ", "ヸ", "ヹ", "ヺ"],
            ["ー", "゛", "゜", "ヽ", "ヾ", "・"]
        ],
        greek: [
            ["Α", "Β", "Γ", "Δ", "Ε", "Ζ", "Η", "Θ", "Ι", "Κ"],
            ["Λ", "Μ", "Ν", "Ξ", "Ο", "Π", "Ρ", "Σ", "Τ", "Υ"],
            ["Φ", "Χ", "Ψ", "Ω", "α", "β", "γ", "δ", "ε", "ζ"],
            ["η", "θ", "ι", "κ", "λ", "μ", "ν", "ξ", "ο", "π"],
            ["ρ", "ς", "σ", "τ", "υ", "φ", "χ", "ψ", "ω", "Ά"],
            ["Έ", "Ή", "Ί", "Ό", "Ύ", "Ώ", "ά", "έ", "ή", "ί"],
            ["ό", "ύ", "ώ", "Ϊ", "Ϋ", "ϊ", "ϋ", "ΐ", "ΰ"]
        ],
        terminal: [
            ['~/', './', '../', '|', '>', '>>', '&&', '||'],
            ['$', '${}', '$()', "'", '"', '`', ';', '#'],
            ['*', '?', '[ ]', '<', '=', '2>&1', '\\', '!'],
        ],
        script: [
            ['if', 'then', 'elif', 'else', 'fi', 'esac'],
            ['for', 'in', 'do', 'done', 'while', 'until'],
            ['case', 'function', 'local', 'exit', 'echo', 'printf'],
        ],
        vim: [
            [
                { t: 'ggVGy', seq: '\x1bggVGy' },
                { t: 'ggdG', seq: '\x1bggdG' },
                { t: '%y', seq: '\x1b:%y\r' },
                { t: 'ciw', seq: '\x1bciw' },
                { t: 'ci"', seq: '\x1bci"' },
                { t: 'ci(', seq: '\x1bci(' },
            ],
            [
                { t: 'vim_hl_off', seq: '\x1b:noh\r' },
                { t: 'vim_wrap_on', seq: '\x1b:set wrap\r' },
                { t: 'vim_wrap_off', seq: '\x1b:set nowrap\r' },
                { t: 'vim_syn_on', seq: '\x1b:syntax on\r' },
                { t: 'vim_syn_off', seq: '\x1b:syntax off\r' },
                { t: 'vim_num_toggle', seq: '\x1b:set number!\r' },
            ],
            [
                { t: 'vim_utf8', seq: '\x1b:e! ++enc=utf-8\r' },
                { t: 'vim_sudo_w', seq: '\x1b:w !sudo tee % >/dev/null\r' },
                { t: 'e!', seq: '\x1b:e!\r' },
                { t: 'wq', seq: '\x1b:wq\r' },
                { t: 'q!', seq: '\x1b:q!\r' },
                { t: 'vim_sort', seq: '\x1b:%sort\r' },
            ],
        ],
        url: [
            ['http://', 'https://', 'www.', '.com', '.cn'],
            ['git', 'sudo', 'ssh', 'curl', 'wget'],
            ['{ }', '[ ]', '( )', '< >', '2>&1'],
        ],
    }

    _layout = 'qwerty';
    _defaultLayout = 'qwerty';
    _switchLayout = 'pinyin';
    _keyboardList = [];
    _shuangpinScheme = 'flypy';
    _pinyinInput = '';
    _pinyinCandidates = [];
    _pinyinParts = [];
    _physicalCompositionKeys = new Set();
    _userPinyinPhrases = [];
    _userPinyinFreq = new Map();
    _symLayout = 'common';
    _fullWidthSymbols = false;
    _sortMode = false;
    _flickEnabled = true;
    // 以下为可调项(键盘设置面板,localStorage 持久化,setter 见文件尾部):
    //   _scrubGain   滑动光标速度倍率(参考 feelime: 36px / speed,
    //                1×=36px/格, 2×=18px/格, 默认 3×=12px/格, 4×=9px, 5×=7.2px)
    //   _slopGain    起滑距离增益:冷启动阈值 38px / 精调 slop 14px 的倍率
    //   _lpDelay     长按触发基准间隔(popup/lock 用基准,repeat +50,hint +150)
    //   _haptic      震动反馈(长按候选/连发/锁定/上下滑直出等)
    //   _expandNative ▲ 展开键短按的默认动作:false=展开软键盘,
    //                true=唤起系统键盘
    _scrubGain = 3;
    _slopGain = 1;
    _lpDelay = 350;
    _haptic = true;
    _expandNative = false;
    // Hold 生命周期(每个按下的键一个 cancelHold,登记进 _activeHolds)。
    // 泄漏的 repeat interval 会持续向"按下时"以外的 session 发键 — 见
    // cancelAllHolds 注释;_holdGen 让 cancelAllHolds 之后在飞的回调失效。
    _activeHolds = new Set();
    _holdGen = 0;

    setup({ floating = false } = {}) {
        const mobile = this.host.isMobile();
        if (this._setupDone || (!mobile && !floating)) return;
        this._setupDone = true;

        // 恢复布局/手势设置并渲染各层(键由数据驱动,touch 绑定在 _bindKeyTouch)
        const defaultLayout = localStorage.getItem('terminal_kb_layout');
        const switchLayout = localStorage.getItem('terminal_kb_switch_layout');
        const savedScheme = [localStorage.getItem('terminal_kb_shuangpin'), defaultLayout, switchLayout]
            .find(id => Object.hasOwn(SHUANGPIN_SCHEMES, id));
        this._shuangpinScheme = savedScheme || 'flypy';
        const layout = id => Object.hasOwn(SHUANGPIN_SCHEMES, id) ? 'shuangpin' : id;
        this._restoreKeyboardList([layout(defaultLayout), layout(switchLayout)]);
        this._setLayoutPair(layout(defaultLayout), layout(switchLayout));
        this._layout = this._defaultLayout;
        this._userPinyinPhrases = this._readUserPinyinPhrases();
        this._userPinyinFreq = this._readUserPinyinFreq();
        this._schedulePinyinWarm();
        if (localStorage.getItem('terminal_kb_flick') === '0') {
            this._flickEnabled = false;
            const cb = document.getElementById('setFlick');
            if (cb) cb.checked = false;
        }
        this._restoreTunables();
        this._applyKeyRowsHeight(this._readKeyRowsHeight());
        this._syncSegUi();
        this.renderQwerty();
        this.renderSymTabs();
        this.renderSymGrid();
        const symbolTabs = document.getElementById('symTabs');
        symbolTabs.addEventListener('wheel', event => {
            if (event.ctrlKey || event.shiftKey || event.deltaX || symbolTabs.scrollWidth <= symbolTabs.clientWidth) return;
            const step = event.deltaMode === 1 ? 40 : event.deltaMode === 2 ? symbolTabs.clientWidth : 1;
            symbolTabs.scrollLeft += event.deltaY * step;
            event.preventDefault();
        }, { passive: false });
        const ime = document.getElementById('kbIme');
        if (ime) {
            ime.addEventListener('mousedown', event => event.preventDefault());
            document.getElementById('kbImeClear').addEventListener('click', () => this.cancelAllHolds());
            document.getElementById('kbImeExpand').addEventListener('click', () => {
                const expanded = document.getElementById('kbFull').dataset.kbSurface === 'ime-expanded';
                if (this._pinyinInput) this._setKeyboardSurface(expanded ? 'ime' : 'ime-expanded');
            });
        }

        if (mobile) document.getElementById('softKeyboard').style.display = 'block';
        this._swiping = false;
        this._bindSoftKeyboardKeys(document.querySelectorAll('#softKeyboard .kb-key:not(.kb-ime-actions button), #softKeyboard .sym-tab'));

        // Swipe/flick gestures on soft keyboard (works on buttons too)
        this._setupSwipeGestures(document.getElementById('softKeyboard'));
        this._setupClipboard();

        // Use visualViewport to handle virtual keyboard resize
        if (mobile && window.visualViewport) {
            const localRefit = () => {
                if (this.syncLibraryEditorViewport() || this.host.syncNativeViewport?.()) return;
                // iOS (gitea #10 keyboard mislayout): the IME bridge in app.js
                // (_installIosImeViewportBridge → _synthesizeIosImeInsets) is
                // the SINGLE owner of keyboard geometry there. This Android-era
                // direct path (#app height = vv.height, ignoring vv.offsetTop)
                // fights the bridge on every vv frame of the keyboard animation:
                // double shrink + mid-animation fits — exactly the "system Show
                // Keyboard → whole page jumps up and a huge gap opens" captured
                // in the 2026-10-27 screen recording. (The listener stays
                // installed after the built-in board collapses, so it also
                // fires for system-keyboard shows.)
                const si = window.__OMT_SHELL__ || null;
                if (si && si.mobile_shell === true && si.platform === 'ios') {
                    // Ownership handoff: if an early localRefit ran before
                    // __OMT_SHELL__ arrived (late-injection window), it may
                    // have written an inline #app height that the bridge
                    // never clears — strip it on our way out (codex review).
                    const appEl = document.getElementById('app');
                    if (appEl && appEl.style.height) appEl.style.height = '';
                    return;
                }
                const vh = window.visualViewport.height;
                document.getElementById('app').style.height = vh + 'px';
                this.host.syncGeometry?.();
                this.host.requestFit('visual-viewport');
            };
            window.visualViewport.addEventListener('resize', localRefit);
            window.visualViewport.addEventListener('scroll', localRefit);
            localRefit();
        }

        // 页面后台(息屏/切 app)时 Android 可能整个吞掉 touch 流 —
        // touchend/touchcancel 永不送达,hold 泄漏。回到前台前统一清空,
        // 防止恢复后 repeat 把 \r 打进切回来的 session。
        document.addEventListener('visibilitychange', () => {
            if (document.hidden) this.cancelAllHolds();
        });
        window.addEventListener('storage', event => {
            if (event.key !== null && event.key !== 'terminal_kb_user_phrases') return;
            this._userPinyinPhrases = this._readUserPinyinPhrases();
        this._userPinyinFreq = this._readUserPinyinFreq();
            if (this._pinyinInput) this._setComposition(this._pinyinInput);
        });
    }


    // 丢弃待选拼音，取消所有按键 hold(长按 arm timer + repeat interval)并让在飞的
    // 回调与迟到的 touchend 失效(_holdGen 代际 +1,touchend 按 touchstart
    // 时捕获的代际静默)。触发点:session 切换(terminal.js
    // connectTerminal → host.cancelKeyboardHolds)、软键盘收起/层切换/
    // 布局重渲染、面板覆盖、页面后台。为什么必须整体清:
    // touchend/touchcancel 只在按钮自身收到时清理,而 Android 系统手势
    // 抢走触摸/息屏/WebView 暂停可能让它们永不送达;泄漏的 Enter repeat
    // 每 80ms 向 host.send 读取的"当下" currentSessionId 发 \r — 切回
    // 正在等确认的 TUI(如 claude)时,第一个 \r 就把问题自动确认掉
    // (session 切换幻影回车,2026-09-02)。
    cancelAllHolds() {
        this._cancelKeyHolds();
        this._clearComposition();
        document.getElementById('layoutMenu')?.classList.remove('open');
        this._closeLibraryPanel();
    }

    _cancelKeyHolds() {
        this._holdGen++;
        this._lastShiftTap = null;
        const holds = [...this._activeHolds];
        this._activeHolds.clear();
        holds.forEach(cancel => cancel());
    }

    // 键级 touch 绑定:防抢焦点 + 长按行为(repeat/popup/lock/hint)。
    // 动态渲染的键(renderQwerty/renderSymGrid)也走这里。
    _bindKeyTouch(btn) {
        if (btn._kbBound || btn.closest('.kb-numpad-symbols, .kb-symbol-tabs')
            || (!btn.dataset.lp && btn.closest('.kb-symbol-scroll'))) return;
        btn._kbBound = true;
        btn.setAttribute('tabindex', '-1');
        const lp = btn.dataset.lp;
        if (lp === 'layouts') {
            btn.addEventListener('contextmenu', event => {
                event.preventDefault();
                if (event.pointerType !== 'touch') this.toggleLayoutMenu(btn);
            });
        }
        let holdTimer = null;
        let holdInterval = null;
        // 本次 touch 事务开始时的 hold 代际;cancelAllHolds 之后才送达的
        // touchend 属于已作废的事务,不得向"当下"的 session 补发最终按键。
        let touchGen = null;
        const cancelHold = () => {
            if (holdTimer) { clearTimeout(holdTimer); holdTimer = null; }
            if (holdInterval) { clearInterval(holdInterval); holdInterval = null; }
            this._activeHolds.delete(cancelHold);
        };
        if (lp === 'snippets') {
            let held = false;
            btn.addEventListener('pointerdown', event => {
                held = false;
                if (event.pointerType === 'touch' || event.button !== 0) return;
                this._activeHolds.add(cancelHold);
                holdTimer = setTimeout(() => {
                    held = true;
                    this.toggleSnippetPanel();
                }, this._lpDelay);
            });
            for (const type of ['pointerup', 'pointerleave', 'pointercancel']) {
                btn.addEventListener(type, event => {
                    if (event.pointerType !== 'touch') cancelHold();
                });
            }
            btn.addEventListener('click', event => {
                if (held && event.detail) event.stopPropagation();
            });
            btn.addEventListener('contextmenu', event => event.preventDefault());
        }
        btn.addEventListener('touchstart', (e) => {
            e.preventDefault(); // prevent focus change
            if (btn.id !== 'skShift') this._lastShiftTap = null;
            touchGen = this._holdGen;
            btn.classList.add('active-touch');
            this._lpFired = false;
            this.hideHint();
            const menu = document.getElementById('layoutMenu');
            if (lp !== 'layouts') menu?.classList.remove('open');
            this._touchOrigin = { x: e.touches[0].clientX, y: e.touches[0].clientY };
            // 长按行为一旦触发,本次 touch 专属长按交互(_lpConsumed):
            // 左右滑跟手 scrub 关闭直到松手,滑动用于 popup 拖选等。
            // 触发间隔 = _lpDelay(设置可调):popup/lock 用基准,repeat
            // +50,hint +150。
            if (lp) {
                // hold 属于按下时的代际;cancelAllHolds(切 session/收键盘/
                // 页面后台)后代际失效,迟到的 arm/repeat 不再落到别的 session。
                const gen = this._holdGen;
                this._activeHolds.add(cancelHold);
                const stale = () => gen !== this._holdGen;
                if (lp === 'repeat') {
                    // Start long-press repeat after _lpDelay+50ms, then repeat every 80ms
                    holdTimer = setTimeout(() => {
                        holdTimer = null;
                        if (stale() || this._swiping) return; // 手势已消费本次 touch
                        this._lpConsumed = true;
                        this._vibrate(10);
                        holdInterval = setInterval(() => {
                            if (stale()) { clearInterval(holdInterval); holdInterval = null; return; }
                            if (!this._swiping && !this._popup) btn.click();
                        }, 80);
                    }, this._lpDelay + 50);
                } else if (lp === 'popup') {
                    holdTimer = setTimeout(() => {
                        holdTimer = null;
                        if (stale() || this._swiping) return; // flick 手势已消费本次 touch
                        this._lpConsumed = true;
                        this._vibrate(15);
                        this.openPopup(btn);
                    }, this._lpDelay);
                } else if (lp === 'lock') {
                    holdTimer = setTimeout(() => {
                        holdTimer = null;
                        if (stale() || this._swiping) return;
                        this._lpConsumed = true;
                        this._lpFired = true;
                        this._vibrate(20);
                        this.lockShift();
                    }, this._lpDelay);
                } else if (lp === 'hint') {
                    // 长按看上屏序列(不发送),短按发送(_lpFired 复用"跳过 click"语义)
                    holdTimer = setTimeout(() => {
                        holdTimer = null;
                        if (stale() || this._swiping) return;
                        this._lpConsumed = true;
                        this._lpFired = true;
                        this._vibrate(15);
                        this.showHint(btn);
                    }, this._lpDelay + 150);
                } else if (lp === 'layouts' || lp === 'snippets') {
                    holdTimer = setTimeout(() => {
                        holdTimer = null;
                        if (stale() || this._swiping) return;
                        this._lpConsumed = true;
                        this._lpFired = true;
                        this._vibrate(15);
                        if (lp === 'layouts') this.toggleLayoutMenu(btn);
                        else this.toggleSnippetPanel();
                    }, this._lpDelay);
                } else if (lp === 'combos') {
                    // 长按 Ctrl/Alt/Tab：data-grid 选网格，拖选提交。
                    holdTimer = setTimeout(() => {
                        holdTimer = null;
                        if (stale() || this._swiping) return;
                        this._lpConsumed = true;
                        this._vibrate(15);
                        this.openComboPopup(btn);
                    }, this._lpDelay);
                }
            }
        }, { passive: false });
        btn.addEventListener('touchend', (e) => {
            e.preventDefault();
            btn.classList.remove('active-touch');
            cancelHold();
            const staleTouch = touchGen !== null && touchGen !== this._holdGen;
            touchGen = null;
            if (staleTouch) {
                // 迟到的 touchend(事务已被 cancelAllHolds 作废):只做收尾,
                // popup 以 cancel 关闭,绝不提交/补发按键到切换后的 session。
                this._lpFired = false;
                if (this._popup) this.closePopup(true);
                return;
            }
            if (this._popup) {
                this.closePopup(); // commit 选择(或原字符)
                return;
            }
            if (this._lpFired) { this._lpFired = false; return; }
            if (!this._swiping) btn.click(); // skip click if user was swiping
        }, { passive: false });
        btn.addEventListener('touchcancel', () => {
            btn.classList.remove('active-touch');
            cancelHold();
            touchGen = null;
            if (this._popup) this.closePopup(true);
        }, { passive: true });
        btn.addEventListener('touchmove', (e) => {
            // Cancel hold only if finger moves outside the key element
            const touch = e.touches[0];
            const el = document.elementFromPoint(touch.clientX, touch.clientY);
            if (el !== btn && !btn.contains(el)) {
                cancelHold();
            }
        }, { passive: true });
    }

    _bindSoftKeyboardKeys(nodes) {
        // 兼容 selector 字符串与 NodeList(setup 传入的是查询结果)
        (typeof nodes === 'string' ? document.querySelectorAll(nodes) : nodes)
            .forEach(btn => this._bindKeyTouch(btn));
    }

    _vibrate(ms) {
        if (!this._haptic) return; // 设置可关:震动反馈
        try { if (navigator.vibrate) navigator.vibrate(ms); } catch (e) { /* ignore */ }
    }

    // ===== 手势:左右滑=光标跟手 scrub · 上滑=alt · 下滑=大写 =====
    _setupSwipeGestures(el) {
        let originX, originY, originKey, originBtn;
        // scrub 态:量化 cell 宽(px/格)、已发送格数(带符号)、位置锚点
        let scrubCellW = 0, scrubSent = 0, scrubAnchor = 0;
        let touchStartAt = 0; // 长按等待 vs 长按滑动的判别用
        const THRESHOLD = 38; // 冷启动判别基准(参考 feelime 38px, ×_slopGain)
        const SCRUB_UNIT_BASE_PX = 36; // feelime 基准: 36 / speed (默认 3× = 12px/格)
        const SCRUB_CLAMP = 40; // 单次 move 事件的最大步数(防异常跳变)
        const PRECISION_SLOP = 14; // 按住后的精调起滑位移基准(×_slopGain)

        // 跟手 scrub:光标格数 = trunc((x - 锚点)/格宽),trunc 保证静止时
        // 零抖动、回滑一格像素位移回退一格。差值批量一次 send。
        const scrubTrack = (x) => {
            const cells = Math.trunc((x - scrubAnchor) / scrubCellW);
            let d = cells - scrubSent;
            if (d === 0) return;
            d = Math.max(-SCRUB_CLAMP, Math.min(SCRUB_CLAMP, d));
            scrubSent += d;
            this._sendLiteral(d > 0 ? '\x1b[C'.repeat(d) : '\x1b[D'.repeat(-d));
        };

        // flick 后使本次 touch 剩余部分全部静默(originX=null → move 忽略,
        // _swiping=true → 松开不触发 click、长按行为停住)
        const silenceTouch = () => {
            this._swiping = true;
            originX = originY = null;
            el.querySelectorAll('.active-touch').forEach(b => b.classList.remove('active-touch'));
        };

        // Capture phase so we see ALL touches including those on buttons
        el.addEventListener('touchstart', (e) => {
            if (e.target.closest('#kbLibraryPanel, .kb-library-editor, #kbSettingsPanel, #layoutMenu, .kb-ime, .kb-numpad-symbols, .kb-symbol-tabs, .kb-symbol-scroll')) {
                originX = null;
                return;
            }
            const t = e.touches[0];
            originX = t.clientX;
            originY = t.clientY;
            touchStartAt = performance.now();
            this._lpConsumed = false; // 新 touch:长按独占态复位
            const keyBtn = e.target.closest('.kb-key[data-key]');
            originKey = keyBtn ? keyBtn.dataset.key : null;
            originBtn = keyBtn || null;
            this._swiping = false;
        }, { passive: true, capture: true });

        // non-passive:popup 拖选时要阻止浏览器接管滚动(touchcancel 会静默取消 popup)
        el.addEventListener('touchmove', (e) => {
            // popup 打开时(长按已触发):滑动 = 拖选候选项(最近中心,上抬
            // >36px 快选首格),左右滑跟手 scrub 关闭直到松手(长按结束)
            if (this._popup) {
                e.preventDefault();
                this._popupMove(e.touches[0]);
                return;
            }
            // 其他长按行为(连发/锁定/序列提示)已触发:同样关闭 scrub
            if (this._lpConsumed) return;
            if (originX == null) return;
            const t = e.touches[0];

            if (!this._swiping) {
                const dx = t.clientX - originX;
                const dy = t.clientY - originY;
                // 起滑距离 = 基准 × _slopGain(设置可调);冷启动阈值 40px,
                // 精调 slop 14px(按住 ≥_lpDelay-30ms 后,先于长按触发)
                const th = THRESHOLD * this._slopGain;
                const slop = PRECISION_SLOP * this._slopGain;
                // 长按滑动:按住后横向滑 >slop 即刻起滑(精调 1~2 格的手感
                // 来源),不必等 40px;长按行为一旦先触发(_lpConsumed)则本
                // touch 不再 scrub。冷启动仍用 40px 判别(防误触与纠偏误起滑)
                const precision = touchStartAt > 0
                    && performance.now() - touchStartAt >= this._lpDelay - 30
                    && Math.abs(dx) > slop && Math.abs(dx) > Math.abs(dy);
                if (!precision && Math.sqrt(dx * dx + dy * dy) < th) return;
                this._swiping = true; // 位移超阈值:松开不再触发 click
                this.hideHint(); // 长按序列提示浮层(符号层)不再有意义
                el.querySelectorAll('.active-touch').forEach(b => b.classList.remove('active-touch'));

                if (dy <= -th && Math.abs(dy) >= Math.abs(dx)) {
                    // 字母键上滑 → alt text(提示动画可在设置中关闭,输入不受影响)
                    const cfg = originKey ? this._altCfg(originKey) : null;
                    const upCh = cfg ? cfg.up : null;
                    if (upCh) {
                        this._vibrate(10);
                        this._sendAlternate(upCh);
                        this.clearModifiers();
                        if (originBtn) this._showFlickBadge(originBtn, 'up', upCh);
                        silenceTouch();
                        return;
                    }
                    silenceTouch(); // 非字母键上滑:无动作,静默
                    return;
                }
                if (dy >= th && Math.abs(dy) >= Math.abs(dx)) {
                    // 字母键下滑 → 配置字符(缺省大写)
                    const downCh = originKey ? this._downChar(originKey) : null;
                    if (downCh) {
                        this._vibrate(10);
                        if (downCh === originKey.toUpperCase()) {
                            this.sendSoftKey(downCh);
                        } else {
                            this._sendLiteral(downCh);
                            this.clearModifiers();
                        }
                        if (originBtn) this._showFlickBadge(originBtn, 'down', downCh);
                        silenceTouch();
                        return;
                    }
                    silenceTouch();
                    return;
                }

                // 左右滑 → 跟手 scrub(参考 feelime: 固定阈值跨越定锚,
                // 36px / speed = 默认 12px/格;拼音组合中不触发光标滑动):
                if (this._pinyinInput) {
                    silenceTouch();
                    return;
                }
                scrubCellW = SCRUB_UNIT_BASE_PX / this._scrubGain;
                const dir = dx > 0 ? 1 : -1;
                const dist = Math.hypot(dx, dy) || th;
                const crossingX = originX + (dx / dist) * th;
                scrubAnchor = crossingX - dir * scrubCellW;
                scrubSent = 0;
                scrubTrack(t.clientX); // 起滑不震动:跟手是连续手势,震动打扰
            } else if (scrubCellW > 0) {
                scrubTrack(t.clientX); // 手指往回滑时光标对称回退
            }
        }, { capture: true });

        el.addEventListener('touchend', (e) => {
            if (this._swiping && scrubCellW > 0) {
                const t = e.changedTouches?.[0];
                if (t) scrubTrack(t.clientX);
            }
            originX = originY = null;
            scrubCellW = 0;
            scrubSent = 0;
            touchStartAt = 0;
            this._lpConsumed = false; // 长按结束:scrub 恢复可用
            setTimeout(() => { this._swiping = false; }, 0);
        }, { passive: true, capture: true });

        el.addEventListener('touchcancel', () => {
            originX = originY = null;
            scrubCellW = 0;
            scrubSent = 0;
            touchStartAt = 0;
            this._lpConsumed = false;
            setTimeout(() => { this._swiping = false; }, 0);
        }, { passive: true, capture: true });
    }

    // 终端 cell 像素宽(左右滑跟手 scrub 的量化单位):host 提供则用之,
    // 缺省回退经验值(约一个手机端等宽字符宽度)。
    _cursorCellWidth() {
        const w = this.host.cursorCellWidth?.();
        return (typeof w === 'number' && w > 0) ? w : 22;
    }

    // 上滑/下滑手势反馈:键旁浮现字符(主题强调色),短停留后整体淡出+方向飘出。
    // 设置关闭时仅隐藏动画,输入不受影响。
    _showFlickBadge(btn, dir, ch) {
        if (!this._flickEnabled) return;
        const el = document.getElementById('flickBadge');
        if (!el) return;
        // 无过渡重置到初始位置(避免连续 flick 时从上次飘出位置弹回)
        el.style.transition = 'none';
        el.textContent = ch;
        el.classList.remove('fade', 'up', 'down');
        el.classList.add('open');
        el.classList.toggle('up', dir === 'up');
        el.classList.toggle('down', dir === 'down');
        const r = btn.getBoundingClientRect();
        const w = el.offsetWidth, h = el.offsetHeight;
        let left = r.left + r.width / 2 - w / 2;
        left = Math.max(6, Math.min(left, window.innerWidth - w - 6));
        let top;
        if (dir === 'up') {
            top = r.top - h - 6; // 上滑:字符出现在键上方
            if (top < 44) top = r.bottom + 6;
        } else {
            top = r.bottom + 6; // 下滑:字符出现在键下方
            if (top + h > window.innerHeight - 4) top = r.top - h - 6;
        }
        el.style.left = left + 'px';
        el.style.top = top + 'px';
        void el.offsetWidth; // 强制 reflow,让过渡从新位置开始
        el.style.transition = '';
        clearTimeout(this._flickBadgeTimer);
        this._flickBadgeTimer = setTimeout(() => { // 短停留后整体淡出+飘出(总 400ms)
            el.classList.add('fade');
            this._flickBadgeTimer = setTimeout(() => el.classList.remove('open', 'fade'), 220);
        }, 200);
    }

    // ===== 键盘设置面板 =====
    toggleSettingsPanel() {
        this.cancelAllHolds(); // 面板覆盖键盘,底下按键的 touch 流被吞
        this._closeLayoutPicker?.();
        const panel = document.getElementById('kbSettingsPanel');
        if (panel.classList.toggle('open')) {
            const floating = panel.querySelector('[data-act="set-normal-floating-keyboard"]');
            const mode = this.host.normalFloatingKeyboardMode?.();
            if (floating) {
                floating.closest('label').hidden = typeof mode !== 'boolean';
                floating.checked = mode === true;
            }
            this.renderLayoutSettings(panel.querySelector('.kb-input-layouts'), panel.querySelector('.st-body'));
            this.renderHeightSettings(panel.querySelector('.kb-height-settings'), 'kbPanelHeight');
        }
    }

    _readKeyRowsHeight() {
        let height;
        try { height = Number(localStorage.getItem('terminal_kb_key_rows_height')); } catch (_) {}
        const { min, max, step } = KEY_ROWS_HEIGHT;
        return height >= min && height <= max && (height - min) % step === 0
            ? height : KEY_ROWS_HEIGHT.default;
    }

    _applyKeyRowsHeight(height) {
        // Four equal rows and the three existing 2px gaps. Floating resize
        // adds its own offset via --soft-key-height, as before.
        document.getElementById('softKeyboard')?.style.setProperty('--kb-configured-row-height', (height - 6) / 4 + 'px');
    }

    renderHeightSettings(container, inputId) {
        if (!container) return;
        const { min, max, step } = KEY_ROWS_HEIGHT;
        const height = this._readKeyRowsHeight();
        container.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <label class="st-row-title" for="${inputId}">${this._keyboardTHtml('kb_key_rows_height')}</label>
            <div class="settings-inline-field">
                <input id="${inputId}" type="range" min="${min}" max="${max}" step="${step}" value="${height}">
                <output for="${inputId}">${height} px</output>
                <button type="button" class="modal-btn">${this._keyboardTHtml('reset_to_default')}</button>
            </div>
        `);
        const input = container.querySelector('input');
        const sync = (slider, value) => {
            slider.nextElementSibling.textContent = value + ' px';
            slider.setAttribute('aria-valuetext', value + ' px');
        };
        sync(input, height);
        input.addEventListener('input', () => sync(input, input.valueAsNumber));

        const commit = value => {
            try {
                if (value === KEY_ROWS_HEIGHT.default) localStorage.removeItem('terminal_kb_key_rows_height');
                else localStorage.setItem('terminal_kb_key_rows_height', String(value));
            } catch (_) {}
            this._applyKeyRowsHeight(value);
            for (const slider of document.querySelectorAll('.kb-height-settings input[type="range"]')) {
                slider.value = value;
                sync(slider, value);
            }
            this.host.syncGeometry?.();
            this.host.requestFit?.('soft-keyboard');
        };
        input.addEventListener('change', () => commit(input.valueAsNumber));
        container.querySelector('button').addEventListener('click', () => commit(KEY_ROWS_HEIGHT.default));
    }

    setFlickGesture(on) {
        this._flickEnabled = on;
        localStorage.setItem('terminal_kb_flick', on ? '1' : '0');
    }

    // ===== 可调项(键盘设置面板):恢复 / setter / 分段 UI 同步 =====
    // 合法值集合既做校验也做 UI 对齐(分段按钮的 data-arg 与此一致)。
    _TUNABLES = {
        // pick 收到原始 localStorage 值(string)或 null(未存储);
        // 返回 null = 未存储/非法 → 用 dft。String(null)='null' 会把
        // "未存储"误判成 false,曾致震动默认被关(开关怎么开都不生效)。
        'terminal_kb_haptic': { pick: (v) => v === null ? null : v === '1', field: '_haptic', dft: true },
        'terminal_kb_expand_native': { pick: (v) => v === null ? null : v === '1', field: '_expandNative', dft: false },
        'terminal_kb_lp_delay': { pick: (v) => ['250', '350', '500'].includes(v) ? Number(v) : null, field: '_lpDelay', dft: 350 },
        'terminal_kb_scrub_gain': { pick: (v) => ['1', '2', '3', '4', '5'].includes(v) ? Number(v) : null, field: '_scrubGain', dft: 3 },
        'terminal_kb_slop_gain': { pick: (v) => ['0.7', '1', '1.5'].includes(v) ? Number(v) : null, field: '_slopGain', dft: 1 },
    };

    _restoreTunables() {
        for (const [key, cfg] of Object.entries(this._TUNABLES)) {
            try {
                const v = cfg.pick(localStorage.getItem(key));
                this[cfg.field] = v === null ? cfg.dft : v;
            } catch (e) { /* ignore */ }
        }
    }

    setHaptic(on) {
        this._haptic = on;
        localStorage.setItem('terminal_kb_haptic', on ? '1' : '0');
    }

    // ▲ 展开键默认动作开关：true 时短按唤起系统键盘。
    setExpandNative(on) {
        this._expandNative = on;
        localStorage.setItem('terminal_kb_expand_native', on ? '1' : '0');
        this._syncSegUi(); // 程序化设置时同步勾选框(与 setScrubGain 同模式)
    }

    setLpDelay(ms) {
        if (![250, 350, 500].includes(ms)) return;
        this._lpDelay = ms;
        localStorage.setItem('terminal_kb_lp_delay', String(ms));
        this._syncSegUi();
    }

    setScrubGain(gain) {
        if (![1, 2, 3, 4, 5].includes(gain)) return;
        this._scrubGain = gain;
        localStorage.setItem('terminal_kb_scrub_gain', String(gain));
        this._syncSegUi();
    }

    setSlopGain(gain) {
        if (![0.7, 1, 1.5].includes(gain)) return;
        this._slopGain = gain;
        localStorage.setItem('terminal_kb_slop_gain', String(gain));
        this._syncSegUi();
    }

    // 分段选项(kbSettingsPanel .st-seg)与组件当前值对齐(高亮 active)
    _syncSegUi() {
        const cur = {
            'lp-delay': this._lpDelay,
            'scrub-speed': this._scrubGain,
            'scrub-slop': this._slopGain,
        };
        document.querySelectorAll('#kbSettingsPanel .st-seg').forEach(seg => {
            const want = cur[seg.dataset.seg];
            if (want === undefined) return;
            seg.querySelectorAll('button').forEach(b => {
                const v = Number(b.dataset.argMs ?? b.dataset.argScale ?? b.dataset.argGain);
                b.classList.toggle('active', v === Number(want));
            });
        });
        const cb = document.getElementById('setHaptic');
        if (cb) cb.checked = this._haptic;
        const cbn = document.getElementById('setExpandNative');
        if (cbn) cbn.checked = this._expandNative;
    }

    // ===== 布局(alts 规范化访问) =====
    _alts() {
        return this._letterLayout().alts || {};
    }

    // alts 值规范化:'x' → { c:['x'], up:'x', down:null(回退大写) }
    _altCfg(key) {
        const a = this._alts()[key];
        if (a === undefined) return null;
        if (typeof a === 'string') return { c: [a], up: a, down: null };
        return a;
    }

    // 下滑输出字符:null = 回退为大写(无大写则无动作)
    _downChar(key) {
        const cfg = this._altCfg(key);
        if (cfg && cfg.down !== undefined && cfg.down !== null) return cfg.down;
        return key !== key.toUpperCase() ? key.toUpperCase() : null;
    }

    // ===== 布局渲染(字母区由 LAYOUTS 驱动;底行机制固定) =====
    renderQwerty() {
        const layer = document.getElementById('qwertyLayer');
        layer.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('');
        const mode = this._pinyinMode();

        const mkRow = (indent) => {
            const row = document.createElement('div');
            row.className = 'kb-row kb-letters' + (indent ? ' kb-indent' : '');
            layer.appendChild(row);
            return row;
        };
        const mkLetter = (k) => {
            const btn = document.createElement('button');
            btn.className = 'kb-key kb-letter';
            btn.setAttribute('data-key', k);
            const cfg = this._altCfg(k);
            if (cfg) btn.setAttribute('data-lp', 'popup');
            btn.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<span class="kb-alt"></span><span class="kb-main"></span>');
            btn.querySelector('.kb-alt').textContent = cfg ? cfg.up : '';
            btn.addEventListener('click', () => this.sendSoftKey(k));
            this._bindKeyTouch(btn);
            return btn;
        };
        const mkFnKey = (htmlText, onclick, opts) => {
            const btn = document.createElement('button');
            btn.className = 'kb-key kb-special' + (opts && opts.cls ? ' ' + opts.cls : '');
            btn.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(htmlText);
            if (opts && opts.lp) btn.setAttribute('data-lp', opts.lp);
            if (onclick) btn.addEventListener('click', onclick);
            this._bindKeyTouch(btn);
            return btn;
        };

        // 字母行
        for (const def of this._letterLayout().rows) {
            const r = typeof def === 'string' ? { keys: def } : def;
            const semicolon = (mode === 'sogou' || mode === 'ziguang') && r.keys === 'asdfghjkl';
            const row = mkRow(r.indent && !semicolon);
            if (r.shift && r.bksp && r.keys.length === 7) row.classList.add('kb-aligned-row');
            if (r.shift) {
                const s = document.createElement('button');
                s.className = 'kb-key kb-wide-1_5 kb-mod kb-icon kb-shift';
                s.id = 'skShift';
                s.setAttribute('data-lp', 'lock');
                s.setAttribute('data-i18n-title', 'softkey_shift');
                s.title = this._keyboardT('softkey_shift');
                s.setAttribute('aria-label', s.title); // SVG aria-hidden 后按钮需保留可访问名
                // iOS 风格轮廓箭头(SVG):U+21E7 在部分平台渲染过细、辨识
                // 度低;填充态(active)/锁定态(locked)由 CSS 切换,见 .kb-shift。
                s.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<svg viewBox="0 0 24 24" width="17" height="17" aria-hidden="true">'
                    + '<path d="M12 4 L20 13.5 H15.5 V19 H8.5 V13.5 H4 Z"/>'
                    + '<line class="lockline" x1="7" y1="21.5" x2="17" y2="21.5"/></svg>');
                s.addEventListener('click', () => this.toggleShiftOneShot());
                this._bindKeyTouch(s);
                row.appendChild(s);
            }
            for (const k of r.keys) row.appendChild(mkLetter(k));
            if (semicolon) row.appendChild(mkLetter(';'));
            if (r.bksp) {
                row.appendChild(mkFnKey('&#x232B;', () => this.sendSoftKey('Backspace'),
                    { cls: 'kb-icon kb-wide-1_5', lp: 'repeat' }));
            }
        }

        // 底行：符号、数字、标点、空格、布局、回车。
        const r4 = mkRow(false);
        r4.classList.add('kb-aligned-row');
        r4.appendChild(mkFnKey(this._keyboardTHtml('softkey_symbols'), () => this.toggleSymbolLayer(), { cls: 'kb-symbol-toggle' }));
        const numberPad = mkFnKey('123', () => this.showNumberPad());
        numberPad.title = this._keyboardT('softkey_number_pad');
        r4.appendChild(numberPad);
        r4.appendChild(mkLetter('.'));
        const space = mkFnKey('', () => this.sendSoftKey(' '), { cls: 'kb-space' });
        space.dataset.i18n = 'softkey_space';
        space.textContent = this._keyboardT('softkey_space');
        r4.appendChild(space);
        const globe = mkFnKey('', () => this.switchLayout(), { cls: 'kb-mod kb-wide-1_5', lp: 'layouts' });
        globe.id = 'skGlobe';
        globe.textContent = LAYOUT_KEY_LABELS[this._layout] || this._layout.slice(0, 2);
        globe.title = this._keyboardT('kb_input_switch');
        const active = this._availableLayouts().find(({ id }) => id === this._layout);
        globe.setAttribute('aria-label', this._keyboardT(active.label) + ' · ' + globe.title);
        r4.appendChild(globe);
        // Enter 图标:U+21A9/U+21B5 在部分平台渲染过细或成豆腐,与 Shift 同
        // 策略改 SVG 描边(经典"回车拐角箭头"),样式见 .kb-enter。
        r4.appendChild(mkFnKey('<svg viewBox="0 0 24 24" width="17" height="17" aria-hidden="true">'
            + '<path d="M17 5.5 V13 H8"/><path d="M11.5 9.5 L8 13 L11.5 16.5"/></svg>',
            () => this.sendSoftKey('Enter'), { cls: 'kb-icon kb-wide-1_5 kb-enter', lp: 'repeat' }));

        this.updateKeyLabels();
    }

    setLayout(name) {
        if (name === this._layout || !this._availableLayouts().some(({ id }) => id === name)) return;
        if (this._pinyinInput) this._commitRawPinyin();
        this.cancelAllHolds();
        this._layout = name;
        this.modifiers.caps = false;
        this.modifiers.fn = false;
        this.clearModifiers();
        this.renderQwerty();
        if (document.getElementById('symGrid')) this.renderSymGrid();
        this._refitAfterKeyboardChange();
        this._schedulePinyinWarm();
    }

    _schedulePinyinWarm() {
        const mode = this._pinyinMode();
        if (!mode || typeof this._lookupPinyin?.warm !== 'function') return;
        const schedule = typeof globalThis.requestIdleCallback === 'function'
            ? (fn) => globalThis.requestIdleCallback(fn, { timeout: 150 })
            : (fn) => setTimeout(fn, 0);
        schedule(() => {
            if (this._pinyinMode() === mode) {
                try { this._lookupPinyin.warm(mode); } catch (_) {}
            }
        });
    }

    _baseLayout() {
        return Object.hasOwn(this.LAYOUTS, 'qwerty') ? 'qwerty' : Object.keys(this.LAYOUTS)[0];
    }

    _pinyinMode() {
        if (!this._lookupPinyin) return null;
        if (this._layout === 'shuangpin') return this._shuangpinScheme;
        return this._layout === 'pinyin' ? 'pinyin' : null;
    }

    _letterLayout() {
        return this.LAYOUTS[this._pinyinMode() ? this._baseLayout() : this._layout];
    }

    _availableLayouts() {
        const base = this._baseLayout();
        return [
            { id: base, label: base === 'qwerty' ? 'kb_input_english' : this.LAYOUTS[base].label },
            ...Object.entries(this._lookupPinyin && base === 'qwerty' ? PINYIN_LAYOUTS : {})
                .map(([id, label]) => ({ id, label })),
            ...Object.entries(this.LAYOUTS).filter(([id]) => id !== base)
                .map(([id, { label }]) => ({ id, label })),
        ];
    }

    _setLayoutPair(defaultLayout, switchLayout) {
        const available = this._keyboardListEntries().filter(entry => entry.visible && entry.id !== 'system').map(({ id }) => id);
        this._defaultLayout = available.includes(defaultLayout) ? defaultLayout : this._baseLayout();
        const alternatives = available.filter(id => id !== this._defaultLayout);
        this._switchLayout = alternatives.includes(switchLayout) ? switchLayout : alternatives[0] || this._defaultLayout;
    }

    _keyboardListEntries() {
        const entries = new Map(this._availableLayouts().map(entry => [entry.id, entry]));
        if (this.host.isMobile() && this.host.switchToNativeKeyboard) {
            entries.set('system', { id: 'system', label: 'softkey_kb_native' });
        }
        const saved = new Map(this._keyboardList.map(({ id, visible }) => [id, visible]));
        const order = new Set([...saved.keys(), ...DEFAULT_KEYBOARD_LIST, ...entries.keys()]);
        return [...order].filter(id => entries.has(id)).map(id => ({
            ...entries.get(id),
            visible: id === this._baseLayout() || (saved.get(id) ?? (DEFAULT_KEYBOARD_LIST.includes(id) || !this._lookupPinyin)),
        }));
    }

    _restoreKeyboardList(legacyPair) {
        this._keyboardList = [];
        try {
            const saved = JSON.parse(localStorage.getItem('terminal_kb_layout_list') || 'null');
            if (Array.isArray(saved)) {
                this._keyboardList = saved.filter(entry => typeof entry?.id === 'string' && typeof entry.visible === 'boolean');
                return;
            }
        } catch (_) { /* revert to the defaults */ }
        this._keyboardList = this._keyboardListEntries().map(({ id, visible }) => ({
            id, visible: visible || legacyPair.includes(id),
        }));
    }

    _saveLayoutPair() {
        localStorage.setItem('terminal_kb_layout', this._defaultLayout);
        localStorage.setItem('terminal_kb_switch_layout', this._switchLayout);
    }

    renderLayoutSettings(container, page = container) {
        if (!container) return;
        this._closeLayoutPicker?.();
        page.classList.remove('kb-list-page-open');
        page.querySelector(':scope > .kb-list-page')?.remove();
        const entries = this._keyboardListEntries();
        const layouts = entries.filter(entry => entry.visible && entry.id !== 'system');
        const refreshPickers = [];
        const renderPicker = (key, title, field, entries, onPick) => {
            const row = document.createElement('div');
            row.className = 'kb-layout-picker';
            const caption = document.createElement('span');
            caption.dataset.i18n = title;
            caption.textContent = this._keyboardT(title);
            const control = document.createElement('div');
            control.className = 'kb-layout-picker-control';
            const trigger = document.createElement('button');
            trigger.type = 'button';
            trigger.className = 'kb-layout-picker-trigger';
            trigger.dataset.kbLayout = key;
            trigger.setAttribute('aria-expanded', 'false');
            trigger.disabled = entries.length < 2;
            const choices = document.createElement('div');
            choices.className = 'kb-layout-choices';
            choices.hidden = true;
            const dismiss = event => {
                if (!control.contains(event.target)) close();
            };
            const close = () => {
                choices.hidden = true;
                trigger.setAttribute('aria-expanded', 'false');
                document.removeEventListener('pointerdown', dismiss, true);
                this._closeLayoutPicker = null;
            };
            const options = entries.map(({ id, label }) => {
                const option = document.createElement('button');
                option.type = 'button';
                option.dataset.kbValue = id;
                option.dataset.i18n = label;
                option.textContent = this._keyboardT(label);
                option.addEventListener('click', () => {
                    onPick(id);
                    refreshPickers.forEach(refresh => refresh());
                    close();
                    trigger.focus({ preventScroll: true });
                });
                return option;
            });
            choices.append(...options);
            const refresh = () => {
                const { id, label } = entries.find(({ id }) => id === this[field]);
                trigger.dataset.kbValue = id;
                trigger.dataset.i18n = label;
                trigger.textContent = this._keyboardT(label);
                options.forEach(option => option.setAttribute('aria-pressed', String(option.dataset.kbValue === id)));
            };
            trigger.addEventListener('click', () => {
                const wasOpen = !choices.hidden;
                this._closeLayoutPicker?.();
                if (wasOpen) return;
                choices.hidden = false;
                const viewport = page.closest('#kbSettingsPanel .st-body, #settingsView')?.getBoundingClientRect();
                const anchor = trigger.getBoundingClientRect();
                const below = Math.max(0, Math.min(window.innerHeight, viewport?.bottom ?? window.innerHeight) - anchor.bottom - 4);
                const above = Math.max(0, anchor.top - Math.max(0, viewport?.top ?? 0) - 4);
                const placeAbove = below < Math.min(280, choices.scrollHeight + 2) && above > below;
                choices.classList.toggle('kb-layout-choices-above', placeAbove);
                choices.style.setProperty('--kb-layout-menu-space', `${placeAbove ? above : below}px`);
                trigger.setAttribute('aria-expanded', 'true');
                this._closeLayoutPicker = close;
                document.addEventListener('pointerdown', dismiss, true);
            });
            row.addEventListener('keydown', event => {
                if (event.key === 'Escape' && !choices.hidden) {
                    event.stopPropagation();
                    close();
                    trigger.focus({ preventScroll: true });
                }
            });
            refreshPickers.push(refresh);
            refresh();
            control.append(trigger, choices);
            row.append(caption, control);
            return row;
        };
        container.replaceChildren(
            renderPicker('default', 'kb_input_default', '_defaultLayout', layouts, id => {
                this._setLayoutPair(id, id === this._switchLayout ? this._defaultLayout : this._switchLayout);
                this._saveLayoutPair();
            }),
            renderPicker('switch', 'kb_input_alternate', '_switchLayout', layouts, id => {
                this._setLayoutPair(id === this._defaultLayout ? this._switchLayout : this._defaultLayout, id);
                this._saveLayoutPair();
            }),
        );

        if (entries.some(({ id }) => id === 'shuangpin')) {
            const schemes = Object.entries(SHUANGPIN_SCHEMES).map(([id, label]) => ({ id, label }));
            container.appendChild(renderPicker('scheme', 'kb_input_shuangpin_scheme', '_shuangpinScheme', schemes, id => {
                if (id === this._shuangpinScheme) return;
                this.cancelAllHolds();
                this._shuangpinScheme = id;
                localStorage.setItem('terminal_kb_shuangpin', id);
                if (this._layout === 'shuangpin') this.renderQwerty();
                this._schedulePinyinWarm();
            }));
        }

        const open = document.createElement('button');
        open.type = 'button';
        open.className = 'kb-layout-list-link';
        open.dataset.i18n = 'kb_input_keyboard_list';
        open.textContent = this._keyboardT('kb_input_keyboard_list');
        open.addEventListener('click', () => {
            this._closeLayoutPicker?.();
            const listPage = this._renderKeyboardListPage(() => {
                this.renderLayoutSettings(container, page);
                container.querySelector('.kb-layout-list-link')?.focus({ preventScroll: true });
            });
            page.appendChild(listPage);
            page.classList.add('kb-list-page-open');
            page.scrollTop = 0;
            listPage.querySelector('button').focus({ preventScroll: true });
        });
        container.appendChild(open);
    }

    _renderKeyboardListPage(onBack) {
        const view = document.createElement('section');
        view.className = 'kb-list-page';
        const header = document.createElement('div');
        header.className = 'kb-list-heading';
        const back = document.createElement('button');
        back.type = 'button';
        back.dataset.i18n = 'back';
        back.textContent = this._keyboardT('back');
        back.addEventListener('click', onBack);
        const title = document.createElement('strong');
        title.dataset.i18n = 'kb_input_keyboard_list';
        title.textContent = this._keyboardT('kb_input_keyboard_list');
        header.append(back, title);
        const list = document.createElement('ul');
        list.className = 'kb-layout-list';
        const save = () => {
            this._keyboardList = [...list.children].map(row => ({
                id: row.dataset.kbListId, visible: row.querySelector('input').checked,
            }));
            localStorage.setItem('terminal_kb_layout_list', JSON.stringify(this._keyboardList));
            this._setLayoutPair(this._defaultLayout, this._switchLayout);
            this._saveLayoutPair();
            if (!this._keyboardList.some(entry => entry.id === this._layout && entry.visible)) this.setLayout(this._defaultLayout);
        };
        for (const { id, label, visible } of this._keyboardListEntries()) {
            const row = document.createElement('li');
            row.dataset.kbListId = id;
            const toggle = document.createElement('label');
            const check = document.createElement('input');
            check.type = 'checkbox';
            check.className = 'kb-check';
            check.checked = visible;
            check.disabled = id === this._baseLayout();
            check.addEventListener('change', save);
            const name = document.createElement('span');
            name.dataset.i18n = label;
            name.textContent = this._keyboardT(label);
            toggle.append(check, name);
            const handle = document.createElement('button');
            handle.type = 'button';
            handle.className = 'kb-list-handle';
            handle.textContent = '☰';
            handle.title = this._keyboardT('kb_input_drag_layout', { keyboard: name.textContent });
            handle.setAttribute('aria-label', handle.title);
            handle.addEventListener('keydown', event => {
                const sibling = event.key === 'ArrowUp' ? row.previousElementSibling
                    : event.key === 'ArrowDown' ? row.nextElementSibling : null;
                if (!sibling) return;
                event.preventDefault();
                if (event.key === 'ArrowUp') sibling.before(row);
                else sibling.after(row);
                save();
                handle.focus({ preventScroll: true });
            });
            row.append(toggle, handle);
            list.appendChild(row);
        }
        this._bindKeyboardListDrag(list, save);
        view.append(header, list);
        return view;
    }

    _bindKeyboardListDrag(list, save) {
        let drag;
        list.addEventListener('pointerdown', event => {
            const handle = event.target.closest('.kb-list-handle');
            if (drag || !handle || event.button !== 0) return;
            event.preventDefault();
            const row = handle.parentElement;
            drag = { row, pointer: event.pointerId, order: [...list.children] };
            row.classList.add('kb-list-dragging');
            list.setPointerCapture(event.pointerId);
        });
        list.addEventListener('pointermove', event => {
            if (drag?.pointer !== event.pointerId) return;
            const before = [...list.children].find(row => {
                if (row === drag.row) return false;
                const bounds = row.getBoundingClientRect();
                return event.clientY < bounds.top + bounds.height / 2;
            });
            if ((before || null) !== drag.row.nextElementSibling) list.insertBefore(drag.row, before || null);
        });
        const finish = event => {
            if (drag?.pointer !== event.pointerId) return;
            drag.row.classList.remove('kb-list-dragging');
            if (event.type === 'pointerup') save();
            else list.append(...drag.order);
            drag = null;
        };
        for (const event of ['pointerup', 'pointercancel', 'lostpointercapture']) list.addEventListener(event, finish);
    }

    switchLayout() {
        this.setLayout(this._layout === this._defaultLayout ? this._switchLayout : this._defaultLayout);
    }

    // ===== 键位独立配置与运行时动态换装 =====
    // 配置来源:web/src/kb-config.json(assemble 注入 KB_CONFIG 闭包常量),
    // 结构与下方类内置默认一致,各段可省略(增量换装,省略段保持现值):
    //   layouts        { name: { label(i18n 键), rows[], alts{} } }
    //   symTabs        [{ id, t(i18n 键) }]，recent 由组件动态填充
    //   symLayouts     { 组名: [[格,…],…] } 格 = 字符串 | {t, seq}
    //   ctrlComboGrid  3×3 行数组 [{t, ch}],中心 [1][1] 为 Ctrl 长按默认
    //   altComboGrid   同上,Alt 长按网格(键上 data-grid="alt" 选用)
    // 运行时可用 loadLayoutConfig 整体/增量换装并即时重渲染(globe 菜单、
    // 符号层、组合键网格同步生效)。非法配置拒绝且保持现值。
    _validateLayoutConfig(cfg) {
        if (!cfg || typeof cfg !== 'object' || Array.isArray(cfg)) return false;
        if (cfg.layouts !== undefined) {
            if (!cfg.layouts || typeof cfg.layouts !== 'object' || Array.isArray(cfg.layouts)
                || !Object.keys(cfg.layouts).length) return false;
            for (const def of Object.values(cfg.layouts)) {
                if (!def || typeof def.label !== 'string' || !Array.isArray(def.rows)) return false;
            }
        }
        if (cfg.symTabs !== undefined && !Array.isArray(cfg.symTabs)) return false;
        if (cfg.symLayouts !== undefined) {
            if (!cfg.symLayouts || typeof cfg.symLayouts !== 'object' || Array.isArray(cfg.symLayouts)) return false;
            for (const rows of Object.values(cfg.symLayouts)) if (!Array.isArray(rows)) return false;
        }
        if (cfg.ctrlComboGrid !== undefined) {
            if (!Array.isArray(cfg.ctrlComboGrid) || cfg.ctrlComboGrid.length !== 3
                || cfg.ctrlComboGrid.some(r => !Array.isArray(r) || r.length !== 3)) return false;
        }
        if (cfg.altComboGrid !== undefined) {
            if (!Array.isArray(cfg.altComboGrid) || cfg.altComboGrid.length !== 3
                || cfg.altComboGrid.some(r => !Array.isArray(r) || r.length !== 3)) return false;
        }
        return true;
    }

    loadLayoutConfig(cfg, opts = {}) {
        if (!this._validateLayoutConfig(cfg)) return false;
        if (cfg.layouts) this.LAYOUTS = cfg.layouts;
        if (cfg.symTabs) this.SYM_TABS = cfg.symTabs;
        if (cfg.symLayouts) this.SYM_LAYOUTS = cfg.symLayouts;
        if (cfg.ctrlComboGrid) this.CTRL_COMBO_GRID = cfg.ctrlComboGrid;
        if (cfg.altComboGrid) this.ALT_COMBO_GRID = cfg.altComboGrid;
        // 换装后当前选择可能失效:回退到各自的第一个有效项
        this._setLayoutPair(this._defaultLayout, this._switchLayout);
        if (!this._availableLayouts().some(({ id }) => id === this._layout)) this._layout = this._defaultLayout;
        if (this._symLayout !== 'recent' && !this.SYM_LAYOUTS[this._symLayout]) {
            this._symLayout = 'common' in this.SYM_LAYOUTS ? 'common' : Object.keys(this.SYM_LAYOUTS)[0];
        }
        if (opts.rerender !== false && document.getElementById('qwertyLayer')) {
            this.cancelAllHolds();
            this.renderQwerty();
            this.renderSymTabs();
            this.renderSymGrid();
        }
        return true;
    }

    // 长按 Globe 或折叠状态的展开键，按设置中的顺序显示已勾选的键盘。
    toggleLayoutMenu(anchorBtn) {
        const menu = document.getElementById('layoutMenu');
        if (menu.classList.contains('open')) {
            menu.classList.remove('open');
            return;
        }
        if (!this._layoutMenuDismissInstalled) {
            this._layoutMenuDismissInstalled = true;
            const dismiss = (e) => {
                if (e.target.closest('#layoutMenu, [data-lp="layouts"]')) return;
                document.getElementById('layoutMenu').classList.remove('open');
            };
            document.addEventListener('touchstart', dismiss, { capture: true, passive: true });
            document.addEventListener('mousedown', dismiss, { capture: true });
        }
        menu.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('');
        const addItem = (label, action, active = false) => {
            const item = document.createElement('button');
            item.type = 'button';
            item.className = 'lm-item' + (active ? ' active' : '');
            item.textContent = this._keyboardT(label);
            item.addEventListener('click', () => {
                menu.classList.remove('open');
                action();
            });
            menu.appendChild(item);
            return item;
        };
        const floating = this.host.normalFloatingKeyboardMode?.();
        if (typeof floating === 'boolean') {
            const item = addItem('kb_floating_mode', () => this.host.toggleNormalFloatingKeyboard(), floating);
            item.setAttribute('aria-pressed', String(floating));
            const check = document.createElement('span');
            check.className = 'lm-check';
            check.setAttribute('aria-hidden', 'true');
            check.textContent = floating ? '✓' : '';
            item.prepend(check);
            const separator = document.createElement('hr');
            separator.className = 'lm-separator';
            menu.append(separator);
        }
        const fromCollapsed = anchorBtn.dataset.act === 'expand-soft-keyboard';
        this._keyboardListEntries().filter(entry => entry.visible).forEach(({ id, label }) => {
            const action = () => {
                if (id === 'system') {
                    if (this._pinyinInput) this._commitRawPinyin();
                    this.host.switchToNativeKeyboard();
                } else if (fromCollapsed) this.expandSoftKeyboard(id);
                else this.setLayout(id);
            };
            addItem(label, action, id === this._layout);
        });
        menu.classList.add('open');
        menu.style.maxHeight = '';
        const r = anchorBtn.getBoundingClientRect();
        const w = menu.offsetWidth, h = menu.offsetHeight;
        let left = r.left + r.width - w;
        left = Math.max(6, Math.min(left, window.innerWidth - w - 6));
        const topInset = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--omt-safe-top')) || 0;
        const viewport = window.visualViewport;
        const viewportTop = Math.max(topInset, viewport?.offsetTop || 0) + 6;
        const viewportBottom = (viewport?.offsetTop || 0) + (viewport?.height || window.innerHeight) - 6;
        const above = r.top - 8 - viewportTop;
        const below = viewportBottom - r.bottom - 8;
        const openAbove = above >= h || above >= below;
        const height = Math.max(0, Math.min(h, openAbove ? above : below));
        if (height < h) menu.style.maxHeight = height + 'px';
        menu.style.left = left + 'px';
        menu.style.top = (openAbove ? r.top - height - 8 : r.bottom + 8) + 'px';
    }

    // ===== 字母、符号、数字层 =====
    _showKeyLayer(id) {
        for (const name of ['qwertyLayer', 'symbolLayer', 'numPadLayer']) {
            const layer = document.getElementById(name);
            if (layer) layer.style.display = name === id ? 'block' : 'none';
        }
        this.cancelAllHolds();
        this._refitAfterKeyboardChange();
    }

    toggleSymbolLayer() {
        const sym = document.getElementById('symbolLayer');
        this._showKeyLayer(sym.style.display === 'none' ? 'symbolLayer' : 'qwertyLayer');
    }

    showNumberPad() {
        const layer = document.getElementById('numPadLayer');
        if (!layer) return;
        const grid = document.createElement('div');
        grid.className = 'kb-numpad';
        const makeKey = (label, press, { special = false, repeat = false, title = '' } = {}) => {
            const button = document.createElement('button');
            button.type = 'button';
            button.className = special ? 'kb-key kb-special' : 'kb-key kb-number';
            button.textContent = label;
            if (repeat) button.dataset.lp = 'repeat';
            if (title) button.title = this._keyboardT(title);
            button.addEventListener('click', press);
            return button;
        };
        const symbols = document.createElement('div');
        symbols.className = 'kb-numpad-symbols';
        for (const key of ['+', '/', '*', '%', '(', ')', '@', '#', '$', '&', '_', '=', ':', ';']) {
            symbols.append(makeKey(key, () => this.sendSoftKey(key), { special: true }));
        }
        const back = makeKey('←', () => this._showKeyLayer('qwertyLayer'), { special: true, title: 'softkey_letters' });
        back.classList.add('kb-numpad-back');
        back.setAttribute('aria-label', back.title);
        grid.append(symbols, back);
        const enter = makeKey('', () => this.sendSoftKey('Enter'), { special: true, repeat: true, title: 'softkey_enter' });
        enter.classList.add('kb-enter');
        enter.setAttribute('aria-label', enter.title);
        enter.append(document.querySelector('#kbCollapsed .kb-enter svg').cloneNode(true));
        const rows = [
            ['1', '2', '3', makeKey('−', () => this.sendSoftKey('-'), { special: true })],
            ['4', '5', '6', makeKey(this._keyboardT('softkey_space'), () => this.sendSoftKey(' '), { special: true })],
            ['7', '8', '9', makeKey('⌫', () => this.sendSoftKey('Backspace'), { special: true, repeat: true, title: 'softkey_backspace' })],
            [makeKey(this._keyboardT('softkey_symbols'), () => this._showKeyLayer('symbolLayer'), { special: true }),
                '0', '.', enter],
        ];
        for (const key of rows.flat()) grid.append(typeof key === 'string' ? makeKey(key, () => this.sendSoftKey(key)) : key);
        layer.replaceChildren(grid);
        this._bindSoftKeyboardKeys(grid.querySelectorAll('.kb-key'));
        this._showKeyLayer('numPadLayer');
    }

    setSymLayout(name) {
        if (name === 'common' && this._symLayout === name && this.SYM_LAYOUTS['common-zh']) {
            this._fullWidthSymbols = !this._fullWidthSymbols;
        }
        this._symLayout = name;
        document.querySelectorAll('#symbolLayer .sym-tab').forEach(t => {
            const selected = t.dataset.sym === name;
            t.classList.toggle('active', selected);
            t.setAttribute('aria-pressed', String(selected));
            const width = t.querySelector('.sym-width');
            if (width) width.textContent = this._keyboardT(this._fullWidthSymbols ? 'sym_full_width' : 'sym_half_width');
        });
        this.renderSymGrid();
    }

    renderSymTabs() {
        const strip = document.getElementById('symTabs');
        strip.replaceChildren();
        for (const t of this.SYM_TABS) {
            const b = document.createElement('button');
            const selected = t.id === this._symLayout;
            b.type = 'button';
            b.className = 'sym-tab' + (selected ? ' active' : '');
            b.dataset.sym = t.id;
            b.tabIndex = -1;
            b.setAttribute('aria-pressed', String(selected));
            b.textContent = this._keyboardT(t.t);
            if (t.id === 'common' && this.SYM_LAYOUTS['common-zh']) {
                const width = document.createElement('span');
                width.className = 'sym-width';
                width.textContent = this._keyboardT(this._fullWidthSymbols ? 'sym_full_width' : 'sym_half_width');
                b.append(width);
            }
            b.addEventListener('click', () => this.setSymLayout(t.id));
            strip.append(b);
        }
    }

    renderSymGrid() {
        const grid = document.getElementById('symGrid');
        grid.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('');
        const visibleRows = Math.max(3, this._letterLayout().rows.length);
        grid.style.setProperty('--kb-symbol-rows', visibleRows);
        grid.scrollTop = 0;
        const showRecent = this._symLayout === 'recent';
        grid.classList.toggle('kb-symbol-recent', showRecent);
        let rows;
        let emptyHint = null;
        if (showRecent) {
            const recent = this._loadRecent();
            rows = [recent];
            if (recent.length === 0) {
                emptyHint = document.createElement('div');
                emptyHint.className = 'sym-empty';
                emptyHint.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(this._keyboardTHtml('sym_recent_empty'));
            }
        } else {
            const fullWidth = this._symLayout === 'common' && this._fullWidthSymbols
                ? this.SYM_LAYOUTS['common-zh'] : null;
            rows = [...(fullWidth || this.SYM_LAYOUTS[this._symLayout] || [])];
        }
        // 长表滚动，短表补齐空行。切换分类时键盘和终端高度保持原位。
        grid.classList.toggle('kb-symbol-scroll', rows.length > visibleRows);
        if (!showRecent) {
            while (rows.length < visibleRows) rows.push([]);
        }
        rows.forEach((rowKeys, idx) => {
            const rowEl = document.createElement('div');
            rowEl.className = 'kb-row kb-letters';
            grid.appendChild(rowEl);
            rowKeys.forEach(cell => {
                const c = typeof cell === 'string' ? { t: cell, seq: cell } : cell;
                const btn = document.createElement('button');
                btn.tabIndex = -1;
                const label = this._keyboardT(c.t); // 非 i18n 键时原样返回
                btn.className = 'kb-key' + (label.length > 2 ? ' sym-multi' : '');
                if (showRecent && [...label].length > 1) btn.classList.add('sym-recent-wide');
                btn.textContent = label;
                if (typeof cell !== 'string') { // 组合键:长按看上屏序列(不发送),短按发送
                    btn.dataset.hint = this._seqReadable(c.seq);
                    btn.dataset.lp = 'hint';
                }
                btn.addEventListener('click', () => this.sendSymKey(c.t, c.seq));
                rowEl.appendChild(btn);
                this._bindKeyTouch(btn);
            });
            if (idx === 0 && emptyHint) rowEl.appendChild(emptyHint);
        });
    }

    // ===== 最近使用(符号层点击记录,localStorage) =====
    _recentExcludedSymbols() {
        const leading = (this.SYM_LAYOUTS.common ?? []).slice(0, 3).flat();
        return new Set(leading.filter(cell => typeof cell === 'string' && /^[\x20-\x7e]$/.test(cell)));
    }

    _loadRecent(excluded = this._recentExcludedSymbols()) {
        try {
            const raw = localStorage.getItem('terminal_kb_recent');
            if (raw) return JSON.parse(raw)
                .map(x => (typeof x === 'string' ? { t: x, seq: x } : x))
                .filter(x => typeof x?.t === 'string' && typeof x.seq === 'string'
                    && (x.t !== x.seq || !excluded.has(x.t)))
                .slice(0, 15);
        } catch (e) { /* ignore */ }
        return [];
    }

    _pushRecent(t, seq) {
        const excluded = this._recentExcludedSymbols();
        if (t === seq && excluded.has(t)) return;
        let r = this._loadRecent(excluded).filter(x => x.t !== t);
        r.unshift({ t, seq });
        if (r.length > 15) r = r.slice(0, 15);
        try { localStorage.setItem('terminal_kb_recent', JSON.stringify(r)); } catch (e) { /* ignore */ }
    }

    sendSymKey(t, seq) {
        if (!this.host.canSend()) return;
        this._pushRecent(t, seq);
        this._sendLiteral(seq);
        this.clearModifiers();
        // 停留在"最近"组时,重排让刚点的排最前
        if (this._symLayout === 'recent' &&
            document.getElementById('symbolLayer').style.display !== 'none') {
            this.renderSymGrid();
        }
    }

    // ===== 长按 popup(字母键):横排候选 = [...c 列表, 大写, 小写],默认选中大写 =====
    openPopup(btn) {
        if (this._swiping) return; // scrub/滑动进行中不弹候选条
        const key = btn.dataset.key;
        const cfg = this._altCfg(key);
        if (!cfg) return;
        const popup = document.getElementById('keyPopup');
        const inner = document.getElementById('keyPopupInner');
        inner.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('');
        inner.style.transform = '';
        inner.style.opacity = '';
        popup.classList.remove('kp-cancel');

        const chars = cfg.c.slice();
        const upper = key.toUpperCase();
        if (upper !== key) chars.push(upper); // 大写格
        chars.push(key); // 小写格(原位)

        const cells = [];
        chars.forEach((ch, i) => {
            const item = document.createElement('div');
            item.className = 'kp-item' + (i === 0 ? ' kp-alt' : '');
            item.textContent = ch;
            inner.appendChild(item);
            cells.push({ el: item, ch });
        });
        popup.classList.add('open');

        // 定位:键正上方,水平居中,clamp 到视口内
        const r = btn.getBoundingClientRect();
        const pw = popup.offsetWidth, ph = popup.offsetHeight;
        let left = r.left + r.width / 2 - pw / 2;
        left = Math.max(6, Math.min(left, window.innerWidth - pw - 6));
        let top = r.top - ph - 10;
        if (top < 44) top = 44;
        popup.style.left = left + 'px';
        popup.style.top = top + 'px';

        // 各格中心 x(最近中心选择用)
        cells.forEach(c => {
            const b = c.el.getBoundingClientRect();
            c.cx = b.left + b.width / 2;
        });
        this._popup = { key, cells, sel: null };
        // 默认选中大写格(倒数第二);无大写键选中末格
        this._setPopupSel(cells[cells.length - (upper !== key ? 2 : 1)].el);
    }

    _setPopupSel(el) {
        if (!this._popup || !el || el === this._popup.sel) return;
        this._popup.sel = el;
        this._popup.cells.forEach(c => c?.el.classList.toggle('sel', c.el === el));
    }

    // 组合键按方向拖选，原位松手发送中心格。
    openComboPopup(btn) {
        if (this._swiping) return;
        const popup = document.getElementById('keyPopup');
        const inner = document.getElementById('keyPopupInner');
        inner.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('');
        inner.style.transform = '';
        inner.style.opacity = '';
        popup.classList.remove('kp-cancel');
        const isTab = btn.dataset.grid === 'tab';
        const grid = isTab ? this.TAB_COMBO_GRID
            : btn.dataset.grid === 'alt' ? this.ALT_COMBO_GRID : this.CTRL_COMBO_GRID;
        const cells = [];
        grid.forEach(row => row.forEach(c => {
            const item = document.createElement('div');
            item.className = 'kp-item';
            item.textContent = c.t;
            inner.appendChild(item);
            cells.push({ el: item, ch: c.ch });
        }));
        popup.classList.add('open', 'kp-grid');
        popup.classList.toggle('kp-tab-grid', isTab);

        // 定位:与 openPopup 相同(键正上方,clamp 进视口)
        const r = btn.getBoundingClientRect();
        const pw = popup.offsetWidth, ph = popup.offsetHeight;
        let left = r.left + r.width / 2 - pw / 2;
        left = Math.max(6, Math.min(left, window.innerWidth - pw - 6));
        let top = r.top - ph - 10;
        if (top < 44) top = 44;
        popup.style.left = left + 'px';
        popup.style.top = top + 'px';
        this._popup = { key: null, cells, sel: null, grid: isTab ? 'tab' : true };
        this._setPopupSel(cells[isTab ? 2 : 4].el);
    }

    // 放射网格拖选:位移方向(八方位扇区)定位格cell,死区(20px)内回中心。
    // 手指无需真正滑到格子上 — 方向即选择,每格都是一次短滑。
    // 拖远渐变取消(_popupMove 统一处理):SHRINK_START = 取消半径(开始
    // 缩小即取消),GONE_RADIUS = 视觉完全消失点(纯反馈,语义同前)。
    POPUP_SHRINK_START = 80;
    POPUP_GONE_RADIUS = 170;
    _gridDirSelect(t) {
        const p = this._popup;
        const o = this._touchOrigin || { x: t.clientX, y: t.clientY };
        const dx = t.clientX - o.x;
        const dy = t.clientY - o.y;
        if (p.grid === 'tab') {
            const cell = p.cells[(dy <= -20 ? 0 : 2) + (dx >= 20 ? 1 : 0)];
            if (cell.el !== p.sel) {
                this._vibrate(8);
                this._setPopupSel(cell.el);
            }
            return;
        }
        let row = 1, col = 1;
        if (Math.hypot(dx, dy) >= 20) {
            // atan2(-dy, dx):0=右,逆时针为正;45° 一扇区,mod 8 归一 0..7
            // 扇区序 = [右,右上,上,左上,左,左下,下,右下] → 网格 [row][col]
            const sector = ((Math.round(Math.atan2(-dy, dx) / (Math.PI / 4)) % 8) + 8) % 8;
            [row, col] = [[1, 2], [0, 2], [0, 1], [0, 0], [1, 0], [2, 0], [2, 1], [2, 2]][sector];
        }
        const cell = p.cells[row * 3 + col];
        if (cell.el === p.sel) return;
        this._vibrate(8); // 换格反馈(受震动设置总闸)
        this._setPopupSel(cell.el);
    }

    _popupMove(t) {
        if (!this._popup) return;
        // 距离渐变取消(组合键网格与字母候选条同规则):拖出 SHRINK_START
        // 即进入取消态 — 清选中、上方说明块"松手取消发送"可见、松手不发送;
        // 同时内容层随距离连续缩小渐隐,到 GONE_RADIUS 完全消失(纯视觉
        // 反馈,取消语义已在 SHRINK_START 生效)。拖回范围内按比例恢复并
        // 继续选择。正常选格的短滑(30~60px)不受影响。
        const o = this._touchOrigin;
        const dist = o ? Math.hypot(t.clientX - o.x, t.clientY - o.y) : 0;
        const k = Math.max(0, Math.min(1, (dist - this.POPUP_SHRINK_START)
            / (this.POPUP_GONE_RADIUS - this.POPUP_SHRINK_START)));
        const inner = document.getElementById('keyPopupInner');
        inner.style.transform = k > 0 ? 'scale(' + (1 - k).toFixed(3) + ')' : '';
        inner.style.opacity = k > 0 ? (1 - 0.9 * k).toFixed(3) : '';
        const popupEl = document.getElementById('keyPopup');
        if (dist >= this.POPUP_SHRINK_START) {
            if (!this._popup.cancelled) {
                this._popup.cancelled = true;
                this._popup.sel = null;
                this._popup.cells.forEach(c => c?.el.classList.remove('sel'));
                popupEl.classList.add('kp-cancel');
                this._vibrate(15);
            }
            return;
        }
        if (this._popup.cancelled) {
            this._popup.cancelled = false;
            popupEl.classList.remove('kp-cancel');
        }
        if (this._popup.grid) { // 组合键网格:方位拖选
            this._gridDirSelect(t);
            return;
        }
        // 上滑超过阈值 → 选中第一个候选;左右滑取最近中心
        if (this._touchOrigin && this._touchOrigin.y - t.clientY > 36) {
            this._setPopupSel(this._popup.cells[0].el);
            return;
        }
        let best = null, bestD = Infinity;
        for (const c of this._popup.cells) {
            const d = Math.abs(t.clientX - c.cx);
            if (d < bestD) { bestD = d; best = c.el; }
        }
        this._setPopupSel(best);
    }

    closePopup(cancel) {
        const p = this._popup;
        if (!p) return;
        this._popup = null;
        const popup = document.getElementById('keyPopup');
        popup.classList.remove('open', 'kp-grid', 'kp-tab-grid', 'kp-cancel');
        const inner = document.getElementById('keyPopupInner');
        if (inner) { inner.style.transform = ''; inner.style.opacity = ''; }
        popup.querySelectorAll('.kp-item').forEach(el => el.classList.remove('sel'));
        if (cancel || p.cancelled) return; // 拖出取消:松手不发送任何内容
        const selCell = p.cells.find(c => c?.el === p.sel);
        if (selCell && selCell.ch !== undefined && selCell.ch !== p.key) {
            this._sendAlternate(selCell.ch);
            this.clearModifiers();
        } else if (p.key != null) {
            this.sendSoftKey(p.key); // 原位松开:主字符(或键本身=默认值)
        }
        // 组合键网格:默认选中中心格,松手必发送(中心 ^C/M-. 或拖选格)
    }

    // 序列 → vim 记法可读形式(<Esc>:noh<CR>)
    _seqReadable(seq) {
        let out = '';
        for (const ch of seq) {
            if (ch === '\x1b') out += '<Esc>';
            else if (ch === '\r') out += '<CR>';
            else if (ch === '\t') out += '<Tab>';
            else if (ch === '\n') out += '<LF>';
            else out += ch;
        }
        return out;
    }

    // 长按浮层:caption(效果)+ 实际上屏序列
    showHint(btn) {
        const el = document.getElementById('keyHint');
        el.querySelector('.kh-title').textContent = btn.textContent;
        el.querySelector('.kh-body').textContent = this._keyboardT('softkey_hint_sends') + btn.dataset.hint;
        el.classList.add('open');
        const r = btn.getBoundingClientRect();
        const w = el.offsetWidth, h = el.offsetHeight;
        let left = r.left + r.width / 2 - w / 2;
        left = Math.max(6, Math.min(left, window.innerWidth - w - 6));
        let top = r.top - h - 8;
        if (top < 44) top = r.bottom + 8;
        el.style.left = left + 'px';
        el.style.top = top + 'px';
        clearTimeout(this._hintTimer);
        this._hintTimer = setTimeout(() => this.hideHint(), 1800);
    }

    hideHint() {
        clearTimeout(this._hintTimer);
        this._hintTimer = null;
        const el = document.getElementById('keyHint');
        if (el) el.classList.remove('open');
    }

    // --- Soft Keyboard ---
    toggleModifier(mod) {
        this._lastShiftTap = null;
        this.modifiers[mod] = !this.modifiers[mod];
        // Update all buttons for this modifier
        const ids = {
            ctrl: ['skCtrl', 'skCtrl2'],
            alt: ['skAlt', 'skAlt2'],
            shift: ['skShift'],
        };
        (ids[mod] || []).forEach(id => {
            const el = document.getElementById(id);
            if (el) el.classList.toggle('active', this.modifiers[mod]);
        });
        if (mod === 'shift' || mod === 'caps') this.updateKeyLabels();
    }

    // Shift 单击一次性生效，500ms 内连击进入锁定，锁定时单击解锁。
    toggleShiftOneShot() {
        if (this.modifiers.caps) {
            this.unlockShift();
            return;
        }
        const now = performance.now();
        if (this._lastShiftTap !== null && now - this._lastShiftTap <= 500) {
            this.lockShift();
            return;
        }
        this._lastShiftTap = now;
        this.modifiers.shift = !this.modifiers.shift;
        const el = document.getElementById('skShift');
        el.classList.toggle('active', this.modifiers.shift);
        this.updateKeyLabels();
    }

    // Shift 长按 = 锁定 caps(输入字母持续大写,发送后不清除)
    lockShift() {
        this._lastShiftTap = null;
        this.modifiers.caps = true;
        this.modifiers.shift = false;
        const el = document.getElementById('skShift');
        el.classList.remove('active');
        el.classList.add('locked');
        // 图标为固定 SVG,锁定态(填充+底部横线)由 .kb-shift.locked 样式呈现
        this.updateKeyLabels();
    }

    unlockShift() {
        this._lastShiftTap = null;
        this.modifiers.caps = false;
        const el = document.getElementById('skShift');
        el.classList.remove('locked');
        this.updateKeyLabels();
    }

    updateKeyLabels() {
        // 键面恒显示大写(移动键盘习惯);输出大小写由 shift/caps 决定,与键面无关
        document.querySelectorAll('#softKeyboard .kb-key[data-key] .kb-main').forEach(main => {
            const key = main.closest('.kb-key').getAttribute('data-key');
            if (!key || key.length !== 1) return;
            main.textContent = key.toUpperCase();
        });
    }

    clearModifiers() {
        this._lastShiftTap = null;
        this.modifiers.ctrl = false;
        this.modifiers.alt = false;
        this.modifiers.shift = false;
        // caps is NOT cleared — sticky like real CapsLock
        ['skCtrl', 'skCtrl2', 'skAlt', 'skAlt2', 'skShift'].forEach(id => {
            const el = document.getElementById(id);
            if (el) el.classList.remove('active');
        });
        this.updateKeyLabels();
    }

    // Soft-input suppression: while the terminal cannot (or should not) accept
    // typed input, the xterm textarea must not summon the Android IME.
    // Suppressed while:
    //  - frozen (Freeze): input is refused, a keyboard is pointless
    //  - overlay-mode selection is active (drag or copy overlay): the IME
    //    would resize the viewport (dvh) and scramble the selection geometry
    // host.inputSuppressed() reports the REASON: 'freeze' may collapse an
    // already-open IME; 'selection' must keep IME VISIBILITY exactly as the
    // user left it — opening it breaks keyboard-neutrality of long-press,
    // collapsing it repaints the term area and drifts the live selection
    // away from its handles.
    _terminalSoftInputSuppressed() {
        return !!this.host.inputSuppressed();
    }

    // Sync inputmode on xterm textarea: "none" when soft KB expanded or input
    // is suppressed, "" when collapsed.
    // Writes are idempotent (same value = no write): a redundant
    // attribute-change on a FOCUSED editable makes Chromium re-evaluate the
    // input connection, which can raise or flicker the IME on its own.
    _syncInputMode(textarea) {
        if (!textarea) return;
        const suppressed = this.host.inputSuppressed();
        if (suppressed) {
            if (this._pinyinInput) this.cancelAllHolds();
            const focused = document.activeElement === textarea;
            if (suppressed === 'selection') {
                // A native IME that is already open stays open through a
                // selection — attribute flips/blurs here would collapse it
                // and repaint the term area.
                const imeOpen = document.documentElement
                    && document.documentElement.dataset
                    && document.documentElement.dataset.omtImeVisible === '1';
                // iOS extra conservatism (gitea #10): the floating/undocked
                // keyboard and the input-assistant strip do NOT shrink the
                // visualViewport, so omtImeVisible reads 0 while a system
                // keyboard is genuinely attached — blurring a focused
                // terminal on that false "no keyboard" collapses the IME and
                // repaints the term area mid-gesture. When in doubt on iOS,
                // keep the focus.
                const si = window.__OMT_SHELL__ || null;
                const iosShell = !!(si && si.mobile_shell === true && si.platform === 'ios');
                if (focused && (imeOpen || iosShell)) return;
                // Focused with no IME on screen (back-key dismissal keeps
                // focus): drop focus only. An accidental refocus later can
                // raise the IME the moment these attributes read back as
                // editable, so suppression ends in the canonical state:
                // unfocused + inputmode=none + readOnly.
                if (focused) textarea.blur();
            }
            if (textarea.getAttribute('inputmode') !== 'none') {
                textarea.setAttribute('inputmode', 'none');
            }
            // readOnly keeps the IME closed even where inputmode=none alone
            // is not honored; harmless while suppressed since input is
            // refused in these states anyway.
            if (!textarea.readOnly) textarea.readOnly = true;
            // Collapse a keyboard that is already up (freeze path).
            if (document.activeElement === textarea) textarea.blur();
            return;
        }
        if (textarea.readOnly) textarea.readOnly = false;
        const full = document.getElementById('kbFull');
        const expanded = full && full.style.display !== 'none'
            && full.closest('#softKeyboard')?.style.display !== 'none';
        // Collapsed = system keyboard allowed: tapping the terminal focuses
        // the textarea and the OS keyboard (with its assistant bar) comes up
        // on iOS too — spec 2026-08-31. Expanded = the full soft board takes
        // over and the system keyboard must stay down.
        const wantMode = expanded ? 'none' : '';
        // An ABSENT attribute equals "" semantically, but write the explicit
        // default once so state converges; afterwards this compare stays
        // silent — no repeated attribute-change on a possibly-focused
        // editable (Chromium re-evaluates the input connection each time).
        if (textarea.getAttribute('inputmode') !== wantMode) {
            textarea.setAttribute('inputmode', wantMode);
        }
    }

    _syncAllInputModes() {
        if (!this.host.isMobile()) return;
        this.host.forEachTextarea(ta => this._syncInputMode(ta));
    }

    toggleSoftKeyboard() {
        const full = document.getElementById('kbFull');
        if (full?.style.display === 'none') this.expandSoftKeyboard();
        else this.collapseSoftKeyboard();
    }

    // ▲ 展开键短按的默认动作由 setExpandNative 设置。
    // 只在折叠态被触发(▲ 只存在于折叠层),expandSoftKeyboard 即展开。
    expandKeyAction() {
        if (this.host.isMobile() && this._expandNative) {
            if (this._pinyinInput) this._commitRawPinyin();
            this.host.switchToNativeKeyboard?.();
        } else this.expandSoftKeyboard();
    }

    collapseSoftKeyboard() {
        const full = document.getElementById('kbFull');
        if (full && full.style.display !== 'none') {
            const focused = document.activeElement;
            this.host.forEachTextarea(ta => {
                // Clearing inputmode on a focused textarea can summon the IME.
                if (ta === focused) ta.blur();
            });
            full.style.display = 'none';
            full.closest('#softKeyboard')?.removeAttribute('data-expanded');
            const collapsed = document.getElementById('kbCollapsed');
            if (collapsed) collapsed.style.display = 'block';
            this.cancelAllHolds(); // 收起整板:touch 收尾可能被一起吞掉
            this._syncAllInputModes();
            this._refitAfterKeyboardChange();
            this.host.keyboardExpansionChanged?.(false);
        }
    }

    // 展开时可用长按菜单选中的布局，短按使用设置中的默认布局。
    expandSoftKeyboard(layout = this._defaultLayout) {
        const full = document.getElementById('kbFull');
        if (!full || full.style.display !== 'none') return;
        full.style.display = 'block';
        full.closest('#softKeyboard')?.setAttribute('data-expanded', '');
        document.getElementById('qwertyLayer').style.display = '';
        document.getElementById('symbolLayer').style.display = 'none';
        document.getElementById('numPadLayer').style.display = 'none';
        const collapsed = document.getElementById('kbCollapsed');
        if (collapsed) collapsed.style.display = 'none';
        if (this._layout !== layout) this.setLayout(layout);
        else {
            this.cancelAllHolds();
            this._refitAfterKeyboardChange();
        }
        this._syncAllInputModes();
        this.host.keyboardExpansionChanged?.(true);
    }

    _refitAfterKeyboardChange() {
        setTimeout(() => {
            this.host.requestFit('soft-keyboard');
        }, 50);
    }


    sendCtrlKey(key) {
        if (!this.host.canSend()) return;
        const code = key.toUpperCase().charCodeAt(0) - 64;
        this._sendLiteral(String.fromCharCode(code));
        this.host.focusTerminal?.();
    }

    _commitRawPinyin(suffix = '') {
        const raw = this._pinyinInput;
        if (!raw) return false;
        this._setComposition('');
        this.cancelAllHolds();
        if (!this.host.canSend() || this.host.inputSuppressed()) return true;
        this.host.send(raw + suffix);
        return true;
    }

    _sendLiteral(seq) {
        if (this._pinyinInput) {
            if (typeof seq === 'string' && seq && !seq.startsWith('\x1b')) {
                this._commitRawPinyin(seq);
                return;
            }
            this._clearComposition();
        }
        if (this._pinyinMode() && this.host.inputSuppressed()) return;
        this.host.send(seq);
    }

    _sendAlternate(seq) {
        if (seq === "'" && this._pinyinInput) this.sendSoftKey(seq);
        else this._sendLiteral(seq);
    }

    _setComposition(input) {
        this._pinyinInput = input;
        this._pinyinCandidates = input ? this._lookupPinyin(this._pinyinMode(), input, this._userPinyinPhrases, this._userPinyinFreq) : [];
        if (!input) this._pinyinParts = [];
        this._renderComposition();
    }

    _clearComposition() {
        if (this._pinyinInput) this._setComposition('');
    }

    _readUserPinyinPhrases() {
        try {
            const data = JSON.parse(localStorage.getItem('terminal_kb_user_phrases') || '[]');
            if (Array.isArray(data)) {
                return data.filter(entry => typeof entry?.text === 'string' && /^[\p{Script=Han}]{2,32}$/u.test(entry.text)
                    && typeof entry.spelling === 'string' && /^[a-z]{1,6}(?:'[a-z]{1,6}){1,31}$/.test(entry.spelling));
            }
        } catch (_) { /* a missing or unreadable dictionary starts empty */ }
        return [];
    }

    _saveUserPinyinPhrases(phrases) {
        this._userPinyinPhrases = phrases;
        try { localStorage.setItem('terminal_kb_user_phrases', JSON.stringify(phrases)); } catch (_) { /* keep in memory */ }
    }

    _readUserPinyinFreq() {
        const map = new Map();
        try {
            const data = JSON.parse(localStorage.getItem('terminal_kb_user_freq') || '[]');
            if (Array.isArray(data)) {
                for (const pair of data) {
                    if (Array.isArray(pair) && typeof pair[0] === 'string' && typeof pair[1] === 'number' && pair[1] > 0) {
                        map.set(pair[0], pair[1]);
                    }
                }
            }
        } catch (_) {}
        return map;
    }

    _bumpUserPinyinFreq(text) {
        if (!text || !/^[\p{Script=Han}]{1,32}$/u.test(text)) return;
        const map = this._userPinyinFreq || (this._userPinyinFreq = new Map());
        const next = Math.min(50, (map.get(text) || 0) + 1);
        map.delete(text);
        map.set(text, next);
        while (map.size > 256) {
            const oldest = map.keys().next().value;
            map.delete(oldest);
        }
        try { localStorage.setItem('terminal_kb_user_freq', JSON.stringify([...map.entries()])); } catch (_) {}
    }

    _rememberPinyinPhrase(parts) {
        const text = parts.map(part => part.text).join('');
        if (!/^[\p{Script=Han}]{2,32}$/u.test(text)) return;
        const spelling = parts.map(part => part.spelling).join("'");
        const phrases = this._readUserPinyinPhrases().filter(entry => entry.text !== text || entry.spelling !== spelling);
        this._saveUserPinyinPhrases([{ text, spelling }, ...phrases]);
    }

    async _deleteUserPinyinPhrase({ text, spelling }) {
        const confirmed = await this.host.confirmDeletePinyinPhrase?.(text);
        if (!confirmed) return;
        const phrases = this._readUserPinyinPhrases().filter(entry => entry.text !== text || entry.spelling !== spelling);
        this._saveUserPinyinPhrases(phrases);
        if (this._pinyinInput) this._setComposition(this._pinyinInput);
    }

    _bindPinyinCandidate(button, candidate) {
        let held = false;
        const deletePhrase = () => {
            if (this._pinyinCandidates.includes(candidate)) void this._deleteUserPinyinPhrase(candidate);
        };
        if (candidate.learned) button.classList.add('kb-ime-learned');
        if (candidate.learned && this.host.confirmDeletePinyinPhrase) {
            button.title = this._keyboardT('kb_ime_delete_hold');
            let origin;
            const reachedHoldDelay = () => origin && performance.now() - origin.time >= this._lpDelay;
            const cancel = () => {
                origin = null;
                this._activeHolds.delete(cancel);
            };
            button.addEventListener('pointerdown', event => {
                if (event.button !== 0 || !event.isPrimary) return;
                held = false;
                origin = { x: event.clientX, y: event.clientY, time: performance.now() };
                this._activeHolds.add(cancel);
            });
            button.addEventListener('pointermove', event => {
                if (origin && Math.hypot(event.clientX - origin.x, event.clientY - origin.y) > 10) cancel();
            });
            button.addEventListener('pointerup', () => {
                held = Boolean(reachedHoldDelay());
                cancel();
            });
            button.addEventListener('pointercancel', cancel);
            button.addEventListener('pointerleave', cancel);
            button.addEventListener('touchend', event => {
                if (!held && !reachedHoldDelay()) return;
                // Consume the touch before a confirmed deletion replaces the key under it.
                event.preventDefault();
                held = false;
                cancel();
                deletePhrase();
            }, { passive: false });
            button.addEventListener('contextmenu', event => event.preventDefault());
        }
        button.addEventListener('click', () => {
            if (held) {
                held = false;
                deletePhrase();
                return;
            }
            if (this._pinyinCandidates.includes(candidate)) this._commitPinyin(candidate);
        });
    }

    _setKeyboardSurface(surface) {
        const full = document.getElementById('kbFull');
        if (surface === full.dataset.kbSurface) return;
        if (surface !== 'controls') this._cancelKeyHolds();
        const expanded = surface === 'ime-expanded';
        const collapsed = document.getElementById('kbCollapsed');
        const strip = document.getElementById('kbIme');
        const dockedInCollapsed = strip.parentElement === collapsed;
        if (expanded) {
            const height = dockedInCollapsed ? Math.max(128, collapsed.offsetHeight) : full.offsetHeight;
            strip.style.setProperty('--kb-ime-height', `${height}px`);
        }
        if (dockedInCollapsed) this._refitAfterKeyboardChange();
        full.dataset.kbSurface = surface;
        collapsed.dataset.kbSurface = dockedInCollapsed ? surface : 'controls';
        const toggle = document.getElementById('kbImeExpand');
        const action = expanded ? 'kb_ime_collapse' : 'kb_ime_expand';
        toggle.dataset.i18nTitle = action;
        toggle.dataset.i18nAriaLabel = action;
        toggle.title = this._keyboardT(action);
        toggle.setAttribute('aria-label', toggle.title);
        toggle.setAttribute('aria-expanded', String(expanded));
        toggle.querySelector('path').setAttribute('d', expanded ? 'm5 3 4 4 4-4m-8 12 4-4 4 4' : 'm5 6 4-4 4 4m-8 6 4 4 4-4');
    }

    _renderComposition() {
        const strip = document.getElementById('kbIme');
        if (!strip) return;
        const full = document.getElementById('kbFull');
        const collapsed = document.getElementById('kbCollapsed');
        const surface = full.dataset.kbSurface;
        if (full.style.display === 'none') {
            if (strip.parentElement !== collapsed) collapsed.prepend(strip);
        } else if (strip.parentElement !== full) {
            full.insertBefore(strip, document.getElementById('qwertyLayer'));
        }
        this._setKeyboardSurface(this._pinyinInput ? (surface === 'ime-expanded' ? surface : 'ime') : 'controls');
        strip.querySelector('.kb-ime-input').textContent = this._pinyinCandidates.preedit || this._pinyinInput;
        const list = strip.querySelector('.kb-ime-candidates');
        list.replaceChildren(...this._pinyinCandidates.map(candidate => {
            const button = document.createElement('button');
            button.type = 'button';
            button.tabIndex = -1;
            button.textContent = candidate.text;
            this._bindPinyinCandidate(button, candidate);
            return button;
        }));
        list.scrollLeft = 0;
        list.scrollTop = 0;
    }

    _commitPinyin(candidate, suffix = '') {
        if (!this.host.canSend() || this.host.inputSuppressed()) return;
        const { text, end, spelling, composed } = candidate;
        const rest = this._pinyinInput.slice(end);
        if (spelling) {
            this._bumpUserPinyinFreq(text);
            this._pinyinParts.push({ text, spelling });
            if (!rest && (composed || this._pinyinParts.length > 1)) this._rememberPinyinPhrase(this._pinyinParts);
        }
        this._setComposition(rest);
        // A held Enter/Backspace must stop at the composition boundary.
        if (!rest) this.cancelAllHolds();
        this.host.send(text + suffix);
    }

    _handlePinyinKey(key, mode) {
        if (this.host.inputSuppressed()) {
            if (this._pinyinInput) this.cancelAllHolds();
            return true;
        }
        const input = this._pinyinInput;
        const { ctrl, alt, shift, caps, fn } = this.modifiers;
        if (ctrl || alt || shift || caps || fn) {
            this._clearComposition();
            return false;
        }
        const separator = key === "'" && input;
        const finalKey = key === ';' && (mode === 'sogou' || mode === 'ziguang')
            && /^[a-z]$/.test(input.slice(-1)) && input.slice(input.lastIndexOf("'") + 1).length % 2 === 1;
        if (/^[a-z]$/.test(key) || separator || finalKey) {
            if (input.length < 64 && !(separator && input.endsWith("'"))) this._setComposition(input + key);
            return true;
        }
        if (!input) return false;

        const raw = { text: input, end: input.length };
        if (key === 'Backspace') {
            this._setComposition(input.slice(0, -1));
            if (!this._pinyinInput) this.cancelAllHolds();
        } else if (key === 'Escape') {
            this.cancelAllHolds();
        } else if (key === 'Enter') {
            this._commitPinyin(raw);
        } else if (key === ' ') {
            this._commitPinyin(this._pinyinCandidates[0] || raw);
        } else if (key.length === 1) {
            // Entering a symbol during pinyin composition commits the raw pinyin + symbol directly.
            this._commitPinyin(raw, key);
        } else {
            this._clearComposition();
            return false;
        }
        return true;
    }

    handlePhysicalKey(event) {
        const token = event.code || event.key;
        if (event.type === 'keyup') {
            this._physicalCompositionKeys.delete(token);
            return false;
        }
        if (!event.repeat) this._physicalCompositionKeys.delete(token);
        if (event.isComposing || event.keyCode === 229 || event.key === 'Dead' || event.key === 'Process') {
            this._clearComposition();
            return false;
        }
        if (event.ctrlKey || event.metaKey || event.altKey) return false;
        // A repeat from a key that finished a composition must never reach the terminal.
        if (event.repeat && this._physicalCompositionKeys.has(token) && !this._pinyinInput) return true;
        const mode = this._pinyinMode();
        if (!mode || !this.host.canSend() || !document.getElementById('softKeyboard')?.getClientRects().length) return false;
        const key = event.key === 'Spacebar' || (event.key === 'Unidentified' && event.code === 'Space')
            ? ' ' : event.key;
        if (!this._handlePinyinKey(key, mode)) return false;
        if (!/^[a-z]$/.test(key)) this._physicalCompositionKeys.add(token);
        return true;
    }

    startNativeComposition() {
        this._clearComposition();
    }

    sendSoftKey(key) {
        if (!this.host.canSend()) return;
        const mode = this._pinyinMode();
        if (mode && this._handlePinyinKey(key, mode)) return;

        const caps = this.modifiers.caps;
        const shift = this.modifiers.shift;
        const ctrl = this.modifiers.ctrl;
        const alt = this.modifiers.alt;

        // Fn maps number keys to F-keys
        const fnMap = {
            '1': 'F1', '2': 'F2', '3': 'F3', '4': 'F4', '5': 'F5', '6': 'F6',
            '7': 'F7', '8': 'F8', '9': 'F9', '0': 'F10', '-': 'F11', '=': 'F12'
        };
        if (this.modifiers.fn && fnMap[key]) {
            key = fnMap[key];
        }

        let seq = '';

        // Shift map for printable keys
        const shiftMap = {
            '`': '~', '1': '!', '2': '@', '3': '#', '4': '$', '5': '%',
            '6': '^', '7': '&', '8': '*', '9': '(', '0': ')', '-': '_',
            '=': '+', '[': '{', ']': '}', '\\': '|', ';': ':', "'": '"',
            ',': '<', '.': '>', '/': '?'
        };

        // Special key sequences
        const specialMap = {
            'Escape': '\x1b',
            'Tab': '\t',
            'Enter': '\r',
            'Backspace': '\x7f',
            'Delete': '\x1b[3~',
            'Insert': '\x1b[2~',
            'Home': '\x1b[H',
            'End': '\x1b[F',
            'PageUp': '\x1b[5~',
            'PageDown': '\x1b[6~',
            'ArrowUp': '\x1b[A',
            'ArrowDown': '\x1b[B',
            'ArrowRight': '\x1b[C',
            'ArrowLeft': '\x1b[D',
        };

        if (specialMap[key]) {
            seq = specialMap[key];
            if (shift || ctrl || alt) {
                let mod = 1;
                if (shift) mod += 1;
                if (alt) mod += 2;
                if (ctrl) mod += 4;

                if (key === 'Tab') {
                    if (shift && !ctrl && !alt) {
                        seq = '\x1b[Z';
                    } else {
                        seq = '\x1b[27;' + mod + ';9~';
                    }
                } else if (key === 'Escape') {
                    if (alt) seq = '\x1b' + seq;
                } else if (key === 'Enter') {
                    if (ctrl) seq = '\n';
                    if (alt) seq = '\x1b\r';
                } else if (key === 'Backspace') {
                    if (ctrl) seq = '\x08';
                    if (alt) seq = '\x1b\x7f';
                } else if (key.startsWith('Arrow')) {
                    const letter = seq.slice(-1);
                    seq = '\x1b[1;' + mod + letter;
                } else if (key === 'Home') {
                    seq = '\x1b[1;' + mod + 'H';
                } else if (key === 'End') {
                    seq = '\x1b[1;' + mod + 'F';
                } else if (key === 'Insert') {
                    seq = '\x1b[2;' + mod + '~';
                } else if (key === 'Delete') {
                    seq = '\x1b[3;' + mod + '~';
                } else if (key === 'PageUp') {
                    seq = '\x1b[5;' + mod + '~';
                } else if (key === 'PageDown') {
                    seq = '\x1b[6;' + mod + '~';
                } else {
                    // Fallback: just prepend ESC for alt
                    if (alt) seq = '\x1b' + seq;
                }
            }
        } else if (key === ' ') {
            // Space
            if (ctrl) {
                seq = '\x00'; // Ctrl+Space = NUL
            } else {
                seq = ' ';
            }
            if (alt) seq = '\x1b' + seq;
        } else if (key.length === 1) {
            // Printable character
            let ch = key;
            // Caps/shift 大写通用化:非 ASCII 字母集(西里尔等)同样生效
            const upperLetter = (shift || caps) && ch !== ch.toUpperCase();
            if (upperLetter) {
                ch = ch.toUpperCase();
            } else if (shift && !caps && shiftMap[ch]) {
                ch = shiftMap[ch];
            } else if (caps && shift && shiftMap[ch.toLowerCase()]) {
                ch = shiftMap[ch.toLowerCase()];
            }
            if (ctrl && ch.toLowerCase() >= 'a' && ch.toLowerCase() <= 'z') {
                // Control code: A=1, B=2, ..., Z=26
                seq = String.fromCharCode(ch.toUpperCase().charCodeAt(0) - 64);
            } else {
                seq = ch;
            }
            if (alt) seq = '\x1b' + seq;
        }

        if (seq) {
            this.host.send(seq);
        }

        // Clear modifiers after sending
        this.clearModifiers();
    }

    // --- Snippet Panel ---
    _defaultSnippets() {
        return [
            { id: 1, label: 'List files', content: 'ls -la\n' },
            { id: 2, label: 'Clear screen', content: 'clear\n' },
            { id: 3, label: 'Disk usage', content: 'df -h\n' },
            { id: 4, label: 'Processes', content: 'ps aux\n' },
            { id: 5, label: 'Git status', content: 'git status\n' },
            { id: 6, label: 'Vim select all', content: '\x1bggVG' },
            { id: 7, label: 'Vim save & quit', content: '\x1b:wq\n' },
        ];
    }

    _loadSnippets() {
        try {
            const raw = localStorage.getItem('terminal_snippets');
            if (raw) {
                const parsed = JSON.parse(raw);
                // localStorage is writable by any script on this origin and
                // JSON.parse happily returns non-snippets; entries that don't
                // match the snippet shape must not reach the templates.
                if (Array.isArray(parsed)) {
                    return parsed.filter(s => s && typeof s === 'object' &&
                        typeof s.id === 'number' && Number.isFinite(s.id) &&
                        typeof s.label === 'string' &&
                        typeof s.content === 'string');
                }
            }
        } catch(e) {}
        const defaults = this._defaultSnippets();
        this._saveSnippets(defaults);
        return defaults;
    }

    _saveSnippets(snippets) {
        localStorage.setItem('terminal_snippets', JSON.stringify(snippets));
    }

    _keyboardT(key, vars = {}) {
        const mod = globalThis.__omtI18n;
        return mod ? mod.omtModuleT(this.host, key, vars) : key;
    }

    _keyboardTHtml(key, vars = {}) {
        const mod = globalThis.__omtI18n;
        return mod ? mod.omtModuleTHtml(this.host, key, vars) : key;
    }

    _setupClipboard() {
        const library = document.getElementById('kbLibraryPanel');
        if (!library) return;
        document.addEventListener('paste', event => {
            if (event.isTrusted && event.target.closest('.xterm-helper-textarea')) {
                this.rememberClipboardText(event.clipboardData?.getData('text/plain'));
            }
        }, true);
        document.getElementById('kbClipboardTab').addEventListener('click', () => this._showLibraryPanel('clipboard'));
        document.getElementById('kbSnippetTab').addEventListener('click', () => this._showLibraryPanel('snippets'));
        document.getElementById('kbLibraryClose').addEventListener('click', () => this._closeLibraryPanel());
        document.getElementById('kbClipboardClear').addEventListener('click', async () => {
            const title = this._keyboardT('kb_clipboard_clear_title');
            const confirmed = this.host.confirmClearClipboard
                ? await this.host.confirmClearClipboard()
                : window.confirm(title);
            if (!confirmed) return;
            try { localStorage.removeItem('terminal_kb_clipboard'); } catch (_) {}
            this._renderClipboardHistory();
        });
        const editor = document.getElementById('kbClipboardEdit');
        const textarea = editor.querySelector('textarea');
        editor.querySelector('button[type="button"]').addEventListener('click', () => editor.close());
        editor.addEventListener('submit', event => {
            event.preventDefault();
            if (this._pasteClipboardItem(textarea.value, this._clipboardEditorTarget)) editor.close();
        });
        editor.addEventListener('close', () => {
            textarea.value = '';
            this._clipboardEditorTarget = null;
        });
        document.getElementById('spForm').addEventListener('close', () => { this._editingSnippetId = null; });
        window.visualViewport?.addEventListener('resize', () => this.syncLibraryEditorViewport());
        window.visualViewport?.addEventListener('scroll', () => this.syncLibraryEditorViewport());
        window.addEventListener('storage', event => {
            if (event.key === 'terminal_kb_clipboard' || event.key === null) this._renderClipboardHistory();
        });

        // Refresh clipboard panel immediately whenever the window regains focus
        // (e.g. right after dismissing a native consent dialog or switching back
        // from another app with newly copied text) so the user never has to close
        // and reopen the clipboard panel to see the latest item.
        const refreshOpenClipboard = () => {
            if (this._libraryTab !== 'clipboard' || document.hidden) return;
            void this._readClipboardText({ explicit: true });
        };
        window.addEventListener('focus', refreshOpenClipboard);
        document.addEventListener('visibilitychange', refreshOpenClipboard);

        // Only a granted browser permission allows quiet foreground capture.
        // WebViews without it can still record terminal copies and paste events.
        const watch = async () => {
            let permission;
            try { permission = await navigator.permissions?.query({ name: 'clipboard-read' }); }
            catch (_) { return; }
            if (!permission) return;
            let timer;
            const sync = () => {
                clearInterval(timer);
                if (permission.state !== 'granted' || document.hidden || !document.hasFocus()) return;
                void this._readClipboardText();
                timer = setInterval(() => { void this._readClipboardText(); }, 1000);
            };
            permission.addEventListener('change', sync);
            window.addEventListener('focus', sync);
            window.addEventListener('blur', sync);
            document.addEventListener('visibilitychange', sync);
            sync();
        };
        void watch();
    }

    _readClipboardHistory() {
        try {
            const entries = JSON.parse(localStorage.getItem('terminal_kb_clipboard'));
            if (!Array.isArray(entries)) return [];
            return entries.filter(item => typeof item?.text === 'string' && item.text.length > 0
                && item.text.length <= CLIPBOARD_TEXT_LIMIT && Number.isFinite(item.at) && Math.abs(item.at) <= 8.64e15)
                .sort((a, b) => b.at - a.at).slice(0, CLIPBOARD_HISTORY_LIMIT);
        } catch (_) {
            return [];
        }
    }

    rememberClipboardText(text) {
        if (typeof text !== 'string' || !text || text.length > CLIPBOARD_TEXT_LIMIT) return;
        this._lastClipboardText = text;
        const entries = this._readClipboardHistory();
        if (entries[0]?.text === text) return;
        const next = [{ text, at: Date.now() }, ...entries.filter(item => item.text !== text)];
        try { localStorage.setItem('terminal_kb_clipboard', JSON.stringify(next.slice(0, CLIPBOARD_HISTORY_LIMIT))); }
        catch (_) { return; }
        this._renderClipboardHistory();
    }

    async _readClipboardText({ explicit = false } = {}) {
        if (!explicit && (this._clipboardRead || document.hidden || !document.hasFocus())) return;
        const read = {};
        this._clipboardRead = read;
        try {
            const pending = explicit ? this.host.readClipboardText?.() : undefined;
            const native = pending === undefined ? undefined : await pending;
            const text = native === undefined ? await navigator.clipboard.readText() : native;
            if (this._clipboardRead !== read || document.hidden || (!explicit && !document.hasFocus())) return;
            if (typeof text === 'string' && text.length > 0) {
                this._lastClipboardText = text;
                this.rememberClipboardText(text);
            }
        } catch (_) { /* System or browser denied clipboard access. */ }
        finally {
            if (this._clipboardRead === read) this._clipboardRead = null;
        }
    }

    toggleClipboardPanel() {
        this._toggleLibraryPanel('clipboard');
    }

    showClipboardPanel() {
        this.cancelAllHolds();
        this._showLibraryPanel('clipboard');
    }

    toggleSnippetPanel() {
        this._toggleLibraryPanel('snippets');
    }

    _toggleLibraryPanel(tab) {
        const wasOpen = this._libraryTab === tab;
        this.cancelAllHolds();
        if (!wasOpen) this._showLibraryPanel(tab);
    }

    _showLibraryPanel(tab) {
        if (this.host.isFloatingKeyboard?.()) this.expandSoftKeyboard();
        const library = document.getElementById('kbLibraryPanel');
        const clipboard = tab === 'clipboard';
        const snippetPanel = document.getElementById('snippetPanel');
        if (clipboard && this._sortMode) this.toggleSortMode();
        this._libraryTab = tab;
        library.hidden = false;
        document.getElementById('kbClipboardPanel').hidden = !clipboard;
        document.getElementById('kbClipboardClear').hidden = !clipboard;
        snippetPanel.hidden = clipboard;
        snippetPanel.classList.toggle('open', !clipboard);
        for (const button of library.querySelectorAll('[data-kb-snippet-action]')) button.hidden = clipboard;
        document.getElementById('kbClipboardTab').setAttribute('aria-selected', String(clipboard));
        document.getElementById('kbSnippetTab').setAttribute('aria-selected', String(!clipboard));
        this._libraryEscape ||= this.host.registerPopupEscape?.(library, () => this._closeLibraryPanel());
        if (clipboard) {
            this._renderClipboardHistory();
            void this._readClipboardText({ explicit: true });
        } else {
            this._renderSnippets();
        }
    }

    _closeLibraryPanel() {
        if (!this._libraryTab) return;
        this._libraryTab = null;
        document.getElementById('kbLibraryPanel').hidden = true;
        document.getElementById('snippetPanel').classList.remove('open');
        if (this._sortMode) this.toggleSortMode();
        this._libraryEscape?.();
        this._libraryEscape = null;
    }

    _openLibraryEditor(dialog) {
        if (dialog.open) return;
        const app = document.getElementById('app');
        if (app) {
            const root = document.documentElement;
            root.style.setProperty('--kb-overlay-app-height', app.getBoundingClientRect().height + 'px');
            root.dataset.kbOverlayIme = '1';
        }
        this._libraryEditor = dialog;
        this._libraryImeInsets = null;
        this._libraryViewportHeight = window.visualViewport?.height ?? window.innerHeight;
        this._libraryViewportWidth = window.innerWidth;
        dialog.showModal();
        const unregister = this.host.registerPopupEscape?.(dialog, () => dialog.close());
        dialog.addEventListener('close', () => {
            unregister?.();
            this.syncLibraryEditorViewport();
        }, { once: true });
        this.syncLibraryEditorViewport();
    }

    syncLibraryEditorViewport(insets) {
        const dialog = this._libraryEditor;
        if (!dialog) return false;
        if (insets) this._libraryImeInsets = insets;
        const vv = window.visualViewport;
        const viewportHeight = vv?.height ?? window.innerHeight;
        const nativeBottom = this._libraryImeInsets?.imeVisible ? this._libraryImeInsets.imeBottom : 0;
        if (!dialog.open) {
            if (nativeBottom > 0 || (this._libraryViewportWidth === window.innerWidth
                && this._libraryViewportHeight - viewportHeight > 80)) return true;
            delete document.documentElement.dataset.kbOverlayIme;
            document.documentElement.style.removeProperty('--kb-overlay-app-height');
            this._libraryEditor = null;
            return false;
        }
        const width = vv?.width ?? window.innerWidth;
        const height = Math.min(viewportHeight, window.innerHeight - (nativeBottom || 0));
        dialog.style.setProperty('--kb-editor-x', ((vv?.offsetLeft ?? 0) + width / 2) + 'px');
        dialog.style.setProperty('--kb-editor-y', ((vv?.offsetTop ?? 0) + height / 2) + 'px');
        dialog.style.setProperty('--kb-editor-width', Math.max(0, width - 16) + 'px');
        dialog.style.setProperty('--kb-editor-height', Math.max(0, height - 16) + 'px');
        return true;
    }

    _pasteClipboardItem(text, paste) {
        if (!text || !this.host.canSend() || this.host.inputSuppressed()) return false;
        if (paste) {
            if (!paste(text)) return false;
        } else {
            this._sendLiteral(text);
        }
        this._closeLibraryPanel();
        return true;
    }

    _renderClipboardHistory() {
        const panel = document.getElementById('kbClipboardPanel');
        if (this._libraryTab !== 'clipboard') return;
        const list = panel.querySelector('.sp-list');
        const entries = this._readClipboardHistory();
        document.getElementById('kbClipboardClear').disabled = !entries.length;
        list.replaceChildren();
        if (!entries.length) {
            const empty = document.createElement('div');
            empty.className = 'sp-empty';
            empty.textContent = this._keyboardT('kb_clipboard_empty');
            list.append(empty);
            return;
        }
        const format = new Intl.DateTimeFormat(document.documentElement.lang || undefined, {
            dateStyle: 'short', timeStyle: 'short',
        });
        for (const { text, at } of entries) {
            const row = document.createElement('div');
            row.className = 'kb-clipboard-item';
            const paste = document.createElement('button');
            paste.type = 'button';
            const preview = document.createElement('span');
            preview.textContent = text.slice(0, 160).replace(/\r?\n/g, ' ↵ ');
            const time = document.createElement('time');
            time.textContent = format.format(at);
            paste.append(preview, time);
            paste.addEventListener('click', () => this._pasteClipboardItem(text, this.host.clipboardPasteTarget?.()));
            const edit = document.createElement('button');
            edit.type = 'button';
            edit.className = 'kb-clipboard-edit';
            edit.title = this._keyboardT('kb_clipboard_edit');
            edit.setAttribute('aria-label', edit.title);
            edit.textContent = '✎';
            edit.addEventListener('click', () => {
                const editor = document.getElementById('kbClipboardEdit');
                this._clipboardEditorTarget = this.host.clipboardPasteTarget?.();
                editor.querySelector('textarea').value = text;
                this._openLibraryEditor(editor);
            });
            row.append(paste, edit);
            list.append(row);
        }
    }

    // ===== 排序模式 =====
    // 拖动实现沿用 session 列表的经验:touch 事件手动模拟(HTML5 DnD 在
    // WebView/touch 上不可靠)、250ms arm + 8px slop 区分滚动意图、
    // elementsFromPoint 跳过跟手的拖动行、changedTouches[0] 取松开坐标、
    // 目标项半分放置、拖动中禁止列表重建、transform 补偿列表滚动。
    toggleSortMode() {
        this._sortMode = !this._sortMode;
        const btn = document.getElementById('spSortBtn');
        btn.textContent = this._keyboardT(this._sortMode ? 'snippets_done' : 'snippets_sort');
        document.getElementById('snippetPanel').classList.toggle('sorting', this._sortMode);
        if (this._sortMode) {
            this.cancelSnippetForm();
            this._setupSnippetDrag();
        }
        this._renderSnippets();
    }

    pinSnippet(id) {
        const snippets = this._loadSnippets();
        const idx = snippets.findIndex(x => x.id === id);
        if (idx <= 0) return;
        const [moved] = snippets.splice(idx, 1);
        snippets.unshift(moved);
        this._saveSnippets(snippets);
        this._renderSnippets();
    }

    _setupSnippetDrag() {
        if (this._snipDragInstalled) return;
        this._snipDragInstalled = true;
        const list = document.getElementById('spList');

        let armedTimer = null;
        let dragEl = null;
        let dragStartY = 0;
        let dragStartScrollTop = 0;
        let startY = 0;
        let autoScrollTimer = null;

        const clearHover = () => {
            list.querySelectorAll('.drag-over-before, .drag-over-after')
                .forEach(el => el.classList.remove('drag-over-before', 'drag-over-after'));
        };

        // 拖动行跟手且永远在 hit-test 顶层:遍历完整 paint stack,跳过自身
        const classifyTarget = (x, y) => {
            for (const el of document.elementsFromPoint(x, y)) {
                const t = el.closest('.sp-item');
                if (t && t !== dragEl) return t;
            }
            return null;
        };

        // 半分放置:手指在目标项上/下半决定 before/after(索引方向推断会错位)
        const placementAt = (target, y) => {
            const rect = target.getBoundingClientRect();
            return y >= rect.top + rect.height / 2 ? 'after' : 'before';
        };

        const applyHover = (target, y) => {
            clearHover();
            if (!target) return;
            target.classList.add(placementAt(target, y) === 'after' ? 'drag-over-after' : 'drag-over-before');
        };

        const maybeAutoScroll = (y) => {
            clearInterval(autoScrollTimer);
            autoScrollTimer = null;
            const rect = list.getBoundingClientRect();
            let dy = 0;
            if (y < rect.top + 40) dy = -8;
            else if (y > rect.bottom - 40) dy = 8;
            if (dy !== 0) autoScrollTimer = setInterval(() => { list.scrollTop += dy; }, 16);
        };

        const endDrag = () => {
            clearInterval(autoScrollTimer);
            autoScrollTimer = null;
            if (!dragEl) return;
            this._snipDragging = false;
            dragEl.classList.remove('dragging');
            dragEl.style.transform = '';
            clearHover();
            dragEl = null;
            this._renderSnippets();
        };

        // capture 阶段:不受手柄 inline stopPropagation 影响
        list.addEventListener('touchstart', (e) => {
            if (e.touches.length !== 1) return;
            const handle = e.target.closest('.sp-handle');
            if (!handle) return;
            const item = handle.closest('.sp-item');
            if (!item) return;
            const touch = e.touches[0];
            startY = touch.clientY;
            armedTimer = setTimeout(() => {
                armedTimer = null;
                dragEl = item;
                this._snipDragging = true; // 拖动中禁止 _renderSnippets 重建节点
                dragEl.classList.add('dragging');
                dragStartY = touch.clientY;
                dragStartScrollTop = list.scrollTop;
                try { navigator.vibrate && navigator.vibrate(15); } catch (err) { /* ignore */ }
            }, 250);
        }, { capture: true, passive: true });

        list.addEventListener('touchmove', (e) => {
            // arm 前移动超 8px:这是滚动意图,取消拖动 arm
            if (armedTimer && Math.abs(e.touches[0].clientY - startY) > 8) {
                clearTimeout(armedTimer);
                armedTimer = null;
                return;
            }
            if (!dragEl) return;
            const touch = e.touches[0];
            // 补偿列表滚动:行要跟着手指,即使列表在自动滚动
            const dy = (touch.clientY - dragStartY) + (list.scrollTop - dragStartScrollTop);
            dragEl.style.transform = 'translateY(' + dy + 'px)';
            applyHover(classifyTarget(touch.clientX, touch.clientY), touch.clientY);
            maybeAutoScroll(touch.clientY);
            e.preventDefault();
        }, { capture: true, passive: false });

        list.addEventListener('touchend', (e) => {
            if (armedTimer) { clearTimeout(armedTimer); armedTimer = null; }
            if (!dragEl) return;
            const touch = e.changedTouches[0]; // touches 此时已清空
            const target = classifyTarget(touch.clientX, touch.clientY);
            if (target) {
                if (placementAt(target, touch.clientY) === 'after') target.after(dragEl);
                else target.before(dragEl);
                this._saveSnippetsOrderFromDom();
            }
            endDrag();
        }, { capture: true, passive: true });

        list.addEventListener('touchcancel', () => {
            if (armedTimer) { clearTimeout(armedTimer); armedTimer = null; }
            endDrag();
        }, { capture: true, passive: true });
    }

    _saveSnippetsOrderFromDom() {
        const snippets = this._loadSnippets();
        const map = new Map(snippets.map(s => [s.id, s]));
        const order = Array.from(document.getElementById('spList').querySelectorAll('.sp-item'))
            .map(el => map.get(Number(el.dataset.id)))
            .filter(Boolean);
        if (order.length === snippets.length) this._saveSnippets(order);
    }

    // snippet 内容的可见转义:表单里显示 \n \t \e 文本,保存时还原为真实字符
    _snipEscape(s) {
        return s.replace(/\x1b/g, '\\e').replace(/\t/g, '\\t').replace(/\n/g, '\\n');
    }

    _snipUnescape(s) {
        return s.replace(/\\e/g, '\x1b').replace(/\\t/g, '\t').replace(/\\n/g, '\n');
    }

    insertSnippetChar(text) {
        const ta = document.getElementById('spContent');
        const s = ta.selectionStart, e = ta.selectionEnd;
        ta.value = ta.value.slice(0, s) + text + ta.value.slice(e);
        ta.selectionStart = ta.selectionEnd = s + text.length;
        ta.focus();
    }

    _renderSnippets() {
        if (this._snipDragging) return; // 拖动中重建会 detach 拖动节点
        const list = document.getElementById('spList');
        const snippets = this._loadSnippets();
        if (snippets.length === 0) {
            list.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div class="sp-empty">' + this._keyboardTHtml('snippets_empty') + '</div>');
            return;
        }
        list.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(snippets.map(s => {
            // data-id is read back as Number(dataset.id): canonicalize through
            // Number() so a hostile id cannot carry quotes/attributes into
            // the HTML (R13b) — _escHtml is belt-and-braces on top.
            const idAttr = this._escHtml(String(Number(s.id)));
            // data-arg-id carries the same canonicalized Number as data-id;
            // the dispatch handler re-coerces via Number() (R13b).
            const infoClick = this._sortMode ? '' : ` data-act="snippet-send" data-arg-id="${idAttr}"`;
            const actions = this._sortMode
                ? `<button class="sp-pin" data-act="snippet-pin" data-arg-id="${idAttr}" title="${this._keyboardTHtml('snippets_pin')}">&#x2B06;</button>
                   <button class="sp-handle" data-act="snippet-handle" title="${this._keyboardTHtml('snippets_drag')}">👋</button>`
                : `<button class="sp-edit" data-act="snippet-edit" data-arg-id="${idAttr}" title="${this._keyboardTHtml('files_edit')}">✎</button>
                   <button class="sp-del" data-act="snippet-delete" data-arg-id="${idAttr}" title="${this._keyboardTHtml('delete')}">×</button>`;
            return `
            <div class="sp-item" data-id="${idAttr}">
                <div class="sp-info"${infoClick}>
                    <div class="sp-label">${this._escHtml(s.label)}</div>
                    <div class="sp-preview">${this._escHtml(s.content.replace(/\n/g, '↵ '))}</div>
                </div>
                ${actions}
            </div>
        `;
        }).join(''));
    }

    _escHtml(s) {
        const d = document.createElement('div');
        d.textContent = s;
        return d.innerHTML;
    }

    sendSnippet(id) {
        const snippets = this._loadSnippets();
        const s = snippets.find(x => x.id === id);
        if (!s || !this.host.canSend()) return;
        this._sendLiteral(s.content);
        // Close panel after sending
        this.toggleSnippetPanel();
    }

    startAddSnippet() {
        this._editingSnippetId = null;
        document.getElementById('spLabel').value = '';
        document.getElementById('spContent').value = '';
        this._openLibraryEditor(document.getElementById('spForm'));
    }

    startEditSnippet(id) {
        const snippets = this._loadSnippets();
        const s = snippets.find(x => x.id === id);
        if (!s) return;
        this._editingSnippetId = id;
        document.getElementById('spLabel').value = s.label;
        document.getElementById('spContent').value = this._snipEscape(s.content);
        this._openLibraryEditor(document.getElementById('spForm'));
    }

    saveSnippet() {
        const label = document.getElementById('spLabel').value.trim();
        const content = this._snipUnescape(document.getElementById('spContent').value);
        if (!label || !content) return;
        let snippets = this._loadSnippets();
        if (this._editingSnippetId) {
            const idx = snippets.findIndex(x => x.id === this._editingSnippetId);
            if (idx >= 0) { snippets[idx].label = label; snippets[idx].content = content; }
        } else {
            const maxId = snippets.reduce((m, s) => Math.max(m, s.id), 0);
            snippets.push({ id: maxId + 1, label, content });
        }
        this._saveSnippets(snippets);
        this.cancelSnippetForm();
        this._renderSnippets();
    }

    cancelSnippetForm() {
        this._editingSnippetId = null;
        const editor = document.getElementById('spForm');
        if (editor.open) editor.close();
    }

    deleteSnippet(id) {
        let snippets = this._loadSnippets();
        snippets = snippets.filter(x => x.id !== id);
        this._saveSnippets(snippets);
        this._renderSnippets();
    }
}
