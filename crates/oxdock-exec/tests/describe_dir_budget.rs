//! Entry-budget pin for the moved directory lister.
//!
//! This lives outside `src/` on purpose: the choke-point audit in
//! `oxdock-core` scans the `fs_ops.rs` source for eager tempdir
//! creation, so a tempdir-seeded pin cannot live next to the code
//! without tripping that scanner. An integration test is outside
//! the audit's declared handler-source scope and still runs on
//! every workspace test pass.

use oxdock_exec::fs_ops::describe_dir;
use oxdock_fs::{GuardedPath, PathResolver};

#[cfg_attr(miri, ignore = "lists a real temp dir on the host filesystem")]
#[test]
fn describe_dir_stops_at_entry_budget() {
    let temp = GuardedPath::tempdir().expect("temp dir");
    let root = temp.as_guarded_path().clone();
    let fs = PathResolver::new_guarded(root.clone(), root.clone()).expect("root resolver");
    // Seed under a subdir: the tempdir root itself carries
    // management files (PID lock plus marker) that must not
    // count against the budget under test.
    let sub = root.join("data").expect("join subdir");
    fs.create_dir_all(&sub).expect("create subdir");
    for name in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"] {
        let path = sub.join(name).expect("join seed path");
        fs.write_file(&path, b"data").expect("seed file");
    }
    let full = describe_dir(&fs, &sub, 10, 10);
    assert_eq!(full.lines().count(), 5, "full budget lists every entry");
    let capped = describe_dir(&fs, &sub, 10, 2);
    let lines: Vec<_> = capped.lines().collect();
    assert_eq!(lines.len(), 2, "entry budget truncates the listing");
    assert!(lines[0].ends_with("a.txt"), "budget keeps sorted order");
    assert!(lines[1].ends_with("b.txt"), "budget keeps sorted order");
    let empty = describe_dir(&fs, &sub, 10, 0);
    assert!(empty.is_empty(), "zero budget lists nothing");
}
