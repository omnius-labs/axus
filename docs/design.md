# Axus Design

## 1. About this document

This document covers the overall design of the Axus Rust daemon: how it discovers nodes over the P2P network and publishes and subscribes to files.
The main readers are developers who change the implementation under `daemon/` and AI agents who carry the design decisions forward.
This document assumes the vocabulary of [terms.md](./terms.md#2-terminology). Term definitions are not given here.

### 1.1 Division of responsibilities among documents

| Document or source of truth | Owns |
| --- | --- |
| This document | Scope of the whole project, overall structure, boundaries between concerns, cross-cutting design decisions, overall dependencies |
| [terms.md](./terms.md#2-terminology) | Definitions of project-specific terms, notation, and boundaries with adjacent terms |
| [issues.md](./issues.md) | Clear bugs confirmed in the code and their tracking until fixed |
| [knowledge.md](./knowledge.md) | Confirmed, sourced external knowledge about depends and the OS |
| [plans.md](./plans.md) | List of in-progress implementation plans and their dependencies |
| [reviews.md](./reviews.md) | History of reviews and the transcription state of their findings |
| [daemon-api.md](./design/daemon-api.md#1-about-this-document) | Lifecycle of the daemon, configuration boundaries, REST resources, authentication, static serving, reach |
| [web-client.md](./design/web-client.md#1-about-this-document) | Screens, routes, polling, and the build of the browser client |
| [ci.md](./design/ci.md#1-about-this-document) | Triggers, change scope, jobs, the platform split, the merge gate, and the dependency audit of the continuous integration |
| [rocketpack.md](./design/rocketpack.md#1-about-this-document) | Generation of RocketPack types, migration conventions of the wire format |
| [session.md](./design/session.md#1-about-this-document) | transport, Session establishment, use separation, shutdown |
| [node-finder.md](./design/node-finder.md#1-about-this-document) | Node lookup, information propagation, distance calculation, lookup state |
| [file-transfer.md](./design/file-transfer.md#1-about-this-document) | Publishing and subscribing to files, Merkle structure, output reservation, block exchange protocol, block verification |
| [storage.md](./design/storage.md#1-about-this-document) | Persistence of metadata, blocks, and output files, finalization and reclamation, recovery after failure, migration |
| [trust-security.md](./design/trust-security.md#1-about-this-document) | Session authentication, node identity, and transport security |
| [profile.md](./design/profile.md#1-about-this-document) | Profile identity, the signed body, FileRefs, trust and block lists, messages, update rules |
| [profile-exchanger.md](./design/profile-exchanger.md#1-about-this-document) | Lookup, exchange, serving, and refresh of Profiles |
| [web-of-trust.md](./design/web-of-trust.md#1-about-this-document) | Evaluation of the trust and block lists and the states derived from them |
| [core-rs docs/coding/rust](https://github.com/omnius-labs/core-rs/tree/main/docs/coding/rust) | Rust structure and testing conventions. `daemon/refs/core-rs` pins the version that applies |
| [README.md](../README.md) | Project overview, setup, development procedures |
| [openapi.yaml](../daemon/openapi.yaml) | REST API paths, schemas, and status codes |
| [entrypoints/interface](../daemon/entrypoints/interface) | Rust interface generated from OpenAPI |
| [.rpf files](../daemon/rpfs/) | Definitions of types and field numbers encoded with RocketPack |
| [Rust sources](../daemon) | Byte-level formats, constants, dependency versions |

This document does not hold an exhaustive API list, the RocketPack field numbers, setup procedures, or known bugs.
The generated `entrypoints/interface` is subject to review but is not an edit target for design changes.

### 1.2 Tenses used in this document

The body describes, in the present tense, the design that Axus satisfies.
The implementation status is consolidated in each detailed design document's "Current status and remaining work" section.
To find out what runs now, read §6 first; for concern-specific details, read the "Current status and remaining work" section of the corresponding detailed document.

## 2. What the Axus daemon is

Axus is a P2P file distribution service that runs on personal servers and PCs.
It is developed as open source, with the aims of enabling safe and cheap file sharing between individuals and removing the single point of failure in BitTorrent search.
The daemon combines, in one process, one node's network connections, node lookup, file encoding and decoding, persistent state, and the REST API and browser client it serves on one origin.
One operator runs the node on an always-on host and operates it from a browser on the same LAN or through a VPN.

### 2.1 Out of scope

- TLS termination, certificate issuance, and reverse-proxy configuration are not covered; the API is reached over plain HTTP on the LAN or through a VPN.
- Multiple operators and roles are not covered; the daemon has one owner.
- The operational infrastructure, including distribution, monitoring, and backup, is not covered.
- The internal design of `core-rs` is not covered; only the contract as seen from Axus is.
- The complete wire format of the REST API and RocketPack is left to each source of truth.

Keeping these out of scope means the design documents carry no certificate lifecycle, no permission model, no deployment topology, and no copies of externally defined formats.

## 3. Overall structure

### 3.1 Components and directory map

| Path | package | Role |
| --- | --- | --- |
| [daemon/entrypoints/daemon](../daemon/entrypoints/daemon) | `omnius-axus-daemon` | CLI, configuration, process lifecycle, REST API implementation |
| [daemon/entrypoints/interface](../daemon/entrypoints/interface) | `omnius-axus-interface` | axum router and types generated from OpenAPI; not edited by hand |
| [daemon/modules/engine](../daemon/modules/engine) | `omnius-axus-engine` | Owner authentication, Library access, transfers, Profiles, P2P runtime and persistence |
| [daemon/refs/core-rs](../daemon/refs/core-rs) | `omnius-core-*` | Shared foundations: time, IDs, signatures, serialization, migration |
| `ui-web/` | (none) | Vite build of the browser client; served by the daemon |

`daemon/` is the root of the Cargo workspace and builds the required core-rs crates directly as workspace members.

### 3.2 Flow of processing

The daemon assembles the application once per process. The interface answers a request by calling one engine service.

```mermaid
flowchart TD
    Client[Browser] --> HTTP[Daemon interface]
    HTTP --> Web[Static assets]
    HTTP --> Services[Engine services]
    Services --> Local[Owner and Library]
    Services --> Transfers[File publisher and subscriber]
    Services --> Profiles[Profile]
    Services --> Nodes[Node]
    Local --> SQLite[(SQLite)]
    Local --> Files[(File system)]
    Transfers --> Files
    Transfers --> SQLite
    Transfers --> Blocks[(RocksDB)]
    Profiles --> SQLite
    Nodes --> Finder[NodeFinder]
    Exchange[FileExchanger] --> Transfers
    Services --> Fetch[ProfileExchanger]
    Fetch --> Profiles
    Exchange --> Finder
    Fetch --> Finder
    Finder --> SQLite
    Finder --> Sessions[SessionConnector / SessionAccepter]
    Exchange --> Sessions
    Fetch --> Sessions
    Sessions --> TCP[TCP / FramedStream]
    TCP --> Peer[Peer]
```

The browser and API share one listener and origin. A transfer can continue after the HTTP connection closes because its workers and durable state belong to the engine.

### 3.3 Module boundaries

```text
daemon/entrypoints/daemon/src/
    interface/    HTTP adapters: features by API tag, middleware, sessions and web assets
    state.rs      DaemonState and application assembly
    executor.rs   process lifetime
daemon/modules/engine/src/
    service/      Engine, and the auth, library, file, profile and node services
    model/        shared values, constraints and public outcomes
    core/         identity, session and the features below
        node/     lookup and routing
        file/     exchanger, publisher and subscriber
        profile/  exchanger and store
    protocol/     codecs for representations that need conversion
    generated/    RocketPack output
    base/         shared drivers and runtime primitives
```

The interface calls a service directly, even when the service needs several storage operations.
The daemon has no layer between them: once the services resolve Library sources and output paths, no request needs coordination in the daemon.

Callers reach every operation through `service/`. `Engine` exposes one service per feature as a field, such as `engine.auth`.
The `file`, `profile` and `node` services build on the `core` module of the same name, while `auth` and `library` keep their implementation under `service/`.
A rule that needs the configuration or judges an input belongs to the service: credentials, containment in a Library root, file names, size limits and the directories to write to.
A rule that depends on the state of a transfer belongs to `core`, which checks it together with the change.
In `core/file`, the publisher owns staging and encoding, and the subscriber owns decoding and placement. In `core/profile`, the store owns keys and signed snapshots.
The exchangers own the traffic with peers. NodeFinder owns lookup and routing.

Dependencies run from `service` to `core` to `base`.
Within a feature, the exchanger calls the publisher, subscriber or store directly, and none of these refers back to the exchanger.
Exchange workers never receive the entire engine or a repository.

In the daemon, only `interface/` refers to the generated OpenAPI crate, and the engine depends on neither entrypoint.
Cargo enforces the second rule through the crate dependencies. Review keeps the first.
The rule for OpenAPI does not apply to [RocketPack representations](./design/rocketpack.md#2-responsibilities-and-boundaries).

## 4. Design details

| Concern | Owning design document | Boundary with other concerns |
| --- | --- | --- |
| daemon and REST API | [daemon-api.md](./design/daemon-api.md#1-about-this-document) | Owns the engine and external contracts; no P2P protocol |
| browser client | [web-client.md](./design/web-client.md#1-about-this-document) | Renders the API's resources; owns no transfer logic or path |
| RocketPack types | [rocketpack.md](./design/rocketpack.md#1-about-this-document) | Source of truth for wire types; no compiler internal design |
| transport and Session | [session.md](./design/session.md#1-about-this-document) | Authenticates connections and hands them to a use; does not interpret lookup or file messages |
| NodeFinder | [node-finder.md](./design/node-finder.md#1-about-this-document) | Handles the AssetKey-to-NodeProfile mapping; does not interpret file content |
| Publishing and subscribing to files | [file-transfer.md](./design/file-transfer.md#1-about-this-document) | Publishes, subscribes to, and verifies blocks; no lookup algorithm |
| Persistence | [storage.md](./design/storage.md#1-about-this-document) | Persists metadata, blocks, and output files and recovers them; no higher-level protocol |
| trust and security | [trust-security.md](./design/trust-security.md#1-about-this-document) | Defines the guarantees and limits of the Session and the node identity; does not choose individual cryptographic protocols |
| Profile | [profile.md](./design/profile.md#1-about-this-document) | Owns the signed statement of one identity and the data it lists; does not carry blocks or evaluate trust |
| Profile exchange | [profile-exchanger.md](./design/profile-exchanger.md#1-about-this-document) | Turns a Profile ID into a signed body; does not interpret the lists |
| content trust | [web-of-trust.md](./design/web-of-trust.md#1-about-this-document) | Evaluates the lists; does not authenticate the transport or exchange Profiles |

## 5. Design decisions

### 5.1 Decided

#### Separate lookup from file transfer

**Decision**
NodeFinder looks up a NodeProfile for an AssetKey, and FileExchanger uses the result to exchange blocks.

**Rationale**
To keep the dependency direction in which the lookup algorithm does not know the file format, and the publisher and subscriber do not know DHT messages.

#### Keep coordination inside the existing crates

**Decision**
Keep the daemon, generated interface and engine as the three Axus crates. The daemon adapts HTTP to the engine services and the engine enforces each feature's rules for every caller.

**Rationale**
A second caller must be able to publish or cancel a transfer without reproducing HTTP handler logic. Module visibility and crate dependencies allow this separation within one workspace.

**Rejected**
Separate crates for every layer would require public interfaces for internal collaborators. A use case layer in the daemon would mostly forward calls. The one step that spans features, resolving a Library source before publishing it, belongs in the engine, where a caller without HTTP gets it too.
A lint for the reference to the generated crate would need its own checker and fixtures to guard one directory of one crate.

#### Give the engine one lifetime and several service interfaces

**Decision**
`Engine` owns startup, shared resources and shutdown. Callers select a feature service for each operation, and the service owns the rules that hold for every caller.
The engine constructs shared clocks, sleepers and random sources at startup and passes each consumer only the dependencies it needs.
It also constructs FilePublisher, FileSubscriber and ProfileStore and passes them to the exchangers. It stops the exchangers before the components they use.
Security-sensitive randomness retains its production entropy source.

**Rationale**
File and Profile exchanges share Sessions and lookup. A single owner can stop both before releasing their dependencies, while tests can supply controlled time and scheduling.
Encoding, decoding and local storage do not need a peer, so their lifetime does not belong to an exchanger.

**Rejected**
Keeping every operation on `AxusService` would couple each new feature to the common runtime API.
Services that only forward to `core`, with the rules left in the daemon, would add a layer without giving a second caller the rules.
Independent runtimes per feature would duplicate listeners and split the node identity.

#### Group the engine core by feature

**Decision**
`core` has one module per feature: `node`, `file` and `profile`. Each holds both its exchange with peers and its local processing, as separate submodules.

**Rationale**
The exchange and the local processing of one feature serve the same data, and a change to the feature can touch both. Keeping them together leaves one place to look.
Separate submodules with a one-way dependency keep local processing usable and testable without a peer.

**Rejected**
A common parent module for peer negotiation would also hold the publisher, subscriber and store, which do not negotiate with peers.
Separating all exchange modules from all storage modules would split each feature between two places.
Moving the local processing into `service` would turn the thin entry point into the owner of the implementation and require interfaces to invert the dependency from the exchangers.

#### Keep persistence private to the feature that changes it

**Decision**
A feature decides which changes belong together. Its private `repo.rs` owns SQL, migrations, stored representations and transactions.
Internal protocol state such as NodeFinder's routing data stays private to its owner. Shared RocksDB drivers remain in `base`.

**Rationale**
Cancellation, recovery and normal writes must all respect the same state transitions. Public models expose outcomes without granting access to raw writes.

**Rejected**
A shared repository layer with general write access would let callers bypass the owning feature's checks.

### 5.2 Deferred

There are no project-wide deferred decisions.
Concern-local deferred decisions live in the "Design decisions" sections of each detailed design document.

## 6. Current status and remaining work

### 6.1 Current status

Each detailed design document is the source of truth for the implementation status of its concern.
The daemon connects to the configured bootstrap nodes and publishes and subscribes to files through REST.
The daemon's `interface` and the engine's `core` follow the module boundaries in §3.3. In `service`, `Engine`, `auth`, `library` and the published files of `file` follow them too.
The operations on subscribed files, Profiles and the node are still on `AxusService`, and the daemon still builds output paths.
From file publishing to decoding, including P2P transfer between daemons over loopback TCP, is confirmed by engine-internal tests, and the browser flow confirms the same path through the REST API.
The browser client in `ui-web/` covers the setup, login, published files, and subscribed files screens, and a Playwright flow tests it against two daemons.
The Profile foundation is implemented.
ProfileExchanger lookup, exchange, serving, and on-demand fetch are implemented; its periodic refresh and followed set, the Web of Trust, publishing under a Profile, and the Profile API and UI remain.
Their status is in their own documents.

### 6.2 Roadmap

The following order is tentative; only the dependencies in the table must be preserved.
The implementation order follows the data: a Profile must exist before it can be exchanged, and exchanged Profiles must exist before their lists can be evaluated.

| # | Item | Prerequisite dependency |
| --- | --- | --- |
| 1 | Implement the Profile foundation: identity, signed body, key, storage, and updates | - |
| 2 | Implement ProfileExchanger lookup, exchange, and refresh | 1 |
| 3 | Implement the Web of Trust evaluation and the trust display | 1, 2 |

Item 1 is implemented as the Profile foundation. Item 2 is implemented for lookup, exchange, serving, and on-demand fetch; periodic refresh and the followed set remain. Appending and removing FileRefs at a publish commit, the Web of Trust, and the Profile API and UI remain.

For confirmed bugs and fix directions, see [issues.md](./issues.md).
