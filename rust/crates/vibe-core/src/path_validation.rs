//! Path-safety validation shared across copy and untrusted-stdin boundaries.
//!
//! Ported from `packages/core/src/utils/copy/validation.ts` (`validatePath`).
//! Rejects null bytes, newlines (`\n`/`\r`), an empty/whitespace-only path, and
//! shell command-substitution patterns (`$(` / backtick).
//!
//! Placed in its own foundational module so both `vibe-copy` and `vibe-hooks`
//! (the untrusted stdin boundary) share a single authoritative check without
//! depending on one another.

/// Validate a path string against null bytes, newlines, emptiness, and shell
/// command-substitution sequences.
pub fn validate_path(path: &str) -> Result<(), String> {
    if path.contains('\0') {
        return Err("Invalid path: contains null byte".to_string());
    }
    if path.contains('\n') || path.contains('\r') {
        return Err("Invalid path: contains newline characters".to_string());
    }
    if path.trim().is_empty() {
        return Err("Invalid path: path is empty".to_string());
    }
    if path.contains("$(") || path.contains('`') {
        return Err("Invalid path: contains shell command substitution pattern".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_clean_paths() {
        assert!(validate_path("ok/path").is_ok());
        assert!(validate_path("/tmp/repo").is_ok());
    }

    #[test]
    fn rejects_dangerous_inputs_with_stable_messages() {
        assert_eq!(
            validate_path("a\0b").unwrap_err(),
            "Invalid path: contains null byte"
        );
        assert_eq!(
            validate_path("a\nb").unwrap_err(),
            "Invalid path: contains newline characters"
        );
        assert_eq!(
            validate_path("a\rb").unwrap_err(),
            "Invalid path: contains newline characters"
        );
        assert_eq!(
            validate_path("   ").unwrap_err(),
            "Invalid path: path is empty"
        );
        assert_eq!(
            validate_path("$(whoami)").unwrap_err(),
            "Invalid path: contains shell command substitution pattern"
        );
        assert_eq!(
            validate_path("a`id`b").unwrap_err(),
            "Invalid path: contains shell command substitution pattern"
        );
    }
}
