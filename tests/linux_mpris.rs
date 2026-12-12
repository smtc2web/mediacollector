#![cfg(target_os = "linux")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use mpris_server::{Metadata, PlaybackStatus, Player, Time};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use mediacollector::{Event, EventReceiver, Manager, ManagerOptions, SessionInfo};

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

enum Command {
    Metadata(Metadata),
    Seek(Time),
}

struct FakePlayer {
    tx: Option<UnboundedSender<Command>>,
    join: Option<thread::JoinHandle<()>>,
}

impl FakePlayer {
    fn spawn() -> Self {
        let sequence = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let suffix = format!("MediacollectorTest{}_{}", std::process::id(), sequence);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let (tx, mut rx) = unbounded_channel();

        let join = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            let local = tokio::task::LocalSet::new();

            local.block_on(&runtime, async move {
                let metadata = Metadata::builder()
                    .title("Initial")
                    .artist(["Artist"])
                    .album("Album")
                    .length(Time::from_secs(300))
                    .build();
                let player = Player::builder(&suffix)
                    .identity("Test Player")
                    .playback_status(PlaybackStatus::Playing)
                    .metadata(metadata)
                    .position(Time::from_secs(10))
                    .can_play(true)
                    .can_pause(true)
                    .can_seek(true)
                    .build()
                    .await
                    .expect("create mpris player");

                tokio::task::spawn_local(player.run());
                let _ = ready_tx.send(());

                while let Some(command) = rx.recv().await {
                    match command {
                        Command::Metadata(metadata) => {
                            player.set_metadata(metadata).await.expect("set metadata");
                        }
                        Command::Seek(position) => {
                            player.set_position(position);
                            player.seeked(position).await.expect("emit seeked");
                        }
                    }
                }
            });
        });

        ready_rx.recv().expect("fake player ready");
        Self {
            tx: Some(tx),
            join: Some(join),
        }
    }

    fn send(&self, command: Command) {
        self.tx
            .as_ref()
            .expect("sender")
            .send(command)
            .expect("send command");
    }
}

impl Drop for FakePlayer {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[allow(clippy::field_reassign_with_default)]
fn file_url(path: &std::path::Path) -> String {
    use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};

    const SET: &AsciiSet = &CONTROLS.add(b' ').add(b'%').add(b'#').add(b'?');
    let encoded = utf8_percent_encode(path.to_str().expect("utf-8 path"), SET);
    format!("file://{encoded}")
}

fn manager() -> Manager {
    let mut options = ManagerOptions::default();
    options.poll_interval_playing = Duration::from_millis(50);
    options.poll_interval_idle = Duration::from_millis(100);
    Manager::with_options(options).expect("create manager")
}

fn find_test_session(sessions: &[SessionInfo]) -> Option<&SessionInfo> {
    sessions
        .iter()
        .find(|session| session.app.id.contains("MediacollectorTest"))
}

fn wait_until(mut condition: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_event(
    receiver: &EventReceiver,
    mut predicate: impl FnMut(&Event) -> bool,
    timeout: Duration,
) -> Option<Event> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(event) => {
                if predicate(&event) {
                    return Some(event);
                }
            }
            Err(mediacollector::EventRecvError::Timeout) => continue,
            Err(mediacollector::EventRecvError::Closed) => return None,
            Err(_) => return None,
        }
    }
    None
}

#[test]
fn discovers_updates_artwork_and_removes_a_player() {
    let fake = FakePlayer::spawn();
    let manager = manager();

    assert!(
        wait_until(
            || find_test_session(&manager.snapshot()).is_some(),
            Duration::from_secs(5)
        ),
        "manager should discover the fake player"
    );

    let session = find_test_session(&manager.snapshot())
        .expect("discovered session")
        .clone();
    assert_eq!(session.app.name.as_deref(), Some("Test Player"));
    assert_eq!(session.status, mediacollector::PlaybackStatus::Playing);

    let track = session.track.as_ref().expect("track");
    assert_eq!(track.title.as_deref(), Some("Initial"));
    assert_eq!(track.artists, vec!["Artist".to_string()]);
    assert_eq!(track.album.as_deref(), Some("Album"));
    assert_eq!(track.duration, Some(Duration::from_secs(300)));
    assert!(track.position.is_some());

    let position = session
        .position_at(Instant::now())
        .expect("interpolated position");
    assert!(position >= Duration::from_secs(10));
    assert!(position < Duration::from_secs(15));

    let events = manager.events();
    fake.send(Command::Metadata(
        Metadata::builder()
            .title("Updated")
            .artist(["Other Artist"])
            .length(Time::from_secs(100))
            .build(),
    ));

    let update = wait_for_event(
        &events,
        |event| {
            matches!(
                event,
                Event::SessionUpdated(info)
                    if info
                        .track
                        .as_ref()
                        .and_then(|track| track.title.as_deref())
                        == Some("Updated")
            )
        },
        Duration::from_secs(5),
    );
    assert!(update.is_some(), "metadata update should emit an event");

    let directory = tempfile::tempdir().expect("temp dir");
    let artwork_path = directory.path().join("封面 a.jpg");
    std::fs::write(&artwork_path, [0xff, 0xd8, 0xff, 0xe0, 0x00, 0x00]).expect("write artwork");
    let artwork_url = file_url(&artwork_path);

    fake.send(Command::Metadata(
        Metadata::builder()
            .title("With Artwork")
            .artist(["Artist"])
            .length(Time::from_secs(100))
            .art_url(artwork_url)
            .build(),
    ));

    assert!(
        wait_until(
            || find_test_session(&manager.snapshot())
                .and_then(|session| session.track.as_ref())
                .and_then(|track| track.artwork.as_ref())
                .and_then(|artwork| artwork.bytes())
                .is_some(),
            Duration::from_secs(5)
        ),
        "artwork should be resolved from a percent-encoded file URL"
    );

    let artwork = find_test_session(&manager.snapshot())
        .and_then(|session| session.track.as_ref())
        .and_then(|track| track.artwork.as_ref())
        .expect("artwork")
        .clone();
    assert_eq!(artwork.mime.as_deref(), Some("image/jpeg"));

    let events = manager.events();
    fake.send(Command::Seek(Time::from_secs(50)));
    let seek = wait_for_event(
        &events,
        |event| {
            matches!(
                event,
                Event::SessionUpdated(info)
                    if info
                        .position_at(Instant::now())
                        .map(|position| position >= Duration::from_secs(49))
                        .unwrap_or(false)
            )
        },
        Duration::from_secs(5),
    );
    assert!(seek.is_some(), "a seek should emit an update");

    drop(fake);
    assert!(
        wait_until(
            || find_test_session(&manager.snapshot()).is_none(),
            Duration::from_secs(5)
        ),
        "the session should be removed after the player exits"
    );
}
