# 在目标机器上安装 omtc

omtc 在目标机器上运行终端和编码助手。请用准备运行这些任务的系统用户安装和启动它。手机或电脑上的原生应用可以直接连接，无需账号。需要集中管理设备时，再[部署 omts](deploy-omts-single-node.md)。

## 第一次直连

如果想用现成安装包，在应用中选「添加设备 → 直连 → 未安装 omtc」，按[安装向导](https://ohmyterm.com/getting-started.html#pair)操作。安装结束后，按屏幕提示启动 omtc，保留该终端，再查看第 3 步。

向导会把应用公钥写入目标用户的 `~/.ssh/authorized_keys`。如果 SSH 服务接受这个文件中的公钥，该密钥也能用于 SSH 登录。只想授权 omtc 时，按下面的手动安装步骤使用专用授权文件。

### 1. 安装并初始化

以下命令适用于 Linux 或 macOS 的 Bash。首次手动安装时，在[准备好构建环境](build.md)的仓库根目录执行。已经安装好 omtc 时，从初始化命令开始。

```bash
cargo build --locked --release -p omtc
install -d "$HOME/.local/bin"
install -m 755 target/release/omtc "$HOME/.local/bin/omtc"
export PATH="$HOME/.local/bin:$PATH"
omtc init --bootstrap-only
```

记下 `Device Fingerprint` 显示的 16 位十六进制指纹。`--bootstrap-only` 创建或复用设备身份，不配置签名更新。设备已有配置时，先执行 `omtc mode status` 检查注册状态。

身份文件在 `~/.omt/`。全新身份默认使用 P-384，已有的应用密钥或可沿用的 SSH Ed25519 密钥会继续使用。需要兼容旧客户端时，在**首次初始化**就用 `omtc init --bootstrap-only --identity-algorithm ed25519`。不要为解决连接问题删除或替换身份文件。

### 2. 选择谁能连接，再启动服务

默认直连还会使用公共节点协助建立点对点连接。只想通过 IP 访问时，在首次启动前运行 `omtc tailscale clear-derp --no-restart`。

**使用设备密码**时，在目标机器上执行以下命令，按提示输入两次密码。密码是公钥之外的另一种授权方式，原有的公钥仍然有效。

```bash
omtc passwd && omtc start --direct
```

**使用应用公钥**时，在客户端选「添加设备 → 直连 → 已安装 omtc → 复制公钥」。回到目标机器，运行下面这一组命令，按提示粘贴完整的一行公钥。每台新客户端都需要单独授权。

```bash
(
  set -e
  umask 077
  keys="$HOME/.omt/viewer_keys"
  read -r -p '粘贴本应用的公钥后按回车 ' viewer_key
  printf '%s\n' "$viewer_key" >> "$keys"
  chmod 600 "$keys"
  omtc start --direct --authorized-keys "$keys"
)
```

`--authorized-keys` 接受绝对路径。上述专用文件只给 omtc 读取，避免为了连接终端而授予 SSH 登录权限。上面的命令仅对本次启动生效。再次执行 `start --direct` 时也要带上专用路径，省略时默认读 `~/.ssh/authorized_keys`。如需长期使用，请先按下文[保存连接方式](#保存连接方式)设置好授权文件。如曾启用设备密码，改为仅允许公钥时还要执行 `omtc passwd --clear`。

首次启动会占用当前终端，保持它运行。默认监听 `[::]:4222`，兼顾 IPv4 和 IPv6。端口被占用时逐个尝试，直到 `4242`。只在可信网络允许访问实际使用的 TCP 端口。如需固定地址，在启动命令末尾加 `--listen 192.0.2.10:4322`，把示例 IP 换成目标机器的本地地址。固定端口被占用会报错。

### 3. 添加设备并验证

以相同用户在目标机器另开一个终端。如果刚才手动安装到 `~/.local/bin`，在这个终端也要把它加入 `PATH`。

```bash
export PATH="$HOME/.local/bin:$PATH"
omtc status
omtc tofu
```

1. 确认连接进程正在运行，`omtc tofu` 的输出包含可用地址。在客户端「添加设备 → 直连 → 已安装 omtc」中粘贴输出，点「识别填入」。
2. 选择手机或电脑能访问的地址，点「添加直连设备」。使用完整的 `identity_sha256` 时，客户端自动校验身份。若弹出首次信任提示，核对目标机器上的 `tofu_fingerprint`。指纹不一致时拒绝连接，先检查地址和密钥是否变化。
3. 如果选用了设备密码，按客户端提示输入。新建会话并运行 `whoami`，确认显示目标机器的用户名。断开客户端，再从会话列表打开同一个终端。

连接超时先检查两端是否在同一局域网或 VPN、实际端口和防火墙。手机切到蜂窝网络后往往无法访问局域网地址。提示未授权时，确认运行 omtc 的用户、授权文件路径及公钥是否对应当前客户端。

## 给设备命名并选择目录

在客户端「设备」中右键或长按目标机器，点「重命名」。下次新建会话并选中这台设备时，分组默认填入设备名，列表和当前会话标题会在会话名后显示 `[设备名]`。创建前可以调整分组，已有的会话也会留在原来的分组。

新建终端或 Agent 会话时，可以填写「工作目录」，或点「浏览」在目标机器上找目录。打开目录后，当前路径会填入「工作目录」。点「在此目录创建」直接开始，点「会话设置」返回并保留路径。要放弃刚才的修改，点「恢复原路径」。切换设备后请重新选目录。

## 为 Agent 会话选择模型服务

在目标机器上，用运行 omtc 的同一用户检查助手和模型配置。

```bash
omtc acp agents
omtc llm list
```

`omtc acp agents` 显示助手是否已找到，`ready` 表示可以尝试启动。再用 `omtc llm list` 核对提供商 ID 和默认模型。Claude Code、Codex、Pi 和 OpenCode 可共用 `~/.config/claude-env/` 中已登记的提供商。用 `omtc llm add` 保存的独立配置和 `claude-env` 提供商 ID 相同时，优先使用独立配置。

沿用 `claude-env` 时，在 `providers.json` 的 `providers` 下登记 ID，并在对应的 `settings-<id>.json` 的 `env` 中配置 `ANTHROPIC_BASE_URL` 和凭据。凭据优先读取 `ANTHROPIC_AUTH_TOKEN`，该字段未设置时读取 `ANTHROPIC_API_KEY`。默认模型依次取设置文件顶层的 `model`、`env.ANTHROPIC_MODEL`、登记项的 `default_model`。独立配置的添加参数可查 `omtc help llm`，已有配置可用 `omtc llm update <id> --model <模型ID>` 修改默认模型。

新建 Agent 会话时，选好设备和助手，在「LLM Provider 配置」中选择提供商。选「默认（使用设备本地环境）」时沿用助手自己的登录和配置。Pi 和 OpenCode 要求所选提供商有默认模型。运行后可以打开「模型与上下文」核对模型名，再发一条指令检查是否正常回复。

Pi 创建和恢复会话使用同一个持久目录。优先使用 `--session-dir` 或会话目录环境变量，其次是已授权项目的 `.pi/settings.json`，再其次是用户的 `settings.json`。项目将 `sessionDir` 设为空时，Pi 使用默认的按项目分目录存储。默认信任设置服从项目的已有决定，信任文件无法读取时按未授权状态启动。Pi ACP 的 `--trust-projects` 是显式信任所有项目的开关。

### 迁移 OpenCode 1.x 的工具权限

通过设备模型服务启动 OpenCode 时，`OPENCODE_CONFIG_CONTENT` 保留全局和逐 Agent 的 `permission` 规则。旧式 `tools` 中的 `true` 项按 `false` 处理，条目仍留在原有位置。OpenCode 按合并后的顺序使用最后一条匹配规则，同名键可能沿用旧配置中的位置。

例如，原配置混用了旧规则和 `permission`，`read` 可能被后匹配的通配规则覆盖。

```json
{
  "tools": { "read": true, "r*": false },
  "permission": { "*": "ask", "read": "allow" },
  "agent": { "build": { "permission": { "webfetch": "deny" } } }
}
```

移除冲突的旧 `tools` 项，将通配规则放在具体例外之前，并保留 `build` 自己的拒绝。

```json
{
  "permission": { "*": "ask", "r*": "deny", "read": "allow" },
  "agent": { "build": { "permission": { "webfetch": "deny" } } }
}
```

用运行 omtc 的同一用户，在目标项目目录执行 `opencode debug agent build` 检查合并后的规则。项目和用户的其他 OpenCode 配置也会参与合并。然后通过设备新建会话，核对实际权限。

[客户端会话指南](https://ohmyterm.com/docs/omtn.html#omtn-agent) · [设备端模型服务与 Codex 接口](https://ohmyterm.com/docs/omtc.html#omtc-llm)

## 保存连接方式

`start --direct` 只指定这次启动的参数。已在运行的服务不会因为再执行一次 `start` 而改配置。`omtc mode` 会保存配置并应用到连接进程，加入 `--no-restart` 可只保存。先用 `omtc mode status` 查看现状。

**已注册的设备切换到独立模式会注销原来的账号注册。** 需要保留注册并增加 IP 直连时用 `omtc mode direct --keep-omts`。旧服务器暂时不可达时，稍后用 `omtc deregister` 重试待处理的注销。

| 用途 | 命令 |
|---|---|
| 保存直连和专用授权文件 | `omtc mode direct --authorized-keys "$HOME/.omt/viewer_keys"` |
| 恢复自动选端口 | `omtc mode direct --default-listen` |
| 通过自建节点组网，同时允许 IP 直连 | `omtc mode tailscale --derp https://relay.example.com --direct` |
| 通过节点组网，关闭 IP 监听 | `omtc mode tailscale --derp https://relay.example.com --no-direct` |
| 启用自启动并检查结果 | `omtc autostart on`，再执行 `omtc autostart status` |

使用专用授权文件时，也要把 `--authorized-keys "$HOME/.omt/viewer_keys"` 写入首次保存的模式。配置保存后直接运行 `omtc start` 即可。Linux 使用当前用户的 crontab，macOS 使用 launchd，Windows 使用任务计划程序。

### 跨网络访问

默认公共节点 `txt://stun.ohmyterm.com` 只帮助双方建立点对点连接。如果网络限制导致直连失败，可使用 VPN 或[自建能转发流量的 DERP 节点](deploy-omts-single-node.md)。两端无需安装 Tailscale。更改节点后再运行 `omtc tofu`，把新的节点地址和节点公钥一起填入客户端。

`--derp` 可接收逗号分隔的多个地址，也可用 `txt://relay.example.com` 从 DNS TXT 记录获取列表。使用自签名的 IP-DERP 节点时，先经可信渠道核对证书的 SHA-256 指纹，再设置 `DERP_CERT_SHA256` 并运行以下命令。

```bash
omtc mode tailscale --derp https://192.0.2.10:3443 --ip-derp \
  --cert-sha256 "$DERP_CERT_SHA256" --stun-port 3478
```

如需单独指定协助发现公网地址的 STUN 服务，可将 `OMTC_STUN_DOMAIN` 设为发布 TXT 记录的域名，例如 `stun.example.com`。记录内容可用 `192.0.2.10:3478` 或 `omt-stun-v1=[2001:db8::10]:3478`。环境变量优先于 `~/.omt/client.conf` 中的 `stun_domain`。

### 注册到账号服务器

在应用中登录团队提供的地址，例如 `https://omt.example.com/omt`。点「添加设备 → 账号」，选择目标账号，在目标机器运行向导生成的一次性命令。令牌过期时重新生成，避免把完整命令发到聊天或工单里。

已有一次性**注册令牌**时，也可以用 `omtc register --stdin-creds` 从标准输入读取一行 JSON。检查服务器地址和路径前缀后再提交，这种方式跳过交互确认。示例如下，实际令牌由受信任的凭据管理工具提供。

```json
{"name":"lab-pc","server_url":"https://omt.example.com/omt","reg_token":"REPLACE_WITH_ONE_TIME_REGISTRATION_TOKEN"}
```

已注册设备用 `omtc start --device-relay` 启动账号中继。要长期使用，可执行 `omtc mode omts --device-relay`。首次切换时，设备端会接管会话目录。如提示无法交接，请检查服务器版本、网络和已有会话，避免强制切换导致任务丢失。

## 注册成功但设备一直离线

注册和升级使用 HTTP，设备在线还需要到账号服务器的 WebSocket 连接。检查反向代理是否允许连接升级。在已注册的设备上运行 `omtc proxy status` 检查代理设置。

| 命令 | WebSocket 连接方式 |
|---|---|
| `omtc proxy follow` | 默认跟随 `OMTC_WS_PROXY`，未设置时直连 |
| `omtc proxy none` | 忽略代理，直接连接 |
| `omtc proxy system` | 根据 `https_proxy` 或 `all_proxy` 选择代理 |
| `omtc proxy custom http://proxy.example.com:3128` | 固定代理，也支持 `socks5://` 和 `socks5h://` |

设置保存到 `~/.omt/client.conf`。让启动进程取得所需的环境变量，再用 `omtc takeover` 重新连接。代理地址解析失败会报错，请检查格式和端口。

## 给内置 ACP Agent 设置代理

从系统服务、cron 或设备页面重启后，omtc 可能拿不到交互式终端里的代理变量。可以在运行 omtc 的用户目录下编辑 `~/.omt/acp-agents.json`，为 Codex 单独设置代理，保留自动查找命令和启动参数的能力。

```json
{
  "builtin_env": {
    "codex": {
      "http_proxy": "http://proxy.example.com:3128",
      "https_proxy": "http://proxy.example.com:3128",
      "no_proxy": "localhost,127.0.0.1,::1"
    }
  }
}
```

需要正在运行的 holder 版本达到 2.1.4。用 `omtc status` 查看版本。每次启动或唤醒 Agent 进程时都会重新读取配置，已运行的进程保持原环境。`omtc proxy` 单独控制设备的 WebSocket 连接。

已有自定义 Agent 数组时，把原数组放到同级的 `agents` 字段。同名自定义命令只使用自己的 `env`。限制配置文件的访问权限，`omtc acp agents --json` 的本地输出包含环境变量，请勿公开。

## 会话与升级

- `omtc ls` 查看本机会话。`omtc attach` 选择并接入，依次按 `Ctrl+A` 和 `D` 退出查看。`max_alive_sessions` 默认限制为 64 个会话，设为 0 表示不限。
- `omtc takeover` 只替换连接进程，保留管理终端的会话进程。`omtc stop` 和 `omtc restart` 会结束所有会话，先保存工作。
- 在 macOS 上，用启动时的用户和相同的 `HOME`、`OMT_DIR` 运行 `omtc stop` 或 `omtc restart`。`-y` 只跳过交互确认。升级替换程序后，仍可停止原有进程。若系统缺少按进程身份发信号的接口，或无法确认进程归属，命令会保留相关进程和记录。先运行 `omtc status` 核对状态，必要时在“活动监视器”中核对程序路径和用户后手动退出对应进程，再重试。
- `omtc upgrade` 使用 `~/.omt/client.conf` 中的 `release_pubkey_b64` 验证发布签名，并核对二进制的 SHA-256。仅执行过 `init --bootstrap-only` 时，先从可信发布方获取公钥，用 `omtc init --release-pubkey "$RELEASE_PUBKEY_B64"` 保存，或继续自行构建。
- 指定升级源的优先级为 `--release-host`、`SC_RELEASE_HOST`、配置文件中的 `release_host`。前两项临时覆盖。自建源可用 `omtc init --release-pubkey "$RELEASE_PUBKEY_B64" --release-host https://downloads.example.com/omtc` 保存。发布端将 `metainfo.json`、对应版本的二进制及签名清单放在同一目录。`server_url_cache` 保存账号服务器地址，请勿用它切换升级源。
- 未指定升级源时默认并行检查 GitHub、Gitee 和 gh-proxy。全部失败且存在账号服务器地址时，再尝试该地址下的 `metainfo.json` 和 `dist/`。验签失败先核对来源及发布公钥，勿跳过校验。
- 签名清单中的 `next_pubkey` 可用于轮换发布公钥。只有准备好可信安装程序、确实需要手动更换公钥时才使用 `omtc re-register`。它会清除已保存的发布公钥，保留设备注册。重新配置公钥前无法自升级。
- 升级后用 `omtc status` 核对运行版本。连接进程先切到新版，已有终端和 Agent 继续由原进程托管。如果托管版本也有更新，等所有终端和 Agent 结束、待处理请求完成后，新版会自动接管。常驻会话会推迟切换。
- 从托管版本 2.1.0–2.1.4 首次升级时，还需要断开所有查看连接，等待旧进程空闲至少 5 分钟。需要立即切换时，可在保存工作后运行 `omtc restart`，或升级时指定 `--restart-holder`。两种操作都会结束会话。

## 卸载

先保存工作，检查 `~/.omt/` 中是否有需要保留的文件。`omtc uninstall` 会移除自启动和相关钩子，尝试注销设备，停止进程并删除本地配置和设备身份。服务器不可达时，登录账号检查是否还需手动移除设备。卸载不会撤销安装向导写入 `~/.ssh/authorized_keys` 的公钥。确认其他登录方式仍可用后，按公钥内容核对并仅移除不再需要的条目。手动放在 `~/.omt/` 外的程序和授权文件需另行处理。
