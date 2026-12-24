# 新增内建 ACP Agent

内建 Agent 在 Rust 和前端各登记一次。编译器和 `make check` 会检查大部分遗漏，别名和按 ID 判断的特殊行为需要自己核对。

## 1. 共享定义

在 [acp_agents.rs](../../crates/omt-common/src/acp_agents.rs) 中完成以下修改。

- 在 `BuiltinAcpAgent` 中新增变体，加入 `ALL_BUILTIN_ACP_AGENTS` 并更新数组长度。
- 在 `spec()` 中补齐 `BuiltinAcpAgentSpec` 的全部字段。各枚举值的含义见同一文件的注释。`match` 没有通配分支，遗漏会编译失败。
- 在 `from_id()` 中登记主 ID 和别名。这里有通配分支，遗漏不会编译失败。

## 2. 设备端发现

在 [acp_registry.rs](../../crates/omtc/src/acp_registry.rs) 的 `discover_builtin_agent()` 中返回启动命令、参数与环境探测逻辑。这个 `match` 同样没有通配分支。

再用 `git grep BuiltinAcpAgent -- crates/omtc/src` 查看权限、额度、登录和模型切换等处的特殊处理，确认默认行为适合新 Agent。

## 3. 前端登记

在 [acp_agents.js](../../web/src/js/acp_agents.js) 的 `BUILTIN_ACP_AGENTS` 中用相同的 `id` 登记 `displayName`、`iconKey`、`aliases` 和 `svgPaths`。图标为 24×24 矢量，不能与其他内建 Agent 重复，会话列表和会话标题都使用它。

`make check` 通过 [check-agent-contract.mjs](../../scripts/check-agent-contract.mjs) 比对两端的 Agent 列表和图标。

## 验证

```bash
cargo test --locked -p omt-common acp_agents
cargo check --locked -p omtc
make check
npm run test:run --prefix web -- acp_agent_contract
```
