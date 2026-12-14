//! Binder diagnostics for the compile-time binder: map,
//! alias, and typing diagnostics plus the static option guards.
//!
//! One constructor per failure shape. Stable keys, structured
//! fields, and whole-sentence templates. Call sites pass decoded
//! values, never `format!` strings; joining and quoting live here.
use oxdock_diagnostics::{Diagnostic, flatten_chain};
use oxdock_parser::Spelled;
use oxdock_types::{
    ANY_TYPE_NAME, HANDLE_TYPE_NAME, KEYWORD_TYPE, LIST_TYPE_NAME, MAP_TYPE_NAME, VOID_TYPE_NAME,
};
/// Structured field keys used by the constructors below.
const FIELD_ALIAS: &str = "alias";
const FIELD_ALIASES: &str = "aliases";
const FIELD_BASE: &str = "base";
const FIELD_CHAIN: &str = "chain";
const FIELD_CTX: &str = "ctx";
const FIELD_EXISTING: &str = "existing";
const FIELD_EXPECTED: &str = "expected";
const FIELD_FIELD: &str = "field";
const FIELD_FUNCTION: &str = "function";
const FIELD_HEAD: &str = "head";
const FIELD_KEY: &str = "key";
const FIELD_MAX: &str = "max";
const FIELD_NAME: &str = "name";
const FIELD_OWNER: &str = "owner";
const FIELD_REASON: &str = "reason";
const FIELD_SCHEMAS: &str = "schemas";
const FIELD_SPELLING: &str = "spelling";
const FIELD_TARGET: &str = "target";
const FIELD_TYPE: &str = "type";
const FIELD_TYPES: &str = "types";
pub const KEY_DSL_MAP_DUPLICATE_FIELD: &str = "dsl.map.duplicate_field";

/// Duplicate field name inside one MAP spelling.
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
        ];
        keys.sort_unstable();
        let before = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), before, "every owned key is distinct");
        assert_eq!(keys.len(), 25, "all twenty-five owned keys are listed");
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
}
