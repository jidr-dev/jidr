//! Name rules shared by the client and the daemon.

use crate::{JidrError, JidrResult};

/// A host's short name: what comes before the `/` in `mini/Pixel` (D53).
/// The daemon checks a paired TLS client's name with the same rules (D57).
pub fn check_host_name(name: &str) -> JidrResult<()> {
    let ok = !name.is_empty()
        && name.len() <= 63
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(JidrError::usage(format!(
            "'{name}' is not a host name: use letters, digits, '.', '_' and '-' (at most 63, starting with a letter or digit)"
        )))
    }
}
