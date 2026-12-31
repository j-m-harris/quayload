//! Remembers which files are known to match, for phone files whose dates can't be corrected.

use crate::plan::Known;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One phone's record, by sync folder pair.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct State {
    pairs: BTreeMap<String, Known>,
}

/// Names a folder pair. `storage` is only given for a storage other than the phone's own.
pub(crate) fn pair_on(local: &Path, phone: &str, storage: Option<&str>) -> String {
    let pair = pair(local, phone);
    match storage {
        Some(storage) => format!("{pair} on {}", storage.to_lowercase()),
        None => pair,
    }
}

pub(crate) fn pair(local: &Path, phone: &str) -> String {
    format!(
        "{} -> {}",
        local.display(),
        phone.trim_matches('/').to_lowercase()
    )
}

/// Where the app keeps what it remembers.
pub(crate) fn folder() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            PathBuf::from(std::env::var_os("HOME").context("HOME isn't set")?).join(".local/state")
        }
    };
    Ok(base.join("quayload"))
}

impl State {
    pub fn path(serial: &str) -> Result<PathBuf> {
        let serial: String = serial
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        Ok(folder()?.join(format!("{serial}.json")))
    }

    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(json) => serde_json::from_slice(&json).with_context(|| path.display().to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| path.display().to_string()),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        std::fs::create_dir_all(path.parent().context("state path has no folder")?)?;
        let temporary = path.with_extension("json.new");
        std::fs::write(&temporary, serde_json::to_vec(self)?)?;
        std::fs::rename(&temporary, path)?;
        Ok(())
    }

    pub fn known(&mut self, local: &Path, phone: &str, storage: Option<&str>) -> &mut Known {
        let pair = pair_on(local, phone, storage);
        self.pairs.entry(pair).or_default()
    }
}
