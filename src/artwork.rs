use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use crate::types::SessionId;

/// Cover art for a track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artwork {
    /// The MIME type when it could be determined.
    pub mime: Option<String>,
    /// Where the image lives.
    pub source: ArtworkSource,
}

/// The source of a piece of cover art.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ArtworkSource {
    /// Raw bytes that were already read by the library.
    Bytes(Arc<[u8]>),
    /// A URL that the library did not fetch. It may be `http(s)`, an
    /// unreadable `file://` URL, or another scheme.
    Url(String),
}

impl Artwork {
    /// Returns the raw image bytes, if this artwork was resolved locally.
    pub fn bytes(&self) -> Option<&[u8]> {
        match &self.source {
            ArtworkSource::Bytes(bytes) => Some(bytes.as_ref()),
            ArtworkSource::Url(_) => None,
        }
    }

    /// Returns the URL, if this artwork was not fetched.
    pub fn url(&self) -> Option<&str> {
        match &self.source {
            ArtworkSource::Url(url) => Some(url.as_str()),
            ArtworkSource::Bytes(_) => None,
        }
    }

    /// Returns the MIME type, when known.
    pub fn mime(&self) -> Option<&str> {
        self.mime.as_deref()
    }
}

/// Controls how the library resolves and caches cover art.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ArtworkOptions {
    /// Whether artwork should be resolved at all. Default: `true`.
    pub enabled: bool,
    /// Maximum number of tracks whose artwork is kept in the per-manager
    /// cache. Default: `32`.
    pub cache_capacity: usize,
    /// Maximum number of bytes accepted for one image. Default: 10 MiB.
    pub max_bytes: usize,
}

impl Default for ArtworkOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            cache_capacity: 32,
            max_bytes: 10 * 1024 * 1024,
        }
    }
}

/// A bounded, per-manager artwork cache.
///
/// The cache is keyed by session and a track fingerprint. It also stores the
/// source fingerprint (for example the MPRIS `artUrl`) so a player that
/// publishes a new URL for the same metadata does not keep serving the old
/// image.
pub(crate) struct ArtworkCache {
    enabled: bool,
    capacity: usize,
    max_bytes: usize,
    entries: HashMap<(SessionId, String), CacheEntry>,
    clock: u64,
}

struct CacheEntry {
    source: Option<String>,
    artwork: Artwork,
    last_used: u64,
}

impl ArtworkCache {
    pub(crate) fn new(options: &ArtworkOptions) -> Self {
        Self {
            enabled: options.enabled,
            capacity: options.cache_capacity,
            max_bytes: options.max_bytes,
            entries: HashMap::new(),
            clock: 0,
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub(crate) fn get(
        &mut self,
        session: &SessionId,
        track_key: &str,
        source: Option<&str>,
    ) -> Option<Artwork> {
        if !self.enabled {
            return None;
        }

        let key = (session.clone(), track_key.to_owned());
        let entry = self.entries.get_mut(&key)?;
        if entry.source.as_deref() != source {
            return None;
        }

        self.clock = self.clock.wrapping_add(1);
        entry.last_used = self.clock;
        Some(entry.artwork.clone())
    }

    pub(crate) fn put(
        &mut self,
        session: SessionId,
        track_key: String,
        source: Option<String>,
        artwork: Artwork,
    ) {
        if !self.enabled || self.capacity == 0 {
            return;
        }

        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(
            (session, track_key),
            CacheEntry {
                source,
                artwork,
                last_used: self.clock,
            },
        );

        while self.entries.len() > self.capacity {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone());
            match oldest {
                Some(key) => {
                    self.entries.remove(&key);
                }
                None => break,
            }
        }
    }
}

/// Builds the internal fingerprint used by the artwork cache.
pub(crate) fn track_key(
    title: Option<&str>,
    artists: &[String],
    album: Option<&str>,
    track_number: Option<u32>,
    duration: Option<Duration>,
) -> String {
    format!(
        "{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
        title.unwrap_or_default(),
        artists.join("\u{1e}"),
        album.unwrap_or_default(),
        track_number
            .map(|number| number.to_string())
            .unwrap_or_default(),
        duration
            .map(|duration| duration.as_millis().to_string())
            .unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn art(label: u8) -> Artwork {
        Artwork {
            mime: Some("image/jpeg".into()),
            source: ArtworkSource::Bytes(Arc::from(vec![label])),
        }
    }

    fn session(id: &str) -> SessionId {
        SessionId::new(id)
    }

    #[test]
    fn cache_requires_matching_source() {
        let mut cache = ArtworkCache::new(&ArtworkOptions::default());
        let id = session("a");
        cache.put(id.clone(), "track".into(), Some("one".into()), art(1));

        assert!(cache.get(&id, "track", Some("one")).is_some());
        assert!(cache.get(&id, "track", Some("two")).is_none());
        assert!(cache.get(&id, "other", Some("one")).is_none());
    }

    #[test]
    fn cache_evicts_least_recently_used() {
        let options = ArtworkOptions {
            cache_capacity: 2,
            ..ArtworkOptions::default()
        };
        let mut cache = ArtworkCache::new(&options);
        let id = session("a");

        cache.put(id.clone(), "one".into(), Some("src".into()), art(1));
        cache.put(id.clone(), "two".into(), Some("src".into()), art(2));
        assert!(cache.get(&id, "one", Some("src")).is_some());
        cache.put(id.clone(), "three".into(), Some("src".into()), art(3));

        assert!(cache.get(&id, "one", Some("src")).is_some());
        assert!(cache.get(&id, "two", Some("src")).is_none());
        assert!(cache.get(&id, "three", Some("src")).is_some());
    }

    #[test]
    fn disabled_cache_never_returns_artwork() {
        let options = ArtworkOptions {
            enabled: false,
            ..ArtworkOptions::default()
        };
        let mut cache = ArtworkCache::new(&options);
        let id = session("a");

        cache.put(id.clone(), "track".into(), Some("src".into()), art(1));
        assert!(cache.get(&id, "track", Some("src")).is_none());
    }

    #[test]
    fn track_key_changes_when_metadata_changes() {
        let artists = vec!["A".into()];
        let a = track_key(Some("T"), &artists, Some("B"), Some(1), None);
        let b = track_key(Some("T"), &artists, Some("B"), Some(2), None);
        let c = track_key(Some("T2"), &artists, Some("B"), Some(1), None);

        assert_ne!(a, b);
        assert_ne!(a, c);
    }
}
