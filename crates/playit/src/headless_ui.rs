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
    // PLAYIT_NO_VIDEO=1 captures the empty state instead (used to isolate
    // rendering artifacts).
    let initial = if std::env::var("PLAYIT_NO_VIDEO").is_ok() {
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
                v.submenu_selected = 2;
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

    // Dropping another video while one is playing must switch to the new one.
    // Use a copy of the 60 s fixture so the new file cannot end mid-check.
    let media_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/test-media");
    let other = media_dir.join("vivid-drop.mp4");
    if !other.exists() {
        let _ = std::fs::copy(media_dir.join("vivid.mp4"), &other);
    }
    if other.exists() {
        let other_str = std::fs::canonicalize(&other)
            .unwrap_or_else(|_| other.clone())
            .to_string_lossy()
            .into_owned();
        let paths = ExternalPaths([other.clone()].into_iter().collect());
        let position = point(px(480.0), px(270.0));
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
        .expect("failed to dispatch second Entered");
        ctx.update_window(handle.into(), |_, window, cx| {
            window.dispatch_event(
                FileDropEvent::Submit { position }.to_platform_input(),
                cx,
            );
        })
        .expect("failed to dispatch second Submit");

        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut switched = false;
        let mut last: (Option<String>, bool, bool) = (None, false, false);
        while std::time::Instant::now() < deadline {
            ctx.run_until_parked();
            std::thread::sleep(Duration::from_millis(25));
            let (sw, snap) = ctx
                .update_window(handle.into(), |view, _, cx| {
                    view.downcast::<PlayerView>()
                        .map(|e| {
                            let v = e.read(cx);
                            let ok = v
                                .state
                                .path
                                .as_deref()
                                .is_some_and(|p| p == other_str.as_str())
                                && v.state.file_loaded;
                            (ok, (v.state.path.clone(), v.state.file_loaded, v.state.idle))
                        })
                        .unwrap_or((false, (None, false, false)))
                })
                .unwrap_or((false, (None, false, false)));
            switched = sw;
            last = snap;
            if switched {
                break;
            }
        }
        assert!(
            switched,
            "dropping a video while another is playing must switch to it \
             (path={:?}, file_loaded={}, idle={})",
            last.0, last.1, last.2
        );
    }
}

/// Aspect-ratio submenu: opening it shows the selector, choosing an entry
/// applies the override to mpv, and loading a new medium resets it to auto.
#[test]
fn aspect_choice_applies_to_engine_and_resets_on_new_load() {
    use crate::app::{ASPECT_ITEMS, Overlay, Submenu};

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
                let opened = v.overlay == Some(Overlay::Menu)
                    && v.submenu == Some(Submenu::Aspect);
                v.choose_aspect(1, cx); // 16:9
                opened
                    && v.overlay.is_none()
                    && v.submenu.is_none()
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
                    v.activate_menu_item(9, cx); // "Descargar vídeo"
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
                v.activate_menu_item(9, cx);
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

    // Progress panel renders (bar + Cancel button) and a successful finish
    // toasts the destination.
    ctx.update_window(handle.into(), |view, _, cx| {
        let Ok(e) = view.downcast::<PlayerView>() else {
            return;
        };
        e.update(cx, |v, _| v.begin_download("Torrent: iniciando…"));
    })
    .expect("update_window failed");
    ui_tx
        .unbounded_send(UiEvent::DownloadProgress("Torrent: 42% (12.3 MB)".into()))
        .unwrap();
    assert!(
        pump(&mut ctx, handle.into(), |v| {
            v.download_status.as_deref() == Some("Torrent: 42% (12.3 MB)")
                && v.download_progress == Some(0.42)
        }),
        "progress event must update the status and the bar fraction"
    );
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("panel must render");
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/ui-headless-download.png");
    ctx.capture_screenshot(handle.into())
        .expect("failed to capture screenshot")
        .save(&out)
        .expect("failed to save screenshot");

    ui_tx
        .unbounded_send(UiEvent::DownloadFinished(Ok(
            "/home/ana/Descargas/Vídeo.mkv".into(),
        )))
        .unwrap();
    assert!(
        pump(&mut ctx, handle.into(), |v| {
            v.download_status.is_none()
                && v.download_progress.is_none()
                && v.toast.as_ref().is_some_and(|(m, _)| {
                    m.contains("Descarga completada") && m.contains("Vídeo.mkv")
                })
        }),
        "success event must clear the panel and toast the path"
    );

    // Cancelling signals the worker token and clears the panel immediately.
    let cancelled = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                v.begin_download("YouTube: 25% (10 MB / 40 MB)");
                let token = v.download_cancel.clone().expect("token installed");
                v.cancel_download(cx);
                !v.downloading
                    && v.download_status.is_none()
                    && v.download_progress.is_none()
                    && token.is_cancelled()
                    && v.toast
                        .as_ref()
                        .is_some_and(|(m, _)| m.contains("Descarga cancelada"))
            })
        })
        .expect("update_window failed");
    assert!(cancelled, "cancel must stop the download and clear the panel");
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
/// Submenu & YouTube quality flow: a probe result opens the quality chooser,
/// choosing a quality starts playback, the context menu's "Calidad de
/// YouTube" opens a flyout submenu, and the quick audio-track popup lists
/// tracks and selects them. A synthetic probe pointing at a local fixture
/// keeps the test offline.
#[test]
fn submenus_and_youtube_quality_chooser() {
    use crate::app::{Overlay, Submenu};
    use crate::youtube::{YoutubeProbe, YoutubeQuality};

    let video = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/test-media/test.mp4");
    if !video.exists() {
        eprintln!("skipping: fixture {} missing", video.display());
        return;
    }
    let video_path = video.to_string_lossy().into_owned();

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
        .open_window(size(px(960.0), px(540.0)), move |window, cx| {
            cx.new(|cx| PlayerView::new(player_ui.clone(), view_tx.clone(), ui_rx, None, window, cx))
        })
        .expect("failed to open headless window");

    let probe = YoutubeProbe {
        title: Some("Vídeo de prueba".into()),
        duration: Some(2.0),
        audio_url: None,
        audio_size: None,
        qualities: vec![
            YoutubeQuality {
                label: "4K60 · 3840×2160".into(),
                url: video_path.clone(),
                size: Some(1),
            },
            YoutubeQuality {
                label: "1080p · 1920×1080".into(),
                url: video_path.clone(),
                size: Some(1),
            },
        ],
    };

    // Probe event (generation 0 = the freshly created view) opens the chooser.
    ui_tx
        .unbounded_send(UiEvent::YoutubeProbed(0, Ok(probe)))
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut picker_open = false;
    while std::time::Instant::now() < deadline {
        ctx.run_until_parked();
        picker_open = ctx
            .update_window(handle.into(), |view, _, cx| {
                view.downcast::<PlayerView>()
                    .map(|e| {
                        let v = e.read(cx);
                        v.overlay == Some(Overlay::QualityPicker)
                            && v.submenu_rows(Submenu::Quality).len() == 2
                            && v.submenu_rows(Submenu::Quality)[0].1
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if picker_open {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(picker_open, "probe event must open the quality chooser");

    // Capture the chooser, then pick the second (1080p) entry.
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("quality picker must render");
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/ui-headless-quality.png");
    ctx.capture_screenshot(handle.into())
        .expect("failed to capture screenshot")
        .save(&out)
        .expect("failed to save screenshot");

    ctx.update_window(handle.into(), |view, _, cx| {
        if let Ok(e) = view.downcast::<PlayerView>() {
            e.update(cx, |v, cx| v.choose_youtube_quality(1, cx));
        }
    })
    .expect("choose quality");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut started = false;
    while std::time::Instant::now() < deadline {
        ctx.run_until_parked();
        std::thread::sleep(Duration::from_millis(25));
        started = ctx
            .update_window(handle.into(), |view, _, cx| {
                view.downcast::<PlayerView>()
                    .map(|e| {
                        let v = e.read(cx);
                        v.overlay.is_none()
                            && v.youtube_quality_choice == 1
                            && v.media_label.as_deref() == Some("Vídeo de prueba")
                            && v.frame.is_some()
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if started {
            break;
        }
    }
    assert!(started, "choosing a quality must start playback");

    // Context menu → "Calidad de YouTube" (index 5) opens a flyout submenu
    // next to the menu (the menu itself stays open).
    let flyout = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                v.open_menu(None, cx);
                v.activate_menu_item(5, cx);
                v.overlay == Some(Overlay::Menu) && v.submenu == Some(Submenu::Quality)
            })
        })
        .expect("open quality submenu");
    assert!(flyout, "quality entry must open the flyout submenu");
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("menu + flyout must render");
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/ui-headless-quality-submenu.png");
    ctx.capture_screenshot(handle.into())
        .expect("failed to capture screenshot")
        .save(&out)
        .expect("failed to save screenshot");

    // Pick the 4K entry from the flyout: closes everything and reloads.
    let picked = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                v.activate_submenu_item(Submenu::Quality, 0, cx);
                v.overlay.is_none()
                    && v.submenu.is_none()
                    && v.youtube_quality_choice == 0
            })
        })
        .expect("pick quality");
    assert!(picked, "submenu selection must apply and close the menu");

    // Wait for the loaded fixture's audio track so the quick audio menu has
    // something to list.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut has_audio = false;
    while std::time::Instant::now() < deadline {
        ctx.run_until_parked();
        has_audio = player.state().tracks_of(mpv_engine::TrackKind::Audio).count() >= 1;
        if has_audio {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(has_audio, "fixture audio track not found");

    let quick = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                v.open_quick_submenu(Submenu::AudioTracks, cx);
                let rows = v.submenu_rows(Submenu::AudioTracks);
                v.overlay == Some(Overlay::Submenu(Submenu::AudioTracks))
                    && rows.len() >= 2
                    && rows[0].0 == "Sin audio"
                    && rows[1].1
            })
        })
        .expect("open quick audio menu");
    assert!(quick, "audio quick submenu must list tracks");
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("quick submenu must render");
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/ui-headless-audio-submenu.png");
    ctx.capture_screenshot(handle.into())
        .expect("failed to capture screenshot")
        .save(&out)
        .expect("failed to save screenshot");

    // Choose "Ninguno": closes the popup and confirms with a toast.
    let muted = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                v.activate_submenu_item(Submenu::AudioTracks, 0, cx);
                let toast = v.toast.as_ref().map(|(m, _)| m.clone()).unwrap_or_default();
                v.overlay.is_none() && toast.contains("Audio: Sin audio")
            })
        })
        .expect("pick track");
    assert!(muted, "selecting a track must close the popup with a toast");
}

/// Picture-in-picture: toggling opens a second window that receives the
/// video frames; toggling again closes it. The engine render size is handed
/// to the PiP window while it is active and restored afterwards.
#[test]
fn pip_window_opens_receives_frames_and_closes() {
    let video = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/test-media/vivid.mp4");
    if !video.exists() {
        eprintln!("skipping: fixture {} missing", video.display());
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
    let player_ui = player.clone();
    let view_tx = ui_tx.clone();
    let handle = ctx
        .open_window(size(px(960.0), px(540.0)), move |window, cx| {
            cx.new(|cx| {
                PlayerView::new(
                    player_ui.clone(),
                    view_tx.clone(),
                    ui_rx,
                    Some(path.clone()),
                    window,
                    cx,
                )
            })
        })
        .expect("failed to open headless window");

    // Wait for the first frame.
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
    assert!(has_frame, "no frame before opening PiP");

    // Open PiP.
    ctx.update_window(handle.into(), |view, _, cx| {
        if let Ok(e) = view.downcast::<PlayerView>() {
            e.update(cx, |v, cx| v.toggle_pip(cx));
        }
    })
    .expect("toggle pip");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut pip_handle = None;
    while std::time::Instant::now() < deadline && pip_handle.is_none() {
        ctx.run_until_parked();
        std::thread::sleep(Duration::from_millis(20));
        pip_handle = ctx
            .update_window(handle.into(), |view, _, cx| {
                view.downcast::<PlayerView>()
                    .ok()
                    .and_then(|e| e.read(cx).pip.as_ref().map(|p| p.handle.into()))
            })
            .ok()
            .flatten();
    }
    let pip_handle: gpui::AnyWindowHandle = pip_handle.expect("PiP window did not open");

    // The PiP view received the current frame and renders off-screen.
    let pip_frame_ok = ctx
        .update_window(pip_handle, |view, window, cx| {
            let frame_present = view
                .downcast::<crate::pip::PipView>()
                .map(|e| e.read(cx).frame_present())
                .unwrap_or(false);
            let _ = (window, cx);
            frame_present
        })
        .unwrap_or(false);
    assert!(pip_frame_ok, "PiP view must receive the video frame");

    // The big player is hidden while PiP is active: the main video area is
    // just the black placeholder (the video lives in the PiP window now).
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("main window must redraw while PiP is active");
    ctx.update_window(pip_handle, |_, _, _| {})
        .expect("PiP window must draw");
    let main_img = ctx
        .capture_screenshot(handle.into())
        .expect("main screenshot");
    let sample = main_img.get_pixel(960, 300);
    assert!(
        sample[0] < 40 && sample[1] < 40 && sample[2] < 40,
        "the main video area must be hidden during PiP, got {sample:?}"
    );
    let main_out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/ui-headless-pip-main.png");
    main_img.save(&main_out).expect("save main PiP screenshot");
    let img = ctx
        .capture_screenshot(pip_handle)
        .expect("PiP screenshot");
    assert!(
        img.width() > 0 && img.height() > 0,
        "PiP screenshot empty: {}x{}",
        img.width(),
        img.height()
    );
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/ui-headless-pip.png");
    img.save(&out).expect("save PiP screenshot");

    // Frames keep flowing into the PiP view after the main window yields the
    // render size to it.
    std::thread::sleep(Duration::from_millis(300));
    ctx.run_until_parked();
    ctx.update_window(pip_handle, |_, _, _| {})
        .expect("PiP redraw failed");

    // Toggle again on the main window: PiP state is cleared.
    ctx.update_window(handle.into(), |view, _, cx| {
        if let Ok(e) = view.downcast::<PlayerView>() {
            e.update(cx, |v, cx| v.toggle_pip(cx));
        }
    })
    .expect("close pip");
    let closed = ctx
        .update_window(handle.into(), |view, _, cx| {
            view.downcast::<PlayerView>()
                .map(|e| e.read(cx).pip.is_none())
                .unwrap_or(false)
        })
        .unwrap_or(false);
    assert!(closed, "toggling PiP off must clear the PiP state");
}

/// Changing YouTube quality while playing must not restart the video: the
/// new stream is loaded and the previous position is restored automatically
/// (no resume dialog).
#[test]
fn quality_switch_keeps_playback_position() {
    use crate::app::LoadedSource;
    use crate::youtube::{YoutubeProbe, YoutubeQuality};

    let media_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/test-media");
    let video = media_dir.join("vivid.mp4");
    let video2 = media_dir.join("vivid-quality2.mp4");
    if !video.exists() {
        eprintln!("skipping: fixture {} missing", video.display());
        return;
    }
    if !video2.exists() {
        let _ = std::fs::copy(&video, &video2);
    }
    let v1 = std::fs::canonicalize(&video)
        .unwrap_or_else(|_| video.clone())
        .to_string_lossy()
        .into_owned();
    let v2 = std::fs::canonicalize(&video2)
        .unwrap_or_else(|_| video2.clone())
        .to_string_lossy()
        .into_owned();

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
        .open_window(size(px(960.0), px(540.0)), move |window, cx| {
            cx.new(|cx| PlayerView::new(player_ui.clone(), view_tx.clone(), ui_rx, None, window, cx))
        })
        .expect("failed to open headless window");

    let yt_url = "https://www.youtube.com/watch?v=abcdefghijk".to_string();
    let probe = YoutubeProbe {
        title: Some("Vídeo calidad".into()),
        duration: Some(60.0),
        audio_url: None,
        audio_size: None,
        qualities: vec![
            YoutubeQuality { label: "4K".into(), url: v1.clone(), size: None },
            YoutubeQuality { label: "720p".into(), url: v2.clone(), size: None },
        ],
    };
    ctx.update_window(handle.into(), |view, _, cx| {
        if let Ok(e) = view.downcast::<PlayerView>() {
            e.update(cx, |v, cx| {
                v.source = Some(LoadedSource::Youtube(yt_url));
                v.youtube_probe = Some(probe);
                v.choose_youtube_quality(0, cx);
            });
        }
    })
    .expect("start quality 0");

    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut started = false;
    while std::time::Instant::now() < deadline {
        ctx.run_until_parked();
        std::thread::sleep(Duration::from_millis(25));
        started = ctx
            .update_window(handle.into(), |view, _, cx| {
                view.downcast::<PlayerView>()
                    .map(|e| {
                        let v = e.read(cx);
                        v.state.file_loaded
                            && v.state.time_pos.unwrap_or(0.0) > 3.0
                            && v.state.path.as_deref().is_some_and(|p| p == v1)
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if started {
            break;
        }
    }
    assert!(started, "quality 0 did not start playing");

    let before = ctx
        .update_window(handle.into(), |view, _, cx| {
            view.downcast::<PlayerView>()
                .ok()
                .and_then(|e| e.read(cx).state.time_pos)
        })
        .ok()
        .flatten()
        .unwrap_or(0.0);

    // Switch quality while playing: reload and continue near `before`.
    ctx.update_window(handle.into(), |view, _, cx| {
        if let Ok(e) = view.downcast::<PlayerView>() {
            e.update(cx, |v, cx| v.choose_youtube_quality(1, cx));
        }
    })
    .expect("switch quality");

    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut resumed = false;
    let mut last_pos = -1.0;
    while std::time::Instant::now() < deadline {
        ctx.run_until_parked();
        std::thread::sleep(Duration::from_millis(25));
        let snap = ctx
            .update_window(handle.into(), |view, _, cx| {
                view.downcast::<PlayerView>()
                    .map(|e| {
                        let v = e.read(cx);
                        (
                            v.state.path.clone(),
                            v.state.file_loaded,
                            v.state.time_pos,
                            v.overlay.is_some(),
                            v.pending_resume.is_some(),
                        )
                    })
                    .unwrap_or((None, false, None, false, false))
            })
            .unwrap_or((None, false, None, false, false));
        last_pos = snap.2.unwrap_or(-1.0);
        if snap.0.as_deref() == Some(v2.as_str())
            && snap.1
            && !snap.3
            && !snap.4
            && snap.2.unwrap_or(0.0) >= before - 1.5
        {
            resumed = true;
            break;
        }
    }
    assert!(
        resumed,
        "quality switch restarted playback instead of continuing \
         (before={before:.2}s, last={last_pos:.2}s)"
    );
}

/// A saved position triggers the "continue / start over" dialog: continue
/// seeks back to the saved point; start over plays from the beginning and
/// forgets the saved position.
#[test]
fn resume_dialog_continue_or_restart() {
    use crate::app::Overlay;
    use crate::positions;

    let video = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/test-media/vivid.mp4");
    if !video.exists() {
        eprintln!("skipping: fixture {} missing", video.display());
        return;
    }
    let vpath = video.to_string_lossy().into_owned();
    let key = positions::position_key(&vpath).expect("position key");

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
        .open_window(size(px(960.0), px(540.0)), move |window, cx| {
            cx.new(|cx| PlayerView::new(player_ui.clone(), view_tx.clone(), ui_rx, None, window, cx))
        })
        .expect("failed to open headless window");

    // Seed a saved position and open the video.
    ctx.update_window(handle.into(), |view, _, cx| {
        if let Ok(e) = view.downcast::<PlayerView>() {
            e.update(cx, |v, cx| {
                v.positions.set(&key, 25.0);
                v.begin_load(&vpath);
                cx.notify();
            });
        }
    })
    .expect("load");

    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut prompted = false;
    while std::time::Instant::now() < deadline {
        ctx.run_until_parked();
        std::thread::sleep(Duration::from_millis(25));
        prompted = ctx
            .update_window(handle.into(), |view, _, cx| {
                view.downcast::<PlayerView>()
                    .map(|e| {
                        let v = e.read(cx);
                        v.overlay == Some(Overlay::Resume)
                            && v.resume_position.is_some()
                            && v.state.paused
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if prompted {
            break;
        }
    }
    assert!(prompted, "saved position must show the resume dialog");
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("resume dialog must render");
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/ui-headless-resume.png");
    ctx.capture_screenshot(handle.into())
        .expect("screenshot")
        .save(&out)
        .expect("save");

    // Continue: playback seeks to ~25 s.
    ctx.update_window(handle.into(), |view, _, cx| {
        if let Ok(e) = view.downcast::<PlayerView>() {
            e.update(cx, |v, cx| v.choose_resume(0, cx));
        }
    })
    .expect("choose continue");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut continued = false;
    while std::time::Instant::now() < deadline {
        ctx.run_until_parked();
        std::thread::sleep(Duration::from_millis(25));
        continued = ctx
            .update_window(handle.into(), |view, _, cx| {
                view.downcast::<PlayerView>()
                    .map(|e| {
                        let v = e.read(cx);
                        v.overlay.is_none() && v.state.time_pos.unwrap_or(0.0) >= 23.0
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if continued {
            break;
        }
    }
    assert!(continued, "continue must seek to the saved position");

    // Re-open with a saved position again, then choose "start over".
    ctx.update_window(handle.into(), |view, _, cx| {
        if let Ok(e) = view.downcast::<PlayerView>() {
            e.update(cx, |v, cx| {
                v.positions.set(&key, 25.0);
                v.begin_load(&vpath);
                cx.notify();
            });
        }
    })
    .expect("load again");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut prompted2 = false;
    while std::time::Instant::now() < deadline {
        ctx.run_until_parked();
        std::thread::sleep(Duration::from_millis(25));
        prompted2 = ctx
            .update_window(handle.into(), |view, _, cx| {
                view.downcast::<PlayerView>()
                    .map(|e| e.read(cx).overlay == Some(Overlay::Resume))
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if prompted2 {
            break;
        }
    }
    assert!(prompted2, "second load must prompt again");
    ctx.update_window(handle.into(), |view, _, cx| {
        if let Ok(e) = view.downcast::<PlayerView>() {
            e.update(cx, |v, cx| v.choose_resume(1, cx));
        }
    })
    .expect("choose restart");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut restarted = false;
    while std::time::Instant::now() < deadline {
        ctx.run_until_parked();
        std::thread::sleep(Duration::from_millis(25));
        restarted = ctx
            .update_window(handle.into(), |view, _, cx| {
                view.downcast::<PlayerView>()
                    .map(|e| {
                        let v = e.read(cx);
                        v.overlay.is_none()
                            && v.state.time_pos.unwrap_or(99.0) < 8.0
                            && v.positions.get(&key).is_none()
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if restarted {
            break;
        }
    }
    assert!(
        restarted,
        "start over must play from the beginning and forget the saved position"
    );
}

/// Shortcuts live in a dedicated dialog: it lists every action with its
/// key, clicking/Enter on a row captures a new combination (swapping
/// conflicts), reset restores defaults, Esc cancels capture or closes it.
#[test]
fn shortcuts_dialog_rebinds_and_resets() {
    use crate::app::Overlay;
    use crate::shortcuts;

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
        .open_window(size(px(960.0), px(540.0)), move |window, cx| {
            cx.new(|cx| PlayerView::new(player_ui.clone(), view_tx.clone(), ui_rx, None, window, cx))
        })
        .expect("failed to open headless window");

    let send_key = |ctx: &mut HeadlessAppContext, raw: &'static str| {
        let ks = gpui::Keystroke::parse(raw).expect("keystroke");
        ctx.update_window(handle.into(), |_, window, cx| {
            window.dispatch_event(
                gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
                    keystroke: ks,
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
        })
        .expect("dispatch key");
    };

    // Menu item "Atajos de teclado" opens the dialog (not a submenu).
    let opened = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                v.open_menu(None, cx);
                v.activate_menu_item(8, cx);
                v.overlay == Some(Overlay::Shortcuts)
                    && v.submenu.is_none()
                    && v.capture_shortcut.is_none()
                    && v.submenu_selected == 0
            })
        })
        .expect("open shortcuts dialog");
    assert!(opened, "shortcuts must open in a dedicated dialog");
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("shortcuts dialog must render");
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/ui-headless-shortcuts.png");
    ctx.capture_screenshot(handle.into())
        .expect("screenshot")
        .save(&out)
        .expect("save");

    // Enter starts capture on row 0; Esc cancels capture keeping the dialog.
    send_key(&mut ctx, "enter");
    let capturing = ctx
        .update_window(handle.into(), |view, _, cx| {
            view.downcast::<PlayerView>()
                .map(|e| {
                    let v = e.read(cx);
                    v.overlay == Some(Overlay::Shortcuts) && v.capture_shortcut == Some(0)
                })
                .unwrap_or(false)
        })
        .unwrap_or(false);
    assert!(capturing, "Enter on a shortcut row must start capture");
    send_key(&mut ctx, "escape");
    let cancelled = ctx
        .update_window(handle.into(), |view, _, cx| {
            view.downcast::<PlayerView>()
                .map(|e| {
                    let v = e.read(cx);
                    v.overlay == Some(Overlay::Shortcuts) && v.capture_shortcut.is_none()
                })
                .unwrap_or(false)
        })
        .unwrap_or(false);
    assert!(cancelled, "Esc during capture must only cancel the capture");

    // Clicking "Silenciar" (index 5) starts capture; Ctrl+B becomes its key.
    let capturing = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                v.activate_shortcut_dialog_row(5, cx);
                v.overlay == Some(Overlay::Shortcuts) && v.capture_shortcut == Some(5)
            })
        })
        .expect("start capture");
    assert!(capturing, "clicking a row must start capture in the dialog");
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("capture state must render");
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/ui-headless-capture.png");
    ctx.capture_screenshot(handle.into())
        .expect("screenshot")
        .save(&out)
        .expect("save");
    send_key(&mut ctx, "ctrl-b");
    let rebound = ctx
        .update_window(handle.into(), |view, _, cx| {
            view.downcast::<PlayerView>()
                .map(|e| {
                    let v = e.read(cx);
                    v.capture_shortcut.is_none()
                        && v.shortcut_keys[5] == "ctrl-b"
                        && v.overlay == Some(Overlay::Shortcuts)
                })
                .unwrap_or(false)
        })
        .unwrap_or(false);
    assert!(rebound, "Ctrl+B must become the new Mute shortcut");

    // Capturing a conflicting key (space, used by TogglePlay) swaps them.
    ctx.update_window(handle.into(), |view, _, cx| {
        if let Ok(e) = view.downcast::<PlayerView>() {
            e.update(cx, |v, cx| {
                v.activate_shortcut_dialog_row(5, cx);
            });
        }
    })
    .expect("start second capture");
    send_key(&mut ctx, "space");
    let swapped = ctx
        .update_window(handle.into(), |view, _, cx| {
            view.downcast::<PlayerView>()
                .map(|e| {
                    let v = e.read(cx);
                    v.shortcut_keys[5] == "space" && v.shortcut_keys[0] == "ctrl-b"
                })
                .unwrap_or(false)
        })
        .unwrap_or(false);
    assert!(swapped, "conflicting bindings must swap actions");

    // Reset row restores the defaults and keeps the dialog open.
    let reset = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                let count = shortcuts::SHORTCUTS.len();
                v.activate_shortcut_dialog_row(count, cx);
                v.shortcut_keys == shortcuts::default_keys()
                    && v.overlay == Some(Overlay::Shortcuts)
            })
        })
        .expect("reset shortcuts");
    assert!(reset, "reset must restore default shortcuts");

    // Esc closes the dialog.
    send_key(&mut ctx, "escape");
    let closed = ctx
        .update_window(handle.into(), |view, _, cx| {
            view.downcast::<PlayerView>()
                .map(|e| e.read(cx).overlay.is_none())
                .unwrap_or(false)
        })
        .unwrap_or(false);
    assert!(closed, "Esc must close the shortcuts dialog");
}

/// M3U playlists: opening a playlist plays the first entry, EOF advances to
/// the next, the playlist submenu lists entries + actions, files can be
/// appended via the picker event, and dropping several files builds a list.
#[test]
fn playlist_m3u_and_submenu() {
    use crate::app::{Overlay, Submenu};

    let media_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/test-media");
    let first = media_dir.join("test.mp4");
    let second = media_dir.join("multi.mkv");
    let third = media_dir.join("test.mp4");
    if !first.exists() || !second.exists() {
        eprintln!("skipping: playlist fixtures missing in {}", media_dir.display());
        return;
    }
    let m3u = media_dir.join("lista-test.m3u");
    std::fs::write(
        &m3u,
        "#EXTM3U\n#EXTINF:-1,Primero\ntest.mp4\n#EXTINF:2,Segundo\nmulti.mkv\n",
    )
    .unwrap();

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
        .open_window(size(px(960.0), px(540.0)), move |window, cx| {
            cx.new(|cx| PlayerView::new(player_ui.clone(), view_tx.clone(), ui_rx, None, window, cx))
        })
        .expect("failed to open headless window");

    // Opening the .m3u file loads its entries and starts the first one.
    let loaded = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, _| {
                v.begin_load(&m3u.to_string_lossy());
                v.playlist.len() == 2
                    && v.playlist_index == Some(0)
                    && v.playlist[0].title.as_deref() == Some("Primero")
                    && v.playlist[1].title.as_deref() == Some("Segundo")
                    && v.playlist[0].source.ends_with("test.mp4")
            })
        })
        .expect("load m3u");
    assert!(loaded, "m3u must populate the playlist and play the first entry");

    // First fixture (2 s) finishes → playlist advances to the second entry.
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut advanced = false;
    while std::time::Instant::now() < deadline {
        ctx.run_until_parked();
        std::thread::sleep(Duration::from_millis(40));
        advanced = ctx
            .update_window(handle.into(), |view, _, cx| {
                view.downcast::<PlayerView>()
                    .map(|e| {
                        let v = e.read(cx);
                        v.playlist_index == Some(1)
                            && v.state
                                .path
                                .as_deref()
                                .is_some_and(|p| p.ends_with("multi.mkv"))
                            && v.state.file_loaded
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if advanced {
            break;
        }
    }
    assert!(advanced, "EOF must advance to the next playlist entry");

    // Playlist submenu: 2 entries + 3 action rows, entry 2 marked current.
    let submenu = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                v.open_menu(None, cx);
                v.activate_menu_item(6, cx); // Lista de reproducción
                let rows = v.submenu_rows(Submenu::Playlist);
                v.overlay == Some(Overlay::Menu)
                    && v.submenu == Some(Submenu::Playlist)
                    && rows.len() == 5
                    && rows[1].0.starts_with("2.") 
                    && rows[1].1
                    && rows[2].0.contains("Añadir archivo actual")
            })
        })
        .expect("open playlist submenu");
    assert!(submenu, "playlist submenu must list entries and actions");
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("playlist submenu must render");
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/ui-headless-playlist.png");
    ctx.capture_screenshot(handle.into())
        .expect("screenshot")
        .save(&out)
        .expect("save");

    // "Añadir archivo actual" appends the playing entry → 3 entries.
    let added = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                let idx = v.playlist.len();
                v.activate_submenu_item(Submenu::Playlist, idx, cx);
                v.playlist.len() == 3
            })
        })
        .expect("add current");
    assert!(added, "adding the current media must append to the playlist");

    // A file picked for the playlist arrives as UiEvent::PlaylistFilePicked.
    ui_tx
        .unbounded_send(UiEvent::PlaylistFilePicked(
            third.to_string_lossy().into_owned(),
        ))
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut appended = false;
    while std::time::Instant::now() < deadline {
        ctx.run_until_parked();
        appended = ctx
            .update_window(handle.into(), |view, _, cx| {
                view.downcast::<PlayerView>()
                    .map(|e| e.read(cx).playlist.len() == 4)
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if appended {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(appended, "PlaylistFilePicked must append to the playlist");

    // "Vaciar lista" clears the entries.
    let cleared = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                let idx = v.playlist.len() + 2;
                v.activate_submenu_item(Submenu::Playlist, idx, cx);
                v.playlist.is_empty() && v.playlist_index.is_none()
            })
        })
        .expect("clear playlist");
    assert!(cleared, "Vaciar lista must clear the playlist");

    // Dropping several files builds a playlist and plays the first one.
    {
        use gpui::{ExternalPaths, FileDropEvent, InputEvent as _, point};
        let paths = ExternalPaths(
            [first.clone(), second.clone()].into_iter().collect(),
        );
        let position = point(px(480.0), px(270.0));
        ctx.update_window(handle.into(), |_, window, cx| {
            window.dispatch_event(
                FileDropEvent::Entered { position, paths: paths.clone() }.to_platform_input(),
                cx,
            );
        })
        .expect("Entered");
        ctx.update_window(handle.into(), |_, window, cx| {
            window.dispatch_event(FileDropEvent::Submit { position }.to_platform_input(), cx);
        })
        .expect("Submit");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut dropped = false;
        while std::time::Instant::now() < deadline {
            ctx.run_until_parked();
            std::thread::sleep(Duration::from_millis(25));
            dropped = ctx
                .update_window(handle.into(), |view, _, cx| {
                    view.downcast::<PlayerView>()
                        .map(|e| {
                            let v = e.read(cx);
                            v.playlist.len() == 2
                                && v.playlist_index == Some(0)
                                && v.state
                                    .path
                                    .as_deref()
                                    .is_some_and(|p| p.ends_with("test.mp4"))
                        })
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            if dropped {
                break;
            }
        }
        assert!(dropped, "multi-file drop must build a playlist and play the first");
    }
}

/// About dialog renders app name, version, credits and repository.
#[test]
fn about_dialog_shows_app_info() {
    use crate::app::Overlay;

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
        .open_window(size(px(960.0), px(540.0)), move |window, cx| {
            cx.new(|cx| PlayerView::new(player_ui.clone(), view_tx.clone(), ui_rx, None, window, cx))
        })
        .expect("failed to open headless window");

    let opened = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                v.open_menu(None, cx);
                v.activate_menu_item(11, cx); // Información de PlayIt
                v.overlay == Some(Overlay::About)
            })
        })
        .expect("open about");
    assert!(opened, "menu item must open the About dialog");
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("about must render");
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/ui-headless-about.png");
    ctx.capture_screenshot(handle.into())
        .expect("screenshot")
        .save(&out)
        .expect("save");
}

/// Context-menu submenus open and switch on mouse hover (no click needed):
/// hovering an item with a submenu shows it, hovering another submenu item
/// switches, and hovering an item without one closes the flyout.
#[test]
fn menu_hover_switches_submenus() {
    use crate::app::{Overlay, Submenu};
    use crate::youtube::{YoutubeProbe, YoutubeQuality};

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
        .open_window(size(px(960.0), px(540.0)), move |window, cx| {
            cx.new(|cx| PlayerView::new(player_ui.clone(), view_tx.clone(), ui_rx, None, window, cx))
        })
        .expect("failed to open headless window");

    let ok = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                // Audio/Subtítulos submenus are always in the menu even with
                // no tracks (only their quick icons are conditional).
                v.open_menu(None, cx);
                let bare = v.visible_menu_items();
                if !bare.contains(&2) || !bare.contains(&3) || bare.len() != 13 {
                    return false;
                }
                v.hover_menu_item(2, cx);
                if v.submenu != Some(Submenu::AudioTracks) || v.menu_selected != 2 {
                    return false;
                }
                // Add audio + subtitle tracks (as mpv reports them).
                let track = |kind, id: i64| mpv_engine::Track {
                    id,
                    kind,
                    index: 0,
                    title: None,
                    lang: None,
                    codec: None,
                    external: false,
                    default: true,
                    forced: false,
                    width: None,
                    height: None,
                };
                v.state.tracks = vec![
                    track(mpv_engine::TrackKind::Audio, 1),
                    track(mpv_engine::TrackKind::Subtitle, 2),
                ];
                let with_tracks = v.visible_menu_items();
                if !with_tracks.contains(&2) || !with_tracks.contains(&3) {
                    return false;
                }
                // Hover Audio → submenu appears, no click.
                v.hover_menu_item(2, cx);
                if !(v.overlay == Some(Overlay::Menu)
                    && v.submenu == Some(Submenu::AudioTracks)
                    && v.menu_selected == 2)
                {
                    return false;
                }
                // Selecting a row inside the submenu, then re-hovering the
                // same parent row must not reset the submenu selection.
                v.submenu_selected = 1;
                v.hover_menu_item(2, cx);
                if v.submenu_selected != 1 {
                    return false;
                }
                // Hover Subtítulos → switches submenu.
                v.hover_menu_item(3, cx);
                if v.submenu != Some(Submenu::Subtitles) {
                    return false;
                }
                // Hover an item without submenu → flyout closes.
                v.hover_menu_item(9, cx);
                if v.submenu.is_some() || v.menu_selected != 9 {
                    return false;
                }
                // Aspecto, Playlist and Zoom switch on hover too; Zoom rows
                // carry no shortcut text.
                for (idx, kind) in [
                    (4, Submenu::Aspect),
                    (6, Submenu::Playlist),
                    (7, Submenu::Zoom),
                ] {
                    v.hover_menu_item(idx, cx);
                    if v.submenu != Some(kind) {
                        return false;
                    }
                }
                if v.submenu_rows(Submenu::Zoom)
                    .iter()
                    .any(|(label, _)| label.contains("Alt") || label.contains('+') && label.contains(" · "))
                {
                    return false;
                }
                // "Atajos de teclado" is not a submenu: it opens a dialog on
                // click and hovering it closes any open flyout.
                v.hover_menu_item(8, cx);
                if v.submenu.is_some() || v.menu_selected != 8 {
                    return false;
                }
                // Calidad de YouTube needs a probe; without one it shows no
                // submenu.
                v.hover_menu_item(5, cx);
                if v.submenu.is_some() {
                    return false;
                }
                v.youtube_probe = Some(YoutubeProbe {
                    title: Some("Vídeo".into()),
                    duration: None,
                    audio_url: None,
                    audio_size: None,
                    qualities: vec![YoutubeQuality {
                        label: "720p".into(),
                        url: "/tmp/x".into(),
                        size: None,
                    }],
                });
                v.hover_menu_item(5, cx);
                v.submenu == Some(Submenu::Quality) && v.menu_selected == 5
            })
        })
        .expect("hover test");
    assert!(ok, "hovering menu items must open/switch/close submenus");
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("hovered submenu must render");
}

/// A fetched remote playlist event imports the entries and starts playing
/// the first one (and stale generations are ignored).
#[test]
fn remote_playlist_event_imports_and_plays_first() {
    use crate::playlist::PlaylistEntry;

    let media_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/test-media");
    let first = media_dir.join("test.mp4");
    let second = media_dir.join("multi.mkv");
    if !first.exists() || !second.exists() {
        eprintln!("skipping: playlist fixtures missing");
        return;
    }
    let first_s = first.to_string_lossy().into_owned();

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
        .open_window(size(px(960.0), px(540.0)), move |window, cx| {
            cx.new(|cx| PlayerView::new(player_ui.clone(), view_tx.clone(), ui_rx, None, window, cx))
        })
        .expect("failed to open headless window");

    let entries = vec![
        PlaylistEntry::new(first_s.clone(), Some("Primero".into())),
        PlaylistEntry::new(second.to_string_lossy().into_owned(), Some("Segundo".into())),
    ];
    let entries_for_event = entries.clone();
    ui_tx
        .unbounded_send(UiEvent::PlaylistFetched(
            0,
            "http://example.invalid/list.m3u".into(),
            Ok(Some(entries_for_event)),
        ))
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut imported = false;
    while std::time::Instant::now() < deadline {
        ctx.run_until_parked();
        std::thread::sleep(Duration::from_millis(25));
        imported = ctx
            .update_window(handle.into(), |view, _, cx| {
                view.downcast::<PlayerView>()
                    .map(|e| {
                        let v = e.read(cx);
                        v.playlist.len() == 2
                            && v.playlist_index == Some(0)
                            && v.playlist[0].title.as_deref() == Some("Primero")
                            && v.state.path.as_deref().is_some_and(|p| p.ends_with("test.mp4"))
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if imported {
            break;
        }
    }
    assert!(
        imported,
        "PlaylistFetched must import the entries and start the first one"
    );
    let _ = entries;
}

/// Long playlists (e.g. IPTV M3U lists) show a sliding window of entries in
/// the playlist submenu around the highlighted row, with indicators, while
/// the entries keep their real indices for selection.
#[test]
fn large_playlist_submenu_scrolls_window() {
    use crate::app::{Overlay, Submenu};
    use crate::playlist::PlaylistEntry;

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
        .open_window(size(px(960.0), px(540.0)), move |window, cx| {
            cx.new(|cx| PlayerView::new(player_ui.clone(), view_tx.clone(), ui_rx, None, window, cx))
        })
        .expect("failed to open headless window");

    let prepared = ctx
        .update_window(handle.into(), |view, _, cx| {
            let Ok(e) = view.downcast::<PlayerView>() else {
                return false;
            };
            e.update(cx, |v, cx| {
                v.playlist = (0..50)
                    .map(|i| {
                        PlaylistEntry::new(
                            format!("http://iptv.local/canal-{i}.m3u8"),
                            Some(format!("Canal {i}")),
                        )
                    })
                    .collect();
                v.playlist_index = Some(0);
                v.open_menu(None, cx);
                v.hover_menu_item(6, cx); // Lista de reproducción
                v.overlay == Some(Overlay::Menu)
                    && v.submenu == Some(Submenu::Playlist)
                    && v.playlist_window() == (0, 8)
            })
        })
        .expect("prepare playlist submenu");
    assert!(prepared, "hover must open the playlist submenu at the top window");

    // Move the selection down 20 rows with the keyboard; the window follows.
    let down = gpui::Keystroke::parse("down").expect("keystroke");
    ctx.update_window(handle.into(), |_, window, cx| {
        for _ in 0..20 {
            window.dispatch_event(
                gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
                    keystroke: down.clone(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
        }
    })
    .expect("dispatch down");
    let scrolled = ctx
        .update_window(handle.into(), |view, _, cx| {
            view.downcast::<PlayerView>()
                .map(|e| {
                    let v = e.read(cx);
                    v.submenu_selected == 20 && v.playlist_window() == (16, 24)
                })
                .unwrap_or(false)
        })
        .unwrap_or(false);
    assert!(scrolled, "playlist window must follow the highlighted entry");
    ctx.update_window(handle.into(), |_, _, _| {})
        .expect("large playlist submenu must render");
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/ui-headless-playlist-large.png");
    ctx.capture_screenshot(handle.into())
        .expect("screenshot")
        .save(&out)
        .expect("save");

    // Moving into the action rows keeps the window at the tail entries.
    ctx.update_window(handle.into(), |_, window, cx| {
        for _ in 0..40 {
            window.dispatch_event(
                gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
                    keystroke: down.clone(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
        }
    })
    .expect("dispatch more down");
    let tail = ctx
        .update_window(handle.into(), |view, _, cx| {
            view.downcast::<PlayerView>()
                .map(|e| {
                    let v = e.read(cx);
                    v.submenu_selected == 52 && v.playlist_window() == (42, 50)
                })
                .unwrap_or(false)
        })
        .unwrap_or(false);
    assert!(tail, "action rows keep the last entries visible");
}
