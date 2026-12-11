export type ProviderKind = "ollama" | "open_ai_compat" | "gemini" | "gguf";
export type ApprovalMode = "plan" | "ask" | "auto_edit" | "yolo";

export interface AppConfig {
  provider: ProviderKind;
  model: string;
  ollama_url: string;
  openai_base_url: string;
  openai_api_key?: string | null;
  gemini_base_url: string;
  gemini_api_key?: string | null;
  gguf_model_path?: string | null;
  workspace_dir: string;
  approval_mode: ApprovalMode;
  lan_server: {
    enabled: boolean;
    host: string;
    port: number;
    api_key?: string | null;
  };
}

export interface SessionSummary {
  session_id: string;
  title: string;
  message_count: number;
  updated_at_ms: number;
}

export interface ToolCall {
  id: string;
  name: string;
  arguments: Record<string, unknown>;
}

export interface DiffPreview {
  path: string;
  unified_diff: string;
  additions: number;
  deletions: number;
}

export interface PendingApproval {
  approval_id: string;
  tool_call: ToolCall;
  diff?: DiffPreview;
  risk: string;
}

export interface ChatMessage {
  role: "system" | "user" | "assistant" | "tool";
  content: string;
  thought?: string;
  tool_calls?: ToolCall[];
  tool_name?: string;
  diff?: DiffPreview;
  ok?: boolean;
}

export type AgentEvent =
  | { type: "turn_start"; turn: number }
  | { type: "thought_delta"; text: string }
  | { type: "text_delta"; text: string }
  | { type: "tool_requested"; call: ToolCall; diff?: DiffPreview }
  | { type: "approval_required"; pending: PendingApproval }
  | {
      type: "tool_completed";
      tool_call_id: string;
      tool_name: string;
      ok: boolean;
      output: string;
      diff?: DiffPreview;
    }
  | { type: "turn_complete"; turn: number; prompt_tokens: number; completion_tokens: number }
  | { type: "error"; message: string }
  | { type: "done"; session_id: string; final_text: string };

export type TaskStatus = "backlog" | "in_progress" | "review" | "done";

export interface TaskItem {
  id: string;
  title: string;
  description: string;
  status: TaskStatus;
}

export interface SecurityFinding {
  file: string;
  line: number;
  severity: string;
  rule: string;
  snippet: string;
}

export interface RepoWikiReport {
  workspace: string;
  total_files: number;
  languages: Array<[string, number]>;
  markdown: string;
}

export interface GoalReport {
  passed: boolean;
  attempts: Array<{
    attempt: number;
    verifier_exit_code: number;
    verifier_output: string;
    agent_summary: string;
  }>;
}

export interface ForgeWorkerResult {
  worker: string;
  prompt: string;
  ok: boolean;
  output: string;
}

export interface HfModelFile {
  filename: string;
  size_bytes?: number;
}

export interface FileSnapshot {
  id: string;
  path: string;
  existed: boolean;
  timestamp_ms: number;
}

export interface ProviderTestResult {
  ok: boolean;
  provider: ProviderKind;
  model: string;
  latency_ms: number;
  models: Array<{ id: string; provider: string }>;
  error?: string | null;
  guidance?: string | null;
}

export type TaskFeedbackState =
  | { kind: "idle" }
  | { kind: "loading"; label: string; cancellable?: boolean }
  | { kind: "success"; label: string }
  | { kind: "cancelled"; label: string }
  | { kind: "error"; label: string; guidance?: string | null };

export interface GoalRun {
  id: string;
  goal: string;
  verifier_command: string;
  max_attempts: number;
  current_attempt: number;
  phase: string;
  session_id: string;
  worktree?: {
    id: string;
    branch: string;
    path: string;
    base_branch: string;
  } | null;
  checklist: {
    verifier_passed: boolean;
    has_diff: boolean;
    user_approved: boolean;
    ready_to_merge: boolean;
  };
  final_report: string;
  updated_at_ms: number;
}
