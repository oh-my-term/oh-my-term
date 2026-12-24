const ANSI_COLORS = ['black', 'red', 'green', 'yellow', 'blue', 'magenta', 'cyan', 'white'];

function normalizeHex(value, allowAlpha) {
    const hex = value.trim().toLowerCase().replace(/^#/, '');
    const pattern = allowAlpha ? /^(?:[0-9a-f]{3,4}|[0-9a-f]{6}|[0-9a-f]{8})$/ : /^(?:[0-9a-f]{3}|[0-9a-f]{6})$/;
    if (!pattern.test(hex)) return null;
    const expanded = hex.length <= 4 ? [...hex].map(char => char + char).join('') : hex;
    return '#' + (expanded.length === 8 && expanded.endsWith('ff') ? expanded.slice(0, 6) : expanded);
}

function hexToHsv(hex) {
    const [red, green, blue] = [1, 3, 5].map(offset => parseInt(hex.slice(offset, offset + 2), 16) / 255);
    const brightness = Math.max(red, green, blue);
    const chroma = brightness - Math.min(red, green, blue);
    let hue = 0;
    if (chroma > 0) {
        if (brightness === red) hue = (green - blue) / chroma;
        else if (brightness === green) hue = 2 + (blue - red) / chroma;
        else hue = 4 + (red - green) / chroma;
    }
    return {
        hue: (hue * 60 + 360) % 360,
        saturation: brightness ? chroma / brightness : 0,
        brightness,
        alpha: hex.length === 9 ? parseInt(hex.slice(7, 9), 16) : 255,
    };
}

function hsvToHex({ hue, saturation, brightness, alpha }) {
    const sector = hue / 60;
    const chroma = brightness * saturation;
    const middle = chroma * (1 - Math.abs(sector % 2 - 1));
    const offset = brightness - chroma;
    const channels = [
        [chroma, middle, 0], [middle, chroma, 0], [0, chroma, middle],
        [0, middle, chroma], [middle, 0, chroma], [chroma, 0, middle],
    ][Math.floor(sector)];
    const byte = value => Math.round(value).toString(16).padStart(2, '0');
    return '#' + channels.map(channel => byte((channel + offset) * 255)).join('')
        + (alpha < 255 ? byte(alpha) : '');
}

export function mountTerminalPalette(container, { t, onChange, canEdit, registerEscape }) {
    container.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
        <div class="terminal-color-preview" role="img">
            <div><b data-sample="cursor">❯</b> ls --color</div>
            <div><span data-sample="blue">src/</span> <span data-sample="green">README.md</span> <span data-sample="red">error.log</span></div>
            <div><span data-sample="selection">selected text</span> <span data-sample="block">A</span></div>
        </div>
        <div class="terminal-palette-groups"></div>
    `);
    const preview = container.querySelector('.terminal-color-preview');
    const sample = Object.fromEntries([...preview.querySelectorAll('[data-sample]')]
        .map(node => [node.dataset.sample, node]));
    preview.setAttribute('aria-label', t('terminal_palette_preview'));
    sample.selection.textContent = t('terminal_palette_selection_sample');
    const groups = container.querySelector('.terminal-palette-groups');
    const buttons = new Map();
    const names = new Map();
    let theme;
    let active;

    const close = (restoreFocus = false) => active?.close(restoreFocus);
    const group = (label, entries, ansi = false) => {
        const fieldset = document.createElement('fieldset');
        fieldset.className = 'terminal-palette-group';
        const legend = document.createElement('legend');
        legend.textContent = label;
        const grid = document.createElement('div');
        grid.className = ansi ? 'terminal-palette-grid terminal-palette-grid-ansi' : 'terminal-palette-grid';
        fieldset.append(legend, grid);
        for (const [key, name] of entries) {
            const button = document.createElement('button');
            button.type = 'button';
            button.className = 'terminal-palette-swatch';
            button.dataset.paletteColor = key;
            button.setAttribute('aria-haspopup', 'dialog');
            button.setAttribute('aria-expanded', 'false');
            const chip = document.createElement('span');
            chip.className = 'terminal-palette-chip';
            chip.setAttribute('aria-hidden', 'true');
            const caption = document.createElement('span');
            caption.textContent = name;
            button.append(chip, caption);
            button.addEventListener('click', () => openPicker(key, button));
            grid.appendChild(button);
            buttons.set(key, button);
            names.set(key, key.startsWith('bright') ? t('terminal_palette_bright_color', { color: name }) : name);
        }
        groups.appendChild(fieldset);
    };
    group(t('terminal_palette_basic'), [
        ['background', t('terminal_palette_background')],
        ['foreground', t('terminal_palette_foreground')],
        ['cursor', t('terminal_palette_cursor')],
        ['cursorAccent', t('terminal_palette_cursor_text')],
        ['selectionBackground', t('terminal_palette_selection_background')],
        ['selectionForeground', t('terminal_palette_selection_foreground')],
    ]);
    group(t('terminal_palette_ansi'), ANSI_COLORS.map(key => [key, t('terminal_palette_' + key)]), true);
    group(t('terminal_palette_ansi_bright'), ANSI_COLORS.map(key =>
        ['bright' + key[0].toUpperCase() + key.slice(1), t('terminal_palette_' + key)]), true);

    function update(nextTheme) {
        theme = nextTheme;
        preview.style.backgroundColor = theme.background;
        preview.style.color = theme.foreground;
        for (const key of ['cursor', 'blue', 'green', 'red']) sample[key].style.color = theme[key];
        sample.selection.style.backgroundColor = theme.selectionBackground;
        sample.selection.style.color = theme.selectionForeground;
        sample.block.style.backgroundColor = theme.cursor;
        sample.block.style.color = theme.cursorAccent;
        for (const [key, button] of buttons) {
            const value = theme[key];
            button.style.setProperty('--palette-color', value);
            button.title = names.get(key) + ' · ' + value.toUpperCase();
            button.setAttribute('aria-label', button.title);
        }
    }

    function openPicker(key, anchor) {
        if (active?.anchor === anchor) {
            close(true);
            return;
        }
        close();
        if (!theme || !canEdit()) return;
        const allowAlpha = key === 'selectionBackground';
        let value = normalizeHex(theme[key], allowAlpha);
        if (!value) return;
        let channels = hexToHsv(value);
        const popup = document.createElement('div');
        popup.className = 'omt-dd-menu terminal-palette-picker';
        popup.setAttribute('role', 'dialog');
        popup.setAttribute('aria-label', names.get(key));
        popup.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="terminal-palette-picker-head"><strong></strong><span aria-hidden="true" class="terminal-palette-picker-chip"></span></div>
            <button type="button" class="terminal-palette-plane"><span aria-hidden="true"></span></button>
            <label class="terminal-palette-channel"><span></span><input type="range" min="0" max="359" class="terminal-palette-hue"></label>
            <label class="terminal-palette-channel terminal-palette-opacity"><span></span><input type="range" min="0" max="255"></label>
            <label class="terminal-palette-hex"><span>HEX</span><input type="text" spellcheck="false" autocomplete="off" autocapitalize="off" maxlength="9"></label>
            <div class="terminal-palette-feedback" role="status"></div>
            <button type="button" class="modal-btn primary terminal-palette-done"></button>
        `);
        const plane = popup.querySelector('.terminal-palette-plane');
        const hue = popup.querySelector('.terminal-palette-hue');
        const opacity = popup.querySelector('.terminal-palette-opacity');
        const alpha = opacity.querySelector('input');
        const hex = popup.querySelector('.terminal-palette-hex input');
        const feedback = popup.querySelector('[role="status"]');
        const done = popup.querySelector('.terminal-palette-done');
        const label = names.get(key);
        popup.querySelector('strong').textContent = label;
        plane.setAttribute('aria-label', t('terminal_palette_plane'));
        hue.previousElementSibling.textContent = t('terminal_palette_hue');
        alpha.previousElementSibling.textContent = t('terminal_palette_opacity');
        opacity.hidden = !allowAlpha;
        done.textContent = t('terminal_palette_done');
        hex.maxLength = allowAlpha ? 9 : 7;

        const paint = (syncInput = true) => {
            popup.style.setProperty('--picker-hue', channels.hue);
            popup.style.setProperty('--picker-value', value);
            popup.style.setProperty('--picker-rgb', value.slice(0, 7));
            plane.style.setProperty('--picker-x', channels.saturation * 100 + '%');
            plane.style.setProperty('--picker-y', (1 - channels.brightness) * 100 + '%');
            hue.value = String(Math.min(359, Math.round(channels.hue)));
            alpha.value = String(channels.alpha);
            if (syncInput) hex.value = value.toUpperCase();
            hex.removeAttribute('aria-invalid');
            feedback.textContent = '';
        };
        const setValue = (next, syncInput = true) => {
            if (value !== next) {
                value = next;
                onChange(key, value);
            }
            paint(syncInput);
        };
        const fromInput = (requireValid) => {
            const supplied = hex.value.trim();
            if (!requireValid && !/^#?(?:[0-9a-f]{6}|[0-9a-f]{8})$/i.test(supplied)) return false;
            const normalized = normalizeHex(supplied, allowAlpha);
            if (!normalized) {
                hex.setAttribute('aria-invalid', 'true');
                feedback.textContent = t(allowAlpha ? 'terminal_palette_hex_alpha_error' : 'terminal_palette_hex_error');
                return false;
            }
            channels = hexToHsv(normalized);
            setValue(normalized, requireValid);
            return true;
        };
        const clamp = value => Math.max(0, Math.min(1, value));
        const move = (event) => {
            const rect = plane.getBoundingClientRect();
            channels.saturation = clamp((event.clientX - rect.left) / rect.width);
            channels.brightness = 1 - clamp((event.clientY - rect.top) / rect.height);
            setValue(hsvToHex(channels));
        };
        plane.addEventListener('pointerdown', event => {
            if (event.button !== 0) return;
            event.preventDefault();
            plane.setPointerCapture(event.pointerId);
            move(event);
        });
        plane.addEventListener('pointermove', event => {
            if (plane.hasPointerCapture(event.pointerId)) move(event);
        });
        plane.addEventListener('keydown', event => {
            const step = event.shiftKey ? .1 : .02;
            if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
                channels.saturation = clamp(channels.saturation + (event.key === 'ArrowRight' ? step : -step));
            } else if (event.key === 'ArrowUp' || event.key === 'ArrowDown') {
                channels.brightness = clamp(channels.brightness + (event.key === 'ArrowUp' ? step : -step));
            } else return;
            event.preventDefault();
            setValue(hsvToHex(channels));
        });
        hue.addEventListener('input', () => {
            channels.hue = Number(hue.value);
            setValue(hsvToHex(channels));
        });
        alpha.addEventListener('input', () => {
            channels.alpha = Number(alpha.value);
            setValue(hsvToHex(channels));
        });
        hex.addEventListener('input', () => fromInput(false));
        hex.addEventListener('change', () => fromInput(true));
        const finish = () => {
            if (fromInput(true)) close(true);
            else hex.focus();
        };
        done.addEventListener('click', finish);
        popup.addEventListener('keydown', event => {
            if (event.key === 'Escape') {
                event.preventDefault();
                close(true);
            } else if (event.key === 'Enter' && event.target === hex) {
                event.preventDefault();
                finish();
            } else if (event.key === 'Tab') {
                if (event.shiftKey && document.activeElement === plane) {
                    event.preventDefault();
                    done.focus();
                } else if (!event.shiftKey && document.activeElement === done) {
                    event.preventDefault();
                    plane.focus();
                }
            }
        });
        const listeners = new window.AbortController();
        const position = () => {
            const dropdown = window.__omtDropdowns;
            if (dropdown) dropdown.placeMenu(popup, anchor, { maxHeight: 420 });
        };
        const observer = new window.MutationObserver(() => {
            if (!anchor.isConnected) close();
        });
        const unregister = registerEscape?.(popup, () => close(true));
        active = { anchor, close(restoreFocus) {
            active = null;
            unregister?.();
            observer.disconnect();
            listeners.abort();
            popup.remove();
            anchor.setAttribute('aria-expanded', 'false');
            if (restoreFocus && anchor.isConnected) anchor.focus({ preventScroll: true });
        } };
        anchor.setAttribute('aria-expanded', 'true');
        document.body.appendChild(popup);
        observer.observe(document.body, { childList: true, subtree: true });
        window.addEventListener('pointerdown', event => {
            if (!popup.contains(event.target) && !anchor.contains(event.target)) close();
        }, { capture: true, signal: listeners.signal });
        for (const target of [window, window.visualViewport]) {
            target?.addEventListener('resize', position, { signal: listeners.signal });
            target?.addEventListener('scroll', event => {
                const scroller = event.target;
                if (scroller?.nodeType && popup.contains(scroller)) return;
                if (scroller && scroller !== window && scroller !== document
                    && typeof scroller.contains === 'function' && !scroller.contains(anchor)) {
                    return;
                }
                position();
            }, { capture: true, signal: listeners.signal });
        }
        paint();
        position();
        plane.focus({ preventScroll: true });
    }

    return { update, close, focus: () => buttons.get('background').focus({ preventScroll: true }) };
}
