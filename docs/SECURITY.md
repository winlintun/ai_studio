# Security & Trust Model (`ai-studio-agent`)

This document describes the security boundaries, trust tiers, and intentional non-goals of `ai-studio-agent` on Linux.

## 1. Execution Trust Tiers (`execute` tool)

| Mode | Isolation Boundary | Network Access | Recommended Use |
|---|---|---|---|
| `host` | **NOT a security sandbox.** Runs `sh -c` with `env_clear()`, minimal `PATH`, process-group kill (`killpg`) on timeout/cancel, and output caps. | Unrestricted | Only on trusted personal repositories. |
| `bubblewrap` | Linux mount/PID/network namespaces (`--unshare-net`, `--unshare-pid`, `--die-with-parent`, read-only system mounts, writable `/workspace`). | Blocked (`--unshare-net`) | Recommended daily driver on Linux. |
| `docker` | Container isolation (`--network=none`, `--read-only`, `--cap-drop=ALL`, `--security-opt=no-new-privileges`, `--memory=2g`, `--pids-limit=64`, non-root `--user uid:gid`, `--mount`). | Blocked (`--network=none`) | Strongest isolation for untrusted repos. |

> **Note:** `command_allowlist`, `block_destructive`, and `deny_network_commands` are convenience guardrails (best-effort heuristics), **not** a substitute for `bubblewrap` or `docker`.

## 2. File Tools & `.ai-studio/` Workspace Trust Model

- **Workspace Containment:** `read_file`, `write_file`, `edit_file`, and `list_dir` resolve every path component with `symlink_metadata` (dangling-symlink safe), verify canonical containment inside `workspace_root`, and open files with `O_NOFOLLOW` on Unix.
- **Untrusted `.ai-studio/` Protection:**
  - `.ai-studio/memory.md`, `.ai-studio/cards/`, `.ai-studio/repo-wiki.md`, `.ai-studio/site/`, and `.ai-studio/profile.toml` refuse symlinks on both read and write (`O_NOFOLLOW` + per-component symlink check).
  - `.ai-studio/memory.md` is secret-redacted on **both write and read** before being injected into the LLM system prompt.
  - `git_commit_all` excludes `.ai-studio/` artifacts by default (`:!.ai-studio`) and never pushes.
- **No Silent Security Downgrade (`profile.toml`):**
  - Safe keys (`model`, `max_steps`, `max_context_tokens`) may be overridden per workspace.
  - Privileged keys (`execution_env`, `docker_image`, `command_allowlist`, `block_destructive`, `tool_policy`) are **ignored** unless the workspace's canonical path is explicitly listed in `trusted_workspaces` inside the user's global `~/.config/ai-studio-agent/config.toml`.
- **Single Execution Path:** Chat and Forge parallel workers construct their `ToolExecutor` and `ToolPipeline` (`PolicyMiddleware`, `SecretRedactionMiddleware`, `OutputCapMiddleware`) through the same factory (`ToolExecutor::from_config`).

## 3. LAN Server Mode

- Non-loopback binds (e.g. `0.0.0.0:8080`) **require** a non-empty `server_api_key`; starting without one is refused (`server::bind_allowed`).
- Bearer tokens are verified with constant-time byte comparison on `/v1/models` and `/v1/chat/completions`.
- Concurrency is bounded by a semaphore (`server_max_concurrent`) and per-IP rate limiter (`server_rate_limit_per_min`, returning `429` with `Retry-After: 60`).
- HTTP is plaintext by design for LAN use; place behind a TLS reverse proxy (Caddy/nginx/Tailscale) if traversing untrusted networks.

## 4. Secrets at Rest & Download Integrity

- Config (`~/.config/ai-studio-agent/config.toml`), task metadata, automations, and JSONL history files are written atomically with `0600` owner-only permissions.
- `history::redact_secrets` strips common token families (`Bearer`, `Basic`, `sk-`, `hf_`, `ghp_`, `AKIA`, `xoxb-`, PEM blocks, URL query tokens, and `*_KEY`/`*_TOKEN`/`*_SECRET`/`*_PASSWORD` env pairs) before persisting to disk.
- HuggingFace downloads (`src/provider/hf.rs`) reject path traversal (`..`, absolute paths), verify final byte length, and verify 64-hex LFS SHA-256 `X-Linked-Etag`/`ETag` digests via constant-memory streaming before promoting `.part` files into the cache.
