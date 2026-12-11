import { useEffect, useRef, useState } from "react";
import {
  appendMemory,
  approveGoalRun,
  branchSession,
  browseGgufFile,
  browseGgufFolder,
  browseWorkspaceFolder,
  createTask,
  deleteSession,
  discardGoalRunWorktree,
  downloadHfModel,
  exportCanvas,
  fetchConfig,
  fetchGitDiff,
  fetchGoalRunDiff,
  fetchGoalRuns,
  fetchHfFiles,
  fetchMemory,
  fetchRepoWiki,
  fetchSecurityScan,
  fetchSessionMessages,
  fetchSessions,
  fetchSnapshots,
  fetchTasks,
  fetchWorkspaceTree,
  mergeGoalRunWorktree,
  resumeGoalRun,
  runForge,
  saveConfig,
  scanGgufFolder,
  startGgufServer,
  startGoalRun,
  stopGgufServer,
  streamChat,
  submitApproval,
  testProviderConnection,
  undoSnapshot,
  updateTaskStatus,
} from "./api";
import type { LocalGgufFile } from "./api";
import type {
  AppConfig,
  ApprovalMode,
  ChatMessage,
  DiffPreview,
  FileSnapshot,
  ForgeWorkerResult,
  GoalRun,
  HfModelFile,
  PendingApproval,
  ProviderKind,
  ProviderTestResult,
  RepoWikiReport,
  SecurityFinding,
  SessionSummary,
  TaskFeedbackState,
  TaskItem,
  TaskStatus,
} from "./types";

type MainTab = "chat" | "workspace" | "tools" | "settings";
type WorkspaceSubTab = "tasks" | "git" | "wiki";
type ToolsSubTab = "forge" | "memory" | "canvas";
type SettingsSubTab = "provider" | "models" | "lan";

function DiffBox({ diff }: { diff: DiffPreview }) {
  return (
    <div className="diff-card">
      <div className="diff-header">
        <span className="mono">{diff.path}</span>
        <span>
          <span className="diff-add">+{diff.additions}</span>{" "}
          <span className="diff-del">-{diff.deletions}</span>
        </span>
      </div>
      <pre className="diff-body">
        {diff.unified_diff.split("\n").map((line, i) => {
          const cls =
            line.startsWith("+") && !line.startsWith("+++")
              ? "line-add"
              : line.startsWith("-") && !line.startsWith("---")
                ? "line-del"
                : "";
          return (
            <div key={i} className={cls}>
              {line}
            </div>
          );
        })}
      </pre>
    </div>
  );
}

export default function App() {
  const [theme, setTheme] = useState<"dark" | "light">(() => {
    if (typeof window === "undefined") return "dark";
    const saved = window.localStorage.getItem("ai-studio-theme");
    if (saved === "light" || saved === "dark") return saved;
    return window.matchMedia?.("(prefers-color-scheme: light)").matches ? "light" : "dark";
  });

  // Simplified 4-tab Workbench navigation
  const [mainTab, setMainTab] = useState<MainTab>("chat");
  const [workspaceSub, setWorkspaceSub] = useState<WorkspaceSubTab>("git");
  const [toolsSub, setToolsSub] = useState<ToolsSubTab>("forge");
  const [settingsSub, setSettingsSub] = useState<SettingsSubTab>("provider");

  // Onboarding wizard
  const [showOnboarding, setShowOnboarding] = useState<boolean>(() => {
    if (typeof window === "undefined") return false;
    return window.localStorage.getItem("ai-studio-onboarded") !== "1";
  });

  // Core state
  const [config, setConfig] = useState<AppConfig | null>(null);
  const [workspaceDraft, setWorkspaceDraft] = useState("");
  const [models, setModels] = useState<string[]>([]);
  const [providerHealth, setProviderHealth] = useState<ProviderTestResult | null>(null);
  const [sessions, setSessions] = useState<SessionSummary[]>([]);
  const [searchQuery, setSearchQuery] = useState("");
  const [activeSessionId, setActiveSessionId] = useState<string>("");
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [treeEntries, setTreeEntries] = useState<string[]>([]);
  const [treePath, setTreePath] = useState(".");
  const [treeHistory, setTreeHistory] = useState<string[]>(["."]);
  const [treeHistIdx, setTreeHistIdx] = useState(0);
  const [gitDiff, setGitDiff] = useState<{
    ok: boolean;
    status: string;
    diff: string;
    error?: string | null;
  }>({ ok: true, status: "", diff: "", error: null });
  const [snapshots, setSnapshots] = useState<FileSnapshot[]>([]);

  // Unified Task Feedback & Cancellation state
  const [feedback, setFeedback] = useState<TaskFeedbackState>({ kind: "idle" });
  const activeAbortRef = useRef<AbortController | null>(null);
  const sessionSearchRequestRef = useRef(0);
  const sessionSelectionRequestRef = useRef(0);
  const searchTimerRef = useRef<number | null>(null);

  // Chat state
  const [prompt, setPrompt] = useState("");
  const [busy, setBusy] = useState(false);
  const [streamingThought, setStreamingThought] = useState("");
  const [streamingText, setStreamingText] = useState("");
  const [pendingApproval, setPendingApproval] = useState<PendingApproval | null>(null);
  const [apiKeyDraft, setApiKeyDraft] = useState("");
  const [baseUrlDraft, setBaseUrlDraft] = useState("");

  // Workbench features state
  const [tasks, setTasks] = useState<TaskItem[]>([]);
  const [newTaskTitle, setNewTaskTitle] = useState("");
  const [newTaskDesc, setNewTaskDesc] = useState("");
  const [memory, setMemory] = useState<{ global: string; project: string }>({
    global: "",
    project: "",
  });
  const [memoryNote, setMemoryNote] = useState("");
  const [memoryScope, setMemoryScope] = useState<"project" | "global">("project");
  const [wikiReport, setWikiReport] = useState<RepoWikiReport | null>(null);
  const [secFindings, setSecFindings] = useState<SecurityFinding[]>([]);
  const [goalPrompt, setGoalPrompt] = useState("");
  const [goalVerifier, setGoalVerifier] = useState("cargo test");
  const [useWorktree, setUseWorktree] = useState(true);
  const [goalRuns, setGoalRuns] = useState<GoalRun[]>([]);
  const [worktreeDiffPreview, setWorktreeDiffPreview] = useState<string>("");
  const [forgePromptA, setForgePromptA] = useState("Review architecture & code quality");
  const [forgePromptB, setForgePromptB] = useState("Check edge cases & test coverage");
  const [forgeResults, setForgeResults] = useState<ForgeWorkerResult[]>([]);
  const [canvasTitle, setCanvasTitle] = useState("AI Studio Presentation");
  const [canvasMd, setCanvasMd] = useState(
    "# Slide 1: Overview\nBuilt with Rust + Tauri + React\n---\n# Slide 2: Highlights\n- Local Ollama, GGUF, HuggingFace\n- OpenAI & Gemini Cloud APIs\n- Visual Diff Approvals & One-Click Undo"
  );
  const [canvasHtml, setCanvasHtml] = useState("");
  const [hfRepo, setHfRepo] = useState("Qwen/Qwen2.5-Coder-7B-Instruct-GGUF");
  const [hfFiles, setHfFiles] = useState<HfModelFile[]>([]);
  const [ggufPath, setGgufPath] = useState("");
  const [ggufFolder, setGgufFolder] = useState("");
  const [localGgufFiles, setLocalGgufFiles] = useState<LocalGgufFile[]>([]);

  const chatEndRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    document.documentElement.setAttribute("data-theme", theme);
    window.localStorage.setItem("ai-studio-theme", theme);
  }, [theme]);

  useEffect(() => {
    void refreshAll();
  }, []);

  useEffect(() => {
    chatEndRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [messages, streamingText, streamingThought, pendingApproval]);

  function showError(err: unknown, guidance?: string | null) {
    const label = err instanceof Error ? err.message : String(err);
    setFeedback({ kind: "error", label, guidance });
  }

  function cancelActiveTask() {
    activeAbortRef.current?.abort();
  }

  async function refreshAll() {
    try {
      const [cfg, sess, tree, diff, taskList, mem, snaps, runs] = await Promise.all([
        fetchConfig(),
        fetchSessions(),
        fetchWorkspaceTree("."),
        fetchGitDiff(),
        fetchTasks(),
        fetchMemory(),
        fetchSnapshots(),
        fetchGoalRuns(),
      ]);
      setConfig(cfg);
      setWorkspaceDraft(cfg.workspace_dir);
      setGgufPath(cfg.gguf_model_path ?? "");
      setBaseUrlDraft(cfg.provider === "ollama" ? cfg.ollama_url : cfg.openai_base_url);
      setSessions(sess);
      setTreeEntries(tree.entries);
      setGitDiff(diff);
      setTasks(taskList);
      setMemory(mem);
      setSnapshots(snaps);
      setGoalRuns(runs);

      // Run lightweight provider health check so top bar always shows live connection state.
      const health = await testProviderConnection();
      setProviderHealth(health);
      setModels(health.models.map((m) => m.id));
    } catch (err) {
      showError(err);
    }
  }

  async function handleTestProvider() {
    setFeedback({ kind: "loading", label: "Testing provider connection..." });
    try {
      const health = await testProviderConnection();
      setProviderHealth(health);
      setModels(health.models.map((m) => m.id));
      if (health.ok) {
        setFeedback({
          kind: "success",
          label: `Connected to ${health.provider} (${health.latency_ms}ms · ${health.models.length} models)`,
        });
      } else {
        setFeedback({
          kind: "error",
          label: health.error ?? "Provider unreachable",
          guidance: health.guidance,
        });
      }
    } catch (err) {
      showError(err);
    }
  }

  async function handleBrowseWorkspace() {
    setFeedback({ kind: "loading", label: "Opening project folder picker..." });
    try {
      const res = await browseWorkspaceFolder();
      if (!res.cancelled && res.workspace_dir) {
        setWorkspaceDraft(res.workspace_dir);
        setTreePath(".");
        setTreeHistory(["."]);
        setTreeHistIdx(0);
        await refreshAll();
        setFeedback({ kind: "success", label: `Opened project: ${res.workspace_dir}` });
      } else {
        setFeedback({ kind: "idle" });
      }
    } catch (err) {
      showError(err);
    }
  }

  async function handleSwitchWorkspace() {
    if (!workspaceDraft.trim()) return;
    setFeedback({ kind: "loading", label: "Switching workspace..." });
    try {
      await saveConfig({ workspace_dir: workspaceDraft.trim() });
      setTreePath(".");
      setTreeHistory(["."]);
      setTreeHistIdx(0);
      await refreshAll();
      setFeedback({ kind: "success", label: `Workspace: ${workspaceDraft.trim()}` });
    } catch (err) {
      showError(err);
    }
  }

  async function navigateTree(targetPath: string, pushHistory = true) {
    try {
      const clean = targetPath.trim() || ".";
      const res = await fetchWorkspaceTree(clean);
      setTreePath(clean);
      setTreeEntries(res.entries);
      if (pushHistory) {
        const sliced = treeHistory.slice(0, treeHistIdx + 1);
        if (sliced[sliced.length - 1] !== clean) {
          const nextHist = [...sliced, clean];
          setTreeHistory(nextHist);
          setTreeHistIdx(nextHist.length - 1);
        }
      }
    } catch (err) {
      showError(err);
    }
  }

  async function handleTreeBack() {
    if (treeHistIdx <= 0) return;
    const nextIdx = treeHistIdx - 1;
    setTreeHistIdx(nextIdx);
    await navigateTree(treeHistory[nextIdx], false);
  }

  async function handleTreeForward() {
    if (treeHistIdx >= treeHistory.length - 1) return;
    const nextIdx = treeHistIdx + 1;
    setTreeHistIdx(nextIdx);
    await navigateTree(treeHistory[nextIdx], false);
  }

  async function handleTreeRoot() {
    await navigateTree(".", true);
  }

  async function handleTreeClick(entry: string) {
    if (entry.endsWith("/")) {
      const next = treePath === "." ? entry.slice(0, -1) : `${treePath}/${entry.slice(0, -1)}`;
      await navigateTree(next, true);
    } else {
      const rel = treePath === "." ? entry : `${treePath}/${entry}`;
      setMainTab("chat");
      setPrompt((prev) => (prev ? `${prev} @${rel}` : `@${rel} `));
    }
  }

  async function handleTreeUp() {
    if (treePath === ".") return;
    const parts = treePath.split("/");
    parts.pop();
    await navigateTree(parts.length ? parts.join("/") : ".", true);
  }

  async function handleDeleteSession(id: string) {
    try {
      await deleteSession(id);
      if (activeSessionId === id) {
        setActiveSessionId("");
        setMessages([]);
      }
      setSessions(await fetchSessions(searchQuery));
      setFeedback({ kind: "success", label: "Deleted chat session" });
    } catch (err) {
      showError(err);
    }
  }

  async function handleSelectSession(id: string) {
    const requestId = ++sessionSelectionRequestRef.current;
    try {
      setActiveSessionId(id);
      setMainTab("chat");
      const msgs = await fetchSessionMessages(id);
      if (requestId !== sessionSelectionRequestRef.current) return;
      setMessages(msgs.filter((m) => m.role !== "system"));
    } catch (err) {
      if (requestId !== sessionSelectionRequestRef.current) return;
      showError(err);
    }
  }

  function handleSessionSearch(value: string) {
    setSearchQuery(value);
    const requestId = ++sessionSearchRequestRef.current;
    if (searchTimerRef.current !== null) window.clearTimeout(searchTimerRef.current);
    searchTimerRef.current = window.setTimeout(() => {
      void fetchSessions(value)
        .then((list) => {
          if (requestId === sessionSearchRequestRef.current) setSessions(list);
        })
        .catch((err) => {
          if (requestId === sessionSearchRequestRef.current) showError(err);
        });
    }, 180);
  }

  async function handleBranch() {
    if (!activeSessionId) return;
    try {
      const newId = await branchSession(activeSessionId);
      setSessions(await fetchSessions(searchQuery));
      await handleSelectSession(newId);
      setFeedback({ kind: "success", label: "Branched session safely" });
    } catch (err) {
      showError(err);
    }
  }

  async function handleSend(overridePrompt?: string) {
    const trimmed = (overridePrompt ?? prompt).trim();
    if (!trimmed || busy) return;
    activeAbortRef.current?.abort();
    const controller = new AbortController();
    activeAbortRef.current = controller;

    setBusy(true);
    setFeedback({ kind: "loading", label: `Running ${config?.model ?? "agent"}...`, cancellable: true });
    if (!overridePrompt) setPrompt("");
    setStreamingThought("");
    setStreamingText("");
    setMessages((prev) => [...prev, { role: "user", content: trimmed }]);

    let accThought = "";
    let accText = "";

    try {
      await streamChat(
        {
          session_id: activeSessionId || undefined,
          prompt: trimmed,
          model: config?.model,
          approval_mode: config?.approval_mode,
        },
        (ev) => {
          switch (ev.type) {
            case "thought_delta":
              accThought += ev.text;
              setStreamingThought(accThought);
              break;
            case "text_delta":
              accText += ev.text;
              setStreamingText(accText);
              break;
            case "approval_required":
              setPendingApproval(ev.pending);
              setFeedback({
                kind: "loading",
                label: `Waiting for approval: ${ev.pending.tool_call.name}`,
                cancellable: true,
              });
              break;
            case "tool_completed":
              setPendingApproval(null);
              setMessages((prev) => [
                ...prev,
                {
                  role: "tool",
                  tool_name: ev.tool_name,
                  content: ev.output,
                  diff: ev.diff,
                  ok: ev.ok,
                },
              ]);
              break;
            case "error":
              setFeedback({ kind: "error", label: ev.message });
              break;
            case "done":
              setActiveSessionId(ev.session_id);
              if (accText || accThought) {
                setMessages((prev) => [
                  ...prev,
                  {
                    role: "assistant",
                    content: accText || ev.final_text,
                    thought: accThought || undefined,
                  },
                ]);
              }
              setStreamingThought("");
              setStreamingText("");
              setFeedback({ kind: "success", label: "Turn complete" });
              break;
          }
        },
        controller.signal
      );
      const [sess, diff, snaps] = await Promise.all([
        fetchSessions(searchQuery),
        fetchGitDiff(),
        fetchSnapshots(),
      ]);
      setSessions(sess);
      setGitDiff(diff);
      setSnapshots(snaps);
    } catch (err) {
      if (err instanceof DOMException && err.name === "AbortError") {
        setPendingApproval(null);
        setStreamingThought("");
        setStreamingText("");
        setFeedback({ kind: "cancelled", label: "Cancelled — backend run aborted" });
      } else {
        showError(err);
      }
    } finally {
      activeAbortRef.current = null;
      setBusy(false);
    }
  }

  async function handleDecision(decision: "allow_once" | "allow_always" | "deny") {
    if (!pendingApproval) return;
    const id = pendingApproval.approval_id;
    try {
      if (decision === "deny") {
        await submitApproval(id, { deny: { feedback: "Denied from Workbench UI" } });
      } else {
        await submitApproval(id, decision);
      }
      setPendingApproval(null);
      setFeedback({ kind: "loading", label: "Executing approved step...", cancellable: true });
    } catch (err) {
      showError(err);
    }
  }

  async function handleUndoSnapshot(snapId: string) {
    setFeedback({ kind: "loading", label: "Restoring file snapshot..." });
    try {
      const msg = await undoSnapshot(snapId);
      const [snaps, diff] = await Promise.all([fetchSnapshots(), fetchGitDiff()]);
      setSnapshots(snaps);
      setGitDiff(diff);
      setFeedback({ kind: "success", label: msg });
    } catch (err) {
      showError(err);
    }
  }

  function defaultModelForProvider(provider: ProviderKind): string {
    switch (provider) {
      case "gemini":
        return "gemini-2.5-pro";
      case "open_ai_compat":
        return "qwen2.5-coder-32b-instruct";
      case "gguf":
        return "local-gguf";
      case "ollama":
      default:
        return "qwen2.5-coder:7b";
    }
  }

  async function handleUpdateProvider(provider: ProviderKind) {
    if (!config) return;
    setFeedback({ kind: "loading", label: `Switching provider to ${provider}...` });
    try {
      await saveConfig({ provider });
      const health = await testProviderConnection();
      setProviderHealth(health);
      const ids = health.models.map((m) => m.id);
      setModels(ids);

      const nextModel =
        ids.length > 0 && !ids.includes(config.model)
          ? ids[0]
          : ids.length === 0
            ? defaultModelForProvider(provider)
            : config.model;
      setConfig({ ...config, provider, model: nextModel });
      setBaseUrlDraft(provider === "ollama" ? config.ollama_url : config.openai_base_url);
      await saveConfig({ provider, model: nextModel });
      if (health.ok) {
        setFeedback({ kind: "success", label: `Active: ${provider} · ${nextModel}` });
      } else {
        setFeedback({
          kind: "error",
          label: `${provider} unreachable: ${health.error ?? "check setup"}`,
          guidance: health.guidance,
        });
      }
    } catch (err) {
      showError(err);
    }
  }

  async function handleSelectModel(nextModel: string) {
    if (!config) return;
    const trimmed = nextModel.trim();
    setConfig({ ...config, model: nextModel });
    if (trimmed) {
      try {
        await saveConfig({ model: trimmed });
        setFeedback({ kind: "success", label: `Model synced: ${trimmed}` });
      } catch (err) {
        showError(err);
      }
    }
  }

  async function handleSaveProviderSettings() {
    if (!config) return;
    setFeedback({ kind: "loading", label: "Saving provider settings..." });
    try {
      const patch: Partial<AppConfig> = { model: config.model };
      if (config.provider === "ollama" && baseUrlDraft.trim()) {
        patch.ollama_url = baseUrlDraft.trim();
      }
      if (config.provider === "open_ai_compat" && baseUrlDraft.trim()) {
        patch.openai_base_url = baseUrlDraft.trim();
      }
      if (apiKeyDraft.trim()) {
        if (config.provider === "gemini") patch.gemini_api_key = apiKeyDraft.trim();
        if (config.provider === "open_ai_compat") patch.openai_api_key = apiKeyDraft.trim();
        setApiKeyDraft("");
      }
      await saveConfig(patch);
      await handleTestProvider();
    } catch (err) {
      showError(err);
    }
  }

  async function handleUpdateMode(approval_mode: ApprovalMode) {
    if (!config) return;
    setConfig({ ...config, approval_mode });
    try {
      await saveConfig({ approval_mode });
      setFeedback({ kind: "success", label: `Approval mode: ${approval_mode}` });
    } catch (err) {
      showError(err);
    }
  }

  function formatBytes(bytes: number): string {
    if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GB`;
    if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
    return `${Math.round(bytes / 1024)} KB`;
  }

  async function handleBrowseGgufFile() {
    setFeedback({ kind: "loading", label: "Opening file picker for .gguf..." });
    try {
      const res = await browseGgufFile();
      if (!res.cancelled && res.path) {
        setGgufPath(res.path);
        setFeedback({ kind: "success", label: `Selected GGUF: ${res.path}` });
      } else {
        setFeedback({ kind: "idle" });
      }
    } catch (e) {
      showError(e);
    }
  }

  async function handleBrowseGgufFolder() {
    setFeedback({ kind: "loading", label: "Opening folder picker..." });
    try {
      const res = await browseGgufFolder();
      if (!res.cancelled && res.dir) {
        setGgufFolder(res.dir);
        setLocalGgufFiles(res.files);
        setFeedback({
          kind: "success",
          label: `Found ${res.files.length} .gguf file(s) in ${res.dir}`,
        });
      } else {
        setFeedback({ kind: "idle" });
      }
    } catch (e) {
      showError(e);
    }
  }

  async function handleScanGgufFolder() {
    setFeedback({ kind: "loading", label: "Scanning folder for .gguf files..." });
    try {
      const res = await scanGgufFolder(ggufFolder);
      setGgufFolder(res.dir);
      setLocalGgufFiles(res.files);
      setFeedback({
        kind: "success",
        label: `Found ${res.files.length} .gguf file(s) in ${res.dir}`,
      });
    } catch (e) {
      showError(e);
    }
  }

  async function handleSelectLocalGguf(path: string) {
    setGgufPath(path);
    try {
      await saveConfig({ gguf_model_path: path });
      setFeedback({ kind: "success", label: `Selected GGUF model: ${path}` });
    } catch (e) {
      showError(e);
    }
  }

  function finishOnboarding() {
    window.localStorage.setItem("ai-studio-onboarded", "1");
    setShowOnboarding(false);
  }

  const mainTabs: Array<{ id: MainTab; label: string }> = [
    { id: "chat", label: "Chat" },
    { id: "workspace", label: `Workspace${snapshots.length ? ` (${snapshots.length})` : ""}` },
    { id: "tools", label: "Tools" },
    { id: "settings", label: "Settings" },
  ];

  return (
    <div className="layout-2col">
      {/* Left Sidebar: Brand, Sessions, Files */}
      <aside className="sidebar">
        <div className="brand-row">
          <div className="brand">
            <div className="brand-dot" />
            <div>
              <div className="brand-title">AI Studio v2</div>
              <div className="brand-sub">Rust Core · Tauri Desktop</div>
            </div>
          </div>
          <button
            className="btn-secondary theme-btn"
            onClick={() => setTheme((t) => (t === "dark" ? "light" : "dark"))}
            title="Switch Dark / Light theme"
          >
            {theme === "dark" ? "☀ Light" : "🌙 Dark"}
          </button>
        </div>

        <div className="section">
          <div className="section-row">
            <h3>Sessions</h3>
            <div className="btn-group">
              <button
                className="btn-ghost"
                onClick={() => {
                  setActiveSessionId("");
                  setMessages([]);
                  setMainTab("chat");
                }}
              >
                + New
              </button>
              {activeSessionId && (
                <button className="btn-ghost" onClick={handleBranch} title="Zero-overwrite branch">
                  Branch
                </button>
              )}
            </div>
          </div>
          <input
            className="input"
            placeholder="Search chat history..."
            value={searchQuery}
            onChange={(e) => handleSessionSearch(e.target.value)}
          />
          <div className="list">
            {sessions.map((s) => (
              <div
                key={s.session_id}
                className={`session-row ${activeSessionId === s.session_id ? "active" : ""}`}
              >
                <button
                  className="session-select"
                  onClick={() => handleSelectSession(s.session_id)}
                >
                  <span className="truncate">{s.title}</span>
                  <span className="pill">{s.message_count}</span>
                </button>
                <button
                  className="btn-icon-del"
                  title="Delete chat session"
                  onClick={(e) => {
                    e.stopPropagation();
                    void handleDeleteSession(s.session_id);
                  }}
                >
                  ✕
                </button>
              </div>
            ))}
          </div>
        </div>

        <div className="section grow">
          <div className="section-row">
            <h3 className="truncate" title={treePath}>
              Files ({treePath})
            </h3>
            <div className="btn-group">
              <button
                className="btn-ghost"
                disabled={treeHistIdx <= 0}
                onClick={handleTreeBack}
                title="Back"
              >
                ←
              </button>
              <button
                className="btn-ghost"
                disabled={treeHistIdx >= treeHistory.length - 1}
                onClick={handleTreeForward}
                title="Forward (Redo)"
              >
                →
              </button>
              <button
                className="btn-ghost"
                disabled={treePath === "."}
                onClick={handleTreeUp}
                title="Parent folder"
              >
                ↑
              </button>
              <button
                className="btn-ghost"
                disabled={treePath === "."}
                onClick={handleTreeRoot}
                title="Back to root (.)"
              >
                ⌂
              </button>
              <button
                className="btn-ghost"
                onClick={() => navigateTree(treePath, false)}
                title="Refresh folder"
              >
                ↻
              </button>
            </div>
          </div>
          <div className="list">
            {treeEntries.map((entry) => (
              <button
                key={entry}
                className="list-item mono"
                onClick={() => handleTreeClick(entry)}
                title={entry.endsWith("/") ? "Open folder" : "Click to @mention file"}
              >
                {entry.endsWith("/") ? "📁 " : "📄 "}
                {entry}
              </button>
            ))}
          </div>
        </div>
      </aside>

      {/* Main Workbench Area */}
      <main className="main">
        {/* Top Bar: 4 Clean Tabs + Unified Provider/Model Status Pill + Workspace Switcher */}
        <header className="topbar">
          <div className="tabbar">
            {mainTabs.map((t) => (
              <button
                key={t.id}
                className={`tab-btn ${mainTab === t.id ? "active" : ""}`}
                onClick={() => setMainTab(t.id)}
              >
                {t.label}
              </button>
            ))}
          </div>

          <div className="topbar-right">
            <button
              className={`status-pill ${providerHealth?.ok ? "ok" : "err"}`}
              onClick={() => {
                setMainTab("settings");
                setSettingsSub("provider");
              }}
              title="Click to configure provider or test connection"
            >
              <span className="status-dot" />
              <span className="mono">
                {config?.provider ?? "..."} · {config?.model ?? "..."}
              </span>
              <span className="muted small">
                {providerHealth ? (providerHealth.ok ? `${providerHealth.latency_ms}ms` : "offline") : "..."}
              </span>
            </button>

            <div className="ws-switcher">
              <button
                className="btn-secondary"
                onClick={handleBrowseWorkspace}
                title="Open project folder picker"
              >
                📂 Open
              </button>
              <input
                className="input mono ws-input"
                value={workspaceDraft}
                onChange={(e) => setWorkspaceDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") void handleSwitchWorkspace();
                }}
                placeholder="/path/to/workspace"
              />
              <button className="btn-secondary" onClick={handleSwitchWorkspace}>
                Switch
              </button>
            </div>
          </div>
        </header>

        {/* Unified Action Feedback Bar (Loading / Success / Error / Cancel) */}
        {feedback.kind !== "idle" && (
          <div className={`feedback-bar feedback-${feedback.kind}`}>
            <div className="feedback-main">
              {feedback.kind === "loading" && <span className="spinner" />}
              <span>{feedback.label}</span>
              {feedback.kind === "error" && feedback.guidance && (
                <div className="feedback-guidance">Tip: {feedback.guidance}</div>
              )}
            </div>
            <div className="btn-group">
              {feedback.kind === "loading" && feedback.cancellable && (
                <button className="btn-danger small" onClick={cancelActiveTask}>
                  Cancel
                </button>
              )}
              {feedback.kind !== "loading" && (
                <button
                  className="btn-ghost"
                  onClick={() => setFeedback({ kind: "idle" })}
                  title="Dismiss"
                >
                  ✕
                </button>
              )}
            </div>
          </div>
        )}

        {/* TAB 1: CHAT */}
        {mainTab === "chat" && (
          <>
            <div className="messages">
              {messages.length === 0 && !busy && (
                <div className="empty-state">
                  <h2>AI Studio v2 — Clean-Room Rust Workbench</h2>
                  <p>
                    Click any file on the left to attach <code>@file</code>, review inline diffs
                    before edits run, and undo any agent file change in <strong>Workspace → Git &amp; Undo</strong>.
                  </p>
                  <div className="chip-row">
                    <button
                      className="chip"
                      onClick={() => handleSend("Review recent git changes for bugs and security issues.")}
                    >
                      /review
                    </button>
                    <button
                      className="chip"
                      onClick={() => handleSend("Find and fix failing tests or warnings in this workspace.")}
                    >
                      /bugfix
                    </button>
                    <button
                      className="chip"
                      onClick={() => handleSend("Summarize the architecture of this repository.")}
                    >
                      /wiki
                    </button>
                  </div>
                </div>
              )}

              {messages.map((m, idx) => (
                <div key={idx} className={`msg msg-${m.role}`}>
                  <div className="msg-role">
                    {m.role === "tool" ? `Tool: ${m.tool_name} (${m.ok ? "ok" : "error"})` : m.role}
                  </div>
                  {m.thought && (
                    <details className="thought-box">
                      <summary>💭 Thought process</summary>
                      <pre>{m.thought}</pre>
                    </details>
                  )}
                  <div className="msg-content">{m.content}</div>
                  {m.diff && <DiffBox diff={m.diff} />}
                </div>
              ))}

              {(streamingThought || streamingText) && (
                <div className="msg msg-assistant streaming">
                  <div className="msg-role">assistant · streaming</div>
                  {streamingThought && (
                    <details className="thought-box" open>
                      <summary>💭 Thinking...</summary>
                      <pre>{streamingThought}</pre>
                    </details>
                  )}
                  {streamingText && <div className="msg-content">{streamingText}</div>}
                </div>
              )}

              {pendingApproval && (
                <div className="approval-card">
                  <div className="approval-title">
                    ⚡ Tool Approval Required —{" "}
                    <span className="mono">{pendingApproval.tool_call.name}</span>{" "}
                    <span className="pill">{pendingApproval.risk}</span>
                  </div>
                  <pre className="mono small">
                    {JSON.stringify(pendingApproval.tool_call.arguments, null, 2)}
                  </pre>
                  {pendingApproval.diff && <DiffBox diff={pendingApproval.diff} />}
                  <div className="approval-actions">
                    <button className="btn-primary" onClick={() => handleDecision("allow_once")}>
                      Allow Once
                    </button>
                    <button className="btn-secondary" onClick={() => handleDecision("allow_always")}>
                      Allow Always
                    </button>
                    <button className="btn-danger" onClick={() => handleDecision("deny")}>
                      Deny
                    </button>
                  </div>
                </div>
              )}
              <div ref={chatEndRef} />
            </div>

            <div className="composer">
              <div className="composer-left">
                <select
                  className="input small mode-select"
                  value={config?.approval_mode ?? "ask"}
                  onChange={(e) => handleUpdateMode(e.target.value as ApprovalMode)}
                  title="Approval Mode"
                >
                  <option value="plan">Mode: Plan (Read-only)</option>
                  <option value="ask">Mode: Ask (Diff Approval)</option>
                  <option value="auto_edit">Mode: Auto-Edit</option>
                  <option value="yolo">Mode: YOLO</option>
                </select>
                <textarea
                  className="textarea"
                  rows={3}
                  placeholder="Ask AI Studio to inspect, refactor, or test code... (@file to attach, Ctrl+Enter to send)"
                  value={prompt}
                  onChange={(e) => setPrompt(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
                      e.preventDefault();
                      void handleSend();
                    }
                  }}
                />
              </div>
              {busy ? (
                <button className="btn-danger send-btn" onClick={cancelActiveTask}>
                  Stop
                </button>
              ) : (
                <button
                  className="btn-primary send-btn"
                  disabled={!prompt.trim()}
                  onClick={() => handleSend()}
                >
                  Send
                </button>
              )}
            </div>
          </>
        )}

        {/* TAB 2: WORKSPACE (Git Diff & Undo | Tasks | Wiki & Scan) */}
        {mainTab === "workspace" && (
          <div className="pane-scroll">
            <div className="subtab-bar">
              <button
                className={`subtab-btn ${workspaceSub === "git" ? "active" : ""}`}
                onClick={() => setWorkspaceSub("git")}
              >
                Git Diff &amp; Undo ({snapshots.length})
              </button>
              <button
                className={`subtab-btn ${workspaceSub === "tasks" ? "active" : ""}`}
                onClick={() => setWorkspaceSub("tasks")}
              >
                Tasks Kanban ({tasks.length})
              </button>
              <button
                className={`subtab-btn ${workspaceSub === "wiki" ? "active" : ""}`}
                onClick={() => setWorkspaceSub("wiki")}
              >
                Wiki &amp; Security Scan
              </button>
            </div>

            {workspaceSub === "git" && (
              <>
                <div className="panel-card">
                  <div className="section-row">
                    <h3>Recent Agent File Changes (One-Click Undo / Recovery)</h3>
                    <button
                      className="btn-secondary"
                      onClick={async () => setSnapshots(await fetchSnapshots())}
                    >
                      ↻ Refresh
                    </button>
                  </div>
                  {snapshots.length === 0 ? (
                    <div className="muted small">
                      No file edits captured yet. Every agent file write/edit automatically saves a
                      recovery snapshot here.
                    </div>
                  ) : (
                    snapshots.map((s) => (
                      <div key={s.id} className="section-row finding-row">
                        <div>
                          <span className="mono bold">{s.path}</span>{" "}
                          <span className="pill">{s.existed ? "modified" : "created"}</span>
                        </div>
                        <button
                          className="btn-danger small"
                          onClick={() => handleUndoSnapshot(s.id)}
                        >
                          ↩ Undo Change
                        </button>
                      </div>
                    ))
                  )}
                </div>

                <div className="panel-card">
                  <div className="section-row">
                    <h3>Git Status &amp; Unified Diff</h3>
                    <button
                      className="btn-secondary"
                      onClick={async () => {
                        try {
                          setGitDiff(await fetchGitDiff());
                        } catch (e) {
                          showError(e);
                        }
                      }}
                    >
                      ↻ Refresh Git
                    </button>
                  </div>
                  {!gitDiff.ok ? (
                    <pre className="code-pre">
                      Git error: {gitDiff.error || "Unable to inspect repository"}
                    </pre>
                  ) : (
                    <>
                      <pre className="code-pre">{gitDiff.status || "Clean working tree"}</pre>
                      {gitDiff.diff && <pre className="code-pre">{gitDiff.diff}</pre>}
                    </>
                  )}
                </div>
              </>
            )}

            {workspaceSub === "tasks" && (
              <>
                <div className="panel-card">
                  <h3>New Quest Task</h3>
                  <div className="row-gap">
                    <input
                      className="input"
                      placeholder="Task title..."
                      value={newTaskTitle}
                      onChange={(e) => setNewTaskTitle(e.target.value)}
                    />
                    <input
                      className="input"
                      placeholder="Description..."
                      value={newTaskDesc}
                      onChange={(e) => setNewTaskDesc(e.target.value)}
                    />
                    <button
                      className="btn-primary"
                      onClick={async () => {
                        if (!newTaskTitle.trim()) return;
                        try {
                          await createTask(newTaskTitle, newTaskDesc);
                          setNewTaskTitle("");
                          setNewTaskDesc("");
                          setTasks(await fetchTasks());
                          setFeedback({ kind: "success", label: "Task created" });
                        } catch (e) {
                          showError(e);
                        }
                      }}
                    >
                      Add Task
                    </button>
                  </div>
                </div>

                <div className="kanban-grid">
                  {(["backlog", "in_progress", "review", "done"] as TaskStatus[]).map((col) => (
                    <div key={col} className="kanban-col">
                      <h4>{col.replace("_", " ").toUpperCase()}</h4>
                      {tasks
                        .filter((t) => t.status === col)
                        .map((t) => (
                          <div key={t.id} className="kanban-card">
                            <div className="bold">{t.title}</div>
                            <div className="small muted">{t.description}</div>
                            <select
                              className="input small"
                              value={t.status}
                              onChange={async (e) => {
                                try {
                                  await updateTaskStatus(t.id, e.target.value as TaskStatus);
                                  setTasks(await fetchTasks());
                                } catch (err) {
                                  showError(err);
                                }
                              }}
                            >
                              <option value="backlog">Backlog</option>
                              <option value="in_progress">In Progress</option>
                              <option value="review">Review</option>
                              <option value="done">Done</option>
                            </select>
                          </div>
                        ))}
                    </div>
                  ))}
                </div>
              </>
            )}

            {workspaceSub === "wiki" && (
              <>
                <div className="row-gap">
                  <button
                    className="btn-primary"
                    onClick={async () => {
                      setFeedback({ kind: "loading", label: "Generating Repo Wiki..." });
                      try {
                        setWikiReport(await fetchRepoWiki());
                        setFeedback({ kind: "success", label: "Repo Wiki generated" });
                      } catch (e) {
                        showError(e);
                      }
                    }}
                  >
                    Generate Repo Wiki
                  </button>
                  <button
                    className="btn-secondary"
                    onClick={async () => {
                      setFeedback({ kind: "loading", label: "Running static security scan..." });
                      try {
                        const res = await fetchSecurityScan();
                        setSecFindings(res);
                        setFeedback({
                          kind: "success",
                          label: `Security scan complete (${res.length} findings)`,
                        });
                      } catch (e) {
                        showError(e);
                      }
                    }}
                  >
                    Run Static Security Scan
                  </button>
                </div>
                {wikiReport && (
                  <div className="panel-card">
                    <h3>Repo Wiki ({wikiReport.total_files} files)</h3>
                    <pre className="code-pre">{wikiReport.markdown}</pre>
                  </div>
                )}
                <div className="panel-card">
                  <h3>Security Scan Findings ({secFindings.length})</h3>
                  {secFindings.length === 0 ? (
                    <div className="muted small">
                      No findings yet (click Run Static Security Scan).
                    </div>
                  ) : (
                    secFindings.map((f, i) => (
                      <div key={i} className="finding-row">
                        <span className="badge warn">{f.severity}</span>{" "}
                        <span className="mono">
                          {f.file}:{f.line}
                        </span>{" "}
                        — <strong>{f.rule}</strong>
                        <pre className="mono small muted">{f.snippet}</pre>
                      </div>
                    ))
                  )}
                </div>
              </>
            )}
          </div>
        )}

        {/* TAB 3: TOOLS (Forge & /goal | Memory | Canvas) */}
        {mainTab === "tools" && (
          <div className="pane-scroll">
            <div className="subtab-bar">
              <button
                className={`subtab-btn ${toolsSub === "forge" ? "active" : ""}`}
                onClick={() => setToolsSub("forge")}
              >
                Forge &amp; /goal
              </button>
              <button
                className={`subtab-btn ${toolsSub === "memory" ? "active" : ""}`}
                onClick={() => setToolsSub("memory")}
              >
                Memory
              </button>
              <button
                className={`subtab-btn ${toolsSub === "canvas" ? "active" : ""}`}
                onClick={() => setToolsSub("canvas")}
              >
                Canvas Export
              </button>
            </div>

            {toolsSub === "forge" && (
              <>
                <div className="panel-card">
                  <h3>Autonomous Goal Lifecycle &amp; Isolated Git Worktree</h3>
                  <div className="row-gap">
                    <input
                      className="input"
                      placeholder="Goal description (plan → edit → verify → repair)..."
                      value={goalPrompt}
                      onChange={(e) => setGoalPrompt(e.target.value)}
                    />
                    <input
                      className="input mono"
                      style={{ maxWidth: 200 }}
                      value={goalVerifier}
                      onChange={(e) => setGoalVerifier(e.target.value)}
                      placeholder="cargo test"
                    />
                    <label className="small" style={{ display: "flex", gap: 4, alignItems: "center", whiteSpace: "nowrap" }}>
                      <input
                        type="checkbox"
                        checked={useWorktree}
                        onChange={(e) => setUseWorktree(e.target.checked)}
                      />
                      Isolated Worktree
                    </label>
                    <button
                      className="btn-primary"
                      disabled={busy || !goalPrompt.trim()}
                      onClick={async () => {
                        setBusy(true);
                        setFeedback({
                          kind: "loading",
                          label: `Running autonomous goal (${goalVerifier})...`,
                        });
                        try {
                          const run = await startGoalRun({
                            goal: goalPrompt,
                            verifier_command: goalVerifier,
                            max_attempts: 3,
                            model: config?.model,
                            use_worktree: useWorktree,
                          });
                          setGoalRuns(await fetchGoalRuns());
                          setFeedback({
                            kind: run.checklist.verifier_passed ? "success" : "error",
                            label: run.final_report || `Phase: ${run.phase}`,
                          });
                        } catch (e) {
                          showError(e);
                        } finally {
                          setBusy(false);
                        }
                      }}
                    >
                      Start Goal
                    </button>
                  </div>

                  {goalRuns.map((run) => (
                    <div key={run.id} className="finding-row">
                      <div className="section-row">
                        <div>
                          <span className="bold">{run.goal}</span>{" "}
                          <span className="pill">{run.phase}</span>{" "}
                          <span className="pill">
                            {run.current_attempt}/{run.max_attempts}
                          </span>
                          {run.worktree && (
                            <span className="pill mono">{run.worktree.branch}</span>
                          )}
                        </div>
                        <div className="btn-group">
                          <span className={`pill ${run.checklist.verifier_passed ? "pill-ok" : "pill-err"}`}>
                            Test: {run.checklist.verifier_passed ? "PASS" : "FAIL"}
                          </span>
                          <span className="pill">Diff: {run.checklist.has_diff ? "Yes" : "No"}</span>
                          <span className={`pill ${run.checklist.user_approved ? "pill-ok" : ""}`}>
                            Approved: {run.checklist.user_approved ? "Yes" : "No"}
                          </span>
                        </div>
                      </div>
                      {run.final_report && (
                        <div className="small muted" style={{ marginTop: 4 }}>
                          {run.final_report}
                        </div>
                      )}
                      <div className="row-gap" style={{ marginTop: 6 }}>
                        {(run.phase === "paused" || run.phase === "failed") && (
                          <button
                            className="btn-secondary small"
                            disabled={busy}
                            onClick={async () => {
                              setBusy(true);
                              setFeedback({ kind: "loading", label: `Resuming ${run.id}...` });
                              try {
                                await resumeGoalRun(run.id, config?.model);
                                setGoalRuns(await fetchGoalRuns());
                                setFeedback({ kind: "success", label: `Resumed ${run.id}` });
                              } catch (e) {
                                showError(e);
                              } finally {
                                setBusy(false);
                              }
                            }}
                          >
                            ▶ Resume
                          </button>
                        )}
                        {!run.checklist.user_approved && (
                          <button
                            className="btn-secondary small"
                            onClick={async () => {
                              try {
                                await approveGoalRun(run.id);
                                setGoalRuns(await fetchGoalRuns());
                                setFeedback({ kind: "success", label: `Approved ${run.id}` });
                              } catch (e) {
                                showError(e);
                              }
                            }}
                          >
                            ✓ Approve
                          </button>
                        )}
                        {run.worktree && (
                          <>
                            <button
                              className="btn-secondary small"
                              onClick={async () => {
                                try {
                                  const d = await fetchGoalRunDiff(run.id);
                                  setWorktreeDiffPreview(
                                    `# Worktree ${d.branch}\n${d.status}\n\n${d.diff || "(no diff)"}`
                                  );
                                } catch (e) {
                                  showError(e);
                                }
                              }}
                            >
                              Diff
                            </button>
                            <button
                              className="btn-primary small"
                              disabled={!run.checklist.ready_to_merge}
                              onClick={async () => {
                                try {
                                  const msg = await mergeGoalRunWorktree(run.id);
                                  setGoalRuns(await fetchGoalRuns());
                                  setGitDiff(await fetchGitDiff());
                                  setFeedback({ kind: "success", label: msg });
                                } catch (e) {
                                  showError(e);
                                }
                              }}
                            >
                              Merge to Main
                            </button>
                            <button
                              className="btn-danger small"
                              onClick={async () => {
                                try {
                                  await discardGoalRunWorktree(run.id);
                                  setGoalRuns(await fetchGoalRuns());
                                  setFeedback({ kind: "success", label: "Discarded worktree" });
                                } catch (e) {
                                  showError(e);
                                }
                              }}
                            >
                              Discard
                            </button>
                          </>
                        )}
                      </div>
                    </div>
                  ))}
                  {worktreeDiffPreview && (
                    <pre className="code-pre">{worktreeDiffPreview}</pre>
                  )}
                </div>

                <div className="panel-card">
                  <h3>Forge Parallel SubAgents</h3>
                  <div className="two-col">
                    <textarea
                      className="textarea"
                      rows={2}
                      value={forgePromptA}
                      onChange={(e) => setForgePromptA(e.target.value)}
                    />
                    <textarea
                      className="textarea"
                      rows={2}
                      value={forgePromptB}
                      onChange={(e) => setForgePromptB(e.target.value)}
                    />
                  </div>
                  <button
                    className="btn-primary"
                    disabled={busy}
                    onClick={async () => {
                      const ctrl = new AbortController();
                      activeAbortRef.current = ctrl;
                      setBusy(true);
                      setFeedback({
                        kind: "loading",
                        label: `Running parallel SubAgents on ${config?.model ?? "model"}...`,
                        cancellable: true,
                      });
                      try {
                        const res = await runForge(
                          [
                            { worker: "architect", prompt: forgePromptA },
                            { worker: "verifier", prompt: forgePromptB },
                          ],
                          config?.model,
                          ctrl.signal
                        );
                        setForgeResults(res);
                        setFeedback({ kind: "success", label: `Forge finished (${res.length} workers)` });
                      } catch (e) {
                        if (e instanceof DOMException && e.name === "AbortError") {
                          setFeedback({ kind: "cancelled", label: "Forge run cancelled" });
                        } else {
                          showError(e);
                        }
                      } finally {
                        activeAbortRef.current = null;
                        setBusy(false);
                      }
                    }}
                  >
                    Launch Parallel Workers
                  </button>
                  {forgeResults.map((r, i) => (
                    <div key={i} className="msg">
                      <div className="msg-role">
                        SubAgent: {r.worker} ({r.ok ? "ok" : "error"})
                      </div>
                      <div className="msg-content">{r.output}</div>
                    </div>
                  ))}
                </div>
              </>
            )}

            {toolsSub === "memory" && (
              <>
                <div className="panel-card">
                  <h3>Add Persistent Memory Note (Secret-Redacted)</h3>
                  <div className="row-gap">
                    <select
                      className="input"
                      style={{ maxWidth: 160 }}
                      value={memoryScope}
                      onChange={(e) => setMemoryScope(e.target.value as "project" | "global")}
                    >
                      <option value="project">Project Memory</option>
                      <option value="global">Global Memory</option>
                    </select>
                    <input
                      className="input"
                      placeholder="e.g. Always run cargo clippy before commit..."
                      value={memoryNote}
                      onChange={(e) => setMemoryNote(e.target.value)}
                    />
                    <button
                      className="btn-primary"
                      onClick={async () => {
                        if (!memoryNote.trim()) return;
                        try {
                          await appendMemory(memoryScope, memoryNote);
                          setMemoryNote("");
                          setMemory(await fetchMemory());
                          setFeedback({ kind: "success", label: "Memory note saved" });
                        } catch (e) {
                          showError(e);
                        }
                      }}
                    >
                      Save Note
                    </button>
                  </div>
                </div>
                <div className="two-col">
                  <div className="panel-card">
                    <h3>Project Memory (.ai-studio/memory.md)</h3>
                    <pre className="code-pre">{memory.project || "(empty)"}</pre>
                  </div>
                  <div className="panel-card">
                    <h3>Global Memory</h3>
                    <pre className="code-pre">{memory.global || "(empty)"}</pre>
                  </div>
                </div>
              </>
            )}

            {toolsSub === "canvas" && (
              <div className="panel-card">
                <h3>Markdown Canvas &amp; XSS-Escaped Static HTML Export</h3>
                <div className="row-gap">
                  <input
                    className="input"
                    value={canvasTitle}
                    onChange={(e) => setCanvasTitle(e.target.value)}
                  />
                  <button
                    className="btn-primary"
                    onClick={async () => {
                      try {
                        const out = await exportCanvas(canvasTitle, canvasMd);
                        setCanvasHtml(out.html);
                        setFeedback({ kind: "success", label: `Generated ${out.slides.length} slides` });
                      } catch (e) {
                        showError(e);
                      }
                    }}
                  >
                    Generate HTML Deck
                  </button>
                </div>
                <textarea
                  className="textarea mono"
                  rows={8}
                  value={canvasMd}
                  onChange={(e) => setCanvasMd(e.target.value)}
                />
                {canvasHtml && <pre className="code-pre">{canvasHtml}</pre>}
              </div>
            )}
          </div>
        )}

        {/* TAB 4: SETTINGS (Provider & Models | HF & GGUF | LAN Bridge) */}
        {mainTab === "settings" && (
          <div className="pane-scroll">
            <div className="section-row">
              <div className="subtab-bar">
                <button
                  className={`subtab-btn ${settingsSub === "provider" ? "active" : ""}`}
                  onClick={() => setSettingsSub("provider")}
                >
                  Provider &amp; Models
                </button>
                <button
                  className={`subtab-btn ${settingsSub === "models" ? "active" : ""}`}
                  onClick={() => setSettingsSub("models")}
                >
                  HuggingFace &amp; GGUF
                </button>
                <button
                  className={`subtab-btn ${settingsSub === "lan" ? "active" : ""}`}
                  onClick={() => setSettingsSub("lan")}
                >
                  LAN Bridge
                </button>
              </div>
              <button className="btn-secondary" onClick={() => setShowOnboarding(true)}>
                ✦ Open Setup Wizard
              </button>
            </div>

            {settingsSub === "provider" && (
              <div className="panel-card">
                <h3>Provider Connection &amp; Active Model</h3>
                <label className="label">Provider</label>
                <select
                  className="input"
                  value={config?.provider ?? "ollama"}
                  onChange={(e) => handleUpdateProvider(e.target.value as ProviderKind)}
                >
                  <option value="ollama">Ollama (Local)</option>
                  <option value="open_ai_compat">OpenAI-Compatible (Qwen/DeepSeek/vLLM)</option>
                  <option value="gemini">Google Gemini API</option>
                  <option value="gguf">Local GGUF (llama-server)</option>
                </select>

                {(config?.provider === "ollama" || config?.provider === "open_ai_compat") && (
                  <>
                    <label className="label">Endpoint Base URL</label>
                    <input
                      className="input mono"
                      value={baseUrlDraft}
                      onChange={(e) => setBaseUrlDraft(e.target.value)}
                      placeholder="http://127.0.0.1:11434"
                    />
                  </>
                )}

                {(config?.provider === "gemini" || config?.provider === "open_ai_compat") && (
                  <>
                    <label className="label">API Key (stored 0600 locally)</label>
                    <input
                      className="input mono"
                      type="password"
                      placeholder="Paste key to update..."
                      value={apiKeyDraft}
                      onChange={(e) => setApiKeyDraft(e.target.value)}
                    />
                  </>
                )}

                {config?.provider === "gguf" && (
                  <>
                    <label className="label">Local GGUF Model File</label>
                    <div className="row-gap">
                      <input
                        className="input mono"
                        value={ggufPath}
                        onChange={(e) => setGgufPath(e.target.value)}
                        placeholder="/path/to/model.gguf"
                      />
                      <button className="btn-secondary" onClick={handleBrowseGgufFile}>
                        📄 Browse .gguf
                      </button>
                      <button className="btn-secondary" onClick={handleBrowseGgufFolder}>
                        📂 Open Folder
                      </button>
                    </div>
                  </>
                )}

                <label className="label">Active Model</label>
                {models.length > 0 && (
                  <select
                    className="input mono"
                    value={models.includes(config?.model ?? "") ? config?.model : ""}
                    onChange={(e) => {
                      if (e.target.value) void handleSelectModel(e.target.value);
                    }}
                  >
                    <option value="">-- Pick detected model --</option>
                    {models.map((m) => (
                      <option key={m} value={m}>
                        {m}
                      </option>
                    ))}
                  </select>
                )}
                <input
                  className="input mono"
                  value={config?.model ?? ""}
                  onChange={(e) => config && setConfig({ ...config, model: e.target.value })}
                  onBlur={(e) => void handleSelectModel(e.target.value)}
                />

                <div className="row-gap">
                  <button className="btn-primary" onClick={handleSaveProviderSettings}>
                    Save &amp; Test Connection
                  </button>
                  <button className="btn-secondary" onClick={handleTestProvider}>
                    ↻ Test Connection
                  </button>
                </div>

                {providerHealth && !providerHealth.ok && providerHealth.guidance && (
                  <div className="guidance-box">
                    <strong>How to fix ({providerHealth.provider}):</strong> {providerHealth.guidance}
                  </div>
                )}
              </div>
            )}

            {settingsSub === "models" && (
              <>
                <div className="panel-card">
                  <h3>HuggingFace GGUF &amp; Safetensors Downloader</h3>
                  <div className="row-gap">
                    <input
                      className="input mono"
                      value={hfRepo}
                      onChange={(e) => setHfRepo(e.target.value)}
                      placeholder="org/repo"
                    />
                    <button
                      className="btn-primary"
                      onClick={async () => {
                        setFeedback({ kind: "loading", label: `Listing ${hfRepo}...` });
                        try {
                          const files = await fetchHfFiles(hfRepo);
                          setHfFiles(files);
                          setFeedback({ kind: "success", label: `Found ${files.length} model files` });
                        } catch (e) {
                          showError(e);
                        }
                      }}
                    >
                      List Model Files
                    </button>
                  </div>
                  <div className="list">
                    {hfFiles.map((f) => (
                      <div key={f.filename} className="section-row finding-row">
                        <span className="mono small">{f.filename}</span>
                        <button
                          className="btn-secondary"
                          onClick={async () => {
                            setFeedback({ kind: "loading", label: `Downloading ${f.filename}...` });
                            try {
                              const saved = await downloadHfModel(hfRepo, f.filename);
                              setGgufPath(saved);
                              setFeedback({ kind: "success", label: `Downloaded to ${saved}` });
                            } catch (e) {
                              showError(e);
                            }
                          }}
                        >
                          Download
                        </button>
                      </div>
                    ))}
                  </div>
                </div>

                <div className="panel-card">
                  <h3>Local GGUF (llama-server) Launcher</h3>
                  <div className="row-gap">
                    <input
                      className="input mono"
                      value={ggufPath}
                      onChange={(e) => setGgufPath(e.target.value)}
                      placeholder="/path/to/model.gguf"
                    />
                    <button className="btn-secondary" onClick={handleBrowseGgufFile}>
                      📄 Choose .gguf
                    </button>
                    <button className="btn-secondary" onClick={handleBrowseGgufFolder}>
                      📂 Open Folder
                    </button>
                  </div>

                  <div className="row-gap">
                    <input
                      className="input mono"
                      value={ggufFolder}
                      onChange={(e) => setGgufFolder(e.target.value)}
                      placeholder="Folder to scan for .gguf files (default: ~/.local/share/ai-studio-v2/models)"
                    />
                    <button className="btn-secondary" onClick={handleScanGgufFolder}>
                      Scan Folder
                    </button>
                  </div>

                  {localGgufFiles.length > 0 && (
                    <div className="list" style={{ maxHeight: 180 }}>
                      {localGgufFiles.map((f) => (
                        <button
                          key={f.path}
                          className={`list-item mono ${ggufPath === f.path ? "active" : ""}`}
                          onClick={() => void handleSelectLocalGguf(f.path)}
                          title={f.path}
                        >
                          <span className="truncate">🧠 {f.filename}</span>
                          <span className="pill">{formatBytes(f.size_bytes)}</span>
                        </button>
                      ))}
                    </div>
                  )}

                  <div className="row-gap">
                    <button
                      className="btn-primary"
                      disabled={!ggufPath.trim()}
                      onClick={async () => {
                        setFeedback({ kind: "loading", label: "Starting llama-server..." });
                        try {
                          await saveConfig({ gguf_model_path: ggufPath.trim() });
                          const url = await startGgufServer(ggufPath.trim());
                          setFeedback({ kind: "success", label: `GGUF server ready at ${url}` });
                        } catch (e) {
                          showError(e);
                        }
                      }}
                    >
                      Start GGUF Server
                    </button>
                    <button
                      className="btn-danger"
                      onClick={async () => {
                        try {
                          await stopGgufServer();
                          setFeedback({ kind: "success", label: "Stopped GGUF llama-server" });
                        } catch (e) {
                          showError(e);
                        }
                      }}
                    >
                      Stop
                    </button>
                  </div>
                </div>
              </>
            )}

            {settingsSub === "lan" && (
              <div className="panel-card">
                <h3>LAN OpenAI-Compatible Bridge</h3>
                <div className="mono">
                  {config?.lan_server.enabled
                    ? `http://${config.lan_server.host}:${config.lan_server.port}/v1`
                    : "Disabled"}
                </div>
                <p className="muted small">
                  Share your local model over LAN securely. Non-loopback binds (e.g.{" "}
                  <code>0.0.0.0</code>) require a Bearer API key.
                </p>
              </div>
            )}
          </div>
        )}
      </main>

      {/* First-Run Provider Onboarding Modal */}
      {showOnboarding && (
        <div className="modal-backdrop">
          <div className="modal-card">
            <div className="section-row">
              <h2>Welcome to AI Studio v2 — Quick Provider Setup</h2>
              <button className="btn-ghost" onClick={finishOnboarding}>
                Skip ✕
              </button>
            </div>
            <p className="muted small">
              Choose your AI model provider, test the connection, and pick your default model.
            </p>

            <label className="label">1. Select Provider</label>
            <select
              className="input"
              value={config?.provider ?? "ollama"}
              onChange={(e) => handleUpdateProvider(e.target.value as ProviderKind)}
            >
              <option value="ollama">Ollama (Local — recommended)</option>
              <option value="open_ai_compat">OpenAI-Compatible (Qwen / DeepSeek / vLLM)</option>
              <option value="gemini">Google Gemini API</option>
              <option value="gguf">Local GGUF (llama-server)</option>
            </select>

            {(config?.provider === "ollama" || config?.provider === "open_ai_compat") && (
              <>
                <label className="label">Endpoint URL</label>
                <input
                  className="input mono"
                  value={baseUrlDraft}
                  onChange={(e) => setBaseUrlDraft(e.target.value)}
                />
              </>
            )}

            {(config?.provider === "gemini" || config?.provider === "open_ai_compat") && (
              <>
                <label className="label">API Key</label>
                <input
                  className="input mono"
                  type="password"
                  placeholder="Paste API key..."
                  value={apiKeyDraft}
                  onChange={(e) => setApiKeyDraft(e.target.value)}
                />
              </>
            )}

            <div className="row-gap">
              <button className="btn-secondary" onClick={handleSaveProviderSettings}>
                2. Save &amp; Test Connection
              </button>
              {providerHealth && (
                <span className={`pill ${providerHealth.ok ? "pill-ok" : "pill-err"}`}>
                  {providerHealth.ok
                    ? `✓ Connected (${providerHealth.latency_ms}ms · ${providerHealth.models.length} models)`
                    : "✗ Unreachable"}
                </span>
              )}
            </div>

            {providerHealth && !providerHealth.ok && (
              <div className="guidance-box">
                <div>{providerHealth.error}</div>
                {providerHealth.guidance && (
                  <div className="small" style={{ marginTop: 6 }}>
                    <strong>Next step:</strong> {providerHealth.guidance}
                  </div>
                )}
              </div>
            )}

            <label className="label">3. Choose Model</label>
            {models.length > 0 ? (
              <select
                className="input mono"
                value={models.includes(config?.model ?? "") ? config?.model : models[0]}
                onChange={(e) => void handleSelectModel(e.target.value)}
              >
                {models.map((m) => (
                  <option key={m} value={m}>
                    {m}
                  </option>
                ))}
              </select>
            ) : (
              <input
                className="input mono"
                value={config?.model ?? ""}
                onChange={(e) => config && setConfig({ ...config, model: e.target.value })}
                onBlur={(e) => void handleSelectModel(e.target.value)}
              />
            )}

            <div className="section-row" style={{ marginTop: 8 }}>
              <span className="muted small">You can re-open this wizard anytime in Settings.</span>
              <button className="btn-primary" onClick={finishOnboarding}>
                Start Coding →
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
