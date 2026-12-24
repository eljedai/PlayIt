//! Overlay panels (tracks, help, stats, URL dialog, context menu, submenus,
//! YouTube quality chooser) and toasts. Rendering lives here as `impl
//! PlayerView` methods.

use gpui::prelude::*;
use gpui::*;
use mpv_engine::{Track, TrackKind};

use crate::app::{MENU_ITEMS, Overlay, PlayerView, Submenu};
use crate::controls::fmt_time;
use crate::shortcuts;

const SUBMENU_W: f32 = 320.0;
const SUBMENU_ROW_H: f32 = 28.0;
/// Vertical gap between rows (matches `.gap_1()` below).
const ROW_GAP: f32 = 4.0;

impl PlayerView {
    pub(crate) fn render_overlay(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match self.overlay {
            Some(Overlay::Url) => self.render_url_dialog(cx),
            Some(Overlay::Tracks) => self.render_tracks(cx),
            Some(Overlay::Stats) => self.render_stats(cx),
            Some(Overlay::Menu) => self.render_menu(window, cx),
            Some(Overlay::Submenu(kind)) => self.render_quick_submenu(kind, cx),
            Some(Overlay::QualityPicker) => self.render_quality_picker(cx),
            Some(Overlay::Resume) => self.render_resume(cx),
            Some(Overlay::About) => self.render_about(cx),
            Some(Overlay::Shortcuts) => self.render_shortcuts_dialog(cx),
            None => div().into_any_element(),
        }
    }

    pub(crate) fn render_toast(&self) -> AnyElement {
        let Some((msg, _)) = &self.toast else {
            return div().into_any_element();
        };
        div()
            .absolute()
            .top_4()
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .max_w(relative(0.92))
                    .px_4()
                    .py_2()
                    .rounded(px(6.0))
                    .bg(black().opacity(0.8))
                    .text_color(white())
                    .text_sm()
                    .whitespace_normal()
                    .child(msg.clone()),
            )
            .into_any_element()
    }

    /// Persistent progress panel in the bottom-right corner while a download
    /// runs: label, determinate/indeterminate progress bar and a Cancel button.
    pub(crate) fn render_download_status(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(text) = &self.download_status else {
            return div().into_any_element();
        };
        let (left, width, determinate) = match self.download_progress {
            Some(fraction) => (0.0f32, fraction.clamp(0.0, 1.0), true),
            None => {
                // Sliding 32 % segment over 1.4 s while the stage has no
                // measurable percentage (resolving, remuxing, metadata…).
                let elapsed = self
                    .download_started
                    .map(|started| started.elapsed().as_secs_f32())
                    .unwrap_or(0.0);
                let cycle = (elapsed % 1.4) / 1.4;
                let segment = 0.32f32;
                (cycle * (1.0 - segment), segment, false)
            }
        };
        let fill_color = if determinate {
            rgb(0x3b82f6)
        } else {
            rgb(0x60a5fa)
        };
        div()
            .id("download-panel")
            .absolute()
            .bottom(px(92.0))
            .right_3()
            .w(px(360.0))
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .rounded(px(8.0))
            .bg(rgb(0x1c1c1c).opacity(0.94))
            .border_1()
            .border_color(white().opacity(0.14))
            .shadow_lg()
            .text_color(white())
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .whitespace_normal()
                            .child(format!("⬇ {text}")),
                    )
                    .child(
                        div()
                            .id("download-cancel")
                            .flex_none()
                            .px_3()
                            .py_1()
                            .rounded(px(5.0))
                            .bg(rgb(0xdc2626).opacity(0.85))
                            .border_1()
                            .border_color(rgb(0xf87171).opacity(0.5))
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(white())
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(0xef4444)))
                            .on_click(cx.listener(|this, _ev, _w, cx| {
                                cx.stop_propagation();
                                this.cancel_download(cx);
                            }))
                            .child("Cancelar"),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(px(7.0))
                    .rounded(px(3.5))
                    .bg(white().opacity(0.18))
                    .relative()
                    .overflow_hidden()
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(relative(left))
                            .w(relative(width))
                            .bg(fill_color)
                            .rounded(px(3.5)),
                    ),
            )
            .into_any_element()
    }

    // -- URL dialog ---------------------------------------------------------

    fn render_url_dialog(&self, _cx: &mut Context<Self>) -> AnyElement {
        overlay_shell(
            "Abrir URL / YouTube / torrent",
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded(px(4.0))
                        .bg(rgb(0x2a2a2a))
                        .border_1()
                        .border_color(rgb(0x3b82f6))
                        .text_color(white())
                        .font_family("monospace")
                        .child(format!("{}▏", self.url_buffer)),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(0x9a9a9a))
                        .child("Enter para abrir · Ctrl+V pega · Backspace borra · Esc cancela"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(0x9a9a9a))
                        .child("Acepta rutas locales, http(s), youtube.com/youtu.be y magnets/.torrent"),
                ),
        )
    }

    // -- Submenu widgets ------------------------------------------------------

    /// A single clickable submenu row.
    fn submenu_row(
        &self,
        kind: Submenu,
        index: usize,
        label: String,
        current: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let highlighted = index == self.submenu_selected;
        div()
            .id(format!("submenu-{kind:?}-{index}"))
            .h(px(SUBMENU_ROW_H))
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .rounded(px(4.0))
            .cursor_pointer()
            .when(highlighted, |d| d.bg(white().opacity(0.16)))
            .hover(|s| s.bg(white().opacity(0.10)))
            .on_click(cx.listener(move |this, _ev, _w, cx| {
                cx.stop_propagation();
                this.activate_submenu_item(kind, index, cx);
            }))
            .on_mouse_move(cx.listener(move |this, _ev, _w, cx| {
                if this.submenu_selected != index {
                    this.submenu_selected = index;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .w(px(16.0))
                    .flex_none()
                    .text_color(rgb(0x9ecbff))
                    .child(if current { "●" } else { "" }),
            )
            .child(div().flex_1().child(label))
            .into_any_element()
    }

    /// Rows for a submenu list: `(label, is_current)`, with the keyboard
    /// highlight on `submenu_selected`; clicking activates the row.
    fn submenu_rows_for(&self, kind: Submenu, cx: &mut Context<Self>) -> Vec<AnyElement> {
        self.submenu_rows(kind)
            .into_iter()
            .enumerate()
            .map(|(i, (label, current))| self.submenu_row(kind, i, label, current, cx))
            .collect()
    }

    /// Number of playlist entries shown at once in the playlist submenu
    /// (the rest scrolls; the three action rows are always visible).
    const PLAYLIST_VISIBLE: usize = 8;

    /// Window `(start, end)` of playlist entries visible in the submenu,
    /// following the highlighted row; actions always come after.
    pub(crate) fn playlist_window(&self) -> (usize, usize) {
        let n = self.playlist.len();
        if n <= Self::PLAYLIST_VISIBLE {
            return (0, n);
        }
        let selected = self.submenu_selected.min(n + 2);
        if selected >= n {
            return (n - Self::PLAYLIST_VISIBLE, n);
        }
        let start = selected
            .saturating_sub(Self::PLAYLIST_VISIBLE / 2)
            .min(n - Self::PLAYLIST_VISIBLE);
        (start, start + Self::PLAYLIST_VISIBLE)
    }

    /// Panel size for a submenu: shortcuts use a two-column panel so the
    /// whole list fits on screen.
    fn submenu_metrics(&self, kind: Submenu) -> (f32, f32) {
        if kind == Submenu::Playlist {
            let n = self.playlist.len();
            let (start, end) = self.playlist_window();
            let visible = (end - start)
                + 3
                + usize::from(start > 0)
                + usize::from(end < n);
            let body =
                visible as f32 * SUBMENU_ROW_H + visible.saturating_sub(1) as f32 * ROW_GAP;
            return (SUBMENU_W, 12.0 + 24.0 + ROW_GAP + body + 8.0);
        }
        let rows = self.submenu_rows(kind).len();
        let body = rows as f32 * SUBMENU_ROW_H
            + rows.saturating_sub(1) as f32 * ROW_GAP;
        // padding 12 + header 24 + panel gap 4 + body + safety margin.
        (SUBMENU_W, 12.0 + 24.0 + ROW_GAP + body + 8.0)
    }

    /// A submenu panel: header + rows, styled like the context menu.
    fn submenu_panel(&self, kind: Submenu, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.submenu_rows_for(kind, cx);
        let width = SUBMENU_W;
        let body: AnyElement = if kind == Submenu::Playlist {
            // Sliding window over the entries (+ fixed actions), so long
            // M3U/IPTV lists stay usable.
            let all = self.submenu_rows(kind);
            let n = self.playlist.len();
            let (start, end) = self.playlist_window();
            let indicator = |text: String| -> AnyElement {
                div()
                    .h(px(SUBMENU_ROW_H))
                    .px_3()
                    .flex()
                    .items_center()
                    .text_sm()
                    .text_color(rgb(0x9a9a9a))
                    .child(text)
                    .into_any_element()
            };
            let mut list: Vec<AnyElement> = Vec::new();
            if start > 0 {
                list.push(indicator(format!("↑ {start} más")));
            }
            for (i, (label, current)) in all.iter().enumerate().skip(start).take(end - start) {
                list.push(self.submenu_row(kind, i, label.clone(), *current, cx));
            }
            if end < n {
                list.push(indicator(format!("↓ {} más", n - end)));
            }
            for (i, (label, current)) in all.iter().enumerate().skip(n) {
                list.push(self.submenu_row(kind, i, label.clone(), *current, cx));
            }
            div()
                .flex()
                .flex_col()
                .gap_1()
                .children(list)
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .children(rows)
                .into_any_element()
        };
        div()
            .id(format!("submenu-panel-{kind:?}"))
            .w(px(width))
            .flex()
            .flex_col()
            .gap_1()
            .p(px(6.0))
            .rounded(px(8.0))
            .bg(rgb(0x1c1c1c).opacity(0.97))
            .border_1()
            .border_color(white().opacity(0.14))
            .shadow_lg()
            .text_color(white())
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .child(
                div()
                    .h(px(24.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0x9ecbff))
                    .child(Self::submenu_title(kind)),
            )
            .child(body)
            .into_any_element()
    }

    // -- Context menu ---------------------------------------------------------

    /// The context menu: a small panel opened near its trigger point (or the
    /// bottom-right corner for keyboard/menu-button activation). Entries with
    /// options ("Relación de aspecto", "Calidad de YouTube") open a flyout
    /// submenu next to the panel. Clicking the backdrop closes everything.
    fn render_menu(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        const MENU_W: f32 = 264.0;
        let row_h: f32 = 30.0;
        let visible = self.visible_menu_items();
        let menu_h = row_h * visible.len() as f32
            + visible.len().saturating_sub(1) as f32 * ROW_GAP
            + 12.0;
        let win_w = f32::from(window.bounds().size.width);
        let win_h = f32::from(window.bounds().size.height);

        // Open up-and-left of the trigger, clamped inside the window.
        let (trigger_x, trigger_y) = self
            .menu_pos
            .map(|p| (f32::from(p.x), f32::from(p.y)))
            .unwrap_or((win_w - 24.0, win_h - 24.0));
        let x = (trigger_x - MENU_W).clamp(8.0, (win_w - MENU_W - 8.0).max(8.0));
        let y = (trigger_y - menu_h).clamp(8.0, (win_h - menu_h - 8.0).max(8.0));

        let mut rows: Vec<AnyElement> = Vec::with_capacity(visible.len());
        for (pos, &i) in visible.iter().enumerate() {
            let (icon, label) = MENU_ITEMS[i];
            let selected = pos == self.menu_selected;
            let has_submenu = PlayerView::menu_submenu(i).is_some();
            rows.push(
                div()
                    .id(format!("menu-item-{i}"))
                    .h(px(row_h))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .when(selected, |d| d.bg(white().opacity(0.16)))
                    .hover(|s| s.bg(white().opacity(0.10)))
                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                        cx.stop_propagation();
                        this.activate_menu_item(i, cx);
                    }))
                    .on_mouse_move(cx.listener(move |this, _ev, _w, cx| {
                        this.hover_menu_item(i, cx);
                    }))
                    .child(div().w(px(24.0)).text_center().child(icon))
                    .child(div().flex_1().child(label))
                    .when(has_submenu, |d| {
                        d.child(div().text_color(white().opacity(0.55)).child("›"))
                    })
                    .into_any_element(),
            );
        }

        let panel = div()
            .id("menu-panel")
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(MENU_W))
            .flex()
            .flex_col()
            .gap_1()
            .p(px(6.0))
            .rounded(px(8.0))
            .bg(rgb(0x1c1c1c).opacity(0.97))
            .border_1()
            .border_color(white().opacity(0.14))
            .shadow_lg()
            .text_color(white())
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .children(rows);

        // Flyout submenu: right of the menu when it fits, else to the left,
        // aligned with the parent entry that owns it.
        let flyout = self.submenu.map(|kind| {
            let (sub_w, sub_h) = self.submenu_metrics(kind);
            let right_x = x + MENU_W + 4.0;
            let sx = if right_x + sub_w <= win_w - 8.0 {
                right_x
            } else {
                (x - sub_w - 4.0).max(8.0)
            };
            let anchor_y = y + 6.0 + self.menu_selected as f32 * (row_h + ROW_GAP);
            let sy = anchor_y.clamp(8.0, (win_h - sub_h - 8.0).max(8.0));
            div()
                .absolute()
                .left(px(sx))
                .top(px(sy))
                .child(self.submenu_panel(kind, cx))
                .into_any_element()
        });

        let mut backdrop = div()
            .id("menu-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .bg(black().opacity(0.25))
            .on_click(cx.listener(|this, _ev, _w, cx| {
                if this.overlay == Some(Overlay::Menu) {
                    this.close_overlay(cx);
                }
            }))
            .child(panel);
        if let Some(flyout) = flyout {
            backdrop = backdrop.child(flyout);
        }
        backdrop.into_any_element()
    }

    /// Standalone list popup (audio/subtitle quick access from the control
    /// bar): transparent click-catcher + panel anchored above the quick icons.
    fn render_quick_submenu(&self, kind: Submenu, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("quick-submenu-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .on_click(cx.listener(|this, _ev, _w, cx| {
                if matches!(this.overlay, Some(Overlay::Submenu(_))) {
                    this.close_overlay(cx);
                }
            }))
            .child(
                div()
                    .absolute()
                    .bottom(px(96.0))
                    .right(px(16.0))
                    .child(self.submenu_panel(kind, cx)),
            )
            .into_any_element()
    }

    /// YouTube quality chooser shown when a YouTube URL is detected.
    fn render_quality_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let title = self
            .youtube_probe
            .as_ref()
            .and_then(|p| p.title.clone())
            .unwrap_or_else(|| "Vídeo de YouTube".to_string());
        let rows = self.submenu_rows_for(Submenu::Quality, cx);
        overlay_shell(
            "Calidad del vídeo",
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(0xd0d0d0))
                        .whitespace_normal()
                        .child(title),
                )
                .child(
                    div()
                        .pb_1()
                        .text_sm()
                        .text_color(rgb(0x9a9a9a))
                        .child("Elige la calidad de reproducción:"),
                )
                .children(rows)
                .child(
                    div()
                        .pt_2()
                        .text_sm()
                        .text_color(rgb(0x9a9a9a))
                        .child("↑/↓ selecciona · Enter reproduce · Esc cancela"),
                ),
        )
    }

    fn render_resume(&self, cx: &mut Context<Self>) -> AnyElement {
        let pos = self.resume_position.unwrap_or(0.0);
        let options = [
            format!("▶  Continuar desde {}", fmt_time(pos)),
            "↺  Iniciar de nuevo".to_string(),
        ];
        let rows: Vec<AnyElement> = options
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let highlighted = i == self.resume_selected;
                div()
                    .id(format!("resume-{i}"))
                    .h(px(SUBMENU_ROW_H))
                    .px_3()
                    .flex()
                    .items_center()
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .when(highlighted, |d| d.bg(white().opacity(0.16)))
                    .hover(|s| s.bg(white().opacity(0.10)))
                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                        cx.stop_propagation();
                        this.choose_resume(i, cx);
                    }))
                    .on_mouse_move(cx.listener(move |this, _ev, _w, cx| {
                        if this.resume_selected != i {
                            this.resume_selected = i;
                            cx.notify();
                        }
                    }))
                    .child(div().flex_1().child(label.clone()))
                    .into_any_element()
            })
            .collect();
        overlay_shell(
            "¿Continuar la reproducción?",
            div().flex().flex_col().gap_1().children(rows),
        )
    }

    /// Information about the application.
    fn render_about(&self, cx: &mut Context<Self>) -> AnyElement {
        let version = env!("CARGO_PKG_VERSION");
        let body = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(format!("PlayIt {version}"))
            .child("Desarrollado por: El Jedai")
            .child("Betatester: Brau Tecno")
            .child(
                div()
                    .id("about-repo")
                    .px_2()
                    .py_1()
                    .rounded(px(4.0))
                    .text_color(rgb(0x9ecbff))
                    .cursor_pointer()
                    .hover(|style| style.bg(white().opacity(0.08)))
                    .on_click(cx.listener(|_, _ev, _w, cx| {
                        cx.stop_propagation();
                        let _ = std::process::Command::new("xdg-open")
                            .arg("https://github.com/eljedai/PlayIt")
                            .spawn();
                    }))
                    .child("Repositorio: https://github.com/eljedai/PlayIt"),
            );
        overlay_shell("Información de PlayIt", body)
    }

    /// Shortcut editor dialog: two-column list of actions with their keys;
    /// clicking / Enter starts capturing a new combination, plus a reset row.
    fn render_shortcuts_dialog(&self, cx: &mut Context<Self>) -> AnyElement {
        let count = shortcuts::SHORTCUTS.len();
        let capturing = self.capture_shortcut;
        let mut rows: Vec<AnyElement> = Vec::with_capacity(count);
        for (i, spec) in shortcuts::SHORTCUTS.iter().enumerate() {
            let key = self
                .shortcut_keys
                .get(i)
                .map(|k| shortcuts::pretty_key(k))
                .unwrap_or_default();
            let highlighted = self.submenu_selected == i;
            let is_capturing = capturing == Some(i);
            rows.push(
                div()
                    .id(format!("shortcut-row-{i}"))
                    .h(px(24.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .text_sm()
                    .when(highlighted, |d| d.bg(white().opacity(0.16)))
                    .when(is_capturing, |d| d.bg(rgb(0x2d4a63)))
                    .hover(|s| s.bg(white().opacity(0.10)))
                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                        cx.stop_propagation();
                        this.activate_shortcut_dialog_row(i, cx);
                    }))
                    .on_mouse_move(cx.listener(move |this, _ev, _w, cx| {
                        if this.submenu_selected != i && this.capture_shortcut.is_none() {
                            this.submenu_selected = i;
                            cx.notify();
                        }
                    }))
                    .child(div().flex_1().child(spec.label))
                    .child(
                        div()
                            .flex_none()
                            .text_color(if is_capturing {
                                rgb(0x9ecbff)
                            } else {
                                rgb(0xd0d0d0)
                            })
                            .child(if is_capturing {
                                "…".to_string()
                            } else {
                                key
                            }),
                    )
                    .into_any_element(),
            );
        }
        let half = rows.len().div_ceil(2);
        let mut iter = rows.into_iter();
        let left: Vec<AnyElement> = iter.by_ref().take(half).collect();
        let right: Vec<AnyElement> = iter.collect();
        let columns = div()
            .flex()
            .gap_4()
            .items_start()
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(left),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(right),
            );
        let reset_selected = self.submenu_selected == count;
        let reset = div()
            .id("shortcut-reset")
            .h(px(26.0))
            .px_3()
            .mt_1()
            .flex()
            .items_center()
            .rounded(px(4.0))
            .cursor_pointer()
            .text_sm()
            .when(reset_selected, |d| d.bg(white().opacity(0.16)))
            .hover(|s| s.bg(white().opacity(0.10)))
            .on_click(cx.listener(|this, _ev, _w, cx| {
                cx.stop_propagation();
                let idx = shortcuts::SHORTCUTS.len();
                this.activate_shortcut_dialog_row(idx, cx);
            }))
            .on_mouse_move(cx.listener(|this, _ev, _w, cx| {
                if this.capture_shortcut.is_none() {
                    let idx = shortcuts::SHORTCUTS.len();
                    if this.submenu_selected != idx {
                        this.submenu_selected = idx;
                        cx.notify();
                    }
                }
            }))
            .child("↺  Restablecer atajos");
        let banner = match capturing {
            Some(i) => format!(
                "Pulsa la nueva combinación para «{}» · Esc cancela",
                shortcuts::SHORTCUTS[i.min(count - 1)].label
            ),
            None => "Clic en un atajo para cambiarlo · ↑/↓ · Enter · Esc cierra".to_string(),
        };
        overlay_shell_w(
            "Atajos de teclado",
            760.0,
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .text_color(if capturing.is_some() {
                            rgb(0x9ecbff)
                        } else {
                            rgb(0x9a9a9a)
                        })
                        .whitespace_normal()
                        .child(banner),
                )
                .child(columns)
                .child(reset),
        )
    }

    // -- Tracks -------------------------------------------------------------

    fn render_tracks(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut sections: Vec<AnyElement> = Vec::new();

        for (kind, title) in [
            (TrackKind::Video, "Pista de video"),
            (TrackKind::Audio, "Pista de audio"),
            (TrackKind::Subtitle, "Subtítulos"),
        ] {
            let tracks: Vec<&Track> = self
                .state
                .tracks
                .iter()
                .filter(|t| t.kind == kind)
                .collect();
            if tracks.is_empty() {
                continue;
            }

            let selected_id = self.selected_id(kind);
            let mut rows: Vec<AnyElement> = Vec::new();

            // Audio/subtitle can be disabled; video always has one.
            if kind != TrackKind::Video {
                rows.push(self.track_row(
                    kind,
                    0,
                    "Ninguno",
                    None,
                    selected_id == 0,
                    cx,
                ));
            }
            for t in &tracks {
                rows.push(self.track_row(
                    kind,
                    t.id,
                    &track_label(t),
                    t.codec.as_deref(),
                    selected_id == t.id,
                    cx,
                ));
            }

            sections.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0x9ecbff))
                            .child(title),
                    )
                    .children(rows)
                    .into_any_element(),
            );
        }

        let body = if sections.is_empty() {
            div()
                .text_color(rgb(0x9a9a9a))
                .child("No hay pistas disponibles.")
                .into_any_element()
        } else {
            div().flex().flex_col().gap_3().children(sections).into_any_element()
        };

        overlay_shell("Pistas", body)
    }

    fn selected_id(&self, kind: TrackKind) -> i64 {
        match kind {
            TrackKind::Video => self.state.vid,
            TrackKind::Audio => self.state.aid,
            TrackKind::Subtitle => self.state.sid,
        }
    }

    fn track_row(
        &self,
        kind: TrackKind,
        id: i64,
        label: &str,
        codec: Option<&str>,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(format!("track-{kind:?}-{id}"))
            .px_3()
            .py_1()
            .flex()
            .items_center()
            .gap_2()
            .rounded(px(4.0))
            .cursor_pointer()
            .when(selected, |d| d.bg(rgb(0x2d4a63)))
            .hover(|s| s.bg(rgb(0x333333)))
            .on_click(cx.listener(move |this, _ev, _w, cx| {
                this.select_track(kind, id, cx);
            }))
            .child(
                div()
                    .flex_1()
                    .text_color(if selected {
                        rgba(0xffffff)
                    } else {
                        rgba(0xd0d0d0)
                    })
                    .child(label.to_string()),
            )
            .when_some(codec, |d, codec| {
                d.child(
                    div()
                        .text_sm()
                        .text_color(rgb(0x8a8a8a))
                        .child(codec.to_string()),
                )
            })
            .into_any_element()
    }

    // -- Stats --------------------------------------------------------------

    fn render_stats(&self, _cx: &mut Context<Self>) -> AnyElement {
        let s = &self.state;
        let res = if s.video_width > 0 {
            format!("{}x{}", s.video_width, s.video_height)
        } else {
            "—".to_string()
        };
        let fps = s
            .container_fps
            .map(|f| format!("{f:.3}"))
            .unwrap_or_else(|| "—".to_string());

        let rows: Vec<(&str, String)> = vec![
            ("Resolución", res),
            ("FPS", fps),
            ("Video", s.video_codec.clone().unwrap_or_else(|| "—".into())),
            ("Audio", s.audio_codec.clone().unwrap_or_else(|| "—".into())),
            ("Velocidad", format!("{:.2}x", s.speed)),
            ("Volumen", format!("{:.0}{}%", s.volume, if s.mute { " (mudo)" } else { "" })),
            ("Zoom", format!("{:.2}", s.zoom)),
            ("Aspecto", self.aspect_label().to_string()),
            (
                "Posición",
                format!("{:.1}s", s.time_pos.unwrap_or(0.0)),
            ),
            (
                "Duración",
                s.duration.map(|d| format!("{d:.1}s")).unwrap_or_else(|| "—".into()),
            ),
        ];

        let row_elems: Vec<AnyElement> = rows
            .into_iter()
            .map(|(k, v)| {
                div()
                    .flex()
                    .gap_3()
                    .child(div().w(px(110.0)).text_color(rgb(0x9ecbff)).child(k))
                    .child(div().flex_1().child(v))
                    .into_any_element()
            })
            .collect();

        overlay_shell("Estadísticas", div().flex().flex_col().gap_1().children(row_elems))
    }
}

/// Human-readable label for a track: title, else lang, else "#index".
pub(crate) fn track_label(t: &Track) -> String {
    if let Some(title) = &t.title {
        if !title.is_empty() {
            return title.clone();
        }
    }
    if let Some(lang) = &t.lang {
        if !lang.is_empty() {
            return lang.clone();
        }
    }
    format!("Pista #{}", t.index + 1)
}

/// A shared modal shell: dimmed backdrop + centered panel.
fn overlay_shell(title: &str, body: impl IntoElement) -> AnyElement {
    overlay_shell_w(title, 560.0, body)
}

/// Like [`overlay_shell`] with an explicit panel width (e.g. the two-column
/// shortcut help).
fn overlay_shell_w(title: &str, width: f32, body: impl IntoElement) -> AnyElement {
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .bottom_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(black().opacity(0.5))
        .child(
            div()
                .w(px(width))
                .max_h(px(520.0))
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .rounded(px(8.0))
                .bg(rgb(0x1e1e1e))
                .text_color(white())
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::BOLD)
                        .child(title.to_string()),
                )
                .child(body),
        )
        .into_any_element()
}
