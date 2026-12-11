use crate::state::AppState;
use ai_studio_core::canvas::{export_static_html, parse_slides};
use ai_studio_core::config::ApprovalMode;
use ai_studio_core::knowledge::{generate_repo_wiki, scan_workspace_security};
use ai_studio_core::provider::gguf::GgufServerHandle;
use ai_studio_core::provider::hf::{download_hf_file, list_repo_model_files};
use ai_studio_core::tasks::TaskStatus;
use ai_studio_core::workflows::{run_forge_workers, run_verifiable_goal};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;

// ---------- Tasks (Quest Kanban) ----------

pub async fn list_tasks(
    State(state): State<AppState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match state.tasks.load_all() {
        Ok(tasks) => Ok(Json(json!({ "tasks": tasks }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

#[derive(Debug, Deserialize)]
pub struct CreateTaskReq {
    pub title: String,
    #[serde(default)]
    pub description: String,
}

pub async fn create_task(
    State(state): State<AppState>,
    Json(req): Json<CreateTaskReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if req.title.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Task title cannot be empty" })),
        ));
    }
    match state.tasks.create(req.title.trim(), req.description.trim()) {
        Ok(task) => Ok(Json(json!({ "task": task }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

#[derive(Debug, Deserialize)]
pub struct UpdateTaskStatusReq {
    pub status: TaskStatus,
}

pub async fn update_task_status(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateTaskStatusReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match state.tasks.update_status(&id, req.status) {
        Ok(Some(task)) => Ok(Json(json!({ "task": task }))),
        Ok(None) => Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("Task '{id}' not found") })),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

// ---------- Project & Global Memory ----------

pub async fn get_memory(State(state): State<AppState>) -> Json<Value> {
    let ws = state.config.read().await.workspace_dir.clone();
    Json(json!({
        "global": state.memory.read_global(),
        "project": state.memory.read_project(&ws)
    }))
}

#[derive(Debug, Deserialize)]
pub struct AppendMemoryReq {
    pub scope: String, // "global" | "project"
    pub note: String,
}

pub async fn append_memory(
    State(state): State<AppState>,
    Json(req): Json<AppendMemoryReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let ws = state.config.read().await.clone().workspace_dir;
    let res = match req.scope.as_str() {
        "global" => state.memory.append_global(&req.note),
        "project" => state.memory.append_project(&ws, &req.note),
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": format!("Invalid memory scope '{other}': expected 'global' or 'project'")
                })),
            ));
        }
    };
    match res {
        Ok(()) => Ok(Json(json!({ "ok": true }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

// ---------- Repo Wiki & Static Code Security Scan ----------

pub async fn repo_wiki(
    State(state): State<AppState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let ws = state.config.read().await.workspace_dir.clone();
    match generate_repo_wiki(&ws) {
        Ok(report) => Ok(Json(json!(report))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

pub async fn security_scan(
    State(state): State<AppState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let ws = state.config.read().await.workspace_dir.clone();
    match scan_workspace_security(&ws, 100) {
        Ok(findings) => Ok(Json(json!({ "findings": findings }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

// ---------- Canvas Slides & XSS-Escaped Static HTML Export ----------

#[derive(Debug, Deserialize)]
pub struct CanvasExportReq {
    pub title: String,
    pub markdown: String,
}

pub async fn canvas_export(Json(req): Json<CanvasExportReq>) -> Json<Value> {
    let slides = parse_slides(&req.markdown);
    let html = export_static_html(&req.title, &req.markdown);
    Json(json!({ "slides": slides, "html": html }))
}

// ---------- Verifiable /goal Loop & Forge Parallel SubAgents ----------

#[derive(Debug, Deserialize)]
pub struct GoalReq {
    pub goal: String,
    pub verifier_command: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default = "default_attempts")]
    pub max_attempts: usize,
}

fn default_attempts() -> usize {
    3
}

pub async fn run_goal(
    State(state): State<AppState>,
    Json(req): Json<GoalReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let cfg = state.config.read().await.clone();
    let provider = state.active_provider().await;
    let model = req
        .model
        .filter(|m| !m.trim().is_empty())
        .unwrap_or(cfg.model);
    match run_verifiable_goal(
        provider,
        model,
        cfg.workspace_dir,
        cfg.sandbox_mode,
        &state.sessions,
        &req.goal,
        &req.verifier_command,
        req.max_attempts.clamp(1, 6),
    )
    .await
    {
        Ok(report) => Ok(Json(json!(report))),
        Err(e) => Err((
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

#[derive(Debug, Deserialize)]
pub struct ForgeTaskSpec {
    pub worker: String,
    pub prompt: String,
}

#[derive(Debug, Deserialize)]
pub struct ForgeReq {
    pub tasks: Vec<ForgeTaskSpec>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub approval_mode: Option<ApprovalMode>,
}

pub async fn run_forge(State(state): State<AppState>, Json(req): Json<ForgeReq>) -> Json<Value> {
    let cfg = state.config.read().await.clone();
    let provider = state.active_provider().await;
    let model = req
        .model
        .filter(|m| !m.trim().is_empty())
        .unwrap_or(cfg.model);
    let pairs: Vec<(String, String)> = req
        .tasks
        .into_iter()
        .take(6)
        .map(|t| (t.worker, t.prompt))
        .collect();
    let results = run_forge_workers(
        provider,
        model,
        cfg.workspace_dir,
        cfg.sandbox_mode,
        state.sessions.clone(),
        pairs,
        req.approval_mode.unwrap_or(ApprovalMode::Plan),
    )
    .await;
    Json(json!({ "results": results }))
}

// ---------- HuggingFace GGUF / Safetensors Downloader ----------

#[derive(Debug, Deserialize)]
pub struct HfListQuery {
    pub repo: String,
}

pub async fn hf_list_files(
    Query(q): Query<HfListQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let token = std::env::var("HF_TOKEN").ok();
    match list_repo_model_files("https://huggingface.co", &q.repo, token.as_deref()).await {
        Ok(files) => Ok(Json(json!({ "repo": q.repo, "files": files }))),
        Err(e) => Err((
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

#[derive(Debug, Deserialize)]
pub struct HfDownloadReq {
    pub repo: String,
    pub filename: String,
    #[serde(default)]
    pub dest_dir: Option<String>,
}

pub async fn hf_download(
    Json(req): Json<HfDownloadReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let token = std::env::var("HF_TOKEN").ok();
    let dest = req
        .dest_dir
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| ai_studio_core::config::AppConfig::default_data_dir().join("models"));
    match download_hf_file(
        "https://huggingface.co",
        &req.repo,
        &req.filename,
        &dest,
        token.as_deref(),
    )
    .await
    {
        Ok(saved_path) => Ok(Json(json!({
            "ok": true,
            "path": saved_path.display().to_string()
        }))),
        Err(e) => Err((
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

// ---------- Local GGUF (llama-server) Launcher Controls ----------

#[derive(Debug, Deserialize)]
pub struct GgufStartReq {
    pub model_path: String,
    #[serde(default)]
    pub server_bin: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
}

pub async fn gguf_start(
    State(state): State<AppState>,
    Json(req): Json<GgufStartReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let (default_bin, default_port) = {
        let cfg = state.config.read().await;
        (cfg.gguf_server_bin.clone(), cfg.gguf_port)
    };
    let bin = req.server_bin.unwrap_or(default_bin);
    let port = req.port.unwrap_or(default_port);

    let handle = GgufServerHandle::spawn(&bin, std::path::Path::new(&req.model_path), port)
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": e.to_string() })),
            )
        })?;

    if let Err(e) = handle.wait_until_ready(Duration::from_secs(15)).await {
        return Err((
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": e.to_string() })),
        ));
    }

    let url = handle.base_url();
    let mut guard = state.gguf_handle.lock().await;
    *guard = Some(handle);
    Ok(Json(json!({ "ok": true, "base_url": url })))
}

pub async fn gguf_stop(
    State(state): State<AppState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mut guard = state.gguf_handle.lock().await;
    if let Some(mut handle) = guard.take() {
        handle.stop();
        return Ok(Json(json!({ "ok": true, "stopped": true })));
    }
    Err((
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "No running GGUF server process found" })),
    ))
}

#[derive(Debug, serde::Serialize)]
pub struct LocalGgufFile {
    pub path: String,
    pub filename: String,
    pub size_bytes: u64,
}

pub fn scan_gguf_dir(dir: &std::path::Path) -> Result<Vec<LocalGgufFile>, String> {
    if !dir.exists() || !dir.is_dir() {
        return Err(format!("Directory does not exist: {}", dir.display()));
    }
    let mut out = Vec::new();
    walk_gguf(dir, 0, &mut out);
    out.sort_by(|a, b| a.filename.cmp(&b.filename));
    Ok(out)
}

fn walk_gguf(dir: &std::path::Path, depth: usize, out: &mut Vec<LocalGgufFile>) {
    if depth > 4 || out.len() >= 200 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= 200 {
            break;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_gguf(&path, depth + 1, out);
        } else if meta.is_file() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.to_ascii_lowercase().ends_with(".gguf") {
                out.push(LocalGgufFile {
                    path: path.display().to_string(),
                    filename: name,
                    size_bytes: meta.len(),
                });
            }
        }
    }
}

async fn run_native_picker(directory_mode: bool) -> Result<Option<String>, String> {
    let start_dir = ai_studio_core::config::AppConfig::default_data_dir().join("models");
    let _ = std::fs::create_dir_all(&start_dir);
    let start_str = format!("{}/", start_dir.display());

    // Try zenity first, then kdialog.
    let candidates: Vec<(&str, Vec<String>)> = if directory_mode {
        vec![
            (
                "zenity",
                vec![
                    "--file-selection".into(),
                    "--directory".into(),
                    "--title=Select Folder Containing GGUF Models".into(),
                    format!("--filename={start_str}"),
                ],
            ),
            (
                "kdialog",
                vec![
                    "--getexistingdirectory".into(),
                    start_dir.display().to_string(),
                ],
            ),
        ]
    } else {
        vec![
            (
                "zenity",
                vec![
                    "--file-selection".into(),
                    "--title=Choose GGUF Model File".into(),
                    "--file-filter=GGUF Models (*.gguf) | *.gguf *.GGUF".into(),
                    "--file-filter=All files | *".into(),
                    format!("--filename={start_str}"),
                ],
            ),
            (
                "kdialog",
                vec![
                    "--getopenfilename".into(),
                    start_dir.display().to_string(),
                    "*.gguf|GGUF Models".into(),
                ],
            ),
        ]
    };

    for (bin, args) in candidates {
        match tokio::process::Command::new(bin).args(&args).output().await {
            Ok(out) => {
                if out.status.success() {
                    let selected = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    return Ok((!selected.is_empty()).then_some(selected));
                }
                // User cancelled dialog (exit code 1).
                return Ok(None);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("Failed to launch {bin}: {e}")),
        }
    }

    Err(
        "No native Linux file picker found (install `zenity` or `kdialog`, or paste a folder path and click Scan)."
            .into(),
    )
}

pub async fn gguf_browse_file(
    State(state): State<AppState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match run_native_picker(false).await {
        Ok(Some(path)) => {
            {
                let mut cfg = state.config.write().await;
                cfg.gguf_model_path = Some(path.clone());
                let _ = cfg.save_atomic(&state.config_path);
            }
            Ok(Json(
                json!({ "ok": true, "cancelled": false, "path": path }),
            ))
        }
        Ok(None) => Ok(Json(json!({ "ok": true, "cancelled": true, "path": null }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e })),
        )),
    }
}

pub async fn gguf_browse_folder() -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match run_native_picker(true).await {
        Ok(Some(dir)) => match scan_gguf_dir(std::path::Path::new(&dir)) {
            Ok(files) => Ok(Json(json!({
                "ok": true,
                "cancelled": false,
                "dir": dir,
                "files": files
            }))),
            Err(e) => Err((StatusCode::BAD_REQUEST, Json(json!({ "error": e })))),
        },
        Ok(None) => Ok(Json(json!({
            "ok": true,
            "cancelled": true,
            "dir": null,
            "files": []
        }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e })),
        )),
    }
}

#[derive(Debug, Deserialize)]
pub struct GgufScanQuery {
    pub dir: Option<String>,
}

pub async fn gguf_scan_folder(
    Query(q): Query<GgufScanQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let dir = q
        .dir
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| ai_studio_core::config::AppConfig::default_data_dir().join("models"));
    if !dir.exists() {
        let _ = std::fs::create_dir_all(&dir);
    }
    match scan_gguf_dir(&dir) {
        Ok(files) => Ok(Json(json!({
            "ok": true,
            "dir": dir.display().to_string(),
            "files": files
        }))),
        Err(e) => Err((StatusCode::BAD_REQUEST, Json(json!({ "error": e })))),
    }
}

// ---------- Persisted Resumable Goal Runs & Git Worktree Arena ----------

pub async fn list_goal_runs(
    State(state): State<AppState>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match state.goal_runs.load_all() {
        Ok(runs) => Ok(Json(json!({ "runs": runs }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

#[derive(Debug, Deserialize)]
pub struct StartGoalRunReq {
    pub goal: String,
    pub verifier_command: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default = "default_attempts")]
    pub max_attempts: usize,
    #[serde(default)]
    pub use_worktree: bool,
}

pub async fn start_goal_run(
    State(state): State<AppState>,
    Json(req): Json<StartGoalRunReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    use ai_studio_core::protocol::Message;
    use ai_studio_core::session::SessionStore;
    use ai_studio_core::workflows::{execute_goal_run, CompletionChecklist, GoalPhase, GoalRun};
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    if req.goal.trim().is_empty() || req.verifier_command.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "goal and verifier_command are required" })),
        ));
    }

    let cfg = state.config.read().await.clone();
    let provider = state.active_provider().await;
    let model = req
        .model
        .filter(|m| !m.trim().is_empty())
        .unwrap_or(cfg.model);
    let now = Message::now_ms();
    let id = format!("goal-{now}");
    let run = GoalRun {
        id: id.clone(),
        goal: req.goal.trim().to_string(),
        verifier_command: req.verifier_command.trim().to_string(),
        max_attempts: req.max_attempts.clamp(1, 6),
        current_attempt: 0,
        phase: GoalPhase::Planning,
        session_id: SessionStore::new_session_id(),
        workspace_dir: cfg.workspace_dir.clone(),
        worktree: None,
        attempts: Vec::new(),
        checklist: CompletionChecklist {
            verifier_passed: false,
            has_diff: false,
            user_approved: false,
            ready_to_merge: false,
        },
        final_report: String::new(),
        updated_at_ms: now,
    };

    let pause_flag = Arc::new(AtomicBool::new(false));
    {
        let mut flags = state.goal_pause_flags.lock().await;
        flags.insert(id.clone(), pause_flag.clone());
    }

    let res = execute_goal_run(
        provider,
        model,
        cfg.sandbox_mode,
        &state.sessions,
        &state.goal_runs,
        run,
        req.use_worktree,
        Some(pause_flag),
    )
    .await;

    {
        let mut flags = state.goal_pause_flags.lock().await;
        flags.remove(&id);
    }

    match res {
        Ok(completed) => Ok(Json(json!({ "run": completed }))),
        Err(e) => Err((
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

pub async fn pause_goal_run(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    use std::sync::atomic::Ordering;
    let flags = state.goal_pause_flags.lock().await;
    if let Some(flag) = flags.get(&id) {
        flag.store(true, Ordering::SeqCst);
        return Ok(Json(json!({ "ok": true, "id": id, "pausing": true })));
    }
    Err((
        StatusCode::NOT_FOUND,
        Json(json!({ "error": format!("Active goal run '{id}' not found") })),
    ))
}

#[derive(Debug, Deserialize, Default)]
pub struct ResumeGoalRunReq {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub extra_attempts: Option<usize>,
}

pub async fn resume_goal_run(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ResumeGoalRunReq>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    use ai_studio_core::workflows::execute_goal_run;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    let Some(mut run) = state.goal_runs.get(&id).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?
    else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("Goal run '{id}' not found") })),
        ));
    };

    if let Some(extra) = req.extra_attempts {
        run.max_attempts = (run.current_attempt + extra.clamp(1, 5)).min(10);
    } else if run.current_attempt >= run.max_attempts {
        run.max_attempts = (run.current_attempt + 2).min(10);
    }

    let cfg = state.config.read().await.clone();
    let provider = state.active_provider().await;
    let model = req
        .model
        .filter(|m| !m.trim().is_empty())
        .unwrap_or(cfg.model);
    let pause_flag = Arc::new(AtomicBool::new(false));
    {
        let mut flags = state.goal_pause_flags.lock().await;
        flags.insert(id.clone(), pause_flag.clone());
    }

    let res = execute_goal_run(
        provider,
        model,
        cfg.sandbox_mode,
        &state.sessions,
        &state.goal_runs,
        run,
        false,
        Some(pause_flag),
    )
    .await;

    {
        let mut flags = state.goal_pause_flags.lock().await;
        flags.remove(&id);
    }

    match res {
        Ok(updated) => Ok(Json(json!({ "run": updated }))),
        Err(e) => Err((
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

pub async fn approve_goal_run(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    match state.goal_runs.approve(&id) {
        Ok(Some(run)) => Ok(Json(json!({ "ok": true, "run": run }))),
        Ok(None) => Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("Goal run '{id}' not found") })),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

pub async fn goal_run_worktree_diff(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    use ai_studio_core::worktree::worktree_diff;
    let Some(run) = state.goal_runs.get(&id).ok().flatten() else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("Goal run '{id}' not found") })),
        ));
    };
    let Some(wt) = run.worktree else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Goal run does not have an isolated Git worktree" })),
        ));
    };
    match worktree_diff(&wt.path) {
        Ok((status, diff)) => Ok(Json(json!({
            "ok": true,
            "branch": wt.branch,
            "path": wt.path.display().to_string(),
            "status": status,
            "diff": diff
        }))),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

pub async fn merge_goal_run_worktree(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    use ai_studio_core::worktree::merge_worktree;
    let Some(mut run) = state.goal_runs.get(&id).ok().flatten() else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("Goal run '{id}' not found") })),
        ));
    };
    if !run.checklist.ready_to_merge {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "Run is not ready to merge: verifier must pass AND user must approve first."
            })),
        ));
    }
    let Some(wt) = run.worktree.clone() else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "No worktree attached to this goal run" })),
        ));
    };
    match merge_worktree(&run.workspace_dir, &wt) {
        Ok(msg) => {
            run.worktree = None;
            let _ = state.goal_runs.upsert(&run);
            Ok(Json(json!({ "ok": true, "message": msg })))
        }
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )),
    }
}

pub async fn discard_goal_run_worktree(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    use ai_studio_core::worktree::discard_worktree;
    let Some(mut run) = state.goal_runs.get(&id).ok().flatten() else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("Goal run '{id}' not found") })),
        ));
    };
    if let Some(wt) = run.worktree.take() {
        let _ = discard_worktree(&run.workspace_dir, &wt);
        let _ = state.goal_runs.upsert(&run);
    }
    Ok(Json(json!({ "ok": true })))
}

pub async fn list_project_skills(State(state): State<AppState>) -> Json<Value> {
    let ws = state.config.read().await.workspace_dir.clone();
    let skills = ai_studio_core::hooks::load_project_skills(&ws);
    Json(json!({ "skills": skills }))
}
