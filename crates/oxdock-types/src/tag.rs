//! Static type tags for function metadata and variable bindings.
//!
//! The DSL surface stays text (`LET $x: MAP`, `FUNC_DESCRIBE`), but everything
//! the engine reasons about is a [`TypeTag`]: builtins are enum variants
//! a typo cannot spell, host handles carry their descriptor, and shaped
//! maps carry their field table. Strings survive only at display and
//! parse boundaries through [`TypeTag::name`] and [`TypeTag::builtin`].

use oxdock_diagnostics::DiagnosticResult;

use std::sync::Arc;

use crate::diagnostics as dsl_diag;
use crate::{TypeDescriptor, Value, constants::VAR_SIGIL};

/// Maximum generic nesting for one spelling: syntactic `<` levels
/// and alias hops share this budget at resolution, so neither deep
/// nesting nor long alias chains can wedge the pass. Parser-bounded
/// scripts never approach it; exceeding it bails naming the shape.
pub const MAX_GENERIC_DEPTH: usize = 8;

/// Build a union tag from member variant idents: the spelling
/// derives from the members' own names at construction, so no
/// hand-written string can drift from the set it names. Unknown
/// idents fail at the `TypeTag::` path, so misspelled members never
/// compile. Empty sets are unrepresentable (one or more idents).
/// Runtime-built (shared `Arc` payloads, freed with the last
/// owner): not for `const` or `static` initializers.
#[macro_export]
macro_rules! union_tag {
    ($($member:ident),+ $(,)?) => {
        $crate::TypeTag::union(vec![$($crate::TypeTag::$member),+])
    };
}

/// One named field of a [`TypeTag::Record`] schema.
#[derive(Debug, Clone)]
pub struct Field {
    /// Field key as it appears in the value map. Owned: schema names
    /// arrive from runtime spellings, so interning them would leak
    /// per distinct spelling.
    pub name: String,
    /// Expected type of the field value. Nests freely.
    pub ty: TypeTag,
    /// What the field carries. Hand-registered schemas document every
    /// field; fields synthesized from inline spellings carry none.
    pub docs: &'static str,
    /// Optional fields (`MAP<permit?: PERMIT>`) may be absent: missing
    /// optional keys pass, missing required keys fail. Extra keys fail
    /// unless the record carries the trailing `...` marker
    /// (`MAP<name: STRING, ...>`), which permits them unchecked. A
    /// default (`MAP<retries: INT = 2>`) fills when absent: defaults
    /// satisfy every binding check, and readers never observe the hole.
    pub optional: bool,
    /// Fill value for absent fields (`None` when the shape carries
    /// none). Materialized where the alias resolves and checked
    /// against the field type there, so ill-typed defaults fail
    /// naming the declaration.
    pub default: Option<Value>,
    /// Alternate CLI spelling (`MAP<h: BOOL ALIAS help>`): accepted on
    /// the command line, canonical key stays `name` in the parsed map.
    /// `None` for ordinary fields and every hand-registered schema.
    pub alias: Option<String>,
}

/// A declarative type for function params, returns, and bindings.
///
/// Builtins are variants, so exhaustiveness is compiler-checked wherever
/// tags are matched. [`TypeTag::Custom`] carries a host descriptor for
/// opaque handles. [`TypeTag::ListOf`], [`TypeTag::Record`],
/// [`TypeTag::MapOf`], [`TypeTag::Union`], and
/// [`TypeTag::LiteralUnion`] share their payloads
/// through [`Arc`]: cheap clones, no leaks, freed
/// when the last owner drops. Bare `List` and `Map`
/// are runtime words only, never declaration spellings. Unknown
/// lists declare `LIST<ANY>`; unknown maps declare [`TypeTag::MapOf`]
/// with [`TypeTag::Any`] values (`MAP<ANY>`).
#[derive(Clone)]
pub enum TypeTag {
    String,
    Int,
    Float,
    Bool,
    Null,
    List,
    Map,
    Pipe,
    Handle,
    HandleOf(Arc<TypeTag>),
    Void,
    Duration,
    Path,
    Semaphore,
    Permit,
    /// Every word: for parameters that accept anything by design
    /// (coercion inputs, generic carriers). Boundary and coercion
    /// both accept unconditionally, so the tag never lies.
    Any,
    Custom(&'static TypeDescriptor),
    ListOf(Arc<TypeTag>),
    /// Pinned field table plus the extra-key rule: `false` is a closed
    /// record (unknown keys fail), `true` is an open record spelled
    /// with a trailing `...` (`MAP<name: STRING, ...>`), where extra
    /// keys pass unchecked. The flag is part of the shape: closed and
    /// open records with identical fields are different tags.
    Record(Arc<[Field]>, bool),
    MapOf(Arc<TypeTag>),
    /// Admission set over existing words (`STRING|PIPE`): values stay
    /// whatever words the members name, so no word reader changes.
    /// The spelling is computed once at construction from the
    /// members and shared; `name()` borrows it with no allocation.
    /// Members are flat, deduplicated, and order-free by
    /// construction, and every comparison is subset-based, so member
    /// order never matters.
    Union(Arc<str>, Arc<[TypeTag]>),
    /// Closed string set (`"full" | "prose"`): admission is exact
    /// membership in the literal set, and admitted values stay plain
    /// `STRING` words, so no word reader changes. The spelling is
    /// computed once at construction from the quoted members and
    /// shared, like [`TypeTag::Union`]. Construction deduplicates
    /// members (first-seen order) and every comparison is
    /// subset-based, so member order never matters.
    LiteralUnion(Arc<str>, Arc<[String]>),
}

/// The `ANY` word for rendered tags: one shared instance so generic
/// spellings like `MAP<ANY>` never mint competing statics.
pub const ANY_TAG: TypeTag = TypeTag::Any;

/// The `MAP` word for `TypeTag::ListOf` metadata: one shared instance
/// so generated registrations never mint competing statics.
pub const MAP_TAG: TypeTag = TypeTag::Map;

/// The `LIST` word for `TypeTag` metadata, matching `MAP_TAG`.
pub const LIST_TAG: TypeTag = TypeTag::List;

/// The canonical source spelling of the handle word: declaration
/// sites compare against this instead of a literal, so the spelling
/// lives once beside the tag it names.
pub const HANDLE_TYPE_NAME: &str = "HANDLE";

/// The canonical source spelling of the list word, matching
/// [`HANDLE_TYPE_NAME`]: generic heads compare against this.
pub const LIST_TYPE_NAME: &str = "LIST";

/// The canonical source spelling of the map word, matching
/// [`HANDLE_TYPE_NAME`].
pub const MAP_TYPE_NAME: &str = "MAP";

/// The canonical source spelling of the any word, matching
/// [`HANDLE_TYPE_NAME`].
pub const ANY_TYPE_NAME: &str = "ANY";

/// The canonical source spelling of the string word.
pub const STRING_TYPE_NAME: &str = "STRING";

/// The canonical source spelling of the int word.
pub const INT_TYPE_NAME: &str = "INT";

/// The canonical source spelling of the float word.
pub const FLOAT_TYPE_NAME: &str = "FLOAT";

/// The canonical source spelling of the bool word.
pub const BOOL_TYPE_NAME: &str = "BOOL";

/// The canonical source spelling of the null word.
pub const NULL_TYPE_NAME: &str = "NULL";

/// The canonical source spelling of the pipe word.
pub const PIPE_TYPE_NAME: &str = "PIPE";

/// The canonical source spelling of the void word.
pub const VOID_TYPE_NAME: &str = "VOID";

/// The canonical source spelling of the duration word.
pub const DURATION_TYPE_NAME: &str = "DURATION";

/// The canonical source spelling of the path word.
pub const PATH_TYPE_NAME: &str = "PATH";

/// The canonical source spelling of the semaphore word.
pub const SEMAPHORE_TYPE_NAME: &str = "SEMAPHORE";

/// The canonical source spelling of the permit word.
pub const PERMIT_TYPE_NAME: &str = "PERMIT";

/// The canonical source spelling of the `ALIAS` field-alias keyword:
/// spelling and shape matching compare against this instead of a
/// literal, so the keyword lives once beside the tags it modifies.
pub const ALIAS_KEYWORD: &str = "ALIAS";

/// The canonical source spelling of the trailing extra-key marker
/// (`MAP<name: STRING, ...>`): parsers and renderers compare and emit
/// against this instead of a literal, so the marker lives once beside
/// the tags it modifies.
pub const REST_MARKER: &str = "...";
impl std::fmt::Debug for TypeTag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TypeTag::Custom(descriptor) => {
                write!(f, "Custom({})", descriptor.name)
            }
            TypeTag::ListOf(element) => write!(f, "ListOf({element:?})"),
            TypeTag::HandleOf(inner) => write!(f, "HandleOf({inner:?})"),
            TypeTag::MapOf(values) => write!(f, "MapOf({values:?})"),
            TypeTag::Record(fields, allow_extra) => {
                let mut names: Vec<&str> = fields.iter().map(|field| field.name.as_str()).collect();
                if *allow_extra {
                    names.push(REST_MARKER);
                }
                write!(f, "Record({})", names.join(", "))
            }
            // Unions render their stored spelling, like shaped tags
            // render their contents: the spelling names every member,
            // so no member detail is lost. Bare words share the
            // `name()` delegation below, which is itself exhaustive.
            TypeTag::Union(spelling, _) => write!(f, "Union({spelling})"),
            TypeTag::LiteralUnion(spelling, _) => {
                write!(f, "LiteralUnion({spelling})")
            }
            tag => write!(f, "{}", tag.name()),
        }
    }
}

impl std::fmt::Display for TypeTag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}
impl TypeTag {
    /// Build a union tag from resolved members, computing the
    /// canonical spelling from their structural renders. Single
    /// source for the spelling: the macro and the resolve path
    /// share it, so no hand-written string exists anywhere. Members
    /// pass through as given (no normalization here): the resolve
    /// path normalizes through its own pass before calling.
    pub fn union(members: Vec<TypeTag>) -> TypeTag {
        let spelling: Arc<str> = members
            .iter()
            .map(render_structural)
            .collect::<Vec<_>>()
            .join("|")
            .into();
        TypeTag::Union(spelling, Arc::from(members))
    }

    /// Build a literal-union tag from its string members, computing
    /// the canonical spelling from the quoted members. Single source
    /// for the spelling: the resolve path and static literal
    /// inference share it. Duplicate members collapse here
    /// (first-seen order), so every caller compares equal sets
    /// equally; a single member stays a singleton set. An empty set
    /// panics: it would name nothing, admit nothing vacuously, and
    /// render an empty spelling, so construction fails loud on the
    /// programmer error instead of minting a bottom type.
    pub fn literal_union(members: Vec<String>) -> TypeTag {
        assert!(
            !members.is_empty(),
            "literal_union needs at least one member"
        );
        let mut unique: Vec<String> = Vec::with_capacity(members.len());
        for member in members {
            if !unique.contains(&member) {
                unique.push(member);
            }
        }
        let spelling: Arc<str> = unique
            .iter()
            .map(|member| render_literal_member(member))
            .collect::<Vec<_>>()
            .join(" | ")
            .into();
        TypeTag::LiteralUnion(spelling, Arc::from(unique))
    }

    /// The admitted strings of a [`TypeTag::LiteralUnion`], `None`
    /// for every other tag. Single owner for the member projection,
    /// so schema rendering and subset checks never restate the
    /// pattern.
    pub fn literal_members(&self) -> Option<&[String]> {
        match self {
            TypeTag::LiteralUnion(_, members) => Some(members),
            _ => None,
        }
    }

    /// Whether the tag is a closed string set, or a union carrying
    /// one beside other members (the nullable form `ROLE|NULL` a
    /// `Option<E>` parameter builds). Single owner for the shape
    /// test, so doc rendering and sidecar checks never restate the
    /// pattern for one spelling and drift on the other.
    pub fn has_literal_union(&self) -> bool {
        match self {
            TypeTag::LiteralUnion(..) => true,
            TypeTag::Union(_, members) => members
                .iter()
                .any(|member| matches!(member, TypeTag::LiteralUnion(..))),
            _ => false,
        }
    }

    /// Display name: the builtin label, the custom descriptor name, or
    /// the coarse word kind for shaped compounds. Field detail renders
    /// structurally, never through this string. Borrowed in every
    /// case: constants for words, the stored spelling for unions.
    pub fn name(&self) -> &str {
        match self {
            TypeTag::String => STRING_TYPE_NAME,
            TypeTag::Int => INT_TYPE_NAME,
            TypeTag::Float => FLOAT_TYPE_NAME,
            TypeTag::Bool => BOOL_TYPE_NAME,
            TypeTag::Null => NULL_TYPE_NAME,
            TypeTag::List => LIST_TYPE_NAME,
            TypeTag::Map => MAP_TYPE_NAME,
            TypeTag::Pipe => PIPE_TYPE_NAME,
            TypeTag::Handle => HANDLE_TYPE_NAME,
            TypeTag::HandleOf(_) => HANDLE_TYPE_NAME,
            TypeTag::Void => VOID_TYPE_NAME,
            TypeTag::Duration => DURATION_TYPE_NAME,
            TypeTag::Path => PATH_TYPE_NAME,
            TypeTag::Semaphore => SEMAPHORE_TYPE_NAME,
            TypeTag::Permit => PERMIT_TYPE_NAME,
            TypeTag::Any => ANY_TYPE_NAME,
            // Borrowed from the stored spelling: computed once at
            // construction, shared by every clone.
            TypeTag::Union(spelling, _) => spelling,
            TypeTag::LiteralUnion(spelling, _) => spelling,
            TypeTag::Custom(descriptor) => descriptor.name,
            TypeTag::ListOf(_) => LIST_TYPE_NAME,
            TypeTag::MapOf(_) => MAP_TYPE_NAME,
            TypeTag::Record(_, _) => MAP_TYPE_NAME,
        }
    }

    /// Resolve a builtin label to its tag. Custom, shaped, and unknown
    /// names return `None`: customs resolve through the run's type
    /// directory, shapes through the schema directory.
    pub fn builtin(name: &str) -> Option<TypeTag> {
        match name {
            STRING_TYPE_NAME => Some(TypeTag::String),
            INT_TYPE_NAME => Some(TypeTag::Int),
            FLOAT_TYPE_NAME => Some(TypeTag::Float),
            BOOL_TYPE_NAME => Some(TypeTag::Bool),
            NULL_TYPE_NAME => Some(TypeTag::Null),
            LIST_TYPE_NAME => Some(TypeTag::List),
            MAP_TYPE_NAME => Some(TypeTag::Map),
            PIPE_TYPE_NAME => Some(TypeTag::Pipe),
            HANDLE_TYPE_NAME => Some(TypeTag::Handle),
            VOID_TYPE_NAME => Some(TypeTag::Void),
            DURATION_TYPE_NAME => Some(TypeTag::Duration),
            PATH_TYPE_NAME => Some(TypeTag::Path),
            SEMAPHORE_TYPE_NAME => Some(TypeTag::Semaphore),
            PERMIT_TYPE_NAME => Some(TypeTag::Permit),
            ANY_TYPE_NAME => Some(TypeTag::Any),
            _ => None,
        }
    }

    /// Field table for [`TypeTag::Record`], `None` otherwise.
    /// Every non-record variant is listed: a new variant fails to
    /// compile here until its fieldlessness is explicit, so record
    /// structure can never silently leak into (or out of) another tag.
    pub fn fields(&self) -> Option<&[Field]> {
        match self {
            TypeTag::Record(fields, _) => Some(fields),
            TypeTag::String
            | TypeTag::Int
            | TypeTag::Float
            | TypeTag::Bool
            | TypeTag::Null
            | TypeTag::List
            | TypeTag::Map
            | TypeTag::Pipe
            | TypeTag::Handle
            | TypeTag::HandleOf(_)
            | TypeTag::Void
            | TypeTag::Duration
            | TypeTag::Path
            | TypeTag::Semaphore
            | TypeTag::Permit
            | TypeTag::Any
            | TypeTag::Custom(_)
            | TypeTag::ListOf(_)
            | TypeTag::MapOf(_)
            | TypeTag::Union(..)
            | TypeTag::LiteralUnion(..) => None,
        }
    }

    /// Whether this tag is an open record (trailing `...`): extra keys
    /// pass unchecked. Closed records and every non-record tag return
    /// `false`. Single owner for the flag question, so consumers
    /// projecting shapes (JSON Schema, flag schemas) never restate the
    /// pattern.
    pub fn allows_extra_fields(&self) -> bool {
        matches!(self, TypeTag::Record(_, true))
    }
}

/// A Rust enum whose variants are the members of one closed OxDock
/// string set. Implementors spell the set once in [`Self::VARIANTS`];
/// the tag, an optional host-module type registration, and host
/// parameter extraction all read that single list, so the Rust enum
/// and the DSL type can never drift apart. Generated by
/// `#[oxdock_enum]` in `oxdock-func-macro`; hand implementations
/// must keep the three methods in agreement with `VARIANTS`.
pub trait OxDockLiteralEnum: Sized + Copy {
    /// Every admitted literal, in declaration order.
    const VARIANTS: &'static [&'static str];

    /// Parse one admitted literal, `None` outside the set.
    fn from_literal(value: &str) -> Option<Self>;

    /// The literal spelling of one variant.
    fn to_literal(self) -> &'static str;

    /// The closed-set tag naming exactly [`Self::VARIANTS`].
    fn literal_union_tag() -> TypeTag {
        TypeTag::literal_union(Self::VARIANTS.iter().map(|v| (*v).to_string()).collect())
    }
}

/// Render one literal-union member as its quoted spelling:
/// `"full"`. Single owner for quoted literal rendering in type
/// spellings, so members carrying `"`, `\`, or control characters
/// escape canonically (the DSL string escaper) and the rendered
/// spelling always reparses to the same member.
pub fn render_literal_member(member: &str) -> String {
    crate::literal::render_quoted(member)
}

/// Render one tag structurally: shaped tags name their contents
/// (`LIST<MAP>`, `MAP<name: TYPE, ...>`), so signatures show the
/// generics the extractor enforces instead of the coarse word
/// kind. Single renderer for `FUNC_DESCRIBE` and oxdock-render alike.
pub fn render_structural(tag: &TypeTag) -> String {
    match tag {
        TypeTag::ListOf(inner) => format!("{LIST_TYPE_NAME}<{}>", render_structural(inner)),
        TypeTag::HandleOf(inner) => format!("{HANDLE_TYPE_NAME}<{}>", render_structural(inner)),
        TypeTag::MapOf(values) => format!("{MAP_TYPE_NAME}<{}>", render_structural(values)),
        TypeTag::Record(fields, allow_extra) => {
            let mut rendered: Vec<String> = fields
                .iter()
                .map(|field| {
                    format!(
                        "{}{}: {}{}{}",
                        field.name,
                        if field.optional { "?" } else { "" },
                        render_structural(&field.ty),
                        field
                            .alias
                            .as_ref()
                            .map(|a| format!(" {ALIAS_KEYWORD} {a}"))
                            .unwrap_or_default(),
                        field
                            .default
                            .as_ref()
                            .map(|d| format!(" = {}", render_default_value(d)))
                            .unwrap_or_default(),
                    )
                })
                .collect();
            if *allow_extra {
                rendered.push(REST_MARKER.to_string());
            }
            format!("{MAP_TYPE_NAME}<{}>", rendered.join(", "))
        }
        tag => tag.name().to_string(),
    }
}

/// Canonical default literal text from a materialized word:
/// integers and booleans verbatim, floats through `Debug`
/// (shortest round-trip, always a decimal point), strings
/// double-quoted. Must agree with `SpelledDefault::render`
/// on every spelling-produced value; the round-trip test pins
/// the agreement. Non-literals cannot arise from spellings;
/// they render Debug rather than failing totality.
pub fn render_default_value(value: &Value) -> String {
    if let Some(n) = value.as_i64() {
        return format!("{n}");
    }
    if let Some(f) = value.as_f64() {
        return format!("{f:?}");
    }
    if let Some(b) = value.as_bool() {
        return format!("{b}");
    }
    if let Some(s) = value.as_str() {
        return render_literal_member(s);
    }
    format!("{value:?}")
}

/// Check a value against a tag, failing naming the expected shape and
/// the offending path. Closed records reject missing AND extra
/// fields: a schema is a lock, not a hint. Open records (trailing
/// `...`) keep the missing and mistyped rejections and skip only the
/// unknown-field rejection: extra keys pass unchecked. Fields with
/// defaults count as satisfied when absent (every binding site fills
/// them before verifying), so the lock holds without restating it per
/// call site.
pub fn check_value(tag: &TypeTag, value: &Value) -> DiagnosticResult<()> {
    check_value_at(tag, value, VAR_SIGIL)
}

/// Shape conformance with a caller-chosen path prefix: the single
/// implementation behind generated parameter extractors, so boundary
/// errors name the function, the parameter, and the nested position
/// (`F() argument `$maps`[1]: expected MAP, got INT`) with no second
/// copy of the shape logic anywhere.
pub fn check_value_at(tag: &TypeTag, value: &Value, path: &str) -> DiagnosticResult<()> {
    match tag {
        TypeTag::Any => Ok(()),
        TypeTag::String if value.as_str().is_some() => Ok(()),
        TypeTag::Int if value.as_i64().is_some() => Ok(()),
        TypeTag::Float if value.as_f64().is_some() => Ok(()),
        TypeTag::Bool if value.as_bool().is_some() => Ok(()),
        TypeTag::Null if value.is_null() => Ok(()),
        TypeTag::Pipe if value.as_pipe_handle().is_some() => Ok(()),
        TypeTag::Handle if value.as_handle().is_some() => Ok(()),
        TypeTag::HandleOf(_) if value.as_handle().is_some() => Ok(()),
        TypeTag::Void => Err(dsl_diag::type_mismatch_at(
            path,
            VOID_TYPE_NAME,
            value.type_name(),
        )),
        TypeTag::Duration if value.as_duration().is_some() => Ok(()),
        TypeTag::Path if value.as_path().is_some() => Ok(()),
        TypeTag::Semaphore if value.as_semaphore().is_some() => Ok(()),
        TypeTag::Permit if value.as_permit().is_some() => Ok(()),
        TypeTag::List => match value.as_list() {
            Some(_) => Ok(()),
            None => Err(dsl_diag::type_mismatch_at(
                path,
                LIST_TYPE_NAME,
                value.type_name(),
            )),
        },
        TypeTag::Map => match value.as_map() {
            Some(_) => Ok(()),
            None => Err(dsl_diag::type_mismatch_at(
                path,
                MAP_TYPE_NAME,
                value.type_name(),
            )),
        },
        TypeTag::ListOf(element) => match value.as_list() {
            Some(items) => {
                for (idx, item) in items.iter().enumerate() {
                    check_value_at(element, item, &format!("{path}[{idx}]"))?;
                }
                Ok(())
            }
            None => Err(dsl_diag::type_mismatch_at(
                path,
                LIST_TYPE_NAME,
                value.type_name(),
            )),
        },
        TypeTag::MapOf(values) => match value.as_map() {
            Some(map) => {
                for (key, item) in map.iter() {
                    check_value_at(values, item, &format!("{path}.{key}"))?;
                }
                Ok(())
            }
            None => Err(dsl_diag::type_mismatch_at(
                path,
                &render_structural(tag),
                value.type_name(),
            )),
        },
        TypeTag::Record(fields, allow_extra) => match value.as_map() {
            Some(map) => {
                for field in fields.iter() {
                    match map.get(field.name.as_str()) {
                        Some(item) => {
                            check_value_at(&field.ty, item, &format!("{path}.{}", field.name))?;
                        }
                        // Optional or defaulted fields may be absent:
                        // every binding site fills defaults before
                        // verifying, so absence here only fails for
                        // required fields with no default.
                        None if field.optional || field.default.is_some() => {}
                        None => {
                            return Err(dsl_diag::record_missing_field(
                                path,
                                &field.name,
                                &field_list(fields),
                            ));
                        }
                    }
                }
                // Open records skip only this rejection: pinned fields
                // above already checked missing and mistyped keys.
                if !*allow_extra {
                    for key in map.keys() {
                        if !fields.iter().any(|field| field.name == *key) {
                            return Err(dsl_diag::record_unknown_field(
                                path,
                                key,
                                &field_list(fields),
                            ));
                        }
                    }
                }
                Ok(())
            }
            None => Err(dsl_diag::type_mismatch_at(
                path,
                MAP_TYPE_NAME,
                value.type_name(),
            )),
        },
        TypeTag::Custom(descriptor) => {
            if value.type_name() == descriptor.name {
                Ok(())
            } else {
                Err(dsl_diag::type_mismatch_at(
                    path,
                    descriptor.name,
                    value.type_name(),
                ))
            }
        }
        // Closed string set: only an admitted literal passes, and a
        // miss names the whole set plus the offending value.
        TypeTag::LiteralUnion(_, members) => match value.as_str() {
            Some(text) if members.iter().any(|member| member == text) => Ok(()),
            Some(text) => Err(dsl_diag::literal_not_allowed(
                path,
                members,
                &format!("{text:?}"),
            )),
            None => Err(dsl_diag::literal_not_allowed(
                path,
                members,
                value.type_name(),
            )),
        },
        // Admission set: any member passing admits the value, so
        // member order never matters. All members failing names the
        // set, never a single member.
        TypeTag::Union(_, members) => {
            if members
                .iter()
                .any(|member| check_value(member, value).is_ok())
            {
                Ok(())
            } else {
                Err(dsl_diag::type_mismatch_at(
                    path,
                    &render_structural(tag),
                    value.type_name(),
                ))
            }
        }
        // Scalar mismatches: every scalar is listed so a new word
        // kind fails to compile here until its mismatch text is
        // explicit. No future variant can silently inherit this arm.
        TypeTag::String
        | TypeTag::Int
        | TypeTag::Float
        | TypeTag::Bool
        | TypeTag::Null
        | TypeTag::Pipe
        | TypeTag::Handle
        | TypeTag::HandleOf(_)
        | TypeTag::Duration
        | TypeTag::Path
        | TypeTag::Semaphore
        | TypeTag::Permit => Err(dsl_diag::type_mismatch_at(
            path,
            tag.name(),
            value.type_name(),
        )),
    }
}

fn field_list(fields: &[Field]) -> String {
    fields
        .iter()
        .map(|field| field.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}
