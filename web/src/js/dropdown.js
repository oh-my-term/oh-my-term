// Styled dropdown — progressive enhancement over native <select> elements.
// The OS-native popup cannot match the app's visual language (AGENTS.md
// visual-consistency red line), so mountOmtDropdownsIn(root) replaces the
// closed control with an omta-styled button + menu pair while the real
// <select> stays in the DOM (hidden, still the source of truth): menu
// clicks write select.value and dispatch a genuine 'change' event, and
// external writes to select.value (or option list changes) are reflected
// back onto the button label.
//
// Usage: add the `omt-dd` class to a <select>, then call
//   window.__omtDropdowns.mountOmtDropdownsIn(container)

(function () {
    'use strict';

    const MENU_MAX_HEIGHT = 280;

    // Body-mounted popups use layout-viewport coordinates; account for the
    // visible viewport's origin too (keyboard pan and mobile zoom).
    function placeMenu(menu, anchor, { placement = 'auto', alignEnd = false, maxHeight = Infinity } = {}) {
        const viewport = window.visualViewport;
        const left = viewport?.offsetLeft || 0;
        const top = viewport?.offsetTop || 0;
        const right = left + (viewport?.width || window.innerWidth);
        const root = document.documentElement;
        const ime = root.dataset.omtImeVisible === '1'
            ? parseFloat(getComputedStyle(root).getPropertyValue('--omt-ime-bottom')) || 0 : 0;
        const bottom = Math.min(top + (viewport?.height || window.innerHeight), window.innerHeight - ime);
        const rect = anchor.getBoundingClientRect();
        const margin = 4;
        const gap = 4;
        const above = Math.max(0, rect.top - gap - top - margin);
        const below = Math.max(0, bottom - rect.bottom - gap - margin);
        const height = Math.min(menu.scrollHeight + menu.offsetHeight - menu.clientHeight, maxHeight);
        const openAbove = placement === 'above' ? (above >= height || above >= below)
            : placement !== 'below' && below < height && above > below;
        menu.style.boxSizing = 'border-box';
        menu.style.maxHeight = Math.min(maxHeight, openAbove ? above : below) + 'px';
        const width = menu.offsetWidth;
        const x = alignEnd ? rect.right - width : rect.left;
        const y = openAbove ? rect.top - menu.offsetHeight - gap : rect.bottom + gap;
        menu.style.left = Math.max(left + margin, Math.min(x, right - width - margin)) + 'px';
        menu.style.top = Math.max(top + margin, y) + 'px';
        menu.style.right = 'auto';
        menu.classList.toggle('omt-menu-opens-up', openAbove);
    }

    function closeAll(except) {
        document.querySelectorAll('.omt-dd-menu[data-open="1"]').forEach((menu) => {
            if (menu === except) return;
            if (menu._omtDdEsc) menu._omtDdEsc();
            menu.remove();
            const btn = menu._omtDdBtn;
            if (btn) btn.setAttribute('aria-expanded', 'false');
        });
    }

    function renderOptionLabel(container, opt) {
        const text = (opt && opt.textContent) || '';
        const agentId = opt && opt.dataset ? opt.dataset.agentId : '';
        const logo = agentId ? window.__omtAcpView?.makeAgentLogoSvg?.(document, agentId, 14) : null;
        if (!logo) {
            container.textContent = text;
            return;
        }
        logo.classList.add('omt-dd-agent-icon');
        container.textContent = '';
        container.appendChild(logo);
        const span = document.createElement('span');
        span.className = 'omt-dd-text';
        span.textContent = text;
        container.appendChild(span);
    }

    function refreshButton(select) {
        const btn = select._omtDdBtn;
        if (!btn) return;
        const label = btn.querySelector('.omt-dd-label');
        if (label) {
            const opt = select.options[select.selectedIndex];
            renderOptionLabel(label, opt);
            label.classList.toggle('has-agent-icon', Boolean(label.querySelector('.omt-dd-agent-icon')));
        }
        btn.disabled = select.disabled;
    }

    function buildMenu(select, btn) {
        const menu = document.createElement('div');
        menu.className = 'omt-dd-menu';
        menu.classList.toggle('omt-dd-menu-modal', Boolean(btn.closest('.modal-overlay')));
        menu.classList.toggle('omt-dd-menu-agent-modal', Boolean(btn.closest('.agent-modal-host')));
        menu.setAttribute('role', 'listbox');
        menu.dataset.open = '1';
        menu.tabIndex = -1;
        menu._omtDdBtn = btn;
        // Popup-ESC router (when injected): the open menu registers itself;
        // every removal path below releases the registration.
        const escCloseMenu = () => {
            closeAll();
            if (btn) btn.focus();
        };
        menu._omtDdEsc = popupRegistrar ? popupRegistrar(menu, escCloseMenu) : null;
        const commit = (opt) => {
            if (opt.disabled) return;
            if (select.value !== opt.value) {
                select.value = opt.value;
                select.dispatchEvent(new window.Event('change', { bubbles: true }));
            }
            refreshButton(select);
            if (menu._omtDdEsc) menu._omtDdEsc();
            menu.remove();
            btn.setAttribute('aria-expanded', 'false');
            btn.focus();
        };
        const moveHighlight = (delta) => {
            const items = Array.from(menu.querySelectorAll('.omt-dd-item:not([aria-disabled="true"])'));
            if (!items.length) return;
            const current = items.findIndex((el) => el.classList.contains('omt-dd-item-active'));
            const selected = items.findIndex(el => el.classList.contains('omt-dd-item-selected'));
            const next = Math.max(0, Math.min(items.length - 1, (current === -1 ? selected : current) + delta));
            items.forEach((el, i) => {
                el.classList.toggle('omt-dd-item-active', i === next);
                el.setAttribute('aria-selected', String(i === next));
            });
            items[next].scrollIntoView({ block: 'nearest' });
        };
        Array.from(select.options).forEach((opt, index) => {
            const item = document.createElement('div');
            item.className = 'omt-dd-item' + (index === select.selectedIndex ? ' omt-dd-item-selected' : '');
            item.setAttribute('role', 'option');
            item.setAttribute('aria-selected', String(index === select.selectedIndex));
            if (opt.disabled) item.setAttribute('aria-disabled', 'true');
            if (opt.dataset?.available === '0') item.classList.add('is-unavailable');
            item.dataset.value = opt.value;
            renderOptionLabel(item, opt);
            if (item.querySelector('.omt-dd-agent-icon')) item.classList.add('has-agent-icon');
            item.addEventListener('click', () => commit(opt));
            menu.appendChild(item);
        });
        // Keyboard path: the native select it replaces supports arrow
        // navigation, so the styled control must too.
        menu.addEventListener('keydown', (event) => {
            if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
                event.preventDefault();
                event.stopPropagation();
                moveHighlight(event.key === 'ArrowDown' ? 1 : -1);
            } else if (event.key === 'Enter' || event.key === ' ') {
                event.preventDefault();
                event.stopPropagation();
                const active = menu.querySelector('.omt-dd-item-active') || menu.querySelector('.omt-dd-item-selected');
                const value = active && active.dataset.value;
                const opt = Array.from(select.options).find((o) => o.value === value);
                if (opt) commit(opt);
            }
        });
        // Position under the button, clamped into the viewport; flip above
        // when the menu would overflow the bottom edge. Measured SYNCHRONOUSLY
        // (offsetWidth forces layout) — the caller focuses the menu right
        // after build, and a hidden-then-revealed rAF round-trip would make
        // that focus() a silent no-op.
        const placement = select.dataset.omtDdPlacement || 'auto';
        menu.classList.toggle('omt-dd-menu-below', placement === 'below');
        if (btn.closest('.omt-debug-console, .omt-debug-panel')) {
            menu.style.zIndex = '2147483647';
        }
        document.body.appendChild(menu);
        placeMenu(menu, btn, { placement, maxHeight: MENU_MAX_HEIGHT });
        return menu;
    }

    function syncDropdown(select) {
        if (!select || !select._omtDdBtn) return;
        refreshButton(select);
        const open = document.querySelector('.omt-dd-menu[data-open="1"]');
        if (open && open._omtDdBtn === select._omtDdBtn) {
            closeAll();
            if (!select.disabled) {
                select._omtDdBtn.setAttribute('aria-expanded', 'true');
                buildMenu(select, select._omtDdBtn).focus();
            }
        }
    }

    function enhance(select) {
        if (select._omtDdBtn) {
            syncDropdown(select);
            return;
        }
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'omt-dd-btn';
        btn.setAttribute('aria-haspopup', 'listbox');
        btn.setAttribute('aria-expanded', 'false');
        if (select.hasAttribute('aria-label')) btn.setAttribute('aria-label', select.getAttribute('aria-label'));
        else if (select.id) btn.setAttribute('aria-labelledby', select.id);
        const label = document.createElement('span');
        label.className = 'omt-dd-label';
        btn.appendChild(label);
        const caret = document.createElement('span');
        caret.className = 'omt-dd-caret';
        caret.setAttribute('aria-hidden', 'true');
        caret.textContent = '▾';
        btn.appendChild(caret);
        select._omtDdBtn = btn;
        btn.addEventListener('click', () => {
            if (select.disabled) return;
            const open = document.querySelector('.omt-dd-menu[data-open="1"]');
            closeAll();
            if (open && open._omtDdBtn === btn) return;
            btn.setAttribute('aria-expanded', 'true');
            buildMenu(select, btn).focus();
        });
        // Keyboard-only users reach the styled control instead of the hidden
        // native select: Enter/Space/ArrowDown all open the menu.
        btn.addEventListener('keydown', (event) => {
            if (select.disabled) return;
            if (event.key !== 'Enter' && event.key !== ' ' && event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
            event.preventDefault();
            const open = document.querySelector('.omt-dd-menu[data-open="1"]');
            closeAll();
            if (open && open._omtDdBtn === btn) return;
            btn.setAttribute('aria-expanded', 'true');
            buildMenu(select, btn).focus();
        });
        select.classList.add('omt-dd-native');
        // The styled button is the control now; keep the hidden native
        // select out of the tab order (its value side remains the source of
        // truth for form reads and programmatic writes).
        select.tabIndex = -1;
        select.insertAdjacentElement('afterend', btn);
        refreshButton(select);

        // Reflect external updates back onto the button: programmatic
        // select.value = x writes bypass the change event, so patch the
        // instance property; option list edits go through the observer.
        // (Prototype taken from the element itself — keeps eval-style
        // harnesses without a global HTMLSelectElement working.)
        const descriptor = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(select), 'value');
        if (descriptor && descriptor.set) {
            Object.defineProperty(select, 'value', {
                get: descriptor.get,
                set(value) {
                    descriptor.set.call(this, value);
                    refreshButton(this);
                },
                configurable: true,
            });
        }
        select.addEventListener('change', () => refreshButton(select));
        const observer = new window.MutationObserver(() => {
            // Re-renders replace the whole settings/agent DOM: once the
            // select is detached the observer only pins garbage — its button
            // went away with it, and any open menu closes on the next
            // outside click. Self-disconnect.
            if (!select.isConnected) {
                observer.disconnect();
                return;
            }
            syncDropdown(select);
        });
        observer.observe(select, { childList: true, subtree: true, attributes: true, attributeFilter: ['selected', 'disabled'] });
    }

    function createCombobox(options = {}) {
        const mode = options.mode === 'freestyle' ? 'freestyle' : 'exact';
        const allowClear = options.allowClear !== false;
        const autoMatchOnBlur = options.autoMatchOnBlur !== false;
        const fillLabel = options.fillLabel !== undefined ? Boolean(options.fillLabel) : (mode === 'exact');
        const portal = Boolean(options.portal);
        const placement = options.placement || 'auto';
        const emptyText = options.emptyText || 'No matching options';
        const customFilter = typeof options.filter === 'function' ? options.filter : null;

        let candidates = [];
        const normalizeCandidate = (raw) => {
            if (raw && typeof raw === 'object') {
                const value = String(raw.value ?? '');
                const label = raw.label !== undefined && raw.label !== null ? String(raw.label) : value;
                return {
                    ...raw,
                    value,
                    label,
                    meta: raw.meta !== undefined && raw.meta !== null ? String(raw.meta) : '',
                    keywords: raw.keywords !== undefined && raw.keywords !== null ? String(raw.keywords) : '',
                    disabled: Boolean(raw.disabled),
                };
            }
            const s = String(raw ?? '');
            return { value: s, label: s, meta: '', keywords: '', disabled: false };
        };
        const loadCandidates = (list) => {
            candidates = Array.isArray(list) ? list.map(normalizeCandidate) : [];
        };
        loadCandidates(options.candidates);

        const el = document.createElement('div');
        el.className = 'omt-cb' + (options.className ? ` ${options.className}` : '');

        const input = document.createElement('input');
        input.type = 'text';
        input.autocomplete = 'off';
        input.className = 'omt-cb-input' + (options.inputClassName ? ` ${options.inputClassName}` : '');
        input.setAttribute('role', 'combobox');
        input.setAttribute('aria-autocomplete', 'list');
        input.setAttribute('aria-expanded', 'false');
        if (options.placeholder) input.placeholder = String(options.placeholder);
        if (options.ariaLabel) input.setAttribute('aria-label', String(options.ariaLabel));
        if (options.disabled) input.disabled = true;
        if (options.inputDataset && typeof options.inputDataset === 'object') {
            for (const [k, v] of Object.entries(options.inputDataset)) {
                input.dataset[k] = String(v);
            }
        }

        const toggleBtn = document.createElement('button');
        toggleBtn.type = 'button';
        toggleBtn.className = 'omt-cb-toggle' + (options.toggleClassName ? ` ${options.toggleClassName}` : '');
        toggleBtn.tabIndex = -1;
        toggleBtn.setAttribute('aria-haspopup', 'listbox');
        toggleBtn.setAttribute('aria-expanded', 'false');
        toggleBtn.setAttribute('aria-label', options.ariaLabel || 'Toggle options');
        toggleBtn.textContent = '▾';
        if (options.disabled) toggleBtn.disabled = true;
        if (options.toggleDataset && typeof options.toggleDataset === 'object') {
            for (const [k, v] of Object.entries(options.toggleDataset)) {
                toggleBtn.dataset[k] = String(v);
            }
        }

        const menu = document.createElement('div');
        menu.className = 'omt-dd-menu omt-cb-menu' + (portal ? ' omt-cb-portal' : '');
        menu.setAttribute('role', 'listbox');
        menu.hidden = true;
        if (options.menuDataset && typeof options.menuDataset === 'object') {
            for (const [k, v] of Object.entries(options.menuDataset)) {
                menu.dataset[k] = String(v);
            }
        }

        el.append(input, toggleBtn);
        if (!portal) el.appendChild(menu);

        let committedValue = '';
        let committedLabel = '';
        let isOpen = false;
        let escRelease = null;
        let activeIdx = -1;
        let visibleMatches = [];

        const findExactMatch = (rawText) => {
            const q = String(rawText ?? '').trim().toLowerCase();
            if (!q) return null;
            return candidates.find((c) => !c.disabled && (
                c.value.toLowerCase() === q || c.label.toLowerCase() === q
            )) || null;
        };

        const matchesCandidate = (c, query) => {
            if (customFilter) return Boolean(customFilter(c, query));
            const needle = String(query ?? '').trim().toLowerCase();
            if (!needle) return true;
            const hay = `${c.label} ${c.value} ${c.meta} ${c.keywords}`.toLowerCase();
            return hay.includes(needle);
        };

        const syncHighlight = () => {
            const items = menu.querySelectorAll('.omt-cb-item');
            items.forEach((node, idx) => {
                const active = idx === activeIdx;
                node.classList.toggle('omt-dd-item-active', active);
                node.setAttribute('aria-selected', String(active || node.classList.contains('omt-dd-item-selected')));
                if (active && typeof node.scrollIntoView === 'function') {
                    node.scrollIntoView({ block: 'nearest' });
                }
            });
        };

        const positionComboboxMenu = () => {
            if (portal) {
                if (!menu.isConnected) document.body.appendChild(menu);
                const rect = el.getBoundingClientRect();
                if (rect && rect.width > 0) {
                    menu.style.width = Math.round(rect.width) + 'px';
                    menu.style.minWidth = Math.round(rect.width) + 'px';
                }
                menu.classList.toggle('omt-dd-menu-modal', Boolean(el.closest('.modal-overlay')));
                menu.classList.toggle('omt-dd-menu-agent-modal', Boolean(el.closest('.agent-modal-host')));
                if (el.closest('.omt-debug-console, .omt-debug-panel')) {
                    menu.style.zIndex = '2147483647';
                }
                placeMenu(menu, el, { placement, maxHeight: MENU_MAX_HEIGHT });
                return;
            }
            const rect = el.getBoundingClientRect();
            const vh = window.visualViewport?.height || window.innerHeight || 800;
            const below = Math.max(0, vh - rect.bottom - 8);
            const above = Math.max(0, rect.top - 8);
            const need = Math.min(menu.scrollHeight || 220, MENU_MAX_HEIGHT);
            const openUp = placement === 'above'
                ? (above >= need || above >= below)
                : (placement !== 'below' && below < need && above > below);
            menu.classList.toggle('omt-cb-opens-up', openUp);
            menu.style.maxHeight = Math.min(MENU_MAX_HEIGHT, Math.max(100, openUp ? above : below)) + 'px';
        };

        const close = ({ restoreExact = false } = {}) => {
            if (!isOpen) return;
            isOpen = false;
            menu.hidden = true;
            delete menu.dataset.open;
            if (portal && menu.isConnected) menu.remove();
            input.setAttribute('aria-expanded', 'false');
            toggleBtn.setAttribute('aria-expanded', 'false');
            if (escRelease) {
                const fn = escRelease;
                escRelease = null;
                fn();
            }
            if (restoreExact && mode === 'exact') {
                const raw = input.value;
                if (!raw.trim() && allowClear) {
                    const changed = committedValue !== '';
                    committedValue = '';
                    committedLabel = '';
                    input.value = '';
                    if (changed) options.onChange?.('', null);
                } else {
                    const exact = autoMatchOnBlur ? findExactMatch(raw) : null;
                    if (exact) {
                        commitCandidate(exact, { fireSelect: true, closeMenu: false });
                    } else {
                        input.value = committedLabel;
                    }
                }
            }
        };

        const commitCandidate = (cand, { fireSelect = true, closeMenu = true } = {}) => {
            if (!cand || cand.disabled) return;
            committedValue = cand.value;
            committedLabel = fillLabel ? cand.label : cand.value;
            input.value = committedLabel;
            if (closeMenu) close({ restoreExact: false });
            if (fireSelect) options.onSelect?.(cand);
            options.onChange?.(committedValue, cand);
        };

        const renderMenu = (query) => {
            menu.textContent = '';
            visibleMatches = candidates.filter((c) => matchesCandidate(c, query));
            activeIdx = -1;
            if (!visibleMatches.length) {
                const empty = document.createElement('div');
                empty.className = 'omt-cb-empty';
                empty.textContent = emptyText;
                menu.appendChild(empty);
                return;
            }
            visibleMatches.forEach((cand, idx) => {
                const item = document.createElement('button');
                item.type = 'button';
                const isSelected = committedValue !== '' && cand.value === committedValue;
                item.className = 'omt-dd-item omt-cb-item' + (isSelected ? ' omt-dd-item-selected' : '');
                item.setAttribute('role', 'option');
                item.setAttribute('aria-selected', String(isSelected));
                if (cand.disabled) {
                    item.disabled = true;
                    item.setAttribute('aria-disabled', 'true');
                }
                item.dataset.value = cand.value;
                if (options.optionDatasetKey) {
                    item.dataset[options.optionDatasetKey] = cand.value;
                }
                const lbl = document.createElement('span');
                lbl.className = 'omt-cb-item-label';
                lbl.textContent = cand.label;
                item.appendChild(lbl);
                if (cand.meta) {
                    const meta = document.createElement('span');
                    meta.className = 'omt-cb-item-meta';
                    meta.textContent = cand.meta;
                    item.appendChild(meta);
                }
                item.addEventListener('mousedown', (ev) => {
                    ev.preventDefault();
                });
                item.addEventListener('mouseenter', () => {
                    if (cand.disabled) return;
                    activeIdx = idx;
                    syncHighlight();
                });
                item.addEventListener('click', (ev) => {
                    ev.preventDefault();
                    ev.stopPropagation();
                    commitCandidate(cand, { fireSelect: true, closeMenu: true });
                });
                menu.appendChild(item);
            });
        };

        const open = (filterQuery) => {
            if (input.disabled) return;
            closeAll(menu);
            const q = filterQuery !== undefined ? filterQuery : '';
            renderMenu(q);
            isOpen = true;
            menu.hidden = false;
            menu.dataset.open = '1';
            menu._omtDdBtn = el;
            input.setAttribute('aria-expanded', 'true');
            toggleBtn.setAttribute('aria-expanded', 'true');
            positionComboboxMenu();
            if (!escRelease && popupRegistrar) {
                escRelease = popupRegistrar(menu, () => {
                    close({ restoreExact: true });
                    input.focus();
                });
            }
        };

        const setValue = (val, { silent = true } = {}) => {
            const str = String(val ?? '');
            const match = candidates.find((c) => c.value === str) || null;
            if (mode === 'exact') {
                committedValue = match ? match.value : '';
                committedLabel = match ? (fillLabel ? match.label : match.value) : '';
                input.value = committedLabel;
            } else {
                committedValue = str;
                committedLabel = match && fillLabel ? match.label : str;
                input.value = committedLabel;
            }
            if (!silent) options.onChange?.(committedValue, match);
        };

        if (options.value !== undefined && options.value !== null && options.value !== '') {
            setValue(options.value, { silent: true });
        }

        const moveActive = (delta) => {
            if (!visibleMatches.length) return;
            let next = activeIdx;
            for (let step = 0; step < visibleMatches.length; step += 1) {
                next = next === -1
                    ? (delta > 0 ? 0 : visibleMatches.length - 1)
                    : (next + delta + visibleMatches.length) % visibleMatches.length;
                if (!visibleMatches[next].disabled) {
                    activeIdx = next;
                    syncHighlight();
                    return;
                }
            }
        };

        input.addEventListener('focus', () => {
            // When focusing with the already-committed exact label, show all
            // candidates so the user can browse without clearing first.
            const showAll = mode === 'exact' && input.value === committedLabel;
            open(showAll ? '' : input.value);
        });
        input.addEventListener('input', () => {
            const val = input.value;
            if (mode === 'freestyle') {
                committedValue = val;
                committedLabel = val;
                options.onChange?.(val, findExactMatch(val));
            }
            open(val);
        });
        input.addEventListener('keydown', (ev) => {
            if (ev.key === 'ArrowDown') {
                ev.preventDefault();
                if (!isOpen) open(mode === 'exact' && input.value === committedLabel ? '' : input.value);
                moveActive(1);
            } else if (ev.key === 'ArrowUp') {
                ev.preventDefault();
                if (!isOpen) open(mode === 'exact' && input.value === committedLabel ? '' : input.value);
                moveActive(-1);
            } else if (ev.key === 'Enter') {
                if (!isOpen) return;
                ev.preventDefault();
                ev.stopPropagation();
                if (activeIdx >= 0 && visibleMatches[activeIdx] && !visibleMatches[activeIdx].disabled) {
                    commitCandidate(visibleMatches[activeIdx], { fireSelect: true, closeMenu: true });
                } else if (mode === 'exact') {
                    const firstEnabled = visibleMatches.find((c) => !c.disabled);
                    if (firstEnabled) commitCandidate(firstEnabled, { fireSelect: true, closeMenu: true });
                    else close({ restoreExact: true });
                } else {
                    close({ restoreExact: false });
                }
            } else if (ev.key === 'Escape') {
                if (!isOpen) return;
                ev.preventDefault();
                ev.stopPropagation();
                close({ restoreExact: true });
            } else if (ev.key === 'Tab') {
                close({ restoreExact: true });
            }
        });
        input.addEventListener('blur', () => {
            if (!isOpen) {
                if (mode === 'exact' && input.value !== committedLabel) {
                    const exact = autoMatchOnBlur ? findExactMatch(input.value) : null;
                    if (exact) commitCandidate(exact, { fireSelect: true, closeMenu: false });
                    else input.value = committedLabel;
                }
                return;
            }
            setTimeout(() => {
                if (!el.contains(document.activeElement) && !menu.contains(document.activeElement)) {
                    close({ restoreExact: true });
                }
            }, 0);
        });

        toggleBtn.addEventListener('mousedown', (ev) => {
            ev.preventDefault();
        });
        toggleBtn.addEventListener('click', (ev) => {
            ev.preventDefault();
            ev.stopPropagation();
            if (isOpen) {
                close({ restoreExact: true });
            } else {
                input.focus();
                open('');
            }
        });

        const onOutsideClick = (ev) => {
            if (!isOpen) return;
            if (!el.isConnected) {
                destroy();
                return;
            }
            if (el.contains(ev.target) || menu.contains(ev.target)) return;
            close({ restoreExact: true });
        };
        document.addEventListener('click', onOutsideClick, true);

        const destroy = () => {
            close({ restoreExact: false });
            document.removeEventListener('click', onOutsideClick, true);
        };

        return {
            el,
            input,
            toggleBtn,
            menu,
            mode,
            getValue: () => (mode === 'freestyle' ? input.value : committedValue),
            setValue,
            setCandidates(nextList) {
                loadCandidates(nextList);
                if (isOpen) renderMenu(mode === 'exact' && input.value === committedLabel ? '' : input.value);
            },
            open,
            close: () => close({ restoreExact: true }),
            destroy,
        };
    }

    function mountOmtDropdownsIn(root) {
        const scope = root || document;
        scope.querySelectorAll('select.omt-dd:not(.omt-dd-native)').forEach(enhance);
        // Already-enhanced selects re-rendered under the same root need both
        // their trigger label AND any currently open floating menu refreshed.
        scope.querySelectorAll('select.omt-dd.omt-dd-native').forEach(syncDropdown);
    }

    document.addEventListener('click', (event) => {
        if (event.target.closest && event.target.closest('.omt-dd-btn, .omt-dd-menu, .omt-cb')) return;
        closeAll();
    }, true);
    // Popup-ESC router integration: when omta injects a registrar
    // (setPopupRegistrar), ESC routing belongs to the shared registry —
    // this standalone capture listener steps aside so ESC cannot close the
    // menu AND the popup underneath in one press. Admin pages (no
    // registrar) keep the original behavior.
    let popupRegistrar = null;
    document.addEventListener('keydown', (event) => {
        if (event.key !== 'Escape') return;
        if (popupRegistrar) return;
        // An open menu owns this Escape: close it and consume the event so a
        // host dialog (provider modal et al) underneath does not also close.
        const open = document.querySelector('.omt-dd-menu[data-open="1"]');
        if (!open) return;
        event.stopPropagation();
        closeAll();
        if (open._omtDdBtn) open._omtDdBtn.focus();
    }, true);
    // A fixed menu must not float away from its button: close it ONLY when
    // an ancestor scroll container of its trigger button (or the document
    // itself) scrolls. Unrelated scrollables — e.g. a sibling split-view
    // terminal/ACP pane auto-scrolling on new output — cannot move the trigger
    // button and must never collapse the open menu.
    document.addEventListener('scroll', (event) => {
        const open = document.querySelector('.omt-dd-menu[data-open="1"]');
        if (!open) return;
        const target = event.target;
        if (open.contains(target)) return;
        const anchor = open._omtDdBtn;
        if (anchor && target && target !== document && target !== window
            && typeof target.contains === 'function' && !target.contains(anchor)) {
            return;
        }
        closeAll();
    }, true);
    window.addEventListener('resize', () => closeAll());
    window.visualViewport?.addEventListener('resize', () => closeAll());
    window.visualViewport?.addEventListener('scroll', () => closeAll());

    window.__omtDropdowns = {
        mountOmtDropdownsIn,
        createCombobox,
        placeMenu,
        closeAll,
        // omta injects the app's popup-ESC registration here; the menu then
        // rides the shared ESC router (one press closes exactly one popup).
        setPopupRegistrar(fn) { popupRegistrar = typeof fn === 'function' ? fn : null; },
    };
})();
