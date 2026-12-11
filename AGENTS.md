# AGENTS.md — `ai-studio-agent`

Instructions for any AI coding agent (OpenCode, Claude, Qwen, Antigravity, …) working in this repository. Read this before touching any file.

## Project in one paragraph

A lightweight personal **Linux desktop coding agent** (`Rust` + `egui`): it runs a tool-calling agent loop over **your own models** — Ollama, GGUF files via llama.cpp (`lu-llama-server`/`llama-server`), or HuggingFace-downloaded GGUFs — and can share that model to other machines over LAN via an OpenAI-compatible server mode. Architecture inspired by Coder Agents (reference only, no code copied). Docs live in `docs/` (`CHARTER.md`, `PRDs/active/PRD-001-ai-studio-agent.md`); the audit history is in `error.md`.

## Language & communication (mandatory)

- Replies to the CEO (repo owner) are **Burmese (မြန်မာစာ) primary**.
- CS/Math/technical terms are paired with **Traditional Chinese (繁體中文)** (e.g. Agent Loop `代理迴圈`, Sandbox `沙盒`).
- Keep English simple; explain coding keywords in Burmese.
- Code, identifiers, commit messages, and this file are plain English.

## Commands

```bash
cargo run --release          # launch the desktop app
cargo test                   # full suite (124 tests) — must be green before any commit
cargo clippy --all-targets   # must be 0 warnings
cargo fmt                    # run before committing; fmt --check must pass
```

## Workflow rules (iron laws)

1. **TDD (測試驅動開發)**: RED → GREEN → REFACTOR. Write the failing test first, verify it fails, then implement. Never delete/weaken an assertion to make a suite pass. Never leave a `todo!("RED phase…")` in a merged commit.
2. **Zero-overwrite**: never delete, truncate, or rewrite existing data/history files (`history.jsonl`, `config.toml`, anything under user data dirs). History is append-only by design.
3. **Small, targeted patches.** Review your diff before committing.
4. **Commit, never push.** The owner pushes.
5. **`error.md` is append-only.** When fixing a documented item, append a Fix Log entry with the fixer's name and date; do not rewrite the original audit text above it.

## Architecture map

```
src/
  main.rs            entry: config load, tokio runtime thread, server-mode guard, egui window
  app/mod.rs         egui GUI (chat, settings) + tokio↔UI event bridge
  config.rs          AppConfig (TOML, atomic+0600 save)
  provider/          LlmProvider trait + clients
    ollama.rs        /api/chat client
    openai.rs        /v1/chat/completions client (llama.cpp, LAN peers, our own server)
    gguf.rs          llama-server child-process launcher (+ wait_ready health poll)
    hf.rs            HuggingFace GGUF downloader (resume + progress, path-validated)
  agent/
    runner.rs        agent loop + AgentEvent live stream (backpressure-safe)
    tools.rs         sandboxed file tools + bounded `execute` (process-group kill)
    history.rs       JSONL persistence (lenient load, redaction, 0600, batch append)
  server/mod.rs      OpenAI-compatible bridge: auth, model validation, SSE, semaphore
tests/               integration tests per module — all use in-process mock HTTP servers
```

## Security model — do not weaken

- **File tools** are contained to the workspace root (lexical + per-component symlink-aware resolution, `canon_ancestor_checked`). Do not add a file operation that bypasses `ToolExecutor::resolve`.
- **`execute` is NOT sandboxed** (documented in README). Keep the hardening: `env_clear()`, minimal `PATH`, `process_group(0)` + `killpg` on timeout, output caps. Do not claim the workspace is a security boundary.
- **Server mode**: non-loopback binds without an API key must be refused (`bind_allowed`). Keys: constant-time compare, `0600` file perms, masked UI fields.
- **Secrets never hit disk**: `history::redact_secrets` runs before every persist. If you add a persistence path, route it through `append`/`append_batch`.
- Outputs are capped (`max_output_bytes`, default 64 KiB) with `[truncated]` notices — do not reintroduce unbounded reads.

## Testing conventions

- Every behavioral change ships with a test. GUI-only glue (egui layout code) is the only exception and must still compile clean under `cargo clippy --all-targets`.
- Mock servers are in-process `axum` instances on ephemeral ports — **never** write tests that need the network, a real model, or multi-second sleeps.
- Long-lived `cargo test` background runs are dangerous in this repo if a test deadlocks — prefer targeted suites (`--test <name>`) while debugging.

## Current backlog (feature work needs explicit CEO approval)

GGUF/HF GUI wiring, model picker (`/api/tags`), true token streaming (SSE/NDJSON), JSON-protocol tool-call fallback for small models, command allow-list/confirmation gate, cancel/new-chat/multiline GUI input, history rotation, TOCTOU hardening (cap-std), token/context budget, per-IP rate limits.
