//! Playlists: in-app entries and M3U/M3U8/PLS reading.
//!
//! * Local `.m3u`/`.m3u8`/`.pls` files are imported as playlists.
//! * HTTP(S) playlist URLs are fetched asynchronously (see [`fetch_remote`]);
//!   relative entries are resolved against the playlist URL.
//! * `.m3u8` content carrying HLS tags (`#EXT-X-…`) is not an entry list: it
//!   is left for mpv to play as an HLS stream (also for remote URLs).
//! * `#EXTINF` titles are parsed after the first comma *outside* quotes, so
//!   attributes like `group-title="Cine, Acción"` do not break the title.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};

#[derive(Debug, Clone)]
pub(crate) struct PlaylistEntry {
    pub source: String,
    pub title: Option<String>,
}

impl PlaylistEntry {
    pub(crate) fn new(source: String, title: Option<String>) -> Self {
        Self { source, title }
    }

    /// Display label: explicit title, else a readable form of the source.
    pub(crate) fn label(&self) -> String {
        if let Some(t) = &self.title {
            if !t.is_empty() {
                return t.clone();
            }
        }
        if crate::youtube::is_youtube_url(&self.source) {
            if let Some(id) = crate::youtube::video_id(&self.source) {
                return format!("YouTube: {id}");
            }
        }
        if self.source.starts_with("magnet:") {
            let short: String = self.source.chars().take(48).collect();
            return format!("{short}…");
        }
        if self.source.contains("://") {
            return self.source.clone();
        }
        if let Some(name) = Path::new(&self.source).file_name().and_then(|n| n.to_str()) {
            if !name.is_empty() {
                return name.to_string();
            }
        }
        self.source.clone()
    }
}

/// True for a local path with an `.m3u` / `.m3u8` / `.pls` extension.
pub(crate) fn is_playlist_path(source: &str) -> bool {
    let lower = source.to_ascii_lowercase();
    !source.contains("://")
        && (lower.ends_with(".m3u") || lower.ends_with(".m3u8") || lower.ends_with(".pls"))
}

/// True for an HTTP(S) URL that looks like a playlist file.
pub(crate) fn is_remote_playlist_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or("");
    (path.starts_with("http://") || path.starts_with("https://"))
        && (path.ends_with(".m3u") || path.ends_with(".m3u8") || path.ends_with(".pls"))
}

/// `scheme://authority` part of an absolute URL.
fn url_origin(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme.is_empty() {
        return None;
    }
    let authority_len = rest.find('/').unwrap_or(rest.len());
    Some(&url[..scheme.len() + 3 + authority_len])
}

fn has_scheme(line: &str) -> bool {
    let Some((scheme, _)) = line.split_once("://") else {
        return false;
    };
    !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn is_url_like(line: &str) -> bool {
    has_scheme(line) || line.starts_with("magnet:")
}

/// Resolve a playlist entry against the playlist's folder (local file) or
/// its URL (remote playlist).
fn resolve_source(line: &str, base_dir: Option<&Path>, base_url: Option<&str>) -> String {
    if is_url_like(line) {
        return line.to_string();
    }
    if let Some(base) = base_url {
        // Root-relative entry: keep the playlist's scheme + host.
        if line.starts_with('/') {
            if let Some(origin) = url_origin(base) {
                return format!("{origin}{line}");
            }
        }
        // Relative entry: resolve against the playlist URL's directory.
        if let Some(prefix) = base.rsplit_once('/').map(|(p, _)| p) {
            if prefix.contains("://") {
                let stripped = line.trim_start_matches("./");
                return format!("{prefix}/{stripped}");
            }
        }
    }
    let path = Path::new(line);
    let full: PathBuf = if path.is_absolute() {
        path.to_path_buf()
    } else if let Some(dir) = base_dir {
        dir.join(path)
    } else {
        path.to_path_buf()
    };
    full.to_string_lossy().into_owned()
}

/// Title of an `#EXTINF:` line: everything after the first comma that is not
/// inside a double-quoted attribute value.
fn extinf_title(rest: &str) -> Option<String> {
    let mut in_quotes = false;
    for (i, ch) in rest.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                let title = rest[i + 1..].trim();
                return (!title.is_empty()).then(|| title.to_string());
            }
            _ => {}
        }
    }
    None
}

/// Parse an M3U/M3U8 playlist. Returns `None` when the content is an HLS
/// stream playlist (`#EXT-X-…` tags) that should be handed to mpv instead.
pub(crate) fn parse_playlist(
    content: &str,
    base_dir: Option<&Path>,
    base_url: Option<&str>,
) -> Option<Vec<PlaylistEntry>> {
    if content.lines().any(|l| l.trim_start().starts_with("#EXT-X-")) {
        return None;
    }
    let mut entries = Vec::new();
    let mut pending_title: Option<String> = None;
    for raw in content.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}');
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            pending_title = extinf_title(rest);
            continue;
        }
        if line.starts_with('#') {
            // #EXTM3U, #EXTGRP, #EXTVLCOPT, comments, …
            continue;
        }
        let source = resolve_source(line, base_dir, base_url);
        entries.push(PlaylistEntry::new(source, pending_title.take()));
    }
    Some(entries)
}

/// Parse a PLS playlist (`[playlist]`, `FileN=` + `TitleN=` pairs).
pub(crate) fn parse_pls(
    content: &str,
    base_dir: Option<&Path>,
    base_url: Option<&str>,
) -> Option<Vec<PlaylistEntry>> {
    let mut files: BTreeMap<u32, String> = BTreeMap::new();
    let mut titles: BTreeMap<u32, String> = BTreeMap::new();
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') || line.starts_with('[')
        {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        if let Some(n) = key.strip_prefix("file").and_then(|n| n.parse::<u32>().ok()) {
            if !value.is_empty() {
                files.insert(n, value.to_string());
            }
        } else if let Some(n) = key.strip_prefix("title").and_then(|n| n.parse::<u32>().ok()) {
            if !value.is_empty() {
                titles.insert(n, value.to_string());
            }
        }
    }
    if files.is_empty() {
        return None;
    }
    Some(
        files
            .into_iter()
            .map(|(n, file)| {
                let source = resolve_source(&file, base_dir, base_url);
                PlaylistEntry::new(source, titles.remove(&n))
            })
            .collect(),
    )
}

/// Parse playlist text, choosing PLS or M3U/M3U8 by content/extension.
fn parse_by_extension(
    content: &str,
    ext: Option<&str>,
    base_dir: Option<&Path>,
    base_url: Option<&str>,
) -> Option<Vec<PlaylistEntry>> {
    match ext {
        Some("pls") => parse_pls(content, base_dir, base_url),
        _ => parse_playlist(content, base_dir, base_url),
    }
}

/// Read a local playlist file: `Ok(Some(entries))` for a playlist,
/// `Ok(None)` when it is an HLS `.m3u8` (mpv should open the file itself).
pub(crate) fn load_file(path: &Path) -> Result<Option<Vec<PlaylistEntry>>> {
    let bytes =
        std::fs::read(path).with_context(|| format!("no se pudo leer {}", path.display()))?;
    let content = String::from_utf8_lossy(&bytes);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    Ok(parse_by_extension(
        &content,
        ext.as_deref(),
        path.parent(),
        None,
    ))
}

/// Fetch a remote M3U/M3U8/PLS playlist over HTTP(S). `Ok(Some(entries))` for
/// a playlist, `Ok(None)` for HLS content (mpv should play the URL itself).
pub(crate) fn fetch_remote(url: &str) -> Result<Option<Vec<PlaylistEntry>>> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("runtime para descargar la lista")?;
    rt.block_on(async {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(30))
            .build()
            .context("cliente HTTP para la lista")?;
        let resp = client
            .get(url)
            .header(reqwest::header::USER_AGENT, "VLC/3.0.20 LibVLC/3.0.20")
            .send()
            .await
            .with_context(|| format!("no se pudo descargar {url}"))?;
        if !resp.status().is_success() {
            bail!("HTTP {} al descargar la lista", resp.status());
        }
        let final_url = resp.url().to_string();
        let content = resp.text().await.context("leyendo la lista")?;
        let ext = final_url
            .split(['?', '#'])
            .next()
            .and_then(|u| u.rsplit_once('.'))
            .map(|(_, e)| e.to_ascii_lowercase());
        Ok(parse_by_extension(
            &content,
            ext.as_deref(),
            None,
            Some(final_url.as_str()),
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_extended_m3u_with_titles_urls_and_relative_paths() {
        let content = "\u{feff}#EXTM3U\r\n#EXTINF:-1,Canción uno\r\nuno.mp4\r\n# comentario\r\n#EXTINF:120,https://example.com/v\r\nhttps://example.com/video.m3u8\r\n#EXTINF:5,sin ruta\r\nsub/dos.mkv\r\n";
        let entries =
            parse_playlist(content, Some(Path::new("/media/lista")), None).expect("playlist");
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].source, "/media/lista/uno.mp4");
        assert_eq!(entries[0].title.as_deref(), Some("Canción uno"));
        assert_eq!(entries[0].label(), "Canción uno");
        assert_eq!(entries[1].source, "https://example.com/video.m3u8");
        assert_eq!(entries[1].label(), "https://example.com/v");
        assert_eq!(entries[2].source, "/media/lista/sub/dos.mkv");
        assert_eq!(entries[2].label(), "sin ruta");
        // Absolute paths are kept as-is.
        let abs = parse_playlist("/abs/peli.mkv\n", Some(Path::new("/x")), None).unwrap();
        assert_eq!(abs[0].source, "/abs/peli.mkv");
        assert_eq!(abs[0].label(), "peli.mkv");
    }

    #[test]
    fn extinf_commas_inside_quoted_attributes_and_titles() {
        // Comma inside group-title must not cut the title; commas in the
        // title itself are preserved.
        let content = "#EXTM3U\n#EXTINF:-1 tvg-id=\"x\" group-title=\"Cine, Acción\",Canal, HD\nhttp://h/stream.ts\n#EXTINF:-1,Simple\nhttp://h/2.ts\n";
        let entries = parse_playlist(content, None, None).unwrap();
        assert_eq!(entries[0].title.as_deref(), Some("Canal, HD"));
        assert_eq!(entries[0].source, "http://h/stream.ts");
        assert_eq!(entries[1].title.as_deref(), Some("Simple"));
    }

    #[test]
    fn remote_playlist_resolves_relative_entries_against_url() {
        let content = "#EXTM3U\n#EXTINF:-1,Relativo\ncanales/uno.m3u8\n#EXTINF:-1,Raíz\n/abs/dos.m3u8\n#EXTINF:-1,Absoluto\nhttps://otro/x.ts\n";
        let entries = parse_playlist(
            content,
            None,
            Some("http://host:8080/lists/iptv.m3u"),
        )
        .unwrap();
        assert_eq!(entries[0].source, "http://host:8080/lists/canales/uno.m3u8");
        assert_eq!(entries[1].source, "http://host:8080/abs/dos.m3u8");
        assert_eq!(entries[2].source, "https://otro/x.ts");
    }

    #[test]
    fn parses_pls_playlists() {
        let content = "[playlist]\nNumberOfEntries=2\nFile1=http://h/uno.mp3\nTitle1=Uno\nFile2=rel/dos.mp3\nTitle2=Dos\nVersion=2\n";
        let entries = parse_pls(content, Some(Path::new("/music")), None).expect("pls");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].source, "http://h/uno.mp3");
        assert_eq!(entries[0].title.as_deref(), Some("Uno"));
        assert_eq!(entries[1].source, "/music/rel/dos.mp3");
        assert_eq!(entries[1].label(), "Dos");
        assert!(parse_pls("[playlist]\nNumberOfEntries=0\n", None, None).is_none());
    }

    #[test]
    fn hls_m3u8_is_not_treated_as_an_entry_list() {
        let hls = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:10\n#EXTINF:9.9,\nseg0.ts\n";
        assert!(parse_playlist(hls, None, None).is_none());
        assert!(!is_playlist_path("https://example.com/live.m3u8"));
        assert!(is_remote_playlist_url("https://example.com/live.m3u8?token=1"));
        assert!(!is_remote_playlist_url("https://example.com/video.mp4"));
        assert!(is_playlist_path("/home/x/lista.m3u"));
        assert!(is_playlist_path("/home/x/lista.M3U8"));
        assert!(is_playlist_path("lista.pls"));
    }

    #[test]
    fn parses_iptv_style_m3u() {
        let content = "#EXTM3U x-tvg-url=\"http://epg/e.xml\"\n#EXTINF:-1 tvg-id=\"C1\" tvg-name=\"Canal 1\" tvg-logo=\"http://l/1.png\" group-title=\"General\",Canal 1 HD\n#EXTVLCOPT:http-user-agent=Mozilla\nhttp://srv/live/u/p/1.ts\n#EXTGRP:Deportes\n#EXTINF:-1,Deportes 2\nhttp://srv/live/u/p/2.ts\n";
        let entries = parse_playlist(content, None, Some("http://srv/list.m3u")).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].source, "http://srv/live/u/p/1.ts");
        assert_eq!(entries[0].title.as_deref(), Some("Canal 1 HD"));
        assert_eq!(entries[1].title.as_deref(), Some("Deportes 2"));
    }

    #[test]
    fn fetches_remote_playlist_and_resolves_relative_entries() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut conn, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let n = conn.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.starts_with("GET /list.m3u") {
                    "#EXTM3U\n#EXTINF:-1,Relativo\nstream.m3u8\n"
                } else if req.starts_with("GET /hls.m3u8") {
                    "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\nseg.ts\n"
                } else {
                    ""
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = conn.write_all(response.as_bytes());
            }
        });
        let list_url = format!("http://{addr}/list.m3u");
        let entries = fetch_remote(&list_url).unwrap().expect("playlist");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].source, format!("http://{addr}/stream.m3u8"));
        assert_eq!(entries[0].title.as_deref(), Some("Relativo"));
        let hls = fetch_remote(&format!("http://{addr}/hls.m3u8")).unwrap();
        assert!(hls.is_none(), "HLS m3u8 must be left to mpv");
        server.join().unwrap();
    }

    #[test]
    fn youtube_entries_get_readable_labels() {
        let e = PlaylistEntry::new(
            "https://www.youtube.com/watch?v=2Ny67SAw7JA".to_string(),
            None,
        );
        assert_eq!(e.label(), "YouTube: 2Ny67SAw7JA");
    }
}
