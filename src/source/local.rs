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

mod storage;
pub(crate) use storage::*;
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    #[ignore = "Plays local fixture files at zero volume using an audio device"]
    fn offline_fixture_playback() {
        use crate::player::{Command, Player, PlayerEvent};
        assert!(std::env::var_os("MTUI_MUSIC_DIR").is_some());
        let library = scan().unwrap();
        let rows = library.rows;
        assert!(!rows.is_empty());
        let player = Player::spawn(0.0, None).unwrap();
        for song in rows {
            let start = Instant::now();
            player
                .send(Command::Play {
                    url: library
                        .saved
                        .get(&song.id)
                        .map_or_else(|| song.id.clone(), |e| e.key.clone()),
                    title: song.title.clone(),
                    id: song.id.clone(),
                    format: mtui_resolver::AudioFormat { itag: None },
                })
                .unwrap();
            let mut duration = None;
            let damaged =
                song.title == "truncated-test" && std::env::var_os("MTUI_TEST_TRUNCATED").is_some();
            loop {
                if let Some(ev) = player.poll_event() {
                    match ev {
                        PlayerEvent::LocalDuration {
                            id,
                            duration: total,
                        } if id == song.id => duration = Some(total),
                        PlayerEvent::NeedsUrl { .. } => panic!("local file requested network"),
                        _ => {}
                    }
                }
                let snap = player.snapshot();
                if damaged && snap.error.is_some() {
                    println!("corrupt fixture rejected locally");
                    break;
                }
                assert!(snap.error.is_none(), "{:?}", snap.error);
                if !damaged
                    && duration.is_some()
                    && snap.title == song.title
                    && snap.position >= Duration::from_millis(200)
                {
                    println!("played {} {:?}", song.title, duration);
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "timeout {:?}",
                    snap.position
                );
                std::thread::sleep(Duration::from_millis(15));
            }
            player.send(Command::Stop).unwrap();
        }
    }
}
