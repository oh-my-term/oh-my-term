# omta 页面开发约定

源码在 `web/src/`，`make check` 生成并检查 `web/static/*.html`。
这些 HTML 各自包含所需脚本和样式，不能直接修改生成文件。

## 样式与交互

基础颜色和控件规则在 `web/src/styles.css` 的 `OMT_UI_FOUNDATION` 段。
颜色使用 `--omt-bg`、`--omt-surface`、`--omt-text`、`--omt-muted` 等变量；
颜色配置及明暗模式由 `web/src/js/color_theme.js` 统一应用。
新增独立页面时，将页面加入 `scripts/inject-ui-foundation.py`，并检查明暗模式。
弹窗使用 `.modal-overlay`、`.modal-content`、`.modal-btn`；确认框默认聚焦取消，
限制 Tab 在弹窗内移动，并在关闭后恢复原控件焦点。终端自己的显示配色独立设置。

## agent 模块

`web/src/js/agent/` 中的 provider、perm、tools、store、core 模块由构建脚本
包装成各自的 IIFE（立即执行函数），通过 `window.__omtAgent*` 暴露接口。
它们运行时不使用 import；依赖由 `core.js` 的 `defaultDeps` 注入。
`agent_panel.js` 是 `TerminalApp` 类的一部分，不能使用 export/import。
用户和工具输出用 `textContent`；模型回复通过 `agent/markdown.js` 的受限渲染器
显示。权限判断发生在工具执行前，渲染过程不执行工具返回的代码。
