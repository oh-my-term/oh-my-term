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

    function mountOmtDropdownsIn(root) {
        const scope = root || document;
        scope.querySelectorAll('select.omt-dd:not(.omt-dd-native)').forEach(enhance);
        // Already-enhanced selects re-rendered under the same root need both
        // their trigger label AND any currently open floating menu refreshed.
        scope.querySelectorAll('select.omt-dd.omt-dd-native').forEach(syncDropdown);
    }

    document.addEventListener('click', (event) => {
        if (event.target.closest && event.target.closest('.omt-dd-btn, .omt-dd-menu')) return;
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
        placeMenu,
        closeAll,
        // omta injects the app's popup-ESC registration here; the menu then
        // rides the shared ESC router (one press closes exactly one popup).
        setPopupRegistrar(fn) { popupRegistrar = typeof fn === 'function' ? fn : null; },
    };
})();
