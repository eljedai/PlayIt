//! YouTube resolution via `yt-dlp`.
//!
//! mpv can play YouTube URLs through its bundled yt-dlp integration, but that
//! path is slower and gives us no title to display. Resolving up front with
//! `yt-dlp -J` lets us pick a single-file (progressive) stream that mpv plays
//! directly and show the real title in the UI. If `yt-dlp` is missing or
//! resolution fails, the caller surfaces the error as a toast.

use anyhow::{Context as _, Result, anyhow};
use serde_json::Value;
use std::process::Command;

#[derive(Debug, Clone)]
pub(crate) struct YoutubeStream {
    /// Direct URL (or manifest) to hand to mpv.
    pub(crate) playback_url: String,
    /// Human-readable title, when known.
    pub(crate) title: Option<String>,
}

/// True for youtube.com / youtu.be links (watch, short, embed, …).
pub(crate) fn is_youtube_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.contains("youtube.com") || lower.contains("youtu.be"))
        && (lower.starts_with("http://") || lower.starts_with("https://"))
}

/// Resolve a YouTube URL to a playable stream using `yt-dlp -J`.
pub(crate) fn resolve(url: &str) -> Result<YoutubeStream> {
    let output = Command::new("yt-dlp")
        .arg("-J")
        .arg("--no-playlist")
        .arg(url)
        .output()
        .context("no se pudo ejecutar yt-dlp (¿está instalado?)")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!("yt-dlp falló: {}", stderr.trim()));
    }

    let info: Value =
        serde_json::from_slice(&output.stdout).context("yt-dlp no devolvió JSON válido")?;

    let title = info
        .get("title")
        .and_then(|t| t.as_str())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_string());

    // Prefer a progressive format (video+audio muxed in one file): mpv plays it
    // directly with no remuxing. Rank by resolution then bitrate.
    let mut best: Option<(u64, String)> = None;
    if let Some(formats) = info.get("formats").and_then(|f| f.as_array()) {
        for f in formats {
            let vcodec = f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none");
            let acodec = f.get("acodec").and_then(|v| v.as_str()).unwrap_or("none");
            if vcodec == "none" || acodec == "none" {
                continue;
            }
            let Some(fmt_url) = f.get("url").and_then(|u| u.as_str()) else {
                continue;
            };
            let height = f.get("height").and_then(|h| h.as_u64()).unwrap_or(0);
            let bitrate = f.get("tbr").and_then(|b| b.as_f64()).unwrap_or(0.0);
            let score = height.saturating_mul(1000) + bitrate as u64;
            if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
                best = Some((score, fmt_url.to_string()));
            }
        }
    }

    let playback_url = best
        .map(|(_, u)| u)
        .or_else(|| {
            info.get("manifest_url")
                .and_then(|m| m.as_str())
                .map(|m| m.to_string())
        })
        .unwrap_or_else(|| url.to_string());

    Ok(YoutubeStream {
        playback_url,
        title,
    })
}