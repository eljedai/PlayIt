//! Snapshot support: encode the current video frame to a PNG on disk.
//!
//! The engine hands us a BGRA frame; the `image` crate's PNG encoder expects
//! RGBA, so each pixel's R and B channels are swapped on a helper thread.

use anyhow::{Context as _, Result};
use mpv_engine::VideoFrame;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// Directory snapshots are written to: `~/Pictures/PlayNow`, falling back to
/// the current directory when the home directory can't be resolved.
pub(crate) fn snapshot_dir() -> PathBuf {
    let dir = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
        .join("Pictures")
        .join("PlayNow");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Write `frame` as a timestamped PNG inside `dir`, returning its path.
pub(crate) fn write(dir: &PathBuf, frame: &VideoFrame) -> Result<PathBuf> {
    // BGRA -> RGBA (swap the first and third byte of every pixel).
    let mut rgba = Vec::with_capacity(frame.data.len());
    for px in frame.data.chunks_exact(4) {
        rgba.push(px[2]); // R
        rgba.push(px[1]); // G
        rgba.push(px[0]); // B
        rgba.push(px[3]); // A
    }

    let path = dir.join(format!("playnow-{}.png", timestamp()));
    image::save_buffer_with_format(
        &path,
        &rgba,
        frame.width,
        frame.height,
        image::ColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .with_context(|| format!("no se pudo guardar {}", path.display()))?;

    Ok(path)
}

/// `YYYYMMDD-HHMMSS` in UTC, derived from the Unix timestamp.
fn timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, mo, d, h, mi, s) = civil_from_unix(secs);
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

/// Convert a Unix timestamp to a (year, month, day, hour, minute, second) tuple
/// using Howard Hinnant's civil-from-days algorithm (no external date crate).
fn civil_from_unix(secs: u64) -> (u64, u64, u64, u64, u64, u64) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (h, mi, s) = ((rem / 3600) as u64, ((rem % 3600) / 60) as u64, (rem % 60) as u64);

    // Days since 1970-01-01 -> civil date.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u64; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u64; // [1, 12]
    let y = if m <= 2 { y + 1 } else { y } as u64;

    (y, m, d, h, mi, s)
}