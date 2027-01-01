//! Binder diagnostics for the compile-time binder: map,
//! alias, typing, check, func, and import diagnostics plus
//! the static option guards.
//!
//! One constructor per failure shape. Stable keys, structured
//! fields, and whole-sentence templates. Call sites pass decoded
//! values, never `format!` strings; joining and quoting live here.
use oxdock_diagnostics::{Diagnostic, flatten_chain};
use oxdock_parser::Spelled;
use oxdock_types::{
    ANY_TYPE_NAME, Field, HANDLE_TYPE_NAME, KEYWORD_ASYNC, KEYWORD_AWAIT, KEYWORD_BREAK,
    KEYWORD_CONST, KEYWORD_ENV, KEYWORD_EXPORT, KEYWORD_FUNC, KEYWORD_IMPORT, KEYWORD_INHERIT_ENV,
    KEYWORD_ISOLATED, KEYWORD_LET, KEYWORD_LIST_APPEND, KEYWORD_REMOTE, KEYWORD_RETURN,
    KEYWORD_RUN, KEYWORD_SWITCH, KEYWORD_TYPE, LIST_TYPE_NAME, MAP_TYPE_NAME, PIPE_TYPE_NAME,
    REST_MARKER, STRING_TYPE_NAME, TypeTag, VOID_TYPE_NAME, render_structural,
};
/// Structured field keys used by the constructors below.
const FIELD_ACTUAL: &str = "actual";
const FIELD_ALIAS: &str = "alias";
const FIELD_ALIASES: &str = "aliases";
const FIELD_ALLOWED: &str = "allowed";
const FIELD_BASE: &str = "base";
const FIELD_CHAIN: &str = "chain";
const FIELD_COMMAND: &str = "command";
const FIELD_COUNT: &str = "count";
const FIELD_CTX: &str = "ctx";
const FIELD_DECLARES: &str = "declares";
const FIELD_DISPLAY: &str = "display";
const FIELD_ENTRY: &str = "entry";
const FIELD_EXISTING: &str = "existing";
const FIELD_EXPECTED: &str = "expected";
const FIELD_FIELD: &str = "field";
const FIELD_FLOW: &str = "flow";
const FIELD_FUNCTION: &str = "function";
const FIELD_GOT: &str = "got";
const FIELD_HEAD: &str = "head";
const FIELD_HINT: &str = "hint";
const FIELD_KEY: &str = "key";
const FIELD_LEFT: &str = "left";
const FIELD_LIST: &str = "list";
const FIELD_MAX: &str = "max";
const FIELD_MIN: &str = "min";
const FIELD_NAME: &str = "name";
const FIELD_OWNER: &str = "owner";
const FIELD_PARAM: &str = "param";
const FIELD_PART: &str = "part";
const FIELD_PATH: &str = "path";
const FIELD_POS: &str = "pos";
const FIELD_PREFIX: &str = "prefix";
const FIELD_REASON: &str = "reason";
const FIELD_RIGHT: &str = "right";
const FIELD_SCHEMAS: &str = "schemas";
const FIELD_SCOPE: &str = "scope";
const FIELD_SPELLING: &str = "spelling";
const FIELD_SRC: &str = "src";
const FIELD_STEP: &str = "step";
const FIELD_TARGET: &str = "target";
const FIELD_TASK: &str = "task";
const FIELD_TYPE: &str = "type";
const FIELD_TYPES: &str = "types";
const FIELD_VAR: &str = "var";
const FIELD_YIELD: &str = "yield";
pub const KEY_DSL_MAP_DUPLICATE_FIELD: &str = "dsl.map.duplicate_field";

/// Duplicate field name inside one `MAP` spelling.
pub fn map_duplicate_field(field: &str) -> Diagnostic {
    let message = format!("duplicate field `{field}` in `{MAP_TYPE_NAME}` spelling");
    Diagnostic::new(
        KEY_DSL_MAP_DUPLICATE_FIELD,
        message,
        Diagnostic::make_fields(&[(FIELD_FIELD, field)]),
    )
}

pub const KEY_DSL_ALIAS_SELF: &str = "dsl.alias.self";

/// Alias duplicates its own field name.
pub fn alias_self(field: &str, alias: &str) -> Diagnostic {
    let message = format!("alias `{alias}` duplicates its own field `{field}`");
    Diagnostic::new(
        KEY_DSL_ALIAS_SELF,
        message,
        Diagnostic::make_fields(&[(FIELD_FIELD, field), (FIELD_ALIAS, alias)]),
    )
}

pub const KEY_DSL_ALIAS_CLASH: &str = "dsl.alias.clash";

/// Alias clashes with another field or alias. Takes the alias, the
/// field that declares it, and the owner it clashes with.
pub fn alias_clash(alias: &str, field: &str, owner: &str) -> Diagnostic {
    let message = format!("alias `{alias}` for field `{field}` clashes with `{owner}`");
    Diagnostic::new(
        KEY_DSL_ALIAS_CLASH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_ALIAS, alias),
            (FIELD_FIELD, field),
            (FIELD_OWNER, owner),
        ]),
    )
}

pub const KEY_DSL_TYPING_MAX_DEPTH: &str = "dsl.typing.max_depth";

/// Generic nesting deeper than the cap, resolving a bare name.
pub fn typing_max_depth(max: usize, name: &str) -> Diagnostic {
    let message = format!("type spelling exceeds maximum generic depth of {max}: `{name}`");
    Diagnostic::new(
        KEY_DSL_TYPING_MAX_DEPTH,
        message,
        Diagnostic::make_fields(&[(FIELD_MAX, &max.to_string()), (FIELD_SPELLING, name)]),
    )
}

/// Generic nesting deeper than the cap, building a parsed spelling.
/// Same key as [`typing_max_depth`]: one rule, two entry shapes. The
/// `Debug` rendering lives here so call sites pass the parsed value.
pub fn typing_max_depth_spelled(max: usize, spelled: &Spelled) -> Diagnostic {
    let rendered = format!("{spelled:?}");
    let message = format!("type spelling exceeds maximum generic depth of {max}: `{rendered}`");
    Diagnostic::new(
        KEY_DSL_TYPING_MAX_DEPTH,
        message,
        Diagnostic::make_fields(&[(FIELD_MAX, &max.to_string()), (FIELD_SPELLING, &rendered)]),
    )
}

pub const KEY_DSL_TYPING_BARE_MAP: &str = "dsl.typing.bare_map";

/// Bare `MAP` without arguments.
pub fn typing_bare_map() -> Diagnostic {
    let message = format!(
        "bare `{MAP_TYPE_NAME}` is not a declaration type: write a shape (`{MAP_TYPE_NAME}<name: {KEYWORD_TYPE}, ...>`) or `{MAP_TYPE_NAME}<{ANY_TYPE_NAME}>` for maps with unknown keys"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_BARE_MAP,
        message,
        Diagnostic::make_fields(&[(FIELD_TYPE, MAP_TYPE_NAME)]),
    )
}

pub const KEY_DSL_TYPING_BARE_LIST: &str = "dsl.typing.bare_list";

/// Bare `LIST` without arguments.
pub fn typing_bare_list() -> Diagnostic {
    let message = format!(
        "bare `{LIST_TYPE_NAME}` is not a declaration type: write a shape (`{LIST_TYPE_NAME}<{KEYWORD_TYPE}>`) or `{LIST_TYPE_NAME}<{ANY_TYPE_NAME}>` for lists with unknown elements"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_BARE_LIST,
        message,
        Diagnostic::make_fields(&[(FIELD_TYPE, LIST_TYPE_NAME)]),
    )
}

pub const KEY_DSL_TYPING_BARE_HANDLE: &str = "dsl.typing.bare_handle";

/// Bare `HANDLE` without arguments.
pub fn typing_bare_handle() -> Diagnostic {
    let message = format!(
        "bare `{HANDLE_TYPE_NAME}` is not a declaration type: write `{HANDLE_TYPE_NAME}<T>` for a known payload or `{HANDLE_TYPE_NAME}<{ANY_TYPE_NAME}>` for an unknown one"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_BARE_HANDLE,
        message,
        Diagnostic::make_fields(&[(FIELD_TYPE, HANDLE_TYPE_NAME)]),
    )
}

pub const KEY_DSL_ALIAS_CYCLE: &str = "dsl.alias.cycle";

/// Alias resolution cycle. Takes the resolution chain including the
/// repeated name; joining lives here.
pub fn alias_cycle(chain: &[String]) -> Diagnostic {
    let joined = chain.join(" -> ");
    let message = format!("type alias cycle: {joined}");
    Diagnostic::new(
        KEY_DSL_ALIAS_CYCLE,
        message,
        Diagnostic::make_fields(&[(FIELD_CHAIN, &joined)]),
    )
}

pub const KEY_DSL_TYPING_UNKNOWN: &str = "dsl.typing.unknown";

/// Unknown type name. Takes the name plus the directory listings;
/// joining lives here so call sites pass slices.
pub fn typing_unknown(
    name: &str,
    types: &[String],
    schemas: &[String],
    aliases: &[String],
) -> Diagnostic {
    let types = types.join(", ");
    let schemas = schemas.join(", ");
    let aliases = aliases.join(", ");
    let message = format!(
        "unknown type `{name}`; known types: {types} and schemas: {schemas} and aliases: {aliases}"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_UNKNOWN,
        message,
        Diagnostic::make_fields(&[
            (FIELD_NAME, name),
            (FIELD_TYPES, &types),
            (FIELD_SCHEMAS, &schemas),
            (FIELD_ALIASES, &aliases),
        ]),
    )
}

pub const KEY_DSL_TYPING_UNREGISTERED: &str = "dsl.typing.unregistered";

/// Declaration names a custom type nobody registered. Takes the
/// use site, the name, and the known-type directory; joining lives
/// here so call sites pass the slice.
pub fn typing_unregistered(what: &str, name: &str, types: &[String]) -> Diagnostic {
    let known = types.join(", ");
    let message = format!("{what} declares unregistered type '{name}'; known types: {known}");
    Diagnostic::new(
        KEY_DSL_TYPING_UNREGISTERED,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, what), (FIELD_NAME, name), (FIELD_TYPES, &known)]),
    )
}

pub const KEY_DSL_TYPING_VOID_POSITION: &str = "dsl.typing.void_position";

/// `VOID` outside a return annotation. Takes the use site; the rule
/// (bare `VOID` is a return type, or a `HANDLE` payload) is fixed
/// wording.
pub fn typing_void_position(what: &str) -> Diagnostic {
    let message = format!(
        "{what} declares {VOID_TYPE_NAME} outside a return annotation: {VOID_TYPE_NAME} is only a return type (or {HANDLE_TYPE_NAME}<{VOID_TYPE_NAME}> payload)"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_VOID_POSITION,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, what)]),
    )
}

pub const KEY_DSL_CHECK_UNKNOWN_OPTION: &str = "dsl.check.unknown_option";

/// Unknown options-map key. Takes the function name, the offending
/// key, and the declared option names; joining lives here so call
/// sites pass slices. Owned by `check_options` in `typing.rs`.
pub fn check_unknown_option(func: &str, key: &str, known: &[&str]) -> Diagnostic {
    let expected = known.join(", ");
    let message = format!("{func}() unknown option '{key}' (expected: {expected})");
    Diagnostic::new(
        KEY_DSL_CHECK_UNKNOWN_OPTION,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_KEY, key),
            (FIELD_EXPECTED, &expected),
        ]),
    )
}

pub const KEY_DSL_CHECK_OPTION_VALUE: &str = "dsl.check.option_value";

/// Options-map value failing its declared shape. Takes the
/// underlying shape failure verbatim: its path prefix already names
/// func, key, expected, and actual, so no wrapper is added.
/// Owned by `check_options` in `typing.rs`.
pub fn check_option_value(reason: &Diagnostic) -> Diagnostic {
    let reason_text = flatten_chain(reason);
    Diagnostic::new(
        KEY_DSL_CHECK_OPTION_VALUE,
        reason_text.clone(),
        Diagnostic::make_fields(&[(FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_TYPING_NO_ARGS: &str = "dsl.typing.no_args";

/// Type arguments on a head that takes none.
pub fn typing_no_args(name: &str) -> Diagnostic {
    let message = format!("`{name}` takes no type arguments");
    Diagnostic::new(
        KEY_DSL_TYPING_NO_ARGS,
        message,
        Diagnostic::make_fields(&[(FIELD_TYPE, name)]),
    )
}

pub const KEY_DSL_TYPING_HANDLE_ARITY: &str = "dsl.typing.handle_arity";

/// `HANDLE` with anything but one bare argument.
pub fn typing_handle_arity() -> Diagnostic {
    let message = format!("`{HANDLE_TYPE_NAME}` takes exactly one bare type argument");
    Diagnostic::new(
        KEY_DSL_TYPING_HANDLE_ARITY,
        message,
        Diagnostic::make_fields(&[(FIELD_TYPE, HANDLE_TYPE_NAME)]),
    )
}

pub const KEY_DSL_TYPING_LIST_ARITY: &str = "dsl.typing.list_arity";

/// `LIST` with anything but one bare argument.
pub fn typing_list_arity() -> Diagnostic {
    let message = format!("`{LIST_TYPE_NAME}` takes exactly one bare type argument");
    Diagnostic::new(
        KEY_DSL_TYPING_LIST_ARITY,
        message,
        Diagnostic::make_fields(&[(FIELD_TYPE, LIST_TYPE_NAME)]),
    )
}

pub const KEY_DSL_TYPING_MAP_BARE: &str = "dsl.typing.map_bare";

/// Bare argument where `MAP` requires `name: TYPE`. Takes the head
/// name for the trailing clause.
pub fn typing_map_bare(head: &str) -> Diagnostic {
    let message = format!(
        "`{MAP_TYPE_NAME}` fields require `name: {KEYWORD_TYPE}`; `{head}` takes no bare arguments"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_MAP_BARE,
        message,
        Diagnostic::make_fields(&[(FIELD_HEAD, head)]),
    )
}

pub const KEY_DSL_TYPING_REST_HEAD: &str = "dsl.typing.rest_head";

/// The `...` extra-key marker on a head that is not a named-field
/// `MAP` record. Takes the head name.
pub fn typing_rest_head(head: &str) -> Diagnostic {
    let message = format!(
        "`{REST_MARKER}` is only allowed trailing named `{MAP_TYPE_NAME}` record fields (`{MAP_TYPE_NAME}<name: {STRING_TYPE_NAME}, {REST_MARKER}>`); `{head}` takes no `{REST_MARKER}` marker"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_REST_HEAD,
        message,
        Diagnostic::make_fields(&[(FIELD_HEAD, head)]),
    )
}

pub const KEY_DSL_TYPING_REST_NO_FIELDS: &str = "dsl.typing.rest_no_fields";

/// The `...` marker with no pinned field before it (`MAP<...>`).
pub fn typing_rest_no_fields() -> Diagnostic {
    let message = format!(
        "`{REST_MARKER}` needs at least one named `{MAP_TYPE_NAME}` field (`{MAP_TYPE_NAME}<name: {STRING_TYPE_NAME}, {REST_MARKER}>`); use `{MAP_TYPE_NAME}<{ANY_TYPE_NAME}>` for an unchecked map"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_REST_NO_FIELDS,
        message,
        Diagnostic::make_fields(&[(FIELD_HEAD, MAP_TYPE_NAME)]),
    )
}

pub const KEY_DSL_TYPING_DEFAULT_MISMATCH: &str = "dsl.typing.default_mismatch";

/// Default literal that does not check against its field type. Takes
/// the field name and the rendered expected type.
pub fn typing_default_mismatch(field: &str, expected: &str) -> Diagnostic {
    let message = format!("default for field `{field}` does not match {expected}");
    Diagnostic::new(
        KEY_DSL_TYPING_DEFAULT_MISMATCH,
        message,
        Diagnostic::make_fields(&[(FIELD_FIELD, field), (FIELD_EXPECTED, expected)]),
    )
}

pub const KEY_DSL_TYPING_EMPTY_UNION: &str = "dsl.typing.empty_union";

/// Union with no member shapes.
pub fn typing_empty_union() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_TYPING_EMPTY_UNION,
        "empty union: no member shapes to admit".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_TYPING_MIXED_LITERAL_UNION: &str = "dsl.typing.mixed_literal_union";

/// Literal union mixed with a non-string type. Takes the rendered
/// union spelling: string literals may only union with other string
/// literals, `STRING` (which absorbs them), or `NULL` (the nullable
/// form of the set).
pub fn typing_mixed_literal_union(spelling: &str) -> Diagnostic {
    let message = format!(
        "literal values in `{spelling}` may only union with string literals, `{STRING_TYPE_NAME}`, or `NULL`"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_MIXED_LITERAL_UNION,
        message,
        Diagnostic::make_fields(&[(FIELD_TYPE, spelling)]),
    )
}

pub const KEY_DSL_ALIAS_ALREADY_DEFINED: &str = "dsl.alias.already_defined";

/// Alias name already defined as an alias.
pub fn alias_already_defined(name: &str) -> Diagnostic {
    let message = format!("type alias `{name}` is already defined");
    Diagnostic::new(
        KEY_DSL_ALIAS_ALREADY_DEFINED,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_ALIAS_BUILTIN_COLLISION: &str = "dsl.alias.builtin_collision";

/// Alias name collides with a builtin type.
pub fn alias_builtin_collision(name: &str) -> Diagnostic {
    let message = format!("type alias `{name}` collides with a builtin type");
    Diagnostic::new(
        KEY_DSL_ALIAS_BUILTIN_COLLISION,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_ALIAS_HOST_COLLISION: &str = "dsl.alias.host_collision";

/// Alias name collides with a registered host type.
pub fn alias_host_collision(name: &str) -> Diagnostic {
    let message = format!("type alias `{name}` collides with registered host type `{name}`");
    Diagnostic::new(
        KEY_DSL_ALIAS_HOST_COLLISION,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_ALIAS_SCHEMA_COLLISION: &str = "dsl.alias.schema_collision";

/// Alias name collides with a registered record schema.
pub fn alias_schema_collision(name: &str) -> Diagnostic {
    let message = format!("type alias `{name}` collides with registered record schema `{name}`");
    Diagnostic::new(
        KEY_DSL_ALIAS_SCHEMA_COLLISION,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_ALIAS_FUNC_COLLISION: &str = "dsl.alias.func_collision";

/// Alias name collides with a top-level function.
pub fn alias_func_collision(name: &str) -> Diagnostic {
    let message = format!("type alias `{name}` collides with function `{name}`");
    Diagnostic::new(
        KEY_DSL_ALIAS_FUNC_COLLISION,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_TYPING_AMBIGUOUS: &str = "dsl.typing.ambiguous";

/// Ambiguous qualified type across overlapping imports: the same
/// `ALIAS::NAME` names distinct shapes from multiple files whose
/// guards overlap, so no single tag can be chosen. Distinct from
/// `alias_cycle`: this is an import ambiguity, never a recursion.
pub fn typing_ambiguous(alias: &str, base: &str) -> Diagnostic {
    let qualified = format!("{alias}::{base}");
    let message = format!(
        "type `{qualified}` is ambiguous: alias `{alias}` imports distinct types for `{base}` from multiple files with overlapping guards"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_AMBIGUOUS,
        message,
        Diagnostic::make_fields(&[
            (FIELD_NAME, &qualified),
            (FIELD_ALIAS, alias),
            (FIELD_BASE, base),
        ]),
    )
}

/// Colliding bare harvests across distinct sources: the same bare
/// `NAME` is harvested from different defining files or host modules,
/// so the closure-global bare namespace cannot pick one. Same source
/// harvested twice stays idempotent and never reaches here.
pub fn typing_harvest_collision(name: &str, existing: &str, target: &str) -> Diagnostic {
    let message = format!(
        "type `{name}` is ambiguous: bare harvest `{name}` collides: already defined from `{existing}`, new source `{target}`"
    );
    Diagnostic::new(
        KEY_DSL_TYPING_AMBIGUOUS,
        message,
        Diagnostic::make_fields(&[
            (FIELD_NAME, name),
            (FIELD_EXISTING, existing),
            (FIELD_TARGET, target),
        ]),
    )
}

pub const KEY_DSL_CHECK_VAR_TAG: &str = "dsl.check.var_tag";

/// Static variable declaration type resolution failure. Takes the
/// variable name and the underlying failure. By value: same
/// sourceless-leaf guarantee as [`check_func_tag`].
pub fn check_var_tag(var: &str, reason: Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("variable `${var}`: {reason_text}");
    Diagnostic::new(
        KEY_DSL_CHECK_VAR_TAG,
        message,
        Diagnostic::make_fields(&[(FIELD_VAR, var), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_CHECK_FUNC_TAG: &str = "dsl.check.func_tag";

/// Static function tag resolution failure. Takes the function name
/// and the underlying failure. By value: tag failures are
/// sourceless typing leaves, so the bare render matches the
/// retired anyhow-chain bytes exactly.
pub fn check_func_tag(name: &str, reason: Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("function `{name}`: {reason_text}");
    Diagnostic::new(
        KEY_DSL_CHECK_FUNC_TAG,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, name), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_CHECK_STEP_WRAP: &str = "dsl.check.step_wrap";

/// Static step-attributed passthrough. Takes the 1-based step number
/// and the underlying failure; the `step N` prefix lives here.
/// By value: same sourceless-leaf guarantee as [`check_func_tag`].
pub fn check_step_wrap(step: usize, reason: Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("step {step}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_CHECK_STEP_WRAP,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_REASON, &reason_text),
        ]),
    )
}

pub const KEY_DSL_CHECK_CTX_WRAP: &str = "dsl.check.ctx_wrap";

/// Static context-attributed passthrough. Takes the context prefix
/// (a file key, `at()`, `step N, line L, col C`) and the underlying
/// keyed diagnostic; joining lives here. The inner diagnostic
/// renders through `{:#}` (message text for a fresh diagnostic),
/// so the joined message stays byte-identical to the old
/// anyhow-chain flattening with no `anyhow` carrier.
pub fn check_ctx_wrap(ctx: &str, reason: &Diagnostic) -> Diagnostic {
    let reason_text = format!("{reason:#}");
    let message = format!("{ctx}: {reason_text}");
    Diagnostic::new(
        KEY_DSL_CHECK_CTX_WRAP,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, ctx), (FIELD_REASON, &reason_text)]),
    )
}

pub const KEY_DSL_CHECK_EXACT_MISMATCH: &str = "dsl.check.exact_mismatch";

/// Static exact-shape mismatch. Takes the context and both sides;
/// structural rendering and quoting live here.
pub fn check_exact_mismatch(ctx: &str, expected: &TypeTag, actual: &TypeTag) -> Diagnostic {
    let exp = render_structural(expected);
    let act = render_structural(actual);
    let message = format!("{ctx}: TypeMismatch: expected `{exp}`, got `{act}`");
    Diagnostic::new(
        KEY_DSL_CHECK_EXACT_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_CTX, ctx),
            (FIELD_EXPECTED, &exp),
            (FIELD_ACTUAL, &act),
        ]),
    )
}

pub const KEY_DSL_CHECK_CANNOT_UNIFY: &str = "dsl.check.cannot_unify";

/// Static unification failure. Takes the context and both sides;
/// structural rendering and quoting live here.
pub fn check_cannot_unify(ctx: &str, left: &TypeTag, right: &TypeTag) -> Diagnostic {
    let l = render_structural(left);
    let r = render_structural(right);
    let message = format!("{ctx}: cannot unify `{l}` and `{r}`");
    Diagnostic::new(
        KEY_DSL_CHECK_CANNOT_UNIFY,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, ctx), (FIELD_LEFT, &l), (FIELD_RIGHT, &r)]),
    )
}

pub const KEY_DSL_CHECK_UNDEFINED_VAR: &str = "dsl.check.undefined_var";

/// Static undeclared variable read. Takes the location prefix
/// (`step N: ` or empty in RPN contexts) and the key; the `$` sigil
/// and quoting live here.
pub fn check_undefined_var(prefix: &str, key: &str) -> Diagnostic {
    let message = format!("{prefix}undefined variable `${key}`");
    Diagnostic::new(
        KEY_DSL_CHECK_UNDEFINED_VAR,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix), (FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_VAR_NOT_GUARANTEED: &str = "dsl.check.var_not_guaranteed";

/// Static definite-unbound read: the name binds on no reachable path.
/// Takes the key; quoting lives here.
pub fn check_var_not_guaranteed(key: &str) -> Diagnostic {
    let message = format!(
        "variable `${key}` is not guaranteed to be defined on all reachable paths for this step"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_VAR_NOT_GUARANTEED,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_UNKNOWN_FIELD: &str = "dsl.check.unknown_field";

/// Static key-path field miss. Takes the location prefix, the part,
/// and the record fields; the expected-names join lives here.
pub fn check_unknown_field(prefix: &str, part: &str, fields: &[Field]) -> Diagnostic {
    let expected = fields
        .iter()
        .map(|f| f.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let message = format!("{prefix}unknown field `{part}`; expected fields: {expected}");
    Diagnostic::new(
        KEY_DSL_CHECK_UNKNOWN_FIELD,
        message,
        Diagnostic::make_fields(&[
            (FIELD_PREFIX, prefix),
            (FIELD_PART, part),
            (FIELD_EXPECTED, &expected),
        ]),
    )
}

pub const KEY_DSL_CHECK_INVALID_ARRAY_INDEX: &str = "dsl.check.invalid_array_index";

/// Static key-path index miss. Takes the location prefix and the
/// part; quoting lives here.
pub fn check_invalid_array_index(prefix: &str, part: &str) -> Diagnostic {
    let message = format!("{prefix}invalid array index `{part}`");
    Diagnostic::new(
        KEY_DSL_CHECK_INVALID_ARRAY_INDEX,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix), (FIELD_PART, part)]),
    )
}

pub const KEY_DSL_CHECK_CANNOT_TRAVERSE: &str = "dsl.check.cannot_traverse";

/// Static key-path traversal through a scalar. Takes the location
/// prefix and the part; quoting lives here.
pub fn check_cannot_traverse(prefix: &str, part: &str) -> Diagnostic {
    let message = format!("{prefix}cannot traverse into scalar value at key `{part}`");
    Diagnostic::new(
        KEY_DSL_CHECK_CANNOT_TRAVERSE,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix), (FIELD_PART, part)]),
    )
}

pub const KEY_DSL_CHECK_DUPLICATE_FUNC: &str = "dsl.check.duplicate_func";

/// Static duplicate function across imports. Takes the key and the
/// display path; quoting lives here.
pub fn check_duplicate_func(key: &str, display: &str) -> Diagnostic {
    let message = format!("duplicate function `{key}` from `{display}` collides across imports");
    Diagnostic::new(
        KEY_DSL_CHECK_DUPLICATE_FUNC,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key), (FIELD_DISPLAY, display)]),
    )
}

pub const KEY_DSL_CHECK_REDECLARE_CONST: &str = "dsl.check.redeclare_const";

/// Static `CONST` redeclaration. Takes the 1-based step number and the
/// key; quoting lives here.
pub fn check_redeclare_const(step: usize, key: &str) -> Diagnostic {
    let message = format!(
        "step {step}: redeclaration error: `{key}` is a {KEYWORD_CONST} binding and cannot be redeclared; {KEYWORD_CONST} and {KEYWORD_LET} share one namespace"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_REDECLARE_CONST,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_REDECLARE_LET: &str = "dsl.check.redeclare_let";

/// Static `LET` redeclaration. Takes the 1-based step number and the
/// key; the `$` sigil and quoting live here.
pub fn check_redeclare_let(step: usize, key: &str) -> Diagnostic {
    let message = format!(
        "step {step}: redeclaration error: `${key}` already declared in this scope; use `${key}` = ... to mutate"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_REDECLARE_LET,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_UNDECLARED_ENV: &str = "dsl.check.undeclared_env";

/// Static undeclared environment read. Takes the step position, the
/// scope label, the source prefix (`env:`/`script_env:`), and the
/// name; quoting lives here.
pub fn check_undeclared_env(pos: &str, label: &str, prefix: &str, name: &str) -> Diagnostic {
    let message = format!(
        "{pos} in {label}: uses undeclared environment variable `{prefix}{name}`: declare it first with {KEYWORD_ENV} or {KEYWORD_INHERIT_ENV}"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_UNDECLARED_ENV,
        message,
        Diagnostic::make_fields(&[
            (FIELD_POS, pos),
            (FIELD_SCOPE, label),
            (FIELD_PREFIX, prefix),
            (FIELD_NAME, name),
        ]),
    )
}

pub const KEY_DSL_CHECK_EMPTY_PLACEHOLDER_VAR: &str = "dsl.check.empty_placeholder_var";

/// Static empty placeholder variable. Parameterless: the wording is
/// fixed.
pub fn check_empty_placeholder_var() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_CHECK_EMPTY_PLACEHOLDER_VAR,
        "invalid placeholder variable: empty variable reference".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_CHECK_BARE_SIGIL: &str = "dsl.check.bare_sigil";

/// Static bare-sigil read. Takes the shaped source; the hint wording
/// lives with the template owner.
pub fn check_bare_sigil(src: &str) -> Diagnostic {
    let message = oxdock_parser::template::bare_sigil_error(src);
    Diagnostic::new(
        KEY_DSL_CHECK_BARE_SIGIL,
        message,
        Diagnostic::make_fields(&[(FIELD_SRC, src)]),
    )
}

pub const KEY_DSL_CHECK_UNDEFINED_SCRIPT_VAR: &str = "dsl.check.undefined_script_var";

/// Static bare template head. Takes the key; quoting lives here.
pub fn check_undefined_script_var(key: &str) -> Diagnostic {
    let message = format!("undefined script variable: `{key}`");
    Diagnostic::new(
        KEY_DSL_CHECK_UNDEFINED_SCRIPT_VAR,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_PLACEHOLDER_UNKNOWN: &str = "dsl.check.placeholder_unknown";

/// Static unknown placeholder call. Takes the qualified name; quoting
/// lives here. The runtime path lists known functions; the static
/// gate cannot, so this is a distinct key.
pub fn check_placeholder_unknown(qualified: &str) -> Diagnostic {
    let message = format!("unknown placeholder function `{qualified}`");
    Diagnostic::new(
        KEY_DSL_CHECK_PLACEHOLDER_UNKNOWN,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, qualified)]),
    )
}

pub const KEY_DSL_CHECK_TEMPLATE_ARITY_EXACT: &str = "dsl.check.template_arity_exact";

/// Static template call arity (exact). Takes the step position, scope
/// label, qualified name, expected total, and count.
pub fn check_template_arity_exact(
    pos: &str,
    label: &str,
    qualified: &str,
    total: usize,
    got: usize,
) -> Diagnostic {
    let message = format!("{pos} in {label}: {qualified}() expects {total} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_CHECK_TEMPLATE_ARITY_EXACT,
        message,
        Diagnostic::make_fields(&[
            (FIELD_POS, pos),
            (FIELD_SCOPE, label),
            (FIELD_FUNCTION, qualified),
            (FIELD_EXPECTED, &total.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_CHECK_TEMPLATE_ARITY_RANGE: &str = "dsl.check.template_arity_range";

/// Static template call arity (range). Takes the step position, scope
/// label, qualified name, min, max, and count.
pub fn check_template_arity_range(
    pos: &str,
    label: &str,
    qualified: &str,
    min: usize,
    max: usize,
    got: usize,
) -> Diagnostic {
    let message =
        format!("{pos} in {label}: {qualified}() expects {min} to {max} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_CHECK_TEMPLATE_ARITY_RANGE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_POS, pos),
            (FIELD_SCOPE, label),
            (FIELD_FUNCTION, qualified),
            (FIELD_MIN, &min.to_string()),
            (FIELD_MAX, &max.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_CHECK_TEMPLATE_ARG_ALLOWED: &str = "dsl.check.template_arg_allowed";

/// Static template call closed-set miss. Takes the step position,
/// scope label, qualified and parameter names, the allowed values,
/// and the rendered literal; joining lives here.
pub fn check_template_arg_allowed(
    pos: &str,
    label: &str,
    qualified: &str,
    param: &str,
    allowed: &[&str],
    got: &str,
) -> Diagnostic {
    let joined = allowed.join(", ");
    let message = format!(
        "{pos} in {label}: {qualified}() argument `${param}` must be one of: {joined}, got {got:?}"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_TEMPLATE_ARG_ALLOWED,
        message,
        Diagnostic::make_fields(&[
            (FIELD_POS, pos),
            (FIELD_SCOPE, label),
            (FIELD_FUNCTION, qualified),
            (FIELD_PARAM, param),
            (FIELD_ALLOWED, &joined),
            (FIELD_GOT, got),
        ]),
    )
}

pub const KEY_DSL_CHECK_TEMPLATE_ARG_DEPTH: &str = "dsl.check.template_arg_depth";

/// Static template call argument nesting past the literal cap.
/// Parameterless: the cap renders from the shared constant.
pub fn check_template_arg_depth() -> Diagnostic {
    let max = oxdock_parser::template::MAX_TEMPLATE_ARG_DEPTH;
    let message = format!("placeholder call argument nests too deep (limit {max})");
    Diagnostic::new(
        KEY_DSL_CHECK_TEMPLATE_ARG_DEPTH,
        message,
        Diagnostic::make_fields(&[(FIELD_MAX, &max.to_string())]),
    )
}

pub const KEY_DSL_CHECK_RENDER_NULL: &str = "dsl.check.render_null";

/// Statically-null value interpolated into a template. Null never
/// renders as text: branch on `== null` and handle absence first.
pub fn check_render_null(var: &str) -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_CHECK_RENDER_NULL,
        format!(
            "cannot render NULL as STRING inside a template: `${var}` is statically null. Compare with `== null` and handle the absent case explicitly."
        ),
        Diagnostic::make_fields(&[(FIELD_VAR, var)]),
    )
}

pub const KEY_DSL_CHECK_RUN_LIST_IN_SHELL: &str = "dsl.check.run_list_in_shell";

/// Statically `LIST`-typed value expanded inside a shell-form `RUN`
/// argument (a template placeholder or a parts expression). Joining
/// elements with spaces loses word boundaries and exposes shell
/// metacharacters, so the check fails closed with the direct-argv
/// and explicit-join recipes, mirroring `eval_run_list_in_shell`.
pub fn check_run_list_in_shell() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_CHECK_RUN_LIST_IN_SHELL,
        format!(
            "cannot expand {LIST_TYPE_NAME} value in shell-form {KEYWORD_RUN}: joining elements with spaces loses word boundaries and exposes shell metacharacters. Use {KEYWORD_RUN} [\"cmd\", $list, ...] for direct argv, {KEYWORD_LIST_APPEND} to extend the list, or STD::SHELL_JOIN_ARGS($list) to build shell text explicitly."
        ),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_CHECK_EMPTY_PLACEHOLDER_ARG: &str = "dsl.check.empty_placeholder_arg";

/// Static empty template call argument. Parameterless: fixed wording.
pub fn check_empty_placeholder_arg() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_CHECK_EMPTY_PLACEHOLDER_ARG,
        "invalid placeholder call argument: empty variable reference".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_CHECK_DEPTH_FUNCTION: &str = "dsl.check.depth_function";

/// Static analysis nesting past the cap inside a function.
/// Takes the function key.
pub fn check_depth_function(key: &str) -> Diagnostic {
    let message = format!("static analysis depth exceeded in function `{key}`");
    Diagnostic::new(
        KEY_DSL_CHECK_DEPTH_FUNCTION,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, key)]),
    )
}

pub const KEY_DSL_CHECK_DEPTH_SCOPE: &str = "dsl.check.depth_scope";

/// Static analysis nesting past the cap inside a scope. Takes the
/// scope label.
pub fn check_depth_scope(label: &str) -> Diagnostic {
    let message = format!("static analysis depth exceeded in `{label}`");
    Diagnostic::new(
        KEY_DSL_CHECK_DEPTH_SCOPE,
        message,
        Diagnostic::make_fields(&[(FIELD_SCOPE, label)]),
    )
}
pub const KEY_DSL_CHECK_INVALID_PLACEHOLDER_ARG: &str = "dsl.check.invalid_placeholder_arg";

/// Static malformed placeholder call argument. Takes the source;
/// quoting lives here.
pub fn check_invalid_placeholder_arg(src: &str) -> Diagnostic {
    let message = format!("invalid placeholder call argument `{src}`");
    Diagnostic::new(
        KEY_DSL_CHECK_INVALID_PLACEHOLDER_ARG,
        message,
        Diagnostic::make_fields(&[(FIELD_SRC, src)]),
    )
}

pub const KEY_DSL_CHECK_INVALID_MAP_ENTRY: &str = "dsl.check.invalid_map_entry";

/// Static malformed map literal entry. Takes the entry; quoting lives
/// here.
pub fn check_invalid_map_entry(entry: &str) -> Diagnostic {
    let message = format!("invalid map literal entry `{entry}`: use key: value");
    Diagnostic::new(
        KEY_DSL_CHECK_INVALID_MAP_ENTRY,
        message,
        Diagnostic::make_fields(&[(FIELD_ENTRY, entry)]),
    )
}

pub const KEY_DSL_CHECK_DUPLICATE_MAP_KEY: &str = "dsl.check.duplicate_map_key";

/// Static duplicate map literal key. Takes the key; quoting lives
/// here.
pub fn check_duplicate_map_key(key: &str) -> Diagnostic {
    let message = format!("duplicate key `{key}` in map literal");
    Diagnostic::new(
        KEY_DSL_CHECK_DUPLICATE_MAP_KEY,
        message,
        Diagnostic::make_fields(&[(FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_VOID_BLOCK_BIND: &str = "dsl.check.void_block_bind";

/// Static `VOID` block bound to a variable. Takes the 1-based step
/// number and the variable; quoting lives here.
pub fn check_void_block_bind(step: usize, var: &str) -> Diagnostic {
    let message = format!("step {step}: {VOID_TYPE_NAME} block has no value to bind to `${var}`");
    Diagnostic::new(
        KEY_DSL_CHECK_VOID_BLOCK_BIND,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_VAR, var)]),
    )
}

pub const KEY_DSL_CHECK_CAPTURE_MISMATCH: &str = "dsl.check.capture_mismatch";

/// Static capture yield mismatch. Takes the 1-based step number, the
/// keyword (`LET`/`CONST`), the variable, and both sides; rendering
/// and quoting live here.
pub fn check_capture_mismatch(
    step: usize,
    kw: &str,
    var: &str,
    yield_tag: &TypeTag,
    tag: &TypeTag,
) -> Diagnostic {
    let y = render_structural(yield_tag);
    let t = render_structural(tag);
    let message = format!("step {step}: {kw} `${var}` captures {y} but declares {t}");
    Diagnostic::new(
        KEY_DSL_CHECK_CAPTURE_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_COMMAND, kw),
            (FIELD_VAR, var),
            (FIELD_YIELD, &y),
            (FIELD_DECLARES, &t),
        ]),
    )
}

pub const KEY_DSL_CHECK_AWAIT_NOT_HANDLE: &str = "dsl.check.await_not_handle";

/// Static `AWAIT` on a non-handle. Takes the 1-based step number, the
/// task variable, and the actual tag; rendering lives here.
pub fn check_await_not_handle(step: usize, task_var: &str, actual: &TypeTag) -> Diagnostic {
    let a = render_structural(actual);
    let message =
        format!("step {step}: {KEYWORD_AWAIT} `${task_var}` is {a}, not {HANDLE_TYPE_NAME}");
    Diagnostic::new(
        KEY_DSL_CHECK_AWAIT_NOT_HANDLE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_TASK, task_var),
            (FIELD_ACTUAL, &a),
        ]),
    )
}

pub const KEY_DSL_CHECK_AWAIT_VOID_PAYLOAD: &str = "dsl.check.await_void_payload";

/// Static `AWAIT` of a `HANDLE<VOID>` with an output binding. Takes
/// the 1-based step number and both variables.
pub fn check_await_void_payload(step: usize, task_var: &str, out_var: &str) -> Diagnostic {
    let message = format!(
        "step {step}: {KEYWORD_AWAIT} `${task_var}` is {HANDLE_TYPE_NAME}<{VOID_TYPE_NAME}>: no value to bind to `${out_var}`; use bare {KEYWORD_AWAIT} for join"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_AWAIT_VOID_PAYLOAD,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_TASK, task_var),
            (FIELD_VAR, out_var),
        ]),
    )
}

pub const KEY_DSL_CHECK_AWAIT_YIELD_MISMATCH: &str = "dsl.check.await_yield_mismatch";

/// Static `AWAIT` yield mismatch. Takes the 1-based step number, the
/// task and output variables, and both sides.
pub fn check_await_yield_mismatch(
    step: usize,
    task_var: &str,
    payload: &TypeTag,
    out_var: &str,
    tag: &TypeTag,
) -> Diagnostic {
    let p = render_structural(payload);
    let t = render_structural(tag);
    let message = format!(
        "step {step}: {KEYWORD_AWAIT} `${task_var}` yields {p} but `${out_var}` declares {t}"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_AWAIT_YIELD_MISMATCH,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_TASK, task_var),
            (FIELD_YIELD, &p),
            (FIELD_VAR, out_var),
            (FIELD_DECLARES, &t),
        ]),
    )
}

pub const KEY_DSL_CHECK_ASYNC_NOT_HANDLE: &str = "dsl.check.async_not_handle";

/// Static `ASYNC` binding with a non-`HANDLE` declaration. Takes the
/// 1-based step number, the variable, and the tag.
pub fn check_async_not_handle(step: usize, var: &str, tag: &TypeTag) -> Diagnostic {
    let t = render_structural(tag);
    let message = format!(
        "step {step}: {KEYWORD_ASYNC} `${var}` declares {t}, not {HANDLE_TYPE_NAME}; every {KEYWORD_ASYNC} position is {HANDLE_TYPE_NAME}-headed"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_ASYNC_NOT_HANDLE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_VAR, var),
            (FIELD_DECLARES, &t),
        ]),
    )
}

pub const KEY_DSL_CHECK_ASYNC_BARE_RETURN: &str = "dsl.check.async_bare_return";

/// Static `ASYNC` task with a bare `RETURN` under a valued payload.
/// Takes the 1-based step number, the variable, and the tag.
pub fn check_async_bare_return(step: usize, var: &str, tag: &TypeTag) -> Diagnostic {
    let t = render_structural(tag);
    let message = format!(
        "step {step}: {KEYWORD_ASYNC} `${var}` declares {t} but task has a bare {KEYWORD_RETURN}; bare {KEYWORD_RETURN} is only a void exit"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_ASYNC_BARE_RETURN,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_VAR, var),
            (FIELD_DECLARES, &t),
        ]),
    )
}

pub const KEY_DSL_CHECK_ASYNC_NO_RETURN: &str = "dsl.check.async_no_return";

/// Static `ASYNC` task with no value `RETURN` under a valued payload.
/// Takes the 1-based step number, the variable, and the tag.
pub fn check_async_no_return(step: usize, var: &str, tag: &TypeTag) -> Diagnostic {
    let t = render_structural(tag);
    let message = format!(
        "step {step}: {KEYWORD_ASYNC} `${var}` declares {t} but task has no value {KEYWORD_RETURN}"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_ASYNC_NO_RETURN,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_VAR, var),
            (FIELD_DECLARES, &t),
        ]),
    )
}

pub const KEY_DSL_CHECK_RETURN_OUTSIDE: &str = "dsl.check.return_outside";

/// Static `RETURN` outside any function, task, or block. Takes the
/// 1-based step number.
pub fn check_return_outside(step: usize) -> Diagnostic {
    let message = format!(
        "step {step}: {KEYWORD_RETURN} outside function, {KEYWORD_ASYNC} task, or {KEYWORD_LET} block"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_RETURN_OUTSIDE,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string())]),
    )
}

pub const KEY_DSL_CHECK_RETURN_CROSSES_ASYNC: &str = "dsl.check.return_crosses_async";

/// Static `RETURN` crossing an `ASYNC` statement boundary. Takes the
/// 1-based step number.
pub fn check_return_crosses_async(step: usize) -> Diagnostic {
    let message = format!("step {step}: {KEYWORD_RETURN} cannot cross {KEYWORD_ASYNC} boundary");
    Diagnostic::new(
        KEY_DSL_CHECK_RETURN_CROSSES_ASYNC,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string())]),
    )
}

pub const KEY_DSL_CHECK_UNDECLARED_SET: &str = "dsl.check.undeclared_set";

/// Static mutation of an undeclared variable. Takes the 1-based step
/// number and the key; quoting lives here.
pub fn check_undeclared_set(step: usize, key: &str) -> Diagnostic {
    let message = format!(
        "step {step}: undeclared variable `${key}`: declare it first with {KEYWORD_LET} `${key}`: {KEYWORD_TYPE} = ..."
    );
    Diagnostic::new(
        KEY_DSL_CHECK_UNDECLARED_SET,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_MUTATE_CONST: &str = "dsl.check.mutate_const";

/// Static mutation of a `CONST` binding. Takes the 1-based step number
/// and the key; quoting lives here.
pub fn check_mutate_const(step: usize, key: &str) -> Diagnostic {
    let message = format!(
        "step {step}: cannot mutate {KEYWORD_CONST} `{key}`: {KEYWORD_CONST} bindings are deeply immutable"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_MUTATE_CONST,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_ISOLATED_ALLOWLIST: &str = "dsl.check.isolated_allowlist";

/// Static isolated allowlist outside `ISOLATED`. Takes the 1-based
/// step number.
pub fn check_isolated_allowlist(step: usize) -> Diagnostic {
    let message = format!("step {step}: isolated allowlist outside {KEYWORD_ISOLATED}");
    Diagnostic::new(
        KEY_DSL_CHECK_ISOLATED_ALLOWLIST,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string())]),
    )
}

pub const KEY_DSL_CHECK_REMOTE_UNKNOWN_VAR: &str = "dsl.check.remote_unknown_var";

/// Static `REMOTE` use of a variable unknown outside. Takes the target
/// and the key; quoting lives here.
pub fn check_remote_unknown_var(target: &str, key: &str) -> Diagnostic {
    let message = format!("{KEYWORD_REMOTE} `{target}` uses unknown variable `${key}`");
    Diagnostic::new(
        KEY_DSL_CHECK_REMOTE_UNKNOWN_VAR,
        message,
        Diagnostic::make_fields(&[(FIELD_TARGET, target), (FIELD_KEY, key)]),
    )
}

pub const KEY_DSL_CHECK_REMOTE_UNDECLARED_ENV: &str = "dsl.check.remote_undeclared_env";

/// Static `REMOTE` shipment of an undeclared environment variable.
/// Takes the step position, scope label, target, and name.
pub fn check_remote_undeclared_env(pos: &str, label: &str, target: &str, name: &str) -> Diagnostic {
    let message = format!(
        "{pos} in {label}: {KEYWORD_REMOTE} `{target}` ships undeclared environment variable `env:{name}`: declare it first with {KEYWORD_ENV} or {KEYWORD_INHERIT_ENV}"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_REMOTE_UNDECLARED_ENV,
        message,
        Diagnostic::make_fields(&[
            (FIELD_POS, pos),
            (FIELD_SCOPE, label),
            (FIELD_TARGET, target),
            (FIELD_NAME, name),
        ]),
    )
}

pub const KEY_DSL_CHECK_LIST_NOT_LIST: &str = "dsl.check.list_not_list";

/// Static `LIST_APPEND` on a non-list. Takes the 1-based step number,
/// the list variable, and the actual tag.
pub fn check_list_not_list(step: usize, list: &str, actual: &TypeTag) -> Diagnostic {
    let a = render_structural(actual);
    let message = format!(
        "step {step}: {KEYWORD_LIST_APPEND} `${list}`: variable is {a}, not {LIST_TYPE_NAME}"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_LIST_NOT_LIST,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_LIST, list),
            (FIELD_ACTUAL, &a),
        ]),
    )
}

pub const KEY_DSL_CHECK_LIST_VOID_PUSH: &str = "dsl.check.list_void_push";

/// Static `LIST_APPEND` of a `VOID` item. Takes the 1-based step
/// number and the list variable.
pub fn check_list_void_push(step: usize, list: &str) -> Diagnostic {
    let message = format!(
        "step {step}: {KEYWORD_LIST_APPEND} `${list}`: {VOID_TYPE_NAME} has no value to push"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_LIST_VOID_PUSH,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_LIST, list)]),
    )
}

pub const KEY_DSL_CHECK_PIPE_MISMATCH: &str = "dsl.check.pipe_mismatch";

/// Static pipe binding to a non-`PIPE`. Takes the 1-based step number
/// and the actual tag name.
pub fn check_pipe_mismatch(step: usize, actual: &str) -> Diagnostic {
    let message = format!("step {step}: TypeMismatch: expected `{PIPE_TYPE_NAME}`, got `{actual}`");
    Diagnostic::new(
        KEY_DSL_CHECK_PIPE_MISMATCH,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_CHECK_MISSING_FIELD: &str = "dsl.check.missing_field";

/// Static record shape missing a required field. Takes the context
/// and the field name; quoting lives here.
pub fn check_missing_field(ctx: &str, name: &str) -> Diagnostic {
    let message = format!("{ctx}: missing field `{name}`");
    Diagnostic::new(
        KEY_DSL_CHECK_MISSING_FIELD,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, ctx), (FIELD_FIELD, name)]),
    )
}

pub const KEY_DSL_CHECK_RECORD_UNKNOWN_FIELD: &str = "dsl.check.record_unknown_field";

/// Static record shape with an unknown field. Takes the context and
/// the field name; quoting lives here.
pub fn check_record_unknown_field(ctx: &str, name: &str) -> Diagnostic {
    let message = format!("{ctx}: unknown field `{name}`");
    Diagnostic::new(
        KEY_DSL_CHECK_RECORD_UNKNOWN_FIELD,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, ctx), (FIELD_FIELD, name)]),
    )
}

pub const KEY_DSL_CHECK_BREAK_OUTSIDE_SWITCH: &str = "dsl.check.break_outside_switch";

/// Static `BREAK` outside any loop or `SWITCH`. Takes the 1-based
/// step number.
pub fn check_break_outside_switch(step: usize) -> Diagnostic {
    let message = format!("step {step}: {KEYWORD_BREAK} outside loop or {KEYWORD_SWITCH}");
    Diagnostic::new(
        KEY_DSL_CHECK_BREAK_OUTSIDE_SWITCH,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string())]),
    )
}

pub const KEY_DSL_CHECK_FLOW_OUTSIDE_LOOP: &str = "dsl.check.flow_outside_loop";

/// Static flow word outside any loop. Takes the 1-based step number
/// and the word (`BREAK`/`CONTINUE`).
pub fn check_flow_outside_loop(step: usize, word: &str) -> Diagnostic {
    let message = format!("step {step}: {word} outside loop");
    Diagnostic::new(
        KEY_DSL_CHECK_FLOW_OUTSIDE_LOOP,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_FLOW, word)]),
    )
}

pub const KEY_DSL_CHECK_FLOW_CROSSES_FUNC: &str = "dsl.check.flow_crosses_func";

/// Static flow word crossing a function boundary. Takes the 1-based
/// step number, the word, and the function name.
pub fn check_flow_crosses_func(step: usize, word: &str, name: &str) -> Diagnostic {
    let message = format!("step {step}: {word} cannot cross function boundary (in {name}())");
    Diagnostic::new(
        KEY_DSL_CHECK_FLOW_CROSSES_FUNC,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_FLOW, word),
            (FIELD_FUNCTION, name),
        ]),
    )
}

pub const KEY_DSL_CHECK_FLOW_CROSSES_BLOCK: &str = "dsl.check.flow_crosses_block";

/// Static flow word crossing a block boundary. Takes the 1-based step
/// number and the word.
pub fn check_flow_crosses_block(step: usize, word: &str) -> Diagnostic {
    let message = format!("step {step}: {word} cannot cross block boundary");
    Diagnostic::new(
        KEY_DSL_CHECK_FLOW_CROSSES_BLOCK,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_FLOW, word)]),
    )
}

pub const KEY_DSL_CHECK_FLOW_CROSSES_ASYNC: &str = "dsl.check.flow_crosses_async";

/// Static flow word crossing an `ASYNC` boundary. Takes the 1-based
/// step number and the word.
pub fn check_flow_crosses_async(step: usize, word: &str) -> Diagnostic {
    let message = format!("step {step}: {word} cannot cross {KEYWORD_ASYNC} boundary");
    Diagnostic::new(
        KEY_DSL_CHECK_FLOW_CROSSES_ASYNC,
        message,
        Diagnostic::make_fields(&[(FIELD_STEP, &step.to_string()), (FIELD_FLOW, word)]),
    )
}

pub const KEY_DSL_CHECK_ARG_VOID: &str = "dsl.check.arg_void";

/// Static `VOID` argument where a value is required. Takes the
/// context; the `VOID` wording lives here.
pub fn check_arg_void(ctx: &str) -> Diagnostic {
    let message = format!("{ctx}: {VOID_TYPE_NAME} has no value to pass");
    Diagnostic::new(
        KEY_DSL_CHECK_ARG_VOID,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, ctx)]),
    )
}

pub const KEY_DSL_CHECK_ANY_INTO_CONCRETE: &str = "dsl.check.any_into_concrete";

/// Static untyped `ANY` flowing into a concrete parameter. Takes the
/// context and the expected tag; rendering lives here.
pub fn check_any_into_concrete(ctx: &str, expected: &TypeTag) -> Diagnostic {
    let exp = render_structural(expected);
    let message = format!(
        "{ctx}: untyped ANY value flows into `{exp}` parameter; bind through {KEYWORD_LET} `$x`: `{exp}` first"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_ANY_INTO_CONCRETE,
        message,
        Diagnostic::make_fields(&[(FIELD_CTX, ctx), (FIELD_EXPECTED, &exp)]),
    )
}

pub const KEY_DSL_CHECK_ASYNC_DECL_NOT_HANDLE: &str = "dsl.check.async_decl_not_handle";

/// Static `ASYNC FUNC` without a `HANDLE` declaration. Takes the
/// function key and the declared tag.
pub fn check_async_decl_not_handle(key: &str, declared: &TypeTag) -> Diagnostic {
    let d = render_structural(declared);
    let message = format!(
        "function `{key}` declares {d}, but {KEYWORD_ASYNC} {KEYWORD_FUNC} must declare {HANDLE_TYPE_NAME} or {HANDLE_TYPE_NAME}<T>"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_ASYNC_DECL_NOT_HANDLE,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, key), (FIELD_DECLARES, &d)]),
    )
}

pub const KEY_DSL_CHECK_FUNC_FALLTHROUGH: &str = "dsl.check.func_fallthrough";

/// Static function falling through with no `RETURN` on some path.
/// Takes the function key and the declared tag.
pub fn check_func_fallthrough(key: &str, declared: &TypeTag) -> Diagnostic {
    let d = render_structural(declared);
    let message = format!(
        "function `{key}` declares {d} but may fall through with no {KEYWORD_RETURN} on some path"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_FUNC_FALLTHROUGH,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, key), (FIELD_DECLARES, &d)]),
    )
}

pub const KEY_DSL_CHECK_FUNC_NO_RETURN: &str = "dsl.check.func_no_return";

/// Static function with no `RETURN` on any path. Takes the function
/// key and the declared tag.
pub fn check_func_no_return(key: &str, declared: &TypeTag) -> Diagnostic {
    let d = render_structural(declared);
    let message = format!("function `{key}` declares {d} but has no {KEYWORD_RETURN} on any path");
    Diagnostic::new(
        KEY_DSL_CHECK_FUNC_NO_RETURN,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, key), (FIELD_DECLARES, &d)]),
    )
}

pub const KEY_DSL_CHECK_FUNC_BARE_RETURN: &str = "dsl.check.func_bare_return";

/// Static function with a bare `RETURN` under a valued declaration.
/// Takes the function key and the declared tag.
pub fn check_func_bare_return(key: &str, declared: &TypeTag) -> Diagnostic {
    let d = render_structural(declared);
    let message = format!(
        "function `{key}` declares {d} but has a bare {KEYWORD_RETURN} on some path; bare {KEYWORD_RETURN} is only a void exit"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_FUNC_BARE_RETURN,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, key), (FIELD_DECLARES, &d)]),
    )
}

pub const KEY_DSL_CHECK_FUNC_NO_VALUE_RETURN: &str = "dsl.check.func_no_value_return";

/// Static function with no value `RETURN` on any path. Takes the
/// function key and the declared tag.
pub fn check_func_no_value_return(key: &str, declared: &TypeTag) -> Diagnostic {
    let d = render_structural(declared);
    let message =
        format!("function `{key}` declares {d} but has no value {KEYWORD_RETURN} on any path");
    Diagnostic::new(
        KEY_DSL_CHECK_FUNC_NO_VALUE_RETURN,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, key), (FIELD_DECLARES, &d)]),
    )
}

pub const KEY_DSL_CHECK_UNKNOWN_FUNCTION: &str = "dsl.check.unknown_function";

/// Static unknown function with an import hint suffix. Takes the name
/// and the hint (empty when no file exports the base); joining lives
/// here.
pub fn check_unknown_function(name: &str, hint: &str) -> Diagnostic {
    let message = format!("unknown function `{name}`{hint}");
    Diagnostic::new(
        KEY_DSL_CHECK_UNKNOWN_FUNCTION,
        message,
        Diagnostic::make_fields(&[(FIELD_NAME, name), (FIELD_HINT, hint)]),
    )
}

pub const KEY_DSL_CHECK_CONST_NO_ALIAS_AT: &str = "dsl.check.const_no_alias_at";

/// Static `CONST` read with no import alias exporting the name. Takes
/// the step position, the qualified name, and the alias.
pub fn check_const_no_alias_at(pos: &str, qualified: &str, alias: &str) -> Diagnostic {
    let message = format!(
        "{pos}: unknown {KEYWORD_CONST} `{qualified}`: no import alias `{alias}` exports that name"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_CONST_NO_ALIAS_AT,
        message,
        Diagnostic::make_fields(&[
            (FIELD_POS, pos),
            (FIELD_NAME, qualified),
            (FIELD_ALIAS, alias),
        ]),
    )
}

pub const KEY_DSL_CHECK_CONST_IS_LET_AT: &str = "dsl.check.const_is_let_at";

/// Static `LET` binding read as `CONST`. Takes the step position and
/// the qualified name.
pub fn check_const_is_let_at(pos: &str, qualified: &str) -> Diagnostic {
    let message = format!(
        "{pos}: `{qualified}` is a {KEYWORD_LET} binding and cannot be exported: only {KEYWORD_CONST} bindings cross the module boundary"
    );
    Diagnostic::new(
        KEY_DSL_CHECK_CONST_IS_LET_AT,
        message,
        Diagnostic::make_fields(&[(FIELD_POS, pos), (FIELD_NAME, qualified)]),
    )
}

pub const KEY_DSL_CHECK_CONST_HINTED_AT: &str = "dsl.check.const_hinted_at";

/// Static unknown `CONST` with a resolution hint. Takes the step
/// position, the qualified name, and the hint.
pub fn check_const_hinted_at(pos: &str, qualified: &str, hint: &str) -> Diagnostic {
    let message = format!("{pos}: unknown {KEYWORD_CONST} `{qualified}`: {hint}");
    Diagnostic::new(
        KEY_DSL_CHECK_CONST_HINTED_AT,
        message,
        Diagnostic::make_fields(&[
            (FIELD_POS, pos),
            (FIELD_NAME, qualified),
            (FIELD_HINT, hint),
        ]),
    )
}

pub const KEY_DSL_CHECK_CALL_ARITY_EXACT: &str = "dsl.check.call_arity_exact";

/// Static call arity (exact). Takes the 1-based step number, the base
/// name, the expected total, and the count.
pub fn check_call_arity_exact(step: usize, display: &str, total: usize, got: usize) -> Diagnostic {
    let message = format!("step {step}: {display}() expects {total} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_CHECK_CALL_ARITY_EXACT,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_FUNCTION, display),
            (FIELD_EXPECTED, &total.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_CHECK_CALL_ARITY_RANGE: &str = "dsl.check.call_arity_range";

/// Static call arity (range). Takes the 1-based step number, the base
/// name, min, max, and the count.
pub fn check_call_arity_range(
    step: usize,
    display: &str,
    min: usize,
    max: usize,
    got: usize,
) -> Diagnostic {
    let message = format!("step {step}: {display}() expects {min} to {max} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_CHECK_CALL_ARITY_RANGE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_STEP, &step.to_string()),
            (FIELD_FUNCTION, display),
            (FIELD_MIN, &min.to_string()),
            (FIELD_MAX, &max.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_CHECK_APPLY_ARITY_EXACT: &str = "dsl.check.apply_arity_exact";

/// Static checked-call arity (exact) with an optional RPN position.
/// Takes the location prefix, the base name, the expected total, and
/// the count.
pub fn check_apply_arity_exact(
    prefix: &str,
    display: &str,
    total: usize,
    got: usize,
) -> Diagnostic {
    let message = format!("{prefix}{display}() expects {total} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_CHECK_APPLY_ARITY_EXACT,
        message,
        Diagnostic::make_fields(&[
            (FIELD_PREFIX, prefix),
            (FIELD_FUNCTION, display),
            (FIELD_EXPECTED, &total.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_CHECK_APPLY_ARITY_RANGE: &str = "dsl.check.apply_arity_range";

/// Static checked-call arity (range) with an optional RPN position.
/// Takes the location prefix, the base name, min, max, and the count.
pub fn check_apply_arity_range(
    prefix: &str,
    display: &str,
    min: usize,
    max: usize,
    got: usize,
) -> Diagnostic {
    let message = format!("{prefix}{display}() expects {min} to {max} argument(s), got {got}");
    Diagnostic::new(
        KEY_DSL_CHECK_APPLY_ARITY_RANGE,
        message,
        Diagnostic::make_fields(&[
            (FIELD_PREFIX, prefix),
            (FIELD_FUNCTION, display),
            (FIELD_MIN, &min.to_string()),
            (FIELD_MAX, &max.to_string()),
            (FIELD_GOT, &got.to_string()),
        ]),
    )
}

pub const KEY_DSL_CHECK_CALL_ARG_ALLOWED: &str = "dsl.check.call_arg_allowed";

/// Static checked-call closed-set miss. Takes the argument context,
/// the allowed values, and the rendered literal; joining lives here.
pub fn check_call_arg_allowed(pat: &str, allowed: &[&str], text: &str) -> Diagnostic {
    let joined = allowed.join(", ");
    let message = format!("{pat} must be one of: {joined}, got {text:?}");
    Diagnostic::new(
        KEY_DSL_CHECK_CALL_ARG_ALLOWED,
        message,
        Diagnostic::make_fields(&[
            (FIELD_CTX, pat),
            (FIELD_ALLOWED, &joined),
            (FIELD_GOT, text),
        ]),
    )
}

pub const KEY_DSL_CHECK_VOID_IN_ARITHMETIC: &str = "dsl.check.void_in_arithmetic";

/// Static `VOID` in arithmetic. Takes the location prefix (possibly
/// empty in RPN contexts).
pub fn check_void_in_arithmetic(prefix: &str) -> Diagnostic {
    let message = format!("{prefix}{VOID_TYPE_NAME} has no value in arithmetic");
    Diagnostic::new(
        KEY_DSL_CHECK_VOID_IN_ARITHMETIC,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix)]),
    )
}

pub const KEY_DSL_CHECK_ARITHMETIC_TYPE: &str = "dsl.check.arithmetic_type";

/// Static non-numeric arithmetic. Takes the location prefix.
pub fn check_arithmetic_type(prefix: &str) -> Diagnostic {
    let message = format!("{prefix}Type Error: arithmetic requires Int or Float");
    Diagnostic::new(
        KEY_DSL_CHECK_ARITHMETIC_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix)]),
    )
}

pub const KEY_DSL_CHECK_MOD_TYPE: &str = "dsl.check.mod_type";

/// Static non-`INT` modulo operand. Takes the location prefix.
pub fn check_mod_type(prefix: &str) -> Diagnostic {
    let message = format!("{prefix}Type Error: modulo requires Int");
    Diagnostic::new(
        KEY_DSL_CHECK_MOD_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix)]),
    )
}

pub const KEY_DSL_CHECK_VOID_TO_NEGATE: &str = "dsl.check.void_to_negate";

/// Static `VOID` under unary negation. Takes the location prefix.
pub fn check_void_to_negate(prefix: &str) -> Diagnostic {
    let message = format!("{prefix}{VOID_TYPE_NAME} has no value to negate");
    Diagnostic::new(
        KEY_DSL_CHECK_VOID_TO_NEGATE,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix)]),
    )
}

pub const KEY_DSL_CHECK_NEGATE_TYPE: &str = "dsl.check.negate_type";

/// Static non-numeric unary negation. Takes the location prefix and
/// the actual type name.
pub fn check_negate_type(prefix: &str, actual: &str) -> Diagnostic {
    let message = format!("{prefix}Type Error: unary '-' requires Int or Float, got {actual}");
    Diagnostic::new(
        KEY_DSL_CHECK_NEGATE_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix), (FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_CHECK_NOT_TYPE: &str = "dsl.check.not_type";

/// Static operand with no truthiness to unary `!` (a handle).
/// Takes the location prefix and the actual type name.
pub fn check_not_truthy(prefix: &str, actual: &str) -> Diagnostic {
    let message = format!("{prefix}Type Error: unary '!' requires a truthy value, got {actual}");
    Diagnostic::new(
        KEY_DSL_CHECK_NOT_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix), (FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_CHECK_VOID_TO_NOT: &str = "dsl.check.void_to_not";

/// Static `VOID` under unary `!`. Takes the location prefix.
pub fn check_void_to_not(prefix: &str) -> Diagnostic {
    let message = format!("{prefix}{VOID_TYPE_NAME} has no value to negate");
    Diagnostic::new(
        KEY_DSL_CHECK_VOID_TO_NOT,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix)]),
    )
}

pub const KEY_DSL_CHECK_CONDITION_TYPE: &str = "dsl.check.condition_type";

/// Static condition with no truthiness (a handle). Takes the
/// location prefix and the actual type name.
pub fn check_condition_truthy(prefix: &str, actual: &str) -> Diagnostic {
    let message = format!("{prefix}Type Error: condition requires a truthy value, got {actual}");
    Diagnostic::new(
        KEY_DSL_CHECK_CONDITION_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix), (FIELD_ACTUAL, actual)]),
    )
}

pub const KEY_DSL_CHECK_VOID_TO_CONDITION: &str = "dsl.check.void_to_condition";

/// Static `VOID` in a condition. Takes the location prefix.
pub fn check_void_to_condition(prefix: &str) -> Diagnostic {
    let message = format!("{prefix}{VOID_TYPE_NAME} has no value in a condition");
    Diagnostic::new(
        KEY_DSL_CHECK_VOID_TO_CONDITION,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix)]),
    )
}

pub const KEY_DSL_CHECK_VOID_TO_COMPARE: &str = "dsl.check.void_to_compare";

/// Static `VOID` in an ordering comparison. Takes the location
/// prefix.
pub fn check_void_to_compare(prefix: &str) -> Diagnostic {
    let message = format!("{prefix}{VOID_TYPE_NAME} has no value to compare");
    Diagnostic::new(
        KEY_DSL_CHECK_VOID_TO_COMPARE,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix)]),
    )
}

pub const KEY_DSL_CHECK_ORDERING_TYPE: &str = "dsl.check.ordering_type";

/// Static non-numeric ordering comparison. Takes the location prefix.
pub fn check_ordering_type(prefix: &str) -> Diagnostic {
    let message = format!("{prefix}Type Error: ordering comparison requires Int or Float");
    Diagnostic::new(
        KEY_DSL_CHECK_ORDERING_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_PREFIX, prefix)]),
    )
}

pub const KEY_DSL_CHECK_RPN_UNDERFLOW: &str = "dsl.check.rpn_underflow";

/// Static RPN stack underflow. Parameterless: an internal invariant,
/// never user input.
pub fn check_rpn_underflow() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_CHECK_RPN_UNDERFLOW,
        "internal error: RPN stack underflow".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_CHECK_RPN_LEFTOVER: &str = "dsl.check.rpn_leftover";

/// Static RPN stack with leftover values. Takes the count.
pub fn check_rpn_leftover(count: usize) -> Diagnostic {
    let message = format!("internal error: RPN stack left {count} values");
    Diagnostic::new(
        KEY_DSL_CHECK_RPN_LEFTOVER,
        message,
        Diagnostic::make_fields(&[(FIELD_COUNT, &count.to_string())]),
    )
}

pub const KEY_DSL_CHECK_BLOCK_FALLTHROUGH: &str = "dsl.check.block_fallthrough";

/// Static block falling through with no `RETURN` on some path. Takes
/// the step position.
pub fn check_block_fallthrough(pos: &str) -> Diagnostic {
    let message = format!("{pos}: block may fall through with no {KEYWORD_RETURN} on some path");
    Diagnostic::new(
        KEY_DSL_CHECK_BLOCK_FALLTHROUGH,
        message,
        Diagnostic::make_fields(&[(FIELD_POS, pos)]),
    )
}

pub const KEY_DSL_CHECK_VOID_NO_VALUE: &str = "dsl.check.void_no_value";

/// Static `VOID` where a template value is required. Parameterless:
/// fixed wording, shared by map and list literals.
pub fn check_void_no_value() -> Diagnostic {
    Diagnostic::new(
        KEY_DSL_CHECK_VOID_NO_VALUE,
        "VOID has no value to pass".to_string(),
        Diagnostic::make_fields(&[]),
    )
}

pub const KEY_DSL_FUNC_PARAM_VALUES_WITHOUT_TYPE: &str = "dsl.func.param_values_without_type";

/// Host parameter declaring a closed value set without a type. The
/// set only means something alongside the type check that enforces
/// it, so the declaration fails naming the parameter and function.
pub fn func_param_values_without_type(param: &str, func: &str) -> Diagnostic {
    let message = format!("param '{param}' of '{func}' declares values without a type");
    Diagnostic::new(
        KEY_DSL_FUNC_PARAM_VALUES_WITHOUT_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, func), (FIELD_PARAM, param)]),
    )
}

pub const KEY_DSL_FUNC_OPTIONAL_BEFORE_REQUIRED: &str = "dsl.func.optional_before_required";

/// Optional parameter before a required one. Omission fills trailing
/// position only, so the declaration fails naming the offender.
pub fn func_optional_before_required(param: &str, func: &str) -> Diagnostic {
    let message = format!("param '{param}' of '{func}' is optional before a required param");
    Diagnostic::new(
        KEY_DSL_FUNC_OPTIONAL_BEFORE_REQUIRED,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, func), (FIELD_PARAM, param)]),
    )
}

pub const KEY_DSL_FUNC_OPTIONAL_WITHOUT_MAP: &str = "dsl.func.optional_without_map";

/// Optional parameter whose type admits no neutral omission fill:
/// neither an empty `MAP` nor `NULL` verifies against it, so the
/// declaration fails naming the parameter and function.
pub fn func_optional_without_map(param: &str, func: &str) -> Diagnostic {
    let message = format!(
        "param '{param}' of '{func}' is optional without an omittable ({MAP_TYPE_NAME} or NULL) type"
    );
    Diagnostic::new(
        KEY_DSL_FUNC_OPTIONAL_WITHOUT_MAP,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, func), (FIELD_PARAM, param)]),
    )
}

pub const KEY_DSL_IMPORT_NOT_IN_CLOSURE: &str = "dsl.import.not_in_closure";

/// IMPORT naming a file outside the static import closure. Takes the
/// path; the closure wording lives here.
pub fn import_not_in_closure(path: &str) -> Diagnostic {
    let message = format!("{KEYWORD_IMPORT} `{path}` cannot be read: not in the import closure");
    Diagnostic::new(
        KEY_DSL_IMPORT_NOT_IN_CLOSURE,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path)]),
    )
}

pub const KEY_DSL_IMPORT_EXPORT_TYPE_MISMATCH: &str = "dsl.import.export_type_mismatch";

/// IMPORT `EXPORT TYPE` naming no top-level `TYPE` in that file.
pub fn import_export_type_mismatch(path: &str, name: &str) -> Diagnostic {
    let message = format!(
        "{KEYWORD_IMPORT} `{path}` {KEYWORD_EXPORT} {KEYWORD_TYPE} `{name}` does not match any top-level {KEYWORD_TYPE} in that file"
    );
    Diagnostic::new(
        KEY_DSL_IMPORT_EXPORT_TYPE_MISMATCH,
        message,
        Diagnostic::make_fields(&[(FIELD_PATH, path), (FIELD_NAME, name)]),
    )
}

pub const KEY_DSL_FUNC_PARAM_TYPE: &str = "dsl.func.param_type";

/// Function parameter type resolution failure. Takes the function
/// name and the underlying diagnostic by value. Bare outer context
/// plus the concrete diagnostic as chained source (no flattening
/// through `anyhow`), so the snapshot renderer keeps every layer.
/// The `{err:#}` rendering is unchanged: the chain joins the bare
/// outer and the inner message with `": "` exactly where the old
/// inlined text put it.
pub fn func_param_type(func: &str, reason: Diagnostic) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!("function `{func}`");
    Diagnostic::new(
        KEY_DSL_FUNC_PARAM_TYPE,
        message,
        Diagnostic::make_fields(&[(FIELD_FUNCTION, func), (FIELD_REASON, &reason_text)]),
    )
    .with_source(std::sync::Arc::new(reason))
}

pub const KEY_DSL_FUNC_OPTIONAL_PARAM: &str = "dsl.func.optional_param";

/// Optional function parameter without a zero value. Takes the
/// function and parameter names plus the underlying diagnostic by
/// value. Bare outer context plus the concrete diagnostic as
/// chained source; `{err:#}` rendering is unchanged per
/// `func_param_type`.
pub fn func_optional_param(func: &str, param: &str, reason: Diagnostic) -> Diagnostic {
    let reason_text = reason.to_string();
    let message = format!("function `{func}` optional param `${param}`");
    Diagnostic::new(
        KEY_DSL_FUNC_OPTIONAL_PARAM,
        message,
        Diagnostic::make_fields(&[
            (FIELD_FUNCTION, func),
            (FIELD_PARAM, param),
            (FIELD_REASON, &reason_text),
        ]),
    )
    .with_source(std::sync::Arc::new(reason))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(diag: &Diagnostic, name: &str) -> String {
        diag.fields()
            .get(name)
            .unwrap_or_else(|| panic!("missing field {name}"))
            .clone()
    }

    #[test]
    fn binder_diagnostic_keys_are_distinct() {
        let mut keys = vec![
            KEY_DSL_MAP_DUPLICATE_FIELD,
            KEY_DSL_ALIAS_SELF,
            KEY_DSL_ALIAS_CLASH,
            KEY_DSL_TYPING_MAX_DEPTH,
            KEY_DSL_TYPING_BARE_MAP,
            KEY_DSL_TYPING_BARE_LIST,
            KEY_DSL_TYPING_BARE_HANDLE,
            KEY_DSL_ALIAS_CYCLE,
            KEY_DSL_TYPING_UNKNOWN,
            KEY_DSL_TYPING_UNREGISTERED,
            KEY_DSL_TYPING_VOID_POSITION,
            KEY_DSL_CHECK_UNKNOWN_OPTION,
            KEY_DSL_CHECK_OPTION_VALUE,
            KEY_DSL_TYPING_NO_ARGS,
            KEY_DSL_TYPING_HANDLE_ARITY,
            KEY_DSL_TYPING_LIST_ARITY,
            KEY_DSL_TYPING_MAP_BARE,
            KEY_DSL_TYPING_DEFAULT_MISMATCH,
            KEY_DSL_TYPING_EMPTY_UNION,
            KEY_DSL_ALIAS_ALREADY_DEFINED,
            KEY_DSL_ALIAS_BUILTIN_COLLISION,
            KEY_DSL_ALIAS_HOST_COLLISION,
            KEY_DSL_ALIAS_SCHEMA_COLLISION,
            KEY_DSL_ALIAS_FUNC_COLLISION,
            KEY_DSL_TYPING_AMBIGUOUS,
            KEY_DSL_CHECK_VAR_TAG,
            KEY_DSL_CHECK_FUNC_TAG,
            KEY_DSL_CHECK_STEP_WRAP,
            KEY_DSL_CHECK_CTX_WRAP,
            KEY_DSL_CHECK_EXACT_MISMATCH,
            KEY_DSL_CHECK_CANNOT_UNIFY,
            KEY_DSL_CHECK_UNDEFINED_VAR,
            KEY_DSL_CHECK_VAR_NOT_GUARANTEED,
            KEY_DSL_CHECK_UNKNOWN_FIELD,
            KEY_DSL_CHECK_INVALID_ARRAY_INDEX,
            KEY_DSL_CHECK_CANNOT_TRAVERSE,
            KEY_DSL_CHECK_DUPLICATE_FUNC,
            KEY_DSL_CHECK_REDECLARE_CONST,
            KEY_DSL_CHECK_REDECLARE_LET,
            KEY_DSL_CHECK_UNDECLARED_ENV,
            KEY_DSL_CHECK_EMPTY_PLACEHOLDER_VAR,
            KEY_DSL_CHECK_BARE_SIGIL,
            KEY_DSL_CHECK_UNDEFINED_SCRIPT_VAR,
            KEY_DSL_CHECK_PLACEHOLDER_UNKNOWN,
            KEY_DSL_CHECK_TEMPLATE_ARITY_EXACT,
            KEY_DSL_CHECK_TEMPLATE_ARITY_RANGE,
            KEY_DSL_CHECK_TEMPLATE_ARG_ALLOWED,
            KEY_DSL_CHECK_TEMPLATE_ARG_DEPTH,
            KEY_DSL_CHECK_EMPTY_PLACEHOLDER_ARG,
            KEY_DSL_CHECK_RUN_LIST_IN_SHELL,
            KEY_DSL_CHECK_DEPTH_FUNCTION,
            KEY_DSL_CHECK_DEPTH_SCOPE,
            KEY_DSL_CHECK_INVALID_PLACEHOLDER_ARG,
            KEY_DSL_CHECK_INVALID_MAP_ENTRY,
            KEY_DSL_CHECK_DUPLICATE_MAP_KEY,
            KEY_DSL_CHECK_VOID_BLOCK_BIND,
            KEY_DSL_CHECK_CAPTURE_MISMATCH,
            KEY_DSL_CHECK_AWAIT_NOT_HANDLE,
            KEY_DSL_CHECK_AWAIT_VOID_PAYLOAD,
            KEY_DSL_CHECK_AWAIT_YIELD_MISMATCH,
            KEY_DSL_CHECK_ASYNC_NOT_HANDLE,
            KEY_DSL_CHECK_ASYNC_BARE_RETURN,
            KEY_DSL_CHECK_ASYNC_NO_RETURN,
            KEY_DSL_CHECK_RETURN_OUTSIDE,
            KEY_DSL_CHECK_RETURN_CROSSES_ASYNC,
            KEY_DSL_CHECK_UNDECLARED_SET,
            KEY_DSL_CHECK_MUTATE_CONST,
            KEY_DSL_CHECK_ISOLATED_ALLOWLIST,
            KEY_DSL_CHECK_REMOTE_UNKNOWN_VAR,
            KEY_DSL_CHECK_REMOTE_UNDECLARED_ENV,
            KEY_DSL_CHECK_LIST_NOT_LIST,
            KEY_DSL_CHECK_LIST_VOID_PUSH,
            KEY_DSL_CHECK_PIPE_MISMATCH,
            KEY_DSL_CHECK_MISSING_FIELD,
            KEY_DSL_CHECK_RECORD_UNKNOWN_FIELD,
            KEY_DSL_CHECK_BREAK_OUTSIDE_SWITCH,
            KEY_DSL_CHECK_FLOW_OUTSIDE_LOOP,
            KEY_DSL_CHECK_FLOW_CROSSES_FUNC,
            KEY_DSL_CHECK_FLOW_CROSSES_BLOCK,
            KEY_DSL_CHECK_FLOW_CROSSES_ASYNC,
            KEY_DSL_CHECK_ARG_VOID,
            KEY_DSL_CHECK_ANY_INTO_CONCRETE,
            KEY_DSL_CHECK_ASYNC_DECL_NOT_HANDLE,
            KEY_DSL_CHECK_FUNC_FALLTHROUGH,
            KEY_DSL_CHECK_FUNC_NO_RETURN,
            KEY_DSL_CHECK_FUNC_BARE_RETURN,
            KEY_DSL_CHECK_FUNC_NO_VALUE_RETURN,
            KEY_DSL_CHECK_UNKNOWN_FUNCTION,
            KEY_DSL_CHECK_CONST_NO_ALIAS_AT,
            KEY_DSL_CHECK_CONST_IS_LET_AT,
            KEY_DSL_CHECK_CONST_HINTED_AT,
            KEY_DSL_CHECK_CALL_ARITY_EXACT,
            KEY_DSL_CHECK_CALL_ARITY_RANGE,
            KEY_DSL_CHECK_APPLY_ARITY_EXACT,
            KEY_DSL_CHECK_APPLY_ARITY_RANGE,
            KEY_DSL_CHECK_CALL_ARG_ALLOWED,
            KEY_DSL_CHECK_VOID_IN_ARITHMETIC,
            KEY_DSL_CHECK_ARITHMETIC_TYPE,
            KEY_DSL_CHECK_VOID_TO_NEGATE,
            KEY_DSL_CHECK_NEGATE_TYPE,
            KEY_DSL_CHECK_VOID_TO_COMPARE,
            KEY_DSL_CHECK_ORDERING_TYPE,
            KEY_DSL_CHECK_RPN_UNDERFLOW,
            KEY_DSL_CHECK_RPN_LEFTOVER,
            KEY_DSL_CHECK_BLOCK_FALLTHROUGH,
            KEY_DSL_CHECK_VOID_NO_VALUE,
            KEY_DSL_FUNC_PARAM_VALUES_WITHOUT_TYPE,
            KEY_DSL_FUNC_OPTIONAL_BEFORE_REQUIRED,
            KEY_DSL_FUNC_OPTIONAL_WITHOUT_MAP,
            KEY_DSL_IMPORT_NOT_IN_CLOSURE,
            KEY_DSL_IMPORT_EXPORT_TYPE_MISMATCH,
            KEY_DSL_FUNC_PARAM_TYPE,
            KEY_DSL_FUNC_OPTIONAL_PARAM,
        ];
        keys.sort_unstable();
        let before = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), before, "every owned key is distinct");
        assert_eq!(
            keys.len(),
            113,
            "all one hundred thirteen owned keys are listed"
        );
    }

    #[test]
    fn binder_static_messages_render_at_owner() {
        use std::error::Error as _;

        let diag = map_duplicate_field("f");
        assert_eq!(diag.key(), KEY_DSL_MAP_DUPLICATE_FIELD);
        assert_eq!(diag.message(), "duplicate field `f` in `MAP` spelling");
        assert_eq!(field(&diag, "field"), "f");
        assert!(diag.source().is_none());

        let diag = alias_self("f", "a");
        assert_eq!(diag.key(), KEY_DSL_ALIAS_SELF);
        assert_eq!(diag.message(), "alias `a` duplicates its own field `f`");
        assert_eq!(field(&diag, "field"), "f");
        assert_eq!(field(&diag, "alias"), "a");
        assert!(diag.source().is_none());

        let diag = alias_clash("a", "f", "o");
        assert_eq!(diag.key(), KEY_DSL_ALIAS_CLASH);
        assert_eq!(diag.message(), "alias `a` for field `f` clashes with `o`");
        assert_eq!(field(&diag, "alias"), "a");
        assert_eq!(field(&diag, "field"), "f");
        assert_eq!(field(&diag, "owner"), "o");
        assert!(diag.source().is_none());

        let diag = typing_max_depth(3, "n");
        assert_eq!(diag.key(), KEY_DSL_TYPING_MAX_DEPTH);
        assert_eq!(
            diag.message(),
            "type spelling exceeds maximum generic depth of 3: `n`"
        );
        assert_eq!(field(&diag, "max"), "3");
        assert_eq!(field(&diag, "spelling"), "n");
        assert!(diag.source().is_none());

        let diag = typing_max_depth_spelled(3, &Spelled::Named("n".to_string()));
        assert_eq!(diag.key(), KEY_DSL_TYPING_MAX_DEPTH);
        assert_eq!(
            diag.message(),
            "type spelling exceeds maximum generic depth of 3: `Named(\"n\")`"
        );
        assert_eq!(field(&diag, "max"), "3");
        assert_eq!(field(&diag, "spelling"), "Named(\"n\")");
        assert!(diag.source().is_none());

        let diag = typing_bare_map();
        assert_eq!(diag.key(), KEY_DSL_TYPING_BARE_MAP);
        assert_eq!(
            diag.message(),
            "bare `MAP` is not a declaration type: write a shape (`MAP<name: TYPE, ...>`) or `MAP<ANY>` for maps with unknown keys"
        );
        assert_eq!(field(&diag, "type"), "MAP");
        assert!(diag.source().is_none());

        let diag = typing_bare_list();
        assert_eq!(diag.key(), KEY_DSL_TYPING_BARE_LIST);
        assert_eq!(
            diag.message(),
            "bare `LIST` is not a declaration type: write a shape (`LIST<TYPE>`) or `LIST<ANY>` for lists with unknown elements"
        );
        assert_eq!(field(&diag, "type"), "LIST");
        assert!(diag.source().is_none());

        let diag = typing_bare_handle();
        assert_eq!(diag.key(), KEY_DSL_TYPING_BARE_HANDLE);
        assert_eq!(
            diag.message(),
            "bare `HANDLE` is not a declaration type: write `HANDLE<T>` for a known payload or `HANDLE<ANY>` for an unknown one"
        );
        assert_eq!(field(&diag, "type"), "HANDLE");
        assert!(diag.source().is_none());

        let diag = alias_cycle(&["a".to_string(), "b".to_string(), "a".to_string()]);
        assert_eq!(diag.key(), KEY_DSL_ALIAS_CYCLE);
        assert_eq!(diag.message(), "type alias cycle: a -> b -> a");
        assert_eq!(field(&diag, "chain"), "a -> b -> a");
        assert!(diag.source().is_none());

        let diag = typing_unknown(
            "n",
            &["t1".to_string(), "t2".to_string()],
            &["s1".to_string(), "s2".to_string()],
            &["a1".to_string(), "a2".to_string()],
        );
        assert_eq!(diag.key(), KEY_DSL_TYPING_UNKNOWN);
        assert_eq!(
            diag.message(),
            "unknown type `n`; known types: t1, t2 and schemas: s1, s2 and aliases: a1, a2"
        );
        assert_eq!(field(&diag, "name"), "n");
        assert_eq!(field(&diag, "types"), "t1, t2");
        assert_eq!(field(&diag, "schemas"), "s1, s2");
        assert_eq!(field(&diag, "aliases"), "a1, a2");
        assert!(diag.source().is_none());

        let diag = typing_unregistered("w", "n", &["t1".to_string(), "t2".to_string()]);
        assert_eq!(diag.key(), KEY_DSL_TYPING_UNREGISTERED);
        assert_eq!(
            diag.message(),
            "w declares unregistered type 'n'; known types: t1, t2"
        );
        assert_eq!(field(&diag, "ctx"), "w");
        assert_eq!(field(&diag, "name"), "n");
        assert_eq!(field(&diag, "types"), "t1, t2");
        assert!(diag.source().is_none());

        let diag = typing_void_position("w");
        assert_eq!(diag.key(), KEY_DSL_TYPING_VOID_POSITION);
        assert_eq!(
            diag.message(),
            "w declares VOID outside a return annotation: VOID is only a return type (or HANDLE<VOID> payload)"
        );
        assert_eq!(field(&diag, "ctx"), "w");
        assert!(diag.source().is_none());

        let diag = check_unknown_option("f", "k", &["a", "b"]);
        assert_eq!(diag.key(), KEY_DSL_CHECK_UNKNOWN_OPTION);
        assert_eq!(diag.message(), "f() unknown option 'k' (expected: a, b)");
        assert_eq!(field(&diag, "function"), "f");
        assert_eq!(field(&diag, "key"), "k");
        assert_eq!(field(&diag, "expected"), "a, b");
        assert!(diag.source().is_none());

        let inner = typing_empty_union();
        let diag = check_option_value(&inner);
        assert_eq!(diag.key(), KEY_DSL_CHECK_OPTION_VALUE);
        assert_eq!(diag.message(), "empty union: no member shapes to admit");
        assert_eq!(
            field(&diag, "reason"),
            "empty union: no member shapes to admit"
        );
        assert!(diag.source().is_none());

        let diag = typing_no_args("n");
        assert_eq!(diag.key(), KEY_DSL_TYPING_NO_ARGS);
        assert_eq!(diag.message(), "`n` takes no type arguments");
        assert_eq!(field(&diag, "type"), "n");
        assert!(diag.source().is_none());

        let diag = typing_handle_arity();
        assert_eq!(diag.key(), KEY_DSL_TYPING_HANDLE_ARITY);
        assert_eq!(
            diag.message(),
            "`HANDLE` takes exactly one bare type argument"
        );
        assert_eq!(field(&diag, "type"), "HANDLE");
        assert!(diag.source().is_none());

        let diag = typing_list_arity();
        assert_eq!(diag.key(), KEY_DSL_TYPING_LIST_ARITY);
        assert_eq!(
            diag.message(),
            "`LIST` takes exactly one bare type argument"
        );
        assert_eq!(field(&diag, "type"), "LIST");
        assert!(diag.source().is_none());

        let diag = typing_map_bare("h");
        assert_eq!(diag.key(), KEY_DSL_TYPING_MAP_BARE);
        assert_eq!(
            diag.message(),
            "`MAP` fields require `name: TYPE`; `h` takes no bare arguments"
        );
        assert_eq!(field(&diag, "head"), "h");
        assert!(diag.source().is_none());

        let diag = typing_rest_head("LIST");
        assert_eq!(diag.key(), KEY_DSL_TYPING_REST_HEAD);
        assert_eq!(
            diag.message(),
            "`...` is only allowed trailing named `MAP` record fields (`MAP<name: STRING, ...>`); `LIST` takes no `...` marker"
        );
        assert_eq!(field(&diag, "head"), "LIST");
        assert!(diag.source().is_none());

        let diag = typing_rest_no_fields();
        assert_eq!(diag.key(), KEY_DSL_TYPING_REST_NO_FIELDS);
        assert_eq!(
            diag.message(),
            "`...` needs at least one named `MAP` field (`MAP<name: STRING, ...>`); use `MAP<ANY>` for an unchecked map"
        );
        assert_eq!(field(&diag, "head"), "MAP");
        assert!(diag.source().is_none());

        let diag = typing_default_mismatch("f", "INT");
        assert_eq!(diag.key(), KEY_DSL_TYPING_DEFAULT_MISMATCH);
        assert_eq!(diag.message(), "default for field `f` does not match INT");
        assert_eq!(field(&diag, "field"), "f");
        assert_eq!(field(&diag, "expected"), "INT");
        assert!(diag.source().is_none());

        let diag = typing_empty_union();
        assert_eq!(diag.key(), KEY_DSL_TYPING_EMPTY_UNION);
        assert_eq!(diag.message(), "empty union: no member shapes to admit");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = alias_already_defined("n");
        assert_eq!(diag.key(), KEY_DSL_ALIAS_ALREADY_DEFINED);
        assert_eq!(diag.message(), "type alias `n` is already defined");
        assert_eq!(field(&diag, "name"), "n");
        assert!(diag.source().is_none());

        let diag = alias_builtin_collision("n");
        assert_eq!(diag.key(), KEY_DSL_ALIAS_BUILTIN_COLLISION);
        assert_eq!(
            diag.message(),
            "type alias `n` collides with a builtin type"
        );
        assert_eq!(field(&diag, "name"), "n");
        assert!(diag.source().is_none());

        let diag = alias_host_collision("n");
        assert_eq!(diag.key(), KEY_DSL_ALIAS_HOST_COLLISION);
        assert_eq!(
            diag.message(),
            "type alias `n` collides with registered host type `n`"
        );
        assert_eq!(field(&diag, "name"), "n");
        assert!(diag.source().is_none());

        let diag = alias_schema_collision("n");
        assert_eq!(diag.key(), KEY_DSL_ALIAS_SCHEMA_COLLISION);
        assert_eq!(
            diag.message(),
            "type alias `n` collides with registered record schema `n`"
        );
        assert_eq!(field(&diag, "name"), "n");
        assert!(diag.source().is_none());

        let diag = alias_func_collision("n");
        assert_eq!(diag.key(), KEY_DSL_ALIAS_FUNC_COLLISION);
        assert_eq!(diag.message(), "type alias `n` collides with function `n`");
        assert_eq!(field(&diag, "name"), "n");
        assert!(diag.source().is_none());

        let diag = typing_ambiguous("a", "b");
        assert_eq!(diag.key(), KEY_DSL_TYPING_AMBIGUOUS);
        assert_eq!(
            diag.message(),
            "type `a::b` is ambiguous: alias `a` imports distinct types for `b` from multiple files with overlapping guards"
        );
        assert_eq!(field(&diag, "name"), "a::b");
        assert_eq!(field(&diag, "alias"), "a");
        assert_eq!(field(&diag, "base"), "b");
        assert!(diag.source().is_none());

        let diag = typing_harvest_collision("n", "e", "t");
        assert_eq!(diag.key(), KEY_DSL_TYPING_AMBIGUOUS);
        assert_eq!(
            diag.message(),
            "type `n` is ambiguous: bare harvest `n` collides: already defined from `e`, new source `t`"
        );
        assert_eq!(field(&diag, "name"), "n");
        assert_eq!(field(&diag, "existing"), "e");
        assert_eq!(field(&diag, "target"), "t");
        assert!(diag.source().is_none());
    }

    fn reason_leaf() -> Diagnostic {
        typing_empty_union()
    }

    #[test]
    fn binder_check_head_messages_render_at_owner() {
        use std::error::Error as _;

        let diag = check_var_tag("v", reason_leaf());
        assert_eq!(diag.key(), KEY_DSL_CHECK_VAR_TAG);
        assert_eq!(
            diag.message(),
            "variable `$v`: empty union: no member shapes to admit"
        );
        assert_eq!(field(&diag, "var"), "v");
        assert_eq!(
            field(&diag, "reason"),
            "empty union: no member shapes to admit"
        );
        assert!(diag.source().is_none());

        let diag = check_func_tag("f", reason_leaf());
        assert_eq!(diag.key(), KEY_DSL_CHECK_FUNC_TAG);
        assert_eq!(
            diag.message(),
            "function `f`: empty union: no member shapes to admit"
        );
        assert_eq!(field(&diag, "function"), "f");
        assert_eq!(
            field(&diag, "reason"),
            "empty union: no member shapes to admit"
        );
        assert!(diag.source().is_none());

        let diag = check_step_wrap(3, reason_leaf());
        assert_eq!(diag.key(), KEY_DSL_CHECK_STEP_WRAP);
        assert_eq!(
            diag.message(),
            "step 3: empty union: no member shapes to admit"
        );
        assert_eq!(field(&diag, "step"), "3");
        assert_eq!(
            field(&diag, "reason"),
            "empty union: no member shapes to admit"
        );
        assert!(diag.source().is_none());

        let inner = reason_leaf();
        let diag = check_ctx_wrap("ctx", &inner);
        assert_eq!(diag.key(), KEY_DSL_CHECK_CTX_WRAP);
        assert_eq!(
            diag.message(),
            "ctx: empty union: no member shapes to admit"
        );
        assert_eq!(field(&diag, "ctx"), "ctx");
        assert_eq!(
            field(&diag, "reason"),
            "empty union: no member shapes to admit"
        );
        assert!(diag.source().is_none());

        let diag = check_exact_mismatch("c", &TypeTag::Int, &TypeTag::String);
        assert_eq!(diag.key(), KEY_DSL_CHECK_EXACT_MISMATCH);
        assert_eq!(
            diag.message(),
            "c: TypeMismatch: expected `INT`, got `STRING`"
        );
        assert_eq!(field(&diag, "ctx"), "c");
        assert_eq!(field(&diag, "expected"), "INT");
        assert_eq!(field(&diag, "actual"), "STRING");
        assert!(diag.source().is_none());

        let diag = check_cannot_unify("c", &TypeTag::Int, &TypeTag::String);
        assert_eq!(diag.key(), KEY_DSL_CHECK_CANNOT_UNIFY);
        assert_eq!(diag.message(), "c: cannot unify `INT` and `STRING`");
        assert_eq!(field(&diag, "ctx"), "c");
        assert_eq!(field(&diag, "left"), "INT");
        assert_eq!(field(&diag, "right"), "STRING");
        assert!(diag.source().is_none());

        let diag = check_undefined_var("step 1: ", "x");
        assert_eq!(diag.key(), KEY_DSL_CHECK_UNDEFINED_VAR);
        assert_eq!(diag.message(), "step 1: undefined variable `$x`");
        assert_eq!(field(&diag, "prefix"), "step 1: ");
        assert_eq!(field(&diag, "key"), "x");
        assert!(diag.source().is_none());

        let diag = check_var_not_guaranteed("x");
        assert_eq!(diag.key(), KEY_DSL_CHECK_VAR_NOT_GUARANTEED);
        assert_eq!(
            diag.message(),
            "variable `$x` is not guaranteed to be defined on all reachable paths for this step"
        );
        assert_eq!(field(&diag, "key"), "x");
        assert!(diag.source().is_none());

        let fields = vec![
            Field {
                name: "a".to_string(),
                ty: TypeTag::String,
                docs: "",
                optional: false,
                default: None,
                alias: None,
            },
            Field {
                name: "b".to_string(),
                ty: TypeTag::Int,
                docs: "",
                optional: false,
                default: None,
                alias: None,
            },
        ];
        let diag = check_unknown_field("", "p", &fields);
        assert_eq!(diag.key(), KEY_DSL_CHECK_UNKNOWN_FIELD);
        assert_eq!(diag.message(), "unknown field `p`; expected fields: a, b");
        assert_eq!(field(&diag, "prefix"), "");
        assert_eq!(field(&diag, "part"), "p");
        assert_eq!(field(&diag, "expected"), "a, b");
        assert!(diag.source().is_none());

        let diag = check_invalid_array_index("", "0");
        assert_eq!(diag.key(), KEY_DSL_CHECK_INVALID_ARRAY_INDEX);
        assert_eq!(diag.message(), "invalid array index `0`");
        assert_eq!(field(&diag, "prefix"), "");
        assert_eq!(field(&diag, "part"), "0");
        assert!(diag.source().is_none());

        let diag = check_cannot_traverse("", "k");
        assert_eq!(diag.key(), KEY_DSL_CHECK_CANNOT_TRAVERSE);
        assert_eq!(
            diag.message(),
            "cannot traverse into scalar value at key `k`"
        );
        assert_eq!(field(&diag, "prefix"), "");
        assert_eq!(field(&diag, "part"), "k");
        assert!(diag.source().is_none());

        let diag = check_duplicate_func("f", "d.ox");
        assert_eq!(diag.key(), KEY_DSL_CHECK_DUPLICATE_FUNC);
        assert_eq!(
            diag.message(),
            "duplicate function `f` from `d.ox` collides across imports"
        );
        assert_eq!(field(&diag, "key"), "f");
        assert_eq!(field(&diag, "display"), "d.ox");
        assert!(diag.source().is_none());

        let diag = check_redeclare_const(2, "c");
        assert_eq!(diag.key(), KEY_DSL_CHECK_REDECLARE_CONST);
        assert_eq!(
            diag.message(),
            "step 2: redeclaration error: `c` is a CONST binding and cannot be redeclared; CONST and LET share one namespace"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "key"), "c");
        assert!(diag.source().is_none());

        let diag = check_redeclare_let(2, "x");
        assert_eq!(diag.key(), KEY_DSL_CHECK_REDECLARE_LET);
        assert_eq!(
            diag.message(),
            "step 2: redeclaration error: `$x` already declared in this scope; use `$x` = ... to mutate"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "key"), "x");
        assert!(diag.source().is_none());

        let diag = check_undeclared_env("step 1", "script", "env:", "H");
        assert_eq!(diag.key(), KEY_DSL_CHECK_UNDECLARED_ENV);
        assert_eq!(
            diag.message(),
            "step 1 in script: uses undeclared environment variable `env:H`: declare it first with ENV or INHERIT_ENV"
        );
        assert_eq!(field(&diag, "pos"), "step 1");
        assert_eq!(field(&diag, "scope"), "script");
        assert_eq!(field(&diag, "prefix"), "env:");
        assert_eq!(field(&diag, "name"), "H");
        assert!(diag.source().is_none());

        let diag = check_empty_placeholder_var();
        assert_eq!(diag.key(), KEY_DSL_CHECK_EMPTY_PLACEHOLDER_VAR);
        assert_eq!(
            diag.message(),
            "invalid placeholder variable: empty variable reference"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());
    }

    #[test]
    fn binder_check_sigil_messages_render_at_owner() {
        use std::error::Error as _;

        let diag = check_bare_sigil("x");
        assert_eq!(diag.key(), KEY_DSL_CHECK_BARE_SIGIL);
        assert_eq!(
            diag.message(),
            "bare `x` never reads a binding here; use `$x`"
        );
        assert_eq!(field(&diag, "src"), "x");
        assert!(diag.source().is_none());

        let diag = check_undefined_script_var("k");
        assert_eq!(diag.key(), KEY_DSL_CHECK_UNDEFINED_SCRIPT_VAR);
        assert_eq!(diag.message(), "undefined script variable: `k`");
        assert_eq!(field(&diag, "key"), "k");
        assert!(diag.source().is_none());

        let diag = check_placeholder_unknown("m.f");
        assert_eq!(diag.key(), KEY_DSL_CHECK_PLACEHOLDER_UNKNOWN);
        assert_eq!(diag.message(), "unknown placeholder function `m.f`");
        assert_eq!(field(&diag, "name"), "m.f");
        assert!(diag.source().is_none());
    }

    #[test]
    fn binder_check_template_flow_messages_render_at_owner() {
        use std::error::Error as _;

        let diag = check_template_arity_exact("p", "l", "q", 2, 3);
        assert_eq!(diag.key(), KEY_DSL_CHECK_TEMPLATE_ARITY_EXACT);
        assert_eq!(diag.message(), "p in l: q() expects 2 argument(s), got 3");
        assert_eq!(field(&diag, "pos"), "p");
        assert_eq!(field(&diag, "scope"), "l");
        assert_eq!(field(&diag, "function"), "q");
        assert_eq!(field(&diag, "expected"), "2");
        assert_eq!(field(&diag, "got"), "3");
        assert!(diag.source().is_none());

        let diag = check_template_arity_range("p", "l", "q", 1, 2, 3);
        assert_eq!(diag.key(), KEY_DSL_CHECK_TEMPLATE_ARITY_RANGE);
        assert_eq!(
            diag.message(),
            "p in l: q() expects 1 to 2 argument(s), got 3"
        );
        assert_eq!(field(&diag, "pos"), "p");
        assert_eq!(field(&diag, "scope"), "l");
        assert_eq!(field(&diag, "function"), "q");
        assert_eq!(field(&diag, "min"), "1");
        assert_eq!(field(&diag, "max"), "2");
        assert_eq!(field(&diag, "got"), "3");
        assert!(diag.source().is_none());

        let diag = check_template_arg_allowed("p", "l", "q", "pm", &["a", "b"], "c");
        assert_eq!(diag.key(), KEY_DSL_CHECK_TEMPLATE_ARG_ALLOWED);
        assert_eq!(
            diag.message(),
            "p in l: q() argument `$pm` must be one of: a, b, got \"c\""
        );
        assert_eq!(field(&diag, "pos"), "p");
        assert_eq!(field(&diag, "scope"), "l");
        assert_eq!(field(&diag, "function"), "q");
        assert_eq!(field(&diag, "param"), "pm");
        assert_eq!(field(&diag, "allowed"), "a, b");
        assert_eq!(field(&diag, "got"), "c");
        assert!(diag.source().is_none());

        let diag = check_template_arg_depth();
        assert_eq!(diag.key(), KEY_DSL_CHECK_TEMPLATE_ARG_DEPTH);
        assert_eq!(
            diag.message(),
            "placeholder call argument nests too deep (limit 16)"
        );
        assert_eq!(field(&diag, "max"), "16");
        assert!(diag.source().is_none());

        let diag = check_empty_placeholder_arg();
        assert_eq!(diag.key(), KEY_DSL_CHECK_EMPTY_PLACEHOLDER_ARG);
        assert_eq!(
            diag.message(),
            "invalid placeholder call argument: empty variable reference"
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = check_run_list_in_shell();
        assert_eq!(diag.key(), KEY_DSL_CHECK_RUN_LIST_IN_SHELL);
        assert_eq!(
            diag.message(),
            "cannot expand LIST value in shell-form RUN: joining elements with spaces loses word boundaries and exposes shell metacharacters. Use RUN [\"cmd\", $list, ...] for direct argv, LIST_APPEND to extend the list, or STD::SHELL_JOIN_ARGS($list) to build shell text explicitly."
        );
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = check_depth_function("f");
        assert_eq!(diag.key(), KEY_DSL_CHECK_DEPTH_FUNCTION);
        assert_eq!(
            diag.message(),
            "static analysis depth exceeded in function `f`"
        );
        assert_eq!(field(&diag, "function"), "f");
        assert!(diag.source().is_none());

        let diag = check_depth_scope("s");
        assert_eq!(diag.key(), KEY_DSL_CHECK_DEPTH_SCOPE);
        assert_eq!(diag.message(), "static analysis depth exceeded in `s`");
        assert_eq!(field(&diag, "scope"), "s");
        assert!(diag.source().is_none());

        let diag = check_invalid_placeholder_arg("s");
        assert_eq!(diag.key(), KEY_DSL_CHECK_INVALID_PLACEHOLDER_ARG);
        assert_eq!(diag.message(), "invalid placeholder call argument `s`");
        assert_eq!(field(&diag, "src"), "s");
        assert!(diag.source().is_none());

        let diag = check_invalid_map_entry("e");
        assert_eq!(diag.key(), KEY_DSL_CHECK_INVALID_MAP_ENTRY);
        assert_eq!(
            diag.message(),
            "invalid map literal entry `e`: use key: value"
        );
        assert_eq!(field(&diag, "entry"), "e");
        assert!(diag.source().is_none());

        let diag = check_duplicate_map_key("k");
        assert_eq!(diag.key(), KEY_DSL_CHECK_DUPLICATE_MAP_KEY);
        assert_eq!(diag.message(), "duplicate key `k` in map literal");
        assert_eq!(field(&diag, "key"), "k");
        assert!(diag.source().is_none());

        let diag = check_void_block_bind(2, "v");
        assert_eq!(diag.key(), KEY_DSL_CHECK_VOID_BLOCK_BIND);
        assert_eq!(
            diag.message(),
            "step 2: VOID block has no value to bind to `$v`"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "var"), "v");
        assert!(diag.source().is_none());

        let diag = check_capture_mismatch(2, "LET", "v", &TypeTag::Int, &TypeTag::String);
        assert_eq!(diag.key(), KEY_DSL_CHECK_CAPTURE_MISMATCH);
        assert_eq!(
            diag.message(),
            "step 2: LET `$v` captures INT but declares STRING"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "command"), "LET");
        assert_eq!(field(&diag, "var"), "v");
        assert_eq!(field(&diag, "yield"), "INT");
        assert_eq!(field(&diag, "declares"), "STRING");
        assert!(diag.source().is_none());

        let diag = check_await_not_handle(2, "t", &TypeTag::Int);
        assert_eq!(diag.key(), KEY_DSL_CHECK_AWAIT_NOT_HANDLE);
        assert_eq!(diag.message(), "step 2: AWAIT `$t` is INT, not HANDLE");
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "task"), "t");
        assert_eq!(field(&diag, "actual"), "INT");
        assert!(diag.source().is_none());

        let diag = check_await_void_payload(2, "t", "o");
        assert_eq!(diag.key(), KEY_DSL_CHECK_AWAIT_VOID_PAYLOAD);
        assert_eq!(
            diag.message(),
            "step 2: AWAIT `$t` is HANDLE<VOID>: no value to bind to `$o`; use bare AWAIT for join"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "task"), "t");
        assert_eq!(field(&diag, "var"), "o");
        assert!(diag.source().is_none());

        let diag = check_await_yield_mismatch(2, "t", &TypeTag::Int, "o", &TypeTag::String);
        assert_eq!(diag.key(), KEY_DSL_CHECK_AWAIT_YIELD_MISMATCH);
        assert_eq!(
            diag.message(),
            "step 2: AWAIT `$t` yields INT but `$o` declares STRING"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "task"), "t");
        assert_eq!(field(&diag, "yield"), "INT");
        assert_eq!(field(&diag, "var"), "o");
        assert_eq!(field(&diag, "declares"), "STRING");
        assert!(diag.source().is_none());

        let diag = check_async_not_handle(2, "v", &TypeTag::Int);
        assert_eq!(diag.key(), KEY_DSL_CHECK_ASYNC_NOT_HANDLE);
        assert_eq!(
            diag.message(),
            "step 2: ASYNC `$v` declares INT, not HANDLE; every ASYNC position is HANDLE-headed"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "var"), "v");
        assert_eq!(field(&diag, "declares"), "INT");
        assert!(diag.source().is_none());

        let diag = check_async_bare_return(2, "v", &TypeTag::Int);
        assert_eq!(diag.key(), KEY_DSL_CHECK_ASYNC_BARE_RETURN);
        assert_eq!(
            diag.message(),
            "step 2: ASYNC `$v` declares INT but task has a bare RETURN; bare RETURN is only a void exit"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "var"), "v");
        assert_eq!(field(&diag, "declares"), "INT");
        assert!(diag.source().is_none());

        let diag = check_async_no_return(2, "v", &TypeTag::Int);
        assert_eq!(diag.key(), KEY_DSL_CHECK_ASYNC_NO_RETURN);
        assert_eq!(
            diag.message(),
            "step 2: ASYNC `$v` declares INT but task has no value RETURN"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "var"), "v");
        assert_eq!(field(&diag, "declares"), "INT");
        assert!(diag.source().is_none());

        let diag = check_return_outside(2);
        assert_eq!(diag.key(), KEY_DSL_CHECK_RETURN_OUTSIDE);
        assert_eq!(
            diag.message(),
            "step 2: RETURN outside function, ASYNC task, or LET block"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert!(diag.source().is_none());

        let diag = check_return_crosses_async(2);
        assert_eq!(diag.key(), KEY_DSL_CHECK_RETURN_CROSSES_ASYNC);
        assert_eq!(diag.message(), "step 2: RETURN cannot cross ASYNC boundary");
        assert_eq!(field(&diag, "step"), "2");
        assert!(diag.source().is_none());

        let diag = check_undeclared_set(2, "k");
        assert_eq!(diag.key(), KEY_DSL_CHECK_UNDECLARED_SET);
        assert_eq!(
            diag.message(),
            "step 2: undeclared variable `$k`: declare it first with LET `$k`: TYPE = ..."
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "key"), "k");
        assert!(diag.source().is_none());

        let diag = check_mutate_const(2, "k");
        assert_eq!(diag.key(), KEY_DSL_CHECK_MUTATE_CONST);
        assert_eq!(
            diag.message(),
            "step 2: cannot mutate CONST `k`: CONST bindings are deeply immutable"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "key"), "k");
        assert!(diag.source().is_none());

        let diag = check_isolated_allowlist(2);
        assert_eq!(diag.key(), KEY_DSL_CHECK_ISOLATED_ALLOWLIST);
        assert_eq!(
            diag.message(),
            "step 2: isolated allowlist outside ISOLATED"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert!(diag.source().is_none());

        let diag = check_remote_unknown_var("t", "k");
        assert_eq!(diag.key(), KEY_DSL_CHECK_REMOTE_UNKNOWN_VAR);
        assert_eq!(diag.message(), "REMOTE `t` uses unknown variable `$k`");
        assert_eq!(field(&diag, "target"), "t");
        assert_eq!(field(&diag, "key"), "k");
        assert!(diag.source().is_none());

        let diag = check_remote_undeclared_env("p", "l", "t", "H");
        assert_eq!(diag.key(), KEY_DSL_CHECK_REMOTE_UNDECLARED_ENV);
        assert_eq!(
            diag.message(),
            "p in l: REMOTE `t` ships undeclared environment variable `env:H`: declare it first with ENV or INHERIT_ENV"
        );
        assert_eq!(field(&diag, "pos"), "p");
        assert_eq!(field(&diag, "scope"), "l");
        assert_eq!(field(&diag, "target"), "t");
        assert_eq!(field(&diag, "name"), "H");
        assert!(diag.source().is_none());

        let diag = check_list_not_list(2, "l", &TypeTag::Int);
        assert_eq!(diag.key(), KEY_DSL_CHECK_LIST_NOT_LIST);
        assert_eq!(
            diag.message(),
            "step 2: LIST_APPEND `$l`: variable is INT, not LIST"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "list"), "l");
        assert_eq!(field(&diag, "actual"), "INT");
        assert!(diag.source().is_none());

        let diag = check_list_void_push(2, "l");
        assert_eq!(diag.key(), KEY_DSL_CHECK_LIST_VOID_PUSH);
        assert_eq!(
            diag.message(),
            "step 2: LIST_APPEND `$l`: VOID has no value to push"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "list"), "l");
        assert!(diag.source().is_none());

        let diag = check_pipe_mismatch(2, "INT");
        assert_eq!(diag.key(), KEY_DSL_CHECK_PIPE_MISMATCH);
        assert_eq!(
            diag.message(),
            "step 2: TypeMismatch: expected `PIPE`, got `INT`"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "actual"), "INT");
        assert!(diag.source().is_none());

        let diag = check_missing_field("c", "f");
        assert_eq!(diag.key(), KEY_DSL_CHECK_MISSING_FIELD);
        assert_eq!(diag.message(), "c: missing field `f`");
        assert_eq!(field(&diag, "ctx"), "c");
        assert_eq!(field(&diag, "field"), "f");
        assert!(diag.source().is_none());

        let diag = check_record_unknown_field("c", "f");
        assert_eq!(diag.key(), KEY_DSL_CHECK_RECORD_UNKNOWN_FIELD);
        assert_eq!(diag.message(), "c: unknown field `f`");
        assert_eq!(field(&diag, "ctx"), "c");
        assert_eq!(field(&diag, "field"), "f");
        assert!(diag.source().is_none());

        let diag = check_break_outside_switch(2);
        assert_eq!(diag.key(), KEY_DSL_CHECK_BREAK_OUTSIDE_SWITCH);
        assert_eq!(diag.message(), "step 2: BREAK outside loop or SWITCH");
        assert_eq!(field(&diag, "step"), "2");
        assert!(diag.source().is_none());

        let diag = check_flow_outside_loop(2, "BREAK");
        assert_eq!(diag.key(), KEY_DSL_CHECK_FLOW_OUTSIDE_LOOP);
        assert_eq!(diag.message(), "step 2: BREAK outside loop");
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "flow"), "BREAK");
        assert!(diag.source().is_none());

        let diag = check_flow_crosses_func(2, "BREAK", "f");
        assert_eq!(diag.key(), KEY_DSL_CHECK_FLOW_CROSSES_FUNC);
        assert_eq!(
            diag.message(),
            "step 2: BREAK cannot cross function boundary (in f())"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "flow"), "BREAK");
        assert_eq!(field(&diag, "function"), "f");
        assert!(diag.source().is_none());

        let diag = check_flow_crosses_block(2, "BREAK");
        assert_eq!(diag.key(), KEY_DSL_CHECK_FLOW_CROSSES_BLOCK);
        assert_eq!(diag.message(), "step 2: BREAK cannot cross block boundary");
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "flow"), "BREAK");
        assert!(diag.source().is_none());
    }

    #[test]
    fn binder_check_func_call_messages_render_at_owner() {
        use std::error::Error as _;

        let diag = check_flow_crosses_async(2, "BREAK");
        assert_eq!(diag.key(), KEY_DSL_CHECK_FLOW_CROSSES_ASYNC);
        assert_eq!(diag.message(), "step 2: BREAK cannot cross ASYNC boundary");
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "flow"), "BREAK");
        assert!(diag.source().is_none());

        let diag = check_arg_void("c");
        assert_eq!(diag.key(), KEY_DSL_CHECK_ARG_VOID);
        assert_eq!(diag.message(), "c: VOID has no value to pass");
        assert_eq!(field(&diag, "ctx"), "c");
        assert!(diag.source().is_none());

        let diag = check_any_into_concrete("c", &TypeTag::Int);
        assert_eq!(diag.key(), KEY_DSL_CHECK_ANY_INTO_CONCRETE);
        assert_eq!(
            diag.message(),
            "c: untyped ANY value flows into `INT` parameter; bind through LET `$x`: `INT` first"
        );
        assert_eq!(field(&diag, "ctx"), "c");
        assert_eq!(field(&diag, "expected"), "INT");
        assert!(diag.source().is_none());

        let diag = check_async_decl_not_handle("f", &TypeTag::Int);
        assert_eq!(diag.key(), KEY_DSL_CHECK_ASYNC_DECL_NOT_HANDLE);
        assert_eq!(
            diag.message(),
            "function `f` declares INT, but ASYNC FUNC must declare HANDLE or HANDLE<T>"
        );
        assert_eq!(field(&diag, "function"), "f");
        assert_eq!(field(&diag, "declares"), "INT");
        assert!(diag.source().is_none());

        let diag = check_func_fallthrough("f", &TypeTag::Int);
        assert_eq!(diag.key(), KEY_DSL_CHECK_FUNC_FALLTHROUGH);
        assert_eq!(
            diag.message(),
            "function `f` declares INT but may fall through with no RETURN on some path"
        );
        assert_eq!(field(&diag, "function"), "f");
        assert_eq!(field(&diag, "declares"), "INT");
        assert!(diag.source().is_none());

        let diag = check_func_no_return("f", &TypeTag::Int);
        assert_eq!(diag.key(), KEY_DSL_CHECK_FUNC_NO_RETURN);
        assert_eq!(
            diag.message(),
            "function `f` declares INT but has no RETURN on any path"
        );
        assert_eq!(field(&diag, "function"), "f");
        assert_eq!(field(&diag, "declares"), "INT");
        assert!(diag.source().is_none());

        let diag = check_func_bare_return("f", &TypeTag::Int);
        assert_eq!(diag.key(), KEY_DSL_CHECK_FUNC_BARE_RETURN);
        assert_eq!(
            diag.message(),
            "function `f` declares INT but has a bare RETURN on some path; bare RETURN is only a void exit"
        );
        assert_eq!(field(&diag, "function"), "f");
        assert_eq!(field(&diag, "declares"), "INT");
        assert!(diag.source().is_none());

        let diag = check_func_no_value_return("f", &TypeTag::Int);
        assert_eq!(diag.key(), KEY_DSL_CHECK_FUNC_NO_VALUE_RETURN);
        assert_eq!(
            diag.message(),
            "function `f` declares INT but has no value RETURN on any path"
        );
        assert_eq!(field(&diag, "function"), "f");
        assert_eq!(field(&diag, "declares"), "INT");
        assert!(diag.source().is_none());

        let diag = check_unknown_function("f", " (did you mean g?)");
        assert_eq!(diag.key(), KEY_DSL_CHECK_UNKNOWN_FUNCTION);
        assert_eq!(diag.message(), "unknown function `f` (did you mean g?)");
        assert_eq!(field(&diag, "name"), "f");
        assert_eq!(field(&diag, "hint"), " (did you mean g?)");
        assert!(diag.source().is_none());

        let diag = check_const_no_alias_at("p", "m.c", "a");
        assert_eq!(diag.key(), KEY_DSL_CHECK_CONST_NO_ALIAS_AT);
        assert_eq!(
            diag.message(),
            "p: unknown CONST `m.c`: no import alias `a` exports that name"
        );
        assert_eq!(field(&diag, "pos"), "p");
        assert_eq!(field(&diag, "name"), "m.c");
        assert_eq!(field(&diag, "alias"), "a");
        assert!(diag.source().is_none());

        let diag = check_const_is_let_at("p", "m.c");
        assert_eq!(diag.key(), KEY_DSL_CHECK_CONST_IS_LET_AT);
        assert_eq!(
            diag.message(),
            "p: `m.c` is a LET binding and cannot be exported: only CONST bindings cross the module boundary"
        );
        assert_eq!(field(&diag, "pos"), "p");
        assert_eq!(field(&diag, "name"), "m.c");
        assert!(diag.source().is_none());

        let diag = check_const_hinted_at("p", "m.c", "did you mean m.d?");
        assert_eq!(diag.key(), KEY_DSL_CHECK_CONST_HINTED_AT);
        assert_eq!(diag.message(), "p: unknown CONST `m.c`: did you mean m.d?");
        assert_eq!(field(&diag, "pos"), "p");
        assert_eq!(field(&diag, "name"), "m.c");
        assert_eq!(field(&diag, "hint"), "did you mean m.d?");
        assert!(diag.source().is_none());

        let diag = check_call_arity_exact(2, "f", 1, 2);
        assert_eq!(diag.key(), KEY_DSL_CHECK_CALL_ARITY_EXACT);
        assert_eq!(diag.message(), "step 2: f() expects 1 argument(s), got 2");
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "function"), "f");
        assert_eq!(field(&diag, "expected"), "1");
        assert_eq!(field(&diag, "got"), "2");
        assert!(diag.source().is_none());

        let diag = check_call_arity_range(2, "f", 1, 3, 4);
        assert_eq!(diag.key(), KEY_DSL_CHECK_CALL_ARITY_RANGE);
        assert_eq!(
            diag.message(),
            "step 2: f() expects 1 to 3 argument(s), got 4"
        );
        assert_eq!(field(&diag, "step"), "2");
        assert_eq!(field(&diag, "function"), "f");
        assert_eq!(field(&diag, "min"), "1");
        assert_eq!(field(&diag, "max"), "3");
        assert_eq!(field(&diag, "got"), "4");
        assert!(diag.source().is_none());

        let diag = check_apply_arity_exact("", "f", 1, 2);
        assert_eq!(diag.key(), KEY_DSL_CHECK_APPLY_ARITY_EXACT);
        assert_eq!(diag.message(), "f() expects 1 argument(s), got 2");
        assert_eq!(field(&diag, "prefix"), "");
        assert_eq!(field(&diag, "function"), "f");
        assert_eq!(field(&diag, "expected"), "1");
        assert_eq!(field(&diag, "got"), "2");
        assert!(diag.source().is_none());

        let diag = check_apply_arity_range("step 1: ", "f", 1, 3, 4);
        assert_eq!(diag.key(), KEY_DSL_CHECK_APPLY_ARITY_RANGE);
        assert_eq!(
            diag.message(),
            "step 1: f() expects 1 to 3 argument(s), got 4"
        );
        assert_eq!(field(&diag, "prefix"), "step 1: ");
        assert_eq!(field(&diag, "function"), "f");
        assert_eq!(field(&diag, "min"), "1");
        assert_eq!(field(&diag, "max"), "3");
        assert_eq!(field(&diag, "got"), "4");
        assert!(diag.source().is_none());

        let diag = check_call_arg_allowed("pat", &["a", "b"], "c");
        assert_eq!(diag.key(), KEY_DSL_CHECK_CALL_ARG_ALLOWED);
        assert_eq!(diag.message(), "pat must be one of: a, b, got \"c\"");
        assert_eq!(field(&diag, "ctx"), "pat");
        assert_eq!(field(&diag, "allowed"), "a, b");
        assert_eq!(field(&diag, "got"), "c");
        assert!(diag.source().is_none());

        let diag = check_void_in_arithmetic("");
        assert_eq!(diag.key(), KEY_DSL_CHECK_VOID_IN_ARITHMETIC);
        assert_eq!(diag.message(), "VOID has no value in arithmetic");
        assert_eq!(field(&diag, "prefix"), "");
        assert!(diag.source().is_none());

        let diag = check_arithmetic_type("step 1: ");
        assert_eq!(diag.key(), KEY_DSL_CHECK_ARITHMETIC_TYPE);
        assert_eq!(
            diag.message(),
            "step 1: Type Error: arithmetic requires Int or Float"
        );
        assert_eq!(field(&diag, "prefix"), "step 1: ");
        assert!(diag.source().is_none());

        let diag = check_mod_type("step 1: ");
        assert_eq!(diag.key(), KEY_DSL_CHECK_MOD_TYPE);
        assert_eq!(diag.message(), "step 1: Type Error: modulo requires Int");
        assert_eq!(field(&diag, "prefix"), "step 1: ");
        assert!(diag.source().is_none());

        let diag = check_void_to_negate("");
        assert_eq!(diag.key(), KEY_DSL_CHECK_VOID_TO_NEGATE);
        assert_eq!(diag.message(), "VOID has no value to negate");
        assert_eq!(field(&diag, "prefix"), "");
        assert!(diag.source().is_none());

        let diag = check_negate_type("", "STRING");
        assert_eq!(diag.key(), KEY_DSL_CHECK_NEGATE_TYPE);
        assert_eq!(
            diag.message(),
            "Type Error: unary '-' requires Int or Float, got STRING"
        );
        assert_eq!(field(&diag, "prefix"), "");
        assert_eq!(field(&diag, "actual"), "STRING");
        assert!(diag.source().is_none());

        let diag = check_not_truthy("step 1: ", "PIPE");
        assert_eq!(diag.key(), KEY_DSL_CHECK_NOT_TYPE);
        assert_eq!(
            diag.message(),
            "step 1: Type Error: unary '!' requires a truthy value, got PIPE"
        );
        assert_eq!(field(&diag, "prefix"), "step 1: ");
        assert_eq!(field(&diag, "actual"), "PIPE");
        assert!(diag.source().is_none());

        let diag = check_void_to_not("");
        assert_eq!(diag.key(), KEY_DSL_CHECK_VOID_TO_NOT);
        assert_eq!(diag.message(), "VOID has no value to negate");
        assert_eq!(field(&diag, "prefix"), "");
        assert!(diag.source().is_none());

        let diag = check_condition_truthy("step 1: ", "PIPE");
        assert_eq!(diag.key(), KEY_DSL_CHECK_CONDITION_TYPE);
        assert_eq!(
            diag.message(),
            "step 1: Type Error: condition requires a truthy value, got PIPE"
        );
        assert_eq!(field(&diag, "prefix"), "step 1: ");
        assert_eq!(field(&diag, "actual"), "PIPE");
        assert!(diag.source().is_none());

        let diag = check_void_to_condition("");
        assert_eq!(diag.key(), KEY_DSL_CHECK_VOID_TO_CONDITION);
        assert_eq!(diag.message(), "VOID has no value in a condition");
        assert_eq!(field(&diag, "prefix"), "");
        assert!(diag.source().is_none());

        let diag = check_void_to_compare("step 1: ");
        assert_eq!(diag.key(), KEY_DSL_CHECK_VOID_TO_COMPARE);
        assert_eq!(diag.message(), "step 1: VOID has no value to compare");
        assert_eq!(field(&diag, "prefix"), "step 1: ");
        assert!(diag.source().is_none());

        let diag = check_ordering_type("");
        assert_eq!(diag.key(), KEY_DSL_CHECK_ORDERING_TYPE);
        assert_eq!(
            diag.message(),
            "Type Error: ordering comparison requires Int or Float"
        );
        assert_eq!(field(&diag, "prefix"), "");
        assert!(diag.source().is_none());

        let diag = check_rpn_underflow();
        assert_eq!(diag.key(), KEY_DSL_CHECK_RPN_UNDERFLOW);
        assert_eq!(diag.message(), "internal error: RPN stack underflow");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());

        let diag = check_rpn_leftover(2);
        assert_eq!(diag.key(), KEY_DSL_CHECK_RPN_LEFTOVER);
        assert_eq!(diag.message(), "internal error: RPN stack left 2 values");
        assert_eq!(field(&diag, "count"), "2");
        assert!(diag.source().is_none());

        let diag = check_block_fallthrough("p");
        assert_eq!(diag.key(), KEY_DSL_CHECK_BLOCK_FALLTHROUGH);
        assert_eq!(
            diag.message(),
            "p: block may fall through with no RETURN on some path"
        );
        assert_eq!(field(&diag, "pos"), "p");
        assert!(diag.source().is_none());

        let diag = check_void_no_value();
        assert_eq!(diag.key(), KEY_DSL_CHECK_VOID_NO_VALUE);
        assert_eq!(diag.message(), "VOID has no value to pass");
        assert!(diag.fields().is_empty());
        assert!(diag.source().is_none());
    }

    #[test]
    fn binder_check_func_import_messages_render_at_owner() {
        use std::error::Error as _;

        let diag = func_param_values_without_type("p", "f");
        assert_eq!(diag.key(), KEY_DSL_FUNC_PARAM_VALUES_WITHOUT_TYPE);
        assert_eq!(
            diag.message(),
            "param 'p' of 'f' declares values without a type"
        );
        assert_eq!(field(&diag, "function"), "f");
        assert_eq!(field(&diag, "param"), "p");
        assert!(diag.source().is_none());

        let diag = func_optional_before_required("p", "f");
        assert_eq!(diag.key(), KEY_DSL_FUNC_OPTIONAL_BEFORE_REQUIRED);
        assert_eq!(
            diag.message(),
            "param 'p' of 'f' is optional before a required param"
        );
        assert_eq!(field(&diag, "function"), "f");
        assert_eq!(field(&diag, "param"), "p");
        assert!(diag.source().is_none());

        let diag = func_optional_without_map("p", "f");
        assert_eq!(diag.key(), KEY_DSL_FUNC_OPTIONAL_WITHOUT_MAP);
        assert_eq!(
            diag.message(),
            "param 'p' of 'f' is optional without an omittable (MAP or NULL) type"
        );
        assert_eq!(field(&diag, "function"), "f");
        assert_eq!(field(&diag, "param"), "p");
        assert!(diag.source().is_none());

        let diag = import_not_in_closure("x.ox");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_NOT_IN_CLOSURE);
        assert_eq!(
            diag.message(),
            "IMPORT `x.ox` cannot be read: not in the import closure"
        );
        assert_eq!(field(&diag, "path"), "x.ox");
        assert!(diag.source().is_none());

        let diag = import_export_type_mismatch("x.ox", "T");
        assert_eq!(diag.key(), KEY_DSL_IMPORT_EXPORT_TYPE_MISMATCH);
        assert_eq!(
            diag.message(),
            "IMPORT `x.ox` EXPORT TYPE `T` does not match any top-level TYPE in that file"
        );
        assert_eq!(field(&diag, "path"), "x.ox");
        assert_eq!(field(&diag, "name"), "T");
        assert!(diag.source().is_none());
    }

    #[test]
    fn binder_func_source_chains_render_at_owner() {
        use std::error::Error as _;

        let inner = map_duplicate_field("f");
        let diag = func_param_type("F", inner);
        assert_eq!(diag.key(), KEY_DSL_FUNC_PARAM_TYPE);
        assert_eq!(diag.message(), "function `F`");
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(
            field(&diag, "reason"),
            "duplicate field `f` in `MAP` spelling"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_MAP_DUPLICATE_FIELD);

        let inner = map_duplicate_field("f");
        let diag = func_optional_param("F", "p", inner);
        assert_eq!(diag.key(), KEY_DSL_FUNC_OPTIONAL_PARAM);
        assert_eq!(diag.message(), "function `F` optional param `$p`");
        assert_eq!(field(&diag, "function"), "F");
        assert_eq!(field(&diag, "param"), "p");
        assert_eq!(
            field(&diag, "reason"),
            "duplicate field `f` in `MAP` spelling"
        );
        let source = diag
            .source()
            .expect("chained inner diagnostic")
            .downcast_ref::<Diagnostic>()
            .expect("source keeps its diagnostic type");
        assert_eq!(source.key(), KEY_DSL_MAP_DUPLICATE_FIELD);
    }
}
