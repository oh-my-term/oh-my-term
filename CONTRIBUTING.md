# Contributing to Oh My Term

Thanks for helping improve Oh My Term. See [AGENTS.md](AGENTS.md) for the source layout and which checks to run, and [the documentation index](docs/README.md) for everything else.

## Before starting

- Search existing issues before opening a duplicate.
- Discuss large behavior, protocol, schema or dependency changes in an issue first.
- Report vulnerabilities through the private process in [SECURITY.md](SECURITY.md), not through a public issue.
- Never commit credentials, tokens, private keys, private hostnames, personal data or production logs.

## Making a change

Create a focused branch and keep each commit reviewable. Avoid unrelated formatting or refactors. Add or update tests for behavior you change. Use the component names from the [repository map](README.md#repository-map) in code, documentation and issues.

Install the [build prerequisites](docs/build.md), then run the checks that match your change. The full set is:

```bash
make check
cargo build --locked --workspace
make test
make test-packaging
```

`make test` builds the native apps and needs a [test MySQL](docs/build.md#运行-rust-测试). Maintainers run the full release-gate suites, so you do not need to run those locally.

When behavior changes, update the page that covers it in the same pull request. If you add or move a page, update [the index](docs/README.md).

## Pull requests

Explain the user-visible outcome, security or compatibility impact, and tests run.

- Protocol changes must bump the `PROTOCOL` constant in `crates/omt-common/src/version.rs` and describe the wire-semantics change.
- New Class B header fields (the plaintext header fields coordinated by omts) need a justification for why the data cannot travel in the encrypted Class A payload.
- Schema changes and new dependencies need explicit maintainer approval.

By contributing, you agree that your contribution is licensed under the repository's [license](LICENSE).

## Before pushing

Stage the proposed files and run `make check-secrets` with Gitleaks 8.24.3 on PATH. Review each new match. The reviewed list is keyed by rule, path and SHA-256 of the exact matched lines. Never add an actual credential to the list. Review hostnames, user data, captures and generated files separately.

Use reserved example domains and synthetic data in tests. Keep any private search terms outside the repository, including test cases and scanner rules. For a local privacy check, use a trusted pre-push hook outside the checkout that scans outgoing Git objects, including filenames and commit messages. Do not pass private terms to pull request workflows or print matched text.
