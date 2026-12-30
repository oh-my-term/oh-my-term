import { describe, it, expect, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const dropdownSource = readSource('js/dropdown.js');

function makeDom() {
    const dom = new JSDOM('<!doctype html><div id="host"></div>', { url: 'https://omt.test/' });
    const { window } = dom;
    window.matchMedia ||= () => ({ matches: false, addEventListener() {} });
    // jsdom has no layout engine: highlight scrolling is a no-op here.
    window.Element.prototype.scrollIntoView ||= () => {};
    new Function('window', 'document', dropdownSource)(window, window.document);
    return window;
}

describe('omt styled dropdown', () => {
    it('replaces the closed control with a styled button that mirrors the selection', () => {
        const window = makeDom();
        const doc = window.document;
        doc.getElementById('host').innerHTML = `
            <select id="pick" class="omt-dd">
                <option value="a">Alpha</option>
                <option value="b" selected>Beta</option>
            </select>`;
        window.__omtDropdowns.mountOmtDropdownsIn(doc.getElementById('host'));
        const select = doc.getElementById('pick');
        expect(select.classList.contains('omt-dd-native')).toBe(true);
        const btn = select.nextElementSibling;
        expect(btn.classList.contains('omt-dd-btn')).toBe(true);
        expect(btn.querySelector('.omt-dd-label').textContent).toBe('Beta');
    });

    it('menu selection writes the select value and dispatches change', () => {
        const window = makeDom();
        const doc = window.document;
        doc.getElementById('host').innerHTML = `
            <select id="pick" class="omt-dd">
                <option value="a">Alpha</option>
                <option value="b" selected>Beta</option>
            </select>`;
        window.__omtDropdowns.mountOmtDropdownsIn(doc.getElementById('host'));
        const select = doc.getElementById('pick');
        const btn = select.nextElementSibling;
        let changed = null;
        select.addEventListener('change', () => { changed = select.value; });
        btn.click();
        const menu = doc.querySelector('.omt-dd-menu');
        expect(menu).toBeTruthy();
        menu.querySelectorAll('.omt-dd-item')[0].click();
        expect(changed).toBe('a');
        expect(select.value).toBe('a');
        expect(btn.querySelector('.omt-dd-label').textContent).toBe('Alpha');
    });

    it('reflects programmatic select.value writes onto the button label', () => {
        const window = makeDom();
        const doc = window.document;
        doc.getElementById('host').innerHTML = `
            <select id="pick" class="omt-dd">
                <option value="a">Alpha</option>
                <option value="b" selected>Beta</option>
            </select>`;
        window.__omtDropdowns.mountOmtDropdownsIn(doc.getElementById('host'));
        const select = doc.getElementById('pick');
        const btn = select.nextElementSibling;
        select.value = 'a'; // external write, no change event
        expect(btn.querySelector('.omt-dd-label').textContent).toBe('Alpha');
    });

    it('outside click closes the open menu', () => {
        const window = makeDom();
        const doc = window.document;
        doc.getElementById('host').innerHTML = `
            <select id="pick" class="omt-dd">
                <option value="a">Alpha</option>
            </select>`;
        window.__omtDropdowns.mountOmtDropdownsIn(doc.getElementById('host'));
        const btn = doc.getElementById('pick').nextElementSibling;
        btn.click();
        expect(doc.querySelector('.omt-dd-menu')).toBeTruthy();
        doc.body.click();
        expect(doc.querySelector('.omt-dd-menu')).toBeFalsy();
    });

    it('keyboard: Enter opens the menu with focus inside, arrows move, Enter commits', () => {
        const window = makeDom();
        const doc = window.document;
        doc.getElementById('host').innerHTML = `
            <select id="pick" class="omt-dd">
                <option value="a">Alpha</option>
                <option value="b" selected>Beta</option>
            </select>`;
        window.__omtDropdowns.mountOmtDropdownsIn(doc.getElementById('host'));
        const select = doc.getElementById('pick');
        const btn = select.nextElementSibling;
        btn.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        const menu = doc.querySelector('.omt-dd-menu');
        expect(menu).toBeTruthy();
        // The menu is focused synchronously while visible — a hidden-then-
        // revealed rAF round-trip would silently drop this focus (P1).
        expect(doc.activeElement).toBe(menu);
        // The hidden native select must not stay in the tab order (P1).
        expect(select.tabIndex).toBe(-1);
        const items = [...menu.querySelectorAll('.omt-dd-item')];
        expect(items[0].classList.contains('omt-dd-item-active')).toBe(false);
        // Highlight starts from the select's current index (1 = Beta);
        // ArrowUp walks it back to Alpha.
        menu.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true, cancelable: true }));
        expect(items[0].classList.contains('omt-dd-item-active')).toBe(true);
        expect(items[1].classList.contains('omt-dd-item-active')).toBe(false);
        let changed = null;
        select.addEventListener('change', () => { changed = select.value; });
        menu.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        expect(changed).toBe('a');
        expect(select.value).toBe('a');
        expect(doc.querySelector('.omt-dd-menu')).toBeFalsy();
        expect(doc.activeElement).toBe(btn);
    });

    it('Escape closes the menu and returns focus to the button', () => {
        const window = makeDom();
        const doc = window.document;
        doc.getElementById('host').innerHTML = `
            <select id="pick" class="omt-dd">
                <option value="a">Alpha</option>
            </select>`;
        window.__omtDropdowns.mountOmtDropdownsIn(doc.getElementById('host'));
        const btn = doc.getElementById('pick').nextElementSibling;
        btn.click();
        expect(doc.querySelector('.omt-dd-menu')).toBeTruthy();
        doc.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        expect(doc.querySelector('.omt-dd-menu')).toBeFalsy();
        expect(doc.activeElement).toBe(btn);
    });

    it('closes when an ancestor container scrolls, but ignores unrelated sibling panes and inner menu scrolls', () => {
        const window = makeDom();
        const doc = window.document;
        const host = doc.getElementById('host');
        host.innerHTML = `
            <select id="pick" class="omt-dd">
                <option value="a">Alpha</option>
                <option value="b">Beta</option>
            </select>`;
        window.__omtDropdowns.mountOmtDropdownsIn(host);
        const btn = doc.getElementById('pick').nextElementSibling;
        btn.click();
        const menu = doc.querySelector('.omt-dd-menu');
        expect(menu).toBeTruthy();

        // Sibling pane (e.g. split-view session output) scrolling must NOT close the menu.
        const siblingPane = doc.createElement('div');
        doc.body.appendChild(siblingPane);
        siblingPane.dispatchEvent(new window.Event('scroll', { bubbles: false }));
        expect(doc.querySelector('.omt-dd-menu')).toBe(menu);

        // Arrow-key navigation scrolls the menu's own overflow box — must stay open.
        menu.dispatchEvent(new window.Event('scroll', { bubbles: false }));
        expect(doc.querySelector('.omt-dd-menu')).toBe(menu);

        // Scrolling the ancestor containing the trigger button MUST close the menu.
        host.dispatchEvent(new window.Event('scroll', { bubbles: false }));
        expect(doc.querySelector('.omt-dd-menu')).toBeFalsy();
    });

    it('createCombobox(exact) filters candidates live, aligns menu inside .omt-cb, and reverts unmatched input on close', () => {
        const window = makeDom();
        const doc = window.document;
        const host = doc.getElementById('host');
        const selected = [];
        const changed = [];
        const cb = window.__omtDropdowns.createCombobox({
            mode: 'exact',
            placeholder: 'Pick template',
            emptyText: 'No match',
            candidates: [
                { value: 'deepseek', label: 'DeepSeek', meta: 'OpenAI · deepseek-v4.1-flash', keywords: 'ds' },
                { value: 'zhipu', label: '智谱 (bigmodel.cn)', meta: 'Anthropic · glm-5.3', keywords: 'glm' },
                { value: 'kimi', label: 'Kimi', meta: 'OpenAI · kimi-k2' },
            ],
            onSelect: (c) => selected.push(c.value),
            onChange: (val) => changed.push(val),
        });
        host.appendChild(cb.el);

        // Menu is anchored directly inside .omt-cb (aligned with input box, not outer label row).
        expect(cb.el.contains(cb.menu)).toBe(true);
        expect(cb.menu.hidden).toBe(true);

        // Typing filters candidates across label/meta/keywords.
        cb.input.value = 'glm';
        cb.input.dispatchEvent(new window.Event('input', { bubbles: true }));
        expect(cb.menu.hidden).toBe(false);
        const items = [...cb.menu.querySelectorAll('.omt-cb-item')];
        expect(items.map((el) => el.dataset.value)).toEqual(['zhipu']);

        // Clicking commits exact candidate.
        items[0].click();
        expect(cb.getValue()).toBe('zhipu');
        expect(cb.input.value).toBe('智谱 (bigmodel.cn)');
        expect(selected).toEqual(['zhipu']);
        expect(cb.menu.hidden).toBe(true);

        // Typing garbage and closing restores the last committed exact label.
        cb.input.value = 'non-existent-provider';
        cb.input.dispatchEvent(new window.Event('input', { bubbles: true }));
        expect(cb.menu.querySelector('.omt-cb-empty')?.textContent).toBe('No match');
        cb.close();
        expect(cb.getValue()).toBe('zhipu');
        expect(cb.input.value).toBe('智谱 (bigmodel.cn)');
        expect(changed[changed.length - 1]).toBe('zhipu');
        cb.destroy();
    });

    it('createCombobox(freestyle) treats candidates as filterable hints while preserving arbitrary user input', () => {
        const window = makeDom();
        const doc = window.document;
        const host = doc.getElementById('host');
        const changes = [];
        const cb = window.__omtDropdowns.createCombobox({
            mode: 'freestyle',
            candidates: [
                { value: 'gpt-6.1-sol', label: 'gpt-6.1-sol', meta: 'OpenAI' },
                { value: 'claude-opus-4-6', label: 'claude-opus-4-6', meta: 'Anthropic' },
            ],
            onChange: (val, match) => changes.push({ val, matched: Boolean(match) }),
        });
        host.appendChild(cb.el);

        // Freestyle typing updates value immediately and filters hints.
        cb.input.value = 'my-custom-model-v9';
        cb.input.dispatchEvent(new window.Event('input', { bubbles: true }));
        expect(cb.getValue()).toBe('my-custom-model-v9');
        expect(changes[changes.length - 1]).toEqual({ val: 'my-custom-model-v9', matched: false });

        // Pressing Enter with no highlighted candidate keeps user's custom text and closes menu.
        cb.input.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        expect(cb.menu.hidden).toBe(true);
        expect(cb.getValue()).toBe('my-custom-model-v9');
        expect(cb.input.value).toBe('my-custom-model-v9');

        // Filtering and picking a hint fills it cleanly.
        cb.input.value = 'opus';
        cb.input.dispatchEvent(new window.Event('input', { bubbles: true }));
        const items = [...cb.menu.querySelectorAll('.omt-cb-item')];
        expect(items.map((el) => el.dataset.value)).toEqual(['claude-opus-4-6']);
        items[0].click();
        expect(cb.getValue()).toBe('claude-opus-4-6');
        expect(changes[changes.length - 1]).toEqual({ val: 'claude-opus-4-6', matched: true });
        cb.destroy();
    });
});
