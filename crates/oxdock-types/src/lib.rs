//! Leaf DSL value and type vocabulary for OxDock.
//!
//! This crate owns the dependency-free vocabulary that both the parser
//! and the executor share: naming constants, values, tags, guards,
//! and module tables. It depends only on `oxdock-diagnostics`,
//! `oxdock-func-macro`, and `oxdock-pipe`: never on `oxdock-parser`,
//! `oxdock-binder`, or `oxdock-exec`. That direction is load bearing
//! for the Cargo DAG lock in issue 373.

extern crate self as oxdock_types;

pub mod command;
pub mod constants;
pub mod diagnostics;
pub mod guards;
pub mod literal;
pub mod modules;
pub mod ops;
pub mod sites;
pub mod tag;
pub mod value;

pub use command::*;
pub use constants::*;
pub use diagnostics::*;
pub use guards::*;
pub use literal::*;
pub use modules::*;
pub use ops::*;
pub use sites::*;
pub use tag::*;
pub use value::*;
