//! Local media always stays inside the configured library. Never interpret
//! an ID from the journal or a remote playlist as a filesystem path.
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

fn directory() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("MTUI_MUSIC_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    Ok(std::env::home_dir()
        .context("Missing home directory")?
        .join("Music")
        .join("MTUI"))
}

fn files(root: &Path) -> Result<impl Iterator<Item = (String, PathBuf)>> {
    std::fs::create_dir_all(root)?;
    Ok(std::fs::read_dir(root)?.filter_map(|entry| {
        let entry = entry.ok()?;
        if !entry.file_type().ok()?.is_file() {
            return None;
        }
        let path = entry.path();
        if !matches!(
            path.extension()?.to_str()?.to_ascii_lowercase().as_str(),
            "mp3" | "flac" | "wav" | "m4a"
        ) {
            return None;
        }
        let id = format!(
            "local:{:x}",
            Sha256::digest(entry.file_name().as_encoded_bytes())
        );
        Some((id, path))
    }))
}

pub(crate) fn open(id: &str) -> Result<std::fs::File> {
    let (_, path) = files(&directory()?)?
        .find(|(key, _)| key == id)
        .context("Local song moved or deleted")?;
    Ok(std::fs::File::open(path)?)
}
