//! Tiny image MIME sniffer used for cover art.

use std::path::Path;

/// Detects common image formats from their magic bytes.
pub(crate) fn sniff_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.starts_with(b"BM") {
        return Some("image/bmp");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        match &bytes[8..12] {
            b"avif" | b"avis" => return Some("image/avif"),
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1" => {
                return Some("image/heic");
            }
            _ => {}
        }
    }
    None
}

/// Falls back to the file extension when magic bytes are not recognized.
pub(crate) fn mime_from_path(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "jpg" | "jpeg" | "jpe" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "avif" => Some("image/avif"),
        "heic" | "heif" => Some("image/heic"),
        "svg" => Some("image/svg+xml"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn detects_common_formats() {
        assert_eq!(sniff_mime(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
        assert_eq!(sniff_mime(b"\x89PNG\r\n\x1a\nrest"), Some("image/png"));
        assert_eq!(sniff_mime(b"GIF89a"), Some("image/gif"));
        assert_eq!(
            sniff_mime(b"RIFF\x00\x00\x00\x00WEBPVP8 "),
            Some("image/webp")
        );
        assert_eq!(sniff_mime(b"BM\x00\x00"), Some("image/bmp"));
        assert_eq!(
            sniff_mime(b"\x00\x00\x00\x20ftypavifrest"),
            Some("image/avif")
        );
    }

    #[test]
    fn rejects_unknown_formats() {
        assert_eq!(sniff_mime(b"not an image"), None);
        assert_eq!(sniff_mime(&[]), None);
    }

    #[test]
    fn extension_fallback_is_case_insensitive() {
        assert_eq!(
            mime_from_path(&PathBuf::from("/tmp/cover.JPG")),
            Some("image/jpeg")
        );
        assert_eq!(
            mime_from_path(&PathBuf::from("/tmp/cover.svg")),
            Some("image/svg+xml")
        );
        assert_eq!(mime_from_path(&PathBuf::from("/tmp/cover.unknown")), None);
    }
}
