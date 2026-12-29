//! Cargo workspace resolution (`CARGO_WORKSPACE_MEMBERS`,
//! `CARGO_WORKSPACE_EXCLUDED`, `CARGO_PACKAGE_DIR`): fixture
//! workspaces seeded on a real tempdir, resolved against the root
//! manifest exactly like a consumer pipeline script reads them.

use indoc::indoc;
use oxdock_core::{ExecIo, run_steps_with_context_result_with_io};
use oxdock_fs::{GuardedPath, PathResolver};

fn run_script(root: &GuardedPath, script: &str) -> Result<(), anyhow::Error> {
    let steps =
        oxdock_core::parse_script(&format!("IMPORT [STD]\n{script}")).expect("parse script");
    run_steps_with_context_result_with_io(root, root, &steps, ExecIo::new())
        .map(|_| ())
        .map_err(anyhow::Error::from)
}

fn run_script_err(root: &GuardedPath, script: &str) -> String {
    run_script(root, script)
        .expect_err("script must fail")
        .to_string()
}

/// Seed one fixture file, creating parent directories first.
fn write_file(root: &GuardedPath, rel: &str, content: &str) {
    let resolver = PathResolver::new(root.root(), root.root()).unwrap();
    let path = root.join(rel).unwrap();
    if let Some(parent) = path.parent() {
        resolver.create_dir_all(&parent).unwrap();
    }
    resolver.write_file(&path, content.as_bytes()).unwrap();
}

/// Seed one member package manifest by directory and package name.
fn write_package(root: &GuardedPath, dir: &str, name: &str) {
    write_file(
        root,
        &format!("{dir}/Cargo.toml"),
        &format!("[package]\nname = \"{name}\"\n"),
    );
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn explicit_dot_names_the_root_package() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [package]
            name = "root-pkg"

            [workspace]
            members = [".", "./crates/alpha/"]
        "#},
    );
    write_package(&root, "crates/alpha", "alpha");
    run_script(
        &root,
        indoc! {r#"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 2
            ASSERT_EQ $members.0 "."
            ASSERT_EQ $members.1 "crates/alpha"
            LET $dir: STRING = CARGO_PACKAGE_DIR("root-pkg")
            ASSERT_EQ $dir "."
        "#},
    )
    .unwrap();
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn omitted_dot_still_includes_the_implicit_root_package() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [package]
            name = "root-pkg"

            [workspace]
            members = ["crates/alpha"]
        "#},
    );
    write_package(&root, "crates/alpha", "alpha");
    run_script(
        &root,
        indoc! {r#"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 2
            ASSERT_EQ $members.0 "."
            ASSERT_EQ $members.1 "crates/alpha"
            LET $dir: STRING = CARGO_PACKAGE_DIR("alpha")
            ASSERT_EQ $dir "crates/alpha"
        "#},
    )
    .unwrap();
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn glob_members_keep_only_directories_holding_a_manifest() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [workspace]
            members = ["crates/*"]
        "#},
    );
    write_package(&root, "crates/alpha", "alpha");
    write_package(&root, "crates/beta", "beta");
    write_file(&root, "crates/notes/readme.txt", "not a crate");
    write_file(&root, "crates/plain.txt", "a file, not a directory");
    run_script(
        &root,
        indoc! {r#"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 2
            ASSERT_EQ $members.0 "crates/alpha"
            ASSERT_EQ $members.1 "crates/beta"
        "#},
    )
    .unwrap();
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn glob_excludes_expand_and_drop_members() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [workspace]
            members = ["crates/*"]
            exclude = ["crates/sk*"]
        "#},
    );
    write_package(&root, "crates/alpha", "alpha");
    write_package(&root, "crates/skip-a", "skip-a");
    write_package(&root, "crates/skip-b", "skip-b");
    run_script(
        &root,
        indoc! {r#"
            LET $excluded: LIST<STRING> = CARGO_WORKSPACE_EXCLUDED()
            ASSERT_EQ LEN($excluded) 2
            ASSERT_EQ $excluded.0 "crates/skip-a"
            ASSERT_EQ $excluded.1 "crates/skip-b"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 1
            ASSERT_EQ $members.0 "crates/alpha"
        "#},
    )
    .unwrap();
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn literal_exclude_prefixes_cover_nested_members_and_stay_literal() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [workspace]
            members = ["crates/*", "crates/foo/inner"]
            exclude = ["crates/foo", "crates/gone"]
        "#},
    );
    write_package(&root, "crates/foo", "foo");
    write_package(&root, "crates/foo/inner", "inner");
    write_package(&root, "crates/bar", "bar");
    run_script(
        &root,
        indoc! {r#"
            LET $excluded: LIST<STRING> = CARGO_WORKSPACE_EXCLUDED()
            ASSERT_EQ LEN($excluded) 2
            ASSERT_EQ $excluded.0 "crates/foo"
            ASSERT_EQ $excluded.1 "crates/gone"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 1
            ASSERT_EQ $members.0 "crates/bar"
        "#},
    )
    .unwrap();
    // The nested member under the excluded prefix is gone for lookup too.
    let err = run_script_err(
        &root,
        indoc! {r#"
            LET $dir: STRING = CARGO_PACKAGE_DIR("inner")
        "#},
    );
    assert!(
        err.contains("no workspace member package named 'inner' (members: crates/bar)"),
        "excluded nested member must miss by name, got: {err}"
    );
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn exclude_nested_under_a_member_drops_only_the_nested_member() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [workspace]
            members = ["crates/**"]
            exclude = ["crates/foo/inner"]
        "#},
    );
    write_package(&root, "crates/foo", "foo");
    write_package(&root, "crates/foo/inner", "inner");
    run_script(
        &root,
        indoc! {r#"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 1
            ASSERT_EQ $members.0 "crates/foo"
            LET $dir: STRING = CARGO_PACKAGE_DIR("foo")
            ASSERT_EQ $dir "crates/foo"
        "#},
    )
    .unwrap();
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn virtual_root_manifest_never_contributes_dot() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [workspace]
            members = [".", "crates/alpha"]
        "#},
    );
    write_package(&root, "crates/alpha", "alpha");
    run_script(
        &root,
        indoc! {r#"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 1
            ASSERT_EQ $members.0 "crates/alpha"
            LET $excluded: LIST<STRING> = CARGO_WORKSPACE_EXCLUDED()
            ASSERT_EQ LEN($excluded) 0
            LET $dir: STRING = CARGO_PACKAGE_DIR("alpha")
            ASSERT_EQ $dir "crates/alpha"
        "#},
    )
    .unwrap();
    // A "**" glob hit on "." never leaks the virtual root in either.
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [workspace]
            members = ["**"]
        "#},
    );
    run_script(
        &root,
        indoc! {r#"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 1
            ASSERT_EQ $members.0 "crates/alpha"
        "#},
    )
    .unwrap();
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn package_lookup_hit_ignores_non_member_namesakes_and_miss_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [workspace]
            members = ["crates/*"]
        "#},
    );
    write_package(&root, "crates/alpha", "alpha");
    // Same package name as the member, plus a name no member carries:
    // both live outside the member glob and must never win.
    write_package(&root, "tools/ghost", "alpha");
    write_package(&root, "tools/solo", "ghost");
    run_script(
        &root,
        indoc! {r#"
            LET $dir: STRING = CARGO_PACKAGE_DIR("alpha")
            ASSERT_EQ $dir "crates/alpha"
        "#},
    )
    .unwrap();
    let err = run_script_err(
        &root,
        indoc! {r#"
            LET $dir: STRING = CARGO_PACKAGE_DIR("ghost")
        "#},
    );
    assert!(
        err.contains("no workspace member package named 'ghost' (members: crates/alpha)"),
        "non-member package must miss by name, got: {err}"
    );
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn duplicate_member_package_names_fail_ambiguous() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [workspace]
            members = ["crates/*"]
        "#},
    );
    write_package(&root, "crates/one", "dup");
    write_package(&root, "crates/two", "dup");
    let err = run_script_err(
        &root,
        indoc! {r#"
            LET $dir: STRING = CARGO_PACKAGE_DIR("dup")
        "#},
    );
    assert!(
        err.contains("package name 'dup' is ambiguous: crates/one, crates/two"),
        "duplicate names must fail naming both dirs, got: {err}"
    );
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn broken_member_manifest_fails_lookup_instead_of_missing() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [workspace]
            members = ["crates/*"]
        "#},
    );
    write_package(&root, "crates/alpha", "alpha");
    write_file(
        &root,
        "crates/broken/Cargo.toml",
        "this is = = not toml [\n",
    );
    let err = run_script_err(
        &root,
        indoc! {r#"
            LET $dir: STRING = CARGO_PACKAGE_DIR("alpha")
        "#},
    );
    assert!(
        err.contains("failed to load Cargo manifest 'crates/broken/Cargo.toml'"),
        "unparseable member manifest must fail naming its path, got: {err}"
    );
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn root_manifest_without_workspace_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [package]
            name = "solo"
        "#},
    );
    let err = run_script_err(
        &root,
        indoc! {r#"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
        "#},
    );
    assert!(
        err.contains("Cargo manifest 'Cargo.toml' has no [workspace] table"),
        "workspace-less root must fail naming the missing table, got: {err}"
    );
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn missing_root_manifest_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    let err = run_script_err(
        &root,
        indoc! {r#"
            LET $excluded: LIST<STRING> = CARGO_WORKSPACE_EXCLUDED()
        "#},
    );
    assert!(
        err.contains("failed to load Cargo manifest 'Cargo.toml'"),
        "missing root manifest must fail naming its path, got: {err}"
    );
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn malformed_workspace_shapes_fail_closed() {
    for (manifest, needle) in [
        (
            indoc! {r##"
                [workspace]
                members = "crates/*"
            "##},
            "Cargo manifest 'workspace.members' must be a list of strings, got STRING",
        ),
        (
            indoc! {r##"
                [workspace]
                members = ["crates/alpha", 3]
            "##},
            "Cargo manifest 'workspace.members[1]' must be a string, got INT",
        ),
        (
            indoc! {r##"
                [workspace]
                members = ["../outside"]
            "##},
            "entry must not contain a '..' component",
        ),
        (
            indoc! {r##"
                [workspace]
                members = ["/absolute/path"]
            "##},
            "entry must be relative to the workspace root",
        ),
        (
            indoc! {r##"
                workspace = "bad"
            "##},
            "Cargo manifest 'workspace' must be a table, got STRING",
        ),
        (
            indoc! {r##"
                package = 1

                [workspace]
                members = ["crates/alpha"]
            "##},
            "Cargo manifest 'Cargo.toml package' must be a table, got INT",
        ),
        (
            indoc! {r##"
                [workspace]
                members = ["crates/alpha"]
                exclude = [""]
            "##},
            "entry must not be empty",
        ),
        (
            indoc! {r##"
                [workspace]
                members = ["crates/alpha"]
                exclude = ["C:/abs"]
            "##},
            "entry must be relative to the workspace root",
        ),
        (
            indoc! {r##"
                [workspace]
                members = ["crates/alpha"]
                exclude = ["../up"]
            "##},
            "entry must not contain a '..' component",
        ),
        (
            indoc! {r##"
                [workspace]
                members = ["crates/["]
            "##},
            "failed to expand Cargo workspace pattern 'crates/['",
        ),
    ] {
        let temp = GuardedPath::tempdir().unwrap();
        let root = temp.as_guarded_path().clone();
        write_file(&root, "Cargo.toml", manifest);
        let err = run_script_err(
            &root,
            indoc! {r#"
                LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            "#},
        );
        assert!(
            err.contains(needle),
            "malformed manifest must fail with '{needle}', got: {err}"
        );
    }
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn malformed_member_shapes_fail_closed() {
    for (member_manifest, needle) in [
        (
            "package = 1\n",
            "Cargo manifest 'crates/alpha/Cargo.toml package' must be a table, got INT",
        ),
        (
            "[package]\nname = 1\n",
            "Cargo manifest 'crates/alpha/Cargo.toml package.name' must be a string, got INT",
        ),
    ] {
        let temp = GuardedPath::tempdir().unwrap();
        let root = temp.as_guarded_path().clone();
        write_file(
            &root,
            "Cargo.toml",
            indoc! {r#"
                [workspace]
                members = ["crates/*"]
            "#},
        );
        write_file(&root, "crates/alpha/Cargo.toml", member_manifest);
        let err = run_script_err(
            &root,
            indoc! {r#"
                LET $dir: STRING = CARGO_PACKAGE_DIR("alpha")
            "#},
        );
        assert!(
            err.contains(needle),
            "malformed member manifest must fail with '{needle}', got: {err}"
        );
    }
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn resolution_anchored_at_root_from_nested_workdir() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [package]
            name = "root-pkg"

            [workspace]
            members = ["crates/*"]
            default-members = ["crates/alpha"]
        "#},
    );
    write_package(&root, "crates/alpha", "alpha");
    write_package(&root, "crates/beta", "beta");
    // From a nested WORKDIR every builtin still resolves the root
    // workspace, and `default-members` never narrows the full set.
    run_script(
        &root,
        indoc! {r#"
            WORKDIR crates/alpha
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 3
            ASSERT_EQ $members.0 "."
            ASSERT_EQ $members.1 "crates/alpha"
            ASSERT_EQ $members.2 "crates/beta"
            LET $excluded: LIST<STRING> = CARGO_WORKSPACE_EXCLUDED()
            ASSERT_EQ LEN($excluded) 0
            LET $beta: STRING = CARGO_PACKAGE_DIR("beta")
            ASSERT_EQ $beta "crates/beta"
            LET $root_dir: STRING = CARGO_PACKAGE_DIR("root-pkg")
            ASSERT_EQ $root_dir "."
        "#},
    )
    .unwrap();
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn literal_exclude_respects_segment_boundaries() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [workspace]
            members = ["crates/*"]
            exclude = ["crates/foo"]
        "#},
    );
    write_package(&root, "crates/foo", "foo");
    write_package(&root, "crates/foo-bar", "foo-bar");
    run_script(
        &root,
        indoc! {r#"
            LET $excluded: LIST<STRING> = CARGO_WORKSPACE_EXCLUDED()
            ASSERT_EQ LEN($excluded) 1
            ASSERT_EQ $excluded.0 "crates/foo"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 1
            ASSERT_EQ $members.0 "crates/foo-bar"
        "#},
    )
    .unwrap();
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn exclude_root_and_recursive_glob_drop_root_package() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_package(&root, "crates/alpha", "alpha");
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [package]
            name = "root-pkg"

            [workspace]
            members = ["crates/*"]
            exclude = ["."]
        "#},
    );
    run_script(
        &root,
        indoc! {r#"
            LET $excluded: LIST<STRING> = CARGO_WORKSPACE_EXCLUDED()
            ASSERT_EQ LEN($excluded) 1
            ASSERT_EQ $excluded.0 "."
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 1
            ASSERT_EQ $members.0 "crates/alpha"
        "#},
    )
    .unwrap();
    let err = run_script_err(
        &root,
        indoc! {r#"
            LET $dir: STRING = CARGO_PACKAGE_DIR("root-pkg")
        "#},
    );
    assert!(
        err.contains("no workspace member package named 'root-pkg' (members: crates/alpha)"),
        "excluded root package must miss by name, got: {err}"
    );
    // "**" matches zero segments too: the root itself is excluded.
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [package]
            name = "root-pkg"

            [workspace]
            members = ["crates/*"]
            exclude = ["**"]
        "#},
    );
    run_script(
        &root,
        indoc! {r#"
            LET $excluded: LIST<STRING> = CARGO_WORKSPACE_EXCLUDED()
            ASSERT_EQ LEN($excluded) 3
            ASSERT_EQ $excluded.0 "."
            ASSERT_EQ $excluded.1 "crates"
            ASSERT_EQ $excluded.2 "crates/alpha"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 0
        "#},
    )
    .unwrap();
    // "**/**" is the same zero-segment recursive glob as "**":
    // expansion and membership agree on "." either way.
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [package]
            name = "root-pkg"

            [workspace]
            members = ["crates/*"]
            exclude = ["**/**"]
        "#},
    );
    run_script(
        &root,
        indoc! {r#"
            LET $excluded: LIST<STRING> = CARGO_WORKSPACE_EXCLUDED()
            ASSERT_EQ LEN($excluded) 3
            ASSERT_EQ $excluded.0 "."
            ASSERT_EQ $excluded.1 "crates"
            ASSERT_EQ $excluded.2 "crates/alpha"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 0
        "#},
    )
    .unwrap();
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn glob_excludes_never_match_through_root() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_package(&root, ".hidden", "hidden");
    write_package(&root, "crates/alpha", "alpha");
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [package]
            name = "root-pkg"

            [workspace]
            members = [".hidden", "crates/alpha"]
            exclude = [".*"]
        "#},
    );
    // ".*" matches the dotfile directory itself, never the root and
    // never through the root: alpha and "." survive.
    run_script(
        &root,
        indoc! {r#"
            LET $excluded: LIST<STRING> = CARGO_WORKSPACE_EXCLUDED()
            ASSERT_EQ LEN($excluded) 1
            ASSERT_EQ $excluded.0 ".hidden"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 2
            ASSERT_EQ $members.0 "."
            ASSERT_EQ $members.1 "crates/alpha"
        "#},
    )
    .unwrap();
    // "?" names single-character segments only: nothing matches,
    // and every member survives.
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [package]
            name = "root-pkg"

            [workspace]
            members = [".hidden", "crates/alpha"]
            exclude = ["?"]
        "#},
    );
    run_script(
        &root,
        indoc! {r#"
            LET $excluded: LIST<STRING> = CARGO_WORKSPACE_EXCLUDED()
            ASSERT_EQ LEN($excluded) 0
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 3
            ASSERT_EQ $members.0 "."
            ASSERT_EQ $members.1 ".hidden"
            ASSERT_EQ $members.2 "crates/alpha"
        "#},
    )
    .unwrap();
    // "*" names top-level children: it drops .hidden and (through
    // crates) alpha, but the root package itself survives.
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [package]
            name = "root-pkg"

            [workspace]
            members = [".hidden", "crates/alpha"]
            exclude = ["*"]
        "#},
    );
    run_script(
        &root,
        indoc! {r#"
            LET $excluded: LIST<STRING> = CARGO_WORKSPACE_EXCLUDED()
            ASSERT_EQ LEN($excluded) 2
            ASSERT_EQ $excluded.0 ".hidden"
            ASSERT_EQ $excluded.1 "crates"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 1
            ASSERT_EQ $members.0 "."
        "#},
    )
    .unwrap();
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn plain_member_without_manifest_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [workspace]
            members = ["crates/missing"]
        "#},
    );
    for call in [
        "LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()",
        "LET $dir: STRING = CARGO_PACKAGE_DIR(\"alpha\")",
    ] {
        let err = run_script_err(&root, call);
        assert!(
            err.contains("failed to load Cargo manifest 'crates/missing/Cargo.toml'"),
            "phantom plain member must fail naming its manifest, got: {err}"
        );
    }
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn glob_exclude_drops_phantom_plain_member() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [workspace]
            members = ["crates/missing", "crates/alpha"]
            exclude = ["crates/*"]
        "#},
    );
    write_package(&root, "crates/alpha", "alpha");
    // The glob exclude drops both the real member and the phantom
    // plain member, so neither membership nor lookup can disagree.
    run_script(
        &root,
        indoc! {r#"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 0
            LET $excluded: LIST<STRING> = CARGO_WORKSPACE_EXCLUDED()
            ASSERT_EQ LEN($excluded) 1
            ASSERT_EQ $excluded.0 "crates/alpha"
        "#},
    )
    .unwrap();
    let err = run_script_err(
        &root,
        indoc! {r#"
            LET $dir: STRING = CARGO_PACKAGE_DIR("alpha")
        "#},
    );
    assert!(
        err.contains("no workspace member package named 'alpha' (members: none)"),
        "glob-excluded phantom workspace must miss by name, got: {err}"
    );
}

#[cfg_attr(
    miri,
    ignore = "fixture needs host tempdir and glob traversal, blocked by Miri isolation"
)]
#[test]
fn member_manifest_that_is_a_directory_fails_closed() {
    let temp = GuardedPath::tempdir().unwrap();
    let root = temp.as_guarded_path().clone();
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [workspace]
            members = ["crates/alpha"]
        "#},
    );
    // A directory where the manifest belongs is not a manifest.
    write_file(&root, "crates/alpha/Cargo.toml/keep.txt", "not a file");
    let err = run_script_err(
        &root,
        indoc! {r#"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
        "#},
    );
    assert!(
        err.contains("failed to load Cargo manifest 'crates/alpha/Cargo.toml'")
            && err.contains("manifest path is a directory, not a regular file"),
        "directory manifest must fail naming its path and kind, got: {err}"
    );
    // Glob selection stays selection: the same directory simply does
    // not hold a manifest file, so the glob member list is empty.
    write_file(
        &root,
        "Cargo.toml",
        indoc! {r#"
            [workspace]
            members = ["crates/*"]
        "#},
    );
    run_script(
        &root,
        indoc! {r#"
            LET $members: LIST<STRING> = CARGO_WORKSPACE_MEMBERS()
            ASSERT_EQ LEN($members) 0
        "#},
    )
    .unwrap();
}
