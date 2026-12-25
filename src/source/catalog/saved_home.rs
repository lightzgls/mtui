//! The last Home feed, kept so the next launch has something to show while the
//! session is renewed and a fresh feed loads.
//!
//! A personalized feed is private. It is bound to the account it was fetched
//! for, saved like the other private files, and deleted on logout.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Context, Result};

use crate::runtime::config::{self, Cookies};
use crate::source::catalog::home::Shelf;

const FILE: &str = "home.json";
/// Orders a save against a logout, so a late one cannot bring the file back.
static ACCESS: Mutex<()> = Mutex::new(());

#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    /// `None` for the public feed shown without an account.
    account: Option<String>,
    shelves: Vec<Shelf>,
}

fn path() -> Result<PathBuf> {
    Ok(config::dir()?.join(FILE))
}

/// The feed saved for the account in use now, if there is one.
pub(crate) fn load() -> Option<Vec<Shelf>> {
    let account = Cookies::available().ok()?.map(|cookies| cookies.account_key());
    load_from(&path().ok()?, account.as_deref())
}

fn load_from(path: &Path, account: Option<&str>) -> Option<Vec<Shelf>> {
    // Infallible by design: an unreadable copy only costs the usual wait.
    let saved: Saved = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (saved.account.as_deref() == account && !saved.shelves.is_empty()).then_some(saved.shelves)
}

/// Saves a complete feed unless `current` says its session has been replaced.
pub(crate) fn save(shelves: Vec<Shelf>, account: Option<String>, current: impl Fn() -> bool) -> Result<()> {
    let path = path()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    }
    save_to(&path, shelves, account, current)
}

fn save_to(path: &Path, shelves: Vec<Shelf>, account: Option<String>, current: impl Fn() -> bool) -> Result<()> {
    let body = serde_json::to_vec(&Saved { account, shelves }).context("could not encode Home")?;
    let _access = ACCESS.lock().unwrap_or_else(PoisonError::into_inner);
    if !current() {
        return Ok(());
    }
    config::write_atomic(path, &body)
}

/// Deletes the saved feed. The session must already be invalidated.
pub(crate) fn forget() -> Result<()> {
    let path = path()?;
    let _access = ACCESS.lock().unwrap_or_else(PoisonError::into_inner);
    match std::fs::remove_file(&path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("could not remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::BrowseEndpoint;
    use crate::source::catalog::home::{Card, Target};

    fn feed() -> Vec<Shelf> {
        let card = |title: &str, target| Card {
            title: title.into(), subtitle: "Song • Artist".into(), art: Some("https://example.com/a".into()),
            duration: Some(std::time::Duration::from_millis(61_500)), artist_ref: None,
            additional_artists: Vec::new(), target,
        };
        let endpoint = BrowseEndpoint { browse_id: "VLabc".into(), params: Some("p".into()) };
        vec![Shelf { title: "Listen again".into(), cards: vec![
            card("Song", Target::Play { video_id: "abcdefghijk".into() }),
            card("Mix", Target::Open { endpoint }),
        ] }]
    }

    #[test]
    fn a_feed_returns_only_for_the_account_it_was_fetched_for() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(FILE);
        assert!(load_from(&path, None).is_none());

        save_to(&path, feed(), Some("one".into()), || true).unwrap();
        let shelves = load_from(&path, Some("one")).unwrap();
        assert_eq!(format!("{shelves:?}"), format!("{:?}", feed()));
        assert!(load_from(&path, Some("two")).is_none());
        assert!(load_from(&path, None).is_none(), "a signed-out Home must not show private shelves");

        save_to(&path, feed(), None, || true).unwrap();
        assert!(load_from(&path, None).is_some());
        assert!(load_from(&path, Some("one")).is_none());

        std::fs::write(&path, b"{\"account\":null,\"shelves\":[{}]}").unwrap();
        assert!(load_from(&path, None).is_none());
    }

    #[test]
    fn a_feed_that_finishes_after_logout_is_not_saved() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(FILE);
        save_to(&path, feed(), Some("one".into()), || false).unwrap();
        assert!(!path.exists());
    }
}
