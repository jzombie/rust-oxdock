//! Shared loopback-harness helpers for the installer test binaries.
//!
//! Both harnesses (integration and fuzz) record the Authorization
//! header each hop carried. Transports may emit the auth scheme in
//! any case. The scheme is case-insensitive, so recorded values are
//! canonicalized through the one owner below before comparison.
//! The credential after the scheme is case-sensitive and is never
//! touched.

/// Canonicalize the scheme of an Authorization header value.
///
/// A `bearer` scheme in any case becomes `Bearer`. Every other
/// value, and everything after the first space, is returned
/// unchanged.
pub fn normalize_auth_scheme(value: &str) -> String {
    match value.split_once(' ') {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("bearer") => {
            format!("Bearer {rest}")
        }
        _ if value.eq_ignore_ascii_case("bearer") => "Bearer".to_string(),
        _ => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_auth_scheme;

    #[test]
    fn recorded_auth_scheme_case_is_normalized() {
        // Lowercase and uppercase schemes canonicalize. The credential
        // keeps its exact case: only the scheme is case-insensitive.
        assert_eq!(
            normalize_auth_scheme("bearer secret-token"),
            "Bearer secret-token"
        );
        assert_eq!(
            normalize_auth_scheme("BEARER Secret-Token"),
            "Bearer Secret-Token"
        );
        assert_eq!(
            normalize_auth_scheme("Bearer secret-token"),
            "Bearer secret-token"
        );
        assert_eq!(normalize_auth_scheme("bearer"), "Bearer");
        // Adjacent legal shapes pass through untouched.
        assert_eq!(normalize_auth_scheme("Basic abc"), "Basic abc");
        assert_eq!(
            normalize_auth_scheme("BearerX secret-token"),
            "BearerX secret-token"
        );
        assert_eq!(normalize_auth_scheme(""), "");
    }
}
