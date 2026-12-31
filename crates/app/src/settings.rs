//! The last folders and options used.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub local: String,
    pub phone_folder: String,
    /// The storage to sync to. `None` is the phone's own.
    pub phone_storage: Option<String>,
    pub trust_size: bool,
    pub skip: String,
    /// Where downloads go.
    pub download_to: String,
    // Deleting is deliberately not remembered: it has to be chosen each time.
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            local: String::new(),
            phone_folder: "Music".into(),
            phone_storage: None,
            trust_size: false,
            skip: String::new(),
            download_to: String::new(),
        }
    }
}

fn path() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(folder) => PathBuf::from(folder),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".config"),
    };
    Some(base.join("quayload/settings.json"))
}

impl Settings {
    /// Missing or unreadable settings give the defaults.
    pub fn load() -> Self {
        let json = path().and_then(|path| std::fs::read(path).ok());
        json.and_then(|json| serde_json::from_slice(&json).ok())
            .unwrap_or_default()
    }

    /// Change some of the saved settings and keep the rest.
    pub fn update(change: impl FnOnce(&mut Self)) -> anyhow::Result<()> {
        let mut settings = Self::load();
        change(&mut settings);
        settings.save()
    }

    fn save(&self) -> anyhow::Result<()> {
        let Some(path) = path() else { return Ok(()) };
        std::fs::create_dir_all(path.parent().expect("the path has a folder"))?;
        std::fs::write(path, serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
}
