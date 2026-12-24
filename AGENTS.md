# Working on Oh My Term

Entry point for coding agents and new contributors. It holds the rules and says where to look; details live in the linked files. Paths are relative to the repository root, and commands run from there unless stated otherwise.

## Rules

- Work in a separate Git worktree on a focused branch. Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request.
- Never commit credentials, signing keys, private hostnames, personal data or production logs. Keep signing material and environment configuration outside the checkout.
- Use only disposable databases and dedicated lab devices for tests.
- Do not edit generated files: `web/static/*.html` and `web/src/js/proto_gen.js`. Change `web/src/` or `proto/` and run `make check`.
- Publish, deploy or bump versions only when asked to. Release notes must have both English and Chinese changelogs.

## Where things are

| Path | Contents |
|---|---|
| `crates/omtc`, `omtc-lib`, `omtc-launcher` | Device agent: CLI and coding-agent sessions, terminal runtime, daemon lifecycle |
| `crates/omts`, `omts-storage` | Account server and relay, MySQL storage |
| `crates/omt-common`, `omt-p2p`, `omt-peer`, `omt-pake-wasm` | Shared types and versions, P2P transport, peer sessions, password authentication |
| `crates/omtn-desktop`, `omtn-android` | Native apps. `omtn-android` also holds the iOS project. |
| `web/`, `crates/omta-updater` | omta interface bundle and its updater |
| `proto/omt_v3.proto` | Wire protocol for Rust and JavaScript |
| `deploy/`, `packaging/`, `scripts/`, `tests/` | Server templates, release targets, tooling, integration tests |

## Check your change

| Changed | Run |
|---|---|
| `web/` | `make check`, then `npm run test:run --prefix web` |
| A Rust crate | `cargo test --locked -p <crate>`. `omts` and `omts-storage` need [a test MySQL](docs/build.md#运行-rust-测试). |
| `proto/` or wire behavior | Tests for both ends, and the `PROTOCOL` constant in `crates/omt-common/src/version.rs` |
| Built-in coding agents | `make check` and the steps in [the ACP agent guide](docs/guides/adding-acp-agent.md) |
| State machines in `docs/formal/` | `make check-formal` (needs Java) |
| Release scripts or `packaging/` | `make test-packaging` |
| Any commit | `make check-secrets` with the files staged (needs Gitleaks 8.24.3) |

## Task guides

Each skill is a plain Markdown file. If your tool does not discover `.agents/skills` by itself, open the file directly.

| Task | Read |
|---|---|
| Build, sign or publish a release | [deploy](.agents/skills/deploy/SKILL.md) |
| Install or upgrade a server | [omts-deploy](.agents/skills/omts-deploy/SKILL.md) |
| Run integration tests | [e2e-test](.agents/skills/e2e-test/SKILL.md) |
| Diagnose a running workspace | [remote-debug](.agents/skills/remote-debug/SKILL.md) |
| Set up a build or change dependencies | [Build guide](docs/build.md) |
| Change the web interface | [web/README.md](web/README.md) |
| Change session hosting or upgrades | [Holder design](docs/guides/omtc-holder.md) |
| Anything else | [Documentation index](docs/README.md) |

Some code comments cite documents that are not in this repository, such as `docs/plans/`, `docs/contracts/` and `docs/mistakes.md`. Treat the code and tests as the reference there.
