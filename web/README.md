# omta 页面开发

源码在 `web/src/`。`make check` 生成并检查 `web/static/*.html`，这些 HTML 各自包含所需脚本和样式，不要直接修改。

## 构建和测试

Node.js 版本见 [package.json](package.json) 的 `engines`。在仓库根目录执行以下命令。

```bash
npm ci --prefix web
make check
npm run test:run --prefix web
```

测试在 `web/src/js/__tests__/`，部分用例读取组装后的页面，因此先运行 `make check`。只跑一组时在末尾加名称，例如 `npm run test:run --prefix web -- tauri_ws_factory`。

## 样式与交互

- 基础颜色和控件规则在 `web/src/styles.css` 的 `OMT_UI_FOUNDATION` 段。使用 `--omt-bg`、`--omt-surface`、`--omt-text`、`--omt-muted` 等变量，颜色配置及明暗模式由 `web/src/js/color_theme.js` 统一应用。终端的显示配色独立设置。
- 新增独立页面时，将页面加入 `scripts/inject-ui-foundation.py`，并检查明暗模式。
- 弹窗使用 `.modal-overlay`、`.modal-content`、`.modal-btn`。确认框默认聚焦取消，限制 Tab 在弹窗内移动，关闭后恢复原控件焦点。

## agent 模块

`web/src/js/agent/` 中的 provider、perm、tools、store、core 模块由构建脚本包装成各自的 IIFE（立即执行函数），通过 `window.__omtAgent*` 暴露接口。运行时不使用 import，依赖由 `core.js` 的 `defaultDeps` 注入。`agent_panel.js` 是 `TerminalApp` 类的一部分，不能使用 export/import。

用户和工具输出用 `textContent`。模型回复通过 `agent/markdown.js` 的受限渲染器显示。权限判断发生在工具执行前，渲染过程不执行工具返回的代码。
