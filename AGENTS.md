# Working on Oh My Term

See [Contributing](CONTRIBUTING.md) and [the build guide](docs/build.md).
Use a separate Git worktree. Keep signing material and environment configuration outside the checkout.
Run `make check` after web changes and `cargo test --locked -p <crate>` after Rust changes.
For protocol changes test both ends. Use only disposable databases and dedicated lab devices.

Use the relevant [repository skill](.agents/skills) for release packaging (`deploy`),
server installation and upgrades (`omts-deploy`), integration tests (`e2e-test`)
or authorized workspace diagnostics (`remote-debug`). Run commands from the checkout
root unless the skill identifies a different host or directory.
