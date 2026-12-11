# PRD: ai-studio-agent v0.4.0

- **PRD ID:** PRD-001
- **Status:** Complete — Phases 1–7 + v0.2/v0.3/v0.4/Housekeeping implemented and verified (124 tests green, clippy 0, fmt clean)
- **Reference:** https://coder.com/docs/coder-agents/ (architecture reference only — no code copied)

## Summary (摘要)
Lightweight personal Linux desktop coding-agent app (Rust + egui). Runs an agent loop that uses GGUF files (via llama.cpp server), Ollama, or HuggingFace-downloaded GGUF models. Includes an OpenAI-compatible server mode so the model can be shared with other machines over LAN (伺服器共享), and a client mode to connect to such a server.

## Implementation Phases (實作階段 — TDD Red → Green → Refactor per milestone, time-box 2h)

### Phase 1: Foundation & Provider Layer (基礎與供應層)
- [x] Cargo scaffold + module layout (`provider/`, `agent/`, `server/`, `app.rs`)
- [x] Core chat types: `ChatRequest`, `ChatResponse`, `Message`, `ToolCall`, `ToolSpec`
- [x] `LlmProvider` trait
- [x] Ollama client (`/api/chat`) — non-streaming + streaming, tests via local axum mock server
- [x] OpenAI-compatible client (`/v1/chat/completions`, SSE streaming) for llama.cpp `lu-llama-server` and our own server mode

### Phase 2: Tool Executor & Sandbox (工具執行器)
- [x] Tools: `read_file`, `write_file`, `edit_file`, `list_dir`, `execute`
- [x] Path containment: all file ops restricted to configured workspace root (allowed_root check)
- [x] `execute`: shell command in workspace cwd with timeout, output capture; secret redaction in logs
- [x] Tests: containment violations rejected; happy-path read/write/edit/list; execute echo test

### Phase 3: Agent Loop (代理迴圈)
- [x] Loop: model → tool_calls → execute → results → model, until final answer or max steps
- [x] Native OpenAI-style tool calling + JSON-protocol fallback for models without native support
- [x] Conversation history (JSONL persistence in app data dir)
- [x] Tests: mock provider drives 2-step tool sequence to completion; max-step cutoff

### Phase 4: Server Mode (伺服器模式)
- [x] axum server: `POST /v1/chat/completions` (stream + non-stream), `GET /v1/models`, `GET /health`
- [x] Binds LAN address per config; API key optional
- [x] Client mode: connect any OpenAI-compatible endpoint (incl. our server mode)
- [x] Tests: request against in-process server returns expected SSE chunks

### Phase 5: Model Management (模型管理)
- [x] HF GGUF download (`hf-hub` crate, resume support, progress events)
- [x] GGUF launch: spawn `lu-llama-server`/`llama-server` with selected GGUF + serve OpenAI-compat on local port; auto-stop on app exit
- [x] Ollama model list (`/api/tags`) integration

### Phase 6: egui Desktop GUI (桌面介面)
- [x] Chat panel with streaming tokens, tool-call inspector (collapsible per call)
- [x] Backend/model selector (Ollama / OpenAI-compat / GGUF / HF download)
- [x] Settings: endpoints, workspace root, server mode toggle, port
- [x] tokio↔UI bridge via mpsc channel (UI never blocks)

### Phase 7: Polish & Ship (收尾)
- [x] `cargo clippy` + `cargo fmt` clean; full `cargo test` green (124 tests)
- [x] README (Burmese + English) with run instructions
- [x] v0.4.0 release ready (release build verified)

## Success Metrics (成功指標)
- `cargo test` 100% pass
- Agent completes read → edit → execute task in a sandboxed workspace
- Second machine connects to server mode over LAN and completes a chat turn

## Non-Goals
- No cloud SaaS, telemetry, login, multi-tenancy; no embedded inference; no macOS/Windows this phase
