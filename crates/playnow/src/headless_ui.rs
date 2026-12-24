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

    // Aspect-ratio submenu capture (visual check of the selector).
    ctx.update_window(handle.into(), |view, _, cx| {
        if let Ok(e) = view.downcast::<PlayerView>() {
            e.update(cx, |v, cx| {
                v.open_aspect_menu(cx);
                v.aspect_selected = 2;
                cx.notify();
            });
        }
    })
    .expect("failed to open the aspect menu");
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("failed to draw");
    let aspect_img = ctx
        .capture_screenshot(handle.into())
        .expect("failed to capture screenshot");
    let aspect_out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/ui-headless-aspect.png");
    aspect_img.save(&aspect_out).expect("failed to save screenshot");

    // Help overlay capture (verifies the shortcut table still fits).
    ctx.update_window(handle.into(), |view, _, cx| {
        if let Ok(e) = view.downcast::<PlayerView>() {
            e.update(cx, |v, cx| {
                v.overlay = Some(crate::app::Overlay::Help);
                cx.notify();
            });
        }
    })
    .expect("failed to open help");
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("failed to draw");
    let help_img = ctx
        .capture_screenshot(handle.into())
        .expect("failed to capture screenshot");
    let help_out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/ui-headless-help.png");
    help_img.save(&help_out).expect("failed to save screenshot");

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

/// Aspect-ratio submenu: opening it shows the selector, choosing an entry
/// applies the override to mpv, and loading a new medium resets it to auto.
#[test]
fn aspect_choice_applies_to_engine_and_resets_on_new_load() {
    use crate::app::{ASPECT_ITEMS, Overlay};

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
    let player_ui = player.clone();
    let handle = ctx
        .open_window(size(px(640.0), px(360.0)), move |window, cx| {
            cx.new(|cx| PlayerView::new(player_ui.clone(), ui_tx.clone(), ui_rx, None, window, cx))
        })
        .expect("failed to open headless window");

    let opened_and_chosen = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                v.open_aspect_menu(cx);
                let opened = v.overlay == Some(Overlay::Aspect);
                v.choose_aspect(1, cx); // 16:9
                opened
                    && v.overlay.is_none()
                    && v.aspect_choice == 1
                    && ASPECT_ITEMS[1].1 == Some("16:9")
            })
        })
        .expect("update_window failed");
    assert!(
        opened_and_chosen,
        "aspect submenu must open and apply the chosen entry"
    );

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut applied = false;
    while std::time::Instant::now() < deadline {
        ctx.run_until_parked();
        applied = player
            .state()
            .aspect_override
            .as_deref()
            .and_then(|v| v.parse::<f64>().ok())
            .is_some_and(|v| (v - 16.0 / 9.0).abs() < 0.001);
        if applied {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        applied,
        "engine never reported 16:9: {:?}",
        player.state().aspect_override
    );

    // Loading a new medium must reset the choice to auto (the media's ratio).
    let video = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/test-media/test.mp4");
    if video.exists() {
        let path = video.to_string_lossy().into_owned();
        ctx.update_window(handle.into(), |view, _, cx| {
            if let Ok(e) = view.downcast::<PlayerView>() {
                e.update(cx, |v, _| v.begin_load(&path));
            }
        })
        .expect("update_window failed");

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut reset = false;
        while std::time::Instant::now() < deadline {
            ctx.run_until_parked();
            reset = ctx
                .update_window(handle.into(), |view, _, cx| {
                    view.downcast::<PlayerView>()
                        .map(|e| {
                            let v = e.read(cx);
                            v.aspect_choice == 0 && v.state.aspect_override.is_none()
                        })
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            if reset {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            reset,
            "loading new media must reset the aspect choice to auto"
        );
    }
}

/// Download UI wiring: only YouTube/torrent sources are downloadable,
/// progress events drive the corner status pill, and finishing clears it and
/// raises the success/error toast. The YouTube case uses a malformed URL so
/// it fails fast without network.
#[test]
fn download_events_and_source_gating() {
    use crate::app::LoadedSource;

    fn pump(
        ctx: &mut HeadlessAppContext,
        handle: gpui::AnyWindowHandle,
        mut pred: impl FnMut(&PlayerView) -> bool,
    ) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            ctx.run_until_parked();
            let ok = ctx
                .update_window(handle, |view, _, cx| {
                    view.downcast::<PlayerView>()
                        .map(|e| pred(e.read(cx)))
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            if ok {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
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
    let player_ui = player.clone();
    let view_tx = ui_tx.clone();
    let handle = ctx
        .open_window(size(px(640.0), px(360.0)), move |window, cx| {
            cx.new(|cx| PlayerView::new(player_ui.clone(), view_tx.clone(), ui_rx, None, window, cx))
        })
        .expect("failed to open headless window");

    // Nothing loaded / local source → refused with an explanatory toast.
    for source in [None, Some(LoadedSource::Other)] {
        let refused = ctx
            .update_window(handle.into(), |view, _, cx| {
                let Ok(e) = view.downcast::<PlayerView>() else {
                    return false;
                };
                e.update(cx, |v, cx| {
                    v.source = source.clone();
                    v.activate_menu_item(5, cx); // "Descargar vídeo"
                    let toast = v.toast.as_ref().map(|(m, _)| m.clone()).unwrap_or_default();
                    !v.downloading && v.download_status.is_none() && toast.contains("solo está disponible")
                })
            })
            .expect("update_window failed");
        assert!(refused, "non-downloadable sources must be rejected");
    }

    // Real YouTube source (invalid URL → resolve fails fast, offline).
    let started = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                v.source = Some(LoadedSource::Youtube(
                    "https://www.youtube.com/watch?v=x".to_string(),
                ));
                v.activate_menu_item(5, cx);
                v.downloading
                    && v.download_status
                        .as_deref()
                        .is_some_and(|s| s.starts_with("YouTube"))
            })
        })
        .expect("update_window failed");
    assert!(started, "starting a YouTube download must show the pill");

    assert!(
        pump(&mut ctx, handle.into(), |v| {
            !v.downloading
                && v.download_status.is_none()
                && v.toast
                    .as_ref()
                    .is_some_and(|(m, _)| m.starts_with("Descarga fallida"))
        }),
        "the failed resolve must clear the pill and raise an error toast"
    );

    // Progress pill renders and a successful finish toasts the destination.
    ui_tx
        .unbounded_send(UiEvent::DownloadProgress("Torrent: 42% (12.3 MB)".into()))
        .unwrap();
    assert!(
        pump(&mut ctx, handle.into(), |v| {
            v.download_status.as_deref() == Some("Torrent: 42% (12.3 MB)")
        }),
        "progress event must update the status pill"
    );
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("pill must render");
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/ui-headless-download.png");
    ctx.capture_screenshot(handle.into())
        .expect("failed to capture screenshot")
        .save(&out)
        .expect("failed to save screenshot");

    ui_tx
        .unbounded_send(UiEvent::DownloadFinished(Ok(
            "/home/ana/Vídeos/PlayNow/Vídeo.mkv".into(),
        )))
        .unwrap();
    assert!(
        pump(&mut ctx, handle.into(), |v| {
            v.download_status.is_none()
                && v.toast.as_ref().is_some_and(|(m, _)| {
                    m.contains("Descarga completada") && m.contains("Vídeo.mkv")
                })
        }),
        "success event must clear the pill and toast the path"
    );
}

/// Vertical and rotation-metadata videos must be shown upright, full height,
/// with their own aspect ratio and centered (pillarboxed) in the window.
#[test]
fn vertical_and_rotated_videos_render_centered_with_black_bars() {
    for (fixture, name) in [("vertical.mp4", "vertical"), ("rotated.mp4", "rotated")] {
        let video = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp/test-media")
            .join(fixture);
        if !video.exists() {
            eprintln!("skipping {name}: fixture {} missing", video.display());
            continue;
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
        let player_ui = player.clone();
        let handle = ctx
            .open_window(size(px(960.0), px(540.0)), move |window, cx| {
                cx.new(|cx| {
                    PlayerView::new(
                        player_ui.clone(),
                        ui_tx.clone(),
                        ui_rx,
                        Some(path.clone()),
                        window,
                        cx,
                    )
                })
            })
            .expect("failed to open headless window");

        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut has_frame = false;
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
        }
        assert!(has_frame, "{name}: no video frame reached the UI");

        // Let the engine deliver a frame rendered at the window's resolution.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            ctx.run_until_parked();
            let sized = ctx
                .update_window(handle.into(), |view, _, cx| {
                    view.downcast::<PlayerView>()
                        .map(|e| {
                            e.read(cx)
                                .frame
                                .as_ref()
                                .map(|f| {
                                    let s = f.size(0);
                                    u32::from(s.width) == 1920 && u32::from(s.height) == 1080
                                })
                                .unwrap_or(false)
                        })
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            if sized {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        ctx.update_window(handle.into(), |_, _, _| {})
            .expect("failed to draw");
        let img = ctx
            .capture_screenshot(handle.into())
            .expect("failed to capture screenshot");
        assert_eq!((img.width(), img.height()), (1920, 1080));

        // Sample the middle band (away from the toast at the top and the
        // control bar at the bottom). A 9:16 portrait video fills the 1080 px
        // height → 607.5 px wide, centered: x in [656, 1264).
        let lit = |x0: u32, x1: u32| {
            (200..800).any(|y| {
                (x0..x1).any(|x| {
                    let p = img.get_pixel(x, y);
                    p[0] > 12 || p[1] > 12 || p[2] > 12
                })
            })
        };
        assert!(
            !lit(0, 560),
            "{name}: left region must be black pillarbox bar"
        );
        assert!(
            !lit(1360, 1920),
            "{name}: right region must be black pillarbox bar"
        );
        assert!(
            lit(680, 1240),
            "{name}: video content must be centered and non-black"
        );

        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../target/tmp/ui-headless-{name}.png"));
        img.save(&out).expect("failed to save screenshot");
    }
}