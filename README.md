# ai-studio-agent

Lightweight personal **Linux desktop coding agent** (輕量級桌面編碼代理) built with
**Rust + egui + tokio** — local-first, zero cloud SaaS, zero telemetry.
Conceptually inspired by Coder Agents, Qoder, Hirara, and DeepSeek Harness / Cordis
(architecture reference only — **zero code copied**).

It runs a tool-calling agent loop (工具呼叫迴圈) over **your own models** — with
multi-task management, workspace file & git workbench, persistent project memory,
Linux `bwrap`/Docker sandboxes, parallel Forge workers, and a reversible Harness Kernel:

| Backend | How |
|---|---|
| **Ollama** | talks to the local Ollama API (`http://127.0.0.1:11434`, `/api/chat` + `/api/tags`) |
| **GGUF (local)** | launches llama.cpp (`lu-llama-server` / `llama-server`) with any `.gguf` file and auto-stops on exit |
| **HuggingFace (GGUF & Safetensors)** | downloads `.gguf` files OR full single/sharded `model.safetensors` repos (`config.json` + `tokenizer*` + `*.safetensors`) with HTTP Range resume, `HF_TOKEN` auth, and `vllm`/`sglang` OpenAI-compat serve hints |
| **OpenAI-compat / LAN Server** | built-in **server mode** exposes `/v1/chat/completions` + `/v1/models` with SSE streaming, bearer auth, and per-IP rate limiting |

---

## Run

```bash
cargo run --release
```

First launch defaults to the Ollama backend; open **Settings** to switch backends,
configure Linux execution sandboxes (`Host` / `Bubblewrap` / `Docker`), or download
GGUF / Safetensors models from HuggingFace.

### Per-Workspace Profile Override (`.ai-studio/profile.toml`)

Drop an optional `.ai-studio/profile.toml` inside any workspace to override global
`~/.config/ai-studio-agent/config.toml` settings for that project without mutating global config:

```toml
model = "qwen2.5-coder:14b"
execution_env = "bubblewrap"
block_destructive = true
max_steps = 12
command_allowlist = ["cargo", "git"]
```

---

## Key Capabilities (v0.1 → v1.0)

- **Multi-Task & Modes (v0.5):** Isolated per-task JSONL history (`tasks.json`), `Ask` / `Plan` (read-only) / `Agent` / `Goal` modes, `@relative/path` inline file mentions, one-click `Compact` context trimming.
- **Workbench Drawer (v0.6):** Workspace **Files** viewer (`+ Attach @file`), **Git** diff review + local commit (never auto-pushes) + stash **Snapshots**, live **Monitor** (token budget, services, kernel).
- **Knowledge, Memory & Security Scan (v0.7):** Local **Repo Wiki** (`.ai-studio/repo-wiki.md`), searchable **Knowledge Cards** + workspace Markdown import, secret-redacted **Persistent Project Memory** (`.ai-studio/memory.md` auto-injected into system prompt), static **Code Security Scan**, and in-app **Help (`?`)**.
- **Linux Sandboxes, Policy Matrix & Forge (v0.8):** Linux-native `bwrap` (bubblewrap) and `docker` (`--network=none --read-only --cap-drop=ALL --pids-limit=64`) execution environments, per-tool `ToolPolicyMatrix` (including network command blocking), saved local **Automations**, and **Forge** parallel multi-worker orchestration.
- **Output Canvas, Web Fetch & Desktop (v0.9):** Native Markdown **Canvas** + `---` **Slides** viewer + XSS-escaped static **HTML Site** export, self-hosted zero-API-key **Web Fetch**, and guarded Linux **Computer-Use** capability detection + explicit screenshot capture.
- **Rust Harness Kernel (v1.0):** Cordis-inspired `HarnessKernel` (`src/harness/`) with reversible `Fiber` scopes, `ServiceRegistry`, `EventBus`, `ToolRegistry` catalog, hot-swappable `ModelBackendSeam`, live `ToolPipeline` middleware (`Policy → Dispatch → Secret Redaction → Output Cap → Audit Events`) wired inside `Agent`, and zero-overwrite event-sourced **Session Branching** (`branch_history_until`).

---

## Server Mode (伺服器模式 — Share Your Model Over LAN)

1. On the host machine: **Settings → LAN server mode → Share model on LAN**, set bind
   address (default `0.0.0.0:8080`) and an API key, click **Save & apply**, and relaunch.
2. On any LAN peer: select **OpenAI-compat**, set Base URL `http://<host-ip>:8080`, API key, and model.

```bash
curl http://192.168.1.20:8080/v1/chat/completions \
  -H 'content-type: application/json' \
  -H 'authorization: Bearer <your-key>' \
  -d '{"model":"qwen2.5-coder:7b","messages":[{"role":"user","content":"hi"}]}'
```

---

## Security Model (安全模型)

- **File tools** (`read_file` / `write_file` / `edit_file` / `list_dir`) are strictly
  contained to the workspace root (per-component symlink-aware resolution + `O_NOFOLLOW`
  TOCTOU hardening + atomic temp/fsync/rename writes).
- **`execute`:** Defaults to `Host` (`sh -c`, `env_clear()`, minimal `PATH`, process-group
  `killpg` on timeout/cancel, output caps) — which is **not** a security sandbox on its own.
  Switch **Execution sandbox** to **Bubblewrap (`bwrap`)** or **Docker** in Settings (or
  `.ai-studio/profile.toml`) for real namespace/container isolation, and optionally enable
  `command_allowlist`, `block_destructive`, and `deny_network_commands`.
- **Server mode:** Refuses non-loopback binds without an API key; constant-time key
  comparison; per-IP rate limiting; plaintext HTTP (put TLS in front outside trusted LANs).
- **Secrets & zero-overwrite:** `redact_secrets` runs in both the live `ToolPipeline` and
  before persisting to `~/.local/share/ai-studio-agent/history.jsonl` (`0600`). History is
  strictly append-only; session branching writes to a new file.

---

## Architecture & Docs

- [AGENTS.md](AGENTS.md) — Repo conventions, iron laws, and architecture map
- [docs/AGENTIC_ARCHITECTURE.md](docs/AGENTIC_ARCHITECTURE.md) — Context engineering, agentic workflows, tools, and Burmese/Traditional Chinese glossary
- [docs/PRDs/active/PRD-002-qoder-linux-roadmap.md](docs/PRDs/active/PRD-002-qoder-linux-roadmap.md) — Linux v0.5 → v1.0 roadmap & feature mapping
- [TODO.md](TODO.md) — Milestone checklist
- [error.md](error.md) — Append-only security & code audit history

---

## Development

```bash
cargo test                   # 152 tests — all in-process mock servers (no network/model needed)
cargo clippy --all-targets   # 0 warnings
cargo fmt --check            # rustfmt clean
```

Every feature is built test-first (TDD 紅→綠→重構). Linux-only by design.
