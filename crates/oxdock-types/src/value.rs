//! Value-word core: every DSL value is a fixed-size word (a [`TypeDescriptor`]
//! vtable pointer plus a 64-bit [`ValuePayload`]) interpreted through that
//! vtable.
//!
//! There is exactly one representation for every type. Payloads that fit in
//! 64 bits (integers, floats, booleans, handles, and host scalars annotated
//! `#[oxdock_type(inline)]`) ride directly in the payload; everything else
//! rides behind a thin pointer to either an owned `Box<T>` (exclusive heaps:
//! `PATH`, `DURATION`, most host types) or an `Arc<T>` (shared heaps:
//! `STRING`, `LIST`, `MAP`, `PIPE`, and host types annotated
//! `#[oxdock_type(shared)]`). The vtable owns the lifecycle (`clone`, `drop`)
//! and operations (`eq`, `fmt`), so `Clone`/`Drop`/`PartialEq`/`Display` on
//! [`Value`] delegate instead of matching. There are no dynamic trait
//! objects anywhere in this path: every hook is a monomorphic function
//! pointer reached directly, with no table lookup and no lock.
//!
//! Descriptors are canonical singletons: each `#[oxdock_type]` struct gets
//! one `&'static TypeDescriptor` (built at compile time, shared by every
//! word of that type), so words carry their own vtable and no registry of
//! any kind exists. The thirteen startup types (`INT`, `FLOAT`, `STRING`, `BOOL`,
//! `LIST`, `MAP`, `PATH`, `DURATION`, `PIPE`, `HANDLE`, `SEMAPHORE`, `PERMIT`, `NULL`)
//! are ordinary Rust structs annotated with `#[oxdock_type]`, exactly as host
//! types are. Name directories (which descriptor answers for `"TAG"`) live per execution
//! state in `oxdock-core`, never here: this module knows types, not names.
//!
//! Ownership discipline (load-bearing, Miri-verified in
//! `crates/oxdock-core/tests/miri_value_words.rs`):
//!
//! - Exclusive heap [`Value`]s own their box exactly once. `clone` allocates
//!   a new box; `drop` frees it. No sharing, no aliasing. Because each box
//!   holds a concrete sized `T`, its pointer is thin: no double-boxing, no
//!   fat pointer casts, no metadata to lose.
//! - Shared heap [`Value`]s (`STRING`, `LIST`, `MAP`) co-own an `Arc<T>`
//!   buffer. `clone` bumps the strong count in `O(1)` with no allocation; `drop`
//!   releases one count and frees only the final word's drop. Because the
//!   DSL exposes no interior mutability, aliases, or reference syntax,
//!   container graphs are strictly acyclic trees, so refcounting reclaims
//!   deterministically with no tracing collector. Mutable access goes only
//!   through [`Value::read_heap_mut`], which detaches (clones the buffer)
//!   whenever the strong count exceeds 1, so a writer always exclusively
//!   owns a private buffer and clones never observe each other's writes.
//!   Deriving `&mut` from a payload any other way is unsound.
//! - Pointer casts are always `Box::into_raw` / `Box::from_raw` (exclusive)
//!   or `Arc::into_raw` / `Arc::from_raw` plus `Arc::increment_strong_count`
//!   (shared) round trips on the same concrete payload type, which preserves
//!   provenance. Inline words never touch the pointer domain; heap words
//!   never touch the integer domain.
//! - Minting a word with a descriptor built for a different Rust type
//!   misdirects the vtable and is unsound. The `mint_*` constructors
//!   document this contract; hosts mint through the payload type's own
//!   `OxDockType::descriptor()`, which cannot mismatch by construction.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use oxdock_func_macro::oxdock_type;
use oxdock_pipe::{PipeHandle, new_handle_in_task};

use crate::tag::{
    BOOL_TYPE_NAME, DURATION_TYPE_NAME, FLOAT_TYPE_NAME, HANDLE_TYPE_NAME, INT_TYPE_NAME,
    LIST_TYPE_NAME, MAP_TYPE_NAME, NULL_TYPE_NAME, PATH_TYPE_NAME, PERMIT_TYPE_NAME,
    PIPE_TYPE_NAME, SEMAPHORE_TYPE_NAME, STRING_TYPE_NAME,
};

/// Anchor of a type's reference section, derived from its name the way the
/// Markdown slugger derives it from the doc title.
pub fn type_anchor(name: &str) -> String {
    format!("value-type-{}", name.to_lowercase())
}

/// Canonical descriptors of the thirteen startup types, in a fixed order, for
/// seeding per-state name directories and static rendering (oxdock-render).
/// Each entry is the payload struct's own singleton: no table, no lock.
pub fn startup_descriptors() -> [(&'static str, &'static TypeDescriptor); 13] {
    [
        (INT_TYPE_NAME, IntValue::descriptor()),
        (FLOAT_TYPE_NAME, FloatValue::descriptor()),
        (STRING_TYPE_NAME, StringValue::descriptor()),
        (BOOL_TYPE_NAME, BoolValue::descriptor()),
        (LIST_TYPE_NAME, ListValue::descriptor()),
        (MAP_TYPE_NAME, MapValue::descriptor()),
        (PATH_TYPE_NAME, PathValue::descriptor()),
        (DURATION_TYPE_NAME, DurationValue::descriptor()),
        (PIPE_TYPE_NAME, PipeValue::descriptor()),
        (HANDLE_TYPE_NAME, HandleValue::descriptor()),
        (SEMAPHORE_TYPE_NAME, SemaphoreValue::descriptor()),
        (PERMIT_TYPE_NAME, SemaphorePermit::descriptor()),
        (NULL_TYPE_NAME, NullValue::descriptor()),
    ]
}

// ---------------------------------------------------------------------------
// Payload structs for the startup-registered types. Each carries
// `#[oxdock_type]` so its descriptor derives from the same macro hosts use;
// `inline` selects the zero-allocation payload path, exactly as for host
// scalars. Private: hosts never name these types; they observe them through
// the word accessors below.
// ---------------------------------------------------------------------------

/// 64-bit signed integer, e.g. an exit code.
///
/// `INT` and `FLOAT` together are the numeric operand types for
/// arithmetic (`+`, `-`, `*`, `/`, unary `-`) and ordering
/// (`<`, `<=`, `>`, `>=`). A known non-numeric operand fails
/// before the first step runs. An `ANY` operand defers to a
/// runtime guard that names the found value, and a concrete
/// non-numeric beside an `ANY` sibling still fails statically:
/// it can never become numeric, whatever the sibling holds.
/// Remainder (`%`) is `INT` only, at the `*` and `/` tier: a
/// `FLOAT` operand fails statically, an `ANY` holding a `FLOAT`
/// fails at the runtime guard, and the remainder keeps the
/// dividend sign. Division or remainder by zero fails at
/// runtime. Equality is separate: `==` and `!=` never error on
/// type, and cross-type words are unequal. A nonzero `INT` is
/// also truthy where a condition is expected (see `BOOL`).
#[oxdock_type(crate_path = "::oxdock_types", name = "INT", inline)]
#[example(
    name = "numeric `ANY` operands pass at runtime",
    code = r###"
    # An ANY holding a number passes the runtime guard.
    LET $a: ANY = 2
    LET $n: INT = $a + 1
    ASSERT_EQ $n 3

    # Unary minus and ordering guard the same way.
    LET $neg: INT = -2
    LET $m: INT = -$a
    ASSERT_EQ $m $neg
    LET $b: BOOL = $a < 3
    ASSERT_EQ $b true
    "###
)]
#[example(
    name = "numeric `ANY` holding text fails at runtime",
    fence_meta = "expect_error:\"arithmetic requires Int or Float, found STRING\"",
    code = r###"
    # An ANY holding text reaches the runtime guard, which names the found value.
    LET $a: ANY = "s"
    LET $n: INT = $a + 1
    "###
)]
#[example(
    name = "concrete text beside `ANY` fails statically",
    fence_meta = "expect_error:\"arithmetic requires Int or Float\"",
    code = r###"
    # A concrete STRING beside ANY never defers: it can never become numeric, so the check fails before any step runs.
    LET $a: ANY = 2
    LET $n: INT = $a + "s"
    "###
)]
#[example(
    name = "remainder at the multiplication tier",
    code = r###"
    # Remainder shares the * and / tier, so 2026 % 4 leaves 2.
    LET $r: INT = 2026 % 4
    ASSERT_EQ $r 2

    # Precedence and left associativity match * and /.
    LET $p: INT = 2 + 10 % 4 * 3
    ASSERT_EQ $p 8

    # The sign follows the dividend, like truncated division.
    LET $n: INT = -7 % 3
    LET $neg: INT = -1
    ASSERT_EQ $n $neg
    "###
)]
#[example(
    name = "`FLOAT` remainder fails statically",
    fence_meta = "expect_error:\"modulo requires Int\"",
    code = r###"
    # FLOAT never takes a remainder, even beside an INT.
    LET $f: FLOAT = 5.5
    LET $n: INT = $f % 2
    "###
)]
#[example(
    name = "remainder by zero fails at runtime",
    fence_meta = "expect_error:\"arithmetic error: integer overflow or division by zero\"",
    code = r###"
    # Remainder by zero fails closed at runtime.
    LET $z: INT = 0
    LET $n: INT = 2026 % $z
    "###
)]
#[derive(Debug, Clone, Copy, PartialEq)]
struct IntValue(pub i64);

/// 64-bit float, e.g. a ratio.
#[oxdock_type(crate_path = "::oxdock_types", name = "FLOAT", inline)]
#[derive(Debug, Clone, Copy, PartialEq)]
struct FloatValue(pub f64);

/// Arbitrary text. Quotes keep exact bytes, lone `$var` evaluates, `{{ ... }}` interpolates.
/// Shared heap: cloning bumps a refcount, never copies the bytes.
#[oxdock_type(
    crate_path = "::oxdock_types",
    name = "STRING",
    summary = "Arbitrary text.",
    shared
)]
#[derive(Debug, Clone, PartialEq)]
struct StringValue(pub String);

/// Boolean `true` or `false`.
///
/// Truthiness is defined here, once, for every condition
/// position (`!`, `IF`/`ELSE IF`, `WHILE`, bare `SWITCH` cases,
/// `&&`/`||` operands): a `BOOL` is itself, `INT` and `FLOAT`
/// are falsy only at zero (`NaN` included), `LIST` and `MAP`
/// are falsy only when empty, `NULL` is falsy, `DURATION` is
/// falsy only at zero, an empty `PATH` is falsy, and a `STRING`
/// reads through the same spellings as `BOOL` binding coercion
/// (`"false"` is falsy, `"true"` is truthy; text with no boolean
/// spelling, empty string included, is a type error). Handles
/// and `VOID` have no truthiness: a known handle or `VOID`
/// condition fails before the first step runs. `&&` and `||`
/// return `BOOL`, never an operand.
#[oxdock_type(crate_path = "::oxdock_types", name = "BOOL", inline)]
#[example(
    name = "truthiness across types",
    code = r###"
    IMPORT [STD]

    # INT zero is falsy, so negating LEN of an empty string is true.
    LET $empty: BOOL = !LEN("")
    ASSERT_EQ $empty true

    # A nonzero INT is truthy as a condition.
    LET $n: INT = 2
    IF $n {
        WRITE n.txt yes
    }
    LET $n_body: STRING = READ n.txt
    ASSERT_EQ $n_body "yes"

    # STRING conditions read through the BOOL spellings.
    LET $flag: STRING = "false"
    IF $flag {
        WRITE bad.txt no
    } ELSE {
        WRITE flag.txt falsy
    }
    LET $flag_body: STRING = READ flag.txt
    ASSERT_EQ $flag_body "falsy"
    "###
)]
#[example(
    name = "handle condition fails statically",
    fence_meta = "expect_error:\"condition requires a truthy value, got PIPE\"",
    code = r###"
    # A known PIPE fails before any step runs: handles have no truthiness.
    LET $p: PIPE
    IF $p {
        ECHO hi
    }
    "###
)]
#[example(
    name = "`ANY` holding unparseable text fails at runtime",
    fence_meta = "expect_error:\"condition requires a truthy value, found STRING\"",
    code = r###"
    # ANY defers to the runtime guard, which names the found value.
    LET $x: ANY = "hello"
    IF $x {
        ECHO hi
    }
    "###
)]
#[example(
    name = "short-circuited `ANY` operands never reach the guard",
    code = r###"
    # false && skips the right operand, so the guard never sees the unparseable STRING.
    LET $x: ANY = "hello"
    LET $b: BOOL = false && $x
    ASSERT_EQ $b false

    # true || skips it too.
    LET $c: BOOL = true || $x
    ASSERT_EQ $c true
    "###
)]
#[derive(Debug, Clone, Copy, PartialEq)]
struct BoolValue(pub bool);

/// The absence of a value, spelled `null` in expressions and
/// declared as `NULL` in types. Equal only to `null`; binding a
/// null to any concrete non-null type fails closed, as does
/// interpolating one into text or paths. Arithmetic on null fails
/// too: it does not count as zero. Compare with `== null`
/// and handle the absent case explicitly. JSON is one boundary
/// that carries it: `PARSE_JSON` and `LOAD_JSON` produce it,
/// `TO_JSON` emits it.
#[oxdock_type(crate_path = "::oxdock_types", name = "NULL", inline)]
#[example(
    name = "bind and compare null",
    code = r###"
    LET $x: NULL = null
    ASSERT_EQ $x null
    IF $x == null { ECHO "was-null" }
    "###
)]
#[example(
    name = "null in typed records and JSON",
    code = r###"
    IMPORT [STD]
    TYPE MAYBE = MAP<val: STRING|NULL>
    LET $r: MAYBE = PARSE_JSON("{\"val\":null}")
    LET $j: STRING = TO_JSON($r)
    ASSERT_CONTAINS $j "\"val\":null"
    "###
)]
#[example(
    name = "narrowing after a null check",
    code = r###"
    LET $x: STRING|NULL = "hi"
    IF $x != null { LET $s: STRING = $x
    ECHO $s }
    "###
)]
#[example(
    name = "binding null to a concrete type fails",
    fence_meta = "expect_error:\"TypeMismatch: expected `STRING`, got `NULL`\"",
    code = r###"
    # Binding null to a concrete type fails instead of becoming empty text.
    LET $s: STRING = null
    ECHO $s
    "###
)]
#[example(
    name = "interpolating null into text fails",
    fence_meta = "expect_error:\"cannot render NULL as STRING inside a template\"",
    code = r###"
    # Interpolating null into text fails instead of rendering empty.
    LET $x: NULL = null
    LET $s: STRING = "value={{ $x }}"
    ECHO $s
    "###
)]
#[example(
    name = "interpolating null into a path fails",
    fence_meta = "expect_error:\"cannot render NULL as STRING inside a template\"",
    code = r###"
    # Interpolating null into a path fails instead of naming nothing.
    LET $x: NULL = null
    LET $p: PATH = "dir/{{ $x }}"
    ECHO $p
    "###
)]
#[example(
    name = "arithmetic on null fails",
    fence_meta = "expect_error:\"arithmetic requires Int or Float\"",
    code = r###"
    # Null in arithmetic fails instead of counting as zero.
    LET $x: NULL = null
    LET $y: INT = $x + 1
    ECHO $y
    "###
)]
#[derive(Debug, Clone, Copy, PartialEq)]
// The payload below is always zero and never read: descriptor
// identity is the whole meaning.
struct NullValue(pub u8);

/// Ordered list of values. Shared heap: cloning bumps a refcount.
/// A `CONST`-owned list is deeply immutable: `LIST_APPEND` on it,
/// or on any alias of it, fails with `cannot mutate CONST`,
/// including for lists nested inside it. The `CONST` copy is
/// detached, so mutating the `LET` source it was built from leaves
/// the `CONST` unchanged. Equality ignores `CONST`-ness, so
/// `ASSERT_EQ` never observes it.
#[oxdock_type(crate_path = "::oxdock_types", name = "LIST", shared)]
#[derive(Debug, Clone)]
struct ListValue(pub Vec<Value>, pub bool);

impl PartialEq for ListValue {
    /// Payload equality only: a frozen buffer still equals its
    /// unfrozen twin, so `ASSERT_EQ` never observes `CONST`-ness.
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

/// String-keyed map of values. Shared heap: cloning bumps a refcount.
/// Freezing mirrors `LIST`: a `CONST`-owned map is deeply immutable,
/// so `MAP_SET` and `MERGE_MAPS` on it (or any alias of it) fail
/// with `cannot mutate CONST`, including for maps nested inside it.
/// The `CONST` copy is detached from the `LET` source it was built
/// from.
#[oxdock_type(crate_path = "::oxdock_types", name = "MAP", shared)]
#[derive(Debug, Clone)]
struct MapValue(pub BTreeMap<String, Value>, pub bool);

impl PartialEq for MapValue {
    /// Payload equality only: see [`ListValue::eq`].
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

/// Workspace path, resolved against cwd and guarded against escape.
///
/// Bind `PATH` when the engine will consume the value as a filesystem
/// location: opening, reading, writing, probing, or feeding another
/// path producer. Bind `STRING` when the value is only text to compare,
/// print, interpolate, or store, including names such as a final path
/// segment.
///
/// Path producers (`PATH_JOIN`, `PATH_REL`, `PATH_DIR`, `CWD`) return
/// `PATH`, so typed paths stay typed through composition. `PATH`
/// words render their stored text verbatim at every boundary
/// (templates, `STRING` demotion, `RUN` args, `ENV`): separators stay
/// as constructed (native for joins, forward slashes for `PATH_REL`
/// remainders and `PATH_DIR` parents), and guard resolution at the
/// consuming step accepts both spellings. Binding a `PATH` word as
/// `STRING` demotes it to that rendered text.
#[oxdock_type(crate_path = "::oxdock_types", name = "PATH")]
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::disallowed_types)]
struct PathValue(#[allow(clippy::disallowed_types)] pub std::path::PathBuf);

/// Positive time span: `500ms`, `10s`, `2m`, `1h`; bare number means seconds.
#[oxdock_type(
    crate_path = "::oxdock_types",
    name = "DURATION",
    summary = "Positive time span."
)]
#[derive(Debug, Clone, PartialEq)]
struct DurationValue(pub Duration);

/// Runtime-managed stream handle, never a raw descriptor. A `PIPE` names a
/// runtime-managed byte stream with exactly one interface: declare it
/// (`LET $p: PIPE`), wire it (`WITH_IO`), and pass or copy it across
/// calls and module boundaries. Script code never manages descriptors,
/// temp files, or platform plumbing. The backend materializes lazily
/// on first binding (never eagerly at declaration), so the choice
/// always has full usage context. Cloning shares the backend
/// (explicit-sharing fan-out); equality is handle identity, never
/// byte comparison.
#[oxdock_type(
    crate_path = "::oxdock_types",
    name = "PIPE",
    summary = "Runtime-managed stream handle.",
    shared
)]
#[derive(Debug, Clone)]
struct PipeValue(pub PipeHandle);

impl PartialEq for PipeValue {
    /// Handle identity: two words name the same channel iff they share
    /// the cell. Never compares bytes (backends may be unbound, and
    /// locking two cells in `eq` risks ordering deadlocks).
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

/// Background task handle minted by `LET $t: HANDLE<T> = ASYNC ...`.
/// The payload names what `AWAIT` binds: `HANDLE<T>` yields `T` on
/// capture, `HANDLE<VOID>` is join-only (bare `AWAIT`/`CANCEL` only).
/// The handle itself is just a task id and carries no data: observe
/// the task through `AWAIT`, `CANCEL`, or `TASK_POLL`, never through
/// the handle. Copying it aliases the same task, and joining twice
/// fails. Bare `HANDLE` is not a declaration type: write the payload
/// or explicit `HANDLE<ANY>`.
#[oxdock_type(crate_path = "::oxdock_types", name = "HANDLE", inline)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HandleValue(pub u64);

/// Shared admission-control counter backing `SEMAPHORE` words. Clones
/// share the backend, so every word naming one semaphore observes the
/// same count. Lock-free atomics throughout: no mutex exists to poison,
/// so `Drop` paths stay infallible on every path including unwinding.
/// No waiter ever sleeps on the counter, so the non-blocking acquire
/// adds zero wedge surface.
#[derive(Debug)]
pub struct SemaphoreState {
    max: usize,
    held: std::sync::atomic::AtomicUsize,
}

impl SemaphoreState {
    fn new(max: usize) -> Self {
        Self {
            max,
            held: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Non-blocking acquire: true and counted when a permit was free.
    /// Compare-and-swap loop, so only a winning CAS claims a slot.
    pub fn try_acquire(&self) -> bool {
        use std::sync::atomic::Ordering;
        let mut current = self.held.load(Ordering::Acquire);
        loop {
            if current >= self.max {
                return false;
            }
            match self.held.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    /// Release one permit. Saturating and infallible: exactly-once
    /// last-drop release (see `PermitInner`) keeps this exact, and the
    /// floor (never a wrap, never a panic) is the backstop.
    pub fn release(&self) {
        use std::sync::atomic::Ordering;
        let _ = self
            .held
            .try_update(Ordering::AcqRel, Ordering::Acquire, |held| {
                held.checked_sub(1)
            });
    }

    /// Permits currently free. Exact at read time, stale the instant the
    /// caller acts on it: observability only, never admission input.
    pub fn available(&self) -> usize {
        self.max
            .saturating_sub(self.held.load(std::sync::atomic::Ordering::Acquire))
    }
}

/// Counting semaphore for admission control. Cloning shares the backend
/// (explicit-sharing fan-out); equality is handle identity, never the
/// count.
#[oxdock_type(
    crate_path = "::oxdock_types",
    name = "SEMAPHORE",
    summary = "Counting semaphore for admission control.",
    shared
)]
#[derive(Debug, Clone)]
struct SemaphoreValue(pub std::sync::Arc<SemaphoreState>);

impl PartialEq for SemaphoreValue {
    /// Handle identity: two words name the same semaphore iff they share
    /// the backend. Never compares counts (a racing acquire would make
    /// equality nondeterministic).
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Last-drop releaser for one acquired permit. Lives behind the permit
/// word's `Arc`: when the final permit clone drops, this drops and hands
/// the permit back exactly once. No manual release exists, so worker
/// return (clean, error, panic, cooperative cancel) releases through
/// ordinary frame teardown with no DSL cleanup code.
#[derive(Debug)]
pub struct PermitInner {
    sem: std::sync::Arc<SemaphoreState>,
}

impl Drop for PermitInner {
    fn drop(&mut self) {
        self.sem.release();
    }
}

/// Opaque admission permit minted by `SEMAPHORE_TRY_ACQUIRE`. Cloning
/// shares the release obligation (first drops release nothing, the last
/// releases once); equality is handle identity.
#[oxdock_type(
    crate_path = "::oxdock_types",
    name = "PERMIT",
    summary = "Opaque admission permit; last drop releases it.",
    shared
)]
#[derive(Debug, Clone)]
struct SemaphorePermit(pub std::sync::Arc<PermitInner>);

impl PartialEq for SemaphorePermit {
    /// Handle identity: two words name the same permit iff they share
    /// the releaser.
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Display for IntValue {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl fmt::Display for FloatValue {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl fmt::Display for BoolValue {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl fmt::Display for NullValue {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("null")
    }
}

impl fmt::Display for HandleValue {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "task#{}", self.0)
    }
}

impl fmt::Display for StringValue {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "\"{}\"", self.0)
    }
}

impl fmt::Display for ListValue {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "[")?;
        for (i, item) in self.0.iter().enumerate() {
            if i > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{}", item)?;
        }
        write!(f, "]")
    }
}

impl fmt::Display for MapValue {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{{")?;
        for (i, (k, v)) in self.0.iter().enumerate() {
            if i > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{}: {}", k, v)?;
        }
        write!(f, "}}")
    }
}

impl fmt::Display for DurationValue {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", crate::command::format_duration(&self.0))
    }
}

impl fmt::Display for PathValue {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.0.display())
    }
}

impl fmt::Display for PipeValue {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "<pipe>")
    }
}

impl fmt::Display for SemaphoreValue {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "<semaphore>")
    }
}

impl fmt::Display for SemaphorePermit {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "<permit>")
    }
}

/// Payload half of a [`Value`] word: either the value's bytes inline or a
/// thin pointer to an owned `Box<T>` (exclusive heaps) or a shared `Arc<T>`
/// (shared heaps), as the type's descriptor dictates.
/// Inline and pointer domains never mix for a given [`TypeDescriptor`].
///
/// Fields are private so safe code cannot forge payloads: every payload
/// enters a word through [`store_inline`] (inline bytes) or the
/// [`Value::mint_heap`] / [`Value::mint_heap_shared`] / [`Value::mint_inline`]
/// choke points, where the `Send + Sync + 'static` bounds are enforced.
/// External code observes payload bits through [`Value::inline_bits`] and
/// [`Value::heap_ptr`].
#[repr(C)]
#[derive(Clone, Copy)]
pub union ValuePayload {
    as_u64: u64,
    as_ptr: *mut (),
}

// Raw pointers are not `Send`/`Sync`, so both are implemented by hand.
// Soundness: fields are private, so every exclusive heap [`Value`] owns its
// box exactly once (mint allocates, `clone` allocates, `drop` frees),
// shared heap [`Value`]s co-own their `Arc` buffer (mint allocates with
// count 1, `clone` bumps, `drop` releases), payloads are never mutably
// aliased, no vtable hook writes through a shared reference, and heap
// contents are `Send + Sync` by construction (enforced at the `mint_*`
// choke points, the only construction path; `Arc<T>` itself is `Send + Sync`
// exactly when `T` is, which the same bounds guarantee).
unsafe impl Send for ValuePayload {}
unsafe impl Sync for ValuePayload {}

/// A DSL value: a [`TypeDescriptor`] vtable pointer plus a [`ValuePayload`].
/// Fixed size (128 bits on 64-bit targets). Lifecycle and operations call
/// the vtable directly, with no table lookup and no lock; see the module
/// docs for the ownership discipline.
//
// Fields are private so safe code cannot forge words with dangling
// pointers: construction flows through [`Value::mint_inline`],
// [`Value::mint_heap`], or the typed constructors below, and typed reads
// go through [`Value::read_inline`] / [`Value::read_heap`].
// `Send`/`Sync` follow from the payload impls above plus shared references.
unsafe impl Send for Value {}
unsafe impl Sync for Value {}
#[repr(C)]
pub struct Value {
    vtable: &'static TypeDescriptor,
    payload: ValuePayload,
}

impl Value {
    /// The word's canonical descriptor singleton: the vtable backing its
    /// lifecycle and operations.
    pub fn descriptor(&self) -> &'static TypeDescriptor {
        self.vtable
    }

    /// The word's registered type name (the descriptor's name).
    pub fn type_name(&self) -> &'static str {
        self.vtable.name
    }

    /// Raw payload bits, copied out. Meaningful for inline words (the
    /// value's bytes); for heap words these are the box pointer's bits.
    pub fn inline_bits(&self) -> u64 {
        unsafe { self.payload.as_u64 }
    }

    /// Heap box (exclusive) or buffer (shared) pointer, copied out. Only
    /// meaningful for heap words; never dereferenced here. Reading (not
    /// dereferencing) is safe.
    pub fn heap_ptr(&self) -> *mut () {
        unsafe { self.payload.as_ptr }
    }

    /// Mint an inline word: memcpy the value's bytes into the payload.
    /// Zero allocation. The descriptor must be the payload type's own
    /// `OxDockType::descriptor()`; mismatching them misdirects the vtable
    /// and is unsound.
    pub fn mint_inline<T>(descriptor: &'static TypeDescriptor, value: T) -> Self
    where
        T: Copy + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
    {
        Self {
            vtable: descriptor,
            payload: store_inline(value),
        }
    }

    /// Mint an exclusive heap word: move the value into an owned `Box<T>`
    /// behind a thin pointer. One box allocation. The descriptor must be the
    /// payload type's own `OxDockType::descriptor()`; mismatching them
    /// misdirects the vtable and is unsound.
    pub fn mint_heap<T>(descriptor: &'static TypeDescriptor, value: T) -> Self
    where
        T: Clone + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
    {
        Self {
            vtable: descriptor,
            payload: ValuePayload {
                as_ptr: Box::into_raw(Box::new(value)) as *mut (),
            },
        }
    }

    /// Mint a shared heap word: move the value into a reference-counted
    /// `Arc<T>` behind a thin pointer. One allocation; later clones bump the
    /// strong count instead of copying. The descriptor must be the payload
    /// type's own `OxDockType::descriptor()` built for the shared path
    /// (`#[oxdock_type(shared)]`); mismatching them misdirects the vtable
    /// and is unsound.
    pub fn mint_heap_shared<T>(descriptor: &'static TypeDescriptor, value: T) -> Self
    where
        T: Clone + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
    {
        Self {
            vtable: descriptor,
            payload: ValuePayload {
                as_ptr: std::sync::Arc::into_raw(std::sync::Arc::new(value)) as *mut (),
            },
        }
    }

    /// Read an inline word back out. Returns `None` when the word carries
    /// a different descriptor; the load itself is infallible for a word
    /// minted for `T`.
    pub fn read_inline<T>(&self, expected: &'static TypeDescriptor) -> Option<T>
    where
        T: Copy + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
    {
        if !std::ptr::eq(self.vtable, expected) {
            return None;
        }
        Some(unsafe { load_inline::<T>(self.payload) })
    }

    /// Borrow a heap word's concrete value. Returns `None` when the word
    /// carries a different descriptor.
    pub fn read_heap<T>(&self, expected: &'static TypeDescriptor) -> Option<&T>
    where
        T: Clone + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
    {
        if !std::ptr::eq(self.vtable, expected) {
            return None;
        }
        Some(unsafe { &*(self.payload.as_ptr as *const T) })
    }

    /// Borrow a heap word's concrete value mutably, detaching shared buffers
    /// first (copy-on-write). Returns `None` when the word carries a
    /// different descriptor. This is the only sound way to obtain `&mut`
    /// access to a heap payload: exclusive heaps hand out their box
    /// directly, shared heaps clone-then-hand-out when the strong count
    /// exceeds 1 and mutate in place otherwise. Panics when called with an
    /// inline descriptor, which has no heap buffer.
    pub fn read_heap_mut<T>(&mut self, expected: &'static TypeDescriptor) -> Option<&mut T>
    where
        T: Clone + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
    {
        if !std::ptr::eq(self.vtable, expected) {
            return None;
        }
        Some(unsafe { &mut *((self.vtable.unshare)(&mut self.payload) as *mut T) })
    }

    /// Construct an integer word (inline, zero allocation).
    pub fn int(n: i64) -> Self {
        Self::mint_inline(IntValue::descriptor(), IntValue(n))
    }

    /// Construct a float word (inline, zero allocation).
    pub fn float(f: f64) -> Self {
        Self::mint_inline(FloatValue::descriptor(), FloatValue(f))
    }

    /// Construct a boolean word (inline, zero allocation).
    pub fn bool(b: bool) -> Self {
        Self::mint_inline(BoolValue::descriptor(), BoolValue(b))
    }

    /// Construct the null word (inline, zero allocation): JSON
    /// null, equal only to null.
    pub fn null() -> Self {
        Self::mint_inline(NullValue::descriptor(), NullValue(0))
    }

    /// True only for the null word.
    pub fn is_null(&self) -> bool {
        self.read_inline::<NullValue>(NullValue::descriptor())
            .is_some()
    }

    /// Construct a task-handle word (inline, zero allocation).
    pub fn handle(id: u64) -> Self {
        Self::mint_inline(HandleValue::descriptor(), HandleValue(id))
    }

    /// Construct a string word (shared heap: clones share the buffer).
    pub fn string(s: String) -> Self {
        Self::mint_heap_shared(StringValue::descriptor(), StringValue(s))
    }

    /// Construct a list word (shared heap: clones share the buffer).
    pub fn list(items: Vec<Value>) -> Self {
        Self::mint_heap_shared(ListValue::descriptor(), ListValue(items, false))
    }

    /// Construct a map word (shared heap: clones share the buffer).
    pub fn map(entries: BTreeMap<String, Value>) -> Self {
        Self::mint_heap_shared(MapValue::descriptor(), MapValue(entries, false))
    }

    /// Construct a path word.
    #[allow(clippy::disallowed_types)]
    pub fn path(p: std::path::PathBuf) -> Self {
        Self::mint_heap(PathValue::descriptor(), PathValue(p))
    }

    /// Construct a duration word.
    pub fn duration(d: Duration) -> Self {
        Self::mint_heap(DurationValue::descriptor(), DurationValue(d))
    }

    /// Construct a fresh unbound pipe handle (`LET $p: PIPE`, host
    /// `new_pipe()`). Materializes lazily on first binding.
    pub fn pipe_fresh() -> Self {
        Self::pipe_fresh_in_task(0)
    }

    /// Construct a fresh unbound pipe handle declared by `task_id` (`0` =
    /// root flow). The id travels with every clone so promotion checks
    /// always see the declaration origin.
    pub fn pipe_fresh_in_task(task_id: u64) -> Self {
        Self::mint_heap_shared(
            PipeValue::descriptor(),
            PipeValue(new_handle_in_task(task_id)),
        )
    }

    /// Wrap an existing handle as a `PIPE` word. Clones share the backend.
    pub fn pipe_handle(handle: PipeHandle) -> Self {
        Self::mint_heap_shared(PipeValue::descriptor(), PipeValue(handle))
    }

    /// Construct a semaphore word admitting at most `max` concurrent
    /// holders. Every clone names the same backend.
    pub fn semaphore(max: usize) -> Self {
        Self::mint_heap_shared(
            SemaphoreValue::descriptor(),
            SemaphoreValue(std::sync::Arc::new(SemaphoreState::new(max))),
        )
    }

    /// Mint a `PERMIT` word bound to `sem`. The permit returns to the
    /// semaphore when the last clone of the word drops.
    pub fn permit(sem: &std::sync::Arc<SemaphoreState>) -> Self {
        Self::mint_heap_shared(
            SemaphorePermit::descriptor(),
            SemaphorePermit(std::sync::Arc::new(PermitInner {
                sem: std::sync::Arc::clone(sem),
            })),
        )
    }

    /// Borrow the semaphore backend out of a `SEMAPHORE` word. Returns
    /// `None` for non-`SEMAPHORE` words. The clone shares the backend.
    pub fn as_semaphore(&self) -> Option<std::sync::Arc<SemaphoreState>> {
        self.read_heap::<SemaphoreValue>(SemaphoreValue::descriptor())
            .map(|v| std::sync::Arc::clone(&v.0))
    }

    /// Borrow the permit backend out of a `PERMIT` word. Returns `None`
    /// for non-`PERMIT` words. The clone shares the backend.
    pub fn as_permit(&self) -> Option<std::sync::Arc<PermitInner>> {
        self.read_heap::<SemaphorePermit>(SemaphorePermit::descriptor())
            .map(|v| std::sync::Arc::clone(&v.0))
    }

    /// Read an integer payload. Returns `None` for non-`INT` words.
    pub fn as_i64(&self) -> Option<i64> {
        self.read_inline::<IntValue>(IntValue::descriptor())
            .map(|v| v.0)
    }

    /// Read a float payload. Returns `None` for non-`FLOAT` words.
    pub fn as_f64(&self) -> Option<f64> {
        self.read_inline::<FloatValue>(FloatValue::descriptor())
            .map(|v| v.0)
    }

    /// Read a boolean payload. Returns `None` for non-`BOOL` words.
    pub fn as_bool(&self) -> Option<bool> {
        self.read_inline::<BoolValue>(BoolValue::descriptor())
            .map(|v| v.0)
    }

    /// Read a task-handle payload. Returns `None` for non-`HANDLE` words.
    pub fn as_handle(&self) -> Option<u64> {
        self.read_inline::<HandleValue>(HandleValue::descriptor())
            .map(|v| v.0)
    }

    /// Borrow a string payload. Returns `None` for non-`STRING` words.
    pub fn as_str(&self) -> Option<&str> {
        self.read_heap::<StringValue>(StringValue::descriptor())
            .map(|v| v.0.as_str())
    }

    /// Borrow a list payload. Returns `None` for non-`LIST` words.
    pub fn as_list(&self) -> Option<&Vec<Value>> {
        self.read_heap::<ListValue>(ListValue::descriptor())
            .map(|v| &v.0)
    }

    /// Borrow a list payload mutably, detaching the shared buffer first when
    /// clones exist. Returns `None` for non-`LIST` words. This is the choke
    /// point every future in-place container mutation must go through.
    /// Frozen (`CONST`-owned) buffers refuse: `None` without detaching,
    /// so an attempted write can never observe or disturb the buffer.
    pub fn as_list_mut(&mut self) -> Option<&mut Vec<Value>> {
        if self.is_frozen() {
            return None;
        }
        self.read_heap_mut::<ListValue>(ListValue::descriptor())
            .map(|v| &mut v.0)
    }

    /// Borrow a map payload. Returns `None` for non-`MAP` words.
    pub fn as_map(&self) -> Option<&BTreeMap<String, Value>> {
        self.read_heap::<MapValue>(MapValue::descriptor())
            .map(|v| &v.0)
    }

    /// Borrow a map payload mutably, detaching the shared buffer first when
    /// clones exist. Returns `None` for non-`MAP` words. This is the choke
    /// point every future in-place container mutation must go through.
    /// Frozen (`CONST`-owned) buffers refuse like lists above.
    pub fn as_map_mut(&mut self) -> Option<&mut BTreeMap<String, Value>> {
        if self.is_frozen() {
            return None;
        }
        self.read_heap_mut::<MapValue>(MapValue::descriptor())
            .map(|v| &mut v.0)
    }

    /// Whether this word names a frozen (`CONST`-owned) container
    /// buffer. Non-containers never freeze: rebinding a `LET` that
    /// happens to hold a frozen value stays legal, only writes into
    /// the buffer fail.
    pub fn is_frozen(&self) -> bool {
        if let Some(list) = self.read_heap::<ListValue>(ListValue::descriptor()) {
            return list.1;
        }
        if let Some(map) = self.read_heap::<MapValue>(MapValue::descriptor()) {
            return map.1;
        }
        false
    }

    /// Deep-freeze one value for `CONST` ownership: rebuild every
    /// reachable `LIST`/`MAP` on fresh buffers with the frozen flag
    /// set, so the tree shares nothing with the bindings it was built
    /// from. Scalars (including strings, which have no in-place
    /// mutator) clone as-is. The result reads exactly like the input
    /// and refuses every in-place write.
    pub fn deep_freeze(value: &Value) -> Value {
        if let Some(list) = value.as_list() {
            let items: Vec<Value> = list.iter().map(Self::deep_freeze).collect();
            let mut out = Self::list(items);
            if let Some(slot) = out.read_heap_mut::<ListValue>(ListValue::descriptor()) {
                slot.1 = true;
            }
            return out;
        }
        if let Some(map) = value.as_map() {
            let entries: BTreeMap<String, Value> = map
                .iter()
                .map(|(k, v)| (k.clone(), Self::deep_freeze(v)))
                .collect();
            let mut out = Self::map(entries);
            if let Some(slot) = out.read_heap_mut::<MapValue>(MapValue::descriptor()) {
                slot.1 = true;
            }
            return out;
        }
        value.clone()
    }

    /// Clone the pipe handle out of a `PIPE` word. Returns `None` for
    /// non-`PIPE` words. The clone shares the backend cell.
    /// Walk `keys` over maps and lists from `self`: the single owner
    /// for `$var.path.0` traversal behind call args, template
    /// expansion, and eval key paths. Returns the reached value by
    /// reference; callers clone when they need ownership. Failures
    /// are site-agnostic shapes; each call site maps them to its own
    /// diagnostics, so messages stay byte-identical while the walk
    /// lives once.
    pub fn traverse_key_path<'v>(
        mut current: &'v Value,
        keys: &[String],
    ) -> Result<&'v Value, TraverseError> {
        for segment in keys {
            if let Some(map) = current.as_map() {
                current = map.get(segment).ok_or_else(|| TraverseError::MissingKey {
                    key: segment.clone(),
                })?;
            } else if let Some(list) = current.as_list() {
                let idx: usize = segment.parse().map_err(|_| TraverseError::BadIndex {
                    segment: segment.clone(),
                })?;
                current = list.get(idx).ok_or(TraverseError::IndexOutOfBounds {
                    index: idx,
                    len: list.len(),
                })?;
            } else {
                return Err(TraverseError::OnPrimitive {
                    segment: segment.clone(),
                });
            }
        }
        Ok(current)
    }

    pub fn as_pipe_handle(&self) -> Option<PipeHandle> {
        self.read_heap::<PipeValue>(PipeValue::descriptor())
            .map(|v| v.0.clone())
    }

    /// Read a duration payload. Returns `None` for non-`DURATION` words.
    pub fn as_duration(&self) -> Option<Duration> {
        self.read_heap::<DurationValue>(DurationValue::descriptor())
            .map(|v| v.0)
    }

    /// Borrow a path payload. Returns `None` for non-`PATH` words.
    #[allow(clippy::disallowed_types)]
    pub fn as_path(&self) -> Option<&std::path::Path> {
        self.read_heap::<PathValue>(PathValue::descriptor())
            .map(|v| v.0.as_path())
    }
}

impl Clone for Value {
    fn clone(&self) -> Self {
        let payload = unsafe { (self.vtable.clone)(self.payload) };
        Self {
            vtable: self.vtable,
            payload,
        }
    }
}

impl Drop for Value {
    fn drop(&mut self) {
        unsafe { (self.vtable.drop)(self.payload) };
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        if !std::ptr::eq(self.vtable, other.vtable) {
            return false;
        }
        unsafe { (self.vtable.eq)(self.payload, other.payload) }
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}(", self.vtable.name)?;
        unsafe { (self.vtable.fmt)(self.payload, f) }?;
        write!(f, ")")
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        unsafe { (self.vtable.fmt)(self.payload, f) }
    }
}

/// Export hook for a DSL payload type, implemented by `#[oxdock_type]` on
/// the payload struct itself. The canonical descriptor singleton backs
/// every word of the type; user code never names a generated symbol.
pub trait OxDockType {
    /// The canonical descriptor deriving from the struct's name plus doc
    /// comments. The same reference every call: pointer-compare words
    /// against it.
    fn descriptor() -> &'static TypeDescriptor;
}

/// Vtable for one type: lifecycle plus operations. All hooks are plain
/// function pointers (never closures) so descriptors stay `Copy` and the
/// global table hands them out by value. Every hook documents the payload
/// domain it expects; calling one with a foreign payload is unsound, and
/// every call site is a single choke point reviewed with the layout.
///
/// `unshare` is the copy-on-write gate: it rewrites the payload to a
/// uniquely owned buffer when necessary and returns a mutable pointer the
/// caller exclusively owns. Mutation must always go through
/// [`Value::read_heap_mut`]; deriving `&mut` from a payload any other way
/// is unsound for shared heaps.
#[derive(Clone, Copy)]
pub struct TypeDescriptor {
    pub name: &'static str,
    pub summary: &'static str,
    pub docs: &'static str,
    pub examples: &'static [crate::command::Example],
    pub clone: unsafe fn(ValuePayload) -> ValuePayload,
    pub drop: unsafe fn(ValuePayload),
    pub eq: unsafe fn(ValuePayload, ValuePayload) -> bool,
    pub fmt: unsafe fn(ValuePayload, &mut fmt::Formatter<'_>) -> fmt::Result,
    pub unshare: unsafe fn(&mut ValuePayload) -> *mut (),
}

// ---------------------------------------------------------------------------
// Payload adapters: one inline set, one exclusive-heap set, and one shared-
// heap set drive `clone`/`drop`/`eq`/`fmt`/`unshare` for every type through
// monomorphic function pointers. These are `pub` solely so `#[oxdock_type]`-
// generated descriptors can name them; hosts never call them directly.
// ---------------------------------------------------------------------------

/// Copy a `Copy` value's bytes into a payload. Panics when `T` exceeds 64
/// bits: such types must use the heap path.
pub fn store_inline<T>(value: T) -> ValuePayload
where
    T: Copy + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
{
    assert!(
        std::mem::size_of::<T>() <= 8,
        "inline payloads hold at most 64 bits"
    );
    let mut bits: u64 = 0;
    unsafe {
        std::ptr::copy_nonoverlapping(
            &value as *const T as *const u8,
            &mut bits as *mut u64 as *mut u8,
            std::mem::size_of::<T>(),
        );
    }
    // No `mem::forget`: `T: Copy` has no finalizer, so the source needs no
    // suppression after its bytes are copied out.
    ValuePayload { as_u64: bits }
}

/// Reconstruct a `Copy` value from an inline payload.
///
/// # Safety
/// The payload must hold bytes stored by [`store_inline`] for `T`.
pub unsafe fn load_inline<T>(payload: ValuePayload) -> T
where
    T: Copy + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
{
    // (Spelled as an explicit gate because `debug_assert!` expands to the
    // banned `cfg!` macro.)
    #[cfg(debug_assertions)]
    if std::mem::size_of::<T>() > 8 {
        panic!("inline payloads hold at most 64 bits");
    }
    let mut value = std::mem::MaybeUninit::<T>::uninit();
    unsafe {
        std::ptr::copy_nonoverlapping(
            &payload.as_u64 as *const u64 as *const u8,
            value.as_mut_ptr() as *mut u8,
            std::mem::size_of::<T>(),
        );
        value.assume_init()
    }
}

/// Inline `clone`: payloads are plain bytes.
///
/// # Safety
/// The payload must hold inline bytes (never a live pointer).
pub unsafe fn clone_copy(payload: ValuePayload) -> ValuePayload {
    payload
}

/// Inline `drop`: nothing owns anything.
///
/// # Safety
/// The payload must hold inline bytes (never a live pointer).
pub unsafe fn drop_noop(_payload: ValuePayload) {}

/// Inline `eq`: reconstruct both sides and compare.
///
/// # Safety
/// Both payloads must hold bytes stored by [`store_inline`] for `T`.
pub unsafe fn eq_inline<T>(a: ValuePayload, b: ValuePayload) -> bool
where
    T: Copy + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
{
    unsafe { load_inline::<T>(a) == load_inline::<T>(b) }
}

/// Inline `fmt`: reconstruct and render.
///
/// # Safety
/// The payload must hold bytes stored by [`store_inline`] for `T`.
pub unsafe fn fmt_inline<T>(payload: ValuePayload, f: &mut fmt::Formatter) -> fmt::Result
where
    T: Copy + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
{
    write!(f, "{}", unsafe { load_inline::<T>(payload) })
}

/// Heap `clone`: deep-copy the box.
///
/// # Safety
/// The payload must own a `Box<T>` exactly once.
pub unsafe fn clone_boxed<T>(payload: ValuePayload) -> ValuePayload
where
    T: Clone + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
{
    let source = unsafe { &*(payload.as_ptr as *const T) };
    ValuePayload {
        as_ptr: Box::into_raw(Box::new(source.clone())) as *mut (),
    }
}
/// Heap `drop`: free the box.
///
/// # Safety
/// The payload must own a `Box<T>` exactly once; it must never be used
/// again afterwards.
pub unsafe fn drop_boxed<T>(payload: ValuePayload)
where
    T: Clone + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
{
    drop(unsafe { Box::from_raw(payload.as_ptr as *mut T) });
}

/// Heap `eq`: compare the boxed values.
///
/// # Safety
/// Both payloads must own a `Box<T>` exactly once.
pub unsafe fn eq_boxed<T>(a: ValuePayload, b: ValuePayload) -> bool
where
    T: Clone + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
{
    let left = unsafe { &*(a.as_ptr as *const T) };
    let right = unsafe { &*(b.as_ptr as *const T) };
    left == right
}

/// Heap `fmt`: render the boxed value.
///
/// # Safety
/// The payload must own a `Box<T>` exactly once.
pub unsafe fn fmt_boxed<T>(payload: ValuePayload, f: &mut fmt::Formatter) -> fmt::Result
where
    T: Clone + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
{
    let value = unsafe { &*(payload.as_ptr as *const T) };
    write!(f, "{value}")
}

/// Shared-heap `clone`: bump the `Arc` strong count, sharing the buffer.
/// `O(1)` with no allocation.
///
/// # Safety
/// The payload must co-own an `Arc<T>` buffer minted by
/// [`Value::mint_heap_shared`] and cloned only through this hook, so one
/// outstanding strong count exists per live word.
pub unsafe fn clone_shared<T>(payload: ValuePayload) -> ValuePayload
where
    T: Clone + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
{
    unsafe { std::sync::Arc::increment_strong_count(payload.as_ptr as *const T) };
    payload
}

/// Shared-heap `drop`: release one `Arc` strong count, freeing the buffer
/// only when the final word drops.
///
/// # Safety
/// The payload must co-own an `Arc<T>` buffer; it must never be used again
/// afterwards.
pub unsafe fn drop_shared<T>(payload: ValuePayload)
where
    T: Clone + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
{
    drop(unsafe { std::sync::Arc::from_raw(payload.as_ptr as *const T) });
}

/// Shared-heap `eq`: compare the shared values.
///
/// # Safety
/// Both payloads must co-own an `Arc<T>` buffer.
pub unsafe fn eq_shared<T>(a: ValuePayload, b: ValuePayload) -> bool
where
    T: Clone + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
{
    let left = unsafe { &*(a.as_ptr as *const T) };
    let right = unsafe { &*(b.as_ptr as *const T) };
    left == right
}

/// Shared-heap `fmt`: render the shared value.
///
/// # Safety
/// The payload must co-own an `Arc<T>` buffer.
pub unsafe fn fmt_shared<T>(payload: ValuePayload, f: &mut fmt::Formatter) -> fmt::Result
where
    T: Clone + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
{
    let value = unsafe { &*(payload.as_ptr as *const T) };
    write!(f, "{value}")
}

/// Inline `unshare`: inline words hold bytes, not a heap buffer, so there
/// is nothing to hand out mutably. Panics: reaching this hook means
/// [`Value::read_heap_mut`] was called with an inline descriptor, a caller
/// bug (mirrors [`store_inline`]'s size assert).
///
/// # Safety
/// The payload must hold inline bytes (never a live pointer).
pub unsafe fn unshare_inline(payload: &mut ValuePayload) -> *mut () {
    let _ = payload;
    panic!("inline words have no heap buffer to unshare");
}

/// Exclusive-heap `unshare`: the box is already uniquely owned, so the
/// payload is returned unchanged with no allocation.
///
/// # Safety
/// The payload must own a `Box<T>` exactly once. The returned pointer must
/// only be written through while this word stays the sole owner.
pub unsafe fn unshare_boxed<T>(payload: &mut ValuePayload) -> *mut ()
where
    T: Clone + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
{
    unsafe { payload.as_ptr }
}

/// Shared-heap `unshare`: detach on write. When the strong count is 1 the
/// payload is returned unchanged (in-place, no allocation); otherwise the
/// buffer is cloned, the word is rewritten to the private buffer, and the
/// other clones keep the original. Either way the returned pointer addresses
/// a buffer this word uniquely owns.
///
/// # Safety
/// The payload must co-own an `Arc<T>` buffer minted by
/// [`Value::mint_heap_shared`] with one outstanding strong count per live
/// word. The returned pointer must only be written through while this word
/// stays the sole owner of its (possibly fresh) buffer.
pub unsafe fn unshare_shared<T>(payload: &mut ValuePayload) -> *mut ()
where
    T: Clone + PartialEq + fmt::Display + fmt::Debug + Send + Sync + 'static,
{
    let raw = unsafe { payload.as_ptr } as *const T;
    let mut shared = unsafe { std::sync::Arc::from_raw(raw) };
    let unique = std::sync::Arc::make_mut(&mut shared);
    let out = unique as *mut T;
    payload.as_ptr = std::sync::Arc::into_raw(shared) as *mut ();
    out as *mut ()
}

/// One key-path hop failure, site-agnostic: every expansion and eval
/// site maps these to its own diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraverseError {
    /// Map hop naming an absent key.
    MissingKey { key: String },
    /// Non-numeric segment on a list.
    BadIndex { segment: String },
    /// Numeric index past the end of a list.
    IndexOutOfBounds { index: usize, len: usize },
    /// Any hop into a scalar value.
    OnPrimitive { segment: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semaphore_counts_exactly_to_cap() {
        let sem = Value::semaphore(2);
        let inner = sem.as_semaphore().expect("SEMAPHORE word");
        assert_eq!(inner.available(), 2);
        assert!(inner.try_acquire());
        assert_eq!(inner.available(), 1);
        assert!(inner.try_acquire());
        assert_eq!(inner.available(), 0);
        assert!(!inner.try_acquire());
        inner.release();
        assert_eq!(inner.available(), 1);
    }

    #[test]
    fn semaphore_words_share_one_backend_by_identity() {
        let first = Value::semaphore(1);
        let alias = first.clone();
        assert_eq!(&alias, &first);
        assert_eq!(format!("{first}"), "<semaphore>");
        // One acquire through either word exhausts the shared count.
        assert!(first.as_semaphore().expect("backend").try_acquire());
        assert!(!alias.as_semaphore().expect("backend").try_acquire());
        // Distinct declarations never alias; non-words read as absent.
        assert_ne!(Value::semaphore(1), first);
        assert!(Value::int(1).as_semaphore().is_none());
    }

    #[test]
    fn permit_last_drop_releases_exactly_once() {
        let sem = Value::semaphore(1);
        let inner = sem.as_semaphore().expect("backend");
        assert!(inner.try_acquire());
        let first = Value::permit(&inner);
        assert_eq!(format!("{first}"), "<permit>");
        let second = first.clone();
        assert_eq!(&first, &second);
        drop(first);
        assert_eq!(inner.available(), 0);
        drop(second);
        assert_eq!(inner.available(), 1);
    }

    #[test]
    fn permit_releases_when_holder_panics() {
        let sem = Value::semaphore(1);
        let inner = sem.as_semaphore().expect("backend");
        let worker = {
            let inner = std::sync::Arc::clone(&inner);
            std::thread::spawn(move || {
                assert!(inner.try_acquire());
                let _permit = Value::permit(&inner);
                panic!("worker fails holding the permit");
            })
        };
        assert!(worker.join().is_err());
        assert_eq!(inner.available(), 1);
    }

    #[test]
    fn semaphore_holds_cap_under_contention() {
        use std::sync::atomic::Ordering;
        let sem = Value::semaphore(4);
        let inner = sem.as_semaphore().expect("backend");
        let holders = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut threads = Vec::new();
        for _ in 0..8 {
            let inner = std::sync::Arc::clone(&inner);
            let holders = std::sync::Arc::clone(&holders);
            let peak = std::sync::Arc::clone(&peak);
            threads.push(std::thread::spawn(move || {
                let mut acquired = 0;
                while acquired < 25 {
                    if inner.try_acquire() {
                        {
                            // Release rides the permit word's drop: the
                            // scope exit below hands the permit back.
                            let _permit = Value::permit(&inner);
                            let current = holders.fetch_add(1, Ordering::SeqCst) + 1;
                            peak.fetch_max(current, Ordering::SeqCst);
                            std::thread::yield_now();
                            holders.fetch_sub(1, Ordering::SeqCst);
                        }
                        acquired += 1;
                    } else {
                        std::thread::yield_now();
                    }
                }
            }));
        }
        for thread in threads {
            thread.join().expect("worker joins");
        }
        // 200 acquisitions, never more than 4 inside at once, every
        // permit handed back: exact accounting under contention.
        assert!(peak.load(Ordering::SeqCst) <= 4);
        assert_eq!(holders.load(Ordering::SeqCst), 0);
        assert_eq!(inner.available(), 4);
    }
}
