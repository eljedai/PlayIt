//! The bottom control bar: seek bar plus a translucent row with the transport
//! buttons centered (−10 s / play-pause / +10 s), the time on the left and
//! volume + context menu on the right.

use gpui::prelude::*;
use gpui::*;

use crate::app::PlayerView;

// Layout constants of the right-hand cluster, from the right edge inwards:
// [pad][menu button][gap][volume slider][gap][mute button][pad]. They fix the
// slider's window-space x origin so drags can be mapped to a fraction.
const BAR_PAD: f32 = 16.0;
const SIDE_BTN: f32 = 36.0;
const VOL_W: f32 = 120.0;
const CLUSTER_GAP: f32 = 12.0;
/// Window-space x of the volume slider's left edge, as a distance from the
/// right edge of the window.
const VOL_RIGHT_OFFSET: f32 = BAR_PAD + SIDE_BTN + CLUSTER_GAP + VOL_W;

impl PlayerView {
    pub(crate) fn render_controls(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .flex()
            .flex_col()
            .child(self.render_seek_bar(cx))
            .child(self.render_control_row(cx))
            .into_any_element()
    }

    /// Full-width seek bar. The interactive hit area is taller than the visual
    /// track so dragging is comfortable; the fraction is derived from the
    /// pointer's x position over the window width (the bar spans edge to edge).
    fn render_seek_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let duration = self.state.duration.unwrap_or(0.0);
        let pos = self.state.time_pos.unwrap_or(0.0);
        let frac = if duration > 0.0 {
            (pos / duration).clamp(0.0, 1.0)
        } else {
            0.0
        };

        div()
            .id("seekbar")
            .w_full()
            .h(px(16.0))
            .flex()
            .items_center()
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    this.seeking = true;
                    let width = f32::from(window.bounds().size.width);
                    this.seek_to(ev.position.x, width, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if this.seeking {
                    let width = f32::from(window.bounds().size.width);
                    this.seek_to(ev.position.x, width, cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _ev, _window, cx| {
                this.seeking = false;
                cx.notify();
            }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _ev, _window, cx| {
                this.seeking = false;
                cx.notify();
            }))
            .child(
                div()
                    .w_full()
                    .h(px(5.0))
                    .bg(white().opacity(0.25))
                    .relative()
                    .rounded(px(2.5))
                    .overflow_hidden()
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(relative(frac as f32))
                            .bg(rgb(0x3b82f6))
                            .rounded(px(2.5)),
                    )
                    .child(
                        // Thumb
                        div()
                            .absolute()
                            .top(px(-3.5))
                            .left(relative(frac as f32))
                            .size(px(12.0))
                            .rounded_full()
                            .bg(white())
                            .shadow_sm(),
                    ),
            )
            .into_any_element()
    }

    fn seek_to(&self, x: Pixels, width: f32, cx: &mut Context<Self>) {
        if width <= 0.0 {
            return;
        }
        let frac = (f32::from(x) / width).clamp(0.0, 1.0);
        if let Some(dur) = self.state.duration {
            if dur > 0.0 {
                self.player.seek_absolute(frac as f64 * dur);
            }
        }
        cx.notify();
    }

    /// The translucent control row: time (left), three circular transport
    /// buttons (center), volume slider + context menu (right).
    fn render_control_row(&self, cx: &mut Context<Self>) -> Div {
        let paused = self.state.paused;
        let muted = self.state.mute;
        let volume = self.state.volume;
        let speed = self.state.speed;

        div()
            .w_full()
            .h(px(64.0))
            .flex()
            .items_center()
            .bg(black().opacity(0.45))
            .border_t_1()
            .border_color(white().opacity(0.08))
            // Left: elapsed / total time (+ speed badge when ≠ 1x).
            .child(
                div()
                    .flex_1()
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(white().opacity(0.9))
                            .child(format!(
                                "{} / {}",
                                fmt_time(self.state.time_pos.unwrap_or(0.0)),
                                fmt_time(self.state.duration.unwrap_or(0.0))
                            )),
                    )
                    .when(speed != 1.0, |d| {
                        d.child(
                            div()
                                .text_sm()
                                .text_color(rgb(0xfbbf24))
                                .child(format!("{:.2}x", speed)),
                        )
                    }),
            )
            // Center: −10 s, play/pause, +10 s — circles, as requested.
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(self.round_button(
                        "⏪",
                        px(44.0),
                        "btn-back10",
                        cx.listener(|this, _ev, _w, cx| {
                            this.player.seek_relative(-10.0);
                            this.activity(cx);
                            cx.notify();
                        }),
                    ))
                    .child(self.round_button(
                        if paused { "▶" } else { "❚❚" },
                        px(52.0),
                        "btn-playpause",
                        cx.listener(|this, _ev, _w, cx| {
                            this.player.play_pause();
                            this.activity(cx);
                            cx.notify();
                        }),
                    ))
                    .child(self.round_button(
                        "⏩",
                        px(44.0),
                        "btn-fwd10",
                        cx.listener(|this, _ev, _w, cx| {
                            this.player.seek_relative(10.0);
                            this.activity(cx);
                            cx.notify();
                        }),
                    )),
            )
            // Right: mute, volume slider, context menu.
            .child(
                div()
                    .flex_1()
                    .px_4()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_3()
                    .child(self.round_button(
                        if muted {
                            "🔇"
                        } else if volume < 50.0 {
                            "🔉"
                        } else {
                            "🔊"
                        },
                        px(SIDE_BTN),
                        "btn-mute",
                        cx.listener(|this, _ev, _w, cx| {
                            this.player.toggle_mute();
                            this.activity(cx);
                            cx.notify();
                        }),
                    ))
                    .child(self.render_volume_slider(cx))
                    .child(self.round_button(
                        "⋮",
                        px(SIDE_BTN),
                        "btn-menu",
                        cx.listener(|this, ev: &ClickEvent, _w, cx| {
                            this.open_menu(Some(ev.position()), cx);
                        }),
                    )),
            )
    }

    /// Draggable volume slider (0–100%). The hit fraction is computed from the
    /// pointer's window-space x against the slider's fixed layout origin (see
    /// the [`VOL_RIGHT_OFFSET`] constant).
    fn render_volume_slider(&self, cx: &mut Context<Self>) -> AnyElement {
        let volume = self.state.volume.clamp(0.0, 100.0);
        let frac = volume / 100.0;

        div()
            .id("volume")
            .w(px(VOL_W))
            .h(px(16.0))
            .flex()
            .items_center()
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                this.volume_dragging = true;
                let width = f32::from(window.bounds().size.width);
                this.volume_to(ev.position.x, width, cx);
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if this.volume_dragging {
                    let width = f32::from(window.bounds().size.width);
                    this.volume_to(ev.position.x, width, cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _ev, _window, cx| {
                this.volume_dragging = false;
                cx.notify();
            }))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _ev, _window, cx| {
                this.volume_dragging = false;
                cx.notify();
            }))
            .child(
                div()
                    .w_full()
                    .h(px(4.0))
                    .bg(white().opacity(0.25))
                    .relative()
                    .rounded(px(2.0))
                    .overflow_hidden()
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(relative(frac as f32))
                            .bg(white())
                            .rounded(px(2.0)),
                    )
                    .child(
                        // Thumb
                        div()
                            .absolute()
                            .top(px(-3.0))
                            .left(relative(frac as f32))
                            .size(px(10.0))
                            .rounded_full()
                            .bg(white())
                            .shadow_sm(),
                    ),
            )
            .into_any_element()
    }

    /// Map a pointer x (window space) to a 0–100 volume value.
    fn volume_to(&self, x: Pixels, window_width: f32, cx: &mut Context<Self>) {
        if window_width <= 0.0 {
            return;
        }
        let left = window_width - VOL_RIGHT_OFFSET;
        let frac = ((f32::from(x) - left) / VOL_W).clamp(0.0, 1.0);
        self.player.set_volume(frac as f64 * 100.0);
        cx.notify();
    }

    /// A circular icon button (transport, mute, menu).
    fn round_button(
        &self,
        icon: &'static str,
        size: Pixels,
        id: &'static str,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        div()
            .id(id)
            .size(size)
            .rounded_full()
            .bg(white().opacity(0.12))
            .flex()
            .items_center()
            .justify_center()
            .text_lg()
            .text_color(white())
            .cursor_pointer()
            .hover(|style| style.bg(white().opacity(0.24)))
            .on_click(on_click)
            .child(icon)
            .into_any_element()
    }
}

/// Format seconds as `M:SS` or `H:MM:SS`.
fn fmt_time(secs: f64) -> String {
    if secs < 0.0 || secs.is_nan() || secs.is_infinite() {
        return "--:--".to_string();
    }
    let total = secs as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}