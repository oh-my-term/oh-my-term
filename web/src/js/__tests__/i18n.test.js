import { describe, it, expect, beforeEach } from 'vitest';
import { JSDOM } from 'jsdom';
import { createOmtI18n, escapeHtml } from '../i18n.js';

function storage(initial = {}) {
    return {
        _store: { ...initial },
        getItem(k) { return this._store[k] ?? null; },
        setItem(k, v) { this._store[k] = String(v); },
        removeItem(k) { delete this._store[k]; },
    };
}

describe('createOmtI18n', () => {
    beforeEach(() => {
        globalThis.localStorage = storage();
        Object.defineProperty(globalThis, 'navigator', {
            configurable: true,
            value: { languages: ['en-US'], language: 'en-US' },
        });
    });

    it('uses browser Chinese when no manual language is stored', () => {
        Object.defineProperty(globalThis, 'navigator', {
            configurable: true,
            value: { languages: ['zh-CN', 'en-US'], language: 'zh-CN' },
        });
        const i18n = createOmtI18n({ common: { hello: { en: 'Hello', zh: '你好' } } });
        expect(i18n.getLanguage()).toBe('zh');
        expect(i18n.t('hello')).toBe('你好');
    });

    it('falls back to English for unsupported browser language', () => {
        Object.defineProperty(globalThis, 'navigator', {
            configurable: true,
            value: { languages: ['fr-FR'], language: 'fr-FR' },
        });
        const i18n = createOmtI18n({ common: { hello: { en: 'Hello', zh: '你好' } } });
        expect(i18n.getLanguage()).toBe('en');
        expect(i18n.t('hello')).toBe('Hello');
    });

    it('reads and persists Chinese language selection', () => {
        const i18n = createOmtI18n({ common: { hello: { en: 'Hello', zh: '你好' } } });
        i18n.setLanguage('zh');
        expect(localStorage.getItem('omt_lang')).toBe('zh');
        expect(i18n.t('hello')).toBe('你好');
    });

    it('ignores invalid stored language and uses browser preference', () => {
        globalThis.localStorage = storage({ omt_lang: 'fr' });
        Object.defineProperty(globalThis, 'navigator', {
            configurable: true,
            value: { languages: ['zh-Hans'], language: 'zh-Hans' },
        });
        const i18n = createOmtI18n({ common: { hello: { en: 'Hello', zh: '你好' } } });
        expect(i18n.getLanguage()).toBe('zh');
        expect(i18n.t('hello')).toBe('你好');
    });

    it('interpolates named variables in plain-text translations', () => {
        const i18n = createOmtI18n({ common: { count: { en: '{count} devices', zh: '{count} 台设备' } } });
        expect(i18n.t('count', { count: 3 })).toBe('3 devices');
        i18n.setLanguage('zh');
        expect(i18n.t('count', { count: 3 })).toBe('3 台设备');
    });

    it('escapes final interpolated output for tHtml', () => {
        const i18n = createOmtI18n({ common: { msg: { en: 'Hello {name}', zh: '你好 {name}' } } });
        expect(i18n.tHtml('msg', { name: '<img src=x onerror=1>' }))
            .toBe('Hello &lt;img src=x onerror=1&gt;');
    });

    it('binds text and attributes without innerHTML', () => {
        const dom = new JSDOM('<!doctype html><button data-i18n="save" data-i18n-title="save_title"></button>');
        const i18n = createOmtI18n({
            common: {
                save: { en: 'Save', zh: '保存' },
                save_title: { en: 'Save changes', zh: '保存修改' },
            },
        }, { document: dom.window.document, storage: globalThis.localStorage });
        i18n.setLanguage('zh');
        i18n.apply(dom.window.document);
        const btn = dom.window.document.querySelector('button');
        expect(btn.textContent).toBe('保存');
        expect(btn.getAttribute('title')).toBe('保存修改');
        expect(btn.innerHTML).toBe('保存');
    });
});

describe('escapeHtml', () => {
    it('escapes HTML-sensitive characters', () => {
        expect(escapeHtml(`<&>"'`)).toBe('&lt;&amp;&gt;&quot;&#39;');
    });
});
