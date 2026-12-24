//! PlayNow — a GPUI media player for Linux powered by libmpv.
//!
//! Entry point: wires the mpv engine to a GPUI window, registers the global
//! keymap and opens the player window. All UI lives in [`app::PlayerView`].

mod app;
mod controls;
mod download;
#[cfg(test)]
mod headless_ui;
mod native_dialog;
mod overlays;
mod pip;
mod snapshot;
mod torrent;
mod youtube;

use app::{PlayerView, UiEvent};
use gpui::*;
use mpv_engine::{Player, PlayerOptions};

// Keyboard-driven actions. Bound globally in `main`; handled by the root view.
gpui::actions!([
    TogglePlay,
    SeekBackward,
    SeekForward,
    VolumeUp,
    VolumeDown,
    ToggleMute,
    ToggleFullscreen,
    Snapshot,
    ShowTracks,
    OpenFile,
    OpenUrl,
    /// Open the aspect-ratio submenu.
    ShowAspect,
    /// Download the current YouTube video or torrent.
    DownloadVideo,
    ZoomIn,
    ZoomOut,
    FrameBack,
    FrameForward,
    SpeedDown,
    SpeedUp,
    ResetSpeed,
    ToggleStats,
    ShowHelp,
    /// Open the context menu (right-click / menu button / Shift+F10).
    ShowMenu,
    /// Paste the clipboard contents and open them as media.
    Paste,
    Quit,
    CloseOverlay,
]);

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    // Optional media source from the command line: a file path, a YouTube URL
    // or a magnet link / .torrent path.
    let initial: Option<String> = std::env::args().nth(1);

    gpui_platform::application().run(move |cx: &mut App| {
        // Bridge between the player thread (and helper threads) and the GPUI
        // main thread. The futures channel integrates with the executor's
        // waker, so a send from another thread wakes the main loop.
        let (ui_tx, ui_rx) = futures::channel::mpsc::unbounded::<UiEvent>();

        // The mpv engine. Its event callback runs on the player thread and must
        // stay cheap: just forward into the channel.
        let engine_tx = ui_tx.clone();
        let player = Player::new(
            PlayerOptions {
                audio: true,
                ..Default::default()
            },
            move |ev| {
                let _ = engine_tx.unbounded_send(UiEvent::Engine(ev));
            },
        );

        // A low-frequency tick drives control auto-hide and toast expiry. It
        // lives in its own thread so it never blocks the player or the UI.
        {
            let tx = ui_tx.clone();
            std::thread::Builder::new()
                .name("ui-tick".into())
                .spawn(move || loop {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    if tx
                        .unbounded_send(UiEvent::Tick(std::time::Instant::now()))
                        .is_err()
                    {
                        break;
                    }
                })
                .expect("failed to spawn ui-tick thread");
        }

        // Global keymap. Modals (URL input, track list, context menu) capture
        // keys first via a keystroke interceptor, so these only fire when no
        // modal is open.
        cx.bind_keys([
            KeyBinding::new("space", TogglePlay, None),
            KeyBinding::new("left", SeekBackward, None),
            KeyBinding::new("right", SeekForward, None),
            KeyBinding::new("up", VolumeUp, None),
            KeyBinding::new("down", VolumeDown, None),
            KeyBinding::new("m", ToggleMute, None),
            KeyBinding::new("f", ToggleFullscreen, None),
            KeyBinding::new("s", Snapshot, None),
            KeyBinding::new("t", ShowTracks, None),
            KeyBinding::new("o", OpenFile, None),
            KeyBinding::new("u", OpenUrl, None),
            KeyBinding::new("a", ShowAspect, None),
            KeyBinding::new("d", DownloadVideo, None),
            KeyBinding::new("+", ZoomIn, None),
            KeyBinding::new("=", ZoomIn, None),
            KeyBinding::new("-", ZoomOut, None),
            KeyBinding::new(",", FrameBack, None),
            KeyBinding::new(".", FrameForward, None),
            KeyBinding::new("[", SpeedDown, None),
            KeyBinding::new("]", SpeedUp, None),
            KeyBinding::new("backspace", ResetSpeed, None),
            KeyBinding::new("i", ToggleStats, None),
            KeyBinding::new("?", ShowHelp, None),
            KeyBinding::new("ctrl-v", Paste, None),
            KeyBinding::new("shift+f10", ShowMenu, None),
            KeyBinding::new("q", Quit, None),
            KeyBinding::new("escape", CloseOverlay, None),
        ]);

        let bounds = Bounds::centered(None, size(px(1280.0), px(720.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("PlayNow".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            {
                let player = player.clone();
                // `FnOnce`: the receiver and the initial source are moved in.
                move |window, cx| {
                    cx.new(|cx| {
                        PlayerView::new(
                            player.clone(),
                            ui_tx.clone(),
                            ui_rx,
                            initial.clone(),
                            window,
                            cx,
                        )
                    })
                }
            },
        )
        .detach_and_log_err(cx);

        cx.activate(true);
    });
}