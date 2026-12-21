// @vitest-environment jsdom
// omtc install-source block (sources rewrite): a LOCAL declaration stored in
// localStorage that feeds the Add-Device install command. Replaces the
// retired omt_install_source UI (deleted with the /dist channel shrink).
import { describe, it, expect, beforeAll, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const settingsSource = readSource('js/settings.js');
const dialogSource = readSource('js/dialog.js');
const utilsSource = readSource('js/utils.js');

let app;

function makeApp() {
  const src = `
    class SettingsApp {
      constructor() {
        this._isTauri = false;
        this._serverVersion = '4.0.0';
        this._serverUrl = '';
        this._deducedPrefix = () => '/omt';
        this.escHtml = (s) => String(s).replace(/[&<>"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c]));
        this.escAttr = this.escHtml;
      }
      ${utilsSource}
      ${settingsSource}
      ${dialogSource}
    }
    return new SettingsApp();
  `;
  return new Function(src)();
}

const OFFICIAL = 'https://github.com/oh-my-term/release-omtc/releases/latest/download';

function renderInstallTab() {
  const el = document.createElement('div');
  el.innerHTML = '<div id="content"></div>';
  document.body.appendChild(el);
  app._renderInstallSettings(document.getElementById('content'));
}

beforeAll(() => { app = makeApp(); });
beforeEach(() => {
  document.body.innerHTML = '';
  localStorage.clear();
  try { vi.unstubAllGlobals(); } catch (_) {}
});

describe('omtc install source (sources rewrite, simplified 2026-09-26)', () => {
  it('renders the block read-only: no source/pin inputs, official channel as the default', () => {
    renderInstallTab();
    expect(document.getElementById('settOmtcSource')).toBeNull();
    expect(document.getElementById('settOmtcPubkey')).toBeNull();
    expect(document.querySelector('[data-act="omtc-save"]')).toBeNull();
    // the effective line shows the stored declaration or the official default
    expect(document.getElementById('settOmtcEffective').textContent).toBe(OFFICIAL);
  });

  it('a stored declaration renders as the effective line (Apply writes it, not a form)', () => {
    localStorage.setItem('omt_omtc_source', 'https://mirror.example.com/omtd');
    renderInstallTab();
    expect(document.getElementById('settOmtcEffective').textContent).toBe('https://mirror.example.com/omtd');
  });

  it('the unified pin reads the new key first, the legacy omtc-only pin as its initial value', () => {
    expect(app._readMirrorPubkey()).toBe('');
    localStorage.setItem('omt_omtc_pubkey', 'LEGACY');
    expect(app._readMirrorPubkey()).toBe('LEGACY');
    localStorage.setItem('omt_mirror_pubkey', 'NEWKEY');
    expect(app._readMirrorPubkey()).toBe('NEWKEY');
  });

  it('the mirror panel renders the unified pin field with the legacy key seeded', () => {
    localStorage.setItem('omt_omtc_pubkey', 'LEGACY');
    renderInstallTab();
    const field = document.getElementById('settMirrorPubkey');
    expect(field).toBeTruthy();
    expect(field.value).toBe('LEGACY');
  });

  it('no page-side probe exists for the omtc declaration (CSP cannot break it)', async () => {
    renderInstallTab();
    const fetchMock = vi.fn();
    vi.stubGlobal('fetch', fetchMock);
    app._refreshOmtcDerivedUi();
    expect(fetchMock).not.toHaveBeenCalled();
    expect(typeof app._omtcValidateSource).toBe('undefined');
    vi.unstubAllGlobals();
  });

  it('shows the official installer builtin key fingerprint', () => {
    renderInstallTab();
    const panel = document.getElementById('settingsBody') || document.body;
    expect(panel.textContent).toContain('460d3c533667fddd8c7f99e33146eeaeac373b645df8db4551254409c70f4b57');
  });

  it('Add-Device command embeds the custom source and the pin key (unified key preferred)', async () => {
    localStorage.setItem('omt_omtc_source', 'https://mirror.example.com/omtd');
    localStorage.setItem('omt_mirror_pubkey', 'NEWKEY');
    localStorage.setItem('omt_omtc_pubkey', 'LEGACY');
    expect(typeof app._buildWindowsSetupCommand).toBe('function');
    const ps = app._buildWindowsSetupCommand('tok', 'https://omts.example.com', 'https://mirror.example.com/omtd', 'AAA', 'NEWKEY');
    expect(ps).toContain("$env:OMT_RELEASE_HOST='https://mirror.example.com/omtd'");
    expect(ps).toContain("$env:OMT_RELEASE_PUBKEY_B64='NEWKEY'");
    // no pin → no pubkey env line
    const ps2 = app._buildWindowsSetupCommand('tok', 'https://omts.example.com', OFFICIAL, 'AAA', '');
    expect(ps2).not.toContain('OMT_RELEASE_PUBKEY_B64');
  });

  it('the migrate command shows the stored source (or the official default)', () => {
    renderInstallTab();
    const blocks = document.getElementById('content').innerHTML;
    expect(blocks).toContain('omtc upgrade --release-host ' + OFFICIAL);
    localStorage.setItem('omt_omtc_source', 'https://mirror.example.com/omtd');
    renderInstallTab();
    expect(document.getElementById('content').innerHTML)
      .toContain('omtc upgrade --release-host https://mirror.example.com/omtd');
  });
});
