# Put Each Feature Behind an Engine Service

## 1. About This Plan

Replace `AxusService` with one service per feature, and move the rules the daemon still holds into the service they belong to.

### 1.1 Document Responsibilities

| Document | Responsibility |
| --- | --- |
| This document | Migration order and acceptance checks |
| [Design overview](../design.md#33-module-boundaries) | Module boundaries and which rules belong to a service or to `core` |
| [Daemon API](../design/daemon-api.md#2-responsibilities-and-boundaries) | Process and request boundaries |

### 1.2 Creation Date and Target Commit

Created 2026-12-16. Rewritten 2027-01-02 against `5f5ea6642a1be9eaa880131418f10f97d6afc541`; it also covers the former plan `engine-local-services`.
Source links identify the starting code. Follow moved symbols by name during the migration.

## 2. Purpose and Completion Criteria

A caller without an HTTP server gets the same operations and the same rules as the browser.

### 2.1 Completion Criteria

1. The daemon and the tests reach every operation through a service of `Engine`. No `AxusService` remains.
2. One owner is registered even when two setups race. Existing sessions survive the change, and expired or revoked tokens fail.
3. Listing a Library root and publishing from it apply the same containment rules, and the root IDs stay the same.
4. No operation takes a path on the host. Names, sizes and configured directories are checked for every caller.
5. An active published or subscribed file cannot be removed by any caller.
6. HTTP responses do not change, and the two-daemon browser flow still transfers a file.

### 2.2 Non-goals

Keep the exchange algorithms, wire representations, stored data and configuration keys. Do not split the large files of `core/file`, and do not add a Profile API.
The names of the API resources are a [deferred decision](../design/daemon-api.md#the-names-of-the-file-resources).

## 3. Current State

[AxusService](../../daemon/modules/engine/src/service.rs#L22) holds the file, Profile and node operations, and nearly all of them forward to `core` in one line.
The rules are in the daemon: [library.rs](../../daemon/entrypoints/daemon/src/library.rs#L90) resolves Library files, the handlers for [published files](../../daemon/entrypoints/daemon/src/interface/features/published_files.rs#L67) check names and sizes, and the handlers for [subscribed files](../../daemon/entrypoints/daemon/src/interface/features/subscribed_files.rs#L68) build output paths.
[FileSubscriberStore](../../daemon/modules/engine/src/core/file/subscriber/store.rs#L196) cancels an active subscribed file before removing it, while the API answers `409`; only the handler keeps the two apart.

## 4. Change Approach

Complete one feature at a time: its service, its rules and its callers change together. `AxusService` shrinks with each step and has no lifetime of its own, because `Engine` starts and stops everything.

### 4.1 Assumed Decisions

| Decision | Source |
| --- | --- |
| One engine owns the shared resources and exposes one service per feature. | [design.md](../design.md#give-the-engine-one-lifetime-and-several-service-interfaces) |
| Input and configuration rules belong to a service, state rules to `core`. | [design.md](../design.md#33-module-boundaries) |
| The implementation of a feature with peers stays in `core`. | [design.md](../design.md#group-the-engine-core-by-feature) |
| Each owner keeps its repository private. | [design.md](../design.md#keep-persistence-private-to-the-feature-that-changes-it) |
| HTTP conversion belongs to the interface. | [daemon-api.md](../design/daemon-api.md#keep-http-conversion-at-the-edge) |
| An active row must be canceled before it is deleted. | [daemon-api.md](../design/daemon-api.md#55-cancellation-and-deletion) |

### 4.2 Scope of Impact

The Rust API of the engine changes for direct callers. HTTP clients, peers, configuration files and the state directory are not affected.

## 5. Steps

| No. | Content | Depends on | Status |
| --- | --- | --- | --- |
| [1](#s-1) | `Engine` and owner authentication |  | done |
| [2](#s-2) | Library and published files | 1 | not started |
| [3](#s-3) | Subscribed files | 2 | not started |
| [4](#s-4) | Profile and node, and the end of `AxusService` | 3 | not started |

Each step keeps the build green, compares the HTTP responses of the daemon before and after, and updates the design documents whose targets it reaches.

<a id="s-1"></a>
### Step 1. `Engine` and owner authentication

**What to do**
Move startup and shutdown from `AxusService` to `service/engine.rs`. Move the owner database and its rules to `service/auth.rs` with a private `auth/repo.rs`, and take the time from the engine's clock.

**Completion criterion**
Direct tests race two setups and check a session after a reopen, before and after its expiry. A failed start still releases the stores.

<a id="s-2"></a>
### Step 2. Library and published files

**Locations to change**
[library.rs](../../daemon/entrypoints/daemon/src/library.rs#L31), [published_files.rs](../../daemon/entrypoints/daemon/src/interface/features/published_files.rs#L67) and [file_name.rs](../../daemon/entrypoints/daemon/src/interface/file_name.rs#L9). Add `service/library.rs` and `service/file.rs`.

**What to do**
Create a published file either from a name and a size or from a root ID and a relative path. Take the Library roots, the staging directory and the upload limit from `EngineConfig`.

**Completion criterion**
A direct caller is rejected for an invalid name, an oversized upload and a path outside its root. No operation on published files takes a host path.

<a id="s-3"></a>
### Step 3. Subscribed files

**Locations to change**
[subscribed_files.rs](../../daemon/entrypoints/daemon/src/interface/features/subscribed_files.rs#L68), its [download route](../../daemon/entrypoints/daemon/src/interface/features/subscribed_files/route.rs#L29) and [store.rs](../../daemon/modules/engine/src/core/file/subscriber/store.rs#L196).

**What to do**
Create a subscribed file from a root hash and a file name, and return an opened output with its metadata. Let the store refuse to remove an active row, as the publisher's store does. Rename `OutputPublication` to `FileOutputPlacement`.

**Completion criterion**
A direct caller cannot remove an active subscribed file. The daemon opens no output path.

<a id="s-4"></a>
### Step 4. Profile and node, and the end of `AxusService`

**What to do**
Move the remaining operations to `service/profile.rs` and `service/node.rs`, and delete `AxusService`. Update the identifier of the active Profile in [terms.md](../terms.md#2-terminology).

**Completion criterion**
The criteria of §2.1 hold.

## 6. Acceptance Verification

Run from the repository root with Web dependencies and the Playwright Chromium browser installed.

| Criterion | Command | Expected result |
| --- | --- | --- |
| 1 | `git grep -n -w AxusService -- daemon docs ':!docs/plans'` | No matches outside the rejected alternatives of `design.md`. |
| 2 to 5 | `cd daemon && cargo make test` | The direct tests of each service and the router tests pass. |
| 6 | `(cd daemon && cargo build -p omnius-axus-daemon) && (cd ui-web && npm run test:e2e)` | The browser flow passes against the rebuilt daemon. |

## 7. Risks and Rollback

Each step is one pull request and can be reverted on its own while the later ones are not merged. The state directory keeps its format, so an older daemon can open it again.
