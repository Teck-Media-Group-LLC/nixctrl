use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GenerationMetadata {
    pub pinned: HashSet<String>,
    pub notes: HashMap<String, String>,
}

pub fn metadata_file_path() -> PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
            PathBuf::from(home).join(".config")
        });
    base.join("nixctrl").join("metadata.json")
}

pub fn load_metadata() -> GenerationMetadata {
    let path = metadata_file_path();
    if path.exists() {
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(m) = serde_json::from_str::<GenerationMetadata>(&raw) {
                return m;
            }
        }
    }
    GenerationMetadata::default()
}

pub fn save_metadata(meta: &GenerationMetadata) -> anyhow::Result<()> {
    let path = metadata_file_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(meta)?;
    fs::write(&path, json)?;
    Ok(())
}
