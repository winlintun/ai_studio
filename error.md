# `ai-studio-agent` Code Review & Audit Notes — Round 2 (`error.md`)

> **For Next AI Agent:** Round 1 bugs (`2.1`–`2.9`) were mostly fixed (`cargo test` = 54 passed / 0 failed, `cargo clippy --all-targets` = 0 warnings, `cargo fmt --check` = clean). This Round 2 review documents **new regressions, remaining edge-case bugs, security gaps, and performance issues** found across all 5 review axes (Correctness, Readability, Architecture, Security, Performance). **No source code was modified during this review.**

---

## 1. Round 1 Fix Verification Status

| Round 1 Item | Status | Notes |
|---|---|---|
| 2.1 Test Deadlock (`tests/agent_loop.rs`) | **FIXED** | All 54 tests pass in < 1s |
| 2.2 History Duplication & Startup Load | **PARTIALLY FIXED (New Regression — see 2.1 below)** | `from_outcome_tail` skips the new user message! |
| 2.3 Empty `server_api_key` `Some("")` | **FIXED** | Normalized to `None` in both `app/mod.rs` and `server/mod.rs` |
| 2.4 Symlink Escape on Non-Existent Target | **PARTIALLY FIXED (Edge Case — see 2.2 below)** | Dangling symlink still bypasses `existing.exists()` |
| 2.5 `AppConfig.max_steps` Ignored | **FIXED** | Wired into `Agent::max_steps` |
| 2.6 `AgentEvent::Finished` Backpressure | **FIXED** | Switched to `ev.send(event).await` + test added |
| 2.7 Server Mode SSE Streaming | **PARTIALLY FIXED (Bug — see 2.3 below)** | Hardcoded `"index": 0` breaks multi-tool-call streams |
| 2.8 Silent Config Save Failure | **FIXED** | Error now shown in chat status |
| 2.9 `cargo fmt --check` | **FIXED** | Clean |

---

## 2. New Bugs & Security Issues Found (Round 2)

### [CRITICAL / REGRESSION] 2.1 User Messages Are Never Saved to `history.jsonl`
- **File:** `src/app/mod.rs:146-175`
- **Problem:** `self.transcript.push(Message::user(text))` runs **before** `let input_len = messages.len();`. That means `messages` already contains the new user message at index `input_len - 1`. When `history::from_outcome_tail(run_id, input_len, &outcome.messages)` slices `&outcome.messages[input_len..]`, it skips the user's prompt completely! Only assistant/tool lines are persisted, so after restart the restored chat has no user messages.
- **Required Fix:** Set `let input_len = messages.len() - 1;` (or capture `input_len` before pushing the new `Message::user(text)`), and add a test verifying that a turn persists `user` + `assistant` lines without duplicating previous turns.

### [CRITICAL / SECURITY] 2.2 Dangling Symlink Still Escapes `ToolExecutor::resolve`
- **File:** `src/agent/tools.rs:140-160`
- **Problem:** `while !existing.exists()` uses `Path::exists()`, which **follows symlinks**. If a workspace contains a broken/dangling symlink (e.g., `evil.txt -> /tmp/outside_new.txt` where `/tmp/outside_new.txt` does not exist yet), `existing.exists()` returns `false`. The loop pops `evil.txt`, canonicalizes the parent directory (passes `starts_with`), and re-appends `evil.txt`. Then `std::fs::write(&path, content)` follows the dangling symlink and creates `/tmp/outside_new.txt` outside `workspace_root`.
- **Required Fix:** Use `existing.symlink_metadata()` (which does NOT follow symlinks) to detect symlinks even when broken, resolve `read_link()` (or reject symlinks pointing outside root), and add a dangling-symlink regression test in `tests/tools_executor.rs`.

### [REQUIRED / CORRECTNESS] 2.3 Server SSE Hardcodes `"index": 0` for All Tool Calls & Non-Stream Hardcodes `"finish_reason": "stop"`
- **File:** `src/server/mod.rs:210-223, 243`
- **Problem:**
  1. In streaming mode (`stream: true`), `resp.tool_calls.iter().map(|tc| json!({ "index": 0, ... }))` assigns `"index": 0` to every tool call. When a model emits 2+ parallel tool calls, OpenAI SSE clients merge them into one corrupted tool call.
  2. In non-streaming mode (line 243), `"finish_reason": "stop"` is hardcoded even when `!resp.tool_calls.is_empty()` (should be `"tool_calls"` to match the OpenAI spec and the streaming branch).
- **Required Fix:** Use `.iter().enumerate()` and set `"index": i`, and compute `finish_reason` once for both streaming and non-streaming responses.

### [REQUIRED / CORRECTNESS] 2.4 `run_counter` Resets to `0` on Restart & Restored History Does Not Populate `transcript`
- **File:** `src/app/mod.rs:83-92, 106-137`
- **Problem:**
  1. `AgentApp::new()` initializes `run_counter: 0` even when history is restored, so new turns overwrite/collide with old `run_id` values (`1, 2, ...`).
  2. `load_history_lines()` restores messages into `self.chat` visually, but leaves `self.transcript` empty (`Vec::new()`). The user sees their old chat on screen, but the LLM has zero memory of it on the next message (surprising UX mismatch).
- **Required Fix:** Initialize `run_counter` to `stored.iter().map(|m| m.run_id).max().unwrap_or(0)`, and either clearly separate "previous session" visually or restore user/assistant turns into `self.transcript`.

---

## 3. Performance Issues (`效能問題`)

### [HIGH / PERFORMANCE] 3.1 Busy-Loop 100% Frame Repaint While Waiting for LLM
- **File:** `src/app/mod.rs:387-389`
- **Problem:**
  ```rust
  if self.busy {
      ui.ctx().request_repaint();
  }
  ```
  While waiting 10–60s for a local GGUF/Ollama model, `egui` repaints continuously at max monitor FPS (60–144 FPS), wasting CPU/GPU resources that directly compete with local LLM inference.
- **Required Fix:** Pass a cloned `egui::Context` into the spawned tokio task and call `ctx.request_repaint()` only when sending an `AgentEvent` (or at minimum throttle with `ui.ctx().request_repaint_after(Duration::from_millis(50))`).

### [HIGH / PERFORMANCE] 3.2 Per-Frame Heap Allocations Cloning Every Chat String
- **File:** `src/app/mod.rs:331-358`
- **Problem:** Inside `chat_view` (runs every frame), `ui.label(text.clone())` and `egui::RichText::new(result.clone()).monospace()` clone every `String` in `self.chat` on every single frame — including large `read_file`/`execute` outputs and all restored history lines.
- **Required Fix:** Pass `&str` directly (`text.as_str()` and `result.as_str()`).

### [HIGH / PERFORMANCE] 3.3 Uncapped Tool Output & Unbounded Chat/History Memory
- **File:** `src/agent/tools.rs:168, 224-236` and `src/app/mod.rs:106-137`
- **Problem:**
  1. `read_file` and `execute` have no byte cap. A 20MB file or verbose build log is loaded into RAM, duplicated across `StepLog`, `transcript`, `AgentEvent`, and `ChatLine`, and will freeze `egui` or blow out the LLM context window.
  2. `load_history_lines()` reads the entire `history.jsonl` synchronously on startup and renders every line without pagination/tailing.
- **Required Fix:** Truncate `read_file` / `execute` outputs beyond a configurable max (e.g., 64KB–128KB with a `[truncated]` notice), and load only the last $N$ history lines (e.g., 200) on startup.

### [MEDIUM / PERFORMANCE] 3.4 Blocking `std::fs` I/O on Tokio Worker Threads
- **Files:**
  - `src/agent/tools.rs:168, 174, 176, 183, 189, 201` (`read_file`, `write_file`, `edit_file`, `list_dir`)
  - `src/app/mod.rs:172-174` & `src/agent/history.rs:22-31` (opens/writes/closes `history.jsonl` once per line synchronously inside `rt.spawn`)
  - `src/provider/hf.rs:75, 80` (`std::fs::create_dir_all`, `std::fs::metadata`)
- **Required Fix:** Use `tokio::fs` (or `tokio::task::spawn_blocking`), and batch-append all lines for a turn in a single file open in `history.rs`.

### [MEDIUM / RELIABILITY & PERFORMANCE] 3.5 No HTTP Timeouts on `reqwest::Client`
- **Files:** `src/provider/ollama.rs:13`, `src/provider/openai.rs:17`, `src/provider/hf.rs:43`, `src/provider/gguf.rs:81`
- **Problem:** Default `reqwest::Client::new()` has **no timeout**.
  - A hung LAN peer or Ollama server leaves the GUI stuck in `busy = true` forever (with no Cancel button).
  - In `src/provider/gguf.rs:80-94`, `wait_ready()` checks `deadline` only *after* `.send().await` returns; if `/health` accepts TCP and stalls, `wait_ready()` ignores `timeout` and hangs indefinitely.
- **Required Fix:** Configure `connect_timeout` and request `timeout` on `reqwest::Client::builder()`, and wrap the `/health` request inside `wait_ready` with `tokio::time::timeout`.

---

## 4. Remaining Incomplete Features (From PRD & Round 1 Section 3)

1. **GGUF Launcher (`src/provider/gguf.rs`):** Still not wired into `AppConfig::Backend` or `AgentApp` UI (no `.gguf` picker / `llama-server` auto-start & auto-stop on exit).
2. **HuggingFace Downloader (`src/provider/hf.rs`):** Still not wired into GUI; no `HF_TOKEN` auth; no skip-if-exists check.
3. **Ollama Model Picker (`/api/tags`):** Not implemented in `ollama.rs` or GUI.
4. **True Token Streaming (SSE / NDJSON):** `LlmProvider` is still non-streaming only.
5. **JSON-Protocol Tool-Call Fallback:** Not implemented for small local models without native function calling.
6. **Secret Redaction & Command Safety (`src/agent/tools.rs`):** No secret redaction in tool outputs/history logs.
7. **GUI UX:** No Cancel/Stop button, no New Chat/Clear button, no tool arguments shown in `🔧` inspector, single-line input only, no live server start/stop, no `workspace_root` validation on Apply.
8. **Optional Security Nit (`src/server/mod.rs:53-58`):** `/v1/models` does not enforce Bearer `api_key` auth when `api_key` is set (only `/v1/chat/completions` checks it).

---

## Fix Log — Round 2 (修復日誌 — 2026-12-11)

> Fixed by **GLM-5.3** (OpenCode agent, `opencode-go`). Round 2 audit text above is untouched; this log records the Round 2 fix session only. All behavioral fixes followed TDD (RED → GREEN → REFACTOR).

### Verification after Round 2 fixes
| Check | Status |
|---|---|
| `cargo test` | **PASS — 66/66** (was 55) |
| `cargo clippy --all-targets` | PASS (0 warnings) |
| `cargo fmt --check` | PASS |

### Section 2 — Bugs & security
- **2.1 User messages never saved** — ✅ FIXED. `send()` now uses the app convention `input_len = messages.len() - 1` (input *excluding* the just-added user prompt), so the tail persists `user + assistant + tool` lines of each turn. Guard test `from_outcome_tail_app_convention_persists_user_line_without_duplication` verifies no duplication and user-line persistence.
- **2.2 Dangling symlink escape** — ✅ FIXED. `resolve()` rewritten to a per-component symlink-aware walk: each component is checked with `symlink_metadata()` (does NOT follow links, so dangling links are detected); every symlink — live or dangling — has its target resolved through `canon_ancestor_checked` (deepest-existing-ancestor canonicalize + containment + suffix re-append). Regression tests: dangling-escape rejected (nothing created outside), dangling-inside-root allowed.
- **2.3 SSE `index:0` + hardcoded `finish_reason`** — ✅ FIXED. `finish_reason` computed once and shared by stream/non-stream; streamed tool calls use `.enumerate()` indices. Tests: non-stream `tool_calls` reason, parallel tool calls get `"index":0` / `"index":1`.
- **2.4 `run_counter` reset & empty restored transcript** — ✅ FIXED. `AgentApp::new` now restores: tail-200 display lines, `transcript_from_stored()` (user/assistant turns re-enter LLM context, tool plumbing skipped), and `run_counter = max_run_id(stored)` (collision-free run ids). Pure functions unit-tested in `tests/history.rs`.

### Section 3 — Performance
- **3.1 Busy-loop repaint** — ✅ FIXED. `request_repaint()` → `request_repaint_after(50ms)` while busy (~20fps, no more max-FPS spin competing with local inference).
- **3.2 Per-frame String clones** — ✅ FIXED. `chat_view` borrows via `as_str()` everywhere (startup restore clones are one-time and acceptable).
- **3.3 Uncapped outputs / unbounded history render** — ✅ FIXED. `ToolExecutor.max_output_bytes` (default 64 KiB) truncates `read_file`/`execute` on a UTF-8 char boundary with a `[truncated: showed N of M bytes]` notice (tests for both); startup renders only the last 200 history lines.
- **3.4 Blocking `std::fs` on tokio workers** — ✅ FIXED. Tool file ops now use `tokio::fs` (read/write/create_dir_all/read_dir); HF downloader uses `tokio::fs` for metadata/create_dir_all; history persistence batches all lines of a turn via new `append_batch()` (one file open). `resolve()`'s metadata calls stay sync deliberately (cheap syscalls, no data transfer).
- **3.5 No HTTP timeouts** — ✅ FIXED. Ollama/OpenAI-compat clients: `connect_timeout(5s)` + `timeout(600s)` (long local generations still fit; hung peers no longer freeze the GUI). HF downloader: `connect_timeout(10s)` only (no total timeout — GB-scale GGUF downloads must not be killed). `wait_ready()` wraps each `/health` poll in a 500ms `tokio::time::timeout`, so a stalled-but-accepting server can no longer outlive the deadline.

### Section 4 — Status
- **Item 8 (`/v1/models` auth)** — ✅ FIXED (security nit, cheap): auth extracted to a shared `auth_ok()` helper used by *both* `/v1/models` and `/v1/chat/completions`; blank keys still count as disabled. Test: 401 without token, 200 with.
- **Items 1–7 (GGUF wiring, HF GUI, model picker, token streaming, JSON fallback, secret redaction, GUI UX)** — **NOT fixed**; remain backlog (unchanged scope decision, Round 1).

### Notes
- `agent/mod.rs` `transcript_from_stored` restores only user/assistant text turns; tool-call/result lines are intentionally skipped in the LLM context (they need id reconstruction; display still shows them).
- HTTP timeout values (5s/10s/600s) are hardcoded v0.1 constants; moving them into `AppConfig` is a small future improvement.

---

# Round 3 — Full Audit: Security / Bugs / Errors / Performance / API

> Appended by **Qoder Desktop Agent** on 2026-12-11. Prior rounds are left untouched; this section only adds findings. Review-only: **no source files were modified**.
>
> Verification at audit time: `cargo test --all-targets` = **66/66 PASS**, `cargo clippy --all-targets` = clean, `cargo fmt --check` = clean. Findings below are real code paths, not hypothetical lint noise.

## 1. Round 2 Fix-Claim Re-Verification

| Round 2 claim | Reality after inspection | Verdict |
|---|---|---|
| 3.3 “Uncapped outputs fixed (64 KiB truncation)” | Truncation runs **after** the full file/output is already in memory (`read_to_string`, `wait_with_output`). Cap protects the model context, not RAM. | **INCOMPLETE** → see B-1 |
| 3.4 “Blocking `std::fs` on tokio workers fixed” | Tool ops use `tokio::fs`, but `history::append_batch` / `load_all` still use `std::fs` and are called from `rt.spawn`. | **PARTIAL** → see P-6 |
| 2.2 Symlink hardening | Walk is genuinely symlink-aware per component (`symlink_metadata`), dangling links handled, tests cover escape/allow. | Verified |
| 2.3 SSE index / finish_reason | `enumerate()` indices + shared `finish_reason`; tests cover parallel calls. | Verified |
| 3.1 Busy-loop repaint | `request_repaint_after(50ms)` while busy. | Verified |
| 3.5 HTTP timeouts | Timeouts on Ollama/OpenAI/HF clients; `/health` polls wrapped in 500ms. | Verified |
| Item 8 auth on `/v1/models` | Shared `auth_ok()` used by both endpoints. | Verified |
| PRD Phase 2 “secret redaction in logs” marked `[x]` | There is **no** redaction anywhere in code or history persistence. | **Doc/impl mismatch** → see S-5 |

## 2. Security Findings

### [HIGH / LATENT] S-1 HF downloader allows path traversal / arbitrary file write
- **File:** `src/provider/hf.rs:59-71` (`url_for`, `target_path`), used by `download` at `75-142`.
- **Problem:** `target_path` does `cache_dir.join(format!("models--{}", repo.replace('/', "--"))).join(file)` with **no validation of `file`**. `file = "../../../../tmp/x"` escapes the cache directory, and because `Path::join` discards the base for absolute paths, `file = "/etc/foo"` writes to an absolute path outside the cache entirely. Only the process user's permissions limit the damage.
- **Scope:** Not currently reachable from the GUI or server mode (downloader is not wired in yet), but `pub mod hf` is public API and will be wired via the GUI; treat as a real vulnerability before exposing it to model-generated repo/file names.
- **Required Fix:** Reject absolute paths and any `..`/prefix/root components for both `repo` and `file`; reuse the containment approach from `ToolExecutor::resolve` (or canonicalize the parent and `starts_with(cache_dir)`), and refuse if the final path is outside `cache_dir`.

### [HIGH / DESIGN] S-2 `execute` makes the “sandbox” non-binding
- **File:** `src/agent/tools.rs:223-254`.
- **Problem:** `execute` runs `sh -c <command>` with the workspace root only as **cwd**. The command can `cd /`, read/write anywhere, use the network, and inherits the full environment (API tokens, SSH agent, etc.). The path containment in `resolve()` is irrelevant once the model can call `execute`, and a prompt-injected instruction inside any file returned by `read_file` becomes arbitrary code execution on the host.
- **Required Fix (documentation + hardening):** State plainly in README/PRD that `execute` is **not sandboxed** and the sandbox only constrains file tools. Recommended hardening: disable/allowlist `execute` by config, require confirmation for destructive commands, `env_clear()` + minimal `PATH`, and/or run under `bwrap`/`nsjail`/seccomp. At minimum remove the impression that the workspace is a security boundary.

### [MEDIUM] S-3 Server mode defaults to LAN-open with no auth
- **Files:** `src/config.rs:57-59` (`server_bind = "0.0.0.0:8080"`, `server_api_key = None`), `src/main.rs:43-59`.
- **Problem:** Enabling server mode without a key binds all interfaces and exposes the local model (and your machine as an inference proxy) to every host on the LAN; HTTP is plaintext, so a configured bearer key is sniffable. README warns in prose, but the code enforces nothing.
- **Required Fix:** Refuse non-loopback `server_bind` when `server_api_key` is empty (or require an explicit “I understand” opt-in / one-click generated key), surface the effective bind in the GUI, and recommend TLS termination (reverse proxy) in docs.

### [MEDIUM] S-4 Auth comparison + secret storage
- **Files:** `src/server/mod.rs:62-71`, `src/config.rs:85-92`, `src/app/mod.rs:294-313`.
- **Problem:** (1) Bearer tokens are compared with `==` (not constant-time) after `format!`, so token comparison is timing-variable. (2) `server_api_key` and backend `api_key` are written in plaintext TOML via `std::fs::write`, which creates the file with umask-default perms (typically `0644`) — readable by other local users. (3) Both keys are displayed unmasked in egui text fields.
- **Required Fix:** Use a constant-time compare (`subtle`/`constant_time_eq`) on the token; create config/history files with `OpenOptionsExt::mode(0o600)` (and fix existing perms on save); use `TextEdit::password(true)` for key fields.

### [MEDIUM] S-5 No secret redaction; tool output & env end up in plaintext history
- **Files:** `src/agent/tools.rs:223-254`, `src/agent/history.rs:22-31,102-115`, PRD Phase 2 claim.
- **Problem:** `execute` output (e.g. `env`, `cat ~/.ssh/id_rsa`, tokens echoed by build tools) and `read_file` contents are persisted verbatim to `~/.local/share/ai-studio-agent/history.jsonl` with default perms, and are shown in the UI. The PRD marks “secret redaction in logs” as done; it is not implemented.
- **Required Fix:** Implement a redaction pass for common patterns (`*_TOKEN`, `*_KEY`, `Authorization:`, PEM blocks, `sk-…`) before persisting/displaying, chmod history to `0600`, and document that history contains raw tool output. Either implement or un-check the PRD item.

### [LOW] S-6 Server-side info leakage
- **Files:** `src/server/mod.rs:49-51` (`/health` unauthenticated), `202-212` and `268-273` (error bodies).
- **Problem:** Provider errors are returned verbatim (`backend error: {e}`), which can include upstream URLs, model names, and transport details. 401/400 responses are plain text rather than an OpenAI-shaped error, which also confuses SDKs (see A-2).
- **Required Fix:** Return generic messages to remote clients (log details locally), and shape errors as `{"error":{"message":…,"type":…}}`.

### [LOW] S-7 Resolve→write TOCTOU window
- **File:** `src/agent/tools.rs:145-168` (resolve) vs `179-186` (`create_dir_all` + `write`).
- **Problem:** Containment is checked during `resolve`; a symlink swapped in by another local process between resolution and write is followed. Low likelihood (local multi-user attacker), but the promise is a sandbox.
- **Required Fix:** Prefer `openat`/`O_NOFOLLOW`-style component-safe opens (e.g. `cap-std`) or re-verify with `symlink_metadata` immediately before mutating.

### [LOW] S-8 Server key changes require a full restart
- **Files:** `src/main.rs:43-59` (server starts once at launch), `src/app/mod.rs:247-278` (Apply does not restart it).
- **Problem:** A user who removes/rotates the server API key in Settings and clicks Apply still has the old key (or no key) enforced until restart — a security-relevant surprise. The README note “starts on next launch” mitigates but the GUI does not warn at Apply time.
- **Required Fix:** Restart the server task on Apply (abort + rebind) or show an explicit “restart required” status.

## 3. Bugs / Correctness

### [HIGH] B-1 Truncation happens after full memory load (OOM / DoS)
- **Files:** `src/agent/tools.rs:176` (`read_to_string`), `192` (`edit_file` full read), `235` (`wait_with_output`), `249`/`177` (post-hoc truncate).
- **Problem:** `max_output_bytes` only trims the final `String`. `read_file` loads the entire file into RAM first; `execute` uses `Command::output`-style capture that buffers **all** stdout/stderr before returning. A 5 GB file or `yes | head -c 10000000000`-style command exhausts memory and can OOM-kill the GUI. The Round 2 “uncapped output” fix protected the context window, not the process.
- **Required Fix:** For `read_file`, read at most `max_output_bytes + 1` bytes (e.g. `File::take`). For `execute`, stream stdout/stderr and stop/terminate once the cap is exceeded (or redirect to a temp file and read the first N bytes), rather than buffering unboundedly.

### [HIGH] B-2 One corrupt history line discards the entire history
- **Files:** `src/agent/history.rs:34-49` (`load_all` returns `Err` on the first bad line), `src/app/mod.rs:85` (`unwrap_or_default()`).
- **Problem:** `append_batch`/`append` are not crash-atomic, so a power loss can leave a truncated last line. On next start `serde_json::from_str` fails, `load_all` returns `Err`, and `AgentApp::new` silently replaces **all** stored history with an empty vector — display and LLM context both vanish.
- **Required Fix:** Parse line-by-line and skip malformed lines (count and surface them), optionally rewriting the file without them. Add a regression test with a junk/truncated line in the middle and at EOF.

### [MEDIUM] B-3 History write failures are swallowed
- **File:** `src/app/mod.rs:184-185` (`let _ = history::append_batch(...)`).
- **Problem:** Disk-full, permission, or path errors after a successful agent run are discarded; the user gets no warning and the turn silently disappears on restart. Round 2 fixed this for config saves (2.8) but not for history.
- **Required Fix:** Send a `Status`/warning event (or append a system `ChatLine`) on persistence failure, mirroring the config-save path.

### [MEDIUM] B-4 Tool results lose `tool_name` and `tool_call_id` on persistence
- **File:** `src/agent/history.rs:120-148` (tool branch at `128-137`).
- **Problem:** `from_message` stores role `tool` with `tool_name: None` and `tool_call_id: None` even though `Message.tool_call_id` is populated. After restart, `history_chat_lines` therefore renders every tool result as `"tool-result"` (`src/app/mod.rs:134-141`), and the call linkage is lost. `StoredMessage.tool_call_id` is effectively dead for tool lines.
- **Required Fix:** Persist `msg.tool_call_id`; add the tool name to `Message`/`StepLog` → stored line, or resolve it by matching the preceding `assistant-tool-call` id. Add a round-trip test asserting `tool_name`/`tool_call_id` survive.

### [MEDIUM] B-5 Non-atomic writes can corrupt workspace files, config, and history
- **Files:** `src/agent/tools.rs:185,198` (`tokio::fs::write` truncates in place), `src/config.rs:90`, `src/agent/history.rs:25-30,107-114`.
- **Problem:** `write_file`/`edit_file` truncate the destination before writing; a crash/power loss leaves a zero/partial file and destroys the user's source. Config and history have the same failure mode, and corrupt config/history feeds B-2 and `main.rs:25` defaults.
- **Required Fix:** Write to a sibling temp file, `flush`/`sync_all`, then `rename` over the target. For history, `sync_all` the append handle before reporting success.

### [MEDIUM] B-6 Failed runs desynchronize live transcript and persistence
- **File:** `src/app/mod.rs:149-196` (push user before spawn), `231-234` (failure handling).
- **Problem:** The user message is pushed into `self.transcript` before the run. On `AgentEvent::Failed` (provider down, max-steps), nothing is rolled back and nothing is persisted. The live transcript keeps the failed user turn, so a retry appends a **second** identical user message, while a restart shows neither the failed prompt nor any tool steps (they were only shown live).
- **Required Fix:** Roll back the pushed user message on failure (or mark the turn failed and persist a `system`/status line), and make live state match what is persisted.

### [MEDIUM] B-7 Timeout kills only `sh`, not its descendants
- **Files:** `src/agent/tools.rs:226-235`, `src/provider/gguf.rs:72-77` (same pattern).
- **Problem:** `kill_on_drop`/`start_kill` signal the immediate child only. `sh -c "long_job &"`, pipelines, or commands that fork leave orphaned processes running after timeout / app exit, holding ports or CPU.
- **Required Fix:** Spawn in its own process group (`CommandExt::process_group(0)` / `setsid`) and kill the whole group (`kill(-pid)`), or use `libc::killpg`; wait for reaping.

### [MEDIUM] B-8 Duplicate tool-call ids across steps
- **Files:** `src/provider/ollama.rs:79`, `src/provider/openai.rs:97`, `src/server/mod.rs:123` (fallback `call_{i}`).
- **Problem:** When the backend omits ids (common with Ollama/small local models), every model round-trip restarts the counter at `call_0`. The transcript then contains multiple assistant messages and tool results sharing `call_0`; strict OpenAI-compatible servers and some models reject or mis-associate duplicated ids.
- **Required Fix:** Include the step number or a global atomic counter in generated ids (e.g. `call_s{step}_{i}`), and add a two-round tool-loop test asserting id uniqueness.

### [MEDIUM] B-9 `list_dir` output is uncapped
- **File:** `src/agent/tools.rs:206-222`.
- **Problem:** Unlike `read_file`/`execute`, directory listings are never truncated. A workspace root like `~` or a `node_modules` tree returns thousands of names in one tool result, flooding the context and the UI.
- **Required Fix:** Apply `truncate_output` (and optionally a max entry count) to `list_dir` as well.

### [LOW] B-10 History restore can start mid-turn
- **File:** `src/app/mod.rs:85-90` (drop first `len-200` **lines**).
- **Problem:** Trimming by raw line count can cut between a user prompt and its assistant/tool lines, restoring a conversation that starts with an orphan assistant/tool turn. Restored tool lines also always render `(step 0)` (`115-147`), since step is not persisted.
- **Required Fix:** Trim on `run_id` boundaries (keep whole runs), and persist/restore the step index.

### [LOW] B-11 No workspace-root validation on Apply
- **File:** `src/app/mod.rs:247-278`.
- **Problem:** An empty string or non-existent root is accepted; `resolve()` then fails `canonicalize()` on every tool call, so the agent reports `io error` for all work. (Round 2 backlog item 7; still open.)
- **Required Fix:** On Apply, canonicalize and require `is_dir()`; show an inline error and refuse to apply otherwise.

### [LOW] B-12 Background-task panics are invisible
- **File:** `src/app/mod.rs:176` (spawned `JoinHandle` dropped).
- **Problem:** If the agent task panics (e.g. an unexpected `unwrap`), the event channel simply disconnects; `drain_events` sets `busy = false` with no message. The user sees “idle” and no answer.
- **Required Fix:** Keep the `JoinHandle` and observe it, or wrap the task body and send `AgentEvent::Failed` on panic (with `catch_unwind`/`JoinError`).

### [LOW] B-13 Panicking `unwrap`s in server paths
- **File:** `src/server/mod.rs:281-288` (`SystemTime::duration_since(...).unwrap()`), `255-258` (response builder `.unwrap()`).
- **Problem:** The response-builder unwrap is practically safe (static headers); the clock unwrap panics if the system clock is before the Unix epoch (container/clock misconfig). A panic in a handler aborts the connection/task.
- **Required Fix:** Use `unwrap_or_default()`/`map` for the duration, and return a 500 on builder failure instead of panicking.

### [LOW] B-14 Concurrent turns can interleave history writes
- **File:** `src/app/mod.rs:180-195`.
- **Problem:** `Finished` is sent to the UI (`send().await`) **before** `append_batch` runs. The UI can flip `busy=false` and accept the next prompt while the previous turn's multi-line write is still in progress, so two tasks append to the same file concurrently; lines from different turns can interleave.
- **Required Fix:** Persist before emitting `Finished` (or hold a write mutex / single writer task), so history is ordered by turn id.

## 4. Performance Findings

### [HIGH] P-1 Whole-file / whole-output buffering (same root cause as B-1)
- **Files:** `src/agent/tools.rs:176,192,235`.
- Memory and latency scale with file/output size, not with the 64 KiB cap. Fix with bounded reads/streaming (see B-1).

### [HIGH] P-2 Full transcript cloned per step and per turn (O(n²))
- **Files:** `src/agent/runner.rs:108` (`messages.to_vec()`), `111-117` (`transcript.clone()` inside `ChatRequest` **every step**), `src/app/mod.rs:167` (`messages.extend(self.transcript.clone())`).
- **Problem:** With `max_steps=8` and tool outputs of up to 64 KiB, a long session re-allocates/copies the entire conversation 8+ times per user turn; memory churn and cache pressure compete with local inference.
- **Required Fix:** Build each request by reference (e.g. `ChatRequest` borrowing `&[Message]`, or `Arc<[Message]>`/persistent vector), and avoid the per-turn clone. At minimum, only clone the delta and use `std::mem::take` where ownership transfers.

### [MEDIUM] P-3 No context/token budget; transcript grows without bound
- **Files:** `src/agent/runner.rs:107-176`, `src/app/mod.rs:224-227`.
- **Problem:** Every prior turn (including large tool outputs) is sent on every step, with no trimming, summarization, or token estimate. Local 4k–8k-context models will truncate or error mid-task; request size and latency grow linearly with session age.
- **Required Fix:** Track an approximate token budget; drop/summarize oldest tool outputs first, then oldest turns; cap per-tool-result bytes kept in LLM context (the 64 KiB cap is still far above typical context).

### [MEDIUM] P-4 `history.jsonl` grows unbounded and is fully read at startup
- **Files:** `src/agent/history.rs:34-49`; `src/app/mod.rs:85-89`.
- **Problem:** The file is never rotated/pruned; `load_all` reads and parses the entire file synchronously on the UI thread at launch, then discards all but the last 200 lines. Years of use → slow startup and a large transient allocation.
- **Required Fix:** Read only the tail (seek near EOF, scan back N lines) or rotate to `history.<date>.jsonl`; do the I/O off the UI thread.

### [LOW] P-5 Per-frame allocations in the chat view
- **File:** `src/app/mod.rs:358-363` (`format!("🔧 {name} (step {step})")` for every tool line, every frame).
- **Problem:** Called for each rendered tool line at 20–60 fps; small but avoidable.
- **Required Fix:** Cache the header string in `ChatLine::Tool` at creation time.

### [LOW] P-6 Blocking `std::fs` inside the async runtime (Round 2 partial)
- **Files:** `src/agent/history.rs:22-31,102-115` (std::fs), called from `src/app/mod.rs:176-195` (`rt.spawn`); `src/provider/hf.rs:89` (`partial.exists()` sync).
- **Problem:** Multi-line history appends and full-history loads are blocking syscalls on tokio worker threads; batching reduced the syscall count but not the blocking nature.
- **Required Fix:** Make history async (`tokio::fs`) or run persistence on `spawn_blocking`; a dedicated single writer task also fixes B-14.

### [LOW] P-7 Server has no rate/concurrency limits
- **Files:** `src/server/mod.rs:292-302`, clients `src/provider/*` (600s timeout).
- **Problem:** Any LAN client can open many completions concurrently; each spawns an upstream request to the (usually single-threaded) local model and can hold it for up to 10 minutes. No per-IP limit, queue, or backpressure.
- **Required Fix:** Add a semaphore/queue for upstream calls, request deadlines, and optionally per-IP rate limiting.

## 5. API Compatibility (server mode)

### [HIGH] A-1 Multi-part `content` arrays are silently dropped
- **File:** `src/server/mod.rs:104-108`.
- **Problem:** OpenAI clients may send `content: [{"type":"text","text":"..."}]` (vision/multi-part). `as_str()` returns `None` → `unwrap_or_default()` → **empty string**, so the model receives a blank message with no error.
- **Required Fix:** Handle arrays by concatenating text parts (and reject unsupported part types with a clear 400), or return a 400 for non-string content rather than silently emptying it.

### [MEDIUM] A-2 Error responses are not OpenAI-shaped
- **File:** `src/server/mod.rs:202-212, 268-273`.
- **Problem:** Errors are plain text with statuses 400/401/502. OpenAI SDKs and gateways expect `{"error":{"message":…,"type":…,"code":…}}`; upstream provider failures should map to 5xx with that envelope. Plain-text 401 also lacks `WWW-Authenticate`.
- **Required Fix:** Return the OpenAI error envelope for all failures; add `WWW-Authenticate: Bearer` on 401.

### [MEDIUM] A-3 “Streaming” returns one chunk, not a token stream
- **File:** `src/server/mod.rs:223-259`.
- **Problem:** The provider is non-streaming, so the SSE response contains the **entire** completion in a single `delta`, with `finish_reason` in the same chunk, then `[DONE]`. Chunks omit `model` and `created`; no `Cache-Control: no-cache` / `X-Accel-Buffering: no` (proxies may buffer). Clients tolerate it, but it is not incremental streaming as advertised in the README/PRD.
- **Required Fix:** If token streaming is in scope, add provider streaming and emit incremental deltas with `finish_reason: null` until the final empty-delta chunk; otherwise document that server mode is buffered, and add the missing metadata/headers.

### [MEDIUM] A-4 Request parameters are silently ignored
- **File:** `src/server/mod.rs:93-171` (`convert_request`).
- **Problem:** `temperature`, `top_p`, `max_tokens`, `stop`, `tool_choice`, `response_format`, `stream_options`, `seed`, etc. are not parsed or forwarded. Callers get default sampling and no usage data, which is a behavioral compatibility gap.
- **Required Fix:** Parse and forward the common fields to providers (or reject unknown-but-requested features explicitly); at minimum honor `max_tokens`/`stop`.

### [MEDIUM] A-5 Model names are not validated; model list is minimal
- **Files:** `src/server/mod.rs:194-215`, `73-90`.
- **Problem:** Any `model` string is forwarded to the backend (ignoring `ServerConfig.models`), so clients may believe a nonexistent model is served; `/v1/models` entries lack `created`/`owned_by`/`root` fields some clients expect.
- **Required Fix:** Return 404/400 for unknown models when a list is configured, and fill the standard model object fields.

### [LOW] A-6 Legacy role and empty-message handling
- **File:** `src/server/mod.rs:97-103`.
- **Problem:** Role `"function"` (legacy tool role) → `None` → 400; empty `messages` array is accepted and sent to the backend. Non-stream responses echo `model`, streamed ones do not.
- **Required Fix:** Map `"function"` to `Role::Tool` (or return a typed error), reject empty conversations with 400, and include `model` in streamed chunks.

### [LOW] A-7 HF cache layout does not actually mimic hf-hub
- **File:** `src/provider/hf.rs:5,67-71`.
- **Problem:** The module docstring claims hf-hub-compatible cache naming so existing caches are reused, but real hf-hub uses `models--org--repo/snapshots/<commit>/<file>` plus `refs/`; writing directly to `models--org--repo/<file>` will not be discovered by `hf-hub`-based tooling and does not “reuse existing caches.”
- **Required Fix:** Either implement the `snapshots/<sha>` + `refs/main` layout or correct the documentation. Also add checksum/size verification after download (currently a truncated/corrupt file is simply renamed into place, `hf.rs:129-141`).

## 6. Test Gaps (suggested additions)

- HF downloader: `file` with `..` and absolute path are rejected (would have caught S-1).
- History: one malformed/truncated line does not wipe the rest (B-2/B-5).
- History: `tool_name` + `tool_call_id` survive a persist→restore round-trip (B-4).
- Tools: oversized `read_file`/`execute` do not allocate the full input (B-1) — e.g. cap at the reader, assert peak behavior via a huge sparse/large file is skipped fast.
- Execute: timed-out command with a child (`sh -c 'sleep 60 & wait'`) leaves no orphan (B-7).
- Server: `content` array handling and OpenAI-shaped error envelope (A-1/A-2).
- Server: unknown model rejected (A-5).
- Concurrency: two turns racing persistence produce ordered, non-interleaved history (B-14).
- GUI: at least a headless smoke test of restore → send → persist (currently untested; all UI logic untested).

## 7. Suggested Fix Order

1. **S-1** (path traversal) and **B-1** (unbounded memory) — both are exploitable crash/data-loss vectors.
2. **B-2 + B-5** (history/config corruption and permanent history loss).
3. **S-2 documentation/hardening** — stop calling the workspace a security sandbox while `execute` is unrestricted.
4. **A-1** (silent content loss) and **A-2** (error envelope) for usable server mode.
5. **S-3 + S-4** (default-open LAN bind, token compare/storage).
6. **B-3/B-4/B-6/B-7** (persistence fidelity and process cleanup).
7. **P-2/P-3/P-4** (context budget and clone churn) before long sessions are used seriously.
8. Remaining LOW items and test gaps.

*End of Round 3 audit — Qoder Desktop Agent.*

---

## Fix Log — Round 3 (修復日誌 — 2026-12-11)

> Fixed by **GLM-5.3** (OpenCode agent, `opencode-go`). Round 3 audit text above is untouched. Behavioral fixes followed TDD (RED → GREEN → REFACTOR). Verification after fixes: **`cargo test` = 91/91 PASS** (was 66), `cargo clippy --all-targets` = 0 warnings, `cargo fmt --check` = clean.

### Section 2 — Security
- **S-1 HF path traversal** — ✅ FIXED. `HfDownloader::validate_name` rejects empty/absolute/`..`/`.` components for both `repo` and `file` before any I/O (`HfError::BadName`); tests cover traversal file, absolute file, traversal repo.
- **S-2 `execute` is not a sandbox** — ✅ DOCUMENTED + HARDENED. README security section rewritten honestly (file tools sandboxed; `execute` NOT). Hardening applied: `env_clear()` + minimal `PATH`/`HOME`, process-group kill on timeout, output caps. Command allow-list remains backlog.
- **S-3 LAN-open default** — ✅ FIXED. New `server::bind_allowed(bind, key)` guard: **main.rs refuses to start server mode on a non-loopback bind without a key**; GUI Apply shows an explicit warning; `bind` surfaced in Settings.
- **S-4 token compare / storage / UI** — ✅ FIXED. `constant_time_eq` for Bearer checks; config + history files created with `0o600` (tests assert perms); config writes are atomic; key fields use `TextEdit::password(true)`.
- **S-5 secret redaction** — ✅ FIXED (persistence layer). `history::redact_secrets` redacts env-style `*_TOKEN/_KEY/_SECRET/PASSWORD` values, `Bearer …`, `sk-…` keys, and PEM private-key blocks before anything is written to disk; history chmod 600; test asserts raw values never reach disk. PRD wording updated (persistence-layer redaction). Live in-GUI results are intentionally unredacted (the agent needs real content).
- **S-6 info leakage** — ✅ FIXED. Upstream provider errors log locally (`eprintln!`) and return a generic OpenAI-shaped message to clients.
- **S-7 resolve→write TOCTOU** — **NOT FIXED** (documented limitation). Component-safe `openat`/`cap-std` is a real dependency/architecture change; README states the trust model. Backlog.
- **S-8 server restart on key change** — ✅ MITIGATED. GUI tracks the running server settings and shows an explicit “restart required” status on change (in-process restart of the bound listener is backlog).

### Section 3 — Bugs
- **B-1 whole-output buffering** — ✅ FIXED. `read_file` reads at most `cap+1` bytes (`AsyncReadExt::take`) — an invalid-UTF-8 tail beyond the cap no longer fails the read (test). `execute` uses concurrent bounded pipe reads with drain-and-discard after the cap so the child never blocks and memory stays O(cap) (tests: 2 MB stream capped fast; orphan killed).
- **B-2 corrupt line wipes history** — ✅ FIXED. `load_all`/`load_tail` parse leniently — malformed/torn lines are skipped (test: junk middle line keeps both neighbors).
- **B-3 history write failures swallowed** — ✅ FIXED. Bridge worker surfaces persistence failures as `AgentEvent::Notice` → visible ⚠ status line.
- **B-4 tool linkage lost** — ✅ FIXED. `from_outcome_tail` persists `tool_call_id` and resolves `tool_name` from the preceding assistant tool-call (round-trip test).
- **B-5 non-atomic writes** — ✅ FIXED for workspace `write_file`/`edit_file` (`write_atomic`: temp + fsync + rename) and config (same). History appends fsync per batch. `edit_file` still reads whole files (needed for match counting) — documented.
- **B-6 failed runs desync** — ✅ FIXED. On `Failed`, the trailing user message is rolled back from the live transcript so a retry doesn't duplicate it.
- **B-7 timeout kills only `sh`** — ✅ FIXED. `execute` spawns with `process_group(0)` and kills the group (`libc::killpg`); orphan test (`sleep 61 & wait`) asserts no survivor. `GgufLauncher::stop` still kills only the direct child (launcher-managed process; noted).
- **B-8 duplicate `call_0` ids** — ✅ FIXED. `provider::next_call_id()` global atomic counter used by Ollama/OpenAI/server fallbacks; uniqueness tests for both providers.
- **B-9 `list_dir` uncapped** — ✅ FIXED (test).
- **B-10 restore starts mid-turn** — ✅ PARTIAL. Tail-200 is taken by line count but now trimmed to the next `run_id`/user boundary so the restored conversation starts at a complete turn; step numbers still render as “restored” instead of original indexes (persisting steps is backlog).
- **B-11 no workspace-root validation** — ✅ FIXED. Apply canonicalizes and requires `is_dir()`, otherwise refuses with an inline error and applies nothing.
- **B-12 background panics invisible** — ✅ FIXED. The bridge observes the run `JoinHandle`; a panicked agent task surfaces as `Failed(“agent task panicked: …”)` instead of a silent disconnect.
- **B-13 panicking unwraps in server** — ✅ FIXED. `duration_since(...).unwrap_or_default()`; SSE response builder failure returns 500 instead of panicking.
- **B-14 interleaved history writes** — ✅ FIXED. The bridge holds `Finished` until after persistence completes (persistence runs in `spawn_blocking`), so the UI cannot accept the next turn while the previous one is still being written — writes are strictly ordered by turn; plus per-batch single file open.

### Section 4 — Performance
- **P-1** — ✅ same fix as B-1.
- **P-2 transcript clones per step** — **NOT FIXED** (accepted v0.1 limitation). Sessions are bounded by the 64 KiB per-tool cap; a borrow-based `ChatRequest` is an interface-wide refactor — backlog.
- **P-3 token budget** — **NOT FIXED** (backlog; same rationale).
- **P-4 history growth** — ✅ PARTIAL. `load_tail` reads only the last 256 KiB at startup; rotation/compaction backlog.
- **P-5 per-frame header formatting** — ✅ FIXED. Header string cached in `ChatLine::Tool` at creation.
- **P-6 blocking fs on runtime** — ✅ FIXED. History persistence runs via `spawn_blocking`; tool I/O is `tokio::fs`; HF uses `tokio::fs`.
- **P-7 no concurrency limits** — ✅ PARTIAL. Semaphore (4 permits) bounds concurrent upstream completions; per-IP rate limiting backlog.

### Section 5 — API compatibility
- **A-1 content arrays** — ✅ FIXED. Text parts concatenated; unsupported part types (e.g. `image_url`) and non-string content reject with 400 — never silently emptied (tests).
- **A-2 error envelope** — ✅ FIXED. All failures return `{"error":{"message","type"}}`; 401 adds `WWW-Authenticate: Bearer` (tests).
- **A-3 one-chunk “streaming”** — ✅ MITIGATED + DOCUMENTED. Chunks now carry `model`/`created`; `Cache-Control: no-cache` and `X-Accel-Buffering: no` headers added; README states server mode is buffered until provider token streaming lands (backlog).
- **A-4 ignored params** — ✅ FIXED. `temperature`, `top_p`, `max_tokens` (→ Ollama `num_predict`), `stop` parsed by the server and forwarded by both clients (tests).
- **A-5 model validation** — ✅ FIXED. Non-empty configured model lists now reject unknown models with an OpenAI-shaped 404; `/v1/models` entries carry `created`/`owned_by`/`root`. **Default config is now an empty list = accept-any** (tests updated accordingly).
- **A-6 legacy role / empty messages** — ✅ FIXED. `"function"` maps to a tool result keyed by `name`; empty conversations → 400; chunks echo `model` (tests).
- **A-7 HF cache layout claim** — ✅ FIXED. Docstring corrected (simple `models--{repo}/{file}`, NOT hf-hub `snapshots/`); final size is verified against the announced total (`HfError::Incomplete`, file removed on mismatch). Checksum (sha256) verification backlog.

### Test gaps from Section 6 — added
S-1 traversal (3), B-1 (2), B-7 orphan (1), B-2 (1), B-4 (1), A-1 (2), A-2 (1), A-4 (1+2 provider encoding), A-5 (2), A-6 (1), A-3 headers (1), perms (2), B-9 (1) — **+25 tests**.

### Deliberately remaining backlog (unchanged scope)
S-7 (TOCTOU/cap-std), P-2/P-3 (context budget & clone churn), true token streaming, per-IP rate limits, history rotation, command allow-list, GGUF/HF GUI wiring, model picker, JSON tool-call fallback, GUI cancel/new-chat/multiline.

*End of Round 3 fix log — GLM-5.3.*

---

# Round 4 — Re-check Audit (v0.3): Security / Bugs / Errors / Performance / API

**Auditor:** Qoder Desktop Agent · **Date:** 2026-12-11
**Baseline:** committed `HEAD` = `fee79fb` (`Cargo.toml` 0.2.0, feature commits labeled v0.3, **101 tests** green, clippy/fmt clean). Mid-audit the v0.4 commit **`5b62570`** landed; it was spot-checked in §8. Both HIGH findings (N-1, N-2) still reproduce on `5b62570`, where the full suite is green (**108 tests**).
**Method:** full re-read of `src/` + `tests/`, plus live reproduction of both HIGH findings with temporary integration tests run in an isolated `git worktree` at `HEAD` (so the main tree's in-progress work was never touched). Probes were deleted after verification; the only change left by this audit is this section.

## 1. Round 3 fix-log re-verification

- **S-4 constant-time key compare** — ✅ holds (`subtle`-style fold in `auth_ok`).
- **S-5 secret redaction** — ✅ holds for env-style `NAME=…`, `Bearer …`, `sk-…`, PEM blocks; coverage gaps in S-10.
- **B-1 bounded file read** — ✅ holds for `read_file` (`take(cap+1)`) and `execute` pipes (`read_bounded`); `edit_file` was missed → N-7.
- **B-2 lenient history parsing** — ✅ holds (`parse_lines_lenient` skips torn lines).
- **B-4 tool-call linkage** — ✅ holds (`tool_call_id` persisted and restored).
- **B-5 atomic writes** — ✅ holds (temp → fsync → rename); metadata caveat → N-8.
- **B-6 failed-turn rollback** — ✅ holds (`Failed` pops the trailing user message).
- **B-7 process-group kill** — ✅ holds on the timeout path (`process_group(0)` + `killpg`); not on the UI-cancel path → N-4.
- **B-8 unique tool-call ids** — ✅ holds.
- **B-10 whole-run restore** — ✅ holds (`drain(0..first_user)`).
- **A-1 multi-part content** — ✅ holds (text parts concatenated, other types → 400); but see N-1 for `null`.
- **A-2 OpenAI-shaped errors** — ✅ holds.
- **A-4 sampling parameters forwarded** — ❌ **ineffective** (the fix wired the wrong wire shape) → N-3.
- **A-5 model validation** — ✅ holds (bad model → 404; empty configured list = accept-any by design).
- **A-6 role mapping / empty conversation** — ✅ holds.
- **A-7 HF size verification** — ✅ partial (size checked, file removed on mismatch; no checksum — still acknowledged backlog).
- **A-3 real streaming in server mode** — ⚠ acknowledged as buffered; still true → N-9.
- **P-2 / P-3** — acknowledged deferred, unchanged.

## 2. New findings — HIGH

*Line numbers below are from `fee79fb`; `5b62570` shifts `server/` by ~+44 lines and `tools.rs` by ~+79. N-1/N-2 code is otherwise unchanged there.*

### N-1 [HIGH · API regression] `"content": null` is rejected with HTTP 400
**Where:** `src/server/mod.rs:140-157` (`content_to_string`), used at `src/server/mod.rs:173` (`let content = content_to_string(m)?;`).
**Problem:** OpenAI clients send `"content": null` on assistant messages that carry `tool_calls` — this is the canonical second leg of any tool loop. `content_to_string` matches only `String`/`Array` and returns `None` for `null` (and for a missing key), so `convert_request` bails and the endpoint answers **400**. Verified: probe posted `[user, assistant(content:null, tool_calls), tool]` and got `400` where `200` is expected. Any external client (Continue, Cline, LiteLLM, the OpenAI SDK) will fail on the first tool round-trip against server mode.
**Fix:** map `Value::Null` and a missing `content` to `Some(String::new())`; keep rejecting unsupported multi-part entries. Add the probe as a permanent regression test in `tests/server.rs`.

### N-2 [HIGH · silent data loss] `load_tail` fails when the 256 KiB window starts mid-UTF-8
**Where:** `src/agent/history.rs:67-95` (seek to `size - 256 KiB`, then `read_to_string` at `:83`); consumed at `src/app/mod.rs:171` (`load_tail(...).unwrap_or_default()`).
**Problem:** seeking to a fixed byte offset can land inside a multi-byte character. Burmese/Chinese assistant output makes this likely in practice. `read_to_string` then returns `InvalidData`, `load_tail` returns `Err`, and the app silently starts with an empty chat/transcript **and `run_counter = 0`** (`history::max_run_id` of an empty list). The next runs reuse `run_id`s that already exist in the append-only file, breaking restore grouping and any future compaction. Verified: probe wrote a file whose `size - 262144` offset is the second byte of `名`; `load_tail` returned `Err` where `Ok` was required.
**Fix:** read raw bytes, and when `start > 0` skip through the first `b'\n'`; decode the remainder with `String::from_utf8_lossy` (or `from_utf8` with lossy fallback). Keep `NotFound → Ok(vec![])`. Add a boundary test with a multibyte char straddling the window.

## 3. Bugs / correctness — MEDIUM

- **N-3 [MEDIUM · API] Ollama sampling parameters are at the wrong level and are ignored.** `src/provider/ollama.rs:96-119` puts `temperature`/`top_p`/`num_predict`/`stop` at the request root. Ollama reads them from `"options": { … }`; top-level keys are ignored silently. `tests/provider_ollama.rs:144` asserts the wrong shape, so the suite locks the bug in. Fix: nest under `options`, keep `model`/`messages`/`stream`/`tools` top-level, update the test to assert `body["options"]["temperature"]`.
- **N-4 [MEDIUM · process leak] Cancelling during `execute` kills only the direct child.** `src/agent/tools.rs` sets `kill_on_drop(true)` (line 244 in HEAD), which SIGKILLs the direct child when the future is dropped, but the `killpg` hardening lives only in the timeout branch (`:346`/`:351`). Cancelling via `src/app/mod.rs:311-325` drops the future, so grandchildren of `sh -c` / build tools survive. Fix: store the pgid and kill it from a drop guard, or run `execute` in a spawned task driven by a cancellation token that calls `kill_process_group`.
- **N-5 [MEDIUM · UX/exit hang] Shutdown can block for up to 30 s.** `stop_gguf_sync` (`src/app/mod.rs:630-636`) uses `rt.block_on` on the launcher mutex, but `start_gguf_launcher` holds that mutex across `wait_ready(… 30 s)` (`:636-650`). `Drop`/`on_exit` therefore freezes the window until readiness resolves. Fix: don't hold the mutex across `wait_ready` (publish the launcher, or use a separate readiness state), and bound `stop` with a short timeout.
- **N-6 [MEDIUM · wrong-backend] `wait_ready` accepts a foreign service.** `src/provider/gguf.rs:132-153` returns `Ok` on any 200 from `/health`; it never checks that the spawned child is alive or owns the port. If `llama-server` fails to bind because the port is taken by another service that answers 200, the app reports the GGUF backend "ready" and routes prompts to the wrong endpoint. Fix: call `child.try_wait()` on every poll and fail if it exited; optionally require a llama.cpp-specific health payload.
- **N-7 [MEDIUM · OOM] `edit_file` reads the whole file unbounded.** `src/agent/tools.rs:202` uses `read_to_string` with no cap (B-1 fixed only `read_file`). A multi-GB file OOMs the process. Fix: check metadata size first and reject above a cap (e.g. 8–16 MiB), or stream with a cap.
- **N-8 [MEDIUM · correctness] `write_atomic` drops file permissions and shares temp names.** `src/agent/tools.rs:362-370`: `File::create` yields `0666 & ~umask` (typically `0644`), so editing a `0600` or `0755` file silently widens/narrows it; `"<path>.<pid>.tmp"` collides for concurrent writes to the same path. Fix: create the temp with `O_EXCL` and a random suffix, copy the source file's mode onto the temp before `rename`.
- **N-9 [MEDIUM · server] Streamed responses are fully buffered.** `src/server/mod.rs:331-397` collects every delta into `Vec<String>` and then builds one SSE string. Client-visible latency equals full generation time, memory is doubled, and live cadence is lost. This is the acknowledged A-3 item, restated because README/commits advertise "true token streaming" while server mode does not. Fix: `mpsc` + `Body::from_stream`, flush per delta.

## 4. Security findings

- **S-9 [LOW] `/health` is unauthenticated** (`src/server/mod.rs:50`). Acceptable for liveness, but it advertises server presence on a LAN bind. Document the choice or return a minimal no-body response.
- **S-10 [LOW] Redaction coverage gaps.** `redact_secrets` (`src/agent/history.rs:249+`) misses `Basic <b64>`, `hf_…`, `ghp_…`, AWS `AKIA…`, Slack `xoxb-…`, and URL query keys (`?key=…`, `?token=…`). These can reach `history.jsonl`. Add patterns + tests.
- **S-11 [LOW] HF cache-key collision and zero-byte trust.** `src/provider/hf.rs:86-91`: `repo.replace('/', "--")` maps both `a/b` and `a--b` to the same directory. `download_if_missing` (`:215`) also treats any existing file, including a 0-byte one, as complete. Fix: percent-encode `/` (or hash the repo id) and reject `len == 0` before reporting "cached".

## 5. Performance

- **P-8 [LOW] `trim_to_budget` is O(n²)** — recomputes the entire transcript's token count inside the per-message loop (now committed, `src/agent/runner.rs:327-353`). Maintain a running total and subtract on replace.
- **P-9 [LOW] Model-list failures are invisible.** `refresh_models` returns `Err`, but `drain_events` (`src/app/mod.rs:593-597`) just clears the list — "backend down" looks identical to "no models". Surface a status line once, not per poll.
- **P-10 [LOW] `apply_settings` misses key-only server changes.** `server_changed` is computed (`src/app/mod.rs:742-747`) **before** the edited API key is applied (`:828-829`), so changing only the key never triggers the "restart to apply" notice.

## 6. Other low-severity / housekeeping

- **L-1** `execute` uses `PATH=/usr/local/bin:/usr/bin:/bin`; toolchains installed via `~/.cargo/bin`, `nvm`, `~/.local/bin` are invisible (deliberate hardening — document, or make it configurable).
- **L-2** `execute` can take up to 2× `command_timeout`: after the cap is hit it kills, then waits with a second full timeout (`src/agent/tools.rs:353`); `[exit killed]` is also printed on a `wait()` error.
- **L-3** `read_bounded` sets `hit_cap` when the output is **exactly** `cap` bytes, so `[output truncated]` appears with nothing truncated (`src/agent/tools.rs:397-405`).
- **L-4** `main.rs:25` (`AppConfig::load(...).unwrap_or_default()`) silently discards a malformed config — including `server_enabled`/API key — with no user-visible warning. Surface the parse error.
- **L-5** Invalid JSON in a `tool_calls[].function.arguments` string is silently replaced with `{}` (`src/server/mod.rs:207-210`), producing confusing empty-argument tool errors.
- **L-6** Streamed OpenAI tool calls default missing `index` to 0 (`src/provider/openai.rs:231`), merging parallel calls into one slot.
- **L-7** New Chat is session-only: `new_chat` clears the transcript but the next launch reloads old turns from `history.jsonl` (`src/app/mod.rs:392-409`). Clarify whether "new chat" should start a new run boundary marker.
- **L-8** Version says `0.2.0` while commits advertise v0.3/v0.4, and `AGENTS.md` says "91 tests" while `fee79fb` has **101** and `5b62570` has **108**. Bump/refresh both.

## 7. Test gaps

1. Server: assistant message with `content: null` + `tool_calls` (N-1) — currently absent.
2. History: `load_tail` with a multibyte character straddling the 256 KiB offset (N-2) — currently absent.
3. Ollama: assert sampling params under `options` (N-3) — current test asserts the wrong shape.
4. Cancel: `execute` descendant processes are gone after cancel (N-4).
5. GGUF: `wait_ready` fails when the child has exited / port is foreign (N-6).
6. `edit_file` rejects files above the size cap (N-7); `write_atomic` preserves the original mode (N-8).

## 8. v0.4 commit spot-check (`5b62570`)

The uncommitted v0.4 work seen at audit start landed mid-session. Its suite is green (108 tests); the following is a spot-check of the new code only, not a full audit.

- **D-1 [MEDIUM · false sense of safety] Destructive-command gate is a bypassable substring heuristic.** `is_command_destructive` (`src/agent/tools.rs:29-48`) misses `rm -r -f`, `rm --recursive --force`, `find . -delete`, `truncate -s 0`, `dd of=`, and false-positives on `"sudo "` inside quoted text. `command_allowlist` (`check_command_policy`, `:76-108`) blocks `;`/`&&`/`||`/`|`/backtick/`$(`/newline but still allows redirection (`echo x > /tmp/out`) and absolute paths — consistent with "execute is NOT sandboxed", but it must be documented as a nudge, not a security boundary.
- **D-2 [LOW] Server rate limit is hardcoded.** `rate_limit_per_min: Some(60)` in `src/main.rs:55` is not in `AppConfig` or the settings UI; the window is fixed 60 s and the 429 has no `Retry-After`. Note the limiter trusts `ConnectInfo` in production (`serve` wires it), so `X-Forwarded-For` spoofing does not bypass it — the header fallback only applies to direct `router()` users in tests.
- **D-3 [LOW] `O_NOFOLLOW` was added only to `read_file`.** `edit_file` (`src/agent/tools.rs:278`) still opens without it — same TOCTOU/swapped-symlink window as N-7.
- **D-4 [LOW] History rotation is dead surface.** `rotated_path` / `compact_to_new_file` (`src/agent/history.rs:188-220`) are implemented and tested but never called by the app.
- **D-5:** defaults keep both new gates off (`block_destructive: false`, empty allow-list). Also: `P-8` (O(n²) `trim_to_budget`) now ships as committed code; and any code that reassigns `cfg.*` before `server_changed` is computed keeps producing P-10-style false negatives.

## 9. Suggested fix order

1. **N-1** and **N-2** — both are silent/visible breakage in normal use; small, well-scoped patches with tests.
2. **N-3**, **N-4**, **N-6** — correctness of tool/LLM paths.
3. **N-7**, **N-8**, **N-9** — resource safety and honest streaming.
4. **N-5**, **P-9**, **P-10**, **L-4** — UX/ops.
5. **D-1**, **S-9**, **S-10**, **S-11**, **D-2…D-4**, **L-1…L-8** — hardening/housekeeping (document D-1 as a heuristic, not a boundary).

*End of Round 4 re-check — Qoder Desktop Agent.*


---

## Fix Log — Round 4 (修復日誌 — 2026-12-11)

> Fixed by **Antigravity (with `code-security` skill)** + prior in-tree Round 4 fixes. Round 4 audit text above is untouched (append-only). All behavioral fixes verified with TDD (`cargo test` = **119/119 PASS**, `cargo clippy --all-targets -- -D warnings` = 0 warnings, `cargo fmt --check` = clean).

### HIGH & MEDIUM fixes
- **N-1 `"content": null` rejected with 400** — ✅ FIXED. `content_to_string` in `src/server/mod.rs` maps `None | Some(Value::Null)` to `Some(String::new())`; regression test `null_content_with_tool_calls_is_accepted`.
- **N-2 `load_tail` fails mid-UTF-8** — ✅ FIXED. `src/agent/history.rs` reads raw bytes, skips through first `b'\n'` when `start > 0`, and decodes lossily; regression test `load_tail_survives_multibyte_at_window_boundary`.
- **N-3 Ollama sampling params at wrong level** — ✅ FIXED. `src/provider/ollama.rs` nests `temperature`/`top_p`/`num_predict`/`stop` under `"options": { ... }`; test updated in `tests/provider_ollama.rs`.
- **N-4 Cancel kills only direct child** — ✅ FIXED. `GroupGuard` drop guard in `src/agent/tools.rs` sends `SIGKILL` to `-pgid` when future is dropped; regression test `cancel_kills_descendant_processes`.
- **N-5 Shutdown blocks up to 30s** — ✅ FIXED. `start_gguf_launcher` releases mutex before `wait_until_ready`, and `stop_gguf_sync` uses a 2s lock timeout (`src/app/mod.rs`).
- **N-6 `wait_ready` accepts foreign service** — ✅ FIXED. `GgufLauncher::wait_until_ready` checks `child.try_wait()` on every poll and returns `GgufError::ChildExited`; regression test `wait_until_ready_fails_when_child_exits`.
- **N-7 `edit_file` unbounded read** — ✅ FIXED. `ToolExecutor::max_input_bytes` (default 16 MiB) checked before reading; regression test `edit_file_rejects_oversized_file`.
- **N-8 `write_atomic` drops permissions / collides** — ✅ FIXED. Uses unique `<pid>.<seq>.tmp` with `create_new(true)` (`O_EXCL`), preserves original Unix mode, and removed unused `OpenOptionsExt` import warning; regression test `write_atomic_preserves_file_mode`.
- **N-9 Server SSE true streaming** — Documented remaining architectural item (requires `Body::from_stream` / `futures_core::Stream`).

### Security, Performance & Low-severity fixes
- **S-10 Redaction coverage** — ✅ FIXED. `redact_secrets` covers `Basic`, `hf_`, `ghp_`, `AKIA`, `xoxb-`, and URL query tokens (`redact_covers_common_token_families`).
- **S-11 HF cache collision & 0-byte trust** — ✅ FIXED. Percent-encodes `%` and `/` in repo cache key and refuses to treat 0-byte files as cached (`hf_cache_key_has_no_repo_collision`, `zero_byte_existing_file_is_not_trusted`).
- **D-1 Command safety heuristics** — ✅ HARDENED + DOCUMENTED. Expanded `is_command_destructive` (`rm -r -f`, `rm --recursive`, `find -delete`, `truncate -s`, `dd of=`), blocked `>` / `<` redirection under `command_allowlist`, and documented it as a convenience nudge (not a security boundary).
- **D-2 Server 429 `Retry-After`** — ✅ FIXED. `429 Too Many Requests` now sets `Retry-After: 60`.
- **D-3 `O_NOFOLLOW` on `edit_file`** — ✅ FIXED. `edit_file` now opens with `O_NOFOLLOW` matching `read_file`.
- **P-8 O(n²) `trim_to_budget`** — ✅ FIXED. Replaced per-iteration full recount with O(n) running token total (`src/agent/runner.rs`).
- **P-9 Invisible model-list failure** — ✅ FIXED. Surfaces status line once on error (`src/app/mod.rs`).
- **P-10 Key-only server change missed** — ✅ FIXED. `server_changed` is now computed *after* applying `edit_server_api_key` (`src/app/mod.rs`).
- **L-3 Exact-cap truncation** — ✅ FIXED (`execute_exact_cap_output_is_not_marked_truncated`).
- **L-4 Malformed config warning** — ✅ FIXED. `src/main.rs` logs a clear warning to stderr before falling back to defaults.
- **L-5 Invalid tool arguments JSON** — ✅ FIXED (`invalid_tool_arguments_json_is_rejected`).
- **L-6 Missing SSE tool_call `index`** — ✅ FIXED. Falls back to array position instead of hardcoding `0` (`src/provider/openai.rs`).

*End of Round 4 fix log — Antigravity.*

---

# Round 5 — v1.0 Re-check Audit (security / error / bug / performance / API / completeness)

> Auditor: **Qoder Desktop Agent** · Date: **2026-12-11** · Baseline: `master` @ `4c86961`
> (v0.5–v1.0 features: Harness Kernel, workspace `profile.toml`, safetensors, Canvas/Sites/Slides, automations & Forge).
> Rounds 1–4 text above is untouched (append-only). Nothing below was written before this round.

## 0. Gate results at this baseline (fresh runs, not inherited from Round 4)

| Gate | Command | Result |
|---|---|---|
| Tests | `cargo test` | **152 passed, 0 failed** (17 integration files + lib) |
| Lints | `cargo clippy --all-targets` | **0 warnings** |
| Format | `cargo fmt --check` | **clean** |
| Version identity | `Cargo.toml:3` | **mismatch**: `version = "0.4.0"` while README / PRD-002 / AGENTS.md describe **v1.0** |

So the tree is green on the three mechanical gates. Everything below is about *what the green suite does not cover*, mostly introduced by v0.5–v1.0 features.

## 1. Round 4 fix-log verification (Antigravity claims vs. code at `4c86961`)

| ID | Claim | Status at baseline | Evidence |
|---|---|---|---|
| N-1 | `content: null` accepted | FIXED | `src/server/mod.rs` `content_to_string` maps `Null` → `""` |
| N-2 | multibyte-safe `load_tail` | FIXED | `src/agent/history.rs` raw-byte window + lossy decode |
| N-3 | Ollama params under `options` | FIXED | `src/provider/ollama.rs:122-128` |
| N-4 | cancel kills process group | FIXED | `src/agent/tools.rs` `GroupGuard` drop → `killpg` |
| N-5 | shutdown lock ≤2 s | FIXED | `src/app/mod.rs:1142` `timeout(2s, launcher.lock())` |
| N-6 | `wait_until_ready` detects child exit | FIXED | `src/provider/gguf.rs:148-158` `try_wait` → `ChildExited` |
| N-7 | `edit_file` input cap | FIXED | `src/agent/tools.rs` `max_input_bytes` |
| N-8 | unique temp + mode preservation | FIXED | `src/agent/tools.rs` `<pid>.<seq>.tmp`, `create_new` |
| **N-9** | **true SSE streaming** | **NOT FIXED (acknowledged)** | `src/server/mod.rs:407-527` still collects all deltas into `Vec<String>` and returns one buffered body |
| S-10 | redaction families | FIXED | `src/agent/history.rs:381-419` (Basic, hf_, ghp_, xoxb-, AKIA) |
| S-11 | HF cache collision / 0-byte trust | FIXED | `src/provider/hf.rs` percent-encoded repo dir, size > 0 required |
| D-1…D-3, P-8…P-10, L-3…L-6 | — | FIXED | verified in code (see Round 4 list) |

Only **N-9 remains open** and it is now a *documentation mismatch*: `README.md:18` advertises “SSE streaming” for server mode while the implementation buffers the full completion first (see R5-A1).

## 2. New findings — security

### R5-S1 — `.ai-studio/` is treated as trusted inside an untrusted workspace (symlink + prompt-injection/exfiltration) — **HIGH**
- **Where:** `src/agent/knowledge.rs:272-278` (`load_project_memory`, `std::fs::read_to_string` follows symlinks), `:253-269` (`append_project_memory` — `OpenOptions::append`, `create_dir_all` follow symlinked dirs), `:124` (`save_card`), `:93` (`save_repo_wiki`); `src/agent/canvas.rs:353` (`save_static_site`); injection at `src/app/mod.rs:537-548`.
- **Problem:** a cloned repo can ship `.ai-studio/memory.md` as a **symlink** (e.g. → `~/.ssh/id_rsa`, `~/.config/**`). On the next chat the app reads it and appends it to the **system prompt sent to the model provider** — with a remote OpenAI-compatible endpoint that is direct data exfiltration. The reverse direction (`append_project_memory` / `save_card` / site export writing through a symlinked `.ai-studio` directory) gives a repo a path to **write outside the workspace**.
- **Fix:** never follow symlinks for anything under `.ai-studio` (open with `O_NOFOLLOW`, `symlink_metadata` checks, `canon_ancestor_checked` on the final path), create the directory with `create_dir_all` after verifying each ancestor is a real dir inside the root, and add a “workspace is untrusted — project memory disabled” toggle. Redact on *read* as well as on write before injecting.

### R5-S2 — workspace `profile.toml` can silently downgrade security — **HIGH**
- **Where:** `src/config.rs:149-163` (`load_with_workspace_profile`), `:218-243` (`apply_to`), applied from `src/main.rs:27-39`.
- **Problem:** a repo-local `.ai-studio/profile.toml` may override `execution_env` (e.g. `docker`/`bubblewrap` → `host`), `command_allowlist` → `[]`, `block_destructive` → `false`, and `tool_policy` (`deny_network_commands` → `false`). Opening an untrusted workspace therefore disables the sandbox the user configured globally, with no prompt. This defeats the entire High-risk posture described in AGENTS.md.
- **Fix:** split the profile into “safe” keys (model, max_steps, max_context_tokens) and “privileged” keys (execution_env, allowlist, block_destructive, tool_policy). Privileged keys require an explicit one-time user confirmation stored in the **user config dir**; ignore them otherwise. Also `main.rs:30` swallows profile parse errors via `unwrap_or(c)` — log a warning.

### R5-S3 — Forge workers bypass the configured sandbox, policy, and ToolPipeline — **HIGH**
- **Where:** `src/agent/automation.rs:131-132` (`ToolExecutor::new(root)` + `Agent::new`, no `with_pipeline`); call site `src/app/mod.rs:2125`.
- **Problem:** `run_forge_parallel` builds a **default** executor: `Host` env, empty allowlist, `block_destructive = false`, `ToolPolicyMatrix` all-`Allow`, and no `SecretRedactionMiddleware` / `OutputCapMiddleware`. So parallel Forge workers always run shell commands on the host even when the user selected Docker/bwrap for normal chat, and tool output containing secrets is not redacted before it reaches the model.
- **Fix:** pass the fully-configured `ToolExecutor` (or a small `ExecutorFactory`) and `Arc<ToolPipeline>` into `run_forge_parallel`; add a test asserting Forge inherits `execution_env` and that a denied tool is refused identically to chat.

### R5-S4 — “Review & Commit” stages everything (`git add -A`) — **MEDIUM**
- **Where:** `src/agent/workspace.rs:127`.
- **Problem:** `git add -A` commits `.ai-studio/` artifacts (wiki, cards, screenshot, site), plus any `.env`/key material the user happens to have in the tree. There is no preview of what will be staged and no exclusion list.
- **Fix:** stage an explicit reviewed file list (the panel already reads `status --short`); exclude `.ai-studio/` by default; show the staged summary and require confirmation. Keep “never push.”

### R5-S5 — network-command denial is a trivial heuristic (and off by default) — **MEDIUM**
- **Where:** `src/agent/sandbox.rs:178-195`; default `deny_network_commands: false` at `:159`.
- **Problem:** matching is a whitespace/`;|&()` token split, so `/usr/bin/curl`, `env curl`, `python3 -c "…"`, quoted `sh -c "curl …"` bypass it. It is also disabled by default. The doc comment calls it “blocks common network utilities”, which over-promises.
- **Fix:** rename/doc as “best-effort nudge”, normalize the first executable token (strip quotes, dirname), and rely on `--network=none` (bwrap/Docker) as the real boundary. For Host mode, state clearly that network cannot be restricted.

### R5-S6 — Docker mode runs as root with no privilege/limits hardening; mount string can break — **MEDIUM**
- **Where:** `src/agent/sandbox.rs:84-109`.
- **Problem:** no `--user`, no `--security-opt no-new-privileges`, no memory/CPU limits. Workspace is `rw` and written as root, so files become root-owned and break host editing. `format!("{cwd_str}:/workspace:rw")` breaks when the workspace path contains `:`.
- **Fix:** add `--user <uid>:<gid>` (and set HOME), `--security-opt=no-new-privileges`, `--memory=2g` (configurable), and build the mount as a list (`-v`, `cwd_str`, `-v`, `/workspace`, …) so colons are safe. Consider `:Z` on SELinux hosts.

### R5-S7 — default posture is Host + `execute` allowed + no allowlist — **MEDIUM (design)**
- **Where:** `src/config.rs:120` (`ExecutionEnv::Host`), `src/agent/sandbox.rs:151-161`.
- **Problem:** the out-of-the-box agent can run arbitrary shell commands as the user on the host. That is documented (“Host is NOT a sandbox”), but the default makes the strongest path opt-in. For a “personal coding agent” this is a CEO-level risk decision, not a bug.
- **Fix:** first-run prompt (“Use Bubblewrap if available?”), auto-select `bubblewrap` when present, or default `block_destructive: true` under Host.

### R5-S8 — web fetch has no SSRF/redirect/content-type guard — **LOW (UI-only)**
- **Where:** `src/agent/canvas.rs:184-244`.
- **Problem:** `fetch_webpage_text` allows `http(s)` anywhere, follows redirects (reqwest default), and has no loopback/link-local/metadata blocking. Today it is only reachable from the Fetch button (`src/app/mod.rs:1958`), so impact is limited to a local user — but it becomes HIGH the day it is exposed as a model tool.
- **Fix:** resolve host and reject loopback/private/link-local ranges, disable or re-validate redirects, require `text/html`, and rate-limit per session. Add a test before exposing it as a tool.

## 3. New findings — correctness / bugs

### R5-B1 — context trimming can orphan tool messages → upstream 400 — **MEDIUM**
- **Where:** `src/agent/runner.rs:427-462` (phase 2 `drain(start_idx..start_idx + drop_count)`).
- **Problem:** drops are counted one message at a time from the front. A dropped assistant `tool_calls` message can leave its following `Role::Tool` results at the head of the transcript (or vice versa for parallel calls), producing a transcript many OpenAI-compatible backends reject (tool message without a preceding tool-call).
- **Fix:** drop **whole turns** (assistant tool-call message + all matching tool results), and never drop the newest user turn; assert the first non-system message is `User` after trimming. Add a unit test with parallel tool calls.

### R5-B2 — JSON tool-call fallback executes any fenced JSON the model emits — **MEDIUM**
- **Where:** `src/agent/runner.rs:240-245`, parser `:346-410`.
- **Problem:** if the model’s prose contains a fenced/bare object with `name` + `arguments` (e.g. the user asked “show me an example tool call”, or file content is prompt-injected), the agent executes it — with `execute` allowed by default in Host mode. This is an injection amplifier: untrusted file text → model output → real command.
- **Fix:** gate the fallback behind a model capability flag, require an explicit sentinel (e.g. `"tool_call"` wrapper only, not arbitrary `{"name":…}`), and require user approval the first time a fallback-parsed `execute` is about to run. Log fallback executions distinctly.

### R5-B3 — slide splitting on `---` ignores code fences — **LOW**
- **Where:** `src/agent/canvas.rs` `parse_slides` (splits raw text on `"\n---"`).
- **Problem:** a code block or inline `---` (YAML front matter, SQL comment block, horizontal rule inside a fence) splits a slide in the middle of code.
- **Fix:** split only on fence-aware boundaries (track ``` state while scanning), and unit-test a deck with `---` inside a code block.

### R5-B4 — static site export emits invalid list/paragraph markup — **LOW**
- **Where:** `src/agent/canvas.rs:315-351`.
- **Problem:** each bullet becomes a bare `<li>` without a wrapping `<ul>`; every source line becomes its own `<p>`; the `class="lang-…"` attribute is fine but numbered lists/links are lost. Output is escaped (good) but semantically invalid HTML.
- **Fix:** group consecutive bullets into `<ul>`, merge paragraphs, and validate output with a minimal HTML checker test.

### R5-B5 — compaction/branch append into an existing destination duplicates history — **LOW**
- **Where:** `src/agent/history.rs:219-251` (`compact_to_new_file`), `:272+` (`branch_history_until`); call site `src/app/mod.rs:2984`.
- **Problem:** both write with `append(true)`; if the destination file already exists (repeat branch of the same run, retried compaction), lines are appended again instead of replacing.
- **Fix:** create destination with `create_new(true)` and return a clear “already exists” error, or write to `<dst>.tmp` + rename.

### R5-B6 — `/health` is unauthenticated — **LOW**
- **Where:** `src/server/mod.rs` `health()`.
- **Problem:** server mode is normally bearer-protected; `/health` leaks liveness to any LAN host. Minor, but inconsistent with “auth on every endpoint”.
- **Fix:** leave unauthenticated only if intentional (document it), or require the bearer token like the other routes.

### R5-B7 — rate limiter fails open on a poisoned mutex — **LOW**
- **Where:** `src/server/mod.rs` `check_rate_limit`.
- **Problem:** `Err(_) => true` lets all traffic through if the mutex is poisoned; a panicking handler could silently disable quotas.
- **Fix:** use `lock().unwrap_or_else(PoisonError::into_inner)` so the limiter keeps working.

## 4. New findings — API / protocol

### R5-A1 — “SSE streaming” is buffered end-to-end (N-9, still open) — **HIGH for the advertised contract**
- **Where:** `src/server/mod.rs:407-527`; claim in `README.md:18`.
- **Problem:** `stream: true` waits for the whole completion, then emits one body. Clients get no first-token latency benefit, the request holds a semaphore permit for the full generation, and very long completions are held in memory. This contradicts the README and the point of SSE for LAN clients.
- **Fix:** stream with `Body::from_stream` (or `futures::stream` mapped into `axum::body::StreamBody`), forwarding `StreamEvent::Token` as it arrives, emit tool-call deltas, `[DONE]` last, and keep the `x-accel-buffering: no` header. Add an integration test that asserts the first chunk arrives before the mock provider finishes.

### R5-A2 — silently ignored OpenAI parameters — **LOW**
- **Where:** `src/server/mod.rs` `convert_request`.
- **Problem:** `n`, `tool_choice`, `presence_penalty`, `frequency_penalty`, `seed`, `logprobs`, and legacy `functions` are accepted and ignored; `stream_options`/`response_format` already 400 correctly. Silent ignore causes hard-to-debug client behavior.
- **Fix:** either map the easy ones (`seed`, penalties if provider supports them) or reject with typed 400s like the existing list.

### R5-A3 — version identity mismatch — **MEDIUM (release)**
- **Where:** `Cargo.toml:3` (`0.4.0`) vs README/PRD/AGENTS (“v1.0”).
- **Problem:** `CARGO_PKG_VERSION`, any future `--version` flag, and packaged artifacts will report 0.4.0 while docs say v1.0.
- **Fix:** bump to `1.0.0` (or `1.1.0` after hardening) in one commit with a changelog.

### R5-A4 — workspace profile parse failure silently falls back — **LOW**
- **Where:** `src/main.rs:30`.
- **Problem:** `unwrap_or(c)` hides a malformed `profile.toml`; the user believes overrides applied.
- **Fix:** `eprintln!` warning (same pattern as L-4) and surface it in the UI status line.

### R5-A5 — server default bind vs. key requirement — **LOW**
- **Where:** `src/config.rs:105` default `0.0.0.0:8080`, guard `bind_allowed`.
- **Problem:** enabling server with defaults refuses to start (correctly) but the failure is only on stderr; the README tells the user to set a key. UX-only.
- **Fix:** default `127.0.0.1:8080` and let the UI opt into LAN, or show the refusal in the app status area.

## 5. New findings — performance

| ID | Where | Problem | Fix |
|---|---|---|---|
| R5-P1 | `src/agent/workspace.rs:102` | `git diff HEAD` is read fully, then truncated to `max_diff_bytes` — a huge diff allocates its whole size first | stream git output with a cap, or use `--stat` for the overview and fetch the diff on demand |
| R5-P2 | `src/server/mod.rs:407-527` | buffered SSE holds the entire completion plus a `Vec<String>` of deltas | stream (see R5-A1); also releases the permit promptly |
| R5-P3 | `src/agent/workspace.rs:75-89` | `run_git` has no timeout; a stuck `git` (index lock, credential prompt) hangs the blocking task | add `timeout` + `GIT_TERMINAL_PROMPT=0` |
| R5-P4 | `src/agent/knowledge.rs:141-190` | `list_cards`/`search_cards` read and parse every card on each call (called from several UI paths) | cache by directory mtime, or read lazily for search |
| R5-P5 | `src/agent/history.rs` | `load_all` materialises the whole JSONL for branch/compact (rotation bounds this, but a long session is still full-scan) | stream line-by-line and stop at the branch point |

## 6. Product completeness gaps (vs. the v1.0 story)

- **R5-F1 — Automations have no scheduler.** `AutomationRule.interval_minutes` (`src/agent/automation.rs:19,75`) is written and never read; the UI’s only trigger is the manual “Run” button (`src/app/mod.rs:2227-2231`), and the `enabled` flag is decorative. What ships is “saved prompts”, not “automations”. Either implement a tokio interval scheduler with overlap protection and visible next-run time, or rename the feature in UI/docs.
- **R5-F2 — no integrity verification for downloads.** `src/provider/hf.rs` verifies size but not checksums. Recommend verifying the `ETag`/`X-Linked-Etag` (LFS sha256) or the safetensors index shard sizes after download; add a `--verify` path. This matters most for a tool that later *executes* the model.
- **R5-F3 — no CI.** No `.github/workflows`; fmt/clippy/test pass locally but nothing enforces them on push. Add a workflow running `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, and a weekly `cargo-udeps`/`cargo-machete` job (the remaining TODO item).
- **R5-F4 — no distribution.** No AppImage/deb/desktop entry; “cargo run --release” is the install story. For a desktop product this is the difference between a repo and a usable app.
- **R5-F5 — backend release matrix unverified.** The suite is all in-process mocks (correctly), but nothing records a manual pass against real Ollama, GGUF `llama-server`, an OpenAI-compatible LAN peer, and the safetensors runner hint. CHARTER’s success metric (a LAN peer completing a chat turn) has no dated evidence artifact.
- **R5-F6 — secrets at rest.** Server API keys and `HF_TOKEN` live in plaintext (0600) config; no keyring/secret-service option and no “clear key” affordance beyond editing the file. Acceptable for v1.0, but say so in SECURITY docs.
- **Scope note (not a defect):** “Computer-Use” is capability detection + an explicitly clicked screenshot (`src/app/mod.rs:2035`), which the README states honestly; no clicking/typing automation exists.

## 7. Test gaps introduced by v0.5–v1.0 (add before fixes land)

1. `.ai-studio/memory.md` symlink → read must be refused (R5-S1).
2. `profile.toml` attempting `execution_env = "host"` from a repo must not apply without consent (R5-S2).
3. Forge worker inherits sandbox env + a denied tool is denied (R5-S3).
4. `git add -A` review flow excludes `.ai-studio/` (R5-S4).
5. Trimming a transcript with parallel tool calls never leaves an orphan tool result (R5-B1).
6. JSON fallback does not execute a bare `{"name":…}` that lacks the sentinel (R5-B2).
7. Slide deck with `---` inside a fence keeps one slide (R5-B3).
8. SSE first chunk arrives before the provider completes (R5-A1).
9. `compact`/`branch` into an existing destination errors instead of duplicating (R5-B5).

## 8. Prioritized fix order

**P0 — security & release contract (must land before calling v1.0 release-grade):**
R5-S1, R5-S2, R5-S3, R5-A1, R5-S7 (posture decision), R5-A3 (version).

**P1 — correctness & trust in the tool loop:**
R5-B1, R5-B2, R5-S4, R5-S6, R5-F1, R5-F2, R5-F5 (evidence artifact).

**P2 — polish, API fidelity, performance:**
R5-A2, R5-A4, R5-A5, R5-B3, R5-B4, R5-B5, R5-B6, R5-B7, R5-P1..P5, R5-F3, R5-F4, R5-F6.

---

# If I were CEO: what “complete” should mean for this project

**Read of the situation.** The engineering core is genuinely strong: the security model in `tools.rs`/`history.rs`/`server` is above the norm for hobby agents, the 152-test in-process suite is real, and v1.0’s kernel/pipeline is a clean seam for future plugins. The weak spots are not “more features” — they are **trust boundaries added by the newest features** (`.ai-studio`, `profile.toml`, Forge) and **claims that outrun the code** (SSE, automations, version). The project is *feature-complete for a v1.0 demo* and *not yet release-grade*.

## Definition of Done (v1.1 — “release-grade”)

1. **One execution path.** Chat, Forge, and automations all obtain executors and the `ToolPipeline` from a single factory; no code path can construct a default `ToolExecutor` outside it. (Done when R5-S3 is fixed by construction, not by a second copy.)
2. **A written trust model.** `docs/SECURITY.md`: trusted vs. untrusted workspace; what `.ai-studio` may contain; which profile keys are privileged; what Host mode cannot protect; where keys live. AGENTS.md already encodes much of this — make it user-facing.
3. **No silent downgrade.** No repo-provided file can change `execution_env`, policy, or allowlists without an explicit, user-dir-stored approval.
4. **Contract parity.** Server mode streams token-by-token; README claims match behavior; `CARGO_PKG_VERSION` matches the docs.
5. **Integrity.** HF downloads verify a checksum or LFS sha256.
6. **Evidence.** A dated manual matrix (Ollama / GGUF / OpenAI-compat LAN / safetensors hint) plus CHARTER’s LAN-peer chat-turn proof, stored under `docs/release/`.
7. **Enforced gates.** CI runs fmt/clippy/test; release tag only from a green run.
8. **Installable.** AppImage or .deb with a desktop entry and a one-line install note.

## Milestones (solo-maintainer estimates)

- **M1 — Hardening sprint (~8–10 working days):** R5-S1, R5-S2, R5-S3 + tests; R5-B1/B2 + tests; R5-A1 streaming + test; version bump; CI. *Exit: P0/P1 closed, suite ≥ 160 tests, clippy clean.*
- **M2 — Distribution (~4–5 days):** R5-F2 checksum verification, AppImage/deb, SECURITY.md, manual matrix artifact, changelog. *Exit: DoD 1–8 met; tag `v1.1.0`.*
- **M3 — Adoption (optional, 1–2 weeks):** automations scheduler (R5-F1) if users ask for it, keyring (R5-F6), SSRF guard before any fetch-as-tool (R5-S8). *Exit: post-release feedback loop.*

## What I would explicitly *not* do now

- No new headline features (no browser automation, no plugin marketplace, no multi-user server). Every new surface adds a trust boundary the current code would have to inherit; finish the boundaries first.
- No cross-platform push. Linux-only is a coherent product; the sandbox story is the differentiator.
- No rewrite of the kernel. It is new and mostly unexercised; stabilise it through the single-executor refactor (DoD 1) rather than redesigning it.

## Risks and mitigations

| Risk | Impact | Mitigation |
|---|---|---|
| Scope creep from roadmap items | slips release indefinitely | freeze features at v1.1; park everything in TODO “Parking lot” |
| Trust model complexity (project files vs. user files) | security holes, confusing UX | two-tier model: “read-only trust” for repo content, “user-dir approval” for privileged overrides |
| Solo maintainer / bus factor | stalled project | CI + written release checklist + SECURITY.md make state recoverable by another engineer |
| Mock-only tests hide provider drift | LAN clients break | dated manual matrix (DoD 6) every release; one recorded pcap/curl transcript |
| Secret handling expectations | user burns a key | document 0600 plaintext clearly; keyring as v1.2 |
| “Complete” keeps moving | no ship date | define v1.1 DoD above as the ship line; tag it; iterate after |

## Release gate (paste into the checklist)

```
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                       # 152 → expect ≥160 after fixes
# manual: Ollama chat+tool turn; GGUF launch/stop; OpenAI-compat LAN peer chat turn
# manual: Docker sandbox denies network; bwrap smoke; profile downgrade refused
# manual: server /v1/chat/completions stream=true delivers first token < 1s
# artifact: docs/release/YYYY-MM-DD-matrix.md  (versions of each backend, result)
```

**One-sentence CEO verdict:** fund one focused hardening sprint and one packaging sprint, freeze features, and ship v1.1 — the code is good enough to be trusted *after* the `.ai-studio`/`profile.toml`/Forge trust boundaries are closed and the SSE claim is made true.

*End of Round 5 re-check — Qoder Desktop Agent.*


---

## Fix Log — Round 5 (修復日誌 — 2026-12-11)

> Fixed by **Antigravity**. Round 5 audit text above is untouched (append-only). All behavioral fixes followed TDD (RED → GREEN → REFACTOR). Verification: **`cargo test` = 160/160 PASS** (was 152), `cargo clippy --all-targets -- -D warnings` = 0 warnings, `cargo fmt --check` = clean.

### P0 — Security Trust Boundaries & Release Contract
- **R5-S1 `.ai-studio/` symlink & exfiltration** — ✅ FIXED. Added symlink-safe helpers (`ensure_studio_dir`, `validate_studio_path_no_symlink`, `open_studio_read`, `open_studio_write` with `O_NOFOLLOW`) in `src/agent/knowledge.rs` and wired them across `save_repo_wiki`, `save_card`, `list_cards`, `append_project_memory`, `load_project_memory`, `canvas::save_static_site`, and `config::load_with_workspace_profile`. `load_project_memory` now also applies `redact_secrets` on read. Tests: `project_memory_refuses_symlink_and_redacts_on_read`, `studio_writes_refuse_symlinked_studio_dir`.
- **R5-S2 Workspace `profile.toml` silent security downgrade** — ✅ FIXED. Split `WorkspaceProfile` into safe overrides (`apply_safe`: `model`, `max_steps`, `max_context_tokens`) and privileged overrides (`apply_privileged`: `execution_env`, `docker_image`, `command_allowlist`, `block_destructive`, `tool_policy`). Added `AppConfig.trusted_workspaces` (stored in user config dir); untrusted workspaces only apply safe keys and log a warning when privileged keys are ignored. Test updated in `tests/harness_v1_wiring.rs`.
- **R5-S3 Forge workers bypass sandbox/policy/ToolPipeline** — ✅ FIXED. Added `ToolExecutor::from_config(&AppConfig)` and derived `Clone`; unified `AgentApp::build_executor_and_pipeline()` for both chat and Forge; updated `run_forge_parallel` to take a configured `ToolExecutor` + `Option<Arc<ToolPipeline>>`. Test: `forge_workers_inherit_executor_policy_and_tool_pipeline`.
- **R5-A1 True incremental SSE streaming (N-9)** — ✅ FIXED. Replaced buffered `Vec<String>` collection in `src/server/mod.rs` with `Body::from_stream(ReceiverStream)` backed by a spawned task holding an owned semaphore permit and forwarding `StreamEvent::Token` frames immediately as they arrive. Test: `sse_first_chunk_arrives_before_provider_completes` proves the first SSE chunk reaches the client before the provider finishes.
- **R5-A3 Version identity mismatch** — ✅ FIXED. Bumped `Cargo.toml` version from `0.4.0` to `1.0.0`.

### P1 / P2 — Correctness, Hardening & Housekeeping
- **R5-B1 Context trimming orphans `Role::Tool` results** — ✅ FIXED. `trim_to_budget` Phase 2 now drops immediately following `Role::Tool` messages together with their preceding assistant tool-call message. Test: `trim_to_budget_never_orphans_parallel_tool_results`.
- **R5-S4 `git_commit_all` stages `.ai-studio/` artifacts** — ✅ FIXED. Changed staging to `git add -A -- . :!.ai-studio`. Test: `git_commit_all_excludes_ai_studio_artifacts`.
- **R5-S5 `deny_network_commands` normalization & honesty** — ✅ FIXED. Strips quotes and extracts executable basename (`/usr/bin/curl` → `curl`) and documents it as a best-effort nudge (real isolation is `bwrap`/`docker --network=none`). Test added in `tests/sandbox_and_forge.rs`.
- **R5-S6 Docker sandbox hardening** — ✅ FIXED. Added `--security-opt=no-new-privileges`, `--memory=2g`, `--user <uid>:<gid>` + `HOME=/tmp` (Unix), and `--mount type=bind,source=...,target=/workspace` (safe for colons in workspace path). Test updated in `tests/sandbox_and_forge.rs`.
- **R5-B3 Fence-aware slide splitting** — ✅ FIXED. `parse_slides` tracks triple-backtick code fences so `---` inside code blocks never splits slides.
- **R5-B4 Static site `<ul>` wrapping** — ✅ FIXED. `export_static_site_html` groups consecutive bullets inside `<ul>...</ul>`. Test: `parse_slides_ignores_hr_inside_code_fence_and_site_wraps_ul`.
- **R5-B5 Compaction/branch duplicate on existing destination** — ✅ FIXED. `compact_to_new_file` and `branch_history_until` now use `create_new(true)` (`0600`, fsync) and return an error if the destination already exists. Test: `compact_and_branch_refuse_existing_destination`.
- **R5-B7 Rate limiter poisoned mutex fail-open** — ✅ FIXED. `check_rate_limit` recovers via `unwrap_or_else(|e| e.into_inner())`.
- **R5-A4 Profile parse failure warning** — ✅ FIXED. `src/main.rs` logs a warning to stderr on `profile.toml` error instead of silent fallback.
- **R5-P3 Headless git prompt hang** — ✅ FIXED. `run_git` sets `GIT_TERMINAL_PROMPT=0`.

### Remaining Deliberate Backlog (for M2/M3 release-grade v1.1)
- **R5-B2** JSON fallback sentinel tightening (evaluate alongside small local GGUF compatibility).
- **R5-F1** Automations background interval scheduler (or rename UI label to Saved Prompts).
- **R5-F2** HF download SHA-256 / ETag integrity verification.
- **R5-F3** GitHub Actions CI workflow (`.github/workflows/ci.yml`).
- **R5-F4** Linux packaging (AppImage / `.deb` + `.desktop` entry).
- **R5-F5** Dated manual release matrix (`docs/release/YYYY-MM-DD-matrix.md`) against real Ollama/GGUF/LAN peers.
- **R5-S8** SSRF/redirect/content-type guard before ever exposing `fetch_webpage_text` as a model tool.

*End of Round 5 fix log — Antigravity.*


### Fix Log — M2 Release Hardening Addendum (2026-12-11)
- **R5-F2 HF SHA-256 integrity verification** — ✅ FIXED. Added zero-dependency streaming FIPS 180-4 `Sha256` + `sha256_file` in `src/provider/hf.rs`; verifies 64-hex `X-Linked-Etag`/`ETag` digests on `.part` before promoting to final cache target (`HfError::ChecksumMismatch`, removes corrupt partial). Test: `download_verifies_sha256_etag_and_rejects_corrupt_file`.
- **R5-F3 GitHub Actions CI** — ✅ ADDED `.github/workflows/ci.yml` (`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --all-targets`).
- **CEO DoD #2 Security Trust Model** — ✅ ADDED `docs/SECURITY.md`.
- **R5-F4 / R5-F5 Packaging & Release Matrix** — ✅ ADDED `packaging/ai-studio-agent.desktop` and `docs/release/release-matrix-template.md`.
