// @vitest-environment jsdom
import { expect, it } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';

it('restores stylesheet control after editing the server address', () => {
    const app = Object.create(fragmentClass(readSource('js/app.js')).prototype);
    Object.assign(app, {
        _updateSoftKeyboardVisibility() {},
        t: key => key,
        tHtml: key => key,
        escAttr: text => text,
    });
    document.body.innerHTML = '<div id="mainArea"></div><div id="loginView"></div><div id="terminalView"></div>';
    const main = document.getElementById('mainArea');
    app._showServerUrlConfig();
    expect(main.style.display).toBe('none');
    expect(document.activeElement.id).toBe('serverUrlInput');
    app._restoreMainPane();
    expect(main.style.display).toBe('');
    app._restoreMainPane();
    expect(main.style.display).toBe('');
    main.remove();
    app._restoreMainPane();
});
