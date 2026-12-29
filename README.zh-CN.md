# oh-my-term

用手机或电脑上的应用连接自己的终端。命令和编码助手在被连接的机器上运行。关掉应用或切换网络后，重新打开同一个会话就能接着用。终端内容采用端到端加密。

[English](README.md) · [安装与首次连接](https://ohmyterm.com/getting-started.html) · [使用 Agent 会话](https://ohmyterm.com/docs/omtn.html#omtn-agent) · [报告安全问题](SECURITY.md)

## 先选一种连接方式

| 使用场景 | 从哪里开始 |
|---|---|
| 手机和电脑在同一局域网或 VPN | 在电脑上运行 [omtc](docs/deploy-omtc.md)，在手机应用里添加直连设备。无需注册账号。 |
| 两端不在同一网络 | 未注册设备可按[组网说明](docs/deploy-omtc.md#跨网络访问)配置 DERP 节点。已注册设备切换到独立模式会注销原注册。公共节点只帮两端建立直连。需要持续转发时，请[自建中继](docs/deploy-omts-single-node.md#只需要中继)。 |
| 需要登录或共享设备列表 | 在内网或 VPN 内[部署 omts](docs/deploy-omts-single-node.md#部署账号服务)。需要逐节点升级时再看[双节点部署](docs/deploy-omts-cluster.md)。 |

## 在局域网里试一次

在被连接的电脑上安装 Rust stable、C 编译工具、CMake 和 `protoc`，然后在仓库根目录执行以下命令。已有 omtc 时可以跳过编译，直接使用安装好的命令。

以下示例适用于全新、未注册的设备，使用设备密码。已有账号注册时，先看[保留注册的直连方式](docs/deploy-omtc.md#保存连接方式)，不要直接执行这组命令。如需用应用公钥连接，请在启动前按[公钥授权步骤](docs/deploy-omtc.md#2-选择谁能连接再启动服务)操作。

```bash
cargo build --locked --release -p omtc
./target/release/omtc init --bootstrap-only
./target/release/omtc passwd && ./target/release/omtc start --direct
```

1. 记下初始化时显示的 `Device Fingerprint`。保持第一个终端运行，另开一个终端执行 `./target/release/omtc tofu` 查看连接信息。
2. 在手机或桌面应用里添加直连设备，用刚才设置的设备密码登录。
3. 首次连接时核对设备指纹。打开终端，运行 `pwd`，确认显示的是目标机器上的目录。

如果连不上，先看 `./target/release/omtc status`，确认进程正在运行，再用 `./target/release/omtc tofu` 核对实际监听端口。默认从 4222 开始尝试，端口被占用时会顺延到 4242。

## 模块命名与仓库结构

项目核心模块统一以 `omt`（Oh My Term）加单个字母后缀命名，分别对应不同职责：

| 模块 | 命名含义 | 源码 | 发布仓 | 作用 |
|---|---|---|---|---|
| `omts` | **S**erver（服务端） | [服务](crates/omts) · [MySQL 存储](crates/omts-storage) | [release-omts](https://github.com/oh-my-term/release-omts/releases) | 负责账号登录、设备注册发现和加密流量中继，也可单独部署为纯中继 / DERP 节点 |
| `omtc` | **C**lient（设备端） | [命令行](crates/omtc) · [终端运行时](crates/omtc-lib) · [启动器](crates/omtc-launcher) | [release-omtc](https://github.com/oh-my-term/release-omtc/releases) | 安装在被连接机器上，负责托管并保活终端（PTY）与编码助手（ACP）会话 |
| `omtn` | **N**ative（原生客户端） | [桌面](crates/omtn-desktop) · [移动端](crates/omtn-android) | [release-omtn](https://github.com/oh-my-term/release-omtn/releases) | 桌面端（macOS/Windows/Linux）和移动端（iOS/Android）原生外壳，提供直连/P2P 传输、本地密钥库，并负责验签加载 `omta` |
| `omta` | **A**ssets（界面资源包） | [界面源码](web) · [更新器](crates/omta-updater) | [release-omta](https://github.com/oh-my-term/release-omta/releases) | 桌面和移动应用共用的 Ed25519 签名界面包（终端、Agent 对话、软键盘、文件管理、Osan 等），支持独立热更新 |
| `omtd` | **D**istribution（发布分发通道） | [发布脚本](scripts/release) · [nginx 模板](deploy/nginx) | [GitHub](https://github.com/oh-my-term) · [Gitee](https://gitee.com/oh-my-term) | 签名发布产物集合与下载镜像（含 `metainfo.json`、`omta-update.json`、各平台 `omtc`/`omtn` 安装包与安装脚本），承载于 GitHub Releases、Gitee 或内网自建镜像 |
| 共享代码 | — | [协议](proto/omt_v3.proto) · [通用类型](crates/omt-common) · [P2P](crates/omt-p2p) · [设备互联](crates/omt-peer) · [密码认证](crates/omt-pake-wasm) | — | 两端协商连接、验证身份并交换端到端加密数据 |

## 使用编码助手参与开发

让编码助手先读 [AGENTS.md](AGENTS.md)。其中有源码布局、各类改动对应的检查，以及[打包与发布](.agents/skills/deploy/SKILL.md)、[自建 omts](.agents/skills/omts-deploy/SKILL.md)、[集成测试](.agents/skills/e2e-test/SKILL.md)和[远程诊断](.agents/skills/remote-debug/SKILL.md)四个技能的入口。

[全部文档](docs/README.md) · [构建和测试](docs/build.md) · [移动端构建](docs/packaging.md) · [贡献指南](CONTRIBUTING.md) · [MITNC-1.1 (MIT + No Capture) 许可证](LICENSE)

项目与 Oh My Zsh 等其他 `oh-my-*` 项目没有隶属关系。
