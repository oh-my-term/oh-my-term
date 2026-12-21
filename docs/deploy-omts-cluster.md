# 在同一台主机部署两个 omts 节点

两个进程共享一个 MySQL 和一个 nginx 入口。升级时可以只重建其中一个，让另一个接收重新连接的设备。切换过程中终端可能短暂断线，任务仍由目标机器上的 omtc 管理。主机、nginx 或 MySQL 故障会同时影响两个节点。

先按[单机文档](deploy-omts-single-node.md)完成账号部署，并验证登录、新建会话和重连。首次切换需要短暂停机。提前备份数据库、配置和单机 nginx 文件，把备份放在 nginx 加载目录之外。

## 1. 了解请求如何到达设备

| 对外路径 | nginx 转发目标 | 用途 |
|---|---|---|
| `/omt/` 下的普通 API 和连接 | `omts_pool` 在两个节点间轮询 | 登录、查询和首次建立连接 |
| `/omt/n1/` | `127.0.0.1:6444`，节点 1 | 持有该设备连接的节点是 1 |
| `/omt/n2/` | `127.0.0.1:6445`，节点 2 | 持有该设备连接的节点是 2 |

节点把心跳和设备连接归属写入 MySQL。某些操作必须由持有设备连接的进程转发。请求到了另一节点时，HTTP 接口会返回 `421 wrong_node` 和 `node_id`，客户端通过对应固定路径重试。已经建立的 WebSocket 会话也可能收到 `moved`，随后重新连接。

两个节点的 ID 必须不同，并在重启后保持不变。不要把 `/n1/`、`/n2/` 再交给轮询池，或拦截 `421` 响应。注册时仍使用统一入口 `https://omt.example.com/omt`。

## 2. 准备 Compose 和 nginx

在仓库根目录复制[双节点模板](../deploy/docker-compose.prod-multi-node.yml.example)。

```bash
cp deploy/docker-compose.prod-multi-node.yml.example /opt/omt/docker-compose.multi-node.yml
cd /opt/omt
docker compose -f docker-compose.multi-node.yml config --quiet
```

保留 `docker-compose.yml`。两个服务通过 `extends` 继承其中的二进制挂载、运行用户、密钥和停止超时。它们读取同一份 `.env`，必须指向相同数据库，使用相同的 JWT 签名密钥、数据加密密钥、外部地址和路径前缀。

用 [nginx 双节点模板](../deploy/nginx/omts-cluster.conf.example)替换单机配置。更新域名、证书、CORS 来源和前缀，保留 WebSocket 升级、`X-Real-IP` 覆盖、敏感路径日志限制。只加载其中一套模板，避免重复定义 `map` 或 `upstream`。先运行 `sudo nginx -t`，等两个进程启动后再重新加载。

需要开放 STUN 时，在双节点模板中分别给 `omts1` 和 `omts2` 增加 `environment`。每个节点都要同时设置 `OMT_STUN_LISTEN` 和 `OMT_STUN_PUBLIC_ADDR`。例如节点 1 使用 `0.0.0.0:3478` 与 `omt.example.com:3478`，节点 2 使用 `3479`，允许对应 UDP 端口通过。内置 DERP 需显式启用 `OMT_DERP_ENABLE=true`。节点各自管理中继连接，客户端要能访问发现结果里的固定节点地址。

## 3. 从单机切换

单机和节点 1 都占用 `6444`，要先停止单机容器。以下命令不停止独立运行的 MySQL 项目。

```bash
cd /opt/omt
docker compose -f docker-compose.yml down
docker compose -f docker-compose.multi-node.yml up -d
docker compose -f docker-compose.multi-node.yml ps
curl -fsS http://127.0.0.1:6444/healthz
curl -fsS http://127.0.0.1:6445/healthz
```

等待两个接口分别返回 `node_id` 1 和 2。若容器反复退出，先检查端口冲突、数据库连接和两个服务的 `--node-id`。另一个进程使用相同 ID 注册时，原进程会在心跳检查时退出。

```bash
sudo nginx -t && sudo nginx -s reload
curl -fsS https://omt.example.com/omt/n1/healthz
curl -fsS https://omt.example.com/omt/n2/healthz
curl -fsS https://omt.example.com/omt/api/v1/version
```

外部两个固定入口也应分别返回 1 和 2。登录后用管理员身份请求 `GET /omt/api/v1/admin/nodes`，确认两行 `alive` 都为 `true`，心跳持续更新。再从统一入口打开一个已有会话。`/healthz` 只检查进程，无法替代这些验证。

## 4. 滚动升级

1. 备份数据库和配置。确认新旧版本可以共用当前表结构、协议及登录数据。如果无法确认，安排停机升级。两节点必须使用一致的 `OMT_OAUTH_POLL_NET_PIN` 和 `OMT_OAUTH_ALLOW_LEGACY_SYSTEM_BROWSER` 设置。
2. 如果新旧版本处理 OAuth 的方式不同，先取消 nginx 模板中 OAuth 路径返回 `503` 那行的注释，再执行 `sudo nginx -t && sudo nginx -s reload`。该规则覆盖公共入口和两个固定入口。暂停期间请勿发起第三方登录和账号绑定。
3. 按[单机文档的暂存步骤](deploy-omts-single-node.md#暂存新版本)替换磁盘上的程序，只执行一次。正在运行的两个容器仍挂载旧文件。保留模板的 `stop_grace_period: 75s`，让退出中的节点有时间通知设备重连。服务从开始退出到通知设备、确认新归属、等待旧连接断开，合计最多等待 60 秒。
4. 在新版本仓库根目录执行以下命令。后续步骤使用同一个 Bash 终端，版本检查需要 Python 3。脚本从源码读取预期版本，先重建节点 2，并核对该进程的节点编号和版本。

```bash
expected=$(sed -n 's/^pub const PROJECT: &str = "\([^"]*\)".*/\1/p' crates/omt-common/src/version.rs)
upgrade_omts_node() (
  set -euo pipefail
  test -n "$expected"
  case "$1" in
    1) port=6444 ;;
    2) port=6445 ;;
    *) return 2 ;;
  esac
  cd /opt/omt
  docker compose -f docker-compose.multi-node.yml up -d --force-recreate --no-deps "omts$1"
  url="http://127.0.0.1:$port/healthz"
  timeout 75 bash -c 'until curl -fsS --max-time 3 "$1" >/dev/null; do sleep 1; done' _ "$url"
  curl -fsS --max-time 3 "$url" | python3 -c '
import json, sys
health = json.load(sys.stdin)
if health["node_id"] != int(sys.argv[1]) or health["version"] != sys.argv[2]:
    sys.exit(f"Unexpected omts version or node: {health}")
print(health)
' "$1" "$expected"
)
upgrade_omts_node 2
```

确认节点 2 的外部固定入口、节点心跳和终端连接正常，再重建节点 1。任一检查失败都应保留另一个运行中的节点，先查看故障节点的容器日志。

```bash
upgrade_omts_node 1
```

按第 3 节复查两个入口和实际会话。升级期间若暂停了 OAuth，确认两个节点都已使用新版本后恢复原 nginx 规则并重新加载。从不记录来源网段的旧版本升级时，旧登录结果可能继续被领取一小时。要求所有结果都校验网段时，应保持暂停至最后一个旧节点下线满 60 分钟，并确认两节点都使用 `enforce`。

## 5. 故障与回退

- 只有一个固定路径返回 502 时，先查对应进程、端口和 nginx 转发规则。若反复出现 `421` 或 `moved`，检查节点编号、路径重写和 MySQL 中的心跳。单纯重试轮询入口可能再次命中错误节点。
- 升级失败且数据库仍兼容旧程序时，将 `/opt/omt/bin/omts.previous` 移回 `/opt/omt/bin/omts`，只重建已更换程序的容器。检查旧版本和会话后再恢复流量。旧程序不兼容新表结构时应先停止写入，恢复匹配的数据库及配置。
- 需要恢复单机部署时，先还原单机 nginx 配置并用 `sudo nginx -t` 校验。确认磁盘上的程序版本合适，再在维护窗口执行下列命令。MySQL 保持运行。

```bash
cd /opt/omt
docker compose -f docker-compose.multi-node.yml down
docker compose -f docker-compose.yml up -d
timeout 75 bash -c 'until curl -fsS --max-time 3 http://127.0.0.1:6444/healthz >/dev/null; do sleep 1; done' &&
  sudo nginx -t && sudo nginx -s reload
```

最后通过统一入口检查登录、版本和设备重连。已收藏的固定节点路径不再适用于单机配置。
