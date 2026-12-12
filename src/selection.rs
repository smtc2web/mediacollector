use std::collections::HashMap;
use std::time::Instant;

use crate::types::{AppInfo, PlaybackStatus, SessionId, SessionInfo};

/// Describes which session [`crate::Manager::current`] should return.
///
/// The filter matches an application id or display name, case-insensitively,
/// using one pattern per line. `*` or an empty filter matches everything.
/// This is the same filter syntax used by smtc2web's configuration.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct Selection {
    /// Newline-separated application filter. `*` or empty matches all.
    pub app_filter: String,
    /// When set, the filter is ignored and this session is returned if it
    /// still exists.
    pub session_id: Option<SessionId>,
}

impl Selection {
    /// Selects from every session.
    pub fn all() -> Self {
        Self::default()
    }

    /// Selects from sessions whose application id or name matches `filter`.
    pub fn with_app_filter(filter: impl Into<String>) -> Self {
        Self {
            app_filter: filter.into(),
            session_id: None,
        }
    }

    /// Selects one exact session.
    pub fn with_session(id: SessionId) -> Self {
        Self {
            app_filter: String::new(),
            session_id: Some(id),
        }
    }
}

pub(crate) fn matches_filter(filter: &str, app: &AppInfo) -> bool {
    let filter = filter.trim();
    if filter.is_empty() || filter == "*" {
        return true;
    }

    let id = app.id.to_lowercase();
    let name = app.name.as_deref().unwrap_or_default().to_lowercase();

    filter.lines().any(|line| {
        let pattern = line.trim().to_lowercase();
        !pattern.is_empty() && (id.contains(&pattern) || name.contains(&pattern))
    })
}

pub(crate) fn select<'a>(
    sessions: &'a [SessionInfo],
    last_change: &HashMap<SessionId, Instant>,
    os_current: Option<&SessionId>,
    selection: &Selection,
) -> Option<&'a SessionInfo> {
    if let Some(id) = selection.session_id.as_ref() {
        return sessions.iter().find(|session| &session.id == id);
    }

    let mut best: Option<&SessionInfo> = None;
    for candidate in sessions {
        if !matches_filter(&selection.app_filter, &candidate.app) {
            continue;
        }

        let replace = match best {
            None => true,
            Some(current) => is_better(candidate, current, last_change, os_current),
        };
        if replace {
            best = Some(candidate);
        }
    }

    best
}

fn is_better(
    candidate: &SessionInfo,
    current: &SessionInfo,
    last_change: &HashMap<SessionId, Instant>,
    os_current: Option<&SessionId>,
) -> bool {
    let candidate_rank = rank(candidate, os_current);
    let current_rank = rank(current, os_current);
    if candidate_rank != current_rank {
        return candidate_rank < current_rank;
    }

    let candidate_time = last_change.get(&candidate.id).copied();
    let current_time = last_change.get(&current.id).copied();
    match (candidate_time, current_time) {
        (Some(candidate_time), Some(current_time)) if candidate_time != current_time => {
            return candidate_time > current_time;
        }
        (Some(_), None) => return true,
        (None, Some(_)) => return false,
        _ => {}
    }

    candidate.id < current.id
}

fn rank(session: &SessionInfo, os_current: Option<&SessionId>) -> (u8, bool, bool) {
    (
        status_rank(session.status),
        session.track.is_none(),
        os_current != Some(&session.id),
    )
}

fn status_rank(status: PlaybackStatus) -> u8 {
    match status {
        PlaybackStatus::Playing => 0,
        PlaybackStatus::Paused => 1,
        PlaybackStatus::Stopped => 2,
        PlaybackStatus::Unknown => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use crate::types::Track;

    fn app(id: &str, name: Option<&str>) -> AppInfo {
        AppInfo {
            id: id.into(),
            name: name.map(str::to_string),
        }
    }

    fn session(
        id: &str,
        name: Option<&str>,
        status: PlaybackStatus,
        has_track: bool,
    ) -> SessionInfo {
        SessionInfo {
            id: SessionId::new(id),
            app: app(id, name),
            status,
            track: has_track.then(|| Track {
                title: Some("Song".into()),
                artists: vec!["Artist".into()],
                album: None,
                album_artist: None,
                track_number: None,
                duration: None,
                position: None,
                artwork: None,
            }),
        }
    }

    fn times(entries: &[(&str, u64)]) -> HashMap<SessionId, Instant> {
        let base = Instant::now();
        entries
            .iter()
            .map(|(id, seconds)| (SessionId::new(*id), base + Duration::from_secs(*seconds)))
            .collect()
    }

    #[test]
    fn filter_wildcards_match_everything() {
        let app = app("org.mpris.MediaPlayer2.spotify", Some("Spotify"));
        assert!(matches_filter("*", &app));
        assert!(matches_filter("", &app));
        assert!(matches_filter("   ", &app));
    }

    #[test]
    fn filter_matches_id_or_name_case_insensitively() {
        let app = app("org.mpris.MediaPlayer2.spotify", Some("Spotify"));
        assert!(matches_filter("SPOTIFY", &app));
        assert!(matches_filter("mpris", &app));
        assert!(matches_filter("spotify", &app));
        assert!(!matches_filter("vlc", &app));
    }

    #[test]
    fn filter_supports_multiple_lines_and_ignores_empty_lines() {
        let app = app("org.mpris.MediaPlayer2.spotify", Some("Spotify"));
        assert!(matches_filter("vlc\n  spotify  \n", &app));
        assert!(!matches_filter("vlc\nfirefox", &app));
    }

    #[test]
    fn selection_prefers_playing() {
        let sessions = vec![
            session("paused", Some("Paused"), PlaybackStatus::Paused, true),
            session("playing", Some("Playing"), PlaybackStatus::Playing, true),
        ];

        let selected = select(&sessions, &times(&[]), None, &Selection::all()).expect("selection");

        assert_eq!(selected.id, SessionId::new("playing"));
    }

    #[test]
    fn selection_prefers_a_track() {
        let sessions = vec![
            session("empty", Some("Empty"), PlaybackStatus::Playing, false),
            session("track", Some("Track"), PlaybackStatus::Playing, true),
        ];

        let selected = select(&sessions, &times(&[]), None, &Selection::all()).expect("selection");

        assert_eq!(selected.id, SessionId::new("track"));
    }

    #[test]
    fn selection_uses_os_current_as_tie_break() {
        let sessions = vec![
            session("a", Some("A"), PlaybackStatus::Playing, true),
            session("b", Some("B"), PlaybackStatus::Playing, true),
        ];
        let os_current = SessionId::new("b");

        let selected = select(&sessions, &times(&[]), Some(&os_current), &Selection::all())
            .expect("selection");

        assert_eq!(selected.id, os_current);
    }

    #[test]
    fn selection_uses_most_recent_change() {
        let sessions = vec![
            session("old", Some("Old"), PlaybackStatus::Playing, true),
            session("new", Some("New"), PlaybackStatus::Playing, true),
        ];
        let changes = times(&[("old", 1), ("new", 5)]);

        let selected = select(&sessions, &changes, None, &Selection::all()).expect("selection");

        assert_eq!(selected.id, SessionId::new("new"));
    }

    #[test]
    fn selection_is_stable_by_id() {
        let sessions = vec![
            session("b", Some("B"), PlaybackStatus::Playing, true),
            session("a", Some("A"), PlaybackStatus::Playing, true),
        ];

        let selected = select(
            &sessions,
            &times(&[("a", 1), ("b", 1)]),
            None,
            &Selection::all(),
        )
        .expect("selection");

        assert_eq!(selected.id, SessionId::new("a"));
    }

    #[test]
    fn explicit_session_ignores_filter_and_ranking() {
        let sessions = vec![
            session("playing", Some("Playing"), PlaybackStatus::Playing, true),
            session("paused", Some("Paused"), PlaybackStatus::Paused, true),
        ];
        let selection = Selection {
            app_filter: "*".into(),
            session_id: Some(SessionId::new("paused")),
        };

        let selected = select(&sessions, &times(&[]), None, &selection).expect("selection");

        assert_eq!(selected.id, SessionId::new("paused"));
    }

    #[test]
    fn filter_can_select_a_session_that_is_not_os_current() {
        let sessions = vec![
            session("current", Some("Current"), PlaybackStatus::Playing, true),
            session("wanted", Some("Wanted"), PlaybackStatus::Paused, true),
        ];
        let os_current = SessionId::new("current");
        let selection = Selection::with_app_filter("wanted");

        let selected =
            select(&sessions, &times(&[]), Some(&os_current), &selection).expect("selection");

        assert_eq!(selected.id, SessionId::new("wanted"));
    }

    #[test]
    fn missing_explicit_session_returns_none() {
        let sessions = vec![session(
            "other",
            Some("Other"),
            PlaybackStatus::Playing,
            true,
        )];
        let selection = Selection::with_session(SessionId::new("missing"));

        assert!(select(&sessions, &times(&[]), None, &selection).is_none());
    }
}
