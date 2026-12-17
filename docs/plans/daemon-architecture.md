# Isolate the HTTP Interface

## 1. About This Plan

Separate HTTP adaptation from daemon workflows and guard the dependency direction.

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

Clients can keep using the same requests while transfer and authentication rules move behind a transport-independent boundary.

### 2.1 Completion Criteria

1. Handwritten references to the generated crate stay in the daemon interface. Use cases cannot depend on the handwritten daemon interface. The engine cannot depend on the daemon or the generated crate.
2. Setup, session transport, Origin checks, static fallback and unknown API paths retain their responses.
3. Transfer requests preserve status codes, error fields and streaming headers across generated and handwritten routes.
4. The two-daemon browser flow still transfers the file.

### 2.2 Non-goals

Keep the generator, schema, generated crate, P2P protocol and Web client unchanged. Leave feature ownership and database layout intact during this move.

## 3. Current State

[server.rs](../../daemon/entrypoints/daemon/src/server.rs#L23) imports the generated models. The same module [selects publication sources](../../daemon/entrypoints/daemon/src/server.rs#L262), builds output paths in [server.rs](../../daemon/entrypoints/daemon/src/server.rs#L474) and deletes files in [server.rs](../../daemon/entrypoints/daemon/src/server.rs#L562).
The [router](../../daemon/entrypoints/daemon/src/server.rs#L631) combines generated handlers with handwritten auth and content routes.
These decisions cannot be exercised independently of HTTP through the current handlers.

## 4. Change Approach

First capture what clients see. Move the router and split handlers by tag, keeping the generated crate intact. Extract workflows that currently combine local checks and engine calls into temporary daemon use cases with transport-neutral inputs.

### 4.1 Assumed Decisions

| Decision | Source |
| --- | --- |
| Only the interface uses OpenAPI types. Single-feature requests can call services directly. | [design.md](../design.md#33-module-boundaries) |
| HTTP conversion belongs to the interface. | [daemon-api.md](../design/daemon-api.md#keep-http-conversion-at-the-edge) |
| Keep large bodies on handwritten routes. | [daemon-api.md](../design/daemon-api.md#let-handwritten-routes-carry-file-bytes) |

### 4.2 Scope of Impact

Only handwritten daemon modules, their tests and workspace checks change. Existing URLs, JSON fields, configuration, upload offsets and durable state remain compatible.

## 5. Steps

| No. | Content | Depends on | Status |
| --- | --- | --- | --- |
| [1](#s-1) | Capture the HTTP contract |  | not started |
| [2](#s-2) | Move the router and enforce dependencies | 1 | not started |
| [3](#s-3) | Separate transport concerns | 2 | not started |
| [4](#s-4) | Group routes by tag and extract workflows | 3 | not started |

Run `cargo make test` in `daemon/` after each step. Keep the build green and update design references when their targets move.

<a id="s-1"></a>
### Step 1. Capture the HTTP contract

**Locations to change**
[server.rs](../../daemon/entrypoints/daemon/src/server.rs#L1185) (router tests).

**What to do**
Use [OpenAPI](../../daemon/openapi.yaml#L14) as the contract. Extend router tests with malformed and partial uploads, offset mismatch, full and ranged output, ETag revalidation and both values of `deleteOutput`. Capture status, body fields and headers before moving code.

**Completion criterion**
The tests pass on the original handlers, including a conflict with `receivedBytes` and an unchanged output after default deletion.

<a id="s-2"></a>
### Step 2. Move the router and enforce dependencies

**Locations to change**
[main.rs](../../daemon/entrypoints/daemon/src/main.rs#L8), [server.rs](../../daemon/entrypoints/daemon/src/server.rs#L45), [executor.rs](../../daemon/entrypoints/daemon/src/executor.rs#L13) and [Makefile.toml](../../daemon/Makefile.toml#L16). Add `interface/server.rs` and a workspace dependency check.

**What to do**
Move the handwritten server under `interface/`. Add a lint task for the three dependency rules in §2.1. Include negative fixtures for a generated import outside the interface, a use case importing a handwritten HTTP adapter and an engine dependency on each entrypoint. Cover aliases, re-exports and qualified paths. Include the task in `lint`.

**Completion criterion**
The daemon starts through the moved router. Each negative fixture fails its rule and a valid direct service call passes.

<a id="s-3"></a>
### Step 3. Separate transport concerns

**Locations to change**
[server.rs](../../daemon/entrypoints/daemon/src/server.rs#L61), [server.rs](../../daemon/entrypoints/daemon/src/server.rs#L665) and [server.rs](../../daemon/entrypoints/daemon/src/server.rs#L896). Add `interface/error.rs`, `middleware/`, `session.rs` and `web.rs`.

**What to do**
Centralize HTTP errors and credential extraction. Preserve middleware order, session transport, static fallback outside the API and the shared router used by tests and production.

**Completion criterion**
Cross-origin writes using a Cookie remain forbidden. Bearer login, static fallback and unknown API tests pass.

<a id="s-4"></a>
### Step 4. Group routes by tag and extract workflows

**Locations to change**
[server.rs](../../daemon/entrypoints/daemon/src/server.rs#L254), [server.rs](../../daemon/entrypoints/daemon/src/server.rs#L418) and [server.rs](../../daemon/entrypoints/daemon/src/server.rs#L767). Add `interface/features/` and `usecase/`.

**What to do**
Group authentication, health, Library, publication and subscription handlers by tag. Keep stream parsing and response headers beside their handlers. Move source resolution with publication creation and output cleanup with subscription removal into callable workflows. Pass engine results through to the interface for HTTP mapping.

**Completion criterion**
A test invokes each extracted workflow without a router. The router suite passes with no direct filesystem deletion in a handler.

## 6. Acceptance Verification

Run from the repository root with Web dependencies and the Playwright Chromium browser installed.

| Criterion | Command | Expected result |
| --- | --- | --- |
| 1 | `cd daemon && cargo make lint` | Fixtures reject OpenAPI references outside the interface, use case imports of handwritten interface code and engine imports of both entrypoints, including indirect names. Production code passes without exemptions. |
| 2 | `cd daemon && cargo make test` | Router tests pass for first and repeated setup, Cookie and Bearer requests, cross-origin rejection and both fallback paths. |
| 3 | `cd daemon && cargo make test` | Offset conflicts report the received count. Range, conditional download, cancellation and deletion cases pass. |
| 4 | `(cd daemon && cargo build -p omnius-axus-daemon) && (cd ui-web && npm run test:e2e)` | The browser flow passes against the rebuilt daemon. |
