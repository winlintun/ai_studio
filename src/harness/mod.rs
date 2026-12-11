//! Harness Kernel (v1.0 — Cordis / DeepSeek-Harness inspired plugin runtime).
//!
//! Provides reversible [`Fiber`] plugin scopes, typed [`ServiceRegistry`],
//! [`EventBus`], [`ToolRegistry`] catalog, and middleware [`ToolPipeline`].

pub mod hooks;
pub mod kernel;
pub mod lsp;
pub mod mcp;
pub mod pipeline;
pub mod seam;

pub use hooks::{HookEvent, HookMiddleware, HookRule, HookRunOutcome, HookRunner};
pub use kernel::{EventBus, Fiber, HarnessKernel, HarnessSnapshot, ServiceRegistry, ToolRegistry};
pub use lsp::{format_diagnostics, LspClient, LspDiagnostic, LspError};
pub use mcp::{McpClient, McpError, McpServerConfig, McpToolInfo};
pub use pipeline::{
    OutputCapMiddleware, PolicyMiddleware, SecretRedactionMiddleware, ToolCallContext,
    ToolMiddleware, ToolPipeline,
};
pub use seam::{BackendDescriptor, ModelBackendSeam};
