//! The root GPUI view: owns the mpv engine handle, renders video frames,
//! drives the controls/overlays and translates engine events into UI state.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use gpui::prelude::*;
use gpui::*;
use mpv_engine::{Event, Player, State, TrackKind, VideoFrame};

use crate::{torrent, youtube};

/// Events delivered to the UI thread. The engine forwards [`Event`]s through
/// the same channel as a low-frequency tick (for control auto-hide / toast
/// expiry) and transient toast messages produced by helper threads.
pub(crate) enum UiEvent {
    Engine(Event),
    Tick(Instant),
    Toast(String),
}

/// Which modal (if any) is presented over the video.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Overlay {
    Tracks,
    Help,
    Stats,
    Url,
    FileBrowser,
    /// Context menu (right-click, menu button, Shift+F10).
    Menu,
}

/// Entries of the context menu: (icon, label). Order matters — the keyboard
/// handler and [`PlayerView::activate_menu_item`] switch on these indices.
pub(crate) const MENU_ITEMS: [(&str, &str); 10] = [
    ("📁", "Abrir archivo…"),
    ("🔗", "Abrir URL / torrent…"),
    ("📋", "Pegar y abrir"),
    ("🎧", "Pistas y subtítulos"),
    ("📐", "Relación de aspecto"),
    ("🔍", "Acercar (zoom +)"),
    ("🔎", "Alejar (zoom −)"),
    ("📊", "Estadísticas"),
    ("❓", "Ayuda"),
    ("🚪", "Salir"),
];

/// State for the "open file" browser overlay.
pub(crate) struct FileBrowser {
    pub(crate) path: PathBuf,
    pub(crate) entries: Vec<BrowserEntry>,
    pub(crate) selected: usize,
    /// When true, picking a file adds it as an external subtitle instead of
    /// replacing the current media.
    pub(crate) subtitle_mode: bool,
}

#[derive(Clone)]
pub(crate) struct BrowserEntry {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) is_dir: bool,
}

const CONTROLS_HIDE_AFTER: Duration = Duration::from_millis(2500);
const TOAST_LIFETIME: Duration = Duration::from_millis(3000);
const ASPECTS: [&str; 6] = ["no", "16:9", "4:3", "1:1", "16:10", "2.35:1"];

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
    /// Present when the file browser overlay is open.
    pub(crate) file_browser: Option<FileBrowser>,

    /// Last title pushed to the platform window (avoids redundant calls).
    last_title: String,
    /// Index into [`ASPECTS`] for the aspect-ratio cycle.
    aspect_index: usize,
    /// True while the user is dragging the seek bar.
    pub(crate) seeking: bool,
    /// True while the user is dragging the volume slider.
    pub(crate) volume_dragging: bool,
    /// Where the context menu was triggered (window coordinates); `None`
    /// falls back to the bottom-right corner.
    pub(crate) menu_pos: Option<Point<Pixels>>,
    /// Keyboard-highlighted entry of the context menu.
    pub(crate) menu_selected: usize,
    /// First path of the in-flight file drag; [`FileDropEvent::Submit`] only
    /// carries the position, so the paths observed on `Entered` are cached.
    dropped_path: Option<PathBuf>,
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
            file_browser: None,
            last_title: String::new(),
            aspect_index: 0,
            seeking: false,
            volume_dragging: false,
            menu_pos: None,
            menu_selected: 0,
            dropped_path: None,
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
                Some(Overlay::FileBrowser) => {
                    view.handle_file_browser_keystroke(ev, cx);
                    true
                }
                Some(Overlay::Menu) => view.handle_menu_keystroke(ev, cx),
                _ => false,
            });
            if handled {
                cx.stop_propagation();
            }
        })
        .detach();

        this.state = this.player.state();
        if let Some(src) = initial {
            this.begin_load(&src);
        }
        window.focus(&this.focus_handle, cx);
        this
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
        }
    }

    fn handle_engine_event(&mut self, ev: Event, cx: &mut Context<Self>) {
        match ev {
            Event::Frame(frame) => {
                if let Some(img) = frame_to_render_image(&frame) {
                    self.frame = Some(img);
                }
                cx.notify();
            }
            Event::StateChanged => {
                self.state = self.player.state();
                cx.notify();
            }
            Event::FileLoaded => {
                self.state = self.player.state();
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
    /// .torrent path. YouTube/torrent resolution happens on a helper thread.
    fn begin_load(&mut self, source: &str) {
        let source = source.trim();
        if source.is_empty() {
            return;
        }

        // Torrent: magnet link or a path to a .torrent file.
        if source.starts_with("magnet:") || source.ends_with(".torrent") {
            self.load_torrent(source);
            return;
        }

        // YouTube: resolve a direct stream URL with yt-dlp first.
        if youtube::is_youtube_url(source) {
            self.load_youtube(source);
            return;
        }

        // Everything else (local paths, plain http(s) streams, …) goes straight
        // to mpv, which handles a wide range of protocols and containers.
        self.set_toast(format!("Cargando: {source}"));
        self.player.load(source);
    }

    fn load_youtube(&mut self, url: &str) {
        let player = self.player.clone();
        let ui_tx = self.ui_tx.clone();
        let url = url.to_string();
        self.set_toast("Resolviendo YouTube…".to_string());
        std::thread::Builder::new()
            .name("youtube".into())
            .spawn(move || match youtube::resolve(&url) {
                Ok(stream) => {
                    player.load(&stream.playback_url);
                    let _ = ui_tx.unbounded_send(UiEvent::Toast(format!(
                        "YouTube: {}",
                        stream.title.unwrap_or_else(|| url.clone())
                    )));
                }
                Err(e) => {
                    let _ = ui_tx.unbounded_send(UiEvent::Toast(format!("YouTube: {e}")));
                }
            })
            .ok();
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

    pub(crate) fn open_file_browser(&mut self, subtitle_mode: bool, cx: &mut Context<Self>) {
        let start = self
            .state
            .path
            .as_deref()
            .map(PathBuf::from)
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("/"))
            });
        let mut fb = FileBrowser {
            path: start,
            entries: Vec::new(),
            selected: 0,
            subtitle_mode,
        };
        Self::refresh_file_browser(&mut fb);
        self.file_browser = Some(fb);
        self.overlay = Some(Overlay::FileBrowser);
        cx.notify();
    }

    fn refresh_file_browser(fb: &mut FileBrowser) {
        let mut entries: Vec<BrowserEntry> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&fb.path) {
            for entry in rd.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                let is_dir = path.is_dir();
                let ok = is_dir || is_media_file(&path);
                if ok {
                    entries.push(BrowserEntry {
                        name,
                        path,
                        is_dir,
                    });
                }
            }
        }
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        fb.entries = entries;
        fb.selected = 0;
    }

    pub(crate) fn close_overlay(&mut self, cx: &mut Context<Self>) {
        self.overlay = None;
        self.file_browser = None;
        cx.notify();
    }

    pub(crate) fn select_track(&mut self, kind: TrackKind, id: i64, cx: &mut Context<Self>) {
        self.player.select_track(kind, id);
        cx.notify();
    }

    pub(crate) fn cycle_aspect(&mut self, cx: &mut Context<Self>) {
        self.aspect_index = (self.aspect_index + 1) % ASPECTS.len();
        let aspect = ASPECTS[self.aspect_index];
        self.player.set_aspect(if aspect == "no" { None } else { Some(aspect) });
        let label = if aspect == "no" { "auto".to_string() } else { aspect.to_string() };
        self.set_toast(format!("Relación de aspecto: {label}"));
        cx.notify();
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

    fn handle_file_browser_keystroke(&mut self, ev: &KeystrokeEvent, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let count = self.file_browser.as_ref().map(|fb| fb.entries.len()).unwrap_or(0);
        match key {
            "escape" => self.close_overlay(cx),
            "up" => {
                if let Some(fb) = &mut self.file_browser {
                    if fb.selected > 0 {
                        fb.selected -= 1;
                    }
                }
                cx.notify();
            }
            "down" => {
                if let Some(fb) = &mut self.file_browser {
                    if fb.selected + 1 < count {
                        fb.selected += 1;
                    }
                }
                cx.notify();
            }
            "enter" => {
                let entry = self
                    .file_browser
                    .as_ref()
                    .and_then(|fb| fb.entries.get(fb.selected).cloned());
                if let Some(entry) = entry {
                    let subtitle_mode = self
                        .file_browser
                        .as_ref()
                        .map(|fb| fb.subtitle_mode)
                        .unwrap_or(false);
                    if entry.is_dir {
                        if let Some(fb) = &mut self.file_browser {
                            fb.path = entry.path.clone();
                            Self::refresh_file_browser(fb);
                        }
                        cx.notify();
                    } else if subtitle_mode {
                        self.player.raw_command(&["sub-add", &entry.path.to_string_lossy()]);
                        self.set_toast(format!("Subtítulos añadidos: {}", entry.name));
                        self.close_overlay(cx);
                    } else {
                        let path = entry.path.to_string_lossy().into_owned();
                        self.close_overlay(cx);
                        self.begin_load(&path);
                    }
                }
            }
            "backspace" => {
                // Go up one directory.
                if let Some(fb) = &mut self.file_browser {
                    if let Some(parent) = fb.path.parent() {
                        fb.path = parent.to_path_buf();
                        Self::refresh_file_browser(fb);
                    }
                }
                cx.notify();
            }
            _ => {}
        }
    }

    fn handle_menu_keystroke(&mut self, ev: &KeystrokeEvent, cx: &mut Context<Self>) -> bool {
        match ev.keystroke.key.as_str() {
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
                self.open_file_browser(false, cx);
            }
            1 => {
                self.close_overlay(cx);
                self.open_url_dialog(cx);
            }
            2 => self.paste_from_clipboard(cx),
            3 => {
                self.overlay = Some(Overlay::Tracks);
                cx.notify();
            }
            4 => {
                self.close_overlay(cx);
                self.cycle_aspect(cx);
            }
            5 => {
                self.close_overlay(cx);
                self.player.zoom_delta(0.1);
                self.activity(cx);
                cx.notify();
            }
            6 => {
                self.close_overlay(cx);
                self.player.zoom_delta(-0.1);
                self.activity(cx);
                cx.notify();
            }
            7 => {
                self.overlay = Some(Overlay::Stats);
                cx.notify();
            }
            8 => {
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

    /// Handle a platform file drag: cache the paths on `Entered` (gpui's
    /// `Submit` only carries the position) and load the first one on drop.
    fn handle_file_drop(&mut self, ev: &FileDropEvent) {
        match ev {
            FileDropEvent::Entered { paths, .. } => {
                self.dropped_path = paths.paths().first().cloned();
            }
            FileDropEvent::Submit { .. } => {
                if let Some(path) = self.dropped_path.take() {
                    let source = path.to_string_lossy().into_owned();
                    self.begin_load(&source);
                }
            }
            FileDropEvent::Exited | FileDropEvent::Ended | FileDropEvent::Pending { .. } => {
                if matches!(ev, FileDropEvent::Exited | FileDropEvent::Ended) {
                    self.dropped_path = None;
                }
            }
        }
    }
}

/// Whether a path looks like a media file worth listing.
fn is_media_file(path: &std::path::Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase()),
        Some(ext) if matches!(
            ext.as_str(),
            "mp4" | "mkv" | "avi" | "mov" | "webm" | "m4v" | "mpg" | "mpeg" | "wmv" | "flv"
                | "ts" | "m2ts" | "3gp" | "ogv" | "mp3" | "aac" | "flac" | "ogg" | "oga" | "opus"
                | "m4a" | "wav" | "wma" | "ape" | "alac" | "mka" | "srt" | "ass" | "ssa" | "vtt"
                | "sub"
        )
    )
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
            .on_drop(cx.listener(|this, ev: &FileDropEvent, _w, _cx| {
                this.handle_file_drop(ev);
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

        root = root.child(self.render_video());
        if show_controls {
            root = root.child(self.render_controls(window, cx));
        }
        if has_overlay {
            root = root.child(self.render_overlay(window, cx));
        }
        if self.toast.is_some() {
            root = root.child(self.render_toast());
        }

        Self::bind_actions(root, cx)
    }
}

impl PlayerView {
    /// The video surface: the latest decoded frame, letterboxed to fit.
    fn render_video(&self) -> AnyElement {
        match &self.frame {
            Some(image) => img(image.clone())
                .object_fit(ObjectFit::Contain)
                .size_full()
                .into_any_element(),
            None => div().size_full().bg(black()).into_any_element(),
        }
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
                this.open_file_browser(false, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::OpenUrl, _w, cx| {
                this.open_url_dialog(cx);
            }))
            .on_action(cx.listener(|this, _: &crate::CycleAspect, _w, cx| {
                this.cycle_aspect(cx);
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