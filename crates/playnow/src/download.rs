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
use std::os::unix::fs::FileExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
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

/// Chunk size and worker count for the parallel ranged download. YouTube
/// throttles each HTTP connection to a few MB/s; many range requests on
/// separate connections in parallel go an order of magnitude faster.
const CHUNK_SIZE: u64 = 8 * 1024 * 1024;
const WORKERS: usize = 8;

/// Progress callback shared with the worker tasks.
type ProgressEmit = Arc<dyn Fn(String) + Send + Sync>;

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
            let result = run_youtube_download(&source, &downloads_dir(), move |msg| {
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

fn emit_of<F>(progress: &Arc<std::sync::Mutex<F>>) -> ProgressEmit
where
    F: FnMut(String) + Send + 'static,
{
    let p = Arc::clone(progress);
    Arc::new(move |msg: String| {
        if let Ok(mut f) = p.lock() {
            f(msg);
        }
    })
}

/// Resolve the best streams for `source`, download them into `dest_dir` and
/// return the new file's path. Video and audio streams are fetched in
/// parallel by byte ranges and remuxed losslessly (ffmpeg `-c copy`) to MKV.
pub(crate) fn run_youtube_download(
    source: &str,
    dest_dir: &Path,
    progress: impl FnMut(String) + Send + 'static,
) -> Result<PathBuf> {
    fs::create_dir_all(dest_dir)
        .with_context(|| format!("no se pudo crear {}", dest_dir.display()))?;
    let progress = Arc::new(std::sync::Mutex::new(progress));
    let emit = emit_of(&progress);

    emit("YouTube: resolviendo…".to_string());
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
    let video_tmp = final_path.with_extension("video.part");
    let audio_tmp = final_path.with_extension("audio.part");
    let cleanup = |paths: &[&Path]| {
        for p in paths {
            let _ = fs::remove_file(p);
        }
    };
    cleanup(&[&part_path, &video_tmp, &audio_tmp]);

    let result = match (stream.audio_url.as_deref(), stream.video_size, stream.audio_size) {
        (Some(audio_url), Some(video_len), Some(audio_len))
            if video_len > 0 && audio_len > 0 =>
        {
            download_and_mux_parallel(
                &stream.playback_url,
                audio_url,
                video_len,
                audio_len,
                &video_tmp,
                &audio_tmp,
                &part_path,
                &emit,
            )
        }
        // Unknown sizes (e.g. yt-dlp fallback): let ffmpeg read the URLs.
        _ => run_ffmpeg_url_download(&stream, &part_path, &emit),
    };
    if let Err(e) = result {
        cleanup(&[&part_path, &video_tmp, &audio_tmp]);
        return Err(e);
    }

    emit("YouTube: finalizando…".to_string());
    if let Err(e) = fs::rename(&part_path, &final_path)
        .with_context(|| format!("no se pudo renombrar a {}", final_path.display()))
    {
        cleanup(&[&part_path]);
        return Err(e);
    }
    cleanup(&[&video_tmp, &audio_tmp]);
    Ok(final_path)
}

/// Split `total` bytes into inclusive `(start, end)` ranges of at most
/// `chunk` bytes (the last one may be shorter).
fn plan_chunks(total: u64, chunk: u64) -> Vec<(u64, u64)> {
    let chunk = chunk.max(1);
    let mut ranges = Vec::with_capacity(total.div_ceil(chunk) as usize);
    let mut start = 0u64;
    while start < total {
        let end = start.saturating_add(chunk - 1).min(total - 1);
        ranges.push((start, end));
        start = end + 1;
    }
    ranges
}

/// Parallel ranged download of video and audio into temp files, followed by
/// a local lossless remux with ffmpeg.
#[allow(clippy::too_many_arguments)]
fn download_and_mux_parallel(
    video_url: &str,
    audio_url: &str,
    video_len: u64,
    audio_len: u64,
    video_tmp: &Path,
    audio_tmp: &Path,
    out_mkv: &Path,
    emit: &ProgressEmit,
) -> Result<()> {
    emit("YouTube: descargando…".to_string());
    let result = {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .context("runtime para la descarga")?;
        rt.block_on(async {
            let client = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(20))
                .build()
                .context("cliente HTTP para la descarga")?;
            download_both(
                &client, video_url, video_tmp, video_len, audio_url, audio_tmp, audio_len, emit,
            )
            .await
        })
    };
    result?;
    emit("YouTube: remuxeando…".to_string());
    remux_local(video_tmp, audio_tmp, out_mkv)
}

/// Download the two streams concurrently, sharing one byte counter; a
/// background task turns it into progress labels.
#[allow(clippy::too_many_arguments)]
async fn download_both(
    client: &reqwest::Client,
    video_url: &str,
    video_tmp: &Path,
    video_len: u64,
    audio_url: &str,
    audio_tmp: &Path,
    audio_len: u64,
    emit: &ProgressEmit,
) -> Result<()> {
    let total = video_len.saturating_add(audio_len);
    let done = Arc::new(AtomicU64::new(0));
    let reporter = {
        let done = Arc::clone(&done);
        let emit = Arc::clone(emit);
        tokio::spawn(async move {
            let mut last: Option<u32> = None;
            loop {
                tokio::time::sleep(Duration::from_millis(400)).await;
                let d = done.load(Ordering::Relaxed).min(total);
                let pct = if total > 0 {
                    (d.saturating_mul(100) / total) as u32
                } else {
                    0
                };
                if last != Some(pct) {
                    last = Some(pct);
                    emit(format!("YouTube: {pct}%"));
                }
            }
        })
    };
    let result = tokio::try_join!(
        download_file(client, video_url, video_tmp, video_len, Arc::clone(&done)),
        download_file(client, audio_url, audio_tmp, audio_len, Arc::clone(&done)),
    );
    reporter.abort();
    result.map(|_| ())
}

/// Download one URL into `path` using `WORKERS` parallel HTTP range
/// requests written at their offsets in a preallocated file.
async fn download_file(
    client: &reqwest::Client,
    url: &str,
    path: &Path,
    len: u64,
    done: Arc<AtomicU64>,
) -> Result<()> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .with_context(|| format!("no se pudo crear {}", path.display()))?;
    file.set_len(len)
        .with_context(|| format!("no se pudo reservar espacio para {}", path.display()))?;

    let chunks = Arc::new(plan_chunks(len, CHUNK_SIZE));
    let next = Arc::new(AtomicUsize::new(0));
    let workers = WORKERS.min(chunks.len()).max(1);
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..workers {
        let client = client.clone();
        let url = url.to_string();
        let chunks = Arc::clone(&chunks);
        let next = Arc::clone(&next);
        let done = Arc::clone(&done);
        let file = file.try_clone().context("clonando archivo temporal")?;
        set.spawn(async move {
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(&(start, end)) = chunks.get(i) else {
                    break;
                };
                fetch_range(&client, &url, &file, start, end, &done).await?;
            }
            Ok::<(), anyhow::Error>(())
        });
    }
    drop(file);

    let mut error: Option<anyhow::Error> = None;
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                if error.is_none() {
                    error = Some(e);
                }
                set.abort_all();
            }
            Err(e) if e.is_cancelled() => {}
            Err(e) => {
                if error.is_none() {
                    error = Some(anyhow!("tarea de descarga falló: {e}"));
                }
                set.abort_all();
            }
        }
    }
    match error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Fetch one byte range with retries (transient HTTP/network errors).
async fn fetch_range(
    client: &reqwest::Client,
    url: &str,
    file: &std::fs::File,
    start: u64,
    end: u64,
    done: &AtomicU64,
) -> Result<()> {
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        match fetch_range_once(client, url, file, start, end, done).await {
            Ok(()) => return Ok(()),
            Err(_) if attempt < 4 => {
                tokio::time::sleep(Duration::from_millis(250 * u64::from(attempt))).await;
            }
            Err(e) => {
                return Err(e).with_context(|| format!("descargando bytes {start}-{end}"));
            }
        }
    }
}

async fn fetch_range_once(
    client: &reqwest::Client,
    url: &str,
    file: &std::fs::File,
    start: u64,
    end: u64,
    done: &AtomicU64,
) -> Result<()> {
    use futures::StreamExt as _;
    let mut written = 0u64;
    let result: Result<()> = async {
        let resp = client
            .get(url)
            .header(reqwest::header::RANGE, format!("bytes={start}-{end}"))
            .send()
            .await
            .context("petición HTTP")?;
        let status = resp.status();
        if status != reqwest::StatusCode::PARTIAL_CONTENT {
            bail!("respuesta HTTP {status} para el rango {start}-{end}");
        }
        let mut stream = resp.bytes_stream();
        let mut offset = start;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("leyendo la respuesta")?;
            let remaining = end + 1 - offset;
            if remaining == 0 {
                break;
            }
            let take = remaining.min(chunk.len() as u64) as usize;
            file.write_all_at(&chunk[..take], offset)
                .context("escribiendo archivo temporal")?;
            offset += take as u64;
            written += take as u64;
            done.fetch_add(take as u64, Ordering::Relaxed);
            if offset > end {
                break;
            }
        }
        if offset != end + 1 {
            bail!(
                "respuesta incompleta ({} de {} bytes)",
                offset - start,
                end - start + 1
            );
        }
        Ok(())
    }
    .await;
    if result.is_err() && written > 0 {
        // Undo this attempt's contribution so retries don't overcount.
        done.fetch_sub(written, Ordering::Relaxed);
    }
    result
}

/// Losslessly remux the downloaded video+audio temp files into `out`.
fn remux_local(video: &Path, audio: &Path, out: &Path) -> Result<()> {
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-nostdin")
        .arg("-y")
        .arg("-i")
        .arg(video)
        .arg("-i")
        .arg(audio)
        .args(["-map", "0:v:0", "-map", "1:a:0", "-c", "copy", "-f", "matroska"])
        .arg(out);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // If the app exits mid-remux, take ffmpeg down with it.
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let output = match cmd.output() {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("ffmpeg no está instalado (hace falta para descargar de YouTube)");
        }
        Err(e) => return Err(e).context("no se pudo lanzar ffmpeg"),
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail: String = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("error desconocido")
            .chars()
            .take(200)
            .collect();
        bail!("ffmpeg falló al remuxear: {detail}");
    }
    Ok(())
}

/// Fallback when stream sizes are unknown: let ffmpeg fetch the URLs
/// directly and remux on the fly (still stream copy, no re-encode).
fn run_ffmpeg_url_download(
    stream: &crate::youtube::YoutubeStream,
    part_path: &Path,
    emit: &ProgressEmit,
) -> Result<()> {
    emit("YouTube: descargando…".to_string());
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
    cmd.args(["-c", "copy", "-f", "matroska"]).arg(part_path);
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
                emit(format!("YouTube: {pct}%"));
            }
        }
    }

    let status = child.wait().context("esperando a ffmpeg")?;
    let stderr = stderr_reader
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    if !status.success() {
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
    Ok(())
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

    #[test]
    fn plans_chunk_ranges() {
        assert_eq!(plan_chunks(0, 10), vec![]);
        assert_eq!(plan_chunks(1, 8), vec![(0, 0)]);
        assert_eq!(plan_chunks(10, 10), vec![(0, 9)]);
        assert_eq!(plan_chunks(25, 10), vec![(0, 9), (10, 19), (20, 24)]);
        assert_eq!(plan_chunks(20, 10), vec![(0, 9), (10, 19)]);
        // The default chunk size covers a whole file with one range.
        assert_eq!(plan_chunks(3, CHUNK_SIZE), vec![(0, 2)]);
    }

    /// Live-network end-to-end download at maximum quality. By default a
    /// small Short (720x1280); set `PLAYNOW_YT_TEST_URL` to try another video
    /// (the resolution check is then skipped). Run with:
    /// `cargo test -p playnow downloads_real_youtube -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn downloads_real_youtube_video_at_max_quality() {
        let default_url = "https://www.youtube.com/watch?v=ageWrG_6qqc";
        let url = std::env::var("PLAYNOW_YT_TEST_URL").unwrap_or_else(|_| default_url.to_string());
        let dir = std::env::temp_dir().join(format!("playnow-dl-real-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let msgs = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let msgs_ref = Arc::clone(&msgs);
        let started = Instant::now();
        let path = run_youtube_download(&url, &dir, move |m| {
            msgs_ref.lock().unwrap().push(m);
        })
        .expect("download should succeed");
        let elapsed = started.elapsed();
        assert!(path.exists());
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("mkv"));

        let bytes = fs::read(&path).unwrap();
        assert!(bytes.len() > 500_000, "unexpectedly small: {} bytes", bytes.len());
        assert_eq!(&bytes[..4], &[0x1A, 0x45, 0xDF, 0xA3], "not Matroska");

        // ffprobe: audio must have been muxed in; for the default Short the
        // video must be its best available resolution (720x1280).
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
        if url == default_url {
            assert!(text.contains("video,720,1280"), "streams:\n{text}");
        } else {
            eprintln!("streams:\n{text}");
        }
        assert!(
            text.lines().any(|l| l.starts_with("audio")),
            "no audio stream:\n{text}"
        );
        eprintln!(
            "downloaded {} ({} bytes) in {:.2}s ({:.1} MB/s), {} progress messages",
            path.display(),
            bytes.len(),
            elapsed.as_secs_f64(),
            bytes.len() as f64 / 1e6 / elapsed.as_secs_f64().max(0.001),
            msgs.lock().unwrap().len()
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
