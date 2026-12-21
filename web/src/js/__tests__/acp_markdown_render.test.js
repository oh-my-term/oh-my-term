// @vitest-environment jsdom
import { describe, it, expect } from 'vitest';
import { renderSafeMarkdown } from '../acp_view.js';

describe('ACP renderMarkdown — nested lists, ordered numbering, and nested inline formatting', () => {
    it('keeps ordered list continuous across nested bullets and blank lines (no repeated 1.)', () => {
        const md = [
            '1. **`mbp` 环境修复与 `opencode.ai` 自动请求头**',
            '   - 已为 `mbp` 补充配置',
            '   - 在 `llm_proxy.rs` 注入请求头',
            '',
            '2. **恢复历史会话中文截断乱码修复**',
            '   - 在 `acp.rs` 新增清理函数',
            '',
            '3. **ACP 会话重命名同步至底层 Agent**',
            '   - 在 `acp_agents.rs` 新增枚举：',
            '     - Codex：RPC 优先',
            '       - 三级回退：`/rename`',
            '         - 四级说明',
            '   - 在 `sessions.js` 派发命令',
        ].join('\n');

        const frag = renderSafeMarkdown(md, { doc: document });
        const root = document.createElement('div');
        root.appendChild(frag);

        // Exactly ONE top-level <ol> with 3 items (1., 2., 3.)
        const topOls = root.querySelectorAll(':scope > ol.acp-md-list');
        expect(topOls).toHaveLength(1);
        const topItems = topOls[0].querySelectorAll(':scope > li');
        expect(topItems).toHaveLength(3);

        // Bold wrapping inline code renders <strong><code>mbp</code>...<code>opencode.ai</code>...</strong>
        const firstStrong = topItems[0].querySelector(':scope > strong');
        expect(firstStrong).not.toBeNull();
        const firstCodes = Array.from(firstStrong.querySelectorAll('code')).map(c => c.textContent);
        expect(firstCodes).toEqual(['mbp', 'opencode.ai']);
        expect(firstStrong.textContent).not.toContain('`');

        // Level 2, 3, 4 nested lists are properly nested inside parent <li> elements
        const lvl2 = topItems[2].querySelector(':scope > ul.acp-md-list-nested');
        expect(lvl2).not.toBeNull();
        const lvl2Items = lvl2.querySelectorAll(':scope > li');
        expect(lvl2Items).toHaveLength(2);
        const lvl3 = lvl2Items[0].querySelector(':scope > ul.acp-md-list-nested');
        expect(lvl3).not.toBeNull();
        const lvl4 = lvl3.querySelector(':scope > li > ul.acp-md-list-nested');
        expect(lvl4).not.toBeNull();
        expect(lvl4.textContent).toContain('四级说明');
    });

    it('preserves explicit non-1 start attribute on ordered lists', () => {
        const frag = renderSafeMarkdown('3. Third\n4. Fourth', { doc: document });
        const root = document.createElement('div');
        root.appendChild(frag);
        const ol = root.querySelector('ol');
        expect(ol.start).toBe(3);
        expect(ol.querySelectorAll('li')).toHaveLength(2);
    });
});
