//! Type-system integration for the executor.
//!
//! Name directories (which descriptor answers for `"TAG"`) live per
//! execution state: one `HashMap` seeded with the startup descriptors,
//! extended by the run's host descriptors. Words carry their own vtable,
//! so lifecycle never consults any table; only name resolution (declaration
//! checking, `TYPES()`, `TYPE_DESCRIBE`) reads the state map.

pub use oxdock_parser::{
    ANY_TYPE_NAME, Field, HANDLE_TYPE_NAME, LIST_TAG, LIST_TYPE_NAME, MAP_TAG, MAP_TYPE_NAME,
    OxDockType, TypeDescriptor, TypeTag, Value, ValuePayload, check_value, check_value_at,
    clone_boxed, clone_copy, clone_shared, drop_boxed, drop_noop, drop_shared, eq_boxed, eq_inline,
    eq_shared, fmt_boxed, fmt_inline, fmt_shared, load_inline, startup_descriptors, store_inline,
    type_anchor, unshare_boxed, unshare_inline, unshare_shared,
};

use std::collections::{HashMap, HashSet};

use oxdock_diagnostics::DiagnosticResult;
use oxdock_parser::{
    ANY_TAG, MAX_GENERIC_DEPTH, Spelled, SpelledField, Step, StepKind, canonicalize_spelling,
    intern_rendered, lookup_rendered, parse_spelling, render_structural,
};
use oxdock_process::ProcessManager;

use super::diagnostics as typing_diag;
use super::state::ExecState;

/// Check an options map against its declared keys: unknown keys fail
/// listing the known ones, so script typos fail fast instead of
/// silently ignored. Shared by generated extractors and hand-built
/// entries alike: both validate against the same `ParamOption`
/// statics the metadata renders, so the documented keys and the
/// enforced keys cannot drift apart. Present values check against
/// the declared `ParamOption.value` through the single shape path,
/// so a wrong-typed option fails here naming func, key, expected,
/// and actual instead of deeper in the body. Absent keys pass here:
/// defaults, coercion, and cross-key rules stay function logic.
pub fn check_options(
    map: &std::collections::BTreeMap<String, Value>,
    options: &[crate::ParamOption],
    func: &str,
) -> DiagnosticResult<()> {
    for key in map.keys() {
        if !options.iter().any(|known| known.name == key) {
            let known: Vec<&str> = options.iter().map(|known| known.name).collect();
            return Err(typing_diag::check_unknown_option(func, key, &known));
        }
    }
    for (key, value) in map.iter() {
        let option = options
            .iter()
            .find(|known| known.name == *key)
            .expect("unknown keys rejected above");
        crate::check_value_at(&option.value, value, &format!("{func}() option '{key}'"))
            .map_err(|err| typing_diag::check_option_value(&err))?;
    }
    Ok(())
}

/// Pure entry hash for the environment digest: the namespace byte
/// names the collection (`b'a'` aliases, `b's'` schemas, `b't'`
/// custom types), never the action. Set and removal of the same
/// entry hash identically, so removal backs the insertion out
/// exactly and the digest always mirrors current content.
fn hash_env_entry(namespace: u8, name: &str, value: &str) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    let mut hasher = DefaultHasher::new();
    hasher.write_u8(namespace);
    hasher.write(name.as_bytes());
    hasher.write(value.as_bytes());
    hasher.finish()
}

/// Fresh name directory seeded with the startup descriptors.
pub(super) fn startup_type_map() -> HashMap<String, &'static TypeDescriptor> {
    startup_descriptors()
        .into_iter()
        .map(|(name, descriptor)| (name.to_string(), descriptor))
        .collect()
}

impl<P: ProcessManager> ExecState<P> {
    /// Register a host-defined type descriptor (usually `T::descriptor()`
    /// for a `#[oxdock_type]` payload). Makes the name visible to `TYPES()`
    /// and valid for `LET $x: NAME` declarations carrying same-named
    /// payloads. Re-registering a name returns silently when the descriptor
    /// is identical; a different descriptor under a live name panics
    /// instead of aliasing two layouts.
    pub fn register_type(&mut self, descriptor: &'static TypeDescriptor) {
        if let Some(live) = self.types.get(descriptor.name) {
            if !std::ptr::eq(*live, descriptor) {
                panic!(
                    "type name `{}` already registered for a different descriptor",
                    descriptor.name
                );
            }
            return;
        }
        self.types.insert(descriptor.name.to_string(), descriptor);
        self.type_env_digest ^= hash_env_entry(b't', descriptor.name, descriptor.name);
    }

    /// True when `name` names a registered type (startup or host).
    pub fn is_known_type(&self, name: &str) -> bool {
        self.types.contains_key(name)
    }

    /// Register a named record schema for shaped MAP bindings (usually
    /// alongside the module that produces them). Makes the name valid
    /// for `LET $x: NAME` declarations carrying conforming maps. A
    /// different field table under a live name panics instead of
    /// aliasing two shapes.
    pub fn register_record_schema(&mut self, name: &'static str, fields: std::sync::Arc<[Field]>) {
        if let Some(live) = self.record_schemas.get(name) {
            if live.len() != fields.len()
                || live
                    .iter()
                    .zip(fields.iter())
                    .any(|(a, b)| a.name != b.name)
            {
                panic!("record schema `{name}` already registered with different fields");
            }
            return;
        }
        let rendered = render_structural(&TypeTag::Record(fields.clone()));
        self.record_schemas.insert(name.to_string(), fields);
        self.type_env_digest ^= hash_env_entry(b's', name, &rendered);
    }

    /// Every registered schema name, sorted. Backs discovery listings.
    pub fn schema_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.record_schemas.keys().cloned().collect();
        names.sort();
        names
    }

    /// Every script alias name, sorted. Backs discovery listings
    /// and unknown-type errors alongside schemas.
    pub fn alias_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.type_aliases.keys().cloned().collect();
        names.sort();
        names
    }

    /// The canonical target spelling of one script alias, if defined.
    /// Backs `TYPE_DESCRIBE` so aliases introspect like named types.
    pub fn alias_target(&self, name: &str) -> Option<String> {
        self.type_aliases.get(name).cloned()
    }

    /// Resolve a source-level type name to its tag: builtins by closed
    /// match, customs through the type directory, named schemas through
    /// the schema directory, script aliases through the alias directory,
    /// generic spellings (`LIST<MAP>`, `MAP<name: STRING>`) rendered
    /// structurally, and unions (`STRING|PIPE`, including inside
    /// generics) with one interned entry per distinct spelling.
    /// Anything else bails listing every known type, schema, and alias.
    /// Single choke for every `LET`/`FUNC` declaration. Signature is
    /// stable: alias cycles and shared depth accounting thread
    /// internally, so all call sites gain generics with zero edits.
    pub fn resolve_tag(&self, name: &str) -> DiagnosticResult<TypeTag> {
        let canonical = canonicalize_spelling(name);
        if canonical.contains('<') || canonical.contains('|') {
            return self.resolve_spelling_text(&canonical, &mut Vec::new(), 0);
        }
        self.resolve_named(&canonical, &mut Vec::new(), 0)
    }

    /// Resolve one bare name through every directory. Alias targets
    /// loop back through the spelling path, so `LIST<PERSON>`
    /// combines; each alias hop costs 1 of the shared depth budget
    /// and repeats bail naming the cycle.
    fn resolve_named(
        &self,
        name: &str,
        resolving: &mut Vec<String>,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        if depth > MAX_GENERIC_DEPTH {
            return Err(typing_diag::typing_max_depth(MAX_GENERIC_DEPTH, name));
        }
        if name == MAP_TYPE_NAME {
            return Err(typing_diag::typing_bare_map());
        }
        if name == LIST_TYPE_NAME {
            return Err(typing_diag::typing_bare_list());
        }
        if name == HANDLE_TYPE_NAME {
            return Err(typing_diag::typing_bare_handle());
        }
        if let Some(tag) = TypeTag::builtin(name) {
            return Ok(tag);
        }
        if let Some(descriptor) = self.types.get(name) {
            return Ok(TypeTag::Custom(descriptor));
        }
        if let Some(fields) = self.record_schemas.get(name) {
            let tag = TypeTag::Record(fields.clone());
            self.check_tag_known("declaration", &tag, false)?;
            return Ok(tag);
        }
        if let Some(target) = self.type_aliases.get(name) {
            if resolving.iter().any(|s| s.as_str() == name) {
                resolving.push(name.to_string());
                return Err(typing_diag::alias_cycle(resolving));
            }
            resolving.push(name.to_string());
            let target = target.clone();
            let result = self.resolve_spelling_text(&target, resolving, depth + 1);
            resolving.pop();
            return result;
        }
        Err(typing_diag::typing_unknown(
            name,
            &self.type_names(),
            &self.schema_names(),
            &self.alias_names(),
        ))
    }

    /// Resolve one canonical spelling that may carry `<...>` args:
    /// interned hit returns shared, else parse, build, and intern.
    /// The intern key carries the environment digest: one run's
    /// `MAP<flags: FLAGS>` must never share a payload with another
    /// run that spells it under different aliases.
    fn resolve_spelling_text(
        &self,
        canonical: &str,
        resolving: &mut Vec<String>,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        let key = format!("{}\x1f{:016x}", canonical, self.type_env_digest);
        if let Some(hit) = lookup_rendered(&key) {
            return Ok(hit);
        }
        let spelled = parse_spelling(canonical)?;
        let tag = self.build_rendered(&spelled, resolving, depth)?;
        Ok(intern_rendered(key, tag))
    }

    /// Record one alias binding, folding it into the digest. An
    /// overwrite backs the old target out before mixing the new one
    /// in, so the digest always mirrors current content; identical
    /// re-registration folds nothing, so re-importing the same file
    /// shares cache entries instead of forking them.
    pub(super) fn register_alias(&mut self, name: String, target: String) {
        if let Some(old) = self.type_aliases.insert(name.clone(), target.clone()) {
            if old == target {
                return;
            }
            self.type_env_digest ^= hash_env_entry(b'a', &name, &old);
        }
        self.type_env_digest ^= hash_env_entry(b'a', &name, &target);
    }

    /// Drop one alias binding, backing its hash out of the digest.
    /// Absent names change nothing and fold nothing.
    pub(super) fn remove_alias(&mut self, name: &str) {
        if let Some(old) = self.type_aliases.remove(name) {
            self.type_env_digest ^= hash_env_entry(b'a', name, &old);
        }
    }

    /// Replace the whole alias directory (save/restore paths). Backs
    /// the entire current directory out and mixes the entire next
    /// one in: swaps are bounded and infrequent next to lookups, and
    /// the digest stays an exact mirror of content either way.
    pub(super) fn restore_aliases(&mut self, next: HashMap<String, String>) {
        for (name, target) in &self.type_aliases {
            self.type_env_digest ^= hash_env_entry(b'a', name, target);
        }
        for (name, target) in &next {
            self.type_env_digest ^= hash_env_entry(b'a', name, target);
        }
        self.type_aliases = next;
    }

    /// Build a parsed spelling into its structural tag. `LIST`
    /// takes exactly one bare argument, `MAP` takes named fields;
    /// anything else with arguments (or `MAP` with bare ones)
    /// bails naming the rule. Leaves resolve through the full
    /// directory, so schema and alias names nest freely. Union
    /// members resolve the same way, so unions nest inside aliases,
    /// generics, and each other through one shared normalizer.
    fn build_rendered(
        &self,
        spelled: &Spelled,
        resolving: &mut Vec<String>,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        if depth > MAX_GENERIC_DEPTH {
            return Err(typing_diag::typing_max_depth_spelled(
                MAX_GENERIC_DEPTH,
                spelled,
            ));
        }
        match spelled {
            Spelled::Named(name) => self.resolve_named(name, resolving, depth),
            Spelled::Generic { name, args } => self.build_generic(name, args, resolving, depth),
            Spelled::Union(members) => {
                let mut resolved = Vec::with_capacity(members.len());
                for member in members {
                    resolved.push(self.build_rendered(member, resolving, depth)?);
                }
                Ok(finish_union(resolved)?)
            }
        }
    }

    /// Build one generic application. `LIST` takes exactly one
    /// bare argument, `MAP` takes named fields; any other head
    /// resolves bare first so the error names the real problem
    /// (`unknown type` vs. arguments on a scalar, custom,
    /// schema, or alias target). Leaf homes leak like the rendered
    /// entry itself (one per distinct spelling; see
    /// `intern_rendered`), localized here for the same reason.
    #[allow(clippy::disallowed_methods)]
    fn build_generic(
        &self,
        name: &str,
        args: &[SpelledField],
        resolving: &mut Vec<String>,
        depth: usize,
    ) -> DiagnosticResult<TypeTag> {
        if name != LIST_TYPE_NAME && name != MAP_TYPE_NAME && name != HANDLE_TYPE_NAME {
            self.resolve_named(name, resolving, depth)?;
            return Err(typing_diag::typing_no_args(name));
        }
        if name == HANDLE_TYPE_NAME {
            let [
                SpelledField {
                    name: None,
                    ty: payload,
                    ..
                },
            ] = args
            else {
                return Err(typing_diag::typing_handle_arity());
            };
            let payload = self.build_rendered(payload, resolving, depth + 1)?;
            return Ok(TypeTag::HandleOf(std::sync::Arc::new(payload)));
        }
        if name == LIST_TYPE_NAME {
            let [
                SpelledField {
                    name: None,
                    ty: element,
                    ..
                },
            ] = args
            else {
                return Err(typing_diag::typing_list_arity());
            };
            let element = self.build_rendered(element, resolving, depth + 1)?;
            return Ok(TypeTag::ListOf(std::sync::Arc::new(element)));
        }
        if name == MAP_TYPE_NAME
            && let [
                SpelledField {
                    name: None,
                    ty: Spelled::Named(any),
                    ..
                },
            ] = args
            && any.as_str() == ANY_TYPE_NAME
        {
            // Explicit unknown map: the only bare MAP spelling. Anything
            // else bare still rejects below, and plain `MAP` never
            // resolves (see `resolve_named`).
            return Ok(TypeTag::MapOf(std::sync::Arc::new(ANY_TAG)));
        }
        let mut fields = Vec::with_capacity(args.len());
        for arg in args {
            let Some(field_name) = arg.name.as_ref() else {
                return Err(typing_diag::typing_map_bare(name));
            };
            let ty = self.build_rendered(&arg.ty, resolving, depth + 1)?;
            let default = match &arg.default {
                None => None,
                Some(lit) => {
                    let value = lit.to_value();
                    check_value(&ty, &value).map_err(|_| {
                        typing_diag::typing_default_mismatch(
                            field_name,
                            &oxdock_parser::render_structural(&ty),
                        )
                    })?;
                    Some(value)
                }
            };
            fields.push(Field {
                name: field_name.clone(),
                ty,
                docs: "",
                optional: arg.optional,
                default,
                alias: arg.alias.clone(),
            });
        }
        // Alias uniqueness: one spelling maps to one field. Canonical
        // names and aliases share one namespace, so a clash fails here
        // naming both sides instead of shadowing at parse time.
        // Owner: typing. Single constructors, stable keys, no ad hoc
        // strings at call sites.
        {
            use std::collections::HashMap;
            let mut seen: HashMap<&str, &str> = HashMap::new();
            for field in &fields {
                if let Some(prev) = seen.insert(field.name.as_str(), field.name.as_str()) {
                    let _ = prev;
                    return Err(typing_diag::map_duplicate_field(&field.name));
                }
                if let Some(alias) = field.alias.as_ref() {
                    if alias == &field.name {
                        return Err(typing_diag::alias_self(&field.name, alias));
                    }
                    if let Some(owner) = seen.insert(alias.as_str(), field.name.as_str()) {
                        return Err(typing_diag::alias_clash(alias, &field.name, owner));
                    }
                }
            }
        }
        Ok(TypeTag::Record(std::sync::Arc::from(fields)))
    }
}

/// Normalize resolved union members into one tag: flatten nested
/// unions, absorb on `ANY`, deduplicate, collapse lone survivors.
/// Members keep written order while every comparison stays
/// order-free, so all spellings behave identically. The tag owns
/// everything through `Arc`: shared on clone, freed with the last
/// owner, never leaked.
fn finish_union(members: Vec<TypeTag>) -> DiagnosticResult<TypeTag> {
    let mut flat: Vec<TypeTag> = Vec::with_capacity(members.len());
    for member in members {
        // Nested unions splice flat: members never nest, so every
        // comparison stays one level deep by construction.
        if let TypeTag::Union(_, nested) = member {
            flat.extend(nested.iter().cloned());
        } else {
            flat.push(member);
        }
    }
    if flat.is_empty() {
        return Err(typing_diag::typing_empty_union());
    }
    // `ANY` absorbs the set: admitting everything is `ANY`.
    if flat.iter().any(|member| matches!(member, TypeTag::Any)) {
        return Ok(TypeTag::Any);
    }
    // Full (not just consecutive) deduplication: order-free
    // comparisons make every permutation behave identically.
    let mut unique: Vec<TypeTag> = Vec::with_capacity(flat.len());
    for member in flat {
        if !unique
            .iter()
            .any(|seen| super::static_check::tags_equal(seen, &member))
        {
            unique.push(member);
        }
    }
    if unique.len() == 1 {
        return Ok(unique.pop().expect("single survivor checked above"));
    }
    Ok(TypeTag::union(unique))
}

/// Collect top-level `TYPE` alias definitions into the run's
/// alias directory: name to canonical target spelling. Runs
/// before the static pass so forward references resolve
/// run-wide. Duplicates and collisions with builtin, host,
/// schema, and top-level `FUNC` names are static errors
/// naming the offender. Nested `TYPE` steps cannot occur
/// (the parser rejects them); hand-built ones never resolve.
pub fn collect_type_aliases<P: ProcessManager>(
    steps: &[Step],
    exec: &ExecState<P>,
) -> DiagnosticResult<HashMap<String, String>> {
    let mut func_names = HashSet::new();
    for step in steps {
        if let StepKind::FuncDef { name, .. } = &step.kind {
            func_names.insert(name.clone());
        }
    }
    let mut aliases = HashMap::new();
    for step in steps {
        let StepKind::TypeAlias { name, target } = &step.kind else {
            continue;
        };
        if aliases.contains_key(name) {
            return Err(typing_diag::alias_already_defined(name));
        }
        if TypeTag::builtin(name).is_some() {
            return Err(typing_diag::alias_builtin_collision(name));
        }
        if exec.types.contains_key(name) {
            return Err(typing_diag::alias_host_collision(name));
        }
        if exec.record_schemas.contains_key(name) {
            return Err(typing_diag::alias_schema_collision(name));
        }
        if func_names.contains(name) {
            return Err(typing_diag::alias_func_collision(name));
        }
        aliases.insert(name.clone(), canonicalize_spelling(target));
    }
    Ok(aliases)
}

/// Render one exported type of a defining file in that file's own
/// namespace: bare locals plus the file's own qualified imports
/// resolve before the spelling leaves the file, so importers never
/// evaluate private names (`INNER`) or the exporter's aliases
/// (`BASE::BAR`) in their own scope. Results are self-contained
/// spellings (builtins, globals, structural shapes); cycles fail
/// naming the chain instead of recursing. Resolution errors fall
/// back to the raw target so unresolvable-but-unused exports never
/// break callers that never name them.
pub(crate) fn canonical_export_spelling<P: ProcessManager>(
    state: &mut ExecState<P>,
    defining_file: &str,
    name: &str,
    stack: &mut Vec<(String, String)>,
) -> DiagnosticResult<String> {
    if stack.iter().any(|(f, n)| f == defining_file && n == name) {
        let mut chain: Vec<String> = stack.iter().map(|(f, n)| format!("{f}::{n}")).collect();
        chain.push(format!("{defining_file}::{name}"));
        return Err(typing_diag::alias_cycle(&chain));
    }
    let steps = state
        .modules
        .get(defining_file)
        .map(|record| record.steps.clone())
        .unwrap_or_default();
    let bare = collect_type_aliases(&steps, state)?;
    let Some(target) = bare.get(name).cloned() else {
        return Err(typing_diag::alias_cycle(&[format!(
            "{defining_file}::{name}"
        )]));
    };
    stack.push((defining_file.to_string(), name.to_string()));
    let outcome: DiagnosticResult<String> = (|| {
        // Defining unit's own view: its bare aliases plus its own
        // qualified imports, canonicalized recursively so multi-hop
        // chains (`TYPES::FOO` naming `BASE::BAR`) expand fully.
        let unit = super::import::unit_key(Some(defining_file)).to_string();
        let targets = super::import::unit_alias_targets(state, &unit);
        let mut view: HashMap<String, String> = HashMap::new();
        for (local, local_target) in &bare {
            view.insert(local.clone(), local_target.clone());
        }
        for (alias, files) in &targets {
            for (file_opt, _) in files {
                match file_opt {
                    Some(file) => {
                        let exported: Vec<String> = state
                            .modules
                            .get(file)
                            .map(|record| record.exports.types.clone())
                            .unwrap_or_default();
                        for exported_name in &exported {
                            let rendered =
                                canonical_export_spelling(state, file, exported_name, stack)?;
                            view.insert(oxdock_parser::qualify(alias, exported_name), rendered);
                        }
                    }
                    None => {
                        // Aliased host module (`IMPORT [HOST AS HM]`):
                        // host types and schemas are global, so the
                        // qualified spelling resolves to the bare name.
                        let globals: Vec<String> = state
                            .types
                            .keys()
                            .cloned()
                            .chain(state.record_schemas.keys().cloned())
                            .collect();
                        for global in globals {
                            view.insert(oxdock_parser::qualify(alias, &global), global);
                        }
                    }
                }
            }
        }
        let saved = state.type_aliases.clone();
        for (alias_name, alias_target) in &view {
            state.register_alias(alias_name.clone(), alias_target.clone());
        }
        let resolved = state.resolve_tag(&target);
        state.restore_aliases(saved);
        let tag = resolved?;
        Ok(render_structural(&tag))
    })();
    stack.pop();
    match outcome {
        Ok(rendered) => Ok(rendered),
        Err(_) => Ok(target),
    }
}

/// Canonical qualified aliases for one importing unit: every export
/// of every imported file, rendered in its defining file's namespace
/// (never the importer's), plus host-module aliases bound to global
/// host types. Single owner for the per-call alias injection behind
/// `execute_call_entry`, so runtime and validation share one view.
pub(crate) fn canonical_qualified_aliases_for_unit<P: ProcessManager>(
    state: &mut ExecState<P>,
    unit: &str,
) -> DiagnosticResult<Vec<(String, String)>> {
    let targets = super::import::unit_alias_targets(state, unit);
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (alias, files) in &targets {
        for (file_opt, _) in files {
            match file_opt {
                Some(file) => {
                    let exported: Vec<String> = state
                        .modules
                        .get(file)
                        .map(|record| record.exports.types.clone())
                        .unwrap_or_default();
                    for exported_name in &exported {
                        let key = oxdock_parser::qualify(alias, exported_name);
                        if !seen.insert(key.clone()) {
                            continue;
                        }
                        let mut stack = Vec::new();
                        let rendered =
                            canonical_export_spelling(state, file, exported_name, &mut stack)?;
                        out.push((key, rendered));
                    }
                }
                None => {
                    let globals: Vec<String> = state
                        .types
                        .keys()
                        .cloned()
                        .chain(state.record_schemas.keys().cloned())
                        .collect();
                    for global in globals {
                        let key = oxdock_parser::qualify(alias, &global);
                        if !seen.insert(key.clone()) {
                            continue;
                        }
                        out.push((key, global));
                    }
                }
            }
        }
    }
    Ok(out)
}

impl<P: ProcessManager> ExecState<P> {
    /// Check one tag against the directories: customs must name a
    /// registered descriptor, shaped tags recurse into fields and
    /// elements, builtins are variants and cannot be misspelled.
    /// Unknown names bail naming the use site and every known type.
    /// Single choke for declaration validity: known customs plus
    /// the VOID position rule. VOID is legal only as a bare function
    /// return (`top_void` covers exactly that call) or as the direct
    /// payload of HANDLE (`HANDLE<VOID>`). Every other position is a
    /// static error naming the site: variable, parameter, record
    /// field, union member, container element, or anything nested
    /// deeper. One recursion serves all declaration sites, so the
    /// rule cannot drift between LET, params, returns, schemas, and
    /// aliases: resolve first, then validate here.
    fn check_tag_known(&self, what: &str, tag: &TypeTag, top_void: bool) -> DiagnosticResult<()> {
        match tag {
            TypeTag::Custom(descriptor) => {
                if !self.types.contains_key(descriptor.name) {
                    return Err(typing_diag::typing_unregistered(
                        what,
                        descriptor.name,
                        &self.type_names(),
                    ));
                }
            }
            TypeTag::Void if !top_void => {
                return Err(typing_diag::typing_void_position(what));
            }
            TypeTag::Void => {}
            TypeTag::ListOf(element) => self.check_tag_known(what, element, false)?,
            TypeTag::HandleOf(payload) => self.check_tag_known(what, payload, true)?,
            TypeTag::MapOf(values) => self.check_tag_known(what, values, false)?,
            TypeTag::Record(fields) => {
                for field in fields.iter() {
                    self.check_tag_known(what, &field.ty, false)?;
                }
            }
            // Union members recurse like shaped tags: every member
            // must name a known type, so no unknown hides in a set.
            // A VOID member is never admitted: unions of handles stay
            // inside the payload (HANDLE<INT|STRING>), never at the
            // root or beside a value type.
            TypeTag::Union(_, members) => {
                for member in members.iter() {
                    self.check_tag_known(what, member, false)?;
                }
            }
            // Bare words are variants and cannot be misspelled: every
            // builtin is listed so a new word kind fails here until
            // its directory rule is explicit.
            TypeTag::String
            | TypeTag::Int
            | TypeTag::Float
            | TypeTag::Bool
            | TypeTag::List
            | TypeTag::Map
            | TypeTag::Pipe
            | TypeTag::Handle
            | TypeTag::Duration
            | TypeTag::Path
            | TypeTag::Semaphore
            | TypeTag::Permit
            | TypeTag::Any => {}
        }
        Ok(())
    }

    /// Declaration-site gate for everything that is not a function
    /// return: LET bindings, parameters, schemas, aliases at use.
    /// Single choke so the VOID position rule cannot drift between
    /// the static checker and runtime definition paths.
    pub fn check_declaration_tag(&self, what: &str, tag: &TypeTag) -> DiagnosticResult<()> {
        self.check_tag_known(what, tag, false)
    }

    /// Return-position gate: bare VOID is legal here (and only
    /// here, besides HANDLE payloads). Same single recursion as
    /// every other declaration site.
    pub fn check_return_tag(&self, what: &str, tag: &TypeTag) -> DiagnosticResult<()> {
        self.check_tag_known(what, tag, true)
    }

    /// Fail fast when any registered function declares param or return
    /// type names outside the type directory. Runs once per run before
    /// the first step executes: param arity and `LET` coercion already
    /// check values at use time, but a typo'd `returns` label otherwise
    /// lives forever as a lie in `DESCRIBE` output and generated
    /// references. Unknown names bail listing every known type. A
    /// closed `allowed` set without a type is rejected too: the set
    /// only means something alongside the `STRING` check that enforces
    /// it, so hand-built entries cannot render a set they never check.
    pub fn validate_function_type_tags(&self) -> DiagnosticResult<()> {
        for meta in self.functions.all_metas() {
            if let Some(params) = meta.params.as_deref() {
                for (position, param) in params.iter().enumerate() {
                    if let Some(expected) = param.param_type.as_ref() {
                        let what = format!("param '{}' of '{}'", param.name, meta.name);
                        Self::check_tag_known(self, &what, expected, false)?;
                    }
                    if param.param_type.is_none() && param.allowed.is_some() {
                        return Err(typing_diag::func_param_values_without_type(
                            &param.name,
                            &meta.name,
                        ));
                    }
                    if param.optional {
                        // Omission fills an empty MAP, so only trailing
                        // MAP params qualify: anything else would fill a
                        // value the caller never chose.
                        let trails = params[position..].iter().all(|later| later.optional);
                        if !trails {
                            return Err(typing_diag::func_optional_before_required(
                                &param.name,
                                &meta.name,
                            ));
                        }
                        // Omission fills an empty MAP, so the param type
                        // must admit one: checked semantically (empty MAP
                        // against the type) instead of naming admissible
                        // constructors, so defaulted shapes and unions
                        // qualify exactly when the fill verifies.
                        let fills = param.param_type.as_ref().is_some_and(|expected| {
                            check_value(expected, &Value::map(std::collections::BTreeMap::new()))
                                .is_ok()
                        });
                        if !fills {
                            return Err(typing_diag::func_optional_without_map(
                                &param.name,
                                &meta.name,
                            ));
                        }
                    }
                }
            }
            if let Some(returns) = meta.returns.as_ref() {
                let what = format!("return of '{}'", meta.name);
                Self::check_tag_known(self, &what, returns, true)?;
            }
        }
        Ok(())
    }

    /// Resolve a descriptor by name, or `None` when unregistered.
    pub fn describe_type(&self, name: &str) -> Option<&'static TypeDescriptor> {
        self.types.get(name).copied()
    }

    /// Every registered type name: startup descriptors first, then hosts in
    /// registration order, then script aliases.
    pub fn type_names(&self) -> Vec<String> {
        let mut names: Vec<String> = startup_descriptors()
            .into_iter()
            .map(|(name, _)| name.to_string())
            .collect();
        for name in self.types.keys() {
            if !names.iter().any(|n| n == name) {
                names.push(name.clone());
            }
        }
        for name in self.alias_names() {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }
}
