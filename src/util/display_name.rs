//! Application display-name helpers.
//!
//! The package lookup itself lives in the Windows backend; these helpers are
//! pure so they can be tested on every platform.

/// Heuristically detects a packaged (Store) AUMID.
pub(crate) fn is_store_app(aumid: &str) -> bool {
    aumid.contains('!') && aumid.contains('_')
}

/// Produces a human-readable fallback when a package display name is not
/// available.
///
/// Path-like AUMIDs use the executable stem; everything else is truncated at
/// a character boundary so arbitrary Unicode ids cannot panic.
pub(crate) fn fallback_display_name(aumid: &str) -> String {
    if aumid.is_empty() {
        return String::new();
    }

    if aumid.contains('\\') || aumid.contains('/') {
        let file_name = aumid.rsplit(['\\', '/']).next().unwrap_or(aumid);
        let stem = file_name
            .rsplit_once('.')
            .map(|(stem, _extension)| stem)
            .unwrap_or(file_name);
        if !stem.is_empty() {
            return stem.to_string();
        }
    }

    truncate_chars(aumid, 20)
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }

    let mut truncated: String = value.chars().take(max_chars).collect();
    truncated.push_str("...");
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_store_aumids() {
        assert!(is_store_app("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"));
        assert!(!is_store_app("C:\\Program Files\\VLC\\vlc.exe"));
        assert!(!is_store_app("MSEdge"));
    }

    #[test]
    fn path_like_aumids_use_the_file_stem() {
        assert_eq!(
            fallback_display_name("C:\\Program Files\\VLC\\vlc.exe"),
            "vlc"
        );
        assert_eq!(fallback_display_name("/usr/bin/spotify"), "spotify");
    }

    #[test]
    fn long_ids_are_truncated_on_a_character_boundary() {
        let long = "媒体播放器媒体播放器媒体播放器媒体播放器媒体播放器";
        let fallback = fallback_display_name(long);
        assert!(fallback.ends_with("..."));
        assert!(fallback.chars().count() <= 23);
    }

    #[test]
    fn short_ids_are_kept() {
        assert_eq!(fallback_display_name("MSEdge"), "MSEdge");
        assert_eq!(fallback_display_name(""), "");
    }
}
