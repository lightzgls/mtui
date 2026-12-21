//! Artwork for the landing page: the sleeves behind the cards, held only for
//! as long as they are worth holding.
//!
//! The cover pane keeps exactly one picture, because exactly one track plays.
//! A grid is the other shape of problem: a feed is twelve shelves of up to
//! twenty-four cards, a screen shows a dozen of them, and the user scrolls
//! through the rest. Fetching all three hundred would be absurd, and fetching
//! only what is on screen and forgetting it would re-fetch the same tile every
//! time the cursor moved back a row.
//!
//! So this is a cache, and being a cache it has to be bounded -- in entries,
//! and more importantly in how big an entry can get. Both bounds are set for
//! the same reason the rest of this program is the size it is: see [`EDGE`] and
//! [`CAPACITY`] for the entry bound. The decoded pixels stay within eight
//! megabytes, with smaller thumbnails on pages that show many covers.
//!
//! Nothing here fetches. The cache records what is wanted, the worker's art
//! thread answers, and [`ArtCache::store`] puts the answer away -- so a slow or
//! unreachable CDN can never do worse than leave the cards without pictures.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::source::cover::Cover;

/// Longest edge an entry is kept at, in image pixels.
///
/// Half-block rendering needs very little source detail, but Kitty paints the
/// cached bitmap directly and commonly gives a gallery sleeve 150--250 physical
/// pixels. Keeping 256 pixels avoids permanently throwing that detail away at
/// decode time, without retaining the much larger player-cover source.
pub const EDGE: u32 = 256;
pub const CELL_EDGE: u32 = 64;

/// Entries kept before the least recently wanted is dropped.
///
/// Enough for a large visible grid and some recently visited cards. Resolution
/// adapts to the working set so retaining more entries does not exceed 8 MiB.
pub(crate) const CAPACITY: usize = 128;
const PIXEL_BUDGET: usize = 8 * 1024 * 1024;

const _: () = {
    assert!(EDGE >= 192);
    assert!(144 * 144 * 3 * CAPACITY <= PIXEL_BUDGET);
};

pub struct ArtCache {
    pub(crate) downloaded: HashSet<String>,
    edge: u32,
    art: HashMap<String, Cover>,
    /// Every key that has been asked for, whether or not a picture came back.
    ///
    /// Separate from `art` because the two answer different questions. `art`
    /// says what can be drawn; this says what need not be requested -- and the
    /// difference between them is precisely the cards whose artwork 404'd or
    /// would not decode. Without it, those cards would be re-requested on every
    /// frame they stayed on screen.
    asked: HashSet<String>,
    /// Keys in the order they were last wanted, oldest first. A `VecDeque`
    /// rather than a timestamp per entry: the list is sixty-odd long, so
    /// finding and moving a key is cheaper than it looks and needs no clock.
    recent: VecDeque<String>,
    visible: HashSet<String>,
}

impl Default for ArtCache {
    fn default() -> Self {
        Self {
            downloaded: HashSet::new(),
            edge: EDGE, art: HashMap::new(), asked: HashSet::new(),
            recent: VecDeque::new(), visible: HashSet::new(),
        }
    }
}

impl ArtCache {
    pub fn edge(&self) -> u32 { self.edge }

    /// Keep small previews during upgrades; visible cards will request fresh
    /// pixels. Downgrades release large RGB buffers immediately, without HTTP.
    pub fn set_edge(&mut self, edge: u32) {
        if edge == self.edge { return; }
        if edge > self.edge { self.asked.clear(); }
        self.edge = edge;
        self.evict();
    }

    /// Reserve the whole visible set before touching individual entries. Doing
    /// this one card at a time makes a page larger than the old cache capacity
    /// evict itself on every frame, including pictures still on screen.
    pub fn want_visible<'a>(&mut self, keys: impl Iterator<Item = &'a str>) -> Vec<String> {
        let keys: Vec<String> = keys.map(str::to_owned).collect();
        self.visible = keys.iter().take(CAPACITY).cloned().collect();
        // Unfinished off-screen requests can be dropped by the worker. Returning
        // to their page must request them again rather than strand blank tiles.
        self.asked.retain(|key| self.visible.contains(key) || self.art.contains_key(key));
        let mut requests = Vec::new();
        for key in keys {
            if !self.visible.contains(&key) { continue; }
            self.touch(&key);
            if self.asked.insert(key.clone()) { requests.push(key); }
        }
        self.evict();
        requests
    }

    /// The picture for a card, if one has arrived.
    pub fn get(&self, key: &str) -> Option<&Cover> {
        self.art.get(key)
    }

    /// Notes that a card is on screen, and says whether its artwork has to be
    /// asked for.
    ///
    /// Marks it wanted when it answers `true`, so a card drawn on every frame
    /// for the second it takes the CDN to answer produces one request rather
    /// than a hundred.
    #[cfg(test)]
    pub fn want(&mut self, key: &str) -> bool {
        self.touch(key);
        let newly_asked = self.asked.insert(key.to_string());
        // Bound requests immediately, not only when their answers arrive. A
        // user can scroll through several screens before the first CDN request
        // completes, and that burst must not make `recent` or `asked` grow
        // beyond the same limit as the decoded pictures.
        self.evict();
        newly_asked
    }

    /// Files an answer from the art thread. `None` means there was no usable
    /// picture, which needs nothing stored: [`Self::asked`] already records
    /// that the question was put.
    pub fn store(&mut self, key: String, art: Option<Cover>) {
        // The request may have fallen out of the LRU while the CDN was still
        // answering. Keeping that late picture would put it in `art` without a
        // matching `recent` entry, where no future eviction could find it.
        if !self.asked.contains(&key) {
            return;
        }
        if let Some(cover) = art {
            self.art.insert(key.clone(), cover);
        }
        self.evict();
    }

    /// Moves `key` to the newest end of the recency list.
    fn touch(&mut self, key: &str) {
        if let Some(at) = self.recent.iter().position(|held| held == key) {
            let held = self.recent.remove(at).expect("position() found it");
            self.recent.push_back(held);
        } else {
            self.recent.push_back(key.to_string());
        }
    }

    /// Drops the least recently wanted entries until the cache is back inside
    /// [`CAPACITY`].
    ///
    /// A key still waiting on the art thread is dropped here like any other,
    /// and [`Self::store`] discards its late answer. The next call to
    /// [`Self::want_visible`] asks for it again. That is the right
    /// trade: the alternative is a pinned entry per outstanding request, which
    /// is an unbounded set held open by whatever is slowest to answer.
    fn evict(&mut self) {
        while self.recent.len() > CAPACITY {
            let Some(index) = self.recent.iter().position(|key| !self.visible.contains(key)) else {
                return;
            };
            let oldest = self.recent.remove(index).expect("entry found");
            self.art.remove(&oldest);
            self.asked.remove(&oldest);
        }
        // Large windows keep every visible cover, at a smaller thumbnail size,
        // rather than cycling them in and out of memory. The pixel budget stays
        // fixed regardless of the number of requests or decoded pictures.
        let edge = ((PIXEL_BUDGET / (3 * self.recent.len().max(1))) as f64).sqrt() as u32;
        for cover in self.art.values_mut() { cover.shrink(edge.min(self.edge)); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_resolution_shrinks_cached_and_late_art_then_reloads_visible_cards() {
        let mut cache = ArtCache::default();
        cache.want_visible(["a", "b"].into_iter());
        cache.store("a".into(), Some(Cover::solid(EDGE, EDGE)));
        cache.set_edge(CELL_EDGE);
        assert_eq!(cache.get("a").unwrap().width, CELL_EDGE);
        cache.store("b".into(), Some(Cover::solid(EDGE, EDGE)));
        assert_eq!(cache.get("b").unwrap().width, CELL_EDGE);
        assert!(cache.want_visible(["a", "b"].into_iter()).is_empty());

        cache.set_edge(EDGE);
        assert_eq!(cache.get("a").unwrap().width, CELL_EDGE, "keep previews during the fetch");
        assert_eq!(cache.want_visible(["a"].into_iter()), ["a"]);
        assert!(cache.want_visible(["a"].into_iter()).is_empty());
        cache.store("a".into(), Some(Cover::solid(EDGE, EDGE)));
        assert_eq!(cache.get("a").unwrap().width, EDGE);
        assert_eq!(cache.want_visible(["b"].into_iter()), ["b"], "hidden cards upgrade when revisited");
    }

    #[test]
    fn returning_to_a_page_requeues_unfinished_art_without_refetching_loaded_covers() {
        let mut cache = ArtCache::default();
        assert_eq!(cache.want_visible(["a"].into_iter()), ["a"]);
        cache.want_visible(["b"].into_iter());
        assert_eq!(cache.want_visible(["a"].into_iter()), ["a"]);
        cache.store("a".into(), Some(Cover::solid(2, 2)));
        cache.want_visible(["b"].into_iter());
        assert!(cache.want_visible(["a"].into_iter()).is_empty());
        assert!(cache.get("a").is_some());
    }

    fn cover() -> Cover {
        Cover::solid(8, 8)
    }

    #[test]
    fn a_large_visible_page_keeps_its_covers_and_does_not_refetch() {
        let mut cache = ArtCache::default();
        let keys: Vec<String> = (0..80).map(|i| i.to_string()).collect();
        assert_eq!(cache.want_visible(keys.iter().map(String::as_str)).len(), 80);
        for key in &keys { cache.store(key.clone(), Some(Cover::solid(EDGE, EDGE))); }
        for _ in 0..20 {
            assert!(cache.want_visible(keys.iter().map(String::as_str)).is_empty());
            assert!(keys.iter().all(|key| cache.get(key).is_some()));
        }
        let bytes: usize = cache.art.values().map(|cover| (cover.width * cover.height * 3) as usize).sum();
        assert!(bytes <= PIXEL_BUDGET);
        let next: Vec<String> = (80..160).map(|i| i.to_string()).collect();
        assert_eq!(cache.want_visible(next.iter().map(String::as_str)).len(), 80);
        assert!(next.iter().all(|key| cache.asked.contains(key)));
        assert!(cache.art.len() <= CAPACITY);
    }

    #[test]
    fn an_oversized_visible_set_stays_stable_and_bounded() {
        let mut cache = ArtCache::default();
        let keys: Vec<String> = (0..CAPACITY + 20).map(|i| i.to_string()).collect();
        assert_eq!(cache.want_visible(keys.iter().map(String::as_str)).len(), CAPACITY);
        assert!(cache.want_visible(keys.iter().map(String::as_str)).is_empty());
        assert_eq!(cache.asked.len(), CAPACITY);
    }

    #[test]
    fn a_card_is_asked_for_once() {
        let mut cache = ArtCache::default();
        assert!(cache.want("a"), "the first frame has to ask");
        assert!(!cache.want("a"), "and no frame after it may ask again");
    }

    #[test]
    fn a_stored_picture_comes_back() {
        let mut cache = ArtCache::default();
        cache.want("a");
        cache.store("a".to_string(), Some(cover()));
        assert!(cache.get("a").is_some());
        assert!(!cache.want("a"));
    }

    #[test]
    fn art_that_never_arrives_is_not_asked_for_again() {
        // The point of remembering a failure: a 404 must not become a request
        // per frame for as long as the card is on screen.
        let mut cache = ArtCache::default();
        cache.want("a");
        cache.store("a".to_string(), None);
        assert!(cache.get("a").is_none());
        assert!(
            !cache.want("a"),
            "a known-missing picture is not re-requested"
        );
    }

    #[test]
    fn the_cache_stays_inside_its_capacity() {
        let mut cache = ArtCache::default();
        for i in 0..CAPACITY * 2 {
            let key = i.to_string();
            cache.want(&key);
            cache.store(key, Some(cover()));
        }
        assert!(cache.art.len() <= CAPACITY, "held {}", cache.art.len());
        assert!(cache.asked.len() <= CAPACITY);
        assert_eq!(cache.recent.len(), CAPACITY);
    }

    #[test]
    fn unanswered_requests_are_bounded_too() {
        let mut cache = ArtCache::default();
        for i in 0..CAPACITY * 2 {
            cache.want(&i.to_string());
        }

        assert_eq!(cache.asked.len(), CAPACITY);
        assert_eq!(cache.recent.len(), CAPACITY);
    }

    #[test]
    fn a_late_answer_cannot_escape_the_lru() {
        let mut cache = ArtCache::default();
        for i in 0..CAPACITY {
            cache.want(&i.to_string());
        }

        cache.want("fresh");
        assert!(!cache.asked.contains("0"), "the oldest request was evicted");
        cache.store("0".to_string(), Some(cover()));

        assert!(cache.get("0").is_none(), "a stale image was retained");
        assert!(cache.art.len() <= CAPACITY);
        assert!(cache.asked.len() <= CAPACITY);
        assert_eq!(cache.recent.len(), CAPACITY);
    }

    #[test]
    fn the_oldest_unwanted_entry_is_the_one_dropped() {
        let mut cache = ArtCache::default();
        for i in 0..CAPACITY {
            let key = i.to_string();
            cache.want(&key);
            cache.store(key, Some(cover()));
        }
        // Ask for the oldest again, so the second-oldest becomes the victim.
        cache.want("0");
        cache.want("fresh");
        cache.store("fresh".to_string(), Some(cover()));

        assert!(cache.get("0").is_some(), "re-wanting it kept it");
        assert!(cache.get("1").is_none(), "the next oldest went instead");
        assert!(cache.get("fresh").is_some());
    }
}
