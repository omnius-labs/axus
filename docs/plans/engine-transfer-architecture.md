# Separate Transfer State from Peer Exchange

## 1. About This Plan

Move feature state and execution out of the exchange workers, preserving the existing lookup, Session and wire contracts.

### 1.1 Document Responsibilities

| Document | Responsibility |
| --- | --- |
| This document | Migration order and acceptance checks |
| [Design overview](../design.md#11-division-of-responsibilities-among-documents) | Document map and cross-cutting decisions |
| [File transfer](../design/file-transfer.md#4-state-transitions) | Publication, subscription and storage invariants |

### 1.2 Creation Date and Target Commit

Created 2026-12-16 against `69269767987a2351f20cad24682b26ec5fa2773c`.
Source links identify the starting code. Follow moved symbols by name during the migration.

## 2. Purpose and Completion Criteria

Transfers resume from durable state and peers can still find and fetch content when no client is connected. A caller can cancel or remove a transfer without managing its files.

### 2.1 Completion Criteria

1. Direct and HTTP callers observe the same cancellation, removal and output retention rules.
2. Reopening state preserves staged offsets, shared blocks, output reservations and signed Profiles.
3. Exchange workers use narrow feature operations. Neither concrete service imports nor raw repository writes cross the boundary.
4. A node can discover peers and exchange both files and Profiles with the original wire formats.
5. The two-daemon browser flow still transfers the file.

### 2.2 Non-goals

Leave [Profile publication integration](../design/profile.md#6-publishing-through-a-profile), periodic refresh and [trust evaluation](../design.md#62-roadmap) to feature work. Do not add search, a general observer framework or a second progress store.

## 3. Current State

[file_exchanger.rs](../../daemon/modules/engine/src/core/negotiator/file/file_exchanger.rs#L52) stops both exchange workers and file processing tasks. It [exposes the publisher and subscriber](../../daemon/modules/engine/src/core/negotiator/file/file_exchanger.rs#L70) to callers.
[profile_store.rs](../../daemon/modules/engine/src/core/negotiator/profile/profile_store.rs#L26) owns keys, snapshots and update serialization alongside exchange code.
[server.rs](../../daemon/entrypoints/daemon/src/server.rs#L543) checks subscription status and removes the output separately from [store.rs](../../daemon/modules/engine/src/core/negotiator/file/file_subscriber/store.rs#L189).
These ownership boundaries force callers to know the cleanup sequence and couple feature lifetimes to peer exchange.

## 4. Change Approach

Introduce internal operations for peer access before moving stores. Migrate each feature with its tests, then remove the old negotiator modules and enforce the final dependency rules.

### 4.1 Assumed Decisions

| Decision | Source |
| --- | --- |
| `engine-local-services` is done | [Preceding plan](./engine-local-services.md#21-completion-criteria) |
| Only the interface uses OpenAPI types. Single-feature requests can call services directly. | [design.md](../design.md#33-module-boundaries) |
| Each owner keeps its repository private. | [design.md](../design.md#keep-persistence-private-to-the-feature-that-changes-it) |
| One engine owns shared resources and exposes feature services. | [design.md](../design.md#give-the-engine-one-lifetime-and-several-service-interfaces) |
| Keep lookup independent of file semantics. | [design.md](../design.md#separate-lookup-from-file-transfer) |
| Use durable transfer state for polling. | [daemon-api.md](../design/daemon-api.md#57-polling-durable-resources) |
| Preserve output recovery. | [storage.md](../design/storage.md#45-output-finalization-and-recovery) |
| Only committed changes affect authorship. | [profile.md](../design/profile.md#tie-authorship-to-committed-changes) |

### 4.2 Scope of Impact

Move engine internals, daemon transfer workflows and tests. Preserve paths, migration order, SQLite rows, RocksDB keys, serialized messages, deadlines and peer limits. Existing clients and state need no conversion.

## 5. Steps

| No. | Content | Depends on | Status |
| --- | --- | --- | --- |
| [1](#s-1) | Define the worker interfaces |  | not started |
| [2](#s-2) | Move publication execution | 1 | not started |
| [3](#s-3) | Move subscription execution and output handling | 1 | not started |
| [4](#s-4) | Separate Profile storage from exchange | 1 | not started |
| [5](#s-5) | Close the protocol boundary | 2, 3, 4 | not started |

Run `cargo make test` in `daemon/` after each step. Keep the build green and update design references when their targets move.

<a id="s-1"></a>
### Step 1. Define the worker interfaces

**Locations to change**
[file_exchanger.rs](../../daemon/modules/engine/src/core/negotiator/file/file_exchanger.rs#L44), [profile_exchanger.rs](../../daemon/modules/engine/src/core/negotiator/profile/profile_exchanger.rs#L63) and [node_finder.rs](../../daemon/modules/engine/src/core/negotiator/node/node_finder.rs#L25).

**What to do**
Capture baseline wire fixtures and reopen scenarios. Give exchange workers internal operations for advertising, reading and accepting blocks and fetching or serving snapshots. Supply implementations at engine assembly. Keep shutdown in the current owner until each handover.

**Completion criterion**
Loopback exchanges pass through the new interfaces. A worker test can supply blocks and snapshots without opening a feature repository.

<a id="s-2"></a>
### Step 2. Move publication execution

**Locations to change**
[store.rs](../../daemon/modules/engine/src/core/negotiator/file/file_publisher/store.rs#L469) and [repo.rs](../../daemon/modules/engine/src/core/negotiator/file/file_publisher/repo.rs#L14). Move encoding, staging and the private repository under `service/publication/`.

**What to do**
Transfer ownership of encoder tasks from FileExchanger to the publication service. Preserve commit order, duplicate rejection, shared-root blocks, retries and reconciliation. Identify successful commit and removal outcomes for future Profile updates without changing signed lists.

**Completion criterion**
Offset recovery, changed Library file rejection, duplicate commit rejection, shared-root reclamation and removal tests pass. Canceled imports produce no committed change.

<a id="s-3"></a>
### Step 3. Move subscription execution and output handling

**Locations to change**
[store.rs](../../daemon/modules/engine/src/core/negotiator/file/file_subscriber/store.rs#L307), [repo.rs](../../daemon/modules/engine/src/core/negotiator/file/file_subscriber/repo.rs#L13) and [server.rs](../../daemon/entrypoints/daemon/src/server.rs#L829). Move decoding, locks, recovery and the private repository under `service/subscription/`.

**What to do**
Transfer decoder shutdown to the subscription service. Give the service control of cancellation, terminal checks, output access and optional deletion. Return an open reader and metadata for HTTP range handling. Preserve per-destination locking, non-replacing placement, cleanup retries and block reference checks. Remove the temporary deletion workflow. Exercise cancellation and deletion through both the service and the router. Reopen state during finalization and attempt a competing reservation.

**Completion criterion**
Finalization rejects cancellation and deletion. An output deletion error other than a missing file leaves the row available for retry. The router does not open or delete output paths.

<a id="s-4"></a>
### Step 4. Separate Profile storage from exchange

**Locations to change**
[profile_store.rs](../../daemon/modules/engine/src/core/negotiator/profile/profile_store.rs#L36) and [repo.rs](../../daemon/modules/engine/src/core/negotiator/profile/profile_store/repo.rs#L54). Move keys and the private repository under `service/profile/`.

**What to do**
Keep signing, draft serialization, active selection and replacement checks in the feature. Give the exchanger access to verified snapshot operations only. Preserve the distinction between local and fetched Profiles.

**Completion criterion**
Reopening retains the active Profile and its key. A fetched snapshot cannot replace a local identity. Fetch and serving tests pass without direct repository access.

<a id="s-5"></a>
### Step 5. Close the protocol boundary

**Locations to change**
[negotiator.rs](../../daemon/modules/engine/src/core/negotiator.rs#L1), [node_finder_repo.rs](../../daemon/modules/engine/src/core/negotiator/node/node_finder_repo.rs#L46), [service.rs](../../daemon/modules/engine/src/service.rs#L282) and [Makefile.toml](../../daemon/Makefile.toml#L16).

**What to do**
Move lookup and exchange modules to `core/node_finder`, `core/file_exchanger` and `core/profile_exchanger`. Keep routing storage private to lookup. Stop exchange consumers before closing feature resources. Extend lint to reject concrete service dependencies from workers and delete transitional exports.

**Completion criterion**
The old negotiator module is gone. No worker imports a concrete service. Shutdown, restart, codec and two-daemon tests pass.

## 6. Acceptance Verification

Run from the repository root with Web dependencies and the Playwright Chromium browser installed.

| Criterion | Command | Expected result |
| --- | --- | --- |
| 1 | `cd daemon && cargo make test` | Direct service and router tests agree on cancellation and deletion for unknown, active, finalizing and terminal rows. Both retain the output by default and remove it on explicit request. |
| 2 | `cd daemon && cargo make test` | Reopen tests reconcile the staged offset, reject a competing reservation during finalization, recover the output, retain referenced blocks and verify the original Profile signature. |
| 3 | `cd daemon && cargo make lint` | Forbidden dependency fixtures fail as intended and the production tree passes without migration exceptions. |
| 4 | `cd daemon && cargo make test` | Codec fixtures from the baseline decode unchanged and the loopback file and Profile exchanges pass. |
| 5 | `(cd daemon && cargo build -p omnius-axus-daemon) && (cd ui-web && npm run test:e2e)` | The browser flow passes against the rebuilt daemon. |
