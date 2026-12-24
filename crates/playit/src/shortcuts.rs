//! Editable keyboard shortcuts for PlayIt.
//!
//! [`SHORTCUTS`] is the single source of truth: labels, default key strings
//! (GPUI keystroke syntax) and the action each row triggers. Bindings are
//! (re)applied to GPUI with [`apply`], persisted to
//! `$XDG_CONFIG_HOME/playit/shortcuts.json` and displayed with
//! [`pretty_key`].

use std::collections::BTreeMap;

use gpui::{App, KeyBinding, Keystroke, OperatingSystem};

pub(crate) struct ShortcutSpec {
    /// Stable identifier used in the JSON config file.
    pub id: &'static str,
    /// Human-readable action name shown in the shortcuts submenu.
    pub label: &'static str,
    /// Default keystroke in GPUI syntax (e.g. `alt-+`, `shift-f10`).
    pub default_key: &'static str,
}

pub(crate) const SHORTCUTS: [ShortcutSpec; 26] = [
    ShortcutSpec { id: "toggle_play", label: "Reproducir / pausar", default_key: "space" },
    ShortcutSpec { id: "seek_backward", label: "Retroceder 10 s", default_key: "left" },
    ShortcutSpec { id: "seek_forward", label: "Avanzar 10 s", default_key: "right" },
    ShortcutSpec { id: "volume_up", label: "Subir volumen", default_key: "up" },
    ShortcutSpec { id: "volume_down", label: "Bajar volumen", default_key: "down" },
    ShortcutSpec { id: "toggle_mute", label: "Silenciar", default_key: "m" },
    ShortcutSpec { id: "toggle_fullscreen", label: "Pantalla completa", default_key: "f" },
    ShortcutSpec { id: "snapshot", label: "Captura (PNG)", default_key: "s" },
    ShortcutSpec { id: "show_tracks", label: "Todas las pistas", default_key: "t" },
    ShortcutSpec { id: "open_file", label: "Abrir archivo", default_key: "o" },
    ShortcutSpec { id: "open_url", label: "Abrir URL / torrent", default_key: "u" },
    ShortcutSpec { id: "show_aspect", label: "Relación de aspecto", default_key: "a" },
    ShortcutSpec { id: "download_video", label: "Descargar vídeo", default_key: "d" },
    ShortcutSpec { id: "zoom_in", label: "Acercar (zoom +)", default_key: "alt-+" },
    ShortcutSpec { id: "zoom_out", label: "Alejar (zoom −)", default_key: "alt--" },
    ShortcutSpec { id: "frame_back", label: "Frame atrás", default_key: "," },
    ShortcutSpec { id: "frame_forward", label: "Frame adelante", default_key: "." },
    ShortcutSpec { id: "speed_down", label: "Velocidad −", default_key: "[" },
    ShortcutSpec { id: "speed_up", label: "Velocidad +", default_key: "]" },
    ShortcutSpec { id: "reset_speed", label: "Velocidad 1x", default_key: "backspace" },
    ShortcutSpec { id: "toggle_stats", label: "Estadísticas", default_key: "i" },
    ShortcutSpec { id: "show_help", label: "Ayuda", default_key: "?" },
    ShortcutSpec { id: "show_menu", label: "Menú contextual", default_key: "shift-f10" },
    ShortcutSpec { id: "paste", label: "Pegar y abrir", default_key: "ctrl-v" },
    ShortcutSpec { id: "quit", label: "Salir", default_key: "q" },
    ShortcutSpec { id: "close_overlay", label: "Cerrar overlay", default_key: "escape" },
];

/// Index of the entry whose stable id is `id`.
#[cfg(test)]
pub(crate) fn index_of(id: &str) -> Option<usize> {
    SHORTCUTS.iter().position(|s| s.id == id)
}

pub(crate) fn default_keys() -> Vec<String> {
    SHORTCUTS.iter().map(|s| s.default_key.to_string()).collect()
}

fn is_valid_keystroke(key: &str) -> bool {
    !key.is_empty()
        && Keystroke::parse_with_os(key, OperatingSystem::Linux)
            .map(|k| !k.is_modifier_key())
            .unwrap_or(false)
}

fn config_path() -> std::path::PathBuf {
    crate::paths::config_dir().join("shortcuts.json")
}

/// Load the shortcut keys: defaults overridden by any valid saved entry.
pub(crate) fn load_keys() -> Vec<String> {
    let mut keys = default_keys();
    let Ok(text) = std::fs::read_to_string(config_path()) else {
        return keys;
    };
    let Ok(map) = serde_json::from_str::<BTreeMap<String, String>>(&text) else {
        log::warn!("shortcuts.json inválido; usando atajos por defecto");
        return keys;
    };
    for (i, spec) in SHORTCUTS.iter().enumerate() {
        if let Some(key) = map.get(spec.id) {
            if is_valid_keystroke(key) {
                keys[i] = key.clone();
            }
        }
    }
    keys
}

/// Persist the shortcut keys (atomically: tmp file + rename).
pub(crate) fn save_keys(keys: &[String]) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let mut map = BTreeMap::new();
    for (i, spec) in SHORTCUTS.iter().enumerate() {
        if let Some(key) = keys.get(i) {
            map.insert(spec.id, key.as_str());
        }
    }
    let path = config_path();
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(&map)?;
    std::fs::write(&tmp, json).with_context(|| format!("no se pudo escribir {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("no se pudo guardar {}", path.display()))?;
    Ok(())
}

fn binding(index: usize, key: &'static str) -> KeyBinding {
    use crate as c;
    match index {
        0 => KeyBinding::new(key, c::TogglePlay, None),
        1 => KeyBinding::new(key, c::SeekBackward, None),
        2 => KeyBinding::new(key, c::SeekForward, None),
        3 => KeyBinding::new(key, c::VolumeUp, None),
        4 => KeyBinding::new(key, c::VolumeDown, None),
        5 => KeyBinding::new(key, c::ToggleMute, None),
        6 => KeyBinding::new(key, c::ToggleFullscreen, None),
        7 => KeyBinding::new(key, c::Snapshot, None),
        8 => KeyBinding::new(key, c::ShowTracks, None),
        9 => KeyBinding::new(key, c::OpenFile, None),
        10 => KeyBinding::new(key, c::OpenUrl, None),
        11 => KeyBinding::new(key, c::ShowAspect, None),
        12 => KeyBinding::new(key, c::DownloadVideo, None),
        13 => KeyBinding::new(key, c::ZoomIn, None),
        14 => KeyBinding::new(key, c::ZoomOut, None),
        15 => KeyBinding::new(key, c::FrameBack, None),
        16 => KeyBinding::new(key, c::FrameForward, None),
        17 => KeyBinding::new(key, c::SpeedDown, None),
        18 => KeyBinding::new(key, c::SpeedUp, None),
        19 => KeyBinding::new(key, c::ResetSpeed, None),
        20 => KeyBinding::new(key, c::ToggleStats, None),
        21 => KeyBinding::new(key, c::ShowHelp, None),
        22 => KeyBinding::new(key, c::ShowMenu, None),
        23 => KeyBinding::new(key, c::Paste, None),
        24 => KeyBinding::new(key, c::Quit, None),
        _ => KeyBinding::new(key, c::CloseOverlay, None),
    }
}

/// (Re)register the whole global keymap from `keys` (replacing previous
/// bindings). Invalid entries fall back to their defaults.
pub(crate) fn apply(cx: &mut App, keys: &[String]) {
    cx.clear_key_bindings();
    let mut bindings = Vec::with_capacity(SHORTCUTS.len());
    for (i, spec) in SHORTCUTS.iter().enumerate() {
        let key = keys
            .get(i)
            .map(|s| s.as_str())
            .filter(|s| is_valid_keystroke(s))
            .unwrap_or(spec.default_key);
        // KeyBinding::new needs a &'static str; each applied key is leaked
        // (tiny and bounded by the number of rebinds).
        let key: &'static str = Box::leak(key.to_string().into_boxed_str());
        bindings.push(binding(i, key));
    }
    cx.bind_keys(bindings);
}

/// Convert a captured keystroke into GPUI's binding syntax.
pub(crate) fn keystroke_to_string(k: &Keystroke) -> String {
    let mut s = String::new();
    if k.modifiers.function {
        s.push_str("fn-");
    }
    if k.modifiers.control {
        s.push_str("ctrl-");
    }
    if k.modifiers.alt {
        s.push_str("alt-");
    }
    if k.modifiers.platform {
        s.push_str("super-");
    }
    if k.modifiers.shift {
        s.push_str("shift-");
    }
    s.push_str(&k.key);
    s
}

/// Human-friendly rendering of a stored key string (e.g. `alt-+` →
/// `Alt + +`, `ctrl-v` → `Ctrl + V`, `left` → `←`).
pub(crate) fn pretty_key(key: &str) -> String {
    let mut rest = key;
    let mut parts: Vec<String> = Vec::new();
    loop {
        if let Some(r) = rest.strip_prefix("ctrl-") {
            parts.push("Ctrl".into());
            rest = r;
        } else if let Some(r) = rest.strip_prefix("alt-") {
            parts.push("Alt".into());
            rest = r;
        } else if let Some(r) = rest.strip_prefix("shift-") {
            parts.push("Shift".into());
            rest = r;
        } else if let Some(r) = rest.strip_prefix("super-") {
            parts.push("Super".into());
            rest = r;
        } else {
            break;
        }
    }
    let key_label = match rest {
        "space" => "Espacio".to_string(),
        "left" => "←".to_string(),
        "right" => "→".to_string(),
        "up" => "↑".to_string(),
        "down" => "↓".to_string(),
        "backspace" => "Retroceso".to_string(),
        "escape" => "Esc".to_string(),
        "enter" => "Enter".to_string(),
        "tab" => "Tab".to_string(),
        "delete" => "Supr".to_string(),
        other
            if other.len() > 1
                && other.starts_with('f')
                && other[1..].chars().all(|c| c.is_ascii_digit()) =>
        {
            other.to_ascii_uppercase()
        }
        other if other.len() == 1 => other.to_uppercase(),
        other => other.to_string(),
    };
    parts.push(key_label);
    parts.join(" + ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_unique_indexed() {
        let keys = default_keys();
        assert_eq!(keys.len(), SHORTCUTS.len());
        for (spec, key) in SHORTCUTS.iter().zip(&keys) {
            assert!(is_valid_keystroke(key), "{} → {key:?} invalid", spec.id);
        }
        assert_eq!(index_of("zoom_in"), Some(13));
        assert_eq!(index_of("nope"), None);
    }

    #[test]
    fn pretty_formats_shortcuts() {
        assert_eq!(pretty_key("alt-+"), "Alt + +");
        assert_eq!(pretty_key("alt--"), "Alt + -");
        assert_eq!(pretty_key("ctrl-v"), "Ctrl + V");
        assert_eq!(pretty_key("shift-f10"), "Shift + F10");
        assert_eq!(pretty_key("left"), "←");
        assert_eq!(pretty_key("space"), "Espacio");
        assert_eq!(pretty_key(","), ",");
        assert_eq!(pretty_key("?"), "?");
    }

    #[test]
    fn keystroke_roundtrip_strings_parse() {
        for raw in ["alt-+", "alt--", "ctrl-v", "shift-f10", ",", ".", "space"] {
            let k = Keystroke::parse_with_os(raw, OperatingSystem::Linux).unwrap();
            let s = keystroke_to_string(&k);
            assert!(
                Keystroke::parse_with_os(&s, OperatingSystem::Linux).is_ok(),
                "{raw} → {s} does not parse"
            );
        }
    }
}
