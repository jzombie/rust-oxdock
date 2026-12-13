//! Read-chunk size shared by streaming reads over pipes, files,
//! and content hashing. The single spelling lives here.

/// Standard chunk size for all I/O handlers.
pub const CHUNK_SIZE: usize = 8192;
