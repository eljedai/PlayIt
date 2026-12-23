//! Debug helper: prints every event the player emits for a few seconds.
//!
//! cargo run -p mpv-engine --example debug_events -- <file>

use std::time::{Duration, Instant};

use mpv_engine::{Event, Player, PlayerOptions};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    let file = std::env::args().nth(1).expect("usage: debug_events <file>");
    let log_level = std::env::args().nth(2);
    let (tx, rx) = std::sync::mpsc::channel();
    let player = Player::new(
        PlayerOptions {
            audio: false,
            log_level: log_level.or_else(|| Some("info".into())),
            ..Default::default()
        },
        move |ev| {
            let _ = tx.send(ev);
        },
    );
    player.load(&file);

    let deadline = Instant::now() + Duration::from_secs(6);
    let mut frames = 0usize;
    let mut state_changes = 0usize;
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(ev) => match &ev {
                Event::Frame(f) => {
                    frames += 1;
                    if frames <= 3 || frames % 20 == 0 {
                        println!("frame #{frames}: {}x{}", f.width, f.height);
                    }
                }
                Event::StateChanged => state_changes += 1,
                Event::FileLoaded => println!(">> FILE_LOADED"),
                Event::EndFile { eof } => println!(">> END_FILE eof={eof}"),
                Event::Error(e) => println!(">> ERROR: {e}"),
                Event::Log { level, text, .. } => println!("[log {level}] {}", text.trim()),
            },
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(e) => panic!("{e}"),
        }
    }
    println!("frames={frames} state_changes={state_changes}");
    println!("state: {:#?}", player.state());
    player.shutdown();
    println!("shutdown OK");
}