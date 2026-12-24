//! Native file chooser for "Abrir archivo": xdg-desktop-portal (via
//! [`ashpd`]) first, then `kdialog`, then `zenity`. Everything runs on a
//! dedicated thread (the portal future is driven by smol) so the UI never
//! blocks; the picked path arrives on the UI channel as
//! [`UiEvent::FilePicked`].

use std::path::{Path, PathBuf};
use std::process::Command;

use futures::channel::mpsc::UnboundedSender;

use crate::app::UiEvent;

/// Extensions offered by the "media" filter (video, audio, subtitles,
/// torrents). Kept in sync with the old in-app browser's list, plus
/// `.torrent` because the app's `begin_load` understands it.
const MEDIA_EXTS: [&str; 34] = [
    "mp4", "mkv", "avi", "mov", "webm", "m4v", "mpg", "mpeg", "wmv", "flv", "ts", "m2ts", "3gp",
    "ogv", "mp3", "aac", "flac", "ogg", "oga", "opus", "m4a", "wav", "wma", "ape", "alac", "mka",
    "srt", "ass", "ssa", "vtt", "sub", "torrent", "m3u", "m3u8",
];

/// Outcome of trying one chooser backend.
enum Pick {
    /// The user picked a file.
    Picked(String),
    /// The user cancelled — do not offer another dialog on top of it.
    Cancelled,
    /// The backend is unavailable or failed; try the next one.
    Unavailable,
}

/// Opens the native file chooser on a helper thread. `start` is the suggested
/// initial directory (usually the folder of the current media). The picked
/// path arrives as [`UiEvent::FilePicked`].
pub fn open(ui_tx: UnboundedSender<UiEvent>, start: Option<&Path>) {
    open_with(ui_tx, start, UiEvent::FilePicked);
}

/// Like [`open`], but the picked path arrives as
/// [`UiEvent::PlaylistFilePicked`] (add to playlist instead of playing).
pub fn open_for_playlist(ui_tx: UnboundedSender<UiEvent>, start: Option<&Path>) {
    open_with(ui_tx, start, UiEvent::PlaylistFilePicked);
}

fn open_with(
    ui_tx: UnboundedSender<UiEvent>,
    start: Option<&Path>,
    event: fn(String) -> UiEvent,
) {
    // Own the path before crossing the thread boundary.
    let start = start.map(Path::to_path_buf);
    std::thread::Builder::new()
        .name("file-dialog".into())
        .spawn(move || {
            // 1) xdg-desktop-portal — the truly native dialog (KDE/GNOME/…).
            // ashpd 0.13 runs on the async-io runtime; smol drives it (the
            // same combination gpui_platform_linux uses for its portal calls).
            let portal = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                smol::block_on(portal_pick(start.as_deref()))
            }));
            match portal {
                Ok(Ok(Some(path))) => {
                    let _ = ui_tx.unbounded_send(event(path));
                    return;
                }
                // Cancelled (or the portal interaction ended oddly): respect
                // that and do not stack another dialog on top.
                Ok(Ok(None)) => return,
                Ok(Err(e)) => log::warn!("portal file chooser failed: {e}"),
                Err(_) => log::warn!("portal file chooser panicked"),
            }

            // 2) kdialog, 3) zenity — synchronous subprocesses.
            match fallback_pick(start.as_deref()) {
                Pick::Picked(path) => {
                    let _ = ui_tx.unbounded_send(event(path));
                }
                Pick::Cancelled => {}
                Pick::Unavailable => {
                    let _ = ui_tx.unbounded_send(UiEvent::Toast(
                        "No se encontró ningún selector de archivos".to_string(),
                    ));
                }
            }
        })
        .ok();
}

/// Asks xdg-desktop-portal for a file. `Ok(None)` means "user cancelled";
/// an `Err` means the portal itself failed and a fallback should be tried.
async fn portal_pick(start: Option<&Path>) -> ashpd::Result<Option<String>> {
    use ashpd::desktop::file_chooser::{FileFilter, SelectedFiles};

    let mut media = FileFilter::new("Medios y torrents");
    for ext in MEDIA_EXTS {
        media = media.glob(&format!("*.{ext}"));
    }
    // `current_folder` fails only on interior NUL bytes; filtering them out
    // keeps the builder chain total (no error recovery after the move).
    let start_dir = start.filter(|d| d.is_dir() && !d.as_os_str().as_encoded_bytes().contains(&0));
    let req = SelectedFiles::open_file()
        .title("Abrir archivo")
        .accept_label("Abrir")
        .modal(true)
        .filter(media)
        .filter(FileFilter::new("Todos los archivos").glob("*"))
        .current_folder::<&Path>(start_dir)
        .expect("interior NUL bytes were filtered out of the start folder");

    // `send` joins the D-Bus call with the Response signal, i.e. it only
    // returns once the user answered. A transport error here therefore means
    // "portal unavailable", not "user cancelled".
    let request = req.send().await?;
    let files = match request.response() {
        Ok(files) => files,
        Err(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let uri = files.uris().first().map(|u| u.as_str()).unwrap_or("");
    Ok(file_uri_to_path(uri).map(|p| p.to_string_lossy().into_owned()))
}

/// Tries `kdialog` and then `zenity`. Both print the chosen path on stdout
/// and exit 1 when the user cancels.
fn fallback_pick(start: Option<&Path>) -> Pick {
    let start_dir = start
        .filter(|d| d.is_dir())
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from));
    let Some(dir) = start_dir else {
        return Pick::Unavailable;
    };

    // kdialog: "<description> (<glob> <glob>)|<description2> (<glob>)"
    let globs = MEDIA_EXTS
        .iter()
        .map(|e| format!("*.{e}"))
        .collect::<Vec<_>>()
        .join(" ");
    let kdialog_filter = format!("Medios y torrents ({globs})|Todos los archivos (*)");
    let kresult = run_chooser(
        "kdialog",
        &[
            "--getopenfilename".to_string(),
            dir.to_string_lossy().into_owned(),
            kdialog_filter,
        ],
    );
    match kresult {
        Pick::Picked(_) | Pick::Cancelled => return kresult,
        Pick::Unavailable => {}
    }

    // zenity: repeatable --file-filter="NAME | GLOB GLOB"
    let zenity_filter = format!("Medios y torrents | {globs}");
    let args = vec![
        "--file-selection".to_string(),
        "--title".to_string(),
        "Abrir archivo".to_string(),
        "--filename".to_string(),
        dir.to_string_lossy().into_owned(),
        "--file-filter".to_string(),
        zenity_filter,
        "--file-filter".to_string(),
        "Todos los archivos | *".to_string(),
    ];
    run_chooser("zenity", &args)
}

/// Runs a chooser binary and maps its outcome onto [`Pick`]. A missing
/// binary or a crash maps to [`Pick::Unavailable`]; exit code 1 is the
/// standard "user cancelled" for both kdialog and zenity.
fn run_chooser(program: &str, args: &[String]) -> Pick {
    let output = Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output();
    match output {
        Err(_) => Pick::Unavailable,
        Ok(out) if out.status.success() => {
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if path.is_empty() {
                Pick::Unavailable
            } else {
                Pick::Picked(path)
            }
        }
        Ok(out) if out.status.code() == Some(1) => Pick::Cancelled,
        Ok(_) => Pick::Unavailable,
    }
}

/// Converts a `file://` URI (percent-encoded) into a path. Returns `None`
/// for anything that is not a plain local file URI.
fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // file:///path → rest starts with '/'; file://localhost/path skips the
    // (empty or localhost) authority, restoring the leading slash.
    let path = if rest.starts_with('/') {
        rest.to_string()
    } else {
        format!("/{}", rest.split_once('/')?.1)
    };
    Some(PathBuf::from(percent_decode(&path)?))
}

/// Minimal percent-decoder (`%XX` → byte); used for portal `file://` URIs
/// and magnet display names.
pub(crate) fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uri_roundtrip() {
        assert_eq!(
            file_uri_to_path("file:///home/zan/V%C3%ADdeos/pel%C3%ADcula.mp4").unwrap(),
            PathBuf::from("/home/zan/Vídeos/película.mp4")
        );
        assert_eq!(
            file_uri_to_path("file:///tmp/con%20espacio/x.mkv").unwrap(),
            PathBuf::from("/tmp/con espacio/x.mkv")
        );
        assert_eq!(
            file_uri_to_path("file://localhost/tmp/x.mp4").unwrap(),
            PathBuf::from("/tmp/x.mp4")
        );
        // Non-file URIs and malformed encodings are rejected.
        assert!(file_uri_to_path("https://example.com/x.mp4").is_none());
        assert!(file_uri_to_path("file:///tmp/%zz.mp4").is_none());
    }

    #[test]
    fn media_filter_covers_torrents() {
        assert!(MEDIA_EXTS.contains(&"torrent"));
        assert!(MEDIA_EXTS.contains(&"mp4"));
    }
}