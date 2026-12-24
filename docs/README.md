# Documentation

Each topic has one home. Update that page and link to it instead of repeating it. Agents should start at [AGENTS.md](../AGENTS.md).

## Install and operate

| Page | Covers | Language |
|---|---|---|
| [Set up omtc](deploy-omtc.md) | Direct connections, DERP, registration, agent providers, proxies, upgrades, removal | 中文 |
| [Deploy omts on one host](deploy-omts-single-node.md) | Standalone relay, account service, nginx, upgrade and recovery | 中文 |
| [Run two omts nodes](deploy-omts-cluster.md) | Routing, switching from one node, rolling upgrades | 中文 |
| [Workspace peer transfer](workspace-peers.md) | Pairing nearby devices and sending files | 中文 |

## Build and contribute

| Page | Covers | Language |
|---|---|---|
| [Contributing](../CONTRIBUTING.md) | Pull requests, compatibility rules, secret checks | English |
| [Build and test](build.md) | Toolchains, Rust and web tests, test MySQL | 中文 |
| [Packaging](packaging.md) | Platform targets, update channels, maintainer releases | English |
| [Web interface](../web/README.md) | Generated pages, styles, agent modules, tests | 中文 |
| [Add a built-in ACP agent](guides/adding-acp-agent.md) | Required Rust and web registrations | 中文 |

## Design and verification

| Page | Covers | Language |
|---|---|---|
| [omtc-holder](guides/omtc-holder.md) | Process ownership, handoff and upgrade behavior | 中文 |
| [State transition audit](formal/README.md) | TLA+ models, counterexamples, how to run TLC | 中文 |
| [State inventory](formal/inventory.md) | State owners, transitions and source entry points | 中文 |

`testing/tui-wrap-research/` holds terminal captures used as fixtures by the web tests. It is not a guide.
