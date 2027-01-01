#![doc = include_str!("../README.md")]

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use std::collections::HashSet;
use syn::parse::{Parse, ParseStream};
use syn::{Attribute, FnArg, Ident, ItemFn, Lit, LitStr, Meta, Pat, Token, Type};

/// Host export macro for DSL native and host functions. See the crate docs for the
/// full contract: `#[oxdock_func]` for stateful functions taking
/// `cx: &mut StepCtx<P>` first, `#[oxdock_func(pure)]` for pure scalar
/// functions. Derives a registration marker (`UpperCamelCase` of the function
/// name: `workspace_members` becomes `WorkspaceMembers`) implementing
/// `OxDockFn`: group its marker into a `HostModule` for `Engine::register_module`.
#[proc_macro_attribute]
pub fn oxdock_func(attr: TokenStream, item: TokenStream) -> TokenStream {
    match expand_oxdock_func(attr, item) {
        Ok(expanded) => expanded.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Host export macro for DSL host-defined types. See the crate docs for the full
/// contract: `#[oxdock_type(name = "EMBEDDING")]` on the payload struct derives
/// an `OxDockType` implementation holding the `TypeDescriptor` from the name
/// plus doc comments. `#[oxdock_type(name = "ENTITY", inline)]` selects the
/// zero-allocation payload path for `Copy` scalars that fit in 64 bits.
/// `#[oxdock_type(name = "LIST", shared)]` selects the shared `Arc` path:
/// clones bump a refcount instead of deep-copying (for immutable container
/// payloads; mint with `Value::mint_heap_shared`).
/// Register the descriptor in the owning `HostModule.types`. Values ride words
/// minted with `Value::mint_heap` / `Value::mint_heap_shared` /
/// `Value::mint_inline`, and are read back with `Value::read_heap` /
/// `Value::read_inline`.
#[proc_macro_attribute]
pub fn oxdock_type(attr: TokenStream, item: TokenStream) -> TokenStream {
    match expand_oxdock_type(attr, item) {
        Ok(expanded) => expanded.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Share a Rust enum with OxDock as a closed string set. See the
/// crate docs for the full contract: `#[oxdock_enum]` on a unit-only
/// enum derives `OxDockLiteralEnum` (variant spellings by
/// `rename_all`, snake_case by default), so the enum can register
/// as a script-visible literal-union type on its host module and
/// type `#[literal_enum]` host parameters.
#[proc_macro_attribute]
pub fn oxdock_enum(attr: TokenStream, item: TokenStream) -> TokenStream {
    match expand_oxdock_enum(attr, item) {
        Ok(expanded) => expanded.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Mint a compile-time deferred sentinel framing with a random nonce.
///
/// Takes one string literal tag naming the deferred operation namespace
/// (`deferred_sentinel!("TOC")`) and emits a `(&str, &str)` prefix and
/// suffix pair sharing 128 random hex digits baked in at macro
/// expansion time. Both edges carry the nonce, so neither edge can
/// match arbitrary content: typing the human-readable tag in a file
/// never triggers replacement, only sentinels minted through the same
/// compiled constant do. Invoke exactly once per namespace and share
/// the resulting constants between the minting and scanning sites, so
/// both sides of the pass boundary agree within the built binary.
#[proc_macro]
pub fn deferred_sentinel(input: TokenStream) -> TokenStream {
    match expand_deferred_sentinel(input) {
        Ok(expanded) => expanded.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

fn expand_deferred_sentinel(input: TokenStream) -> syn::Result<TokenStream2> {
    let tag: LitStr = syn::parse(input)?;
    let name = tag.value();
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(syn::Error::new(
            tag.span(),
            "deferred_sentinel! needs a nonempty ASCII identifier tag",
        ));
    }
    let nonce: u128 = rand::random();
    let prefix = format!("\u{1f}\u{1e}OXDOCK_{name}_{nonce:032x}:");
    let suffix = format!(":{nonce:032x}\u{1e}\u{1f}");
    Ok(quote! { (#prefix, #suffix) })
}

fn expand_oxdock_func(attr: TokenStream, item: TokenStream) -> syn::Result<TokenStream2> {
    let options = syn::parse::<FuncOptions>(attr)?;
    let func = syn::parse::<ItemFn>(item)?;
    expand_func(options, func)
}

/// A declared return type is always a `TypeTag` expression, resolved by
/// the compiler. String labels are rejected: pre-release software takes
/// the breaking change now so unchecked strings can never slip through.
#[derive(Default)]
struct FuncOptions {
    pure: bool,
    rpn: bool,
    name: Option<String>,
    returns: Option<syn::Expr>,
    summary: Option<String>,
    template: Option<syn::Path>,
}

impl Parse for FuncOptions {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut options = FuncOptions::default();
        while !input.is_empty() {
            if input.peek(syn::Ident) && !peek_key_value(input) {
                let flag: syn::Ident = input.parse()?;
                if flag == "pure" {
                    options.pure = true;
                } else if flag == "rpn" {
                    options.rpn = true;
                } else {
                    return Err(syn::Error::new(
                        flag.span(),
                        "unknown oxdock_func flag; expected pure or rpn",
                    ));
                }
            } else if input.peek(syn::Ident) {
                let key: syn::Ident = input.parse()?;
                input.parse::<Token![=]>()?;
                if key == "returns" {
                    let value: syn::Expr = input.parse()?;
                    options.returns = Some(parse_returns(value)?);
                    if input.peek(Token![,]) {
                        input.parse::<Token![,]>()?;
                    }
                    continue;
                }
                if key == "template" {
                    let path: syn::Path = input.parse()?;
                    options.template = Some(path);
                    if input.peek(Token![,]) {
                        input.parse::<Token![,]>()?;
                    }
                    continue;
                }
                let value: syn::LitStr = input.parse()?;
                if key == "name" {
                    options.name = Some(value.value());
                } else if key == "summary" {
                    options.summary = Some(value.value());
                } else {
                    return Err(syn::Error::new(
                        key.span(),
                        "unknown oxdock_func option; expected pure, rpn, name, returns, summary, or template",
                    ));
                }
            } else {
                return Err(input.error("expected pure or key = \"value\""));
            }
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(options)
    }
}

fn peek_key_value(input: ParseStream) -> bool {
    if !input.peek(syn::Ident) {
        return false;
    }
    let fork = input.fork();
    if fork.parse::<syn::Ident>().is_err() {
        return false;
    }
    fork.peek(Token![=])
}

/// Parse a `returns` attribute value: must be a `TypeTag` expression
/// (`TypeTag::String`, `TypeTag::Custom(FooTag::descriptor())`,
/// `TypeTag::Record(&FIELDS)`). String literals fail here, so custom
/// and shaped types can never slip through as unchecked strings.
fn parse_returns(value: syn::Expr) -> syn::Result<syn::Expr> {
    if let syn::Expr::Lit(lit) = &value
        && let syn::Lit::Str(text) = &lit.lit
    {
        return Err(syn::Error::new(
            text.span(),
            "returns must be a TypeTag expression, e.g. returns = TypeTag::String; string labels are rejected",
        ));
    }
    Ok(value)
}

/// A DSL-facing parameter: binding identifier, mapped type info, an
/// optional closed value set, and optional options keys. `allowed`
/// comes from a `#[values(...)]` attribute and is valid only on
/// `String` parameters, where it also declares the parameter's
/// literal-union tag; `options` comes from `#[options(...)]` and is
/// valid only on `MAP` parameters: the same token list feeds the
/// metadata, so the documented set cannot rot apart from the check.
/// `reject_frozen` comes from `#[reject_frozen]` and is valid only on
/// container (`MAP`/`LIST`) or `Value` parameters: the generated
/// extractor refuses frozen `CONST` buffers (and, for lists, frozen
/// elements, which are the merged operands) with the shared
/// `const_mutation_error` shape.
struct Param {
    ident: syn::Ident,
    kind: ParamKind,
    allowed: Option<Vec<String>>,
    options: Option<Vec<OptSpec>>,
    reject_frozen: bool,
    /// `#[optional]` omittable trailing options `MAP`: omission fills
    /// `{}`, and the rendered signature marks `$name?`. Valid only
    /// trailing (expansion-enforced, mirroring run-start validation).
    optional: bool,
    docs: String,
}

/// One `#[options(...)]` entry (`name[?]: TYPE [= default]`): a known
/// key of a `MAP` options parameter with its value type, whether
/// callers must pass it, and the rendered default for optional keys.
/// Per-key prose arrives separately from the `# Options` doc section.
struct OptSpec {
    name: String,
    optional: bool,
    ty: TokenStream2,
    default: Option<String>,
}

#[derive(Clone)]
enum ParamKind {
    Value,
    String,
    Int,
    Float,
    Bool,
    Pipe,
    Semaphore,
    Handle,
    Custom(Box<Type>),
    Shaped(Shape),
    /// Explicit admission set on a `Value` parameter (`#[union(...)]`):
    /// the extractor strictly checks membership and passes the word
    /// through; the body narrows explicitly. No coercion crosses
    /// members: a `STRING` word never arrives as `INT`. Members are
    /// scalar names (`String`, `Int`, `Path`, ...), bare words
    /// (`List`, `Map`), or nestings (`List<Map>`, `Map<Any>`) that
    /// combine through the shared shaped constructors.
    Union(Vec<Type>),
    /// Union over list elements on a `Vec<Value>` parameter
    /// (`#[union(...)]` on `Vec<Value>`): the tag is
    /// `LIST<member|...>` and the extractor narrows to the vector
    /// after the single check, like every other shaped param.
    UnionList(Vec<Type>),
    /// Closed record on a `BTreeMap<String, Value>` parameter
    /// (`#[record("name: String", ...)]`): the tag names every field
    /// and `check_value_at` rejects missing and extra fields before
    /// the body reads them directly.
    Record(Vec<RecordField>),
    /// Closed string set backed by a Rust enum
    /// (`#[literal_enum]` on an `OxDockLiteralEnum` parameter): the
    /// tag is the enum's literal union and the extractor parses the
    /// word back through the same trait, so metadata, checking, and
    /// the body value share one source.
    LiteralEnum(Box<Type>),
    /// Optional closed string set (`#[optional] #[literal_enum]` on
    /// an `Option<E>` parameter): the tag is the enum's literal
    /// union beside `NULL`, an omitted or `NULL` word extracts to
    /// `None`, and a present word parses through the same trait.
    LiteralEnumOption(Box<Type>),
}

/// One `#[record(...)]` entry (`name[?]: TYPE`): a fixed field of a
/// closed record parameter with its value type and optionality.
#[derive(Clone)]
struct RecordField {
    name: String,
    ty: Type,
    optional: bool,
}

/// Build a record tag from field specs: the same tree the
/// extractor checks, so metadata and enforcement share one source.
/// Unknown field types fail at the definition site, never at runtime.
fn record_tag(fields: &[RecordField]) -> TokenStream2 {
    let entries: Vec<TokenStream2> = fields
        .iter()
        .map(|field| {
            let name = LitStr::new(&field.name, proc_macro2::Span::call_site());
            let ty = union_member_tag(&field.ty, true)
                .expect("record field types validated at parse time");
            let optional = field.optional;
            quote! {
                ::oxdock_core::Field {
                    name: #name.to_string(),
                    ty: #ty,
                    docs: "",
                    optional: #optional,
                    default: None,
                    alias: None,
                }
            }
        })
        .collect();
    quote! {
        ::oxdock_core::TypeTag::Record(::std::sync::Arc::from([#(#entries),*]), false)
    }
}

/// Map one `#[union(...)]` member type to its tag expression. Scalars
/// name their word; `List<T>`/`Vec<T>` build `LIST<...>` and
/// `Map<T>`/`BTreeMap<String, T>` build `MAP<...>` recursively, so
/// `List<Map>` spells `LIST<MAP>` with no hand-written string. `Any`
/// (spelled `Any` or `Value`) is allowed only nested: top-level it
/// would absorb the set and the union would promise nothing.
fn union_member_tag(ty: &Type, nested: bool) -> syn::Result<TokenStream2> {
    let Type::Path(path) = ty else {
        return Err(syn::Error::new_spanned(
            ty,
            "union members are type names like String, Int, List<Map>, or Map<Any>",
        ));
    };
    let Some(last) = path.path.segments.last() else {
        return Err(syn::Error::new_spanned(
            ty,
            "union members are type names like String, Int, List<Map>, or Map<Any>",
        ));
    };
    let name = last.ident.to_string();
    match &last.arguments {
        syn::PathArguments::None => match name.as_str() {
            "String" => Ok(quote! { ::oxdock_core::TypeTag::String }),
            "Int" | "i64" => Ok(quote! { ::oxdock_core::TypeTag::Int }),
            "Float" | "f64" => Ok(quote! { ::oxdock_core::TypeTag::Float }),
            "Bool" | "bool" => Ok(quote! { ::oxdock_core::TypeTag::Bool }),
            "Null" => Ok(quote! { ::oxdock_core::TypeTag::Null }),
            "Path" => Ok(quote! { ::oxdock_core::TypeTag::Path }),
            "Pipe" => Ok(quote! { ::oxdock_core::TypeTag::Pipe }),
            "Duration" => Ok(quote! { ::oxdock_core::TypeTag::Duration }),
            "List" => Ok(quote! { ::oxdock_core::TypeTag::List }),
            "Map" => Ok(quote! { ::oxdock_core::TypeTag::Map }),
            "Any" | "Value" if nested => Ok(quote! { ::oxdock_core::TypeTag::Any }),
            "Any" | "Value" => Err(syn::Error::new_spanned(
                ty,
                "top-level Any absorbs the union; list concrete members instead",
            )),
            _ => Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "unknown union member; expected String, Int, Float, Bool, Null, Path, Pipe, Duration, List, Map, or a List<...>/Map<...> nesting",
            )),
        },
        syn::PathArguments::AngleBracketed(args) => match name.as_str() {
            "List" | "Vec" => {
                let items: Vec<_> = args.args.iter().collect();
                let [inner] = items.as_slice() else {
                    return Err(syn::Error::new_spanned(
                        ty,
                        "List<...> takes exactly one member type",
                    ));
                };
                let syn::GenericArgument::Type(inner_ty) = inner else {
                    return Err(syn::Error::new_spanned(
                        ty,
                        "List<...> takes exactly one member type",
                    ));
                };
                let inner_tag = union_member_tag(inner_ty, true)?;
                Ok(quote! {
                    ::oxdock_core::TypeTag::ListOf(::std::sync::Arc::new(#inner_tag))
                })
            }
            "Map" => {
                let items: Vec<_> = args.args.iter().collect();
                let [inner] = items.as_slice() else {
                    return Err(syn::Error::new_spanned(
                        ty,
                        "Map<...> takes exactly one member type",
                    ));
                };
                let syn::GenericArgument::Type(inner_ty) = inner else {
                    return Err(syn::Error::new_spanned(
                        ty,
                        "Map<...> takes exactly one member type",
                    ));
                };
                let inner_tag = union_member_tag(inner_ty, true)?;
                Ok(quote! {
                    ::oxdock_core::TypeTag::MapOf(::std::sync::Arc::new(#inner_tag))
                })
            }
            "BTreeMap" => {
                let items: Vec<_> = args.args.iter().collect();
                let [key, value] = items.as_slice() else {
                    return Err(syn::Error::new_spanned(
                        ty,
                        "union maps spell BTreeMap<String, member>",
                    ));
                };
                let (syn::GenericArgument::Type(key_ty), syn::GenericArgument::Type(value_ty)) =
                    (key, value)
                else {
                    return Err(syn::Error::new_spanned(
                        ty,
                        "union maps spell BTreeMap<String, member>",
                    ));
                };
                let Type::Path(key_path) = key_ty else {
                    return Err(syn::Error::new_spanned(ty, "union map keys are String"));
                };
                let is_string = key_path.path.segments.last().is_some_and(|last| {
                    last.ident == "String" && matches!(last.arguments, syn::PathArguments::None)
                });
                if !is_string {
                    return Err(syn::Error::new_spanned(ty, "union map keys are String"));
                }
                let inner_tag = union_member_tag(value_ty, true)?;
                Ok(quote! {
                    ::oxdock_core::TypeTag::MapOf(::std::sync::Arc::new(#inner_tag))
                })
            }
            _ => Err(syn::Error::new_spanned(
                ty,
                "only List<...>, Map<...>, Vec<...>, and BTreeMap<String, ...> nest inside unions",
            )),
        },
        syn::PathArguments::Parenthesized(_) => Err(syn::Error::new_spanned(
            ty,
            "union members are type names like String, Int, List<Map>, or Map<Any>",
        )),
    }
}

/// A nestable shape: leaves are words, compounds nest freely.
/// Resolution is recursive over the Rust spelling, so no combination
/// is ever enumerated: `Vec<Vec<BTreeMap<String, Value>>>` works the
/// day someone writes it. Scalar numerics never nest (their
/// extractors coerce, which has no meaning inside a strict shape
/// check). Any-valued shapes collapse to their bare word: there is
/// nothing to check below them.
#[derive(Clone)]
enum Shape {
    Str,
    List,
    Map,
    ListOf(Box<Shape>),
    MapOf(Box<Shape>),
}

impl ParamKind {
    fn type_path(&self) -> TokenStream2 {
        match self {
            // `Value` renders `ANY`: the extractor accepts every word,
            // so the tag is vacuously honest instead of a bare hole.
            ParamKind::Value => quote! { Some(::oxdock_core::TypeTag::Any) },
            ParamKind::String => quote! { Some(::oxdock_core::TypeTag::String) },
            ParamKind::LiteralEnum(ty) => quote! {
                Some(<#ty as ::oxdock_core::OxDockLiteralEnum>::literal_union_tag())
            },
            ParamKind::LiteralEnumOption(ty) => quote! {
                Some(::oxdock_core::TypeTag::union(vec![
                    <#ty as ::oxdock_core::OxDockLiteralEnum>::literal_union_tag(),
                    ::oxdock_core::TypeTag::Null,
                ]))
            },
            ParamKind::Int => quote! { Some(::oxdock_core::TypeTag::Int) },
            ParamKind::Float => quote! { Some(::oxdock_core::TypeTag::Float) },
            ParamKind::Bool => quote! { Some(::oxdock_core::TypeTag::Bool) },
            // `PipeHandle` renders `PIPE`: the extractor below accepts
            // only pipe words, so metadata, check, and signature agree.
            ParamKind::Pipe => quote! { Some(::oxdock_core::TypeTag::Pipe) },
            // `HandleValue` renders `HANDLE`: the extractor below accepts
            // only task-handle words, so metadata, check, and signature agree.
            ParamKind::Handle => quote! { Some(::oxdock_core::TypeTag::Handle) },
            // `Arc<SemaphoreState>` renders `SEMAPHORE` for the same
            // reason: the extractor is the `as_semaphore` read.
            ParamKind::Semaphore => quote! { Some(::oxdock_core::TypeTag::Semaphore) },
            // An `OxDockType` payload renders its registered name: the
            // extractor reads it back through the same descriptor, so
            // custom handles enforce exactly what they advertise.
            ParamKind::Custom(ty) => quote! {
                Some(::oxdock_core::TypeTag::Custom(
                    <#ty as ::oxdock_core::OxDockType>::descriptor(),
                ))
            },
            ParamKind::Shaped(shape) => {
                let tag = Self::shape_tag(shape);
                quote! { Some(#tag) }
            }
            // Members combine through the shared constructor: the
            // spelling derives from the members, so no hand-written
            // string exists and metadata matches the extractor below.
            // Unknown members fail at parse time, so the expect here
            // is unreachable through any compilable input.
            ParamKind::Union(members) => {
                let tags: Vec<TokenStream2> = members
                    .iter()
                    .map(|member| {
                        union_member_tag(member, false)
                            .expect("union members validated at parse time")
                    })
                    .collect();
                quote! { Some(::oxdock_core::TypeTag::union(vec![#(#tags),*])) }
            }
            // Union members nest one level inside the list: `Any`
            // members are allowed here (they sit below `LIST`), so
            // validation runs nested, mirroring `union_member_tag`.
            ParamKind::UnionList(members) => {
                let tags: Vec<TokenStream2> = members
                    .iter()
                    .map(|member| {
                        union_member_tag(member, true)
                            .expect("union members validated at parse time")
                    })
                    .collect();
                quote! {
                    Some(::oxdock_core::TypeTag::ListOf(::std::sync::Arc::new(
                        ::oxdock_core::TypeTag::union(vec![#(#tags),*])
                    )))
                }
            }
            ParamKind::Record(fields) => {
                let tag = record_tag(fields);
                quote! { Some(#tag) }
            }
        }
    }

    /// Metadata tag for a shape, rendered recursively: the same tree
    /// the extractor checks, so documentation and enforcement share
    /// one source by construction. Emits a value; check sites borrow
    /// it. Payloads share through `Arc`, so generated registrations
    /// never leak.
    fn shape_tag(shape: &Shape) -> TokenStream2 {
        match shape {
            Shape::Str => quote! { ::oxdock_core::TypeTag::String },
            // Bare collections render their unknown shape (`LIST<ANY>`,
            // `MAP<ANY>`): the extractor accepts any word of the kind,
            // and the tag says exactly that instead of a bare word.
            Shape::List => {
                quote! { ::oxdock_core::TypeTag::ListOf(::std::sync::Arc::new(::oxdock_core::TypeTag::Any)) }
            }
            Shape::Map => {
                quote! { ::oxdock_core::TypeTag::MapOf(::std::sync::Arc::new(::oxdock_core::TypeTag::Any)) }
            }
            Shape::ListOf(inner) => {
                let inner_tag = Self::shape_tag(inner);
                quote! { ::oxdock_core::TypeTag::ListOf(::std::sync::Arc::new(#inner_tag)) }
            }
            Shape::MapOf(inner) => {
                let inner_tag = Self::shape_tag(inner);
                quote! { ::oxdock_core::TypeTag::MapOf(::std::sync::Arc::new(#inner_tag)) }
            }
        }
    }

    /// Owned-value conversion for a shape that just passed
    /// `check_value_at`: every `expect` names the check that makes it
    /// infallible. Element closures shadow `__e` per level; each
    /// receiver binds outward, so shadowing is correct by scoping.
    fn shape_narrow(shape: &Shape, value: &TokenStream2) -> TokenStream2 {
        match shape {
            Shape::Str => {
                quote! { #value.as_str().expect("check_value_at enforces STRING").to_string() }
            }
            Shape::List => {
                quote! { #value.as_list().expect("check_value_at enforces LIST").clone() }
            }
            Shape::Map => {
                quote! { #value.as_map().expect("check_value_at enforces MAP").clone() }
            }
            Shape::ListOf(inner) => {
                let elem = ParamKind::shape_narrow(inner, &quote! { __e });
                quote! {
                    #value.as_list().expect("check_value_at enforces LIST").iter().map(|__e| #elem).collect::<Vec<_>>()
                }
            }
            Shape::MapOf(inner) => {
                let elem = ParamKind::shape_narrow(inner, &quote! { __e });
                quote! {
                    #value.as_map().expect("check_value_at enforces MAP").iter().map(|(__k, __e)| (__k.clone(), #elem)).collect::<::std::collections::BTreeMap<_, _>>()
                }
            }
        }
    }

    /// Emitted extractor: turns the next `::oxdock_core::Value` word into
    /// the Rust type, bailing with a `{NAME}()`-prefixed message on
    /// mismatch. Reads go through word accessors; words are never
    /// destructured. A closed `allowed` set (from `#[values(...)]`)
    /// adds a membership check generated from the same tokens that
    /// feed the metadata, so the check and the documented set cannot
    /// drift apart.
    fn extractor(
        &self,
        param: &syn::Ident,
        dsl_name: &str,
        allowed: Option<&[String]>,
        reject_frozen: bool,
    ) -> TokenStream2 {
        // Frozen-operand guard shared by every container extractor
        // below: the value itself plus, for lists, each top-level
        // element (merged/sorted operands). Map values are data, never
        // operands, so they stay unchecked. One template so all
        // rejecting params report one shape.
        let frozen_guard = reject_frozen.then(|| {
            quote! {
                if __oxdock_v.is_frozen()
                    || __oxdock_v
                        .as_list()
                        .is_some_and(|items| items.iter().any(|item| item.is_frozen()))
                {
                    return Err(::oxdock_core::const_mutation_error(&format!(
                        "${} in {}()",
                        stringify!(#param),
                        #dsl_name,
                    ))
                    .into());
                }
            }
        });
        match self {
            ParamKind::Value => quote! {
                {
                    let __oxdock_v = __oxdock_values.next().expect("arity checked above");
                    #frozen_guard
                    __oxdock_v
                }
            },
            ParamKind::String => {
                let membership = match allowed {
                    Some(values) => {
                        let lits: Vec<LitStr> = values
                            .iter()
                            .map(|value| LitStr::new(value, proc_macro2::Span::call_site()))
                            .collect();
                        quote! {
                            match s {
                                #(#lits => {},)*
                                _ => return Err(
                                    ::oxdock_core::exec::diagnostics::func_arg_must_be_one_of(
                                        #dsl_name,
                                        stringify!(#param),
                                        &[#(#lits),*],
                                        s,
                                    ),
                                ),
                            }
                        }
                    }
                    None => quote! {},
                };
                quote! {
                    match __oxdock_values.next().expect("arity checked above").as_str() {
                        Some(s) => {
                            #membership
                            s.to_string()
                        }
                        None => return Err(
                            ::oxdock_core::exec::diagnostics::func_arg_must_be_string(
                                #dsl_name,
                                stringify!(#param),
                            ),
                        ),
                    }
                }
            }
            ParamKind::LiteralEnum(ty) => quote! {
                match __oxdock_values.next().expect("arity checked above").as_str() {
                    Some(s) => match <#ty as ::oxdock_core::OxDockLiteralEnum>::from_literal(s) {
                        Some(__oxdock_enum) => __oxdock_enum,
                        None => return Err(
                            ::oxdock_core::exec::diagnostics::func_arg_must_be_one_of(
                                #dsl_name,
                                stringify!(#param),
                                <#ty as ::oxdock_core::OxDockLiteralEnum>::VARIANTS,
                                s,
                            ),
                        ),
                    },
                    None => return Err(
                        ::oxdock_core::exec::diagnostics::func_arg_must_be_string(
                            #dsl_name,
                            stringify!(#param),
                        ),
                    ),
                }
            },
            ParamKind::LiteralEnumOption(ty) => quote! {
                {
                    let __oxdock_v = __oxdock_values.next().expect("arity checked above");
                    if __oxdock_v.is_null() {
                        None
                    } else {
                        match __oxdock_v.as_str() {
                            Some(s) => {
                                match <#ty as ::oxdock_core::OxDockLiteralEnum>::from_literal(s) {
                                    Some(__oxdock_enum) => Some(__oxdock_enum),
                                    None => return Err(
                                        ::oxdock_core::exec::diagnostics::func_arg_must_be_one_of(
                                            #dsl_name,
                                            stringify!(#param),
                                            <#ty as ::oxdock_core::OxDockLiteralEnum>::VARIANTS,
                                            s,
                                        ),
                                    ),
                                }
                            }
                            None => return Err(
                                ::oxdock_core::exec::diagnostics::func_arg_must_be_string(
                                    #dsl_name,
                                    stringify!(#param),
                                ),
                            ),
                        }
                    }
                }
            },
            ParamKind::Int => quote! {
                {
                    let __oxdock_v = __oxdock_values.next().expect("arity checked above");
                    ::oxdock_core::check_value_at(
                        &::oxdock_core::TypeTag::Int,
                        &__oxdock_v,
                        &format!("{}() argument `${}`", #dsl_name, stringify!(#param)),
                    )?;
                    __oxdock_v.as_i64().expect("check_value_at enforces INT")
                }
            },
            ParamKind::Float => quote! {
                {
                    let __oxdock_v = __oxdock_values.next().expect("arity checked above");
                    // `INT` words admit explicitly (the static pair
                    // table agrees); strings never parse here: the
                    // `FLOAT()` converter owns that boundary.
                    if let Some(n) = __oxdock_v.as_i64() {
                        n as f64
                    } else {
                        ::oxdock_core::check_value_at(
                            &::oxdock_core::TypeTag::Float,
                            &__oxdock_v,
                            &format!("{}() argument `${}`", #dsl_name, stringify!(#param)),
                        )?;
                        let __oxdock_f =
                            __oxdock_v.as_f64().expect("check_value_at enforces FLOAT");
                        if __oxdock_f.is_finite() {
                            __oxdock_f
                        } else {
                            return Err(
                                ::oxdock_core::exec::diagnostics::func_arg_must_be_finite(
                                    #dsl_name,
                                    stringify!(#param),
                                    __oxdock_f,
                                ),
                            )
                        }
                    }
                }
            },
            ParamKind::Bool => quote! {
                {
                    let __oxdock_v = __oxdock_values.next().expect("arity checked above");
                    if let Some(b) = __oxdock_v.as_bool() {
                        b
                    } else if let Some(s) = __oxdock_v.as_str() {
                        match s.trim() {
                            "true" => true,
                            "false" => false,
                            _ => return Err(
                                ::oxdock_core::exec::diagnostics::func_arg_must_be_bool(
                                    #dsl_name,
                                    stringify!(#param),
                                    s,
                                ),
                            ),
                        }
                    } else {
                        return Err(
                            ::oxdock_core::exec::diagnostics::func_arg_must_be_bool_or_string(
                                #dsl_name,
                                stringify!(#param),
                                &__oxdock_v,
                            ),
                        )
                    }
                }
            },
            // Explicit admission set: strict membership check, then
            // the word passes through as `Value` for the body to
            // narrow explicitly. Total failure names the set through
            // the shared renderer, never a single member.
            ParamKind::Union(members) => {
                let tags: Vec<TokenStream2> = members
                    .iter()
                    .map(|member| {
                        union_member_tag(member, false)
                            .expect("union members validated at parse time")
                    })
                    .collect();
                quote! {
                    {
                        let __oxdock_v = __oxdock_values.next().expect("arity checked above");
                        ::oxdock_core::check_value_at(
                            &::oxdock_core::TypeTag::union(vec![#(#tags),*]),
                            &__oxdock_v,
                            &format!("{}() argument `${}`", #dsl_name, stringify!(#param)),
                        )?;
                        __oxdock_v
                    }
                }
            }
            // List-nested admission set: one check against
            // `LIST<member|...>`, then the vector narrows exactly like
            // a shaped list (the check already verified every
            // element, so the clone is infallible by construction).
            ParamKind::UnionList(members) => {
                let tags: Vec<TokenStream2> = members
                    .iter()
                    .map(|member| {
                        union_member_tag(member, true)
                            .expect("union members validated at parse time")
                    })
                    .collect();
                quote! {
                    {
                        let __oxdock_v = __oxdock_values.next().expect("arity checked above");
                        ::oxdock_core::check_value_at(
                            &::oxdock_core::TypeTag::ListOf(::std::sync::Arc::new(
                                ::oxdock_core::TypeTag::union(vec![#(#tags),*])
                            )),
                            &__oxdock_v,
                            &format!("{}() argument `${}`", #dsl_name, stringify!(#param)),
                        )?;
                        __oxdock_v.as_list().expect("check_value_at enforces LIST").clone()
                    }
                }
            }
            // Closed record: one check names missing and extra fields,
            // then the map narrows like every other MAP param.
            ParamKind::Record(fields) => {
                let tag = record_tag(fields);
                quote! {
                    {
                        let __oxdock_v = __oxdock_values.next().expect("arity checked above");
                        ::oxdock_core::check_value_at(
                            &(#tag),
                            &__oxdock_v,
                            &format!("{}() argument `${}`", #dsl_name, stringify!(#param)),
                        )?;
                        __oxdock_v.as_map().expect("check_value_at enforces MAP").clone()
                    }
                }
            }
            ParamKind::Shaped(shape) => {
                let tag = ParamKind::shape_tag(shape);
                let narrow = ParamKind::shape_narrow(shape, &quote! { __oxdock_v });
                quote! {
                    {
                        let __oxdock_v = __oxdock_values.next().expect("arity checked above");
                        #frozen_guard
                        ::oxdock_core::check_value_at(
                            &(#tag),
                            &__oxdock_v,
                            &format!("{}() argument `${}`", #dsl_name, stringify!(#param)),
                        )?;
                        #narrow
                    }
                }
            }
            ParamKind::Pipe => quote! {
                {
                    let __oxdock_v = __oxdock_values.next().expect("arity checked above");
                    match __oxdock_v.as_pipe_handle() {
                        Some(__oxdock_h) => __oxdock_h,
                        None => return Err(
                            ::oxdock_core::exec::diagnostics::func_arg_must_be_pipe(
                                #dsl_name,
                                stringify!(#param),
                                __oxdock_v.type_name(),
                            ),
                        ),
                    }
                }
            },
            ParamKind::Semaphore => quote! {
                {
                    let __oxdock_v = __oxdock_values.next().expect("arity checked above");
                    match __oxdock_v.as_semaphore() {
                        Some(__oxdock_h) => __oxdock_h,
                        None => return Err(
                            ::oxdock_core::exec::diagnostics::func_arg_must_be_semaphore(
                                #dsl_name,
                                stringify!(#param),
                                __oxdock_v.type_name(),
                            ),
                        ),
                    }
                }
            },
            ParamKind::Handle => quote! {
                {
                    let __oxdock_v = __oxdock_values.next().expect("arity checked above");
                    match __oxdock_v.as_handle() {
                        Some(__oxdock_h) => ::oxdock_core::HandleValue(__oxdock_h),
                        None => return Err(
                            ::oxdock_core::exec::diagnostics::func_arg_must_be_handle(
                                #dsl_name,
                                stringify!(#param),
                                __oxdock_v.type_name(),
                            ),
                        ),
                    }
                }
            },
            ParamKind::Custom(ty) => quote! {
                {
                    let __oxdock_v = __oxdock_values.next().expect("arity checked above");
                    match __oxdock_v
                        .read_heap::<#ty>(<#ty as ::oxdock_core::OxDockType>::descriptor())
                    {
                        Some(__oxdock_h) => __oxdock_h.clone(),
                        None => return Err(
                            ::oxdock_core::exec::diagnostics::func_arg_expects_custom(
                                #dsl_name,
                                stringify!(#param),
                                <#ty as ::oxdock_core::OxDockType>::descriptor().name,
                                __oxdock_v.type_name(),
                            ),
                        ),
                    }
                }
            },
        }
    }
}

/// Whether `ty` spells a bare (argument-less, unqualified) path
/// naming a candidate enum type: the only shape whose
/// `OxDockLiteralEnum` impl the `#[literal_enum]` extractor can
/// target. Builtin parameter types (`String`, `i64`, `Value`,
/// containers) never qualify.
fn is_bare_enum_path(ty: &Type) -> bool {
    let Type::Path(path) = ty else {
        return false;
    };
    if path.qself.is_some() {
        return false;
    }
    let Some(last) = path.path.segments.last() else {
        return false;
    };
    if !last.arguments.is_empty() {
        return false;
    }
    !matches!(
        last.ident.to_string().as_str(),
        "Value"
            | "String"
            | "i64"
            | "f64"
            | "bool"
            | "PipeHandle"
            | "HandleValue"
            | "Vec"
            | "BTreeMap"
            | "Arc"
            | "Option"
    )
}

/// Classify a `#[literal_enum]` parameter type before the generic
/// parameter grammar runs: a bare enum path, or `Option<E>` over
/// one. Anything else (`i64`, `bool`, `Value`, `Vec<E>`,
/// `BTreeMap<...>`, references) is `None`, and the caller fails
/// with a macro diagnostic instead of emitting trait projections
/// against a type that cannot implement the trait.
fn literal_enum_param_kind(ty: &Type) -> Option<ParamKind> {
    if let Type::Path(path) = ty
        && path.qself.is_none()
        && let Some(last) = path.path.segments.last()
        && last.ident == "Option"
        && let syn::PathArguments::AngleBracketed(args) = &last.arguments
        && args.args.len() == 1
        && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
        && is_bare_enum_path(inner)
    {
        return Some(ParamKind::LiteralEnumOption(Box::new(inner.clone())));
    }
    if is_bare_enum_path(ty) {
        return Some(ParamKind::LiteralEnum(Box::new(ty.clone())));
    }
    None
}

fn param_kind(ty: &Type) -> syn::Result<ParamKind> {
    if let Type::Path(path) = ty
        && let Some(last) = path.path.segments.last()
    {
        match last.ident.to_string().as_str() {
            "Value" => return Ok(ParamKind::Value),
            "String" => return Ok(ParamKind::String),
            "i64" => return Ok(ParamKind::Int),
            "f64" => return Ok(ParamKind::Float),
            "bool" => return Ok(ParamKind::Bool),
            "PipeHandle" => return Ok(ParamKind::Pipe),
            "HandleValue" => return Ok(ParamKind::Handle),
            "Arc" => {
                // Shared semaphore backends travel as `Arc<SemaphoreState>`,
                // read back with `as_semaphore` like pipes.
                if let syn::PathArguments::AngleBracketed(args) = &last.arguments
                    && args.args.len() == 1
                    && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
                    && let Type::Path(inner_path) = inner
                    && let Some(inner_last) = inner_path.path.segments.last()
                    && inner_last.ident == "SemaphoreState"
                    && inner_last.arguments.is_empty()
                {
                    return Ok(ParamKind::Semaphore);
                }
            }
            "Vec" => {
                if let Some(shape) = list_shape(last) {
                    return Ok(ParamKind::Shaped(shape));
                }
            }
            "BTreeMap" => {
                if let Some(shape) = map_shape(last) {
                    return Ok(ParamKind::Shaped(shape));
                }
            }
            _ => {
                // Custom handle payload: any other plain (argument-less)
                // type names an `OxDockType` payload read back through
                // its descriptor. Generic and reference spellings keep
                // the friendly error below. A misspelled builtin still
                // fails compilation inside the re-emitted function, so
                // the typo surfaces at the definition site either way.
                if last.arguments.is_empty() {
                    return Ok(ParamKind::Custom(Box::new(ty.clone())));
                }
            }
        }
    }
    Err(syn::Error::new_spanned(
        ty,
        "unsupported oxdock_func parameter type; expected Value, String, i64, f64, bool, PipeHandle, HandleValue, Arc<SemaphoreState>, Vec<...>, BTreeMap<String, Value>, or BTreeMap<String, String>",
    ))
}

/// Resolve `Vec<...>` to a shape: `Vec<Value>` collapses to bare
/// `List` (nothing to check below the word), anything else combines
/// `ListOf` over the element shape. Scalar numerics are rejected:
/// their extractors coerce, which has no meaning inside strict shape
/// checking.
fn list_shape(segment: &syn::PathSegment) -> Option<Shape> {
    if let syn::PathArguments::AngleBracketed(args) = &segment.arguments
        && args.args.len() == 1
        && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
        && let Type::Path(inner_path) = inner
        && let Some(inner_last) = inner_path.path.segments.last()
    {
        match inner_last.ident.to_string().as_str() {
            "Value" => return Some(Shape::List),
            "String" => return Some(Shape::ListOf(Box::new(Shape::Str))),
            "BTreeMap" => {
                if let Some(shape) = map_shape(inner_last) {
                    return Some(Shape::ListOf(Box::new(shape)));
                }
            }
            "Vec" => {
                if let Some(nested) = list_shape(inner_last) {
                    return Some(Shape::ListOf(Box::new(nested)));
                }
            }
            _ => {}
        }
    }
    None
}

/// Resolve `BTreeMap<String, Value>` to bare `Map` and
/// `BTreeMap<String, String>` to `MAP<STRING>`: the value type
/// recurses one level, so richer keys stay a macro error naming the
/// supported spellings.
fn map_shape(segment: &syn::PathSegment) -> Option<Shape> {
    if let syn::PathArguments::AngleBracketed(args) = &segment.arguments
        && args.args.len() == 2
    {
        let mut iter = args.args.iter();
        let (Some(syn::GenericArgument::Type(key)), Some(syn::GenericArgument::Type(value))) =
            (iter.next(), iter.next())
        else {
            return None;
        };
        if let Type::Path(key_path) = key
            && let Some(key_last) = key_path.path.segments.last()
            && key_last.ident == "String"
            && key_last.arguments.is_empty()
            && let Type::Path(value_path) = value
            && let Some(value_last) = value_path.path.segments.last()
            && value_last.arguments.is_empty()
        {
            match value_last.ident.to_string().as_str() {
                "Value" => return Some(Shape::Map),
                "String" => return Some(Shape::MapOf(Box::new(Shape::Str))),
                _ => {}
            }
        }
    }
    None
}

/// True when `ty` is written `&mut StepCtx<...>` (any generic arguments).
fn is_step_ctx(ty: &Type) -> bool {
    if let Type::Reference(reference) = ty
        && reference.mutability.is_some()
        && let Type::Path(path) = reference.elem.as_ref()
        && let Some(last) = path.path.segments.last()
    {
        return last.ident == "StepCtx";
    }
    false
}

/// Extract the manager parameter from `&mut StepCtx<M>` (however the path
/// is qualified): the token stream naming `M`, for reuse in the generated
/// registration signature.
fn manager_param_of(ty: &Type) -> syn::Result<TokenStream2> {
    let elem = match ty {
        Type::Reference(reference) => reference.elem.as_ref(),
        other => other,
    };
    if let Type::Path(path) = elem
        && let Some(last) = path.path.segments.last()
        && let syn::PathArguments::AngleBracketed(args) = &last.arguments
        && let Some(syn::GenericArgument::Type(first)) = args.args.first()
    {
        return Ok(quote! { #first });
    }
    Err(syn::Error::new_spanned(
        ty,
        "oxdock_func context must be `&mut StepCtx<P>` with an explicit manager parameter",
    ))
}

/// Collect `///` doc lines in source order.
fn doc_lines(attrs: &[syn::Attribute]) -> Vec<String> {
    let mut lines = Vec::new();
    for attr in attrs {
        if !attr.path().is_ident("doc") {
            continue;
        }
        if let Meta::NameValue(pair) = &attr.meta
            && let syn::Expr::Lit(lit) = &pair.value
            && let Lit::Str(text) = &lit.lit
        {
            // Strip only the single space after `///`, preserving any
            // further indentation so fenced examples keep their shape;
            // trailing whitespace is never significant. A full trim
            // here flattened every indented example body.
            let raw = text.value();
            let stripped = raw.strip_prefix(' ').unwrap_or(&raw);
            lines.push(stripped.trim_end().to_string());
        }
    }
    lines
}

/// Map one `#[options(...)]` value type name to its tag expression.
/// Options values are data (scalars and one-level collections);
/// handles never hide inside option maps. `|` forms an admission
/// set (`DURATION|STRING`); `MAP<SCALAR>` and `LIST<SCALAR>` shape one
/// level of collection. Members reuse the single-type grammar below,
/// so unions and collections spell no new names.
fn option_value_type(name: &str) -> syn::Result<TokenStream2> {
    let name = name.trim();
    if name.contains('|') {
        let mut members = Vec::new();
        for part in name.split('|') {
            members.push(option_single_value_type(part.trim())?);
        }
        if members.len() < 2 {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                "options unions need at least two members (`A|B`)",
            ));
        }
        return Ok(quote! { ::oxdock_core::TypeTag::union(vec![#(#members),*]) });
    }
    if let Some(inner) = name
        .strip_prefix(MAP_WORD)
        .and_then(|rest| rest.strip_prefix('<'))
        .and_then(|rest| rest.strip_suffix('>'))
    {
        let values = option_single_value_type(inner.trim())?;
        return Ok(quote! {
            ::oxdock_core::TypeTag::MapOf(::std::sync::Arc::new(#values))
        });
    }
    if let Some(inner) = name
        .strip_prefix(LIST_WORD)
        .and_then(|rest| rest.strip_prefix('<'))
        .and_then(|rest| rest.strip_suffix('>'))
    {
        let element = option_single_value_type(inner.trim())?;
        return Ok(quote! {
            ::oxdock_core::TypeTag::ListOf(::std::sync::Arc::new(#element))
        });
    }
    option_single_value_type(name)
}

/// Canonical option value words. Local copies because this macro crate
/// cannot depend on `oxdock-parser` (the parser depends on this crate).
/// They must stay identical to the parser `*_TYPE_NAME` constants.
const STRING_WORD: &str = "STRING";
const INT_WORD: &str = "INT";
const FLOAT_WORD: &str = "FLOAT";
const BOOL_WORD: &str = "BOOL";
const DURATION_WORD: &str = "DURATION";
const PATH_WORD: &str = "PATH";
const MAP_WORD: &str = "MAP";
const LIST_WORD: &str = "LIST";
const ANY_WORD: &str = "ANY";

/// Map one bare `#[options(...)]` value type name to its tag.
fn option_single_value_type(name: &str) -> syn::Result<TokenStream2> {
    match name {
        STRING_WORD => Ok(quote! { ::oxdock_core::TypeTag::String }),
        INT_WORD => Ok(quote! { ::oxdock_core::TypeTag::Int }),
        FLOAT_WORD => Ok(quote! { ::oxdock_core::TypeTag::Float }),
        BOOL_WORD => Ok(quote! { ::oxdock_core::TypeTag::Bool }),
        DURATION_WORD => Ok(quote! { ::oxdock_core::TypeTag::Duration }),
        PATH_WORD => Ok(quote! { ::oxdock_core::TypeTag::Path }),
        MAP_WORD => Ok(quote! { ::oxdock_core::TypeTag::Map }),
        LIST_WORD => Ok(quote! { ::oxdock_core::TypeTag::List }),
        ANY_WORD => Ok(quote! { ::oxdock_core::TypeTag::Any }),
        _ => Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "unknown options value type; expected STRING, INT, FLOAT, BOOL, DURATION, PATH, MAP, LIST, ANY, an A|B union, or MAP<SCALAR>/LIST<SCALAR>",
        )),
    }
}

/// Parse `#[record("name: TYPE", "opt?: TYPE", ...)]` into field
/// specs. A `?` suffix marks optional fields; anything else fails
/// naming the expected `name[?]: TYPE` shape. Types parse as Rust
/// type names (`String`, `Int`, `List<Map>`, unions nest through the
/// same member grammar), so record fields combine exactly like union
/// members.
fn parse_record_attr(attr: &syn::Attribute) -> syn::Result<Vec<RecordField>> {
    let items =
        attr.parse_args_with(syn::punctuated::Punctuated::<LitStr, Token![,]>::parse_terminated)?;
    if items.is_empty() {
        return Err(syn::Error::new_spanned(
            attr,
            "`#[record(...)]` needs at least one entry",
        ));
    }
    let mut specs = Vec::new();
    let mut seen = HashSet::new();
    for lit in items {
        let text = lit.value();
        let spanned = |msg: &str| syn::Error::new(lit.span(), msg);
        let (name_part, ty_part) = match text.split_once(':') {
            Some((name, ty)) => (name.trim(), ty.trim()),
            None => {
                return Err(spanned("expected `name: TYPE` (`?` marks optional fields)"));
            }
        };
        let (name, optional) = match name_part.strip_suffix('?') {
            Some(base) => (base.trim(), true),
            None => (name_part, false),
        };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(spanned("record field names are nonempty ASCII identifiers"));
        }
        if !seen.insert(name.to_string()) {
            return Err(spanned(&format!("duplicate record field `{name}`")));
        }
        let ty: Type = syn::parse_str(ty_part).map_err(|_| {
            spanned("record field type must be a Rust type name like String, Int, or List<Map>")
        })?;
        union_member_tag(&ty, true).map_err(|err| syn::Error::new(lit.span(), err.to_string()))?;
        specs.push(RecordField {
            name: name.to_string(),
            ty,
            optional,
        });
    }
    Ok(specs)
}

/// One `#[example(...)]` entry: a named executable snippet for the
/// generated reference. `fence_meta` carries the fence info string
/// when the example needs it (`expect_error:"..."`, `roots:unified`).
struct FnExample {
    name: String,
    code: String,
    fence_meta: Option<String>,
}

/// Parse `#[example(name = "...", code = "...", fence_meta = "...")]`.
/// `name` and `code` are required; `fence_meta` is optional. Unknown
/// keys fail naming the three legal ones, so typos cannot silently
/// become documentation.
fn parse_example_attr(attr: &Attribute) -> syn::Result<FnExample> {
    let mut name: Option<LitStr> = None;
    let mut code: Option<LitStr> = None;
    let mut fence_meta: Option<LitStr> = None;
    attr.parse_args_with(|input: ParseStream| {
        while !input.is_empty() {
            let key: Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            let value: LitStr = input.parse()?;
            match key.to_string().as_str() {
                "name" => name = Some(value),
                "code" => code = Some(value),
                "fence_meta" => fence_meta = Some(value),
                _ => {
                    return Err(syn::Error::new(
                        key.span(),
                        "unknown example key; expected name, code, or fence_meta",
                    ));
                }
            }
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(())
    })?;
    let Some(name) = name else {
        return Err(syn::Error::new_spanned(
            attr,
            "`#[example(...)]` needs `name = \"...\"`",
        ));
    };
    let Some(code) = code else {
        return Err(syn::Error::new_spanned(
            attr,
            "`#[example(...)]` needs `code = \"...\"`",
        ));
    };
    if name.value().trim().is_empty() {
        return Err(syn::Error::new(name.span(), "example names are nonempty"));
    }
    if code.value().trim().is_empty() {
        return Err(syn::Error::new(code.span(), "example code is nonempty"));
    }
    Ok(FnExample {
        name: name.value(),
        // Attribute strings cannot call `indoc!`, so dedent here:
        // bodies indent naturally under the attribute while fences
        // render flush like command examples.
        code: dedent_code(&code.value()),
        fence_meta: fence_meta.map(|lit| lit.value()),
    })
}

/// Strip one leading newline plus the common indentation of
/// non-blank lines (`indoc!` semantics for attribute bodies, which
/// cannot invoke the macro). Blank lines keep no indentation.
/// Prefix stripping never panics: every non-blank line carries at
/// least the minimum run by construction.
fn dedent_code(code: &str) -> String {
    let mut lines: Vec<&str> = code.split('\n').collect();
    if lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    let min = lines
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start_matches(' ').len())
        .min()
        .unwrap_or(0);
    let prefix = " ".repeat(min);
    lines
        .iter()
        .map(|line| {
            if line.trim().is_empty() {
                String::new()
            } else {
                line.strip_prefix(prefix.as_str())
                    .unwrap_or(line)
                    .to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parse `#[options("key: TYPE", "opt?: TYPE = default", ...)]` into
/// specs. A `?` suffix marks optional keys (defaults need it);
/// anything else fails naming the expected `name[?]: TYPE` shape.
/// An empty list (`#[options()]`) declares a reserved-but-keyless
/// `MAP`: every passed key fails, documenting the reservation in the
/// metadata instead of a hand-built entry.
fn parse_options_attr(attr: &syn::Attribute) -> syn::Result<Vec<OptSpec>> {
    let items =
        attr.parse_args_with(syn::punctuated::Punctuated::<LitStr, Token![,]>::parse_terminated)?;
    let mut specs = Vec::new();
    let mut seen = HashSet::new();
    for lit in items {
        let text = lit.value();
        let spanned = |msg: &str| syn::Error::new(lit.span(), msg);
        let (head, default) = match text.split_once('=') {
            Some((head, default)) => {
                let default = default.trim();
                if default.is_empty() {
                    return Err(spanned("option default must not be empty"));
                }
                (head, Some(default.to_string()))
            }
            None => (text.as_str(), None),
        };
        let (name_part, ty_part) = match head.split_once(':') {
            Some((name, ty)) => (name.trim(), ty.trim()),
            None => {
                return Err(spanned(
                    "expected `name: TYPE` (`?` marks optional keys, `= default` records defaults)",
                ));
            }
        };
        let (name, optional) = match name_part.strip_suffix('?') {
            Some(base) => (base.trim(), true),
            None => (name_part, false),
        };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(spanned("option names are nonempty ASCII identifiers"));
        }
        if default.is_some() && !optional {
            return Err(spanned(
                "option defaults need `?`: required keys have no default",
            ));
        }
        if !seen.insert(name.to_string()) {
            return Err(spanned(&format!("duplicate option `{name}`")));
        }
        let ty = option_value_type(ty_part)
            .map_err(|err| syn::Error::new(lit.span(), err.to_string()))?;
        specs.push(OptSpec {
            name: name.to_string(),
            optional,
            ty,
            default,
        });
    }
    Ok(specs)
}

fn expand_func(options: FuncOptions, func: ItemFn) -> syn::Result<TokenStream2> {
    if func.sig.asyncness.is_some() {
        return Err(syn::Error::new_spanned(
            func.sig.fn_token,
            "oxdock_func does not support async functions",
        ));
    }
    if matches!(func.sig.output, syn::ReturnType::Default) {
        return Err(syn::Error::new_spanned(
            &func.sig,
            "oxdock_func functions must return Result<Value>",
        ));
    }

    let ident = func.sig.ident.clone();
    let dsl_name = options
        .name
        .unwrap_or_else(|| ident.to_string().to_uppercase());
    if !is_upper_ident(&dsl_name) {
        return Err(syn::Error::new_spanned(
            &func.sig.ident,
            "oxdock_func name must be an uppercase identifier (ASCII upper, digits, _)",
        ));
    }
    // Registration marker: a unit struct in the type namespace (no collision
    // with the function itself), deriving its name from the Rust identifier.
    // Users group it into a `HostModule` and never name an internal.
    let marker_ident = format_ident!("{}", to_upper_camel_case(&ident.to_string()));
    let marker_docs = format!("Registration marker for `{dsl_name}`: group into a `HostModule`.");
    let (impl_generics, _, _) = func.sig.generics.split_for_impl();

    // Split the context parameter (when present) from DSL parameters.
    // The declaration pattern (`mut cx`, if written) stays on the wrapper
    // signature, but the invocation uses the bare identifier: `mut` in call
    // argument position is invalid Rust.
    let mut inputs = func.sig.inputs.iter();
    let mut cx_pat: Option<TokenStream2> = None;
    let mut cx_ident: Option<syn::Ident> = None;
    let mut cx_ty: Option<TokenStream2> = None;
    let mut manager_param: Option<TokenStream2> = None;
    if !options.pure {
        let first = inputs.next().ok_or_else(|| {
            syn::Error::new_spanned(
                &func.sig,
                "oxdock_func functions take `cx: &mut StepCtx<P>` first (or pass pure)",
            )
        })?;
        if let FnArg::Typed(typed) = first
            && is_step_ctx(&typed.ty)
            && let Pat::Ident(binding) = typed.pat.as_ref()
        {
            let pat = typed.pat.as_ref();
            let ty = typed.ty.as_ref();
            cx_pat = Some(quote! { #pat });
            cx_ident = Some(binding.ident.clone());
            cx_ty = Some(quote! { #ty });
            manager_param = Some(manager_param_of(ty)?);
        } else {
            return Err(syn::Error::new_spanned(
                first,
                "oxdock_func functions take `cx: &mut StepCtx<P>` first as a plain binding (or pass pure)",
            ));
        }
    }

    let mut params = Vec::new();
    for arg in inputs {
        let FnArg::Typed(typed) = arg else {
            return Err(syn::Error::new_spanned(
                arg,
                "oxdock_func does not support receiver arguments",
            ));
        };
        if options.pure && is_step_ctx(&typed.ty) {
            return Err(syn::Error::new_spanned(
                arg,
                "pure oxdock_func functions take no StepCtx; drop pure or drop the context",
            ));
        }
        let Pat::Ident(binding) = typed.pat.as_ref() else {
            return Err(syn::Error::new_spanned(
                &typed.pat,
                "oxdock_func parameters must be plain bindings",
            ));
        };
        let mut allowed: Option<Vec<String>> = None;
        let mut options: Option<Vec<OptSpec>> = None;
        let mut union_members: Option<Vec<Type>> = None;
        let mut record_fields: Option<Vec<RecordField>> = None;
        let mut reject_frozen = false;
        let mut omittable = false;
        let mut literal_enum = false;
        for attr in &typed.attrs {
            if attr.path().is_ident("values") {
                let parsed = attr.parse_args_with(
                    syn::punctuated::Punctuated::<LitStr, Token![,]>::parse_terminated,
                )?;
                let values: Vec<String> = parsed.into_iter().map(|lit| lit.value()).collect();
                if values.is_empty() {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "`#[values(...)]` needs at least one value",
                    ));
                }
                allowed = Some(values);
            } else if attr.path().is_ident("options") {
                options = Some(parse_options_attr(attr)?);
            } else if attr.path().is_ident("union") {
                let parsed = attr.parse_args_with(
                    syn::punctuated::Punctuated::<Type, Token![,]>::parse_terminated,
                )?;
                let members: Vec<Type> = parsed.into_iter().collect();
                if members.len() < 2 {
                    return Err(syn::Error::new_spanned(
                        attr,
                        "`#[union(...)]` needs at least two members",
                    ));
                }
                // Member validation runs below, once the Rust type is
                // known: `Value` params reject top-level `Any`, while
                // `Vec<Value>` params allow it below `LIST`.
                union_members = Some(members);
            } else if attr.path().is_ident("record") {
                record_fields = Some(parse_record_attr(attr)?);
            } else if attr.path().is_ident("optional") {
                attr.meta.require_path_only().map_err(|_| {
                    syn::Error::new_spanned(attr, "`#[optional]` takes no arguments")
                })?;
                omittable = true;
            } else if attr.path().is_ident("reject_frozen") {
                attr.meta.require_path_only().map_err(|_| {
                    syn::Error::new_spanned(attr, "`#[reject_frozen]` takes no arguments")
                })?;
                reject_frozen = true;
            } else if attr.path().is_ident("literal_enum") {
                attr.meta.require_path_only().map_err(|_| {
                    syn::Error::new_spanned(attr, "`#[literal_enum]` takes no arguments")
                })?;
                literal_enum = true;
            }
        }
        // `#[literal_enum]` classifies first: `Option<E>` is not a
        // supported generic in the plain grammar, and accepting any
        // other type here would emit `<T as OxDockLiteralEnum>`
        // projections rustc rejects with no macro diagnostic.
        let mut kind = if literal_enum {
            if reject_frozen
                || union_members.is_some()
                || allowed.is_some()
                || options.is_some()
                || record_fields.is_some()
            {
                return Err(syn::Error::new_spanned(
                    &typed.ty,
                    "`#[literal_enum]` stands alone: no `#[union(...)]`, `#[values(...)]`, `#[options(...)]`, `#[record(...)]`, or `#[reject_frozen]` on the same parameter",
                ));
            }
            match literal_enum_param_kind(&typed.ty) {
                Some(kind @ ParamKind::LiteralEnum(_)) => {
                    if omittable {
                        return Err(syn::Error::new_spanned(
                            &typed.ty,
                            "`#[optional]` with `#[literal_enum]` needs an `Option<E>` parameter: omission yields `None`",
                        ));
                    }
                    kind
                }
                Some(kind @ ParamKind::LiteralEnumOption(_)) => kind,
                _ => {
                    return Err(syn::Error::new_spanned(
                        &typed.ty,
                        "`#[literal_enum]` needs an enum parameter implementing OxDockLiteralEnum (a bare enum type, or `Option<E>`), not this type",
                    ));
                }
            }
        } else {
            param_kind(&typed.ty)?
        };
        if let Some(fields) = record_fields {
            if union_members.is_some() || allowed.is_some() || options.is_some() {
                return Err(syn::Error::new_spanned(
                    &typed.ty,
                    "`#[record(...)]` stands alone: no `#[union(...)]`, `#[values(...)]`, or `#[options(...)]` on the same parameter",
                ));
            }
            if !matches!(kind, ParamKind::Shaped(Shape::Map)) {
                return Err(syn::Error::new_spanned(
                    &typed.ty,
                    "`#[record(...)]` needs a BTreeMap<String, Value> parameter; the body reads the narrowed map directly",
                ));
            }
            kind = ParamKind::Record(fields);
        }
        if let Some(members) = union_members {
            if matches!(kind, ParamKind::Value) {
                for member in &members {
                    union_member_tag(member, false)
                        .map_err(|err| syn::Error::new_spanned(member, err.to_string()))?;
                }
                kind = ParamKind::Union(members);
            } else if matches!(kind, ParamKind::Shaped(Shape::List)) {
                // `#[union]` on `Vec<Value>`: members sit below
                // `LIST`, so `Any` members are allowed and validation
                // runs nested.
                for member in &members {
                    union_member_tag(member, true)
                        .map_err(|err| syn::Error::new_spanned(member, err.to_string()))?;
                }
                kind = ParamKind::UnionList(members);
            } else {
                return Err(syn::Error::new_spanned(
                    &typed.ty,
                    "`#[union(...)]` needs a Value parameter or a Vec<Value> parameter; the body narrows the admitted word explicitly",
                ));
            }
        }
        if allowed.is_some() && !matches!(kind, ParamKind::String) {
            return Err(syn::Error::new_spanned(
                &typed.ty,
                "`#[values(...)]` needs a STRING parameter",
            ));
        }
        if options.is_some() && !matches!(kind, ParamKind::Shaped(Shape::Map)) {
            return Err(syn::Error::new_spanned(
                &typed.ty,
                "`#[options(...)]` needs a MAP parameter",
            ));
        }
        if reject_frozen
            && !matches!(
                kind,
                ParamKind::Shaped(_) | ParamKind::Value | ParamKind::Record(_)
            )
        {
            return Err(syn::Error::new_spanned(
                &typed.ty,
                "`#[reject_frozen]` needs a MAP, LIST, or Value parameter; frozen buffers only exist on containers",
            ));
        }
        if omittable && options.is_none() && !matches!(kind, ParamKind::LiteralEnumOption(_)) {
            return Err(syn::Error::new_spanned(
                &typed.ty,
                "`#[optional]` needs `#[options(...)]` on the same parameter (only options MAPs and `Option<E>` literal enums may be omitted)",
            ));
        }
        // Per-parameter `///` docs ride the parameter itself: no
        // section to parse, no names to match (position is identity),
        // so prose cannot vary in structure. They pass through to
        // the re-emitted function untouched.
        let param_docs = doc_lines(&typed.attrs).join("\n");
        params.push(Param {
            ident: binding.ident.clone(),
            kind,
            allowed,
            options,
            reject_frozen,
            optional: omittable,
            docs: param_docs,
        });
    }
    // Optional params must trail, mirroring run-start validation at
    // expansion time: omission fills from the end, so a required
    // param after an omittable one could never receive its value.
    if let Some(pos) = params.iter().position(|p| p.optional)
        && params[pos + 1..].iter().any(|p| !p.optional)
    {
        return Err(syn::Error::new(
            params[pos].ident.span(),
            "optional params must trail: no required param may follow an `#[optional]` one",
        ));
    }
    // `#[values(...)]`, `#[options(...)]`, `#[union(...)]`,
    // `#[record(...)]`, `#[reject_frozen]`, `#[literal_enum]`, `#[optional]`, and per-parameter `///` docs
    // are macro input, not real attributes: strip them so the
    // re-emitted function compiles (`doc` is not a legal parameter
    // attribute for rustc) without unknown-attribute errors. The
    // prose lives on in the emitted metadata. All other parameter
    // attributes pass through untouched.
    let mut emitted = func.clone();
    for arg in &mut emitted.sig.inputs {
        if let FnArg::Typed(typed) = arg {
            typed.attrs.retain(|attr| {
                !attr.path().is_ident("values")
                    && !attr.path().is_ident("options")
                    && !attr.path().is_ident("union")
                    && !attr.path().is_ident("record")
                    && !attr.path().is_ident("reject_frozen")
                    && !attr.path().is_ident("literal_enum")
                    && !attr.path().is_ident("optional")
                    && !attr.path().is_ident("doc")
            });
        }
    }
    // `#[example(...)]` is macro input too: parse every entry off the
    // item, then strip the attributes so rustc never sees them.
    let mut fn_examples = Vec::new();
    for attr in &func.attrs {
        if attr.path().is_ident("example") {
            fn_examples.push(parse_example_attr(attr)?);
        }
    }
    emitted
        .attrs
        .retain(|attr| !attr.path().is_ident("example"));

    let arity = params.len();
    let param_names: Vec<&syn::Ident> = params.iter().map(|p| &p.ident).collect();
    let docs = doc_lines(&func.attrs);
    let mut param_metas = Vec::new();
    let mut options_statics = Vec::new();
    // Options statics live inside `registration()`, not at module
    // scope: each function body is its own namespace, so positional
    // names can never collide and no name is ever constructed from
    // function or parameter strings.
    for (option_idx, p) in params.iter().enumerate() {
        let name = p.ident.to_string();
        // Options-bearing MAPs declare bare `MAP`: the key detail
        // lives in `options` (rendered as a record, checked by
        // `check_options`), and run-start validation admits only
        // bare `MAP` for omittable params, like every hand-built
        // entry. The extractor still enforces MAP below.
        let kind = if p.options.is_some() {
            quote! { Some(::oxdock_core::TypeTag::Map) }
        } else if let Some(values) = &p.allowed {
            // A closed value set declares its literal union, so
            // metadata, static checking, and MCP schemas all read
            // the set from the tag itself.
            let lits: Vec<TokenStream2> = values
                .iter()
                .map(|value| {
                    let lit = LitStr::new(value, proc_macro2::Span::call_site());
                    quote! { #lit.to_string() }
                })
                .collect();
            quote! {
                Some(::oxdock_core::TypeTag::literal_union(vec![#(#lits),*]))
            }
        } else {
            p.kind.type_path()
        };
        let is_optional = p.optional;
        let param_docs = LitStr::new(&p.docs, proc_macro2::Span::call_site());
        let allowed = match (&p.allowed, &p.kind) {
            (Some(values), _) => {
                let lits: Vec<LitStr> = values
                    .iter()
                    .map(|value| LitStr::new(value, proc_macro2::Span::call_site()))
                    .collect();
                quote! { Some(&[#(#lits),*]) }
            }
            // `#[literal_enum]` parameters carry the same closed-set
            // metadata as `#[values(...)]`, read from the trait's
            // `VARIANTS` so the two spellings stay uniform.
            (None, ParamKind::LiteralEnum(ty) | ParamKind::LiteralEnumOption(ty)) => quote! {
                Some(<#ty as ::oxdock_core::OxDockLiteralEnum>::VARIANTS)
            },
            (None, _) => quote! { None },
        };
        let options_meta = match &p.options {
            Some(specs) => {
                let static_ident = format_ident!("__OXDOCK_OPTIONS_{option_idx}");
                let count = specs.len();
                let mut entries = Vec::new();
                for spec in specs {
                    let key = LitStr::new(&spec.name, proc_macro2::Span::call_site());
                    let ty = &spec.ty;
                    let required = !spec.optional;
                    let default = match &spec.default {
                        Some(text) => {
                            let lit = LitStr::new(text, proc_macro2::Span::call_site());
                            quote! { Some(#lit) }
                        }
                        None => quote! { None },
                    };
                    entries.push(quote! {
                        ::oxdock_core::ParamOption {
                            name: #key,
                            value: #ty,
                            required: #required,
                            default: #default,
                        }
                    });
                }
                // Lazy static: option values combine into unions at runtime
                // (`TypeTag::union` allocates), which a plain `static`
                // array cannot hold. Deref coercion still yields the
                // `&[ParamOption]` slice the metadata and the key check
                // share, so one emission covers both scalar and union
                // values with no bifurcated shape.
                options_statics.push(quote! {
                    static #static_ident: ::std::sync::LazyLock<[::oxdock_core::ParamOption; #count]> =
                        ::std::sync::LazyLock::new(|| [#(#entries),*]);
                });
                // Explicit slice: struct fields are not coercion sites,
                // so the `&LazyLock` never derefs by itself here.
                quote! { Some(#static_ident.as_slice()) }
            }
            None => quote! { None },
        };
        param_metas.push(quote! {
            ::oxdock_core::FuncParam {
                name: #name.to_string(),
                param_type: #kind,
                allowed: #allowed,
                docs: #param_docs,
                options: #options_meta,
                // `#[optional]` trailing options MAPs render `$name?`;
                // everything else stays required.
                optional: #is_optional,
            }
        });
    }
    let unpacks: Vec<TokenStream2> = params
        .iter()
        .enumerate()
        .map(|(option_idx, p)| {
            let name = &p.ident;
            let extract = p
                .kind
                .extractor(name, &dsl_name, p.allowed.as_deref(), p.reject_frozen);
            // Options-bearing MAP params validate their keys against the
            // same static the metadata renders: unknown keys fail here,
            // in the wrapper, so bodies never re-check them. The binding
            // is already a map (the extractor enforces MAP), so the check
            // takes it directly with no value round-trip.
            let check = match &p.options {
                Some(_) => {
                    let static_ident = format_ident!("__OXDOCK_OPTIONS_{option_idx}");
                    quote! {
                        ::oxdock_core::check_options(&#name, #static_ident.as_slice(), #dsl_name)?;
                    }
                }
                None => quote! {},
            };
            quote! {
                let #name = #extract;
                #check
            }
        })
        .collect();
    let values_iter = if params.is_empty() {
        quote! { let _ = __oxdock_values; }
    } else {
        quote! { let mut __oxdock_values = __oxdock_values.into_iter(); }
    };

    let summary = options.summary.unwrap_or_else(|| {
        docs.iter()
            .find(|line| !line.is_empty())
            .cloned()
            .unwrap_or_default()
    });
    let docs_text = docs.join("\n");
    let returns = options
        .returns
        .map(|expr| quote! { Some(#expr) })
        .unwrap_or(quote! { None });
    // Executable examples: one `Example` per `#[example(...)]`,
    // emitted as a static slice into the metadata. No entry means
    // an empty slice, never `None`: absence is visible, not hidden.
    let example_metas: Vec<TokenStream2> = fn_examples
        .iter()
        .map(|example| {
            let name = LitStr::new(&example.name, proc_macro2::Span::call_site());
            let code = LitStr::new(&example.code, proc_macro2::Span::call_site());
            let fence_meta = match &example.fence_meta {
                Some(meta) => {
                    let lit = LitStr::new(meta, proc_macro2::Span::call_site());
                    quote! { Some(#lit) }
                }
                None => quote! { None },
            };
            quote! {
                ::oxdock_core::Example {
                    name: #name,
                    fence_meta: #fence_meta,
                    code: #code,
                }
            }
        })
        .collect();

    // Required count: total params minus the trailing `#[optional]`
    // run. Omission fills from the end with empty MAPs, so the check
    // below names the same range `fill_optional_args` enforces for
    // hand-built entries.
    let required = arity - params.iter().rev().take_while(|p| p.optional).count();
    // Per-trailing-parameter fillers, in declaration order: options
    // MAPs fill `{}`, optional literal enums fill `NULL` (their
    // extractor reads it as `None`).
    let fill_code: Vec<TokenStream2> = params
        .iter()
        .enumerate()
        .skip(required)
        .map(|(pos, p)| {
            let filler = if matches!(p.kind, ParamKind::LiteralEnumOption(_)) {
                quote! { ::oxdock_core::Value::null() }
            } else {
                quote! { ::oxdock_core::Value::map(::std::collections::BTreeMap::new()) }
            };
            quote! {
                if __oxdock_values.len() == #pos {
                    __oxdock_values.push(#filler);
                }
            }
        })
        .collect();
    let arity_check = if required == arity {
        quote! {
            if __oxdock_values.len() != #arity {
                return Err(
                    ::oxdock_core::exec::diagnostics::func_arg_arity_exact(
                        #dsl_name,
                        #arity,
                        __oxdock_values.len(),
                    ),
                );
            }
        }
    } else {
        quote! {
            if __oxdock_values.len() < #required || __oxdock_values.len() > #arity {
                return Err(
                    ::oxdock_core::exec::diagnostics::func_arg_arity_range(
                        #dsl_name,
                        #required,
                        #arity,
                        __oxdock_values.len(),
                    ),
                );
            }
            // Only trailing optionals can be missing (expansion
            // enforced above), so every gap fills its neutral value.
            let mut __oxdock_values = __oxdock_values;
            #(#fill_code)*
        }
    };

    // The entry point closes over nothing: arity check, unpack, then the
    // original function. A closure keeps it out of the namespace entirely;
    // the original function stays directly callable and unit testable.
    let invoke = match (cx_pat, cx_ident, cx_ty) {
        (Some(pat), Some(cx), Some(ty)) => quote! {
            |#pat: #ty,
             __oxdock_values: Vec<::oxdock_core::Value>|
             -> ::oxdock_core::DiagnosticResult<::oxdock_core::Value> {
                #arity_check
                #values_iter
                #(#unpacks)*
                #ident(#cx, #(#param_names),*)
            }
        },
        _ => quote! {
            |__oxdock_values: Vec<::oxdock_core::Value>|
             -> ::oxdock_core::DiagnosticResult<::oxdock_core::Value> {
                #arity_check
                #values_iter
                #(#unpacks)*
                #ident(#(#param_names),*)
            }
        },
    };

    if options.rpn && options.pure {
        return Err(syn::Error::new_spanned(
            &func.sig.ident,
            "pure oxdock_func functions already run on the math path; drop rpn",
        ));
    }
    if options.template.is_some() && manager_param.is_none() {
        return Err(syn::Error::new_spanned(
            &func.sig.ident,
            "template projection needs a stateful function; pure functions already run in templates",
        ));
    }
    let kind = if manager_param.is_some() {
        quote! { ::oxdock_core::FuncKind::HostCtx }
    } else {
        quote! { ::oxdock_core::FuncKind::HostPure }
    };
    let rpn = options.pure || options.rpn;
    let meta = quote! {
        ::oxdock_core::FuncMeta {
            name: #dsl_name.to_string(),
            // Assigned at registration (`register_module` / builtins):
            // markers never know their module.
            module: String::new(),
            kind: #kind,
            params: Some(vec![#(#param_metas),*]),
            returns: #returns,
            rpn: #rpn,
            summary: #summary,
            docs: #docs_text,
            examples: &[#(#example_metas),*],
        }
    };

    // One `OxDockFn` impl per function. Stateful entries reuse the original
    // generics with the manager bound enforced; pure entries mint a fresh
    // manager parameter (pure functions take no generics of their own,
    // since a generic entry point could never form a function pointer).
    // A `template` projection adds a pure adapter sharing the arity check
    // and extractors, so the template path enforces exactly what the
    // stateful path enforces; the twin answers strings and bails on
    // words needing step IO.
    let export = match manager_param {
        Some(manager) => {
            let mut extended = func.sig.generics.clone();
            let bound: syn::WherePredicate =
                syn::parse_quote!(#manager: ::oxdock_core::ProcessManager);
            extended
                .where_clause
                .get_or_insert_with(|| syn::WhereClause {
                    where_token: Default::default(),
                    predicates: Default::default(),
                })
                .predicates
                .push(bound);
            let (_, _, extended_where) = extended.split_for_impl();
            let template_arm = match &options.template {
                Some(twin) => {
                    let invoke_template = quote! {
                        |__oxdock_values: Vec<::oxdock_core::Value>|
                        -> ::oxdock_core::DiagnosticResult<::oxdock_core::Value> {
                            #arity_check
                            #values_iter
                            #(#unpacks)*
                            #twin(#(#param_names),*)
                        }
                    };
                    quote! {
                        let template: ::oxdock_core::PureFn =
                            ::std::sync::Arc::new(#invoke_template);
                        ::oxdock_core::HostRegistration::Both {
                            name: #dsl_name.to_string(),
                            meta: #meta,
                            func,
                            template,
                        }
                    }
                }
                None => quote! {
                    ::oxdock_core::HostRegistration::Stateful {
                        name: #dsl_name.to_string(),
                        meta: #meta,
                        func,
                    }
                },
            };
            quote! {
                #[doc = #marker_docs]
                pub struct #marker_ident;

                impl #impl_generics ::oxdock_core::OxDockFn<#manager> for #marker_ident
                #extended_where
                {
                    fn registration() -> ::oxdock_core::HostRegistration<#manager> {
                        #(#options_statics)*
                        let func: ::oxdock_core::NativeFn<#manager> =
                            ::std::sync::Arc::new(#invoke);
                        #template_arm
                    }
                }
            }
        }
        None => {
            if !func.sig.generics.params.is_empty() {
                return Err(syn::Error::new_spanned(
                    &func.sig.generics,
                    "pure oxdock_func functions take no generics; drop pure or drop the type parameters",
                ));
            }
            quote! {
                #[doc = #marker_docs]
                pub struct #marker_ident;

                impl<P: ::oxdock_core::ProcessManager> ::oxdock_core::OxDockFn<P>
                    for #marker_ident
                {
                    fn registration() -> ::oxdock_core::HostRegistration<P> {
                        #(#options_statics)*
                        let func: ::oxdock_core::PureFn =
                            ::std::sync::Arc::new(#invoke);
                        ::oxdock_core::HostRegistration::Pure {
                            name: #dsl_name.to_string(),
                            meta: #meta,
                            func,
                        }
                    }
                }
            }
        }
    };

    Ok(quote! {
        #emitted

        #export
    })
}

/// `#[oxdock_type]` implementation. See the crate docs for the contract.
fn expand_oxdock_enum(attr: TokenStream, item: TokenStream) -> syn::Result<TokenStream2> {
    expand_oxdock_enum_inner(TokenStream2::from(attr), TokenStream2::from(item))
}

/// Token-stream-generic core of [`expand_oxdock_enum`]: the entry
/// point above converts the compiler's streams, tests drive this
/// core with `proc_macro2` streams (which, unlike
/// `proc_macro::TokenStream`, can be built outside macro expansion).
fn expand_oxdock_enum_inner(attr: TokenStream2, item: TokenStream2) -> syn::Result<TokenStream2> {
    let options = syn::parse2::<EnumOptions>(attr)?;
    let mut target = syn::parse2::<syn::ItemEnum>(item)?;
    if !target.generics.params.is_empty() || target.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(
            &target.ident,
            "oxdock_enum does not support generic enums",
        ));
    }
    if target.variants.is_empty() {
        return Err(syn::Error::new_spanned(
            &target.ident,
            "oxdock_enum needs at least one variant",
        ));
    }
    let mut spellings: Vec<(syn::Ident, String)> = Vec::with_capacity(target.variants.len());
    let mut seen: HashSet<String> = HashSet::new();
    for variant in target.variants.iter_mut() {
        if !matches!(variant.fields, syn::Fields::Unit) {
            return Err(syn::Error::new_spanned(
                &variant.ident,
                "oxdock_enum supports unit variants only",
            ));
        }
        let mut override_name: Option<String> = None;
        let mut index = 0;
        while index < variant.attrs.len() {
            if variant.attrs[index].path().is_ident("oxdock_enum") {
                let attr = variant.attrs.remove(index);
                if override_name.is_some() {
                    return Err(syn::Error::new_spanned(
                        &attr,
                        "duplicate `#[oxdock_enum(name = \"...\")]` on one variant",
                    ));
                }
                override_name = Some(attr.parse_args::<VariantNameArg>()?.name);
            } else {
                index += 1;
            }
        }
        let spelling = override_name
            .unwrap_or_else(|| rename_variant(&variant.ident.to_string(), options.rename_all));
        if spelling.is_empty() {
            return Err(syn::Error::new_spanned(
                &variant.ident,
                "oxdock_enum variant spelling must not be empty",
            ));
        }
        if !seen.insert(spelling.clone()) {
            return Err(syn::Error::new_spanned(
                &variant.ident,
                format!("oxdock_enum duplicate literal `{spelling}`"),
            ));
        }
        spellings.push((variant.ident.clone(), spelling));
    }
    let enum_ident = target.ident.clone();
    let lits: Vec<LitStr> = spellings
        .iter()
        .map(|(_, spelling)| LitStr::new(spelling, proc_macro2::Span::call_site()))
        .collect();
    let variants: Vec<&syn::Ident> = spellings.iter().map(|(ident, _)| ident).collect();
    Ok(quote! {
        #target

        impl ::oxdock_core::OxDockLiteralEnum for #enum_ident {
            const VARIANTS: &'static [&'static str] = &[#(#lits),*];

            fn from_literal(value: &str) -> Option<Self> {
                match value {
                    #(#lits => Some(Self::#variants),)*
                    _ => None,
                }
            }

            fn to_literal(self) -> &'static str {
                match self {
                    #(Self::#variants => #lits,)*
                }
            }
        }

        impl #enum_ident {
            /// Admitted OxDock literals, one per variant.
            pub const LITERALS: &'static [&'static str] =
                <Self as ::oxdock_core::OxDockLiteralEnum>::VARIANTS;

            /// The closed-set OxDock type naming exactly `LITERALS`.
            pub fn oxdock_type_tag() -> ::oxdock_core::TypeTag {
                <Self as ::oxdock_core::OxDockLiteralEnum>::literal_union_tag()
            }
        }
    })
}

/// Per-variant spelling override (`#[oxdock_enum(name = "...")]`).
struct VariantNameArg {
    name: String,
}

impl Parse for VariantNameArg {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let key: Ident = input.parse()?;
        if key != "name" {
            return Err(syn::Error::new(
                key.span(),
                "oxdock_enum variant option must be name = \"...\"",
            ));
        }
        input.parse::<Token![=]>()?;
        let value: LitStr = input.parse()?;
        Ok(VariantNameArg {
            name: value.value(),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RenameAll {
    SnakeCase,
    Lowercase,
    KebabCase,
    Exact,
}

struct EnumOptions {
    rename_all: RenameAll,
}

impl Parse for EnumOptions {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut rename_all = RenameAll::SnakeCase;
        let mut seen_rename_all = false;
        while !input.is_empty() {
            let key: Ident = input.parse()?;
            if key != "rename_all" {
                return Err(syn::Error::new(
                    key.span(),
                    "unknown oxdock_enum option; expected rename_all",
                ));
            }
            if seen_rename_all {
                return Err(syn::Error::new(
                    key.span(),
                    "duplicate oxdock_enum rename_all option",
                ));
            }
            seen_rename_all = true;
            input.parse::<Token![=]>()?;
            let value: LitStr = input.parse()?;
            rename_all = match value.value().as_str() {
                "snake_case" => RenameAll::SnakeCase,
                "lowercase" => RenameAll::Lowercase,
                "kebab-case" => RenameAll::KebabCase,
                "exact" => RenameAll::Exact,
                other => {
                    return Err(syn::Error::new(
                        value.span(),
                        format!(
                            "unknown oxdock_enum rename_all `{other}`; expected snake_case, lowercase, kebab-case, or exact"
                        ),
                    ));
                }
            };
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(EnumOptions { rename_all })
    }
}

/// Spell one variant under a rename rule. `snake_case` splits
/// capitals the way Rust identifiers read (`FailOnDuplicate` becomes
/// `fail_on_duplicate`, acronym runs stay one word).
fn rename_variant(ident: &str, rule: RenameAll) -> String {
    match rule {
        RenameAll::Exact => ident.to_string(),
        RenameAll::Lowercase => ident.to_ascii_lowercase(),
        RenameAll::KebabCase => to_snake_case(ident).replace('_', "-"),
        RenameAll::SnakeCase => to_snake_case(ident),
    }
}

fn to_snake_case(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(name.len() + 4);
    for (idx, ch) in chars.iter().enumerate() {
        if ch.is_ascii_uppercase() {
            let prev = idx.checked_sub(1).map(|prev_idx| chars[prev_idx]);
            let next = chars.get(idx + 1);
            let boundary = idx > 0
                && (matches!(prev, Some(p) if p.is_ascii_lowercase() || p.is_ascii_digit())
                    || (matches!(prev, Some(p) if p.is_ascii_uppercase())
                        && matches!(next, Some(n) if n.is_ascii_lowercase())));
            if boundary {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(*ch);
        }
    }
    out
}

fn expand_oxdock_type(attr: TokenStream, item: TokenStream) -> syn::Result<TokenStream2> {
    let options = syn::parse::<TypeOptions>(attr)?;
    let target = syn::parse::<syn::ItemStruct>(item)?;
    expand_type(options, target)
}

struct TypeOptions {
    name: String,
    summary: Option<String>,
    crate_path: syn::Path,
    inline: bool,
    shared: bool,
}

impl Parse for TypeOptions {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut name: Option<String> = None;
        let mut summary: Option<String> = None;
        let mut crate_path: Option<syn::Path> = None;
        let mut inline = false;
        let mut shared = false;
        while !input.is_empty() {
            if input.peek(syn::Ident) && !peek_key_value(input) {
                let flag: syn::Ident = input.parse()?;
                if flag == "inline" {
                    inline = true;
                } else if flag == "shared" {
                    shared = true;
                } else {
                    return Err(syn::Error::new(
                        flag.span(),
                        "unknown oxdock_type flag; expected inline or shared",
                    ));
                }
                if input.peek(Token![,]) {
                    input.parse::<Token![,]>()?;
                }
                continue;
            }
            let key: syn::Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            if key == "crate_path" {
                let value: syn::LitStr = input.parse()?;
                crate_path = Some(value.parse().map_err(|_| {
                    syn::Error::new(
                        key.span(),
                        "oxdock_type crate_path must be a path like \"::oxdock_core\"",
                    )
                })?);
            } else {
                let value: syn::LitStr = input.parse()?;
                if key == "name" {
                    name = Some(value.value());
                } else if key == "summary" {
                    summary = Some(value.value());
                } else {
                    return Err(syn::Error::new(
                        key.span(),
                        "unknown oxdock_type option; expected crate_path, name, inline, shared, or summary",
                    ));
                }
            }
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            }
        }
        let name = name.ok_or_else(|| {
            syn::Error::new(
                input.span(),
                "oxdock_type requires name = \"...\" (uppercase descriptor)",
            )
        })?;
        if !is_upper_ident(&name) {
            return Err(syn::Error::new(
                input.span(),
                "oxdock_type name must be an uppercase identifier (ASCII upper, digits, _)",
            ));
        }
        // Generated code paths resolve against this crate root. It defaults
        // to `::oxdock_core` (re-exported there); code expanded inside
        // `oxdock-parser` itself passes `crate_path = "::oxdock_parser"`.
        let default_root: syn::Path = syn::parse_str("::oxdock_core").expect("valid path");
        if inline && shared {
            return Err(syn::Error::new(
                input.span(),
                "oxdock_type cannot be both inline and shared",
            ));
        }
        Ok(TypeOptions {
            name,
            summary,
            crate_path: crate_path.unwrap_or(default_root),
            inline,
            shared,
        })
    }
}

fn is_upper_ident(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_uppercase() => (),
        _ => return false,
    }
    chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Convert a `snake_case` Rust identifier to `UpperCamelCase` for the generated
/// registration marker (`make_tag` becomes `MakeTag`).
fn to_upper_camel_case(snake: &str) -> String {
    snake
        .split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

fn expand_type(options: TypeOptions, target: syn::ItemStruct) -> syn::Result<TokenStream2> {
    if !target.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &target.generics,
            "oxdock_type markers must not be generic",
        ));
    }
    // `#[example(...)]` is macro input too: parse every entry off
    // the struct, then strip the attributes so rustc never sees
    // them. Same owner as function examples, so types render
    // through the one examples pipeline.
    let mut type_examples = Vec::new();
    for attr in &target.attrs {
        if attr.path().is_ident("example") {
            type_examples.push(parse_example_attr(attr)?);
        }
    }
    let mut emitted = target.clone();
    emitted
        .attrs
        .retain(|attr| !attr.path().is_ident("example"));
    let crate_path_for_examples = options.crate_path.clone();
    let example_metas: Vec<TokenStream2> = type_examples
        .iter()
        .map(|example| {
            let name = LitStr::new(&example.name, proc_macro2::Span::call_site());
            let code = LitStr::new(&example.code, proc_macro2::Span::call_site());
            let fence_meta = match &example.fence_meta {
                Some(meta) => {
                    let lit = LitStr::new(meta, proc_macro2::Span::call_site());
                    quote! { Some(#lit) }
                }
                None => quote! { None },
            };
            quote! {
                #crate_path_for_examples::Example {
                    name: #name,
                    fence_meta: #fence_meta,
                    code: #code,
                }
            }
        })
        .collect();
    let struct_ident = target.ident.clone();
    let docs = doc_lines(&target.attrs);
    let summary = options.summary.unwrap_or_else(|| {
        docs.iter()
            .find(|line| !line.is_empty())
            .cloned()
            .unwrap_or_default()
    });
    let docs_text = docs.join("\n");
    let name = options.name;
    let crate_path = options.crate_path;
    // Storage mode selects the vtable: inline payloads copy bytes with no
    // finalizer, exclusive heaps deep-copy and free an owned box, shared
    // heaps bump and release an `Arc` buffer with no copying. All three are
    // monomorphic over the annotated payload struct: no trait objects.
    // `unshare` is the copy-on-write gate used by `Value::read_heap_mut`:
    // exclusive heaps hand out their box, shared heaps detach when the
    // strong count exceeds 1, inline payloads panic (no heap buffer).
    let (clone_hook, drop_hook, eq_hook, fmt_hook, unshare_hook) = if options.inline {
        (
            quote! { #crate_path::clone_copy },
            quote! { #crate_path::drop_noop },
            quote! { #crate_path::eq_inline::<#struct_ident> },
            quote! { #crate_path::fmt_inline::<#struct_ident> },
            quote! { #crate_path::unshare_inline },
        )
    } else if options.shared {
        (
            quote! { #crate_path::clone_shared::<#struct_ident> },
            quote! { #crate_path::drop_shared::<#struct_ident> },
            quote! { #crate_path::eq_shared::<#struct_ident> },
            quote! { #crate_path::fmt_shared::<#struct_ident> },
            quote! { #crate_path::unshare_shared::<#struct_ident> },
        )
    } else {
        (
            quote! { #crate_path::clone_boxed::<#struct_ident> },
            quote! { #crate_path::drop_boxed::<#struct_ident> },
            quote! { #crate_path::eq_boxed::<#struct_ident> },
            quote! { #crate_path::fmt_boxed::<#struct_ident> },
            quote! { #crate_path::unshare_boxed::<#struct_ident> },
        )
    };

    Ok(quote! {
        #emitted

        impl #crate_path::OxDockType for #struct_ident {
            fn descriptor() -> &'static #crate_path::TypeDescriptor {
                static DESCRIPTOR: #crate_path::TypeDescriptor = #crate_path::TypeDescriptor {
                    name: #name,
                    summary: #summary,
                    docs: #docs_text,
                    examples: &[#(#example_metas),*],
                    clone: #clone_hook,
                    drop: #drop_hook,
                    eq: #eq_hook,
                    fmt: #fmt_hook,
                    unshare: #unshare_hook,
                };
                &DESCRIPTOR
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record_attr(specs: &[&str]) -> syn::Attribute {
        let lits = specs
            .iter()
            .map(|spec| LitStr::new(spec, proc_macro2::Span::call_site()))
            .collect::<Vec<_>>();
        let tokens = quote! { #[record(#(#lits),*)] };
        syn::parse2::<syn::File>(quote! { #tokens fn f() {} })
            .expect("attr parses")
            .items
            .into_iter()
            .next()
            .and_then(|item| match item {
                syn::Item::Fn(func) => func.attrs.into_iter().next(),
                _ => None,
            })
            .expect("attr present")
    }

    #[test]
    fn record_attr_parses_required_and_optional_fields() {
        let fields = parse_record_attr(&record_attr(&["name: String", "count?: Int"]))
            .expect("valid record");
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0].name, "name");
        assert!(!fields[0].optional);
        assert_eq!(fields[1].name, "count");
        assert!(fields[1].optional);
        // Nested field types combine through the member grammar.
        let nested =
            parse_record_attr(&record_attr(&["items: List<Map>"])).expect("nested record field");
        assert_eq!(nested.len(), 1);
    }

    #[test]
    fn record_attr_rejects_bad_specs() {
        for bad in [
            vec![],
            vec!["name"],
            vec![": String"],
            vec!["has space: String"],
            vec!["name: String", "name: Int"],
            vec!["name: Frobnicate"],
        ] {
            assert!(
                parse_record_attr(&record_attr(&bad)).is_err(),
                "must reject {bad:?}"
            );
        }
    }

    fn example_attr(tokens: proc_macro2::TokenStream) -> syn::Attribute {
        syn::parse2::<syn::File>(quote! { #tokens fn f() {} })
            .expect("attr parses")
            .items
            .into_iter()
            .next()
            .and_then(|item| match item {
                syn::Item::Fn(func) => func.attrs.into_iter().next(),
                _ => None,
            })
            .expect("attr present")
    }

    #[test]
    fn example_attr_parses_name_code_and_fence_meta() {
        let entry = parse_example_attr(&example_attr(
            quote! { #[example(name = "basic", code = "INT(\"1\")")] },
        ))
        .expect("valid example");
        assert_eq!(entry.name, "basic");
        assert_eq!(entry.code, "INT(\"1\")");
        assert_eq!(entry.fence_meta, None);
        let meta = parse_example_attr(&example_attr(
            quote! { #[example(name = "fails", fence_meta = "expect_error:\"nope\"", code = "EXIT 1")] },
        ))
        .expect("fence meta parses");
        assert_eq!(meta.fence_meta.as_deref(), Some("expect_error:\"nope\""));
    }

    #[test]
    fn example_attr_rejects_missing_and_unknown_keys() {
        for tokens in [
            quote! { #[example(code = "INT(\"1\")")] },
            quote! { #[example(name = "basic")] },
            quote! { #[example(name = "", code = "INT(\"1\")")] },
            quote! { #[example(name = "basic", code = "  ")] },
            quote! { #[example(name = "basic", code = "INT(\"1\")", bogus = "x")] },
        ] {
            assert!(
                parse_example_attr(&example_attr(tokens)).is_err(),
                "must reject bad example attr"
            );
        }
    }

    #[test]
    fn options_values_accept_unions_and_shallow_collections() {
        let union = option_value_type("DURATION|STRING").expect("union parses");
        let rendered = quote! { #union }.to_string();
        assert!(
            rendered.contains("union")
                && rendered.contains("Duration")
                && rendered.contains("String"),
            "union emits the admission set: {rendered}"
        );
        let map = option_value_type("MAP<STRING>").expect("map parses");
        let rendered = quote! { #map }.to_string();
        assert!(
            rendered.contains("MapOf") && rendered.contains("String"),
            "map shapes its values: {rendered}"
        );
        let list = option_value_type("LIST<INT>").expect("list parses");
        assert!(
            quote! { #list }.to_string().contains("ListOf"),
            "list shapes its elements"
        );
        for bad in ["DURATION|", "MAP<LIST<STRING>>", "HANDLE", "FROBNICATE"] {
            assert!(option_value_type(bad).is_err(), "must reject {bad:?}");
        }
    }

    #[test]
    fn options_attr_accepts_empty_key_lists() {
        let attr_tokens = quote! { #[options()] };
        let attr = syn::parse2::<syn::File>(quote! { #attr_tokens fn f() {} })
            .expect("attr parses")
            .items
            .into_iter()
            .next()
            .and_then(|item| match item {
                syn::Item::Fn(func) => func.attrs.into_iter().next(),
                _ => None,
            })
            .expect("attr present");
        assert!(
            parse_options_attr(&attr)
                .expect("empty options parse")
                .is_empty(),
            "empty options declare a reserved-but-keyless MAP"
        );
    }

    #[test]
    fn example_code_dedents_like_indoc() {
        let out = dedent_code("\n    IMPORT [STD]\n    LET $x: INT = 1\n\n      NESTED\n");
        assert_eq!(out, "IMPORT [STD]\nLET $x: INT = 1\n\n  NESTED\n");
        assert_eq!(dedent_code("FLUSH"), "FLUSH");
    }

    #[test]
    fn union_member_any_needs_nesting() {
        let any: Type = syn::parse_str("Any").expect("type parses");
        assert!(union_member_tag(&any, false).is_err());
        assert!(union_member_tag(&any, true).is_ok());
        let bogus: Type = syn::parse_str("Frobnicate").expect("type parses");
        assert!(union_member_tag(&bogus, true).is_err());
    }

    #[test]
    fn map_shape_distinguishes_value_types() {
        fn shape_of(spelling: &str) -> Option<Shape> {
            let ty: Type = syn::parse_str(spelling).expect("type parses");
            let Type::Path(path) = ty else { return None };
            let last = path.path.segments.last().expect("segment");
            map_shape(last)
        }
        assert!(matches!(
            shape_of("BTreeMap<String, Value>"),
            Some(Shape::Map)
        ));
        assert!(matches!(
            shape_of("BTreeMap<String, String>"),
            Some(Shape::MapOf(_))
        ));
        assert!(shape_of("BTreeMap<String, i64>").is_none());
        assert!(shape_of("BTreeMap<Int, Value>").is_none());
    }

    #[test]
    fn variant_rename_rules_spell_closed_sets() {
        // `#[oxdock_enum]` spelling rules: snake_case splits
        // capitals (acronym runs stay one word), kebab-case swaps
        // the separator, lowercase flattens, exact passes through.
        assert_eq!(
            rename_variant("FailOnDuplicate", RenameAll::SnakeCase),
            "fail_on_duplicate"
        );
        assert_eq!(rename_variant("Stdin", RenameAll::SnakeCase), "stdin");
        assert_eq!(
            rename_variant("HTTPServer", RenameAll::SnakeCase),
            "http_server"
        );
        assert_eq!(
            rename_variant("XMLParser2", RenameAll::SnakeCase),
            "xml_parser2"
        );
        assert_eq!(
            rename_variant("FastPath", RenameAll::KebabCase),
            "fast-path"
        );
        assert_eq!(rename_variant("FastPath", RenameAll::Lowercase), "fastpath");
        assert_eq!(rename_variant("FastPath", RenameAll::Exact), "FastPath");
    }

    #[test]
    fn literal_enum_param_kind_accepts_bare_and_option_only() {
        // Audit directive 6: only a bare enum path (or `Option<E>`
        // over one) classifies; every builtin and container shape
        // is rejected so the caller can fail with a diagnostic.
        let kind_of = |spelling: &str| -> Option<ParamKind> {
            let ty: Type = syn::parse_str(spelling).expect("type parses");
            literal_enum_param_kind(&ty)
        };
        assert!(matches!(kind_of("Mode"), Some(ParamKind::LiteralEnum(_))));
        assert!(matches!(
            kind_of("crate::Mode"),
            Some(ParamKind::LiteralEnum(_))
        ));
        assert!(matches!(
            kind_of("Option<Mode>"),
            Some(ParamKind::LiteralEnumOption(_))
        ));
        for bad in [
            "String",
            "i64",
            "f64",
            "bool",
            "Value",
            "Vec<Mode>",
            "BTreeMap<String, Value>",
            "Option<i64>",
            "Option<Vec<Mode>>",
            "&Mode",
        ] {
            assert!(kind_of(bad).is_none(), "must reject {bad}");
        }
    }

    #[test]
    fn oxdock_enum_rejects_duplicate_options() {
        // Audit directive 6: duplicates fail loudly instead of the
        // last spelling silently winning.
        assert!(
            syn::parse_str::<EnumOptions>(
                "rename_all = \"snake_case\", rename_all = \"kebab-case\""
            )
            .is_err(),
            "duplicate rename_all must fail"
        );
        let dup = expand_oxdock_enum_inner(
            quote! {},
            quote! {
                enum E {
                    #[oxdock_enum(name = "a")]
                    #[oxdock_enum(name = "b")]
                    V,
                }
            },
        );
        assert!(dup.is_err(), "duplicate variant name must fail: {dup:?}");
        assert!(
            expand_oxdock_enum_inner(
                quote! {},
                quote! {
                    enum E {
                        #[oxdock_enum(name = "a")]
                        V,
                    }
                },
            )
            .is_ok(),
            "single variant override still parses"
        );
    }

    #[test]
    fn literal_enum_expansion_rejects_non_enum_params() {
        // Audit directive 6: `#[literal_enum]` on `i64` or `Vec<E>`
        // is a macro diagnostic, never `<T as OxDockLiteralEnum>`
        // projections rustc cannot compile.
        let expand = |tokens: proc_macro2::TokenStream| {
            let func: ItemFn = syn::parse2(tokens).expect("fn parses");
            // SAFETY of pure path: no StepCtx, params classify first.
            expand_func(
                FuncOptions {
                    pure: true,
                    ..FuncOptions::default()
                },
                func,
            )
        };
        for bad in [
            quote! { fn f(#[literal_enum] x: i64) -> DiagnosticResult<Value> { todo!() } },
            quote! { fn f(#[literal_enum] x: Vec<Mode>) -> DiagnosticResult<Value> { todo!() } },
            quote! { fn f(#[literal_enum] x: String) -> DiagnosticResult<Value> { todo!() } },
            quote! { fn f(#[reject_frozen] #[literal_enum] x: Mode) -> DiagnosticResult<Value> { todo!() } },
            quote! { fn f(#[optional] #[literal_enum] x: Mode) -> DiagnosticResult<Value> { todo!() } },
        ] {
            let err = expand(bad).expect_err("bad literal_enum param must fail expansion");
            assert!(
                err.to_string().contains("literal_enum")
                    || err.to_string().contains("reject_frozen")
                    || err.to_string().contains("optional"),
                "diagnostic must name the attribute: {err}"
            );
        }
        // `Option<E>` with `#[optional]` expands: NULL extracts to
        // `None`, and the closed set rides the metadata.
        let ok = expand(
            quote! { fn f(#[optional] #[literal_enum] x: Option<Mode>) -> DiagnosticResult<Value> { todo!() } },
        )
        .expect("optional literal enum expands");
        let rendered = ok.to_string();
        assert!(
            rendered.contains("is_null") && rendered.contains("VARIANTS"),
            "option extractor and allowed metadata must be emitted: {rendered}"
        );
    }
}
