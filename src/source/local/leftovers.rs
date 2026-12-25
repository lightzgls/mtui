//! Partial downloads left behind by a crash, a power loss or an older version.

use crate::runtime::diagnostics;
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

/// Prefix of the folder a song is prepared in, beside the finished songs.
pub(super) const STAGE_PREFIX: &str = ".mtui-";
/// Length of the random part `tempfile` adds.
const RANDOM_CHARS: usize = 6;
/// The folder may be shared with another computer that is downloading now.
const UNTOUCHED: Duration = Duration::from_secs(60 * 60);

/// Removes what earlier runs left in the download folder. Call it before the
/// first download: a computer waking from sleep could make a running one look
/// abandoned.
pub(crate) fn remove_leftovers() {
    let Ok(root) = super::directory() else {
        return;
    };
    let removed = remove_in(&root, SystemTime::now());
    if removed > 0 {
        diagnostics::info("download", &format!("removed {removed} unfinished downloads"));
    }
}

fn remove_in(root: &Path, now: SystemTime) -> usize {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let random = name.to_str().and_then(|name| name.strip_prefix(STAGE_PREFIX));
            random.is_some_and(|r| r.len() == RANDOM_CHARS && r.bytes().all(|b| b.is_ascii_alphanumeric()))
                // Not true of a link, wherever it leads.
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
                && abandoned(&entry.path(), now)
                && fs::remove_dir_all(entry.path()).is_ok()
        })
        .count()
}

/// Whether a folder holds nothing but our own files, all of them old. Anything
/// unexpected or unreadable keeps it.
fn abandoned(folder: &Path, now: SystemTime) -> bool {
    let old = |file: fs::Metadata| {
        file.modified()
            .ok()
            .and_then(|at| now.duration_since(at).ok())
            .is_some_and(|age| age >= UNTOUCHED)
    };
    let ours = |entry: std::io::Result<fs::DirEntry>| {
        entry.is_ok_and(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            (name.starts_with("audio.") || name.starts_with("tagged."))
                && entry.metadata().is_ok_and(|file| file.is_file() && old(file))
        })
    };
    folder.metadata().is_ok_and(old)
        && fs::read_dir(folder).is_ok_and(|mut entries| entries.all(ours))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(root: &Path, name: &str, files: &[&str]) {
        let path = root.join(name);
        fs::create_dir(&path).unwrap();
        for file in files {
            fs::write(path.join(file), "x").unwrap();
        }
    }

    fn left(root: &Path) -> Vec<String> {
        let mut names: Vec<_> =
            fs::read_dir(root).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    #[test]
    fn only_old_folders_made_by_a_download_are_removed() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        folder(root, ".mtui-aB3dE6", &["audio.m4a", "audio.m4a.part", "tagged.mp3"]);
        folder(root, ".mtui-empty1", &[]);
        folder(root, ".mtui-mixed1", &["audio.m4a", "my notes.txt"]);
        folder(root, ".mtui-backups", &["audio.m4a"]);
        folder(root, ".mtui-a b_c1", &[]);
        folder(root, "Album", &["audio.m4a"]);
        folder(root, ".mtui-nested", &[]);
        fs::create_dir(root.join(".mtui-nested/audio.d")).unwrap();
        fs::write(root.join(".mtui-file12"), "x").unwrap();
        fs::write(root.join("song.m4a"), "x").unwrap();
        let everything = left(root);

        assert_eq!(remove_in(root, SystemTime::now()), 0, "another computer may be using them");
        assert_eq!(left(root), everything);

        assert_eq!(remove_in(root, SystemTime::now() + UNTOUCHED * 2), 2);
        let kept: Vec<_> =
            everything.into_iter().filter(|n| n != ".mtui-aB3dE6" && n != ".mtui-empty1").collect();
        assert_eq!(left(root), kept);
        assert_eq!(remove_in(&root.join("missing"), SystemTime::now()), 0);
    }

    #[test]
    fn folder_names_match_the_ones_downloads_create() {
        let root = tempfile::tempdir().unwrap();
        let stage = tempfile::Builder::new().prefix(STAGE_PREFIX).tempdir_in(root.path()).unwrap();
        fs::write(stage.path().join("audio.m4a"), "x").unwrap();
        assert_eq!(remove_in(root.path(), SystemTime::now() + UNTOUCHED * 2), 1);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_left_alone() {
        let root = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        fs::write(target.path().join("audio.m4a"), "x").unwrap();
        std::os::unix::fs::symlink(target.path(), root.path().join(".mtui-link12")).unwrap();
        assert_eq!(remove_in(root.path(), SystemTime::now() + UNTOUCHED * 2), 0);
        assert!(target.path().join("audio.m4a").exists());
    }
}
