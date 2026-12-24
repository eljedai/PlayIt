//! YouTube resolution without yt-dlp: [`innertube_rs`] — an InnerTube API
//! client with QuickJS-based signature/n-token decoders — on a dedicated
//! thread with its own tokio runtime.
//!
//! YouTube no longer serves muxed progressive streams: InnerTube returns
//! video-only and audio-only URLs separately. The video URL goes to mpv and
//! the audio URL is attached with the `audio-add` command once the file is
//! loaded (mpv keeps both streams in sync by itself).
//!
//! The `audio-file` option cannot be used for this: it is a CLI/config-only
//! alias that `mpv_set_option_string` rejects ("option not found").
//!
//! The MWEB client matters: googlevideo binds stream URLs to the client that
//! requested them and (as of 2026-12) rejects some clients' URLs when mpv
//! requests them with an open-ended range (403). MWEB's URLs are accepted —
//! verified end-to-end with this project's mpv engine.
//!
//! `yt-dlp` remains as a silent fallback when innertube-rs fails.

use anyhow::{Context as _, Result, anyhow};
use innertube_rs::endpoints::player::resolve_stream_url_full;
use innertube_rs::{Innertube, SessionOptions, StreamingFormat};
use serde_json::Value;
use std::process::Command;

#[derive(Debug, Clone)]
pub(crate) struct YoutubeStream {
    /// Direct video-only URL to hand to mpv (or ffmpeg when downloading).
    pub(crate) playback_url: String,
    /// Synchronized audio-only URL, attached with `audio-add` after load.
    pub(crate) audio_url: Option<String>,
    /// Human-readable title, when known.
    pub(crate) title: Option<String>,
    /// Duration in seconds, when known (drives download progress).
    pub(crate) duration: Option<f64>,
    /// `Content-Length` of the video stream, when known (parallel download).
    pub(crate) video_size: Option<u64>,
    /// `Content-Length` of the audio stream, when known.
    pub(crate) audio_size: Option<u64>,
}

/// True for youtube.com / youtu.be links (watch, shorts, embed, …).
pub(crate) fn is_youtube_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    (lower.contains("youtube.com") || lower.contains("youtu.be"))
        && (lower.starts_with("http://") || lower.starts_with("https://"))
}

/// Extract the video id from the various YouTube URL shapes.
pub(crate) fn video_id(url: &str) -> Option<String> {
    let url = url.trim();
    // youtu.be/ID (optionally with ?t=… etc.)
    if let Some(rest) = url.split("youtu.be/").nth(1) {
        if let Some(id) = clean_id(rest) {
            return Some(id);
        }
    }
    // youtube.com/watch?v=ID — also catches &v= inside longer query strings.
    if let Some((_, rest)) = url.split_once("v=") {
        if let Some(id) = clean_id(rest) {
            return Some(id);
        }
    }
    // youtube.com/{shorts,embed,live,v}/ID
    for marker in ["shorts/", "embed/", "live/", "/v/"] {
        if let Some(rest) = url.split(marker).nth(1) {
            if let Some(id) = clean_id(rest) {
                return Some(id);
            }
        }
    }
    None
}

/// Keep the id charset, stopping at the first query/fragment character.
fn clean_id(s: &str) -> Option<String> {
    let id: String = s
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    // Modern YouTube ids are 11 chars; allow a little slack, require some.
    (10..=12).contains(&id.len()).then_some(id)
}

/// Rank video-only formats for "highest quality": resolution first, then
/// frame rate, then bitrate. (innertube-rs's own `Highest` only sorts by
/// bitrate, which can prefer a lower resolution with a fatter stream.)
fn video_rank(f: &StreamingFormat) -> (u64, u32, u64) {
    let pixels = u64::from(f.width.unwrap_or(0)) * u64::from(f.height.unwrap_or(0));
    (pixels, f.fps.unwrap_or(0), f.bitrate)
}

/// Rank audio-only formats: keep the default audio track when YouTube offers
/// several (languages/dubs), then prefer the highest bitrate and sample rate.
fn audio_rank(f: &StreamingFormat) -> (bool, u64, u64) {
    let default_track = f
        .audio_track
        .as_ref()
        .map(|t| t.audio_is_default)
        .unwrap_or(true);
    let sample_rate = f
        .audio_sample_rate
        .as_deref()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    (default_track, f.bitrate, sample_rate)
}

/// Pick the best video-only format and, if any, the best audio-only format.
fn pick_streams(formats: &[StreamingFormat]) -> Option<(&StreamingFormat, Option<&StreamingFormat>)> {
    let video = formats
        .iter()
        .filter(|f| f.is_video_only())
        .max_by_key(|f| video_rank(f))?;
    let audio = formats
        .iter()
        .filter(|f| f.is_audio_only())
        .max_by_key(|f| audio_rank(f));
    Some((video, audio))
}

/// Resolve with innertube-rs using the MWEB client (see module docs).
async fn resolve_innertube(url: &str) -> Result<YoutubeStream> {
    let id = video_id(url).ok_or_else(|| anyhow!("URL de YouTube no reconocida: {url}"))?;
    let yt = Innertube::with_options(SessionOptions {
        client_name: Some("MWEB".to_string()),
        ..Default::default()
    })
    .await
    .context("innertube-rs no pudo inicializarse")?;

    // One player request gives us the metadata and every available format.
    let info = yt
        .get_video_info(&id)
        .await
        .context("no se pudo obtener la información del vídeo")?;

    let title = info
        .video_details
        .as_ref()
        .map(|d| d.title.clone())
        .filter(|t| !t.is_empty());

    let formats: &[StreamingFormat] = info
        .streaming_data
        .as_ref()
        .map(|s| s.adaptive_formats.as_slice())
        .unwrap_or(&[]);
    let (video, audio) = pick_streams(formats).context("sin flujo de video para este vídeo")?;
    let video = video.clone();
    let audio = audio.cloned();
    let size_of = |f: Option<&StreamingFormat>| -> Option<u64> {
        f.and_then(|f| f.content_length.as_deref())
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|n| *n > 0)
    };
    let video_size = size_of(Some(&video));
    let audio_size = size_of(audio.as_ref());

    let duration = info
        .video_details
        .as_ref()
        .and_then(|d| d.length_seconds.parse::<f64>().ok())
        .filter(|d| *d > 0.0)
        .or_else(|| {
            audio
                .as_ref()
                .or(Some(&video))
                .and_then(|f| f.approx_duration_ms.as_deref())
                .and_then(|ms| ms.parse::<f64>().ok())
                .map(|ms| ms / 1000.0)
        });

    let po_token = yt.session.po_token.as_deref();
    let playback_url = resolve_stream_url_full(&video, &yt.player.decipherer, po_token, None)
        .context("no se pudo resolver la URL del flujo de video")?;
    // Audio is optional: a failure here still leaves a playable video.
    let audio_url = audio.and_then(|f| {
        resolve_stream_url_full(&f, &yt.player.decipherer, po_token, None).ok()
    });

    Ok(YoutubeStream {
        playback_url,
        audio_url,
        title,
        duration,
        video_size,
        audio_size,
    })
}

/// Resolve a YouTube URL: innertube-rs first, silent `yt-dlp` fallback.
pub(crate) fn resolve(url: &str) -> Result<YoutubeStream> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("runtime tokio para innertube-rs")?;
    match rt.block_on(resolve_innertube(url)) {
        Ok(stream) => Ok(stream),
        Err(e) => {
            log::warn!("innertube-rs falló ({e}); probando yt-dlp");
            resolve_ytdlp(url)
        }
    }
}

/// Legacy fallback: `yt-dlp -J` picking a progressive (muxed) format.
fn resolve_ytdlp(url: &str) -> Result<YoutubeStream> {
    let output = Command::new("yt-dlp")
        .arg("-J")
        .arg("--no-playlist")
        .arg(url)
        .output()
        .context("yt-dlp no está instalado y innertube-rs ya falló")?;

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

    // Prefer a progressive format (video+audio muxed in one file): mpv plays
    // it directly with no remuxing. Rank by resolution then bitrate.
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
        audio_url: None,
        title,
        duration: None,
        video_size: None,
        audio_size: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_video_ids() {
        let id = "2Ny67SAw7JA";
        assert_eq!(video_id(&format!("https://www.youtube.com/watch?v={id}")).as_deref(), Some(id));
        assert_eq!(video_id(&format!("https://youtu.be/{id}?t=42")).as_deref(), Some(id));
        assert_eq!(video_id(&format!("https://www.youtube.com/shorts/{id}")).as_deref(), Some(id));
        assert_eq!(video_id(&format!("https://www.youtube.com/embed/{id}")).as_deref(), Some(id));
        assert_eq!(video_id(&format!("https://www.youtube.com/live/{id}")).as_deref(), Some(id));
        assert_eq!(
            video_id(&format!("https://www.youtube.com/watch?foo=1&v={id}")).as_deref(),
            Some(id)
        );
        // Garbage yields nothing.
        assert_eq!(video_id("https://www.youtube.com/"), None);
        assert_eq!(video_id("not a url"), None);
    }

    #[test]
    fn detects_youtube_urls() {
        assert!(is_youtube_url("https://www.youtube.com/watch?v=x"));
        assert!(is_youtube_url("http://youtu.be/x"));
        assert!(!is_youtube_url("https://vimeo.com/12345"));
        assert!(!is_youtube_url("/home/user/video.mp4"));
    }

    fn video(w: u32, h: u32, fps: u32, bitrate: u64) -> StreamingFormat {
        StreamingFormat {
            mime_type: "video/webm".into(),
            width: Some(w),
            height: Some(h),
            fps: Some(fps),
            bitrate,
            ..Default::default()
        }
    }

    fn audio(codec: &str, bitrate: u64) -> StreamingFormat {
        StreamingFormat {
            mime_type: format!("audio/webm; codecs=\"{codec}\""),
            bitrate,
            ..Default::default()
        }
    }

    #[test]
    fn picks_highest_resolution_over_bitrate() {
        // A fat 1080p stream must not beat a 4K one; fps breaks ties.
        let formats = vec![
            video(1920, 1080, 60, 40_000_000),
            video(3840, 2160, 30, 10_000_000),
            video(3840, 2160, 60, 12_000_000),
            video(3840, 2160, 60, 25_000_000),
            audio("opus", 130_000),
        ];
        let (v, a) = pick_streams(&formats).expect("streams");
        assert_eq!((v.width, v.height, v.fps), (Some(3840), Some(2160), Some(60)));
        assert_eq!(v.bitrate, 25_000_000);
        assert_eq!(a.map(|f| f.bitrate), Some(130_000));
    }

    #[test]
    fn audio_picks_default_track_then_highest_bitrate() {
        use innertube_rs::models::format::AudioTrack;
        let mut dubbed = audio("opus", 300_000);
        dubbed.audio_track = Some(AudioTrack {
            audio_is_default: false,
            display_name: "Doblado".into(),
            id: "1".into(),
        });
        let mut original = audio("opus", 128_000);
        original.audio_track = Some(AudioTrack {
            audio_is_default: true,
            display_name: "Original".into(),
            id: "0".into(),
        });
        let formats = vec![video(1280, 720, 30, 1_000_000), dubbed, original];
        let (_, a) = pick_streams(&formats).expect("streams");
        let a = a.expect("audio");
        assert_eq!(a.bitrate, 128_000, "default track must win over louder dub");
        assert!(a.audio_track.as_ref().unwrap().audio_is_default);
    }

    #[test]
    fn no_video_format_is_an_error() {
        assert!(pick_streams(&[audio("opus", 128_000)]).is_none());
    }

    /// Live-network check of the full resolution path (innertube-rs, MWEB
    /// client). Not part of the default suite: run with
    /// `cargo test -p playnow -- --ignored`.
    #[test]
    #[ignore]
    fn resolves_real_video() {
        let stream = resolve("https://www.youtube.com/watch?v=2Ny67SAw7JA").expect("resolve");
        assert!(stream.playback_url.starts_with("https://"), "{}", stream.playback_url);
        assert!(
            stream.audio_url.as_deref().unwrap_or("").starts_with("https://"),
            "audio stream missing: {:?}",
            stream.audio_url
        );
        assert!(stream.title.is_some(), "title missing");
        assert!(stream.duration.is_some(), "duration missing");
        eprintln!("title: {:?} duration: {:?}", stream.title, stream.duration);
    }
}