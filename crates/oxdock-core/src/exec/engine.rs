//! Fluent host-extension facade: register functions, types, and closed
//! literal sets, then run scripts.
//!
//! Raw pipeline setup (filesystem resolver, process manager, IO, registry
//! assembly) lives here, so downstream integrations never touch it:
//!
//! ```rust
//! use oxdock_core::{DiagnosticResult, Engine, OxDockFn, OxDockType, Value};
//! use oxdock_func_macro::{oxdock_enum, oxdock_func, oxdock_type};
//! use std::fmt;
//!
//! /// Opaque label type.
//! #[oxdock_type(name = "ENGINE_DOCTEST_TAG")]
//! #[derive(Debug, Clone, PartialEq)]
//! struct EngineTag(String);
//!
//! impl fmt::Display for EngineTag {
//!     fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
//!         write!(f, "tag:{}", self.0)
//!     }
//! }
//!
//! /// Mint one opaque label.
//! #[oxdock_func(pure)]
//! fn engine_make_tag() -> DiagnosticResult<Value> {
//!     Ok(Value::mint_heap(EngineTag::descriptor(), EngineTag("demo".into())))
//! }
//!
//! /// Closed string set. The macro converts each PascalCase variant
//! /// ident to a snake_case literal (`FastPath` becomes `"fast_path"`)
//! /// at compile time. Nothing is inferred later: the literals are
//! /// baked into the generated code.
//! #[oxdock_enum]
//! #[derive(Debug, Clone, Copy, PartialEq, Eq)]
//! enum EngineMode {
//!     FastPath,
//!     SlowPath,
//! }
//!
//! fn main() {
//!     let temp = oxdock_fs::GuardedPath::tempdir().unwrap();
//!     let root = temp.as_guarded_path().clone();
//!     let mut engine = Engine::new();
//!     engine.register_module(
//!         oxdock_core::HostModule {
//!             name: "DEMO".to_string(),
//!             funcs: vec![EngineMakeTag::registration()],
//!             types: vec![EngineTag::descriptor()],
//!             record_schemas: vec![],
//!             literal_types: vec![],
//!             states: vec![],
//!         }
//!         // Registered under this exact ALL_UPPERCASE name. The name
//!         // is supplied here, not derived from the enum name.
//!         .with_literal_type::<EngineMode>("ENGINE_MODE"),
//!     );
//!     // In scripts, the type word must be ALL_UPPERCASE and the
//!     // quoted value must match a literal exactly.
//!     let run = engine
//!         .run_script(
//!             &root,
//!             "IMPORT [DEMO]\nLET $t: ENGINE_DOCTEST_TAG = ENGINE_MAKE_TAG()\nLET $m: ENGINE_MODE = \"fast_path\"\n",
//!         )
//!         .expect("script runs");
//!     assert!(run.bindings.contains_key("t"));
//!     assert_eq!(run.bindings.get("m").and_then(|v| v.as_str()), Some("fast_path"));
//! }
//! ```
//!
//! Hosts that need more than the defaults (a sandboxed process manager, a
//! caller-built filesystem, custom IO) stay on the same facade: pick the
//! manager as the type parameter, stage IO with [`Engine::with_io`], and run
//! with [`Engine::run_steps_on`] or [`Engine::run_script_on`]. The free
//! [`run_steps_with_manager_with_modules`](super::run_steps_with_manager_with_modules)
//! function remains for callers that never stage host surface at all.
//!
//! Registration shapes behind the macros (pure vs stateful functions,
//! heap vs inline types):
//!
//! ```rust
//! use oxdock_func_macro::{oxdock_func, oxdock_type};
//! use ::oxdock_core::{DiagnosticResult, OxDockFn, OxDockType};
//! use ::oxdock_process::DefaultProcessManager;
//!
//! /// Echo one value back.
//! #[oxdock_func(pure, name = "ECHO_VAL")]
//! fn echo_val(val: ::oxdock_core::Value) -> ::oxdock_core::DiagnosticResult<::oxdock_core::Value> {
//!     Ok(val)
//! }
//!
//! /// Read an environment variable, defaulting to empty.
//! #[oxdock_func(name = "ENV_OR", returns = ::oxdock_core::TypeTag::String)]
//! fn env_or<P: ::oxdock_core::ProcessManager>(
//!     cx: &mut ::oxdock_core::StepCtx<P>,
//!     key: String,
//! ) -> ::oxdock_core::DiagnosticResult<::oxdock_core::Value> {
//!     Ok(::oxdock_core::Value::string(cx.get_env(&key).unwrap_or_default()))
//! }
//!
//! /// Dense vector embedding.
//! ///
//! /// Heap type: one box allocation per word.
//! #[oxdock_type(name = "EMBEDDING")]
//! #[derive(Debug, Clone, PartialEq)]
//! struct Embedding(Vec<f32>);
//!
//! impl ::std::fmt::Display for Embedding {
//!     fn fmt(&self, f: &mut ::std::fmt::Formatter) -> ::std::fmt::Result {
//!         write!(f, "embedding[{}]", self.0.len())
//!     }
//! }
//!
//! /// Entity handle.
//! ///
//! /// Inline type: zero allocation, rides in the payload.
//! #[oxdock_type(name = "ENTITY", inline)]
//! #[derive(Clone, Copy, PartialEq)]
//! struct EntityId(u64);
//!
//! impl ::std::fmt::Display for EntityId {
//!     fn fmt(&self, f: &mut ::std::fmt::Formatter) -> ::std::fmt::Result {
//!         write!(f, "entity#{}", self.0)
//!     }
//! }
//! impl ::std::fmt::Debug for EntityId {
//!     fn fmt(&self, f: &mut ::std::fmt::Formatter) -> ::std::fmt::Result {
//!         write!(f, "EntityId({})", self.0)
//!     }
//! }
//!
//! fn main() {
//!     let entry: ::oxdock_core::HostRegistration<::oxdock_process::DefaultProcessManager> =
//!         EchoVal::registration();
//!     let ::oxdock_core::HostRegistration::Pure { meta, .. } = entry else {
//!         panic!("pure functions register Pure entries");
//!     };
//!     assert_eq!(meta.name, "ECHO_VAL");
//!     assert_eq!(meta.summary, "Echo one value back.");
//!     assert_eq!(meta.params.expect("one param").len(), 1);
//!
//!     let stateful =
//!         <EnvOr as OxDockFn<DefaultProcessManager>>::registration();
//!     let ::oxdock_core::HostRegistration::Stateful { meta, .. } = stateful else {
//!         panic!("context functions register Stateful entries");
//!     };
//!     assert_eq!(meta.name, "ENV_OR");
//!
//!     let descriptor = Embedding::descriptor();
//!     assert_eq!(descriptor.name, "EMBEDDING");
//!     assert_eq!(descriptor.summary, "Dense vector embedding.");
//! }
//! ```

use std::collections::BTreeMap;
use std::fmt;

use oxdock_diagnostics::DiagnosticResult;
use oxdock_fs::{GuardedPath, PathResolver, WorkspaceFs};
use oxdock_parser::{Step, Value};
use oxdock_process::{DefaultProcessManager, ProcessManager, default_process_manager};

use super::io::ExecIo;
use super::native::{HostModule, std_module_table};

/// Output of one [`Engine`] run: the final working directory, the filesystem
/// handle the run executed against, and the top-level script variable
/// bindings captured at completion.
pub struct EngineOutput {
    /// Working directory when the last step finished.
    pub cwd: GuardedPath,
    /// Filesystem handle the run executed against.
    pub fs: Box<dyn WorkspaceFs>,
    /// Top-level script variables (`FUNC` bodies and loop scopes excluded).
    pub bindings: BTreeMap<String, Value>,
}

impl fmt::Debug for EngineOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineOutput")
            .field("cwd", &self.cwd.as_path().display().to_string())
            .field("bindings", &self.bindings)
            .finish_non_exhaustive()
    }
}

/// Host-extension engine: the single front door for registering Rust
/// functions and types and running scripts against them.
///
/// The type parameter selects the process manager: the default
/// [`DefaultProcessManager`] runs real subprocesses, while test harnesses
/// pass their mock (`Engine::<MockProcessManager>::new_custom()` in
/// `crates/oxdock-core/tests/integration/custom_types.rs` shows the shape).
/// Staged IO applies to every run; the process manager and the filesystem
/// are chosen per run, so one engine serves many roots.
pub struct Engine<P: ProcessManager = DefaultProcessManager> {
    modules: Vec<HostModule<P>>,
    io: ExecIo,
    staged_funcs: super::native::FunctionRegistry<P>,
    staged_types: super::state::TypeSnapshot,
    staged_states: std::collections::HashMap<
        (String, std::any::TypeId),
        std::sync::Arc<dyn std::any::Any + Send + Sync>,
    >,
}

impl<P: ProcessManager> Engine<P> {
    /// Empty engine for a custom process manager, with default IO and no
    /// host surface. Prefer [`Engine::new`] for the default manager: a
    /// bare `Engine::new()` pins the manager type for inference, while
    /// this constructor needs the turbofish (`Engine::<Mock>::new_custom()`).
    /// `Engine::<P>::default()` works the same way.
    pub fn new_custom() -> Self {
        Self {
            modules: Vec::new(),
            io: ExecIo::new(),
            staged_funcs: super::native::FunctionRegistry::with_builtins(),
            staged_types: super::state::TypeSnapshot::new(),
            staged_states: std::collections::HashMap::new(),
        }
    }

    /// Stage custom IO (for example inherited environment overrides) for
    /// every run. Chainable.
    pub fn with_io(mut self, io: ExecIo) -> Self {
        self.io = io;
        self
    }

    /// Register a host library module: its functions become callable as
    /// `MODULE::NAME`, its types join the run's name directory. Chainable.
    /// Group `#[oxdock_func]` markers (for example `MakeTag` for
    /// `make_tag`) with their `#[oxdock_type]` payloads here. Panics on a
    /// duplicate qualified function name, including collisions with `STD`
    /// builtins, and on a duplicate qualified type or schema with a
    /// different shape. Staging reuses the runtime gatekeepers
    /// (`FunctionRegistry` + `TypeSnapshot::insert_host_type`), so the
    /// registry re-check at run time cannot disagree.
    pub fn register_module(&mut self, module: HostModule<P>) -> &mut Self {
        super::native::check_module_name(&module.name);
        // Incremental staging validation: apply only the new module to the
        // persisted registries. Single owner with the runtime gatekeepers,
        // O(1) per registration instead of rebuilding from scratch.
        super::native::apply_host_module(
            &mut self.staged_funcs,
            &mut self.staged_types,
            &mut self.staged_states,
            &module,
        );
        self.modules.push(module);
        self
    }

    /// Parse-time module table for this engine: stock `STD` builtins plus
    /// every staged host module (function names and RPN eligibility).
    /// Unknown modules stay unknown: the `oxdock!` macro declares its own
    /// opaque modules via the `modules:` prefix instead.
    pub fn module_table(&self) -> oxdock_parser::ModuleTable {
        let mut table = std_module_table();
        for module in &self.modules {
            let entry = super::native::module_table_funcs(module);
            table.modules.insert(module.name.clone(), Some(entry));
        }
        table
    }

    /// Parse and run `script` on a caller-built filesystem with `process`
    /// as the manager and the registered host surface available.
    pub fn run_script_on(
        &self,
        fs: Box<dyn WorkspaceFs>,
        script: &str,
        process: P,
    ) -> DiagnosticResult<EngineOutput> {
        let steps = crate::parse_script_with_modules(script, self.module_table())?;
        self.run_steps_on(fs, &steps, process)
    }

    /// Run already parsed `steps` (for example from the `oxdock!` macro,
    /// which builds the same DSL at compile time) on a caller-built
    /// filesystem with `process` as the manager and the registered host
    /// surface available.
    pub fn run_steps_on(
        &self,
        fs: Box<dyn WorkspaceFs>,
        steps: &[Step],
        process: P,
    ) -> DiagnosticResult<EngineOutput> {
        let (cwd, fs, bindings) = super::run_steps_with_manager_with_modules(
            fs,
            steps,
            process,
            self.io.clone(),
            self.modules.clone(),
        )?;
        Ok(EngineOutput { cwd, fs, bindings })
    }

    /// Parse and run the script file at `path` on a caller-built
    /// filesystem, with the entry file set so nested imports resolve
    /// against the file's directory (like the CLI running a script
    /// file), not the workspace root. Without this, a script run from
    /// its text resolves sibling imports against the root and fails
    /// to find them.
    pub fn run_script_file_on(
        &self,
        fs: Box<dyn WorkspaceFs>,
        path: &GuardedPath,
        script: &str,
        process: P,
    ) -> DiagnosticResult<EngineOutput> {
        let steps = crate::parse_script_with_modules(script, self.module_table())?;
        let (cwd, fs, bindings) = super::run_steps_with_manager_with_modules_and_entry(
            fs,
            &steps,
            process,
            self.io.clone(),
            self.modules.clone(),
            Some(path.clone()),
        )?;
        Ok(EngineOutput { cwd, fs, bindings })
    }
}

impl Engine<DefaultProcessManager> {
    /// Empty engine with default IO and no host surface. Concrete by
    /// construction, so `let mut engine = Engine::new()` needs no
    /// annotation; custom managers use `Engine::<P>::new_custom()`.
    pub fn new() -> Self {
        Self::new_custom()
    }

    /// Parse and run `script` with `root` as the workspace, with the
    /// registered host surface available. Uses the default process manager
    /// and a resolver built from `root`.
    pub fn run_script(&self, root: &GuardedPath, script: &str) -> DiagnosticResult<EngineOutput> {
        let steps = crate::parse_script_with_modules(script, self.module_table())?;
        self.run_steps_without_snapshot(root, &steps)
    }

    /// Run already parsed `steps` (for example from the `oxdock!` macro,
    /// which builds the same DSL at compile time) directly against `root`
    /// with the registered host surface available. Writes land exactly in
    /// `root`; for the lazy snapshot default use [`Engine::run_steps`].
    /// Uses the default process manager and a resolver built from `root`.
    pub fn run_steps_without_snapshot(
        &self,
        root: &GuardedPath,
        steps: &[Step],
    ) -> DiagnosticResult<EngineOutput> {
        let resolver = PathResolver::new_guarded(root.clone(), root.clone())?;
        let fs: Box<dyn WorkspaceFs> = Box::new(resolver);
        self.run_steps_on(fs, steps, default_process_manager())
    }

    /// Run already parsed `steps` with the CLI default: a lazily-created
    /// snapshot. No temporary directory exists until the first
    /// snapshot-targeted resolution; reads fall through to the build
    /// context. Carries the engine's registered host surface and IO;
    /// for bindings and the snapshot handle see the output.
    pub fn run_steps(
        &self,
        build_context: &GuardedPath,
        steps: &[Step],
    ) -> DiagnosticResult<super::LazyRunOutput> {
        super::run_steps_with_lazy_snapshot_and_modules(
            build_context,
            steps,
            self.io.clone(),
            self.modules.clone(),
        )
    }
}

impl<P: ProcessManager> Default for Engine<P> {
    fn default() -> Self {
        Self::new_custom()
    }
}
