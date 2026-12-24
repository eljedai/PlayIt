//! XDG directories used by PlayIt: the user's downloads folder (downloads +
//! snapshots), the per-user config dir (shortcuts) and data dir (playback
//! positions).
//!
//! `~/.config/user-dirs.dirs` is parsed so localized folders (`~/Descargas`,
//! `~/Vídeos`, …) are honoured.

use std::fs;
use std::path::{Path, PathBuf};

#[cfg_attr(test, allow(dead_code))]
pub(crate) fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Value of `XDG_<NAME>_DIR` from the contents of a `user-dirs.dirs` file.
/// `$HOME` is expanded; relative paths are ignored.
pub(crate) fn parse_user_dir(contents: &str, var: &str, home: &Path) -> Option<PathBuf> {
    let prefix = format!("{var}=");
    for line in contents.lines() {
        let line = line.trim();
        let Some(value) = line.strip_prefix(&prefix) else {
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

#[cfg(test)]
fn test_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!("playit-test-{}", std::process::id()));
    let _ = fs::create_dir_all(&root);
    root
}

#[cfg_attr(test, allow(dead_code))]
fn user_dir(var: &str) -> Option<PathBuf> {
    let home = home();
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let contents = fs::read_to_string(config.join("user-dirs.dirs")).ok()?;
    parse_user_dir(&contents, var, &home)
}

/// The user's downloads folder (`$XDG_DOWNLOAD_DIR`, e.g. `~/Descargas`).
/// All downloads and snapshots go here.
pub(crate) fn downloads_dir() -> PathBuf {
    #[cfg(test)]
    {
        let dir = test_root().join("descargas");
        let _ = fs::create_dir_all(&dir);
        return dir;
    }
    #[cfg(not(test))]
    {
        if let Some(dir) = user_dir("XDG_DOWNLOAD_DIR") {
            let _ = fs::create_dir_all(&dir);
            return dir;
        }
        for name in ["Descargas", "Downloads"] {
            let candidate = home().join(name);
            if candidate.is_dir() {
                return candidate;
            }
        }
        let fallback = home().join("Descargas");
        let _ = fs::create_dir_all(&fallback);
        fallback
    }
}

/// Per-user configuration directory (`$XDG_CONFIG_HOME/playit`).
pub(crate) fn config_dir() -> PathBuf {
    #[cfg(test)]
    {
        let dir = test_root().join("config");
        let _ = fs::create_dir_all(&dir);
        return dir;
    }
    #[cfg(not(test))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".config"));
        let dir = base.join("playit");
        let _ = fs::create_dir_all(&dir);
        dir
    }
}

/// Per-user data directory (`$XDG_DATA_HOME/playit`).
pub(crate) fn data_dir() -> PathBuf {
    #[cfg(test)]
    {
        let dir = test_root().join("data");
        let _ = fs::create_dir_all(&dir);
        return dir;
    }
    #[cfg(not(test))]
    {
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join(".local").join("share"));
        let dir = base.join("playit");
        let _ = fs::create_dir_all(&dir);
        dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xdg_user_dirs() {
        let home = Path::new("/home/ana");
        let cfg = "# comentario\nXDG_DOWNLOAD_DIR=\"$HOME/Descargas\"\nXDG_VIDEOS_DIR=\"$HOME/Vídeos\"\n";
        assert_eq!(
            parse_user_dir(cfg, "XDG_DOWNLOAD_DIR", home),
            Some(home.join("Descargas"))
        );
        assert_eq!(
            parse_user_dir(cfg, "XDG_VIDEOS_DIR", home),
            Some(home.join("Vídeos"))
        );
        assert_eq!(
            parse_user_dir("XDG_DOWNLOAD_DIR=\"/data/dl\"\n", "XDG_DOWNLOAD_DIR", home),
            Some(PathBuf::from("/data/dl"))
        );
        assert_eq!(
            parse_user_dir("XDG_DOWNLOAD_DIR=\"$HOME\"\n", "XDG_DOWNLOAD_DIR", home),
            Some(home.to_path_buf())
        );
        assert_eq!(
            parse_user_dir("XDG_VIDEOS_DIR=\"$HOME/Vídeos\"\n", "XDG_DOWNLOAD_DIR", home),
            None
        );
        assert_eq!(
            parse_user_dir("XDG_DOWNLOAD_DIR=\"relative/path\"\n", "XDG_DOWNLOAD_DIR", home),
            None
        );
    }
}
