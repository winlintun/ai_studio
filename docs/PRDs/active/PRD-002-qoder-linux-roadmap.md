# PRD-002: `ai-studio-agent` Linux-Only Qoder-Inspired Roadmap (v0.5 → v0.9)

- **PRD ID:** PRD-002
- **Platform:** **Linux only** (Rust + `egui` + `tokio`, local-first, zero cloud SaaS, zero telemetry)
- **Reference:** [Qoder Documentation](https://docs.qoder.com/qoder/overview) (29 feature areas referenced conceptually — **zero code copied**)
- **Baseline:** v0.4.0 (`124 tests` green, Ollama / GGUF / HF / LAN Server / Streaming / Safety / Slate-Obsidian GUI)

---

## Mapping All 29 Qoder Reference Areas to Linux Milestones

### v0.5 — Multi-Task Management, Modes & Context Input (DONE)
| Qoder Reference | Linux `ai-studio-agent` Design |
|---|---|
| `new-task`, `task-management` | `TaskStore` (`tasks.json` atomic `0600`) + left sidebar (`+ New task`, switch/manage tasks, isolated per-task history JSONL) |
| `plan-driven`, `goal-driven` | `AgentMode`: **Ask** (read-only), **Plan** (plan-first, read-only), **Agent** (full tools), **Goal** (verify-until-green loop) |
| `conversation-input` | `@path/to/file` mention resolver (workspace-contained via `ToolExecutor::resolve`, bounded bytes) |
| `context-compaction` | One-click **Compact** action + $O(n)$ `trim_to_budget` summarizing oldest tool outputs |
| `approval-and-sandbox` | Read-only mode enforcement in `Ask`/`Plan`, destructive-command gate & allow-list |

### v0.6 — Workspace Visibility, Diff Review & Snapshots (DONE)
| Qoder Reference | Linux `ai-studio-agent` Design |
|---|---|
| `file-viewer` | Collapsible workspace File Tree + monospace file viewer tab |
| `review-and-commit` | Built-in `git status` / `git diff` panel + local commit UI (never auto-push) |
| `task-monitor` | Live monitor drawer for running tasks, active child processes (`llama-server`, `execute`), token budget meter |
| `app-snapshots` | Git-stash / checkpoint snapshots before risky edits with one-click restore |

### v0.7 — Repo Wiki, Knowledge & Persistent Memory (DONE)
| Qoder Reference | Linux `ai-studio-agent` Design |
|---|---|
| `repo-wiki` | Local Markdown Repo Wiki generator (`docs/wiki/`) summarizing modules & entry points |
| `knowledge-cards`, `knowledge-base` | Structured local knowledge cards (`.ai-studio/cards/*.md`) searchable by keyword/embedding |
| `memory` | Persistent project rules & learned pitfalls (`.ai-studio/memory.md`) injected into context budget |
| `data-import` | Import local Markdown/JSON/log files into workspace knowledge base |
| `code-security`, `better-harness`, `qoder-help` | Built-in security audit checklist, TDD harness runner, and in-app Help / Shortcuts modal |

### v0.8 — Linux Sandboxes, Execution Environments & Automations (DONE)
| Qoder Reference | Linux `ai-studio-agent` Design |
|---|---|
| `terminal-and-sandbox`, `execution-environments` | Linux-native `bwrap` (bubblewrap) / Docker isolated execution environment for `execute` |
| `security-and-authorization` | Per-tool policy matrix (auto-allow read, confirm write/execute, deny network/secrets) |
| `automations`, `forge` | Local scheduled automations + parallel multi-worker sub-agent orchestration |

### v0.9 — Local Browser, Linux Computer Use & Output Canvas (DONE)
| Qoder Reference | Linux `ai-studio-agent` Design |
|---|---|
| `browser`, `computer-use` | Optional Linux headless browser (CDP/Playwright) & X11/Wayland automation behind explicit user approval |
| `canvas`, `sites`, `presentations` | Built-in preview panel for Markdown/HTML/Mermaid diagrams, static site previews, and slide decks |

### v1.0 — Harness Kernel & Middleware Pipeline (DONE — DeepSeek Harness / Cordis Conceptual Reference)
| Reference Concept | Linux `ai-studio-agent` Design (`src/harness/`) |
|---|---|
| `cordis-primer`, `fiber`, `context`, `service`, `registry`, `events` | `HarnessKernel`, `Fiber` (automatic reversible cleanup on dispose/drop), `ServiceRegistry`, `EventBus` |
| `capability-seams`, `tool-execution-pipeline`, `tool-catalog` | `ToolRegistry`, `ToolPipeline` (`PolicyMiddleware` → Dispatch → `SecretRedactionMiddleware` → `OutputCapMiddleware` → audit events) |
| `agent-lifecycle`, `persistence-catalog`, `config-catalog` | Live `HarnessSnapshot` wired into the Monitor drawer showing active fibers, tool catalog, execution env, and recent lifecycle events |
