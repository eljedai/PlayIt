//! Debug helper for track selection semantics.
//!
//! cargo run -p mpv-engine --example track_debug -- <file>
//!
//! All output goes to stderr (unbuffered) for deterministic ordering.

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use mpv_engine::{Event, Player, PlayerOptions, TrackKind};

fn say(player: &Player, msg: &str) {
    eprintln!("{msg} -> sid = {} aid = {}", player.state().sid, player.state().aid);
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let file = std::env::args().nth(1).expect("usage: track_debug <file>");
    let (tx, rx) = channel();
    let player = Player::new(
        PlayerOptions {
            audio: false,
            ..Default::default()
        },
        move |ev| {
            let _ = tx.send(ev);
        },
    );
    player.load(&file);

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut loaded = false;
    while Instant::now() < deadline && !loaded {
        if let Ok(ev) = rx.recv_timeout(Duration::from_millis(50)) {
            if matches!(ev, Event::FileLoaded) {
                loaded = true;
            }
        }
    }
    assert!(loaded, "file never loaded");
    std::thread::sleep(Duration::from_millis(300));

    let state = player.state();
    let subs: Vec<_> = state.tracks_of(TrackKind::Subtitle).cloned().collect();
    eprintln!("subtitle tracks: {} track(s)", subs.len());
    say(&player, "initial");

    player.select_track(TrackKind::Subtitle, -1);
    std::thread::sleep(Duration::from_millis(400));
    say(&player, "after select_track(-1)");

    player.select_track(TrackKind::Subtitle, -2);
    std::thread::sleep(Duration::from_millis(400));
    say(&player, "after select_track(-2)");

    player.set_property("sid", "no");
    std::thread::sleep(Duration::from_millis(400));
    say(&player, "after set_property(sid, no)");

    if let Some(first) = subs.first() {
        player.select_track(TrackKind::Subtitle, first.id);
        std::thread::sleep(Duration::from_millis(400));
        say(&player, "after re-select first");
    }

    player.shutdown();
    eprintln!("done");
}