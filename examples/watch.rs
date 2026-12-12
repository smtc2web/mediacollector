//! Watches media-session changes and prints a position tick once a second.
//!
//! Run with `cargo run --example watch`.

use std::time::{Duration, Instant};

use mediacollector::{Event, Manager, Selection, SessionInfo};

fn main() -> Result<(), mediacollector::Error> {
    let manager = Manager::new()?;
    let events = manager.events();

    println!("Watching media sessions. Press Ctrl-C to exit.");

    loop {
        match events.recv_timeout(Duration::from_secs(1)) {
            Ok(Event::SessionAdded(info)) => print_session("added", &info),
            Ok(Event::SessionUpdated(info)) => print_session("updated", &info),
            Ok(Event::SessionRemoved(id)) => println!("removed: {id}"),
            Ok(_) => {}
            Err(mediacollector::EventRecvError::Timeout) => {
                if let Some(current) = manager.current(&Selection::all()) {
                    if let Some(position) = current.position_at(Instant::now()) {
                        println!("position: {} - {position:?}", current.app.display_name());
                    }
                }
            }
            Err(_) => break,
        }
    }

    Ok(())
}

fn print_session(kind: &str, session: &SessionInfo) {
    let title = session
        .track
        .as_ref()
        .and_then(|track| track.title.as_deref())
        .unwrap_or("<no track>");
    println!(
        "{kind}: {} - {title} [{:?}]",
        session.app.display_name(),
        session.status
    );
}
