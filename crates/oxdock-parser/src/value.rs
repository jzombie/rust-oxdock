//! Value words re-exported from `oxdock-types`.
//!
//! The word representation, descriptors, and payload adapters live in
//! [`oxdock_types::value`], the single representation for every type.
//! This module re-exports them so existing `oxdock_parser::value`
//! paths keep compiling.

pub use oxdock_types::value::*;
