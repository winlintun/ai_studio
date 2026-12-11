# AI Studio v2 - Bug Audit Log

Audit date: 2026-12-12
Scope: React workbench, Rust server, agent loop, session store, and desktop shell
Status: Findings only - no implementation changes made

## E-001 - Chat stream abort does not cancel backend work

- Severity: High
- Evidence:
  - [App.tsx](/home/winlintun/Desktop/ai_sudio/ai-sudio/frontend/src/App.tsx:279) aborts the browser fetch through `AbortController`.
  - [api.rs](/home/winlintun/Desktop/ai_sudio/ai-sudio/crates/server/src/api.rs:278) starts `AgentRunner::run_turn` in a background task with no cancellation handle or connection-bound signal.
- Reproduction:
  1. Send a chat prompt that starts a tool or provider stream.
  2. Click `Stop`.
  3. Observe the frontend stops receiving events.
  4. The backend agent loop can continue executing tools or waiting for approval.
- Impact: Expensive model/tool work continues after the user explicitly stopped it; a stopped request may still modify workspace files or consume provider resources.
- Suggested test: Mock a long provider stream and tool call, abort the HTTP request, then assert no further provider/tool work occurs and the pending approval is released.

## E-002 - Agent loop failures can close the SSE stream without an error event

- Severity: High
- Evidence:
  - [api.rs](/home/winlintun/Desktop/ai_sudio/ai-sudio/crates/server/src/api.rs:278) discards `run_turn(...).await` with `let _ = ...`.
  - [agent.rs](/home/winlintun/Desktop/ai_sudio/ai-sudio/crates/core/src/agent.rs:69) can return after session-store or provider errors outside the provider error branch.
- Reproduction:
  1. Make session directory unwritable or force an append/load failure.
  2. Start `/api/chat/stream`.
  3. The response can end after `turn_start` or with no terminal event.
- Impact: The UI remains stuck or silently loses the last turn because `error`/`done` is not guaranteed.
- Suggested test: Corrupt session storage or force append failure and assert the stream emits a structured `error` event plus terminal state.

## E-003 - Approval submission ignores HTTP failures

- Severity: High
- Evidence:
  - [api.ts](/home/winlintun/Desktop/ai_sudio/ai-sudio/frontend/src/api.ts:92) calls the approval endpoint but does not inspect `res.ok` or parse the error body.
- Reproduction:
  1. Trigger a tool approval.
  2. Use an unknown approval ID or stop/restart the server.
  3. Click Allow or Deny.
- Impact: The UI reports no failure and removes the approval card even though the backend decision was not accepted.
- Suggested test: Return 404 and 500 mock approval responses; assert an actionable error banner appears and the approval remains visible until a successful decision.

## E-004 - Task and memory mutations do not surface backend errors

- Severity: Medium
- Evidence:
  - [api.ts](/home/winlintun/Desktop/ai_sudio/ai-sudio/frontend/src/api.ts:176) `createTask` ignores non-2xx responses.
  - [api.ts](/home/winlintun/Desktop/ai_sudio/ai-sudio/frontend/src/api.ts:184) `updateTaskStatus` ignores non-2xx responses.
  - [api.ts](/home/winlintun/Desktop/ai_sudio/ai-sudio/frontend/src/api.ts:198) `appendMemory` ignores non-2xx responses.
- Reproduction:
  1. Make `tasks.json` unwritable or memory storage fail.
  2. Add a task, change a task status, or append memory.
- Impact: UI handlers refresh state and may appear successful while no data was persisted.
- Suggested test: Mock 400/500 responses for each mutation and assert their promises reject and the UI shows the server error.

## E-005 - Provider/model/session failures are silently converted to empty lists

- Severity: Medium
- Evidence:
  - [api.ts](/home/winlintun/Desktop/ai_sudio/ai-sudio/frontend/src/api.ts:42) returns `[]` when model listing fails.
  - [api.ts](/home/winlintun/Desktop/ai_sudio/ai-sudio/frontend/src/api.ts:49) returns `[]` when session listing fails.
  - [api.ts](/home/winlintun/Desktop/ai_sudio/ai-sudio/frontend/src/api.ts:59) returns `[]` when session messages cannot be loaded.
- Reproduction:
  1. Stop Ollama or point the provider to an unreachable endpoint.
  2. Refresh the workbench.
- Impact: Real provider/server outages look like a provider with no models or an empty chat history.
- Suggested test: Mock 502/500 responses and verify visible error text instead of empty-state success copy.

## E-006 - Invalid memory scope silently writes to project memory

- Severity: Medium
- Evidence:
  - [workbench.rs](/home/winlintun/Desktop/ai_sudio/ai-sudio/crates/server/src/workbench.rs:101) treats every scope except exactly `"global"` as project memory.
- Reproduction:
  1. POST `/api/memory` with `"scope":"invalid"` and a note.
  2. The note is appended to project memory instead of being rejected.
- Impact: API clients can misroute secrets or configuration notes with no validation error.
- Suggested test: POST invalid scopes and assert `400 Bad Request`; only `global` and `project` must be accepted.

## E-007 - Git status and diff failures are rendered as a clean repository

- Severity: Medium
- Evidence:
  - [api.rs](/home/winlintun/Desktop/ai_sudio/ai-sudio/crates/server/src/api.rs:350) maps both git command failures to `unwrap_or_default()`.
  - [App.tsx](/home/winlintun/Desktop/ai_sudio/ai-sudio/frontend/src/App.tsx:1130) uses `gitDiff.status || "Clean working tree"`.
- Reproduction:
  1. Set workspace to a directory that is not a Git repository.
  2. Refresh Git status.
- Impact: The UI displays "Clean working tree" even though git inspection failed.
- Suggested test: Mock `git status` and `git diff` failures and verify separate status/error text rather than success copy.

## E-008 - Forge and GGUF stop operations do not validate HTTP results

- Severity: Medium
- Evidence:
  - [api.ts](/home/winlintun/Desktop/ai_sudio/ai-sudio/frontend/src/api.ts:249) reads forge JSON without checking `res.ok`.
  - [api.ts](/home/winlintun/Desktop/ai_sudio/ai-sudio/frontend/src/api.ts:300) sends GGUF stop without checking `res.ok`.
- Reproduction:
  1. Stop GGUF while the backend cannot find the process, or return an HTTP 500 for forge.
  2. Observe success notification despite failed operation.
- Impact: Runtime state may remain running while the UI reports success.
- Suggested test: Mock 404/500 responses and assert these operations reject and surface backend error bodies.


---

## Fix Log (2026-12-12 — Antigravity)

All 8 audit items (`E-001` through `E-008`) have been resolved and verified:

- **E-001:** Wrapped `/api/chat/stream` SSE stream in `AbortOnDropStream` (`crates/server/src/api.rs`) which aborts the spawned `AgentRunner::run_turn` task and removes any owned `pending_approvals` entries immediately when the client disconnects/aborts; frontend `Stop` clears pending approval & streaming buffers.
- **E-002:** `/api/chat/stream` now captures `Err(err)` from `run_turn(...)` and emits structured `AgentEvent::Error` plus terminal `AgentEvent::Done` frames before closing the SSE stream.
- **E-003:** `submitApproval` (`frontend/src/api.ts`) validates `res.ok` and parses backend error bodies; `handleDecision` (`frontend/src/App.tsx`) preserves the approval card and displays an error banner if submission fails.
- **E-004:** Added `assertOk` validation to `createTask`, `updateTaskStatus`, and `appendMemory`, with UI `try/catch` error banners in `App.tsx`.
- **E-005:** `fetchModels`, `fetchSessions`, `fetchSessionMessages`, `fetchTasks`, `fetchMemory`, `fetchWorkspaceTree`, and `fetchSecurityScan` now reject with backend error messages instead of silently returning empty lists; `App.tsx` surfaces provider/model outages clearly.
- **E-006:** `append_memory` (`crates/server/src/workbench.rs`) now strictly accepts `"global"` or `"project"` and rejects any other scope with `400 Bad Request`.
- **E-007:** `workspace_git_diff` (`crates/server/src/api.rs`) checks git exit codes and returns `{ ok, status, diff, error }`; `App.tsx` displays `Git error:` instead of `"Clean working tree"` on git failures.
- **E-008:** `runForge` and `stopGgufServer` validate `res.ok` and surface backend errors; `POST /api/gguf/stop` returns `404 Not Found` when no GGUF server process is running.
- **Tests:** Added `audit_e001_e002_e006_e007_e008_regression_tests` in `crates/server/src/lib.rs`; verified `cargo fmt --check`, `cargo clippy --all-targets --offline -- -D warnings`, `cargo test --offline`, `npm run build`, and `./build-desktop.sh`.

---

## Follow-up Audit (2026-12-12)

## E-009 - Rapid session searches can show stale results

- Severity: Medium
- Evidence:
  - [App.tsx](/home/winlintun/Desktop/ai_sudio/ai-sudio/frontend/src/App.tsx:250) debounces session requests but every response calls `setSessions` without verifying that it belongs to the latest query.
- Reproduction:
  1. Search for a slow server response such as "login".
  2. Immediately change the query to "test".
  3. The older "login" response can arrive after "test" and replace the session list.
- Impact: The visible search results do not match the text in the search box.
- Suggested test: Start two mock session searches out of order and assert only the latest query updates the list.

## E-010 - Rapid session selection can restore stale messages

- Severity: Medium
- Evidence:
  - [App.tsx](/home/winlintun/Desktop/ai_sudio/ai-sudio/frontend/src/App.tsx:228) loads session messages asynchronously and always applies the result.
- Reproduction:
  1. Click session A, whose message request is slow.
  2. Immediately click session B.
  3. Session A's response can replace messages shown for session B.
- Impact: Chat content is attributed to the wrong selected session.
- Suggested test: Return session A and B message responses out of order and assert B remains visible.

## E-011 - Light theme has hard-coded dark-only banner colors

- Severity: Low
- Evidence:
  - [styles.css](/home/winlintun/Desktop/ai_sudio/ai-sudio/frontend/src/styles.css) contains dark-only hard-coded text colors for success, error, thought, and chip states.
- Impact: Light mode can have low contrast and visually inconsistent cards.
- Suggested fix: Replace dark-only banner, success, chip, and danger text colors with theme-aware CSS variables.

## E-012 - LAN `/v1/models` hides provider failures

- Severity: Medium
- Evidence:
  - [lan_bridge.rs](/home/winlintun/Desktop/ai_sudio/ai-sudio/crates/server/src/lan_bridge.rs:58) uses `provider.list_models().await.unwrap_or_default()`.
- Reproduction:
  1. Configure an unreachable Ollama/OpenAI provider.
  2. Call authorized `/v1/models`.
- Impact: The bridge reports its configured fallback model instead of a provider outage, making monitoring and clients misleading.
- Suggested test: Mock `list_models()` returning an error and assert `502 Bad Gateway` with an error body.

## E-013 - Static frontend serving may follow symlinks outside the build directory

- Severity: High
- Evidence:
  - [api.rs](/home/winlintun/Desktop/ai_sudio/ai-sudio/crates/server/src/api.rs:488) joins the request path to `frontend_dist` and serves `candidate` without canonicalizing and checking containment.
- Reproduction:
  1. Place a symlink inside `frontend/dist` that resolves outside the build directory.
  2. Request that symlink through the fallback/static server.
- Impact: A crafted static asset path could expose a file outside the intended frontend bundle.
- Suggested test: Create `dist/escape` as a symlink to a temporary outside file and assert `/escape` does not return that file.

### Follow-up Fix Log (2026-12-12)

- **E-009:** Added latest-request sequencing for session search so only the current query can update the session list.
- **E-010:** Added latest-selection sequencing for session message loading so stale responses cannot replace the active conversation.
- **E-011:** Improved dark/light themes with OS preference initialization, persisted mode, theme control in the top bar, stronger contrast variables, elevated surfaces, focus states, transitions, and theme-aware success/error colors.
- **E-012:** `/v1/models` now returns `502 Bad Gateway` with the provider error instead of silently returning the configured fallback model.
- **E-013:** Static frontend asset resolution now canonicalizes the build directory and rejects resolved targets outside it, including symlinks.
- **Regression tests:** Added LAN provider-error coverage and frontend-dist symlink escape coverage.
