//! The bottom control bar: seek bar, transport buttons, time and volume.

use gpui::prelude::*;
use gpui::*;

use crate::app::{Overlay, PlayerView};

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
            .bg(black().opacity(0.65))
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
                    .bg(rgb(0x5a5a5a))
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

    fn render_control_row(&self, cx: &mut Context<Self>) -> Div {
        let paused = self.state.paused;
        let muted = self.state.mute;
        let volume = self.state.volume;
        let speed = self.state.speed;

        div()
            .w_full()
            .h(px(44.0))
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            // Left: play/pause + time
            .child(self.icon_button(
                paused_icon(paused),
                cx.listener(|this, _ev, _w, cx| {
                    this.player.play_pause();
                    this.activity(cx);
                    cx.notify();
                }),
            ))
            .child(
                div()
                    .text_sm()
                    .text_color(white())
                    .child(format!(
                        "{} / {}",
                        fmt_time(self.state.time_pos.unwrap_or(0.0)),
                        fmt_time(self.state.duration.unwrap_or(0.0))
                    )),
            )
            .child(div().flex_1())
            // Right: volume, speed, and tool buttons
            .child(
                div()
                    .text_sm()
                    .text_color(white())
                    .child(format!(
                        "Vol {}",
                        if muted {
                            "mudo".to_string()
                        } else {
                            format!("{:.0}%", volume)
                        }
                    )),
            )
            .child(self.icon_button(
                if muted { "🔇" } else { "🔊" },
                cx.listener(|this, _ev, _w, cx| {
                    this.player.toggle_mute();
                    this.activity(cx);
                    cx.notify();
                }),
            ))
            .when(speed != 1.0, |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(rgb(0xfbbf24))
                        .child(format!("{:.2}x", speed)),
                )
            })
            .child(self.divider())
            .child(self.tool_button(
                "Pistas",
                cx.listener(|this, _ev, _w, cx| {
                    this.overlay = Some(Overlay::Tracks);
                    cx.notify();
                }),
            ))
            .child(self.tool_button(
                "Archivo",
                cx.listener(|this, _ev, _w, cx| {
                    this.open_file_browser(false, cx);
                }),
            ))
            .child(self.tool_button(
                "URL",
                cx.listener(|this, _ev, _w, cx| {
                    this.open_url_dialog(cx);
                }),
            ))
            .child(self.tool_button(
                "Aspecto",
                cx.listener(|this, _ev, _w, cx| {
                    this.cycle_aspect(cx);
                }),
            ))
            .child(self.tool_button(
                "Stats",
                cx.listener(|this, _ev, _w, cx| {
                    this.overlay = if this.overlay == Some(Overlay::Stats) {
                        None
                    } else {
                        Some(Overlay::Stats)
                    };
                    cx.notify();
                }),
            ))
            .child(self.tool_button(
                "?",
                cx.listener(|this, _ev, _w, cx| {
                    this.overlay = Some(Overlay::Help);
                    cx.notify();
                }),
            ))
    }

    /// A small icon button (play/pause, mute).
    fn icon_button(
        &self,
        label: &'static str,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        div()
            .id(format!("icon-{label}"))
            .px_2()
            .py_1()
            .rounded(px(4.0))
            .text_lg()
            .text_color(white())
            .cursor_pointer()
            .hover(|style| style.bg(white().opacity(0.15)))
            .on_click(on_click)
            .child(label)
            .into_any_element()
    }

    /// A text tool button (used for the labelled controls on the right).
    fn tool_button(
        &self,
        label: &'static str,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        div()
            .id(format!("tool-{label}"))
            .px_2()
            .py_1()
            .rounded(px(4.0))
            .text_sm()
            .text_color(rgb(0xd0d0d0))
            .cursor_pointer()
            .hover(|style| style.bg(white().opacity(0.15)).text_color(white()))
            .on_click(on_click)
            .child(label)
            .into_any_element()
    }

    fn divider(&self) -> Div {
        div().w(px(1.0)).h(px(20.0)).bg(white().opacity(0.2)).mx_1()
    }
}

fn paused_icon(paused: bool) -> &'static str {
    if paused {
        "▶"
    } else {
        "❚❚"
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
