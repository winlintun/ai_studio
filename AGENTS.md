# AGENTS.md — `ai-studio-agent`

Instructions for any AI coding agent (OpenCode, Claude, Qwen, Antigravity, …) working in this repository. Read this before touching any file.

## Project in one paragraph

A lightweight personal **Linux desktop coding agent** (`Rust` + `egui` + `tokio`): it runs a tool-calling agent loop over **your own models** — Ollama, GGUF via llama.cpp (`lu-llama-server`/`llama-server`), HuggingFace GGUF & `model.safetensors` repos, or OpenAI-compatible endpoints (vLLM/SGLang/LAN peers) — and can share that model over LAN via server mode. Built with a Cordis-inspired reversible Harness Kernel (`src/harness/`), Linux `bwrap`/Docker sandboxes, per-workspace `.ai-studio/profile.toml` overrides, and a full workbench GUI (Files, Git, Wiki, Forge, Canvas, Monitor). Docs live in `docs/` (`CHARTER.md`, `AGENTIC_ARCHITECTURE.md`, `PRDs/active/PRD-001-ai-studio-agent.md`, `PRDs/active/PRD-002-qoder-linux-roadmap.md`); the audit history is in `error.md`.

## Language & communication (mandatory)

- Replies to the CEO (repo owner) are **Burmese (မြန်မာစာ) primary**.
- CS/Math/technical terms are paired with **Traditional Chinese (繁體中文)** (e.g. Agent Loop `代理迴圈`, Sandbox `沙盒`).
- Keep English simple; explain coding keywords in Burmese.
- Code, identifiers, commit messages, and this file are plain English.

## Commands

```bash
cargo run --release          # launch the desktop app
cargo test                   # full suite (207 tests) — must be green before any commit
cargo clippy --all-targets   # must be 0 warnings
cargo fmt                    # run before committing; fmt --check must pass
```

## Workflow rules (iron laws)

1. **TDD (測試驅動開發)**: RED → GREEN → REFACTOR. Write the failing test first, verify it fails, then implement. Never delete/weaken an assertion to make a suite pass. Never leave a `todo!("RED phase…")` in a merged commit.
2. **Zero-overwrite**: never delete, truncate, or rewrite existing data/history files (`history.jsonl`, `config.toml`, anything under user data dirs). History is append-only by design; session branching writes to a new file.
3. **Small, targeted patches.** Review your diff before committing.
4. **Commit, never push.** The owner pushes.
5. **`error.md` is append-only.** When fixing a documented item, append a Fix Log entry with the fixer's name and date; do not rewrite the original audit text above it.
6. **Self-verify end-to-end (CEO does not test manually).** Every feature or UI/runtime fix must ship with automated integration tests covering real failure paths (provider error bodies, tool fallbacks, symlink containment, state transitions) and pass `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`.
7. **Complete work end-to-end & surface real errors.** Never stop at partial scaffolding or swallow upstream error bodies (e.g., Ollama/OpenAI HTTP 400/500 JSON errors must be surfaced and retried cleanly when tools are unsupported).
8. **Clean-room reference only.** When referencing external projects (`QwenLM/qwen-code`, `Piebald-AI/gemini-cli-desktop`, `iOfficeAI/AionUi`, `docs.qoder.com`), adopt architectural concepts and UX patterns only — never copy external source code.

## Architecture map

```
src/
  main.rs            entry: config + workspace profile load, tokio runtime thread, server guard, egui window
  app/
    mod.rs           egui workbench GUI (Tasks, Chat, Files, Git, Wiki, Forge, Canvas, Monitor, Settings, Help)
    theme.rs         Slate-Obsidian visual theme & card styles
  config.rs          AppConfig (TOML, atomic+0600 save) + WorkspaceProfile (.ai-studio/profile.toml overrides)
  harness/           v1.0 Cordis/DeepSeek-Harness inspired plugin kernel
    kernel.rs        HarnessKernel, reversible Fiber scopes, ServiceRegistry, EventBus, ToolRegistry
    pipeline.rs      ToolPipeline + middlewares (Policy, SecretRedaction, OutputCap, audit events)
    seam.rs          ModelBackendSeam (hot-swappable LlmProvider capability seam + BackendDescriptor)
  provider/          LlmProvider trait + clients
    ollama.rs        /api/chat + /api/tags client (NDJSON streaming)
    openai.rs        /v1/chat/completions + /v1/models client (SSE streaming)
    gguf.rs          llama-server child-process launcher (+ wait_until_ready, killpg stop)
    hf.rs            HuggingFace GGUF & single/sharded model.safetensors downloader (resume, HF_TOKEN, path-validated)
  cli/               v1.1 terminal agent (activated when argv is non-empty)
    mod.rs           config/profile load, system prompt + pipeline wiring, run() dispatch
    args.rs          hand-rolled flags/subcommands, env+CLI backend resolution, usage
    commands.rs      typed slash commands (!shell, /init, /stats, /memory, /git, …) for the REPL
    term.rs          TTY/raw-mode guard (bracketed paste, CRLF-safe print), width + ANSI helpers
    ui.rs            Indigo-Obsidian ANSI palette (truecolor + 16-color fallback), tool card labels
    editor.rs        pure line-editor state + history, fuzzy /command and @file completion, InputView
    menu.rs          arrow-key permission box (allow once/always, deny, deny with feedback)
    render.rs        gradient banner, streaming Markdown, tool cards, braille spinner, turn summary
    repl.rs          qwen-style REPL: abortable run (Esc interrupt), approval menu, slash handlers
    headless.rs      one-shot run: stdin/-p prompt, NDJSON or plain output, session persist
    approval.rs      ToolApprovalHook impls (interactive mpsc/oneshot, headless policy)
    backend.rs       CLI>env>config overrides, GGUF auto-start/reuse/stop lifecycle
    session.rs       append-only session JSONL (list/resume/export, no overwrite)
  agent/
    runner.rs        agent loop, AgentMode (Ask/Plan/Agent/Goal), live ToolPipeline hook, @file expansion, token budget
    tools.rs         sandboxed file tools (O_NOFOLLOW) + bounded `execute` (process-group kill, policy & sandbox)
    sandbox.rs       Linux ExecutionEnv (Host / Bubblewrap / Docker) + ToolPolicyMatrix
    history.rs       JSONL persistence (lenient load, redaction, 0600, rotation, zero-overwrite compaction & branching)
    tasks.rs         TaskStore (atomic 0600 tasks.json, isolated per-task history)
    workspace.rs     workspace file listing, git diff/commit, stash snapshots
    knowledge.rs     Repo Wiki, Knowledge Cards & import, persistent project memory, static code security scan
    automation.rs    AutomationStore (automations.json) + Forge parallel worker runner
    canvas.rs        Markdown canvas/slides parser, XSS-escaped static HTML site export, self-hosted web fetch, Linux desktop caps
  server/mod.rs      OpenAI-compatible bridge: auth, model validation, SSE, semaphore, per-IP rate limit
tests/               integration tests per module — in-process mock HTTP servers; cli_e2e spawns the real binary (207 tests)
```

## Security model — do not weaken

- **File tools** are contained to the workspace root (lexical + per-component symlink-aware resolution, `canon_ancestor_checked`, `O_NOFOLLOW`). Do not add a file operation that bypasses `ToolExecutor::resolve`.
- **`execute`:** `Host` mode is NOT a security sandbox (documented in README); keep `env_clear()`, minimal `PATH`, `process_group(0)` + `killpg` on timeout/drop, output caps, and preserve `Bubblewrap` / `Docker` isolation flags + `ToolPolicyMatrix`.
- **Server mode**: non-loopback binds without an API key must be refused (`bind_allowed`). Keys: constant-time compare, `0600` file perms, masked UI fields.
- **Secrets never hit disk**: `history::redact_secrets` runs in `SecretRedactionMiddleware` and before every persist (`append`/`append_batch`).
- Outputs are capped (`max_output_bytes`, default 64 KiB) with `[truncated]` notices — do not reintroduce unbounded reads.

## Testing conventions

- Every behavioral change ships with a test. GUI-only glue (egui layout code) is the only exception and must still compile clean under `cargo clippy --all-targets`.
- Mock servers are in-process `axum` instances on ephemeral ports — **never** write tests that need the network, a real model, or multi-second sleeps.
- Long-lived `cargo test` background runs are dangerous in this repo if a test deadlocks — prefer targeted suites (`--test <name>`) while debugging.
