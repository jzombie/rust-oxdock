use oxdock_diagnostics::DiagnosticResult;
use oxdock_fs::{GuardedPath, PathResolver};

/// Read text through the guarded resolver.
pub fn read_text(
    resolver: &PathResolver,
    root: &GuardedPath,
    rel: &str,
) -> DiagnosticResult<String> {
    let path = root.join(rel)?;
    resolver.read_to_string(&path)
}
