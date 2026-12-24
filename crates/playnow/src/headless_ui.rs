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
        view.downcast::<PlayerView>().map(|e| {
            e.update(cx, |v, cx| {
                v.overlay = Some(crate::app::Overlay::Menu);
                v.menu_selected = 2;
                cx.notify();
            })
        })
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