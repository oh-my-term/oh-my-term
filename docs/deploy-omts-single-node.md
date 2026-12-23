# 在一台 Linux 主机上部署 omts

如果手机能通过局域网或 VPN 访问目标机器，直接[安装 omtc](deploy-omtc.md)即可。需要服务器时，先确定用途。

| 目标 | 部署方式 |
|---|---|
| 协助两端建立直连，或在直连失败后转发流量 | 运行独立 DERP 节点，无需账号和数据库 |
| 提供账号登录和设备管理 | 运行账号服务，使用 MySQL 持久化数据，在内网、VPN 或受控网关后提供 HTTPS |
| 逐个重启服务进程，减少升级影响 | 先完成单机账号部署和登录验证，再[切换到双节点](deploy-omts-cluster.md) |

以下示例从[源码构建](build.md)得到 `target/release/omts`。用自己的域名替换 `example.com` 下的示例地址。两种部署是独立方案。

## 只需要中继

DERP 协助两端建立连接，必要时也能转发加密流量。STUN 用 UDP 帮助双方发现自己的公网地址。官方 `txt://stun.ohmyterm.com` 节点只支持建立直连，不持续转发终端流量。

下面的示例在本机 `6446` 端口运行独立中继。**先用防火墙或 VPN 限制访问来源**，只让受信任的设备连接 HTTPS 和 UDP `3478`。`public` 允许所有能访问此节点的人使用中继。若只需帮助建立直连，加 `--derp-no-relay`。

```bash
./target/release/omts --derp-only --derp-policy public \
  --listen 127.0.0.1:6446 --trust-proxy \
  --stun-listen 0.0.0.0:3478 --stun-public-addr relay.example.com:3478
```

保持进程运行，从另一个终端执行 `curl -fsS http://127.0.0.1:6446/healthz`，应返回 `ok`。将下列配置放入 `relay.example.com` 的 HTTPS `server` 中。UDP 直接到达 STUN 监听端口，不能通过这段 HTTP 代理。

```nginx
location /derp {
    proxy_pass http://127.0.0.1:6446;
    proxy_http_version 1.1;
    proxy_set_header Host $host;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_read_timeout 3600s;
}
```

执行 `sudo nginx -t && sudo nginx -s reload`，用 `curl -fsS https://relay.example.com/derp/probe` 检查 `mode` 是否为 `relay` 或预期的 `punch_only`。在已初始化且未注册账号的目标机器运行 `omtc mode tailscale --derp https://relay.example.com --direct`，用 `omtc tofu` 将节点信息导入客户端。打开会话，切换到另一条允许访问中继的网络，再尝试重连。

- 多个节点可用逗号分隔，也可为 `relay.example.com` 发布 TXT 记录 `v=omt-derp1; urls=https://a.example.com,https://b.example.com; stun=3478`，两端填写 `txt://relay.example.com`。
- 独立模式未指定策略和令牌时默认公开。需要共享令牌时，使用 `--derp-policy token`，由服务管理器通过 `OMT_DERP_TOKEN` 注入随机密钥。不要把令牌写进命令行、下载地址或日志。独立节点不支持 `account` 策略。
- 令牌模式要求两端都能向该来源提交令牌。omtc 仅向注册的账号服务或经它发现的节点发送令牌，手填独立 `--derp` 地址时不会自动携带。原生客户端从 `~/.config/oh-my-term/derp-tokens.json` 按来源读取令牌。独立直连请优先采用上面的网络访问限制。

### 只允许指定设备通过公共节点中继

在 `--derp-only --derp-policy public --derp-no-relay` 下追加
`--derp-relay-allowlist /etc/omt-relay/nodes`。每行填写设备 `omtc tofu`
输出的 DERP 公钥 `node_key` 和每秒字节数，用空格分隔。
例如 `nodekey:<64 位十六进制公钥> 2097152` 表示该设备在本节点双向合计
2 MiB/s，允许突发一秒的流量。最低速率为 65536 字节/秒。不要填写设备指纹或私钥。

任一端为名单内设备时可以中继 OMTD 流量，终端访问仍需设备授权。
两端都在名单内时同时计入两端限额。其他设备之间仍然只能打洞，
`/derp/probe` 继续返回 `punch_only`。每个节点独立配置和计量。

容器请只读挂载整个配置目录，以便在宿主机原子替换文件。服务每两秒重读一次，
空文件、读取失败、重复公钥或任何无效行都会关闭全部中继例外。
移除设备后，新旧连接都受原打洞限制。日志每 30 秒报告公钥前缀、在线状态、
速率上限和累计收发字节数，重启或移除条目后计数清零。

## 部署账号服务

准备一台运行 Docker Compose v2、nginx、OpenSSL 和 curl 的 Linux 主机。示例使用主机网络，nginx 接收 HTTPS，omts 监听 `127.0.0.1:6444`，MySQL 监听 `127.0.0.1:3306`。先确认两个本地端口空闲。使用与容器内 Debian bookworm 兼容的 Linux 二进制。

### 1. 准备目录和配置

在部署主机上的仓库根目录，用有权管理部署目录及 Docker 的用户执行。以下命令用于首次安装。已有实例请看升级步骤，保留原来的数据库和密钥。

```bash
sudo install -d -m 700 -o "$(id -u)" -g "$(id -g)" /opt/omt
install -d /opt/omt/bin
sudo install -d -m 700 -o 65532 -g 65532 /opt/omt/data
install -m 755 target/release/omts /opt/omt/bin/omts
cp deploy/docker-compose.prod.yml.example /opt/omt/docker-compose.yml
cp deploy/docker-compose.mysql.yml /opt/omt/
```

在 Bash 中生成仅当前用户可读的 `.env`。先把 `https://omt.example.com` 改成提供服务的 HTTPS 地址，路径前缀单独写入 `OMT_ENV_URL_PREFIX`。已有 `.env` 时这段命令会拒绝覆盖。

```bash
(
  set -euo pipefail
  set -C
  umask 077
  db_password=$(openssl rand -hex 32)
  root_password=$(openssl rand -hex 32)
  reg_token=$(openssl rand -hex 32)
  jwt_secret=$(openssl rand -hex 32)
  crypto_secret=$(openssl rand -hex 32)
  cat > /opt/omt/.env <<EOF
SC_MYSQL_ROOT_PASSWORD=$root_password
SC_MYSQL_PASSWORD=$db_password
SC_DB_URL=mysql://omts:$db_password@127.0.0.1:3306/omts
SC_REG_TOKEN=$reg_token
SC_JWT_SECRET=$jwt_secret
SC_CRYPTO_SECRET=$crypto_secret
OMT_ENV_SERVER_URL=https://omt.example.com
OMT_ENV_URL_PREFIX=/omt
EOF
)
```

- 备份数据库和 `.env`，分开保管。重新生成 `SC_CRYPTO_SECRET` 可能导致已有加密数据无法解密。MySQL 密码只在空数据目录初始化时生效，已有数据库应先在库内修改密码并同步连接串。
- `SC_REG_TOKEN` 是 Compose 模板要求的服务配置。用户在「添加设备」里领取自己的短期令牌，不要把这个值发给用户。
- Compose 只传递模板明确列出的配置，宿主机环境里的同名变量会影响取值。Docker 管理员可以查看容器环境。模板固定启用 `OMT_TRUST_PROXY`，并以用户 `65532` 运行 omts。

### 2. 启动并检查

```bash
cd /opt/omt
docker compose -f docker-compose.mysql.yml up -d --wait
docker compose up -d
docker compose ps
timeout 75 bash -c 'until curl -fsS --max-time 3 http://127.0.0.1:6444/healthz; do sleep 1; done'
curl -fsS http://127.0.0.1:6444/api/v1/version
```

MySQL 使用独立的 Compose 项目 `omts-mysql`，数据保存在 `mysql-data/`。请勿与同机测试实例共用该项目。omts 启动时创建表并执行迁移。`/healthz` 只表示进程能响应请求，最后还要验证登录和终端连接。

首次启动若尚未监听，用 `docker compose logs --tail 80 omts` 查看进度。如果反复退出，检查 `data/` 是否能被用户 `65532` 写入，核对 `SC_DB_URL` 和数据库账号，再检查端口占用与 glibc 版本。

### 3. 配置 nginx 和页面

把 [nginx 单机模板](../deploy/nginx/omts-single.conf.example)放进 nginx 的 `http` 作用域。修改域名、TLS 证书路径和允许的应用来源。示例对外地址为 `https://omt.example.com/omt`，nginx 转发前会去掉 `/omt`。修改前缀时同步修改 `.env` 和模板中的每个 `location`、`rewrite`，正则里的点号等特殊字符需要转义。

保留 WebSocket 的 `Upgrade` 头，以及 `proxy_set_header X-Real-IP $remote_addr;`。代理必须覆盖来访者提交的同名头。上游还有负载均衡时，仅对可信上游地址段配置 `set_real_ip_from` 和 `real_ip_header`。地址会影响登录限流、OAuth 校验与指标访问。保留安装令牌、远程调试路径的 `access_log off`，同时检查上游代理的日志设置。

如需系统浏览器登录，请先在仓库根目录运行 `make check`，再用 `sudo install -D -m 644 web/static/oauth-callback.html /srv/omt/oauth-callback.html` 安装授权返回页。此页只处理登录结果。

验证代理配置和服务版本。

```bash
sudo nginx -t && sudo nginx -s reload
curl -fsS https://omt.example.com/omt/api/v1/version
```

首次初始化空库后，在部署主机执行 `sudo cat /opt/omt/data/bootstrap-admin-password.txt`。请勿将输出发到日志或工单。在原生应用中添加服务器 `https://omt.example.com/omt`，用初始账号登录管理界面。改密并验证新密码后删除凭据文件。切回普通账号，使用「添加设备」生成安装命令，在目标机器执行，再新建会话验证。

### 4. 登录与网络排查

| 现象 | 检查方法 |
|---|---|
| 本机正常，外部 API 返回 404 | 比较服务器地址、nginx 路径与 `OMT_ENV_URL_PREFIX`，确认前缀只去掉一次 |
| 能登录但设备离线 | 查看 nginx 的连接升级配置，以及目标机器的 `omtc status` 和 [WebSocket 代理](deploy-omtc.md) |
| 同一网络多人登录被限流 | 先确认真实客户端地址传递正确。`OMT_IP_LOGIN_ATTEMPT_LIMIT` 默认每个地址 5 分钟 300 次密码登录，成功也计数 |
| 系统浏览器登录后，应用领取结果失败 | 让应用与浏览器使用同一网络出口，重新发起登录。`OMT_OAUTH_POLL_NET_PIN=enforce` 默认要求 IPv4 同 /24 或 IPv6 同 /64，`log` 只记录，`off` 关闭检查 |

模板默认允许旧客户端通过系统浏览器完成验证。将 `OMT_OAUTH_ALLOW_LEGACY_SYSTEM_BROWSER` 改为 `false` 前，确保客户端已支持由应用完成交换，旧的待领取结果也会被拒绝。调整 Compose 环境后，重建对应容器使新值生效。

## 升级和恢复

先备份数据库、配置及当前程序，检查新版本的迁移和协议是否兼容。单机重启会断开连接。远程任务能否继续运行取决于目标机器上的会话进程。

### 暂存新版本

在新版本仓库根目录编译后执行。把程序暂存到目标目录后再改名，避免覆盖正在运行的程序。`omts.previous` 保存本次升级前的文件，下一次升级会替换它。

```bash
(
  set -euo pipefail
  next=$(mktemp /opt/omt/bin/.omts.XXXXXX)
  trap 'rm -f "$next"' EXIT
  install -m 755 target/release/omts "$next"
  cp -p /opt/omt/bin/omts /opt/omt/bin/omts.previous
  mv -f "$next" /opt/omt/bin/omts
)
```

### 重建单机容器

模板单独挂载了二进制文件，替换文件后需要重建容器。双节点用户接着执行[滚动升级](deploy-omts-cluster.md)中的步骤，跳过下面的单机命令。

```bash
cd /opt/omt
docker compose up -d --force-recreate --no-deps omts
timeout 75 bash -c 'until curl -fsS --max-time 3 http://127.0.0.1:6444/healthz >/dev/null; do sleep 1; done'
curl -fsS http://127.0.0.1:6444/api/v1/version
```

核对 `project_version` 与新源码中 [PROJECT](../crates/omt-common/src/version.rs) 一致，然后验证域名入口、登录和已有会话。失败时先看容器日志。确认数据库仍兼容旧版本后，将 `omts.previous` 原子移回 `bin/omts`，重建并复查。如果迁移不兼容，先停止写入，按升级前的备份恢复数据库和对应配置。
