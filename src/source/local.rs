//! Local media always stays inside the configured library. Never interpret
//! an ID from the journal or a remote playlist as a filesystem path.
#[cfg(test)]
use super::youtube::YouTube;
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

fn directory() -> Result<PathBuf> {
    if let Some(dir) = directory_override() {
        return Ok(dir);
    }
    if let Some(dir) = crate::runtime::config::Settings::load().download_dir.filter(|p| p.is_absolute()) {
        return Ok(dir);
    }
    default_directory()
}

pub(crate) fn directory_override() -> Option<PathBuf> {
    std::env::var_os("MTUI_MUSIC_DIR").filter(|v| !v.is_empty()).map(PathBuf::from)
}

pub(crate) fn default_directory() -> Result<PathBuf> {
    #[cfg(target_os = "linux")]
    if let Some(music) = std::env::var_os("XDG_MUSIC_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(dirs::audio_dir)
    {
        return Ok(music.join("MTUI"));
    }
    Ok(std::env::home_dir()
        .context("Missing home directory")?
        .join("Music")
        .join("MTUI"))
}

pub(crate) fn validate_directory(input: &str) -> Result<Option<PathBuf>> {
    let input = input.trim();
    let custom = if input.is_empty() {
        None
    } else {
        let path = Path::new(input);
        let path = if let Ok(rest) = path.strip_prefix("~") {
            std::env::home_dir().context("Missing home directory")?.join(rest)
        } else {
            path.to_owned()
        };
        anyhow::ensure!(path.is_absolute(), "Enter an absolute path or a path starting with ~/.");
        Some(path)
    };
    let dir = match &custom {
        Some(path) => path.clone(),
        None => default_directory()?,
    };
    std::fs::create_dir_all(&dir).context("Could not create the folder")?;
    std::fs::read_dir(&dir).context("Could not read the folder")?;
    tempfile::tempfile_in(&dir).context("Could not write to the folder")?;
    Ok(custom)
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

mod leftovers;
mod space;
mod storage;
pub(crate) use leftovers::remove_leftovers;
pub(crate) use space::*;
pub(crate) use storage::*;
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn fixture_track(id: &str) -> crate::source::Track {
        crate::source::Track {
            id: id.into(),
            title: String::new(),
            uploader: String::new(),
            album: None,
            duration: None,
            artist_ref: None,
            additional_artists: vec![],
        }
    }

    #[test]
    fn rejects_paths_and_non_video_ids_before_starting_a_helper() {
        for id in ["../track.mp3", "local:foo", "a/bcdefghij", ""] {
            assert!(download(&YouTube::default(), fixture_track(id), Format::M4a, &Progress::default()).is_err());
        }
    }

    #[test]
    #[ignore = "Downloads Big Buck Bunny audio into an explicit fixture folder"]
    fn offline_fixture_download() {
        assert!(std::env::var_os("MTUI_MUSIC_DIR").is_some());
        let yt = YouTube::new(std::env::var("MTUI_YT_DLP").unwrap())
            .with_js_runtime(std::env::var("MTUI_JS_RUNTIME").ok());
        println!(
            "{}",
            download(&yt, fixture_track("aqz-KE-bpKQ"), Format::M4a, &Progress::default()).unwrap()
        );
        assert_eq!(
            download(&yt, fixture_track("aqz-KE-bpKQ"), Format::M4a, &Progress::default()).unwrap(),
            "Already downloaded"
        );
    }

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
