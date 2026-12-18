//! `$XDG_CONFIG_HOME/user-services/config.json`, normally written by the Home Manager module.

use serde::Deserialize;
use std::{collections::HashMap, env, fs, path::PathBuf};

/// Font directory baked in at build time (the Nix package points it at JetBrains Mono).
const FONT_DIR: Option<&str> = option_env!("USER_SERVICES_FONT_DIR");

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Config {
    /// Card heading.
    pub title: String,
    /// Line under the list, e.g. how to close the overlay.
    pub footer: String,
    /// Full unit names (`foo.service`, `bar.timer`, ...), shown in this order within each state.
    pub units: Vec<String>,
    /// Unit name -> keybinds that start or stop it.
    pub hints: HashMap<String, String>,
    /// Toggleable things that are not systemd units, detected through pidfiles.
    pub extras: Vec<Extra>,
    /// Material You scheme (Caelestia's scheme.json format). Unset: Caelestia's, if present.
    pub scheme: Option<PathBuf>,
    pub fonts: Fonts,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            title: "User services".into(),
            footer: "Click toggles · right-click restarts · Esc closes".into(),
            units: Vec::new(),
            hints: HashMap::new(),
            extras: Vec::new(),
            scheme: None,
            fonts: Fonts::default(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Extra {
    pub name: String,
    /// Name shown while running; `{n}` is replaced by the number of live processes.
    pub running_label: Option<String>,
    /// Pidfile pattern in `$XDG_RUNTIME_DIR`, with at most one `*` (e.g. `gsr-*.pid`).
    pub pidfiles: String,
    /// The process's `/proc/<pid>/comm` (first 15 bytes of its name), so stale pidfiles never count.
    pub comm: String,
    #[serde(default)]
    pub running_hint: String,
    #[serde(default)]
    pub stopped_hint: String,
    /// Command (argv) run on a left click while stopped. Without `start` and `stop` the row is not clickable.
    pub start: Option<Vec<String>>,
    /// Command (argv) run on a left click while running.
    pub stop: Option<Vec<String>>,
    /// Command (argv) run on a right click. Unset: `stop`, then `start`.
    pub restart: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Fonts {
    pub regular: PathBuf,
    pub semibold: PathBuf,
}

impl Default for Fonts {
    fn default() -> Self {
        let dir = PathBuf::from(FONT_DIR.unwrap_or("/usr/share/fonts/truetype/jetbrains-mono"));
        Self {
            regular: dir.join("JetBrainsMono-Regular.ttf"),
            semibold: dir.join("JetBrainsMono-SemiBold.ttf"),
        }
    }
}

fn xdg_dir(var: &str, fallback: &str) -> PathBuf {
    env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(fallback))
}

impl Config {
    pub fn load() -> Result<Self, String> {
        let path = xdg_dir("XDG_CONFIG_HOME", ".config").join("user-services/config.json");
        let mut cfg: Config = match fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        if cfg.scheme.is_none() {
            let caelestia = xdg_dir("XDG_STATE_HOME", ".local/state").join("caelestia/scheme.json");
            cfg.scheme = caelestia.exists().then_some(caelestia);
        }
        Ok(cfg)
    }
}
