# Show Whose Files a Node Can Trust

## 1. About This Plan

Let the owner state whom they trust, publish files under that identity, and see the trust state of the author of a file.

### 1.1 Document Responsibilities

| Document | Responsibility |
| --- | --- |
| This document | Order of the work and acceptance checks |
| [Profile](../design/profile.md#1-about-this-document) | The signed body, its lists and the update rules |
| [Web of Trust](../design/web-of-trust.md#1-about-this-document) | The evaluation and the states |
| [ProfileExchanger](../design/profile-exchanger.md#1-about-this-document) | Fetch and refresh of Profiles |
| [Daemon API](../design/daemon-api.md#1-about-this-document), [browser client](../design/web-client.md#1-about-this-document) | The REST resources and the screens |

### 1.2 Creation Date and Target Commit

Created 2027-01-02 against `432f597aa3cc528080abad24f3bf547a2cafc1fb`.

## 2. Purpose and Completion Criteria

An owner who uses only the browser can tell which files come from authors they trust.

### 2.1 Completion Criteria

1. The browser creates and activates a Profile and edits its trust and block lists.
2. A file published from any entry point is listed by the Profile that was active when it was published, also after a restart during the publish.
3. The states of the evaluation follow [web-of-trust.md §4](../design/web-of-trust.md#4-evaluation), and a followed Profile is fetched again without a request by the owner.
4. The browser shows the author and the state of a file, and warns before subscribing to one from an author who is not trusted.

### 2.2 Non-goals

File search, writing messages, renaming or deleting a Profile, and a mode that refuses untrusted authors are not part of this work.

## 3. Current State

The browser and the REST API reach the Profiles of the owner through [ProfileService](../../daemon/modules/engine/src/service/profile.rs).
No code adds a published file to a Profile, and nothing evaluates the trust lists or refreshes a fetched Profile.

## 4. Change Approach

Each step reaches the browser before the next one starts, so that the lists have real entries when the evaluation is built.
Only step 1 is specified here. The details of a later step are decided before it starts and then added to this document.

### 4.1 Assumed Decisions

| Decision | Source |
| --- | --- |
| An update sends the complete draft and the version it was made from. | [profile.md](../design/profile.md#update-a-profile-with-a-complete-draft-and-the-version-it-was-made-from) |
| One active Profile is the author and the trust root. | [profile.md](../design/profile.md#one-active-profile-governs-publishing-and-trust) |
| The engine, not a client, records who published a file. | [profile.md](../design/profile.md#tie-authorship-to-committed-changes) |
| Trust is a state that each node computes for itself. | [web-of-trust.md](../design/web-of-trust.md#trust-is-evaluated-locally-from-signed-profiles) |

### 4.2 Scope of Impact

Step 1 adds REST resources and screens and changes the Rust API of the Profile update. The signed body, the exchange with peers, the configuration and the stored data keep their formats.

## 5. Steps

| No. | Content | Depends on | Status |
| --- | --- | --- | --- |
| [1](#s-1) | Profiles in the REST API and the browser |  | done |
| 2 | Published files in the active Profile | 1 | not started |
| 3 | The evaluation and the refresh of followed Profiles | 1 | not started |
| 4 | The author and the trust state in the browser | 2, 3 | not started |

<a id="s-1"></a>
### Step 1. Profiles in the REST API and the browser

**What to do**
Reject an update made from an old version in the engine. Add the operations to list, create, read, update and activate the owner's Profiles to `openapi.yaml`, and add a list and a detail screen.
An ID is added to a list after a check of its form only. Fetching and showing the Profile of another owner belongs to step 3, where a Profile that was not fetched is visible as such.
The detail screen edits the trust and block lists. It shows the number of FileRefs and messages and sends them back unchanged.

**Completion criterion**
The browser flow creates a Profile, activates it, and adds an ID to its trust list and moves it to the block list. An update from an old version answers `409` and changes nothing.

## 6. Acceptance Verification

Run from the repository root with Web dependencies and the Playwright Chromium browser installed. The checks of a later step are added with its details.

| Criterion | Command | Expected result |
| --- | --- | --- |
| 1 | `cd daemon && cargo make test` | The tests of the Profile store and of the Profile handlers pass. |
| 1 | `(cd daemon && cargo build -p omnius-axus-daemon) && (cd ui-web && npm run test:e2e)` | The browser flow passes, including the Profile screens. |

## 7. Risks and Rollback

A publish that completes while the detail screen is open makes its next save fail from step 2 on. The screen then reads the Profile again, and the owner repeats the edit.
The REST contract refuses a string that contains HTML, which includes a file name such as `<b>.txt`. Step 2 has to settle this before it adds the names of Library files to a Profile, because such a name would make every later save of that Profile fail.
The pull requests of step 1 build on each other, so they are reverted from the last to the first. No data has to be converted, because no stored format changes.
