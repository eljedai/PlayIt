//! Headless UI smoke test.
//!
//! Renders the player UI off-screen — no window is shown to the user — loads
//! a fixture video, waits until the first frame reaches the view and captures
//! a PNG (`target/tmp/ui-headless.png`). This verifies the whole UI wiring
//! (engine events → view state → GPUI render → wgpu raster) without a display
//! session. Skipped when the fixture is missing.

use std::{sync::Arc, time::Duration};

use gpui::{AppContext as _, HeadlessAppContext, px, size};
use gpui_renderer_wgpu::{CosmicTextSystem, WgpuHeadlessRenderer};
use mpv_engine::{Player, PlayerOptions};

use crate::app::{PlayerView, UiEvent};

#[test]
fn renders_player_ui_offscreen() {
    let video = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/test-media/vivid.mp4");
    if !video.exists() {
        eprintln!("skipping: fixture {} not found", video.display());
        return;
    }

    let (ui_tx, ui_rx) = futures::channel::mpsc::unbounded::<UiEvent>();
    let engine_tx = ui_tx.clone();
    let player = Player::new(
        PlayerOptions {
            audio: false,
            ..Default::default()
        },
        move |ev| {
            let _ = engine_tx.unbounded_send(UiEvent::Engine(ev));
        },
    );

    let mut ctx = HeadlessAppContext::with_platform(
        Arc::new(CosmicTextSystem::new("Noto Sans")),
        Arc::new(()),
        || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
    );

    let path = video.to_string_lossy().into_owned();
    // PLAYNOW_NO_VIDEO=1 captures the empty state instead (used to isolate
    // rendering artifacts).
    let initial = if std::env::var("PLAYNOW_NO_VIDEO").is_ok() {
        None
    } else {
        Some(path)
    };
    let load_video = initial.is_some();
    let handle = ctx
        .open_window(size(px(960.0), px(540.0)), move |window, cx| {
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
        })
        .expect("failed to open headless window");

    // Pump the deterministic executor while the real mpv thread works, until
    // the first video frame lands in the view (or we give up after 20 s).
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut has_frame = !load_video;
    while !has_frame && std::time::Instant::now() < deadline {
        ctx.run_until_parked();
        std::thread::sleep(Duration::from_millis(25));
        has_frame = ctx
            .update_window(handle.into(), |view, _, cx| {
                view.downcast::<PlayerView>()
                    .map(|e| e.read(cx).frame.is_some())
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if has_frame {
            break;
        }
    }
    assert!(has_frame, "no video frame reached the UI within 20 s");

    // Draw once more so the captured frame includes the latest state, then
    // raster it off-screen.
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("failed to draw");
    let img = ctx
        .capture_screenshot(handle.into())
        .expect("failed to capture screenshot");
    // The headless renderer raster at 2x device pixels.
    assert_eq!((img.width(), img.height()), (1920, 1080));

    let name = if load_video {
        "ui-headless.png"
    } else {
        "ui-headless-novideo.png"
    };
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/")
        .join(name);
    img.save(&out).expect("failed to save screenshot");

    // Open the context menu over the video and capture it too, so the menu
    // layout is verified without needing synthetic mouse input.
    ctx.update_window(handle.into(), |view, _, cx| {
        if let Ok(e) = view.downcast::<PlayerView>() {
            e.update(cx, |v, cx| {
                v.overlay = Some(crate::app::Overlay::Menu);
                v.menu_selected = 2;
                cx.notify();
            });
        }
    })
    .expect("failed to open the menu");
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("failed to draw");
    let menu_img = ctx
        .capture_screenshot(handle.into())
        .expect("failed to capture screenshot");
    let menu_out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/")
        .join("ui-headless-menu.png");
    menu_img.save(&menu_out).expect("failed to save screenshot");

    // The letterbox math itself: a 4:3 image contained in a 16:9 box must be
    // pillar-boxed (720x540 centered). This pins the fit logic independently
    // of the (headless) rasterizer.
    let fit = gpui::ObjectFit::Contain.get_bounds(
        gpui::Bounds {
            origin: gpui::point(px(0.0), px(0.0)),
            size: gpui::size(px(960.0), px(540.0)),
        },
        gpui::Size {
            width: gpui::DevicePixels::from(640u32),
            height: gpui::DevicePixels::from(480u32),
        },
    );
    assert_eq!(
        (f32::from(fit.origin.x), f32::from(fit.size.width)),
        (120.0, 720.0),
        "Contain must pillar-box a 4:3 image in a 16:9 box"
    );
}

/// Simulates a drag coming from the platform (Dolphin, …): gpui translates
/// `Entered` into an internal drag whose value is `ExternalPaths`, and
/// `Submit` into a MouseUp. The view's `on_drop::<ExternalPaths>` listener
/// must fire and playback must start.
///
/// Regression test: the listener used to be typed `&FileDropEvent`, which
/// never matched the dragged value's TypeId, so every external drop was
/// silently ignored.
#[test]
fn external_file_drop_starts_playback() {
    use gpui::{ExternalPaths, FileDropEvent, InputEvent as _, point};

    let video = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/test-media/vivid.mp4");
    if !video.exists() {
        eprintln!("skipping: fixture {} not found", video.display());
        return;
    }

    let (ui_tx, ui_rx) = futures::channel::mpsc::unbounded::<UiEvent>();
    let engine_tx = ui_tx.clone();
    let player = Player::new(
        PlayerOptions {
            audio: false,
            ..Default::default()
        },
        move |ev| {
            let _ = engine_tx.unbounded_send(UiEvent::Engine(ev));
        },
    );

    let mut ctx = HeadlessAppContext::with_platform(
        Arc::new(CosmicTextSystem::new("Noto Sans")),
        Arc::new(()),
        || Ok(Some(Box::new(WgpuHeadlessRenderer::new()?))),
    );

    let handle = ctx
        .open_window(size(px(960.0), px(540.0)), move |window, cx| {
            cx.new(|cx| PlayerView::new(player.clone(), ui_tx.clone(), ui_rx, None, window, cx))
        })
        .expect("failed to open headless window");

    // Paint once so the root div's hitbox exists for the hover check.
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("failed to draw");

    // The platform drag: enter with the path, then release over the window.
    let position = point(px(480.0), px(270.0));
    let paths = ExternalPaths([video.clone()].into_iter().collect());
    ctx.update_window(handle.into(), |_, window, cx| {
        window.dispatch_event(
            FileDropEvent::Entered {
                position,
                paths: paths.clone(),
            }
            .to_platform_input(),
            cx,
        );
    })
    .expect("failed to dispatch Entered");
    ctx.update_window(handle.into(), |_, window, cx| {
        window.dispatch_event(FileDropEvent::Submit { position }.to_platform_input(), cx);
    })
    .expect("failed to dispatch Submit");

    // The drop must have started a load: pump until a frame arrives.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut has_frame = false;
    while std::time::Instant::now() < deadline {
        ctx.run_until_parked();
        std::thread::sleep(Duration::from_millis(25));
        has_frame = ctx
            .update_window(handle.into(), |view, _, cx| {
                view.downcast::<PlayerView>()
                    .map(|e| e.read(cx).frame.is_some())
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if has_frame {
            break;
        }
    }
    assert!(
        has_frame,
        "the external file drop did not start playback"
    );
}