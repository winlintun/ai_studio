//! Built-in & Workspace Slash Skills Registry (v2.0 M3).
//!
//! Ships built-in coding skills (`/review`, `/bugfix`, `/test`, `/refactor`, `/plan`, `/learn`)
//! and discovers workspace-local skills from `<workspace>/.agents/skills/*/SKILL.md`
//! (symlink-safe).

use std::collections::BTreeMap;
use std::path::Path;

/// One invocable slash skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillSpec {
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub built_in: bool,
}

/// Registry of built-in and workspace-discovered slash skills.
#[derive(Debug, Clone, Default)]
pub struct SkillRegistry {
    skills: BTreeMap<String, SkillSpec>,
}

impl SkillRegistry {
    /// Create a registry pre-populated with built-in coding skills.
    pub fn with_builtins() -> Self {
        let mut reg = Self::default();
        for (name, desc, instr) in [
            (
                "review",
                "Review recent git changes for correctness, security, and edge cases.",
                "Inspect recent changes (git diff / modified files) and report concrete bugs, security issues, and missing tests with file paths.",
            ),
            (
                "bugfix",
                "Diagnose a bug, write a failing regression test first (TDD), then fix it.",
                "Reproduce the bug, write a failing test (RED), implement the minimal fix (GREEN), and run the full test suite.",
            ),
            (
                "test",
                "Add missing unit/integration tests and verify the suite passes.",
                "Identify untested paths for the target code, write focused in-process tests, and run the test suite until green.",
            ),
            (
                "refactor",
                "Simplify and deepen module structure while keeping behavior identical.",
                "Verify tests pass first, apply small targeted refactors that reduce complexity, and re-run tests + linter.",
            ),
            (
                "plan",
                "Produce a concise step-by-step implementation plan before editing files.",
                "Read the relevant files and output an ordered implementation plan with verification criteria without modifying files yet.",
            ),
            (
                "learn",
                "Distill a reusable rule or workflow note into persistent memory.",
                "Summarize the key lesson as concise `LESSON:` or `RULE:` bullets suitable for persistent project memory.",
            ),
        ] {
            reg.register(SkillSpec {
                name: name.into(),
                description: desc.into(),
                instructions: instr.into(),
                built_in: true,
            });
        }
        reg
    }

    pub fn register(&mut self, spec: SkillSpec) {
        self.skills.insert(spec.name.to_ascii_lowercase(), spec);
    }

    pub fn get(&self, name: &str) -> Option<&SkillSpec> {
        self.skills
            .get(&name.trim_start_matches('/').to_ascii_lowercase())
    }

    pub fn list(&self) -> Vec<&SkillSpec> {
        self.skills.values().collect()
    }

    /// Discover workspace skills from `<root>/.agents/skills/<dir>/SKILL.md` (symlink-safe).
    pub fn load_workspace_skills(&mut self, root: &Path) -> std::io::Result<usize> {
        use std::io::Read;
        let Ok(canon_root) = root.canonicalize() else {
            return Ok(0);
        };
        let skills_dir = canon_root.join(".agents").join("skills");
        if std::fs::symlink_metadata(&skills_dir)
            .map(|m| m.file_type().is_symlink() || !m.is_dir())
            .unwrap_or(true)
        {
            return Ok(0);
        }
        let mut loaded = 0usize;
        for entry in std::fs::read_dir(&skills_dir)? {
            let entry = entry?;
            let dir_path = entry.path();
            if std::fs::symlink_metadata(&dir_path)
                .map(|m| m.file_type().is_symlink() || !m.is_dir())
                .unwrap_or(true)
            {
                continue;
            }
            let skill_file = dir_path.join("SKILL.md");
            if std::fs::symlink_metadata(&skill_file)
                .map(|m| m.file_type().is_symlink() || !m.is_file())
                .unwrap_or(true)
            {
                continue;
            }
            let Ok(f) = std::fs::File::open(&skill_file) else {
                continue;
            };
            let mut raw = String::new();
            if f.take(32 * 1024).read_to_string(&mut raw).is_err() {
                continue;
            }
            let fallback_name = dir_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("skill")
                .to_string();
            let spec = parse_skill_md(&fallback_name, &raw);
            self.register(spec);
            loaded += 1;
        }
        Ok(loaded)
    }

    /// If `input` starts with `/<skill-name>`, expand it into `(skill_name, structured_prompt)`.
    pub fn expand_slash_command(&self, input: &str) -> Option<(String, String)> {
        let trimmed = input.trim();
        let rest = trimmed.strip_prefix('/')?;
        let mut parts = rest.splitn(2, char::is_whitespace);
        let cmd = parts.next()?.trim();
        let args = parts.next().map(str::trim).unwrap_or("");
        let spec = self.get(cmd)?;
        let prompt = if args.is_empty() {
            format!(
                "[Skill: /{} — {}]\n{}\n",
                spec.name, spec.description, spec.instructions
            )
        } else {
            format!(
                "[Skill: /{} — {}]\n{}\n\nUser request:\n{}",
                spec.name, spec.description, spec.instructions, args
            )
        };
        Some((spec.name.clone(), prompt))
    }
}

fn parse_skill_md(fallback_name: &str, raw: &str) -> SkillSpec {
    let mut name = fallback_name.to_string();
    let mut description = String::new();
    let mut body = raw.trim().to_string();

    if let Some(rest) = raw.strip_prefix("---\n") {
        if let Some(end) = rest.find("\n---") {
            let header = &rest[..end];
            for line in header.lines() {
                if let Some(v) = line.strip_prefix("name:") {
                    let t = v.trim().trim_matches('"');
                    if !t.is_empty() {
                        name = t.to_string();
                    }
                } else if let Some(v) = line.strip_prefix("description:") {
                    let t = v.trim().trim_matches('"').trim_start_matches(">-").trim();
                    if !t.is_empty() {
                        description = t.to_string();
                    }
                }
            }
            body = rest[end + 4..].trim().to_string();
        }
    }

    SkillSpec {
        name,
        description,
        instructions: body,
        built_in: false,
    }
}
