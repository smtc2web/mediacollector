//! Prints every media session currently visible to the library.
//!
//! Run with `cargo run --example sessions`.

use std::time::Instant;

use mediacollector::{Manager, Selection};

fn main() -> Result<(), mediacollector::Error> {
    let manager = Manager::new()?;
    let sessions = manager.snapshot();

    if sessions.is_empty() {
        println!("No media sessions are currently available.");
        return Ok(());
    }

    for session in &sessions {
        println!("{} ({})", session.app.display_name(), session.app.id);
        println!("  status: {:?}", session.status);

        if let Some(track) = &session.track {
            println!("  title: {}", track.title.as_deref().unwrap_or("<unknown>"));
            if !track.artists.is_empty() {
                println!("  artists: {}", track.artists.join(", "));
            }
            if let Some(album) = &track.album {
                println!("  album: {album}");
            }
            if let Some(duration) = track.duration {
                println!("  duration: {duration:?}");
            }
            if let Some(position) = session.position_at(Instant::now()) {
                println!("  position: {position:?}");
            }
            if let Some(artwork) = &track.artwork {
                match artwork.bytes() {
                    Some(bytes) => println!(
                        "  artwork: {} bytes ({})",
                        bytes.len(),
                        artwork.mime().unwrap_or("unknown")
                    ),
                    None => println!("  artwork: {}", artwork.url().unwrap_or("<unknown>")),
                }
            }
        }
    }

    if let Some(current) = manager.current(&Selection::all()) {
        println!("\ncurrent: {}", current.app.display_name());
    }

    Ok(())
}
