//! Overlay panels (tracks, help, stats, URL dialog, context menu) and toasts.
//! Rendering lives here as `impl PlayerView` methods.

use gpui::prelude::*;
use gpui::*;
use mpv_engine::{Track, TrackKind};

use crate::app::{ASPECT_ITEMS, Overlay, PlayerView};

impl PlayerView {
    pub(crate) fn render_overlay(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match self.overlay {
            Some(Overlay::Url) => self.render_url_dialog(cx),
            Some(Overlay::Tracks) => self.render_tracks(cx),
            Some(Overlay::Help) => self.render_help(cx),
            Some(Overlay::Stats) => self.render_stats(cx),
            Some(Overlay::Menu) => self.render_menu(window, cx),
            Some(Overlay::Aspect) => self.render_aspect_menu(cx),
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

    /// Persistent pill in the top-right corner while a download runs.
    pub(crate) fn render_download_status(&self) -> AnyElement {
        let Some(text) = &self.download_status else {
            return div().into_any_element();
        };
        div()
            .absolute()
            .bottom(px(92.0))
            .right_3()
            .px_3()
            .py_2()
            .rounded(px(6.0))
            .bg(black().opacity(0.72))
            .border_1()
            .border_color(white().opacity(0.14))
            .text_sm()
            .text_color(white())
            .child(format!("⬇ {text}"))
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

    // -- Context menu ---------------------------------------------------------

    /// The context menu: a small panel opened near its trigger point (or the
    /// bottom-right corner for keyboard/menu-button activation). Clicking the
    /// dimmed backdrop closes it; rows also respond to hover and arrow keys.
    fn render_menu(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        use crate::app::MENU_ITEMS;

        const MENU_W: f32 = 264.0;
        const ROW_H: f32 = 34.0;
        let menu_h = ROW_H * MENU_ITEMS.len() as f32 + 12.0;
        let win_w = f32::from(window.bounds().size.width);
        let win_h = f32::from(window.bounds().size.height);

        // Open up-and-left of the trigger, clamped inside the window.
        let (trigger_x, trigger_y) = self
            .menu_pos
            .map(|p| (f32::from(p.x), f32::from(p.y)))
            .unwrap_or((win_w - 24.0, win_h - 24.0));
        let x = (trigger_x - MENU_W).clamp(8.0, (win_w - MENU_W - 8.0).max(8.0));
        let y = (trigger_y - menu_h).clamp(8.0, (win_h - menu_h - 8.0).max(8.0));

        let mut rows: Vec<AnyElement> = Vec::with_capacity(MENU_ITEMS.len());
        for (i, (icon, label)) in MENU_ITEMS.iter().enumerate() {
            let selected = i == self.menu_selected;
            rows.push(
                div()
                    .id(format!("menu-item-{i}"))
                    .h(px(ROW_H))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .when(selected, |d| d.bg(white().opacity(0.16)))
                    .hover(|s| s.bg(white().opacity(0.10)))
                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                        this.activate_menu_item(i, cx);
                    }))
                    .on_mouse_move(cx.listener(move |this, _ev, _w, cx| {
                        if this.menu_selected != i {
                            this.menu_selected = i;
                            cx.notify();
                        }
                    }))
                    .child(div().w(px(24.0)).text_center().child(*icon))
                    .child(div().flex_1().child(*label))
                    .into_any_element(),
            );
        }

        div()
            .id("menu-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .bg(black().opacity(0.25))
            .on_click(cx.listener(|this, _ev, _w, cx| {
                // Clicking the backdrop closes the menu — but a row click has
                // already switched the overlay (or quit) by the time this
                // bubbles up, so only close while the menu is still open.
                if this.overlay == Some(Overlay::Menu) {
                    this.close_overlay(cx);
                }
            }))
            .child(
                div()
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
                    .children(rows),
            )
            .into_any_element()
    }

    // -- Aspect ratio submenu -------------------------------------------------

    fn render_aspect_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::with_capacity(ASPECT_ITEMS.len());
        for (i, (label, _)) in ASPECT_ITEMS.iter().enumerate() {
            let highlighted = i == self.aspect_selected;
            let current = i == self.aspect_choice;
            rows.push(
                div()
                    .id(format!("aspect-item-{i}"))
                    .px_3()
                    .py_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .when(highlighted, |d| d.bg(white().opacity(0.16)))
                    .hover(|s| s.bg(white().opacity(0.10)))
                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                        this.choose_aspect(i, cx);
                    }))
                    .on_mouse_move(cx.listener(move |this, _ev, _w, cx| {
                        if this.aspect_selected != i {
                            this.aspect_selected = i;
                            cx.notify();
                        }
                    }))
                    .child(
                        div()
                            .w(px(18.0))
                            .text_color(rgb(0x9ecbff))
                            .child(if current { "●" } else { "" }),
                    )
                    .child(div().flex_1().child(*label))
                    .into_any_element(),
            );
        }

        overlay_shell(
            "Relación de aspecto",
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(0x9a9a9a))
                        .child(
                            "Elige cómo encajar el vídeo en la ventana. \
                             Auto respeta la relación propia del medio.",
                        ),
                )
                .children(rows)
                .child(
                    div()
                        .pt_2()
                        .text_sm()
                        .text_color(rgb(0x9a9a9a))
                        .child("↑/↓ selecciona · Enter aplica · Esc cancela"),
                ),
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

    // -- Help ---------------------------------------------------------------

    fn render_help(&self, _cx: &mut Context<Self>) -> AnyElement {
        const KEYS: [(&str, &str); 24] = [
            ("Espacio", "Reproducir / pausar"),
            ("← / →", "Retroceder / avanzar 10 s"),
            ("↑ / ↓", "Volumen ±2%"),
            ("Rueda", "Volumen ±2%"),
            ("Ctrl+V", "Pegar y abrir (URL, magnet, ruta)"),
            ("Clic derecho", "Menú contextual"),
            ("Arrastrar", "Soltar un archivo para abrirlo"),
            ("M", "Silenciar"),
            ("F", "Pantalla completa"),
            ("S", "Captura (PNG)"),
            ("T", "Seleccionar pistas"),
            ("O", "Abrir archivo (explorador nativo)"),
            ("U", "Abrir URL / YouTube / torrent"),
            ("A", "Elegir relación de aspecto"),
            ("D", "Descargar vídeo (YouTube / torrent)"),
            ("+ / =", "Zoom +"),
            ("-", "Zoom −"),
            (", / .", "Frame atrás / adelante"),
            ("[ / ]", "Velocidad − / +"),
            ("Backspace", "Velocidad 1x"),
            ("I", "Estadísticas"),
            ("?", "Esta ayuda"),
            ("Q", "Salir"),
            ("Esc", "Cerrar overlay"),
        ];

        // Two columns so the full table fits the panel height.
        let column = |slice: &[(&str, &str)]| -> AnyElement {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .gap_1()
                .children(slice.iter().map(|(key, desc)| {
                    div()
                        .flex()
                        .gap_3()
                        .child(
                            div()
                                .w(px(100.0))
                                .flex_none()
                                .text_color(rgb(0x9ecbff))
                                .child(key.to_string()),
                        )
                        .child(div().flex_1().child(desc.to_string()))
                        .into_any_element()
                }))
                .into_any_element()
        };
        let half = KEYS.len().div_ceil(2);
        let columns = div()
            .flex()
            .gap_6()
            .child(column(&KEYS[..half]))
            .child(column(&KEYS[half..]));

        overlay_shell_w("Ayuda — atajos de teclado", 900.0, columns)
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
fn track_label(t: &Track) -> String {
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
