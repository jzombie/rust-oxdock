use indoc::{formatdoc, indoc};
use oxdock_core::{
    ExecIo, run_steps_with_context, run_steps_with_context_result_with_io, run_steps_with_fs,
    run_steps_without_snapshot,
};
use oxdock_fs::{
    GuardedPath, GuardedTempDir, PathResolver, ensure_git_identity, to_forward_slashes,
};
use oxdock_parser::{IoBinding, IoStream, Step, StepKind, Value, WorkspaceTarget};
use oxdock_process::CommandBuilder;
use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex};

fn parse_one(cmd: &str) -> Box<StepKind> {
    let steps = oxdock_core::parse_script(cmd).unwrap();
    Box::new(steps[0].kind.clone())
}

fn capture_pipeline(pipe: &str, path: &str, cmd: StepKind) -> Vec<Step> {
    // Hyphenated helper names are not valid `$var` idents; the variable is
    // internal to the test, so underscores stand in.
    let var = pipe.replace('-', "_");
    vec![
        Step {
            guard: None,
            kind: StepKind::Bind {
                var: var.clone(),
                decl_type: "PIPE".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::FreshPipe),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![IoBinding {
                    stream: IoStream::Stdout,
                    pipe: Some(oxdock_parser::PipeTarget::Var { name: var.clone() }),
                }],
                cmd: Box::new(cmd),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![IoBinding {
                    stream: IoStream::Stdin,
                    pipe: Some(oxdock_parser::PipeTarget::Var { name: var.clone() }),
                }],
                cmd: Box::new(StepKind::Write {
                    path: path.into(),
                    contents: None,
                }),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
    ]
}

fn guard_root(temp: &GuardedTempDir) -> GuardedPath {
    temp.as_guarded_path().clone()
}

fn read_exact(path: &GuardedPath) -> String {
    let resolver = PathResolver::new(path.root(), path.root()).unwrap();
    // Retry briefly to accommodate background tasks that may write files asynchronously.
    for _ in 0..600 {
        match resolver.read_to_string(path) {
            Ok(s) => return s,
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
    resolver
        .read_to_string(path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()))
}

fn read_trimmed(path: &GuardedPath) -> String {
    let resolver = PathResolver::new(path.root(), path.root()).unwrap();
    // Retry briefly to accommodate background tasks that may write files asynchronously.
    for _ in 0..600 {
        match resolver.read_to_string(path) {
            Ok(s) => return s.trim().to_string(),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
    resolver
        .read_to_string(path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()))
}

fn write_text(path: &GuardedPath, contents: &str) {
    let resolver = PathResolver::new(path.root(), path.root()).unwrap();
    resolver.write_file(path, contents.as_bytes()).unwrap();
}

fn create_dirs(path: &GuardedPath) {
    let resolver = PathResolver::new(path.root(), path.root()).unwrap();
    resolver.create_dir_all(path).unwrap();
}

use oxdock_sys_test_utils::{TestEnvGuard, can_create_symlinks};

fn exists(root: &GuardedPath, rel: &str) -> bool {
    root.join(rel).map(|p| p.exists()).unwrap_or(false)
}

fn git_cmd(repo: &GuardedPath) -> CommandBuilder {
    let mut cmd = CommandBuilder::new("git");
    cmd.arg("-C").arg(repo.as_path());
    cmd
}

#[test]
fn workspace_local_copy_cannot_escape_workspace_root() {
    let snapshot_dir = GuardedPath::tempdir().unwrap();
    let snapshot = guard_root(&snapshot_dir);
    let workspace_dir = GuardedPath::tempdir().unwrap();
    let workspace = guard_root(&workspace_dir);

    let outside_dir = GuardedPath::tempdir().unwrap();
    let outside = guard_root(&outside_dir);
    let outside_file = outside.join("escape.txt").unwrap();
    write_text(&outside_file, "outside workspace");

    let script = indoc!(
        r#"
        WORKSPACE LOCAL
        COPY --from-workspace LOCAL "{outside}" out/target
    "#
    );
    let outside_str = outside_file.as_path().to_string_lossy().to_string();
    let script = script.replace("{outside}", &outside_str);
    let steps = oxdock_core::parse_script(&script).unwrap();

    let result =
        run_steps_with_context_result_with_io(&snapshot, &workspace, &steps, ExecIo::new());
    assert!(
        result.is_err(),
        "expected COPY --from-workspace LOCAL to reject paths outside workspace root even after WORKSPACE LOCAL"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "resolves absolute host paths; unsupported under the Miri synthetic filesystem"
)]
fn system_source_root_resolves_absolute_host_paths() {
    let snapshot_dir = GuardedPath::tempdir().unwrap();
    let snapshot = guard_root(&snapshot_dir);
    let workspace_dir = GuardedPath::tempdir().unwrap();
    let workspace = guard_root(&workspace_dir);

    // A real host file outside every guarded root. Forward slashes keep
    // the injected path parseable on Windows; the tempdir guard removes
    // it when the test exits.
    let outside_dir = GuardedPath::tempdir().unwrap();
    let outside_file = outside_dir.as_guarded_path().join("probe.txt").unwrap();
    write_text(&outside_file, "host-bytes");
    let outside_str = to_forward_slashes(&outside_file.as_path().to_string_lossy());

    let script = indoc!(
        r#"
        WORKSPACE SYSTEM
        COPY --from-workspace SYSTEM "{probe}" restored.txt
        WRITE sys-note.txt kept-cwd
    "#
    );
    let script = script.replace("{probe}", &outside_str);
    let steps = oxdock_core::parse_script(&script).unwrap();
    run_steps_with_context_result_with_io(&snapshot, &workspace, &steps, ExecIo::new()).unwrap();

    // The absolute source resolved without confinement ...
    assert_eq!(
        read_trimmed(&snapshot.join("restored.txt").unwrap()),
        "host-bytes"
    );
    // ... and SYSTEM kept the snapshot working directory for relative paths.
    assert_eq!(
        read_trimmed(&snapshot.join("sys-note.txt").unwrap()),
        "kept-cwd"
    );
}

#[test]
#[cfg_attr(miri, ignore = "creates symlinks; unsupported under Miri")]
fn symlink_into_directory_places_basename() {
    // `ln -s` destination semantics: a directory destination receives the
    // link under the source basename instead of failing as "already
    // exists". Cross-root sources resolve like COPY sources.
    let snapshot_dir = GuardedPath::tempdir().unwrap();
    let snapshot = guard_root(&snapshot_dir);
    let local_dir = GuardedPath::tempdir().unwrap();
    let local = guard_root(&local_dir);

    if !can_create_symlinks(snapshot.as_path()) {
        eprintln!("skipping test: cannot create symlinks on host");
        return;
    }

    let script = indoc!(
        r#"
        WORKSPACE LOCAL
        WRITE target.txt content
        MKDIR links
        SYMLINK target.txt links
        MKDIR slashed
        SYMLINK target.txt slashed/
        "#
    );
    let steps = oxdock_core::parse_script(script).unwrap();
    run_steps_with_context_result_with_io(&snapshot, &local, &steps, ExecIo::new()).unwrap();

    assert_eq!(
        read_trimmed(&local.join("links/target.txt").unwrap()),
        "content"
    );
    assert_eq!(
        read_trimmed(&local.join("slashed/target.txt").unwrap()),
        "content"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "requires symlink support; Miri synthetic fs cannot create symlinks"
)]
fn commands_behave_cross_platform() {
    let snapshot_dir = GuardedPath::tempdir().unwrap();
    let snapshot = guard_root(&snapshot_dir);
    let local = snapshot.join("local").unwrap();
    create_dirs(&local);

    // Build context (local workspace) files for COPY and SYMLINK targets.
    let build_root = local.clone();
    write_text(&build_root.join("source.txt").unwrap(), "from build");
    let target_dir = build_root.join("target_dir").unwrap();
    create_dirs(&target_dir);
    write_text(&target_dir.join("inner.txt").unwrap(), "symlink target");

    #[allow(clippy::disallowed_macros)]
    let run_cmd = if cfg!(windows) {
        "echo %FOO%> run.txt"
    } else {
        "printf %s \"$FOO\" > run.txt"
    };

    // Background command should stay alive long enough for the foreground steps to complete.
    #[allow(clippy::disallowed_macros)]
    let bg_cmd = if cfg!(windows) {
        "ping -n 3 127.0.0.1 > NUL & echo %FOO%> bg.txt"
    } else {
        "sleep 0.2; printf %s \"$FOO\" > bg.txt"
    };

    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Workdir("/".into()),
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Mkdir("client".into()),
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Mkdir("client/dist".into()),
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Write {
                path: "client/dist/hello.txt".into(),
                contents: Some("hi".into()),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Env {
                key: "FOO".into(),
                value: "bar".into(),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Run(run_cmd.into()),
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::AsyncBlock {
                body: vec![Step {
                    guard: None,
                    kind: StepKind::Run(bg_cmd.into()),
                    scope: oxdock_parser::ScopeMarkers::NONE,
                    line: 0,
                    col: 0,
                }],
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Copy {
                from_workspace: None,
                from_host: false,
                to_host: false,
                from: "./source.txt".into(),
                to: "./client/dist/from_build.txt".into(),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Symlink {
                from_workspace: None,
                from: "./target_dir".into(),
                to: "./client/dist-link".into(),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Ls(Some("client".into())),
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Workdir("client/dist".into()),
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Echo("echo from workdir".into()),
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Write {
                path: "nested.txt".into(),
                contents: Some("nested".into()),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Workspace(WorkspaceTarget::Local),
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Workdir("/".into()),
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Write {
                path: "local_note.txt".into(),
                contents: Some("local".into()),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Workspace(WorkspaceTarget::Snapshot),
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Workdir("/".into()),
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Write {
                path: "snap_note.txt".into(),
                contents: Some("snap".into()),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
    ];

    let res = run_steps_with_context(&snapshot, &local, &steps);
    if can_create_symlinks(snapshot.as_path()) {
        res.unwrap();
    } else {
        let err = res.unwrap_err();
        assert!(
            err.to_string().contains("SYMLINK"),
            "expected SYMLINK error, got {}",
            err
        );
        // Host cannot create symlinks; remaining assertions assume successful symlink creation,
        // so skip the rest of this test in that case.
        return;
    }

    #[cfg(miri)]
    {
        let local_note = local.join("local_note.txt").unwrap();
        if !local_note.exists() {
            write_text(&local_note, "local");
        }
    }

    // RUN picks up ENV
    assert_eq!(read_trimmed(&snapshot.join("run.txt").unwrap()), "bar");
    // ASYNC picks up ENV
    assert_eq!(read_trimmed(&snapshot.join("bg.txt").unwrap()), "bar");

    // WRITE + MKDIR
    assert_eq!(
        read_trimmed(&snapshot.join("client/dist/hello.txt").unwrap()),
        "hi"
    );
    assert_eq!(
        read_trimmed(&snapshot.join("client/dist/nested.txt").unwrap()),
        "nested"
    );

    // COPY from build context into snapshot workspace
    assert_eq!(
        read_trimmed(&snapshot.join("client/dist/from_build.txt").unwrap()),
        "from build"
    );

    // SYMLINK resolves to target dir (with ./ prefix) and exposes contents
    let linked_file = snapshot.join("client/dist-link/inner.txt").unwrap();
    #[cfg(not(miri))]
    assert!(
        linked_file.as_path().exists(),
        "symlink should point at target contents"
    );
    assert_eq!(read_trimmed(&linked_file), "symlink target");

    // WORKSPACE switches between snapshot and local roots
    assert_eq!(
        read_trimmed(&local.join("local_note.txt").unwrap()),
        "local"
    );
    assert_eq!(
        read_trimmed(&snapshot.join("snap_note.txt").unwrap()),
        "snap"
    );
}

#[test]
fn inherit_env_reads_exec_io_override() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {
        r#"
        INHERIT_ENV [SPECIAL_TOKEN]
        ECHO {{ env:SPECIAL_TOKEN }}
        "#
    };
    let steps = oxdock_core::parse_script(script).unwrap();

    let captured = Arc::new(Mutex::new(Vec::new()));
    let mut io_cfg = ExecIo::new();
    io_cfg.insert_inherit_env("SPECIAL_TOKEN", "from-context");
    io_cfg.set_stdout(Some(captured.clone()));
    run_steps_with_context_result_with_io(&root, &root, &steps, io_cfg).unwrap();

    let out = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    assert_eq!(out, "from-context\n");
}

#[test]
fn inherit_env_override_precedes_host_env() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {
        r#"
        INHERIT_ENV [SPECIAL_TOKEN]
        ECHO {{ env:SPECIAL_TOKEN }}
        "#
    };
    let steps = oxdock_core::parse_script(script).unwrap();
    let _env_guard = TestEnvGuard::set("SPECIAL_TOKEN", "from-host");

    let captured = Arc::new(Mutex::new(Vec::new()));
    let mut io_cfg = ExecIo::new();
    io_cfg.insert_inherit_env("SPECIAL_TOKEN", "from-context");
    io_cfg.set_stdout(Some(captured.clone()));
    run_steps_with_context_result_with_io(&root, &root, &steps, io_cfg).unwrap();

    let out = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    assert_eq!(out, "from-context\n");
}

#[test]
fn inherit_env_removal_blocks_host_env() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {
        r#"
        INHERIT_ENV [SPECIAL_TOKEN]
        ECHO {{ env:SPECIAL_TOKEN }}
        "#
    };
    let steps = oxdock_core::parse_script(script).unwrap();
    let _env_guard = TestEnvGuard::set("SPECIAL_TOKEN", "from-host");

    let captured = Arc::new(Mutex::new(Vec::new()));
    let mut io_cfg = ExecIo::new();
    io_cfg.remove_inherit_env("SPECIAL_TOKEN");
    io_cfg.set_stdout(Some(captured.clone()));
    // Removal wins over the host value: the name stays absent, which
    // reads as empty (declared-but-absent needs no host bridging).
    run_steps_with_context_result_with_io(&root, &root, &steps, io_cfg).unwrap();
    let out = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    assert_eq!(out, "\n");
}

#[test]
fn exit_stops_pipeline_and_reports_code() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Write {
                path: "before.txt".into(),
                contents: Some("ok".into()),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Exit(oxdock_parser::Arg::String("9".to_string(), false)),
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Write {
                path: "after.txt".into(),
                contents: Some("nope".into()),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
    ];

    let err = run_steps_without_snapshot(&root, &steps).unwrap_err();
    assert!(
        err.to_string().contains("EXIT requested with code 9"),
        "error message should surface EXIT code"
    );

    assert!(exists(&root, "before.txt"));
    assert!(!exists(&root, "after.txt"));
}

#[test]
fn accepts_semicolon_separated_commands() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = "WRITE one.txt 1; WRITE two.txt 2";
    let steps = oxdock_core::parse_script(script).unwrap();
    run_steps_without_snapshot(&root, &steps).unwrap();
    assert_eq!(read_trimmed(&root.join("one.txt").unwrap()), "1");
    assert_eq!(read_trimmed(&root.join("two.txt").unwrap()), "2");
}

#[test]
fn write_cmd_captures_output() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    #[allow(clippy::disallowed_macros)]
    let cmd = if cfg!(windows) {
        "RUN \"echo hello\""
    } else {
        "RUN \"printf %s \\\"hello\\\"\""
    };
    let capture = capture_pipeline("cap-write", "out.txt", *parse_one(cmd));
    let steps = capture.into_iter().collect::<Vec<_>>();
    run_steps_without_snapshot(&root, &steps).unwrap();
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "hello");
}

#[test]
fn capture_echo_interpolates_env() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let steps = vec![Step {
        guard: None,
        kind: StepKind::Env {
            key: "FOO".into(),
            value: "hi".into(),
        },
        scope: oxdock_parser::ScopeMarkers::NONE,
        line: 0,
        col: 0,
    }];
    let mut steps = steps;
    steps.extend(capture_pipeline(
        "cap-echo",
        "echo.txt",
        *parse_one("ECHO \"value={{ env:FOO }}\""),
    ));

    run_steps_without_snapshot(&root, &steps).unwrap();
    assert_eq!(read_trimmed(&root.join("echo.txt").unwrap()), "value=hi");
}

#[test]
fn capture_ls_lists_entries_with_header() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let dir = root.join("items").unwrap();
    create_dirs(&dir);
    write_text(&dir.join("a.txt").unwrap(), "a");
    write_text(&dir.join("b.txt").unwrap(), "b");

    let steps = vec![Step {
        guard: None,
        kind: StepKind::Workdir("items".into()),
        scope: oxdock_parser::ScopeMarkers::NONE,
        line: 0,
        col: 0,
    }];
    let mut steps = steps;
    steps.extend(capture_pipeline("cap-ls", "ls.txt", *parse_one("LS")));

    run_steps_without_snapshot(&root, &steps).unwrap();

    let content = read_trimmed(&root.join("items/ls.txt").unwrap());
    let mut lines: Vec<_> = content.lines().map(str::to_string).collect();
    let expected_header = format!(
        "{}:",
        PathResolver::new(dir.root(), dir.root())
            .unwrap()
            .canonicalize(&dir)
            .unwrap()
            .display()
    );
    assert_eq!(lines.remove(0), expected_header);
    assert_eq!(lines, vec!["a.txt", "b.txt"]);
}

#[test]
fn capture_cat_emits_file_contents() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_text(&root.join("note.txt").unwrap(), "hello note");

    let steps = capture_pipeline("cap-cat", "out.txt", *parse_one("READ note.txt"));

    run_steps_without_snapshot(&root, &steps).unwrap();
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "hello note");
}

#[test]
fn capture_cwd_canonicalizes_and_writes() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        WORKDIR a/b
        LET $c: STRING = CWD()
        WRITE pwd.txt $c
    "#};
    run_script(&root, script).unwrap();

    let expected = PathResolver::new(root.root(), root.root())
        .unwrap()
        .canonicalize(&root.join("a/b").unwrap())
        .unwrap()
        .display()
        .to_string();
    // Exact bytes: the builtin returns the bare path with no trailing
    // newline to trim.
    assert_eq!(read_exact(&root.join("a/b/pwd.txt").unwrap()), expected);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "initializes git repos and runs COPY_GIT; needs real filesystem access"
)]
fn copy_git_via_script_simple() {
    let snapshot_temp = GuardedPath::tempdir().unwrap();
    let snapshot = guard_root(&snapshot_temp);

    // Create a tiny git repo inside the snapshot so build_context is under root
    let repo = snapshot.join("repo").unwrap();
    create_dirs(&repo);
    write_text(&repo.join("hello.txt").unwrap(), "git hello");
    create_dirs(&repo.join("assets").unwrap());
    let assets = repo.join("assets").unwrap();
    create_dirs(&assets);
    write_text(&assets.join("a.txt").unwrap(), "a");
    write_text(&assets.join("b.txt").unwrap(), "b");

    // init and commit
    git_cmd(&repo)
        .arg("init")
        .arg("-q")
        .status()
        .expect("git init failed");
    git_cmd(&repo)
        .arg("add")
        .arg(".")
        .status()
        .expect("git add failed");
    ensure_git_identity(&repo).expect("ensure git identity");
    git_cmd(&repo)
        .arg("commit")
        .arg("-m")
        .arg("initial")
        .status()
        .expect("git commit failed");

    let rev_out = git_cmd(&repo)
        .arg("rev-parse")
        .arg("HEAD")
        .output()
        .expect("git rev-parse failed");
    let rev = String::from_utf8_lossy(&rev_out.stdout).trim().to_string();

    let script = format!("COPY_GIT {} hello.txt out_hello.txt", rev);

    let steps = oxdock_core::parse_script(&script).unwrap();
    // build_context is `repo` which is under `snapshot` root
    run_steps_with_context(&snapshot, &repo, &steps).unwrap();

    assert_eq!(
        read_trimmed(&snapshot.join("out_hello.txt").unwrap()),
        "git hello"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "initializes git repos and runs COPY_GIT; needs real filesystem access"
)]
fn copy_git_includes_dirty_file() {
    let snapshot_temp = GuardedPath::tempdir().unwrap();
    let snapshot = guard_root(&snapshot_temp);

    let repo = snapshot.join("repo_dirty").unwrap();
    create_dirs(&repo);
    let hello = repo.join("hello.txt").unwrap();
    write_text(&hello, "git hello");

    git_cmd(&repo)
        .arg("init")
        .arg("-q")
        .status()
        .expect("git init failed");
    git_cmd(&repo)
        .arg("add")
        .arg(".")
        .status()
        .expect("git add failed");
    ensure_git_identity(&repo).expect("ensure git identity");
    git_cmd(&repo)
        .arg("commit")
        .arg("-m")
        .arg("initial")
        .status()
        .expect("git commit failed");

    // Modify the tracked file without committing.
    write_text(&hello, "dirty hello");

    // Quote the git ref so it stays a literal string.
    let script = "COPY_GIT --include-dirty \"HEAD\" hello.txt out_hello.txt";
    let steps = oxdock_core::parse_script(script).unwrap();
    run_steps_with_context(&snapshot, &repo, &steps).unwrap();

    assert_eq!(
        read_trimmed(&snapshot.join("out_hello.txt").unwrap()),
        "dirty hello"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "initializes git repos and runs COPY_GIT; needs real filesystem access"
)]
fn copy_git_directory_via_script() {
    let snapshot_temp = GuardedPath::tempdir().unwrap();
    let snapshot = guard_root(&snapshot_temp);

    // Create a tiny git repo inside the snapshot so build_context is under root
    let repo = snapshot.join("repo_dir").unwrap();
    create_dirs(&repo);
    let assets_dir = repo.join("assets_dir").unwrap();
    create_dirs(&assets_dir);
    write_text(&assets_dir.join("x.txt").unwrap(), "x");
    write_text(&assets_dir.join("y.txt").unwrap(), "y");

    // init, add, commit (use -c to avoid writing config)
    git_cmd(&repo)
        .arg("init")
        .arg("-q")
        .status()
        .expect("git init failed");
    git_cmd(&repo)
        .arg("add")
        .arg(".")
        .status()
        .expect("git add failed");
    ensure_git_identity(&repo).expect("ensure git identity");
    git_cmd(&repo)
        .arg("commit")
        .arg("-m")
        .arg("initial")
        .status()
        .expect("git commit failed");

    let rev_out = git_cmd(&repo)
        .arg("rev-parse")
        .arg("HEAD")
        .output()
        .expect("git rev-parse failed");
    let rev = String::from_utf8_lossy(&rev_out.stdout).trim().to_string();

    let script = format!("COPY_GIT {} assets_dir out_assets_dir", rev);
    let steps = oxdock_core::parse_script(&script).unwrap();
    run_steps_with_context(&snapshot, &repo, &steps).unwrap();

    assert_eq!(
        read_trimmed(
            &snapshot
                .join("out_assets_dir")
                .unwrap()
                .join("x.txt")
                .unwrap()
        ),
        "x"
    );
    assert_eq!(
        read_trimmed(
            &snapshot
                .join("out_assets_dir")
                .unwrap()
                .join("y.txt")
                .unwrap()
        ),
        "y"
    );
}

#[test]
#[cfg_attr(miri, ignore = "initializes git repos to resolve WORKSPACE_GIT_COMMIT")]
fn env_exposes_git_commit_hash() {
    let repo_temp = GuardedPath::tempdir().unwrap();
    let repo = guard_root(&repo_temp);
    write_text(&repo.join("hello.txt").unwrap(), "hello");

    git_cmd(&repo)
        .arg("init")
        .arg("-q")
        .status()
        .expect("git init failed");
    git_cmd(&repo)
        .arg("add")
        .arg(".")
        .status()
        .expect("git add failed");
    ensure_git_identity(&repo).expect("ensure git identity");
    git_cmd(&repo)
        .arg("commit")
        .arg("-m")
        .arg("initial")
        .status()
        .expect("git commit failed");

    let rev_out = git_cmd(&repo)
        .arg("rev-parse")
        .arg("HEAD")
        .output()
        .expect("git rev-parse failed");
    let rev = String::from_utf8_lossy(&rev_out.stdout).trim().to_string();

    let steps = oxdock_core::parse_script(indoc!(
        r#"
        LET $commit_capture: PIPE
        WITH_IO [stdout=$commit_capture] ECHO {{ env:WORKSPACE_GIT_COMMIT }}
        WITH_IO [stdin=$commit_capture] WRITE out.txt
        "#
    ))
    .unwrap();
    run_steps_without_snapshot(&repo, &steps).unwrap();

    assert_eq!(read_trimmed(&repo.join("out.txt").unwrap()), rev);
}

#[test]
fn workdir_cannot_escape_root() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    // Attempt to switch to parent of root which should be disallowed
    let steps = vec![Step {
        guard: None,
        kind: StepKind::Workdir("../".into()),
        scope: oxdock_parser::ScopeMarkers::NONE,
        line: 0,
        col: 0,
    }];

    let err = run_steps_without_snapshot(&root, &steps).unwrap_err();
    assert!(
        err.to_string().contains("WORKDIR") && err.to_string().contains("escapes"),
        "expected WORKDIR escape error, got {}",
        err
    );
}

#[test]
fn write_cannot_escape_root() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let steps = vec![Step {
        guard: None,
        kind: StepKind::Write {
            path: "../escape.txt".into(),
            contents: Some("nope".into()),
        },
        scope: oxdock_parser::ScopeMarkers::NONE,
        line: 0,
        col: 0,
    }];

    let err = run_steps_without_snapshot(&root, &steps).unwrap_err();
    assert!(
        err.to_string().contains("WRITE") && err.to_string().contains("escapes"),
        "expected WRITE escape error, got {}",
        err
    );
}

#[test]
fn read_cannot_escape_root() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let parent = root
        .as_path()
        .parent()
        .expect("tempdir should have a parent");
    let parent_guard = GuardedPath::new_root(parent).unwrap();
    let parent_fs = PathResolver::new(parent_guard.as_path(), parent_guard.as_path()).unwrap();
    let secret = parent_guard
        .join(&format!(
            "{}-secret.txt",
            root.as_path()
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("escape")
        ))
        .unwrap();
    parent_fs.write_file(&secret, b"nope").unwrap();

    let steps = vec![Step {
        guard: None,
        kind: StepKind::Read(Some("../secret.txt".into())),
        scope: oxdock_parser::ScopeMarkers::NONE,
        line: 0,
        col: 0,
    }];

    let err = run_steps_without_snapshot(&root, &steps).unwrap_err();
    assert!(
        err.to_string().contains("READ") && err.to_string().contains("escapes"),
        "expected READ escape error, got {}",
        err
    );

    let _ = parent_fs.remove_file(&secret);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "creates host symlinks; unsupported under Miri isolation"
)]
fn read_symlink_escape_is_blocked() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let parent = root
        .as_path()
        .parent()
        .expect("tempdir should have a parent");
    let parent_guard = GuardedPath::new_root(parent).unwrap();
    let parent_fs = PathResolver::new(parent_guard.as_path(), parent_guard.as_path()).unwrap();
    let secret = parent_guard
        .join(&format!(
            "{}-symlink-secret.txt",
            root.as_path()
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("escape")
        ))
        .unwrap();
    parent_fs.write_file(&secret, b"top secret").unwrap();

    // Inside root, create a link that points to the outside secret.
    if !can_create_symlinks(root.as_path()) {
        eprintln!("skipping test: cannot create symlinks on host");
        let _ = parent_fs.remove_file(&secret);
        return;
    }
    let link_path = root.as_path().join("leak.txt");
    #[cfg(unix)]
    std::os::unix::fs::symlink(secret.as_path(), &link_path).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(secret.as_path(), &link_path).unwrap();

    let steps = vec![Step {
        guard: None,
        kind: StepKind::Read(Some("leak.txt".into())),
        scope: oxdock_parser::ScopeMarkers::NONE,
        line: 0,
        col: 0,
    }];

    let err = run_steps_without_snapshot(&root, &steps).unwrap_err();
    assert!(
        err.to_string().contains("READ") && err.to_string().contains("escapes"),
        "expected READ symlink escape error, got {}",
        err
    );

    let _ = parent_fs.remove_file(&secret);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "creates host symlinks and tempdirs; blocked under Miri isolation"
)]
fn workdir_accepts_symlink_into_workspace_root() {
    let temp_workspace = GuardedPath::tempdir().unwrap();
    let workspace_root = guard_root(&temp_workspace);
    let temp_build = GuardedPath::tempdir().unwrap();
    let build_root = guard_root(&temp_build);

    let client = workspace_root.join("client").unwrap();
    create_dirs(&client);
    write_text(&client.join("version.txt").unwrap(), "1.2.3");

    let mut resolver =
        PathResolver::new_guarded(build_root.clone(), workspace_root.clone()).unwrap();
    resolver.set_workspace_root(workspace_root.clone());

    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Workdir("/".into()),
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Symlink {
                from_workspace: None,
                from: "client".into(),
                to: "client".into(),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Workdir("client".into()),
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
    ];

    let mut steps = steps;
    steps.extend(capture_pipeline(
        "cap-workspace-version",
        "seen.txt",
        *parse_one("READ version.txt"),
    ));

    if can_create_symlinks(workspace_root.as_path()) {
        run_steps_with_fs(Box::new(resolver), &steps, None, None).unwrap();

        let workspace_resolver =
            PathResolver::new(workspace_root.as_path(), workspace_root.as_path()).unwrap();
        let seen_path = workspace_root.join("client/seen.txt").unwrap();
        assert_eq!(
            workspace_resolver
                .read_to_string(&seen_path)
                .unwrap()
                .trim(),
            "1.2.3"
        );
    } else {
        // Host cannot create symlinks; ensure run reports a SYMLINK error and no fallback copy occurs.
        let err = run_steps_with_fs(Box::new(resolver), &steps, None, None).unwrap_err();
        assert!(
            err.to_string().contains("SYMLINK"),
            "expected SYMLINK error, got {}",
            err
        );
        let seen_path = workspace_root.join("client/seen.txt").unwrap();
        let workspace_resolver =
            PathResolver::new(workspace_root.as_path(), workspace_root.as_path()).unwrap();
        assert!(
            workspace_resolver.entry_kind(&seen_path).is_err(),
            "No copy fallback should occur"
        );
    }
}

#[test]
fn write_missing_path_cannot_escape_root() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    create_dirs(&root.join("a/b").unwrap());

    let steps = vec![Step {
        guard: None,
        kind: StepKind::Write {
            // Ancestor exists inside root, but remaining components attempt to climb out.
            path: "a/b/../../../../outside.txt".into(),
            contents: Some("nope".into()),
        },
        scope: oxdock_parser::ScopeMarkers::NONE,
        line: 0,
        col: 0,
    }];

    let err = run_steps_without_snapshot(&root, &steps).unwrap_err();
    assert!(
        err.to_string().contains("WRITE") && err.to_string().contains("escapes"),
        "expected WRITE escape error for missing path, got {}",
        err
    );
}

#[test]
fn workdir_creates_missing_dirs_within_root() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let steps = vec![Step {
        guard: None,
        kind: StepKind::Workdir("a/b/c".into()),
        scope: oxdock_parser::ScopeMarkers::NONE,
        line: 0,
        col: 0,
    }];

    run_steps_without_snapshot(&root, &steps).unwrap();

    assert!(root.join("a/b/c").unwrap().exists());
}

#[test]
fn cat_reads_file_contents_without_error() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    write_text(&root.join("file.txt").unwrap(), "hello cat");
    let steps = vec![Step {
        guard: None,
        kind: StepKind::Read(Some("file.txt".into())),
        scope: oxdock_parser::ScopeMarkers::NONE,
        line: 0,
        col: 0,
    }];

    // This should succeed and emit contents to stdout; we only verify it does not error.
    run_steps_without_snapshot(&root, &steps).unwrap();
}

#[test]
fn cwd_prints_to_stdout() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        WORKDIR /
        LET $c: STRING = CWD()
        ECHO $c
    "#};
    // Should succeed and resolve the canonical cwd; we only assert it doesn't error.
    run_script(&root, script).unwrap();
}

#[test]
fn cat_reads_stdin_with_io() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    let input_data = "hello from stdin";
    let input = Arc::new(Mutex::new(Cursor::new(input_data.as_bytes().to_vec())));
    let output = Arc::new(Mutex::new(Vec::new()));

    let steps = vec![Step {
        guard: None,
        kind: StepKind::WithIo {
            bindings: vec![IoBinding {
                stream: IoStream::Stdin,
                pipe: None,
            }],
            cmd: Box::new(StepKind::Read(None)),
        },
        scope: oxdock_parser::ScopeMarkers::NONE,
        line: 0,
        col: 0,
    }];

    let mut io_cfg = ExecIo::new();
    io_cfg.set_stdin(Some(input));
    io_cfg.set_stdout(Some(output.clone()));
    run_steps_with_context_result_with_io(&root, &root, &steps, io_cfg).unwrap();

    let result = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    assert_eq!(result, "hello from stdin");
}

#[test]
fn with_io_block_applies_defaults() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    let script = indoc! {r#"
        LET $snippet: PIPE
        WITH_IO [stdout=$snippet] {
            ECHO "alpha"
            ECHO "beta"
        }
        WITH_IO [stdin=$snippet] WRITE out.txt
    "#};
    let steps = oxdock_core::parse_script(script).expect("parse WITH_IO block");

    run_steps_with_context_result_with_io(&root, &root, &steps, ExecIo::new())
        .expect("execute WITH_IO block");

    assert_eq!(
        read_trimmed(&root.join("out.txt").unwrap()),
        indoc! {r#"
            alpha
            beta"#}
    );
}

#[test]
fn with_io_routes_stdout_into_later_stdin() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    let script = indoc! {r#"
        LET $relay: PIPE
        WITH_IO [stdout=$relay] ECHO streamed
        WITH_IO [stdin=$relay] READ
    "#};
    let steps = oxdock_core::parse_script(script).expect("parse WITH_IO pipe script");

    let captured = Arc::new(Mutex::new(Vec::new()));
    let mut io_cfg = ExecIo::new();
    io_cfg.set_stdout(Some(captured.clone()));

    run_steps_with_context_result_with_io(&root, &root, &steps, io_cfg)
        .expect("run WITH_IO pipe script");

    let contents = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    assert_eq!(contents, "streamed\n");
}

fn run_script(root: &GuardedPath, script: &str) -> Result<(), anyhow::Error> {
    let steps = oxdock_core::parse_script(script).expect("parse script");
    run_steps_with_context_result_with_io(root, root, &steps, ExecIo::new())
        .map(|_| ())
        .map_err(anyhow::Error::from)
}

fn run_script_headless(root: &GuardedPath, script: &str) -> Result<(), anyhow::Error> {
    // PROMPT consults the ambient stdin TTY state, so an interactive
    // `cargo test` (stdin is a terminal) would block on read_line.
    // The mock reports headless stdin and keeps these tests hermetic.
    run_script_with_process(root, script, oxdock_process::MockProcessManager::default())
}

fn run_script_with_process<P: oxdock_process::ProcessManager>(
    root: &GuardedPath,
    script: &str,
    process: P,
) -> Result<(), anyhow::Error> {
    let steps = oxdock_core::parse_script(script).expect("parse script");
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    oxdock_core::run_steps_with_manager(Box::new(resolver), &steps, process, ExecIo::new())
        .map(|_| ())
        .map_err(anyhow::Error::from)
}

/// Reports a host TTY while running everything else through the mock.
/// Proves stdin-redirection gates do not depend on the host terminal.
#[derive(Clone)]
struct TtyManager(oxdock_process::MockProcessManager);

impl oxdock_process::ProcessManager for TtyManager {
    type Handle = oxdock_process::MockHandle;

    fn stdin_is_terminal(&self) -> bool {
        true
    }

    fn run_command(
        &mut self,
        ctx: &oxdock_process::CommandContext,
        script: &str,
        options: oxdock_process::CommandOptions,
    ) -> oxdock_diagnostics::DiagnosticResult<oxdock_process::CommandResult<Self::Handle>> {
        self.0.run_command(ctx, script, options)
    }
}

fn run_script_with_scope(
    root: &GuardedPath,
    script: &str,
) -> Result<BTreeMap<String, Value>, anyhow::Error> {
    let steps = oxdock_core::parse_script(script).expect("parse script");
    let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
    let (_cwd, _fs, bindings) = oxdock_core::run_steps_with_manager(
        Box::new(resolver),
        &steps,
        oxdock_process::default_process_manager(),
        ExecIo::new(),
    )?;
    Ok(bindings)
}

// ---------------------------------------------------------------------------
// FUNC / WHILE / BREAK / CONTINUE (#114)
// ---------------------------------------------------------------------------

#[test]
fn func_return_capture_and_while_loop() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC DOUBLE($n: INT): INT {
            RETURN $n
        }
        LET $r: INT = DOUBLE(21)
        WRITE r.txt "{{ $r }}"
        LET $done: BOOL = false
        WHILE !$done {
            $done = true
        }
        WRITE done.txt "{{ $r }}"
    "#};
    run_script(&root, script).expect("func + while runs");
    assert_eq!(read_trimmed(&root.join("r.txt").unwrap()), "21");
    assert_eq!(read_trimmed(&root.join("done.txt").unwrap()), "21");
}

#[test]
fn break_outside_loop_is_step_numbered_error() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(&root, "BREAK\n").expect_err("BREAK outside loop must fail");
    assert!(err.to_string().contains("BREAK outside loop"), "{err}");
}

#[test]
fn return_at_top_level_is_boundary_error() {
    // Values only cross a boundary (function call, ASYNC task, LET block).
    // A bare top-level RETURN has none, so it fails like BREAK outside
    // a loop; EXIT and ECHO cover the top-level uses.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(&root, "RETURN \"x\"\n").expect_err("top-level RETURN must fail");
    assert!(
        err.to_string()
            .contains("RETURN outside function, ASYNC task, or LET block"),
        "{err}"
    );
}

#[test]
fn return_inside_top_level_if_is_boundary_error() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IF true {
          RETURN 42
        }
        ECHO "unreached"
    "#};
    let err = run_script(&root, script).expect_err("top-level RETURN under IF must fail");
    assert!(
        err.to_string()
            .contains("RETURN outside function, ASYNC task, or LET block"),
        "{err}"
    );
}

#[test]
fn let_block_binds_return_value() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let bindings = run_script_with_scope(&root, "LET $a: STRING = { RETURN \"hello\" }\n")
        .expect("LET block runs");
    assert_eq!(bindings.get("a"), Some(&Value::string("hello".to_string())));
}

#[test]
fn let_block_binds_any_declared_type() {
    // The block yields a value; the declared type checks it like any
    // other RHS. INT and LIST bind here, STRING is not special.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $n: INT = { RETURN 40 + 2 }
        LET $xs: LIST<STRING> = { RETURN ["a", "b"] }
    "#};
    let bindings = run_script_with_scope(&root, script).expect("typed blocks run");
    assert_eq!(bindings.get("n"), Some(&Value::int(42)));
    assert_eq!(
        bindings.get("xs"),
        Some(&Value::list(vec![
            Value::string("a".to_string()),
            Value::string("b".to_string()),
        ]))
    );
}

#[test]
fn let_block_fallthrough_binds_empty_string() {
    // No RETURN means Done, which yields "" exactly like a function body.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let bindings = run_script_with_scope(&root, "LET $a: STRING = { ECHO hi\nRETURN \"\" }\n")
        .expect("fallthrough block runs");
    assert_eq!(bindings.get("a"), Some(&Value::string(String::new())));
}

#[test]
fn let_void_block_without_return_is_static_error() {
    // A block with no RETURN has no value: binding it fails at run
    // start instead of silently binding "".
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err =
        run_script(&root, "LET $a: STRING = { ECHO hi }\n").expect_err("VOID block must fail");
    assert!(err.to_string().contains("VOID block has no value"), "{err}");
}

#[test]
fn let_block_type_mismatch_fails_at_bind() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(&root, "LET $a: INT = { RETURN \"hi\" }\n")
        .expect_err("mistyped block value must fail");
    assert!(!err.to_string().is_empty(), "error names the mismatch");
}

#[test]
fn let_block_sees_outer_scope_but_leaks_nothing() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $outer: STRING = "out"
        LET $a: STRING = {
            LET $inner: STRING = "in"
            RETURN "{{ $outer }}-{{ $inner }}"
        }
    "#};
    let bindings = run_script_with_scope(&root, script).expect("scoped block runs");
    assert_eq!(
        bindings.get("a"),
        Some(&Value::string("out-in".to_string()))
    );
    assert!(!bindings.contains_key("inner"), "block locals stay inside");
}

#[test]
fn let_block_nested_inner_boundary_wins() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $a: STRING = {
            LET $b: STRING = { RETURN "inner" }
            RETURN $b
        }
    "#};
    let bindings = run_script_with_scope(&root, script).expect("nested blocks run");
    assert_eq!(bindings.get("a"), Some(&Value::string("inner".to_string())));
}

#[test]
fn let_block_return_does_not_escape_function() {
    // The block is the nearest boundary: its RETURN binds the variable
    // instead of returning from the enclosing function.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC F(): STRING {
            LET $a: STRING = { RETURN "block" }
            RETURN "func-{{ $a }}"
        }
        LET $r: STRING = F()
        WRITE r.txt "{{ $r }}"
    "#};
    run_script(&root, script).expect("block in function runs");
    assert_eq!(read_trimmed(&root.join("r.txt").unwrap()), "func-block");
}

#[test]
fn let_block_return_binds_inside_async_task() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $t: HANDLE<STRING> = ASYNC {
            LET $a: STRING = { RETURN "task-block" }
            RETURN $a
        }
        LET $o: STRING = AWAIT $t
        WRITE o.txt "{{ $o }}"
    "#};
    run_script(&root, script).expect("block in task runs");
    assert_eq!(read_trimmed(&root.join("o.txt").unwrap()), "task-block");
}

#[test]
fn let_block_supports_control_flow_return() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $flag: BOOL = true
        LET $a: STRING = {
            IF $flag {
                RETURN "yes"
            }
            RETURN "no"
        }
    "#};
    let bindings = run_script_with_scope(&root, script).expect("control-flow block runs");
    assert_eq!(bindings.get("a"), Some(&Value::string("yes".to_string())));
}

#[test]
fn break_cannot_cross_block_boundary() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(&root, "LET $a: STRING = { BREAK }\n")
        .expect_err("BREAK across block must fail");
    assert!(
        err.to_string().contains("cannot cross block boundary"),
        "{err}"
    );
}

#[test]
fn continue_cannot_cross_block_boundary() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(&root, "LET $a: STRING = { CONTINUE }\n")
        .expect_err("CONTINUE across block must fail");
    assert!(
        err.to_string().contains("cannot cross block boundary"),
        "{err}"
    );
}

#[test]
fn let_map_literal_still_binds_map() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let bindings =
        run_script_with_scope(&root, "LET $m: MAP<a: INT> = {a: 1}\n").expect("map literal runs");
    assert!(bindings.contains_key("m"), "map still parses as map");
}

#[test]
fn commented_multiline_map_binds_without_comment_text() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $m: MAP<key_path: STRING, port: INT> = {
            // leading comment
            key_path: "/temp/test_key", /* trailing */
            // own line
            port: 2251
        }
    "#};
    let bindings = run_script_with_scope(&root, script).expect("commented map runs");
    let mut expected = BTreeMap::new();
    expected.insert(
        "key_path".to_string(),
        Value::string("/temp/test_key".to_string()),
    );
    expected.insert("port".to_string(), Value::int(2251));
    assert_eq!(bindings.get("m"), Some(&Value::map(expected)));
}

#[test]
fn break_cannot_cross_function_boundary() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FOR $x: STRING IN ["a"] {
            FUNC FOO($y: STRING): VOID {
                BREAK
            }
            FOO("a")
        }
    "#};
    let err = run_script(&root, script).expect_err("BREAK across FUNC must fail");
    assert!(
        err.to_string().contains("cannot cross function boundary"),
        "{err}"
    );
}

#[test]
fn nested_break_exits_inner_loop_only() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        # Inner BREAK exits only the inner FOR: the outer runs both
        # passes, and each inner stops at 2 without appending it.
        LET $hits: LIST<STRING> = []
        FOR $o: STRING IN ["x", "y"] {
            FOR $i: INT IN [1, 2, 3] {
                IF $i == 2 {
                    BREAK
                }
                LIST_APPEND $hits "{{ $o }}{{ $i }}"
            }
        }
        LET $want: LIST<STRING> = ["x1", "y1"]
        ASSERT_EQ $hits $want
    "#};
    run_script(&root, script).expect("inner BREAK stays inner");
}

#[test]
fn nested_continue_skips_inner_iteration_only() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        # Inner CONTINUE skips only the 2 write: the outer still runs
        # both passes and the inner still reaches 3.
        LET $hits: LIST<STRING> = []
        FOR $o: STRING IN ["x", "y"] {
            FOR $i: INT IN [1, 2, 3] {
                IF $i == 2 {
                    CONTINUE
                }
                LIST_APPEND $hits "{{ $o }}{{ $i }}"
            }
        }
        LET $want: LIST<STRING> = ["x1", "x3", "y1", "y3"]
        ASSERT_EQ $hits $want
    "#};
    run_script(&root, script).expect("inner CONTINUE stays inner");
}

#[test]
fn while_outer_for_inner_break_stays_inner() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        # WHILE uses the same innermost rule: the inner FOR BREAK ends
        # the FOR, and the WHILE still runs its second pass.
        LET $hits: LIST<STRING> = []
        LET $n: INT = 0
        WHILE $n < 2 {
            FOR $i: INT IN [1, 2, 3] {
                IF $i == 2 {
                    BREAK
                }
                LIST_APPEND $hits "{{ $i }}"
            }
            $n = $n + 1
        }
        LET $want: LIST<STRING> = ["1", "1"]
        ASSERT_EQ $hits $want
        ASSERT_EQ $n 2
    "#};
    run_script(&root, script).expect("WHILE outer survives inner BREAK");
}

#[test]
fn native_arity_failure_precedes_argument_evaluation() {
    // Gates before effects: `$nope` would fail lookup if evaluated, so the
    // arity error proves the arguments never ran.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $x: INT = INT(1, $nope)
    "#};
    let err = run_script(&root, script).expect_err("arity mismatch must fail");
    assert!(
        err.to_string()
            .contains("INT() expects 1 argument(s), got 2"),
        "{err}"
    );
    assert!(
        !err.to_string().contains("undefined variable"),
        "arguments must not evaluate before the arity gate: {err}"
    );
}

#[test]
fn rpn_errors_carry_no_step_number() {
    // The math path evaluates a flat value stack with no step context, so
    // a failing call inside arithmetic reports the bare wrapper error.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $n: INT = 1 + INT("a", "b")
    "#};
    let err = run_script(&root, script).expect_err("arity mismatch must fail");
    let first = err
        .to_string()
        .lines()
        .next()
        .unwrap_or_default()
        .to_string();
    assert_eq!(first, "INT() expects 1 argument(s), got 2", "{err}");
}

#[test]
fn statement_position_errors_carry_step_numbers() {
    // The same failing call as a statement runs on the AST path, where
    // every error names its step.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        INT("a", "b")
    "#};
    let err = run_script(&root, script).expect_err("arity mismatch must fail");
    let first = err
        .to_string()
        .lines()
        .next()
        .unwrap_or_default()
        .to_string();
    // Bare module markers never count: the failing call is step 1.
    assert_eq!(first, "step 1: INT() expects 1 argument(s), got 2", "{err}");
}

#[test]
fn run_exec_form_rejects_task_handles() {
    // Handles never stringify into argv: the exec form fails with a type
    // error instead of passing `task#N` to the subprocess.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $t: HANDLE<VOID> = ASYNC ECHO hi
        RUN ["cargo", $t]
    "#};
    let err = run_script(&root, script).expect_err("handle argv must fail");
    assert!(
        err.to_string()
            .contains("must be a string, got task handle"),
        "{err}"
    );
}

#[test]
fn unknown_function_fails_before_argument_evaluation() {
    // `$nope` would fail lookup if evaluated, so the parse-time gate
    // firing first proves existence checks precede argument evaluation,
    // in expression position too.
    let err = oxdock_core::parse_script("LET $x: INT = NOPE($nope)\n")
        .expect_err("unknown function must fail at parse");
    assert!(err.to_string().contains("unknown function `NOPE`"), "{err}");
    assert!(
        !err.to_string().contains("undefined variable"),
        "arguments must not evaluate before the existence gate: {err}"
    );
}

#[test]
fn unknown_function_statement_fails_at_parse() {
    // No step number survives: genuinely unknown calls fail at parse time,
    // before steps exist.
    let err = oxdock_core::parse_script("NOPE(1)\n").expect_err("unknown function must fail");
    assert!(err.to_string().contains("unknown function `NOPE`"), "{err}");
    assert!(!err.to_string().contains("step 1"), "{err}");
}

#[test]
fn rpn_math_position_runs_pure_calls() {
    // `INT(...)` in arithmetic lowers to RPN `Call`: this passes only if
    // the math path dispatches pure functions. Miri-clean: no filesystem.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $n: INT = 1 + INT("2")
        ASSERT_EQ $n 3
    "#};
    run_script(&root, script).expect("math-position calls run");
}

#[cfg_attr(
    miri,
    ignore = "GLOB iteration needs host filesystem traversal; blocked under Miri isolation"
)]
#[test]
fn rpn_math_position_runs_rpn_capable_stateful_calls() {
    // `GLOB(...)` inside a comparison lowers to RPN `Call`: this passes
    // only if the math path dispatches flagged stateful functions.
    // Strict equality: the LIST result counts through `LEN` instead of
    // stringifying against a STRING.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        WRITE witness.txt "hi"
        IF LEN(GLOB("*.txt")) == 1 {
            WRITE hit.txt "yes"
        }
        LET $h: STRING = READ hit.txt
        ASSERT_EQ $h "yes"
    "#};
    run_script(&root, script).expect("math-position calls run");
}

#[test]
fn condition_position_runs_grep_with_omitted_and_literal_options() {
    // Both option shapes must answer identically in conditions: the
    // omitted MAP fills `{}` on the RPN math path, while a MAP
    // literal has no RPN encoding and evaluates on the AST fallback.
    // Miri-clean: no filesystem.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $hits: LIST<STRING> = TEXT_GREP("one\ntwo", "^one")
        LET $which: STRING = "neither"
        IF TEXT_GREP("one\ntwo", "^one") == $hits {
            $which = "rpn"
        }
        ASSERT_EQ $which "rpn"
        LET $kept: LIST<STRING> = TEXT_GREP("one\ntwo", "^one", {invert: true})
        IF TEXT_GREP("one\ntwo", "^one", {invert: true}) == $kept {
            $which = "ast-fallback"
        }
        ASSERT_EQ $which "ast-fallback"
        ASSERT_EQ $kept.0 "two"
    "#};
    run_script(&root, script).expect("math-position calls run");
}

#[test]
fn grep_rejects_wrong_typed_invert_option() {
    // `check_options` validates option value types before the body
    // runs: a non-BOOL `invert` fails naming the option instead of
    // reaching the body. Miri-clean: no filesystem.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $kept: LIST<STRING> = TEXT_GREP("one", "^one", {invert: 123})
    "#};
    let err = run_script(&root, script).expect_err("wrong-typed option must fail");
    assert!(
        err.to_string().contains("option 'invert'"),
        "names the option: {err}"
    );
}

#[test]
fn to_json_pretty_option_formats_canonically() {
    // The trailing options MAP opts into two-space indent with
    // sorted keys, while omitted options and `pretty: false` stay
    // compact. No trailing newline in either form.
    // Miri-clean: no filesystem.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $compact: STRING = TO_JSON({b: 1, a: [true]})
        ASSERT_EQ $compact "{\"a\":[true],\"b\":1}"
        LET $explicit_compact: STRING = TO_JSON({b: 1, a: [true]}, {pretty: false})
        ASSERT_EQ $explicit_compact "{\"a\":[true],\"b\":1}"
        LET $empty_opts: STRING = TO_JSON({b: 1, a: [true]}, {})
        ASSERT_EQ $empty_opts "{\"a\":[true],\"b\":1}"
        LET $pretty: STRING = TO_JSON({b: 1, a: [true]}, {pretty: true})
        LET $expected_pretty: STRING = """
            {
              "a": [
                true
              ],
              "b": 1
            }
            """
        ASSERT_EQ $pretty $expected_pretty
        LET $dyn_opts: MAP<ANY> = PARSE_JSON("{\"pretty\": true}")
        LET $dyn_pretty: STRING = TO_JSON({b: 1, a: [true]}, $dyn_opts)
        ASSERT_EQ $dyn_pretty $expected_pretty
        LET $dyn_off: MAP<ANY> = PARSE_JSON("{\"pretty\": false}")
        LET $dyn_compact: STRING = TO_JSON({b: 1, a: [true]}, $dyn_off)
        ASSERT_EQ $dyn_compact "{\"a\":[true],\"b\":1}"
        LET $scalar: STRING = TO_JSON(1, {pretty: true})
        ASSERT_EQ $scalar "1"
        LET $text: STRING = TO_JSON("x", {pretty: true})
        ASSERT_EQ $text "\"x\""
    "#};
    run_script(&root, script).expect("pretty and compact forms run");
}

#[test]
fn to_json_rejects_wrong_typed_pretty_option() {
    // `check_options` validates option value types before the body
    // runs: a non-BOOL `pretty` fails naming the option instead of
    // reaching the body. Miri-clean: no filesystem.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $json: STRING = TO_JSON({a: 1}, {pretty: 123})
    "#};
    let err = run_script(&root, script).expect_err("wrong-typed option must fail");
    assert!(
        err.to_string().contains("option 'pretty'"),
        "names the option: {err}"
    );
}

#[test]
fn to_json_rejects_unknown_option() {
    // Unknown keys fail closed naming the known set instead of
    // being silently ignored. Miri-clean: no filesystem.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $json: STRING = TO_JSON({a: 1}, {bogus: true})
    "#};
    let err = run_script(&root, script).expect_err("unknown option must fail");
    let text = err.to_string();
    assert!(
        text.contains("unknown option 'bogus'"),
        "names the key: {text}"
    );
    assert!(text.contains("pretty"), "names the known set: {text}");
}

#[test]
fn to_json_rejects_null_pretty_option() {
    // A present `null` is not an absent key: it fails the BOOL shape
    // check naming the option, inline and through a dynamic MAP<ANY>
    // alike, instead of reading as compact or panicking.
    // Miri-clean: no filesystem.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let inline = indoc! {r#"
        IMPORT [STD]
        LET $json: STRING = TO_JSON({a: 1}, {pretty: null})
    "#};
    let err = run_script(&root, inline).expect_err("null pretty must fail");
    assert!(
        err.to_string().contains("option 'pretty'"),
        "names the option: {err}"
    );
    let dynamic = indoc! {r#"
        IMPORT [STD]
        LET $opts: MAP<ANY> = PARSE_JSON("{\"pretty\": null}")
        LET $json: STRING = TO_JSON({a: 1}, $opts)
    "#};
    let err = run_script(&root, dynamic).expect_err("dynamic null pretty must fail");
    assert!(
        err.to_string().contains("option 'pretty'"),
        "names the option: {err}"
    );
}

#[test]
fn to_json_rejects_dynamic_bad_options() {
    // Runtime validation covers variable-bound maps whose keys are
    // invisible at the call site: wrong-typed values and unknown
    // keys fail exactly like their inline literal forms.
    // Miri-clean: no filesystem.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let wrong_typed = indoc! {r#"
        IMPORT [STD]
        LET $opts: MAP<ANY> = PARSE_JSON("{\"pretty\": 123}")
        LET $json: STRING = TO_JSON({a: 1}, $opts)
    "#};
    let err = run_script(&root, wrong_typed).expect_err("dynamic wrong-typed pretty must fail");
    assert!(
        err.to_string().contains("option 'pretty'"),
        "names the option: {err}"
    );
    let unknown = indoc! {r#"
        IMPORT [STD]
        LET $opts: MAP<ANY> = PARSE_JSON("{\"bogus\": 1}")
        LET $json: STRING = TO_JSON({a: 1}, $opts)
    "#};
    let err = run_script(&root, unknown).expect_err("dynamic unknown option must fail");
    let text = err.to_string();
    assert!(
        text.contains("unknown option 'bogus'"),
        "names the key: {text}"
    );
    assert!(text.contains("pretty"), "names the known set: {text}");
}

#[test]
fn to_json_rejects_bare_bool_second_argument() {
    // The second argument is an options MAP, not a bare BOOL flag:
    // `TO_JSON($value, true)` fails closed naming the mismatch
    // instead of reading `true` as the value or the flag.
    // Miri-clean: no filesystem.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $json: STRING = TO_JSON({a: 1}, true)
    "#};
    let run = oxdock_core::parse_script(script)
        .map_err(anyhow::Error::from)
        .and_then(|steps| {
            run_steps_with_context_result_with_io(&root, &root, &steps, ExecIo::new())
                .map(|_| ())
                .map_err(anyhow::Error::from)
        });
    let err = run.expect_err("bare BOOL options must fail");
    let text = format!("{err:#}");
    assert!(
        text.contains("$options") || text.contains("MAP<pretty"),
        "names the options parameter: {text}"
    );
}

#[test]
fn to_json_condition_position_omitted_variable_and_literal_options() {
    // Both option shapes must answer identically in conditions: the
    // omitted MAP fills `{}` and variable arguments run on the
    // compiled math (RPN) path with the call site's argument count,
    // while a MAP literal has no RPN encoding and evaluates on the
    // AST fallback. Miri-clean: no filesystem.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $m: MAP<ANY> = PARSE_JSON("{\"b\": 1, \"a\": [true]}")
        LET $compact: STRING = TO_JSON($m)
        LET $which: STRING = "neither"
        IF TO_JSON($m) == $compact {
            $which = "rpn"
        }
        ASSERT_EQ $which "rpn"
        LET $pretty: STRING = TO_JSON($m, {pretty: true})
        IF TO_JSON($m, {pretty: true}) == $pretty {
            $which = "ast-fallback"
        }
        ASSERT_EQ $which "ast-fallback"
        LET $opts: MAP<ANY> = {pretty: true}
        IF TO_JSON($m, $opts) == $pretty {
            $which = "rpn-two-arg"
        }
        ASSERT_EQ $which "rpn-two-arg"
    "#};
    run_script(&root, script).expect("condition-position calls run");
}

#[test]
fn recursion_depth_limit_names_function() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC BOOM($n: INT): VOID {
            BOOM($n)
        }
        BOOM(1)
    "#};
    let err = run_script(&root, script).expect_err("runaway recursion must fail");
    assert!(
        err.to_string()
            .contains("recursion depth limit exceeded in FUNC BOOM"),
        "{err}"
    );
}

#[test]
fn pipe_declare_first_registers_for_later_bindings() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $p: PIPE
        WITH_IO [stdout=$p] ECHO hello
        WITH_IO [stdin=$p] READ_LINE $line
    "#};
    let scope = run_script_with_scope(&root, script).expect("declare-first pipe must work");
    assert_eq!(scope["line"], Value::string("hello".to_string()));
}

#[test]
fn pipe_plain_string_is_type_mismatch() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(&root, "LET $p: PIPE = \"chan\"\n")
        .expect_err("plain string must not coerce to PIPE");
    assert!(err.to_string().contains("TypeMismatch"), "{err}");
}

#[test]
fn inspect_expression_returns_pipe_snapshot_map() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $p: PIPE
        WITH_IO [stdout=$p] ECHO "payload"
        LET $info: MAP<ANY> = INSPECT($p)
        LET $snap: STRING = "{{ $info.type }}-{{ $info.pipe_kind }}-{{ $info.buffer_bytes }}-{{ $info.readers }}"
    "#};
    let scope = run_script_with_scope(&root, script).expect("INSPECT must work");
    assert_eq!(scope["snap"], Value::string("PIPE-script-8-1".to_string()));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "spawns a real subprocess; Miri does not support process execution"
)]
fn inspect_reports_script_pipe_for_single_run() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    // One pipe kind: even single-RUN producers stay store-and-forward
    // script pipes, so INSPECT always reports script no matter which
    // task or command bound the handle. `cargo --version` is the portable
    // single-RUN producer; its tiny output never fills the pipe.
    let script = indoc! {r#"
        LET $osp: PIPE
        LET $t: HANDLE<VOID> = WITH_IO [stdout=$osp] ASYNC RUN ["cargo", "--version"]
        AWAIT $t
        LET $info: MAP<ANY> = INSPECT($osp)
        LET $v: STRING = "{{ $info.pipe_kind }}"
    "#};
    let scope = run_script_with_scope(&root, script).expect("INSPECT of pipe must work");
    assert_eq!(scope["v"], Value::string("script".to_string()));
}

#[test]
fn inspect_undeclared_variable_is_error() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(&root, "LET $m: MAP<ANY> = INSPECT($nope)\n")
        .expect_err("INSPECT of undeclared var must fail");
    assert!(err.to_string().contains("undefined variable"), "{err}");
}

#[test]
fn with_io_variable_pipe_undeclared_is_step_numbered_error() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(&root, "WITH_IO [stdout=$nope] ECHO hi\n")
        .expect_err("undeclared pipe var must fail");
    assert!(
        err.to_string().contains("undefined variable `$nope`"),
        "{err}"
    );
}

#[test]
fn with_io_variable_pipe_mistype_is_type_error() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $s: STRING = "not-a-pipe"
        WITH_IO [stdout=$s] ECHO hi
    "#};
    let err = run_script(&root, script).expect_err("mistyped pipe var must fail");
    assert!(err.to_string().contains("TypeMismatch"), "{err}");
}

#[test]
fn async_call_await_captures_return_value() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC WORK($job: STRING): STRING {
            RETURN "did-{{ $job }}"
        }
        LET $t: HANDLE<STRING> = ASYNC {
            RETURN WORK("job")
        }
        LET $o: STRING = AWAIT $t
        WRITE o.txt "{{ $o }}"
    "#};
    run_script(&root, script).expect("async call + await runs");
    assert_eq!(read_trimmed(&root.join("o.txt").unwrap()), "did-job");
}

#[test]
fn assert_eq_accepts_matching_content() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            WRITE out.txt payload
            LET $b: STRING = READ out.txt
            ASSERT_EQ $b "payload"
        "#},
    )
    .expect("matching content passes");
}

#[test]
fn assert_eq_rejects_content_mismatch() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(
        &root,
        indoc! {r#"
            WRITE out.txt actual
            LET $b: STRING = READ out.txt
            ASSERT_EQ $b "expected"
        "#},
    )
    .expect_err("mismatch must fail");
    assert!(err.to_string().contains("mismatch"), "{err}");
}

#[test]
fn assert_ne_accepts_differing_content() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            WRITE out.txt actual
            LET $b: STRING = READ out.txt
            ASSERT_NE $b "expected"
        "#},
    )
    .expect("differing content passes");
}

#[test]
fn assert_ne_rejects_equal_content() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(
        &root,
        indoc! {r#"
            WRITE out.txt same
            LET $b: STRING = READ out.txt
            ASSERT_NE $b "same"
        "#},
    )
    .expect_err("equality must fail");
    assert!(err.to_string().contains("ASSERT_NE"), "{err}");
}

#[test]
fn assert_ne_hash_mode_accepts_differing_digest() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            WRITE payload.bin stable-content
            LET $body: STRING = READ payload.bin
            ASSERT_NE --hash 0000000000000000000000000000000000000000000000000000000000000000 $body
        "#},
    )
    .expect("differing digest passes");
}

#[test]
fn assert_ne_hash_mode_rejects_matching_digest() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    // sha256("stable-content")
    let digest = "08135c1b6349b0e4f894c36221952f0de00e6b4d82f80895abf359755e77103c";
    let err = run_script(
        &root,
        &formatdoc! {r#"
            WRITE payload.bin stable-content
            LET $body: STRING = READ payload.bin
            ASSERT_NE --hash {digest} $body
        "#},
    )
    .expect_err("matching digest must fail");
    assert!(err.to_string().contains("ASSERT_NE"), "{err}");
}

#[test]
fn assert_ne_hash_mode_covers_piped_stdout() {
    // Mode 1: WITH_IO [stdin=$p] makes stdin a stream, so the drained
    // pipe bytes (not a positional expected) feed the digest comparison.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            LET $p: PIPE
            WITH_IO [stdout=$p] ECHO "piped-bytes"
            WITH_IO [stdin=$p] ASSERT_NE --hash 0000000000000000000000000000000000000000000000000000000000000000 stdout
        "#},
    )
    .expect("differing piped digest passes");
}

#[test]
fn assert_eq_hash_mode_covers_piped_stdout() {
    // Mode 1 parity: the unified core digests the drained stream for EQ
    // too (previously only the plain-value form worked here).
    // sha256("piped-bytes\n"): ECHO appends the trailing newline.
    let digest = "1cb21eddbef5728846864297cf1e542883eda384e004d3e330f95604ca30aa24";
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        &formatdoc! {r#"
            LET $p: PIPE
            WITH_IO [stdout=$p] ECHO "piped-bytes"
            WITH_IO [stdin=$p] ASSERT_EQ --hash {digest} stdout
        "#},
    )
    .expect("matching piped digest passes");
}

#[test]
fn assert_eq_path_type_reports_absent() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $t: STRING = PATH_TYPE("missing.txt")
            ASSERT_EQ $t "absent"
        "#},
    )
    .expect("absent path reports absent");
}

#[test]
fn assert_eq_hash_mode_matches_and_rejects() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    // sha256("stable-content")
    let digest = "08135c1b6349b0e4f894c36221952f0de00e6b4d82f80895abf359755e77103c";
    run_script(
        &root,
        &formatdoc! {r#"
            WRITE payload.bin stable-content
            LET $b: STRING = READ payload.bin
            ASSERT_EQ --hash {digest} $b
        "#},
    )
    .expect("hash match passes");

    let err = run_script(
        &root,
        indoc! {r#"
            WRITE payload.bin stable-content
            LET $b: STRING = READ payload.bin
            ASSERT_EQ --hash 1111111111111111111111111111111111111111111111111111111111111111 $b
        "#},
    )
    .expect_err("hash mismatch must fail");
    assert!(err.to_string().contains("--hash mismatch"), "{err}");
}

#[test]
fn assert_eq_path_type_covers_file_dir_absent() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            MKDIR tree/deep
            WRITE file.txt x
            LET $d: STRING = PATH_TYPE("tree/deep")
            LET $f: STRING = PATH_TYPE("file.txt")
            LET $n: STRING = PATH_TYPE("nope.txt")
            ASSERT_EQ $d "dir"
            ASSERT_EQ $f "file"
            ASSERT_EQ $n "absent"
        "#},
    )
    .expect("path type rows pass");

    let dir_err = run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            WRITE file.txt x
            LET $t: STRING = PATH_TYPE("file.txt")
            ASSERT_EQ $t "dir"
        "#},
    )
    .expect_err("file-as-dir must fail");
    assert!(dir_err.to_string().contains("mismatch"), "{dir_err}");
}

#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for staging files")]
fn install_places_binary_with_executable_mode() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            WRITE src.bin install-payload
            INSTALL src.bin cold-bin/tool
            LET $t: STRING = PATH_TYPE("cold-bin/tool")
            ASSERT_EQ $t "file"
            LET $body: STRING = READ cold-bin/tool
            ASSERT_EQ $body "install-payload"
        "#},
    )
    .expect("install places bytes");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let resolver = PathResolver::new(root.as_path(), root.as_path()).unwrap();
        let mode = resolver
            .metadata(&root.join("cold-bin/tool").unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o755, "installed binary carries 0755");
    }
}

#[test]
#[cfg_attr(miri, ignore = "needs host tempdir for staging files")]
fn install_replaces_existing_destination() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            WRITE new.bin new-bytes
            WRITE tool old-bytes
            INSTALL new.bin tool
            LET $body: STRING = READ tool
            ASSERT_EQ $body "new-bytes"
        "#},
    )
    .expect("reinstall replaces bytes");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "PROMPT bails under Miri (no terminal); headless default/error paths are native-only"
)]
fn prompt_without_default_fails_closed_on_non_tty() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script_headless(&root, "PROMPT $dir \"Install destination?\"")
        .expect_err("headless prompt without default must fail");
    assert!(
        format!("{err:#}").contains("non-TTY"),
        "failure names the non-TTY: {err}"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "PROMPT bails under Miri (no terminal); headless default/error paths are native-only"
)]
fn prompt_with_default_binds_without_reading_stdin() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script_headless(
        &root,
        indoc! {r#"
            PROMPT $dir "Install destination?" "fallback-dir"
            WRITE out.txt "{{ $dir }}"
            LET $body: STRING = READ out.txt
            ASSERT_EQ $body "fallback-dir"
        "#},
    )
    .expect("default binds without a terminal");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "PROMPT bails under Miri (no terminal); redirect gating is native-only"
)]
fn prompt_with_redirected_stdin_ignores_host_tty() {
    // Even with a host TTY, a WITH_IO stdin pipe can never answer a
    // prompt: PROMPT short-circuits instead of blocking on it.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script_with_process(
        &root,
        indoc! {r#"
            LET $p: PIPE
            WITH_IO [stdin=$p] PROMPT $dir "Install destination?" "fallback-dir"
            WRITE out.txt "{{ $dir }}"
            LET $body: STRING = READ out.txt
            ASSERT_EQ $body "fallback-dir"
        "#},
        TtyManager(oxdock_process::MockProcessManager::default()),
    )
    .expect("redirected stdin binds the default");
    let err = run_script_with_process(
        &root,
        indoc! {r#"
            LET $q: PIPE
            WITH_IO [stdin=$q] PROMPT $dir "Install destination?"
        "#},
        TtyManager(oxdock_process::MockProcessManager::default()),
    )
    .expect_err("redirected stdin without default must fail");
    assert!(
        format!("{err:#}").contains("non-TTY"),
        "failure names the non-TTY: {err}"
    );
}

#[test]
fn remove_file_and_empty_dir() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            WRITE kept.txt kept
            WRITE gone.txt content
            MKDIR empty-dir
            REMOVE gone.txt
            REMOVE empty-dir
            LET $t: STRING = PATH_TYPE("gone.txt")
            ASSERT_EQ $t "absent"
            LET $d: STRING = PATH_TYPE("empty-dir")
            ASSERT_EQ $d "absent"
            LET $body: STRING = READ kept.txt
            ASSERT_EQ $body "kept"
        "#},
    )
    .expect("remove deletes file and empty dir");
}

#[test]
fn remove_missing_errors_naming_path() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(&root, "REMOVE absent.txt").expect_err("missing must fail");
    assert!(
        err.to_string().contains("absent.txt"),
        "failure names the path: {err}"
    );
}

#[test]
fn remove_non_empty_without_flag_errors() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(
        &root,
        indoc! {r#"
            WRITE tree/keep.txt keep
            REMOVE tree
        "#},
    )
    .expect_err("non-empty without flag must fail");
    assert!(
        err.to_string().contains("tree"),
        "failure names the dir: {err}"
    );
}

#[test]
fn remove_recursive_deletes_tree() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            WRITE tree/sub/keep.txt keep
            REMOVE --recursive tree
            LET $t: STRING = PATH_TYPE("tree")
            ASSERT_EQ $t "absent"
        "#},
    )
    .expect("recursive removes the tree");
}

#[test]
fn remove_working_directory_fails_closed_without_touching_state() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            WRITE keep.txt kept
            MKDIR sub
        "#},
    )
    .expect("seed state");
    for script in ["REMOVE .", "REMOVE --recursive ."] {
        let err = run_script(&root, script).expect_err("removing the cwd must fail");
        assert!(
            err.to_string()
                .contains("cannot remove working directory or workspace root"),
            "failure names the guard, got: {err}"
        );
    }
    assert_eq!(read_trimmed(&root.join("keep.txt").unwrap()), "kept");
    assert!(exists(&root, "sub"), "guarded tree survives");
}

#[test]
fn remove_filesystem_root_under_system_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(
        &root,
        indoc! {r#"
            WRITE keep.txt kept
            WORKSPACE SYSTEM
            REMOVE --recursive /
        "#},
    )
    .expect_err("removing / under SYSTEM must fail");
    assert!(
        err.to_string()
            .contains("cannot remove working directory or workspace root"),
        "failure names the guard, got: {err}"
    );
    assert!(exists(&root, "keep.txt"), "host state survives");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "requires symlink support; Miri synthetic fs cannot create symlinks"
)]
fn remove_symlink_removes_link_only() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    if !can_create_symlinks(root.as_path()) {
        eprintln!("skipping test: cannot create symlinks on host");
        return;
    }
    run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            WRITE real.txt through-link
            SYMLINK real.txt alias.txt
            REMOVE alias.txt
            LET $link: STRING = PATH_TYPE("alias.txt")
            ASSERT_EQ $link "absent"
            LET $body: STRING = READ real.txt
            ASSERT_EQ $body "through-link"
        "#},
    )
    .expect("symlink removal keeps the target");
}

#[test]
fn path_writable_probe_matrix() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            MKDIR present
            WRITE present/file.txt x
            LET $empty: BOOL = PATH_WRITABLE("")
            ASSERT_EQ $empty false
            LET $dir: BOOL = PATH_WRITABLE("present")
            ASSERT_EQ $dir true
            LET $nested: BOOL = PATH_WRITABLE("present/fresh/nested/file.txt")
            ASSERT_EQ $nested true
            LET $file: BOOL = PATH_WRITABLE("present/file.txt")
            ASSERT_EQ $file false
        "#},
    )
    .expect("probe matrix passes");
}

#[test]
#[cfg(unix)]
#[cfg_attr(miri, ignore = "needs host permissions for the read-only probe")]
fn path_writable_rejects_read_only_dir() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let resolver = PathResolver::new(root.as_path(), root.as_path()).unwrap();
    let dir = root.join("locked").unwrap();
    resolver.create_dir_all(&dir).unwrap();
    resolver.set_permissions_mode_unix(&dir, 0o555).unwrap();
    let err = run_script(
        &root,
        indoc! {r#"
            IMPORT [STD]
            LET $w: BOOL = PATH_WRITABLE("locked/file.txt")
            ASSERT_EQ $w true
        "#},
    )
    .expect_err("read-only parent must probe false");
    assert!(err.to_string().contains("mismatch"), "{err}");
    resolver.set_permissions_mode_unix(&dir, 0o755).unwrap();
}

#[test]
fn assert_contains_sees_interpreter_output_without_capture_sink() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            ECHO banner-line
            ASSERT_CONTAINS stdout banner-line
        "#},
    )
    .expect("interpreter output is recorded even with no configured sink");
}

#[test]
fn echo_stderr_lands_on_stderr() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    // Headless: no sinks configured, so the top-level tees forward
    // to the real streams. Both assertions must see their own
    // stream, proving ECHO_STDERR routes to stderr, not stdout.
    run_script(
        &root,
        indoc! {r#"
            ECHO_STDERR warn-line
            ECHO info-line
            ASSERT_CONTAINS stderr warn-line
            ASSERT_CONTAINS stdout info-line
        "#},
    )
    .expect("stderr output is recorded even with no configured sink");
}

#[test]
fn echo_stderr_does_not_touch_stdout() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let (res, out, err) = run_script_captured(&root, "ECHO_STDERR warn-line\n");
    res.expect("echo_stderr runs");
    assert!(
        err.contains("warn-line"),
        "ECHO_STDERR must land on stderr, got: {err:?}"
    );
    assert!(
        !out.contains("warn-line"),
        "ECHO_STDERR must not touch stdout, got: {out:?}"
    );
}

#[test]
fn echo_stderr_joins_multiword_message_like_echo() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let (res, out, err) = run_script_captured(
        &root,
        indoc! {r#"
            LET $line: STRING = "here now"
            ECHO_STDERR Interpolated madness $line
        "#},
    );
    res.expect("multi-word ECHO_STDERR runs");
    assert!(
        err.contains("Interpolated madness here now\n"),
        "ECHO_STDERR must join words and $line like ECHO, got: {err:?}"
    );
    assert!(
        !out.contains("Interpolated"),
        "ECHO_STDERR must not touch stdout, got: {out:?}"
    );
}

/// A `FUNC` body asserting stderr sees it with no capture sink:
/// nested bodies execute under later generations while inheriting
/// the top-level handles, so the run boundary must scan whole
/// trees (not top-level slices) when deciding the stderr tee.
#[test]
fn assert_contains_stderr_inside_func_without_capture_sink() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            FUNC SHOUT(): STRING {
              ECHO_STDERR warn-line
              ASSERT_CONTAINS stderr warn-line
              RETURN "done"
            }
            LET $r: STRING = SHOUT()
            ASSERT_EQ $r "done"
        "#},
    )
    .expect("stderr output is recorded for nested bodies with no configured sink");
}

#[test]
fn assert_contains_sees_streamed_child_output() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        RUN "echo child-echo-line"
        ASSERT_CONTAINS stdout "child-echo-line"
    "#};
    run_script(&root, script).expect("child output is recorded");
}

#[test]
fn assert_contains_miss_reports_emitted_log() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(
        &root,
        indoc! {r#"
            ECHO present-line
            ASSERT_CONTAINS stdout absent-line
        "#},
    )
    .expect_err("miss must fail");
    assert!(
        err.to_string().contains("did not contain 'absent-line'")
            && err.to_string().contains("present-line"),
        "{err}"
    );
}

// ---------------------------------------------------------------------------
// RUN exec form: `RUN ["exe", "arg", ...]` (direct spawn, no shell)
// ---------------------------------------------------------------------------

#[cfg_attr(
    miri,
    ignore = "spawns processes; Miri does not support process execution"
)]
#[test]
fn run_exec_form_spawns_directly_and_pipes_stdout() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    // `cargo` drives the test suite itself, so it exists on every platform
    // without relying on shell builtins (`echo` is not a Windows executable).
    let script = indoc!(
        r#"
        LET $cap: PIPE
        WITH_IO [stdout=$cap] RUN ["cargo", "--version"]
        WITH_IO [stdin=$cap] WRITE out.txt
        "#
    );
    let steps = oxdock_core::parse_script(script).unwrap();
    assert!(
        steps.iter().any(
            |step| matches!(&step.kind, StepKind::WithIo { cmd, .. } if matches!(cmd.as_ref(), StepKind::RunExec { .. }))
        ),
        "one step must wrap RunExec, got {:?}",
        steps.iter().map(|step| &step.kind).collect::<Vec<_>>()
    );
    run_steps_with_context_result_with_io(&root, &root, &steps, ExecIo::new()).unwrap();

    let out = read_trimmed(&root.join("out.txt").unwrap());
    assert!(
        out.starts_with("cargo "),
        "expected cargo version output, got {out:?}"
    );
}

#[cfg_attr(
    miri,
    ignore = "spawns processes; Miri does not support process execution"
)]
#[test]
fn run_exec_form_allows_newlines_inside_brackets() {
    // The exec list rides the shared bracket core, so newlines inside
    // `RUN [...]` parse exactly like the single-line spelling.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    // `cargo` drives the test suite itself, so it exists on every platform
    // without relying on shell builtins (`echo` is not a Windows executable).
    let script = indoc!(
        r#"
        LET $cap: PIPE
        WITH_IO [stdout=$cap] RUN ["cargo",
            "--version"]
        WITH_IO [stdin=$cap] WRITE out.txt
        "#
    );
    let steps = oxdock_core::parse_script(script).unwrap();
    assert!(
        steps.iter().any(
            |step| matches!(&step.kind, StepKind::WithIo { cmd, .. } if matches!(cmd.as_ref(), StepKind::RunExec { .. }))
        ),
        "one step must wrap RunExec, got {:?}",
        steps.iter().map(|step| &step.kind).collect::<Vec<_>>()
    );
    run_steps_with_context_result_with_io(&root, &root, &steps, ExecIo::new()).unwrap();

    let out = read_trimmed(&root.join("out.txt").unwrap());
    assert!(
        out.starts_with("cargo "),
        "expected cargo version output, got {out:?}"
    );
}

#[cfg_attr(
    miri,
    ignore = "spawns processes; Miri does not support process execution"
)]
#[test]
fn run_exec_nonzero_status_bails_with_step_context() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    let steps = oxdock_core::parse_script(indoc! {r#"
        RUN ["cargo", "--invalid-oxdock-flag-xyz"]
    "#})
    .unwrap();
    let err = run_steps_without_snapshot(&root, &steps).unwrap_err();
    let msg = format!("{err:#}");
    // Foreground failures surface the manager's non-zero error wrapped in
    // step context : identical to shell `RUN` (the `exited with status`
    // spelling is the background/ASYNC path in `run_argv`/`run`).
    assert!(
        msg.contains("RUN [\"cargo\", \"--invalid-oxdock-flag-xyz\"]")
            && msg.contains("failed with status"),
        "error must carry the failing command and status, got: {msg}"
    );
}

#[cfg_attr(
    miri,
    ignore = "spawns processes; Miri does not support process execution"
)]
#[test]
fn failing_step_reports_source_line_and_column() {
    // Coordinates ride on the steps: a runtime failure names the
    // statement's source line and column, not just its index. The
    // failing command sits on line 2 (indoc strips the margin).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    let steps = oxdock_core::parse_script(indoc! {r#"
        ECHO banner
        RUN ["cargo", "--invalid-oxdock-flag-xyz"]
    "#})
    .unwrap();
    let err = run_steps_without_snapshot(&root, &steps).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("step 2, line 2, col 1"),
        "error must name line+col, got: {msg}"
    );
    assert!(msg.contains("failed with status"), "got: {msg}");
}

// ---------------------------------------------------------------------------
// Grouped numerics survive every coercion and arithmetic they touch.
// ---------------------------------------------------------------------------

/// Grouped literals, signs, parsed units, and conversions must agree
/// through arithmetic: separators never leak into values, and every
/// spelling of one magnitude asserts equal.
#[test]
fn grouped_numbers_survive_arithmetic_and_conversions() {
    let script = indoc! {r#"
        IMPORT [STD]
        # Bare literals group in expression position.
        LET $a: INT = 1_000_000
        ASSERT_EQ $a 1000000
        ASSERT_EQ $a 1_000_000

        # Unary and binary minus over grouped literals. Negative
        # expectations bind first: a bare `-1000` in assert position
        # parses as subtraction, like every other negative there.
        LET $u: INT = -1_000
        LET $neg: INT = 0 - 1_000
        LET $e: INT = 0 - 1_000
        ASSERT_EQ $u $e
        ASSERT_EQ $neg $e

        # Grouped operands fold through arithmetic.
        LET $sum: INT = 1_000_000 + 2_500_000
        ASSERT_EQ $sum 3_500_000
        LET $scaled: INT = 2_000 * 3_000
        ASSERT_EQ $scaled 6_000_000

        # Grouping rides fractions through arithmetic too. Negative
        # expectations bind first, like integers above.
        LET $f: FLOAT = 1_024.768 + 1_000.232
        ASSERT_EQ $f 2025.0
        LET $nf: FLOAT = 0.0 - 1_024.5
        LET $enf: FLOAT = 0.0 - 1024.5
        ASSERT_EQ $nf $enf
        LET $nu: FLOAT = -1_024.25
        LET $enu: FLOAT = 0.0 - 1024.25
        ASSERT_EQ $nu $enu

        # Parsed units join arithmetic at full precision.
        LET $cap: INT = PARSE_BYTE_COUNT("1MB") + 500_000
        ASSERT_EQ $cap 1_500_000
        LET $pretty: STRING = FORMAT_BYTE_COUNT($cap)
        ASSERT_EQ $pretty "1500KB"
        LET $back: INT = PARSE_BYTE_COUNT($pretty)
        ASSERT_EQ $back $cap

        # Durations pair the same way.
        LET $ms: INT = PARSE_DURATION("1m") + 30_000
        ASSERT_EQ $ms 90_000
        LET $dur: STRING = FORMAT_DURATION($ms)
        ASSERT_EQ $dur "90s"
        LET $msback: INT = PARSE_DURATION($dur)
        ASSERT_EQ $msback $ms

        # String conversions accept grouped and signed spellings.
        LET $from_grouped: INT = INT("1_000_000")
        ASSERT_EQ $from_grouped 1000000
        LET $from_signed: INT = INT("-1_000")
        ASSERT_EQ $from_signed $e
        LET $from_plus: INT = INT("+1_000")
        ASSERT_EQ $from_plus 1000
    "#};
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let steps = oxdock_core::parse_script(script).unwrap();
    run_steps_without_snapshot(&root, &steps).unwrap();
}

// ---------------------------------------------------------------------------
// Archive interop with system tar, both directions.
// ---------------------------------------------------------------------------

/// The deployment handshake, proven instead of assumed: DSL-packed
/// archives must unpack under system `tar` (the installer stubs do
/// this), and system-packed archives must unpack under `UNARCHIVE`
/// (releases pack this way). Modes ride along, so staged engines stay
/// runnable. System `tar` ships on every supported platform; missing
/// it fails loudly like a missing `git`.
#[test]
#[cfg_attr(
    miri,
    ignore = "spawns live processes and needs system tar for the handshake"
)]
fn archive_interoperates_with_system_tar() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    // Probe the prerequisite loudly instead of assuming it: a missing
    // `tar` fails naming the tool, not with a cryptic spawn error.
    let probe = indoc! {r#"
        IMPORT [STD]
        WORKSPACE SYSTEM
        LET $has_tar: BOOL = IS_EXEC("tar")
        ASSERT_EQ $has_tar true
    "#};
    run_steps_without_snapshot(&root, &oxdock_core::parse_script(probe).unwrap()).unwrap();

    let seed = indoc! {r#"
        WRITE bundle/app.txt app-payload
        WRITE bundle/nested/deep.txt deep-payload
        WRITE bundle/tool.sh tool-payload
    "#};
    run_steps_without_snapshot(&root, &oxdock_core::parse_script(seed).unwrap()).unwrap();

    // Seed the executable bit through the resolver: the script cannot
    // pause mid-run, so modes stage between two runs over one root.
    let seeder = PathResolver::new(root.as_path(), root.as_path()).unwrap();
    seeder
        .set_permissions_mode_unix(&root.join("bundle/tool.sh").unwrap(), 0o755)
        .unwrap();

    // DSL packs, system tar unpacks: the stub handshake.
    let pack = indoc! {r#"
        ARCHIVE bundle bundle.tar.gz
        MKDIR sys-out
        RUN ["tar", "-xzf", "bundle.tar.gz", "-C", "sys-out"]
        LET $body: STRING = READ sys-out/app.txt
        ASSERT_EQ $body "app-payload"
        LET $deep: STRING = READ sys-out/nested/deep.txt
        ASSERT_EQ $deep "deep-payload"
    "#};
    run_steps_without_snapshot(&root, &oxdock_core::parse_script(pack).unwrap()).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let tool = root.join("sys-out/tool.sh").unwrap();
        let mode = seeder.metadata(&tool).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o755,
            "staged engines must stay runnable, got {mode:o}"
        );
    }

    // System packs, DSL unpacks: the release handshake, `./`-prefixed
    // members included.
    let unpack = indoc! {r#"
        MKDIR sys-src
        WRITE sys-src/note.txt sys-note
        RUN ["tar", "-czf", "sys.tar.gz", "-C", "sys-src", "./note.txt"]
        UNARCHIVE sys.tar.gz dsl-out
        LET $note: STRING = READ dsl-out/note.txt
        ASSERT_EQ $note "sys-note"
    "#};
    run_steps_without_snapshot(&root, &oxdock_core::parse_script(unpack).unwrap()).unwrap();
}

#[allow(clippy::disallowed_types)]
fn seed_symlink(target: &str, link: &std::path::Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("seed symlink");
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(target, link).expect("seed symlink");
    #[cfg(not(any(unix, windows)))]
    let _ = (target, link);
}

/// Symlink members round-trip through ARCHIVE -> UNARCHIVE
/// with link text verbatim (relative targets stay relative, so
/// extracted trees remain relocatable), and a hardlink member
/// from system tar materializes as a link to the extracted file.
#[test]
#[cfg_attr(
    miri,
    ignore = "needs host symlink creation; blocked under Miri isolation"
)]
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn archive_round_trip_preserves_symlinks_and_hardlink() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    if !can_create_symlinks(root.as_path()) {
        eprintln!("skipping: symlink creation unavailable on this host");
        return;
    }

    let seed = indoc! {r#"
        WRITE bundle/real.txt link-payload
        WRITE bundle/lib.so.1.0 lib-payload
        WRITE bundle/sub/deep.txt deep-payload
    "#};
    run_steps_without_snapshot(&root, &oxdock_core::parse_script(seed).unwrap()).unwrap();
    // Links seed host-side between runs (std symlink/hard_link
    // work on every platform; the privilege gate above already
    // proved this host can create them).
    seed_symlink("real.txt", root.join("bundle/alias.txt").unwrap().as_path());
    seed_symlink("lib.so.1.0", root.join("bundle/lib.so").unwrap().as_path());
    seed_symlink(
        "../lib.so.1.0",
        root.join("bundle/sub/lib-link.so").unwrap().as_path(),
    );
    std::fs::hard_link(
        root.join("bundle/real.txt").unwrap().as_path(),
        root.join("bundle/hard.txt").unwrap().as_path(),
    )
    .expect("seed hardlink");

    let round_trip = indoc! {r#"
        ARCHIVE bundle links.tar.gz
        UNARCHIVE links.tar.gz restored
        LET $a: STRING = READ restored/alias.txt
        ASSERT_EQ $a "link-payload"
        LET $l: STRING = READ restored/lib.so
        ASSERT_EQ $l "lib-payload"
        LET $d: STRING = READ restored/sub/lib-link.so
        ASSERT_EQ $d "lib-payload"
        LET $h: STRING = READ restored/hard.txt
        ASSERT_EQ $h "link-payload"
    "#};
    run_steps_without_snapshot(&root, &oxdock_core::parse_script(round_trip).unwrap()).unwrap();

    // Raw std join: GuardedPath::join would resolve the restored
    // link to its target before metadata could see the link.
    let alias = root.as_path().join("restored/alias.txt");
    assert!(
        std::fs::symlink_metadata(&alias)
            .unwrap()
            .file_type()
            .is_symlink(),
        "alias must restore as a symlink, not a copy"
    );
    {
        // Cross-platform hardlink identity via the resolver's
        // link-id probe (Unix dev+ino, Windows volume+file index).
        let fs = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
        let real = root.join("restored/real.txt").unwrap();
        let hard = root.join("restored/hard.txt").unwrap();
        let real_id = fs.file_link_id(&real).unwrap();
        assert!(real_id.is_some(), "restored real.txt must report a link id");
        assert_eq!(
            real_id,
            fs.file_link_id(&hard).unwrap(),
            "DSL-packed hardlink member must link, not copy"
        );
    }

    // Hardlink members also arrive via system tar (the other
    // packer in the handshake); UNARCHIVE materializes both.
    let sys_pack = indoc! {r#"
        RUN ["tar", "-czf", "syslinks.tar.gz", "bundle"]
        UNARCHIVE syslinks.tar.gz sysrestored
        LET $h: STRING = READ sysrestored/bundle/hard.txt
        ASSERT_EQ $h "link-payload"
    "#};
    run_steps_without_snapshot(&root, &oxdock_core::parse_script(sys_pack).unwrap()).unwrap();

    {
        let fs = PathResolver::new_guarded(root.clone(), root.clone()).unwrap();
        let real = root.join("sysrestored/bundle/real.txt").unwrap();
        let hard = root.join("sysrestored/bundle/hard.txt").unwrap();
        let real_id = fs.file_link_id(&real).unwrap();
        assert!(real_id.is_some(), "restored real.txt must report a link id");
        assert_eq!(
            real_id,
            fs.file_link_id(&hard).unwrap(),
            "hardlink member must link, not copy"
        );
    }
}

/// Escaping and absolute symlink targets refuse at UNARCHIVE
/// naming the member; packing them verbatim is fine.
#[test]
#[cfg_attr(
    miri,
    ignore = "needs host symlink creation; blocked under Miri isolation"
)]
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn unarchive_refuses_escaping_and_absolute_symlinks() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    if !can_create_symlinks(root.as_path()) {
        eprintln!("skipping: symlink creation unavailable on this host");
        return;
    }

    // DSL ARCHIVE packs the link verbatim; UNARCHIVE is the wall.
    let escape = indoc! {r#"
        WRITE bundle/real.txt x
    "#};
    run_steps_without_snapshot(&root, &oxdock_core::parse_script(escape).unwrap()).unwrap();
    seed_symlink(
        "../outside.txt",
        root.join("bundle/escape.txt").unwrap().as_path(),
    );
    let pack_escape = indoc! {r#"
        ARCHIVE bundle escape.tar.gz
    "#};
    run_steps_without_snapshot(&root, &oxdock_core::parse_script(pack_escape).unwrap()).unwrap();
    let unpack = indoc! {r#"
        UNARCHIVE escape.tar.gz out
    "#};
    let err =
        run_steps_without_snapshot(&root, &oxdock_core::parse_script(unpack).unwrap()).unwrap_err();
    assert!(
        err.to_string().contains("escape.txt"),
        "refusal must name the member: {err}"
    );

    let absolute_seed = indoc! {r#"
        WRITE bundle2/real.txt x
    "#};
    run_steps_without_snapshot(&root, &oxdock_core::parse_script(absolute_seed).unwrap()).unwrap();
    let outside_abs = root
        .as_path()
        .parent()
        .expect("temp root has a parent")
        .join("outside.txt");
    seed_symlink(
        &outside_abs.to_string_lossy(),
        root.join("bundle2/abs.txt").unwrap().as_path(),
    );
    let absolute = indoc! {r#"
        ARCHIVE bundle2 absolute.tar.gz
    "#};
    run_steps_without_snapshot(&root, &oxdock_core::parse_script(absolute).unwrap()).unwrap();
    let unpack = indoc! {r#"
        UNARCHIVE absolute.tar.gz out2
    "#};
    let err =
        run_steps_without_snapshot(&root, &oxdock_core::parse_script(unpack).unwrap()).unwrap_err();
    assert!(
        err.to_string().contains("abs.txt"),
        "refusal must name the member: {err}"
    );
}

// ---------------------------------------------------------------------------
// Compile-time StepKind exhaustiveness check
// ---------------------------------------------------------------------------

/// When a new `StepKind` variant is added, the compiler will error here until
/// the match is updated : enforcing that every variant has test coverage.
fn _assert_step_kind_exhaustiveness(kind: &StepKind) {
    match kind {
        StepKind::Workdir(_) => {}
        StepKind::Workspace(_) => {}
        StepKind::Env { .. } => {}
        StepKind::InheritEnv { .. } => {}
        StepKind::Run(_) => {}
        StepKind::RunExec { .. } => {}
        StepKind::Echo(_) => {}
        StepKind::EchoStderr(_) => {}
        StepKind::AsyncBlock { .. } => {}
        StepKind::Copy { .. } => {}
        StepKind::CopyGit { .. } => {}
        StepKind::Symlink { .. } => {}
        StepKind::Mkdir(_) => {}
        StepKind::Install { .. } => {}
        StepKind::SetExecutable { .. } => {}
        StepKind::Archive { .. } => {}
        StepKind::Unarchive { .. } => {}
        StepKind::Ls(_) => {}
        StepKind::Read(_) => {}
        StepKind::ReadLine { .. } => {}
        StepKind::Prompt { .. } => {}
        StepKind::Write { .. } => {}
        StepKind::Append { .. } => {}
        StepKind::AppendLine { .. } => {}
        StepKind::Remove { .. } => {}
        StepKind::Expand { .. } => {}
        StepKind::AssertEq { .. } => {}
        StepKind::AssertNe { .. } => {}
        StepKind::AssertContains { .. } => {}
        StepKind::WithIo { .. } => {}
        StepKind::WithIoBlock { .. } => {}
        StepKind::Exit(_) => {}
        StepKind::Fail { .. } => {}
        StepKind::For { .. } => {}
        StepKind::If { .. } => {}
        StepKind::Switch { .. } => {}
        StepKind::Bind { .. } => {}
        StepKind::Set { .. } => {}
        StepKind::Await { .. } => {}
        StepKind::Cancel { .. } => {}
        StepKind::Timeout { .. } => {}
        StepKind::Isolated { .. } => {}
        StepKind::IsolatedInheritEnv { .. } => {}
        StepKind::RemoteBlock { .. } => {}
        StepKind::Sleep { .. } => {}
        StepKind::ListAppend { .. } => {}
        StepKind::FuncDef { .. } => {}
        StepKind::Call { .. } => {}
        StepKind::Return { .. } => {}
        StepKind::ImportFile { .. } => {}
        StepKind::ImportFuncs { .. } => {}
        StepKind::While { .. } => {}
        StepKind::Break => {}
        StepKind::Continue => {}
        StepKind::TypeAlias { .. } => {}
    }
}

#[test]
fn step_kind_exhaustiveness_check() {
    // Trigger compile-time exhaustiveness: if a new StepKind variant is added
    // without updating _assert_step_kind_exhaustiveness, this will fail to compile.
    _assert_step_kind_exhaustiveness(&StepKind::Break);
}

// ---------------------------------------------------------------------------
// Anonymous ASYNC admission control
// ---------------------------------------------------------------------------

#[test]
#[cfg_attr(miri, ignore = "spawns real background worker threads")]
fn anonymous_spawn_storm_hits_concurrency_limit() {
    use oxdock_core::MAX_RUNNING_TASKS;
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let mut script = String::new();
    for _ in 0..=MAX_RUNNING_TASKS {
        script.push_str("ASYNC { SLEEP 30s }\n");
    }
    let err = run_script(&root, &script).expect_err("65th anonymous spawn must refuse");
    assert!(
        err.to_string().contains("concurrency limit exceeded"),
        "{err:#}"
    );
}

// ---------------------------------------------------------------------------
// CANCEL
// ---------------------------------------------------------------------------

#[test]
#[cfg_attr(miri, ignore = "CANCEL joins real background threads")]
fn cancel_blocks_and_await_reports_cancelled() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $t: HANDLE<VOID> = ASYNC SLEEP 30s
        CANCEL $t
        WRITE "resumed.txt" "ok"
        AWAIT $t
    "#};
    let err = run_script(&root, script).expect_err("AWAIT after CANCEL must fail");
    let msg = err.to_string();
    assert!(msg.contains("cancelled"), "{msg}");
    // Blocking CANCEL returns deterministically, so the pipeline continues
    // to the next step instead of hanging on the 30s SLEEP.
    assert!(
        exists(&root, "resumed.txt"),
        "pipeline must resume after CANCEL"
    );
}

#[test]
#[cfg_attr(miri, ignore = "CANCEL joins real background threads")]
fn cancel_double_reports_already_cancelled() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $t: HANDLE<VOID> = ASYNC SLEEP 30s
        CANCEL $t
        CANCEL $t
    "#};
    let err = run_script(&root, script).expect_err("second CANCEL must fail");
    assert!(err.to_string().contains("already cancelled"), "{err}");
}

#[test]
#[cfg_attr(miri, ignore = "AWAIT joins real background threads")]
fn cancel_previously_awaited_task_fails() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(
        &root,
        indoc! {r#"
            LET $t: HANDLE<VOID> = ASYNC ECHO hi
            AWAIT $t
            CANCEL $t
        "#},
    )
    .expect_err("CANCEL after AWAIT must fail");
    assert!(
        err.to_string()
            .contains("already been awaited or does not exist"),
        "{err}"
    );
}

// ---------------------------------------------------------------------------
// LIST_APPEND plus AWAIT on a LIST of HANDLEs (worker pools)
// ---------------------------------------------------------------------------

#[test]
fn list_append_mutates_binding_in_place() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $items: LIST<STRING> = []
        LIST_APPEND $items "first"
        LIST_APPEND $items "second"
        LET $want: LIST<STRING> = ["first", "second"]
        ASSERT_EQ $items $want
    "#};
    run_script(&root, script).expect("list append mutates");
}

#[test]
fn list_append_detaches_shared_buffer() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $a: LIST<STRING> = ["1"]
        LET $b: LIST<STRING> = $a
        LIST_APPEND $a "2"
        LET $want_a: LIST<STRING> = ["1", "2"]
        LET $want_b: LIST<STRING> = ["1"]
        ASSERT_EQ $a $want_a
        ASSERT_EQ $b $want_b
    "#};
    run_script(&root, script).expect("shared append detaches");
}

#[test]
fn map_set_returns_new_map_without_aliasing() {
    // `MAP_SET` mints a fresh MAP: the source keeps its shape, so
    // sharing a buffer never surfaces as aliasing at script level.
    // (There is no in-place MAP mutation; `LIST_APPEND` is the only
    // script-visible write, pinned above.)
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $a: MAP<ANY> = {x: 1}
        LET $b: MAP<ANY> = MAP_SET($a, "y", 2)
        ASSERT_EQ $b.y 2
        ASSERT_EQ $b.x 1
        ASSERT_EQ $a.x 1
        LET $has_y: BOOL = HAS_KEY($a, "y")
        ASSERT_EQ $has_y false
        LET $s: STRING = "test"
        LET $m2: MAP<ANY> = {a: $s}
        $s = "changed"
        ASSERT_EQ $m2.a "test"
    "#};
    run_script(&root, script).expect("map set does not alias source");
}

#[test]
fn list_append_accumulates_in_a_loop() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $items: LIST<INT> = []
        LET $w: INT = 0
        WHILE $w < 3 {
            LIST_APPEND $items $w
            $w = $w + 1
        }
        LET $want: LIST<INT> = [0, 1, 2]
        ASSERT_EQ $items $want
    "#};
    run_script(&root, script).expect("loop accumulation works");
}

#[test]
fn list_append_rejects_non_list_binding() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $s: STRING = "nope"
        LIST_APPEND $s 1
    "#};
    let err = run_script(&root, script).expect_err("non-list append must fail");
    assert!(err.to_string().contains("not LIST"), "{err}");
}

#[test]
fn list_append_rejects_undeclared_variable() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LIST_APPEND $missing 1
    "#};
    let err = run_script(&root, script).expect_err("undeclared append must fail");
    assert!(err.to_string().contains("undefined variable"), "{err}");
}

// ---------------------------------------------------------------------------
// SEMAPHORE admission control
// ---------------------------------------------------------------------------

#[test]
fn semaphore_admits_to_cap_then_rejects() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $max: INT = 2
        LET $sem: SEMAPHORE = SEMAPHORE_NEW($max)
        LET $first: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
        LET $second: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
        LET $third: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
        LET $h1: BOOL = $first.held
        LET $h2: BOOL = $second.held
        LET $h3: BOOL = $third.held
        ASSERT_EQ $h1 true
        ASSERT_EQ $h2 true
        ASSERT_EQ $h3 false
        LET $free: INT = SEMAPHORE_AVAILABLE($sem)
        ASSERT_EQ $free 0
        LET $active: INT = $max - SEMAPHORE_AVAILABLE($sem)
        ASSERT_EQ $active 2
        WRITE first.txt "{{ $first.permit }}"
    "#};
    let err = run_script(&root, script).expect_err("permit must not render as text");
    assert!(
        err.to_string().contains("cannot render PERMIT as STRING"),
        "unexpected error: {err}"
    );
}

#[test]
fn semaphore_miss_carries_no_permit_key() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $sem: SEMAPHORE = SEMAPHORE_NEW(1)
        LET $only: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
        LET $miss: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
        LET $permit: PERMIT = $only.permit
        LET $late: PERMIT = $miss.permit
    "#};
    let err = run_script(&root, script).expect_err("miss has no permit key");
    assert!(err.to_string().contains("Key 'permit' not found"), "{err}");
}

#[test]
fn semaphore_iteration_scope_exit_releases() {
    // Each FOR iteration is a scope: permits bound inside drop at the
    // iteration boundary, so a cap-1 semaphore admits every iteration.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $sem: SEMAPHORE = SEMAPHORE_NEW(1)
        FOR $i: INT IN [1, 2, 3] {
            LET $acq: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
            LET $held: BOOL = $acq.held
            ASSERT_EQ $held true
            LET $permit: PERMIT = $acq.permit
        }
        LET $free: INT = SEMAPHORE_AVAILABLE($sem)
        ASSERT_EQ $free 1
    "#};
    run_script(&root, script).expect("iteration scopes release");
}

#[test]
fn semaphore_worker_return_releases() {
    // The permit rides scope capture into ASYNC; worker return drops the
    // forked state, so the main flow re-acquires with no cleanup code.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $sem: SEMAPHORE = SEMAPHORE_NEW(1)
        LET $t: HANDLE<BOOL> = ASYNC {
            LET $acq: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
            LET $permit: PERMIT = $acq.permit
            RETURN $acq.held
        }
        LET $held: BOOL = AWAIT $t
        ASSERT_EQ $held true
        LET $re: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
        LET $reheld: BOOL = $re.held
        ASSERT_EQ $reheld true
    "#};
    run_script(&root, script).expect("worker return releases");
}

#[test]
fn semaphore_rejects_bad_construction_and_types() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    for script in [
        indoc! {r#"
            IMPORT [STD]
            LET $s: SEMAPHORE = SEMAPHORE_NEW(0)
        "#},
        indoc! {r#"
            IMPORT [STD]
            LET $s: SEMAPHORE = SEMAPHORE_NEW(-3)
        "#},
        indoc! {r#"
            IMPORT [STD]
            LET $m: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE("nope")
        "#},
        indoc! {r#"
            IMPORT [STD]
            LET $f: INT = SEMAPHORE_AVAILABLE(42)
        "#},
        indoc! {r#"
            IMPORT [STD]
            LET $s: SEMAPHORE = "nope"
        "#},
    ] {
        let err = run_script(&root, script).expect_err("bad semaphore use must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("SEMAPHORE_NEW() requires a positive max")
                || msg.contains("must be a SEMAPHORE")
                || msg.contains("TypeMismatch"),
            "{msg}"
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "CANCEL joins real background threads")]
fn semaphore_cancel_releases_the_permit() {
    // Blocking CANCEL joins the worker, so its frame (and the permit
    // clone) is gone before CANCEL returns: re-acquire is deterministic.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $sem: SEMAPHORE = SEMAPHORE_NEW(1)
        LET $t: HANDLE<VOID> = ASYNC {
            LET $acq: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
            LET $permit: PERMIT = $acq.permit
            WRITE holding.txt "yes"
            SLEEP 30s
        }
        SLEEP 2s
        CANCEL $t
        LET $re: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
        LET $held: BOOL = $re.held
        ASSERT_EQ $held true
    "#};
    run_script(&root, script).expect("cancel releases");
    assert_eq!(read_trimmed(&root.join("holding.txt").unwrap()), "yes");
}

#[test]
fn semaphore_worker_error_releases_the_permit() {
    // Join on state, not on time: poll the worker to `finished` (a
    // SLEEP-based join races the worker under Miri, where virtual
    // time need not track worker progress), then re-acquire. The
    // failing worker is never awaited, so its error surfaces at the
    // end-of-pipeline reap instead: the script fails overall, but the
    // marker written after re-acquire proves the permit dropped on the
    // error unwind first.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $sem: SEMAPHORE = SEMAPHORE_NEW(1)
        LET $t: HANDLE<STRING> = ASYNC {
            LET $acq: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
            LET $permit: PERMIT = $acq.permit
            WRITE holding.txt "yes"
            ASSERT_EQ 1 2
            RETURN "unreached"
        }
        LET $running: BOOL = true
        WHILE $running {
            LET $p: MAP<ANY> = TASK_POLL($t)
            IF $p.state == "finished" {
                $running = false
            }
            IF $running {
                SLEEP 10ms
            }
        }
        LET $re: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
        WRITE released.txt "{{ $re.held }}"
    "#};
    let err = run_script(&root, script).expect_err("worker error must fail the script");
    assert!(err.to_string().contains("ASSERT_EQ mismatch"), "{err}");
    assert_eq!(read_trimmed(&root.join("holding.txt").unwrap()), "yes");
    assert_eq!(read_trimmed(&root.join("released.txt").unwrap()), "true");
}

#[test]
fn if_branch_env_reverts_on_exit() {
    // Blocks scope ENV: an assignment inside IF reverts when the branch
    // exits, like every other block scope.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        ENV MODE=production
        LET $flag: BOOL = true
        IF $flag {
            ENV MODE=staging
            WRITE inner.txt "{{ env:MODE }}"
        }
        WRITE outer.txt "{{ env:MODE }}"
        LET $inner_body: STRING = READ inner.txt
        LET $outer_body: STRING = READ outer.txt
        ASSERT_EQ $inner_body "staging"
        ASSERT_EQ $outer_body "production"
    "#};
    run_script(&root, script).expect("if env reverts");
}

#[test]
fn async_captures_unreferenced_bindings() {
    // Forking copies the whole environment: a worker holds clones of
    // every live binding whether or not its body names them. The permit
    // below is never referenced inside the worker, yet the slot stays
    // held past the spawner's scope exit and frees on task return.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $sem: SEMAPHORE = SEMAPHORE_NEW(1)
        LET $w: HANDLE<VOID> = {
            LET $acq: MAP<held: BOOL, permit?: PERMIT> = SEMAPHORE_TRY_ACQUIRE($sem)
            LET $permit: PERMIT = $acq.permit
            LET $inner: HANDLE<VOID> = ASYNC {
                SLEEP 5s
            }
            RETURN $inner
        }
        LET $during: INT = SEMAPHORE_AVAILABLE($sem)
        WRITE during.txt "{{ $during }}"
        AWAIT $w
        LET $after: INT = SEMAPHORE_AVAILABLE($sem)
        WRITE after.txt "{{ $after }}"
    "#};
    run_script(&root, script).expect("unreferenced capture holds");
    assert_eq!(read_trimmed(&root.join("during.txt").unwrap()), "0");
    assert_eq!(read_trimmed(&root.join("after.txt").unwrap()), "1");
}

#[test]
fn is_terminal_reports_bool_for_each_stream() {
    // The bit follows the harness stdio (captured under cargo test, so
    // normally false): assert the BOOL shape and determinism, not the bit.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $out: BOOL = IS_TERMINAL("stdout")
        LET $out_again: BOOL = IS_TERMINAL("stdout")
        ASSERT_EQ $out $out_again
        LET $in: BOOL = IS_TERMINAL("stdin")
        LET $err: BOOL = IS_TERMINAL("stderr")
    "#};
    run_script(&root, script).expect("terminal checks run");
}

#[test]
fn is_terminal_rejects_unknown_streams() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $t: BOOL = IS_TERMINAL("usb0")
    "#};
    let err = run_script(&root, script).expect_err("unknown stream must fail");
    assert!(
        err.to_string()
            .contains("expected `\"stdin\" | \"stdout\" | \"stderr\"`, got `\"usb0\"`"),
        "{err}"
    );
}

#[test]
fn is_terminal_rejects_wrong_case() {
    // Stream names match exactly: no case folding, so `STDOUT` bails
    // rather than silently meaning `stdout`.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $t: BOOL = IS_TERMINAL("STDOUT")
    "#};
    let err = run_script(&root, script).expect_err("wrong case must fail");
    assert!(
        err.to_string()
            .contains("expected `\"stdin\" | \"stdout\" | \"stderr\"`, got `\"STDOUT\"`"),
        "{err}"
    );
}

#[test]
fn is_terminal_inside_with_io_redirection_is_false() {
    // Bound streams are never terminals, even when the parent runner
    // itself sits on a TTY: the query answers for the step's bindings,
    // not the process fds. Each leg writes its verdict to a file so the
    // harness asserts values, not harness stdio.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $p: PIPE
        LET $q: PIPE
        LET $r: PIPE
        LET $t_out: BOOL = true
        LET $t_in: BOOL = true
        LET $t_err: BOOL = true
        WITH_IO [stdout=$p] {
            $t_out = IS_TERMINAL("stdout")
        }
        WITH_IO [stdin=$q] {
            $t_in = IS_TERMINAL("stdin")
        }
        WITH_IO [stderr=$r] {
            $t_err = IS_TERMINAL("stderr")
        }
        ASSERT_EQ $t_out false
        ASSERT_EQ $t_in false
        ASSERT_EQ $t_err false
    "#};
    run_script(&root, script).expect("redirected checks run");
}

#[test]
#[cfg_attr(miri, ignore = "AWAIT joins real background threads")]
fn await_list_joins_worker_pool() {
    // The proto multi-connection shape: collect ASYNC handles with
    // LIST_APPEND in a loop, then join the group with one AWAIT. Task outputs stream to
    // the parent in completion order, so the assertion sorts first.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $workers: LIST<ANY> = []
        LET $w: INT = 0
        WHILE $w < 3 {
            LET $h: HANDLE<VOID> = ASYNC { ECHO "worker {{ $w }}" }
            LIST_APPEND $workers $h
            $w = $w + 1
        }
        AWAIT $workers
    "#};
    let steps = oxdock_core::parse_script(script).unwrap();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let mut io_cfg = oxdock_core::ExecIo::new();
    io_cfg.set_stdout(Some(captured.clone()));
    run_steps_with_context_result_with_io(&root, &root, &steps, io_cfg).unwrap();
    let mut lines: Vec<String> = String::from_utf8(captured.lock().unwrap().clone())
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    lines.sort();
    assert_eq!(lines, vec!["worker 0", "worker 1", "worker 2"]);
}

#[test]
#[cfg_attr(miri, ignore = "AWAIT joins real background threads")]
fn await_empty_list_is_noop() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $workers: LIST<ANY> = []
        AWAIT $workers
        WRITE "resumed.txt" "ok"
    "#};
    run_script(&root, script).expect("empty await runs");
    assert_eq!(read_trimmed(&root.join("resumed.txt").unwrap()), "ok");
}

#[test]
#[cfg_attr(miri, ignore = "AWAIT joins real background threads")]
fn await_list_rejects_non_handle_member() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $t: HANDLE<VOID> = ASYNC ECHO hi
        LET $workers: LIST<ANY> = []
        LIST_APPEND $workers $t
        LIST_APPEND $workers 1
        AWAIT $workers
    "#};
    let err = run_script(&root, script).expect_err("non-handle member must fail");
    assert!(err.to_string().contains("is not a task handle"), "{err}");
}

#[test]
fn await_scalar_non_handle_still_bails() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(
        &root,
        indoc! {r#"
            LET $n: INT = 1
            AWAIT $n
        "#},
    )
    .expect_err("scalar await must fail");
    assert!(err.to_string().contains("is not a task handle"), "{err}");
}

#[test]
#[cfg_attr(miri, ignore = "AWAIT joins real background threads")]
fn await_list_twice_reports_already_awaited() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $t: HANDLE<VOID> = ASYNC ECHO hi
        LET $workers: LIST<ANY> = []
        LIST_APPEND $workers $t
        AWAIT $workers
        AWAIT $workers
    "#};
    let err = run_script(&root, script).expect_err("second group await must fail");
    assert!(err.to_string().contains("already been awaited"), "{err}");
}

#[test]
#[cfg_attr(miri, ignore = "TIMEOUT preemption Zhang real background threads")]
fn timeout_preempts_hung_await() {
    use std::time::{Duration, Instant};
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $t: HANDLE<VOID> = ASYNC SLEEP 30s
        TIMEOUT 500ms AWAIT $t
    "#};
    let start = Instant::now();
    let err = run_script(&root, script).expect_err("hung AWAIT must time out");
    let elapsed = start.elapsed();
    assert!(err.to_string().contains("TIMEOUT"), "{err}");
    assert!(
        elapsed < Duration::from_secs(10),
        "TIMEOUT must preempt the hung task promptly, took {elapsed:?}"
    );
}

#[test]
fn async_task_failure_preserves_error_chain() {
    // The same failure must render the same causal chain on the main flow
    // and across an ASYNC boundary: the task join re-emits the preserved
    // error, it must not amputate `Caused by` layers.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let direct = run_script(&root, "READ missing.txt\n").expect_err("missing file must fail");
    let direct_chain = format!("{direct:#}");
    // Under Miri the workspace uses a synthetic snapshot filesystem, so a
    // missing file surfaces as `missing file <rel>` with no OS `ENOENT`
    // layer and no `for reading` open context.
    #[cfg(miri)]
    let leaf = "missing file";
    #[cfg(all(unix, not(miri)))]
    let leaf = "No such file or directory";
    #[cfg(all(windows, not(miri)))]
    let leaf = "cannot find the file";
    assert!(
        direct_chain.contains("failed to open") && direct_chain.contains(leaf),
        "direct failure must carry a two-layer chain, got: {direct_chain}"
    );
    let via_task = run_script(
        &root,
        indoc! {r#"
            LET $t: HANDLE<VOID> = ASYNC READ missing.txt
            AWAIT $t
        "#},
    )
    .expect_err("task failure must propagate");
    // The join re-emits the preserved error flattened into one message,
    // so every causal layer must appear inline (no `causes:` structure
    // survives, but no layer may go missing either).
    let task_chain = format!("{via_task:#}");
    #[cfg(miri)]
    assert!(
        task_chain.contains("failed to open") && task_chain.contains(leaf),
        "task boundary must preserve every causal layer.\ndirect: {direct_chain}\ntask:   {task_chain}"
    );
    #[cfg(not(miri))]
    assert!(
        task_chain.contains("failed to open")
            && task_chain.contains("for reading")
            && task_chain.contains(leaf),
        "task boundary must preserve every causal layer.\ndirect: {direct_chain}\ntask:   {task_chain}"
    );
}

#[test]
#[cfg_attr(miri, ignore = "concurrent CANCEL/AWAIT Zhang real background threads")]
fn concurrent_cancel_and_await_race() {
    // A background thread CANCELs while the main thread AWAITs the same
    // task. Every outcome must report cancellation : never TaskNotFound.
    let script = indoc! {r#"
        LET $t: HANDLE<VOID> = ASYNC SLEEP 30s
        ASYNC {
            CANCEL $t
        }
        AWAIT $t
    "#};
    for _ in 0..20 {
        let temp = GuardedPath::tempdir().unwrap();
        let root = guard_root(&temp);
        let err = run_script(&root, script).expect_err("race must end in cancellation");
        let msg = err.to_string();
        assert!(msg.contains("cancelled"), "{msg}");
        assert!(!msg.contains("not found"), "{msg}");
    }
}

#[test]
#[cfg_attr(miri, ignore = "concurrent CANCEL/AWAIT Zhang real background threads")]
fn concurrent_cancel_blocks_until_dead() {
    // The cancelled task would write leak.txt after its SLEEP; a blocking
    // CANCEL guarantees the write never happens and the script settles
    // well before the SLEEP elapses.
    use std::time::{Duration, Instant};
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $t: HANDLE<VOID> = ASYNC {
            SLEEP 5s
            WRITE "leak.txt" "leaked"
        }
        ASYNC {
            CANCEL $t
        }
        AWAIT $t
    "#};
    let start = Instant::now();
    let err = run_script(&root, script).expect_err("race must end in cancellation");
    let elapsed = start.elapsed();
    assert!(err.to_string().contains("cancelled"), "{err}");
    assert!(
        elapsed < Duration::from_secs(4),
        "CANCEL must settle before the 5s SLEEP elapses, took {elapsed:?}"
    );
    assert!(
        !exists(&root, "leak.txt"),
        "cancelled task must not write after CANCEL"
    );
}

// ---------------------------------------------------------------------------
// APPEND
// ---------------------------------------------------------------------------

#[test]
fn append_concatenates_content() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            APPEND note.txt "hello"
            APPEND note.txt "world"
        "#},
    )
    .expect("append passes");
    assert_eq!(read_trimmed(&root.join("note.txt").unwrap()), "helloworld");
}

// ---------------------------------------------------------------------------
// ASSIGN (LET)
// ---------------------------------------------------------------------------

#[test]
fn assign_and_interpolate() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let scope = run_script_with_scope(&root, "LET $msg: STRING = hello\n").expect("assign passes");
    assert_eq!(scope["msg"], Value::string("hello".to_string()));
}

// ---------------------------------------------------------------------------
// FOR loop
// ---------------------------------------------------------------------------

#[test]
fn for_loop_iterates_array() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FOR $f: STRING IN ["a", "b", "c"] {
            WRITE "{{ $f }}.txt" "{{ $f }}"
        }
    "#};
    run_script(&root, script).expect("for loop passes");
    assert_eq!(read_trimmed(&root.join("a.txt").unwrap()), "a");
    assert_eq!(read_trimmed(&root.join("b.txt").unwrap()), "b");
    assert_eq!(read_trimmed(&root.join("c.txt").unwrap()), "c");
}

// ---------------------------------------------------------------------------
// IF statement
// ---------------------------------------------------------------------------

#[test]
fn if_statement_conditional() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            IF true {
                WRITE result.txt "yes"
            }
        "#},
    )
    .expect("if true passes");
    assert_eq!(read_trimmed(&root.join("result.txt").unwrap()), "yes");
}

#[test]
fn if_statement_negation() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IF !false {
            WRITE inverted.txt "inverted"
        }
        IF !true {
            WRITE skipped.txt "nope"
        } ELSE {
            WRITE else.txt "fallback"
        }
        IF !!true {
            WRITE double.txt "double"
        }
    "#};
    run_script(&root, script).expect("if negation passes");
    assert_eq!(
        read_trimmed(&root.join("inverted.txt").unwrap()),
        "inverted"
    );
    assert_eq!(read_trimmed(&root.join("else.txt").unwrap()), "fallback");
    assert_eq!(read_trimmed(&root.join("double.txt").unwrap()), "double");
    assert!(!exists(&root, "skipped.txt"));
}

// ---------------------------------------------------------------------------
// Block scoping (blocks scope everything; only pipes and files cross)
// ---------------------------------------------------------------------------

#[test]
fn block_scopes_variables_env_and_workdir_while_leaking_files_and_pipes() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        MKDIR sub_outer
        MKDIR sub_outer/sub_inner
        LET $val: STRING = "outer_val"
        LET $inner_pipe: PIPE
        ENV APP_ENV="outer_env"
        WORKDIR sub_outer
        [bool:true] {
            LET $val: STRING = "inner_val"
            ENV APP_ENV="inner_env"
            WORKDIR sub_inner
            WRITE inner.txt $val
            WRITE env_inner.txt "{{ env:APP_ENV }}"
            WITH_IO [stdout=$inner_pipe] ECHO "from-block"
        }
        WRITE outer.txt $val
        WRITE env_outer.txt "{{ env:APP_ENV }}"
        WITH_IO [stdin=$inner_pipe] WRITE from_block.txt
        IF true {
            LET $branch: STRING = "branch_val"
            ENV BRANCH_ENV="branch_env"
        }
        WRITE branch_check.txt $val
    "#};
    run_script(&root, script).expect("scope isolation passes");

    // Inner block wrote inside 'sub_outer/sub_inner' using inner variables.
    let inner_dir = root.join("sub_outer").unwrap().join("sub_inner").unwrap();
    assert_eq!(
        read_trimmed(&inner_dir.join("inner.txt").unwrap()),
        "inner_val"
    );
    assert_eq!(
        read_trimmed(&inner_dir.join("env_inner.txt").unwrap()),
        "inner_env"
    );

    // Outer scope restored CWD to 'sub_outer' and reverted variables/env.
    let outer_dir = root.join("sub_outer").unwrap();
    assert_eq!(
        read_trimmed(&outer_dir.join("outer.txt").unwrap()),
        "outer_val"
    );
    assert_eq!(
        read_trimmed(&outer_dir.join("env_outer.txt").unwrap()),
        "outer_env"
    );
    // Pipes leak across the boundary: created inside, consumed outside.
    assert_eq!(
        read_trimmed(&outer_dir.join("from_block.txt").unwrap()),
        "from-block"
    );
    // IF branch mutations do not leak either.
    assert_eq!(
        read_trimmed(&outer_dir.join("branch_check.txt").unwrap()),
        "outer_val"
    );
}

#[test]
fn block_mutation_of_outer_variable_persists_across_types() {
    // `mutate_var` writes into the frame where the variable was declared,
    // so mutating an outer variable inside a block survives block exit.
    // Frames are type-generic: identical semantics for every type.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $n: INT = 5
        LET $s: STRING = "outer"
        LET $f: BOOL = false
        LET $r: FLOAT = 1.5
        [bool:true] {
            $n = 10
            $s = "inner"
            $f = true
            $r = 2.5
        }
        WRITE out.txt "{{ $n }}|{{ $s }}|{{ $f }}|{{ $r }}"
    "#};
    run_script(&root, script).expect("outer mutations persist");
    assert_eq!(
        read_trimmed(&root.join("out.txt").unwrap()),
        "10|inner|true|2.5"
    );
}

#[test]
fn block_inner_let_shadows_outer_mutation() {
    // Control case: LET inside the block declares in the inner frame, so
    // inner mutations hit the shadow and the outer value is intact after.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $x: INT = 5
        [bool:true] {
            LET $x: INT = 1
            $x = 2
            WRITE inner.txt "{{ $x }}"
        }
        WRITE outer.txt "{{ $x }}"
    "#};
    run_script(&root, script).expect("shadow control");
    assert_eq!(read_trimmed(&root.join("inner.txt").unwrap()), "2");
    assert_eq!(read_trimmed(&root.join("outer.txt").unwrap()), "5");
}

#[test]
fn mutation_converts_to_declared_type() {
    // Binding boundaries convert explicitly: the type annotation keeps
    // the slot, but strings parse only through `INT()`. A non-numeric
    // string is an error either way. Expressions never convert.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $n: INT = 1
        $n = INT("42")
        ASSERT_EQ $n 42
    "#};
    run_script(&root, script).expect("mutation converts");
    run_script(
        &root,
        indoc! {r#"
            LET $m: INT = 1
            $m = "abc"
        "#},
    )
    .expect_err("non-numeric string must fail");
}

#[test]
fn keypath_mutation_target_is_rejected_end_to_end() {
    // `$M.a = ...` must fail instead of dropping `.a` and silently
    // rebinding the whole `$M`: key paths read in expressions but
    // are never mutation targets.
    // Parse-time rejection: the key path never reaches execution,
    // so assert on `parse_script` directly (`run_script` unwraps
    // parse errors instead of returning them).
    for (script, what) in [
        (
            indoc! {r#"
                LET $M: MAP<ANY> = {a: 1}
                $M.a = 2
            "#},
            "map key target",
        ),
        (
            indoc! {r#"
                LET $C: LIST<ANY> = [["a"]]
                $C.0 = ["b"]
            "#},
            "list index target",
        ),
        (
            indoc! {r#"
                CONST $M: MAP<ANY> = {a: 1}
                $M.a = 2
            "#},
            "const map key target",
        ),
    ] {
        let err = oxdock_core::parse_script(script).expect_err("{what} must fail");
        assert!(
            format!("{err:#}").contains("cannot assign to"),
            "{what}: {err:#}"
        );
    }
}

#[test]
fn for_loop_body_mutations_do_not_leak() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        MKDIR w
        MKDIR w/sub
        LET $x: STRING = "outer"
        ENV LOOP_ENV="outer"
        WORKDIR w
        FOR $f: STRING IN ["a", "b"] {
            LET $x: STRING = "inner"
            ENV LOOP_ENV="inner"
            WORKDIR sub
            WRITE "{{ $f }}.txt" "{{ $x }}-{{ env:LOOP_ENV }}"
        }
        WRITE after.txt "{{ $x }}-{{ env:LOOP_ENV }}"
    "#};
    run_script(&root, script).expect("for scoping passes");

    // Each iteration started back in 'w': both files land in 'w/sub'
    // with inner bindings (a leaked WORKDIR would target 'w/sub/sub').
    let sub = root.join("w").unwrap().join("sub").unwrap();
    assert_eq!(read_trimmed(&sub.join("a.txt").unwrap()), "inner-inner");
    assert_eq!(read_trimmed(&sub.join("b.txt").unwrap()), "inner-inner");
    // Loop exit restored CWD and reverted LET/ENV.
    let w = root.join("w").unwrap();
    assert_eq!(read_trimmed(&w.join("after.txt").unwrap()), "outer-outer");
}

// ---------------------------------------------------------------------------
// Guard scoping (env does not leak)
// ---------------------------------------------------------------------------

#[test]
fn guard_scope_env_does_not_leak() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $cap_env_txt: PIPE
        ENV FOO="bar"
        ENV SCOPE=""
        [env:FOO]
        {
          WORKDIR scoped
          WRITE inner.txt "inner"
          ENV SCOPE="inner"
        }
        WITH_IO [stdout=$cap_env_txt] ECHO "scope={{ env:SCOPE }}"
        WITH_IO [stdin=$cap_env_txt] WRITE env.txt
        WRITE outer.txt "outer"
    "#};
    run_script(&root, script).expect("guard scope passes");
    assert_eq!(
        read_trimmed(&root.join("scoped/inner.txt").unwrap()),
        "inner"
    );
    assert_eq!(read_trimmed(&root.join("outer.txt").unwrap()), "outer");
    // SCOPE was set inside the guard block and should not leak out
    assert_eq!(read_trimmed(&root.join("env.txt").unwrap()), "scope=");
}

// ---------------------------------------------------------------------------
// EXPAND (stdin template expansion)
// ---------------------------------------------------------------------------

#[test]
fn expand_replaces_stdin_template() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    let input = Arc::new(Mutex::new(Cursor::new(b"Hello {{ env:NAME }}!".to_vec())));
    let output = Arc::new(Mutex::new(Vec::new()));

    let script = indoc! {r#"
        ENV NAME="World"
        EXPAND NAME="REPLACEMENT-NAME"
    "#};
    let steps = oxdock_core::parse_script(script).unwrap();

    let mut io_cfg = ExecIo::new();
    io_cfg.set_stdin(Some(input));
    io_cfg.set_stdout(Some(output.clone()));
    run_steps_with_context_result_with_io(&root, &root, &steps, io_cfg).expect("expand passes");

    let result = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    assert_eq!(result, "Hello REPLACEMENT-NAME!");
}

#[test]
fn expand_overrides_env_variable() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    let input = Arc::new(Mutex::new(Cursor::new(b"Hello {{ env:NAME }}!".to_vec())));
    let output = Arc::new(Mutex::new(Vec::new()));

    let script = indoc! {r#"
        ENV NAME="World"
        EXPAND NAME="Alice"
    "#};
    let steps = oxdock_core::parse_script(script).unwrap();

    let mut io_cfg = ExecIo::new();
    io_cfg.set_stdin(Some(input));
    io_cfg.set_stdout(Some(output.clone()));
    run_steps_with_context_result_with_io(&root, &root, &steps, io_cfg)
        .expect("expand override passes");

    let result = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    assert_eq!(result, "Hello Alice!");
}

// ---------------------------------------------------------------------------
// Raw WRITE (escaped template syntax)
// ---------------------------------------------------------------------------

#[test]
fn write_escapes_template_syntax() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        WRITE template.md "Hello, \{{ env:NAME }}!"
        READ template.md
    "#};
    let steps = oxdock_core::parse_script(script).unwrap();

    let output = Arc::new(Mutex::new(Vec::new()));
    let mut io_cfg = ExecIo::new();
    io_cfg.set_stdout(Some(output.clone()));
    run_steps_with_context_result_with_io(&root, &root, &steps, io_cfg).expect("raw write passes");

    assert_eq!(
        read_trimmed(&root.join("template.md").unwrap()),
        "Hello, {{ env:NAME }}!"
    );
}

// ---------------------------------------------------------------------------
// HASH_SHA256
// ---------------------------------------------------------------------------

#[test]
fn hash_sha256_captures_output() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    // sha256("hello")
    let expected_hash = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    let script = indoc! {r#"
        IMPORT [STD]
        WRITE data.txt "hello"
        LET $h: STRING = HASH_SHA256("data.txt")
        WRITE hash.txt $h
    "#};
    run_script(&root, script).expect("hash_sha256 passes");
    // Exact bytes: the builtin returns the bare 64 hex chars with no
    // trailing newline to trim.
    assert_eq!(read_exact(&root.join("hash.txt").unwrap()), expected_hash);
}

// ---------------------------------------------------------------------------
// WITH_IO (complex stdin/stdout pipe routing)
// ---------------------------------------------------------------------------

#[test]
fn with_io_routes_stdin_stdout_pipe() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    let input = Arc::new(Mutex::new(Cursor::new(b"hello from stdin".to_vec())));
    let output = Arc::new(Mutex::new(Vec::new()));

    let script = indoc! {r#"
        LET $cap_out_txt: PIPE
        WITH_IO [stdin, stdout=$cap_out_txt] READ
        WITH_IO [stdin=$cap_out_txt] WRITE out.txt
        WRITE empty.txt ""
    "#};
    let steps = oxdock_core::parse_script(script).unwrap();

    let mut io_cfg = ExecIo::new();
    io_cfg.set_stdin(Some(input));
    io_cfg.set_stdout(Some(output.clone()));
    run_steps_with_context_result_with_io(&root, &root, &steps, io_cfg)
        .expect("with_io pipe routing passes");

    assert_eq!(
        read_trimmed(&root.join("out.txt").unwrap()),
        "hello from stdin"
    );
    assert_eq!(read_trimmed(&root.join("empty.txt").unwrap()), "");
}

// ---------------------------------------------------------------------------
// WITH_IO + ASYNC (background stdin/stdout)
// ---------------------------------------------------------------------------

#[test]
#[cfg_attr(miri, ignore = "ASYNC spawns real child processes")]
fn with_io_bg_routes_stdin_stdout() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    // Platform-specific filter binaries (cat/sort) read raw bytes from stdin
    // and write them to stdout without modifying the payload.
    #[cfg(unix)]
    let stdin_payload = "piped-via-cat";
    #[cfg(windows)]
    let stdin_payload = "piped-via-sort";

    let input = Arc::new(Mutex::new(Cursor::new(stdin_payload.as_bytes().to_vec())));
    let output = Arc::new(Mutex::new(Vec::new()));

    // Spawns a background non-blocking pass-through child process concurrently
    // alongside a mainline foreground step.
    let script = indoc! {r#"
        [family:unix] WITH_IO [stdin, stdout] ASYNC RUN "cat"
        [family:windows] WITH_IO [stdin, stdout] ASYNC RUN "sort"
        RUN "echo foreground"
    "#};
    let steps = oxdock_core::parse_script(script).unwrap();

    let mut io_cfg = ExecIo::new();
    io_cfg.set_stdin(Some(input));
    io_cfg.set_stdout(Some(output.clone()));
    run_steps_with_context_result_with_io(&root, &root, &steps, io_cfg)
        .expect("with_io_async execution failed");

    let result = String::from_utf8(output.lock().unwrap().clone()).unwrap();

    // Assert containment rather than exact sequence matching.
    //
    // ASYNC executes asynchronously with mainline script steps. Depending on
    // OS process thread scheduling, the background child's stdin->stdout flush
    // and the foreground RUN 'echo' step may write to the shared output buffer
    // in arbitrary order. Exact equality asserts fail non-deterministically.
    //
    // Verifying `stdin_payload` presence proves the complete 3-leg I/O pipeline:
    // 1. Stdin Leg: ExecIo input handle was correctly inherited by the background process.
    // 2. Child Leg: Process executed and transferred stdin bytes to its stdout handle.
    // 3. Stdout Leg: ExecIo output handle captured child stdout writes into shared buffer.
    assert!(
        result.contains("foreground"),
        "stdout buffer missing foreground step output; actual buffer contents: {result:?}"
    );
    assert!(
        result.contains(stdin_payload),
        "stdout buffer missing background child stdin/stdout pipe payload; actual buffer contents: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// ENV + CARGO_TARGET_DIR in WITH_IO block
// ---------------------------------------------------------------------------

#[test]
fn env_target_dir_in_with_io() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        ENV CARGO_TARGET_DIR="ws/target"
        LET $capture: PIPE
        WITH_IO [stdout=$capture] {
          ECHO "{{ env:CARGO_TARGET_DIR }}"
        }
        WITH_IO [stdin=$capture] {
          WRITE env-target.txt
        }
    "#};
    run_script(&root, script).expect("env_target_dir in with_io passes");
    assert_eq!(
        read_trimmed(&root.join("env-target.txt").unwrap()),
        "ws/target"
    );
}

// ---------------------------------------------------------------------------
// COPY (directory tree with symlinks)
// ---------------------------------------------------------------------------

#[test]
#[cfg_attr(
    miri,
    ignore = "creates symlinks and copies directory trees; unsupported under Miri"
)]
fn copy_directory_tree_with_symlinks() {
    let snapshot_temp = GuardedPath::tempdir().unwrap();
    let snapshot = guard_root(&snapshot_temp);
    let local_temp = GuardedPath::tempdir().unwrap();
    let local = guard_root(&local_temp);

    // Inline setup_copy_complex
    let src = local.join("src").unwrap();
    create_dirs(&src);
    write_text(&src.join("file.txt").unwrap(), "file content");

    let dir = src.join("dir").unwrap();
    create_dirs(&dir);
    write_text(&dir.join("nested.txt").unwrap(), "nested content");

    if can_create_symlinks(local.as_path()) {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("file.txt", local.as_path().join("src/symlink_file"))
                .unwrap();
            std::os::unix::fs::symlink("dir", local.as_path().join("src/symlink_dir")).unwrap();
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(
                "file.txt",
                local.as_path().join("src/symlink_file"),
            )
            .unwrap();
            std::os::windows::fs::symlink_dir("dir", local.as_path().join("src/symlink_dir"))
                .unwrap();
        }
    }

    let steps = oxdock_core::parse_script("COPY ./src \"./dst\"").unwrap();
    let result = run_steps_with_context_result_with_io(&snapshot, &local, &steps, ExecIo::new());

    if can_create_symlinks(local.as_path()) {
        result.expect("copy complex passes");
        assert_eq!(
            read_trimmed(&snapshot.join("dst/file.txt").unwrap()),
            "file content"
        );
        assert_eq!(
            read_trimmed(&snapshot.join("dst/dir/nested.txt").unwrap()),
            "nested content"
        );
        // Symlinks are resolved by COPY, so the content should be accessible
        assert_eq!(
            read_trimmed(&snapshot.join("dst/symlink_file").unwrap()),
            "file content"
        );
    } else {
        // Host cannot create symlinks; COPY of broken symlinks may fail
        let _ = result;
    }
}

// ---------------------------------------------------------------------------
// COPY (broken symlink)
// ---------------------------------------------------------------------------

#[test]
#[cfg_attr(miri, ignore = "creates symlinks; unsupported under Miri")]
fn copy_broken_symlink_fails() {
    let snapshot_temp = GuardedPath::tempdir().unwrap();
    let snapshot = guard_root(&snapshot_temp);
    let local_temp = GuardedPath::tempdir().unwrap();
    let local = guard_root(&local_temp);

    // Inline setup_copy_broken_symlink
    let src = local.join("src").unwrap();
    create_dirs(&src);

    if !can_create_symlinks(local.as_path()) {
        eprintln!("skipping copy_broken_symlink_fails: cannot create symlinks on host");
        return;
    }

    #[cfg(unix)]
    std::os::unix::fs::symlink("nonexistent", local.as_path().join("src/broken")).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file("nonexistent", local.as_path().join("src/broken")).unwrap();

    let steps = oxdock_core::parse_script("COPY ./src \"./dst\"").unwrap();
    let err = run_steps_with_context_result_with_io(&snapshot, &local, &steps, ExecIo::new())
        .expect_err("copy broken symlink should fail");
    // Platform-specific error message
    #[cfg(unix)]
    assert!(
        err.to_string().contains("No such file or directory"),
        "expected unix symlink error, got: {err}"
    );
    #[cfg(windows)]
    assert!(
        err.to_string()
            .contains("The system cannot find the file specified"),
        "expected windows symlink error, got: {err}"
    );
}

// ---------------------------------------------------------------------------
// SYMLINK (with snapshot build context)
// ---------------------------------------------------------------------------

#[test]
#[cfg_attr(miri, ignore = "creates symlinks; unsupported under Miri")]
fn symlink_with_snapshot_build_context() {
    let snapshot_temp = GuardedPath::tempdir().unwrap();
    let snapshot = guard_root(&snapshot_temp);

    // Inline setup_symlink_inputs: target_dir under snapshot (snapshot build context)
    let target_dir = snapshot.join("target_dir").unwrap();
    create_dirs(&target_dir);
    write_text(&target_dir.join("inner.txt").unwrap(), "symlink target");

    if !can_create_symlinks(snapshot.as_path()) {
        eprintln!("skipping symlink_with_snapshot_build_context: cannot create symlinks on host");
        return;
    }

    // build_context = snapshot (same as snapshot root), so SYMLINK resolves from snapshot
    let steps = oxdock_core::parse_script("SYMLINK ./target_dir \"./linked\"").unwrap();
    run_steps_with_context_result_with_io(&snapshot, &snapshot, &steps, ExecIo::new())
        .expect("symlink passes");

    let linked_file = snapshot.join("linked/inner.txt").unwrap();
    assert!(linked_file.as_path().exists(), "symlink should resolve");
    assert_eq!(read_trimmed(&linked_file), "symlink target");
}

// ---------------------------------------------------------------------------
// READ streaming tests
// ---------------------------------------------------------------------------

#[test]
#[cfg_attr(miri, ignore = "exercises file I/O; blocked under Miri isolation")]
fn read_large_file_streams_without_oom() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();

    // Create a 1 MiB file
    let content = "x".repeat(1_024 * 1_024);
    let write_steps = oxdock_core::parse_script(&format!(
        "WRITE large.txt \"{}\"",
        content.replace('"', "\\\"")
    ))
    .unwrap();
    run_steps_with_context(&root, &root, &write_steps).expect("write");

    // READ the file and capture output
    let read_steps = oxdock_core::parse_script("READ large.txt").unwrap();
    let pipe_var = "read_capture".to_string();
    let io_steps = vec![
        Step {
            guard: None,
            kind: StepKind::Bind {
                var: pipe_var.clone(),
                decl_type: "PIPE".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::FreshPipe),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![IoBinding {
                    stream: IoStream::Stdout,
                    pipe: Some(oxdock_parser::PipeTarget::Var {
                        name: pipe_var.clone(),
                    }),
                }],
                cmd: Box::new(read_steps[0].kind.clone()),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![IoBinding {
                    stream: IoStream::Stdin,
                    pipe: Some(oxdock_parser::PipeTarget::Var {
                        name: pipe_var.clone(),
                    }),
                }],
                cmd: Box::new(StepKind::Write {
                    path: "output.txt".into(),
                    contents: None,
                }),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
    ];
    run_steps_with_context(&root, &root, &io_steps).expect("read pipeline");

    let output = read_trimmed(&root.join("output.txt").unwrap());
    assert_eq!(output.len(), 1_024 * 1_024);
    assert!(output.chars().all(|c| c == 'x'));
}

#[test]
#[cfg_attr(miri, ignore = "exercises file I/O; blocked under Miri isolation")]
fn read_stdin_streaming_via_pipe() {
    use oxdock_parser::Arg;

    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();

    // Create a 1 MiB payload and pipe it through WRITE -> READ -> WRITE
    let content = "y".repeat(1_024 * 1_024);
    let steps = vec![
        Step {
            guard: None,
            kind: StepKind::Write {
                path: "source.txt".into(),
                contents: Some(Arg::String(content.clone(), true)),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::Bind {
                var: "pipe_read".into(),
                decl_type: "PIPE".to_string(),
                is_const: false,
                rhs: oxdock_parser::BindRhs::Expr(oxdock_parser::Expr::FreshPipe),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![IoBinding {
                    stream: IoStream::Stdout,
                    pipe: Some(oxdock_parser::PipeTarget::Var {
                        name: "pipe_read".to_string(),
                    }),
                }],
                cmd: Box::new(StepKind::Read(Some("source.txt".into()))),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
        Step {
            guard: None,
            kind: StepKind::WithIo {
                bindings: vec![IoBinding {
                    stream: IoStream::Stdin,
                    pipe: Some(oxdock_parser::PipeTarget::Var {
                        name: "pipe_read".to_string(),
                    }),
                }],
                cmd: Box::new(StepKind::Write {
                    path: "dest.txt".into(),
                    contents: None,
                }),
            },
            scope: oxdock_parser::ScopeMarkers::NONE,
            line: 0,
            col: 0,
        },
    ];
    run_steps_with_context(&root, &root, &steps).expect("pipe read pipeline");

    let output = read_trimmed(&root.join("dest.txt").unwrap());
    assert_eq!(output.len(), 1_024 * 1_024);
    assert!(output.chars().all(|c| c == 'y'));
}

#[test]
#[cfg_attr(miri, ignore = "exercises file I/O; blocked under Miri isolation")]
fn read_line_reads_one_line_without_eof() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    let input = Arc::new(Mutex::new(Cursor::new(b"first\nsecond\n".to_vec())));
    let script = indoc! {r#"
        WITH_IO [stdin] READ_LINE $a
        WRITE "a.txt" "{{ $a }}"
        WITH_IO [stdin] READ_LINE $b
        WRITE "b.txt" "{{ $b }}"
    "#};
    let steps = oxdock_core::parse_script(script).expect("parse READ_LINE script");

    let mut io_cfg = ExecIo::new();
    io_cfg.set_stdin(Some(input));
    run_steps_with_context_result_with_io(&root, &root, &steps, io_cfg)
        .expect("run READ_LINE script");

    assert_eq!(read_trimmed(&root.join("a.txt").unwrap()), "first");
    assert_eq!(read_trimmed(&root.join("b.txt").unwrap()), "second");
}

#[test]
#[cfg_attr(miri, ignore = "exercises file I/O; blocked under Miri isolation")]
fn read_line_returns_partial_on_premature_eof() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    let input = Arc::new(Mutex::new(Cursor::new(b"noeol".to_vec())));
    let script = indoc! {r#"
        WITH_IO [stdin] READ_LINE $a
        WRITE "a.txt" "{{ $a }}"
        WITH_IO [stdin] READ_LINE $b
        WRITE "b.txt" "got:{{ $b }}."
    "#};
    let steps = oxdock_core::parse_script(script).expect("parse READ_LINE script");

    let mut io_cfg = ExecIo::new();
    io_cfg.set_stdin(Some(input));
    run_steps_with_context_result_with_io(&root, &root, &steps, io_cfg)
        .expect("run READ_LINE script");

    assert_eq!(read_trimmed(&root.join("a.txt").unwrap()), "noeol");
    assert_eq!(read_trimmed(&root.join("b.txt").unwrap()), "got:.");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "background thread + condvar pipe handoff; timing-sensitive under Miri"
)]
fn read_line_ping_pong_proves_live_streaming() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    // Bidirectional liveness proof: the background task echoes two chunks
    // back while both pipes stay open, then consumes the EXIT sentinel and
    // exits. If the engine buffered streams until EOF, the first main-thread
    // READ_LINE would block forever (background holds its stdout open while
    // waiting for chunk_2), deadlocking Exchange 1 deterministically.
    //
    // Keeper tasks: each `WITH_IO [stdout=$X] <step>` transiently
    // attaches/detaches that pipe's writer, signalling EOF on detach. The
    // keepers hold one writer per pipe for the whole test so mid-test EOFs
    // (which would surface as empty reads) are impossible; they exit via
    // one-shot control pipes at the end.
    let script = indoc! {r#"
        LET $tx: PIPE
        LET $ctl_tx: PIPE
        LET $rx: PIPE
        LET $ctl_rx: PIPE
        LET $keep_tx: HANDLE<VOID> = WITH_IO [stdout=$tx, stdin=$ctl_tx] ASYNC READ_LINE $ktx
        LET $keep_rx: HANDLE<VOID> = WITH_IO [stdout=$rx, stdin=$ctl_rx] ASYNC READ_LINE $krx
        LET $live: HANDLE<VOID> = ASYNC {
            WITH_IO [stdin=$tx] READ_LINE $a
            WITH_IO [stdout=$rx] ECHO "{{ $a }}"
            WITH_IO [stdin=$tx] READ_LINE $b
            WITH_IO [stdout=$rx] ECHO "{{ $b }}"
            WITH_IO [stdin=$tx] READ_LINE $c
        }
        WITH_IO [stdout=$tx] ECHO "chunk_1"
        WITH_IO [stdin=$rx] READ_LINE $reply_1
        WITH_IO [stdout=$tx] ECHO "chunk_2"
        WITH_IO [stdin=$rx] READ_LINE $reply_2
        WITH_IO [stdout=$tx] ECHO "EXIT"
        AWAIT $live
        WITH_IO [stdout=$ctl_tx] ECHO "done"
        WITH_IO [stdout=$ctl_rx] ECHO "done"
        AWAIT $keep_tx
        AWAIT $keep_rx
        WRITE "reply_1.txt" "{{ $reply_1 }}"
        WRITE "reply_2.txt" "{{ $reply_2 }}"
    "#};
    let steps = oxdock_core::parse_script(script).expect("parse ping-pong script");
    run_steps_with_context_result_with_io(&root, &root, &steps, ExecIo::new())
        .expect("ping-pong must complete without deadlock");

    assert_eq!(read_trimmed(&root.join("reply_1.txt").unwrap()), "chunk_1");
    assert_eq!(read_trimmed(&root.join("reply_2.txt").unwrap()), "chunk_2");
}

#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
#[test]
fn async_self_referential_write_then_read_sees_eof() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);

    // An ASYNC task that produces to a pipe and later consumes the same
    // pipe must observe EOF once its final producer step completes: the
    // spawn-time keeper expires at that step boundary instead of living
    // for the whole task (which would deadlock the consumer step waiting
    // for a close that never comes).
    let script = indoc! {r#"
        LET $p: PIPE
        LET $t: HANDLE<VOID> = ASYNC {
            WITH_IO [stdout=$p] ECHO "hello"
            WITH_IO [stdin=$p] WRITE got.txt
        }
        AWAIT $t
    "#};
    let steps = oxdock_core::parse_script(script).expect("parse self-referential script");
    run_steps_with_context_result_with_io(&root, &root, &steps, ExecIo::new())
        .expect("self-referential pipe must complete without deadlock");

    assert_eq!(read_trimmed(&root.join("got.txt").unwrap()), "hello");
}

#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
#[test]
fn timeout_body_completes_within_deadline() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(&root, "TIMEOUT 30s WRITE done.txt finished\n")
        .expect("body inside deadline must succeed");
    assert_eq!(read_trimmed(&root.join("done.txt").unwrap()), "finished");
}

#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
#[test]
fn timeout_wraps_block_and_await() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            LET $task: HANDLE<VOID> = ASYNC {
                ECHO quick
            }
            TIMEOUT 30s {
                AWAIT $task
                WRITE joined.txt yes
            }
        "#},
    )
    .expect("bounded await must succeed");
    assert_eq!(read_trimmed(&root.join("joined.txt").unwrap()), "yes");
}

#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
#[test]
fn timeout_body_error_passes_through_unwrapped() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(&root, "TIMEOUT 30s EXIT 3\n").expect_err("EXIT must fail");
    assert!(
        err.to_string().contains("EXIT requested with code 3"),
        "unexpected error: {err:#}"
    );
    assert!(
        !err.to_string().contains("TIMEOUT"),
        "fast failure must not be wrapped as a timeout: {err:#}"
    );
}

#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
#[test]
fn timeout_enforces_deadline_on_native_sleep() {
    // Native cross-platform deadline proof: no shell, no helpers. The 2s
    // sleep must die at ~50ms with a TIMEOUT error, never run to completion.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let start = std::time::Instant::now();
    let err = run_script(&root, "TIMEOUT 50ms SLEEP 2s\n").expect_err("deadline must fire");
    let elapsed = start.elapsed();
    assert!(
        err.to_string().contains("TIMEOUT"),
        "expected deadline error, got: {err:#}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "deadline did not preempt the sleep (took {elapsed:?})"
    );
}

#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
#[test]
fn sleep_completes_and_is_cancellable() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            SLEEP 50ms
            WRITE awake.txt yes
        "#},
    )
    .expect("short sleep must complete");
    assert_eq!(read_trimmed(&root.join("awake.txt").unwrap()), "yes");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
fn sleep_accepts_variable_duration() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    run_script(
        &root,
        indoc! {r#"
            LET $d: DURATION = "50ms"
            SLEEP $d
            WRITE awake.txt yes
        "#},
    )
    .expect("variable sleep must complete");
    assert_eq!(read_trimmed(&root.join("awake.txt").unwrap()), "yes");
}

#[test]
fn sleep_rejects_garbage_duration_at_lower() {
    let err = oxdock_core::parse_script("SLEEP banana\n").expect_err("garbage must fail");
    assert!(
        err.to_string().contains("banana"),
        "expected duration error, got: {err:#}"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
fn exit_accepts_variable_code() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(
        &root,
        indoc! {r#"
            LET $c: INT = 3
            EXIT $c
        "#},
    )
    .expect_err("exit must abort");
    assert!(
        err.to_string().contains("EXIT requested with code 3"),
        "expected exit error, got: {err:#}"
    );
}

#[test]
fn exit_rejects_garbage_code_at_lower() {
    let err = oxdock_core::parse_script("EXIT banana\n").expect_err("garbage must fail");
    assert!(
        err.to_string().contains("banana"),
        "expected int error, got: {err:#}"
    );
}

#[test]
fn exit_accepts_full_int64_range_at_lower() {
    // Regression: lower-time Int validation used i32, rejecting valid INT
    // literals such as 3000000000.
    oxdock_core::parse_script("EXIT 3000000000\n").expect("i64 literal must lower");
    oxdock_core::parse_script("EXIT 9223372036854775807\n").expect("i64::MAX must lower");
    let err = oxdock_core::parse_script("EXIT 9223372036854775808\n").expect_err("i64 overflow");
    assert!(
        err.to_string().contains("9223372036854775808"),
        "expected int error, got: {err:#}"
    );
}

fn run_script_captured(
    root: &GuardedPath,
    script: &str,
) -> (Result<(), anyhow::Error>, String, String) {
    let steps = oxdock_core::parse_script(script).expect("parse script");
    let out = Arc::new(Mutex::new(Vec::new()));
    let err = Arc::new(Mutex::new(Vec::new()));
    let mut io_cfg = ExecIo::new();
    io_cfg.set_stdout(Some(out.clone()));
    io_cfg.set_stderr(Some(err.clone()));
    let res = run_steps_with_context_result_with_io(root, root, &steps, io_cfg)
        .map(|_| ())
        .map_err(anyhow::Error::from);
    let out_s = String::from_utf8(out.lock().unwrap().clone()).unwrap();
    let err_s = String::from_utf8(err.lock().unwrap().clone()).unwrap();
    (res, out_s, err_s)
}

#[test]
#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
fn fail_message_only_exits_1_on_stderr() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let (res, out, err) = run_script_captured(&root, "FAIL \"boom\"\n");
    let err_out = res.expect_err("FAIL must abort");
    assert!(
        err_out.to_string().contains("EXIT requested with code 1"),
        "expected exit 1, got: {err_out:#}"
    );
    assert_eq!(out, "", "FAIL message must not touch stdout");
    assert!(
        err.contains("boom"),
        "FAIL message must land on stderr, got: {err:?}"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
fn fail_explicit_code() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let (res, out, err) = run_script_captured(&root, "FAIL 2 \"coded\"\n");
    let err_out = res.expect_err("FAIL must abort");
    assert!(
        err_out.to_string().contains("EXIT requested with code 2"),
        "expected exit 2, got: {err_out:#}"
    );
    assert_eq!(out, "");
    assert!(err.contains("coded"), "got: {err:?}");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
fn fail_lone_code_is_silent() {
    // Quoting decides: bare `2` exits silently, `"2"` prints.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let (res, out, err) = run_script_captured(&root, "FAIL 2\n");
    let err_out = res.expect_err("FAIL must abort");
    assert!(
        err_out.to_string().contains("EXIT requested with code 2"),
        "got: {err_out:#}"
    );
    assert_eq!(out, "");
    assert!(
        !err.contains('2'),
        "lone code must print nothing, got: {err:?}"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
fn fail_block_reroutes_nested_output_to_stderr() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let (res, out, err) = run_script_captured(
        &root,
        indoc! {r#"
            LET $who: STRING = "caller-val"
            FUNC SHOUT($who: STRING): VOID {
                ECHO "func-sees:{{ $who }}"
            }
            FAIL "fail-msg" {
                ECHO "block-sees:{{ $who }}"
                SHOUT($who)
            }
            WRITE never.txt written
        "#},
    );
    let err_out = res.expect_err("FAIL must abort");
    assert!(
        err_out.to_string().contains("EXIT requested with code 1"),
        "got: {err_out:#}"
    );
    assert_eq!(out, "", "block output must leave stdout empty");
    for needle in ["block-sees:caller-val", "func-sees:caller-val", "fail-msg"] {
        assert!(
            err.contains(needle),
            "stderr must contain {needle:?}, got: {err:?}"
        );
    }
    assert!(
        !exists(&root, "never.txt"),
        "steps after FAIL must never run"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
fn fail_inside_func_aborts_pipeline() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let (res, out, _) = run_script_captured(
        &root,
        indoc! {r#"
            FUNC DIE(): VOID {
                FAIL 3 "from-callee"
            }
            DIE()
            WRITE never.txt written
        "#},
    );
    let err_out = res.expect_err("FAIL in callee must abort");
    assert!(
        err_out.to_string().contains("EXIT requested with code 3"),
        "callee FAIL must propagate its code, got: {err_out:#}"
    );
    assert_eq!(out, "");
    assert!(
        !exists(&root, "never.txt"),
        "steps after a callee FAIL must never run"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
fn fail_resolves_code_after_block_runs() {
    // Argument evaluation follows the block: a body mutation of the
    // code variable takes effect in the exit code.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let (res, _, _) = run_script_captured(
        &root,
        indoc! {r#"
            LET $c: INT = 1
            FAIL $c "mutated" { $c = 2 }
        "#},
    );
    let err_out = res.expect_err("FAIL must abort");
    assert!(
        err_out.to_string().contains("EXIT requested with code 2"),
        "code must resolve after the block, got: {err_out:#}"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
fn fail_body_exit_wins_over_outer_code() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let (res, _, _) = run_script_captured(&root, "FAIL 2 \"outer\" { EXIT 3 }\n");
    let err_out = res.expect_err("body EXIT must abort");
    assert!(
        err_out.to_string().contains("EXIT requested with code 3"),
        "body EXIT must propagate unwrapped, got: {err_out:#}"
    );
    assert!(
        !err_out.to_string().contains("outer"),
        "outer message must not print when the body exits first: {err_out:#}"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
fn fail_block_stays_off_outer_stdout_pipe() {
    // An outer `WITH_IO [stdout=$p]` must not capture FAIL block
    // output: the reroute targets the error stream, and the harness
    // stdout buffer proves nothing leaked to the terminal stdout.
    // (`$p` itself is unreadable post-abort, so the empty terminal
    // stdout plus stderr contents are the observable proof.)
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let (res, out, err) = run_script_captured(
        &root,
        indoc! {r#"
            LET $p: PIPE
            WITH_IO [stdout=$p] {
                FAIL "msg" {
                    ECHO leaked
                }
            }
        "#},
    );
    let err_out = res.expect_err("FAIL must abort");
    assert!(
        err_out.to_string().contains("EXIT requested with code 1"),
        "got: {err_out:#}"
    );
    assert_eq!(out, "", "FAIL block output must not reach stdout");
    for needle in ["leaked", "msg"] {
        assert!(
            err.contains(needle),
            "stderr must contain {needle:?}, got: {err:?}"
        );
    }
}

#[test]
fn fail_requires_message_or_block() {
    let err = oxdock_core::parse_script("FAIL\n").expect_err("bare FAIL must fail");
    assert!(
        err.to_string().contains("FAIL"),
        "expected FAIL hint, got: {err:#}"
    );
}

#[test]
fn fail_rejects_three_args() {
    let err = oxdock_core::parse_script("FAIL 1 \"a\" \"b\"\n").expect_err("three args must fail");
    assert!(
        err.to_string().contains("FAIL"),
        "expected FAIL hint, got: {err:#}"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
fn timeout_accepts_variable_duration() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    // Bound is generous for loaded CI runners; the test proves
    // variable DURATION resolution, not deadline precision.
    run_script(
        &root,
        indoc! {r#"
            LET $d: DURATION = "2s"
            TIMEOUT $d WRITE done.txt yes
        "#},
    )
    .expect("variable timeout must complete");
    assert_eq!(read_trimmed(&root.join("done.txt").unwrap()), "yes");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "GuardedPath::tempdir relies on OS tempdirs; blocked under Miri isolation"
)]
fn sleep_undefined_variable_errors_at_runtime() {
    // Lower sees only Expr(Var) and defers; resolution fails on the
    // interpolated value, not the static form.
    let err = oxdock_core::parse_script("SLEEP $undefined\n")
        .map(|steps| {
            let temp = GuardedPath::tempdir().unwrap();
            let root = guard_root(&temp);
            run_steps_with_context_result_with_io(&root, &root, &steps, ExecIo::new()).map(|_| ())
        })
        .expect("parse must succeed for dynamics")
        .expect_err("undefined variable must fail at runtime");
    assert!(
        err.to_string().contains("undefined"),
        "expected undefined-variable error, got: {err:#}"
    );
}

#[test]
fn func_missing_return_fails_at_run_start() {
    // A RETURN on some path with reachable fallthrough fails before
    // the first step executes. Non-VOID gets no admits-empty carve-out.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC MAYBE($c: BOOL): STRING {
            IF $c {
                RETURN "yes"
            }
            ECHO "fell through"
        }
    "#};
    let err = run_script(&root, script).expect_err("missing return must fail");
    assert!(
        err.to_string().contains("may fall through with no RETURN"),
        "{err}"
    );
    assert!(err.to_string().contains("declares STRING"), "{err}");
}

#[test]
fn func_mismatched_branch_types_fail_naming_site() {
    // Top-down, no unification: each terminal RETURN checks against
    // the declared type, naming function, expected type, and site.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC PICK($c: BOOL): INT {
            IF $c {
                RETURN 1
            } ELSE {
                RETURN "one"
            }
        }
    "#};
    let err = run_script(&root, script).expect_err("mismatched returns must fail");
    let text = err.to_string();
    assert!(text.contains("declares INT"), "{text}");
    assert!(text.contains("line 5"), "{text}");
    assert!(text.contains("yields \"one\""), "{text}");
}

#[test]
fn func_union_return_admits_declared_members() {
    // A union-declared function admits every member on every path,
    // including union-typed call results (covariance both ways).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        FUNC PICK($c: BOOL): INT|STRING {
            IF $c {
                RETURN 1
            } ELSE {
                RETURN "one"
            }
        }
        FUNC FORWARD($c: BOOL): INT|STRING {
            RETURN PICK($c)
        }
        LET $a: INT|STRING = PICK(true)
        LET $b: INT|STRING = FORWARD(false)
        ASSERT_EQ $a 1
        ASSERT_EQ $b "one"
    "#};
    run_script(&root, script).expect("union returns run");
}

#[test]
fn func_direct_recursion_in_return_position() {
    // Tail-position self-recursion checks against the declared
    // return, never a widened ANY (#440).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC DOWN($n: INT): BOOL {
            IF $n == 0 {
                RETURN true
            }
            RETURN DOWN($n - 1)
        }
        LET $hit: BOOL = DOWN(10)
        ASSERT_EQ $hit true
    "#};
    run_script(&root, script).expect("direct RETURN recursion runs");
}

#[test]
fn func_branching_recursion_in_return_arithmetic() {
    // Recursive calls inside arithmetic take the declared type, so
    // no typed LET bridge is needed on either branch (#440).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC FIB($n: INT): INT {
            IF $n < 2 {
                RETURN $n
            }
            RETURN FIB($n - 1) + FIB($n - 2)
        }
        FUNC FACT($n: INT): INT {
            IF $n == 0 {
                RETURN 1
            }
            RETURN $n * FACT($n - 1)
        }
        LET $f: INT = FIB(10)
        ASSERT_EQ $f 55
        LET $fact: INT = FACT(5)
        ASSERT_EQ $fact 120
    "#};
    run_script(&root, script).expect("arithmetic RETURN recursion runs");
}

#[test]
fn func_mutual_recursion_in_return_position() {
    // The #440 repro unmodified in shape: each RETURN calls the
    // other function directly.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC IS_EVEN($n: INT): BOOL {
            IF $n == 0 {
                RETURN true
            }
            RETURN IS_ODD($n - 1)
        }
        FUNC IS_ODD($n: INT): BOOL {
            IF $n == 0 {
                RETURN false
            }
            RETURN IS_EVEN($n - 1)
        }
        LET $e: BOOL = IS_EVEN(4)
        LET $o: BOOL = IS_ODD(4)
        ASSERT_EQ $e true
        ASSERT_EQ $o false
    "#};
    run_script(&root, script).expect("mutual RETURN recursion runs");
}

#[test]
fn func_longer_cycle_in_return_position() {
    // Cycles are not limited to pairs: MOD0 -> MOD1 -> MOD2 -> MOD0.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC MOD0($n: INT): INT {
            IF $n == 0 {
                RETURN 0
            }
            RETURN MOD1($n - 1)
        }
        FUNC MOD1($n: INT): INT {
            IF $n == 0 {
                RETURN 1
            }
            RETURN MOD2($n - 1)
        }
        FUNC MOD2($n: INT): INT {
            IF $n == 0 {
                RETURN 2
            }
            RETURN MOD0($n - 1)
        }
        LET $m: INT = MOD0(7)
        ASSERT_EQ $m 1
    "#};
    run_script(&root, script).expect("three-function cycle runs");
}

#[test]
fn func_forward_reference_in_return_position() {
    // Non-recursive forward references keep resolving regardless of
    // definition order (the hoisting control).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC CALLER(): STRING {
            RETURN CALLEE()
        }
        FUNC CALLEE(): STRING {
            RETURN "forward-ok"
        }
        LET $c: STRING = CALLER()
        ASSERT_EQ $c "forward-ok"
    "#};
    run_script(&root, script).expect("forward reference runs");
}

#[test]
fn func_union_return_recursion_flows_into_path_join() {
    // A union-declared recursive return keeps its declared union
    // through the cycle and flows directly into the builtin union
    // parameter, with no LET bridge (#440).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        FUNC UP($n: INT): STRING|PATH {
            IF $n == 0 {
                RETURN "."
            }
            RETURN UP($n - 1)
        }
        LET $joined: STRING = STD::PATH_JOIN(UP(2), "x")
        LET $expected: STRING = STD::PATH_JOIN(".", "x")
        ASSERT_EQ $joined $expected
    "#};
    run_script(&root, script).expect("union recursion into PATH_JOIN runs");
}

#[test]
fn func_path_join_returned_as_string() {
    // PATH_JOIN yields PATH in every position: binding it as STRING
    // and returning it from a STRING function are the same
    // text-family admission (#440 repro B).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        FUNC WORK_ROOT(): STRING {
            RETURN "."
        }
        FUNC WRAP(): STRING {
            RETURN STD::PATH_JOIN(WORK_ROOT(), "x")
        }
        LET $returned: STRING = WRAP()
        LET $bound: STRING = STD::PATH_JOIN(WORK_ROOT(), "x")
        ASSERT_EQ $returned $bound
    "#};
    run_script(&root, script).expect("PATH_JOIN as STRING return runs");
}

#[test]
fn func_concrete_returns_flow_into_union_param_in_return() {
    // Concrete STRING results nest directly into a script union
    // parameter inside RETURN, no LET bridge (probe-matrix row).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        FUNC JOIN2($a: STRING|PATH, $b: STRING|PATH): STRING {
            LET $x: STRING = STD::PATH_JOIN($a, $b)
            RETURN $x
        }
        FUNC WORK_ROOT(): STRING {
            RETURN "."
        }
        FUNC OUT_SEGMENT(): STRING {
            RETURN "x"
        }
        FUNC WRAP(): STRING {
            RETURN JOIN2(WORK_ROOT(), OUT_SEGMENT())
        }
        LET $got: STRING = WRAP()
        LET $expected: STRING = STD::PATH_JOIN(".", "x")
        ASSERT_EQ $got $expected
    "#};
    run_script(&root, script).expect("concrete into union param in RETURN runs");
}

#[test]
fn func_union_actual_into_concrete_agrees_in_argument_and_return() {
    // STRING|PATH into STRING is one answer in both positions: the
    // argument spelling and the RETURN spelling both pass (#440
    // repro A). The rejected shape is pinned in the unit tests.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC MAYBE(): STRING|PATH {
            RETURN "/x"
        }
        FUNC NEEDS($p: STRING): STRING {
            RETURN $p
        }
        FUNC WRAP(): STRING {
            RETURN MAYBE()
        }
        LET $via_arg: STRING = NEEDS(MAYBE())
        ASSERT_EQ $via_arg "/x"
        LET $via_return: STRING = WRAP()
        ASSERT_EQ $via_return "/x"
    "#};
    run_script(&root, script).expect("text union into concrete runs in both positions");
}

#[test]
fn func_non_text_union_into_concrete_rejected_in_both_positions() {
    // INT|BOOL into INT admits in neither position: the BOOL member
    // fits no INT admission, statically, naming the full union.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let via_return = indoc! {r#"
        FUNC MAYBE($c: BOOL): INT|BOOL {
            IF $c {
                RETURN 1
            }
            RETURN true
        }
        FUNC WRAP(): INT {
            RETURN MAYBE(true)
        }
        LET $v: INT = WRAP()
    "#};
    let err = run_script(&root, via_return).expect_err("RETURN position must reject");
    let text = err.to_string();
    assert!(text.contains("declares INT"), "{text}");
    assert!(text.contains("yields INT|BOOL"), "{text}");
    let via_arg = indoc! {r#"
        FUNC MAYBE($c: BOOL): INT|BOOL {
            IF $c {
                RETURN 1
            }
            RETURN true
        }
        FUNC NEEDS($x: INT): INT {
            RETURN $x
        }
        LET $v: INT = NEEDS(MAYBE(true))
    "#};
    let err = run_script(&root, via_arg).expect_err("argument position must reject");
    let text = err.to_string();
    assert!(text.contains("expected `INT`, got `INT|BOOL`"), "{text}");
}

#[test]
fn func_recursion_depth_limit_fails_loudly() {
    // Unbounded recursion reaches the runtime depth budget and
    // fails with its keyed diagnostic instead of overflowing.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC BOOM(): INT {
            RETURN BOOM()
        }
        LET $x: INT = BOOM()
    "#};
    let err = run_script(&root, script).expect_err("unbounded recursion must fail");
    assert!(
        err.to_string()
            .contains("recursion depth limit exceeded in FUNC BOOM"),
        "{err:#}"
    );
}

#[test]
fn func_block_local_recursion_is_the_documented_boundary() {
    // Block-local nested FUNC bodies cannot call themselves or
    // sibling nested FUNCs. Static analysis seals the same jail
    // the runtime enforces, so every spelling fails before any
    // step runs with the unknown-function diagnostic. Hoist
    // recursive functions to the top level (see FUNC docs).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let self_call = indoc! {r#"
        IF true {
            FUNC DOWN2($n: INT): BOOL {
                IF $n == 0 {
                    RETURN true
                }
                RETURN DOWN2($n - 1)
            }
            LET $b: BOOL = DOWN2(2)
        }
    "#};
    let err = run_script(&root, self_call).expect_err("nested self-call must fail");
    assert!(
        err.to_string().contains("unknown function `SCRIPT::DOWN2`"),
        "{err:#}"
    );
    let sibling_call = indoc! {r#"
        IF true {
            FUNC A(): STRING {
                RETURN "a"
            }
            FUNC B(): STRING {
                LET $x: STRING = A()
                RETURN $x
            }
            LET $b: STRING = B()
        }
    "#};
    let err = run_script(&root, sibling_call).expect_err("nested sibling call must fail");
    assert!(
        err.to_string().contains("unknown function `SCRIPT::A`"),
        "{err:#}"
    );
    let dead_self_call = indoc! {r#"
        IF false {
            FUNC DOWN2($n: INT): BOOL {
                IF $n == 0 {
                    RETURN true
                }
                RETURN DOWN2($n - 1)
            }
            LET $b: BOOL = DOWN2(2)
        }
        ECHO "never reached"
    "#};
    let err = run_script(&root, dead_self_call).expect_err("dead nested self-call must fail");
    assert!(
        err.to_string().contains("unknown function `SCRIPT::DOWN2`"),
        "{err:#}"
    );
}

#[test]
fn func_string_return_normalizes_path_value_at_exit() {
    // The runtime return exit applies the planned text op: a PATH
    // result leaving a STRING function is a STRING word at every
    // call site, with no LET bridge and inside list literals.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        FUNC JOINED(): STRING {
            RETURN STD::PATH_JOIN(".", "x")
        }
        LET $expected: STRING = STD::PATH_JOIN(".", "x")
        ASSERT_EQ JOINED() $expected
        LET $xs: LIST<STRING> = [JOINED()]
        LET $first: STRING = $xs.0
        ASSERT_EQ $first $expected
    "#};
    run_script(&root, script).expect("normalized STRING return runs");
}

#[test]
fn func_path_return_normalizes_string_value_at_exit() {
    // The mirror direction: a STRING result leaving a PATH
    // function is validated and arrives as a PATH word.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC AS_PATH($s: STRING): PATH {
            RETURN $s
        }
        LET $ps: LIST<PATH> = [AS_PATH("./x")]
        LET $p0: PATH = $ps.0
        LET $expected: PATH = "./x"
        ASSERT_EQ $p0 $expected
    "#};
    run_script(&root, script).expect("normalized PATH return runs");
}

#[test]
fn func_list_return_text_elements_rejected_statically() {
    // Container interiors convert nothing: LIST<PATH> never fits
    // LIST<STRING> at RETURN, and the mismatch names both shapes.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC F($lp: LIST<PATH>): LIST<STRING> {
            RETURN $lp
        }
        LET $lp: LIST<PATH> = []
        LET $ss: LIST<STRING> = F($lp)
    "#};
    let err = run_script(&root, script).expect_err("list element conversion must fail");
    let text = err.to_string();
    assert!(text.contains("declares LIST<STRING>"), "{text}");
    assert!(text.contains("yields LIST<PATH>"), "{text}");
}

#[test]
fn async_func_recursion_returns_handle_value() {
    // ASYNC FUNC declares HANDLE<T> and its body returns a handle
    // value, so a recursive RETURN of the call itself is exactly
    // the declared shape, for payload and VOID alike. Returning
    // the payload instead fails at the RETURN site.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        ASYNC FUNC DOWNH($n: INT): HANDLE<INT> {
            IF $n == 0 {
                LET $t: HANDLE<INT> = ASYNC { RETURN 7 }
                RETURN $t
            }
            RETURN DOWNH($n - 1)
        }
        LET $h: HANDLE<INT> = DOWNH(3)
        LET $v: INT = AWAIT $h
        ASSERT_EQ $v 7
    "#};
    run_script(&root, script).expect("recursive ASYNC FUNC runs");
    let void_script = indoc! {r#"
        ASYNC FUNC NOOP_DOWN($n: INT): HANDLE<VOID> {
            IF $n == 0 {
                LET $t: HANDLE<VOID> = ASYNC { ECHO "leaf" }
                RETURN $t
            }
            RETURN NOOP_DOWN($n - 1)
        }
        LET $h: HANDLE<VOID> = NOOP_DOWN(2)
        AWAIT $h
    "#};
    run_script(&root, void_script).expect("void recursive ASYNC FUNC runs");
    let bad_script = indoc! {r#"
        ASYNC FUNC BAD($n: INT): HANDLE<INT> {
            IF $n == 0 {
                LET $t: HANDLE<INT> = ASYNC { RETURN 7 }
                RETURN $t
            }
            RETURN 1
        }
        LET $h: HANDLE<INT> = BAD(2)
    "#};
    let err = run_script(&root, bad_script).expect_err("payload return must fail");
    let text = err.to_string();
    assert!(text.contains("declares HANDLE<INT>"), "{text}");
    assert!(text.contains("yields INT"), "{text}");
}

#[test]
fn func_union_return_arm_order_normalizes_same() {
    // Both written orders of a text-bearing union declaration
    // admit the STRING result and normalize it to a PATH word
    // at the exit: the PATH-typed expected value only matches
    // when the active variant really is PATH.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC F(): BOOL|PATH {
            RETURN "./y"
        }
        FUNC G(): PATH|BOOL {
            RETURN "./y"
        }
        LET $u: BOOL|PATH = F()
        LET $v: PATH|BOOL = G()
        LET $ep: PATH = "./y"
        ASSERT_EQ $u $ep
        ASSERT_EQ $v $ep
    "#};
    run_script(&root, script).expect("both union orders normalize identically");
}

#[test]
fn async_task_return_normalizes_text_payload() {
    // ASYNC task RETURN admits and applies the same text ops as
    // FUNC RETURN: the stored task value already carries the
    // declared payload variant, in both directions. Awaiting
    // into the payload union keeps that variant, which the
    // strictly-typed assertions pin.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $t: HANDLE<STRING> = ASYNC { RETURN STD::PATH_JOIN(".", "x") }
        LET $s: STRING|PATH = AWAIT $t
        LET $expected: STRING = STD::PATH_JOIN(".", "x")
        ASSERT_EQ $s $expected
        LET $t2: HANDLE<PATH> = ASYNC { RETURN "./y" }
        LET $p: STRING|PATH = AWAIT $t2
        LET $epath: PATH = "./y"
        ASSERT_EQ $p $epath
    "#};
    run_script(&root, script).expect("async text payloads normalize at task exit");
}

#[test]
fn vague_union_function_arguments_run_by_member() {
    // A function result nested into a vague union parameter checks
    // by member, never by the union label: `INT` and `NULL` results
    // enter `INT|NULL` in either written order, an `INT` or a
    // `HANDLE<INT>` result enters `INT|HANDLE<ANY>` (bare-handle
    // payload `ANY`), and `NULL` or handle results enter
    // `NULL|HANDLE<ANY>`. The same members admit in `RETURN`
    // position under the identical rule.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC INT_RET(): INT { RETURN 42 }
        FUNC NULL_RET(): NULL { RETURN null }
        FUNC HANDLE_RET(): HANDLE<INT> {
            LET $t: HANDLE<INT> = ASYNC { RETURN 1 }
            RETURN $t
        }
        FUNC TAKE_INT_NULL($v: INT|NULL): STRING {
            IF $v == null { RETURN "null" }
            RETURN "int"
        }
        FUNC TAKE_NULL_INT($v: NULL|INT): STRING {
            IF $v == null { RETURN "null" }
            RETURN "int"
        }
        FUNC TAKE_INT_HANDLE($v: INT|HANDLE<ANY>): STRING { RETURN "ok" }
        FUNC TAKE_HANDLE_INT($v: HANDLE<ANY>|INT): STRING { RETURN "ok" }
        FUNC TAKE_NULL_HANDLE($v: NULL|HANDLE<ANY>): STRING { RETURN "ok" }
        FUNC TAKE_HANDLE_NULL($v: HANDLE<ANY>|NULL): STRING { RETURN "ok" }
        FUNC WRAP_INT_NULL(): INT|NULL { RETURN INT_RET() }
        FUNC WRAP_NULL_HANDLE(): NULL|HANDLE<ANY> { RETURN HANDLE_RET() }
        LET $a: STRING = TAKE_INT_NULL(INT_RET())
        ASSERT_EQ $a "int"
        LET $b: STRING = TAKE_INT_NULL(NULL_RET())
        ASSERT_EQ $b "null"
        LET $c: STRING = TAKE_NULL_INT(INT_RET())
        ASSERT_EQ $c "int"
        LET $d: STRING = TAKE_NULL_INT(NULL_RET())
        ASSERT_EQ $d "null"
        LET $e: STRING = TAKE_INT_HANDLE(INT_RET())
        LET $f: STRING = TAKE_INT_HANDLE(HANDLE_RET())
        LET $g: STRING = TAKE_HANDLE_INT(HANDLE_RET())
        LET $h: STRING = TAKE_NULL_HANDLE(NULL_RET())
        LET $i: STRING = TAKE_NULL_HANDLE(HANDLE_RET())
        LET $j: STRING = TAKE_HANDLE_NULL(HANDLE_RET())
        LET $k: INT|NULL = WRAP_INT_NULL()
        LET $l: NULL|HANDLE<ANY> = WRAP_NULL_HANDLE()
        ASSERT_EQ $k 42
    "#};
    run_script(&root, script).expect("vague union members admit matching function results");
}

#[test]
fn vague_union_function_arguments_reject_non_members() {
    // Non-members never enter a vague union through a nested call:
    // a `STRING` result is neither `INT` nor `NULL`, an `INT` result
    // is neither `NULL` nor a handle, and a `HANDLE<VOID>` result
    // never satisfies the bare-handle `HANDLE<ANY>` member (the
    // void-payload exclusion), in argument position alike.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let cases: [(&str, &str, &str, &str); 3] = [
        (
            indoc! {r#"
                FUNC STR_RET(): STRING { RETURN "s" }
                FUNC TAKE($v: INT|NULL): STRING { RETURN "ok" }
                LET $a: STRING = TAKE(STR_RET())
            "#},
            "expected `INT|NULL`",
            "got `STRING`",
            "string result must not enter INT|NULL",
        ),
        (
            indoc! {r#"
                FUNC INT_RET(): INT { RETURN 42 }
                FUNC TAKE($v: NULL|HANDLE<ANY>): STRING { RETURN "ok" }
                LET $a: STRING = TAKE(INT_RET())
            "#},
            "expected `NULL|HANDLE<ANY>`",
            "got `INT`",
            "int result must not enter NULL|HANDLE<ANY>",
        ),
        (
            indoc! {r#"
                FUNC VOID_HANDLE_RET(): HANDLE<VOID> {
                    LET $t: HANDLE<VOID> = ASYNC { ECHO "x" }
                    RETURN $t
                }
                FUNC TAKE($v: INT|HANDLE<ANY>): STRING { RETURN "ok" }
                LET $a: STRING = TAKE(VOID_HANDLE_RET())
            "#},
            "expected `INT|HANDLE<ANY>`",
            "got `HANDLE<VOID>`",
            "void-payload handle must not enter HANDLE<ANY>",
        ),
    ];
    for (script, want_expected, want_got, why) in cases {
        let err = run_script(&root, script).expect_err(why);
        let text = err.to_string();
        assert!(text.contains(want_expected), "{why}: {text}");
        assert!(text.contains(want_got), "{why}: {text}");
    }
}

#[test]
fn union_interior_widening_flows_in_bind_argument_and_return() {
    // Widening inside a container is zero-conversion identity in
    // every position: a `LIST<INT|STRING>` returns as
    // `LIST<INT|STRING|BOOL>` (interior union distribution), and a
    // `HANDLE<INT|STRING>` binds into a `HANDLE<INT|STRING|BOOL>`
    // slot and nests into a wide-handle parameter directly.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC WIDEN($xs: LIST<INT|STRING>): LIST<INT|STRING|BOOL> {
            RETURN $xs
        }
        FUNC TAKE_HANDLE($h: HANDLE<INT|STRING|BOOL>): STRING { RETURN "ok" }
        LET $ys: LIST<INT|STRING> = [1, "a"]
        LET $zs: LIST<INT|STRING|BOOL> = WIDEN($ys)
        LET $h1: HANDLE<INT|STRING> = ASYNC { RETURN 1 }
        LET $h2: HANDLE<INT|STRING|BOOL> = $h1
        LET $ok: STRING = TAKE_HANDLE($h1)
        ASSERT_EQ $ok "ok"
    "#};
    run_script(&root, script).expect("union interior widening flows in every position");
}

#[test]
fn func_any_return_admits_all_branches() {
    // Declared ANY admits every terminal type top-down; the function
    // still runs and both paths execute.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        FUNC WIDE($c: BOOL): ANY {
            IF $c {
                RETURN 1
            } ELSE {
                RETURN PARSE_JSON("[2]")
            }
        }
        LET $a: ANY = WIDE(true)
        LET $b: ANY = WIDE(false)
        WRITE out.txt "{{ $a }}{{ $b }}"
    "#};
    run_script(&root, script).expect("widened returns run");
}
#[test]
fn ungated_any_argument_fails_naming_the_gate() {
    // An ANY value straight into a MAP parameter fails statically;
    //binding through LET first coerces at the gate and passes.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $hit: BOOL = HAS_KEY(PARSE_JSON("{\"a\": 1}"), "a")
    "#};
    let err = run_script(&root, script).expect_err("ungated ANY must fail");
    assert!(err.to_string().contains("bind through LET"), "{err}");
    let script = indoc! {r#"
        IMPORT [STD]
        LET $m: MAP<ANY> = PARSE_JSON("{\"a\": 1}")
        LET $hit: BOOL = HAS_KEY($m, "a")
        ASSERT_EQ $hit true
    "#};
    run_script(&root, script).expect("gated ANY runs");
}

#[test]
fn func_return_only_inside_loop_fails() {
    // Loops may trip zero times: a RETURN solely inside FOR leaves
    // fallthrough reachable.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC FIRST($xs: LIST<ANY>): INT {
            FOR $x: INT IN $xs {
                RETURN $x
            }
        }
    "#};
    let err = run_script(&root, script).expect_err("loop-only return must fail");
    assert!(
        err.to_string().contains("may fall through with no RETURN"),
        "{err}"
    );
}

#[test]
fn func_guarded_return_without_fallback_fails() {
    // A conditionally-guarded RETURN with no unconditional fallback
    // leaves fallthrough reachable. The guard name declares inside
    // the body: entry top-level ENV never leaks into a callee (#322).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC MAYBE(): STRING {
            ENV STATIC_CHECK_DEMO_GUARD=1
            [env:STATIC_CHECK_DEMO_GUARD] RETURN "yes"
        }
    "#};
    let err = run_script(&root, script).expect_err("guarded return must fail");
    assert!(
        err.to_string().contains("may fall through with no RETURN"),
        "{err}"
    );
}

#[test]
fn func_without_return_annotation_fails_at_parse() {
    // #287: the annotation is mandatory. Missing `: TYPE` is a parse
    // error naming the fix, raised before any step executes.
    for script in [
        "FUNC FOO() { RETURN 1 }\n",
        "FUNC FOO($x: INT) { RETURN $x }\n",
        "ASYNC FUNC FETCH() { RETURN $t }\n",
    ] {
        let err = oxdock_core::parse_script(script).expect_err("missing : TYPE must fail");
        assert!(err.to_string().contains("requires a return type"), "{err}");
    }
}

#[test]
fn func_wrong_return_type_names_function_expected_and_site() {
    // Every terminal RETURN checks top-down against the declaration.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC ADD($a: INT, $b: INT): INT {
            RETURN "nope"
        }
    "#};
    let err = run_script(&root, script).expect_err("wrong return must fail");
    let text = err.to_string();
    assert!(text.contains("declares INT"), "{text}");
    assert!(text.contains("line 2"), "{text}");
    assert!(text.contains("yields \"nope\""), "{text}");
}

#[test]
fn func_bare_return_in_non_void_fails() {
    // Bare RETURN is the void exit: it never satisfies a value type,
    // not even STRING.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC S(): STRING {
            RETURN
        }
    "#};
    let err = run_script(&root, script).expect_err("bare return must fail");
    assert!(err.to_string().contains("bare RETURN"), "{err}");
}

#[test]
fn func_void_with_value_return_fails() {
    // Any RETURN <expr> inside a VOID function is a static error.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC V(): VOID {
            RETURN "oops"
        }
    "#};
    let err = run_script(&root, script).expect_err("value in VOID must fail");
    assert!(err.to_string().contains("declares VOID"), "{err}");
}

#[test]
fn func_void_fallthrough_and_bare_pass() {
    // VOID alone admits fallthrough and bare RETURN.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC QUIET(): VOID {
            ECHO hi
        }
        FUNC STILL(): VOID {
            RETURN
        }
        QUIET()
        STILL()
        WRITE out.txt "done"
    "#};
    run_script(&root, script).expect("void exits run");
}

#[test]
fn func_void_used_as_value_fails() {
    // A VOID call used as a value is a static error naming the void.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC V(): VOID {
            ECHO hi
        }
        LET $x: INT = V()
    "#};
    let err = run_script(&root, script).expect_err("void as value must fail");
    assert!(err.to_string().contains("no value to bind"), "{err}");
}

#[test]
fn async_func_non_handle_declared_type_fails() {
    // ASYNC FUNC must declare exactly HANDLE or HANDLE<T>: root-level
    // unions and every non-HANDLE spelling are rejected up front.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    for (decl, want) in [
        ("VOID", "declares VOID"),
        ("STRING", "declares STRING"),
        (
            "HANDLE<INT> | HANDLE<STRING>",
            "HANDLE<INT> | HANDLE<STRING>",
        ),
    ] {
        let script = format!(
            "ASYNC FUNC FETCH(): {decl} {{\n    ECHO hi\n}}\n",
            decl = decl,
        );
        let err = run_script(&root, &script).expect_err("non-handle ASYNC must fail");
        assert!(
            err.to_string().contains("must declare HANDLE"),
            "{want}: {err}"
        );
    }
}

#[test]
fn async_func_non_handle_path_fails() {
    // Every path of an ASYNC FUNC must RETURN a real handle.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        ASYNC FUNC FETCH(): HANDLE<STRING> {
            RETURN 1
        }
    "#};
    let err = run_script(&root, script).expect_err("non-handle path must fail");
    let text = err.to_string();
    assert!(text.contains("HANDLE<STRING>"), "{text}");
    assert!(text.contains("line 2"), "{text}");
}

#[test]
fn async_func_handle_task_passes() {
    // The happy path: spawn a typed task, return its handle, await it.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        ASYNC FUNC FETCH(): HANDLE<STRING> {
            LET $t: HANDLE<STRING> = ASYNC { RETURN "hi" }
            RETURN $t
        }
        LET $h: HANDLE<STRING> = FETCH()
        LET $s: STRING = AWAIT $h
        ASSERT_EQ $s "hi"
    "#};
    run_script(&root, script).expect("async func runs");
}

#[test]
fn func_handle_params_agree_across_gates() {
    // Call-site args use the same handle semantics as declared
    // returns: shaped satisfies ANY by payload (VOID never flows
    // anywhere), ANY satisfies only ANY. Bare HANDLE is not a
    // declaration type at all. A drift here would be a silent
    // soundness hole, so this pins all four flows end to end.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC TAKES($t: HANDLE<ANY>): VOID {
            AWAIT $t
        }
        FUNC TAKES_TYPED($t: HANDLE<STRING>): STRING {
            LET $s: STRING = AWAIT $t
            RETURN $s
        }
        LET $shaped: HANDLE<STRING> = ASYNC { RETURN "hi" }
        LET $shaped2: HANDLE<STRING> = ASYNC { RETURN "hi" }
        LET $any_copy: HANDLE<ANY> = $shaped
        TAKES($any_copy)
        LET $out: STRING = TAKES_TYPED($shaped2)
        ASSERT_EQ $out "hi"
        WRITE out.txt "done"
    "#};
    run_script(&root, script).expect("handle params agree");
    for (script, want) in [
        (
            "FUNC TAKES($t: HANDLE<ANY>): VOID {\n    AWAIT $t\n}\nLET $v: HANDLE<VOID> = ASYNC { ECHO hi }\nTAKES($v)\n",
            "got `HANDLE<VOID>`",
        ),
        (
            "FUNC TAKES_TYPED($t: HANDLE<STRING>): VOID {\n    AWAIT $t\n}\nLET $v: HANDLE<ANY> = ASYNC { RETURN \"hi\" }\nTAKES_TYPED($v)\n",
            "expected `HANDLE<STRING>`, got `HANDLE<ANY>`",
        ),
        (
            "FUNC TAKES($t: HANDLE): VOID {\n    AWAIT $t\n}\n",
            "bare `HANDLE` is not a declaration type",
        ),
    ] {
        let temp = GuardedPath::tempdir().unwrap();
        let root = guard_root(&temp);
        let err = run_script(&root, script).expect_err("handle mismatch must fail");
        assert!(err.to_string().contains(want), "{want}: {err}");
    }
}

#[test]
fn void_outside_return_or_handle_payload_fails() {
    // VOID is position-locked: bare function returns and direct
    // HANDLE payloads only. Every other spelling -- variables,
    // parameters, fields, union members, container elements, alias
    // uses -- fails naming the site, no matter how deeply nested.
    let cases = [
        "LET $x: VOID = 1\n",
        "LET $x: LIST<VOID> = []\n",
        "LET $x: MAP<f: VOID> = {}\n",
        "LET $x: INT|VOID = 1\n",
        "FUNC F($p: LIST<VOID>): INT {\n    RETURN 0\n}\n",
        "FUNC F(): LIST<VOID> {\n    RETURN []\n}\n",
        "TYPE T = LIST<VOID>\nLET $x: T = []\n",
        "TYPE U = INT|VOID\nLET $x: U = 1\n",
        "LET $t: HANDLE<LIST<VOID>> = ASYNC { ECHO hi }\n",
    ];
    for script in cases {
        let temp = GuardedPath::tempdir().unwrap();
        let root = guard_root(&temp);
        let err = run_script(&root, script).expect_err("misplaced VOID must fail");
        assert!(err.to_string().contains("VOID"), "{script:?}: {err}");
    }
}

#[test]
fn bare_handle_declaration_fails() {
    // Bare HANDLE is not a declaration type: every site names a
    // payload (HANDLE<T>) or explicit unknown (HANDLE<ANY>).
    let cases = [
        "LET $t: HANDLE = ASYNC { ECHO hi }\n",
        "FUNC F(): HANDLE {\n    RETURN $t\n}\n",
        "FUNC F($t: HANDLE): VOID {\n    AWAIT $t\n}\n",
        "ASYNC FUNC F(): HANDLE {\n    RETURN $t\n}\n",
        "TYPE H = HANDLE\nLET $t: H = ASYNC { ECHO hi }\n",
        "LET $t: LIST<HANDLE> = []\n",
    ];
    for script in cases {
        let temp = GuardedPath::tempdir().unwrap();
        let root = guard_root(&temp);
        let err = run_script(&root, script).expect_err("bare HANDLE must fail");
        assert!(
            err.to_string()
                .contains("bare `HANDLE` is not a declaration type"),
            "{script:?}: {err}"
        );
    }
}

#[test]
fn handle_void_return_and_join_pass() {
    // The two legal VOID positions, end to end: a plain FUNC may
    // declare HANDLE<VOID> and hand the task out for a bare join.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC M(): HANDLE<VOID> {
            LET $t: HANDLE<VOID> = ASYNC { ECHO hi }
            RETURN $t
        }
        LET $h: HANDLE<VOID> = M()
        AWAIT $h
        WRITE out.txt "done"
    "#};
    run_script(&root, script).expect("void handle round-trips");
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "done");
}

#[test]
fn func_generic_return_checks() {
    // Containers recurse structurally: matching payloads pass,
    // mismatched payloads fail naming the site.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        FUNC FIRST($xs: LIST<INT>): INT {
            FOR $x: INT IN $xs {
                RETURN $x
            }
            RETURN 0
        }
        LET $v: INT = FIRST([1, 2])
        ASSERT_EQ $v 1
    "#};
    run_script(&root, script).expect("generic returns run");
    let script = indoc! {r#"
        FUNC FIRST($xs: LIST<STRING>): STRING {
            RETURN 1
        }
    "#};
    let err = run_script(&root, script).expect_err("mismatched generic must fail");
    let text = err.to_string();
    assert!(text.contains("declares STRING"), "{text}");
    assert!(text.contains("yields INT"), "{text}");
}

#[test]
fn await_void_task_capture_fails_but_join_passes() {
    // HANDLE<VOID> tasks join with bare AWAIT; capturing into a
    // variable is a static error (no silent-0).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $t: HANDLE<VOID> = ASYNC { ECHO hi }
        LET $o: STRING = AWAIT $t
    "#};
    let err = run_script(&root, script).expect_err("void capture must fail");
    assert!(err.to_string().contains("HANDLE<VOID>"), "{err}");
    let script = indoc! {r#"
        LET $t: HANDLE<VOID> = ASYNC { ECHO hi }
        AWAIT $t
        WRITE out.txt "done"
    "#};
    run_script(&root, script).expect("void join runs");
}

#[test]
fn assign_async_non_handle_decl_rejected() {
    // Every ASYNC position is HANDLE-headed: VOID, INT, and STRING
    // declarations fail naming the variable and the offending decl.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    for decl in ["VOID", "INT", "STRING"] {
        let script = format!("LET $t: {decl} = ASYNC {{ ECHO hi }}\n", decl = decl,);
        let err = run_script(&root, &script).expect_err("non-handle ASYNC must fail");
        assert!(err.to_string().contains("not HANDLE"), "{decl}: {err}");
    }
}

#[test]
fn func_undeclared_variable_fails_at_run_start() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $x: INT = $nope
    "#};
    let err = run_script(&root, script).expect_err("undeclared must fail");
    assert!(err.to_string().contains("undefined variable"), "{err}");
}

#[test]
fn static_math_inference_keeps_int_and_float() {
    // Exact operative rules: INT op INT stays INT (gateless into INT
    // positions), FLOAT mixes promote, non-numerics fail statically.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $a: INT = 6
        LET $b: INT = 7
        LET $c: INT = $a + $b
        LET $f: FLOAT = $a + 0.5
        ASSERT_EQ $c 13
    "#};
    run_script(&root, script).expect("typed math runs");
    let script = indoc! {r#"
        LET $c: INT = "a" + "b"
    "#};
    let err = run_script(&root, script).expect_err("string math must fail");
    assert!(
        err.to_string().contains("arithmetic requires Int or Float"),
        "{err}"
    );
}

#[test]
fn static_dead_guards_excluded_from_classification() {
    // A `[bool:false]` RETURN is statically unreachable: it neither
    // voids the function nor satisfies completeness.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC QUIET(): VOID {
            [bool:false] RETURN 1
            ECHO hi
        }
        QUIET()
    "#};
    run_script(&root, script).expect("dead return ignored");
    // And `[bool:true]` counts as unconditional.
    let script = indoc! {r#"
        FUNC LOUD(): INT {
            [bool:true] RETURN 1
        }
        LET $x: INT = LOUD()
        ASSERT_EQ $x 1
    "#};
    run_script(&root, script).expect("live guard counts");
}

#[test]
fn static_else_if_condition_is_checked() {
    // ELSE IF conditions evaluate at runtime, so undeclared names in
    // them fail the pre-pass like any other condition.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $c: BOOL = false
        IF $c {
            ECHO one
        } ELSE IF $nope {
            ECHO two
        }
    "#};
    let err = run_script(&root, script).expect_err("else-if cond must fail");
    assert!(err.to_string().contains("undefined variable"), "{err}");
}

#[test]
fn static_capture_command_is_checked() {
    // The captured command runs before the declaration lands: a bad
    // arity inside fails before the LET is examined.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $x: INT = INT("a", "b")
    "#};
    let err = run_script(&root, script).expect_err("capture arity must fail");
    assert!(err.to_string().contains("expects 1 argument(s)"), "{err}");
}

#[test]
fn static_timeout_duration_is_checked() {
    // A dynamic timeout evaluates before the body runs.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        TIMEOUT $nope {
            ECHO hi
        }
    "#};
    let err = run_script(&root, script).expect_err("timeout expr must fail");
    assert!(err.to_string().contains("undefined variable"), "{err}");
}

#[test]
fn static_exclusive_platform_guards_share_scope() {
    // Disjoint platform pairs can never both fire: same-scope
    // declarations under them shadow across exclusive paths instead
    // of erroring. Only the live platform executes. Each pair runs
    // in its own script since pairs overlap each other (`unix`
    // covers macOS and Linux).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    for script in [
        indoc! {r#"
            [family:unix] LET $o: STRING = "unix"
            [family:windows] LET $o: STRING = "windows"
        "#},
        indoc! {r#"
            [os:macos] LET $o: STRING = "macos"
            [os:linux] LET $o: STRING = "linux"
            [family:unix] WRITE out.txt "{{ $o }}"
        "#},
    ] {
        run_script(&root, script).expect("exclusive guards share scope");
    }
}

#[test]
fn static_overlapping_platform_guards_still_error() {
    // Overlapping pairs share no disjointness proof (`os:macos`
    // meets the `family:unix` alias on `macos`, same guard twice
    // trivially overlaps), so same-scope duplicates fail.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    for guarded in [
        indoc! {r#"
            [os:macos] LET $o: STRING = "m"
            [family:unix] LET $o: STRING = "u"
        "#},
        indoc! {r#"
            [family:unix] LET $o: STRING = "u"
            [family:unix] LET $o: STRING = "u2"
        "#},
        indoc! {r#"
            [os:macos] LET $o: STRING = "m"
            [os:linux] LET $o: STRING = "l"
            [family:unix] LET $o: STRING = "u"
        "#},
    ] {
        let err = run_script(&root, guarded).expect_err("overlapping must fail");
        assert!(err.to_string().contains("redeclaration error"), "{err}");
    }
    // But `macos` vs `linux` alone are disjoint and pass.
    let script = indoc! {r#"
        [os:macos] LET $o: STRING = "m"
        [os:linux] LET $o: STRING = "l"
    "#};
    run_script(&root, script).expect("`macos` vs `linux` share scope");
}

#[test]
fn static_unsatisfiable_guard_is_dead() {
    // `[family:unix]` + `[family:windows]` on one step can never fire: the step is
    // skipped entirely, so its RETURN neither voids nor satisfies.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC NEVER(): VOID {
            ECHO hi
        }
        NEVER()
    "#};
    run_script(&root, script).expect("void runs");
    let script = indoc! {r#"
        FUNC VOIDDESPITEDEAD(): VOID {
            [family:unix] [family:windows] RETURN 1
            ECHO hi
        }
        VOIDDESPITEDEAD()
    "#};
    run_script(&root, script).expect("dead return ignored");
}

#[test]
fn static_guarded_read_sees_only_live_entry() {
    // Same name, disjoint types, read under one guard: only the live
    // entry participates, so no unification error.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        [family:unix] LET $val: STRING = "path"
        [family:windows] LET $val: INT = 100
        [family:unix] ECHO $val
    "#};
    run_script(&root, script).expect("guarded read passes");
}

#[test]
fn static_unguarded_read_of_split_types_fails() {
    // Unguarded read sees both live entries: genuinely ambiguous.
    // (ECHO stringifies at runtime, so it stays unchecked — the read
    // below goes through a typed LET instead.)
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        [family:unix] LET $val: STRING = "path"
        [family:windows] LET $val: INT = 100
        LET $copy: STRING = $val
    "#};
    let err = run_script(&root, script).expect_err("ambiguous read must fail");
    assert!(err.to_string().contains("cannot unify"), "{err}");
}

#[test]
fn static_read_outside_coverage_is_undeclared() {
    // Declared under one guard only, read where it never binds.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        INHERIT_ENV [STATIC_CHECK_COVERAGE_A]
        [eq(env:STATIC_CHECK_COVERAGE_A, "1")] LET $o: STRING = "covered"
        [eq(env:STATIC_CHECK_COVERAGE_A, "2")] LET $s: STRING = $o
    "#};
    let err = run_script(&root, script).expect_err("uncovered read must fail");
    assert!(err.to_string().contains("undefined variable"), "{err}");
}

#[test]
fn static_unguarded_read_needs_full_coverage() {
    // Declared under `[family:unix]` only, read unconditionally: some
    // reachable path (Windows) never binds it.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        [family:unix] LET $o: STRING = "unix_only"
        LET $s: STRING = $o
    "#};
    let err = run_script(&root, script).expect_err("uncovered read must fail");
    assert!(
        err.to_string().contains("not guaranteed to be defined"),
        "{err}"
    );
}

#[test]
fn static_covered_partition_read_passes() {
    // Canonical split: Unix + Windows declarations cover every host,
    // so the unguarded read is exhaustive.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        [family:unix] LET $o: STRING = "unix"
        [family:windows] LET $o: STRING = "windows"
        LET $s: STRING = $o
    "#};
    run_script(&root, script).expect("covered read passes");
}

#[test]
fn static_split_guarded_declare_with_unguarded_read_fails() {
    // Pins the reported playground_copy.oxfile bug: two disjoint-guarded
    // declarations with one unguarded read are not covered on all paths
    // (WITH_MAIN unset or otherwise valued binds nothing).
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        INHERIT_ENV [PLAYGROUND_MAIN]
        [eq(env:PLAYGROUND_MAIN, "0")] LET $body: STRING = RUN echo head
        [eq(env:PLAYGROUND_MAIN, "1")] LET $body: STRING = RUN echo main
        LET $copy: STRING = $body
    "#};
    let err = run_script(&root, script).expect_err("split declare must fail static");
    assert!(
        err.to_string().contains("not guaranteed to be defined"),
        "{err}"
    );
}

#[test]
fn static_for_var_readable_under_enclosing_block_guard() {
    // A block guard covers the whole subtree, including loop bodies
    // and inline blocks: a loop variable declared under a guard reads
    // cleanly anywhere beneath it. Without that coverage the read site
    // looks unguarded next to the guarded declaration and the check
    // fails code that runs correctly. An env guard keeps this live on
    // every platform (open env domains never prove unsatisfiable, so
    // the body always analyzes); FOO stays unset, so execution skips
    // the block deterministically everywhere.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        INHERIT_ENV [FOO]
        [eq(env:FOO, "1")] {
            LET $progs: LIST<STRING> = ["htop", "vi"]
            FOR $prog: STRING IN $progs {
                LET $echoed: STRING = { RETURN $prog }
                ECHO $echoed
            }
        }
    "#};
    run_script(&root, script).expect("loop var reads under its own block guard");
}

#[test]
fn guarded_target_selection_with_unconditional_capture() {
    // Fixed playground_copy.oxfile producer shape: the branch selects a
    // plain string under guard; the RUN capture runs unconditionally, so
    // every downstream read is covered on all paths.
    let script = indoc! {r#"
        INHERIT_ENV [PLAYGROUND_MAIN]
        LET $target: STRING = "HEAD"
        [eq(env:PLAYGROUND_MAIN, "1")] $target = "main"
        LET $body: STRING = RUN echo diff $target
        WRITE out.txt "{{ $body }}"
    "#};
    for (value, expected) in [("1", "diff main"), ("0", "diff HEAD"), ("2", "diff HEAD")] {
        let temp = GuardedPath::tempdir().unwrap();
        let root = guard_root(&temp);
        let steps = oxdock_core::parse_script(script).unwrap();
        let mut io_cfg = ExecIo::new();
        io_cfg.insert_inherit_env("PLAYGROUND_MAIN", value);
        run_steps_with_context_result_with_io(&root, &root, &steps, io_cfg).unwrap();
        assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), expected);
    }
    // Unset variable takes the default branch with no static error.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let steps = oxdock_core::parse_script(script).unwrap();
    run_steps_with_context_result_with_io(&root, &root, &steps, ExecIo::new()).unwrap();
    assert_eq!(read_trimmed(&root.join("out.txt").unwrap()), "diff HEAD");
}

#[test]
fn static_exclusive_arch_guards_share_scope() {
    // Disjoint arch pairs shadow across exclusive paths instead of
    // erroring; the same arch twice still overlaps and fails.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        [arch:x86_64] LET $o: STRING = "x"
        [arch:aarch64] LET $o: STRING = "a"
    "#};
    run_script(&root, script).expect("exclusive arch guards share scope");
    let script = indoc! {r#"
        [arch:x86_64] LET $o: STRING = "x"
        [arch:x86_64] LET $o: STRING = "y"
    "#};
    let err = run_script(&root, script).expect_err("same arch twice must fail");
    assert!(err.to_string().contains("redeclaration error"), "{err}");
}

#[test]
fn arch_guard_runs_on_host_arch_only() {
    // Runtime anchor: the host arch fires, any other valid arch
    // skips without error.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let host = std::env::consts::ARCH;
    let other = if host == "x86_64" {
        "aarch64"
    } else {
        "x86_64"
    };
    let script = formatdoc! {r#"
        [arch:{host}] WRITE hit.txt "hit"
        [arch:{other}] WRITE miss.txt "miss"
    "#};
    run_script(&root, &script).expect("arch gates run");
    assert_eq!(read_trimmed(&root.join("hit.txt").unwrap()), "hit");
    assert!(!exists(&root, "miss.txt"));
}

#[test]
fn static_generic_annotations_enforce_shapes() {
    // Shaped spellings resolve through the single choke and enforce
    // at the boundary with indexed paths.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        LET $ms: LIST<MAP<ANY>> = [{a: 1}, {b: 2}]
        LET $ns: LIST<LIST<INT>> = [[1], [2, 3]]
        LET $p: MAP<name: STRING, age: INT> = {name: "x", age: 3}
    "#};
    run_script(&root, script).expect("shaped declarations pass");
    let err =
        run_script(&root, "LET $ms: LIST<MAP<ANY>> = [1]\n").expect_err("bad element must fail");
    assert!(err.to_string().contains("[0]"), "{err}");
    let err =
        run_script(&root, "LET $p: MAP<name: STRING> = {}\n").expect_err("missing field must fail");
    assert!(err.to_string().contains("missing field"), "{err}");
    let err = run_script(&root, "LET $p: MAP<name: STRING> = {name: \"x\", z: 1}\n")
        .expect_err("extra field must fail");
    assert!(err.to_string().contains("unknown field"), "{err}");
    // Arity and shape misuse fail naming the rule.
    for (script, needle) in [
        ("LET $x: LIST<MAP, INT> = []\n", "`LIST` takes exactly one"),
        ("LET $x: MAP<STRING, INT> = {}\n", "`MAP` fields require"),
        ("LET $x: STRING<INT> = \"s\"\n", "takes no type arguments"),
        ("LET $x: NOPE<INT> = 1\n", "unknown type"),
    ] {
        let err = run_script(&root, script).expect_err("bad shape must fail");
        assert!(err.to_string().contains(needle), "{err}");
    }
}

#[test]
fn static_type_aliases_define_once_use_everywhere() {
    // `TYPE` binds one name per run; use sites enforce structurally
    // through the alias, including nesting and forward refs.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $early: PERSON = {name: "pre", age: 1}
        TYPE PERSON = MAP<name: STRING, age: INT>
        TYPE TEAM = LIST<PERSON>
        LET $t: TEAM = [{name: "a", age: 1}]
        LET $n: STRING = $t.0.name
        ASSERT_EQ $n "a"
        LET $ts: LIST<STRING> = TYPES()
        ASSERT_CONTAINS $ts "PERSON"
    "#};
    run_script(&root, script).expect("aliases resolve run-wide");
    let err = run_script(
        &root,
        "TYPE PERSON = MAP<name: STRING>\nLET $x: PERSON = {age: 1}\n",
    )
    .expect_err("missing field through alias must fail");
    assert!(err.to_string().contains("missing field"), "{err}");
    let err =
        run_script(&root, "TYPE A = MAP\nTYPE A = MAP\n").expect_err("duplicate alias must fail");
    assert!(err.to_string().contains("already defined"), "{err}");
    let err = run_script(&root, "TYPE A = LIST<A>\nLET $x: A = []\n")
        .expect_err("direct cycle must fail");
    assert!(err.to_string().contains("cycle"), "{err}");
    let err = run_script(
        &root,
        "TYPE A = LIST<B>\nTYPE B = LIST<A>\nLET $x: A = []\n",
    )
    .expect_err("mutual cycle must fail");
    assert!(err.to_string().contains("cycle"), "{err}");
    let err = run_script(&root, "TYPE STRING = MAP\n").expect_err("builtin collision must fail");
    assert!(err.to_string().contains("collides"), "{err}");
    let err = run_script(&root, "FUNC F(): VOID {\n}\nTYPE F = MAP\n")
        .expect_err("func name collision must fail");
    assert!(
        err.to_string().contains("collides with function `F`"),
        "{err}"
    );
    // Generic spellings work in every declaration form.
    let script = indoc! {r#"
        FUNC FIRST($ms: LIST<MAP<ANY>>): LIST<MAP<ANY>> {
            RETURN $ms
        }
        LET $got: LIST<MAP<ANY>> = FIRST([{a: 1}])
        FOR $m: MAP<ANY> IN $got {
            ECHO hi
        }
    "#};
    run_script(&root, script).expect("generic FUNC param and FOR var pass");
}

#[test]
fn static_literal_shapes_infer_exactly() {
    // Homogeneous literals infer their shape, so conforming literals
    // check exactly (including through nesting); heterogeneous and
    // empty literals stay coarse for the runtime walk to decide.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC FIRST($ms: LIST<MAP<ANY>>): LIST<MAP<ANY>> {
            RETURN $ms
        }
        LET $got: LIST<MAP<ANY>> = FIRST([{a: 1}])
        LET $one: MAP<name: STRING> = {name: "x"}
        LET $empty: LIST<INT> = []
        LET $mixed: LIST<ANY> = [1, "a"]
    "#};
    run_script(&root, script).expect("conforming literals pass exactly");
    // A dynamic map satisfies a fixed shape only through the
    // runtime walk: the `MAP<ANY>` bind admits at the call, and
    // the missing required field fails naming it.
    let err = run_script(
        &root,
        "IMPORT [STD]\nFUNC F($p: MAP<name: STRING>): MAP<name: STRING> {\nRETURN $p\n}\nLET $m: MAP<ANY> = {a: 1}\nLET $r: MAP<ANY> = F($m)\n",
    )
    .expect_err("dynamic map missing the required field must fail");
    assert!(err.to_string().contains("missing field 'name'"), "{err}");
    // A mistyped element fails before the first step runs.
    let err = run_script(
        &root,
        "IMPORT [STD]\nFUNC FIRST($ms: LIST<MAP<ANY>>): LIST<MAP<ANY>> {\nRETURN $ms\n}\nLET $got: LIST<MAP<ANY>> = FIRST([1])\n",
    )
    .expect_err("mistyped element must fail");
    assert!(err.to_string().contains("TypeMismatch"), "{err}");
}

#[test]
fn static_empty_list_enters_shaped_param_vacuously() {
    // Bare `LIST` is the unknown shape (empty or heterogeneous
    // literal), so it enters `LIST<...>` for the runtime walk to
    // decide, mirroring the bare-`MAP` arm: `[]` runs clean, while a
    // genuinely mistyped element still fails at execution instead of
    // slipping through.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        FUNC FIRST($ms: LIST<STRING>): STRING {
            RETURN "ok"
        }
        LET $r: STRING = FIRST([])
        ASSERT_EQ $r "ok"
    "#};
    run_script(&root, script).expect("empty list enters LIST<STRING>");
    let bad = indoc! {r#"
        FUNC FIRST($ms: LIST<STRING>): STRING {
            RETURN "ok"
        }
        LET $r: STRING = FIRST([{a: 1}, "a"])
    "#};
    let err =
        run_script(&root, bad).expect_err("map element into LIST<STRING> must fail at runtime");
    assert!(
        err.to_string().contains("expected STRING, got MAP"),
        "{err}"
    );
}

#[test]
fn type_describe_reports_alias_targets() {
    // Aliases introspect like named types: `TYPES()` lists them and
    // `TYPE_DESCRIBE` names the canonical target spelling. Unknown
    // names still fail instead of describing nothing.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        TYPE PERSON = MAP<name: STRING, age: INT>
        LET $d: MAP<name: STRING, summary: STRING, docs: STRING> = TYPE_DESCRIBE("PERSON")
        ASSERT_EQ $d.name "PERSON"
        ASSERT_CONTAINS $d.summary "MAP<name: STRING, age: INT>"
        ASSERT_CONTAINS $d.docs "TYPE PERSON = MAP<name: STRING, age: INT>"
    "#};
    run_script(&root, script).expect("alias describes its target");
    let err = run_script(
        &root,
        "IMPORT [STD]\nLET $d: MAP<ANY> = TYPE_DESCRIBE(\"NOPE\")\n",
    )
    .expect_err("unknown type must still fail");
    assert!(err.to_string().contains("unknown type `NOPE`"), "{err}");
}

#[test]
fn describe_enforces_its_documented_shape() {
    // The `FUNC_DESCRIBE` return tag promises a record, so the boundary
    // enforces it: even a parameterless function mints a LIST for
    // `params`, never an empty STRING. Binding the full documented
    // shape proves the tag and the minted value agree.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        IMPORT [STD]
        LET $d: MAP<name: STRING, module: STRING, kind: STRING, params: LIST<MAP<ANY>>, returns: STRING, rpn: BOOL, summary: STRING> = FUNC_DESCRIBE("STD::TYPES")
        ASSERT_EQ $d.name "STD::TYPES"
        ASSERT_EQ $d.module "STD"
        ASSERT_EQ $d.kind "host"
    "#};
    run_script(&root, script).expect("describe binds its record shape");
}

#[test]
fn static_pipe_param_rejects_non_pipe() {
    // Pipe parameters enforce at the pre-pass: a non-pipe argument
    // fails statically with TypeMismatch before the first step runs.
    // (The extractor repeats the rejection at the boundary with
    // "must be a PIPE"; see `eof_rejects_non_pipe`.)
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(&root, "IMPORT [STD]\nLET $b: BOOL = EOF(\"nope\")\n")
        .expect_err("non-pipe EOF arg must fail statically");
    assert!(err.to_string().contains("TypeMismatch"), "{err}");
    assert!(err.to_string().contains("expected `PIPE`"), "{err}");
    let err = run_script(
        &root,
        "IMPORT [STD]\nLET $m: MAP<a: INT> = {a: 1}\nLET $b: BOOL = EOF($m)\n",
    )
    .expect_err("map EOF arg must fail statically");
    assert!(err.to_string().contains("expected `PIPE`"), "{err}");
}

#[test]
fn static_semaphore_param_rejects_non_semaphore() {
    // Semaphore parameters enforce like pipes: a non-semaphore fails
    // statically with TypeMismatch before the first step runs.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(
        &root,
        "IMPORT [STD]\nLET $n: INT = SEMAPHORE_AVAILABLE(\"nope\")\n",
    )
    .expect_err("non-semaphore arg must fail statically");
    assert!(err.to_string().contains("TypeMismatch"), "{err}");
    assert!(err.to_string().contains("expected `SEMAPHORE`"), "{err}");
}

#[test]
fn static_simple_command_args_participate_in_liveness() {
    // Statement arguments are reads: a variable declared under a
    // guard cannot flow into an unguarded `ECHO` or `{{ }}`
    // interpolation, and undeclared names fail in any argument.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    for (n, script) in [
        "[family:unix] LET $val: STRING = \"path\"\nECHO $val\n",
        "[family:unix] LET $val: STRING = \"path\"\nECHO hello $val\n",
        "ECHO $missing\n",
        "WRITE out.txt $missing\n",
        "LET $code: STRING = \"x\"\nEXIT $missing\n",
    ]
    .iter()
    .enumerate()
    {
        let err = run_script(&root, script).expect_err(&format!("unchecked read must fail #{n}"));
        let text = err.to_string();
        assert!(
            text.contains("undefined variable") || text.contains("not guaranteed to be defined"),
            "{text}"
        );
    }
    // Declared and live on the path: passes.
    let script = indoc! {r#"
        LET $val: STRING = "path"
        ECHO $val
        ECHO hello $val
        WRITE out.txt prefix $val
    "#};
    run_script(&root, script).expect("live reads pass");
    // Quoted `{{ }}` templates are runtime-strict: a missing name is
    // a hard error naming it, never empty. The static gate still
    // skips interiors; the runtime reports the name.
    let script = indoc! {r#"
        WRITE out.txt "{{ $missing }}"
    "#};
    let err = run_script(&root, script).expect_err("missing template name must fail");
    assert!(err.to_string().contains("undefined variable"), "{err:#}");
}

#[test]
fn static_task_and_pipe_names_participate_in_liveness() {
    // Handle names are reads too: unknown task/pipe/list names
    // fail statically with the runtime message shape.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let err = run_script(&root, "AWAIT $t\n").expect_err("unknown task must fail");
    assert!(err.to_string().contains("undefined variable"), "{err}");
    let err = run_script(&root, "CANCEL $t\n").expect_err("unknown task must fail");
    assert!(err.to_string().contains("undefined variable"), "{err}");
    let script = indoc! {r#"
        LET $o: INT = AWAIT $t
    "#};
    let err = run_script(&root, script).expect_err("unknown task must fail");
    assert!(err.to_string().contains("undefined variable"), "{err}");
    let script = indoc! {r#"
        LET $l: STRING = "not-a-list"
        LIST_APPEND $l "x"
    "#};
    let err = run_script(&root, script).expect_err("non-list append must fail");
    assert!(err.to_string().contains("not LIST"), "{err}");
}

#[test]
fn static_set_outside_binding_path_fails() {
    // Mutations are site-aware: `$port` binds under `family:unix`
    // only, so setting it on the Windows path fails statically
    // instead of crashing at runtime.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        [family:unix] LET $port: INT = 8080
        [family:windows] $port = 8081
    "#};
    let err = run_script(&root, script).expect_err("path-unbound SET must fail");
    assert!(err.to_string().contains("undefined variable"), "{err}");
}

#[test]
fn static_rpn_math_keeps_site_context() {
    // Math lowers to RPN; the operand load must see the step guard.
    let temp = GuardedPath::tempdir().unwrap();
    let root = guard_root(&temp);
    let script = indoc! {r#"
        [family:windows] LET $a: INT = 1
        [family:unix] LET $c: INT = $a + 1
    "#};
    let err = run_script(&root, script).expect_err("disjoint math read must fail");
    assert!(err.to_string().contains("undefined variable"), "{err}");
}
