//! Torrent streaming.
//!
//! A process-wide librqbit session (on a dedicated tokio runtime) downloads
//! the torrent while a tiny local HTTP server exposes the selected file with
//! `Range`/`206` support, so mpv can stream and seek it like any other HTTP
//! source. Magnet links, `.torrent` files and torrent URLs are all accepted.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context as _, Result};
use futures::channel::mpsc::UnboundedSender;
use librqbit::{AddTorrent, AddTorrentOptions, ManagedTorrent, Session, SessionOptions, TorrentMetadata};
use mpv_engine::Player;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};

use crate::app::UiEvent;
use crate::download::{
    CANCELED, CancelToken, send_finished, send_progress,
};

/// Process-wide torrent backend: one tokio runtime hosting one librqbit
/// session. Created lazily on the first torrent load and kept alive for the
/// lifetime of the process.
struct Manager {
    rt: tokio::runtime::Runtime,
    session: Arc<Session>,
}

static MANAGER: OnceLock<Arc<Manager>> = OnceLock::new();

fn manager() -> Arc<Manager> {
    MANAGER
        .get_or_init(|| {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("failed to build tokio runtime");
            let session = rt
                .block_on(async {
                    let dir = download_dir();
                    Session::new_with_opts(
                        dir,
                        SessionOptions {
                            // Fresh session each run; no resume file.
                            persistence: None,
                            ..Default::default()
                        },
                    )
                    .await
                })
                .expect("failed to create librqbit session");
            Arc::new(Manager { rt, session })
        })
        .clone()
}

fn download_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("playit-torrents");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Public trackers appended to magnets so metadata resolution does not hinge
/// on the (often dead) tracker list embedded in a site's magnet link.
const FALLBACK_TRACKERS: &[&str] = &[
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.demonii.com:1337/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://exodus.desync.com:6969/announce",
    "udp://tracker.openbittorrent.com:6969/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.dler.org:6969/announce",
    "udp://tracker.tiny-vps.com:6969/announce",
    "https://tracker.gbitt.info:443/announce",
];

/// Whether `source` should be handled by the torrent backend.
pub(crate) fn is_torrent_source(source: &str) -> bool {
    let s = source.trim();
    if s.starts_with("magnet:") || s.ends_with(".torrent") {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or("");
    (path.starts_with("http://") || path.starts_with("https://")) && path.ends_with(".torrent")
}

/// Append the fallback trackers to a magnet link (deduplicated by tracker
/// host). Non-magnet sources are returned unchanged.
fn with_fallback_trackers(source: &str) -> String {
    if !source.starts_with("magnet:") {
        return source.to_string();
    }
    // URL-encode the tracker for the `tr=` query parameter.
    let encode = |t: &str| -> String {
        t.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    };
    let lower = source.to_ascii_lowercase();
    let mut out = source.to_string();
    for tracker in FALLBACK_TRACKERS {
        let host = tracker
            .split_once("://")
            .and_then(|(_, rest)| rest.split('/').next())
            .unwrap_or(tracker);
        // Skip if this tracker's host is already in the magnet.
        if lower.contains(&host.to_ascii_lowercase()) {
            continue;
        }
        out.push_str("&tr=");
        out.push_str(&encode(tracker));
    }
    out
}

/// Start loading `source` (magnet link, `.torrent` path or torrent URL) in the
/// background. On success the resolved `http://127.0.0.1:<port>/` URL is handed
/// to `player` and a toast is sent; on failure only a toast is sent.
pub(crate) fn load(source: &str, player: Arc<Player>, ui_tx: UnboundedSender<UiEvent>) {
    let mgr = manager();
    // `Handle` is cheap to clone and independent of `mgr`, so the runtime can
    // spawn the task while `mgr` itself is moved into it.
    let handle = mgr.rt.handle().clone();
    let source = source.to_string();
    handle.spawn(async move {
        log::info!("cargando torrent: {}", source.chars().take(120).collect::<String>());
        let result = tokio::time::timeout(
            Duration::from_secs(120),
            resolve_and_serve(&mgr.session, &download_dir(), &source),
        )
        .await;
        match result {
            Ok(Ok(url)) => {
                log::info!("torrent listo: {url}");
                player.load(&url);
                let _ = ui_tx.unbounded_send(UiEvent::Toast(format!("Torrent listo: {url}")));
            }
            Ok(Err(e)) => {
                log::error!("error de torrent: {e:#}");
                let _ = ui_tx.unbounded_send(UiEvent::Toast(format!("Torrent: {e:#}")));
            }
            Err(_) => {
                log::error!("tiempo agotado resolviendo metadata del torrent");
                let _ = ui_tx.unbounded_send(UiEvent::Toast(
                    "Torrent: tiempo agotado resolviendo la metadata".to_string(),
                ));
            }
        }
    });
}

/// Add the torrent, wait for metadata, pick the biggest file and start serving
/// it over a local HTTP server. Returns the URL to hand to mpv.
async fn resolve_and_serve(
    session: &Arc<Session>,
    output_dir: &std::path::Path,
    source: &str,
) -> Result<String> {
    let enhanced = with_fallback_trackers(source);
    let add = AddTorrent::from_cli_argument(&enhanced).context("no se pudo leer el torrent")?;
    let resp = session
        .add_torrent(
            add,
            Some(AddTorrentOptions {
                paused: false,
                output_folder: Some(output_dir.to_string_lossy().into_owned()),
                // Allows seeding from data already present in `output_dir`.
                overwrite: true,
                ..Default::default()
            }),
        )
        .await
        .context("error añadiendo el torrent")?;
    let handle = resp
        .into_handle()
        .context("el torrent no pudo añadirse")?;

    // Blocks until the metadata (file list) is resolved — fast for .torrent,
    // requires peers/DHT for magnets.
    handle
        .wait_until_initialized()
        .await
        .context("no se pudo resolver la metadata del torrent")?;

    let meta = handle
        .metadata
        .load_full()
        .context("la metadata del torrent no está disponible")?;
    let (file_id, total, name) = pick_file(&meta)?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("no se pudo bind del servidor local")?;
    let port = listener.local_addr()?.port();

    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((conn, _)) => {
                    tokio::spawn(serve_conn(conn, handle.clone(), file_id, total));
                }
                Err(_) => break,
            }
        }
    });

    let _ = name;
    Ok(format!("http://127.0.0.1:{port}/"))
}

/// Download the torrent behind `source` (magnet link or `.torrent` path)
/// into the user's videos folder in the background, reporting progress via
/// [`UiEvent`]s. A torrent that is not in the session yet is fetched straight
/// into a new folder under the destination; one that is already in the
/// session (e.g. currently being streamed for playback from the temp dir) is
/// awaited and its largest file is copied to the destination.
#[allow(dead_code)]
pub(crate) fn download(source: &str, ui_tx: UnboundedSender<UiEvent>) {
    download_inner(source, ui_tx, None, CancelToken::new());
}

/// Download tagged with `generation` and cancellable through `cancel` (used
/// by the UI progress panel). Cancelling a fresh download also pauses and
/// removes the torrent and its partial files.
pub(crate) fn download_tagged(
    source: &str,
    ui_tx: UnboundedSender<UiEvent>,
    generation: u64,
    cancel: CancelToken,
) {
    download_inner(source, ui_tx, Some(generation), cancel);
}

fn download_inner(
    source: &str,
    ui_tx: UnboundedSender<UiEvent>,
    generation: Option<u64>,
    cancel: CancelToken,
) {
    let mgr = manager();
    let rt_handle = mgr.rt.handle().clone();
    let source = source.to_string();
    rt_handle.spawn(async move {
        let result = download_torrent_inner(
            &mgr.session,
            &source,
            &crate::paths::downloads_dir(),
            None,
            ui_tx.clone(),
            generation,
            cancel,
        )
        .await;
        send_finished(
            &ui_tx,
            generation,
            result
                .map(|p| p.display().to_string())
                .map_err(|e| format!("{e:#}")),
        );
    });
}

/// Download the whole torrent and return the path of its largest file.
/// `initial_peers` is normally empty (trackers/DHT); tests use it to reach a
/// local seeder.
#[allow(dead_code)]
async fn download_torrent(
    session: &Arc<Session>,
    source: &str,
    dest_root: &std::path::Path,
    initial_peers: Option<Vec<std::net::SocketAddr>>,
    progress_tx: UnboundedSender<UiEvent>,
) -> Result<std::path::PathBuf> {
    download_torrent_inner(
        session,
        source,
        dest_root,
        initial_peers,
        progress_tx,
        None,
        CancelToken::new(),
    )
    .await
}

/// Stop a torrent that was added for a fresh download and remove its files
/// from disk. When metadata is not resolved yet `Session::delete` would panic
/// inside librqbit, so pause first and finish deleting once (if) metadata
/// arrives.
async fn discard_torrent(session: &Arc<Session>, handle: &Arc<ManagedTorrent>) {
    if handle.metadata.load_full().is_some() {
        if let Err(e) = session
            .delete(librqbit::api::TorrentIdOrHash::Id(handle.id()), true)
            .await
        {
            log::warn!("no se pudo eliminar el torrent cancelado: {e:#}");
            let _ = session.pause(handle).await;
        }
    } else {
        if let Err(e) = session.pause(handle).await {
            log::debug!("no se pudo pausar el torrent cancelado: {e:#}");
        }
        let session = Arc::clone(session);
        let handle = Arc::clone(handle);
        tokio::spawn(async move {
            if handle.wait_until_initialized().await.is_ok() {
                if let Err(e) = session
                    .delete(librqbit::api::TorrentIdOrHash::Id(handle.id()), true)
                    .await
                {
                    log::warn!("no se pudo eliminar el torrent cancelado: {e:#}");
                }
            }
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn download_torrent_inner(
    session: &Arc<Session>,
    source: &str,
    dest_root: &std::path::Path,
    initial_peers: Option<Vec<std::net::SocketAddr>>,
    progress_tx: UnboundedSender<UiEvent>,
    generation: Option<u64>,
    cancel: CancelToken,
) -> Result<std::path::PathBuf> {
    let progress = |msg: String| {
        send_progress(&progress_tx, generation, msg);
    };
    if cancel.is_cancelled() {
        anyhow::bail!(CANCELED);
    }

    std::fs::create_dir_all(dest_root)
        .with_context(|| format!("no se pudo crear {}", dest_root.display()))?;

    let enhanced = with_fallback_trackers(source);
    let add = AddTorrent::from_cli_argument(&enhanced).context("no se pudo leer el torrent")?;
    let folder = crate::download::unique_dir_path(dest_root, &torrent_folder_name(source));
    let resp = tokio::select! {
        biased;
        _ = cancel.cancelled() => anyhow::bail!(CANCELED),
        r = session.add_torrent(
            add,
            Some(AddTorrentOptions {
                paused: false,
                output_folder: Some(folder.to_string_lossy().into_owned()),
                // Works on a fresh folder for new torrents; harmless for an
                // already managed torrent (its options were fixed on add).
                overwrite: true,
                initial_peers,
                ..Default::default()
            }),
        ) => r.context("error añadiendo el torrent")?,
    };
    let handle = resp
        .into_handle()
        .context("el torrent no pudo añadirse")?;

    let init = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            discard_torrent(session, &handle).await;
            anyhow::bail!(CANCELED);
        }
        r = handle.wait_until_initialized() => r,
    };
    init.context("no se pudo resolver la metadata del torrent")?;
    if cancel.is_cancelled() {
        discard_torrent(session, &handle).await;
        anyhow::bail!(CANCELED);
    }
    let meta = handle
        .metadata
        .load_full()
        .context("la metadata del torrent no está disponible")?;
    let (_, _, name) = pick_file(&meta)?;

    progress("Torrent: descargando…".to_string());
    let mut last_pct: Option<u64> = None;
    loop {
        if cancel.is_cancelled() {
            discard_torrent(session, &handle).await;
            anyhow::bail!(CANCELED);
        }
        let stats = handle.stats();
        if let Some(err) = &stats.error {
            anyhow::bail!("error del torrent: {err}");
        }
        if stats.finished {
            break;
        }
        let pct = if stats.total_bytes > 0 {
            (stats.progress_bytes.saturating_mul(100) / stats.total_bytes).min(100)
        } else {
            0
        };
        if last_pct != Some(pct) {
            last_pct = Some(pct);
            progress(format!(
                "Torrent: {pct}% ({})",
                crate::download::human_bytes(stats.progress_bytes)
            ));
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                discard_torrent(session, &handle).await;
                anyhow::bail!(CANCELED);
            }
            _ = handle.wait_until_completed() => {},
            _ = tokio::time::sleep(std::time::Duration::from_millis(400)) => {},
        }
    }

    let output_folder = handle.output_folder().to_path_buf();
    let src_path = output_folder.join(&name);
    if output_folder.starts_with(dest_root) {
        // The session wrote the files straight into the destination (fresh
        // download, or a previous download of this same torrent).
        anyhow::ensure!(
            src_path.exists(),
            "el archivo descargado no aparece: {}",
            src_path.display()
        );
        return Ok(src_path);
    }

    // The torrent was already in the session streaming into the temp folder:
    // copy its largest file to the destination under a collision-free name.
    let file_name = std::path::Path::new(&name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("video");
    let file_path = std::path::Path::new(file_name);
    let raw_stem = file_path.file_stem().and_then(|s| s.to_str()).unwrap_or("video");
    let ext = file_path.extension().and_then(|e| e.to_str()).unwrap_or("bin");
    let stem = {
        let s = crate::download::sanitize_filename(raw_stem);
        if s.is_empty() { "video".to_string() } else { s }
    };
    let dest = crate::download::unique_path(dest_root, &stem, ext);
    let total = tokio::fs::metadata(&src_path)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    progress(format!("Torrent: 0% (copiando {file_name})"));
    let mut src = tokio::fs::File::open(&src_path)
        .await
        .with_context(|| format!("no se pudo abrir {}", src_path.display()))?;
    let mut dst = tokio::fs::File::create(&dest)
        .await
        .with_context(|| format!("no se pudo crear {}", dest.display()))?;
    let mut buf = vec![0u8; 1024 * 1024];
    let mut copied = 0u64;
    let mut last_copy_pct: Option<u64> = None;
    let copy_result: Result<()> = async {
        loop {
            let n = tokio::select! {
                biased;
                _ = cancel.cancelled() => anyhow::bail!(CANCELED),
                r = src.read(&mut buf) => r.with_context(|| format!("leyendo {}", src_path.display()))?,
            };
            if n == 0 {
                break;
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => anyhow::bail!(CANCELED),
                r = dst.write_all(&buf[..n]) => r.with_context(|| format!("escribiendo {}", dest.display()))?,
            }
            copied += n as u64;
            let pct = if total > 0 {
                (copied.saturating_mul(100) / total).min(100)
            } else {
                100
            };
            if last_copy_pct != Some(pct) {
                last_copy_pct = Some(pct);
                progress(format!("Torrent: {pct}% (copiando {file_name})"));
            }
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!(CANCELED),
            r = dst.flush() => r.with_context(|| format!("escribiendo {}", dest.display()))?,
        }
        Ok(())
    }
    .await;
    drop(src);
    drop(dst);
    if let Err(e) = copy_result {
        let _ = tokio::fs::remove_file(&dest).await;
        return Err(e);
    }
    Ok(dest)
}

/// Folder name for a fresh torrent download: the magnet display name (`dn`)
/// or the `.torrent` file stem, sanitized; otherwise a short info-hash tag.
fn torrent_folder_name(source: &str) -> String {
    let sanitize = |s: &str| -> String {
        let s = crate::download::sanitize_filename(s);
        if s.is_empty() { "torrent".to_string() } else { s }
    };
    if let Some(rest) = source.strip_prefix("magnet:") {
        let query = rest.trim_start_matches('?');
        let mut hash_tag: Option<String> = None;
        for part in query.split('&') {
            if let Some(v) = part.strip_prefix("dn=") {
                let decoded = crate::native_dialog::percent_decode(v)
                    .unwrap_or_else(|| v.to_string());
                let name = sanitize(&decoded);
                if name != "torrent" {
                    return name;
                }
            } else if let Some(v) = part.strip_prefix("xt=urn:btih:") {
                let tag: String = v.chars().take(12).collect();
                if !tag.is_empty() {
                    hash_tag = Some(format!("torrent-{tag}"));
                }
            }
        }
        return hash_tag.unwrap_or_else(|| "torrent".to_string());
    }
    let stem = std::path::Path::new(source)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    sanitize(stem)
}

/// Choose the file to stream: the largest one (almost always the video).
fn pick_file(meta: &TorrentMetadata) -> Result<(usize, u64, String)> {
    let mut best: Option<(usize, u64, String)> = None;
    for (i, fi) in meta.file_infos.iter().enumerate() {
        if best.as_ref().map(|(_, l, _)| fi.len > *l).unwrap_or(true) {
            best = Some((
                i,
                fi.len,
                fi.relative_filename.to_string_lossy().into_owned(),
            ));
        }
    }
    best.context("el torrent no contiene archivos")
}

/// Serve one HTTP request: honors a `Range` header with `206 Partial Content`,
/// otherwise streams the whole file with `200 OK`.
async fn serve_conn(
    mut conn: tokio::net::TcpStream,
    handle: Arc<ManagedTorrent>,
    file_id: usize,
    total: u64,
) -> Result<()> {
    // Read the request head up to the terminating blank line.
    let mut head: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 2048];
    loop {
        let n = conn.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        head.extend_from_slice(&tmp[..n]);
        if head.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if head.len() > 64 * 1024 {
            return Ok(());
        }
    }

    let head_str = String::from_utf8_lossy(&head);
    let mut lines = head_str.lines();
    let request_line = lines.next().unwrap_or("");
    let method = request_line.split(' ').next().unwrap_or("");
    if !method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("HEAD") {
        conn.write_all(b"HTTP/1.1 405 Method Not Allowed\r\n\r\n")
            .await?;
        return Ok(());
    }
    let is_head = method.eq_ignore_ascii_case("HEAD");
    let range = lines.find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.eq_ignore_ascii_case("range")
            .then(|| v.trim().to_string())
    });

    // Determine the byte window to serve.
    let (start, end, partial) = match range.as_deref() {
        None => (0u64, total.saturating_sub(1), false),
        Some(spec) => match parse_range(spec, total) {
            Some((s, e)) => (s, e, true),
            None => {
                conn.write_all(
                    format!(
                        "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await?;
                return Ok(());
            }
        },
    };
    if total == 0 {
        conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .await?;
        return Ok(());
    }

    let mut fs = handle.stream(file_id).await?;
    if start > 0 {
        fs.seek(SeekFrom::Start(start)).await?;
    }
    let len = end.saturating_sub(start) + 1;

    let headers = if partial {
        format!(
            "HTTP/1.1 206 Partial Content\r\n\
             Content-Type: application/octet-stream\r\n\
             Accept-Ranges: bytes\r\n\
             Content-Range: bytes {start}-{end}/{total}\r\n\
             Content-Length: {len}\r\n\
             Connection: close\r\n\r\n"
        )
    } else {
        format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: application/octet-stream\r\n\
             Accept-Ranges: bytes\r\n\
             Content-Length: {total}\r\n\
             Connection: close\r\n\r\n"
        )
    };
    conn.write_all(headers.as_bytes()).await?;

    if !is_head {
        tokio::io::copy(&mut fs.take(len), &mut conn).await?;
    }
    conn.flush().await?;
    let _ = conn.shutdown().await;
    Ok(())
}

/// Parse a single `bytes=` range spec against a total length.
/// Returns `(start, end)` inclusive, or `None` when unsatisfiable.
fn parse_range(spec: &str, total: u64) -> Option<(u64, u64)> {
    let spec = spec.strip_prefix("bytes=")?.split(',').next()?.trim();
    if total == 0 {
        return None;
    }
    if let Some(suffix) = spec.strip_prefix('-') {
        // bytes=-N -> last N bytes.
        let n: u64 = suffix.trim().parse().ok()?;
        if n == 0 {
            return None;
        }
        let start = total.saturating_sub(n);
        Some((start, total - 1))
    } else {
        let (s, e) = spec.split_once('-')?;
        let start: u64 = s.trim().parse().ok()?;
        let end = if e.trim().is_empty() {
            total - 1
        } else {
            e.trim().parse().ok()?
        };
        if start >= total || end < start {
            return None;
        }
        Some((start, end.min(total - 1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_torrent_sources_and_adds_fallback_trackers() {
        assert!(is_torrent_source("magnet:?xt=urn:btih:abc"));
        assert!(is_torrent_source("/tmp/x.torrent"));
        assert!(is_torrent_source("https://example.com/movie.torrent?token=1"));
        assert!(!is_torrent_source("https://example.com/stream.m3u8"));
        assert!(!is_torrent_source("/tmp/x.mp4"));

        let m = with_fallback_trackers("magnet:?xt=urn:btih:abc&dn=Test&tr=udp%3A%2F%2Fmy.tracker%3A1337");
        assert!(m.contains("tr=udp%3A%2F%2Fmy.tracker%3A1337"));
        assert!(m.contains("tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce"));
        assert_eq!(with_fallback_trackers("/tmp/x.torrent"), "/tmp/x.torrent");
    }

    #[test]
    fn parses_ranges() {
        assert_eq!(parse_range("bytes=0-", 100), Some((0, 99)));
        assert_eq!(parse_range("bytes=10-19", 100), Some((10, 19)));
        assert_eq!(parse_range("bytes=-20", 100), Some((80, 99)));
        assert_eq!(parse_range("bytes=90-200", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=200-", 100), None);
        assert_eq!(parse_range("bytes=50-10", 100), None);
        assert_eq!(parse_range("bytes=0-", 0), None);
        assert_eq!(parse_range("items=0-1", 100), None);
    }

    /// End-to-end: create a torrent from a local file, seed it from the same
    /// session (no network), serve it over the local HTTP server and verify
    /// full and ranged reads match the original bytes.
    #[test]
    fn e2e_seed_and_serve() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let dir = std::env::temp_dir().join(format!("playit-e2e-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();

            let content: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
            let data = dir.join("movie.bin");
            std::fs::write(&data, &content).unwrap();

            let spawner = librqbit::spawn_utils::BlockingSpawner::new(2);
            let created = librqbit::create_torrent(
                &data,
                librqbit::CreateTorrentOptions::default(),
                &spawner,
            )
            .await
            .unwrap();
            let torrent_path = dir.join("movie.torrent");
            std::fs::write(&torrent_path, created.as_bytes().unwrap()).unwrap();

            let session = Session::new_with_opts(
                dir.clone(),
                SessionOptions {
                    dht: None,
                    persistence: None,
                    ..Default::default()
                },
            )
            .await
            .unwrap();

            let url = resolve_and_serve(&session, &dir, torrent_path.to_str().unwrap())
                .await
                .unwrap();

            let (status, body) = http_fetch(&url, None).await;
            assert_eq!(status, 200);
            assert_eq!(body, content);

            let (status, body) = http_fetch(&url, Some("bytes=10-19")).await;
            assert_eq!(status, 206);
            assert_eq!(body, content[10..20].to_vec());

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn folder_names_from_sources() {
        assert_eq!(
            torrent_folder_name(
                "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Big%20Buck%20Bunny&tr=udp://x"
            ),
            "Big Buck Bunny"
        );
        assert_eq!(
            torrent_folder_name("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"),
            "torrent-0123456789ab"
        );
        assert_eq!(
            torrent_folder_name("/home/x/Mi Película.torrent"),
            "Mi Película"
        );
        assert_eq!(torrent_folder_name("magnet:?dn=../.."), "torrent");
        assert_eq!(torrent_folder_name("magnet:?"), "torrent");
    }

    /// Cancelling a fresh torrent download stops it, drops it from the
    /// session and removes its destination folder.
    #[test]
    fn cancels_torrent_download_and_cleans_up() {
        use futures::StreamExt as _;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let base = std::env::temp_dir().join(format!(
                "playit-cancel-torrent-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&base);
            let seed_dir = base.join("seed");
            std::fs::create_dir_all(&seed_dir).unwrap();
            let data = seed_dir.join("movie.bin");
            std::fs::write(&data, vec![7u8; 200_000]).unwrap();
            let spawner = librqbit::spawn_utils::BlockingSpawner::new(2);
            let created = librqbit::create_torrent(
                &data,
                librqbit::CreateTorrentOptions::default(),
                &spawner,
            )
            .await
            .unwrap();
            let torrent_path = base.join("movie.torrent");
            std::fs::write(&torrent_path, created.as_bytes().unwrap()).unwrap();

            let session = Session::new_with_opts(
                base.join("session"),
                SessionOptions {
                    dht: None,
                    persistence: None,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let dest = base.join("dest");
            let (tx, mut rx) = futures::channel::mpsc::unbounded::<UiEvent>();
            let cancel = CancelToken::new();
            let task = {
                let session = session.clone();
                let path = torrent_path.to_str().unwrap().to_string();
                let dest = dest.clone();
                let cancel = cancel.clone();
                tokio::spawn(async move {
                    download_torrent_inner(
                        &session,
                        &path,
                        &dest,
                        None,
                        tx,
                        None,
                        cancel,
                    )
                    .await
                })
            };
            // Wait until metadata is resolved and the download loop started.
            let started = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    match rx.next().await {
                        Some(UiEvent::DownloadProgress(msg))
                            if msg.starts_with("Torrent: descargando") =>
                        {
                            break;
                        }
                        Some(_) => {}
                        None => break,
                    }
                }
            })
            .await;
            assert!(started.is_ok(), "torrent download never started");
            cancel.cancel();
            let result = tokio::time::timeout(std::time::Duration::from_secs(10), task)
                .await
                .expect("cancel timed out")
                .expect("task panicked");
            let err = result.expect_err("cancelled torrent must fail");
            assert_eq!(format!("{err:#}"), CANCELED);
            let remaining = session.with_torrents(|torrents| torrents.count());
            assert_eq!(remaining, 0, "cancelled torrent must leave the session");
            let leftover = std::fs::read_dir(&dest)
                .map(|mut entries| entries.next().is_some())
                .unwrap_or(false);
            assert!(!leftover, "cancelled torrent must delete its partial files");

            let _ = std::fs::remove_dir_all(&base);
        });
    }

    /// End-to-end torrent download against a local seeder (no network):
    /// both the fresh path (written straight to the destination) and the
    /// already-streaming path (awaited in the session's temp folder and
    /// copied out) must produce the original bytes.
    #[test]
    fn downloads_torrent_fresh_and_when_streaming() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let base = std::env::temp_dir().join(format!(
                "playit-dl-torrent-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&base);
            let seed_dir = base.join("seed");
            std::fs::create_dir_all(&seed_dir).unwrap();

            let content: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
            let data = seed_dir.join("movie.bin");
            std::fs::write(&data, &content).unwrap();
            let spawner = librqbit::spawn_utils::BlockingSpawner::new(2);
            let created = librqbit::create_torrent(
                &data,
                librqbit::CreateTorrentOptions::default(),
                &spawner,
            )
            .await
            .unwrap();
            let torrent_bytes = created.as_bytes().unwrap();
            let torrent_path = base.join("movie.torrent");
            std::fs::write(&torrent_path, &torrent_bytes).unwrap();

            // Seeder: data already sits in its output folder.
            let seeder = Session::new_with_opts(
                seed_dir.clone(),
                SessionOptions {
                    dht: None,
                    persistence: None,
                    listen: Some(librqbit::ListenerOptions {
                        listen_addr: (std::net::Ipv4Addr::LOCALHOST, 0).into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let seed_handle = seeder
                .add_torrent(
                    AddTorrent::from_bytes(torrent_bytes.clone()),
                    Some(AddTorrentOptions {
                        paused: false,
                        output_folder: Some(seed_dir.to_string_lossy().into_owned()),
                        overwrite: true,
                        ..Default::default()
                    }),
                )
                .await
                .unwrap()
                .into_handle()
                .unwrap();
            tokio::time::timeout(
                std::time::Duration::from_secs(15),
                seed_handle.wait_until_completed(),
            )
            .await
            .expect("seeder never completed")
            .expect("seeder completion failed");
            let addr = seeder.listen_addr().expect("seeder listener not started");

            let (tx, _rx) = futures::channel::mpsc::unbounded::<UiEvent>();
            let path_str = torrent_path.to_str().unwrap();

            // 1. Fresh download: written straight into dest/<name>/.
            let dest = base.join("dest");
            let client = Session::new_with_opts(
                base.join("client"),
                SessionOptions {
                    dht: None,
                    persistence: None,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let path = tokio::time::timeout(
                std::time::Duration::from_secs(20),
                download_torrent(&client, path_str, &dest, Some(vec![addr]), tx.clone()),
            )
            .await
            .expect("fresh download timed out")
            .expect("fresh download failed");
            assert!(path.starts_with(&dest), "{}", path.display());
            assert_eq!(path.file_name().unwrap(), "movie.bin");
            assert_eq!(std::fs::read(&path).unwrap(), content);

            // 2. Already managed by the session from its temp folder (as when
            // streaming for playback): awaited and copied to the destination.
            let temp_dir = base.join("temp-session");
            let streamer = Session::new_with_opts(
                temp_dir.clone(),
                SessionOptions {
                    dht: None,
                    persistence: None,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            streamer
                .add_torrent(
                    AddTorrent::from_bytes(torrent_bytes.clone()),
                    Some(AddTorrentOptions {
                        paused: false,
                        output_folder: Some(temp_dir.to_string_lossy().into_owned()),
                        overwrite: true,
                        initial_peers: Some(vec![addr]),
                        ..Default::default()
                    }),
                )
                .await
                .unwrap();
            let dest2 = base.join("dest2");
            let path2 = tokio::time::timeout(
                std::time::Duration::from_secs(20),
                download_torrent(&streamer, path_str, &dest2, None, tx.clone()),
            )
            .await
            .expect("streaming-case download timed out")
            .expect("streaming-case download failed");
            assert!(path2.starts_with(&dest2), "{}", path2.display());
            assert_eq!(path2.file_name().unwrap(), "movie.bin");
            assert_eq!(std::fs::read(&path2).unwrap(), content);

            let _ = std::fs::remove_dir_all(&base);
        });
    }

    /// Minimal HTTP/1.1 GET over a raw socket; returns (status, body).
    async fn http_fetch(url: &str, range: Option<&str>) -> (u16, Vec<u8>) {
        let hostport = url
            .strip_prefix("http://")
            .unwrap()
            .split('/')
            .next()
            .unwrap()
            .to_string();
        let mut stream = tokio::net::TcpStream::connect(&hostport).await.unwrap();
        let mut req = format!("GET / HTTP/1.1\r\nHost: {hostport}\r\n");
        if let Some(r) = range {
            req.push_str(&format!("Range: {r}\r\n"));
        }
        req.push_str("Connection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut resp = Vec::new();
        stream.read_to_end(&mut resp).await.unwrap();

        let split = resp
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("no header terminator");
        let head = String::from_utf8_lossy(&resp[..split]).into_owned();
        let body = resp[split + 4..].to_vec();
        let status = head
            .lines()
            .next()
            .unwrap()
            .split(' ')
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, body)
    }
}
