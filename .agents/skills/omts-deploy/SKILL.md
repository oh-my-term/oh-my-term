---
name: omts-deploy
description: Set up, verify or upgrade a self-hosted Oh My Term server on Linux. Choose between standalone DERP, single-node accounts and two-node rolling upgrades. Use for running omts infrastructure, not publishing binaries.
---

Identify the authorized host, public URL including prefix, requested topology and any existing data. Run build commands at the repository root and deployment commands on the intended host. For a LAN or VPN device with no account or relay requirement, [omtc direct mode](../../../docs/deploy-omtc.md) suffices.

## First installation

Build with `cargo build --locked --release -p omts` for the server's platform. Check `./target/release/omts --help` and follow the applicable section of the [single-node guide](../../../docs/deploy-omts-single-node.md).

- **Relay only.** Use `--derp-only` without MySQL. Restrict access before choosing public relay policy. Use `--derp-no-relay` for connection setup only. Route the HTTPS DERP path through the proxy and STUN over UDP separately. Check local `/healthz`, then external `/derp/probe` for the intended mode and reconnect a test device.
- **Accounts.** Check the loopback ports, container UID and data directory permissions. Start the separate [MySQL project](../../../deploy/docker-compose.mysql.yml) before the [account service](../../../deploy/docker-compose.prod.yml.example). Generate secrets once using the guide's protected environment file. Keep the external origin separate from the prefix. Do not print environment files, expanded Compose configuration or the bootstrap password.
- **Two nodes.** First verify the account service. Follow the [cluster guide](../../../docs/deploy-omts-cluster.md). Both nodes share the database and keys but use distinct persistent node IDs. Preserve fixed routes and HTTP 421 responses. Verify each route returns the expected node ID and both heartbeats advance.

Validate the proxy with `nginx -t` before reload. For accounts check local `/healthz` and prefixed `/api/v1/version`, then test sign-in and a session in the native app. Have the owner rotate the bootstrap password privately and confirm the new login before retiring the bootstrap file.

## Existing server

Confirm the maintenance scope and active sessions. Preserve the deployment configuration and keys, take a restorable database backup and retain the prior binary. Follow the upgrade section for the actual topology. Recreate the container after replacing a bind-mounted binary. In a cluster, drain and validate one node at a time. Stop the rollout if health, version, sign-in or session recovery fails. Roll back the binary only if the schema is compatible. Restoring data requires a confirmed recovery plan and authorization.
