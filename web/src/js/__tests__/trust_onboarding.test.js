import { describe, it, expect, beforeAll } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const verifiedHostsSource = readSource('js/verified_hosts.js');
const trustSource = readSource('js/trust.js');

let app;

beforeAll(() => {
  new Function(verifiedHostsSource)();
  const codecSource = `
    class TrustApp {
      constructor() { this.VERIFIED_CODE_HOSTS = globalThis.VERIFIED_CODE_HOSTS; }
      ${trustSource}
    }
    return new TrustApp();
  `;
  app = new Function(codecSource)();
});

describe('showOnboardingDialog — verbatim spec §6.4 text', () => {
  it('dialog is appended to the document', () => {
    const dom = new JSDOM('<!DOCTYPE html><html><body></body></html>');
    app.showOnboardingDialog(dom.window.document, {
      codeOrigin: 'https://app.omt.xxx',
      serverOrigin: 'https://your-omts',
    });
    const modal = dom.window.document.querySelector('[data-dialog="onboarding"]');
    expect(modal).not.toBeNull();
  });

  it('shows URL prefix (codePath/serverPath) alongside host in dialog', () => {
    const dom = new JSDOM('<!DOCTYPE html><html><body></body></html>');
    app.showOnboardingDialog(dom.window.document, {
      codeOrigin: 'https://example.com',
      codePath: '/omt-prod',
      serverOrigin: 'https://example.com',
      serverPath: '/omt-prod',
    });
    const text = dom.window.document.querySelector('[data-dialog="onboarding"]').textContent;
    // Prefix must be visible so the user can distinguish two instances mounted
    // under different paths on the same host (e.g. /omt-prod vs /other).
    expect(text).toContain('example.com/omt-prod');
  });

  it('continue button resolves promise with true; dialog closes', async () => {
    const dom = new JSDOM('<!DOCTYPE html><html><body></body></html>');
    const p = app.showOnboardingDialog(dom.window.document, {
      codeOrigin: 'https://app.omt.xxx',
      serverOrigin: 'https://your-omts',
    });
    const btn = dom.window.document.querySelector('[data-dialog="onboarding"] [data-action="continue"]');
    expect(btn).not.toBeNull();
    btn.click();
    const result = await p;
    expect(result).toBe(true);
    expect(dom.window.document.querySelector('[data-dialog="onboarding"]')).toBeNull();
  });
});
