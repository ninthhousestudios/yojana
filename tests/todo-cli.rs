use std::io::Write;
use std::process::{Command, Stdio};
use yojana::state::TaskStatus;

use yojana::config::Config;
use yojana::db::Db;

/// Tests run as threads in one process, so the clock alone does not separate
/// them — two threads can read the same nanosecond and then race each other's
/// migrations. The counter guarantees distinct paths.
fn unique_db() -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static RUN_ID: std::sync::LazyLock<u128> = std::sync::LazyLock::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("invariant: system clock is after the unix epoch")
            .as_nanos()
    });
    let pid = std::process::id();
    let run = *RUN_ID;
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("yojana-todo-cli-{pid}-{run}-{n}.db"))
}

fn seed(db_path: &std::path::Path) -> Db {
    Db::open(&Config::for_path(db_path)).unwrap()
}

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_yojana"))
}

#[test]
fn todo_creates_needs_triage_task_and_prints_slug() {
    let db_path = unique_db();
    {
        let db = seed(&db_path);
        db.create_project("demo", "Demo", "", None, "test").unwrap();
    }

    let out = cli()
        .args(["todo", "demo", "first todo"])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.trim(), "demo/1");

    let db = seed(&db_path);
    let task = db.get_task("demo/1").unwrap().unwrap();
    assert_eq!(task.title, "first todo");
    assert_eq!(task.status, TaskStatus::NeedsTriage);
    assert_eq!(task.description, "");

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn todo_with_message_flag_populates_description() {
    let db_path = unique_db();
    {
        let db = seed(&db_path);
        db.create_project("demo2", "Demo2", "", None, "test")
            .unwrap();
    }

    let out = cli()
        .args(["todo", "demo2", "title here", "-m", "body content"])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "demo2/1");

    let db = seed(&db_path);
    let task = db.get_task("demo2/1").unwrap().unwrap();
    assert_eq!(task.description, "body content");

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn todo_reads_stdin_when_no_message_and_piped() {
    let db_path = unique_db();
    {
        let db = seed(&db_path);
        db.create_project("demo3", "Demo3", "", None, "test")
            .unwrap();
    }

    let mut child = cli()
        .args(["todo", "demo3", "from stdin"])
        .env("YOJANA_DB_PATH", &db_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"piped body\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let db = seed(&db_path);
    let task = db.get_task("demo3/1").unwrap().unwrap();
    assert_eq!(task.description, "piped body");

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn todo_unknown_project_exits_nonzero() {
    let db_path = unique_db();
    {
        let _ = seed(&db_path);
    }

    let out = cli()
        .args(["todo", "no-such-project", "x"])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("no-such-project"), "stderr was: {stderr}");

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn todo_works_with_nested_project_slug() {
    let db_path = unique_db();
    {
        let db = seed(&db_path);
        let parent = db
            .create_project("demo4", "Demo4", "", None, "test")
            .unwrap();
        db.create_project("demo4/sub", "Sub", "", Some(parent.id), "test")
            .unwrap();
    }

    let out = cli()
        .args(["todo", "demo4/sub", "nested todo"])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "demo4/sub/1");

    let _ = std::fs::remove_file(&db_path);
}

fn create_in_progress_task(db: &Db, project_slug: &str, title: &str) -> String {
    let proj = db.get_project(None, Some(project_slug)).unwrap().unwrap();
    let row = db
        .create_task(
            yojana::db::CreateTaskParams {
                project_id: proj.id,
                project_slug: proj.slug.clone(),
                title: title.to_string(),
                description: String::new(),
                category: None,
                status: Some(TaskStatus::InProgress),
                slice_type: None,
                acceptance_criteria: "[]".to_string(),
                decisions: "[]".to_string(),
                context_refs: "[]".to_string(),
                files: "[]".to_string(),
                tags: "[]".to_string(),
                implementation_plan: None,
                execution_record: None,
                reproduction: None,
                root_cause: None,
                arc_id: None,
                arc_phase: None,
            },
            "test",
        )
        .unwrap();
    format!("{}/{}", row.project_slug, row.sequence_number)
}

#[test]
fn done_with_message_writes_tagged_comment() {
    let db_path = unique_db();
    let human_id = {
        let db = seed(&db_path);
        db.create_project("dm", "DM", "", None, "test").unwrap();
        create_in_progress_task(&db, "dm", "some feature")
    };

    let out = cli()
        .args(["done", &human_id, "-m", "shipped the widget"])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("→ done"), "stdout: {stdout}");

    let db = seed(&db_path);
    let task = db.get_task(&human_id).unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Done);
    let msgs = db.get_conversation_messages(&task.id).unwrap();
    assert_eq!(msgs.len(), 1);
    let text = msgs[0]["text"].as_str().unwrap();
    assert_eq!(text, "[close:done] shipped the widget");
    assert_eq!(msgs[0]["author"].as_str().unwrap(), "josh");

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn done_without_message_no_comment() {
    let db_path = unique_db();
    let human_id = {
        let db = seed(&db_path);
        db.create_project("dn", "DN", "", None, "test").unwrap();
        create_in_progress_task(&db, "dn", "quiet close")
    };

    let out = cli()
        .args(["done", &human_id])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(out.status.success());

    let db = seed(&db_path);
    let task = db.get_task(&human_id).unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Done);
    let msgs = db.get_conversation_messages(&task.id).unwrap();
    assert!(msgs.is_empty());

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn wontfix_misfiled() {
    let db_path = unique_db();
    let human_id = {
        let db = seed(&db_path);
        db.create_project("wm", "WM", "", None, "test").unwrap();
        create_in_progress_task(&db, "wm", "wrong task")
    };

    let out = cli()
        .args(["wontfix", &human_id, "--reason", "misfiled"])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("→ wontfix (misfiled)"), "stdout: {stdout}");

    let db = seed(&db_path);
    let task = db.get_task(&human_id).unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::WontFix);
    assert!(task.completed_at.is_some());
    let msgs = db.get_conversation_messages(&task.id).unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(
        msgs[0]["text"].as_str().unwrap(),
        "[close:wontfix:misfiled]"
    );

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn wontfix_descoped_with_note() {
    let db_path = unique_db();
    let human_id = {
        let db = seed(&db_path);
        db.create_project("wd", "WD", "", None, "test").unwrap();
        create_in_progress_task(&db, "wd", "deferred work")
    };

    let out = cli()
        .args([
            "wontfix",
            &human_id,
            "--reason",
            "descoped",
            "-m",
            "punted to v2",
        ])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(out.status.success());

    let db = seed(&db_path);
    let task = db.get_task(&human_id).unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::WontFix);
    let msgs = db.get_conversation_messages(&task.id).unwrap();
    assert_eq!(
        msgs[0]["text"].as_str().unwrap(),
        "[close:wontfix:descoped] punted to v2"
    );

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn wontfix_superseded_creates_edge() {
    let db_path = unique_db();
    let (old_id, new_id) = {
        let db = seed(&db_path);
        db.create_project("ws", "WS", "", None, "test").unwrap();
        let old = create_in_progress_task(&db, "ws", "old approach");
        let new_task = create_in_progress_task(&db, "ws", "new approach");
        (old, new_task)
    };

    let out = cli()
        .args([
            "wontfix",
            &old_id,
            "--reason",
            &format!("superseded={new_id}"),
        ])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let db = seed(&db_path);
    let old_task = db.get_task(&old_id).unwrap().unwrap();
    assert_eq!(old_task.status, TaskStatus::WontFix);

    let msgs = db.get_conversation_messages(&old_task.id).unwrap();
    let text = msgs[0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("[close:wontfix:superseded] superseded by ws/2"),
        "comment was: {text}"
    );

    let edges = db.list_edges_for_task(&old_task.id).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].edge_type, "supersedes");
    let new_task = db.get_task(&new_id).unwrap().unwrap();
    assert_eq!(edges[0].source_task_id, new_task.id);
    assert_eq!(edges[0].target_task_id, old_task.id);

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn wontfix_superseded_nonexistent_target() {
    let db_path = unique_db();
    let human_id = {
        let db = seed(&db_path);
        db.create_project("wn", "WN", "", None, "test").unwrap();
        create_in_progress_task(&db, "wn", "to close")
    };

    let out = cli()
        .args(["wontfix", &human_id, "--reason", "superseded=wn/999"])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("wn/999"), "stderr: {stderr}");

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn wontfix_invalid_reason() {
    let db_path = unique_db();
    let human_id = {
        let db = seed(&db_path);
        db.create_project("wi", "WI", "", None, "test").unwrap();
        create_in_progress_task(&db, "wi", "test task")
    };

    let out = cli()
        .args(["wontfix", &human_id, "--reason", "banana"])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("unknown reason"), "stderr: {stderr}");

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn wontfix_missing_reason() {
    let out = cli().args(["wontfix", "any/1"]).output().unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--reason"), "stderr: {stderr}");
}

#[test]
fn wontfix_from_ready_for_agent_uses_force() {
    let db_path = unique_db();
    let human_id = {
        let db = seed(&db_path);
        db.create_project("wf", "WF", "", None, "test").unwrap();
        let proj = db.get_project(None, Some("wf")).unwrap().unwrap();
        let row = db
            .create_task(
                yojana::db::CreateTaskParams {
                    project_id: proj.id,
                    project_slug: proj.slug.clone(),
                    title: "agent task".to_string(),
                    description: String::new(),
                    category: None,
                    status: Some(TaskStatus::ReadyForAgent),
                    slice_type: None,
                    acceptance_criteria: "[]".to_string(),
                    decisions: "[]".to_string(),
                    context_refs: "[]".to_string(),
                    files: "[]".to_string(),
                    tags: "[]".to_string(),
                    implementation_plan: None,
                    execution_record: None,
                    reproduction: None,
                    root_cause: None,
                    arc_id: None,
                    arc_phase: None,
                },
                "test",
            )
            .unwrap();
        format!("{}/{}", row.project_slug, row.sequence_number)
    };

    let out = cli()
        .args(["wontfix", &human_id, "--reason", "obsolete"])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let db = seed(&db_path);
    let task = db.get_task(&human_id).unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::WontFix);

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn wontfix_superseded_bad_target_leaves_task_unchanged() {
    let db_path = unique_db();
    let human_id = {
        let db = seed(&db_path);
        db.create_project("wb", "WB", "", None, "test").unwrap();
        create_in_progress_task(&db, "wb", "should stay open")
    };

    let out = cli()
        .args(["wontfix", &human_id, "--reason", "superseded=wb/999"])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(!out.status.success());

    let db = seed(&db_path);
    let task = db.get_task(&human_id).unwrap().unwrap();
    assert_eq!(
        task.status,
        TaskStatus::InProgress,
        "task should not have been mutated"
    );
    let msgs = db.get_conversation_messages(&task.id).unwrap();
    assert!(msgs.is_empty(), "no comment should have been written");

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn done_bug_task_no_message_non_tty_skips_prompt() {
    let db_path = unique_db();
    let human_id = {
        let db = seed(&db_path);
        db.create_project("db", "DB", "", None, "test").unwrap();
        let proj = db.get_project(None, Some("db")).unwrap().unwrap();
        let row = db
            .create_task(
                yojana::db::CreateTaskParams {
                    project_id: proj.id,
                    project_slug: proj.slug.clone(),
                    title: "a bug".to_string(),
                    description: String::new(),
                    category: Some("bug".to_string()),
                    status: Some(TaskStatus::InProgress),
                    slice_type: None,
                    acceptance_criteria: "[]".to_string(),
                    decisions: "[]".to_string(),
                    context_refs: "[]".to_string(),
                    files: "[]".to_string(),
                    tags: "[]".to_string(),
                    implementation_plan: None,
                    execution_record: None,
                    reproduction: None,
                    root_cause: None,
                    arc_id: None,
                    arc_phase: None,
                },
                "test",
            )
            .unwrap();
        format!("{}/{}", row.project_slug, row.sequence_number)
    };

    // Non-TTY (piped) without -m: prompt is skipped, no comment written
    let out = cli()
        .args(["done", &human_id])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let db = seed(&db_path);
    let task = db.get_task(&human_id).unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Done);
    let msgs = db.get_conversation_messages(&task.id).unwrap();
    assert!(
        msgs.is_empty(),
        "non-TTY bug close without -m should skip prompt"
    );

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn done_bug_task_with_message_writes_comment() {
    let db_path = unique_db();
    let human_id = {
        let db = seed(&db_path);
        db.create_project("ds", "DS", "", None, "test").unwrap();
        let proj = db.get_project(None, Some("ds")).unwrap().unwrap();
        let row = db
            .create_task(
                yojana::db::CreateTaskParams {
                    project_id: proj.id,
                    project_slug: proj.slug.clone(),
                    title: "another bug".to_string(),
                    description: String::new(),
                    category: Some("bug".to_string()),
                    status: Some(TaskStatus::InProgress),
                    slice_type: None,
                    acceptance_criteria: "[]".to_string(),
                    decisions: "[]".to_string(),
                    context_refs: "[]".to_string(),
                    files: "[]".to_string(),
                    tags: "[]".to_string(),
                    implementation_plan: None,
                    execution_record: None,
                    reproduction: None,
                    root_cause: None,
                    arc_id: None,
                    arc_phase: None,
                },
                "test",
            )
            .unwrap();
        format!("{}/{}", row.project_slug, row.sequence_number)
    };

    let out = cli()
        .args(["done", &human_id, "-m", "null deref on empty list"])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(out.status.success());

    let db = seed(&db_path);
    let task = db.get_task(&human_id).unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Done);
    let msgs = db.get_conversation_messages(&task.id).unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(
        msgs[0]["text"].as_str().unwrap(),
        "[close:done] null deref on empty list"
    );

    let _ = std::fs::remove_file(&db_path);
}

/// yojana/59: `done --commit` read-modify-writes context_refs. A stored value
/// that fails to parse must make the command fail without writing, not read as
/// empty and get overwritten with just the new commit ref.
#[test]
fn done_commit_refuses_to_clobber_unreadable_context_refs() {
    let db_path = unique_db();
    let malformed = r#"{"type":"doc:path","value":"not an array"}"#;
    let human_id = {
        let db = seed(&db_path);
        db.create_project("cr", "CR", "", None, "test").unwrap();
        let human_id = create_in_progress_task(&db, "cr", "refs task");
        db.update_task(
            &human_id,
            yojana::db::TaskUpdates {
                context_refs: Some(malformed.into()),
                ..Default::default()
            },
            "test",
        )
        .unwrap();
        human_id
    };

    let out = cli()
        .args(["done", &human_id, "--commit", "abc1234"])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "done --commit must fail on unreadable context_refs; stdout: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    let db = seed(&db_path);
    let task = db.get_task(&human_id).unwrap().unwrap();
    assert_eq!(task.context_refs, malformed, "column must be untouched");
    assert_eq!(task.status, TaskStatus::InProgress, "no partial write");

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn task_edit_comment_appends_and_keeps_description() {
    let db_path = unique_db();
    {
        let db = seed(&db_path);
        db.create_project("tc", "TC", "", None, "test").unwrap();
    }
    let run = |args: &[&str]| {
        let out = cli()
            .args(args)
            .env("YOJANA_DB_PATH", &db_path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["todo", "tc", "a task", "-m", "original body"]);
    run(&["task-edit", "tc/1", "-c", "first note"]);
    run(&[
        "task-edit",
        "tc/1",
        "--comment",
        "second note",
        "--title",
        "renamed",
    ]);

    let db = seed(&db_path);
    let task = db.get_task("tc/1").unwrap().unwrap();
    assert_eq!(task.description, "original body");
    assert_eq!(task.title, "renamed");
    assert_eq!(task.status, TaskStatus::NeedsTriage);
    let msgs = db.get_conversation_messages(&task.id).unwrap();
    let texts: Vec<_> = msgs.iter().map(|m| m["text"].as_str().unwrap()).collect();
    assert_eq!(texts, ["first note", "second note"]);
    assert_eq!(msgs[0]["author"].as_str().unwrap(), "josh");

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn task_edit_comment_rejects_blank_text_and_projects() {
    let db_path = unique_db();
    {
        let db = seed(&db_path);
        db.create_project("tr", "TR", "", None, "test").unwrap();
    }
    let out = cli()
        .args(["todo", "tr", "a task", "-m", "body"])
        .env("YOJANA_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(out.status.success());

    for (id, text, expected) in [
        ("tr/1", "  ", "comment is empty"),
        ("tr", "a note", "applies to tasks only"),
    ] {
        let out = cli()
            .args(["task-edit", id, "-c", text, "--status", "done"])
            .env("YOJANA_DB_PATH", &db_path)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{id} -c {text:?} must fail");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(expected), "stderr: {stderr}");
    }

    let db = seed(&db_path);
    let task = db.get_task("tr/1").unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::NeedsTriage, "no partial write");
    assert!(db.get_conversation_messages(&task.id).unwrap().is_empty());

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn task_edit_on_project_applies_title_and_description() {
    let db_path = unique_db();
    {
        let db = seed(&db_path);
        db.create_project("pe", "Old", "old body", None, "test")
            .unwrap();
    }
    let run = |args: &[&str]| {
        cli()
            .args(args)
            .env("YOJANA_DB_PATH", &db_path)
            .output()
            .unwrap()
    };

    let out = run(&["task-edit", "pe", "--title", "New", "-m", "new body"]);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = run(&["task-edit", "pe", "--category", "bug", "--title", "Nope"]);
    assert!(!out.status.success(), "--category on a project must fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("applies to tasks only"), "stderr: {stderr}");

    let db = seed(&db_path);
    let project = db.get_project(None, Some("pe")).unwrap().unwrap();
    assert_eq!(project.title, "New");
    assert_eq!(project.description, "new body");

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn commenting_commands_leave_task_untouched_when_comments_unreadable() {
    let db_path = unique_db();
    let malformed = "[{\"text\":";
    let human_id = {
        let db = seed(&db_path);
        db.create_project("uc", "UC", "", None, "test").unwrap();
        let human_id = create_in_progress_task(&db, "uc", "a task");
        let task = db.get_task(&human_id).unwrap().unwrap();
        db.append_conversation_message(&task.id, "keep me", None)
            .unwrap();
        human_id
    };
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute("UPDATE task_conversations SET messages = ?1", [malformed])
        .unwrap();

    for args in [
        vec!["task-edit", &human_id, "-c", "note", "--title", "renamed"],
        vec!["done", &human_id, "-m", "shipped"],
        vec!["wontfix", &human_id, "--reason", "obsolete"],
    ] {
        let out = cli()
            .args(&args)
            .env("YOJANA_DB_PATH", &db_path)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{args:?} must fail");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("refusing to overwrite"), "stderr: {stderr}");
    }

    let stored: String = conn
        .query_row("SELECT messages FROM task_conversations", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored, malformed);
    let task = seed(&db_path).get_task(&human_id).unwrap().unwrap();
    assert_eq!(task.title, "a task", "no partial write");
    assert_eq!(task.status, TaskStatus::InProgress, "no partial write");

    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn task_edit_distinguishes_nested_project_from_nested_task() {
    let db_path = unique_db();
    let human_id = {
        let db = seed(&db_path);
        let parent = db.create_project("np", "NP", "", None, "test").unwrap();
        db.create_project("np/sub", "Sub", "", Some(parent.id), "test")
            .unwrap();
        create_in_progress_task(&db, "np/sub", "a task")
    };

    for (id, title) in [("np/sub", "New project"), (human_id.as_str(), "New task")] {
        let out = cli()
            .args(["task-edit", id, "--title", title])
            .env("YOJANA_DB_PATH", &db_path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let db = seed(&db_path);
    let project = db.get_project(None, Some("np/sub")).unwrap().unwrap();
    assert_eq!(project.title, "New project");
    let task = db.get_task(&human_id).unwrap().unwrap();
    assert_eq!(task.title, "New task");

    let _ = std::fs::remove_file(&db_path);
}
