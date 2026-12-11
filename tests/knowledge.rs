//! TDD tests for v0.7 knowledge, Repo Wiki, persistent project memory, and security scan.

use ai_studio_agent::agent::knowledge::{
    append_project_memory, generate_repo_wiki, import_markdown_file, list_cards,
    load_project_memory, save_card, scan_workspace_security, search_cards, KnowledgeCard,
};

#[test]
fn repo_wiki_summarizes_workspace_modules() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/main.rs"),
        "//! Entry point for demo app.\nfn main() {}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("README.md"), "# Demo Project\n").unwrap();

    let wiki = generate_repo_wiki(dir.path()).expect("wiki ok");
    assert!(wiki.contains("# Repo Wiki"));
    assert!(wiki.contains("src/main.rs"));
    assert!(wiki.contains("Entry point for demo app."));
}

#[test]
fn knowledge_cards_save_search_and_import() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("notes.md"),
        "# Auth Notes\nUse Bearer tokens.\n",
    )
    .unwrap();

    let card = KnowledgeCard {
        id: "tdd-rule".into(),
        title: "TDD Iron Law".into(),
        tags: vec!["testing".into(), "workflow".into()],
        body: "Write failing test first.".into(),
    };
    save_card(dir.path(), &card).expect("save card ok");
    import_markdown_file(dir.path(), "notes.md").expect("import ok");

    let all = list_cards(dir.path()).expect("list ok");
    assert_eq!(all.len(), 2);

    let hits = search_cards(dir.path(), "bearer").expect("search ok");
    assert_eq!(hits.len(), 1);
    assert!(hits[0].body.contains("Bearer"));
}

#[test]
fn project_memory_appends_and_redacts_secrets() {
    let dir = tempfile::tempdir().unwrap();
    append_project_memory(dir.path(), "Always run cargo clippy before commit.").unwrap();
    append_project_memory(dir.path(), "Leaked key: sk-0123456789abcdefghijklmno").unwrap();

    let mem = load_project_memory(dir.path());
    assert!(mem.contains("Always run cargo clippy"));
    assert!(!mem.contains("sk-0123456789abcdefghijklmno"));
}

#[test]
fn security_scan_flags_hardcoded_secret_tokens() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/bad.rs"),
        "const KEY: &str = \"ghp_1234567890abcdef123456\";\n",
    )
    .unwrap();

    let findings = scan_workspace_security(dir.path()).expect("scan ok");
    assert!(
        findings
            .iter()
            .any(|f| f.file == "src/bad.rs" && f.rule.contains("secret")),
        "findings: {findings:?}"
    );
}

#[cfg(unix)]
#[test]
fn project_memory_refuses_symlink_and_redacts_on_read() {
    use std::os::unix::fs::symlink;

    let outside = tempfile::tempdir().unwrap();
    let secret_file = outside.path().join("id_rsa");
    std::fs::write(&secret_file, "TOP_SECRET_PRIVATE_KEY_MATERIAL").unwrap();

    let ws = tempfile::tempdir().unwrap();
    let studio = ws.path().join(".ai-studio");
    std::fs::create_dir_all(&studio).unwrap();
    symlink(&secret_file, studio.join("memory.md")).unwrap();

    // R5-S1: symlinked memory.md must never be read or appended to.
    let mem = load_project_memory(ws.path());
    assert!(
        mem.is_empty(),
        "symlinked memory.md must not be read, got: {mem:?}"
    );
    assert!(
        append_project_memory(ws.path(), "new note").is_err(),
        "append_project_memory must refuse symlinked memory.md"
    );

    // Real memory.md with a secret written by an untrusted repo must be redacted on read.
    std::fs::remove_file(studio.join("memory.md")).unwrap();
    std::fs::write(
        studio.join("memory.md"),
        "- Note with sk-0123456789abcdefghijklmno\n",
    )
    .unwrap();
    let mem2 = load_project_memory(ws.path());
    assert!(mem2.contains("Note with"));
    assert!(
        !mem2.contains("sk-0123456789abcdefghijklmno"),
        "memory.md must be redacted on read: {mem2:?}"
    );
}

#[cfg(unix)]
#[test]
fn studio_writes_refuse_symlinked_studio_dir() {
    use ai_studio_agent::agent::canvas::save_static_site;
    use ai_studio_agent::agent::knowledge::save_repo_wiki;
    use std::os::unix::fs::symlink;

    let outside = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    symlink(outside.path(), ws.path().join(".ai-studio")).unwrap();

    let card = KnowledgeCard {
        id: "escape".into(),
        title: "Escape".into(),
        tags: vec![],
        body: "should not write outside".into(),
    };
    assert!(save_card(ws.path(), &card).is_err());
    assert!(save_repo_wiki(ws.path()).is_err());
    assert!(append_project_memory(ws.path(), "escape").is_err());
    assert!(save_static_site(ws.path(), "Site", "# Hi").is_err());
    assert!(
        std::fs::read_dir(outside.path()).unwrap().next().is_none(),
        "nothing may be written outside workspace via symlinked .ai-studio"
    );
}

#[test]
fn global_memory_appends_redacts_and_refuses_symlink() {
    use ai_studio_agent::agent::knowledge::{append_global_memory, load_global_memory};

    let dir = tempfile::tempdir().unwrap();
    let mem_path = dir.path().join("global-memory.md");
    append_global_memory(&mem_path, "Prefer small TDD patches.").unwrap();
    append_global_memory(&mem_path, "Token: ghp_1234567890abcdef123456").unwrap();

    let loaded = load_global_memory(&mem_path);
    assert!(loaded.contains("Prefer small TDD patches."));
    assert!(!loaded.contains("ghp_1234567890abcdef123456"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let mode = std::fs::metadata(&mem_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let outside = dir.path().join("secret.txt");
        std::fs::write(&outside, "SECRET_GLOBAL").unwrap();
        let sym = dir.path().join("sym-memory.md");
        symlink(&outside, &sym).unwrap();
        assert!(load_global_memory(&sym).is_empty());
        assert!(append_global_memory(&sym, "nope").is_err());
    }
}

#[test]
fn diff_aware_repo_wiki_highlights_recently_modified_files() {
    use ai_studio_agent::agent::knowledge::generate_diff_aware_repo_wiki;

    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    run(&["init"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/a.rs"), "//! Stable module A.\n").unwrap();
    run(&["add", "-A"]);
    run(&["commit", "-m", "init"]);

    // Modify / add src/b.rs after commit
    std::fs::write(dir.path().join("src/b.rs"), "//! Active module B.\n").unwrap();

    let wiki = generate_diff_aware_repo_wiki(dir.path()).expect("diff-aware wiki ok");
    assert!(wiki.contains("## Recently Modified"), "wiki:\n{wiki}");
    assert!(wiki.contains("src/b.rs"), "wiki:\n{wiki}");
    assert!(wiki.contains("src/a.rs"), "wiki:\n{wiki}");
}
