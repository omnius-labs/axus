# Move Owner and File Access Rules into the Engine

## 1. About This Plan

Move owner authentication, Library resolution, configured transfer paths and output access behind the engine services.

### 1.1 Document Responsibilities

| Document | Responsibility |
| --- | --- |
| This document | Migration order and acceptance checks |
| [Design overview](../design.md#11-division-of-responsibilities-among-documents) | Document map and cross-cutting decisions |
| [Daemon API](../design/daemon-api.md#2-responsibilities-and-boundaries) | Process and request boundaries |

### 1.2 Creation Date and Target Commit

Created 2026-12-16 against `69269767987a2351f20cad24682b26ec5fa2773c`.
Step 5 and its current state were added 2027-01-02 against `eeb38133b1b1785aafbd5a9bef2330b1e8225aae`.
Source links identify the starting code. Follow moved symbols by name during the migration.

## 2. Purpose and Completion Criteria

An operator can keep existing sessions and Library selections across the upgrade. Direct callers get the same path restrictions as browser callers.

### 2.1 Completion Criteria

1. Concurrent setup creates one owner. Existing valid sessions survive restart and expired or revoked tokens fail.
2. Listing and publication agree on Library containment and preserve opaque root IDs.
3. Direct transfer calls enforce filename, source and configured size constraints. No request can override staging or output directories.
4. The two-daemon browser flow still transfers the file.
5. Direct and HTTP callers observe the same cancellation and removal rules.

### 2.2 Non-goals

Keep client authentication separate from P2P Session authentication. Preserve the single-owner model and the [filesystem race assumptions](../design/daemon-api.md#82-the-directories-and-names-the-api-touches).

## 3. Current State

[owner.rs](../../daemon/entrypoints/daemon/src/owner.rs#L21) opens SQLite and [owner.rs](../../daemon/entrypoints/daemon/src/owner.rs#L89) verifies credentials and creates sessions.
[library.rs](../../daemon/entrypoints/daemon/src/library.rs#L90) resolves source files. [published_files.rs](../../daemon/entrypoints/daemon/src/interface/features/published_files.rs#L95) checks upload names and sizes, while [service.rs](../../daemon/modules/engine/src/service.rs#L262) accepts an output path.
[subscribed_files.rs](../../daemon/entrypoints/daemon/src/interface/features/subscribed_files.rs#L147) also checks the status of a subscribed file separately from [store.rs](../../daemon/modules/engine/src/core/file/subscriber/store.rs#L196), and [route.rs](../../daemon/entrypoints/daemon/src/interface/features/subscribed_files/route.rs#L54) opens the output by path.
A direct caller can supply paths without passing through those daemon checks, and has to repeat the status check before a removal.

## 4. Change Approach

Pass configuration values into engine construction. Give each operation a constrained input, resolve real paths privately and retire temporary daemon workflows once a single service can perform the operation.

### 4.1 Assumed Decisions

| Decision | Source |
| --- | --- |
| `engine-services` is done | [Preceding plan](./engine-services.md#21-completion-criteria) |
| Each owner keeps its repository private. | [design.md](../design.md#keep-persistence-private-to-the-feature-that-changes-it) |
| HTTP conversion belongs to the interface. | [daemon-api.md](../design/daemon-api.md#keep-http-conversion-at-the-edge) |
| Preserve configured path boundaries. | [daemon-api.md](../design/daemon-api.md#82-the-directories-and-names-the-api-touches) |
| Cancellation and deletion are separate, and an active row must be canceled first. | [daemon-api.md](../design/daemon-api.md#55-cancellation-and-deletion) |
| Do not cancel during finalization. | [file-transfer.md](../design/file-transfer.md#do-not-overwrite-outputs-and-do-not-cancel-during-finalization) |
| Retain existing session lifetime and transport. | [daemon-api.md](../design/daemon-api.md#62-session-transport-and-storage) |

### 4.2 Scope of Impact

Move authentication dependencies and tests between crates. Preserve the owner database file, migration history, token hashes, root identifiers, configuration keys and HTTP contract. Direct Rust callers must switch from host paths to configured identifiers and names.

## 5. Steps

| No. | Content | Depends on | Status |
| --- | --- | --- | --- |
| [1](#s-1) | Move owner authentication |  | not started |
| [2](#s-2) | Move Library resolution |  | not started |
| [3](#s-3) | Constrain publication and subscription inputs | 2 | not started |
| [5](#s-5) | Move output access and the removal check | 3 | not started |
| [4](#s-4) | Exercise the daemon with existing state | 1, 3, 5 | not started |

Run `cargo make test` in `daemon/` after each step. Keep the build green and update design references when their targets move.

<a id="s-1"></a>
### Step 1. Move owner authentication

**Locations to change**
[owner.rs](../../daemon/entrypoints/daemon/src/owner.rs#L69), [state.rs](../../daemon/entrypoints/daemon/src/state.rs#L57) and [auth.rs](../../daemon/entrypoints/daemon/src/interface/features/auth.rs#L83). Add `service/auth.rs` and private `auth/repo.rs`.

**What to do**
Move password verification and token issuance to the service. Keep conditional registration, hashed tokens, expiration and last-seen writes in the same database. Inject the clock. Test a database created with the old migration and a known test token hash.

**Completion criterion**
A direct test accepts the original valid token after reopen. Revocation and expiry reject it. Cookie and Bearer router tests pass.

<a id="s-2"></a>
### Step 2. Move Library resolution

**Locations to change**
[library.rs](../../daemon/entrypoints/daemon/src/library.rs#L31), [library.rs](../../daemon/entrypoints/daemon/src/library.rs#L106) and [published_files.rs](../../daemon/entrypoints/daemon/src/interface/features/published_files.rs#L75). Add `service/library.rs` and private path helpers.

**What to do**
Apply the same root canonicalization and identifier derivation at startup. Share containment checks between listing and source selection. Return public entry data without exposing a resolved host path.

**Completion criterion**
The same configured root retains its ID after restart. Listing and source selection reject traversal and escaping links. Only regular files qualify as publication sources.

<a id="s-3"></a>
### Step 3. Constrain publication and subscription inputs

**Locations to change**
[file_name.rs](../../daemon/entrypoints/daemon/src/interface/file_name.rs#L9), [subscribed_files.rs](../../daemon/entrypoints/daemon/src/interface/features/subscribed_files.rs#L76), [create_published_file](../../daemon/modules/engine/src/service.rs#L205), [create_published_file_from_library](../../daemon/modules/engine/src/service.rs#L214) and [create_subscribed_file](../../daemon/modules/engine/src/service.rs#L262). Update the publication and subscription services.

**What to do**
Accept upload declarations or a root ID and relative Library path. Derive staging and output locations from configuration. Check the upload limit, including the unlimited setting, and the single-component name constraint. Keep HTTP chunk and header parsing in the interface. Migrate callers and remove raw path entry points. Test both the direct service and the router with a valid Library source, an escaping path and attempts to override the configured directories.

**Completion criterion**
Names of 255 bytes pass the length check and 256 bytes fail. Library publication retains the size and modification checks. No public transfer constructor takes a staging directory or an arbitrary output path.

<a id="s-5"></a>
### Step 5. Move output access and the removal check

**Locations to change**
[subscribed_files.rs](../../daemon/entrypoints/daemon/src/interface/features/subscribed_files.rs#L121), [subscribed_files.rs](../../daemon/entrypoints/daemon/src/interface/features/subscribed_files.rs#L147), [route.rs](../../daemon/entrypoints/daemon/src/interface/features/subscribed_files/route.rs#L29) and [subscriber.rs](../../daemon/modules/engine/src/core/file/subscriber.rs#L53). Update the subscription service.

**What to do**
Put the status checks of cancellation and removal behind the subscription service. Return an open reader and its metadata for the HTTP range handling. Keep per-destination locking, non-replacing placement and cleanup retries in the Store. Exercise cancellation and deletion through both the service and the router.

**Completion criterion**
Finalization rejects cancellation and deletion. A removal leaves the output in place. The router does not open output paths.

<a id="s-4"></a>
### Step 4. Exercise the daemon with existing state

**Locations to change**
[state.rs](../../daemon/entrypoints/daemon/src/state.rs#L50) and [route.rs](../../daemon/entrypoints/daemon/src/interface/features/published_files/route.rs#L135). Update the daemon startup and restart tests.

**What to do**
Open a pre-migration state fixture with an owner, a valid session and a partial upload. Resume the upload and read a Library listing through the router. Remove obsolete daemon stores and workflow wrappers.

**Completion criterion**
Restart preserves the received offset and session, and a Library publication needs no upload. Daemon code contains no owner SQL.

## 6. Acceptance Verification

Run from the repository root with Web dependencies and the Playwright Chromium browser installed.

| Criterion | Command | Expected result |
| --- | --- | --- |
| 1 | `cd daemon && cargo make test` | Engine tests race two registrations, reopen an owner database from the baseline and check validity before and after expiry and revocation. |
| 2 | `cd daemon && cargo make test` | Engine tests cover stable IDs, a valid nested file, absolute paths, parent traversal and links into and out of a root. |
| 3 | `cd daemon && cargo make test` | Service and router tests reject invalid names, oversized uploads and escaping Library sources. Valid Library files are read in place. Uploads stay under the configured staging directory and subscriptions reserve only configured destinations even when a caller attempts an override. |
| 4 | `(cd daemon && cargo build -p omnius-axus-daemon) && (cd ui-web && npm run test:e2e)` | The browser flow passes against the rebuilt daemon. |
| 5 | `cd daemon && cargo make test` | Service and router tests agree on cancellation and deletion for unknown, active, finalizing and terminal rows. Both retain the output. |

## 7. Risks and Rollback

A Rust caller that still supplies host paths cannot use the new signatures. Keep it on the preceding engine until migrated. Restore the previous daemon and engine together if a caller misses the transition. The original configuration and database remain readable.
