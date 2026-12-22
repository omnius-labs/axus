# AGENTS.md

This repository is English-based. Write documentation, comments, and commit messages in English.

Read [structure.md](./daemon/refs/core-rs/docs/coding/rust/structure.md) before changing Rust, and [testing.md](./daemon/refs/core-rs/docs/coding/rust/testing.md) before adding or changing tests.
Both are in the core-rs submodule, so run `git submodule update --init` if they are missing, and change them in core-rs.
They apply to the crates that `daemon/lint-style.toml` does not exclude.

Verify with the following commands.

```sh
cd daemon
cargo make lint
```
