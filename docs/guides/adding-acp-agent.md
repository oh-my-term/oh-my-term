# 新增内建 ACP Agent 接口规范

在 `oh-my-term` 中新增一个内建 ACP Agent 时，系统通过编译期穷举匹配与构建期契约校验确保后端协议、LLM Proxy、设备发现与前端图标同步落地，避免遗漏任何适配点。

## 必须实现的接口

1. **共享定义接口（Rust 编译期约束）**
   - 文件：`crates/omt-common/src/acp_agents.rs`
   - 接口：
     - 在 `BuiltinAcpAgent` 枚举中新增变体，并加入 `ALL_BUILTIN_ACP_AGENTS` 常量数组。
     - 在 `BuiltinAcpAgent::spec(&self) -> BuiltinAcpAgentSpec` 的无通配符 `match` 中补齐：
       - `id`、`display_name`、`icon_key`、`aliases`
       - `goal_protocol: AcpGoalProtocol`
       - `rename_protocol: AcpRenameProtocol`
       - `mode_semantics: AcpModeSemantics`
       - `llm_proxy_model_policy: AcpLlmProxyModelPolicy`
       - `quota_probe: AcpQuotaProbe`
     - 在 `BuiltinAcpAgent::from_id(raw: &str)` 中注册主 ID 与别名解析。
   - 约束：所有调用方（`crates/omtc/src/acp_registry.rs` 的 `discover_builtin_agent`、`crates/omtc/src/acp.rs`、`crates/omtc/src/llm_proxy.rs`）均对 `BuiltinAcpAgent` 做无通配符穷举匹配；新增变体后未补齐对应实现将直接触发 Rust 编译错误。

2. **设备端发现接口（Rust 编译期约束）**
   - 文件：`crates/omtc/src/acp_registry.rs`
   - 接口：`discover_builtin_agent(agent: BuiltinAcpAgent, ...) -> Option<AcpAgentEntry>`
   - 职责：返回该 Agent 的启动命令、参数与环境探测逻辑。

3. **前端视觉注册表接口（构建期 + 单测约束）**
   - 文件：`web/src/js/acp_agents.js`
   - 接口：在 `BUILTIN_ACP_AGENTS` 中以相同的 `id` 注册：
     - `id`、`displayName`、`iconKey`、`aliases`
     - `svgPaths`：与其他内建 Agent 互不重复的 24×24 矢量图标定义（同时用于会话列表与 ACP 会话左上角）。
   - 约束：执行 `make check`（调用 `scripts/check-agent-contract.mjs`）及前端 R1 契约测试（`web/src/js/__tests__/acp_agent_contract.test.js`）时，会自动比对 `crates/omt-common/src/acp_agents.rs` 与 `web/src/js/acp_agents.js` 的 Agent 列表、唯一 `iconKey` 和唯一 `svgPaths`；缺失或图标重复将直接阻断构建。

## 验证命令

- `cargo test -p omt-common acp_agents`
- `cargo check --workspace`
- `make check`
- `cd web && npx vitest run src/js/__tests__/acp_agent_contract.test.js`
