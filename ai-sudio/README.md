# AI Studio v2 — Clean-Room Rust Coding Agent (Qwen Code + Gemini CLI Desktop Architecture)

A brand-new, clean-room v2 rebuild in Rust + React/TypeScript + Tauri v2:
- **`crates/core` (`ai-studio-core`)**: Unified streaming agent loop, reasoning/thought tokens, symlink-contained workspace file tools (`O_NOFOLLOW`), unified diff previews, Linux `bwrap`/host shell sandbox (`process_group` + `killpg`), secret redaction, atomic `0600` TOML config, append-only JSONL sessions with branching & full-text search, and native providers for **Ollama**, **OpenAI-Compatible** (Qwen/DeepSeek/vLLM/SGLang), **Google Gemini API**, **GGUF (`llama-server`)**, and **HuggingFace**.
- **`crates/server` (`ai-studio-server`)**: Axum HTTP/SSE backend for the Desktop & Web Workbench (`http://127.0.0.1:1858`) + OpenAI-compatible LAN model sharing bridge (`/v1/models`, `/v1/chat/completions`) with Bearer token auth, non-loopback bind guard, semaphore concurrency cap, and per-IP rate limiting.
- **`crates/cli` (`ai-studio`)**: Qwen-Code style interactive Rust terminal coding agent with streaming thoughts, inline diff cards, interactive tool approval, `@file` mentions, slash commands, `!shell` shortcut, `-p` headless mode (`--json` NDJSON), and `ai-studio serve`.
- **`frontend/`**: Gemini-CLI-Desktop style 3-pane React + TypeScript + Vite Web & Desktop Workbench (Sessions & Search, Workspace File Tree with `@file` click-to-attach, Streaming Chat + Thought Accordion, Visual Tool Approval & Unified Diff Viewer, Provider/Model Switcher, Git Status).
- **`tauri-desktop/`**: Tauri v2 native desktop shell wrapping `frontend/` and embedding `crates/server`.

## Quick Start

```bash
# 1. Run full Rust test suite
cargo test

# 2. Launch Qwen-style Rust Terminal Agent
cargo run -p ai-studio-cli

# 3. Launch Web/Desktop Backend + LAN OpenAI Bridge (port 1858)
cargo run -p ai-studio-cli -- serve

# 4. Build & run React Frontend (dev mode on port 1420 proxying to 1858)
cd frontend && npm install && npm run dev

# 5. Native Tauri Desktop build (Ubuntu/Debian requires libwebkit2gtk-4.1-dev)
# sudo apt install libgdk-pixbuf-2.0-dev libpango1.0-dev libjavascriptcoregtk-4.1-dev libatk1.0-dev libsoup-3.0-dev libwebkit2gtk-4.1-dev librsvg2-dev
# cd tauri-desktop && cargo build --release
```
