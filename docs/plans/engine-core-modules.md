# Group the Engine Core by Feature

## 1. About This Plan

Dissolve `core/negotiator` into one module per feature and separate local file processing from peer exchange.

### 1.1 Document Responsibilities

| Document | Responsibility |
| --- | --- |
| This document | Migration order and acceptance checks |
| [Design overview](../design.md#11-division-of-responsibilities-among-documents) | Document map and cross-cutting decisions |
| [File transfer](../design/file-transfer.md#2-responsibilities-and-boundaries) | Roles of the publisher, subscriber and exchanger |

### 1.2 Creation Date and Target Commit

Created 2027-01-02 against `eeb38133b1b1785aafbd5a9bef2330b1e8225aae`.
Source links identify the starting code. Follow moved symbols by name during the migration.

## 2. Purpose and Completion Criteria

Publishing and subscribing keep their local processing alive independently of the exchange with peers, and a failed start leaves no store open.
A developer finds everything about one feature in one directory.

### 2.1 Completion Criteria

1. `core` contains `identity`, `session`, `node`, `file` and `profile`, and the engine source has no `negotiator` module or path.
2. The publisher, subscriber and Profile store do not refer to an exchanger, and `core` does not refer to the engine's `service` module.
3. After FileExchanger stops, FilePublisher and FileSubscriber still accept work until their owner stops them.
4. When a component fails to start, the same state directory can be opened again in the same process.
5. The wire definitions, the REST contract and the generated code are unchanged.
6. The two-daemon browser flow still transfers the file.

### 2.2 Non-goals

- Splitting the store and repository files. Each holds one concept, and [the Store keeps the integrity rules and locks together](../design/file-transfer.md#consolidate-the-rewrites-of-metadata-and-block-bodies-in-the-store).
- Replacing `AxusService`. [engine-services](./engine-services.md) covers it, and the module layout does not depend on it.
- Renaming types or state directories. Existing state needs no conversion.

## 3. Current State

[negotiator.rs](../../daemon/modules/engine/src/core/negotiator.rs#L1) only declares `node`, `file` and `profile`.
[file.rs](../../daemon/modules/engine/src/core/negotiator/file.rs#L1) declares the exchange workers next to the publisher and subscriber, and [model.rs](../../daemon/modules/engine/src/core/negotiator/file/model.rs#L1) holds the stored records of both.
[FileExchanger::new](../../daemon/modules/engine/src/core/negotiator/file/file_exchanger.rs#L81) constructs the publisher and subscriber, and its [shutdown](../../daemon/modules/engine/src/core/negotiator/file/file_exchanger.rs#L55) stops them. [AxusService](../../daemon/modules/engine/src/service.rs#L220) reaches them through [accessors](../../daemon/modules/engine/src/core/negotiator/file/file_exchanger.rs#L72) of the exchanger.
ProfileStore already has the intended shape: [AxusService](../../daemon/modules/engine/src/service.rs#L113) opens it, passes it to ProfileExchanger and stops it.
When FileExchanger fails to start, [the cleanup](../../daemon/modules/engine/src/service.rs#L177) stops NodeFinder but not ProfileStore.
Local processing therefore cannot outlive the exchange, and the directory does not show which files belong to which role.

## 4. Change Approach

Change the ownership first, while the files are in place, so that the behavior change stays apart from the moves. Then flatten `negotiator` and divide each feature.

```text
core/
    identity, session
    node/           lookup and routing
    file/
        exchanger/  Sessions, block assignment and choking
        publisher/  encoding, staging and the published records
        subscriber/ decoding, placement and the subscribed records
    profile/
        exchanger/  fetching and serving signed snapshots
        store/      keys, signing and storage
```

The exchangers hold the concrete publisher, subscriber and store types. The dependency already points one way, so no trait is needed.

### 4.1 Assumed Decisions

| Decision | Source |
| --- | --- |
| Group `core` by feature. | [design.md](../design.md#group-the-engine-core-by-feature) |
| The engine constructs and stops the components the exchangers use. | [design.md](../design.md#give-the-engine-one-lifetime-and-several-service-interfaces) |
| Each owner keeps its repository private. | [design.md](../design.md#keep-persistence-private-to-the-feature-that-changes-it) |
| Keep lookup independent of file semantics. | [design.md](../design.md#separate-lookup-from-file-transfer) |

### 4.2 Scope of Impact

Only engine internals, their tests and the design references change. The public API of `AxusService`, the state directory layout, SQLite rows, RocksDB keys, serialized messages and the HTTP contract stay compatible.
The codec in [node.rs](../../daemon/modules/engine/src/protocol/node.rs#L8) imports message types from the node module, so its import path changes.

## 5. Steps

| No. | Content | Depends on | Status |
| --- | --- | --- | --- |
| [1](#s-1) | Move the ownership of the publisher and subscriber |  | not started |
| [2](#s-2) | Flatten the negotiator module | 1 | not started |
| [3](#s-3) | Divide the file and profile modules | 2 | not started |
| [4](#s-4) | Update the design status | 3 | not started |

Run `cargo make lint` and `cargo make test` in `daemon/` after each step. Keep the build green and update design references when their targets move.

<a id="s-1"></a>
### Step 1. Move the ownership of the publisher and subscriber

**Locations to change**
[file_exchanger.rs](../../daemon/modules/engine/src/core/negotiator/file/file_exchanger.rs#L19) and [service.rs](../../daemon/modules/engine/src/service.rs#L58).

**What to do**
Open FilePublisher and FileSubscriber in `AxusService` at their current paths under `file_exchanger/`, and pass them to FileExchanger. Remove the accessors and the state directory from the exchanger and its option.
Stop both exchangers first, then the publisher and subscriber, NodeFinder and ProfileStore. On a failed start, stop every component started so far in the same order.
Move the [startup failure test](../../daemon/modules/engine/src/core/negotiator/file/file_exchanger.rs#L1144) to `AxusService`, and add a test that stops only the exchanger.

**Completion criterion**
With a file in place of the subscriber's directory, `AxusService::new` fails and the publisher's and Profile's stores can be opened again. After the exchanger stops, a file can still be published to its root hash.

<a id="s-2"></a>
### Step 2. Flatten the negotiator module

**Locations to change**
[core.rs](../../daemon/modules/engine/src/core.rs#L1), [negotiator.rs](../../daemon/modules/engine/src/core/negotiator.rs#L1), [service.rs](../../daemon/modules/engine/src/service.rs#L20) and [node.rs](../../daemon/modules/engine/src/protocol/node.rs#L8).
The source links in [file-transfer.md](../design/file-transfer.md#11-division-of-responsibilities-among-documents), [node-finder.md](../design/node-finder.md#11-division-of-responsibilities-among-documents), [profile.md](../design/profile.md#11-division-of-responsibilities-among-documents), [profile-exchanger.md](../design/profile-exchanger.md#11-division-of-responsibilities-among-documents), [session.md](../design/session.md#1-about-this-document) and [storage.md](../design/storage.md#11-division-of-responsibilities-among-documents).

**What to do**
Move `node`, `file` and `profile` directly under `core` and delete `negotiator.rs`. Change only paths, and point every source link in those documents to the new location.

**Completion criterion**
`git grep -n negotiator -- daemon/modules/engine/src` and `git grep -n core/negotiator -- docs/design` find nothing, and the links in `docs/design/` resolve.

<a id="s-3"></a>
### Step 3. Divide the file and profile modules

**Locations to change**
[file.rs](../../daemon/modules/engine/src/core/negotiator/file.rs#L1), [model.rs](../../daemon/modules/engine/src/core/negotiator/file/model.rs#L1) and [profile.rs](../../daemon/modules/engine/src/core/negotiator/profile.rs#L1).
The source links to the file and profile modules in the documents of Step 2.

**What to do**
Move the files into the submodules shown in §4. Place the published records with the publisher, and the subscribed records and the block write result with the subscriber.
Move `FetchedProfileReplaceResult` out of [repo.rs](../../daemon/modules/engine/src/core/negotiator/profile/profile_store/repo.rs#L36), because [profile_exchanger.rs](../../daemon/modules/engine/src/core/negotiator/profile/profile_exchanger.rs#L27) imports it from there. Expose from each submodule only what its callers use, and keep every repository private.

**Completion criterion**
`file.rs` declares only `exchanger`, `publisher` and `subscriber`, `profile.rs` declares only `exchanger` and `store`, and no shared `model` module remains under `file`. The links in `docs/design/` resolve.

<a id="s-4"></a>
### Step 4. Update the design status

**Locations to change**
[Current status](../design.md#61-current-status) in `docs/design.md`.

**What to do**
Remove the description of the old layout and ownership from the current status.

**Completion criterion**
`git grep -n core/negotiator -- docs/design.md` finds nothing, and the current status describes `core` with the modules of §4.

## 6. Acceptance Verification

Run from the repository root with Web dependencies and the Playwright Chromium browser installed.

| Criterion | Command | Expected result |
| --- | --- | --- |
| 1 | `ls daemon/modules/engine/src/core; git grep -n negotiator -- daemon/modules/engine/src` | The listing shows only the five modules, and the search has no matches. |
| 2 | `cd daemon/modules/engine/src/core && git grep -nE 'exchanger::' -- file/publisher.rs file/publisher file/subscriber.rs file/subscriber profile/store.rs profile/store; git grep -nE 'crate::service\|^    service::' -- .` | No matches. |
| 3 | `cd daemon && cargo make test` | The test that stops only the exchanger publishes a file afterwards. |
| 4 | `cd daemon && cargo make test` | The startup failure test reopens the stores of the publisher and the Profile. |
| 5 | `git diff --exit-code eeb38133b1b1785aafbd5a9bef2330b1e8225aae -- daemon/rpfs daemon/openapi.yaml daemon/entrypoints/interface daemon/modules/engine/src/generated` | No difference, apart from changes merged from outside this plan. |
| 6 | `(cd daemon && cargo build -p omnius-axus-daemon) && (cd ui-web && npm run test:e2e)` | The browser flow passes against the rebuilt daemon. |
