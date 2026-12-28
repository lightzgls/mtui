//! Artwork state and sizing.

use crate::source::worker::Request;

use super::App;

/// How much of the window the cover is allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CoverSize {
    /// A pane beside the results.
    #[default]
    Side,
    /// The whole main area, results hidden. The largest picture the window can
    /// hold -- past this, resolution is bounded by the terminal itself.
    Full,
}

impl CoverSize {
    pub(super) fn toggled(self) -> Self {
        match self {
            Self::Side => Self::Full,
            Self::Full => Self::Side,
        }
    }
}

/// How a landing-page card is drawn.
///
/// Four shapes rather than one because a terminal is not one size. A cell is
/// twice as tall as it is wide, so a square picture `n` columns across costs
/// `n / 2` rows -- which means a card with its sleeve above the title, the way
/// every music app draws one, is a dozen rows tall before a word is written.
/// That is the best-looking card and it does not fit on a short window, so it
/// is what a tall window gets and not what every window is forced into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CardShape {
    /// Title and subtitle only, no picture. The narrowest and shortest card,
    /// and the one every terminal can draw.
    Text,
    /// A small square sleeve to the left of the text. Costs one row over
    /// [`Self::Text`] and is what most windows end up showing.
    Tile,
    /// The sleeve across the top of the card with the text beneath it, as a
    /// music app draws it. Wants a tall window -- the renderer only chooses it
    /// on its own when two shelves of them fit.
    Poster,
    /// [`Self::Poster`] with room to breathe: half again the sleeve, and few
    /// enough across a row that the page reads as a shelf of records rather
    /// than a grid of thumbnails.
    ///
    /// Chosen for the lead shelf whenever one complete gallery card fits.
    Gallery,
}

impl CardShape {
    /// Largest first, which is the order the renderer tries them in.
    pub const ALL: [Self; 4] = [Self::Gallery, Self::Poster, Self::Tile, Self::Text];
}

impl App {

    pub fn collection_art_key(&self) -> Option<&str> {
        self.browsing_endpoint.as_ref().map(|endpoint| endpoint.browse_id.as_str())
    }


    pub(super) fn toggle_cover_size(&mut self) {
        self.cover_size = self.cover_size.toggled();
    }


    /// Asks for the artwork of the cards the renderer has just drawn.
    ///
    /// Driven from the render pass rather than from the feed arriving, because
    /// "which cards are on screen" is a fact about the window and the scroll
    /// position, and both are things only the renderer knows. The cache filters
    /// out everything already held or already asked for, so this is a no-op on
    /// all but the first frame after the view moves.
    pub fn want_art(&mut self, cards: Vec<(String, Option<String>)>) {
        self.source.visible_art(cards.iter().filter(|(_,url)|url.is_some()).map(|(key,_)|key.clone()));
        let mut urls: std::collections::HashMap<_, _> = cards.iter()
            .filter_map(|(key, url)| Some((key.clone(), url.clone()?))).collect();
        let requests = self.art.want_visible(cards.iter()
            .filter(|(_, url)| url.is_some()).map(|(key, _)| key.as_str()));
        for key in requests {
            if let Some(url) = urls.remove(&key) {
                let _ = self.source.send(Request::Art { key, url });
            }
        }
    }


    /// Queues a cover fetch for `id` and drops whatever cover is on screen.
    ///
    /// Always sent *after* the resolve it accompanies: the worker is serial, so
    /// the reverse order would put a picture ahead of the audio the user asked
    /// for. A send failure needs no message -- the resolve just ahead of it will
    /// have reported the same dead worker.
    pub(super) fn request_cover(&mut self, id: String, artwork_url: Option<String>) {
        self.cover_id = Some(id.clone());
        let request = self.source.send(Request::Cover { id, artwork_url });
        #[cfg(windows)]
        if request.is_err() && let Some(now) = self.now.as_mut() {
            now.media_artwork_deadline = None;
        }
        #[cfg(not(windows))]
        let _ = request;
    }
}
