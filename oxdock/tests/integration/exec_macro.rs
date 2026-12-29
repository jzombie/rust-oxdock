//! `oxdock_exec!` / `oxdock_spawn!` are self-contained for facade-only
//! consumers: no `oxdock_parser` or `oxdock_core` import is required
//! (or permitted to be necessary), and caller locals named `steps`
//! referenced from `root:`/`args:` are never shadowed by expansion
//! internals. This module deliberately imports only the facade macro
//! names, exactly as a downstream crate would.

#[cfg_attr(
    miri,
    ignore = "opens real capture temp files; blocked under Miri isolation"
)]
#[test]
fn exec_macro_runs_without_parser_import() {
    let root = oxdock::guarded_root_from_cargo!().expect("root");
    // Referenced by `args:` below: expansion must bind args before
    // its own steps block without capturing this local.
    let steps = vec!["--from-steps-var".to_string()];
    let mut output = oxdock::oxdock_exec!(&root, args: steps.clone(), {
        IMPORT [STD];
        WORKSPACE LOCAL;
        LET $a: LIST<STRING> = ARGV();
        ECHO {{ $a }};
    })
    .expect("exec");
    assert_eq!(output.exit_code, 0);
    assert!(
        output
            .stdout_string()
            .expect("stdout")
            .contains("--from-steps-var"),
        "args:steps local must reach ARGV()"
    );
    assert!(steps.len() == 1, "caller local stays intact");
}

#[cfg_attr(
    miri,
    ignore = "opens real capture temp files; blocked under Miri isolation"
)]
#[test]
fn spawn_macro_runs_without_parser_import() {
    let root = oxdock::guarded_root_from_cargo!().expect("root");
    let steps = vec!["--spawned".to_string()];
    let mut spawned = oxdock::oxdock_spawn!(&root, args: steps.clone(), {
        IMPORT [STD];
        WORKSPACE LOCAL;
        LET $a: LIST<STRING> = ARGV();
        ECHO {{ $a }};
    })
    .expect("spawn");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        if spawned.try_wait() == Some(0) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "spawn never finished");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut output = spawned.wait();
    assert_eq!(output.exit_code, 0);
    assert!(
        output
            .stdout_string()
            .expect("stdout")
            .contains("--spawned")
    );
}
