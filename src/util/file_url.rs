//! Converts an MPRIS `artUrl` into a local path.
//!
//! The `url` crate pulls in ICU data through its IDNA support, which would
//! raise the MSRV of the whole library. MPRIS only needs the `file:` subset,
//! so this module parses it directly and percent-decodes the path.

use std::path::PathBuf;

use percent_encoding::percent_decode_str;

/// Returns a local path for a `file://` URL or a plain absolute path.
///
/// Remote URLs, relative paths, and malformed URLs return `None`; the caller
/// keeps the original string as an [`ArtworkSource::Url`](crate::ArtworkSource::Url).
pub(crate) fn to_local_path(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }

    if let Some(rest) = raw.strip_prefix("file://") {
        let path = if let Some(path) = rest.strip_prefix("localhost/") {
            format!("/{path}")
        } else if rest.starts_with('/') {
            rest.to_owned()
        } else {
            // A non-local host in a file URL is not addressable here.
            return None;
        };
        return decode_path(&path);
    }

    if let Some(rest) = raw.strip_prefix("file:") {
        if rest.starts_with('/') {
            return decode_path(rest);
        }
        return None;
    }

    if has_scheme(raw) {
        return None;
    }

    // A few players publish a plain absolute path instead of a URL.
    let path = PathBuf::from(raw);
    path.is_absolute().then_some(path)
}

fn decode_path(value: &str) -> Option<PathBuf> {
    let decoded = percent_decode_str(value).decode_utf8().ok()?;
    let path = PathBuf::from(decoded.as_ref());
    path.is_absolute().then_some(path)
}

fn has_scheme(value: &str) -> bool {
    let Some(colon) = value.find(':') else {
        return false;
    };
    let scheme = &value[..colon];
    !scheme.is_empty()
        && scheme
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_percent_encoded_file_urls() {
        assert_eq!(
            to_local_path("file:///tmp/%E5%B0%81%E9%9D%A2/a%20b.jpg"),
            Some(PathBuf::from("/tmp/封面/a b.jpg"))
        );
    }

    #[test]
    fn accepts_plain_absolute_paths() {
        assert_eq!(
            to_local_path("/tmp/cover.jpg"),
            Some(PathBuf::from("/tmp/cover.jpg"))
        );
    }

    #[test]
    fn accepts_localhost_and_single_slash_forms() {
        assert_eq!(
            to_local_path("file://localhost/tmp/cover.jpg"),
            Some(PathBuf::from("/tmp/cover.jpg"))
        );
        assert_eq!(
            to_local_path("file:/tmp/cover.jpg"),
            Some(PathBuf::from("/tmp/cover.jpg"))
        );
    }

    #[test]
    fn rejects_remote_urls_and_relative_paths() {
        assert_eq!(to_local_path("https://example.com/cover.jpg"), None);
        assert_eq!(to_local_path("file://example.com/cover.jpg"), None);
        assert_eq!(to_local_path("cover.jpg"), None);
        assert_eq!(to_local_path(""), None);
    }

    #[test]
    fn rejects_invalid_utf8_paths() {
        assert_eq!(to_local_path("file:///tmp/%FF.jpg"), None);
    }

    #[test]
    fn path_check_is_not_a_scheme_mistake() {
        assert!(has_scheme("https://example.com"));
        assert!(!has_scheme("/tmp/cover.jpg"));
    }

    #[test]
    fn decodes_path_components() {
        assert_eq!(
            decode_path("/tmp/a%20b.jpg"),
            Some(PathBuf::from("/tmp/a b.jpg"))
        );
        assert_eq!(decode_path("relative%20path"), None);
        assert_eq!(decode_path("/tmp/%FF.jpg"), None);
        assert_eq!(
            decode_path("/tmp/plain.jpg"),
            Some(PathBuf::from("/tmp/plain.jpg"))
        );
    }
}
