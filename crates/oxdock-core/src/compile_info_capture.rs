//! Build-time captured compilation info: typed consts written
//! by this crate's build script into `OUT_DIR` (see
//! `oxdock_fs::env::compile_info_source`).
//!
//! This module lives at the crate root, outside `exec/`,
//! because the geometry lock bans `include!` in `exec/` files
//! (Audit 1): generated code enters here, visibly, and the
//! executor only reads the consts.

include!(concat!(env!("OUT_DIR"), "/compile_info.rs"));
