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
});
