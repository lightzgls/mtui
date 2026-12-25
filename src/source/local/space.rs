//! Room on the drive that holds downloads.

use super::Format;
use crate::source::Track;
use std::path::Path;

/// Left free on the drive when judging whether a whole queue fits.
pub(crate) const QUEUE_RESERVE: u64 = 500_000_000;
/// Below this plus the song itself, a download is not started. It covers the
/// working copies of a few songs being converted at once.
const SONG_RESERVE: u64 = 200_000_000;
/// Assumed length when the source gave none.
const TYPICAL_SECONDS: u64 = 210;
/// Cover and tags.
const EXTRAS: u64 = 300_000;

/// The drive is too full to download the next song.
#[derive(Debug)]
pub(crate) struct DiskFull;

impl std::fmt::Display for DiskFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Not enough space on the download drive")
    }
}
impl std::error::Error for DiskFull {}

/// A slightly generous guess at the finished size of a song.
pub(crate) fn expected_bytes(track: &Track, format: Format) -> u64 {
    let per_second = match format {
        // Usually 128 kbps.
        Format::M4a => 17_000,
        Format::Mp3 => 40_000,
        // Close to the 176 of the samples themselves, for a loud song.
        Format::Flac => 140_000,
    };
    track.duration.map_or(TYPICAL_SECONDS, |d| d.as_secs()) * per_second + EXTRAS
}

pub(super) fn ensure_room(root: &Path, track: &Track, format: Format) -> anyhow::Result<()> {
    match free_space(root) {
        Some(free) if free < expected_bytes(track, format) + SONG_RESERVE => Err(DiskFull.into()),
        _ => Ok(()),
    }
}

/// Space the user may still fill on the drive of the download folder, or
/// `None` when the system does not say.
pub(crate) fn download_drive_space() -> Option<u64> {
    free_space(&super::directory().ok()?)
}

fn free_space(folder: &Path) -> Option<u64> {
    // The folder itself is only created by the first download.
    free_at(folder.ancestors().find(|path| path.is_dir())?)
}

#[cfg(windows)]
fn free_at(folder: &Path) -> Option<u64> {
    use windows::{Win32::Storage::FileSystem::GetDiskFreeSpaceExW, core::HSTRING};
    let mut free = 0;
    // SAFETY: the path is a terminated string and `free` outlives the call.
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(folder), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // The field widths differ between systems.
fn free_at(folder: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(folder.as_os_str().as_bytes()).ok()?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `statvfs` fills the struct whenever it returns zero.
    let stats = unsafe {
        if libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) != 0 {
            return None;
        }
        stats.assume_init()
    };
    Some((stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_is_known_before_the_folder_exists() {
        let folder = tempfile::tempdir().unwrap();
        let free = free_space(&folder.path().join("not").join("yet")).unwrap();
        assert!(free > 0);
    }
}
