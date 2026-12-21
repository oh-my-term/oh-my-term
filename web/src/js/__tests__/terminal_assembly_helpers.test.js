import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(__dirname, '..', '..', '..', '..');
const makefile = readFileSync(join(repoRoot, 'Makefile'), 'utf-8');
const tail = readFileSync(join(repoRoot, 'web', 'src', 'tail.html'), 'utf-8');

describe('terminal helper assembly', () => {
    it('assembles terminal runtime helper globals before TerminalApp', () => {
        for (const globalName of [
            '__omtTerminalBrowser',
            '__omtTerminalScroll',
            '__omtTerminalRender',
            '__omtTerminalSnapshot',
            '__omtTerminalRuntime',
            '__omtTerminalSelectionText',
            '__omtTerminalDebug',
            '__omtRemoteDebug',
        ]) {
            expect(makefile).toContain(globalName);
        }
        expect(makefile.indexOf('__omtTerminalRuntime')).toBeLessThan(makefile.indexOf('class TerminalApp'));
    });

    it('exports selection reconstruction and its URL pattern in the shipped page', () => {
        const html = readFileSync(join(repoRoot, 'web', 'static', 'terminal.html'), 'utf-8');
        const selectionExport = html.match(/window\.__omtTerminalSelectionText\s*=\s*\{([^}]+)\}/);
        expect(selectionExport).not.toBeNull();
        expect(selectionExport[1]).toContain('captureTerminalSelection');
        expect(selectionExport[1]).toContain('terminalSelectionLinkAtCell');
        expect(selectionExport[1]).toContain('terminalSelectionLinkProvider');
        expect(html.match(/window\.__omtTerminalRuntime\s*=\s*\{([^}]+)\}/)[1]).toContain('WEB_LINKS_URL_REGEX');
        expect(html.indexOf('window.__omtTerminalSelectionText')).toBeLessThan(html.indexOf('class TerminalApp'));
    });

    it('installs the debug snapshot helper on startup', () => {
        expect(tail).toContain('installTerminalDebugSnapshot');
        expect(tail).toContain('__omtTermDebugSnapshot');
    });

    it('assembles i18n runtime before TerminalApp', () => {
        const html = readFileSync(join(repoRoot, 'web', 'static', 'terminal.html'), 'utf-8');
        expect(html.indexOf('function createOmtI18n')).toBeGreaterThan(-1);
        expect(html.indexOf('window.__omtI18n')).toBeGreaterThan(-1);
        expect(html.indexOf('function createOmtI18n')).toBeLessThan(html.indexOf('class TerminalApp'));
    });

    it('embeds the running omta version before TerminalApp', () => {
        const html = readFileSync(join(repoRoot, 'web', 'static', 'terminal.html'), 'utf-8');
        const versionSource = readFileSync(
            join(repoRoot, 'crates', 'omt-common', 'src', 'version.rs'),
            'utf-8',
        );
        const expected = versionSource.match(/pub const WEB_ASSETS: &str = "([^"]+)"/)?.[1];
        expect(expected).toBeTruthy();
        // Quote/space-tolerant: make assemble minifies the block (esbuild
        // normalizes quotes and drops padding), the marker value must survive.
        expect(new RegExp(`window\\.__OMT_WEB_ASSETS_VERSION__\\s*=\\s*['"]${expected}['"]`)
            .test(html)).toBe(true);
        expect(html.indexOf('window.__OMT_WEB_ASSETS_VERSION__')).toBeLessThan(
            html.indexOf('class TerminalApp'),
        );
    });

    it('exports Bootstrap Commit verification helpers into the assembled terminal bundle', () => {
        const html = readFileSync(join(repoRoot, 'web', 'static', 'terminal.html'), 'utf-8');
        const tofuExport = html.match(/window\.__omtTofu\s*=\s*\{([^}]+)\}/);
        expect(tofuExport).not.toBeNull();
        expect(tofuExport[1]).toContain('validateBootstrapCommitInput');
        expect(tofuExport[1]).toContain('bootstrapFingerprintFromCommit');
    });

    it('exports the full shell bridge contract into the assembled terminal bundle', () => {
        const html = readFileSync(join(repoRoot, 'web', 'static', 'terminal.html'), 'utf-8');
        const shellBridgeExport = html.match(/window\.__omtShellBridge\s*=\s*\{([^}]+)\}/);
        expect(shellBridgeExport).not.toBeNull();
        expect(shellBridgeExport[1]).toContain('invokeCommand');
        expect(shellBridgeExport[1]).toContain('nativeIdentityBridgeAvailable');
        expect(shellBridgeExport[1]).toContain('notifyOmtaReady');
        expect(shellBridgeExport[1]).toContain('runOmtaStartupUpdatePolicy');
        expect(shellBridgeExport[1]).toContain('openAdminWindow');
        expect(shellBridgeExport[1]).toContain('openExternalUrl');
    });

    it('signals omta readiness independent of app.init() completion', () => {
        // 健康检查的 ready 信号不得被 app.init() 阻塞：init 在 cold-start
        // 桥竞态/网络 hang 时永不 resolve（app.js 的 12s watchdog 只恢复
        // UI），gate 在其后的 ready 会让好版本被假阳性拉黑。ready 现在在
        // init resolve 或超时后发出；仅 init 同步抛错（真坏 bundle）才不发。
        expect(tail).toContain('app.init()');
        expect(tail).toContain('notifyOmtaReady(window)');
        expect(tail).toContain('runOmtaStartupUpdatePolicy(window)');
        expect(tail).toContain('HEALTH_READY_TIMEOUT_MS');
        expect(tail).toContain('setTimeout');
        // ready 仍先于 startup update policy（signalReady 内 .finally 顺序）。
        expect(tail.indexOf('notifyOmtaReady(window)')).toBeLessThan(
            tail.indexOf('runOmtaStartupUpdatePolicy(window)'),
        );
        // 不再用 await app.init() 硬 gate ready。
        expect(tail).not.toContain('await app.init()');
    });

    it('assembles Help methods inside TerminalApp', () => {
        const html = readFileSync(join(repoRoot, 'web', 'static', 'terminal.html'), 'utf-8');
        const classStart = html.indexOf('class TerminalApp');
        const openHelp = html.indexOf('openHelp()', classStart);
        // `new TerminalApp()` may lose its empty parens under syntax minify.
        const appStart = html.indexOf('new TerminalApp', classStart);
        expect(classStart).toBeGreaterThan(-1);
        expect(openHelp).toBeGreaterThan(classStart);
        expect(openHelp).toBeLessThan(appStart);
    });

    it('assembles Download methods inside TerminalApp', () => {
        const html = readFileSync(join(repoRoot, 'web', 'static', 'terminal.html'), 'utf-8');
        const classStart = html.indexOf('class TerminalApp');
        // Downloads now render inside the version popup (_loadVersionDownloads),
        // but the version-modal + native-pipeline methods still live on the
        // class.
        const loadVersionDownloads = html.indexOf('_loadVersionDownloads(overlay)', classStart);
        const openVersionModal = html.indexOf('async openVersionModal()', classStart);
        const appStart = html.indexOf('new TerminalApp', classStart);
        expect(classStart).toBeGreaterThan(-1);
        expect(openVersionModal).toBeGreaterThan(classStart);
        expect(openVersionModal).toBeLessThan(appStart);
        expect(loadVersionDownloads).toBeGreaterThan(classStart);
        expect(loadVersionDownloads).toBeLessThan(appStart);
    });
});
