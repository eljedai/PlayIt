//! A safe, thread-based wrapper around libmpv.
//!
//! [`Player`] owns a dedicated thread that is the *only* thread touching
//! libmpv (the client API must be serialized, and the render API must be used
//! from the thread that created the render context). The UI communicates with
//! the player through:
//!
//! * methods on [`Player`] (which enqueue [`Command`]s), and
//! * an event callback delivering [`Event`]s (rendered frames, state changes,
//!   file lifecycle, logs, errors).
//!
//! Observed mpv properties are cached in a [`State`] struct guarded by a
//! mutex, readable at any time via [`Player::state`].

use std::ffi::CString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use serde_json::Value;

use crate::node::{free_node, get_property_json};
use crate::sys::*;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Options for creating a [`Player`].
#[derive(Clone)]
pub struct PlayerOptions {
    /// Additional mpv options applied before initialization, e.g.
    /// `("ao", "null")` for silent/headless playback.
    pub extra_options: Vec<(String, String)>,
    /// When `false`, audio output is disabled (`--ao=null`).
    pub audio: bool,
    /// Request mpv log messages at the given verbosity (e.g. `"info"`).
    /// `None` disables log forwarding.
    pub log_level: Option<String>,
    /// Render video at the video's native resolution (recommended). When
    /// `false`, a fixed 1280x720 target is used instead (useful when the
    /// video dimensions cannot be discovered).
    pub native_resolution: bool,
}

impl Default for PlayerOptions {
    fn default() -> Self {
        Self {
            extra_options: vec![],
            audio: true,
            log_level: None,
            native_resolution: true,
        }
    }
}

/// A rendered video frame in BGRA byte order with alpha set to 255.
///
/// This is exactly the byte layout GPUI's `RenderImage` expects, so a frame
/// can be wrapped in an `image::ImageBuffer` without any conversion.
#[derive(Clone)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes, tightly packed, order B, G, R, A(=255).
    pub data: Vec<u8>,
}

impl VideoFrame {
    pub fn stride(&self) -> usize {
        self.width as usize * 4
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackKind {
    Video,
    Audio,
    Subtitle,
}

impl TrackKind {
    fn from_mpv(s: &str) -> Option<Self> {
        match s {
            "video" => Some(Self::Video),
            "audio" => Some(Self::Audio),
            "sub" => Some(Self::Subtitle),
            _ => None,
        }
    }

    fn property_name(self) -> &'static str {
        match self {
            Self::Video => "vid",
            Self::Audio => "aid",
            Self::Subtitle => "sid",
        }
    }
}

/// One entry of mpv's `track-list`.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    /// mpv track id, used to select the track (`vid`/`aid`/`sid`).
    pub id: i64,
    pub kind: TrackKind,
    /// Position of the track within its kind (0-based).
    pub index: i64,
    pub title: Option<String>,
    pub lang: Option<String>,
    pub codec: Option<String>,
    pub external: bool,
    pub default: bool,
    pub forced: bool,
    pub width: Option<i64>,
    pub height: Option<i64>,
}

/// Snapshot of all observed mpv properties.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub paused: bool,
    pub time_pos: Option<f64>,
    pub duration: Option<f64>,
    pub speed: f64,
    pub volume: f64,
    pub mute: bool,
    pub vid: i64,
    pub aid: i64,
    pub sid: i64,
    pub path: Option<String>,
    pub media_title: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub container_fps: Option<f64>,
    pub video_width: u32,
    pub video_height: u32,
    pub zoom: f64,
    pub aspect_override: Option<String>,
    /// Clockwise rotation (degrees, 0/90/180/270) mpv asks the video output
    /// to apply to the incoming frames (`video-out-params/rotate`). The
    /// software render backend never rotates, so the engine does it itself.
    pub video_rotate: i32,
    pub tracks: Vec<Track>,
    /// True once a file finished loading and is playable.
    pub file_loaded: bool,
    /// True while mpv has no file at all (idle).
    pub idle: bool,
}

impl State {
    /// The track currently selected for the given kind, if any.
    pub fn selected_track(&self, kind: TrackKind) -> Option<i64> {
        match kind {
            TrackKind::Video => (self.vid > 0).then_some(self.vid),
            TrackKind::Audio => (self.aid > 0).then_some(self.aid),
            // sid uses a sentinel for "no subtitles"; treat <= 0 as none.
            TrackKind::Subtitle => (self.sid > 0).then_some(self.sid),
        }
    }

    pub fn tracks_of(&self, kind: TrackKind) -> impl Iterator<Item = &Track> {
        self.tracks.iter().filter(move |t| t.kind == kind)
    }
}

/// Events delivered from the player thread to the application.
pub enum Event {
    /// A new video frame is ready.
    Frame(Arc<VideoFrame>),
    /// Something in [`State`] changed; re-read [`Player::state`].
    StateChanged,
    /// The current file finished loading and is playable.
    FileLoaded,
    /// The current file ended. `eof` distinguishes natural end from stop.
    EndFile { eof: bool },
    /// A fatal error occurred (e.g. the file could not be opened).
    Error(String),
    /// A log message from mpv.
    Log { level: i32, prefix: String, text: String },
}

#[derive(Debug)]
enum Command {
    Load { source: String, append: bool },
    PlayPause,
    SeekRelative { seconds: f64 },
    SeekAbsolute { seconds: f64 },
    /// Positive: step forward, negative: step backward. Pauses playback.
    FrameStep { count: i32 },
    SetVolume { volume: f64 },
    VolumeDelta { delta: f64 },
    ToggleMute,
    SetSpeed { speed: f64 },
    SpeedDelta { delta: f64 },
    SelectTrack { kind: TrackKind, id: i64 },
    ZoomDelta { delta: f64 },
    SetZoom { zoom: f64 },
    /// `None` resets to "auto" (container aspect).
    SetAspect { aspect: Option<String> },
    /// Output frame box in pixels; `(0, 0)` restores native resolution.
    SetRenderSize { width: u32, height: u32 },
    SetProperty { name: String, value: String },
    /// Sets an mpv *option* (consumed at load time; CLI-only aliases like
    /// `audio-file` are rejected by mpv).
    SetOption { name: String, value: String },
    RawCommand { args: Vec<String> },
    Shutdown,
}

// Property observation tags (reply_userdata).
const TAG_PAUSE: u64 = 1;
const TAG_TIME_POS: u64 = 2;
const TAG_DURATION: u64 = 3;
const TAG_SPEED: u64 = 4;
const TAG_VOLUME: u64 = 5;
const TAG_MUTE: u64 = 6;
const TAG_VID: u64 = 7;
const TAG_AID: u64 = 8;
const TAG_SID: u64 = 9;
const TAG_TRACK_LIST: u64 = 10;
const TAG_PATH: u64 = 11;
const TAG_MEDIA_TITLE: u64 = 12;
const TAG_VIDEO_CODEC: u64 = 13;
const TAG_AUDIO_CODEC: u64 = 14;
const TAG_CONTAINER_FPS: u64 = 15;
const TAG_ZOOM: u64 = 16;
const TAG_ASPECT: u64 = 17;

const OBSERVED_PROPERTIES: &[(u64, &str, mpv_format)] = &[
    (TAG_PAUSE, "pause", mpv_format::MPV_FORMAT_FLAG),
    (TAG_TIME_POS, "time-pos", mpv_format::MPV_FORMAT_DOUBLE),
    (TAG_DURATION, "duration", mpv_format::MPV_FORMAT_DOUBLE),
    (TAG_SPEED, "speed", mpv_format::MPV_FORMAT_DOUBLE),
    (TAG_VOLUME, "volume", mpv_format::MPV_FORMAT_DOUBLE),
    (TAG_MUTE, "mute", mpv_format::MPV_FORMAT_FLAG),
    (TAG_VID, "vid", mpv_format::MPV_FORMAT_INT64),
    (TAG_AID, "aid", mpv_format::MPV_FORMAT_INT64),
    (TAG_SID, "sid", mpv_format::MPV_FORMAT_INT64),
    (TAG_TRACK_LIST, "track-list", mpv_format::MPV_FORMAT_NODE),
    (TAG_PATH, "path", mpv_format::MPV_FORMAT_STRING),
    (TAG_MEDIA_TITLE, "media-title", mpv_format::MPV_FORMAT_STRING),
    (TAG_VIDEO_CODEC, "video-codec", mpv_format::MPV_FORMAT_STRING),
    (TAG_AUDIO_CODEC, "audio-codec", mpv_format::MPV_FORMAT_STRING),
    (TAG_CONTAINER_FPS, "container-fps", mpv_format::MPV_FORMAT_DOUBLE),
    (TAG_ZOOM, "video-zoom", mpv_format::MPV_FORMAT_DOUBLE),
    (TAG_ASPECT, "video-aspect-override", mpv_format::MPV_FORMAT_STRING),
];

// ---------------------------------------------------------------------------
// Player
// ---------------------------------------------------------------------------

/// Handle to a running mpv instance. Cloning is not supported; the player is
/// meant to be shared as an `Arc<Player>` (or stored in a GPUI entity).
pub struct Player {
    cmd_tx: Sender<Command>,
    state: Arc<Mutex<State>>,
    last_frame: Arc<Mutex<Option<Arc<VideoFrame>>>>,
    shutdown: Arc<AtomicBool>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl Player {
    /// Creates and starts the player. `on_event` is invoked from the player
    /// thread; keep it cheap (it runs inside mpv's event loop).
    pub fn new(
        options: PlayerOptions,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> Arc<Self> {
        let (cmd_tx, cmd_rx) = channel();
        let state = Arc::new(Mutex::new(State::default()));
        let last_frame = Arc::new(Mutex::new(None));
        let shutdown = Arc::new(AtomicBool::new(false));

        let thread_state = Arc::clone(&state);
        let thread_last_frame = Arc::clone(&last_frame);
        let thread_shutdown = Arc::clone(&shutdown);
        let on_event = Arc::new(on_event);

        let join = std::thread::Builder::new()
            .name("mpv-player".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                run_player(options, cmd_rx, thread_state, thread_last_frame, thread_shutdown, on_event);
            })
            .expect("failed to spawn mpv player thread");

        Arc::new(Self {
            cmd_tx,
            state,
            last_frame,
            shutdown,
            join: Mutex::new(Some(join)),
        })
    }

    /// Current cached property state.
    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    /// The most recently rendered frame, if any. Used for snapshots.
    pub fn last_frame(&self) -> Option<Arc<VideoFrame>> {
        self.last_frame.lock().unwrap().clone()
    }

    fn send(&self, cmd: Command) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// Opens a file, URL or device. Replaces the current playlist entry.
    pub fn load(&self, source: &str) {
        self.send(Command::Load {
            source: source.to_string(),
            append: false,
        });
    }

    /// Appends to the current playlist.
    pub fn append(&self, source: &str) {
        self.send(Command::Load {
            source: source.to_string(),
            append: true,
        });
    }

    pub fn play_pause(&self) {
        self.send(Command::PlayPause);
    }

    pub fn play(&self) {
        self.send(Command::SetProperty {
            name: "pause".into(),
            value: "no".into(),
        });
    }

    pub fn pause(&self) {
        self.send(Command::SetProperty {
            name: "pause".into(),
            value: "yes".into(),
        });
    }

    /// Seeks by a relative amount of seconds (negative = backward).
    pub fn seek_relative(&self, seconds: f64) {
        self.send(Command::SeekRelative { seconds });
    }

    pub fn seek_absolute(&self, seconds: f64) {
        self.send(Command::SeekAbsolute { seconds });
    }

    /// Steps `count` frames (negative = backward). Pauses playback first,
    /// matching the behaviour of desktop video players.
    pub fn frame_step(&self, count: i32) {
        if count != 0 {
            self.send(Command::FrameStep { count });
        }
    }

    pub fn set_volume(&self, volume: f64) {
        self.send(Command::SetVolume {
            volume: volume.clamp(0.0, 130.0),
        });
    }

    pub fn volume_delta(&self, delta: f64) {
        self.send(Command::VolumeDelta { delta });
    }

    pub fn toggle_mute(&self) {
        self.send(Command::ToggleMute);
    }

    pub fn set_speed(&self, speed: f64) {
        self.send(Command::SetSpeed {
            speed: speed.clamp(0.1, 10.0),
        });
    }

    pub fn speed_delta(&self, delta: f64) {
        self.send(Command::SpeedDelta { delta });
    }

    /// Selects a track by its mpv id. For subtitles, `id <= 0` disables them.
    pub fn select_track(&self, kind: TrackKind, id: i64) {
        self.send(Command::SelectTrack { kind, id });
    }

    /// Adjusts `video-zoom` by `delta` (mpv's zoom units; 0.1 ≈ one step).
    pub fn zoom_delta(&self, delta: f64) {
        self.send(Command::ZoomDelta { delta });
    }

    pub fn set_zoom(&self, zoom: f64) {
        self.send(Command::SetZoom {
            zoom: zoom.clamp(-20.0, 20.0),
        });
    }

    /// Overrides the display aspect ratio, e.g. `"16:9"`. `None` = auto.
    pub fn set_aspect(&self, aspect: Option<&str>) {
        self.send(Command::SetAspect {
            aspect: aspect.map(|s| s.to_string()),
        });
    }

    /// Sets the size (in pixels) of the rendered frames, normally the
    /// window's physical size. mpv scales the video into that box (honouring
    /// aspect ratio, zoom and the aspect override), so the engine resamples
    /// straight from the decoded frame to display resolution instead of
    /// materializing native-resolution frames (a 4K source rendered into a
    /// 1280x720 window is ~9x less pixel work). `(0, 0)` restores native size.
    pub fn set_render_size(&self, width: u32, height: u32) {
        self.send(Command::SetRenderSize { width, height });
    }

    /// Sets an arbitrary mpv property (string form).
    pub fn set_property(&self, name: &str, value: &str) {
        self.send(Command::SetProperty {
            name: name.to_string(),
            value: value.to_string(),
        });
    }

    /// Sets an mpv *option* (string form). Unlike properties, most options
    /// are consumed when the next file is loaded. Note that CLI/config-only
    /// aliases such as `audio-file`/`sub-file` are rejected here ("option not
    /// found"); attach extra audio/subtitle tracks at runtime with
    /// [`Player::raw_command`] (`audio-add`/`sub-add`) instead.
    pub fn set_option(&self, name: &str, value: &str) {
        self.send(Command::SetOption {
            name: name.to_string(),
            value: value.to_string(),
        });
    }

    /// Runs an arbitrary mpv command, e.g. `["screenshot", "video"]`.
    pub fn raw_command(&self, args: &[&str]) {
        self.send(Command::RawCommand {
            args: args.iter().map(|s| s.to_string()).collect(),
        });
    }

    /// Signals shutdown and waits for the player thread to finish.
    /// Calling this is optional (drop also shuts the player down), but
    /// gives deterministic cleanup.
    pub fn shutdown(self: Arc<Self>) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.send(Command::Shutdown);
        if let Some(handle) = self.join.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // Best effort: the thread notices the flag and tears mpv down.
        let _ = self.cmd_tx.send(Command::Shutdown);
    }
}

// ---------------------------------------------------------------------------
// Player thread
// ---------------------------------------------------------------------------

struct RenderTarget {
    width: u32,
    height: u32,
    stride: usize,
    buffer: Vec<u8>,
}

impl RenderTarget {
    fn new(width: u32, height: u32) -> Self {
        let stride = (width as usize * 4).next_multiple_of(64);
        Self {
            width,
            height,
            stride,
            buffer: vec![0u8; stride * height as usize],
        }
    }
}

fn run_player(
    options: PlayerOptions,
    cmd_rx: Receiver<Command>,
    state: Arc<Mutex<State>>,
    last_frame: Arc<Mutex<Option<Arc<VideoFrame>>>>,
    shutdown: Arc<AtomicBool>,
    on_event: Arc<dyn Fn(Event) + Send>,
) {
    unsafe {
        let ctx = mpv_create();
        if ctx.is_null() {
            on_event(Event::Error("mpv_create() failed".into()));
            return;
        }

        // Base configuration.
        set_opt(&ctx, "no-config", "yes");
        // The render API only works through the libmpv VO; auto-probing would
        // pick gpu-next/gpu (which create their own windows) and ignore our
        // software render context entirely.
        set_opt(&ctx, "vo", "libmpv");
        // We draw our own UI; mpv's OSD would only get in the way.
        set_opt(&ctx, "osd-level", "0");
        // Keep the screensaver away while playing.
        set_opt(&ctx, "stop-screensaver", "yes");
        // Resume support: remember positions between sessions.
        set_opt(&ctx, "save-position-on-quit", "yes");
        if !options.audio {
            set_opt(&ctx, "ao", "null");
        }
        if let Some(level) = &options.log_level {
            let c = to_c_str(level);
            mpv_request_log_messages(ctx, c.as_ptr());
        }
        for (name, value) in &options.extra_options {
            set_opt(&ctx, name, value);
        }

        // Software render context. Must be created before playback starts
        // (i.e. before a VO is created); with `vo=libmpv` set above, the VO
        // picks this context up when the file loads.
        let mut render_ctx: *mut mpv_render_context = std::ptr::null_mut();
        let api_type = to_c_str(MPV_RENDER_API_TYPE_SW);
        let mut create_params = [
            mpv_render_param {
                type_: MPV_RENDER_PARAM_API_TYPE,
                data: api_type.as_ptr() as *mut libc::c_void,
            },
            mpv_render_param {
                type_: MPV_RENDER_PARAM_INVALID,
                data: std::ptr::null_mut(),
            },
        ];
        let ret = mpv_render_context_create(&mut render_ctx, ctx, create_params.as_mut_ptr());
        if ret < 0 || render_ctx.is_null() {
            on_event(Event::Error(format!(
                "could not create mpv render context: {}",
                error_string(ret)
            )));
            mpv_destroy(ctx);
            return;
        }

        let ret = mpv_initialize(ctx);
        if ret < 0 {
            on_event(Event::Error(format!(
                "mpv_initialize() failed: {}",
                error_string(ret)
            )));
            mpv_render_context_free(render_ctx);
            mpv_destroy(ctx);
            return;
        }

        // Observe properties.
        for (tag, name, format) in OBSERVED_PROPERTIES {
            let cname = to_c_str(name);
            let ret = mpv_observe_property(ctx, *tag, cname.as_ptr(), *format);
            if ret < 0 {
                log::debug!("cannot observe {name}: {}", error_string(ret));
            }
        }

        let mut target: Option<RenderTarget> = None;
        // Requested output box (window physical size); `None` = native.
        let mut render_size: Option<(u32, u32)> = None;
        let mut running = true;

        while running {
            if shutdown.load(Ordering::SeqCst) {
                break;
            }

            // 1. Drain pending commands.
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    Command::Shutdown => {
                        running = false;
                        break;
                    }
                    Command::SetRenderSize { width, height } => {
                        render_size = (width > 0 && height > 0).then_some((width, height));
                    }
                    ref c => handle_command(
                        ctx,
                        &state,
                        c,
                        &options,
                    ),
                }
            }
            if !running {
                break;
            }

            // 2. Render a new frame if the video output has one.
            if let Some((w, h)) = video_size(&state) {
                let rotate = state.lock().unwrap().video_rotate.rem_euclid(360);
                // The software renderer cannot rotate: when rotation metadata
                // is set, mpv hands us the unrotated frame and expects the VO
                // to rotate it. We render the raw orientation into a box with
                // swapped dimensions and rotate the pixels in `render_frame`,
                // which yields a frame that fits the requested box upright.
                // Without an explicit render size the box is the video's own
                // display size (post-rotation), so frames come out native.
                let (dw, dh) = if rotate % 180 == 90 { (h, w) } else { (w, h) };
                let (aw, ah) = render_size.unwrap_or((dw, dh));
                let (tw, th) = if rotate % 180 == 90 { (ah, aw) } else { (aw, ah) };
                if target.as_ref().map(|t| (t.width, t.height)) != Some((tw, th)) {
                    target = Some(RenderTarget::new(tw, th));
                }
                let flags = mpv_render_context_update(render_ctx);
                if flags & MPV_RENDER_UPDATE_FRAME != 0 {
                    render_frame(
                        render_ctx,
                        target.as_mut().unwrap(),
                        rotate,
                        &last_frame,
                        &on_event,
                    );
                    // Tell mpv the frame was presented; without this the
                    // playback pacing misbehaves.
                    mpv_render_context_report_swap(render_ctx);
                }
            }

            // 3. Process mpv events.
            let ev = mpv_wait_event(ctx, 0.002);
            if ev.is_null() {
                continue;
            }
            match (*ev).event_id {
                mpv_event_id::MPV_EVENT_NONE => {}
                mpv_event_id::MPV_EVENT_SHUTDOWN => {
                    running = false;
                }
                mpv_event_id::MPV_EVENT_PROPERTY_CHANGE => {
                    let prop = (*ev).data as *mut mpv_event_property;
                    if !prop.is_null() {
                        handle_property_change(&state, prop, &on_event);
                    }
                }
                mpv_event_id::MPV_EVENT_FILE_LOADED => {
                    {
                        let mut s = state.lock().unwrap();
                        s.file_loaded = true;
                        s.idle = false;
                    }
                    sync_all(ctx, &state);
                    update_video_size(ctx, &state, options.native_resolution);
                    on_event(Event::FileLoaded);
                    on_event(Event::StateChanged);
                }
                mpv_event_id::MPV_EVENT_START_FILE => {
                    let mut s = state.lock().unwrap();
                    s.file_loaded = false;
                    s.idle = false;
                }
                mpv_event_id::MPV_EVENT_VIDEO_RECONFIG => {
                    update_video_size(ctx, &state, options.native_resolution);
                }
                mpv_event_id::MPV_EVENT_END_FILE => {
                    let ef = (*ev).data as *mut mpv_event_end_file;
                    let (reason, error) = if ef.is_null() {
                        (MPV_END_FILE_REASON_EOF, 0)
                    } else {
                        ((*ef).reason, (*ef).error)
                    };
                    {
                        let mut s = state.lock().unwrap();
                        s.file_loaded = false;
                        s.tracks.clear();
                    }
                    match reason {
                        4 => on_event(Event::Error(format!(
                            "no se pudo reproducir: {}",
                            error_string(error)
                        ))),
                        5 => {} // redirect: a new file starts immediately
                        _ => on_event(Event::EndFile {
                            eof: reason == MPV_END_FILE_REASON_EOF,
                        }),
                    }
                    on_event(Event::StateChanged);
                }
                mpv_event_id::MPV_EVENT_LOG_MESSAGE => {
                    let msg = (*ev).data as *mut mpv_event_log_message;
                    if !msg.is_null() {
                        let text = c_str_to_string((*msg).text);
                        let prefix = c_str_to_string((*msg).prefix);
                        if !text.trim().is_empty() {
                            on_event(Event::Log {
                                level: (*msg).log_level,
                                prefix,
                                text,
                            });
                        }
                    }
                }
                mpv_event_id::MPV_EVENT_IDLE => {
                    state.lock().unwrap().idle = true;
                    on_event(Event::StateChanged);
                }
                _ => {}
            }
        }

        mpv_render_context_free(render_ctx);
        mpv_terminate_destroy(ctx);
    }
}

// -- helpers ---------------------------------------------------------------

unsafe fn set_opt(ctx: &*mut mpv_handle, name: &str, value: &str) {
    let cname = to_c_str(name);
    let cvalue = to_c_str(value);
    let ret = mpv_set_option_string(*ctx, cname.as_ptr(), cvalue.as_ptr());
    if ret < 0 {
        log::debug!("option {name}={value} rejected: {}", error_string(ret));
    }
}

fn c_str_to_string(ptr: *const libc::c_char) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        unsafe { std::ffi::CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
    }
}

fn video_size(state: &Mutex<State>) -> Option<(u32, u32)> {
    let s = state.lock().unwrap();
    (s.video_width > 0 && s.video_height > 0)
        .then_some((s.video_width, s.video_height))
}

/// Discovers the video dimensions and rotation seen by the video output.
///
/// `video-out-params` is what the VO (and therefore the render context)
/// actually receives, after mpv's filters. The software render backend never
/// rotates: libmpv advertises `VO_CAP_ROTATE90`, so mpv's autorotate filter
/// stays disabled and hands the frames over unrotated with `rotate` set to
/// the value the VO should apply. The engine applies it itself, so it also
/// has to know the pre-rotation display size (`dw`/`dh`, which already
/// account for pixel aspect ratio and container crop).
unsafe fn update_video_size(ctx: *mut mpv_handle, state: &Mutex<State>, native: bool) {
    if !native {
        let mut s = state.lock().unwrap();
        if s.video_width == 0 {
            s.video_width = 1280;
            s.video_height = 720;
        }
        return;
    }
    let Some(json) = get_property_json(ctx, "video-out-params") else {
        return;
    };
    // The node uses different key names across mpv versions; be lenient.
    let pick = |keys: &[&str]| -> Option<u32> {
        for k in keys {
            if let Some(Value::Number(n)) = json.get(k) {
                if let Some(v) = n.as_u64() {
                    return Some(v as u32);
                }
            }
        }
        None
    };
    let w = pick(&["dw", "w", "width"]);
    let h = pick(&["dh", "h", "height"]);
    let rotate = json
        .get("rotate")
        .and_then(|v| v.as_i64())
        .map(|r| (r % 360 + 360) % 360)
        .unwrap_or(0) as i32;
    if let (Some(w), Some(h)) = (w, h) {
        let mut s = state.lock().unwrap();
        if (s.video_width, s.video_height, s.video_rotate) != (w, h, rotate) {
            s.video_width = w;
            s.video_height = h;
            s.video_rotate = rotate;
            log::info!("video size: {w}x{h} rot={rotate}");
        }
    } else {
        log::warn!("could not parse video-out-params: {json}");
    }
}

/// Reads all observed properties once (they may have changed while unobserved
/// or before observation started).
unsafe fn sync_all(ctx: *mut mpv_handle, state: &Mutex<State>) {
    for (tag, name, format) in OBSERVED_PROPERTIES {
        let cname = to_c_str(name);
        match *format {
            mpv_format::MPV_FORMAT_FLAG => {
                let mut v: libc::c_int = 0;
                if mpv_get_property(
                    ctx,
                    cname.as_ptr(),
                    *format,
                    &mut v as *mut _ as *mut libc::c_void,
                ) >= 0
                {
                    apply_flag(state, *tag, v != 0);
                }
            }
            mpv_format::MPV_FORMAT_INT64 => {
                let mut v: i64 = 0;
                let ret = mpv_get_property(
                    ctx,
                    cname.as_ptr(),
                    *format,
                    &mut v as *mut _ as *mut libc::c_void,
                );
                if ret >= 0 {
                    apply_int(state, *tag, v);
                } else if matches!(*tag, TAG_VID | TAG_AID | TAG_SID) {
                    // A failed read means "no track selected": disabled
                    // tracks report a non-integer value.
                    apply_int(state, *tag, 0);
                }
            }
            mpv_format::MPV_FORMAT_DOUBLE => {
                let mut v: f64 = 0.0;
                if mpv_get_property(
                    ctx,
                    cname.as_ptr(),
                    *format,
                    &mut v as *mut _ as *mut libc::c_void,
                ) >= 0
                {
                    apply_double(state, *tag, v);
                }
            }
            mpv_format::MPV_FORMAT_STRING => {
                let mut v: *mut libc::c_char = std::ptr::null_mut();
                if mpv_get_property(
                    ctx,
                    cname.as_ptr(),
                    *format,
                    &mut v as *mut _ as *mut libc::c_void,
                ) >= 0
                {
                    let s = c_str_to_string(v);
                    mpv_free(v as *mut libc::c_void);
                    apply_string(state, *tag, if s.is_empty() { None } else { Some(s) });
                }
            }
            mpv_format::MPV_FORMAT_NODE => {
                if let Some(json) = get_property_json(ctx, name) {
                    apply_node(state, *tag, &json);
                }
            }
            _ => {}
        }
    }
}

unsafe fn handle_command(
    ctx: *mut mpv_handle,
    state: &Mutex<State>,
    cmd: &Command,
    _options: &PlayerOptions,
) {
    match cmd {
        Command::Load { source, append } => {
            let c_source = to_c_str(source);
            let c_mode = to_c_str(if *append { "append" } else { "replace" });
            let c_cmd = to_c_str("loadfile");
            let args = [c_cmd.as_ptr(), c_source.as_ptr(), c_mode.as_ptr(), std::ptr::null()];
            let ret = mpv_command(ctx, args.as_ptr());
            if ret < 0 {
                log::error!("loadfile failed: {}", error_string(ret));
            }
        }
        Command::PlayPause => {
            run_command(ctx, &["cycle", "pause"]);
        }
        Command::SeekRelative { seconds } => {
            run_command(ctx, &["seek", &format_number(*seconds), "relative"]);
        }
        Command::SeekAbsolute { seconds } => {
            run_command(ctx, &["seek", &format_number(*seconds), "absolute"]);
        }
        Command::FrameStep { count } => {
            // Frame stepping implies pause, like in every desktop player.
            set_prop_flag(ctx, "pause", true);
            let name = if *count > 0 { "frame-step" } else { "frame-back-step" };
            for _ in 0..count.abs() {
                run_command(ctx, &[name]);
            }
        }
        Command::SetVolume { volume } => {
            set_prop_double(ctx, "volume", *volume);
        }
        Command::VolumeDelta { delta } => {
            let current = state.lock().unwrap().volume;
            set_prop_double(ctx, "volume", (current + delta).clamp(0.0, 130.0));
        }
        Command::ToggleMute => {
            let current = state.lock().unwrap().mute;
            set_prop_flag(ctx, "mute", !current);
        }
        Command::SetSpeed { speed } => {
            set_prop_double(ctx, "speed", *speed);
        }
        Command::SpeedDelta { delta } => {
            let current = state.lock().unwrap().speed;
            set_prop_double(ctx, "speed", (current + delta).clamp(0.1, 10.0));
        }
        Command::SelectTrack { kind, id } => {
            if *id <= 0 {
                // The property API rejects negative ints for track options
                // (the range check runs before the "no"/"auto" choices are
                // considered), so disabling must go through the string form.
                set_prop_string(ctx, kind.property_name(), "no");
            } else {
                set_prop_int(ctx, kind.property_name(), *id);
            }
        }
        Command::ZoomDelta { delta } => {
            let current = state.lock().unwrap().zoom;
            set_prop_double(ctx, "video-zoom", (current + delta).clamp(-20.0, 20.0));
        }
        Command::SetZoom { zoom } => {
            set_prop_double(ctx, "video-zoom", *zoom);
        }
        Command::SetAspect { aspect } => {
            // While the engine rotates the frames (see the player loop), mpv
            // applies the override to the unrotated picture; invert the ratio
            // so the upright result gets the ratio the user picked.
            let rotated = state.lock().unwrap().video_rotate.rem_euclid(180) == 90;
            let value = match aspect.as_deref() {
                Some(v) if rotated => v
                    .split_once(':')
                    .map(|(a, b)| format!("{b}:{a}"))
                    .unwrap_or_else(|| v.to_string()),
                Some(v) => v.to_string(),
                None => "no".to_string(),
            };
            let cname = to_c_str("video-aspect-override");
            let cvalue = to_c_str(&value);
            let ret = mpv_set_property_string(ctx, cname.as_ptr(), cvalue.as_ptr());
            if ret < 0 {
                log::warn!("video-aspect-override not settable as property ({})", error_string(ret));
                // Fall back to the `set` command.
                run_command(
                    ctx,
                    &["set", "video-aspect-override", &value],
                );
            }
        }
        Command::SetRenderSize { .. } => {
            // Handled by the player loop itself (the target is allocated there).
        }
        Command::SetProperty { name, value } => {
            let cname = to_c_str(name);
            let cvalue = to_c_str(value);
            let ret = mpv_set_property_string(ctx, cname.as_ptr(), cvalue.as_ptr());
            if ret < 0 {
                log::warn!("set property {name} failed: {}", error_string(ret));
            }
        }
        Command::SetOption { name, value } => set_opt(&ctx, name, value),
        Command::RawCommand { args } => {
            let c_args: Vec<CString> = args.iter().map(|a| to_c_str(a)).collect();
            let ptrs: Vec<*const libc::c_char> =
                c_args.iter().map(|c| c.as_ptr()).chain(std::iter::once(std::ptr::null())).collect();
            let ret = mpv_command(ctx, ptrs.as_ptr());
            if ret < 0 {
                log::warn!("command {:?} failed: {}", args, error_string(ret));
            }
        }
        Command::Shutdown => {}
    }
}

unsafe fn run_command(ctx: *mut mpv_handle, args: &[&str]) {
    let c_args: Vec<CString> = args.iter().map(|a| to_c_str(a)).collect();
    let ptrs: Vec<*const libc::c_char> = c_args
        .iter()
        .map(|c| c.as_ptr())
        .chain(std::iter::once(std::ptr::null()))
        .collect();
    let ret = mpv_command(ctx, ptrs.as_ptr());
    if ret < 0 {
        log::warn!("command {:?} failed: {}", args, error_string(ret));
    }
}

unsafe fn set_prop_flag(ctx: *mut mpv_handle, name: &str, value: bool) {
    let cname = to_c_str(name);
    let mut v: libc::c_int = i32::from(value);
    let ret = mpv_set_property(
        ctx,
        cname.as_ptr(),
        mpv_format::MPV_FORMAT_FLAG,
        &mut v as *mut _ as *mut libc::c_void,
    );
    if ret < 0 {
        log::warn!("set {name} failed: {}", error_string(ret));
    }
}

unsafe fn set_prop_int(ctx: *mut mpv_handle, name: &str, value: i64) {
    let cname = to_c_str(name);
    let mut v = value;
    let ret = mpv_set_property(
        ctx,
        cname.as_ptr(),
        mpv_format::MPV_FORMAT_INT64,
        &mut v as *mut _ as *mut libc::c_void,
    );
    if ret < 0 {
        log::warn!("set {name} failed: {}", error_string(ret));
    }
}

unsafe fn set_prop_string(ctx: *mut mpv_handle, name: &str, value: &str) {
    let cname = to_c_str(name);
    let cvalue = to_c_str(value);
    let ret = mpv_set_property_string(ctx, cname.as_ptr(), cvalue.as_ptr());
    if ret < 0 {
        log::warn!("set {name} failed: {}", error_string(ret));
    }
}

unsafe fn set_prop_double(ctx: *mut mpv_handle, name: &str, value: f64) {
    let cname = to_c_str(name);
    let mut v = value;
    let ret = mpv_set_property(
        ctx,
        cname.as_ptr(),
        mpv_format::MPV_FORMAT_DOUBLE,
        &mut v as *mut _ as *mut libc::c_void,
    );
    if ret < 0 {
        log::warn!("set {name} failed: {}", error_string(ret));
    }
}

fn format_number(v: f64) -> String {
    // Avoid scientific notation and keep reasonable precision.
    format!("{v:.6}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
}

/// Copy a padded BGRA source buffer into a tightly packed BGRA destination,
/// rotating clockwise by `rotate` degrees and forcing alpha to 255 (mpv's
/// `bgr0` leaves it undefined). The caller sizes `dst` to the rotated frame:
/// `sw`/`sh` for 0/180 and swapped for 90/270.
fn copy_rotated_bgra(
    src: &[u8],
    sw: usize,
    sh: usize,
    stride: usize,
    dst: &mut [u8],
    rotate: i32,
) {
    #[inline(always)]
    fn put(dst: &mut [u8], o: usize, src: &[u8], i: usize) {
        dst[o] = src[i];
        dst[o + 1] = src[i + 1];
        dst[o + 2] = src[i + 2];
        dst[o + 3] = 0xFF;
    }

    // Tile the source for quarter turns: both the source row reads and the
    // destination writes stay cache-friendly instead of striding through a
    // whole column.
    const TILE: usize = 32;

    match rotate.rem_euclid(360) {
        90 => {
            // (sx, sy) -> (sh - 1 - sy, sx); destination is sh wide.
            for sy0 in (0..sh).step_by(TILE) {
                for sx0 in (0..sw).step_by(TILE) {
                    for sy in sy0..(sy0 + TILE).min(sh) {
                        let srow = sy * stride;
                        let dx = sh - 1 - sy;
                        for sx in sx0..(sx0 + TILE).min(sw) {
                            let o = (sx * sh + dx) * 4;
                            put(dst, o, src, srow + sx * 4);
                        }
                    }
                }
            }
        }
        180 => {
            // (sx, sy) -> (sw - 1 - sx, sh - 1 - sy).
            for sy in 0..sh {
                let srow = sy * stride;
                let drow = (sh - 1 - sy) * sw * 4;
                for sx in 0..sw {
                    put(dst, drow + (sw - 1 - sx) * 4, src, srow + sx * 4);
                }
            }
        }
        270 => {
            // (sx, sy) -> (sy, sw - 1 - sx); destination is sh wide.
            for sy0 in (0..sh).step_by(TILE) {
                for sx0 in (0..sw).step_by(TILE) {
                    for sy in sy0..(sy0 + TILE).min(sh) {
                        let srow = sy * stride;
                        let dx = sy;
                        for sx in sx0..(sx0 + TILE).min(sw) {
                            let dy = sw - 1 - sx;
                            let o = (dy * sh + dx) * 4;
                            put(dst, o, src, srow + sx * 4);
                        }
                    }
                }
            }
        }
        _ => {
            // 0°, or an arbitrary angle mpv already applied in its filter
            // chain (then the frame is upright with rotate == 0).
            for sy in 0..sh {
                let srow = sy * stride;
                let drow = sy * sw * 4;
                for sx in 0..sw {
                    put(dst, drow + sx * 4, src, srow + sx * 4);
                }
            }
        }
    }
}

unsafe fn render_frame(
    render_ctx: *mut mpv_render_context,
    target: &mut RenderTarget,
    rotate: i32,
    last_frame: &Mutex<Option<Arc<VideoFrame>>>,
    on_event: &Arc<dyn Fn(Event) + Send>,
) {
    let (w, h) = (target.width, target.height);
    let mut size = [w as libc::c_int, h as libc::c_int];
    let mut stride = target.stride;
    let format = to_c_str("bgr0");

    let mut params = [
        mpv_render_param {
            type_: MPV_RENDER_PARAM_SW_SIZE,
            data: size.as_mut_ptr() as *mut libc::c_void,
        },
        mpv_render_param {
            type_: MPV_RENDER_PARAM_SW_FORMAT,
            data: format.as_ptr() as *mut libc::c_void,
        },
        mpv_render_param {
            type_: MPV_RENDER_PARAM_SW_STRIDE,
            data: &mut stride as *mut _ as *mut libc::c_void,
        },
        mpv_render_param {
            type_: MPV_RENDER_PARAM_SW_POINTER,
            data: target.buffer.as_mut_ptr() as *mut libc::c_void,
        },
        mpv_render_param {
            type_: MPV_RENDER_PARAM_INVALID,
            data: std::ptr::null_mut(),
        },
    ];

    let ret = mpv_render_context_render(render_ctx, params.as_mut_ptr());
    if ret < 0 {
        log::error!("mpv_render_context_render failed: {}", error_string(ret));
        return;
    }

    // Compact the (possibly padded) render buffer into a tight BGRA buffer,
    // rotate it upright when mpv delegated rotation to the VO and make sure
    // alpha is opaque.
    let (out_w, out_h) = if rotate % 180 == 90 {
        (h, w)
    } else {
        (w, h)
    };
    let mut out = vec![0u8; out_w as usize * out_h as usize * 4];
    copy_rotated_bgra(
        &target.buffer,
        w as usize,
        h as usize,
        target.stride,
        &mut out,
        rotate,
    );

    let frame = Arc::new(VideoFrame {
        width: out_w,
        height: out_h,
        data: out,
    });
    *last_frame.lock().unwrap() = Some(Arc::clone(&frame));
    on_event(Event::Frame(frame));
}

unsafe fn handle_property_change(
    state: &Mutex<State>,
    prop: *mut mpv_event_property,
    on_event: &Arc<dyn Fn(Event) + Send>,
) {
    let name = c_str_to_string((*prop).name);
    let tag = OBSERVED_PROPERTIES
        .iter()
        .find(|(_, n, _)| *n == name.as_str())
        .map(|(t, _, _)| *t);
    let Some(tag) = tag else { return };

    match (*prop).format {
        mpv_format::MPV_FORMAT_FLAG => {
            let v = *((*prop).data as *mut libc::c_int);
            apply_flag(state, tag, v != 0);
        }
        mpv_format::MPV_FORMAT_INT64 => {
            let v = *((*prop).data as *mut i64);
            apply_int(state, tag, v);
        }
        mpv_format::MPV_FORMAT_DOUBLE => {
            let v = *((*prop).data as *mut f64);
            apply_double(state, tag, v);
        }
        mpv_format::MPV_FORMAT_STRING => {
            let v = *((*prop).data as *mut *mut libc::c_char);
            let s = c_str_to_string(v);
            apply_string(state, tag, if s.is_empty() { None } else { Some(s) });
        }
        mpv_format::MPV_FORMAT_NODE => {
            // The node data is only valid during the event; convert now.
            let node = (*prop).data as *mut mpv_node;
            if node.is_null() {
                return;
            }
            let json = (*node).to_json();
            free_node(&mut *node);
            apply_node(state, tag, &json);
        }
        // Format NONE means the value is currently unavailable. For the
        // track properties this happens when the track gets disabled (the
        // property then reports "no track" instead of an integer); record
        // that as 0 so the UI can show "off".
        mpv_format::MPV_FORMAT_NONE => {
            if matches!(tag, TAG_VID | TAG_AID | TAG_SID) {
                apply_int(state, tag, 0);
            }
        }
        _ => return,
    }
    on_event(Event::StateChanged);
}

fn apply_flag(state: &Mutex<State>, tag: u64, value: bool) {
    let mut s = state.lock().unwrap();
    match tag {
        TAG_PAUSE => s.paused = value,
        TAG_MUTE => s.mute = value,
        _ => {}
    }
}

fn apply_int(state: &Mutex<State>, tag: u64, value: i64) {
    let mut s = state.lock().unwrap();
    match tag {
        TAG_VID => s.vid = value,
        TAG_AID => s.aid = value,
        TAG_SID => s.sid = value,
        _ => {}
    }
}

fn apply_double(state: &Mutex<State>, tag: u64, value: f64) {
    let mut s = state.lock().unwrap();
    match tag {
        TAG_TIME_POS => s.time_pos = Some(value),
        TAG_DURATION => s.duration = if value > 0.0 { Some(value) } else { None },
        TAG_SPEED => s.speed = value,
        TAG_VOLUME => s.volume = value,
        TAG_ZOOM => s.zoom = value,
        _ => {}
    }
}

fn apply_string(state: &Mutex<State>, tag: u64, value: Option<String>) {
    let mut s = state.lock().unwrap();
    match tag {
        TAG_PATH => s.path = value,
        TAG_MEDIA_TITLE => s.media_title = value,
        TAG_VIDEO_CODEC => s.video_codec = value,
        TAG_AUDIO_CODEC => s.audio_codec = value,
        TAG_ASPECT => {
            // mpv reports the "auto" aspect as "-2"/"-2.000000"/"no";
            // normalize those to None so callers don't need to know the
            // sentinel values.
            s.aspect_override = value.filter(|v| {
                !matches!(v.as_str(), "" | "no" | "auto" | "-2" | "-2.000000")
            });
        }
        _ => {}
    }
}

fn apply_node(state: &Mutex<State>, tag: u64, json: &Value) {
    match tag {
        TAG_TRACK_LIST => {
            let tracks = parse_track_list(json);
            state.lock().unwrap().tracks = tracks;
        }
        _ => {}
    }
}

fn parse_track_list(json: &Value) -> Vec<Track> {
    let Some(items) = json.as_array() else {
        return vec![];
    };
    let mut tracks = Vec::with_capacity(items.len());
    for item in items {
        let Some(kind_str) = item.get("type").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(kind) = TrackKind::from_mpv(kind_str) else {
            continue;
        };
        let id = item.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
        let index = item.get("index").and_then(|v| v.as_i64()).unwrap_or(0);
        let opt_str = |key: &str| {
            item.get(key)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        };
        tracks.push(Track {
            id,
            kind,
            index,
            title: opt_str("title"),
            lang: opt_str("lang"),
            codec: opt_str("codec"),
            external: item.get("external").and_then(|v| v.as_bool()).unwrap_or(false),
            default: item.get("default").and_then(|v| v.as_bool()).unwrap_or(false),
            forced: item.get("forced").and_then(|v| v.as_bool()).unwrap_or(false),
            width: item.get("w").and_then(|v| v.as_i64()),
            height: item.get("h").and_then(|v| v.as_i64()),
        });
    }
    tracks
}

// mpv_end_file_reason constants (mirror client.h).
const MPV_END_FILE_REASON_EOF: i32 = 0;

#[cfg(test)]
mod tests {
    use super::copy_rotated_bgra;

    /// 2x3 source with a padded stride. Pixel (x, y) stores B=x, G=y on
    /// purpose (alpha starts as 0 so we can check it gets forced opaque).
    fn source() -> (Vec<u8>, usize) {
        let (sw, sh) = (2usize, 3usize);
        let stride = sw * 4 + 12; // non-zero row padding
        let mut buf = vec![0xAAu8; stride * sh];
        for y in 0..sh {
            for x in 0..sw {
                let o = y * stride + x * 4;
                buf[o] = x as u8;
                buf[o + 1] = y as u8;
                buf[o + 2] = 7;
                buf[o + 3] = 0;
            }
        }
        (buf, stride)
    }

    fn pixel(dst: &[u8], w: usize, x: usize, y: usize) -> [u8; 4] {
        let o = (y * w + x) * 4;
        [dst[o], dst[o + 1], dst[o + 2], dst[o + 3]]
    }

    #[test]
    fn rotation_zero_compacts_stride_and_sets_alpha() {
        let (src, stride) = source();
        let mut dst = vec![0u8; 2 * 3 * 4];
        copy_rotated_bgra(&src, 2, 3, stride, &mut dst, 0);
        for y in 0..3 {
            for x in 0..2 {
                assert_eq!(pixel(&dst, 2, x, y), [x as u8, y as u8, 7, 255]);
            }
        }
    }

    #[test]
    fn rotation_90_is_clockwise() {
        let (src, stride) = source();
        // Clockwise 90: source 2x3 -> output 3x2, top-left moves top-right.
        let mut dst = vec![0u8; 3 * 2 * 4];
        copy_rotated_bgra(&src, 2, 3, stride, &mut dst, 90);
        for y in 0..2 {
            for x in 0..3 {
                // dst(x, y) comes from src(y, sh-1-x).
                assert_eq!(
                    pixel(&dst, 3, x, y),
                    [y as u8, (3 - 1 - x) as u8, 7, 255]
                );
            }
        }
    }

    #[test]
    fn rotation_180_flips_both_axes() {
        let (src, stride) = source();
        let mut dst = vec![0u8; 2 * 3 * 4];
        copy_rotated_bgra(&src, 2, 3, stride, &mut dst, 180);
        for y in 0..3 {
            for x in 0..2 {
                assert_eq!(
                    pixel(&dst, 2, x, y),
                    [(2 - 1 - x) as u8, (3 - 1 - y) as u8, 7, 255]
                );
            }
        }
    }

    #[test]
    fn rotation_270_is_counter_clockwise() {
        let (src, stride) = source();
        let mut dst = vec![0u8; 3 * 2 * 4];
        copy_rotated_bgra(&src, 2, 3, stride, &mut dst, 270);
        for y in 0..2 {
            for x in 0..3 {
                // dst(x, y) comes from src(sw-1-y, x).
                assert_eq!(
                    pixel(&dst, 3, x, y),
                    [(2 - 1 - y) as u8, x as u8, 7, 255]
                );
            }
        }
    }
}