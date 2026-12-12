//! Converts an MPRIS `artUrl` into a local path.

use std::path::PathBuf;

/// Returns a local path for a `file://` URL or a plain absolute path.
///
/// Remote URLs, relative paths, and malformed URLs return `None`; the caller
/// keeps the original string as an [`ArtworkSource::Url`](crate::ArtworkSource::Url).
pub(crate) fn to_local_path(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }

    if let Ok(url) = url::Url::parse(raw) {
        if url.scheme() == "file" {
            return url.to_file_path().ok();
        }
        return None;
    }

    // A few players publish a plain absolute path instead of a URL.
    let path = PathBuf::from(raw);
    path.is_absolute().then_some(path)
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
    fn rejects_remote_urls_and_relative_paths() {
        assert_eq!(to_local_path("https://example.com/cover.jpg"), None);
        assert_eq!(to_local_path("cover.jpg"), None);
        assert_eq!(to_local_path(""), None);
    }
}
