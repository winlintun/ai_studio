# ai-studio-agent

Lightweight personal **Linux desktop coding agent** (輕量級桌面編碼代理) built with
Rust + egui. Inspired by the architecture of [Coder Agents](https://coder.com/docs/coder-agents/)
(reference only — no code copied).

It runs an agent loop (工具呼叫迴圈) that can read/write/edit files and run shell
commands inside a sandboxed workspace — using **your own models**:

| Backend | How |
|---|---|
| **Ollama** | talks to the local Ollama API (`http://127.0.0.1:11434`) |
| **GGUF** | launches llama.cpp server (`lu-llama-server` / `llama-server`) with any `.gguf` file, then uses its OpenAI-compatible API |
| **HuggingFace** | downloads GGUF files (`https://huggingface.co/{repo}/resolve/main/{file}`) with resume support into an hf-style cache |
| **LAN server** | built-in **server mode**: serves your model to other machines via an OpenAI-compatible API (`/v1/chat/completions`), optional bearer key |

## Run

```bash
cargo run --release
```

First launch defaults to the Ollama backend; open **⚙ Settings** to switch to an
OpenAI-compatible endpoint (e.g. another machine running server mode:
`http://192.168.1.20:8080`).

## Server mode (伺服器模式 — share the model over LAN)

1. On the machine with the model: **⚙ Settings → Server mode → share model on LAN**,
   set the bind address (default `0.0.0.0:8080`) and optionally an API key, then Apply
   and relaunch.
2. On any other machine: set **Backend = OpenAI-compat**, Base URL =
   `http://<server-ip>:8080`, model name as configured, and chat. The endpoint is
   OpenAI-compatible, so other tools (curl, editors) can use it too:

```bash
curl http://192.168.1.20:8080/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{"model":"qwen2.5-coder:7b","messages":[{"role":"user","content":"hi"}]}'
```

## Security model (安全模型)

**Honest scope (v0.1):** the *file tools* are sandboxed; `execute` is **NOT**.

- **File tools** (`read_file` / `write_file` / `edit_file` / `list_dir`) are contained
  to the configured **workspace root**: `..` escapes, absolute paths, and symlinks —
  live or dangling — that lead outside the root are all rejected
  (`PathOutsideRoot`). Files are written atomically (temp + fsync + rename).
- **`execute` is not sandboxed.** It runs `sh -c` in the workspace root with a
  30s timeout and kills the whole process group on overrun, but the command can
  still `cd /`, use the network, or read your home directory. Hardened: the
  child gets a cleared environment (minimal `PATH`) and outputs are capped.
  Treat any file the agent reads as untrusted input (prompt injection). If you
  need a real sandbox, run the app under `bwrap`/`nsjail` yourself; a command
  allow-list is on the roadmap.
- **Server mode**: refuses to bind a non-loopback address without an API key;
  keys are compared in constant time; auth is enforced on every endpoint.
  HTTP is plaintext — for exposure beyond a trusted LAN, put TLS in front.
- **Secrets in history**: tool outputs are redacted (tokens, `sk-` keys, Bearer
  values, PEM private keys) before being written to
  `~/.local/share/ai-studio-agent/history.jsonl` (chmod 600; config is also
  600 and written atomically). Live in-memory tool results shown in the GUI
  are **not** redacted — the agent needs real content to work.
- No telemetry, no cloud. Config at `~/.config/ai-studio-agent/config.toml`.

## Agent tools

`read_file`, `write_file`, `edit_file` (unique-snippet replacement), `list_dir`,
`execute` — each call appears in the chat as an expandable 🔧 entry. Outputs are
capped at 64 KiB (in-code constant) with a `[truncated]` notice.

## Development

```bash
cargo test        # 124 tests — provider clients, streaming, sandbox, safety, agent loop, server, downloader, launcher, config, history, e2e smoke
cargo clippy      # clean
cargo fmt         # rustfmt
```

Every module was built test-first (TDD 紅→綠→重構). Tests use in-process mock
HTTP servers (axum) — no network or real model needed.

## Status / roadmap

- [x] Ollama + OpenAI-compatible providers
- [x] Sandboxed tool executor (incl. symlink-escape hardening)
- [x] Agent loop with live step events (backpressure-safe)
- [x] Server mode (OpenAI-compatible bridge) + client mode (blank-key-safe auth, SSE tool_calls)
- [x] HF GGUF downloader (resume + progress)
- [x] GGUF launcher (llama.cpp server child process)
- [x] egui chat GUI with tool-call inspector (history restore, no duplicate persistence)
- [x] GGUF backend GUI wiring (auto-detect `lu-llama-server`/`llama-server`, auto-stop on exit)
- [x] HF download UI panel (`HF_TOKEN` auth, progress bar, skip-when-cached) + model picker (`/api/tags`, `/v1/models`)
- [x] Token streaming (Ollama NDJSON + OpenAI SSE + GUI live rendering) & GUI basics (Stop/Cancel, New Chat, tool arguments, multiline input)
- [x] v0.4 safety & long sessions (command allow-list + destructive-command gate, JSON tool-call fallback, token/context budget, daily history rotation + zero-overwrite compaction, `O_NOFOLLOW` hardening, server per-IP rate limit + typed 400s)
- [ ] macOS/Windows (out of scope for v0.1)
