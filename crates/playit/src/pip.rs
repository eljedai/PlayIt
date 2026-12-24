//! Picture-in-picture mini window.
//!
//! While PiP is active the video is shown only in a small always-on-top
//! window (the big player is hidden behind a placeholder) and the engine
//! renders at the PiP window's resolution:
//!
//! * **Wayland**: a `wlr-layer-shell` surface anchored to the bottom-right
//!   corner on the overlay layer (supported by KWin, Sway, Hyprland, …).
//!   If the compositor has no layer-shell, opening falls back to a popup
//!   window.
//! * **X11**: an override-redirect `PopUp` window positioned at the primary
//!   display's bottom-right corner.
//!
//! In the PiP window a single left click toggles play/pause; double click or
//! right click closes it and restores the main window's render size.

use std::sync::Arc;

use gpui::prelude::*;
use gpui::*;
use mpv_engine::Player;

use crate::app::PlayerView;

/// Active PiP window: its view (to push frames) and window handle (to close).
pub(crate) struct PiPState {
    pub(crate) view: Entity<PipView>,
    pub(crate) handle: WindowHandle<PipView>,
}

pub(crate) struct PipView {
    player: Arc<Player>,
    frame: Option<Arc<RenderImage>>,
    main: WeakEntity<PlayerView>,
    render_size: (u32, u32),
}

impl PipView {
    pub(crate) fn new(
        player: Arc<Player>,
        frame: Option<Arc<RenderImage>>,
        main: WeakEntity<PlayerView>,
    ) -> Self {
        Self {
            player,
            frame,
            main,
            render_size: (0, 0),
        }
    }

    pub(crate) fn set_frame(&mut self, frame: Option<Arc<RenderImage>>) {
        self.frame = frame;
    }

    /// Whether a video frame has been pushed to the mini window.
    #[cfg(test)]
    pub(crate) fn frame_present(&self) -> bool {
        self.frame.is_some()
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(main) = self.main.upgrade() {
            let _ = main.update(cx, |view, cx| view.pip_closed(cx));
        }
        window.remove_window();
    }
}

impl Render for PipView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // While PiP is active the engine renders at this window's physical
        // pixel size; the main window shows the same frames.
        let scale = window.scale_factor().max(0.01);
        let viewport = window.viewport_size();
        let w = (f32::from(viewport.width) * scale).round().max(1.0) as u32;
        let h = (f32::from(viewport.height) * scale).round().max(1.0) as u32;
        if (w, h) != self.render_size {
            self.render_size = (w, h);
            self.player.set_render_size(w, h);
        }

        let content = match &self.frame {
            Some(image) => img(image.clone())
                .object_fit(ObjectFit::Contain)
                .size_full()
                .into_any_element(),
            None => div().size_full().bg(black()).into_any_element(),
        };

        div()
            .size_full()
            .bg(black())
            .relative()
            .cursor_pointer()
            .child(content)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    if ev.click_count >= 2 {
                        this.close(window, cx);
                    } else {
                        this.player.play_pause();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _ev, window, cx| this.close(window, cx)),
            )
    }
}

/// Logical size of the PiP window: fixed height, adapted to the current
/// video's display aspect ratio (rotation taken into account), clamped.
pub(crate) fn pip_size(state: &mpv_engine::State) -> Size<Pixels> {
    let (w, h) = if state.video_rotate.rem_euclid(180) == 90 {
        (state.video_height, state.video_width)
    } else {
        (state.video_width, state.video_height)
    };
    if w == 0 || h == 0 {
        return size(px(480.0), px(270.0));
    }
    let aspect = w as f32 / h as f32;
    let height = 270.0f32;
    let width = (height * aspect).clamp(180.0, 640.0).round();
    let height = if width >= 640.0 {
        (640.0 / aspect).round()
    } else {
        height
    };
    size(px(width), px(height))
}

/// Whether the app is running on a Wayland session (so layer-shell can be
/// attempted for the PiP window).
pub(crate) fn wayland_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

/// Window options for the PiP window. `use_layer_shell` selects the Wayland
/// layer-shell surface; otherwise an override-redirect popup positioned at
/// the bottom-right of `display`.
pub(crate) fn pip_window_options(
    use_layer_shell: bool,
    size: Size<Pixels>,
    display: Option<Bounds<Pixels>>,
) -> WindowOptions {
    let bounds = if use_layer_shell {
        Bounds {
            origin: point(px(0.0), px(0.0)),
            size,
        }
    } else if let Some(d) = display {
        let margin = 24.0f32;
        let w = f32::from(size.width);
        let h = f32::from(size.height);
        let x = (f32::from(d.origin.x) + f32::from(d.size.width) - w - margin)
            .max(f32::from(d.origin.x));
        let y = (f32::from(d.origin.y) + f32::from(d.size.height) - h - margin - 48.0)
            .max(f32::from(d.origin.y));
        Bounds {
            origin: point(px(x), px(y)),
            size,
        }
    } else {
        Bounds {
            origin: point(px(48.0), px(48.0)),
            size,
        }
    };

    let kind = if use_layer_shell {
        WindowKind::LayerShell(gpui::layer_shell::LayerShellOptions {
            namespace: "playit-pip".to_string(),
            layer: gpui::layer_shell::Layer::Overlay,
            anchor: gpui::layer_shell::Anchor::BOTTOM | gpui::layer_shell::Anchor::RIGHT,
            margin: Some((px(0.0), px(16.0), px(16.0), px(0.0))),
            keyboard_interactivity: gpui::layer_shell::KeyboardInteractivity::None,
            exclusive_zone: None,
            exclusive_edge: None,
        })
    } else {
        WindowKind::PopUp
    };

    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        focus: false,
        show: true,
        kind,
        is_resizable: false,
        is_minimizable: false,
        ..Default::default()
    }
}
