# The Dependency Audit Ignores Two Advisories That Only testcontainers Reaches

**Severity: Low** (not yet manifest: no release or normal build includes either crate; `astral-tokio-tar` is reached only by the Linux container test, and `chrono` is an inactive lockfile entry)

Investigated 2026-12-20 / Target commit `80faf0d15907b6064a0a0bbebf9eb5daf6df63cf`

One item of [issues.md](../issues.md).

## Symptom

The `cargo` job of `dependency-audit` passes `--ignore` for [RUSTSEC-2026-0440](https://rustsec.org/advisories/RUSTSEC-2026-0440) and [RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543).
The first is `astral-tokio-tar`, which `testcontainers` 0.28.0 uses in its test-only path.
The second is `chrono`, which no build activates: `cargo tree --manifest-path daemon/Cargo.toml --target all -i chrono` prints no package, while `cargo audit --file daemon/Cargo.lock` reports it through `serde_with`.

## Location

- [dependency-audit.yml#L71](../../.github/workflows/dependency-audit.yml#L71): the audit passes `--ignore RUSTSEC-2026-0440 --ignore RUSTSEC-2026-0543`.
- [Cargo.toml#L14](../../daemon/Cargo.toml#L14), [Cargo.toml#L37](../../daemon/Cargo.toml#L37), and [Cargo.toml#L46](../../daemon/Cargo.toml#L46): `omnius-core-testkit` is a workspace member and dependency, and the workspace declares `testcontainers`.
- [Cargo.toml#L11](../../daemon/refs/core-rs/modules/testkit/Cargo.toml#L11): `omnius-core-testkit` depends on `testcontainers`.
- [Cargo.toml#L24](../../daemon/refs/core-rs/modules/migration/Cargo.toml#L24): `omnius-core-migration` dev-depends on `omnius-core-testkit`.
- [postgres.rs#L1](../../daemon/refs/core-rs/modules/migration/tests/postgres.rs#L1) and [postgres.rs#L4](../../daemon/refs/core-rs/modules/migration/tests/postgres.rs#L4): the only consumer is the Postgres migration test.
- [Cargo.lock#L151](../../daemon/Cargo.lock#L151), [Cargo.lock#L560](../../daemon/Cargo.lock#L560), [Cargo.lock#L3669](../../daemon/Cargo.lock#L3669), [Cargo.lock#L4192](../../daemon/Cargo.lock#L4192): the lockfile holds `astral-tokio-tar`, `chrono`, `serde_with`'s `chrono` edge, and `testcontainers`.

## Cause

`testcontainers` 0.28.0 depends on `astral-tokio-tar` and on `serde_with`.
`serde_with` declares `chrono` as an optional dependency, and Cargo records optional dependencies in `Cargo.lock` whether or not a feature activates them.
`cargo audit` scans every package of the lockfile, so it reports `chrono` even though the feature graph contains no `chrono`.
`astral-tokio-tar` is a real dependency of `testcontainers`, compiled only for tests.

The container harness is reached through `omnius-core-testkit`, which only the Postgres migration test uses.
The daemon and the engine use SQLite through the migration crate's `sqlite` feature; their normal builds never enable `postgres` or start a container.

## Impact

Neither crate is in the daemon binary or in a release.
The container test runs only on Linux CI and on developer machines with a container runtime; it is excluded on Windows and macOS.
The ignores hide a regression: if `chrono` returns to a build, or `astral-tokio-tar` gains a vulnerability, the audit stays green.

## Remedy

Remove `omnius-core-testkit` and `testcontainers` from the daemon workspace, and move the Postgres migration test and its harness to the workspace and CI that own the core-rs migration crate, or replace the harness with one that has no advisories.
Then remove both testcontainers-related `--ignore` flags (`RUSTSEC-2026-0440` and `RUSTSEC-2026-0543`).
The work is tracked in [remove-testcontainers-audit-ignores](../plans/remove-testcontainers-audit-ignores.md).
