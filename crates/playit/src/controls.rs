//! The bottom control bar: seek bar plus a translucent row with the transport
//! buttons centered (−10 s / play-pause / +10 s), the time on the left and
//! volume + context menu on the right.

use gpui::prelude::*;
use gpui::*;

use crate::app::{PlayerView, Submenu};

// Monochrome line icons (24x24, white strokes/fills). GPUI rasterizes SVGs
// as alpha masks tinted with the element's text color, so these take the
// button's `text_color`.
const ICON_AUDIO_TRACKS: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round"><path d="M4 10v4M8 7v10M12 3.5v17M16 8v8M20 10v4"/></svg>"##;
const ICON_SUBTITLES: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4.5" width="18" height="13" rx="2.5"/><path d="M7 9.5h10M7 12.5h6"/><path d="M9 17.5l-1.6 2.6 3.4-1.6"/></svg>"##;
const ICON_PIP: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linejoin="round"><rect x="3" y="5" width="18" height="14" rx="2.2"/><rect x="12" y="11" width="7" height="5" rx="1" fill="#fff" stroke="none"/></svg>"##;
const ICON_FULLSCREEN: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4 9V5.5A1.5 1.5 0 0 1 5.5 4H9M20 9V5.5A1.5 1.5 0 0 0 18.5 4H15M4 15v3.5A1.5 1.5 0 0 0 5.5 20H9M20 15v3.5a1.5 1.5 0 0 1-1.5 1.5H15"/></svg>"##;
/// Circular counterclockwise arrow for "10 s back" (the "10" is drawn by
/// the button on top of the ring).
const ICON_REWIND_10: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/></svg>"##;
/// Circular clockwise arrow for "10 s forward".
const ICON_FORWARD_10: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-9-9c2.52 0 4.93 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/></svg>"##;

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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fullscreen = window.is_fullscreen();
        div()
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .flex()
            .flex_col()
            .child(self.render_seek_bar(cx))
            .child(self.render_control_row(fullscreen, cx))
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
    /// buttons (center), volume slider + quick-access icons (audio tracks,
    /// subtitles, PiP, fullscreen) + context menu (right).
    fn render_control_row(&self, fullscreen: bool, cx: &mut Context<Self>) -> Div {
        let playing = self.is_playing();
        let muted = self.state.mute;
        let volume = self.state.volume;
        let speed = self.state.speed;
        let has_audio = self.state.tracks_of(mpv_engine::TrackKind::Audio).next().is_some();
        let has_subtitles = self
            .state
            .tracks_of(mpv_engine::TrackKind::Subtitle)
            .next()
            .is_some();
        let audio_active = self.state.aid > 0;
        let subtitles_active = self.state.sid > 0;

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
                    .child(self.round_skip_button(
                        ICON_REWIND_10,
                        "10",
                        px(44.0),
                        "btn-back10",
                        cx.listener(|this, _ev, _w, cx| {
                            if this.state.file_loaded {
                                this.player.seek_relative(-10.0);
                            }
                            this.activity(cx);
                            cx.notify();
                        }),
                    ))
                    .child(self.round_button(
                        if playing { "❚❚" } else { "▶" },
                        px(52.0),
                        "btn-playpause",
                        cx.listener(|this, _ev, _w, cx| {
                            if this.state.file_loaded {
                                this.player.play_pause();
                            }
                            this.activity(cx);
                            cx.notify();
                        }),
                    ))
                    .child(self.round_skip_button(
                        ICON_FORWARD_10,
                        "10",
                        px(44.0),
                        "btn-fwd10",
                        cx.listener(|this, _ev, _w, cx| {
                            if this.state.file_loaded {
                                this.player.seek_relative(10.0);
                            }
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
                    // Quick-access icons: audio track and subtitles only when
                    // the media has such tracks; PiP and fullscreen always
                    // (double-click on the video toggles fullscreen too).
                    .when(has_audio, |d| {
                        d.child(self.round_svg_button(
                            ICON_AUDIO_TRACKS,
                            px(SIDE_BTN),
                            "btn-audio-tracks",
                            audio_active,
                            cx.listener(|this, _ev, _w, cx| {
                                this.open_quick_submenu(Submenu::AudioTracks, cx);
                            }),
                        ))
                    })
                    .when(has_subtitles, |d| {
                        d.child(self.round_svg_button(
                            ICON_SUBTITLES,
                            px(SIDE_BTN),
                            "btn-subtitles",
                            subtitles_active,
                            cx.listener(|this, _ev, _w, cx| {
                                this.open_quick_submenu(Submenu::Subtitles, cx);
                            }),
                        ))
                    })
                    .child(self.round_svg_button(
                        ICON_PIP,
                        px(SIDE_BTN),
                        "btn-pip",
                        self.pip.is_some() || self.pip_pending,
                        cx.listener(|this, _ev, _w, cx| {
                            this.toggle_pip(cx);
                        }),
                    ))
                    .child(self.round_svg_button(
                        ICON_FULLSCREEN,
                        px(SIDE_BTN),
                        "btn-fullscreen",
                        fullscreen,
                        cx.listener(|this, _ev, window, cx| {
                            window.toggle_fullscreen();
                            this.activity(cx);
                            cx.notify();
                        }),
                    ))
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

    /// A circular icon button with an inline SVG icon (tinted white).
    /// `active` highlights the button.
    fn round_svg_button(
        &self,
        icon: &'static [u8],
        size: Pixels,
        id: &'static str,
        active: bool,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let bg = if active {
            white().opacity(0.30)
        } else {
            white().opacity(0.12)
        };
        div()
            .id(id)
            .size(size)
            .rounded_full()
            .bg(bg)
            .flex()
            .items_center()
            .justify_center()
            .text_color(white())
            .cursor_pointer()
            .hover(|style| style.bg(white().opacity(0.24)))
            .on_click(on_click)
            .child(svg().data(icon).size(px(20.0)).text_color(white()))
            .into_any_element()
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

    /// Transport button with a circular-arrow SVG and a centered text label
    /// ("10") inside the ring: rewind counterclockwise / forward clockwise.
    fn round_skip_button(
        &self,
        icon: &'static [u8],
        label: &'static str,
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
            .text_color(white())
            .cursor_pointer()
            .hover(|style| style.bg(white().opacity(0.24)))
            .on_click(on_click)
            .child(
                div()
                    .relative()
                    .size(px(34.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(svg().data(icon).size(px(34.0)).text_color(white()))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .text_size(px(9.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(white())
                                    .child(label),
                            ),
                    ),
            )
            .into_any_element()
    }
}

/// Format seconds as `M:SS` or `H:MM:SS`.
pub(crate) fn fmt_time(secs: f64) -> String {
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