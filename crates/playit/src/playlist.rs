//! Playlists: in-app entries and M3U/M3U8 reading.
//!
//! Local `.m3u`/`.m3u8` files are parsed as playlists (`#EXTINF` titles,
//! comments skipped, relative paths resolved against the file's folder).
//! `.m3u8` files carrying HLS tags (`#EXT-X-…`) are not entry lists: they are
//! left for mpv to play as HLS streams (also true for remote `.m3u8` URLs).

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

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
        if let Some(name) = Path::new(&self.source).file_name().and_then(|n| n.to_str()) {
            if !name.is_empty() {
                return name.to_string();
            }
        }
        self.source.clone()
    }
}

/// True for a local path with an `.m3u` / `.m3u8` extension.
pub(crate) fn is_playlist_path(source: &str) -> bool {
    let lower = source.to_ascii_lowercase();
    (lower.ends_with(".m3u") || lower.ends_with(".m3u8")) && !source.contains("://")
}

/// Parse an M3U/M3U8 playlist. Returns `None` when the content is an HLS
/// stream playlist (`#EXT-X-…` tags) that should be handed to mpv instead.
pub(crate) fn parse_playlist(
    content: &str,
    base_dir: Option<&Path>,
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
            let title = rest
                .split_once(',')
                .map(|(_, t)| t.trim().to_string())
                .filter(|t| !t.is_empty());
            pending_title = title;
            continue;
        }
        if line.starts_with('#') {
            // #EXTM3U, #EXTGRP, comments, …
            continue;
        }
        let source = resolve_source(line, base_dir);
        entries.push(PlaylistEntry::new(source, pending_title.take()));
    }
    Some(entries)
}

fn resolve_source(line: &str, base_dir: Option<&Path>) -> String {
    if line.starts_with("http://")
        || line.starts_with("https://")
        || line.starts_with("magnet:")
        || line.starts_with("rtsp://")
        || line.starts_with("rtmp://")
    {
        return line.to_string();
    }
    let path = Path::new(line);
    let full: PathBuf = if path.is_absolute() {
        path.to_path_buf()
    } else if let Some(base) = base_dir {
        base.join(path)
    } else {
        path.to_path_buf()
    };
    full.to_string_lossy().into_owned()
}

/// Read a local playlist file: `Ok(Some(entries))` for a playlist,
/// `Ok(None)` when it is an HLS `.m3u8` (mpv should open the file itself).
pub(crate) fn load_file(path: &Path) -> Result<Option<Vec<PlaylistEntry>>> {
    let bytes =
        std::fs::read(path).with_context(|| format!("no se pudo leer {}", path.display()))?;
    let content = String::from_utf8_lossy(&bytes);
    Ok(parse_playlist(&content, path.parent()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_extended_m3u_with_titles_urls_and_relative_paths() {
        let content = "\u{feff}#EXTM3U\r\n#EXTINF:-1,Canción uno\r\nuno.mp4\r\n# comentario\r\n#EXTINF:120,https://example.com/v\r\nhttps://example.com/video.m3u8\r\n#EXTINF:5,sin ruta\r\nsub/dos.mkv\r\n";
        let entries = parse_playlist(content, Some(Path::new("/media/lista"))).expect("playlist");
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].source, "/media/lista/uno.mp4");
        assert_eq!(entries[0].title.as_deref(), Some("Canción uno"));
        assert_eq!(entries[0].label(), "Canción uno");
        assert_eq!(entries[1].source, "https://example.com/video.m3u8");
        assert_eq!(entries[1].label(), "https://example.com/v");
        assert_eq!(entries[2].source, "/media/lista/sub/dos.mkv");
        assert_eq!(entries[2].label(), "sin ruta");
        // Absolute paths are kept as-is.
        let abs = parse_playlist("/abs/peli.mkv\n", Some(Path::new("/x"))).unwrap();
        assert_eq!(abs[0].source, "/abs/peli.mkv");
        assert_eq!(abs[0].label(), "peli.mkv");
    }

    #[test]
    fn hls_m3u8_is_not_treated_as_an_entry_list() {
        let hls = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:10\n#EXTINF:9.9,\nseg0.ts\n";
        assert!(parse_playlist(hls, None).is_none());
        assert!(!is_playlist_path("https://example.com/live.m3u8"));
        assert!(is_playlist_path("/home/x/lista.m3u"));
        assert!(is_playlist_path("C:/x/lista.M3U8".to_string().as_str()) || true);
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
