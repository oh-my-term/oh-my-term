# 状态转换清单

指令索引可从任意产品提交重建。以下按持有状态的对象列出源码入口，状态包括持久化字段、内存字段、队列、进程与目录。表中给出关键指令引发的迁移，以及计时器、异步响应和退出时的迁移。一行可能包含多个并行状态。例如会话仍运行时，观察者可以掉线，直连也可以退回中继。

## omts 与 omts-storage

| 谁持有状态 | 命令或事件与转换 | 约束和源码入口 |
| --- | --- | --- |
| 登录、注册、密码、TOTP | 未认证 → 密码校验 → TOTP 或签发；配置 TOTP → 待确认 → 启用 → 移除；密码或角色变化 → 撤销已发认证 | [handler_auth.rs](../../crates/omts/src/handler_auth.rs)、[handler_user.rs](../../crates/omts/src/handler_user.rs)。签发与后续访问各校验当前账号状态 |
| 注册开关和审批 | 全局开关与密码/Provider 方式开关决定可否注册；启用审批时，创建后为待审批，登录被拒；管理员启用后才能登录 | [handler_auth.rs](../../crates/omts/src/handler_auth.rs)、[handler_admin_settings.rs](../../crates/omts/src/handler_admin_settings.rs)、[handler_oauth_json.rs](../../crates/omts/src/handler_oauth_json.rs)。模型 `RegistrationPolicy` 检查并发读到的开关组合 |
| JWT、cookie、拒绝缓存 | 签发 → 请求验签并查库 → 接受或拒绝；同 token 查库合并 → 完成；撤销拒绝缓存过期 → 再查 | [auth.rs](../../crates/omts/src/auth.rs)、[state.rs](../../crates/omts/src/state.rs)、[auth_reject_cache.rs](../../crates/omts/src/auth_reject_cache.rs)。区分缓存确定的撤销和暂时的存储错误 |
| OAuth 与一次性票据 | 初始化 → 授权回调 → exchange → 登录、绑定或待领取；系统浏览器结果暂存 → poll 领取或过期 | [handler_oauth_json.rs](../../crates/omts/src/handler_oauth_json.rs)、[oauth_link_state.rs](../../crates/omts/src/oauth_link_state.rs)、[login_tickets.rs](../../crates/omts/src/login_tickets.rs)、[multi_node.rs](../../crates/omts-storage/src/multi_node.rs)。模型 `OAuthTicket` 检查消费与绑定 |
| 账号删除与高风险操作 | 发起 → 再认证 → 确认 → 撤销与清理；过期、账号状态变化或取消 → 退出当前流程 | [handler_account.rs](../../crates/omts/src/handler_account.rs)。确认凭证绑定操作与账号 |
| 登录配额 | 申请 → 扣减或限流；符合条件的失败恢复额度；过期记录清扫 | [ratelimit.rs](../../crates/omts/src/ratelimit.rs)、[multi_node.rs](../../crates/omts-storage/src/multi_node.rs)。并发扣减和退款使用共享存储判定 |
| 设备身份与管理 | 注册码 → 设备创建 → 登录登记连接；停用、注册密钥轮换或删除 → 旧请求失效；设备重命名和元数据独立更新 | [handler_devices.rs](../../crates/omts/src/handler_devices.rs)、[handler_admin.rs](../../crates/omts/src/handler_admin.rs) |
| 多节点与设备所有权 | 节点注册 → 心跳 → 排空/被较新启动代际替换；设备 claim → refresh → release；断线重连建立新代际 | [node_tick.rs](../../crates/omts/src/node_tick.rs)、[multi_node.rs](../../crates/omts-storage/src/multi_node.rs)、[connection.rs](../../crates/omts/src/ws_relay/connection.rs)。`TerminalOwnership` 覆盖设备代际与路由，`DeviceHandoff` 检查迁移通知顺序和路由读取的一致性 |
| 设备 relay 控制连接 | 数据库登记后发布新的控制连接并让旧连接退出。旧连接按自己的代次清理数据库路由 | [device_relay.rs](../../crates/omts/src/device_relay.rs)。同一设备登记与发布保持相同顺序。模型 `RelayRegistration` |
| 终端会话记录与路由 | 创建 → starting → running → pending_close、error 或 exited；TypeClaim 重建路由；TypeReconcile 复核存活与退出；主动删除清理路由 | [handler_terminal.rs](../../crates/omts/src/handler_terminal.rs)、[client_message.rs](../../crates/omts/src/ws_relay/client_message.rs)、[omts-storage](../../crates/omts-storage/src/lib.rs)。transport 断开及 reconcile 的缺席不能单独证明退出。模型 `TerminalOwnership` |
| 会话活跃、已读和通知 | 输出驱动活动 → 静默超时 → 闲置；用户已读 → 固定当前活动时间；订阅/取消订阅 → 通知派发条件变化 | [client_message.rs](../../crates/omts/src/ws_relay/client_message.rs)、[notify.rs](../../crates/omts/src/notify.rs)、[inactivity.rs](../../crates/omts/src/inactivity.rs) |
| 观察者与回放缓冲 | 新观察者 → hello/ack；断线 → 令牌保留；带游标恢复 → 可回放、要快照或新建；关闭或过期 → 清理 | [observer.rs](../../crates/omts/src/ws_relay/observer.rs)、[browsers.rs](../../crates/omts/src/ws_relay/browsers.rs)。检查 owner、连接代际、缓冲保留起点。直连短暂挂起由同一中继节点和设备连接代次约束。登出立即吊销，续租复检确认授权失效时只吊销发起查询时的同一挂起记录。模型 `ObserverRecovery`、`DirectViewerRecovery` |
| P2P grant 与走中继 | 询问 → 拒绝、等待或授权；授权 → 信令、保持、释放、到期；设备重连可能重建中继路由 | [p2p.rs](../../crates/omts/src/ws_relay/p2p.rs)、[p2p_policy.rs](../../crates/omts/src/p2p_policy.rs)。`TerminalOwnership` 抽象授权/回退，未检查所有定时组合 |
| 新账号中继默认值 | 建号时保存全局中继开关决定的个人默认值。之后切换总开关只改变当前可用性 | [omts-storage](../../crates/omts-storage/src/lib.rs)。模型 `RelayDefault` 检查建号和切换总开关的顺序 |
| 文件中继 | 开启 → 准入、限速排队或拒绝；传输完成、关闭或超过配额 → 释放 | [file_relay.rs](../../crates/omts/src/file_relay.rs)、[browser_message.rs](../../crates/omts/src/ws_relay/browser_message.rs)、[client_message.rs](../../crates/omts/src/ws_relay/client_message.rs) |
| 签名元数据与设置 | 设置同步写入 → 版本更新；签名写入 → 校验 → 接受当前修订、拒绝陈旧修订或返回权威值 | [handler_signed_meta.rs](../../crates/omts/src/handler_signed_meta.rs)、[signed_meta.rs](../../crates/omts-storage/src/signed_meta.rs)、[handler_admin_settings.rs](../../crates/omts/src/handler_admin_settings.rs) |
| 远程调试与自有节点状态 | 页面申请/关闭、操作者登记、转发、超时、登出时断开；节点管理开始排空 → 拒绝新建连接 | [remote_debug.rs](../../crates/omts/src/remote_debug.rs)、[handler_nodes.rs](../../crates/omts/src/handler_nodes.rs) |
| 测试租约 | acquire → renew → release；到期后可被下一代获取；竞争者收到 held | [e2e_lease.rs](../../crates/omts/src/e2e_lease.rs)、[multi_node.rs](../../crates/omts-storage/src/multi_node.rs)。模型 `LeaseRenewal` |
| 存储迁移与重启 | 建表 → 列添加 → 回填 → 启用约束；中断重启需重做未完成部分 | [omts-storage](../../crates/omts-storage/src/lib.rs)、[multi_node.rs](../../crates/omts-storage/src/multi_node.rs) |

## omtc、holder、协议与网络

| 谁持有状态 | 命令或事件与转换 | 约束和源码入口 |
| --- | --- | --- |
| 生命周期命令与进程 | start → 已运行、启动中或不可确认；stop/restart → 检查所有权 → 停止并可重建；takeover → 等待 READY / FAIL 或超时 | [cmd_lifecycle.rs](../../crates/omtc/src/cmd_lifecycle.rs)、[daemon_ctl.rs](../../crates/omtc/src/daemon_ctl.rs)、[runtime/process/target.rs](../../crates/omtc/src/runtime/process/target.rs)、[runtime/supervision.rs](../../crates/omtc/src/runtime/supervision.rs)、[cmd_takeover.rs](../../crates/omtc/src/cmd_takeover.rs)。holder 可独立存活。[macOS 进程控制](../../crates/omtc/src/runtime/macos.rs) 通过内核标识区分复用同一进程号的实例，握手后只认本次接管进程的登记。模型 `ProcessSignal` |
| Windows 启动器 | 更新 slot → 判断既有 worker → 复用、启动新 worker 或失败；worker 进程终止 → 释放 | [omtc-launcher](../../crates/omtc-launcher/src/sequence.rs)、[launcher_gate.rs](../../crates/omtc/src/launcher_gate.rs) |
| 自动启动、升级和卸载 | 注册 → 写入 OS 调度项 → 启用、暂停或移除；升级 → 签名检查、换版本、按策略更换进程；卸载 → 核对安装、自启及进程 → 停止 → 复查后清理 | [autostart](../../crates/omtc/src/autostart/)、[cmd_upgrade/install.rs](../../crates/omtc/src/cmd_upgrade/install.rs)、[cmd_upgrade/takeover.rs](../../crates/omtc/src/cmd_upgrade/takeover.rs)、[cmd_uninstall.rs](../../crates/omtc/src/cmd_uninstall.rs)、[updater.rs](../../crates/omtc-lib/src/updater.rs)。模型 `AutostartPause` 检查 Linux 写入暂停计划后停止失败的重试，`UninstallGuard` 检查删除前的复查 |
| 设备本地身份 | init/register → bootstrap/信任确认 → 活跃；TOFU、密钥授权、密码存储、用户信任各有撤销或更替入口 | [cmd_init.rs](../../crates/omtc/src/cmd_init.rs)、[bootstrap_trust.rs](../../crates/omtc-lib/src/bootstrap_trust.rs)、[authorize_pubkey.rs](../../crates/omtc-lib/src/authorize_pubkey.rs)、[passwd.rs](../../crates/omtc-lib/src/passwd.rs)、[trusted_users.rs](../../crates/omtc-lib/src/trusted_users.rs) |
| holder IPC 与 PTY | IPC 连接和验证 → create/list/input/resize/snapshot/kill；PTY created → running → exit → 结束通知；transport 接手时通过 list/reconcile 恢复 | [holder.rs](../../crates/omtc-lib/src/holder.rs)、[uds_client.rs](../../crates/omtc-lib/src/uds_client.rs)、[create_registry.rs](../../crates/omtc-lib/src/create_registry.rs)。PTY 是否存在归 holder 判定 |
| 本机 attach | 请求 attach → 快照准备 → 正常输入输出；Ctrl+A 前缀 → detach、转义或帮助；PTY 结束/IO 失败 → 退出 | [cmd_attach.rs](../../crates/omtc/src/cmd_attach.rs) |
| omtc 传输与反压 | 连接 → 注册 → 收发；错误、网络切换 → 探测、重连接入；输入或文件队列满 → 限流、拒绝或合并处理 | [cmd_terminal.rs](../../crates/omtc/src/cmd_terminal.rs)、[ingress.rs](../../crates/omtc-lib/src/ingress.rs)、[file_transfer.rs](../../crates/omtc-lib/src/file_transfer.rs) |
| 会话密钥与帧 | 握手密码或设备/观察者信任 → 会话密钥成立；接收帧验证、序号维护、重连换钥、身份变化后重新确认 | [e2e_crypto.rs](../../crates/omtc-lib/src/e2e_crypto.rs)、[pake.rs](../../crates/omtc-lib/src/pake.rs)、[omt-pake-wasm](../../crates/omt-pake-wasm/)、[proto](../../proto/omt_v3.proto)。`ReconnectToken` 检查 REKEY 验签之后的刷新和撤销只能作用于同一代令牌 |
| 设备监听与观察者权限 | 接收独立连接 → 双方确认身份 → 设备目录或指定 PTY 的请求 → 断开清除该连接的授权 | [cmd_terminal.rs](../../crates/omtc/src/cmd_terminal.rs) 的 `run_direct_foreground` 和 [omtc-lib](../../crates/omtc-lib/src/lib.rs) 的 `run_viewer`、`viewer_frame_allowed`。模型 `DeviceViewer` |
| Agent 启动诊断 | 退出与诊断结果按会话锁顺序提交，晚到的诊断只追加历史 | [acp/state/subscriptions.rs](../../crates/omtc/src/acp/state/subscriptions.rs)，模型 `AcpStartupError` |
| Agent 适配器修复 | 设备按适配器加锁，暂存安装握手成功后再核对原缓存，保留期间已恢复的安装 | [npx_repair.rs](../../crates/omtc/src/acp/npx_repair.rs)，模型 `AcpNpxRepair` |
| Agent 历史 | 同一轮同类文本在编号前合并，工具事件和回合结束前先发布待发文本。实时订阅按序推进游标和设备保留下界。同代历史仍覆盖游标时，重连按原游标续传。换代或替换请求后，旧响应不得修改当前视图。设备确认空页后重新读取缓存，用户点击可跨缺口。完整订阅可在同一事务切换代次并复用经设备检查点确认的同源记录。普通写入限于当前代次，浏览器保留已保存的正文和有限失败批次，保留窗口推进后也可翻阅或导出 | [acp/state/subscriptions.rs](../../crates/omtc/src/acp/state/subscriptions.rs)、[acp/state/history_replay.rs](../../crates/omtc/src/acp/state/history_replay.rs)、[acp_history.js](../../web/src/js/acp_history.js)、[acp_history_cache.js](../../web/src/js/acp_history_cache.js)、[acp_view.js](../../web/src/js/acp_view.js)、[acp_transcript.js](../../web/src/js/acp_transcript.js)，模型 `AcpChunkBatch`、`AcpHistory`、`AcpHistoryCache` |
| Agent 休眠恢复 | 加载旧会话后按当前进程的输出顺序核对权限和模型。确认后将新读数写入快照和存档，唤醒后首条完整消息继续核对模型 | [acp/session/lifecycle.rs](../../crates/omtc/src/acp/session/lifecycle.rs)、[acp/state/session_settings.rs](../../crates/omtc/src/acp/state/session_settings.rs)，模型 `AcpWakeRestore` |
| Agent 消息投递 | 排队、取队首、记录待投递、提交完整 JSON、发布用户消息。插入时向 Antigravity 追加输入，其他适配器优先排队，保留当前轮次。权限或模型变化时丢弃不完整的输入。重启仅在缺乏提交证据时标记投递结果未知，并等待显式重发 | [acp/session/prompts.rs](../../crates/omtc/src/acp/session/prompts.rs)、[acp/state/prompt_state.rs](../../crates/omtc/src/acp/state/prompt_state.rs)，模型 AcpPromptDelivery 和 AcpSteering |
| 快照与终端解析器 | 请求 → 生成 → BEGIN/CHUNK/END 或 ABORT；终端转义解析、工作区保存和恢复各自有状态 | [snapshot_v2_emitter.rs](../../crates/omtc-lib/src/snapshot_v2_emitter.rs)、[snapshot_v2_tracker.rs](../../crates/omtc-lib/src/snapshot_v2_tracker.rs)、[last_page.rs](../../crates/omtc-lib/src/last_page.rs) |
| 文件分块与终止 | 打开 → 逐块处理 → 校验与最终落盘；取消/断线/超时/磁盘错误 → 清理。原位编辑和普通上传分别处理 | [file_transfer.rs](../../crates/omtc-lib/src/file_transfer.rs)、[file_ops.rs](../../crates/omtc-lib/src/file_ops.rs)。模型 `UploadCommit` 仅覆盖普通上传 |
| DERP 节点订阅 | TXT 解析 → 按握手地址订阅 → 刷新保留或撤销 → 重新添加 | [derp.rs](../../crates/omt-p2p/src/derp.rs)。模型 `DerpSubscription` 检查大小写不同的路径独立，旧任务退出后才重新订阅 |
| DERP 节点拨号 | 配置与 TXT 并行就绪 → 按配置顺序选已就绪节点 → 首次错峰窗口结束时跳过未返回的 TXT → 建连或取消 | [derp.rs](../../crates/omt-p2p/src/derp.rs)。模型 `NativeDial` 检查首个节点的优先级、TXT 阻塞和取消 |
| QUIC、路径选择、P2P 数据面 | STUN/地址准备 → 检测 → QUIC 建立、退中继或者失败；保持、重试和关闭释放通道 | [omt-p2p](../../crates/omt-p2p/src/)、[p2p.rs](../../crates/omtc-lib/src/p2p.rs)、[omtn_p2p_host.rs](../../crates/omtn_p2p_host.rs) |
| Peer 协议与历史 | 发现 → 认证配对 → 建立、发送、接收或拒绝；断线结束、重试、历史记录和解除配对 | [omt-peer](../../crates/omt-peer/src/)、[omtn_peer.rs](../../crates/omtn_peer.rs)、[handler_peers.rs](../../crates/omts/src/handler_peers.rs)、[peers.js](../../web/src/js/peers.js) |
| 公共协议与升级信息 | 帧分类、编解码；签名目录验签 → 版本资格判定；签名密钥切换有先后关系 | [omt-common](../../crates/omt-common/src/)、[metainfo_upgrade.rs](../../crates/omtc-lib/src/metainfo_upgrade.rs)。规范输入与实现状态机要结合两端核查 |

## omta

| 谁持有状态 | 命令或事件与转换 | 约束和源码入口 |
| --- | --- | --- |
| 新建会话 | 浏览目录后使用设备返回的实际路径，失败时保留上次成功的选择。已离开目录浏览或已开始新请求时忽略旧响应 | [dialog.js](../../web/src/js/dialog.js)，模型 SessionDirectory |
| 启动、偏好、登录 | 初始化 → 服务端地址与登录态恢复 → 登录、重试或准备完成；修改地址 → 取消旧检查；切换服务端或注销 → 旧凭据、登录信息和 421 重试失效（LoginScope）；设置页按页面版本更新 | [app.js](../../web/src/js/app.js)、[settings.js](../../web/src/js/settings.js)、[onboarding.html](../../web/src/onboarding.html)、[oauth-callback.html](../../web/src/oauth-callback.html) |
| 安全解锁、信任与授权 | 未解锁 → 解锁/锁回；未知设备 → 人工确认 → 信任；钥匙、密码、身份替换或撤回 → 旧决策失效 | [identity_keys.js](../../web/src/js/identity_keys.js)、[trust.js](../../web/src/js/trust.js)、[tofu_prompt.js](../../web/src/js/tofu_prompt.js)、[trusted.js](../../web/src/js/trusted.js) |
| 会话待处理与分组 | 会话立即展示最新意图，每字段按顺序提交。撤销写回操作前显示的值，旧快照保留重叠期间已确认的字段，删除及账号失效清除队列 | [sessions.js](../../web/src/js/sessions.js)，模型 SessionMetadata |
| 会话列表、创建、重命名、结束 | 选择设备 → 创建/加入 → attach；重命名、mark、working 和 done 更新各自的资料；删除/设备失联 → 更新列表与活动对象 | [sessions.js](../../web/src/js/sessions.js)、[devices.js](../../web/src/js/devices.js)、[rename_intent.js](../../web/src/js/rename_intent.js)、[sidebar.js](../../web/src/js/sidebar.js) |
| 终端 WebSocket 与会话观察者 | attach → 加密握手 → 渲染可用；断开 → 回退/重连 → replay 或 snapshot → 交互；终止 → 清理 | [terminal.js](../../web/src/js/terminal.js)、[terminal_runtime.js](../../web/src/js/terminal_runtime.js)、[tauri_ws.js](../../web/src/js/tauri_ws.js)、[stall_detector.js](../../web/src/js/stall_detector.js)。模型 `ObserverRecovery` |
| 终端加密收帧 | 安装密钥 → 校验序号 → 解密 → 核对归属并提交序号；重连沿用密钥时保留序号 | [e2e.js](../../web/src/js/e2e.js)、[terminal.js](../../web/src/js/terminal.js)、[p2p.js](../../web/src/js/p2p.js)。模型 `E2eReceive` 检查异步解密晚于连接或密钥更换 |
| 网络迁移与 P2P 恢复 | 网络变更 → 发探测 → 判定继续使用或推进重连；grant → 直连激活；失败 → 降级中继、恢复连续流；目标离线 → 保留中继并等待同节点恢复或迁移。模型 `NetworkRecovery` | [relay_path_probe.js](../../web/src/js/relay_path_probe.js)、[p2p.js](../../web/src/js/p2p.js)、[p2p_downlink.js](../../web/src/js/p2p_downlink.js)、[network_diagnostics.js](../../web/src/js/network_diagnostics.js) |
| 快照、渲染、冻结与选区 | 请求 → 缓冲/解码 → 提交图像 → 增量渲染；冻结/可恢复尺寸/选区拖动/滚动各自改变渲染调度 | [snapshot_v2_client.js](../../web/src/js/snapshot_v2_client.js)、[terminal_snapshot_replay.js](../../web/src/js/terminal_snapshot_replay.js)、[terminal_render_scheduler.js](../../web/src/js/terminal_render_scheduler.js)、[terminal_selection_text.js](../../web/src/js/terminal_selection_text.js) |
| 普通视图、分屏、浮窗与布局 | 新建/恢复/切换 → 放置会话 → 移动、调整大小、临时放大、最小化或 detach；格不足 → 重新排布；单连接模式释放后再启用目标 | [split_view.js](../../web/src/js/split_view.js)、[dialog.js](../../web/src/js/dialog.js)、[files_panel.js](../../web/src/js/files_panel.js)。模型 `SplitLayout` 检查单视图占位 |
| Files 文件浏览与编辑 | 打开 → 加载列表或文件；导航/外部 CWD → 目录版本前进；新建、删除、改名、保存 → 确认、发送、回包、完成或重试 | [files.js](../../web/src/js/files.js)。模型 `FilesCreate` 检查创建的发起目录与迟到回复 |
| 粘贴和下载队列 | 粘贴 → 选文件和目录 → 连接检查或恢复 → 上传/取消；下载 → 选保存位置 → 写入 → 保存、预览或清理 | [paste_file.js](../../web/src/js/paste_file.js)、[files.js](../../web/src/js/files.js)、[downloads.js](../../web/src/js/downloads.js) |
| 键盘、事件、输入法 | 折叠/展开/浮动/系统键盘 → 焦点变化；长按、修饰键、候选、片段、剪贴板各有进入/提交/取消；格局改变影响键盘尺寸和定位 | [soft_keyboard.js](../../web/src/js/soft_keyboard.js)、[keyboard.js](../../web/src/js/keyboard.js)、[kb_pinyin.js](../../web/src/js/kb_pinyin.js)、[gestures.js](../../web/src/js/gestures.js)、[modal_keyboard_avoid.js](../../web/src/js/modal_keyboard_avoid.js) |
| Agent 对话、工具和权限 | 发送 → 流式回复 → 工具授权与执行 → 继续或结束；暂停、停止、限额、保存失败 → 挂起。工具许可和持久化前后顺序分别约束 | [agent/core.js](../../web/src/js/agent/core.js)、[agent_panel.js](../../web/src/js/agent_panel.js)、[agent/store.js](../../web/src/js/agent/store.js)、[agent/perm.js](../../web/src/js/agent/perm.js)、[agent/mcp.js](../../web/src/js/agent/mcp.js)。模型 `AgentGoal` |
| 偏好导入、镜像、设置和账单 | 镜像验证 → 原生确认 → 本地保存；备份导入 → 校验和恢复；支付 → 挂起、成功、取消、恢复购买，旧事件按代际过滤 | [settings.js](../../web/src/js/settings.js)、[downloads.js](../../web/src/js/downloads.js)、[backup.js](../../web/src/js/backup.js) |

## omtn、更新器、镜像与发布

| 谁持有状态 | 命令或事件与转换 | 约束和源码入口 |
| --- | --- | --- |
| 原生生命周期与多窗口 | 启动 → 加载或回退 → ready；各窗口视图切换、重新加载、关闭；前后台、系统恢复、网络变化 → 发通知 | [omtn-desktop](../../crates/omtn-desktop/src/main.rs)、[omtn-android](../../crates/omtn-android/src/lib.rs)、[MainActivity.kt](../../crates/omtn-android/gen/android/app/src/main/java/com/ohmyterm/mobile/MainActivity.kt)、[omtn_network_path.rs](../../crates/omtn_network_path.rs) |
| Profile、壳设置与密钥存储 | profile 选择、创建、编辑、删除、迁移 → 返回选中态；解密失败、导入/覆盖、确认与恢复走各自分支 | [omtn_profiles.rs](../../crates/omtn_profiles.rs)、[identity_registry.rs](../../crates/identity_registry.rs)、[identity_keystore.rs](../../crates/omtn-android/src/identity_keystore.rs)、[omtn-desktop shell_config.rs](../../crates/omtn-desktop/src/shell_config.rs) |
| 移动端本机 profile 连接 | 读取配置 → 登记连接 → 握手。移除配置时取消对应的现有连接和待完成握手 | [ws_proxy.rs](../../crates/omtn-android/src/ws_proxy.rs) 与两个移除入口共用准入锁。模型 `LocalProfileAdmission` |
| Native OAuth、确认和凭证提示 | 发起回跳监听 → 回调匹配或超时；打开原生确认 → 输入并确认、取消或窗口消失 → 结束请求 | [oauth_session.rs](../../crates/omtn-android/src/oauth_session.rs)、[OAuthReturn.kt](../../crates/omtn-android/gen/android/app/src/main/java/com/ohmyterm/mobile/OAuthReturn.kt)、[omtn-confirm.rs](../../crates/omtn-confirm.rs)、[omtn-confirm-dialog.rs](../../crates/omtn-confirm-dialog.rs) |
| 原生文件、剪贴板、SSH 和代理 | 创建保存句柄/工作任务 → 写入、提交或取消；确认 SSH host key → 连接、传输、安装、失败恢复；代理连接 → 建立、关闭、重配 | [save_file.rs](../../crates/omtn-desktop/src/save_file.rs)、[downloads_sink.rs](../../crates/omtn-android/src/downloads_sink.rs)、[ssh_install](../../crates/omtn-desktop/src/ssh_install/)、[ws_proxy_driver.rs](../../crates/ws_proxy_driver.rs)、[ws_proxy_pending.rs](../../crates/ws_proxy_pending.rs)（直连与 DERP 竞争、注册和握手顺序、撤销及写入中断见 `NativeDial`）、[omtn-clipboard-access.rs](../../crates/omtn-clipboard-access.rs) |
| 原生 Agent 任务 | 开启 HTTP 或命令工具 → 流式结果 → 正常完成、取消或超时。连接探测经过来源绑定密钥检查、授权确认、事件监听注册与仅响应头探测；取消早于监听注册返回时立即解除监听并不再发起原生请求 | [omtn_agent.rs](../../crates/omtn_agent.rs)、[agent.rs](../../crates/omtn-desktop/src/agent.rs)、[agent.rs](../../crates/omtn-android/src/agent.rs)、[provider.js](../../web/src/js/agent/provider.js)、[agent_panel.js](../../web/src/js/agent_panel.js)。模型 `OsanNativeProbe` |
| 原生支付和 crash guard | 购买 → 等待商店结果 → 验证、恢复、告知失败；连续冷启动崩溃累计 → 恢复路径 → 运行健康后复位 | [billing.rs](../../crates/omtn-android/src/billing.rs)、[CrashGuard.kt](../../crates/omtn-android/gen/android/app/src/main/java/com/ohmyterm/mobile/CrashGuard.kt) |
| OTA 激活与健康 | 下载验签 → UpdateReady → Swapping → HealthCheck → Active 或 RolledBack。中断通过持久化状态、目录和待处理签名共同恢复；过期 WebView 的 ready 不能给新一轮作证 | [omta-updater](../../crates/omta-updater/src/lib.rs)、[state.rs](../../crates/omta-updater/src/state.rs)、[store.rs](../../crates/omta-updater/src/store.rs)、[omtn_shell.rs](../../crates/omtn_shell.rs)。三个 OTA 模型覆盖各自的崩溃窗口 |
| 发布与部署 | 选候选 → 构建 → 签名 → 验收 → 导入/发布渠道 → 部署与回退。多渠道可独立成功或停在草稿 | 独立 release 仓 `Makefile`、`scripts/release`、`scripts/dev` 和 `docs/contracts`。这里只记录边界 |

还需要逐项建模的组合包括跨窗与跨 profile 并发、共享连接的队列回压、代理和直连同时故障、观察者回放明细、OS 调度与休眠、所有 WebView 回调顺序、服务端与设备的故障恢复组合。清单会随源码演进，静态索引只能发现声明中的入口，异步写入者、外部回调和业务约束仍需在相应模块里核对。

### Agent MCP 启停

[AgentMcpPause](models/AgentMcpPause.tla) 对应 [server_action](../../crates/omtc/src/agent_resources.rs)。限单个无原生开关的服务、串行写入和原子替换。停用先保存副本，启用先恢复配置，任一步中断后至少有一份可用。原配置优先。显式删除和外部编辑不在模型内。

### 移动端后台连接

[MobileRest](models/MobileRest.tla) 对应 app.js 的 _mobileTransition。模拟四次切换和任意顺序的延迟回调。回到前台后，旧的定时器或传输完成事件不能断开当前连接。未建模系统杀进程、网络传输及系统通知。
