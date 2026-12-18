use indoc::indoc;
use oxdock::{GuardedPath, PathResolver};
use oxdock_process::CommandBuilder;

#[cfg_attr(
    miri,
    ignore = "spawns the CLI binary; Miri does not support process execution"
)]
#[test]
fn cli_binary_runs_script() {
    let tempdir = GuardedPath::tempdir().expect("tempdir");
    let root = tempdir.as_guarded_path().clone();
    let resolver = PathResolver::new(root.as_path(), root.as_path()).expect("resolver");
    let script = root.join("script.ox").expect("script path");
    resolver
        .write_file(&script, b"WRITE out.txt hi")
        .expect("write script");

    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_oxdock"));
    cmd.arg("--script").arg("script.ox");
    cmd.env(oxdock_fs::env::oxdock::WORKSPACE_ROOT, root.display());
    let status = cmd.status().expect("run cli");
    assert!(status.success(), "expected successful CLI exit");
}

#[cfg_attr(
    miri,
    ignore = "spawns the CLI binary; Miri does not support process execution"
)]
#[test]
fn cli_exit_code_relays_script_exit() {
    let tempdir = GuardedPath::tempdir().expect("tempdir");
    let root = tempdir.as_guarded_path().clone();
    let resolver = PathResolver::new(root.as_path(), root.as_path()).expect("resolver");
    let script = root.join("script.ox").expect("script path");
    resolver
        .write_file(&script, b"EXIT 3")
        .expect("write script");

    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_oxdock"));
    cmd.arg("--script").arg("script.ox");
    cmd.env(oxdock_fs::env::oxdock::WORKSPACE_ROOT, root.display());
    let status = cmd.status().expect("run cli");
    assert_eq!(status.code(), Some(3), "host EXIT must reach the OS");
}

#[cfg_attr(
    miri,
    ignore = "spawns the CLI binary; Miri does not support process execution"
)]
#[test]
fn cli_exit_code_is_one_on_plain_failure() {
    let tempdir = GuardedPath::tempdir().expect("tempdir");
    let root = tempdir.as_guarded_path().clone();
    let resolver = PathResolver::new(root.as_path(), root.as_path()).expect("resolver");
    let script = root.join("script.ox").expect("script path");
    resolver
        .write_file(&script, b"ECHO $undefined")
        .expect("write script");

    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_oxdock"));
    cmd.arg("--script").arg("script.ox");
    cmd.env(oxdock_fs::env::oxdock::WORKSPACE_ROOT, root.display());
    let status = cmd.status().expect("run cli");
    assert_eq!(status.code(), Some(1), "non-exit failures stay at 1");
}

#[cfg_attr(
    miri,
    ignore = "spawns the CLI binary; Miri does not support process execution"
)]
#[test]
fn cli_call_argv_binds_verbatim() {
    // Scalar argv binds verbatim like every other boundary: the
    // word `null` stays a string (it passes `STRING|NULL` and
    // fails bare `NULL`). Absent values cross only inside
    // compound JSON arguments, which decode by type.
    let tempdir = GuardedPath::tempdir().expect("tempdir");
    let root = tempdir.as_guarded_path().clone();
    let resolver = PathResolver::new(root.as_path(), root.as_path()).expect("resolver");
    let script = root.join("callfn.oxfile").expect("script path");
    resolver
        .write_file(
            &script,
            indoc! {r#"
                FUNC F($x: NULL): STRING {
                IF $x == null { RETURN "was-null" }
                RETURN "other"
                }
                FUNC G($x: STRING|NULL): STRING {
                IF $x == null { RETURN "was-null" }
                RETURN $x
                }
                FUNC P($p: MAP<a: STRING|NULL, b: STRING|NULL>): STRING {
                IF $p.a == null { IF $p.b == null { RETURN "null/null" }
                RETURN "null/word" }
                IF $p.b == null { RETURN "word/null" }
                RETURN "word/word"
                }
                EXPORT [FUNC F, FUNC G, FUNC P]
            "#}
            .as_bytes(),
        )
        .expect("write script");

    let call = |func: &str, arg: &str| {
        let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_oxdock"));
        cmd.arg("--call").arg(func);
        cmd.arg("--script").arg("callfn.oxfile");
        cmd.arg("--").arg(arg);
        cmd.env(oxdock_fs::env::oxdock::WORKSPACE_ROOT, root.display());
        cmd.output().expect("run cli --call")
    };
    let union_word = call("G", "null");
    assert!(
        union_word.success(),
        "argv word passes STRING|NULL as a string: {:?}",
        union_word.status
    );
    assert_eq!(
        String::from_utf8_lossy(&union_word.stdout).trim(),
        "\"null\""
    );
    let bare = call("F", "null");
    assert!(
        !bare.success(),
        "argv word fails a bare NULL param with a type mismatch"
    );
    let compound = call("P", "{\"a\":null,\"b\":\"null\"}");
    assert!(
        compound.success(),
        "compound JSON argv decodes by field type: {:?}",
        compound.status
    );
    assert_eq!(
        String::from_utf8_lossy(&compound.stdout).trim(),
        "\"null/word\"",
        "field a binds NULL and field b binds the string"
    );
}

#[cfg_attr(
    miri,
    ignore = "spawns CLI binaries; Miri does not support process execution"
)]
#[test]
fn cli_exit_code_relays_guest_exit_over_loopback() {
    let tempdir = GuardedPath::tempdir().expect("tempdir");
    let root = tempdir.as_guarded_path().clone();
    let resolver = PathResolver::new(root.as_path(), root.as_path()).expect("resolver");
    let script = root.join("script.ox").expect("script path");
    resolver
        .write_file(&script, b"REMOTE loop {\n    EXIT 3\n}\n")
        .expect("write script");

    // The guest is the same binary in `--remote-serve` mode, so the
    // handshake agrees by construction. The host must exit with the
    // guest's code, proving the relay crossed the real wire protocol.
    let bin = env!("CARGO_BIN_EXE_oxdock");
    let mut cmd = CommandBuilder::new(bin);
    cmd.arg("--remote")
        .arg(format!("loop=\"{bin}\""))
        .arg("--script")
        .arg("script.ox");
    cmd.env(oxdock_fs::env::oxdock::WORKSPACE_ROOT, root.display());
    let status = cmd.status().expect("run cli");
    assert_eq!(status.code(), Some(3), "guest EXIT must reach the OS");
}
