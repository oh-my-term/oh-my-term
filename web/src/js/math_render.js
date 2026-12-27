// Zero-dependency LaTeX -> native MathML renderer shared across ACP bubbles,
// Osan sessions, and File Tab Markdown preview.
//
// Security properties:
// - Pure recursive-descent tokenizer/parser with strict MathML element whitelist
//   (no <script>, no <style>, no class/style/id/data-* attributes).
// - Every leaf string is HTML-escaped (HTML output) or placed via createTextNode
//   (DOM output), so untrusted LaTeX can never inject markup.
// - Output survives files.js's strict DOMPurify policy (FORBID_ATTR: style/id/
//   name/class, ALLOW_DATA_ATTR: false) intact with zero policy relaxation.

const MATH_NS = 'http://www.w3.org/1998/Math/MathML';

function escMathHtml(s) {
    return String(s)
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;')
        .replace(/"/g, '&quot;')
        .replace(/'/g, '&#39;');
}

const GREEK_LOWER = {
    alpha: 'α', beta: 'β', gamma: 'γ', delta: 'δ', epsilon: 'ϵ', varepsilon: 'ε',
    zeta: 'ζ', eta: 'η', theta: 'θ', vartheta: 'ϑ', iota: 'ι', kappa: 'κ',
    lambda: 'λ', mu: 'μ', nu: 'ν', xi: 'ξ', omicron: 'ο', pi: 'π', varpi: 'ϖ',
    rho: 'ρ', varrho: 'ϱ', sigma: 'σ', varsigma: 'ς', tau: 'τ', upsilon: 'υ',
    phi: 'ϕ', varphi: 'φ', chi: 'χ', psi: 'ψ', omega: 'ω',
};

const GREEK_UPPER = {
    Gamma: 'Γ', Delta: 'Δ', Theta: 'Θ', Lambda: 'Λ', Xi: 'Ξ', Pi: 'Π',
    Sigma: 'Σ', Upsilon: 'Υ', Phi: 'Φ', Psi: 'Ψ', Omega: 'Ω',
};

const BIG_OPS = {
    sum: '∑', prod: '∏', coprod: '∐',
    int: '∫', iint: '∬', iiint: '∭', oint: '∮',
    bigcup: '⋃', bigcap: '⋂', bigoplus: '⨁', bigotimes: '⨂',
    bigvee: '⋁', bigwedge: '⋀', bigsqcup: '⨆', bigodot: '⨀',
};

const LIMIT_FUNCS = new Set([
    'lim', 'limsup', 'liminf', 'sup', 'inf', 'max', 'min', 'det', 'gcd', 'Pr',
]);

const NAMED_FUNCS = new Set([
    'sin', 'cos', 'tan', 'cot', 'sec', 'csc',
    'arcsin', 'arccos', 'arctan', 'sinh', 'cosh', 'tanh', 'coth',
    'log', 'ln', 'lg', 'exp', 'arg', 'deg', 'dim', 'hom', 'ker',
    'mod', 'bmod', 'sgn', 'rank', 'tr', 'diag', 'Var', 'Cov',
    ...LIMIT_FUNCS,
]);

const SYMBOLS = {
    // Binary & arithmetic operators
    times: '×', div: '÷', cdot: '·', pm: '±', mp: '∓',
    ast: '∗', star: '⋆', circ: '∘', bullet: '•', diamond: '⋄',
    oplus: '⊕', ominus: '⊖', otimes: '⊗', oslash: '⊘', odot: '⊙',
    setminus: '∖', cap: '∩', cup: '∪', uplus: '⊎', sqcap: '⊓', sqcup: '⊔',
    wedge: '∧', land: '∧', vee: '∨', lor: '∨',
    // Relations
    le: '≤', leq: '≤', ge: '≥', geq: '≥', ne: '≠', neq: '≠',
    approx: '≈', equiv: '≡', sim: '∼', simeq: '≃', cong: '≅', propto: '∝',
    ll: '≪', gg: '≫', prec: '≺', succ: '≻', preceq: '⪯', succeq: '⪰',
    subset: '⊂', supset: '⊃', subseteq: '⊆', supseteq: '⊇',
    nsubseteq: '⊈', nsupseteq: '⊉', subsetneq: '⊊', supsetneq: '⊋',
    in: '∈', notin: '∉', ni: '∋', owns: '∋',
    perp: '⊥', parallel: '∥', mid: '∣', nmid: '∤',
    vdash: '⊢', dashv: '⊣', models: '⊨', asymp: '≍', doteq: '≐',
    triangleq: '≜', coloneqq: '≔', eqqcolon: '≕',
    // Arrows
    to: '→', rightarrow: '→', leftarrow: '←', gets: '←', leftrightarrow: '↔',
    Rightarrow: '⇒', implies: '⇒', Leftarrow: '⇐', Leftrightarrow: '⇔', iff: '⇔',
    mapsto: '↦', longmapsto: '⟼',
    longrightarrow: '⟶', longleftarrow: '⟵', longleftrightarrow: '⟷',
    Longrightarrow: '⟹', Longleftarrow: '⟸', Longleftrightarrow: '⟺',
    uparrow: '↑', downarrow: '↓', updownarrow: '↕', Uparrow: '⇑', Downarrow: '⇓',
    nearrow: '↗', searrow: '↘', swarrow: '↙', nwarrow: '↖',
    hookrightarrow: '↪', hookleftarrow: '↩',
    // Quantifiers, logic, calculus, misc
    infty: '∞', partial: '∂', nabla: '∇',
    forall: '∀', exists: '∃', nexists: '∄',
    emptyset: '∅', varnothing: '∅',
    neg: '¬', lnot: '¬', top: '⊤', bot: '⊥',
    therefore: '∴', because: '∵',
    angle: '∠', measuredangle: '∡', triangle: '△', square: '□',
    degree: '°', prime: '′', backprime: '‵',
    ell: 'ℓ', hbar: 'ℏ', Re: 'ℜ', Im: 'ℑ', aleph: 'ℵ', wp: '℘',
    cdots: '⋯', ldots: '…', dots: '…', vdots: '⋮', ddots: '⋱',
    checkmark: '✓', dag: '†', ddag: '‡', S: '§',
    langle: '⟨', rangle: '⟩', lfloor: '⌊', rfloor: '⌋', lceil: '⌈', rceil: '⌉',
    vert: '|', Vert: '‖', backslash: '\\',
};

const DOUBLE_STRUCK = {
    A: '𝔸', B: '𝔹', C: 'ℂ', D: '𝔻', E: '𝔼', F: '𝔽', G: '𝔾', H: 'ℍ',
    I: '𝕀', J: '𝕁', K: '𝕂', L: '𝕃', M: '𝕄', N: 'ℕ', O: '𝕆', P: 'ℙ',
    Q: 'ℚ', R: 'ℝ', S: '𝕊', T: '𝕋', U: '𝕌', V: '𝕍', W: '𝕎', X: '𝕏',
    Y: '𝕐', Z: 'ℤ',
};

const ACCENTS = {
    hat: '^', widehat: '^', bar: '¯', overline: '¯',
    vec: '→', tilde: '~', widetilde: '~',
    dot: '˙', ddot: '¨', check: 'ˇ', breve: '˘', acute: '´', grave: '`',
    overbrace: '⏞', overrightarrow: '→', overleftarrow: '←',
};

const UNDER_ACCENTS = {
    underline: '_', underbrace: '⏟',
};

const SPACES = {
    ',': '0.167em', ':': '0.222em', ';': '0.278em', '!': '-0.167em',
    ' ': '0.333em', quad: '1em', qquad: '2em', enspace: '0.5em', thinspace: '0.167em',
};

const IGNORED_COMMANDS = new Set([
    'displaystyle', 'textstyle', 'scriptstyle', 'scriptscriptstyle',
    'limits', 'nolimits', 'big', 'Big', 'bigg', 'Bigg',
    'bigl', 'bigr', 'Bigl', 'Bigr', 'biggl', 'biggr', 'Biggl', 'Biggr',
    'bigm', 'Bigm', 'biggm', 'Biggm', 'middle', 'nonumber', 'notag', 'allowbreak',
]);

const ENV_DELIMS = {
    matrix: ['', ''],
    smallmatrix: ['', ''],
    pmatrix: ['(', ')'],
    bmatrix: ['[', ']'],
    Bmatrix: ['{', '}'],
    vmatrix: ['|', '|'],
    Vmatrix: ['‖', '‖'],
    cases: ['{', ''],
    dcases: ['{', ''],
    rcases: ['', '}'],
};

const TABLE_ENVS = new Set([
    ...Object.keys(ENV_DELIMS),
    'aligned', 'align', 'align*', 'gathered', 'gather', 'gather*',
    'split', 'array', 'eqnarray', 'eqnarray*', 'equation', 'equation*',
]);

function mNode(tag, attrs = null, children = []) {
    return { tag, attrs, children };
}

function mText(tag, text, attrs = null) {
    return { tag, attrs, text: String(text) };
}

function wrapRow(nodes) {
    if (nodes.length === 0) return mNode('mrow', null, []);
    if (nodes.length === 1) return nodes[0];
    return mNode('mrow', null, nodes);
}

function tokenizeLatex(src) {
    const tokens = [];
    let i = 0;
    const len = src.length;
    while (i < len) {
        const ch = src[i];
        if (ch === ' ' || ch === '\t' || ch === '\r' || ch === '\n') {
            i += 1;
            continue;
        }
        if (ch === '%') {
            while (i < len && src[i] !== '\n') i += 1;
            continue;
        }
        if (ch === '~') {
            tokens.push({ type: 'cmd', value: ' ' });
            i += 1;
            continue;
        }
        if (ch === '\\') {
            if (i + 1 >= len) {
                tokens.push({ type: 'char', value: '\\' });
                i += 1;
                continue;
            }
            const next = src[i + 1];
            if (next === '\\') {
                tokens.push({ type: 'linebreak', value: '\\\\' });
                i += 2;
                // Optional spacing like \\[4pt]
                if (src[i] === '[') {
                    const close = src.indexOf(']', i + 1);
                    if (close !== -1 && close - i <= 24) i = close + 1;
                }
                continue;
            }
            if (/[a-zA-Z]/.test(next)) {
                let j = i + 1;
                while (j < len && /[a-zA-Z]/.test(src[j])) j += 1;
                if (j < len && src[j] === '*' && (src.slice(i + 1, j) === 'operatorname')) {
                    j += 1;
                }
                tokens.push({ type: 'cmd', value: src.slice(i + 1, j) });
                i = j;
                continue;
            }
            tokens.push({ type: 'cmd', value: next });
            i += 2;
            continue;
        }
        if (ch === '{' || ch === '}' || ch === '^' || ch === '_' || ch === '&') {
            tokens.push({ type: ch, value: ch });
            i += 1;
            continue;
        }
        if (/[0-9]/.test(ch)) {
            let j = i;
            while (j < len && /[0-9]/.test(src[j])) j += 1;
            if (j + 1 < len && src[j] === '.' && /[0-9]/.test(src[j + 1])) {
                j += 1;
                while (j < len && /[0-9]/.test(src[j])) j += 1;
            }
            tokens.push({ type: 'num', value: src.slice(i, j) });
            i = j;
            continue;
        }
        tokens.push({ type: 'char', value: ch });
        i += 1;
    }
    return tokens;
}

function parseLatexAst(src, displayMode = false) {
    const tokens = tokenizeLatex(String(src || ''));
    let pos = 0;

    const peek = () => tokens[pos] || null;
    const consume = () => tokens[pos++] || null;

    const readRawGroupText = () => {
        const tok = peek();
        if (!tok) return '';
        if (tok.type !== '{') {
            consume();
            return tok.type === 'cmd' ? (SYMBOLS[tok.value] || tok.value) : tok.value;
        }
        consume(); // '{'
        let depth = 1;
        let out = '';
        while (pos < tokens.length && depth > 0) {
            const t = consume();
            if (t.type === '{') { depth += 1; out += '{'; }
            else if (t.type === '}') { depth -= 1; if (depth > 0) out += '}'; }
            else if (t.type === 'cmd') {
                if (t.value === ' ') out += ' ';
                else if (SYMBOLS[t.value]) out += SYMBOLS[t.value];
                else if (GREEK_LOWER[t.value]) out += GREEK_LOWER[t.value];
                else if (GREEK_UPPER[t.value]) out += GREEK_UPPER[t.value];
                else if (t.value.length === 1) out += t.value;
                else out += '\\' + t.value;
            } else {
                out += t.value;
            }
        }
        return out;
    };

    const readOptionalBracket = () => {
        const tok = peek();
        if (!tok || tok.type !== 'char' || tok.value !== '[') return null;
        consume(); // '['
        const nodes = [];
        while (pos < tokens.length) {
            const t = peek();
            if (t.type === 'char' && t.value === ']') {
                consume();
                break;
            }
            if (t.type === '}') break;
            const n = parseAtomWithScripts();
            if (n) nodes.push(n);
        }
        return wrapRow(nodes);
    };

    const readDelimiter = () => {
        const t = consume();
        if (!t) return '';
        if (t.type === 'char' && t.value === '.') return '';
        if (t.type === 'cmd') {
            if (t.value === '{' || t.value === '}') return t.value;
            if (t.value === '|') return '‖';
            return SYMBOLS[t.value] || t.value;
        }
        return t.value;
    };

    const parseArg = () => {
        const tok = peek();
        if (!tok) return mNode('mrow', null, []);
        if (tok.type === '{') {
            consume();
            const items = parseSequence((t) => t.type === '}');
            if (peek()?.type === '}') consume();
            return wrapRow(items);
        }
        return parseAtom() || mNode('mrow', null, []);
    };

    const parseEnvironment = (envName) => {
        // Optional column spec for \begin{array}{cc}
        if (envName === 'array' && peek()?.type === '{') {
            readRawGroupText();
        }
        const rows = [];
        let curRow = [];
        let curCell = [];
        while (pos < tokens.length) {
            const t = peek();
            if (t.type === 'cmd' && t.value === 'end') {
                consume();
                readRawGroupText();
                break;
            }
            if (t.type === '&') {
                consume();
                curRow.push(wrapRow(curCell));
                curCell = [];
                continue;
            }
            if (t.type === 'linebreak') {
                consume();
                curRow.push(wrapRow(curCell));
                rows.push(curRow);
                curRow = [];
                curCell = [];
                continue;
            }
            const node = parseAtomWithScripts();
            if (node) curCell.push(node);
        }
        if (curCell.length > 0 || curRow.length > 0) {
            curRow.push(wrapRow(curCell));
            rows.push(curRow);
        }
        const mtrNodes = rows.map((r) => mNode('mtr', null, r.map((cell) => mNode('mtd', null, [cell]))));
        const table = mNode('mtable', null, mtrNodes);
        const delims = ENV_DELIMS[envName];
        if (delims) {
            const out = [];
            if (delims[0]) out.push(mText('mo', delims[0], { stretchy: 'true' }));
            out.push(table);
            if (delims[1]) out.push(mText('mo', delims[1], { stretchy: 'true' }));
            return wrapRow(out);
        }
        return table;
    };

    const parseAtom = () => {
        const tok = consume();
        if (!tok) return null;

        if (tok.type === '{') {
            const items = parseSequence((t) => t.type === '}');
            if (peek()?.type === '}') consume();
            return wrapRow(items);
        }
        if (tok.type === '}' || tok.type === '&') {
            return null;
        }
        if (tok.type === 'linebreak') {
            return mNode('mspace', { width: '1em' }, []);
        }
        if (tok.type === 'num') {
            return mText('mn', tok.value);
        }
        if (tok.type === 'char') {
            const c = tok.value;
            if (c === "'") return mText('mo', '′');
            if (/[a-zA-Z]/.test(c)) return mText('mi', c);
            if (/[\u4e00-\u9fff\u3000-\u303f\uff00-\uffef]/.test(c)) return mText('mtext', c);
            return mText('mo', c);
        }

        // Command token
        const cmd = tok.value;
        if (IGNORED_COMMANDS.has(cmd)) return null;
        if (SPACES[cmd]) return mNode('mspace', { width: SPACES[cmd] }, []);
        if (cmd === '{' || cmd === '}' || cmd === '%' || cmd === '$' || cmd === '#' || cmd === '_' || cmd === '&') {
            return mText('mo', cmd);
        }
        if (cmd === '|') return mText('mo', '‖');

        if (cmd === 'frac' || cmd === 'dfrac' || cmd === 'tfrac' || cmd === 'cfrac') {
            const num = parseArg();
            const den = parseArg();
            return mNode('mfrac', null, [num, den]);
        }
        if (cmd === 'binom' || cmd === 'dbinom' || cmd === 'tbinom') {
            const top = parseArg();
            const bot = parseArg();
            return mNode('mrow', null, [
                mText('mo', '(', { stretchy: 'true' }),
                mNode('mfrac', { linethickness: '0' }, [top, bot]),
                mText('mo', ')', { stretchy: 'true' }),
            ]);
        }
        if (cmd === 'sqrt') {
            const idx = readOptionalBracket();
            const body = parseArg();
            return idx ? mNode('mroot', null, [body, idx]) : mNode('msqrt', null, [body]);
        }
        if (cmd === 'overset') {
            const over = parseArg();
            const base = parseArg();
            return mNode('mover', null, [base, over]);
        }
        if (cmd === 'underset') {
            const under = parseArg();
            const base = parseArg();
            return mNode('munder', null, [base, under]);
        }
        if (cmd === 'xrightarrow' || cmd === 'xleftarrow') {
            const under = readOptionalBracket();
            const over = parseArg();
            const arrow = mText('mo', cmd === 'xrightarrow' ? '→' : '←', { stretchy: 'true' });
            if (under) return mNode('munderover', null, [arrow, under, over]);
            return mNode('mover', null, [arrow, over]);
        }
        if (ACCENTS[cmd]) {
            const base = parseArg();
            return mNode('mover', null, [base, mText('mo', ACCENTS[cmd], { stretchy: 'true' })]);
        }
        if (UNDER_ACCENTS[cmd]) {
            const base = parseArg();
            return mNode('munder', null, [base, mText('mo', UNDER_ACCENTS[cmd], { stretchy: 'true' })]);
        }
        if (cmd === 'text' || cmd === 'textrm' || cmd === 'mbox' || cmd === 'hbox') {
            return mText('mtext', readRawGroupText());
        }
        if (cmd === 'textbf') {
            return mText('mtext', readRawGroupText(), { mathvariant: 'bold' });
        }
        if (cmd === 'textit') {
            return mText('mtext', readRawGroupText(), { mathvariant: 'italic' });
        }
        if (cmd === 'texttt' || cmd === 'mathtt') {
            return mText('mtext', readRawGroupText(), { mathvariant: 'monospace' });
        }
        if (cmd === 'mathrm' || cmd === 'operatorname' || cmd === 'operatorname*') {
            const text = readRawGroupText();
            const node = mText('mi', text, { mathvariant: 'normal' });
            if (cmd === 'operatorname*') node._movableLimits = true;
            return node;
        }
        if (cmd === 'mathbf' || cmd === 'boldsymbol' || cmd === 'bm') {
            return mNode('mrow', { mathvariant: 'bold' }, [parseArg()]);
        }
        if (cmd === 'mathit') {
            return mNode('mrow', { mathvariant: 'italic' }, [parseArg()]);
        }
        if (cmd === 'mathsf') {
            return mNode('mrow', { mathvariant: 'sans-serif' }, [parseArg()]);
        }
        if (cmd === 'mathcal' || cmd === 'mathscr') {
            return mNode('mrow', { mathvariant: 'script' }, [parseArg()]);
        }
        if (cmd === 'mathfrak') {
            return mNode('mrow', { mathvariant: 'fraktur' }, [parseArg()]);
        }
        if (cmd === 'mathbb') {
            const raw = readRawGroupText();
            const mapped = Array.from(raw).map((c) => DOUBLE_STRUCK[c] || c).join('');
            return mText('mi', mapped, { mathvariant: 'normal' });
        }
        if (cmd === 'pmod') {
            const arg = parseArg();
            return mNode('mrow', null, [
                mNode('mspace', { width: '0.5em' }, []),
                mText('mo', '('),
                mText('mi', 'mod', { mathvariant: 'normal' }),
                mNode('mspace', { width: '0.278em' }, []),
                arg,
                mText('mo', ')'),
            ]);
        }
        if (cmd === 'color' || cmd === 'textcolor') {
            readRawGroupText(); // consume color name without emitting style attrs
            return cmd === 'textcolor' ? parseArg() : null;
        }
        if (cmd === 'left') {
            const open = readDelimiter();
            const inner = parseSequence((t) => t.type === 'cmd' && t.value === 'right');
            let close = '';
            if (peek()?.type === 'cmd' && peek()?.value === 'right') {
                consume();
                close = readDelimiter();
            }
            const out = [];
            if (open) out.push(mText('mo', open, { stretchy: 'true' }));
            out.push(...inner);
            if (close) out.push(mText('mo', close, { stretchy: 'true' }));
            return wrapRow(out);
        }
        if (cmd === 'right') {
            readDelimiter();
            return null;
        }
        if (cmd === 'begin') {
            const envName = readRawGroupText().trim();
            if (TABLE_ENVS.has(envName)) {
                return parseEnvironment(envName);
            }
            const inner = parseSequence((t) => t.type === 'cmd' && t.value === 'end');
            if (peek()?.type === 'cmd' && peek()?.value === 'end') {
                consume();
                readRawGroupText();
            }
            return wrapRow(inner);
        }
        if (cmd === 'end') {
            readRawGroupText();
            return null;
        }
        if (cmd === 'not') {
            const next = peek();
            if (next?.type === 'char' && next.value === '=') { consume(); return mText('mo', '≠'); }
            if (next?.type === 'cmd' && next.value === 'in') { consume(); return mText('mo', '∉'); }
            if (next?.type === 'cmd' && next.value === 'subset') { consume(); return mText('mo', '⊄'); }
            if (next?.type === 'cmd' && next.value === 'equiv') { consume(); return mText('mo', '≢'); }
            return mText('mo', '¬');
        }
        if (BIG_OPS[cmd]) {
            const op = mText('mo', BIG_OPS[cmd]);
            op._movableLimits = cmd !== 'int' && cmd !== 'iint' && cmd !== 'iiint' && cmd !== 'oint';
            return op;
        }
        if (NAMED_FUNCS.has(cmd)) {
            const fn = mText('mi', cmd, { mathvariant: 'normal' });
            if (LIMIT_FUNCS.has(cmd)) fn._movableLimits = true;
            return fn;
        }
        if (GREEK_LOWER[cmd]) return mText('mi', GREEK_LOWER[cmd]);
        if (GREEK_UPPER[cmd]) return mText('mi', GREEK_UPPER[cmd], { mathvariant: 'normal' });
        if (SYMBOLS[cmd]) return mText('mo', SYMBOLS[cmd]);

        // Fallback: preserve unrecognized command text cleanly (escaped)
        return mText('mtext', '\\' + cmd);
    };

    const parseAtomWithScripts = () => {
        let base = parseAtom();
        if (!base) return null;
        let sub = null;
        let sup = null;
        let forceLimits = false;
        let forceNoLimits = false;

        while (pos < tokens.length) {
            const t = peek();
            if (t.type === 'cmd' && t.value === 'limits') {
                consume();
                forceLimits = true;
                continue;
            }
            if (t.type === 'cmd' && t.value === 'nolimits') {
                consume();
                forceNoLimits = true;
                continue;
            }
            if (t.type === '_' && sub === null) {
                consume();
                sub = parseArg();
                continue;
            }
            if (t.type === '^' && sup === null) {
                consume();
                sup = parseArg();
                continue;
            }
            break;
        }

        if (sub === null && sup === null) return base;
        const useOverUnder = !forceNoLimits && (forceLimits || (displayMode && base._movableLimits));
        if (sub !== null && sup !== null) {
            return mNode(useOverUnder ? 'munderover' : 'msubsup', null, [base, sub, sup]);
        }
        if (sub !== null) {
            return mNode(useOverUnder ? 'munder' : 'msub', null, [base, sub]);
        }
        return mNode(useOverUnder ? 'mover' : 'msup', null, [base, sup]);
    };

    const parseSequence = (stopFn) => {
        const nodes = [];
        while (pos < tokens.length) {
            const t = peek();
            if (stopFn && stopFn(t)) break;
            if (t.type === '^' || t.type === '_') {
                // Leading script without base (e.g. `{}_1^2 X`)
                const empty = mNode('mrow', null, []);
                let sub = null;
                let sup = null;
                while (peek() && (peek().type === '^' || peek().type === '_')) {
                    const kind = consume().type;
                    if (kind === '_' && sub === null) sub = parseArg();
                    else if (kind === '^' && sup === null) sup = parseArg();
                    else parseArg();
                }
                if (sub && sup) nodes.push(mNode('msubsup', null, [empty, sub, sup]));
                else if (sub) nodes.push(mNode('msub', null, [empty, sub]));
                else if (sup) nodes.push(mNode('msup', null, [empty, sup]));
                continue;
            }
            const node = parseAtomWithScripts();
            if (node) nodes.push(node);
        }
        return nodes;
    };

    const children = parseSequence(null);
    return mNode('math', displayMode ? { display: 'block' } : null, [wrapRow(children)]);
}

function astToHtml(node) {
    let attrs = '';
    if (node.attrs) {
        for (const [k, v] of Object.entries(node.attrs)) {
            if (v != null && v !== '') {
                attrs += ' ' + k + '="' + escMathHtml(v) + '"';
            }
        }
    }
    if (node.text !== undefined) {
        return '<' + node.tag + attrs + '>' + escMathHtml(node.text) + '</' + node.tag + '>';
    }
    const inner = (node.children || []).map(astToHtml).join('');
    return '<' + node.tag + attrs + '>' + inner + '</' + node.tag + '>';
}

function astToDom(node, doc) {
    const el = doc.createElementNS(MATH_NS, node.tag);
    if (node.attrs) {
        for (const [k, v] of Object.entries(node.attrs)) {
            if (v != null && v !== '') el.setAttribute(k, String(v));
        }
    }
    if (node.text !== undefined) {
        el.textContent = node.text;
    } else if (node.children) {
        for (const child of node.children) {
            el.appendChild(astToDom(child, doc));
        }
    }
    return el;
}

export function renderLatexToMathML(tex, { displayMode = false } = {}) {
    const ast = parseLatexAst(tex, displayMode);
    return astToHtml(ast);
}

export function renderLatexToMathNode(tex, { displayMode = false, doc = document } = {}) {
    const ast = parseLatexAst(tex, displayMode);
    return astToDom(ast, doc);
}

// Find the next valid inline math span (`$...$` or `\(...\)`) starting at or
// after `fromIndex` in a single-line or paragraph string.
// Follows Pandoc/GitHub GFM rules so currency prose (`$10 to $20`, `$5-$10`,
// `\$100`) is never misparsed as math while `$2080$`, `$10\times10$`, `$x^2$`
// all parse accurately.
export function findNextInlineMath(text, fromIndex = 0) {
    const len = text.length;
    for (let i = fromIndex; i < len; i += 1) {
        const ch = text[i];
        // Skip escaped characters
        if (ch === '\\') {
            if (i + 1 < len && text[i + 1] === '(') {
                // LaTeX inline \( ... \)
                let j = i + 2;
                while (j + 1 < len) {
                    if (text[j] === '\n') break;
                    if (text[j] === '\\' && text[j + 1] === ')') {
                        const inner = text.slice(i + 2, j).trim();
                        if (inner) {
                            return { start: i, end: j + 2, tex: inner, displayMode: false };
                        }
                        break;
                    }
                    if (text[j] === '\\') { j += 2; continue; }
                    j += 1;
                }
            }
            if (i + 1 < len && text[i + 1] === '[') {
                // Single-line \[ ... \]
                let j = i + 2;
                while (j + 1 < len) {
                    if (text[j] === '\n') break;
                    if (text[j] === '\\' && text[j + 1] === ']') {
                        const inner = text.slice(i + 2, j).trim();
                        if (inner) {
                            return { start: i, end: j + 2, tex: inner, displayMode: true };
                        }
                        break;
                    }
                    if (text[j] === '\\') { j += 2; continue; }
                    j += 1;
                }
            }
            i += 1;
            continue;
        }
        if (ch !== '$') continue;

        // Inline $$ ... $$ on a single line
        if (i + 1 < len && text[i + 1] === '$') {
            let j = i + 2;
            while (j + 1 < len) {
                if (text[j] === '\n') break;
                if (text[j] === '\\') { j += 2; continue; }
                if (text[j] === '$' && text[j + 1] === '$') {
                    const inner = text.slice(i + 2, j).trim();
                    if (inner) {
                        return { start: i, end: j + 2, tex: inner, displayMode: true };
                    }
                    break;
                }
                j += 1;
            }
            i += 1;
            continue;
        }

        // Single-dollar inline math: opening `$` cannot be followed by whitespace
        if (i + 1 >= len || /\s/.test(text[i + 1])) continue;
        // Avoid matching immediately after an ASCII letter/digit (e.g. `foo$bar$`)
        if (i > 0 && /[A-Za-z0-9]/.test(text[i - 1])) continue;

        let j = i + 1;
        while (j < len) {
            if (text[j] === '\n') break;
            if (text[j] === '\\') { j += 2; continue; }
            if (text[j] === '$') {
                // Closing `$` cannot be preceded by whitespace, cannot be `$$`,
                // and cannot be followed by an ASCII digit (e.g. `$10-$20`).
                if (j > i + 1
                    && !/\s/.test(text[j - 1])
                    && text[j + 1] !== '$'
                    && !(j + 1 < len && /[0-9]/.test(text[j + 1]))) {
                    return {
                        start: i,
                        end: j + 1,
                        tex: text.slice(i + 1, j),
                        displayMode: false,
                    };
                }
                break;
            }
            j += 1;
        }
    }
    return null;
}

// Match a display math block starting at `lines[startIdx]`:
//   - `$$ ... $$` (single-line or multi-line)
//   - `\[ ... \]` (single-line or multi-line)
// Returns `{ tex, nextIndex }` or `null`.
export function matchDisplayMathBlock(lines, startIdx) {
    const line = lines[startIdx];
    if (typeof line !== 'string') return null;
    const trimmed = line.trim();

    if (trimmed.startsWith('$$')) {
        const rest = trimmed.slice(2);
        if (rest.endsWith('$$') && rest.length >= 2) {
            const inner = rest.slice(0, -2).trim();
            if (inner) return { tex: inner, nextIndex: startIdx + 1 };
        }
        // Multi-line $$ ... $$
        const body = [];
        if (rest) body.push(rest);
        let j = startIdx + 1;
        while (j < lines.length) {
            const t = lines[j].trim();
            if (t.endsWith('$$')) {
                const before = t.slice(0, -2).trim();
                if (before) body.push(before);
                const tex = body.join('\n').trim();
                return tex ? { tex, nextIndex: j + 1 } : null;
            }
            body.push(lines[j]);
            j += 1;
        }
        return null;
    }

    if (trimmed.startsWith('\\[')) {
        const rest = trimmed.slice(2);
        if (rest.endsWith('\\]') && rest.length >= 2) {
            const inner = rest.slice(0, -2).trim();
            if (inner) return { tex: inner, nextIndex: startIdx + 1 };
        }
        const body = [];
        if (rest) body.push(rest);
        let j = startIdx + 1;
        while (j < lines.length) {
            const t = lines[j].trim();
            if (t.endsWith('\\]')) {
                const before = t.slice(0, -2).trim();
                if (before) body.push(before);
                const tex = body.join('\n').trim();
                return tex ? { tex, nextIndex: j + 1 } : null;
            }
            body.push(lines[j]);
            j += 1;
        }
        return null;
    }

    return null;
}

// Protect math segments in raw Markdown while skipping fenced/inline code,
// invoke `parseMarkdown(protectedMd)`, then replace placeholders with MathML.
// Used by File Tab Markdown preview (marked + DOMPurify).
export function renderMarkdownWithMath(markdown, parseMarkdown) {
    const src = String(markdown || '').replace(/\r\n/g, '\n');
    const lines = src.split('\n');
    const blocks = [];
    const inlines = [];
    const nonce = 'OMTMATH' + Math.random().toString(36).slice(2, 8).toUpperCase();
    const outLines = [];

    const replaceInlineMathInLine = (line) => {
        let out = '';
        let i = 0;
        const len = line.length;
        while (i < len) {
            // Preserve inline code spans verbatim (any backtick run length).
            if (line[i] === '`') {
                let run = 1;
                while (i + run < len && line[i + run] === '`') run += 1;
                const delim = '`'.repeat(run);
                const close = line.indexOf(delim, i + run);
                if (close !== -1) {
                    out += line.slice(i, close + run);
                    i = close + run;
                    continue;
                }
                out += delim;
                i += run;
                continue;
            }
            const nextCode = line.indexOf('`', i);
            const limit = nextCode === -1 ? len : nextCode;
            const seg = line.slice(i, limit);
            let cursor = 0;
            while (cursor < seg.length) {
                const hit = findNextInlineMath(seg, cursor);
                if (!hit) {
                    out += seg.slice(cursor);
                    break;
                }
                out += seg.slice(cursor, hit.start);
                const idx = inlines.length;
                inlines.push({ tex: hit.tex, displayMode: hit.displayMode });
                out += nonce + 'INLINE' + idx + 'END';
                cursor = hit.end;
            }
            i = limit;
        }
        return out;
    };

    let idx = 0;
    while (idx < lines.length) {
        const line = lines[idx];
        const trimmed = line.trimStart();
        const fenceMatch = /^(```+|~~~+)([^\s`]*)\s*$/.exec(trimmed);
        if (fenceMatch) {
            const marker = fenceMatch[1];
            const lang = (fenceMatch[2] || '').toLowerCase();
            const closeRe = new RegExp('^' + marker[0] + '{' + marker.length + ',}\\s*$');
            if (lang === 'math') {
                const body = [];
                idx += 1;
                while (idx < lines.length && !closeRe.test(lines[idx].trimStart())) {
                    body.push(lines[idx]);
                    idx += 1;
                }
                if (idx < lines.length) idx += 1;
                const tex = body.join('\n').trim();
                if (tex) {
                    const bIdx = blocks.length;
                    blocks.push(tex);
                    outLines.push('', nonce + 'BLOCK' + bIdx + 'END', '');
                }
                continue;
            }
            outLines.push(line);
            idx += 1;
            while (idx < lines.length) {
                outLines.push(lines[idx]);
                const isClose = closeRe.test(lines[idx].trimStart());
                idx += 1;
                if (isClose) break;
            }
            continue;
        }

        const displayBlock = matchDisplayMathBlock(lines, idx);
        if (displayBlock) {
            const bIdx = blocks.length;
            blocks.push(displayBlock.tex);
            outLines.push('', nonce + 'BLOCK' + bIdx + 'END', '');
            idx = displayBlock.nextIndex;
            continue;
        }

        outLines.push(replaceInlineMathInLine(line));
        idx += 1;
    }

    let html = String(parseMarkdown(outLines.join('\n')) || '');
    if (blocks.length > 0) {
        const blockRe = new RegExp('(?:<p>\\s*)?' + nonce + 'BLOCK(\\d+)END(?:\\s*<\\/p>)?', 'g');
        html = html.replace(blockRe, (_, n) => renderLatexToMathML(blocks[Number(n)], { displayMode: true }));
    }
    if (inlines.length > 0) {
        const inlineRe = new RegExp(nonce + 'INLINE(\\d+)END', 'g');
        html = html.replace(inlineRe, (_, n) => {
            const item = inlines[Number(n)];
            return renderLatexToMathML(item.tex, { displayMode: item.displayMode });
        });
    }
    return html;
}
