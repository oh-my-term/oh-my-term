# oh-my-term

Connect to your terminal from the mobile or desktop app. Commands and coding agents run on the remote machine. If you close the app or switch networks, reopen the same session to pick up where you left off. Terminal traffic is encrypted end to end.

[中文说明](README.zh-CN.md) · [Install and connect](https://ohmyterm.com/getting-started.html) · [Use an Agent session](https://ohmyterm.com/docs/omtn.html#omtn-agent) · [Report a security issue](SECURITY.md)

## Choose a connection

| What you need | Where to start |
|---|---|
| Both devices are on one LAN or VPN | Run [omtc](docs/deploy-omtc.md) on the remote machine and add it as a direct device in the native app. No account is required. |
| The devices are on different networks | For an unregistered device, [configure DERP](docs/deploy-omtc.md#跨网络访问). Switching a registered device to standalone mode cancels its registration. The public servers help establish a direct path. [Run a relay](docs/deploy-omts-single-node.md#只需要中继) if your network also needs traffic forwarding. |
| Sign-in or a shared device list | [Deploy omts](docs/deploy-omts-single-node.md#部署账号服务) on a private network or VPN. The [two-node guide](docs/deploy-omts-cluster.md) covers rolling upgrades. |

## Try a direct connection

On the remote computer, install stable Rust, a C toolchain, CMake and `protoc`. Run these commands from the repository root. If you already have omtc installed, skip the build and use the installed command.

Use the commands below on a new, unregistered device. For an existing account device, [keep its registration when enabling direct access](docs/deploy-omtc.md#保存连接方式). To use an app public key instead of a password, [authorize it before starting omtc](docs/deploy-omtc.md#2-选择谁能连接再启动服务).

```bash
cargo build --locked --release -p omtc
./target/release/omtc init --bootstrap-only
./target/release/omtc passwd && ./target/release/omtc start --direct
```

1. Note the `Device Fingerprint` printed during setup. Keep the process running and use `./target/release/omtc tofu` in another terminal to see the connection details.
2. Add a direct device in the phone or desktop app and use the password you just set.
3. Check the fingerprint before accepting the first connection. Open a terminal and run `pwd` to confirm the working directory on the remote machine.

If the app cannot connect, run `./target/release/omtc status` to check the processes and `./target/release/omtc tofu` to check the actual port. The default listener tries ports 4222 through 4242 in order.

## Modules & repository map

Each module name starts with `omt` (*Oh My Term*) followed by a single-letter role suffix:

| Module | Name | Source | Releases | Purpose |
|---|---|---|---|---|
| `omts` | **S**erver | [Service](crates/omts) · [MySQL storage](crates/omts-storage) | [release-omts](https://github.com/oh-my-term/release-omts/releases) | Account sign-in, device registration, discovery, and encrypted traffic relay (also runnable as a standalone relay / DERP node) |
| `omtc` | **C**lient (device agent) | [CLI](crates/omtc) · [runtime](crates/omtc-lib) · [launcher](crates/omtc-launcher) | [release-omtc](https://github.com/oh-my-term/release-omtc/releases) | Runs on the target machine to host and retain terminal (PTY) and coding-agent (ACP) sessions across disconnects |
| `omtn` | **N**ative app | [Desktop](crates/omtn-desktop) · [mobile](crates/omtn-android) | [release-omtn](https://github.com/oh-my-term/release-omtn/releases) | Native desktop (macOS/Windows/Linux) and mobile (iOS/Android) shell with direct/P2P transport, keystore, and embedded `omta` loader |
| `omta` | **A**ssets (UI bundle) | [UI](web) · [updater](crates/omta-updater) | [release-omta](https://github.com/oh-my-term/release-omta/releases) | Ed25519-signed web UI bundle (terminal, Agent chat, soft keyboard, Files, Osan) shared by desktop and mobile apps with independent OTA updates |
| `omtd` | **D**istribution (release channel) | [Release scripts](scripts/release) · [nginx templates](deploy/nginx) | [GitHub](https://github.com/oh-my-term) · [Gitee](https://gitee.com/oh-my-term) | Signed release artifact set and download mirror (`metainfo.json`, `omta-update.json`, `omtc`/`omtn` binaries, and installers) hosted on GitHub Releases, Gitee, or self-hosted mirrors |
| Shared crates | — | [Protocol](proto/omt_v3.proto) · [types](crates/omt-common) · [P2P](crates/omt-p2p) · [peer sessions](crates/omt-peer) · [password auth](crates/omt-pake-wasm) | — | Connection negotiation, identity verification, and end-to-end encrypted data exchange |

## Working with coding agents

Point your agent at [AGENTS.md](AGENTS.md). It covers the source layout, the checks for each kind of change, and the repository skills for [releases](.agents/skills/deploy/SKILL.md), [self-hosting omts](.agents/skills/omts-deploy/SKILL.md), [integration tests](.agents/skills/e2e-test/SKILL.md) and [remote diagnostics](.agents/skills/remote-debug/SKILL.md).

[All documentation](docs/README.md) · [Build and test](docs/build.md) · [Mobile builds](docs/packaging.md) · [Contributing](CONTRIBUTING.md) · [MITNC-1.1 (MIT + No Capture) license](LICENSE)

This project is independent of Oh My Zsh and other `oh-my-*` projects.
