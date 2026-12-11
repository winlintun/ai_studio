import type {
  AgentEvent,
  AppConfig,
  ApprovalMode,
  ChatMessage,
  FileSnapshot,
  ForgeWorkerResult,
  GoalReport,
  GoalRun,
  HfModelFile,
  ProviderTestResult,
  RepoWikiReport,
  SecurityFinding,
  SessionSummary,
  TaskItem,
  TaskStatus,
} from "./types";

const isTauri =
  typeof window !== "undefined" &&
  (window.location.protocol === "tauri:" ||
    window.location.hostname === "tauri.localhost" ||
    "__TAURI_INTERNALS__" in window);

const BASE = isTauri ? "http://127.0.0.1:1858" : "";

async function assertOk(res: Response, fallback: string): Promise<Response> {
  if (res.ok) return res;
  let detail = res.statusText || fallback;
  try {
    const body = await res.json();
    if (typeof body?.error === "string" && body.error.trim()) {
      detail = body.error;
    }
  } catch {
    const text = await res.text().catch(() => "");
    if (text.trim()) detail = text.trim();
  }
  throw new Error(`${fallback} (${res.status}): ${detail}`);
}

export async function fetchConfig(): Promise<AppConfig> {
  const res = await assertOk(await fetch(`${BASE}/api/config`), "Config fetch failed");
  return res.json();
}

export async function saveConfig(patch: Partial<AppConfig>): Promise<void> {
  const res = await fetch(`${BASE}/api/config`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(patch),
  });
  await assertOk(res, "Failed to update config");
}

export async function fetchModels(): Promise<Array<{ id: string; provider: string }>> {
  const res = await assertOk(await fetch(`${BASE}/api/models`), "Failed to list models");
  const data = await res.json();
  return data.models ?? [];
}

export async function fetchSessions(query = ""): Promise<SessionSummary[]> {
  const qs = query.trim() ? `?q=${encodeURIComponent(query)}` : "";
  const res = await assertOk(await fetch(`${BASE}/api/sessions${qs}`), "Failed to load sessions");
  const data = await res.json();
  return data.sessions ?? [];
}

export async function fetchSessionMessages(sessionId: string): Promise<ChatMessage[]> {
  const res = await assertOk(
    await fetch(`${BASE}/api/sessions/${encodeURIComponent(sessionId)}`),
    "Failed to load session messages"
  );
  const data = await res.json();
  return data.messages ?? [];
}

export async function deleteSession(sessionId: string): Promise<void> {
  const res = await fetch(`${BASE}/api/sessions/${encodeURIComponent(sessionId)}`, {
    method: "DELETE",
  });
  await assertOk(res, "Failed to delete session");
}

export async function branchSession(sessionId: string): Promise<string> {
  const res = await fetch(`${BASE}/api/sessions/${encodeURIComponent(sessionId)}/branch`, {
    method: "POST",
  });
  await assertOk(res, "Failed to branch session");
  const data = await res.json();
  return data.new_session_id;
}

export async function browseWorkspaceFolder(): Promise<{
  cancelled: boolean;
  workspace_dir?: string | null;
}> {
  const res = await fetch(`${BASE}/api/workspace/browse`, { method: "POST" });
  await assertOk(res, "Failed to open project folder picker");
  return res.json();
}

export async function fetchWorkspaceTree(
  path = "."
): Promise<{ workspace_dir: string; entries: string[] }> {
  const res = await assertOk(
    await fetch(`${BASE}/api/workspace/tree?path=${encodeURIComponent(path)}`),
    "Failed to list workspace files"
  );
  return res.json();
}

export interface GitDiffResponse {
  ok: boolean;
  status: string;
  diff: string;
  error?: string | null;
}

export async function fetchGitDiff(): Promise<GitDiffResponse> {
  const res = await assertOk(
    await fetch(`${BASE}/api/workspace/git-diff`),
    "Failed to inspect git status"
  );
  return res.json();
}

export async function submitApproval(
  approvalId: string,
  decision: "allow_once" | "allow_always" | { deny: { feedback?: string } }
): Promise<void> {
  const res = await fetch(`${BASE}/api/approvals/${encodeURIComponent(approvalId)}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(decision),
  });
  await assertOk(res, "Failed to submit approval decision");
}

export async function streamChat(
  params: {
    session_id?: string;
    prompt: string;
    model?: string;
    approval_mode?: ApprovalMode;
  },
  onEvent: (ev: AgentEvent) => void,
  signal?: AbortSignal
): Promise<void> {
  const res = await fetch(`${BASE}/api/chat/stream`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(params),
    signal,
  });
  await assertOk(res, "Chat stream failed");
  if (!res.body) {
    throw new Error("Chat stream failed: empty response body");
  }

  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";

  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      let idx = buffer.indexOf("\n");
      while (idx !== -1) {
        const line = buffer.slice(0, idx).trim();
        buffer = buffer.slice(idx + 1);
        if (line.startsWith("data:")) {
          const raw = line.slice(5).trim();
          if (raw) {
            try {
              onEvent(JSON.parse(raw) as AgentEvent);
            } catch {
              // ignore malformed frame
            }
          }
        }
        idx = buffer.indexOf("\n");
      }
    }
  } finally {
    reader.releaseLock();
  }
}

export async function fetchTasks(): Promise<TaskItem[]> {
  const res = await assertOk(await fetch(`${BASE}/api/tasks`), "Failed to load tasks");
  const data = await res.json();
  return data.tasks ?? [];
}

export async function createTask(title: string, description: string): Promise<void> {
  const res = await fetch(`${BASE}/api/tasks`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ title, description }),
  });
  await assertOk(res, "Failed to create task");
}

export async function updateTaskStatus(id: string, status: TaskStatus): Promise<void> {
  const res = await fetch(`${BASE}/api/tasks/${encodeURIComponent(id)}/status`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ status }),
  });
  await assertOk(res, "Failed to update task status");
}

export async function fetchMemory(): Promise<{ global: string; project: string }> {
  const res = await assertOk(await fetch(`${BASE}/api/memory`), "Failed to load memory");
  return res.json();
}

export async function appendMemory(scope: "global" | "project", note: string): Promise<void> {
  const res = await fetch(`${BASE}/api/memory`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ scope, note }),
  });
  await assertOk(res, "Failed to save memory note");
}

export async function fetchRepoWiki(): Promise<RepoWikiReport> {
  const res = await assertOk(await fetch(`${BASE}/api/wiki`), "Failed to generate Repo Wiki");
  return res.json();
}

export async function fetchSecurityScan(): Promise<SecurityFinding[]> {
  const res = await assertOk(
    await fetch(`${BASE}/api/security/scan`),
    "Failed to run security scan"
  );
  const data = await res.json();
  return data.findings ?? [];
}

export async function exportCanvas(
  title: string,
  markdown: string
): Promise<{ slides: Array<{ index: number; title: string; body: string }>; html: string }> {
  const res = await fetch(`${BASE}/api/canvas/export`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ title, markdown }),
  });
  await assertOk(res, "Failed to export canvas");
  return res.json();
}

export async function runGoalLoop(
  goal: string,
  verifier_command: string,
  max_attempts = 3,
  model?: string,
  signal?: AbortSignal
): Promise<GoalReport> {
  const res = await fetch(`${BASE}/api/goal`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ goal, verifier_command, max_attempts, model }),
    signal,
  });
  await assertOk(res, "Goal execution failed");
  return res.json();
}

export async function runForge(
  tasks: Array<{ worker: string; prompt: string }>,
  model?: string,
  signal?: AbortSignal
): Promise<ForgeWorkerResult[]> {
  const res = await fetch(`${BASE}/api/forge`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ tasks, model }),
    signal,
  });
  await assertOk(res, "Forge execution failed");
  const data = await res.json();
  return data.results ?? [];
}

export async function fetchHfFiles(repo: string): Promise<HfModelFile[]> {
  const res = await assertOk(
    await fetch(`${BASE}/api/hf/files?repo=${encodeURIComponent(repo)}`),
    "HuggingFace file list failed"
  );
  const data = await res.json();
  return data.files ?? [];
}

export async function downloadHfModel(repo: string, filename: string): Promise<string> {
  const res = await fetch(`${BASE}/api/hf/download`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ repo, filename }),
  });
  await assertOk(res, "HuggingFace download failed");
  const data = await res.json();
  return data.path;
}

export async function startGgufServer(model_path: string): Promise<string> {
  const res = await fetch(`${BASE}/api/gguf/start`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ model_path }),
  });
  await assertOk(res, "GGUF server start failed");
  const data = await res.json();
  return data.base_url;
}

export async function stopGgufServer(): Promise<void> {
  const res = await fetch(`${BASE}/api/gguf/stop`, { method: "POST" });
  await assertOk(res, "GGUF server stop failed");
}

export interface LocalGgufFile {
  path: string;
  filename: string;
  size_bytes: number;
}

export async function browseGgufFile(): Promise<{ cancelled: boolean; path?: string | null }> {
  const res = await fetch(`${BASE}/api/gguf/browse-file`, { method: "POST" });
  await assertOk(res, "Failed to open GGUF file picker");
  return res.json();
}

export async function browseGgufFolder(): Promise<{
  cancelled: boolean;
  dir?: string | null;
  files: LocalGgufFile[];
}> {
  const res = await fetch(`${BASE}/api/gguf/browse-folder`, { method: "POST" });
  await assertOk(res, "Failed to open GGUF folder picker");
  return res.json();
}

export async function scanGgufFolder(dir?: string): Promise<{ dir: string; files: LocalGgufFile[] }> {
  const qs = dir && dir.trim() ? `?dir=${encodeURIComponent(dir.trim())}` : "";
  const res = await assertOk(
    await fetch(`${BASE}/api/gguf/scan${qs}`),
    "Failed to scan folder for GGUF models"
  );
  return res.json();
}

export async function fetchSnapshots(): Promise<FileSnapshot[]> {
  const res = await assertOk(
    await fetch(`${BASE}/api/workspace/snapshots`),
    "Failed to load undo snapshots"
  );
  const data = await res.json();
  return data.snapshots ?? [];
}

export async function undoSnapshot(snapshotId: string): Promise<string> {
  const res = await fetch(`${BASE}/api/workspace/undo/${encodeURIComponent(snapshotId)}`, {
    method: "POST",
  });
  await assertOk(res, "Undo failed");
  const data = await res.json();
  return data.message ?? "Restored file";
}

export async function testProviderConnection(): Promise<ProviderTestResult> {
  const res = await assertOk(
    await fetch(`${BASE}/api/provider/test`, { method: "POST" }),
    "Provider connection test failed"
  );
  return res.json();
}

export async function fetchGoalRuns(): Promise<GoalRun[]> {
  const res = await assertOk(await fetch(`${BASE}/api/goal/runs`), "Failed to load goal runs");
  const data = await res.json();
  return data.runs ?? [];
}

export async function startGoalRun(params: {
  goal: string;
  verifier_command: string;
  max_attempts?: number;
  model?: string;
  use_worktree?: boolean;
}): Promise<GoalRun> {
  const res = await fetch(`${BASE}/api/goal/runs`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(params),
  });
  await assertOk(res, "Failed to start goal run");
  const data = await res.json();
  return data.run;
}

export async function resumeGoalRun(id: string, model?: string): Promise<GoalRun> {
  const res = await fetch(`${BASE}/api/goal/runs/${encodeURIComponent(id)}/resume`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ model }),
  });
  await assertOk(res, "Failed to resume goal run");
  const data = await res.json();
  return data.run;
}

export async function approveGoalRun(id: string): Promise<GoalRun> {
  const res = await fetch(`${BASE}/api/goal/runs/${encodeURIComponent(id)}/approve`, {
    method: "POST",
  });
  await assertOk(res, "Failed to approve goal run");
  const data = await res.json();
  return data.run;
}

export async function fetchGoalRunDiff(
  id: string
): Promise<{ branch: string; status: string; diff: string }> {
  const res = await assertOk(
    await fetch(`${BASE}/api/goal/runs/${encodeURIComponent(id)}/diff`),
    "Failed to fetch worktree diff"
  );
  return res.json();
}

export async function mergeGoalRunWorktree(id: string): Promise<string> {
  const res = await fetch(`${BASE}/api/goal/runs/${encodeURIComponent(id)}/merge`, {
    method: "POST",
  });
  await assertOk(res, "Failed to merge worktree");
  const data = await res.json();
  return data.message ?? "Merged worktree";
}

export async function discardGoalRunWorktree(id: string): Promise<void> {
  const res = await fetch(`${BASE}/api/goal/runs/${encodeURIComponent(id)}/worktree`, {
    method: "DELETE",
  });
  await assertOk(res, "Failed to discard worktree");
}
