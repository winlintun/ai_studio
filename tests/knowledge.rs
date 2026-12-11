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
