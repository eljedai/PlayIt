//! Downloading to the user's videos folder.
//!
//! * **YouTube**: resolves the highest-quality video-only and audio-only
//!   streams (innertube-rs, MWEB client) and remuxes them without re-encoding
//!   into a Matroska file with `ffmpeg -c copy`. MKV is the universal lossless
//!   container for the combinations YouTube serves (VP9/AV1/H.264 video +
//!   Opus/AAC audio).
//! * **Torrent**: handled by [`crate::torrent::download`].
//!
//! Destination: `$XDG_VIDEOS_DIR/PlayNow` (from `~/.config/user-dirs.dirs`,
//! e.g. `~/Vídeos/PlayNow`), falling back to `~/Videos/PlayNow`.

use std::fs;
use std::io::{BufRead as _, BufReader, Read as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use futures::channel::mpsc::UnboundedSender;

use crate::app::UiEvent;

// -- destination paths ------------------------------------------------------

/// Videos directory (XDG). Reads `XDG_VIDEOS_DIR` from `user-dirs.dirs` so
/// localized folders (`~/Vídeos`) are honoured; falls back to `~/Videos`.
pub(crate) fn videos_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    if let Ok(contents) = fs::read_to_string(config.join("user-dirs.dirs")) {
        if let Some(dir) = parse_user_dirs(&contents, &home) {
            return dir;
        }
    }
    let videos = home.join("Videos");
    if videos.is_dir() { videos } else { home }
}

/// Parse `XDG_VIDEOS_DIR="..."` from the contents of `user-dirs.dirs`.
/// `$HOME` is expanded; relative paths are ignored.
fn parse_user_dirs(contents: &str, home: &Path) -> Option<PathBuf> {
    for line in contents.lines() {
        let line = line.trim();
        let Some(value) = line.strip_prefix("XDG_VIDEOS_DIR=") else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        if let Some(rest) = value.strip_prefix("$HOME") {
            return Some(home.join(rest.trim_start_matches('/')));
        }
        if value.starts_with('/') {
            return Some(PathBuf::from(value));
        }
    }
    None
}

/// Directory downloads are written to: `<videos>/PlayNow` (created on demand).
pub(crate) fn downloads_dir() -> PathBuf {
    let dir = videos_dir().join("PlayNow");
    let _ = fs::create_dir_all(&dir);
    dir
}

/// Make a title/filename safe: forbidden path characters and control chars
/// become spaces, whitespace collapses, leading/trailing dots and spaces are
/// stripped and the result is capped at 180 characters. May be empty when the
/// input contains nothing usable; callers pick a fallback name.
pub(crate) fn sanitize_filename(name: &str) -> String {
    let mapped: String = name
        .chars()
        .map(|c| {
            if c.is_control()
                || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = mapped.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(|c: char| c == '.' || c == ' ');
    trimmed
        .chars()
        .take(180)
        .collect::<String>()
        .trim_end_matches(|c: char| c == '.' || c == ' ')
        .to_string()
}

/// `dir/stem.ext`, or `dir/stem (N).ext` when that already exists.
pub(crate) fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    for n in 1u32.. {
        let cand = dir.join(format!("{stem} ({n}).{ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    unreachable!()
}

/// A not-yet-existing directory `dir/name`, or `dir/name (N)` on collision.
pub(crate) fn unique_dir_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    for n in 1u32.. {
        let cand = dir.join(format!("{name} ({n})"));
        if !cand.exists() {
            return cand;
        }
    }
    unreachable!()
}

/// Human-readable byte count for progress labels (e.g. `12.3 MB`).
pub(crate) fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i + 1 < UNITS.len() {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", UNITS[i])
}

// -- YouTube ----------------------------------------------------------------

/// Start downloading a YouTube URL at maximum quality on a helper thread.
/// Progress arrives as [`UiEvent::DownloadProgress`] and the outcome as
/// [`UiEvent::DownloadFinished`].
pub(crate) fn download_youtube(source: &str, ui_tx: UnboundedSender<UiEvent>) {
    let source = source.to_string();
    let tx = ui_tx.clone();
    let spawned = std::thread::Builder::new()
        .name("yt-download".into())
        .spawn(move || {
            let progress_tx = tx.clone();
            let result = run_youtube_download(&source, &downloads_dir(), |msg| {
                let _ = progress_tx.unbounded_send(UiEvent::DownloadProgress(msg));
            });
            let _ = tx.unbounded_send(UiEvent::DownloadFinished(
                result
                    .map(|p| p.display().to_string())
                    .map_err(|e| format!("{e:#}")),
            ));
        });
    if let Err(e) = spawned {
        let _ = ui_tx.unbounded_send(UiEvent::DownloadFinished(Err(format!(
            "no se pudo iniciar la descarga: {e}"
        ))));
    }
}

/// Resolve the best streams for `source`, download them with ffmpeg (stream
/// copy, no re-encoding) into `dest_dir` and return the new file's path.
pub(crate) fn run_youtube_download(
    source: &str,
    dest_dir: &Path,
    mut progress: impl FnMut(String),
) -> Result<PathBuf> {
    fs::create_dir_all(dest_dir)
        .with_context(|| format!("no se pudo crear {}", dest_dir.display()))?;

    progress("YouTube: resolviendo…".to_string());
    let stream =
        crate::youtube::resolve(source).context("no se pudo resolver el vídeo de YouTube")?;
    if crate::youtube::is_youtube_url(&stream.playback_url) {
        bail!("no se pudo resolver un flujo directo de YouTube");
    }

    let title = stream
        .title
        .clone()
        .unwrap_or_else(|| "Vídeo de YouTube".to_string());
    let stem = {
        let s = sanitize_filename(&title);
        if s.is_empty() { "video".to_string() } else { s }
    };
    let final_path = unique_path(dest_dir, &stem, "mkv");
    let part_path = final_path.with_extension("mkv.part");
    let _ = fs::remove_file(&part_path);

    progress("YouTube: descargando…".to_string());
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-nostdin")
        .arg("-y")
        .arg("-progress")
        .arg("pipe:1")
        .arg("-nostats")
        .arg("-i")
        .arg(&stream.playback_url);
    let has_audio_url = stream.audio_url.is_some();
    if let Some(audio) = &stream.audio_url {
        cmd.arg("-i").arg(audio);
    }
    cmd.arg("-map").arg("0:v:0");
    cmd.arg("-map").arg(if has_audio_url { "1:a:0" } else { "0:a:0?" });
    cmd.args(["-c", "copy", "-f", "matroska"]).arg(&part_path);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // If the app exits mid-download, take ffmpeg down with it instead of
    // leaving an orphan writing a `.part` file.
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(anyhow!(
                "ffmpeg no está instalado (hace falta para descargar de YouTube)"
            ));
        }
        Err(e) => return Err(e).context("no se pudo lanzar ffmpeg"),
    };

    // Drain stderr on a helper thread so the pipe can never fill while we
    // parse progress from stdout.
    let stderr_pipe = child.stderr.take();
    let stderr_reader = std::thread::Builder::new()
        .name("ffmpeg-err".into())
        .spawn(move || {
            let mut text = String::new();
            if let Some(mut err) = stderr_pipe {
                let _ = err.read_to_string(&mut text);
            }
            text
        })
        .ok();

    let duration_us = stream
        .duration
        .map(|d| (d * 1_000_000.0).round() as u64);
    let mut last_pct: Option<u32> = None;
    let mut last_sent = Instant::now() - Duration::from_secs(5);
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            // ffmpeg reports microseconds in both fields (historical naming).
            let value = line
                .strip_prefix("out_time_us=")
                .or_else(|| line.strip_prefix("out_time_ms="));
            let Some(value) = value else { continue };
            let Ok(us) = value.trim().parse::<u64>() else {
                continue;
            };
            let Some(total) = duration_us.filter(|t| *t > 0) else {
                continue;
            };
            let pct = ((us.min(total) * 100) / total) as u32;
            if last_pct != Some(pct) && last_sent.elapsed() >= Duration::from_millis(400) {
                last_pct = Some(pct);
                last_sent = Instant::now();
                progress(format!("YouTube: {pct}%"));
            }
        }
    }

    let status = child.wait().context("esperando a ffmpeg")?;
    let stderr = stderr_reader
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    if !status.success() {
        let _ = fs::remove_file(&part_path);
        let detail: String = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("error desconocido")
            .chars()
            .take(200)
            .collect();
        return Err(anyhow!("ffmpeg falló: {detail}"));
    }

    progress("YouTube: finalizando…".to_string());
    fs::rename(&part_path, &final_path)
        .with_context(|| format!("no se pudo renombrar a {}", final_path.display()))?;
    Ok(final_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xdg_videos_dir() {
        let home = Path::new("/home/ana");
        let cfg = "# comentario\nXDG_DOWNLOAD_DIR=\"$HOME/Descargas\"\nXDG_VIDEOS_DIR=\"$HOME/Vídeos\"\n";
        assert_eq!(parse_user_dirs(cfg, home), Some(home.join("Vídeos")));
        assert_eq!(
            parse_user_dirs("XDG_VIDEOS_DIR=\"/data/videos\"\n", home),
            Some(PathBuf::from("/data/videos"))
        );
        assert_eq!(
            parse_user_dirs("XDG_VIDEOS_DIR=\"$HOME\"\n", home),
            Some(home.to_path_buf())
        );
        assert_eq!(parse_user_dirs("XDG_MUSIC_DIR=\"$HOME/Música\"\n", home), None);
        assert_eq!(parse_user_dirs("XDG_VIDEOS_DIR=\"relative/path\"\n", home), None);
    }

    #[test]
    fn sanitizes_titles() {
        assert_eq!(
            sanitize_filename("AC/DC: Live in \"París\"?"),
            "AC DC Live in París"
        );
        assert_eq!(sanitize_filename("  ..hola   mundo..  "), "hola mundo");
        assert_eq!(sanitize_filename("a\tb\nc"), "a b c");
        assert_eq!(sanitize_filename("///"), "");
        let long = "x".repeat(400);
        assert_eq!(sanitize_filename(&long).chars().count(), 180);
    }

    #[test]
    fn unique_paths_avoid_collisions() {
        let dir = std::env::temp_dir().join(format!("playnow-dl-unique-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let p0 = unique_path(&dir, "Vídeo", "mkv");
        assert_eq!(p0, dir.join("Vídeo.mkv"));
        fs::write(&p0, b"x").unwrap();
        let p1 = unique_path(&dir, "Vídeo", "mkv");
        assert_eq!(p1, dir.join("Vídeo (1).mkv"));
        fs::write(&p1, b"x").unwrap();
        assert_eq!(unique_path(&dir, "Vídeo", "mkv"), dir.join("Vídeo (2).mkv"));

        let d0 = unique_dir_path(&dir, "Torrent");
        assert_eq!(d0, dir.join("Torrent"));
        fs::create_dir(&d0).unwrap();
        assert_eq!(unique_dir_path(&dir, "Torrent"), dir.join("Torrent (1)"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_byte_counts() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(2048), "2.0 KB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MB");
    }

    /// Live-network end-to-end download of a small Short at maximum quality.
    /// Run with `cargo test -p playnow downloads_real_youtube -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn downloads_real_youtube_video_at_max_quality() {
        let dir = std::env::temp_dir().join(format!("playnow-dl-real-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut msgs = Vec::new();
        let path = run_youtube_download(
            "https://www.youtube.com/watch?v=ageWrG_6qqc",
            &dir,
            |m| msgs.push(m),
        )
        .expect("download should succeed");
        assert!(path.exists());
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("mkv"));

        let bytes = fs::read(&path).unwrap();
        assert!(bytes.len() > 500_000, "unexpectedly small: {} bytes", bytes.len());
        assert_eq!(&bytes[..4], &[0x1A, 0x45, 0xDF, 0xA3], "not Matroska");

        // ffprobe: the video stream must be the best available resolution for
        // this Short (720x1280) and audio must have been muxed in.
        let out = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type,width,height",
                "-of",
                "csv=p=0",
            ])
            .arg(&path)
            .output()
            .expect("ffprobe");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("video,720,1280"), "streams:\n{text}");
        assert!(
            text.lines().any(|l| l.starts_with("audio")),
            "no audio stream:\n{text}"
        );
        eprintln!(
            "downloaded {} ({} bytes), {} progress messages",
            path.display(),
            bytes.len(),
            msgs.len()
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
