import { describe, expect, it } from 'vitest';
import { existsSync, readFileSync } from 'fs';
import { dirname, join } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const root = join(__dirname, '..', '..');
const repoRoot = join(root, '..', '..');

function readUtf8(...parts) {
  return readFileSync(join(root, ...parts), 'utf-8');
}

describe('shell visual contract', () => {
  it('browser entrypoints use the shared mobile icon asset', () => {
    const files = [
      ['head.html'],
      ['admin.html'],
      ['trusted-devices.html'],
      ['onboarding.html'],
      ['index.html'],
    ];
    for (const file of files) {
      expect(readUtf8(...file)).toContain('omt-mobile-icon.png');
    }
  });

  it('agent tab uses the agent chat glyph instead of a terminal glyph', () => {
    const body = readUtf8('body.html');
    // Chat-bubble-with-spark SVG marks the agent tab (the OMT logo was
    // indistinguishable from the session list branding).
    expect(body).toMatch(/id="viewTabAgent"[\s\S]*?<svg class="brand-mark agent-brand-mark"/);
    expect(body).not.toMatch(/id="viewTabAgent"[\s\S]*?&gt;_/);
  });

  it('agent tool details keep readable light-theme colors', () => {
    const styles = readUtf8('styles.css');
    expect(styles).toMatch(/body\.theme-light \.agent-tool\s*\{[^}]*background:\s*var\(--omt-surface-raised\)/);
    expect(styles).toMatch(/body\.theme-light \.agent-tool-args, body\.theme-light \.agent-tool-result\s*\{[^}]*color:\s*var\(--omt-agent-tool,\s*var\(--omt-muted\)\)/s);
  });

  it('agent user messages use role text on a semantic surface in both themes', () => {
    const styles = readUtf8('styles.css');
    expect(styles).toMatch(/\.agent-msg-user \.agent-msg-body\s*\{[^}]*background:\s*var\(--omt-surface-raised\)[^}]*color:\s*var\(--omt-agent-user,/s);
    expect(styles).toMatch(/body\.theme-light \.agent-msg-user \.agent-msg-body\s*\{[^}]*background:\s*var\(--omt-surface-raised\)[^}]*color:\s*var\(--omt-agent-user,/s);
  });

  it('agent activity status stays hidden when idle despite its flex rule', () => {
    const styles = readUtf8('styles.css');
    expect(styles).toMatch(/\.agent-activity\[hidden\]\s*\{[^}]*display:\s*none/);
  });

  it('assemble publishes the shared browser icon into web/static', () => {
    expect(existsSync(join(root, '..', 'static', 'omt-mobile-icon.png'))).toBe(true);
  });

  it('shared browser icon matches the Android launcher source', () => {
    const mobileLauncher = readFileSync(join(
      repoRoot,
      'crates',
      'omtn-android',
      'gen',
      'android',
      'app',
      'src',
      'main',
      'res',
      'mipmap-xxxhdpi',
      'ic_launcher.png',
    ));
    const browserIcon = readFileSync(join(root, '..', 'static', 'omt-mobile-icon.png'));
    expect(Buffer.compare(browserIcon, mobileLauncher)).toBe(0);
  });

  it('desktop primary icon is no longer the old mobile placeholder asset', () => {
    const mobilePlaceholder = readFileSync(join(
      repoRoot,
      'crates',
      'omtn-android',
      'icons',
      'icon.png',
    ));
    const desktop = readFileSync(join(repoRoot, 'crates', 'omtn-desktop', 'icons', 'icon.png'));
    expect(Buffer.compare(desktop, mobilePlaceholder)).not.toBe(0);
  });

  it('keeps the narrow-screen settings bar stretched to the viewport width', () => {
    const css = readUtf8('styles.css');
    expect(css).toMatch(/#settingsLayout\s*\{[^}]*width:\s*100%/s);
    expect(css).toMatch(/@media\s*\(max-width:\s*640px\)[\s\S]*?#settingsMobileBar\s*\{[^}]*width:\s*100%/s);
    expect(css).toMatch(/@media\s*\(max-width:\s*640px\)[\s\S]*?#settingsMobileBar\s*\{[^}]*box-sizing:\s*border-box/s);
  });
});
