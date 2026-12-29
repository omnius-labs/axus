# Separate Engine Lifetime from Feature Operations

## 1. About This Plan

Replace the shared operation surface of `AxusService` with feature services and a single runtime owner.

### 1.1 Document Responsibilities

| Document | Responsibility |
| --- | --- |
| This document | Migration order and acceptance checks |
| [Design overview](../design.md#11-division-of-responsibilities-among-documents) | Document map and cross-cutting decisions |
| [Daemon API](../design/daemon-api.md#2-responsibilities-and-boundaries) | Process and request boundaries |

### 1.2 Creation Date and Target Commit

Created 2026-12-16 against `69269767987a2351f20cad24682b26ec5fa2773c`.
Source links identify the starting code. Follow moved symbols by name during the migration.

## 2. Purpose and Completion Criteria

A caller can start one node, use its features independently and release its listener and stores after a normal stop or a failed start.

### 2.1 Completion Criteria

1. The daemon and tests use `Engine` and its node, publication, subscription and Profile services. No `AxusService` facade remains.
2. A failed start releases acquired resources. A normal shutdown joins exchange workers before their dependencies stop.
3. A pair of engines can discover peers, exchange files and fetch signed Profiles without an HTTP server.
4. Public transfer models do not expose store views or repository handles.

### 2.2 Non-goals

Keep the exchange algorithms, wire representations and storage implementations intact. Do not introduce a job registry or a separate runtime per service.

## 3. Current State

[service.rs](../../daemon/modules/engine/src/service.rs#L43) owns both exchangers, the finder and the Profile store.
Its [constructor](../../daemon/modules/engine/src/service.rs#L70) creates shared dependencies and workers, and its [operations](../../daemon/modules/engine/src/service.rs#L205) span unrelated features.
[model.rs](../../daemon/modules/engine/src/model.rs#L7) defines the public file values, and stored records are converted at the service boundary. A caller must depend on a combined API even when using just one feature.

## 4. Change Approach

Separate public values first. Extract runtime assembly and then migrate callers using a temporary forwarding facade. Remove the facade in the same migration.

### 4.1 Assumed Decisions

| Decision | Source |
| --- | --- |
| `daemon-architecture` is done | [Preceding plan](./daemon-architecture.md#21-completion-criteria) |
| One engine owns shared resources and exposes feature services. | [design.md](../design.md#give-the-engine-one-lifetime-and-several-service-interfaces) |
| Stop workers before releasing their dependencies. | [daemon-api.md](../design/daemon-api.md#3-process-lifecycle) |
| Only the interface uses OpenAPI types. Single-feature requests can call services directly. | [design.md](../design.md#33-module-boundaries) |
| Use generated values directly where the representation fits. | [rocketpack.md](../design/rocketpack.md#2-responsibilities-and-boundaries) |

### 4.2 Scope of Impact

The Rust API changes for direct engine consumers. Migrate in-tree callers together. HTTP and P2P clients, the state directory, stored identities and configuration require no conversion.

## 5. Steps

| No. | Content | Depends on | Status |
| --- | --- | --- | --- |
| [1](#s-1) | Separate feature values from store views |  | in progress |
| [2](#s-2) | Extract engine construction and teardown |  | not started |
| [3](#s-3) | Expose feature services | 1, 2 | not started |
| [4](#s-4) | Migrate daemon and test callers | 3 | not started |

Run `cargo make test` in `daemon/` after each step. Keep the build green and update design references when their targets move.

<a id="s-1"></a>
### Step 1. Separate feature values from store views

**Locations to change**
[model.rs](../../daemon/modules/engine/src/model.rs#L7), [service.rs](../../daemon/modules/engine/src/service.rs#L253) and [subscribed_file_record.rs](../../daemon/modules/engine/src/core/negotiator/file/model/subscribed_file_record.rs#L8).

**What to do**
The public transfer values and outcomes are defined in `model/`, and the stored `*Record` types are converted at the service boundary. FileRef and Profile message types stay in direct use. What remains is to extend the boundary lint with a failing re-export fixture.

**Completion criterion**
Public callers can inspect status and byte counts without importing a store view. Model and codec tests pass.

<a id="s-2"></a>
### Step 2. Extract engine construction and teardown

**Locations to change**
[service.rs](../../daemon/modules/engine/src/service.rs#L60), [service.rs](../../daemon/modules/engine/src/service.rs#L282) and [lib.rs](../../daemon/modules/engine/src/lib.rs#L9). Add `engine.rs` for runtime ownership.

**What to do**
Move configuration validation, node identity, shared clock, sleeper, random sources and Session assembly into engine startup. Inject test dependencies without weakening production entropy. Track acquired resources across failed starts. Keep the old entry point forwarding during the move.

**Completion criterion**
Invalid configuration starts no worker. Injected failures after listener, finder and exchanger startup leave no worker, open pool or bound port behind.

<a id="s-3"></a>
### Step 3. Expose feature services

**Locations to change**
[service.rs](../../daemon/modules/engine/src/service.rs#L205) and [service.rs](../../daemon/modules/engine/src/service.rs#L294). Add `service/{node,publication,subscription,profile}.rs`.

**What to do**
Expose the local NodeProfile, transfer operations and Profile lifecycle through separate service handles. Share runtime resources, delegate to the existing stores and keep worker control private. Exercise both file transfer and Profile fetch with two engines.

**Completion criterion**
Both exchanges use the same node identity and listener per engine. Stopping the engine joins both exchangers before the finder and closes the Profile store last.

<a id="s-4"></a>
### Step 4. Migrate daemon and test callers

**Locations to change**
[state.rs](../../daemon/entrypoints/daemon/src/state.rs#L50), [service.rs](../../daemon/modules/engine/src/service.rs#L603), [terms](../terms.md#2-terminology) and [daemon status](../design/daemon-api.md#10-current-status-and-remaining-work).

**What to do**
Replace the facade and its options in daemon assembly and test helpers. Route each operation to its service. Remove forwarding methods and refresh the glossary and lifecycle references.

**Completion criterion**
No production or test caller uses the old facade. The active Profile entry in `terms.md` identifies the new accessor.

## 6. Acceptance Verification

Run from the repository root.

| Criterion | Command | Expected result |
| --- | --- | --- |
| 1 | `git grep -n -w AxusService -- daemon/entrypoints/daemon/src daemon/modules/engine/src` | No matches (exit 1). |
| 2 | `cd daemon && cargo make test` | Failure injection at each worker startup boundary permits immediate reopen of the same state and listener. Shutdown order assertions pass. |
| 3 | `cd daemon && cargo make test` | Loopback tests reach the requested file and Profile through the feature interfaces. |
| 4 | `cd daemon && cargo make lint` | The dependency check rejects a public re-export from a store and accepts the approved RocketPack models. |

## 7. Risks and Rollback

A downstream Rust caller built against the old facade cannot compile against the replacement.
Keep that caller pinned to its previous revision until it adopts the service interfaces. To roll back a deployment, restore the matching daemon and engine together. Existing state requires no downgrade.
