# Contributing to Oh My Term

Thanks for helping improve Oh My Term.

## Before starting

- Search existing issues before opening a duplicate.
- Discuss large behavior, protocol, schema, or dependency changes in an issue
  first.
- Report vulnerabilities through the private process in [SECURITY.md](SECURITY.md),
  not through a public issue.
- Never commit credentials, tokens, private keys, private hostnames, personal
  data, or production logs.

## Development workflow

Create a focused branch and keep each commit reviewable. Avoid unrelated
formatting or refactors. Add or update tests for behavior you change.

The product component names are:

- **omts**: Rust API and WebSocket relay;
- **omtc**: device-side CLI agent (thin entry binary; runtime lives in
  `omtc-lib`);
- **omtc-lib**: reusable agent runtime (PTY sessions, holder, ingress flood
  control, self-upgrade, TOFU trust anchors);
- **omtc-launcher**: daemon lifecycle wrapper (service installation, upgrade
  handover);
- **omt-common**: shared protocol messages, metainfo, version constants;
- **omt-p2p** / **omts-storage**: P2P data plane / MySQL storage layer.

This repository is the full product monorepo: alongside the Rust crates it
carries `web/` (the **omta** browser page app; `make assemble` builds the
single-file terminal.html) and the **omtn** native host shells
(`omtn-desktop`, `omtn-android` and support crates). Use these names in
code, documentation, and issues.

## Building and testing

Prerequisites: Rust stable, `protoc` (for protocol code generation), and a
reachable MySQL for the storage tests — see [docs/build.md](docs/build.md).

```bash
make check
cargo build --locked --workspace
make test
make test-packaging
```

Protocol message definitions live in `proto/omt_v3.proto` and are regenerated
during the build.

## Pull requests

A pull request should explain the user-visible outcome, security or
compatibility impact, and tests run. Protocol changes must bump the
`PROTOCOL` version constant (single source: `crates/omt-common/src/version.rs`)
and describe the wire-semantics change. New Class B header fields (the
plaintext header fields coordinated by omts) need a justification for why the
data cannot travel in the encrypted Class A payload instead; schema changes
and new dependencies need explicit maintainer approval.

The full release-gate suites are run by the maintainers on the release
tooling; you are not expected to run them locally.

By contributing, you agree that your contribution is licensed under the
repository's license.

## Before pushing

Stage the proposed files and run `make check-secrets` with Gitleaks 8.24.3 on PATH.
Review each new match. The reviewed list is keyed by rule, path and SHA-256 of the exact matched lines. Never add an actual credential to the list. Review hostnames, user data, captures and generated files separately.

Use reserved example domains and synthetic data in tests. Keep any private
search terms outside the repository, including test cases and scanner rules.
For a local privacy check, use a trusted pre-push hook outside the checkout
that scans outgoing Git objects, including filenames and commit messages.
Do not pass private terms to pull request workflows or print matched text.
