pub mod ollama;
pub mod commands;
pub mod metadata;

pub use ollama::*;
// Don't re-export commands to avoid conflicts - lib.rs will import directly

/// Server address without a trailing slash, or the local default when none is set.
///
/// Ollama redirects `//api/...` paths, and a redirected POST arrives as a GET.
pub(crate) fn base_url(endpoint: Option<&str>) -> &str {
    match endpoint.map(|endpoint| endpoint.trim().trim_end_matches('/')) {
        Some(endpoint) if !endpoint.is_empty() => endpoint,
        _ => "http://localhost:11434",
    }
}

#[cfg(test)]
mod tests {
    use super::base_url;

    #[test]
    fn base_url_drops_trailing_slashes_and_falls_back_to_localhost() {
        assert_eq!(base_url(Some("http://host:11434/")), "http://host:11434");
        assert_eq!(base_url(Some(" https://host// ")), "https://host");
        for empty in [None, Some(""), Some("  "), Some("/")] {
            assert_eq!(base_url(empty), "http://localhost:11434");
        }
    }
}
