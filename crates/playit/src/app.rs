//! The root GPUI view: owns the mpv engine handle, renders video frames,
//! drives the controls/overlays and translates engine events into UI state.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use gpui::prelude::*;
use gpui::*;
use mpv_engine::{Event, Player, State, TrackKind, VideoFrame};

use crate::{pip, playlist, positions, shortcuts, torrent, youtube};

/// Events delivered to the UI thread. The engine forwards [`Event`]s through
/// the same channel as a low-frequency tick (for control auto-hide / toast
/// expiry) and transient toast messages produced by helper threads.
pub(crate) enum UiEvent {
    Engine(Event),
    Tick(Instant),
    Toast(String),
    /// A path chosen by the native file chooser (portal/kdialog/zenity).
    FilePicked(String),
    /// A path chosen to be appended to the playlist.
    PlaylistFilePicked(String),
    /// Result of fetching a remote M3U/M3U8/PLS playlist: (load generation,
    /// url, entries or `None` for HLS content that mpv should play).
    PlaylistFetched(
        u64,
        String,
        Result<Option<Vec<playlist::PlaylistEntry>>, String>,
    ),
    /// A YouTube URL was probed on the helper thread: (load generation,
    /// result). The generation guards against stale results — if the user
    /// started another load while the probe was in flight, the UI thread
    /// ignores the event.
    YoutubeProbed(u64, Result<youtube::YoutubeProbe, String>),
    /// Download progress label shown in the progress panel.
    DownloadProgress(String),
    /// Generation-tagged variant of [`Self::DownloadProgress`] used by the
    /// UI: events from a cancelled download are ignored.
    DownloadProgressFor(u64, String),
    /// A download finished: `Ok(path)` on success, `Err(message)` otherwise.
    DownloadFinished(Result<String, String>),
    /// Generation-tagged variant of [`Self::DownloadFinished`].
    DownloadFinishedFor(u64, Result<String, String>),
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
    Stats,
    Url,
    /// Context menu (right-click, menu button, Shift+F10). May show a flyout
    /// submenu next to it ([`PlayerView::submenu`]).
    Menu,
    /// Standalone list popup anchored above the quick-access icons.
    Submenu(Submenu),
    /// YouTube quality chooser shown when a YouTube URL is detected.
    QualityPicker,
    /// "Continue from where you left / start over" dialog.
    Resume,
    /// About / app information.
    About,
    /// Shortcut editor dialog (list + capture + reset).
    Shortcuts,
}

/// Lists that can be shown as a flyout submenu or a quick popup.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Submenu {
    Aspect,
    Quality,
    AudioTracks,
    Subtitles,
    Zoom,
    Playlist,
}

/// Entries of the context menu: (icon, label). Order matters — the keyboard
/// handler and [`PlayerView::activate_menu_item`] switch on these indices.
pub(crate) const MENU_ITEMS: [(&str, &str); 13] = [
    ("📁", "Abrir archivo…"),
    ("🔗", "Abrir URL / torrent…"),
    ("🔊", "Audio"),
    ("💬", "Subtítulos"),
    ("📐", "Relación de aspecto"),
    ("🎞", "Calidad de YouTube"),
    ("📃", "Lista de reproducción"),
    ("🔍", "Zoom"),
    ("⌨", "Atajos de teclado"),
    ("⬇", "Descargar vídeo"),
    ("📊", "Estadísticas"),
    ("ℹ", "Información de PlayIt"),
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
    /// Label of the running download (shown in the progress panel).
    pub(crate) download_status: Option<String>,
    /// Fraction (0.0–1.0) parsed from the latest progress label, when known.
    pub(crate) download_progress: Option<f32>,
    /// When the running download started (drives the indeterminate bar).
    pub(crate) download_started: Option<Instant>,
    /// Cancellation handle of the running download, if any.
    pub(crate) download_cancel: Option<crate::download::CancelToken>,
    /// Bumped when a download starts or is cancelled; late events with an
    /// older generation are ignored.
    download_gen: u64,
    /// Active picture-in-picture window, if any.
    pub(crate) pip: Option<pip::PiPState>,
    /// True while the PiP window is being created.
    pub(crate) pip_pending: bool,
    /// Playlist entries (from M3U/M3U8 files, multi-file drops or the
    /// playlist submenu).
    pub(crate) playlist: Vec<playlist::PlaylistEntry>,
    /// Index of the playlist entry currently playing (`None` when the media
    /// was opened outside the playlist or the list finished).
    pub(crate) playlist_index: Option<usize>,
    /// Keyboard shortcuts parallel to [`shortcuts::SHORTCUTS`].
    pub(crate) shortcut_keys: Vec<String>,
    /// Index of the shortcut currently being re-captured, if any.
    pub(crate) capture_shortcut: Option<usize>,
    /// Remembered playback positions.
    pub(crate) positions: positions::PositionStore,
    /// Key under which the current media's position is remembered.
    pub(crate) playback_key: Option<String>,
    /// Position to seek to automatically after the next load (e.g. when the
    /// YouTube quality is changed while playing).
    pub(crate) pending_resume: Option<f64>,
    /// Saved position offered in the resume dialog.
    pub(crate) resume_position: Option<f64>,
    /// Highlighted option in the resume dialog (0 = continuar, 1 = reiniciar).
    pub(crate) resume_selected: usize,
    /// Last position written to the positions file (throttles disk writes).
    last_saved_pos: f64,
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
            download_progress: None,
            download_started: None,
            download_cancel: None,
            download_gen: 0,
            pip: None,
            pip_pending: false,
            playlist: Vec::new(),
            playlist_index: None,
            shortcut_keys: shortcuts::load_keys(),
            capture_shortcut: None,
            positions: positions::PositionStore::load(),
            playback_key: None,
            pending_resume: None,
            resume_position: None,
            resume_selected: 0,
            last_saved_pos: 0.0,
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
        // open (Tracks/Stats let keys fall through to normal actions).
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
                Some(Overlay::Resume) => view.handle_resume_keystroke(ev, cx),
                Some(Overlay::Shortcuts) => view.handle_shortcuts_keystroke(ev, cx),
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
            UiEvent::PlaylistFilePicked(path) => {
                self.add_to_playlist_from_path(&path);
                cx.notify();
            }
            UiEvent::PlaylistFetched(generation, url, result) => {
                if generation != self.load_gen {
                    return;
                }
                match result {
                    Ok(Some(entries)) if !entries.is_empty() => {
                        let count = entries.len();
                        let first = entries[0].source.clone();
                        self.playlist = entries;
                        self.playlist_index = Some(0);
                        self.set_toast(format!("Lista de reproducción: {count} elemento(s)"));
                        self.begin_load_internal(&first, false);
                    }
                    Ok(Some(_)) => {
                        self.set_toast("La lista de reproducción está vacía".to_string());
                    }
                    Ok(None) => {
                        // HLS content: mpv plays the URL as a stream.
                        self.playback_key = None;
                        self.set_toast(format!("Cargando: {url}"));
                        self.player.load(&url);
                    }
                    Err(e) => {
                        self.set_toast(format!("Lista: {e}"));
                    }
                }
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
                self.update_download_progress(None, msg);
                cx.notify();
            }
            UiEvent::DownloadProgressFor(generation, msg) => {
                if self.update_download_progress(Some(generation), msg) {
                    cx.notify();
                }
            }
            UiEvent::DownloadFinished(result) => {
                self.finish_download(result);
                cx.notify();
            }
            UiEvent::DownloadFinishedFor(generation, result) => {
                if generation == self.download_gen {
                    self.finish_download(result);
                    cx.notify();
                }
            }
        }
    }

    /// Apply a progress label, deriving the bar fraction from a `NN%` token
    /// when present. Tagged events must belong to the current download.
    fn update_download_progress(&mut self, generation: Option<u64>, msg: String) -> bool {
        if let Some(generation) = generation {
            if generation != self.download_gen || !self.downloading {
                return false;
            }
        }
        if let Some(fraction) = parse_download_fraction(&msg) {
            self.download_progress = Some(fraction);
        }
        self.download_status = Some(msg);
        true
    }

    fn finish_download(&mut self, result: Result<String, String>) {
        self.downloading = false;
        self.download_status = None;
        self.download_progress = None;
        self.download_started = None;
        self.download_cancel = None;
        match result {
            Ok(path) => {
                log::info!("descarga completada: {path}");
                self.set_toast(format!("Descarga completada: {path}"));
            }
            Err(err) if err == crate::download::CANCELED => {
                log::info!("descarga cancelada por el usuario");
                self.set_toast("Descarga cancelada".to_string());
            }
            Err(err) => {
                log::warn!("descarga fallida: {err}");
                self.set_toast(format!("Descarga fallida: {err}"));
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
                if let Some(pos) = self.pending_resume.take() {
                    // Reload for a quality/playlist change: carry on from the
                    // same position instead of restarting.
                    if pos > 1.0 {
                        log::info!("continuando en {pos:.1}s tras recargar");
                        self.player.seek_absolute(pos);
                        self.last_saved_pos = pos;
                    }
                } else if let Some(key) = self.playback_key.clone() {
                    if let Some(saved) = self.positions.get(&key) {
                        let dur = self.state.duration.unwrap_or(0.0);
                        if saved > 5.0 && (dur <= 0.0 || saved < dur - 3.0) {
                            // Remembered position: pause and ask before
                            // playing on (continue vs. start over).
                            self.player.pause();
                            self.resume_position = Some(saved);
                            self.resume_selected = 0;
                            self.overlay = Some(Overlay::Resume);
                            self.activity(cx);
                        }
                    }
                }
                let name = self.current_name();
                self.set_toast(format!("Reproduciendo: {name}"));
                cx.notify();
            }
            Event::EndFile { eof } => {
                if eof {
                    // Finished: forget the remembered position (nothing to
                    // resume) and advance the playlist if there is a next item.
                    self.remember_position();
                    if let Some(key) = self.playback_key.take() {
                        self.positions.remove(&key);
                        self.positions.save();
                    }
                    if !self.play_next_in_playlist() {
                        self.set_toast("Reproducción finalizada".to_string());
                    }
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

        // Remember the playback position (in memory every tick; flush to
        // disk every ~2 s of video time).
        if self.playback_key.is_some()
            && self.state.file_loaded
            && !self.state.paused
            && self.overlay != Some(Overlay::Resume)
        {
            self.remember_position();
            if let Some(pos) = self.state.time_pos {
                if (pos - self.last_saved_pos).abs() >= 2.0 {
                    self.last_saved_pos = pos;
                    self.positions.save();
                }
            }
        }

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

        // Keep the indeterminate download bar moving while a stage has no
        // measurable percentage (resolving, remuxing, metadata…).
        if self.downloading && self.download_progress.is_none() {
            dirty = true;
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
    pub(crate) fn current_name(&self) -> String {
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
        "PlayIt".to_string()
    }

    fn window_title(&self) -> String {
        let name = self.current_name();
        if name == "PlayIt" {
            "PlayIt".to_string()
        } else {
            format!("{name} — PlayIt")
        }
    }

    /// Whether the control bar should be visible right now.
    fn controls_visible(&self) -> bool {
        self.show_controls || self.state.paused || self.overlay.is_some() || !self.state.file_loaded
    }

    /// Whether media is actually loaded and playing. With nothing loaded the
    /// transport button must show Play (not Pause), even though mpv reports
    /// `paused = false` while idle.
    pub(crate) fn is_playing(&self) -> bool {
        self.state.file_loaded && !self.state.paused
    }

    /// Start loading a source chosen by the user: a local file, a playlist
    /// file (M3U/M3U8), a YouTube URL, a magnet link or a .torrent path.
    /// Clears the current playlist.
    pub(crate) fn begin_load(&mut self, source: &str) {
        self.playlist.clear();
        self.playlist_index = None;
        self.begin_load_internal(source, true);
    }

    /// Load a source; `allow_playlist_file` enables interpreting a local
    /// .m3u/.m3u8 file as a playlist (false when loading a playlist entry).
    fn begin_load_internal(&mut self, source: &str, allow_playlist_file: bool) {
        let source = source.trim();
        if source.is_empty() {
            return;
        }

        // Persist the current media's position before switching.
        self.remember_position();

        // Any new load invalidates pending async results (YouTube probes,
        // torrent metadata), the state derived from the previous media and
        // any open menu / chooser of the previous source.
        self.load_gen += 1;
        self.pending_audio = None;
        self.media_label = None;
        self.youtube_probe = None;
        self.youtube_quality_choice = 0;
        self.submenu = None;
        self.capture_shortcut = None;
        self.playback_key = None;
        self.pending_resume = None;
        self.resume_position = None;
        self.last_saved_pos = 0.0;
        if matches!(
            self.overlay,
            Some(Overlay::Menu)
                | Some(Overlay::Submenu(_))
                | Some(Overlay::QualityPicker)
                | Some(Overlay::Resume)
                | Some(Overlay::Shortcuts)
        ) {
            self.overlay = None;
        }
        // Aspect ratio starts at auto (the media's own ratio) for every load.
        self.aspect_choice = 0;
        self.player.set_aspect(None);

        // Local M3U/M3U8 playlist file?
        if allow_playlist_file && playlist::is_playlist_path(source) {
            match playlist::load_file(std::path::Path::new(source)) {
                Ok(Some(entries)) if !entries.is_empty() => {
                    let count = entries.len();
                    let first = entries[0].source.clone();
                    self.playlist = entries;
                    self.playlist_index = Some(0);
                    self.set_toast(format!("Lista de reproducción: {count} elemento(s)"));
                    self.begin_load_internal(&first, false);
                    return;
                }
                Ok(Some(_)) => {
                    self.set_toast("La lista de reproducción está vacía".to_string());
                    return;
                }
                // HLS .m3u8: let mpv play the file itself.
                Ok(None) => {}
                Err(e) => {
                    self.set_toast(format!("Lista: {e}"));
                    return;
                }
            }
        }

        // Remote M3U/M3U8/PLS playlist URL: fetch it (an entry list is
        // imported; HLS .m3u8 content is handed to mpv).
        if allow_playlist_file && playlist::is_remote_playlist_url(source) {
            self.source = Some(LoadedSource::Other);
            self.fetch_playlist(source);
            return;
        }

        // Torrent: magnet link, .torrent path or http(s) .torrent URL.
        if torrent::is_torrent_source(source) {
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
        self.playback_key = positions::position_key(source);
        self.set_toast(format!("Cargando: {source}"));
        self.player.load(source);
    }

    // -- playback position memory --------------------------------------------

    /// Store the current media's position in the in-memory store.
    fn remember_position(&mut self) {
        let Some(key) = self.playback_key.clone() else {
            return;
        };
        if !self.state.file_loaded {
            return;
        }
        if let Some(pos) = self.state.time_pos {
            if pos > 1.0 {
                self.positions.set(&key, pos);
            }
        }
    }

    /// Playlist management -------------------------------------------------

    /// Play entry `index` of the current playlist.
    pub(crate) fn play_playlist_index(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.playlist.get(index).cloned() else {
            return;
        };
        self.playlist_index = Some(index);
        self.begin_load_internal(&entry.source, false);
        self.activity(cx);
        cx.notify();
    }

    /// Advance to the next playlist entry after EOF; returns false when the
    /// list is empty or finished.
    fn play_next_in_playlist(&mut self) -> bool {
        if self.playlist.is_empty() {
            return false;
        }
        let next = match self.playlist_index {
            Some(i) => i + 1,
            None => 0,
        };
        if next >= self.playlist.len() {
            self.playlist_index = None;
            return false;
        }
        let source = self.playlist[next].source.clone();
        self.playlist_index = Some(next);
        self.begin_load_internal(&source, false);
        true
    }

    /// Fetch a remote playlist on a helper thread; the result arrives as
    /// [`UiEvent::PlaylistFetched`].
    fn fetch_playlist(&mut self, url: &str) {
        let ui_tx = self.ui_tx.clone();
        let url = url.to_string();
        let generation = self.load_gen;
        self.set_toast("Descargando lista de reproducción…".to_string());
        let spawned = std::thread::Builder::new()
            .name("playlist-fetch".into())
            .spawn(move || {
                let result = playlist::fetch_remote(&url).map_err(|e| format!("{e:#}"));
                let _ = ui_tx.unbounded_send(UiEvent::PlaylistFetched(generation, url, result));
            });
        if spawned.is_err() {
            self.set_toast("No se pudo iniciar la descarga de la lista".to_string());
        }
    }

    /// Append a picked file (or the entries of a picked M3U/M3U8) to the
    /// playlist (native chooser "Añadir archivo…").
    pub(crate) fn add_to_playlist_from_path(&mut self, path: &str) {
        if playlist::is_playlist_path(path) {
            match playlist::load_file(std::path::Path::new(path)) {
                Ok(Some(entries)) => {
                    let count = entries.len();
                    self.playlist.extend(entries);
                    self.set_toast(format!("Añadidos {count} elemento(s) a la lista"));
                    return;
                }
                Ok(None) => {
                    // HLS file: add as a single entry.
                }
                Err(e) => {
                    self.set_toast(format!("Lista: {e}"));
                    return;
                }
            }
        }
        let entry = playlist::PlaylistEntry::new(path.to_string(), None);
        let label = entry.label();
        self.playlist.push(entry);
        self.set_toast(format!("Añadido a la lista: {label}"));
    }

    /// Download the currently loaded YouTube video or torrent to the user's
    /// downloads folder (`$XDG_DOWNLOAD_DIR`, e.g. `~/Descargas`) on a background thread/task.
    pub(crate) fn download_current(&mut self, cx: &mut Context<Self>) {
        if self.downloading {
            self.set_toast("Ya hay una descarga en curso".to_string());
            cx.notify();
            return;
        }
        match self.source.clone() {
            Some(LoadedSource::Youtube(url)) => {
                self.begin_download("YouTube: resolviendo…");
                let generation = self.download_gen;
                let cancel = self
                    .download_cancel
                    .clone()
                    .expect("begin_download installs a token");
                crate::download::download_youtube_tagged(
                    &url,
                    self.ui_tx.clone(),
                    generation,
                    cancel,
                );
            }
            Some(LoadedSource::Torrent(source)) => {
                self.begin_download("Torrent: iniciando…");
                let generation = self.download_gen;
                let cancel = self
                    .download_cancel
                    .clone()
                    .expect("begin_download installs a token");
                torrent::download_tagged(&source, self.ui_tx.clone(), generation, cancel);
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

    pub(crate) fn begin_download(&mut self, label: &str) {
        self.download_gen = self.download_gen.wrapping_add(1);
        self.downloading = true;
        self.download_status = Some(label.to_string());
        self.download_progress = None;
        self.download_started = Some(Instant::now());
        self.download_cancel = Some(crate::download::CancelToken::new());
    }

    /// Cancel the running download: signal the worker, clear the progress
    /// panel immediately and ignore any late events from that generation.
    pub(crate) fn cancel_download(&mut self, cx: &mut Context<Self>) {
        if !self.downloading && self.download_status.is_none() {
            return;
        }
        if let Some(token) = self.download_cancel.take() {
            token.cancel();
        }
        self.download_gen = self.download_gen.wrapping_add(1);
        self.downloading = false;
        self.download_status = None;
        self.download_progress = None;
        self.download_started = None;
        self.set_toast("Descarga cancelada".to_string());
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
            Submenu::AudioTracks => "Audio",
            Submenu::Subtitles => "Subtítulos",
            Submenu::Zoom => "Zoom",
            Submenu::Playlist => "Lista de reproducción",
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
                let none_label = if kind == Submenu::Subtitles {
                    "Sin subtítulos"
                } else {
                    "Sin audio"
                };
                let mut rows = vec![(none_label.to_string(), selected <= 0)];
                for t in self.state.tracks_of(tk) {
                    rows.push((crate::overlays::track_label(t), t.id == selected));
                }
                rows
            }
            Submenu::Zoom => vec![
                ("Acercar (zoom +)".to_string(), false),
                ("Alejar (zoom −)".to_string(), false),
                ("Restablecer zoom".to_string(), false),
            ],
            Submenu::Playlist => {
                let mut rows: Vec<(String, bool)> = self
                    .playlist
                    .iter()
                    .enumerate()
                    .map(|(i, e)| {
                        (
                            format!("{}. {}", i + 1, e.label()),
                            self.playlist_index == Some(i),
                        )
                    })
                    .collect();
                rows.push(("＋ Añadir archivo actual".to_string(), false));
                rows.push(("＋ Añadir archivo…".to_string(), false));
                rows.push(("🗑 Vaciar lista".to_string(), false));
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

    /// Submenu attached to a context-menu entry, if any.
    pub(crate) fn menu_submenu(index: usize) -> Option<Submenu> {
        match index {
            2 => Some(Submenu::AudioTracks),
            3 => Some(Submenu::Subtitles),
            4 => Some(Submenu::Aspect),
            5 => Some(Submenu::Quality),
            6 => Some(Submenu::Playlist),
            7 => Some(Submenu::Zoom),
            _ => None,
        }
    }

    /// Context-menu entries visible right now. Audio and Subtítulos are
    /// always available (their quick-access icons on the control bar only
    /// appear when the current media actually has such tracks).
    pub(crate) fn visible_menu_items(&self) -> Vec<usize> {
        (0..MENU_ITEMS.len()).collect()
    }

    /// Mouse hover over a context-menu entry: highlight it and open (or
    /// switch) its flyout submenu immediately — no click needed. Hovering an
    /// entry without a submenu closes any open one.
    pub(crate) fn hover_menu_item(&mut self, index: usize, cx: &mut Context<Self>) {
        let visible = self.visible_menu_items();
        let Some(pos) = visible.iter().position(|&i| i == index) else {
            return;
        };
        let mut dirty = self.menu_selected != pos;
        self.menu_selected = pos;
        let mut kind = Self::menu_submenu(index);
        if kind == Some(Submenu::Quality) && self.youtube_probe.is_none() {
            kind = None;
        }
        if let Some(kind) = kind {
            if self.submenu != Some(kind) {
                self.submenu = Some(kind);
                self.submenu_selected = self.current_submenu_index(kind);
                dirty = true;
            }
        } else if self.submenu.take().is_some() {
            dirty = true;
        }
        if dirty {
            cx.notify();
        }
    }

    /// Open the aspect-ratio submenu: the context menu is shown with the
    /// submenu expanded next to it (no separate screen).
    pub(crate) fn open_aspect_menu(&mut self, cx: &mut Context<Self>) {
        self.overlay = Some(Overlay::Menu);
        self.submenu = Some(Submenu::Aspect);
        self.menu_selected = self
            .visible_menu_items()
            .iter()
            .position(|&i| i == 4)
            .unwrap_or(0);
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
            Submenu::Zoom => {
                match index {
                    0 => self.player.zoom_delta(0.1),
                    1 => self.player.zoom_delta(-0.1),
                    _ => self.player.set_zoom(0.0),
                }
                self.submenu = None;
                self.overlay = None;
                self.activity(cx);
                cx.notify();
            }
            Submenu::Playlist => {
                let len = self.playlist.len();
                if index < len {
                    self.submenu = None;
                    self.overlay = None;
                    self.play_playlist_index(index, cx);
                    return;
                }
                match index - len {
                    0 => self.add_current_to_playlist(cx),
                    1 => {
                        // Choose a file to append to the playlist.
                        self.submenu = None;
                        self.overlay = None;
                        let start = self
                            .state
                            .path
                            .as_deref()
                            .map(PathBuf::from)
                            .and_then(|p| p.parent().map(|d| d.to_path_buf()));
                        crate::native_dialog::open_for_playlist(self.ui_tx.clone(), start.as_deref());
                        self.activity(cx);
                        cx.notify();
                    }
                    _ => {
                        self.playlist.clear();
                        self.playlist_index = None;
                        self.set_toast("Lista de reproducción vaciada".to_string());
                        cx.notify();
                    }
                }
            }
        }
    }

    /// Append the currently playing media to the playlist.
    fn add_current_to_playlist(&mut self, cx: &mut Context<Self>) {
        let source = match &self.source {
            Some(LoadedSource::Youtube(url)) => Some(url.clone()),
            Some(LoadedSource::Torrent(src)) => Some(src.clone()),
            Some(LoadedSource::Other) => self.state.path.clone(),
            None => None,
        };
        let Some(source) = source.filter(|s| !s.is_empty()) else {
            self.set_toast("No hay nada reproduciéndose que añadir".to_string());
            cx.notify();
            return;
        };
        let label = self.current_name();
        let title = match &self.source {
            Some(LoadedSource::Youtube(_)) | Some(LoadedSource::Torrent(_)) => {
                self.media_label.clone().or(Some(label.clone()))
            }
            _ => Some(label.clone()),
        };
        self.playlist
            .push(playlist::PlaylistEntry::new(source, title));
        self.set_toast(format!("Añadido a la lista: {label}"));
        self.activity(cx);
        cx.notify();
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

    /// Start playing the probed YouTube video at quality `index`. When
    /// switching quality of the video currently playing, playback carries on
    /// from the same position instead of restarting.
    pub(crate) fn choose_youtube_quality(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some((url, audio, label)) = self.youtube_probe.as_ref().and_then(|probe| {
            probe
                .qualities
                .get(index)
                .map(|q| (q.url.clone(), probe.audio_url.clone(), q.label.clone()))
        }) else {
            return;
        };
        let key = match &self.source {
            Some(LoadedSource::Youtube(src)) => positions::position_key(src),
            _ => None,
        };
        // Same video already playing → remember the position and seek back
        // to it after the reload (no resume prompt).
        let same_video = key.is_some() && self.playback_key == key;
        let current_pos = if same_video {
            self.state.time_pos.filter(|p| *p > 0.5)
        } else {
            None
        };
        if !same_video {
            self.remember_position();
            self.positions.save();
        }
        self.playback_key = key;
        self.pending_resume = current_pos;
        self.last_saved_pos = current_pos.unwrap_or(0.0);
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

    // -- resume dialog -------------------------------------------------------

    fn handle_resume_keystroke(&mut self, ev: &KeystrokeEvent, cx: &mut Context<Self>) -> bool {
        match ev.keystroke.key.as_str() {
            "up" | "down" => {
                self.resume_selected = usize::from(self.resume_selected == 0);
                cx.notify();
                true
            }
            "enter" => {
                let choice = self.resume_selected;
                self.choose_resume(choice, cx);
                true
            }
            "escape" => {
                // Esc = start over.
                self.choose_resume(1, cx);
                true
            }
            _ => false,
        }
    }

    /// Apply the resume dialog choice: 0 = continue from the saved position,
    /// 1 = start over.
    pub(crate) fn choose_resume(&mut self, option: usize, cx: &mut Context<Self>) {
        let pos = self.resume_position.take();
        self.overlay = None;
        self.player.play();
        if option == 0 {
            if let Some(p) = pos {
                self.player.seek_absolute(p);
                self.last_saved_pos = p;
                self.set_toast(format!("Continuando desde {}", crate::controls::fmt_time(p)));
            }
        } else {
            self.last_saved_pos = 0.0;
            if let Some(key) = self.playback_key.clone() {
                self.positions.remove(&key);
                self.positions.save();
            }
            self.set_toast("Iniciando desde el principio".to_string());
        }
        self.activity(cx);
        cx.notify();
    }

    // -- shortcuts dialog ----------------------------------------------------

    /// Open the shortcut editor dialog with the first action highlighted.
    pub(crate) fn open_shortcuts_dialog(&mut self, cx: &mut Context<Self>) {
        self.submenu = None;
        self.capture_shortcut = None;
        self.submenu_selected = 0;
        self.overlay = Some(Overlay::Shortcuts);
        self.activity(cx);
        cx.notify();
    }

    /// Activate row `index` of the shortcuts dialog: a shortcut row starts
    /// capturing a new key; the last row resets the defaults.
    pub(crate) fn activate_shortcut_dialog_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let len = shortcuts::SHORTCUTS.len();
        if index == len {
            self.capture_shortcut = None;
            self.shortcut_keys = shortcuts::default_keys();
            if let Err(e) = shortcuts::save_keys(&self.shortcut_keys) {
                log::warn!("no se guardaron los atajos: {e:#}");
            }
            shortcuts::apply(cx, &self.shortcut_keys);
            self.set_toast("Atajos restablecidos".to_string());
            self.submenu_selected = len;
            cx.notify();
        } else if index < len {
            self.capture_shortcut = Some(index);
            self.submenu_selected = index;
            cx.notify();
        }
    }

    fn handle_shortcuts_keystroke(&mut self, ev: &KeystrokeEvent, cx: &mut Context<Self>) -> bool {
        let ks = &ev.keystroke;
        if let Some(index) = self.capture_shortcut {
            // Capturing a new combination for action `index`.
            if ks.key == "escape"
                && !ks.modifiers.control
                && !ks.modifiers.alt
                && !ks.modifiers.shift
            {
                self.capture_shortcut = None;
                cx.notify();
                return true;
            }
            if ks.is_modifier_key() || ks.key.is_empty() {
                return true;
            }
            let new_key = shortcuts::keystroke_to_string(ks);
            if shortcuts::pretty_key(&new_key).is_empty() || index >= shortcuts::SHORTCUTS.len() {
                return true;
            }
            // Keep bindings unique: swap with whichever action already uses it.
            let old = self.shortcut_keys.get(index).cloned().unwrap_or_default();
            if let Some(other) = self.shortcut_keys.iter().position(|k| *k == new_key) {
                if other != index && other < self.shortcut_keys.len() {
                    self.shortcut_keys[other] = old;
                }
            }
            if index < self.shortcut_keys.len() {
                self.shortcut_keys[index] = new_key.clone();
            }
            if let Err(e) = shortcuts::save_keys(&self.shortcut_keys) {
                log::warn!("no se guardaron los atajos: {e:#}");
            }
            shortcuts::apply(cx, &self.shortcut_keys);
            let label = shortcuts::SHORTCUTS[index].label;
            self.set_toast(format!(
                "Atajo de «{label}»: {}",
                shortcuts::pretty_key(&new_key)
            ));
            self.capture_shortcut = None;
            self.submenu_selected = index;
            cx.notify();
            return true;
        }
        let row_count = shortcuts::SHORTCUTS.len() + 1;
        match ev.keystroke.key.as_str() {
            "escape" => {
                self.close_overlay(cx);
                true
            }
            "up" => {
                if self.submenu_selected > 0 {
                    self.submenu_selected -= 1;
                    cx.notify();
                }
                true
            }
            "down" => {
                if self.submenu_selected + 1 < row_count {
                    self.submenu_selected += 1;
                    cx.notify();
                }
                true
            }
            "enter" => {
                let index = self.submenu_selected;
                self.activate_shortcut_dialog_row(index, cx);
                true
            }
            _ => false,
        }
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
                let visible_len = self.visible_menu_items().len();
                if self.menu_selected + 1 < visible_len {
                    self.menu_selected += 1;
                    cx.notify();
                }
                true
            }
            "right" => {
                let visible = self.visible_menu_items();
                let Some(&item) = visible.get(self.menu_selected) else {
                    return false;
                };
                if Self::menu_submenu(item).is_some() {
                    self.activate_menu_item(item, cx);
                    true
                } else {
                    false
                }
            }
            "enter" => {
                let visible = self.visible_menu_items();
                if let Some(&item) = visible.get(self.menu_selected) {
                    self.activate_menu_item(item, cx);
                }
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
        self.submenu = None;
        self.overlay = Some(Overlay::Menu);
        self.activity(cx);
        cx.notify();
    }

    /// Run the context-menu entry at `index` (see [`MENU_ITEMS`]).
    pub(crate) fn activate_menu_item(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(kind) = Self::menu_submenu(index) {
            if kind == Submenu::Quality && self.youtube_probe.is_none() {
                self.submenu = None;
                self.close_overlay(cx);
                self.set_toast(
                    "La calidad solo está disponible para vídeos de YouTube".to_string(),
                );
                cx.notify();
            } else {
                self.open_submenu(kind, cx);
            }
            return;
        }
        match index {
            0 => {
                self.close_overlay(cx);
                self.open_file_dialog();
            }
            1 => {
                self.close_overlay(cx);
                self.open_url_dialog(cx);
            }
            8 => self.open_shortcuts_dialog(cx),
            9 => {
                self.close_overlay(cx);
                self.download_current(cx);
            }
            10 => {
                self.submenu = None;
                self.overlay = Some(Overlay::Stats);
                cx.notify();
            }
            11 => {
                self.submenu = None;
                self.overlay = Some(Overlay::About);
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

/// Splash/wallpaper shown while nothing is loaded (and until the first video
/// frame arrives), decoded once from the embedded PNG.
fn idle_image() -> Option<Arc<RenderImage>> {
    static IDLE: OnceLock<Option<Arc<RenderImage>>> = OnceLock::new();
    IDLE.get_or_init(|| {
        let bytes = include_bytes!("../assets/playit-idle.png");
        let mut buffer = image::load_from_memory(bytes).ok()?.to_rgba8();
        // GPUI's image atlas consumes BGRA (like `frame_to_render_image`):
        // swap the PNG's RGBA channels so colors render correctly.
        for px in buffer.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let frame = image::Frame::new(buffer);
        Some(Arc::new(RenderImage::new(smallvec::smallvec![frame])))
    })
    .clone()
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
                let sources: Vec<String> = paths
                    .paths()
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                log::info!("external drop: {} path(s)", sources.len());
                if sources.len() > 1 {
                    // Several files dropped: replace the playlist with them
                    // and start with the first.
                    this.playlist = sources
                        .iter()
                        .map(|s| playlist::PlaylistEntry::new(s.clone(), None))
                        .collect();
                    this.playlist_index = Some(0);
                    let first = this.playlist[0].source.clone();
                    this.begin_load_internal(&first, false);
                } else if let Some(first) = sources.first() {
                    this.begin_load(first);
                } else {
                    this.set_toast("El archivo arrastrado no es una ruta local".to_string());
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
            root = root.child(self.render_download_status(cx));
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
        // While PiP is active the big player is hidden: the video only shows
        // in the small always-on-top window.
        let pip_active = self.pip.is_some() || self.pip_pending;
        let video = if pip_active {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_sm()
                        .text_color(white().opacity(0.55))
                        .child("Vídeo en la ventana PiP · doble clic o clic derecho allí para volver"),
                )
                .into_any_element()
        } else {
            match &self.frame {
                Some(image) => img(image.clone())
                    .object_fit(ObjectFit::Contain)
                    .size_full()
                    .into_any_element(),
                None => match idle_image() {
                    Some(image) => img(image)
                        .object_fit(ObjectFit::Cover)
                        .size_full()
                        .into_any_element(),
                    None => div().size_full().bg(black()).into_any_element(),
                },
            }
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
                if this.state.file_loaded {
                    this.player.play_pause();
                }
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::SeekBackward, _w, cx| {
                if this.state.file_loaded {
                    this.player.seek_relative(-10.0);
                }
                this.activity(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::SeekForward, _w, cx| {
                if this.state.file_loaded {
                    this.player.seek_relative(10.0);
                }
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
        let dir = crate::paths::downloads_dir();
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

/// Extract a `NN%` / `NN.N%` percentage from a download status label and
/// return it as a 0.0–1.0 fraction. Labels without a percentage (resolving,
/// remuxing, copying without size…) return `None`.
pub(crate) fn parse_download_fraction(label: &str) -> Option<f32> {
    let bytes = label.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b != b'%' {
            continue;
        }
        let mut start = i;
        while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
            start -= 1;
        }
        if start < i {
            if let Ok(value) = label[start..i].parse::<f32>() {
                return Some((value / 100.0).clamp(0.0, 1.0));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::parse_download_fraction;

    #[test]
    fn parses_download_percentages() {
        assert_eq!(parse_download_fraction("YouTube: 42%"), Some(0.42));
        assert_eq!(
            parse_download_fraction("Torrent: 42% (12.3 MB)"),
            Some(0.42)
        );
        assert_eq!(parse_download_fraction("YouTube: 100%"), Some(1.0));
        assert_eq!(parse_download_fraction("YouTube: remuxeando…"), None);
        assert_eq!(parse_download_fraction("YouTube: resolviendo…"), None);
        assert_eq!(parse_download_fraction("Torrent: 12.5%"), Some(0.125));
    }
}