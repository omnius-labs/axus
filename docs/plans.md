# Axus Implementation Plans

This document covers in-progress work and its dependencies. The procedures of each work live in the child documents, and the post-completion state in the code and the git history.
Add a row when starting work, advance its state, and delete the row and child document once the completion conditions are met and the plan is folded.

## 1. About this document

### 1.1 Division of responsibilities among documents

| Document | Owns |
| --- | --- |
| This document | In-progress work and dependencies |
| [design.md](./design.md#11-division-of-responsibilities-among-documents) | The map of the document family and permanent design decisions |

## 2. List

| Plan | Purpose | Status | Prerequisite |
| --- | --- | --- | --- |
| [daemon-architecture](./plans/daemon-architecture.md) | Preserve HTTP responses while isolating transport code | not started | - |
| [engine-services](./plans/engine-services.md) | Run feature services under one engine lifetime | not started | daemon-architecture |
| [engine-local-services](./plans/engine-local-services.md) | Enforce authentication and path rules for direct callers | not started | engine-services |
| [engine-transfer-architecture](./plans/engine-transfer-architecture.md) | Keep transfer state and recovery independent of peer exchange | not started | engine-local-services |
| [remove-testcontainers-audit-ignores](./plans/remove-testcontainers-audit-ignores.md) | The dependency audit drops the testcontainers ignores after its harness leaves the daemon workspace | not started | - |
