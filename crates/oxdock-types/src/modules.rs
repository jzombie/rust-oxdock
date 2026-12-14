//! Module surface vocabulary shared by parsing, binding, and execution.
//!
//! `ModuleTable` tracks which modules export which base names during
//! parse-time call resolution; `Exports` records one file's `EXPORT`
//! names in source order. Both are plain data with zero parser or
//! runtime deps, so the binder and executor share them without
//! linking `oxdock-parser`.

use std::collections::{HashMap, HashSet};

use crate::constants::{KEYWORD_EXPORT, base_name};

/// One module's function surface for parse-time call resolution: the base
/// names it exports. RPN eligibility needs no table: calls compile
/// generically and the runtime registry gates evaluation per entry.
#[derive(Debug, Clone, Default)]
pub struct ModuleFuncs {
    /// Base function names exported by the module.
    pub func_names: HashSet<String>,
}

/// Parse-time function provenance: module name to surface. A `None` entry
/// marks an opaque module (declared but membership unknown, e.g. the
/// `oxdock!` macro's `modules:` prefix): qualified calls pass through for
/// runtime checking, and a lone opaque import determines bare-call targets.
#[derive(Debug, Clone, Default)]
pub struct ModuleTable {
    pub modules: HashMap<String, Option<ModuleFuncs>>,
}

impl ModuleTable {
    /// Base names exported by every known (non-opaque) module. Backs the
    /// `FUNC` shadow check: a script definition colliding with any of these
    /// fails at parse time, exactly like the old flat reserved set.
    pub fn reserved_base_names(&self) -> HashSet<String> {
        let mut out = HashSet::new();
        for funcs in self.modules.values().flatten() {
            out.extend(funcs.func_names.iter().cloned());
        }
        out
    }
}

/// One `EXPORT` list kind. Single owner for the func/type/const
/// distinction, so the duplicate rule and every holder never restate
/// the three-way split.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKind {
    Func,
    Type,
    Const,
}

/// Single-file `EXPORT` metadata: per-kind names in source order.
/// Separate lists (never one mixed vec) so the MCP server never
/// confuses a type for a tool, and reads stay kind-addressed.
#[derive(Debug, Clone, Default)]
pub struct Exports {
    pub funcs: Vec<String>,
    pub types: Vec<String>,
    pub consts: Vec<String>,
}

impl Exports {
    /// Record one `EXPORT` name, enforcing the duplicate rule.
    /// Uniqueness is by exported base name for every kind: `EXPORT FOO`
    /// and `EXPORT LIB::FOO` name one servable tool, `EXPORT CONST $N`
    /// and `EXPORT CONST $A::N` name one read, so the second spelling
    /// shapes the same `duplicate EXPORT` instead of silently
    /// shadowing. One base name rides exactly one export kind.
    /// `Err` carries the `duplicate EXPORT` message unchanged.
    pub fn insert(&mut self, kind: ExportKind, name: String) -> Result<(), String> {
        let base = base_name(&name);
        let clash = [&self.funcs, &self.types, &self.consts]
            .iter()
            .any(|list| list.iter().any(|e| base_name(e) == base));
        if clash {
            return Err(format!("duplicate {KEYWORD_EXPORT} `{name}`"));
        }
        match kind {
            ExportKind::Func => self.funcs.push(name),
            ExportKind::Type => self.types.push(name),
            ExportKind::Const => self.consts.push(name),
        }
        Ok(())
    }
}
