# TODO — ai-studio-agent

Living task list. Work top-down within a milestone; every item follows the
repo rules in `AGENTS.md` (TDD, 2h time-boxes, commit–never-push, `error.md`
append-only). Tick items only when `cargo test` is green and clippy/fmt are
clean.

---

## v0.2 — "Own Models, Fully Wired" (next release)

**Goal:** all three model sources (Ollama / GGUF / HuggingFace) usable
end-to-end from the GUI. This completes the project's original promise —
right now GGUF + HF exist as tested library code but have no UI.

### 1. GGUF backend wiring
- [x] `Backend::Gguf { model_path, binary, port, extra_args }` in `src/config.rs` (+ TOML round-trip tests)
- [x] Auto-detect the llama.cpp server binary: `lu-llama-server` → `llama-server` → explicit path in Settings
- [x] Settings UI: `.gguf` file picker → on Apply, spawn `GgufLauncher`, `wait_ready`, then route chat through `OpenAiCompatClient` at `http://127.0.0.1:{port}`
- [x] Lifecycle: auto-stop the child process on app exit; "backend running" status line; stop button
- [x] Tests: config enum round-trip; launcher arg construction; health-wait against an in-process mock
- **Acceptance:** pick a real `.gguf` in Settings → chat works → no orphan `llama-server` process after exit

### 2. HuggingFace download panel
- [x] Settings section: repo id + GGUF filename inputs, "Download" button
- [x] Progress events → progress bar in the chat/status area (reuse `mpsc` bridge pattern)
- [x] `HF_TOKEN` support (read env var; forward as `Authorization: Bearer` header) + test with mock
- [x] Skip (with notice) when `target_path` already exists; "open cache folder" hint
- **Acceptance:** download a small public GGUF from HF into the cache, then select it as a GGUF backend via item 1

### 3. Model picker
- [x] `OllamaClient::list_models()` → `GET /api/tags` (TDD against mock server)
- [x] `OpenAiCompatClient::list_models()` → `GET /v1/models`
- [x] Settings: dropdown populated from the active backend, falls back to free-text when the backend is unreachable
- **Acceptance:** with Ollama running, installed models appear and are selectable without typing

### v0.2 release gate
- [x] Full suite green, clippy 0, fmt clean
- [x] README + PRD updated; `git commit` (no push)
- [ ] Quick manual pass: one chat turn per backend (Ollama, GGUF, LAN peer)

---

## v0.3 — UX & Streaming

### 4. True token streaming
- [x] `LlmProvider::chat_stream` returning an event channel; Ollama NDJSON + OpenAI SSE parsing
- [x] Server mode: pass-through streaming instead of the single buffered chunk
- [x] GUI: live token rendering in the chat view; step events keep working

### 5. GUI basics
- [x] Cancel running turn (`AbortHandle` or `CancellationToken`; kill in-flight `execute`)
- [x] New Chat button (clears `transcript` + `chat`, keeps history file untouched)
- [x] Show tool `arguments` in the 🔧 inspector next to `result`
- [x] Multiline input (Enter = send, Shift+Enter = newline)

---

## v0.4 — Safety & Long Sessions

### 6. Command safety
- [x] Optional command allow-list / destructive-command safety gate for `execute` calls (config flags + GUI settings)
- [x] JSON-protocol tool-call fallback for small models without native function calling (parse tool-call blocks from `resp.content`, tests)

### 7. Context & storage management
- [x] Token/context budget: approximate count, drop/summarize oldest tool outputs first
- [x] History rotation (`history-YYYYMMDD.jsonl`) + zero-overwrite compaction helper
- [x] TOCTOU hardening: `O_NOFOLLOW` open after component-safe resolve
- [x] Server: per-IP rate limiting; explicitly reject `stream_options` / `response_format` with typed 400s

---

## Housekeeping (any release, small)

- [x] Move hardcoded constants into `AppConfig`: HTTP timeouts (5s/10s/600s), health poll (500ms), output cap (64 KiB), exec timeout (30s), history tail (200), semaphore permits (4)
- [x] `GgufLauncher::stop`: kill the process group like `tools.rs::execute` does (B-7 parity)
- [x] Persist original step numbers in history (Round 3 B-10 remainder)
- [ ] Consider `cargo-udeps`/`cargo-machete` check in CI habits

## Parking lot (ideas, no commitment)

- See `docs/PRDs/active/PRD-002-qoder-linux-roadmap.md` for the full Linux-only Qoder-inspired roadmap (**v0.5 → v0.9**):
  - **v0.5 (Done):** Multi-task sidebar (`TaskStore`), `Ask`/`Plan`/`Agent`/`Goal` modes, `@file` mention injection, one-click context compaction
  - **v0.6 (Done):** File viewer (`+ Attach @file`), Git review & local commit panel, App snapshots (save/restore), Task monitor
  - **v0.7 (Done):** Repo Wiki, Knowledge cards/base, Persistent memory, Data import, Code security & Help modal
  - **v0.8 (Done):** Linux `bwrap`/Docker sandbox execution environments, Authorization policy matrix, Automations & Forge workers
  - **v0.9 (Done):** Local Browser / Self-hosted Web Fetch (Hirara-inspired, zero API key), Linux Computer Use (guarded), Canvas / Sites / Presentations preview
  - **v1.0 (Done):** Harness Kernel (`src/harness/`: reversible `Fiber` scopes, `ServiceRegistry`, `EventBus`, `ToolRegistry`, `ToolPipeline` middleware — DeepSeek Harness / Cordis conceptual reference) + HuggingFace `model.safetensors` single/sharded repo support
