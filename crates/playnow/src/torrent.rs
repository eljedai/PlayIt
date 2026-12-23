//! Torrent streaming.
//!
//! A process-wide librqbit session (on a dedicated tokio runtime) downloads
//! the torrent while a tiny local HTTP server exposes the selected file with
//! `Range`/`206` support, so mpv can stream and seek it like any other HTTP
//! source. Magnet links, `.torrent` files and torrent URLs are all accepted.

use std::sync::{Arc, OnceLock};

use anyhow::{Context as _, Result};
use futures::channel::mpsc::UnboundedSender;
use librqbit::{AddTorrent, AddTorrentOptions, ManagedTorrent, Session, SessionOptions, TorrentMetadata};
use mpv_engine::Player;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};

use crate::app::UiEvent;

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
    let dir = std::env::temp_dir().join("playnow-torrents");
    let _ = std::fs::create_dir_all(&dir);
    dir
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
        let result = resolve_and_serve(&mgr.session, &download_dir(), &source).await;
        match result {
            Ok(url) => {
                player.load(&url);
                let _ = ui_tx.unbounded_send(UiEvent::Toast(format!("Torrent listo: {url}")));
            }
            Err(e) => {
                let _ = ui_tx.unbounded_send(UiEvent::Toast(format!("Torrent: {e:#}")));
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
    let add = AddTorrent::from_cli_argument(source).context("no se pudo leer el torrent")?;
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
            let dir = std::env::temp_dir().join(format!("playnow-e2e-{}", std::process::id()));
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
