# Project Charter (專案章程): ai-studio-agent

- **Owner:** wangyi (CEO)
- **Active WIP Slot:** 1 of 1 (`PERSONAL_PROFILE.yaml` — switched from `my-portfolio-v1.0.1` with CEO approval)
- **Task Classification:** `DIY` (self-hosted lightweight tool; existing cloud agents do not satisfy the GGUF/Ollama/LAN-sharing requirement)

## 1. Goal (目標 — ရည်မှန်းချက်)
- **Primary Goal:** Build a lightweight personal Linux desktop coding-agent app (Rust + egui) that uses GGUF files (via llama.cpp), Ollama, and HuggingFace GGUF models, with full agent tooling (file read/write/edit, shell execute) and a server mode to share the model over LAN — architecture inspired by Coder Agents (reference only, no code copied).
- **Success Metric (成功指標):** `cargo test` 100% passing; agent completes a real task (read → edit → run command) on a local workspace; a second machine (client mode) can connect to server mode over LAN and complete a chat turn.

## 2. Scope (範圍 — ပါဝင်မည့်အရာများ)
- **In-Scope:**
  - LLM provider layer: Ollama API, OpenAI-compatible API (llama.cpp `llama-server`), HF GGUF download (`hf-hub` crate)
  - Agent loop with tool calls: `read_file`, `write_file`, `edit_file`, `list_dir`, `execute` (sandboxed cwd)
  - egui desktop GUI: streaming chat, backend/model selector, tool-call viewer, settings
  - Server mode: OpenAI-compatible HTTP endpoint (axum) for LAN sharing; client mode to connect to a remote instance
  - Local chat persistence + TOML config (XDG paths)

## 3. Non-Goals (非目標 — ဤအဆင့်တွင် မလုပ်မည့်အရာများ)
- **Out-of-Scope (Scope Creep ကာကွယ်ရန်):**
  - No cloud/SaaS dependency, no telemetry, no login system
  - No macOS / Windows support in this phase (Linux personal use only)
  - No Coder-style workspace/template provisioning or multi-tenancy (single-user trust model)
  - No embedded inference engine — GGUF runs via external `llama-server` process (keeps app lightweight)
  - Production DB schema changes without CEO approval

## 4. Constraints, Time-Box & Risks
- **Time-Box:** 2 hours per milestone (`perfectionism.time_box_hours`)
- **Protected Paths:** `data/**`, `backups/**`, `*.db`, `.env*` (never touched)
- **Key Risks & Mitigation:**
  - Small local models may fail native tool calling → provide JSON-protocol tool-call fallback + strict system prompt
  - Shell execution risk → restrict to configured workspace root, explicit allow-list of commands in v0.1 (escalation behind a flag)
  - egui + tokio bridge complexity → central `mpsc` channel bridge; UI never blocks on network
