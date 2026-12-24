//! Remembered playback positions, persisted to
//! `$XDG_DATA_HOME/playit/positions.json`.
//!
//! Positions are keyed by a stable media key ([`position_key`]): the YouTube
//! video id or the canonical local file path. When a video with a saved
//! position is opened again the UI asks whether to continue or start over.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(crate) struct PositionStore {
    path: PathBuf,
    entries: BTreeMap<String, f64>,
}

impl PositionStore {
    pub(crate) fn load() -> Self {
        Self::load_from(Self::default_path())
    }

    fn default_path() -> PathBuf {
        crate::paths::data_dir().join("positions.json")
    }

    fn load_from(path: PathBuf) -> Self {
        let entries = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<BTreeMap<String, f64>>(&t).ok())
            .unwrap_or_default();
        Self { path, entries }
    }

    pub(crate) fn get(&self, key: &str) -> Option<f64> {
        self.entries
            .get(key)
            .copied()
            .filter(|p| p.is_finite() && *p > 0.0)
    }

    pub(crate) fn set(&mut self, key: &str, pos: f64) {
        if pos.is_finite() && pos > 0.0 {
            self.entries.insert(key.to_string(), pos);
        }
    }

    pub(crate) fn remove(&mut self, key: &str) {
        self.entries.remove(key);
    }

    /// Write atomically (tmp + rename). Failures are logged, never fatal.
    pub(crate) fn save(&self) {
        let tmp = self.path.with_extension("json.tmp");
        let json = match serde_json::to_string_pretty(&self.entries) {
            Ok(j) => j,
            Err(e) => {
                log::warn!("posiciones: {e}");
                return;
            }
        };
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(&tmp, json).and_then(|_| std::fs::rename(&tmp, &self.path)) {
            log::warn!("no se pudieron guardar las posiciones: {e}");
        }
    }

    #[cfg(test)]
    fn with_path(path: PathBuf) -> Self {
        Self::load_from(path)
    }
}

/// Stable key for resumable sources: the YouTube video id or a canonical
/// local file path. Torrents and plain streams get no saved position.
pub(crate) fn position_key(source: &str) -> Option<String> {
    if crate::youtube::is_youtube_url(source) {
        return crate::youtube::video_id(source).map(|id| format!("youtube:{id}"));
    }
    if source.contains("://") || source.starts_with("magnet:") {
        return None;
    }
    let path = Path::new(source);
    if !path.is_file() {
        return None;
    }
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    Some(canonical.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_roundtrips_set_save_load_remove() {
        let dir = std::env::temp_dir().join(format!("playit-pos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("positions.json");

        let mut store = PositionStore::with_path(path.clone());
        assert_eq!(store.get("k"), None);
        store.set("k", 42.5);
        store.set("zero", 0.0);
        store.set("nan", f64::NAN);
        store.save();

        let reloaded = PositionStore::with_path(path.clone());
        assert_eq!(reloaded.get("k"), Some(42.5));
        assert_eq!(reloaded.get("zero"), None);
        assert_eq!(reloaded.get("nan"), None);

        let mut store = reloaded;
        store.remove("k");
        store.save();
        let reloaded = PositionStore::with_path(path);
        assert_eq!(reloaded.get("k"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keys_for_youtube_and_local_files() {
        assert_eq!(
            position_key("https://youtu.be/2Ny67SAw7JA?t=1").as_deref(),
            Some("youtube:2Ny67SAw7JA")
        );
        assert_eq!(position_key("magnet:?xt=urn:btih:abc"), None);
        assert_eq!(position_key("https://example.com/video.mp4"), None);
        assert_eq!(position_key("/no/existe.mp4"), None);

        let file = std::env::temp_dir().join(format!("playit-pos-file-{}", std::process::id()));
        std::fs::write(&file, b"x").unwrap();
        let key = position_key(file.to_str().unwrap()).expect("local key");
        assert_eq!(key, std::fs::canonicalize(&file).unwrap().to_string_lossy());
        let _ = std::fs::remove_file(&file);
    }
}
