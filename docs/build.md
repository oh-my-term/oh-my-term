# 从源码构建和测试

在仓库根目录运行命令。只想连接自己电脑上的终端，可以只编译 omtc，随后按[首次连接](deploy-omtc.md)操作。编译 omtc 和 omts 都不需要启动数据库。

## 编译 omtc 和 omts

使用 Rust stable、C 编译工具、CMake 和 Protocol Buffers 编译器 `protoc`。例如，Debian 和 Ubuntu 上的 `protoc` 由 `protobuf-compiler` 软件包提供。仓库包含 Rust 2024 edition 的代码，旧工具链无法解析。

```bash
rustc --version
protoc --version
cargo build --locked --release -p omtc -p omts
./target/release/omtc version
./target/release/omts --help
```

只需要一个程序时，去掉另一个 `-p` 参数。Windows 上启动器已包含在 omtc 中。

Linux 默认构建依赖编译机的 glibc。部署前在目标系统或目标容器里执行版本检查。遇到 `GLIBC_x.y not found`，请在与运行环境相同的发行版上编译。要分发静态链接的 x86-64 Linux 版 omtc，先安装 musl C 工具链，再执行以下命令。

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --locked --release -p omtc --target x86_64-unknown-linux-musl
```

产物在 `target/x86_64-unknown-linux-musl/release/omtc`。依赖 `aws-lc-sys` 包含 C 代码，交叉编译时也要使用目标平台的 musl 头文件和编译器。

## 构建页面和运行前端测试

Node.js 版本以 [web/package.json](../web/package.json) 的 `engines` 为准，可用 Node.js 24。安装 npm、Python 3 和 GNU Make 后运行以下命令。

```bash
(cd web && npm ci)
make check
(cd web && npm run test:run)
```

`make check` 从 `web/src/` 生成 `web/static/` 下的原生应用界面资源，并检查脚本。主页面是 `terminal.html`。修改源码后要重新生成页面，部分测试直接读取组装结果。只跑一组测试时，在 `web/` 下执行 `npm run test:run -- tauri_ws_factory`。

## 运行 Rust 测试

以下测试不需要数据库。

```bash
cargo test --locked -p omt-common -p omt-p2p -p omtc-lib -p omtc
```

omts 和存储测试需要独立的 MySQL 8，测试账号需要建库、删库权限。使用 `OMT_TEST_MYSQL_URL` 指向测试实例。不要填写生产库地址。部署时的 `SC_DB_URL` 供应用使用，测试不会拿它代替测试库。

已有测试库时，设置好连接串后直接运行最后一条命令。以下是 Linux 上使用 Docker Compose 启动本地测试库的例子，需要空闲的 3306 端口。先确认 `deploy/mysql-data/` 没有旧实例的数据，示例中的密码只在首次初始化时生效。

```bash
export SC_MYSQL_ROOT_PASSWORD="$(openssl rand -hex 24)"
export SC_MYSQL_PASSWORD="$(openssl rand -hex 24)"
docker compose -f deploy/docker-compose.mysql.yml up -d --wait
export OMT_TEST_MYSQL_URL="mysql://root:${SC_MYSQL_ROOT_PASSWORD}@127.0.0.1:3306/"
cargo test --locked -p omts-storage -p omts
```

结束后用 `docker compose -f deploy/docker-compose.mysql.yml down` 停止这个实例，数据目录会保留。自定义密码中的特殊字符要按 URL 编码。

`cargo test --workspace --locked` 也会构建原生应用。请先生成页面。Linux 还需安装 WebKitGTK 4.1、GTK、libxdo 和 AppIndicator 等开发包。

## 修改协议或依赖

- [协议文件](../proto/omt_v3.proto) 用于生成 Rust 和 JavaScript 两端的消息类型。引入不兼容变更时，同步更新[版本常量](../crates/omt-common/src/version.rs)里的 `PROTOCOL`。握手时两端会检查版本。
- [vendor/vt100](../vendor/vt100) 由根目录 `Cargo.toml` 的 `[patch.crates-io]` 引用。升级它时单独提交并验证终端相关测试。
