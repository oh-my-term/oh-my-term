import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

// 4.3.32 真机实证（反转钉位）：terminal 页的 viewport meta 绝不能带
// user-scalable=no / maximum-scale 限制——一旦锁缩放，WKWebView 会把
// trackpad 双指手势划给原生 latching，DOM wheel 大面积停止分发（大幅
// 快甩也死；Chrome 对照的无锁同源页面正常）。缩放禁令由壳层禁用根
// scrollView 的 pinchGestureRecognizer 独立承担（真机已验证有效）。

const __dirname = dirname(fileURLToPath(import.meta.url));
const SRC = join(__dirname, '..', '..');

const PAGES = ['head.html'];

describe('viewport zoom lock contract (inverted: terminal must NOT lock)', () => {
    it.each(PAGES)('%s keeps viewport zoom UNLOCKED', (page) => {
        const html = readFileSync(join(SRC, page), 'utf-8');
        const m = html.match(/name="viewport" content="([^"]*)"/);
        expect(m, `${page} must declare a viewport meta`).toBeTruthy();
        expect(m[1]).not.toMatch(/user-scalable\s*=\s*no/);
        expect(m[1]).not.toMatch(/maximum-scale/);
        // cover（safe-area）等其他参数保持原样。
        expect(m[1]).toMatch(/viewport-fit=cover/);
    });
});
