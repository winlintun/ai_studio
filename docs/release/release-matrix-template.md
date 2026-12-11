# Release Verification Matrix Template (`v1.1`)

Copy this file to `docs/release/YYYY-MM-DD-matrix.md` and record real-backend verification results before tagging a release.

## Automated Gates

- [ ] `cargo fmt --all -- --check` — clean
- [ ] `cargo clippy --all-targets -- -D warnings` — 0 warnings
- [ ] `cargo test --all-targets` — all passing (expected ≥ 161)

## Manual Backend Matrix

| Backend | Version / Endpoint | Chat Turn | Tool Call Loop | Streaming | Result |
|---|---|---|---|---|---|
| Ollama | `http://127.0.0.1:11434` (`model: ...`) | [ ] | [ ] | [ ] | |
| GGUF (`llama-server`) | `llama-server` (`*.gguf`) | [ ] | [ ] | [ ] | |
| OpenAI-Compat LAN Peer | `http://<lan-ip>:8080/v1` | [ ] | [ ] | [ ] | |
| Safetensors Hint | `vllm` / `sglang` | [ ] | [ ] | [ ] | |

## Manual Security & Server Checks

- [ ] Server mode on `0.0.0.0:8080` without `server_api_key` is refused on startup
- [ ] Server mode `stream: true` delivers first SSE token in `< 1s` (`curl -N`)
- [ ] Bubblewrap (`bwrap`) blocks outbound network (`curl` fails)
- [ ] Docker sandbox runs as non-root (`id -u` matches host UID) and blocks network
- [ ] Untrusted `.ai-studio/profile.toml` attempting `execution_env = "host"` is ignored with stderr warning
