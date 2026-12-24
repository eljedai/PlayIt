//! Integration tests for the mpv engine.
//!
//! These tests require `ffmpeg` on PATH (used to generate small test media)
//! and a working libmpv. They run mpv headless (no audio output).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use mpv_engine::{Event, Player, PlayerOptions, State, TrackKind, VideoFrame};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn fixtures() -> &'static Path {
    static FIX: OnceLock<PathBuf> = OnceLock::new();
    FIX.get_or_init(|| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("test-media");
        std::fs::create_dir_all(&dir).unwrap();

        // Simple video with changing content (testsrc2) + silent-ish audio.
        let test_mp4 = dir.join("test.mp4");
        if !test_mp4.exists() {
            run_ffmpeg(&[
                "-y",
                "-f", "lavfi",
                "-i", "testsrc2=size=320x240:rate=30:duration=2",
                "-f", "lavfi",
                "-i", "sine=frequency=440:duration=2",
                "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "10",
                "-c:a", "aac", "-shortest",
                test_mp4.to_str().unwrap(),
            ]);
        }

        // Two audio tracks, for track selection tests.
        let multi = dir.join("multi.mkv");
        if !multi.exists() {
            run_ffmpeg(&[
                "-y",
                "-f", "lavfi",
                "-i", "testsrc2=size=320x240:rate=30:duration=2",
                "-f", "lavfi",
                "-i", "sine=frequency=440:duration=2",
                "-f", "lavfi",
                "-i", "sine=frequency=880:duration=2",
                "-map", "0:v", "-map", "1:a", "-map", "2:a",
                "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "10",
                "-c:a", "aac", "-shortest",
                multi.to_str().unwrap(),
            ]);
        }

        // External subtitle file for `multi.mkv` (picked up via sub-auto=exact).
        let srt = dir.join("multi.srt");
        if !srt.exists() {
            std::fs::write(
                &srt,
                "1\n00:00:00,000 --> 00:00:01,000\nHola mundo\n\n2\n00:00:01,000 --> 00:00:02,000\nAdiós\n",
            )
            .unwrap();
        }

        // Portrait video, no rotation metadata (e.g. a vertical YouTube clip).
        let vertical = dir.join("vertical.mp4");
        if !vertical.exists() {
            run_ffmpeg(&[
                "-y",
                "-f", "lavfi",
                "-i", "testsrc2=size=180x320:rate=30:duration=2",
                "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "10",
                vertical.to_str().unwrap(),
            ]);
        }

        // Landscape frame carrying a 90° display matrix (typical phone
        // recording): mpv's software render backend never applies it.
        let rotated = dir.join("rotated.mp4");
        if !rotated.exists() {
            let base = dir.join("rotated-base.mp4");
            run_ffmpeg(&[
                "-y",
                "-f", "lavfi",
                "-i", "testsrc2=size=320x180:rate=30:duration=2",
                "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "10",
                base.to_str().unwrap(),
            ]);
            run_ffmpeg(&[
                "-y",
                "-display_rotation", "90",
                "-i", base.to_str().unwrap(),
                "-c", "copy",
                rotated.to_str().unwrap(),
            ]);
        }

        dir
    })
}

fn run_ffmpeg(args: &[&str]) {
    let output = std::process::Command::new("ffmpeg")
        .args(args)
        .output()
        .expect("failed to run ffmpeg (is it installed?)");
    if !output.status.success() {
        panic!(
            "ffmpeg failed:\n{}",
            String::from_utf8_lossy(&output.stderr).lines().take(5).collect::<Vec<_>>().join("\n")
        );
    }
}

fn fixture(name: &str) -> String {
    fixtures().join(name).to_string_lossy().into_owned()
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Recorded {
    frames: Vec<Arc<VideoFrame>>,
    state_changes: usize,
    file_loaded: bool,
    end_file: Option<bool>,
    errors: Vec<String>,
    logs: Vec<String>,
}

struct Harness {
    player: Arc<Player>,
    rec: Arc<Mutex<Recorded>>,
}

impl Harness {
    fn new(options: PlayerOptions) -> Self {
        let rec = Arc::new(Mutex::new(Recorded::default()));
        let tx_rec = Arc::clone(&rec);
        let player = Player::new(options, move |ev| {
            let mut r = tx_rec.lock().unwrap();
            match ev {
                Event::Frame(f) => r.frames.push(f),
                Event::StateChanged => r.state_changes += 1,
                Event::FileLoaded => r.file_loaded = true,
                Event::EndFile { eof } => r.end_file = Some(eof),
                Event::Error(e) => r.errors.push(e),
                Event::Log { text, .. } => r.logs.push(text),
            }
        });
        Self { player, rec }
    }

    fn state(&self) -> State {
        self.player.state()
    }

    /// Waits until `pred` holds for the recorded events + current state.
    fn wait<F>(&self, timeout: Duration, pred: F)
    where
        F: Fn(&Recorded, &State) -> bool,
    {
        let deadline = Instant::now() + timeout;
        loop {
            let (r, s) = {
                let rec = self.rec.lock().unwrap();
                (
                    Recorded {
                        frames: rec.frames.clone(),
                        state_changes: rec.state_changes,
                        file_loaded: rec.file_loaded,
                        end_file: rec.end_file,
                        errors: rec.errors.clone(),
                        logs: rec.logs.clone(),
                    },
                    self.state(),
                )
            };
            if pred(&r, &s) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timeout waiting for condition; errors={:?} state={s:?} last_log={:?}",
                r.errors,
                r.logs.last()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_frames(&self, n: usize, timeout: Duration) -> Vec<Arc<VideoFrame>> {
        self.wait(timeout, |r, _| r.frames.len() >= n);
        self.rec.lock().unwrap().frames.clone()
    }

    fn load_and_wait(&self, file: &str) {
        self.player.load(file);
        self.wait(Duration::from_secs(20), |r, _s| {
            r.file_loaded || !r.errors.is_empty()
        });
        let r = self.rec.lock().unwrap();
        assert!(
            r.errors.is_empty(),
            "load failed: {:?}",
            r.errors
        );
        assert!(r.file_loaded, "file never loaded");
    }
}

fn test_options() -> PlayerOptions {
    PlayerOptions {
        audio: false,
        log_level: None,
        native_resolution: true,
        extra_options: vec![],
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn test_load_renders_frames_with_correct_size() {
    let h = Harness::new(test_options());
    h.load_and_wait(&fixture("test.mp4"));

    // The engine must discover the native resolution from video-params.
    h.wait(Duration::from_secs(5), |_, s| {
        s.video_width == 320 && s.video_height == 240
    });

    let frames = h.wait_frames(5, Duration::from_secs(10));
    assert_eq!(frames[0].width, 320);
    assert_eq!(frames[0].height, 240);
    assert_eq!(frames[0].data.len(), 320 * 240 * 4);

    // testsrc2 is colorful: the frame must not be all black, and alpha must
    // be opaque everywhere.
    let data = &frames[0].data;
    assert!(data.iter().any(|b| *b != 0), "frame is completely black");
    assert!(
        data.chunks_exact(4).all(|px| px[3] == 255),
        "alpha channel is not opaque"
    );

    // Content changes over time (testsrc2 animates).
    let first = &frames[0].data;
    let last = &frames[frames.len() - 1].data;
    assert_ne!(first, last, "frames did not change during playback");

    h.player.shutdown();
}

#[test]
fn test_render_size_scales_and_letterboxes() {
    let h = Harness::new(test_options());
    h.load_and_wait(&fixture("test.mp4")); // 320x240, 4:3

    // Ask the engine to render into a 16:9 box: mpv must scale the frame and
    // letterbox it (centered with black side bars).
    h.player.set_render_size(320, 180);
    h.wait(Duration::from_secs(5), |r, _| {
        r.frames
            .last()
            .map(|f| (f.width, f.height) == (320, 180))
            .unwrap_or(false)
    });
    let frames = h.rec.lock().unwrap().frames.clone();
    let f = frames
        .iter()
        .rev()
        .find(|f| (f.width, f.height) == (320, 180))
        .expect("no 320x180 frame");
    let px = |x: usize, y: usize| {
        let o = (y * f.width as usize + x) * 4;
        [f.data[o], f.data[o + 1], f.data[o + 2]]
    };
    // 4:3 content in 320x180 occupies 240x180 centered: x in [40, 280).
    assert_eq!(px(2, 90), [0, 0, 0], "left pillarbox bar should be black");
    assert_eq!(px(317, 90), [0, 0, 0], "right pillarbox bar should be black");
    assert!(
        (0..180).any(|y| (40..280).any(|x| px(x, y) != [0, 0, 0])),
        "content area must not be black"
    );
    assert!(
        f.data.chunks_exact(4).all(|p| p[3] == 255),
        "alpha channel is not opaque"
    );

    // Back to native size.
    h.player.set_render_size(0, 0);
    h.wait(Duration::from_secs(5), |r, _| {
        r.frames
            .last()
            .map(|f| (f.width, f.height) == (320, 240))
            .unwrap_or(false)
    });

    h.player.shutdown();
}

#[test]
fn test_rotated_video_is_delivered_upright() {
    let h = Harness::new(test_options());
    h.load_and_wait(&fixture("rotated.mp4"));

    // Coded 320x180 with a 90° display matrix: the software render backend
    // hands it over unrotated with rotate=90/270 and the engine must rotate
    // the pixels, so frames arrive portrait (180x320) and upright.
    h.wait(Duration::from_secs(10), |r, s| {
        s.video_rotate % 180 == 90
            && r.frames
                .iter()
                .any(|f| (f.width, f.height) == (180, 320))
    });
    let s = h.state();
    assert_eq!((s.video_width, s.video_height), (320, 180));
    assert!(
        s.tracks_of(TrackKind::Video).count() >= 1,
        "video track missing: {:?}",
        s.tracks
    );

    // A render size is given in display orientation: the rotated output keeps
    // exactly the requested box.
    h.player.set_render_size(200, 300);
    h.wait(Duration::from_secs(5), |r, _| {
        r.frames
            .last()
            .map(|f| (f.width, f.height) == (200, 300))
            .unwrap_or(false)
    });

    // The aspect override is inverted internally so the upright frame gets
    // the chosen 16:9 (mpv sees 9:16 on the unrotated picture).
    h.player.set_aspect(Some("16:9"));
    h.wait(Duration::from_secs(5), |_, s| {
        s.aspect_override
            .as_deref()
            .and_then(|v| v.parse::<f64>().ok())
            .is_some_and(|v| (v - 9.0 / 16.0).abs() < 0.001)
    });

    h.player.shutdown();
}

#[test]
fn test_vertical_video_keeps_portrait_frames() {
    let h = Harness::new(test_options());
    h.load_and_wait(&fixture("vertical.mp4"));

    h.wait(Duration::from_secs(10), |r, s| {
        s.video_width == 180
            && s.video_height == 320
            && r.frames
                .iter()
                .any(|f| (f.width, f.height) == (180, 320))
    });
    assert_eq!(h.state().video_rotate, 0);
    h.player.shutdown();
}

#[test]
fn test_replace_while_playing_switches_and_stays_loaded() {
    let h = Harness::new(test_options());
    h.load_and_wait(&fixture("test.mp4"));
    h.wait_frames(3, Duration::from_secs(10));

    // Replace the current media while it is playing (what drag-and-drop does).
    let next = fixture("multi.mkv");
    h.player.load(&next);
    h.wait(Duration::from_secs(10), |r, s| {
        r.errors.is_empty()
            && s.path.as_deref().is_some_and(|p| p.ends_with("multi.mkv"))
            && s.file_loaded
    });
    // Wait a little to make sure no late END_FILE from the old file clears it,
    // and the new file's tracks are the current ones.
    std::thread::sleep(Duration::from_millis(400));
    let s = h.state();
    assert_eq!(s.path.as_deref(), Some(next.as_str()));
    assert!(s.file_loaded, "new file must remain marked loaded: {s:?}");
    assert!(!s.idle, "new file must not be idle: {s:?}");
    assert!(
        s.tracks_of(TrackKind::Audio).count() >= 2,
        "tracks must belong to the new file: {:?}",
        s.tracks
    );
    h.player.shutdown();
}

#[test]
fn test_playback_advances_time() {
    let h = Harness::new(test_options());
    h.load_and_wait(&fixture("test.mp4"));
    h.wait_frames(2, Duration::from_secs(10));

    let t0 = h.state().time_pos.expect("time-pos should be set");
    std::thread::sleep(Duration::from_millis(600));
    let t1 = h.state().time_pos.expect("time-pos should be set");
    assert!(
        t1 > t0 + 0.3,
        "time-pos did not advance while playing: {t0} -> {t1}"
    );

    let duration = h.state().duration.expect("duration should be known");
    assert!((1.8..=2.2).contains(&duration), "unexpected duration {duration}");

    h.player.shutdown();
}

#[test]
fn test_pause_and_frame_step() {
    let h = Harness::new(test_options());
    h.load_and_wait(&fixture("test.mp4"));
    h.wait_frames(3, Duration::from_secs(10));

    h.player.pause();
    h.wait(Duration::from_secs(5), |_, s| s.paused);

    // In-flight time-pos updates may still arrive after the pause flag is
    // observed; wait for the clock to settle before measuring.
    let mut t0 = h.state().time_pos.unwrap();
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(60));
        let t = h.state().time_pos.unwrap();
        if (t - t0).abs() < 0.001 {
            break;
        }
        t0 = t;
    }

    // Time must stand still while paused.
    std::thread::sleep(Duration::from_millis(300));
    let t1 = h.state().time_pos.unwrap();
    assert!((t1 - t0).abs() < 0.05, "time moved while paused: {t0} -> {t1}");

    // Frame step forward: time advances by exactly one frame (1/30 s).
    let frames_before = h.rec.lock().unwrap().frames.len();
    h.player.frame_step(1);
    h.wait(Duration::from_secs(5), |r, s| {
        r.frames.len() > frames_before && s.time_pos.map(|t| t > t0 + 0.02).unwrap_or(false)
    });
    let s = h.state();
    let advanced = s.time_pos.unwrap() - t0;
    assert!(
        (0.02..0.05).contains(&advanced),
        "frame-step advanced by {advanced}s (expected ~0.033)"
    );

    // Frame step backward returns to (approximately) the same position.
    let t_forward = h.state().time_pos.unwrap();
    h.player.frame_step(-1);
    h.wait(Duration::from_secs(5), |_, s| {
        s.time_pos.map(|t| t < t_forward - 0.02).unwrap_or(false)
    });
    let back = h.state().time_pos.unwrap();
    assert!(
        (back - t0).abs() < 0.05,
        "frame-back-step did not return near the start: {t0} -> {t_forward} -> {back}"
    );

    h.player.shutdown();
}

#[test]
fn test_seek() {
    let h = Harness::new(test_options());
    h.load_and_wait(&fixture("test.mp4"));
    h.wait_frames(2, Duration::from_secs(10));

    h.player.pause();
    h.player.seek_absolute(1.5);
    h.wait(Duration::from_secs(5), |_, s| {
        s.time_pos.map(|t| (t - 1.5).abs() < 0.15).unwrap_or(false)
    });

    // Relative seek backwards.
    h.player.seek_relative(-1.0);
    h.wait(Duration::from_secs(5), |_, s| {
        s.time_pos.map(|t| (t - 0.5).abs() < 0.2).unwrap_or(false)
    });

    h.player.shutdown();
}

#[test]
fn test_track_list_and_selection() {
    let h = Harness::new(test_options());
    h.load_and_wait(&fixture("multi.mkv"));
    h.wait(Duration::from_secs(10), |_, s| {
        s.tracks_of(TrackKind::Audio).count() >= 2
    });

    let state = h.state();
    let audio: Vec<_> = state.tracks_of(TrackKind::Audio).collect();
    assert_eq!(audio.len(), 2, "expected 2 audio tracks, got {audio:?}");

    // The external subtitle should have been discovered.
    assert!(
        !state.tracks_of(TrackKind::Subtitle).collect::<Vec<_>>().is_empty(),
        "external subtitle track not found: {:?}",
        state.tracks
    );

    // Select the second audio track.
    let other = audio[1].id;
    h.player.select_track(TrackKind::Audio, other);
    h.wait(Duration::from_secs(5), |_, s| s.aid == other);

    // Disable subtitles.
    h.player.select_track(TrackKind::Subtitle, -1);
    h.wait(Duration::from_secs(5), |_, s| s.sid <= 0);

    h.player.shutdown();
}

#[test]
fn test_volume_speed_mute_zoom_aspect() {
    let h = Harness::new(test_options());
    h.load_and_wait(&fixture("test.mp4"));

    h.player.set_volume(42.0);
    h.wait(Duration::from_secs(5), |_, s| (s.volume - 42.0).abs() < 0.01);

    h.player.volume_delta(5.0);
    h.wait(Duration::from_secs(5), |_, s| (s.volume - 47.0).abs() < 0.01);

    h.player.toggle_mute();
    h.wait(Duration::from_secs(5), |_, s| s.mute);
    h.player.toggle_mute();
    h.wait(Duration::from_secs(5), |_, s| !s.mute);

    h.player.set_speed(1.5);
    h.wait(Duration::from_secs(5), |_, s| (s.speed - 1.5).abs() < 0.01);

    h.player.set_zoom(0.3);
    h.wait(Duration::from_secs(5), |_, s| (s.zoom - 0.3).abs() < 0.01);
    h.player.zoom_delta(-0.1);
    h.wait(Duration::from_secs(5), |_, s| (s.zoom - 0.2).abs() < 0.01);

    // mpv normalizes aspect values ("16:9" -> 1.777778), so compare numerically.
    h.player.set_aspect(Some("16:9"));
    h.wait(Duration::from_secs(5), |_, s| {
        s.aspect_override
            .as_deref()
            .and_then(|v| v.parse::<f64>().ok())
            .is_some_and(|v| (v - 16.0 / 9.0).abs() < 0.001)
    });
    h.player.set_aspect(None);
    h.wait(Duration::from_secs(5), |_, s| s.aspect_override.is_none());

    h.player.shutdown();
}

#[test]
fn test_end_of_file() {
    let h = Harness::new(test_options());
    h.load_and_wait(&fixture("test.mp4"));
    h.wait_frames(2, Duration::from_secs(10));

    // Jump near the end and let it finish.
    h.player.seek_absolute(1.8);
    h.wait(Duration::from_secs(15), |r, _| r.end_file == Some(true));

    h.player.shutdown();
}

#[test]
fn test_error_on_missing_file() {
    let h = Harness::new(test_options());
    h.player.load(&fixture("does-not-exist.mp4"));
    h.wait(Duration::from_secs(15), |r, _| !r.errors.is_empty());
    h.player.shutdown();
}

#[test]
fn test_shutdown_is_clean() {
    let h = Harness::new(test_options());
    h.load_and_wait(&fixture("test.mp4"));
    h.wait_frames(2, Duration::from_secs(10));
    // shutdown() must return (no hang, no crash in teardown).
    h.player.shutdown();
}