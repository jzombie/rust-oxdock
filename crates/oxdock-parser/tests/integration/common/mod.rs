use std::collections::{HashMap, HashSet};

use oxdock_parser::{Arg, ModuleFuncs, ModuleTable, ParseResult, Step, StepKind};

/// Mock lowering for parser integration tests.
/// Delegates to the shared `test_lower_mock` in the parser crate.
pub fn mock_lower(name: &str, args: Vec<Arg>) -> ParseResult<StepKind> {
    oxdock_parser::test_lower_mock::lower(name, args)
}

/// Fictional `MATH` surface for expression-shape tests (RPN order, folding,
/// captures): member names are arbitrary and carry no builtin meaning.
/// Resolution logic itself is covered in `import.rs`; real builtin
/// membership lives in `oxdock-core` (`reference_examples` test).
pub fn math_table() -> ModuleTable {
    let func_names: HashSet<String> = ["INT", "FLOAT", "FOO", "GLOB"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    ModuleTable {
        modules: HashMap::from([("MATH".to_string(), Some(ModuleFuncs { func_names }))]),
    }
}

/// Parse with `IMPORT [MATH]` pre-seeded so shape tests can call the
/// fictional surface without restating the import in every script. Tests
/// about `IMPORT` itself live in `import.rs` and stay explicit.
pub fn parse_with_math(
    script: &str,
    lower: impl Fn(&str, Vec<Arg>) -> ParseResult<StepKind>,
) -> ParseResult<Vec<Step>> {
    let steps = oxdock_parser::parse_script_with_modules(
        &indoc::formatdoc! {r#"
            IMPORT [MATH]
            {script}"#},
        lower,
        HashSet::new(),
        math_table(),
    )?;
    Ok(strip_self_import_markers(steps))
}

/// Drop modules-only self-import markers (`IMPORT [MOD]` records
/// `MOD -> host MOD` for import-scoped type gating): shape tests
/// assert on meaningful steps, never the import directive itself.
pub fn strip_self_import_markers(steps: Vec<Step>) -> Vec<Step> {
    steps
        .into_iter()
        .filter(|s| s.kind.bare_module_marker().is_none())
        .collect()
}
