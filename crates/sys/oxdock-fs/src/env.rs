//! Shared environment variable names, namespaced by owner so generated
//! documentation renders one section per source.
//!
//! Every runtime name the workspace reads or writes lives here, so call
//! sites never repeat a hardcoded string. OS names are keys, not values:
//! process spawn, executable lookup, and home/temp resolution read exactly
//! these spellings. (The `env!("...")` compile-time macros keep their
//! literals: that macro only accepts literal arguments. Type-system
//! spellings such as `TypeTag::Path`'s `"PATH"` label and invented
//! test-only probe names stay at their call sites: the former names a
//! type, the latter nothing.)
//!
//! Rendered reference: `ENV_CONTRACTS.md` at the repository root
//! (generated from the live seed tables by `cargo run -p oxdock-render`).

//! Rendered reference: `ENV_CONTRACTS.md` at the repository root
//! (generated from the live seed tables by `cargo run -p oxdock-render`).

/// Defines string constants and their module inventory in one place, so
/// contract rendering cannot miss a name: adding a constant without
/// routing it through this macro is a compile error at the use site
/// (`ALL` is the only inventory the renderer reads).
macro_rules! define_names {
    ($($(#[$meta:meta])* $name:ident = $value:expr),* $(,)?) => {
        $( $(#[$meta])* pub const $name: &str = $value; )*
        /// Inventory of every name in this module, for contract rendering.
        pub const ALL: &[&str] = &[ $( $name ),* ];
    };
}

/// Names owned by the oxdock-render pipeline: config selection,
/// child interpreter override, and child debug output.
pub mod render {
    define_names! {
        /// Config filename override; the neutral default applies otherwise.
        CONFIG = "RENDER_CONFIG",
        /// Debug flag printing the generated child script instead of running it.
        PRINT_CHILD = "RENDER_PRINT_CHILD",
        /// Pipe-child interpreter override for tests and harnesses.
        CHILD = "OXDOCK_RENDER_CHILD",
    }
}

/// Names owned by OxDock itself: engine plumbing, asset pipeline,
/// fixture runners, and test guards.
pub mod oxdock {
    define_names! {
        /// Exact-directory override for the persistent project cache root.
        CACHE_DIR = "OXDOCK_CACHE_DIR",
        /// Application identity override for the persistent project cache root.
        CACHE_APP = "OXDOCK_CACHE_APP",
        /// Fallback application identity when no other stage resolves one.
        FALLBACK_APP_NAME = "oxdock",
        /// Overrides workspace-root discovery; highest-priority input.
        WORKSPACE_ROOT = "OXDOCK_WORKSPACE_ROOT",
        /// Debug flag shared by the asset pipeline.
        EMBED_DEBUG = "OXDOCK_EMBED_DEBUG",
        /// Content-fingerprint salt for the asset pipeline.
        EMBED_FINGERPRINT_SALT = "OXDOCK_EMBED_FINGERPRINT_SALT",
        /// Cache-bust gate for the asset pipeline.
        EMBED_FORCE_REBUILD = "OXDOCK_EMBED_FORCE_REBUILD",
        /// Banner relayed to spawned shells.
        BANNER = "OXDOCK_BANNER",
        /// Forces stdout/stderr inheritance for spawned processes.
        INHERIT_STDOUT = "OXDOCK_INHERIT_STDOUT",
        /// Shell re-exec marker (Windows).
        SHELL_REEXEC = "OXDOCK_SHELL_REEXEC",
        /// Target-dir override for fixture cargo invocations.
        FIXTURE_TARGET_DIR = "OXDOCK_FIXTURE_TARGET_DIR",
        /// Case filter for the `ast_commands` fixture runner.
        AST_CASE = "OXDOCK_AST_CASE",
        /// Coverage-only mode for the `ast_commands` fixture runner.
        AST_ONLY_COVERAGE = "OXDOCK_AST_ONLY_COVERAGE",
        /// Test guards: multi-guard pass token.
        MULTI_GUARD_TEST_PASS = "OXDOCK_MULTI_GUARD_TEST_PASS",
        /// Test guards: multi-guard fail token.
        MULTI_GUARD_TEST_FAIL = "OXDOCK_MULTI_GUARD_TEST_FAIL",
        /// Test guards: unset-token probe.
        GUARD_TEST_TOKEN_UNSET = "OXDOCK_GUARD_TEST_TOKEN_UNSET",
    }
}

/// Names provided by Cargo to build scripts, proc macros, and test processes.
pub mod cargo {
    define_names! {
        /// Cargo-provided manifest directory of the current package.
        MANIFEST_DIR = "CARGO_MANIFEST_DIR",
        /// Cargo-provided package name of the current process.
        PKG_NAME = "CARGO_PKG_NAME",
        /// Cargo-provided primary-package marker.
        PRIMARY_PACKAGE = "CARGO_PRIMARY_PACKAGE",
        /// Cargo target-directory override.
        TARGET_DIR = "CARGO_TARGET_DIR",
        /// Cargo incremental-compilation toggle.
        INCREMENTAL = "CARGO_INCREMENTAL",
        /// Cargo-provided enabled-features list.
        CFG_FEATURE = "CARGO_CFG_FEATURE",
        /// Cargo-provided target-features list for build scripts.
        CFG_TARGET_FEATURE = "CARGO_CFG_TARGET_FEATURE",
        /// Cargo-encoded rustflags for build scripts (unit-separator joined).
        ENCODED_RUSTFLAGS = "CARGO_ENCODED_RUSTFLAGS",
    }

    /// Prefix of the per-feature env names Cargo sets for build
    /// scripts (`CARGO_FEATURE_<NAME>=1`). A prefix, not a full
    /// name: deliberately outside `define_names!` so it never
    /// renders as a variable in the contract inventory.
    pub const FEATURE_PREFIX: &str = "CARGO_FEATURE_";

    /// Prefix of the per-cfg env names Cargo sets (`CARGO_CFG_*`).
    /// A prefix, not a full name: deliberately outside
    /// `define_names!` (see [`FEATURE_PREFIX`]).
    pub const CFG_PREFIX: &str = "CARGO_CFG_";

    /// Names in the build-script protocol (set by Cargo for build scripts,
    /// read by asset materialization).
    pub mod build {
        define_names! {
            /// Build output directory for build scripts.
            OUT_DIR = "OUT_DIR",
            /// Cargo-provided build target triple.
            TARGET = "TARGET",
            /// Cargo-provided host triple (cross builds differ from TARGET).
            HOST = "HOST",
            /// Cargo-provided build profile.
            PROFILE = "PROFILE",
            /// Cargo-provided optimization level for this profile.
            OPT_LEVEL = "OPT_LEVEL",
            /// Cargo-provided debug-info flag for this profile ("true"/"false").
            DEBUG = "DEBUG",
            /// Toolchain override for rustc probing.
            RUSTC = "RUSTC",
        }
    }
}

/// Names owned by the host OS, divided by family. `PATH` is shared:
/// every platform resolves bare executable names through it. Each
/// family module is flat. Name constants route through `define_names!`
/// (with the `ALL` inventory).
pub mod os {
    /// Executable lookup path, shared by all families.
    pub const PATH: &str = "PATH";

    /// Unix-owned names.
    pub mod unix {
        define_names! {
            /// Shell resolution.
            SHELL = "SHELL",
            /// Home directory.
            HOME = "HOME",
            /// Login name (synthesized by shells from `getpwuid` when absent).
            LOGNAME = "LOGNAME",
            /// User name (synthesized by shells from `getpwuid` when absent).
            USER = "USER",
            /// System temp-dir override honored by fixture runners.
            TMPDIR = "TMPDIR",
            /// Terminal identity.
            TERM = "TERM",
            /// Locale fallback: character encoding and message language.
            LANG = "LANG",
            /// Locale override: wins over every other locale variable.
            LC_ALL = "LC_ALL",
        }
    }

    /// Windows-owned names.
    pub mod windows {
        define_names! {
            /// Shell resolution.
            COMSPEC = "COMSPEC",
            /// System root anchor (case-insensitive on Windows).
            SYSTEM_ROOT = "SystemRoot",
            /// Windows directory, companion to `SYSTEM_ROOT`.
            WINDIR = "windir",
            /// User profile directory.
            USERPROFILE = "USERPROFILE",
            /// Local app-data directory (per-machine profile data).
            LOCALAPPDATA = "LOCALAPPDATA",
            /// Roaming app-data directory.
            APPDATA = "APPDATA",
            /// Executable-extension list.
            PATHEXT = "PATHEXT",
            /// Temporary directory (primary).
            TEMP = "TEMP",
            /// Temporary directory (secondary).
            TMP = "TMP",
            /// User name (Windows shells read, not synthesize).
            USERNAME = "USERNAME",
            /// Program install root (toolchain discovery reads it).
            PROGRAM_FILES = "ProgramFiles",
            /// 32-bit program install root (vswhere lives under it).
            PROGRAM_FILES_X86 = "ProgramFiles(x86)",
            /// 64-bit program install root.
            PROGRAM_W6432 = "ProgramW6432",
            /// System drive root.
            SYSTEM_DRIVE = "SystemDrive",
            /// Processor architecture (installer arch detection reads it).
            PROCESSOR_ARCHITECTURE = "PROCESSOR_ARCHITECTURE",
        }
    }
}

/// One engine-plumbing name: an `oxdock::` or `cargo::` variable and
/// its owning module. Rendered into the contract's plumbing table; the
/// routing rule is uniform and lives in the chapter intro, not per row.
pub struct PlumbingEntry {
    /// Owning module (`"oxdock"`, `"cargo"`, `"cargo::build"`).
    pub owner: &'static str,
    /// Variable name (an inventory constant value).
    pub name: &'static str,
}

/// Engine-plumbing inventory: every `oxdock::` / `cargo::` / `render::`
/// name with its owning module. Built from the module `ALL` arrays the
/// `define_names!` macro emits, so a new constant appears here with
/// no extra registration.
pub fn plumbing() -> Vec<PlumbingEntry> {
    let mut out = Vec::new();
    for name in oxdock::ALL {
        out.push(PlumbingEntry {
            owner: "oxdock",
            name,
        });
    }
    for name in cargo::ALL {
        out.push(PlumbingEntry {
            owner: "cargo",
            name,
        });
    }
    for name in cargo::build::ALL {
        out.push(PlumbingEntry {
            owner: "cargo::build",
            name,
        });
    }
    for name in render::ALL {
        out.push(PlumbingEntry {
            owner: "render",
            name,
        });
    }
    out
}

/// Plumbing-table chapter preamble, sourced here with the inventory.
/// The routing rule is uniform, so it lives here, not per row.
pub const PLUMBING_INTRO_MD: &str = indoc::indoc! {"
    ### Engine plumbing

    Names the engine and Cargo provide to the host process itself.
    Read at explicit call sites; reaches scripts only through the
    sanctioned seed or explicit routing. Nothing flows ambiently.
"};

/// Enabled Cargo feature names (lowercased, sorted) from the
/// host env: every `CARGO_FEATURE_<NAME>` set to `1`. Single
/// owner behind the build-script feature forwarders and
/// compile-info capture, so forwarded feature lists are
/// deterministic across invocations.
pub fn enabled_feature_names() -> Vec<String> {
    feature_names_from(std::env::vars())
}

fn feature_names_from(vars: impl IntoIterator<Item = (String, String)>) -> Vec<String> {
    let mut features = Vec::new();
    for (key, value) in vars {
        if value == "1"
            && let Some(name) = key.strip_prefix(cargo::FEATURE_PREFIX)
        {
            features.push(name.to_ascii_lowercase());
        }
    }
    features.sort();
    features
}

/// Rust source capturing this build's compilation info as typed
/// consts (`TARGET`, `HOST`, `PROFILE`, `OPT_LEVEL`, `DEBUG`,
/// `RUSTFLAGS`, `FEATURES`, `TARGET_FEATURES`), for a build
/// script to write into `OUT_DIR` and the owner crate to
/// `include!`. `STD::COMPILE_INFO()` reads the captured consts,
/// so scripts assert compilation flags on the running binary
/// with no env-name literals at the read site (`env!` accepts
/// literals only). Lives here (not in `oxdock-build`) because
/// `oxdock-build` depends on `oxdock-core`: core's own build
/// script must capture its flags without a dependency cycle.
/// Lists split at capture over their source grammars: rustflags
/// arrive unit-separator encoded (cargo's form, the separator
/// cannot appear inside a flag token), target features arrive
/// comma-joined over cargo's closed cfg-name grammar (letters,
/// digits, `_`, `+`, `-`: no commas or quotes inside a token),
/// features derive from env names.
pub fn compile_info_source() -> String {
    compile_info_source_from(captured, enabled_feature_names())
}

fn compile_info_source_from(get: impl Fn(&str) -> String, features: Vec<String>) -> String {
    let target = get(cargo::build::TARGET);
    let host = get(cargo::build::HOST);
    let profile = get(cargo::build::PROFILE);
    let opt_level = get(cargo::build::OPT_LEVEL);
    // Cargo hands DEBUG as a level, not a bare bool: numeric
    // (`0`, `1`, `2`) and named (`full`, `line-tables-only`,
    // `line-directives-only`) spellings all occur. Only the
    // spellings that mean no debug info read false.
    let debug_raw = get(cargo::build::DEBUG);
    let debug = !matches!(
        debug_raw.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "none"
    );
    let encoded_rustflags = get(cargo::ENCODED_RUSTFLAGS);
    let rustflags = captured_entries(&encoded_rustflags);
    let cfg_target_feature = get(cargo::CFG_TARGET_FEATURE);
    let target_features = captured_csv_entries(&cfg_target_feature);
    format!(
        "pub const TARGET: &str = {target:?};\n\
         pub const HOST: &str = {host:?};\n\
         pub const PROFILE: &str = {profile:?};\n\
         pub const OPT_LEVEL: &str = {opt_level:?};\n\
         pub const DEBUG: bool = {debug};\n\
         pub const RUSTFLAGS: &[&str] = &{rustflags:?};\n\
         pub const FEATURES: &[&str] = &{features:?};\n\
         pub const TARGET_FEATURES: &[&str] = &{target_features:?};\n"
    )
}

/// Build-script entry point: write `compile_info_source()` to
/// `OUT_DIR/compile_info.rs` and emit the rerun directives
/// (build script plus every captured env key). Single owner
/// behind core's `build.rs`, so the generating crate never
/// reads `OUT_DIR` itself.
pub fn write_compile_info_to_out_dir() -> Result<(), String> {
    let source = compile_info_source();
    let out_dir = std::env::var(cargo::build::OUT_DIR).map_err(|err| err.to_string())?;
    // Direct write, not through `PathResolver`: build scripts
    // execute natively even when compiled with `--cfg miri`
    // (the nightly lint does this), where the resolver backend
    // is the in-memory synthetic store and a guarded write
    // would never reach the disk `include!` reads. Native
    // joining matters on Windows: verbatim (`\\?\`) OUT_DIR
    // paths get no `/` to `\` normalization from CreateFileW.
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    {
        let target = std::path::Path::new(&out_dir).join("compile_info.rs");
        std::fs::write(&target, source.as_bytes()).map_err(|err| err.to_string())?;
    }
    println!("cargo:rerun-if-changed=build.rs");
    for key in [
        cargo::ENCODED_RUSTFLAGS,
        cargo::CFG_TARGET_FEATURE,
        cargo::build::TARGET,
        cargo::build::HOST,
        cargo::build::PROFILE,
        cargo::build::OPT_LEVEL,
        cargo::build::DEBUG,
    ] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    Ok(())
}

fn captured(key: &str) -> String {
    std::env::var(key).unwrap_or_default()
}

fn captured_entries(encoded: &str) -> Vec<&str> {
    encoded
        .split('\u{1f}')
        .filter(|entry| !entry.is_empty())
        .collect()
}

fn captured_csv_entries(csv: &str) -> Vec<&str> {
    csv.split(',').filter(|entry| !entry.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn source_from(vars: &HashMap<&'static str, &'static str>, features: Vec<String>) -> String {
        compile_info_source_from(
            |key| vars.get(key).copied().unwrap_or_default().to_string(),
            features,
        )
    }

    #[test]
    fn inventories_cover_every_defined_name() {
        // The macro emits ALL alongside the constants, so inventories
        // are complete by construction. This pins no duplicates and
        // names the load-bearing entries, so a hand-edited inventory
        // (bypassing the macro) fails loudly.
        for (label, all) in [
            ("oxdock", oxdock::ALL),
            ("cargo", cargo::ALL),
            ("cargo::build", cargo::build::ALL),
            ("render", render::ALL),
            ("os::unix", os::unix::ALL),
            ("os::windows", os::windows::ALL),
        ] {
            let mut seen = std::collections::HashSet::new();
            for name in all {
                assert!(seen.insert(name), "{label} inventory duplicates {name}");
            }
        }
        assert!(
            oxdock::ALL.contains(&oxdock::EMBED_FORCE_REBUILD),
            "plumbing must name EMBED_FORCE_REBUILD"
        );
        assert!(
            oxdock::ALL.contains(&oxdock::WORKSPACE_ROOT),
            "plumbing must name WORKSPACE_ROOT"
        );
        assert!(
            cargo::ALL.contains(&cargo::MANIFEST_DIR),
            "plumbing must name MANIFEST_DIR"
        );
        assert!(
            os::unix::ALL.contains(&os::unix::TERM),
            "unix inventory must name TERM"
        );
        assert!(
            os::windows::ALL.contains(&os::windows::WINDIR),
            "windows inventory must name WINDIR"
        );
        assert!(
            render::ALL.contains(&render::CONFIG),
            "plumbing must name render CONFIG"
        );
        assert_eq!(
            plumbing().len(),
            oxdock::ALL.len() + cargo::ALL.len() + cargo::build::ALL.len() + render::ALL.len()
        );
    }

    #[test]
    fn feature_names_from_sorts_and_filters() {
        // Iteration order is input order here, standing in for
        // `std::env::vars()` hash order: output must be sorted,
        // lowercased, and `1`-only regardless.
        let vars = vec![
            ("CARGO_FEATURE_BETA".to_string(), "1".to_string()),
            ("CARGO_FEATURE_DISABLED".to_string(), "0".to_string()),
            ("CARGO_FEATURE_ALPHA".to_string(), "1".to_string()),
            ("UNRELATED".to_string(), "1".to_string()),
        ];
        assert_eq!(
            feature_names_from(vars),
            ["alpha".to_string(), "beta".to_string()]
        );
    }

    #[test]
    fn compile_info_source_captures_build_env() {
        let vars = HashMap::from([
            (cargo::build::TARGET, "x86_64-pc-windows-msvc"),
            (cargo::build::HOST, "x86_64-pc-windows-msvc"),
            (cargo::build::PROFILE, "release"),
            (cargo::build::OPT_LEVEL, "3"),
            (cargo::build::DEBUG, "false"),
            (
                cargo::ENCODED_RUSTFLAGS,
                "-C\u{1f}target-feature=+crt-static",
            ),
            (cargo::CFG_TARGET_FEATURE, "sse2,crt-static"),
        ]);
        let features = feature_names_from([
            ("CARGO_FEATURE_BETA".to_string(), "1".to_string()),
            ("CARGO_FEATURE_DISABLED".to_string(), "0".to_string()),
            ("CARGO_FEATURE_ALPHA".to_string(), "1".to_string()),
        ]);
        let source = source_from(&vars, features);
        for expected in [
            "pub const TARGET: &str = \"x86_64-pc-windows-msvc\";",
            "pub const HOST: &str = \"x86_64-pc-windows-msvc\";",
            "pub const PROFILE: &str = \"release\";",
            "pub const OPT_LEVEL: &str = \"3\";",
            "pub const DEBUG: bool = false;",
            "pub const RUSTFLAGS: &[&str] = &[\"-C\", \"target-feature=+crt-static\"];",
            "pub const FEATURES: &[&str] = &[\"alpha\", \"beta\"];",
            "pub const TARGET_FEATURES: &[&str] = &[\"sse2\", \"crt-static\"];",
        ] {
            assert!(source.contains(expected), "{expected} in {source:?}");
        }
    }

    #[test]
    fn compile_info_debug_levels_normalize() {
        // Cargo hands DEBUG as a level. Only spellings meaning
        // no debug info read false; numeric and named levels
        // (`1`, `2`, `full`, `line-tables-only`) read true.
        for (raw, expected) in [
            ("true", true),
            ("false", false),
            ("1", true),
            ("2", true),
            ("full", true),
            ("line-tables-only", true),
            ("line-directives-only", true),
            ("0", false),
            ("none", false),
            ("", false),
        ] {
            let vars = HashMap::from([(cargo::build::DEBUG, raw)]);
            let source = source_from(&vars, Vec::new());
            assert!(
                source.contains(&format!("pub const DEBUG: bool = {expected};")),
                "DEBUG={raw:?} must read {expected}: {source:?}"
            );
        }
    }

    #[test]
    fn compile_info_source_defaults_absent_vars() {
        // Absent vars default empty, proven without touching
        // the process env (mutating `environ` races concurrent
        // `getenv` callers in the same test binary): the pure
        // capture over an empty map plus the real `captured`
        // lookup of a definitely-unset key cover both paths.
        let source = source_from(&HashMap::new(), Vec::new());
        assert!(
            source.contains("pub const TARGET: &str = \"\";"),
            "absent target defaults empty: {source:?}"
        );
        assert!(
            source.contains("pub const OPT_LEVEL: &str = \"\";"),
            "absent opt level defaults empty: {source:?}"
        );
        assert!(
            source.contains("pub const RUSTFLAGS: &[&str] = &[];"),
            "absent rustflags default empty: {source:?}"
        );
        assert_eq!(captured("__OXDOCK_DEFINITELY_UNSET_ENV_KEY__"), "");
    }
}
