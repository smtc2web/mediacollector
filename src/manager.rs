use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::artwork::{Artwork, ArtworkOptions, ArtworkSource};
use crate::backend::{self, PollOutcome, Wake};
use crate::error::{Error, Result};
use crate::event::{Event, EventBuffer, EventReceiver};
use crate::selection::{Selection, select};
use crate::types::{SessionId, SessionInfo, Track};

const MIN_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Configuration for a [`Manager`].
///
/// The fields are public for inspection and mutation, but the struct is
/// non-exhaustive: start from [`ManagerOptions::default`] and change what you
/// need.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ManagerOptions {
    /// Poll interval while at least one session is playing. Default: 500 ms.
    pub poll_interval_playing: Duration,
    /// Poll interval while every session is paused or stopped. Default: 1 s.
    pub poll_interval_idle: Duration,
    /// Capacity of the event queue. Default: 64.
    pub event_capacity: usize,
    /// Cover-art resolution and cache settings.
    pub artwork: ArtworkOptions,
    /// Windows only: resolve package display names for AUMIDs. Default: true.
    pub resolve_app_names: bool,
}

impl Default for ManagerOptions {
    fn default() -> Self {
        Self {
            poll_interval_playing: Duration::from_millis(500),
            poll_interval_idle: Duration::from_secs(1),
            event_capacity: 64,
            artwork: ArtworkOptions::default(),
            resolve_app_names: true,
        }
    }
}

/// Watches the platform's media sessions.
///
/// The manager owns one background thread. Use [`Manager::snapshot`] for the
/// current state, [`Manager::current`] to apply a [`Selection`], and
/// [`Manager::events`] to receive change notifications.
pub struct Manager {
    shared: Arc<Shared>,
    shutdown: Arc<AtomicBool>,
    wake_tx: Sender<Wake>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl Manager {
    /// Starts a manager with default options.
    pub fn new() -> Result<Self> {
        Self::with_options(ManagerOptions::default())
    }

    /// Starts a manager with custom options.
    ///
    /// On a supported platform this blocks until the first backend poll has
    /// completed (or failed), so a successful return means
    /// [`Manager::snapshot`] is already usable.
    pub fn with_options(options: ManagerOptions) -> Result<Self> {
        validate_options(&options)?;

        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            let _ = options;
            Err(Error::UnsupportedPlatform)
        }

        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            let shared = Arc::new(Shared::new(&options));
            let shutdown = Arc::new(AtomicBool::new(false));
            let (wake_tx, wake_rx) = mpsc::channel();
            let (init_tx, init_rx) = mpsc::sync_channel::<Result<()>>(1);

            let worker_shared = Arc::clone(&shared);
            let worker_shutdown = Arc::clone(&shutdown);
            let worker_wake_tx = wake_tx.clone();
            let join = thread::Builder::new()
                .name("mediacollector".into())
                .spawn(move || {
                    run_worker(
                        options,
                        worker_shared,
                        worker_shutdown,
                        wake_rx,
                        worker_wake_tx,
                        init_tx,
                    );
                })
                .map_err(|error| {
                    Error::Initialization(format!("failed to spawn watcher thread: {error}"))
                })?;

            let init = init_rx.recv().map_err(|_| {
                Error::Initialization(
                    "watcher thread exited before reporting initialization".into(),
                )
            });

            match init {
                Ok(Ok(())) => Ok(Self {
                    shared,
                    shutdown,
                    wake_tx,
                    join: Mutex::new(Some(join)),
                }),
                Ok(Err(error)) => {
                    let _ = join.join();
                    Err(error)
                }
                Err(error) => {
                    let _ = join.join();
                    Err(error)
                }
            }
        }
    }

    /// Returns the current sessions as a snapshot, sorted by session id.
    pub fn snapshot(&self) -> Vec<SessionInfo> {
        self.shared.snapshot()
    }

    /// Returns the best matching session for `selection`.
    ///
    /// See [`Selection`] for filter and ranking semantics.
    pub fn current(&self, selection: &Selection) -> Option<SessionInfo> {
        self.shared.current(selection)
    }

    /// Returns a new event receiver.
    ///
    /// All receivers created from the same manager consume from one queue;
    /// use a single consumer per manager.
    pub fn events(&self) -> EventReceiver {
        EventReceiver::new(Arc::clone(&self.shared.events))
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = self.wake_tx.send(());
        self.shared.events.close();

        let handle = self
            .join
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

fn validate_options(options: &ManagerOptions) -> Result<()> {
    if options.poll_interval_playing < MIN_POLL_INTERVAL {
        return Err(Error::InvalidOptions(format!(
            "poll_interval_playing must be at least {MIN_POLL_INTERVAL:?}"
        )));
    }
    if options.poll_interval_idle < MIN_POLL_INTERVAL {
        return Err(Error::InvalidOptions(format!(
            "poll_interval_idle must be at least {MIN_POLL_INTERVAL:?}"
        )));
    }
    if options.event_capacity == 0 {
        return Err(Error::InvalidOptions(
            "event_capacity must be greater than zero".into(),
        ));
    }
    if options.artwork.enabled {
        if options.artwork.cache_capacity == 0 {
            return Err(Error::InvalidOptions(
                "artwork.cache_capacity must be greater than zero when artwork is enabled".into(),
            ));
        }
        if options.artwork.max_bytes == 0 {
            return Err(Error::InvalidOptions(
                "artwork.max_bytes must be greater than zero when artwork is enabled".into(),
            ));
        }
    }
    Ok(())
}

struct Shared {
    state: RwLock<SnapshotState>,
    events: Arc<EventBuffer>,
    poll_playing: Duration,
    poll_idle: Duration,
}

impl Shared {
    fn new(options: &ManagerOptions) -> Self {
        Self {
            state: RwLock::new(SnapshotState::default()),
            events: Arc::new(EventBuffer::new(options.event_capacity)),
            poll_playing: options.poll_interval_playing,
            poll_idle: options.poll_interval_idle,
        }
    }

    fn snapshot(&self) -> Vec<SessionInfo> {
        self.read().sessions.clone()
    }

    fn current(&self, selection: &Selection) -> Option<SessionInfo> {
        let state = self.read();
        select(
            &state.sessions,
            &state.last_change,
            state.os_current.as_ref(),
            selection,
        )
        .cloned()
    }

    fn next_timeout(&self) -> Duration {
        let state = self.read();
        if state.sessions.iter().any(|s| s.status.is_playing()) {
            self.poll_playing
        } else {
            self.poll_idle
        }
    }

    fn apply_initial(&self, outcome: PollOutcome, now: Instant) {
        let mut sessions = outcome.sessions;
        sessions.sort_by(|left, right| left.id.cmp(&right.id));
        let last_change = sessions
            .iter()
            .map(|session| (session.id.clone(), now))
            .collect();

        *self.write() = SnapshotState {
            sessions,
            last_change,
            os_current: outcome.os_current,
        };
    }

    fn apply(&self, outcome: PollOutcome, now: Instant) {
        let mut sessions = outcome.sessions;
        sessions.sort_by(|left, right| left.id.cmp(&right.id));

        let new_ids: HashSet<SessionId> = sessions.iter().map(|s| s.id.clone()).collect();
        let events;

        {
            let state = self.read();
            let previous: HashMap<&SessionId, &SessionInfo> =
                state.sessions.iter().map(|s| (&s.id, s)).collect();
            let mut last_change = state.last_change.clone();
            let mut pending = Vec::new();

            for session in &sessions {
                match previous.get(&session.id) {
                    None => {
                        last_change.insert(session.id.clone(), now);
                        pending.push(Event::SessionAdded(session.clone()));
                    }
                    Some(old) => {
                        if semantic_changed(old, session) || is_seek(old, session, now) {
                            last_change.insert(session.id.clone(), now);
                            pending.push(Event::SessionUpdated(session.clone()));
                        }
                    }
                }
            }

            for old in &state.sessions {
                if !new_ids.contains(&old.id) {
                    last_change.remove(&old.id);
                    pending.push(Event::SessionRemoved(old.id.clone()));
                }
            }

            events = (pending, last_change);
        }

        let (pending, last_change) = events;
        *self.write() = SnapshotState {
            sessions,
            last_change,
            os_current: outcome.os_current,
        };

        for event in pending {
            self.events.push(event);
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, SnapshotState> {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, SnapshotState> {
        self.state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Default)]
struct SnapshotState {
    sessions: Vec<SessionInfo>,
    last_change: HashMap<SessionId, Instant>,
    os_current: Option<SessionId>,
}

fn semantic_changed(old: &SessionInfo, new: &SessionInfo) -> bool {
    old.app != new.app
        || old.status != new.status
        || track_changed(old.track.as_ref(), new.track.as_ref())
}

fn track_changed(old: Option<&Track>, new: Option<&Track>) -> bool {
    match (old, new) {
        (None, None) => false,
        (Some(_), None) | (None, Some(_)) => true,
        (Some(old), Some(new)) => {
            old.title != new.title
                || old.artists != new.artists
                || old.album != new.album
                || old.album_artist != new.album_artist
                || old.track_number != new.track_number
                || old.duration != new.duration
                || !artwork_equal(&old.artwork, &new.artwork)
        }
    }
}

fn artwork_equal(old: &Option<Artwork>, new: &Option<Artwork>) -> bool {
    match (old, new) {
        (None, None) => true,
        (Some(old), Some(new)) => {
            old.mime == new.mime && artwork_source_equal(&old.source, &new.source)
        }
        _ => false,
    }
}

fn artwork_source_equal(old: &ArtworkSource, new: &ArtworkSource) -> bool {
    match (old, new) {
        (ArtworkSource::Bytes(old), ArtworkSource::Bytes(new)) => Arc::ptr_eq(old, new),
        (ArtworkSource::Url(old), ArtworkSource::Url(new)) => old == new,
        _ => false,
    }
}

fn is_seek(old: &SessionInfo, new: &SessionInfo, now: Instant) -> bool {
    if old.status != new.status {
        return false;
    }

    let (Some(old_track), Some(new_track)) = (old.track.as_ref(), new.track.as_ref()) else {
        return false;
    };
    if track_changed(Some(old_track), Some(new_track)) {
        return false;
    }

    let (Some(old_position), Some(new_position)) = (old_track.position, new_track.position) else {
        return false;
    };

    let expected = if old.status.is_playing() {
        old_position.at(now)
    } else {
        old_position.position
    };

    new_position.position.abs_diff(expected) > Duration::from_secs(1)
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn run_worker(
    options: ManagerOptions,
    shared: Arc<Shared>,
    shutdown: Arc<AtomicBool>,
    wake_rx: Receiver<Wake>,
    wake_tx: Sender<Wake>,
    init_tx: SyncSender<Result<()>>,
) {
    let mut backend = match backend::create(options, wake_rx, wake_tx) {
        Ok(backend) => backend,
        Err(error) => {
            let _ = init_tx.send(Err(error));
            shared.events.close();
            return;
        }
    };

    if let Err(error) = backend.poll().map(|outcome| {
        shared.apply_initial(outcome, Instant::now());
    }) {
        let _ = init_tx.send(Err(error));
        shared.events.close();
        return;
    }

    if init_tx.send(Ok(())).is_err() {
        shared.events.close();
        return;
    }

    let mut failures = 0u32;
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }

        backend.wait(shared.next_timeout());
        if shutdown.load(Ordering::SeqCst) {
            break;
        }

        match backend.poll() {
            Ok(outcome) => {
                failures = 0;
                shared.apply(outcome, Instant::now());
            }
            Err(error) => {
                failures = failures.saturating_add(1);
                trace_poll_error(&error);
                backend.wait(backoff(failures));
            }
        }
    }

    shared.events.close();
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn trace_poll_error(error: &Error) {
    #[cfg(feature = "tracing")]
    tracing::warn!(error = %error, "media backend poll failed");
    #[cfg(not(feature = "tracing"))]
    let _ = error;
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn backoff(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(5);
    let millis = 250u64.saturating_mul(1u64 << shift);
    Duration::from_millis(millis.min(5_000))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::EventRecvError;
    use crate::types::{AppInfo, PlaybackStatus, Position};

    fn session(
        id: &str,
        status: PlaybackStatus,
        title: &str,
        position: Option<Position>,
    ) -> SessionInfo {
        SessionInfo {
            id: SessionId::new(id),
            app: AppInfo {
                id: id.into(),
                name: Some(id.into()),
            },
            status,
            track: Some(Track {
                title: Some(title.into()),
                artists: vec!["Artist".into()],
                album: None,
                album_artist: None,
                track_number: None,
                duration: Some(Duration::from_secs(300)),
                position,
                artwork: None,
            }),
        }
    }

    fn options() -> ManagerOptions {
        ManagerOptions {
            poll_interval_playing: Duration::from_millis(50),
            poll_interval_idle: Duration::from_millis(50),
            event_capacity: 16,
            artwork: ArtworkOptions::default(),
            resolve_app_names: false,
        }
    }

    fn shared() -> (Arc<Shared>, EventReceiver) {
        let shared = Arc::new(Shared::new(&options()));
        let receiver = EventReceiver::new(Arc::clone(&shared.events));
        (shared, receiver)
    }

    fn position(seconds: u64, at: Instant) -> Position {
        Position {
            position: Duration::from_secs(seconds),
            captured_at: at,
            rate: 1.0,
        }
    }

    #[test]
    fn public_types_are_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}

        assert_send_sync::<Manager>();
        assert_send_sync::<EventReceiver>();
        assert_send_sync::<SessionInfo>();
        assert_send_sync::<ManagerOptions>();
    }

    #[test]
    fn default_options_are_valid() {
        assert!(validate_options(&ManagerOptions::default()).is_ok());
    }

    #[test]
    fn rejects_invalid_options() {
        let options = ManagerOptions {
            poll_interval_playing: Duration::from_millis(10),
            ..ManagerOptions::default()
        };
        assert!(matches!(
            validate_options(&options),
            Err(Error::InvalidOptions(_))
        ));

        let options = ManagerOptions {
            event_capacity: 0,
            ..ManagerOptions::default()
        };
        assert!(matches!(
            validate_options(&options),
            Err(Error::InvalidOptions(_))
        ));

        let options = ManagerOptions {
            artwork: ArtworkOptions {
                enabled: false,
                cache_capacity: 0,
                ..ArtworkOptions::default()
            },
            ..ManagerOptions::default()
        };
        assert!(validate_options(&options).is_ok());
    }

    #[test]
    fn initial_scan_does_not_emit_events() {
        let (shared, receiver) = shared();
        let now = Instant::now();
        shared.apply_initial(
            PollOutcome {
                sessions: vec![session("a", PlaybackStatus::Playing, "Song", None)],
                os_current: None,
            },
            now,
        );

        assert_eq!(shared.snapshot().len(), 1);
        assert_eq!(receiver.try_recv(), Err(EventRecvError::Timeout));
    }

    #[test]
    fn added_and_removed_sessions_emit_events() {
        let (shared, receiver) = shared();
        let now = Instant::now();
        shared.apply_initial(
            PollOutcome {
                sessions: Vec::new(),
                os_current: None,
            },
            now,
        );

        shared.apply(
            PollOutcome {
                sessions: vec![session("a", PlaybackStatus::Playing, "Song", None)],
                os_current: None,
            },
            now,
        );
        assert!(matches!(
            receiver.try_recv().expect("added"),
            Event::SessionAdded(_)
        ));

        shared.apply(
            PollOutcome {
                sessions: Vec::new(),
                os_current: None,
            },
            now,
        );
        assert!(matches!(
            receiver.try_recv().expect("removed"),
            Event::SessionRemoved(_)
        ));
    }

    #[test]
    fn semantic_change_emits_an_update() {
        let (shared, receiver) = shared();
        let now = Instant::now();
        shared.apply_initial(
            PollOutcome {
                sessions: vec![session("a", PlaybackStatus::Playing, "One", None)],
                os_current: None,
            },
            now,
        );

        shared.apply(
            PollOutcome {
                sessions: vec![session("a", PlaybackStatus::Playing, "Two", None)],
                os_current: None,
            },
            now,
        );

        match receiver.try_recv().expect("updated") {
            Event::SessionUpdated(info) => {
                assert_eq!(info.track.expect("track").title.as_deref(), Some("Two"));
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn position_only_change_is_silent_but_updates_the_snapshot() {
        let (shared, receiver) = shared();
        let start = Instant::now();
        shared.apply_initial(
            PollOutcome {
                sessions: vec![session(
                    "a",
                    PlaybackStatus::Playing,
                    "Song",
                    Some(position(10, start)),
                )],
                os_current: None,
            },
            start,
        );

        let later = start + Duration::from_secs(1);
        shared.apply(
            PollOutcome {
                sessions: vec![session(
                    "a",
                    PlaybackStatus::Playing,
                    "Song",
                    Some(position(11, later)),
                )],
                os_current: None,
            },
            later,
        );

        assert_eq!(receiver.try_recv(), Err(EventRecvError::Timeout));
        let snapshot = shared.snapshot();
        assert_eq!(
            snapshot[0]
                .track
                .as_ref()
                .expect("track")
                .position
                .expect("position")
                .captured_at,
            later
        );
    }

    #[test]
    fn seek_emits_an_update() {
        let (shared, receiver) = shared();
        let start = Instant::now();
        shared.apply_initial(
            PollOutcome {
                sessions: vec![session(
                    "a",
                    PlaybackStatus::Playing,
                    "Song",
                    Some(position(10, start)),
                )],
                os_current: None,
            },
            start,
        );

        let later = start + Duration::from_secs(1);
        shared.apply(
            PollOutcome {
                sessions: vec![session(
                    "a",
                    PlaybackStatus::Playing,
                    "Song",
                    Some(position(120, later)),
                )],
                os_current: None,
            },
            later,
        );

        assert!(matches!(
            receiver.try_recv().expect("seek update"),
            Event::SessionUpdated(_)
        ));
    }

    #[test]
    fn current_returns_the_best_session() {
        let (shared, _receiver) = shared();
        let now = Instant::now();
        shared.apply_initial(
            PollOutcome {
                sessions: vec![
                    session("paused", PlaybackStatus::Paused, "Paused", None),
                    session("playing", PlaybackStatus::Playing, "Playing", None),
                ],
                os_current: None,
            },
            now,
        );

        let current = shared.current(&Selection::all()).expect("current");
        assert_eq!(current.id, SessionId::new("playing"));
    }

    #[test]
    fn next_timeout_uses_playing_interval() {
        let mut options = options();
        options.poll_interval_playing = Duration::from_millis(50);
        options.poll_interval_idle = Duration::from_millis(500);
        let shared = Arc::new(Shared::new(&options));
        let now = Instant::now();

        shared.apply_initial(
            PollOutcome {
                sessions: vec![session("a", PlaybackStatus::Paused, "Song", None)],
                os_current: None,
            },
            now,
        );
        assert_eq!(shared.next_timeout(), Duration::from_millis(500));

        shared.apply(
            PollOutcome {
                sessions: vec![session("a", PlaybackStatus::Playing, "Song", None)],
                os_current: None,
            },
            now,
        );
        assert_eq!(shared.next_timeout(), Duration::from_millis(50));
    }

    #[test]
    fn backoff_is_bounded() {
        assert_eq!(backoff(1), Duration::from_millis(250));
        assert_eq!(backoff(2), Duration::from_millis(500));
        assert_eq!(backoff(10), Duration::from_secs(5));
    }
}
