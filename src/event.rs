use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::error::EventRecvError;
use crate::types::{SessionId, SessionInfo};

/// A change in the set of media sessions or in one session's metadata.
///
/// Position-only recalibration does not produce events. Consumers that need a
/// smooth position should call [`crate::Manager::snapshot`] and interpolate
/// with [`SessionInfo::position_at`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Event {
    /// A new session appeared after the manager's initial scan.
    SessionAdded(SessionInfo),
    /// Metadata, playback status, artwork, or the application identity
    /// changed. A seek can also produce this event.
    SessionUpdated(SessionInfo),
    /// A session disappeared.
    SessionRemoved(SessionId),
}

impl Event {
    pub(crate) fn session_id(&self) -> &SessionId {
        match self {
            Self::SessionAdded(info) | Self::SessionUpdated(info) => &info.id,
            Self::SessionRemoved(id) => id,
        }
    }
}

/// A handle that receives [`Event`]s from a [`crate::Manager`].
///
/// The receiver is independent from the manager handle, so a consumer thread
/// can block on it while another thread drops the manager. In that case
/// `recv` returns `None` after the queue is drained.
///
/// Multiple threads may call the receive methods concurrently, but events are
/// distributed (not broadcast); use one consumer per manager.
pub struct EventReceiver {
    buffer: Arc<EventBuffer>,
}

impl EventReceiver {
    pub(crate) fn new(buffer: Arc<EventBuffer>) -> Self {
        Self { buffer }
    }

    /// Blocks until an event is available, or returns `None` once the manager
    /// is dropped and the queue is empty.
    pub fn recv(&self) -> Option<Event> {
        self.buffer.recv()
    }

    /// Waits up to `timeout` for an event.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Event, EventRecvError> {
        self.buffer.recv_timeout(timeout)
    }

    /// Returns an event immediately if one is queued.
    pub fn try_recv(&self) -> Result<Event, EventRecvError> {
        self.buffer.try_recv()
    }
}

impl fmt::Debug for EventReceiver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventReceiver").finish_non_exhaustive()
    }
}

pub(crate) struct EventBuffer {
    inner: Mutex<BufferInner>,
    ready: Condvar,
}

struct BufferInner {
    queue: VecDeque<Event>,
    capacity: usize,
    closed: bool,
}

impl EventBuffer {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(BufferInner {
                queue: VecDeque::new(),
                capacity: capacity.max(1),
                closed: false,
            }),
            ready: Condvar::new(),
        }
    }

    pub(crate) fn close(&self) {
        let mut inner = self.lock();
        inner.closed = true;
        self.ready.notify_all();
    }

    pub(crate) fn push(&self, event: Event) {
        let mut inner = self.lock();
        if inner.closed {
            return;
        }

        let id = event.session_id().clone();

        match &event {
            Event::SessionRemoved(_) => {
                // A removal supersedes any queued update for the same session.
                inner.queue.retain(|queued| queued.session_id() != &id);
            }
            Event::SessionAdded(info) | Event::SessionUpdated(info) => {
                let existing = inner.queue.iter_mut().rev().find(|queued| {
                    queued.session_id() == &info.id
                        && matches!(queued, Event::SessionAdded(_) | Event::SessionUpdated(_))
                });

                if let Some(slot) = existing {
                    let existing_is_added = matches!(slot, Event::SessionAdded(_));
                    let incoming_is_added = matches!(event, Event::SessionAdded(_));
                    *slot = if existing_is_added || incoming_is_added {
                        Event::SessionAdded(info.clone())
                    } else {
                        Event::SessionUpdated(info.clone())
                    };
                    self.ready.notify_one();
                    return;
                }
            }
        }

        while inner.queue.len() >= inner.capacity {
            let removable = inner
                .queue
                .iter()
                .position(|queued| matches!(queued, Event::SessionUpdated(_)));

            match removable {
                Some(index) => {
                    inner.queue.remove(index);
                }
                None => {
                    // Pathological: the queue is full of lifecycle events.
                    // Keep the newest ones rather than growing without bound.
                    inner.queue.pop_front();
                }
            }
        }

        inner.queue.push_back(event);
        self.ready.notify_one();
    }

    pub(crate) fn recv(&self) -> Option<Event> {
        let mut inner = self.lock();
        loop {
            if let Some(event) = inner.queue.pop_front() {
                return Some(event);
            }
            if inner.closed {
                return None;
            }
            inner = self
                .ready
                .wait(inner)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    pub(crate) fn recv_timeout(&self, timeout: Duration) -> Result<Event, EventRecvError> {
        let mut inner = self.lock();
        let deadline = Instant::now().checked_add(timeout);

        loop {
            if let Some(event) = inner.queue.pop_front() {
                return Ok(event);
            }
            if inner.closed {
                return Err(EventRecvError::Closed);
            }

            match deadline {
                Some(deadline) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(EventRecvError::Timeout);
                    }

                    let (guard, wait) = self
                        .ready
                        .wait_timeout(inner, deadline - now)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    inner = guard;
                    if wait.timed_out() && inner.queue.is_empty() && !inner.closed {
                        return Err(EventRecvError::Timeout);
                    }
                }
                None => {
                    inner = self
                        .ready
                        .wait(inner)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
            }
        }
    }

    pub(crate) fn try_recv(&self) -> Result<Event, EventRecvError> {
        let mut inner = self.lock();
        if let Some(event) = inner.queue.pop_front() {
            return Ok(event);
        }
        if inner.closed {
            return Err(EventRecvError::Closed);
        }
        Err(EventRecvError::Timeout)
    }

    fn lock(&self) -> MutexGuard<'_, BufferInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AppInfo, PlaybackStatus};

    fn info(id: &str) -> SessionInfo {
        SessionInfo {
            id: SessionId::new(id),
            app: AppInfo {
                id: id.into(),
                name: None,
            },
            status: PlaybackStatus::Playing,
            track: None,
        }
    }

    fn buffer(capacity: usize) -> (Arc<EventBuffer>, EventReceiver) {
        let buffer = Arc::new(EventBuffer::new(capacity));
        let receiver = EventReceiver::new(Arc::clone(&buffer));
        (buffer, receiver)
    }

    #[test]
    fn returns_queued_events_in_order() {
        let (buffer, receiver) = buffer(8);
        buffer.push(Event::SessionAdded(info("a")));
        buffer.push(Event::SessionAdded(info("b")));

        assert_eq!(
            receiver.try_recv().expect("a").session_id(),
            &SessionId::new("a")
        );
        assert_eq!(
            receiver.try_recv().expect("b").session_id(),
            &SessionId::new("b")
        );
        assert_eq!(receiver.try_recv(), Err(EventRecvError::Timeout));
    }

    #[test]
    fn coalesces_updates_for_the_same_session() {
        let (buffer, receiver) = buffer(8);
        let mut first = info("a");
        first.status = PlaybackStatus::Paused;
        let mut second = info("a");
        second.status = PlaybackStatus::Stopped;

        buffer.push(Event::SessionAdded(first));
        buffer.push(Event::SessionUpdated(second));

        match receiver.try_recv().expect("event") {
            Event::SessionAdded(info) => assert_eq!(info.status, PlaybackStatus::Stopped),
            other => panic!("unexpected event: {other:?}"),
        }
        assert_eq!(receiver.try_recv(), Err(EventRecvError::Timeout));
    }

    #[test]
    fn removal_clears_queued_updates_for_the_session() {
        let (buffer, receiver) = buffer(8);
        buffer.push(Event::SessionUpdated(info("a")));
        buffer.push(Event::SessionRemoved(SessionId::new("a")));

        assert!(matches!(
            receiver.try_recv().expect("event"),
            Event::SessionRemoved(_)
        ));
        assert_eq!(receiver.try_recv(), Err(EventRecvError::Timeout));
    }

    #[test]
    fn full_queue_drops_oldest_update_not_lifecycle() {
        let (buffer, receiver) = buffer(2);
        buffer.push(Event::SessionAdded(info("a")));
        buffer.push(Event::SessionUpdated(info("b")));
        buffer.push(Event::SessionUpdated(info("c")));

        assert!(matches!(
            receiver.try_recv().expect("added"),
            Event::SessionAdded(_)
        ));
        match receiver.try_recv().expect("updated") {
            Event::SessionUpdated(info) => assert_eq!(info.id, SessionId::new("c")),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn close_wakes_a_blocked_receiver() {
        let (buffer, receiver) = buffer(8);
        let handle = std::thread::spawn(move || receiver.recv_timeout(Duration::from_secs(5)));

        std::thread::sleep(Duration::from_millis(20));
        buffer.close();

        assert_eq!(handle.join().expect("join"), Err(EventRecvError::Closed));
    }

    #[test]
    fn timeout_is_reported() {
        let (_buffer, receiver) = buffer(8);
        assert_eq!(
            receiver.recv_timeout(Duration::from_millis(10)),
            Err(EventRecvError::Timeout)
        );
    }
}
