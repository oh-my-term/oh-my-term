# omtc-holder 会话托管

普通升级只替换网络进程。连接短暂断开时，原来的 shell、Agent、工具和模型请求继续运行。用户侧的升级步骤见[会话与升级](../deploy-omtc.md#会话与升级)，本文说明实现边界和修改时要保持的条件。

## 进程与状态归属

每个安装实例只有一个 holder，由独占锁、进程身份校验和本机 IPC 认证保证。启动命令是 `omtc omtc-holder`，旧名 `pty-holder` 是同一入口的别名。

| 所属进程 | 持有的状态 | 网络重连时的行为 |
| --- | --- | --- |
| transport | 设备连接、用户认证、端到端加密、P2P 与中继、查看者连接 | 替换连接并重新订阅 |
| omtc-holder | PTY、终端快照、ACP Manager、Agent 子进程、登录流程、模型代理、审批、重试及消息队列 | 只移除旧连接的订阅 |
| omtc-holder | 会话目录、历史记录、回放序号、会话配额和休眠策略 | 保持唯一写入者，向新连接提供快照 |

| 职责 | 源码 |
| --- | --- |
| PTY、IPC 与退出判定 | [omtc-lib/src/holder.rs](../../crates/omtc-lib/src/holder.rs) |
| 在 holder 内托管 ACP 和会话目录 | [holder_sessions.rs](../../crates/omtc/src/holder_sessions.rs) |
| 升级决定 | [cmd_upgrade.rs](../../crates/omtc/src/cmd_upgrade.rs) |
| 替换 transport | [cmd_takeover.rs](../../crates/omtc/src/cmd_takeover.rs) |
| 版本常量及兼容下限 | [version.rs](../../crates/omt-common/src/version.rs) |

omtc-lib 通过 `SessionService` 接口调用会话服务，不反向依赖 omtc。同步 PTY 循环与异步 ACP 运行时并行，不要把阻塞式 PTY 读写放到 ACP 异步工作线程上；Provider 密钥留在 holder 本地配置中，不跨 IPC 传递。

## 连接交接

1. 新 transport 停掉旧进程前先校验 holder 的身份和版本。预检不修改会话，失败时保留原连接。
2. 每条 IPC 连接有自己的有界输出队列。审批、登录和模型输出不能广播给无关连接，慢查看者断开后可以回放。
3. 重新订阅时用 `history_epoch` 和序号补齐缺口，历史代次不一致则重新同步快照。重连不得创建第二个 Agent 或重发用户提示。
4. 会话创建按会话 ID 和请求代次做幂等保护，不重复拉起已有会话；失效连接和过期代次的请求必须被拒绝，不能影响当前活跃会话。
5. 连接断开只清理该连接的订阅。只有关闭 holder 才会结束全部会话。

## 升级决定

新二进制通过 `omtc internal holder-upgrade` 返回决定。除非用户明确要求 `--restart-holder`，升级不会结束正在运行的 holder。

| 正在运行的 holder | 结果 |
| --- | --- |
| 没有运行，或已是当前版本 | 无需处理 |
| 2.1.0 及以上的旧版本 | 保留 holder 和会话，transport 可切换到新版 |
| 低于 2.1.0（不托管 ACP）、低于兼容下限或版本无法读取 | holder 和旧 transport 都保留，直到用户重启 |
| 指定了 `--restart-holder` 且不是当前版本 | 结束会话并启动新 holder |

transport 接管后，holder 在没有活动终端、进行中的任务和待处理请求时才退出，由新版接替。可恢复的空闲 Agent 先保存再休眠，保存失败则继续使用原进程。各旧版本的等待条件见[用户文档](../deploy-omtc.md#会话与升级)。

修改 holder IPC，或修改必须重启 holder 才能生效的行为时，提升 `HOLDER`。只有新客户端确实无法使用旧 holder 时，才提高 `HOLDER_COMPATIBLE_SINCE`。

## 验证

```bash
cargo test --locked -p omtc -p omtc-lib
make check-formal
```

相关模型是 `HolderSession` 和 `HolderRetirement`。改动交接流程后，还要在 Linux、macOS 和 Windows 上用真实升级命令验证，不能用交叉编译或模拟协议代替。

- 同时运行 PTY 长命令和 ACP 流式任务，连续升级两次，再模拟 transport 崩溃。
- 确认只有 transport 的进程身份变化，模型请求没有重发，回放无缺口、无重复。
- 覆盖直连、中继、多查看者、待审批、登录中、子代理、排队消息和 Provider 切换。
- 单独测试旧版 holder、版本无法读取、明确重启、取消升级和回滚。交接失败不能终止原会话。

最近一次记录的三端实测在 2026-12-17，使用测试构建 5.8.20 → 5.8.21 → 5.8.22 和测试 Agent。Linux x86_64、macOS arm64 和 Windows 11 x64 上，两次升级和崩溃后接管均通过，holder 与 PTY 进程不变。当时未覆盖六种真实 Agent、审批和登录中的升级，以及开机启动迁移。Holder 自身崩溃或系统重启不在无损交接范围内。
