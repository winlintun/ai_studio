# Agentic Software Engineering Architecture & Study Guide (`ai-studio-agent`)

> **Reference Note:** Inspired conceptually by [Qoder Overview](https://docs.qoder.com/qoder/overview) (Agentic Coding, Context Engineering, Ask/Agent/Quest workflows, Repo Wiki, MCP) and local-first coding agents. **Architecture reference only — zero code copied.**
>
> **Language:** Clear English + Burmese (`မြန်မာစာ`) + Traditional Chinese (`繁體中文`) CS terminology.

---

## 1. Vision — What We Are Building (`ရည်မှန်းချက် / 願景`)

`ai-studio-agent` is a **local-first, lightweight Linux desktop coding agent** (`Rust` + `egui`) that brings Qoder-style agentic engineering to your own local models — **Ollama**, **local GGUF files (`llama-server`)**, and **HuggingFace downloads** — with optional **LAN Server Mode** so other machines on your network can share the same model without cloud SaaS or telemetry.

| Capability | Qoder Concept (Reference) | `ai-studio-agent` Implementation (v0.4.0) |
|---|---|---|
| Core Loop | Agent Harness (plan → act → verify → iterate) | `src/agent/runner.rs` (`Agent::run_streaming`, max-step guard, cancel) |
| Context Engineering | Indexing, Repo Wiki, Memory, Rules | `trim_to_budget` ($O(n)$), stable system prefix, tail-200 JSONL memory, `AGENTS.md` |
| Collaboration Modes | Ask / Agent / Quest | Interactive streaming chat + tool-calling loop + quick-start actions |
| Tools & Safety | File ops, Shell, MCP, Confirmations | Workspace-contained `read/write/edit/list` (`O_NOFOLLOW`), guarded `execute` (allow-list + destructive check) |
| Model Flexibility | Multi-model routing & picker | Ollama (`/api/tags`), OpenAI-compat (`/v1/models`), local GGUF launcher, HF downloader |

---

## 2. Context Engineering (`အခြေအနေအချက်အလက် စီမံခန့်ခွဲမှု / 上下文工程`)

Small and medium local models (4K–32K context windows) fail quickly when flooded with raw files or unbounded logs. Good **Context Engineering (`上下文工程`)** keeps the prompt sharp, structured, and within budget:

1. **Stable-Prefix Prompting (`KV 快取重用`):** Keep `SYSTEM_PROMPT` fixed at index `0` so `llama.cpp` / Ollama can reuse the KV-cache across multi-step tool calls.
2. **Token Budget Trimming (`Token 預算管理`):** `src/agent/runner.rs::trim_to_budget` runs in $O(n)$ time — it preserves the system prompt and latest user turn, first summarizes the oldest `Role::Tool` outputs, then drops oldest turns if still over `max_context_tokens`.
3. **Bounded Tool Outputs (`輸出上限控制`):** `read_file`, `list_dir`, and `execute` enforce `max_output_bytes` (default 64 KiB) *while streaming* so giant files or logs never OOM the app or overflow the LLM context.
4. **Persistent Memory & History (`長期記憶與歷史紀錄`):**
   - Append-only JSONL (`history.jsonl`, `0600` perms, secret-redacted before disk write).
   - Startup uses `load_tail` (UTF-8 boundary safe) and trims to whole-turn boundaries so restored context never starts mid-turn.
   - Daily rotation (`history-YYYYMMDD.jsonl`) and zero-overwrite compaction (`compact_to_new_file`).
5. **Next Evolution (Inspired by Qoder):** Codebase indexing / Repo Wiki cards (`docs/wiki/`) + `@file` mention scoping in the composer.

---

## 3. Agentic Workflows & Planning (`代理工作流與規劃`)

Moving from single-shot chat to reliable software engineering requires structured workflows:

1. **Spec-Driven Planning (`規格驅動開發`):** Every milestone starts with a Charter (`docs/CHARTER.md`), PRD (`docs/PRDs/active/`), and ordered checklist (`TODO.md`).
2. **The Agent Loop (`代理迴圈` — `src/agent/runner.rs`):**
   - `Model → Tool Calls → Execute → Tool Result → Model` until final text answer or `max_steps`.
   - **Small-Model Resilience:** Native OpenAI/Ollama tool calling *plus* automatic JSON-protocol fallback (`parse_json_tool_calls`) when quantized local models emit JSON blocks in text.
   - **Live Streaming & Control:** Token-by-token streaming (`AgentEvent::Token`), collapsible step inspector (showing both `arguments` and `result`), and instant **Stop / Cancel** (`AbortHandle` + `GroupGuard` killing descendant shell processes).
3. **Human-in-the-Loop Governance (`人機協作把關`):**
   - Destructive shell command detection (`block_destructive`) and optional `command_allowlist`.
   - Next Evolution: dedicated **Ask (read-only)** vs **Agent (read+write)** mode switch and interactive approval dialog before mutating actions.

---

## 4. Tools, MCP & Integrations (`工具、MCP 與整合`)

1. **Workspace File Tools (`沙盒檔案工具` — `src/agent/tools.rs`):**
   - `read_file`, `write_file`, `edit_file` (unique-snippet atomic replace), `list_dir`.
   - Per-component symlink-aware containment (`resolve` + `canon_ancestor_checked`) and `O_NOFOLLOW` open hardening.
2. **Shell Execution (`指令執行`):**
   - `execute` runs in workspace `cwd` with `env_clear()`, minimal `PATH`, bounded concurrent pipe reads, process-group isolation (`process_group(0)` + `killpg` on timeout or cancel).
3. **Model & Network Integrations (`模型與區域網路整合`):**
   - **Ollama (`src/provider/ollama.rs`):** `/api/chat` (NDJSON streaming + `options` sampling params) and `/api/tags` model picker.
   - **OpenAI-Compatible (`src/provider/openai.rs`):** `/v1/chat/completions` (SSE streaming + tool-call delta reassembly) and `/v1/models`.
   - **Local GGUF (`src/provider/gguf.rs`):** Auto-detects `lu-llama-server` → `llama-server`, spawns with process-group cleanup, child-aware `/health` readiness check (`wait_until_ready`).
   - **HuggingFace (`src/provider/hf.rs`):** Resumable GGUF downloads with `HF_TOKEN` auth, path-traversal validation, percent-encoded cache keys, and size verification.
   - **LAN Server Mode (`src/server/mod.rs`):** OpenAI-compatible bridge with constant-time Bearer auth, loopback safety guard (`bind_allowed`), per-IP rate limiting (`429` + `Retry-After`), concurrency semaphore, and typed OpenAI error envelopes.
4. **Future MCP Integration (`模型上下文協議`):** Connect external **Model Context Protocol (MCP)** servers (git, database, browser, docs) via stdio/SSE transport into `ToolExecutor` using the same `ToolSpec` JSON-Schema interface.

---

## 5. Capstone: Build, Test & Review (`實戰：建置、測試與審查`)

Every feature in `ai-studio-agent` follows a strict engineering loop:

1. **Build (TDD Iron Law — `測試驅動開發`):**
   - **RED:** Write a failing integration test against an in-process mock `axum` server or `tempfile` workspace.
   - **GREEN:** Write minimal, clean Rust code to pass.
   - **REFACTOR:** Clean up, keep modules small (`theme.rs` separated from `app/mod.rs`).
2. **Test (`自動化驗證` — 124 Tests):**
   - `cargo test` — covers providers, NDJSON/SSE streaming, tool sandbox & symlinks, command safety, agent loop, JSON fallback, token budget, history persistence & redaction, GGUF launcher, HF downloader, LAN server auth/rate-limit, and end-to-end release smoke tests (`tests/e2e_release_smoke.rs`).
   - `cargo clippy --all-targets -- -D warnings` — 0 warnings.
   - `cargo fmt --check` — clean formatting.
3. **Review (`多維程式碼審查`):**
   - Multi-axis audits (Correctness, Readability, Architecture, Security, Performance) recorded append-only in `error.md` (Rounds 1–4 verified and resolved).

---

## 6. Mini Glossary (`မီနီ ဝေါဟာရအဘိဓာန် / 迷你詞彙表`)

| Term (English) | Traditional Chinese (`繁體中文`) | Burmese Explanation (`မြန်မာလို ရှင်းလင်းချက်`) |
|---|---|---|
| **Agent Loop** | `代理迴圈` | AI က မေးခွန်းဖတ် → Tool ခေါ် → ရလဒ်စစ် → အဖြေပြီးသည်အထိ ထပ်ခါထပ်ခါ လုပ်ဆောင်သော စက်ဝိုင်း |
| **Context Engineering** | `上下文工程` | Model ထဲ ထည့်ပေးမည့် Prompt, ဖိုင်အချက်အလက်နှင့် မှတ်ဉာဏ်ကို တိကျပြီး Token မကျော်အောင် စီမံခြင်း |
| **Token Budget** | `Token 預算` | Model တစ်ကြိမ်ဖတ်နိုင်သော စာလုံးပမာဏ (Context Window) အတွင်း ဝင်အောင် ကန့်သတ်ထိန်းချုပ်ခြင်း |
| **KV Cache** | `鍵值快取` | အရင်တွက်ပြီးသား Prompt အပိုင်းကို ပြန်သုံး၍ Local LLM အမြန်နှုန်း တိုးစေသော နည်းပညာ |
| **Tool Calling / Function Calling** | `工具呼叫` | AI က စာပြန်ရုံတင်မကဘဲ ဖိုင်ဖတ်/ပြင်ခြင်း၊ Command run ခြင်း စသည့် Tool များကို JSON ဖြင့် ခေါ်သုံးခြင်း |
| **MCP (Model Context Protocol)** | `模型上下文協議` | AI Agent များနှင့် ပြင်ပ Tool/Data Source များကို စံချိန်စံညွှန်းတစ်ခုတည်းဖြင့် ချိတ်ဆက်ပေးသော protocol |
| **Sandbox / Path Containment** | `沙盒 / 路徑包含檢查` | ဖိုင်လုပ်ဆောင်ချက်များကို သတ်မှတ်ထားသော Workspace folder အတွင်း၌သာ ကန့်သတ်ထားခြင်း |
| **TOCTOU (`O_NOFOLLOW`)** | `檢查與使用時間差競態` | လမ်းကြောင်းစစ်ပြီး ဖိုင်မဖွင့်မီ Symlink အစားထိုးခံရခြင်းမှ ကာကွယ်သော လုံခြုံရေးနည်းလမ်း |
| **SSE / NDJSON Streaming** | `串流傳輸` | AI အဖြေတစ်ခုလုံး ပြီးသည်အထိ မစောင့်ဘဲ စာလုံးတစ်လုံးချင်းစီ တိုက်ရိုက်ပြသပေးခြင်း |
| **TDD (Red → Green → Refactor)** | `測試驅動開發` | Fail ဖြစ်မည့် Test အရင်ရေး → Pass ဖြစ်အောင် ကုဒ်ရေး → ကုဒ်ကို သပ်ရပ်အောင် ပြန်ပြင်သော နည်းစနစ် |

---

## 6. v1.0 Rust Harness Kernel (`插件核心與統一工具管線`)

Conceptually inspired by DeepSeek Harness / Cordis (zero code copied), `src/harness/` adds:

- **Reversible `Fiber` Scopes (`src/harness/kernel.rs`):** Every plugin/core fiber registers services, event listeners, and tools into `HarnessKernel`; calling `dispose()` (or dropping the fiber) cleanly reverses all registrations.
- **Live `ToolPipeline` (`src/harness/pipeline.rs`):** Wired directly inside `Agent` (`src/agent/runner.rs`): `PolicyMiddleware → Dispatch → SecretRedactionMiddleware → OutputCapMiddleware → EventBus`.
- **`ModelBackendSeam` (`src/harness/seam.rs`):** Thread-safe hot-swappable backend capability seam across Ollama, GGUF (`llama-server`), OpenAI-compat / LAN Server, and HuggingFace `model.safetensors` (`vllm`/`sglang`).
- **Profile Overrides & Event-Sourced Branching:** Per-workspace `.ai-studio/profile.toml` overrides global `config.toml` without mutating it, and `history::branch_history_until` branches sessions into a new JSONL file with zero overwrite.
