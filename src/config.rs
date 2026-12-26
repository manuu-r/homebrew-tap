use serde::{Deserialize, Serialize};
use std::{env, fs, path::PathBuf};

const CONFIG_FILE: &str = "config.json";
pub const REFRESH_CHOICES: [u64; 4] = [60, 120, 300, 900];

/// User-controlled settings for the usage monitor.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    pub refresh_seconds: u64,
    pub providers: ProviderConfig,
    // Preserve unrecognized settings on disk when editing a preference.
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

/// Disabled providers are hidden from the menu bar and skipped during refresh.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct ProviderConfig {
    #[serde(default = "enabled")]
    pub codex: bool,
    #[serde(default = "enabled")]
    pub claude: bool,
    /// Missing from older settings files, which predate this provider.
    #[serde(default = "enabled")]
    pub cursor: bool,
}

fn enabled() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            refresh_seconds: 120,
            providers: ProviderConfig::default(),
            extra: serde_json::Map::new(),
        }
    }
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            codex: true,
            claude: true,
            cursor: true,
        }
    }
}

pub fn path() -> Result<PathBuf, String> {
    let home = env::var_os("HOME").ok_or("could not determine the home directory")?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("Gauge")
        .join(CONFIG_FILE))
}

/// Load settings, creating a readable default file the first time Gauge runs.
pub fn load_or_create() -> Result<Config, String> {
    let path = path()?;
    match fs::read_to_string(&path) {
        Ok(contents) => {
            let config: Config = serde_json::from_str(&contents)
                .map_err(|error| format!("invalid settings at {}: {error}", path.display()))?;
            Ok(config)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let config = Config::default();
            save(&config)?;
            Ok(config)
        }
        Err(error) => Err(format!(
            "could not read settings at {}: {error}",
            path.display()
        )),
    }
}

pub fn save(config: &Config) -> Result<(), String> {
    let path = path()?;
    let directory = path
        .parent()
        .ok_or("settings path has no containing directory")?;
    fs::create_dir_all(directory)
        .map_err(|error| format!("could not create settings directory: {error}"))?;
    let body = serde_json::to_string_pretty(config)
        .map_err(|error| format!("could not encode settings: {error}"))?;
    fs::write(&path, format!("{body}\n"))
        .map_err(|error| format!("could not write settings at {}: {error}", path.display()))
}

/// Apply one edit and persist it. Every settings control funnels through this,
/// so a toggle can never write a partially updated file.
pub fn update(edit: impl FnOnce(&mut Config)) -> Result<Config, String> {
    let mut config = load_or_create()?;
    edit(&mut config);
    config.refresh_seconds = config.refresh_seconds.clamp(30, 3_600);
    save(&config)?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn new_settings_only_contain_usage_preferences() {
        assert_eq!(
            serde_json::to_value(Config::default()).unwrap(),
            json!({
                "refresh_seconds": 120,
                "providers": {"codex": true, "claude": true, "cursor": true}
            })
        );
    }

    #[test]
    fn updating_preferences_preserves_legacy_settings_verbatim_as_json() {
        let original = json!({
            "legacy": {"enabled": false, "labels": ["work", "home"]},
            "items": [
                {"title": "One", "note": null},
                {"title": "Two"}
            ]
        });
        let mut config: Config = serde_json::from_value(original.clone()).unwrap();
        config.providers.cursor = false;
        let saved = serde_json::to_value(config).unwrap();

        assert_eq!(saved["providers"]["cursor"], false);
        assert_eq!(saved["legacy"], original["legacy"]);
        assert_eq!(saved["items"], original["items"]);
    }
}
