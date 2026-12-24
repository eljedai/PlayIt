//! The root GPUI view: owns the mpv engine handle, renders video frames,
//! drives the controls/overlays and translates engine events into UI state.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use gpui::prelude::*;
use gpui::*;
use mpv_engine::{Event, Player, State, TrackKind, VideoFrame};

use crate::{pip, torrent, youtube};

/// Events delivered to the UI thread. The engine forwards [`Event`]s through
/// the same channel as a low-frequency tick (for control auto-hide / toast
/// expiry) and transient toast messages produced by helper threads.
pub(crate) enum UiEvent {
    Engine(Event),
    Tick(Instant),
    Toast(String),
    /// A path chosen by the native file chooser (portal/kdialog/zenity).
    FilePicked(String),
    /// A YouTube URL was probed on the helper thread: (load generation,
    /// result). The generation guards against stale results — if the user
    /// started another load while the probe was in flight, the UI thread
    /// ignores the event.
    YoutubeProbed(u64, Result<youtube::YoutubeProbe, String>),
    /// Download progress label shown in the corner status pill.
    DownloadProgress(String),
    /// A download finished: `Ok(path)` on success, `Err(message)` otherwise.
    DownloadFinished(Result<String, String>),
}

/// What the current playback was opened from; decides whether (and how) it
/// can be downloaded.
#[derive(Clone)]
pub(crate) enum LoadedSource {
    Youtube(String),
    Torrent(String),
    /// Local files and plain HTTP streams are not downloadable.
    Other,
}

/// Which modal (if any) is presented over the video.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Overlay {
    Tracks,
    Help,
    Stats,
    Url,
    /// Context menu (right-click, menu button, Shift+F10). May show a flyout
    /// submenu next to it ([`PlayerView::submenu`]).
    Menu,
    /// Standalone list popup anchored above the quick-access icons.
    Submenu(Submenu),
    /// YouTube quality chooser shown when a YouTube URL is detected.
    QualityPicker,
}

/// Lists that can be shown as a flyout submenu or a quick popup.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Submenu {
    Aspect,
    Quality,
    AudioTracks,
    Subtitles,
}

/// Entries of the context menu: (icon, label). Order matters — the keyboard
/// handler and [`PlayerView::activate_menu_item`] switch on these indices.
pub(crate) const MENU_ITEMS: [(&str, &str); 12] = [
    ("📁", "Abrir archivo…"),
    ("🔗", "Abrir URL / torrent…"),
    ("📋", "Pegar y abrir"),
    ("🎧", "Pistas y subtítulos"),
    ("📐", "Relación de aspecto"),
    ("🎞", "Calidad de YouTube"),
    ("⬇", "Descargar vídeo"),
    ("🔍", "Acercar (zoom +)"),
    ("🔎", "Alejar (zoom −)"),
    ("📊", "Estadísticas"),
    ("❓", "Ayuda"),
    ("🚪", "Salir"),
];

const CONTROLS_HIDE_AFTER: Duration = Duration::from_millis(2500);
const TOAST_LIFETIME: Duration = Duration::from_millis(3000);

/// Entries of the aspect-ratio submenu: (label, value given to mpv).
/// `None` = auto: honour the media's own aspect ratio (and rotation).
pub(crate) const ASPECT_ITEMS: [(&str, Option<&str>); 6] = [
    ("Auto (según el medio)", None),
    ("16:9", Some("16:9")),
    ("4:3", Some("4:3")),
    ("1:1", Some("1:1")),
    ("16:10", Some("16:10")),
    ("2.35:1", Some("2.35:1")),
];

pub(crate) struct PlayerView {
    pub(crate) player: Arc<Player>,
    pub(crate) ui_tx: futures::channel::mpsc::UnboundedSender<UiEvent>,
    pub(crate) focus_handle: FocusHandle,

    /// Cached mirror of [`Player::state`], refreshed on every StateChanged.
    pub(crate) state: State,
    /// The current video frame, ready to display.
    pub(crate) frame: Option<Arc<RenderImage>>,

    pub(crate) overlay: Option<Overlay>,
    pub(crate) show_controls: bool,
    pub(crate) hide_controls_at: Instant,
    pub(crate) toast: Option<(String, Instant)>,

    /// Scratch buffer for the URL / path dialog.
    pub(crate) url_buffer: String,

    /// Last title pushed to the platform window (avoids redundant calls).
    last_title: String,
    /// Selected entry of [`ASPECT_ITEMS`]; 0 = auto (the media's own ratio).
    /// Reset on every new load.
    pub(crate) aspect_choice: usize,
    /// Flyout submenu currently open next to the context menu.
    pub(crate) submenu: Option<Submenu>,
    /// Keyboard-highlighted row in the open submenu (also drives the YouTube
    /// quality chooser).
    pub(crate) submenu_selected: usize,
    /// Latest YouTube probe (title, best audio URL, every selectable video
    /// quality) for the loaded video.
    pub(crate) youtube_probe: Option<youtube::YoutubeProbe>,
    /// Selected quality index inside [`Self::youtube_probe`].
    pub(crate) youtube_quality_choice: usize,
    /// Last render size (physical pixels) sent to the engine; the video is
    /// rendered at window resolution instead of native resolution.
    render_size: (u32, u32),
    /// True while the user is dragging the seek bar.
    pub(crate) seeking: bool,
    /// True while the user is dragging the volume slider.
    pub(crate) volume_dragging: bool,
    /// Where the context menu was triggered (window coordinates); `None`
    /// falls back to the bottom-right corner.
    pub(crate) menu_pos: Option<Point<Pixels>>,
    /// Keyboard-highlighted entry of the context menu.
    pub(crate) menu_selected: usize,
    /// Audio-only URL to attach with `audio-add` once the pending file is
    /// loaded (YouTube: video and audio arrive as separate streams).
    pending_audio: Option<String>,
    /// Bumped on every [`PlayerView::begin_load`]; carried by async load
    /// results so stale ones (user started something newer) are dropped.
    load_gen: u64,
    /// Display-name override for the current media (YouTube title), shown
    /// by [`PlayerView::current_name`] instead of the URL basename.
    pub(crate) media_label: Option<String>,
    /// Where the currently loaded media came from (enables Download).
    pub(crate) source: Option<LoadedSource>,
    /// True while a background download is running.
    pub(crate) downloading: bool,
    /// Label of the running download (shown in the corner status pill).
    pub(crate) download_status: Option<String>,
    /// Active picture-in-picture window, if any.
    pub(crate) pip: Option<pip::PiPState>,
    /// True while the PiP window is being created.
    pub(crate) pip_pending: bool,
}

impl PlayerView {
    pub(crate) fn new(
        player: Arc<Player>,
        ui_tx: futures::channel::mpsc::UnboundedSender<UiEvent>,
        mut ui_rx: futures::channel::mpsc::UnboundedReceiver<UiEvent>,
        initial: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();

        let mut this = Self {
            player,
            ui_tx,
            focus_handle,
            state: State::default(),
            frame: None,
            overlay: None,
            show_controls: true,
            hide_controls_at: Instant::now() + CONTROLS_HIDE_AFTER,
            toast: None,
            url_buffer: String::new(),
            last_title: String::new(),
            aspect_choice: 0,
            submenu: None,
            submenu_selected: 0,
            youtube_probe: None,
            youtube_quality_choice: 0,
            render_size: (0, 0),
            seeking: false,
            volume_dragging: false,
            menu_pos: None,
            menu_selected: 0,
            pending_audio: None,
            load_gen: 0,
            media_label: None,
            source: None,
            downloading: false,
            download_status: None,
            pip: None,
            pip_pending: false,
        };

        // Drive the UI from the engine/helper channel. The future is polled on
        // the main thread; `rx.next().await` yields while idle so input and
        // rendering keep running. When the view is dropped the update fails and
        // the loop ends.
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            while let Some(ev) = ui_rx.next().await {
                if this
                    .update(cx, |view, cx| view.handle_ui_event(ev, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        // Modals capture keystrokes before the global keymap sees them. This
        // interceptor is registered once; it no-ops unless a text/list modal is
        // open (Tracks/Help/Stats let keys fall through to normal actions).
        let weak = cx.weak_entity();
        cx.intercept_keystrokes(move |ev, _window, cx| {
            let Some(view) = weak.upgrade() else { return };
            // `Entity::update` returns the closure's value directly.
            let handled = view.update(cx, |view, cx| match view.overlay {
                Some(Overlay::Url) => {
                    view.handle_url_keystroke(ev, cx);
                    true
                }
                Some(Overlay::Menu) => view.handle_menu_keystroke(ev, cx),
                Some(Overlay::Submenu(kind)) => view.handle_quick_submenu_keystroke(kind, ev, cx),
                Some(Overlay::QualityPicker) => view.handle_quality_picker_keystroke(ev, cx),
                _ => false,
            });
            if handled {
                cx.stop_propagation();
            }
        })
        .detach();

        this.state = this.player.state();
        // Render frames at window resolution from the very first frame.
        this.sync_render_size(window);
        if let Some(src) = initial {
            this.begin_load(&src);
        }
        window.focus(&this.focus_handle, cx);
        this
    }

    /// Tells the engine to render frames at the window's physical pixel size
    /// (only when it changed). mpv scales into that box, so a 4K source in a
    /// 720p window costs ~9x less work than materializing native 4K frames.
    fn sync_render_size(&mut self, window: &Window) {
        // While PiP is active, the PiP view owns the render size.
        if self.pip.is_some() || self.pip_pending {
            return;
        }
        let scale = window.scale_factor().max(0.01);
        let viewport = window.viewport_size();
        let w = (f32::from(viewport.width) * scale).round().max(1.0) as u32;
        let h = (f32::from(viewport.height) * scale).round().max(1.0) as u32;
        let size = (w, h);
        if size != self.render_size {
            self.render_size = size;
            self.player.set_render_size(w, h);
        }
    }

    // -- event handling ----------------------------------------------------

    fn handle_ui_event(&mut self, ev: UiEvent, cx: &mut Context<Self>) {
        match ev {
            UiEvent::Engine(ev) => self.handle_engine_event(ev, cx),
            UiEvent::Tick(now) => self.handle_tick(now, cx),
            UiEvent::Toast(msg) => {
                self.toast = Some((msg, Instant::now()));
                cx.notify();
            }
            UiEvent::FilePicked(path) => {
                self.begin_load(&path);
                cx.notify();
            }
            UiEvent::YoutubeProbed(generation, result) => {
                // A newer load may have started while we were probing;
                // dropping the stale result avoids hijacking it.
                if generation != self.load_gen {
                    return;
                }
                match result {
                    Ok(probe) => {
                        log::info!(
                            "YouTube: {} calidad(es) para {:?}",
                            probe.qualities.len(),
                            probe.title
                        );
                        self.media_label = probe.title.clone();
                        self.youtube_quality_choice = 0;
                        self.submenu_selected = 0;
                        self.youtube_probe = Some(probe);
                        self.overlay = Some(Overlay::QualityPicker);
                        self.activity(cx);
                        cx.notify();
                    }
                    Err(err) => {
                        log::warn!("YouTube: {err}");
                        self.set_toast(format!("YouTube: {err}"));
                        cx.notify();
                    }
                }
            }
            UiEvent::DownloadProgress(msg) => {
                self.download_status = Some(msg);
                cx.notify();
            }
            UiEvent::DownloadFinished(result) => {
                self.downloading = false;
                self.download_status = None;
                match result {
                    Ok(path) => {
                        log::info!("descarga completada: {path}");
                        self.set_toast(format!("Descarga completada: {path}"));
                    }
                    Err(err) => {
                        log::warn!("descarga fallida: {err}");
                        self.set_toast(format!("Descarga fallida: {err}"));
                    }
                }
                cx.notify();
            }
        }
    }

    fn handle_engine_event(&mut self, ev: Event, cx: &mut Context<Self>) {
        match ev {
            Event::Frame(frame) => {
                if let Some(img) = frame_to_render_image(&frame) {
                    self.frame = Some(img.clone());
                    if let Some(pip) = &self.pip {
                        pip.view.update(cx, |view, cx| {
                            view.set_frame(Some(img));
                            cx.notify();
                        });
                    }
                }
                cx.notify();
            }
            Event::StateChanged => {
                self.state = self.player.state();
                cx.notify();
            }
            Event::FileLoaded => {
                self.state = self.player.state();
                // YouTube: the audio-only stream is attached as an external
                // track now that the (video-only) file is loaded. mpv keeps
                // both streams in sync by itself. `audio-file` is NOT an
                // option settable through the API — it is a CLI/config-only
                // alias — so `audio-add` is the only runtime path.
                if let Some(audio) = self.pending_audio.take() {
                    log::info!("adjuntando pista de audio externa (YouTube)");
                    self.player.raw_command(&["audio-add", &audio]);
                }
                let name = self.current_name();
                self.set_toast(format!("Reproduciendo: {name}"));
                cx.notify();
            }
            Event::EndFile { eof } => {
                if eof {
                    self.set_toast("Reproducción finalizada".to_string());
                }
                cx.notify();
            }
            Event::Error(msg) => {
                self.set_toast(format!("Error: {msg}"));
                cx.notify();
            }
            Event::Log { .. } => {}
        }
    }

    fn handle_tick(&mut self, now: Instant, cx: &mut Context<Self>) {
        let mut dirty = false;

        // Auto-hide the controls while playing with no modal open.
        if self.show_controls
            && now >= self.hide_controls_at
            && !self.state.paused
            && self.overlay.is_none()
            && self.state.file_loaded
        {
            self.show_controls = false;
            dirty = true;
        }

        // Expire the toast.
        if let Some((_, at)) = self.toast {
            if now.duration_since(at) > TOAST_LIFETIME {
                self.toast = None;
                dirty = true;
            }
        }

        if dirty {
            cx.notify();
        }
    }

    /// Called on any user activity: reveal the controls and (re)start the
    /// auto-hide timer.
    pub(crate) fn activity(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.hide_controls_at = now + CONTROLS_HIDE_AFTER;
        if !self.show_controls {
            self.show_controls = true;
            cx.notify();
        }
    }

    fn set_toast(&mut self, msg: String) {
        self.toast = Some((msg, Instant::now()));
    }

    // -- helpers -----------------------------------------------------------

    /// Display name for the current media (title, else file name, else path).
    fn current_name(&self) -> String {
        if let Some(t) = &self.media_label {
            return t.clone();
        }
        if let Some(t) = &self.state.media_title {
            return t.clone();
        }
        if let Some(p) = &self.state.path {
            return PathBuf::from(p)
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.clone());
        }
        "PlayNow".to_string()
    }

    fn window_title(&self) -> String {
        let name = self.current_name();
        if name == "PlayNow" {
            "PlayNow".to_string()
        } else {
            format!("{name} — PlayNow")
        }
    }

    /// Whether the control bar should be visible right now.
    fn controls_visible(&self) -> bool {
        self.show_controls || self.state.paused || self.overlay.is_some() || !self.state.file_loaded
    }

    /// Start loading a source: a local file, a YouTube URL, a magnet link or a
    /// .torrent path. YouTube probing/torrent resolution happens on a helper
    /// thread.
    pub(crate) fn begin_load(&mut self, source: &str) {
        let source = source.trim();
        if source.is_empty() {
            return;
        }

        // Any new load invalidates pending async results (YouTube probes,
        // torrent metadata), the state derived from the previous media and
        // any open menu / chooser of the previous source.
        self.load_gen += 1;
        self.pending_audio = None;
        self.media_label = None;
        self.youtube_probe = None;
        self.youtube_quality_choice = 0;
        self.submenu = None;
        if matches!(
            self.overlay,
            Some(Overlay::Menu) | Some(Overlay::Submenu(_)) | Some(Overlay::QualityPicker)
        ) {
            self.overlay = None;
        }
        // Aspect ratio starts at auto (the media's own ratio) for every load.
        self.aspect_choice = 0;
        self.player.set_aspect(None);

        // Torrent: magnet link or a path to a .torrent file.
        if source.starts_with("magnet:") || source.ends_with(".torrent") {
            self.source = Some(LoadedSource::Torrent(source.to_string()));
            self.load_torrent(source);
            return;
        }

        // YouTube: probe the available qualities first; the quality chooser
        // opens as soon as the probe answers.
        if youtube::is_youtube_url(source) {
            self.source = Some(LoadedSource::Youtube(source.to_string()));
            self.probe_youtube(source);
            return;
        }

        // Everything else (local paths, plain http(s) streams, …) goes straight
        // to mpv, which handles a wide range of protocols and containers.
        self.source = Some(LoadedSource::Other);
        self.set_toast(format!("Cargando: {source}"));
        self.player.load(source);
    }

    /// Download the currently loaded YouTube video or torrent to the user's
    /// videos folder (`$XDG_VIDEOS_DIR/PlayNow`) on a background thread/task.
    pub(crate) fn download_current(&mut self, cx: &mut Context<Self>) {
        if self.downloading {
            self.set_toast("Ya hay una descarga en curso".to_string());
            cx.notify();
            return;
        }
        match self.source.clone() {
            Some(LoadedSource::Youtube(url)) => {
                self.downloading = true;
                self.download_status = Some("YouTube: resolviendo…".to_string());
                crate::download::download_youtube(&url, self.ui_tx.clone());
            }
            Some(LoadedSource::Torrent(source)) => {
                self.downloading = true;
                self.download_status = Some("Torrent: iniciando…".to_string());
                torrent::download(&source, self.ui_tx.clone());
            }
            _ => {
                self.set_toast(
                    "Descargar vídeo solo está disponible para YouTube y torrents".to_string(),
                );
            }
        }
        self.activity(cx);
        cx.notify();
    }

    /// Toggle the picture-in-picture mini window. While it is open the video
    /// is rendered at the PiP window's resolution and shown there; clicking
    /// the icon again (or double/right clicking the PiP window) closes it.
    pub(crate) fn toggle_pip(&mut self, cx: &mut Context<Self>) {
        if let Some(pip) = self.pip.take() {
            let _ = pip
                .handle
                .update(cx, |_, window, _| window.remove_window());
            self.render_size = (0, 0);
            self.activity(cx);
            cx.notify();
            return;
        }
        if self.pip_pending {
            return;
        }
        if self.frame.is_none() {
            self.set_toast("Nada que mostrar en PiP todavía".to_string());
            cx.notify();
            return;
        }
        self.pip_pending = true;
        let player = self.player.clone();
        let frame = self.frame.clone();
        let weak = cx.weak_entity();
        let pip_view = cx.new(|_| pip::PipView::new(player, frame, weak));
        let pip_size = pip::pip_size(&self.state);
        let display_bounds = cx.primary_display().map(|d| d.bounds());
        let use_layer_shell = pip::wayland_session();
        let ui_tx = self.ui_tx.clone();
        let view_for_window = pip_view.clone();
        let layer_options = pip::pip_window_options(true, pip_size, display_bounds);
        let popup_options = pip::pip_window_options(false, pip_size, display_bounds);
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let build_view = view_for_window.clone();
            let task = cx.update(|cx| {
                cx.open_window(layer_options, move |_window, _cx| build_view.clone())
            });
            let mut result = task.await;
            if result.is_err() && use_layer_shell {
                // No layer-shell support: fall back to a popup window.
                let build_view = view_for_window.clone();
                let task = cx.update(|cx| {
                    cx.open_window(popup_options, move |_window, _cx| build_view.clone())
                });
                result = task.await;
            }
            match result {
                Ok(handle) => {
                    let _ = this.update(cx, |view, cx| {
                        view.pip_pending = false;
                        view.pip = Some(pip::PiPState {
                            view: pip_view,
                            handle,
                        });
                        view.render_size = (0, 0);
                        view.activity(cx);
                        cx.notify();
                    });
                }
                Err(e) => {
                    log::warn!("no se pudo abrir PiP: {e:#}");
                    let _ = ui_tx.unbounded_send(UiEvent::Toast(format!(
                        "No se pudo abrir PiP: {e}"
                    )));
                    let _ = this.update(cx, |view, cx| {
                        view.pip_pending = false;
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// Called when the PiP window closes itself (double/right click).
    pub(crate) fn pip_closed(&mut self, cx: &mut Context<Self>) {
        self.pip = None;
        self.pip_pending = false;
        // Force the main window to resend its render size on the next frame.
        self.render_size = (0, 0);
        self.activity(cx);
        cx.notify();
    }

    /// Probe a YouTube URL (qualities + metadata) on a helper thread; the
    /// result arrives as [`UiEvent::YoutubeProbed`] and opens the chooser.
    fn probe_youtube(&mut self, url: &str) {
        let ui_tx = self.ui_tx.clone();
        let url = url.to_string();
        let generation = self.load_gen;
        self.set_toast("Detectando vídeo de YouTube…".to_string());
        let spawned = std::thread::Builder::new()
            .name("youtube-probe".into())
            .spawn(move || {
                let result = youtube::probe(&url).map_err(|e| format!("{e:#}"));
                let _ = ui_tx.unbounded_send(UiEvent::YoutubeProbed(generation, result));
            });
        if spawned.is_err() {
            self.set_toast("No se pudo iniciar la detección de YouTube".to_string());
        }
    }

    fn load_torrent(&mut self, source: &str) {
        self.set_toast("Resolviendo torrent…".to_string());
        torrent::load(source, self.player.clone(), self.ui_tx.clone());
    }

    pub(crate) fn open_url_dialog(&mut self, cx: &mut Context<Self>) {
        self.url_buffer.clear();
        self.overlay = Some(Overlay::Url);
        cx.notify();
    }

    /// Opens the native file chooser (xdg-desktop-portal → kdialog → zenity)
    /// on a helper thread; the picked path arrives as [`UiEvent::FilePicked`].
    pub(crate) fn open_file_dialog(&mut self) {
        let start = self
            .state
            .path
            .as_deref()
            .map(PathBuf::from)
            .and_then(|p| p.parent().map(|d| d.to_path_buf()));
        crate::native_dialog::open(self.ui_tx.clone(), start.as_deref());
    }

    pub(crate) fn close_overlay(&mut self, cx: &mut Context<Self>) {
        self.overlay = None;
        self.submenu = None;
        cx.notify();
    }

    pub(crate) fn select_track(&mut self, kind: TrackKind, id: i64, cx: &mut Context<Self>) {
        self.player.select_track(kind, id);
        cx.notify();
    }

    // -- submenus ------------------------------------------------------------

    pub(crate) fn submenu_title(kind: Submenu) -> &'static str {
        match kind {
            Submenu::Aspect => "Relación de aspecto",
            Submenu::Quality => "Calidad de YouTube",
            Submenu::AudioTracks => "Pista de audio",
            Submenu::Subtitles => "Subtítulos",
        }
    }

    fn submenu_track_kind(kind: Submenu) -> Option<TrackKind> {
        match kind {
            Submenu::AudioTracks => Some(TrackKind::Audio),
            Submenu::Subtitles => Some(TrackKind::Subtitle),
            _ => None,
        }
    }

    /// Rows of a submenu as `(label, is_current)`.
    pub(crate) fn submenu_rows(&self, kind: Submenu) -> Vec<(String, bool)> {
        match kind {
            Submenu::Aspect => ASPECT_ITEMS
                .iter()
                .enumerate()
                .map(|(i, (label, _))| (label.to_string(), i == self.aspect_choice))
                .collect(),
            Submenu::Quality => self
                .youtube_probe
                .as_ref()
                .map(|p| {
                    p.qualities
                        .iter()
                        .enumerate()
                        .map(|(i, q)| (q.label.clone(), i == self.youtube_quality_choice))
                        .collect()
                })
                .unwrap_or_default(),
            Submenu::AudioTracks | Submenu::Subtitles => {
                let tk = Self::submenu_track_kind(kind).unwrap_or(TrackKind::Audio);
                let selected = match tk {
                    TrackKind::Audio => self.state.aid,
                    TrackKind::Subtitle => self.state.sid,
                    TrackKind::Video => 0,
                };
                let mut rows = vec![("Ninguno".to_string(), selected <= 0)];
                for t in self.state.tracks_of(tk) {
                    rows.push((crate::overlays::track_label(t), t.id == selected));
                }
                rows
            }
        }
    }

    pub(crate) fn submenu_len(&self, kind: Submenu) -> usize {
        self.submenu_rows(kind).len()
    }

    fn current_submenu_index(&self, kind: Submenu) -> usize {
        self.submenu_rows(kind)
            .iter()
            .position(|(_, current)| *current)
            .unwrap_or(0)
    }

    /// Open the flyout submenu next to the (already open) context menu.
    pub(crate) fn open_submenu(&mut self, kind: Submenu, cx: &mut Context<Self>) {
        self.submenu = Some(kind);
        self.submenu_selected = self.current_submenu_index(kind);
        self.activity(cx);
        cx.notify();
    }

    /// Open the aspect-ratio submenu: the context menu is shown with the
    /// submenu expanded next to it (no separate screen).
    pub(crate) fn open_aspect_menu(&mut self, cx: &mut Context<Self>) {
        self.overlay = Some(Overlay::Menu);
        self.submenu = Some(Submenu::Aspect);
        self.menu_selected = 4;
        self.submenu_selected = self.current_submenu_index(Submenu::Aspect);
        self.activity(cx);
        cx.notify();
    }

    /// Open a standalone submenu popup anchored above the quick-access icons.
    pub(crate) fn open_quick_submenu(&mut self, kind: Submenu, cx: &mut Context<Self>) {
        self.submenu = None;
        self.submenu_selected = self.current_submenu_index(kind);
        self.overlay = Some(Overlay::Submenu(kind));
        self.activity(cx);
        cx.notify();
    }

    /// Activate the submenu row at `index` for `kind`.
    pub(crate) fn activate_submenu_item(
        &mut self,
        kind: Submenu,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        match kind {
            Submenu::Aspect => self.choose_aspect(index, cx),
            Submenu::Quality => self.choose_youtube_quality(index, cx),
            Submenu::AudioTracks | Submenu::Subtitles => {
                let tk = Self::submenu_track_kind(kind).unwrap_or(TrackKind::Audio);
                let id = if index == 0 {
                    0
                } else {
                    self.state
                        .tracks_of(tk)
                        .nth(index - 1)
                        .map(|t| t.id)
                        .unwrap_or(0)
                };
                let label = self
                    .submenu_rows(kind)
                    .get(index)
                    .map(|(l, _)| l.clone())
                    .unwrap_or_default();
                self.player.select_track(tk, id);
                self.submenu = None;
                self.overlay = None;
                self.set_toast(format!("{}: {label}", Self::submenu_title(kind)));
                self.activity(cx);
                cx.notify();
            }
        }
    }

    /// Applies the aspect-ratio submenu entry at `index` and closes the
    /// submenu. Index 0 is auto (the media's own ratio).
    pub(crate) fn choose_aspect(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(&(label, value)) = ASPECT_ITEMS.get(index) else {
            return;
        };
        self.aspect_choice = index;
        self.submenu_selected = index;
        self.player.set_aspect(value);
        self.submenu = None;
        self.overlay = None;
        self.set_toast(format!("Relación de aspecto: {label}"));
        self.activity(cx);
        cx.notify();
    }

    /// Start playing the probed YouTube video at quality `index`.
    pub(crate) fn choose_youtube_quality(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some((url, audio, label)) = self.youtube_probe.as_ref().and_then(|probe| {
            probe
                .qualities
                .get(index)
                .map(|q| (q.url.clone(), probe.audio_url.clone(), q.label.clone()))
        }) else {
            return;
        };
        self.youtube_quality_choice = index;
        self.submenu_selected = index;
        self.pending_audio = audio;
        self.player.load(&url);
        self.submenu = None;
        self.overlay = None;
        self.set_toast(format!("Calidad: {label}"));
        self.activity(cx);
        cx.notify();
    }

    /// Label of the currently chosen aspect ratio (shown in stats).
    pub(crate) fn aspect_label(&self) -> &'static str {
        ASPECT_ITEMS[self.aspect_choice.min(ASPECT_ITEMS.len() - 1)].0
    }

    // -- modal keystroke handling -----------------------------------------
    fn handle_url_keystroke(&mut self, ev: &KeystrokeEvent, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        match key {
            "escape" => self.close_overlay(cx),
            "enter" => {
                let url = self.url_buffer.trim().to_string();
                self.close_overlay(cx);
                if !url.is_empty() {
                    self.begin_load(&url);
                }
            }
            "backspace" => {
                self.url_buffer.pop();
                cx.notify();
            }
            "v" if ev.keystroke.modifiers.control => {
                // Ctrl+V pastes into the URL field being edited.
                if let Some(text) = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .map(|s| s.trim().to_string())
                {
                    self.url_buffer.push_str(&text);
                    cx.notify();
                }
            }
            _ => {
                // Prefer the composed character (handles shift, accents, …).
                if let Some(c) = ev.keystroke.key_char.as_deref() {
                    if c.chars().next().is_some_and(|ch| !ch.is_control()) {
                        self.url_buffer.push_str(c);
                        cx.notify();
                    }
                }
            }
        }
    }

    /// Move the highlighted row of a submenu/list by `delta`.
    fn move_submenu_selection(&mut self, kind: Submenu, delta: i32, cx: &mut Context<Self>) {
        let len = self.submenu_len(kind);
        if len == 0 {
            return;
        }
        let cur = self.submenu_selected.min(len - 1) as i32;
        let next = (cur + delta).clamp(0, len as i32 - 1) as usize;
        if next != self.submenu_selected {
            self.submenu_selected = next;
            cx.notify();
        }
    }

    fn handle_quick_submenu_keystroke(
        &mut self,
        kind: Submenu,
        ev: &KeystrokeEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        match ev.keystroke.key.as_str() {
            "escape" => {
                self.close_overlay(cx);
                true
            }
            "up" => {
                self.move_submenu_selection(kind, -1, cx);
                true
            }
            "down" => {
                self.move_submenu_selection(kind, 1, cx);
                true
            }
            "enter" => {
                let index = self.submenu_selected;
                self.activate_submenu_item(kind, index, cx);
                true
            }
            _ => false,
        }
    }

    fn handle_quality_picker_keystroke(
        &mut self,
        ev: &KeystrokeEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        match ev.keystroke.key.as_str() {
            "escape" => {
                self.close_overlay(cx);
                true
            }
            "up" => {
                self.move_submenu_selection(Submenu::Quality, -1, cx);
                true
            }
            "down" => {
                self.move_submenu_selection(Submenu::Quality, 1, cx);
                true
            }
            "enter" => {
                let index = self.submenu_selected;
                self.choose_youtube_quality(index, cx);
                true
            }
            _ => false,
        }
    }

    fn handle_menu_keystroke(&mut self, ev: &KeystrokeEvent, cx: &mut Context<Self>) -> bool {
        let key = ev.keystroke.key.as_str();
        if let Some(kind) = self.submenu {
            match key {
                "escape" | "left" => {
                    self.submenu = None;
                    cx.notify();
                    return true;
                }
                "up" => {
                    self.move_submenu_selection(kind, -1, cx);
                    return true;
                }
                "down" => {
                    self.move_submenu_selection(kind, 1, cx);
                    return true;
                }
                "enter" => {
                    let index = self.submenu_selected;
                    self.activate_submenu_item(kind, index, cx);
                    return true;
                }
                _ => return false,
            }
        }
        match key {
            "escape" => {
                self.close_overlay(cx);
                true
            }
            "up" => {
                if self.menu_selected > 0 {
                    self.menu_selected -= 1;
                    cx.notify();
                }
                true
            }
            "down" => {
                if self.menu_selected + 1 < MENU_ITEMS.len() {
                    self.menu_selected += 1;
                    cx.notify();
                }
                true
            }
            "right" => {
                if matches!(self.menu_selected, 4 | 5) {
                    let index = self.menu_selected;
                    self.activate_menu_item(index, cx);
                    true
                } else {
                    false
                }
            }
            "enter" => {
                let index = self.menu_selected;
                self.activate_menu_item(index, cx);
                true
            }
            // Anything else (e.g. Ctrl+V) falls through to the global keymap.
            _ => false,
        }
    }

    // -- context menu -------------------------------------------------------

    /// Open the context menu at `pos` (window coordinates), or close it if it
    /// is already open. Other modals take precedence and are left untouched.
    pub(crate) fn open_menu(&mut self, pos: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        match self.overlay {
            Some(Overlay::Menu) => {
                self.close_overlay(cx);
                return;
            }
            Some(_) => return,
            None => {}
        }
        self.menu_pos = pos;
        self.menu_selected = 0;
        self.overlay = Some(Overlay::Menu);
        self.activity(cx);
        cx.notify();
    }

    /// Run the context-menu entry at `index` (see [`MENU_ITEMS`]).
    pub(crate) fn activate_menu_item(&mut self, index: usize, cx: &mut Context<Self>) {
        match index {
            0 => {
                self.close_overlay(cx);
                self.open_file_dialog();
            }
            1 => {
                self.close_overlay(cx);
                self.open_url_dialog(cx);
            }
            2 => self.paste_from_clipboard(cx),
            3 => {
                self.submenu = None;
                self.overlay = Some(Overlay::Tracks);
                cx.notify();
            }
            4 => self.open_submenu(Submenu::Aspect, cx),
            5 => {
                if self.youtube_probe.is_some() {
                    self.open_submenu(Submenu::Quality, cx);
                } else {
                    self.submenu = None;
                    self.close_overlay(cx);
                    self.set_toast(
                        "La calidad solo está disponible para vídeos de YouTube".to_string(),
                    );
                    cx.notify();
                }
            }
            6 => {
                self.close_overlay(cx);
                self.download_current(cx);
            }
            7 => {
                self.close_overlay(cx);
                self.player.zoom_delta(0.1);
                self.activity(cx);
                cx.notify();
            }
            8 => {
                self.close_overlay(cx);
                self.player.zoom_delta(-0.1);
                self.activity(cx);
                cx.notify();
            }
            9 => {
                self.submenu = None;
                self.overlay = Some(Overlay::Stats);
                cx.notify();
            }
            10 => {
                self.submenu = None;
                self.overlay = Some(Overlay::Help);
                cx.notify();
            }
            _ => cx.quit(),
        }
    }

    // -- clipboard / drag-and-drop ------------------------------------------

    /// Paste the clipboard text and open it as media. When the URL dialog is
    /// open the text goes into its buffer instead.
    fn paste_from_clipboard(&mut self, cx: &mut Context<Self>) {
        let text = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        match text {
            Some(text) => {
                if self.overlay == Some(Overlay::Url) {
                    self.url_buffer.push_str(&text);
                } else {
                    self.close_overlay(cx);
                    self.begin_load(&text);
                }
            }
            None => self.set_toast("El portapapeles está vacío".to_string()),
        }
        self.activity(cx);
        cx.notify();
    }
}

/// Wrap a rendered BGRA frame in a GPUI [`RenderImage`].
///
/// GPUI's image atlas consumes bytes in BGRA order (it swizzles to RGBA only
/// when the adapter lacks a BGRA texture format), and the engine renders
/// exactly that layout, so the pixel buffer is moved — not copied — into the
/// `image::RgbaImage` wrapper. Only the `Vec` allocation is shared-cloned.
fn frame_to_render_image(frame: &Arc<VideoFrame>) -> Option<Arc<RenderImage>> {
    let buffer = image::RgbaImage::from_raw(frame.width, frame.height, frame.data.clone())?;
    let gpui_frame = image::Frame::new(buffer);
    Some(Arc::new(RenderImage::new(smallvec::smallvec![gpui_frame])))
}

impl Render for PlayerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Keep the engine rendering at the current window resolution.
        self.sync_render_size(window);

        // Keep the platform title in sync with the media name.
        let title = self.window_title();
        if title != self.last_title {
            window.set_window_title(&title);
            self.last_title = title;
        }

        let show_controls = self.controls_visible();
        let has_overlay = self.overlay.is_some();

        // Build the tree imperatively: the control/overlay subtrees need
        // `window`/`cx`, which is awkward to capture in `.when(...)` closures.
        let mut root = div()
            .track_focus(&self.focus_handle)
            .key_context("Player")
            .size_full()
            .relative()
            .bg(black())
            .overflow_hidden()
            .on_mouse_move(cx.listener(|this, _ev, _window, cx| this.activity(cx)))
            // Right-click anywhere opens the context menu.
            .on_mouse_down(MouseButton::Right, cx.listener(|this, ev: &MouseDownEvent, _w, cx| {
                this.open_menu(Some(ev.position), cx);
            }))
            // Drag-and-drop: open the dropped file (or .torrent) directly.
            // IMPORTANT: gpui translates external file drops into an internal
            // drag whose value is `ExternalPaths` (see window.rs: Entered →
            // active_drag, Submit → MouseUp). The `on_drop` listener fires
            // only when its type parameter matches the dragged value's
            // TypeId — a `&FileDropEvent` listener would never match and be
            // silently skipped.
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _w, cx| {
                log::info!("external drop: {} path(s)", paths.paths().len());
                match paths.paths().first() {
                    Some(path) => {
                        let source = path.to_string_lossy().into_owned();
                        this.begin_load(&source);
                    }
                    None => this.set_toast("El archivo arrastrado no es una ruta local".to_string()),
                }
                this.activity(cx);
                cx.notify();
            }));

        // Mouse wheel adjusts the volume — except while a modal is open,
        // where the wheel belongs to the list/panel underneath.
        if self.overlay.is_none() {
            root = root.on_scroll(cx.listener(|this, ev: &ScrollEvent, _w, cx| {
                let dy = match ev.delta {
                    ScrollDelta::Pixels(p) => f32::from(p.y) / 40.0,
                    ScrollDelta::Lines(p) => p.y,
                };
                if dy != 0.0 {
                    // Scroll up (negative dy) raises the volume.
                    this.player.volume_delta((-dy * 2.5) as f64);
                    this.activity(cx);
                    cx.notify();
                }
            }));
        }

        root = root.child(self.render_video(cx));
        if show_controls {
            root = root.child(self.render_controls(window, cx));
        }
        if has_overlay {
            root = root.child(self.render_overlay(window, cx));
        }
        if self.download_status.is_some() {
            root = root.child(self.render_download_status());
        }
        if self.toast.is_some() {
            root = root.child(self.render_toast());
        }

        Self::bind_actions(root, cx)
    }
}

impl PlayerView {
    /// The video surface: the latest decoded frame, letterboxed to fit.
    /// Double-clicking it toggles fullscreen.
    fn render_video(&self, cx: &mut Context<Self>) -> AnyElement {
        let video = match &self.frame {
            Some(image) => img(image.clone())
                .object_fit(ObjectFit::Contain)
                .size_full()
                .into_any_element(),
            None => div().size_full().bg(black()).into_any_element(),
        };
        div()
            .size_full()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    if ev.click_count >= 2 {
                        window.toggle_fullscreen();
                        this.activity(cx);
                        cx.notify();
                    }
                }),
            )
            .child(video)
            .into_any_element()
    }

    /// Attach the global action handlers to the root div. Kept separate from
    /// `render` to keep it readable.
    fn bind_actions(div: Div, cx: &mut Context<Self>) -> Div {
        div
            .on_action(cx.listener(|this, _: &crate::TogglePlay, _w, cx| {
                this.player.play_pause();
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::SeekBackward, _w, cx| {
                this.player.seek_relative(-10.0);
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::SeekForward, _w, cx| {
                this.player.seek_relative(10.0);
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::VolumeUp, _w, cx| {
                this.player.volume_delta(2.0);
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::VolumeDown, _w, cx| {
                this.player.volume_delta(-2.0);
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::Paste, _w, cx| {
                this.paste_from_clipboard(cx);
            }))
            .on_action(cx.listener(|this, _: &crate::ShowMenu, _w, cx| {
                this.open_menu(None, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::ToggleMute, _w, cx| {
                this.player.toggle_mute();
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|_this, _: &crate::ToggleFullscreen, window, _cx| {
                window.toggle_fullscreen();
            }))
            .on_action(cx.listener(|this, _: &crate::Snapshot, _w, cx| {
                this.take_snapshot();
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::ShowTracks, _w, cx| {
                this.overlay = Some(Overlay::Tracks);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::OpenFile, _w, cx| {
                this.open_file_dialog();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::OpenUrl, _w, cx| {
                this.open_url_dialog(cx);
            }))
            .on_action(cx.listener(|this, _: &crate::ShowAspect, _w, cx| {
                this.open_aspect_menu(cx);
            }))
            .on_action(cx.listener(|this, _: &crate::DownloadVideo, _w, cx| {
                this.download_current(cx);
            }))
            .on_action(cx.listener(|this, _: &crate::ZoomIn, _w, cx| {
                this.player.zoom_delta(0.1);
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::ZoomOut, _w, cx| {
                this.player.zoom_delta(-0.1);
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::FrameBack, _w, cx| {
                this.player.frame_step(-1);
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::FrameForward, _w, cx| {
                this.player.frame_step(1);
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::SpeedDown, _w, cx| {
                this.player.speed_delta(-0.1);
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::SpeedUp, _w, cx| {
                this.player.speed_delta(0.1);
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::ResetSpeed, _w, cx| {
                this.player.set_speed(1.0);
                this.set_toast("Velocidad: 1.00x".to_string());
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::ToggleStats, _w, cx| {
                this.overlay = if this.overlay == Some(Overlay::Stats) {
                    None
                } else {
                    Some(Overlay::Stats)
                };
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::ShowHelp, _w, cx| {
                this.overlay = Some(Overlay::Help);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::CloseOverlay, _w, cx| {
                if this.overlay.is_some() {
                    this.close_overlay(cx);
                }
            }))
            .on_action(cx.listener(|_this, _: &crate::Quit, _w, cx| {
                cx.quit();
            }))
    }

    fn take_snapshot(&self) {
        // Use the engine's retained last frame (BGRA) and encode a PNG on a
        // helper thread so the UI never blocks on image encoding.
        let Some(frame) = self.player.last_frame() else {
            let _ = self
                .ui_tx
                .unbounded_send(UiEvent::Toast("Nada que capturar todavía".into()));
            return;
        };
        let dir = crate::snapshot::snapshot_dir();
        let ui_tx = self.ui_tx.clone();
        std::thread::Builder::new()
            .name("snapshot".into())
            .spawn(move || match crate::snapshot::write(&dir, &frame) {
                Ok(path) => {
                    let _ = ui_tx.unbounded_send(UiEvent::Toast(format!(
                        "Captura guardada: {}",
                        path.display()
                    )));
                }
                Err(e) => {
                    let _ =
                        ui_tx.unbounded_send(UiEvent::Toast(format!("Error al guardar: {e}")));
                }
            })
            .ok();
    }
}