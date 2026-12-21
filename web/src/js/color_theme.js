// Shared by every omta entry. Only color data is accepted, never executable CSS.
(function () {
    'use strict';
    const KEY = 'omt_color_theme_v1';
    const cool = {
    "dark": {
        "bg": "#0c0e14",
        "surface": "#131720",
        "surface-raised": "#1a202b",
        "input-bg": "#1a202b",
        "border-soft": "#222a36",
        "border": "#2b3442",
        "border-strong": "#44536a",
        "text": "#e0e6ef",
        "muted": "#98a5b7",
        "subtle": "#8794a6",
        "accent": "#64e6a2",
        "accent-soft": "#163b2b",
        "accent-ink": "#062b1a",
        "focus-color": "#64e6a233",
        "danger": "#ff7283",
        "success": "#64e6a2",
        "success-soft": "#64e6a21a",
        "success-border": "#64e6a24d",
        "success-bg": "#64e6a20d",
        "info": "#78b8ff",
        "warm": "#ffb454",
        "overlay": "#07090dcc",
        "surface-hover": "#202937",
        "bg-glow": "#64e6a214",
        "bg-cool-glow": "#29345155",
        "bg-bottom-glow": "#64e6a208",
        "scroll-hover": "#44536a",
        "header-shadow": "#0003",
        "accent-sheen": "#64e6a214",
        "accent-softer": "#64e6a20d",
        "accent-glow": "#64e6a21f",
        "accent-hover": "#85efb6",
        "table-head": "#1a202b99",
        "row-border": "#2b344280",
        "danger-soft": "#ff72831a",
        "danger-border": "#ff72834d",
        "danger-bg": "#ff72830d",
        "muted-soft": "#98a5b71a",
        "muted-bg": "#98a5b708",
        "info-soft": "#78b8ff1a"
    },
    "light": {
        "bg": "#f3f5f4",
        "surface": "#ffffff",
        "surface-raised": "#edf2ef",
        "input-bg": "#ffffff",
        "border-soft": "#e0e7e3",
        "border": "#ccd8d0",
        "border-strong": "#93a49a",
        "text": "#202e27",
        "muted": "#52665a",
        "subtle": "#5e7167",
        "accent": "#167447",
        "accent-soft": "#e2f3e9",
        "accent-ink": "#ffffff",
        "focus-color": "#16744733",
        "danger": "#b4233c",
        "success": "#167447",
        "success-soft": "#1674471a",
        "success-border": "#1674474d",
        "success-bg": "#1674470d",
        "info": "#2168a5",
        "warm": "#9a5a00",
        "overlay": "#12201959",
        "surface-hover": "#f0f5f2",
        "bg-glow": "#1674470f",
        "bg-cool-glow": "#d5dfd966",
        "bg-bottom-glow": "#16744708",
        "scroll-hover": "#93a49a",
        "header-shadow": "#1933261a",
        "accent-sheen": "#1674471a",
        "accent-softer": "#16744712",
        "accent-glow": "#1674471f",
        "accent-hover": "#1d8b58",
        "table-head": "#d5dfd966",
        "row-border": "#d5dfd9cc",
        "danger-soft": "#b4233c1a",
        "danger-border": "#b4233c4d",
        "danger-bg": "#b4233c0d",
        "muted-soft": "#5a6b6114",
        "muted-bg": "#5a6b610a",
        "info-soft": "#2168a51a"
    }
};
    const warm = {
        light: {bg:'#f7f0dc', surface:'#fff9e9', 'surface-raised':'#eee4ca',
            'surface-hover':'#e9ddbf', 'border-soft':'#e0d5b8', border:'#cdbf9e', 'border-strong':'#9e8d65',
            text:'#29251c', muted:'#61563f', subtle:'#6b6049', 'scroll-hover':'#9e8d65',
            overlay:'#28231459', 'bg-cool-glow':'#b2975166', 'table-head':'#dfd0aa66', 'row-border':'#cdbf9ecc'},
        dark: {bg:'#17140f', surface:'#1e1a14', 'surface-raised':'#29231a',
            'surface-hover':'#332b20', 'border-soft':'#393124', border:'#49402f', 'border-strong':'#75644a',
            text:'#eee5d3', muted:'#b9aa90', subtle:'#b1a188', 'scroll-hover':'#75644a',
            overlay:'#100d09cc', 'bg-cool-glow':'#51402955', 'table-head':'#29231a99', 'row-border':'#49402f80'}
    };
    const terminalKeys = new Set(['background','foreground','cursor','cursorAccent',
        'selectionBackground','selectionForeground','black','red','green','yellow','blue',
        'magenta','cyan','white','brightBlack','brightRed','brightGreen','brightYellow',
        'brightBlue','brightMagenta','brightCyan','brightWhite','extendedAnsi']);
    const uiKeys = new Set([...Object.keys(cool.dark), 'agent-user','agent-assistant','agent-tool']);
    const object = value => value && typeof value === 'object' && !Array.isArray(value);
    function color(value, key, alpha = false) {
        if (typeof value !== 'string' || !(alpha ? /^#(?:[0-9a-f]{3}|[0-9a-f]{4}|[0-9a-f]{6}|[0-9a-f]{8})$/i : /^#(?:[0-9a-f]{3}|[0-9a-f]{6})$/i).test(value)) {
            throw Error('Use hex colors' + (alpha ? ' (optional alpha)' : '') + ': ' + key);
        }
        return value.length < 6 ? '#' + [...value.slice(1)].map(c => c + c).join('') : value;
    }
    function validate(config) {
        if (!object(config) || Object.keys(config).some(k => !['light','dark'].includes(k))) throw Error('Expected light / dark color settings');
        const result = {};
        for (const mode of ['light','dark']) {
            const entry = config[mode] ?? {temperature:-100, custom:{}};
            if (!object(entry) || Object.keys(entry).some(k => !['temperature','custom'].includes(k))) throw Error('Unknown color setting');
            if (!Number.isFinite(entry.temperature) || entry.temperature < -100 || entry.temperature > 100) throw Error('Temperature must be between -100 and 100');
            const custom = entry.custom === undefined ? {} : entry.custom;
            if (!object(custom) || Object.keys(custom).some(k => !['ui','terminal'].includes(k))) throw Error('Expected ui / terminal color maps');
            const normalized = {};
            for (const group of ['ui','terminal']) {
                if (custom[group] === undefined) continue;
                if (!object(custom[group])) throw Error('Expected a color map: ' + group);
                normalized[group] = {};
                for (const [key, value] of Object.entries(custom[group])) {
                    if (!(group === 'ui' ? uiKeys : terminalKeys).has(key)) throw Error('Unknown color: ' + key);
                    if (group === 'terminal' && key === 'extendedAnsi') {
                        if (!Array.isArray(value) || value.length > 240) throw Error('extendedAnsi must contain up to 240 colors (16–255)');
                        normalized[group][key] = value.map((item, index) => color(item, 'extendedAnsi[' + index + ']'));
                    } else {
                        const alpha = group === 'ui' || key === 'selectionBackground';
                        normalized[group][key] = color(value, key, alpha);
                    }
                }
            }
            result[mode] = {temperature:entry.temperature, custom:normalized};
        }
        return result;
    }
    function read() {
        try { return validate(JSON.parse(localStorage.getItem(KEY)) || {}); }
        catch (_) { return validate({}); }
    }
    function mode() {
        let pref;
        try { pref = localStorage.getItem('theme'); } catch (_) {}
        return pref === 'light' || pref === 'dark' ? pref
            : (window.matchMedia?.('(prefers-color-scheme: dark)').matches ? 'dark' : 'light');
    }
    function mix(a, b, ratio) {
        return '#' + a.slice(1).match(/../g).map((part, i) =>
            Math.round(parseInt(part,16) * (1-ratio) + parseInt(b.slice(1+i*2,3+i*2),16) * ratio)
                .toString(16).padStart(2,'0')).join('');
    }
    function palette(selected = mode(), config = read()) {
        const entry = config[selected];
        const ui = {...cool[selected]};
        for (const [key,value] of Object.entries(warm[selected])) {
            const midpoint = mix(ui[key], value, .5);
            const rgb = midpoint.slice(1, 7).match(/../g).map(part => parseInt(part, 16));
            const gray = Math.round(rgb[0] * .2126 + rgb[1] * .7152 + rgb[2] * .0722).toString(16).padStart(2, '0');
            const neutral = '#' + gray.repeat(3) + midpoint.slice(7);
            ui[key] = entry.temperature < 0
                ? mix(neutral, ui[key], -entry.temperature / 100)
                : mix(neutral, value, entry.temperature / 100);
        }
        Object.assign(ui, entry.custom.ui);
        // Derive dependent accents only when their source is explicitly changed;
        // users can still override each resulting color independently.
        const custom = entry.custom.ui || {};
        for (const [source, suffixes] of Object.entries({
            success: {soft:'1a', border:'4d', bg:'0d'},
            danger: {soft:'1a', border:'4d', bg:'0d'},
            info: {soft:'1a'},
            muted: {soft:'1a', bg:'08'},
        })) {
            if (!custom[source]) continue;
            for (const [suffix, alpha] of Object.entries(suffixes)) {
                const key = source + '-' + suffix;
                if (!Object.hasOwn(custom, key)) ui[key] = custom[source].slice(0, 7) + alpha;
            }
        }
        if (custom.accent) {
            const accent = color(custom.accent, 'accent', true).slice(0, 7);
            for (const [key, alpha] of Object.entries({'focus-color':'33','accent-sheen':'14','accent-softer':'0d','accent-glow':'1f','bg-glow':'14','bg-bottom-glow':'08'})) {
                if (!Object.hasOwn(custom, key)) ui[key] = accent + alpha;
            }
            if (!Object.hasOwn(custom, 'accent-soft')) ui['accent-soft'] = mix(ui.bg.slice(0, 7), accent, selected === 'light' ? .10 : .22);
            if (!Object.hasOwn(custom, 'accent-ink')) {
                const components = accent.slice(1).match(/../g).map(part => parseInt(part, 16) / 255)
                    .map(value => value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4);
                const luminance = components[0] * .2126 + components[1] * .7152 + components[2] * .0722;
                ui['accent-ink'] = luminance > .179 ? '#000000' : '#ffffff';
            }
            if (!Object.hasOwn(custom, 'accent-hover')) ui['accent-hover'] = mix(accent, selected === 'light' ? '#000000' : '#ffffff', .12);
        }
        ui['agent-user'] = entry.custom.ui?.['agent-user'] || ui.accent;
        ui['agent-assistant'] = entry.custom.ui?.['agent-assistant'] || ui.text;
        ui['agent-tool'] = entry.custom.ui?.['agent-tool'] || ui.muted;
        return ui;
    }
    let nativeUnavailable = false;
    let nativeRunning = false;
    let pendingNativeColors = null;
    let lastNativeColors = '';
    async function syncNativeColors(colors, selected) {
        const invoke = window.__OMT_SHELL_INVOKE__ || window.__TAURI__?.core?.invoke
            || window.__omtShellBridge?.invokeCommand?.(window);
        if (nativeUnavailable || typeof invoke !== 'function') return;
        pendingNativeColors = {dark:selected === 'dark', background:colors.bg.slice(0, 7),
            foreground:colors.text.slice(0, 7), accent:colors.accent.slice(0, 7)};
        if (nativeRunning) return;
        nativeRunning = true;
        try {
            while (pendingNativeColors && !nativeUnavailable) {
                const payload = pendingNativeColors;
                pendingNativeColors = null;
                const signature = JSON.stringify(payload);
                if (signature === lastNativeColors) continue;
                try {
                    await invoke('omtn_set_theme', payload);
                    lastNativeColors = signature;
                } catch (error) {
                    // Older omtn can still use all omta color controls. Probe
                    // once for the optional capability; transient errors retry
                    // on the next actual appearance change.
                    if (/unknown|not found|not allowed|not permitted|unrecognized|unsupported|unavailable on/i.test(String(error))) nativeUnavailable = true;
                }
            }
        } finally { nativeRunning = false; }
    }
    function apply() {
        if (!document.body) return;
        const selected = mode();
        const config = read();
        document.body.classList.toggle('theme-light', selected === 'light');
        document.body.dataset.colorMode = selected;
        const active = palette(selected, config);
        for (const [key,value] of Object.entries(active)) {
            document.body.style.setProperty('--omt-' + key, value);
        }
        // Ambient glow intensity (0..1) is a display preference, not color
        // data — kept out of the validated palette on purpose. Absent or
        // out-of-range key = full strength.
        try {
            const raw = parseFloat(localStorage.getItem('omt_ambient_level'));
            if (Number.isFinite(raw) && raw >= 0 && raw <= 1) {
                document.body.style.setProperty('--omt-ambient-level', String(raw));
            } else {
                document.body.style.removeProperty('--omt-ambient-level');
            }
        } catch (_) {}
        // Terminal backdrop mode is a display preference like the ambient
        // level: 'ambient' lets the canvas go transparent (terminal.js).
        try {
            document.body.classList.toggle('terminal-ambient',
                localStorage.getItem('omt_terminal_backdrop') === 'ambient');
        } catch (_) {}
        void syncNativeColors(active, selected);
        // The omtn bootstrap cannot load omta yet. Share only the three opaque
        // colors it needs; this contains no executable CSS or account data.
        try {
            const snapshot = {};
            for (const mode of ['light', 'dark']) {
                const colors = palette(mode, config);
                snapshot[mode] = Object.fromEntries(['bg', 'text', 'accent'].map(key => [key, colors[key].slice(0, 7)]));
            }
            localStorage.setItem('omt_startup_colors_v1', JSON.stringify(snapshot));
        } catch (_) {}
    }
    function save(config) {
        const normalized = validate(config);
        localStorage.setItem(KEY, JSON.stringify(normalized));
        apply();
        window.dispatchEvent(new Event('omt-colors-changed'));
    }
    function terminal(base = {}, selected = mode(), config = read()) {
        const ui = palette(selected, config);
        // UI layers may be translucent; xterm's base palette stays opaque.
        const bg = ui.bg.slice(0, 7), text = ui.text.slice(0, 7), accent = ui.accent.slice(0, 7);
        return {...base, background:bg, foreground:text, cursor:accent,
            cursorAccent:bg, selectionBackground: mix(bg,accent,selected === 'light' ? .22 : .28),
            selectionForeground:text, ...config[selected].custom.terminal};
    }
    function exportColors(selected = mode(), base = {}) {
        const config = read();
        return JSON.stringify({ui:palette(selected, config), terminal:terminal(base, selected, config)}, null, 2);
    }
    function example(selected = mode()) {
        if (selected === 'dark') return JSON.stringify({ui:{'agent-user':'#64e6a2','agent-assistant':'#eee5d3','agent-tool':'#b9aa90'},
            terminal:{blue:'#78b8ff',brightBlue:'#9bcaff',magenta:'#cf9aef',brightMagenta:'#e0b4f5'}},null,2);
        return JSON.stringify({ui:{'agent-user':'#167447','agent-assistant':'#29251c','agent-tool':'#61563f'},
            terminal:{blue:'#245ca6',brightBlue:'#326cc0',magenta:'#803e99',brightMagenta:'#9455a6'}},null,2);
    }
    window.__omtTheme = {read, save, mode, palette, terminal, example, exportColors, validate, apply};
    apply();
    window.addEventListener('storage', event => {
        if (event.key === KEY || event.key === 'theme' || event.key === null) {
            apply();
            window.dispatchEvent(new Event('omt-colors-changed'));
        }
    });
    window.matchMedia?.('(prefers-color-scheme: dark)').addEventListener('change', () => {
        apply();
        window.dispatchEvent(new Event('omt-colors-changed'));
    });
})();
