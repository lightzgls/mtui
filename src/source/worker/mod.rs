//! Background worker for source operations.
//!
//! A request can block for seconds. Running one on the UI thread would freeze
//! rendering and input for the whole duration, so all of them happen on
//! background workers and results are collected without blocking.
//!
//! The song that plays next is looked up on a thread of its own, so that it can
//! never delay the song someone is waiting for. Covers get one too: a slow
//! thumbnail must not sit in front of the lookup that produces audio.
//!
//! Metadata has its own thread so a resolve cannot delay opening an album or
//! artist. History has another, with durable checkpoints and timed retries;
//! verification of a write must never hold up browsing or audio.
//!
//! The player page has its own worker. Its panels are fetched while music is already
//! playing and nobody is waiting on them, so they must not be able to delay
//! anything that somebody is: a comment section costs two round trips, and
//! sharing the library's queue would put it in front of the playlist the user
//! just asked to open.
//!
//! The landing page's card artwork also has its own worker, for the same reason at
//! a different scale. One cover is one request per track; a screenful of cards
//! is a dozen at once, and a dozen pictures of things the user has not chosen
//! must not be able to queue in front of the picture of the thing they are
//! listening to. It is also the one thread that keeps a connection open between
//! requests -- see [`cover::ArtFetcher`].

mod inbox;

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError, channel, sync_channel};
use std::thread;
use std::time::Instant;

use anyhow::{Context, Result, bail};

use crate::source::catalog::artist::{self, ArtistPage};
use crate::source::cover::{self, Cover};
use crate::source::catalog::home::{self, Shelf};
use crate::source::catalog::saved_home;
use crate::source::http::Http;
use crate::source::youtube::account::Session;
use crate::source::worker::inbox::{Inbox, Kind};
use crate::source::listening::journal::Journal;
use crate::source::{ArtistRef, BrowseEndpoint, StreamUrl};
use crate::source::{lrclib, youtube::watch};
use crate::runtime::config::Cookies;
use mtui_resolver::{Account, ResolveError, ResolveRequest, Resolver};

pub type PageRequestId = u64;

/// The error for an age-restricted song when nobody is signed in.
pub const AGE_NEEDS_ACCOUNT: &str = "this song is only given to a signed-in account";

pub enum Request {
    /// Finds the stream of the song that plays next. Answered with
    /// [`Response::Prepared`], or not at all.
    PrepareNext { id: String },
    /// A prepared stream on its way to the cache.
    Prepared { id: String, stream: StreamUrl },
    ListeningHistory { request_id: PageRequestId },
    Library {
        request_id: u64,
        generation: u64,
        category: crate::source::catalog::library::browse::Category,
        endpoint: BrowseEndpoint,
        token: Option<String>,
        read_account: bool,
    },
    Rating { request_id: u64, video_id: String },
    SetRating { request_id: u64, video_id: String, liked: bool },
    Playlists { request_id: u64, video_id: String },
    SaveToPlaylist { request_id: u64, video_id: String, playlist_id: String },
    ChangePlaylist { request_id: u64, change: crate::source::catalog::library::PlaylistChange },
    Search {
        request_id: PageRequestId,
        query: String,
        limit: usize,
        filter: crate::source::catalog::search::Filter,
    },
    /// `title` is carried through so the UI can label playback without
    /// re-looking-up the track when the response arrives.
    Resolve {
        id: String,
        title: String,
        /// Set when recovering a track whose stream died. The cached URL is
        /// then the one that just failed, so answering from cache would hand
        /// back exactly what is being recovered from.
        bypass_cache: bool,
    },
    /// Music sleeve for a track, with a video-thumbnail fallback.
    Cover {
        id: String,
        artwork_url: Option<String>,
        edge: u32,
    },
    /// Artwork for one card of the landing page.
    ///
    /// A sixth thread rather than the cover one, for the reason that gave the
    /// cover its own: opening the landing page asks for a dozen of these at
    /// once, and a burst of decoration must not be able to sit in front of the
    /// picture of the track that is actually playing.
    ///
    /// `key` is what the answer is filed under and `url` is what to fetch --
    /// two fields because a card's artwork lives at an opaque CDN address that
    /// nothing can be derived from. See [`crate::source::catalog::home::Card::art_key`].
    Art {
        key: String,
        url: String,
        edge: u32,
    },
    /// Home from the best session available. The worker tries the personalized
    /// route first and falls back to the public route sequentially, avoiding a
    /// second response tree and card collection in memory.
    PersonalHome {
        generation: u64,
    },
    /// Establishes a Music session in MTUI's cross-platform sign-in window.
    MusicSignIn,
    /// Retries the durable playback outbox after a Music session is imported.
    RetryReports,
    /// Clears account-bound pending reports on explicit logout.
    ClearReports,
    /// Tracks behind a card that browses rather than plays -- an album, a
    /// playlist or an artist. `title` is carried through to label the list.
    OpenBrowse {
        request_id: PageRequestId,
        endpoint: BrowseEndpoint,
        title: String,
        /// How many rows to load before answering: a reload keeps its place.
        rows: usize,
    },
    /// The next page of the list on screen.
    MoreTracks {
        request_id: PageRequestId,
        token: String,
        title: String,
    },
    /// Opens the mixed Music page for one artist.
    OpenArtist {
        request_id: PageRequestId,
        artist: ArtistRef,
    },
    ArtistSongs {
        request_id: PageRequestId,
        artist: ArtistRef,
        endpoint: BrowseEndpoint,
    },
    /// The queue a track plays inside, asked for the moment it starts. This is
    /// what decides what plays when it ends, so it is the one part of the
    /// player page fetched without being asked for.
    Watch {
        video_id: String,
    },
    /// The next page of the queue, asked for while there is still some left to
    /// play. This is what keeps "Up next" from ever running out.
    ///
    /// Identified by `epoch` rather than by a video id, unlike every other
    /// request here. A queue outlives the track it was fetched for -- advancing
    /// through a radio keeps one queue across many tracks -- so a video id
    /// would discard a page that arrived one track late even though it belongs
    /// to the very queue that asked for it. The epoch changes only when the
    /// queue itself is replaced, which is exactly the case where a page in
    /// flight has become stale.
    MoreQueue {
        epoch: u64,
        token: String,
    },
    /// The next page of a playing playlist, album or podcast, answered with
    /// [`Response::MoreQueue`] as well.
    MoreList {
        epoch: u64,
        token: String,
        title: String,
    },
    /// A fresh station for a queue that has run out of pages, built from the
    /// play journal rather than from anything YouTube handed back.
    ///
    /// Answered with [`Response::MoreQueue`], like the request above: from the
    /// queue's point of view a page of tracks is a page of tracks, and where it
    /// was found is this thread's business. `rotation` steps the seed along so
    /// a second attempt builds a different station.
    SeedQueue {
        epoch: u64,
        rotation: usize,
    },
    /// One panel of the player page, fetched when the user opens that tab. The
    /// video id travels with each so a response that arrives after the user has
    /// skipped on can be discarded; the browse id is what [`Request::Watch`]
    /// handed back.
    ///
    /// Lyrics take theirs as an `Option`, unlike the panels below: a track with
    /// no lyrics page on YouTube is exactly the track [`lrclib`] exists to
    /// answer for, so "there is no browse id" has to reach the worker rather
    /// than stopping the request. `query` is what LRCLIB is asked with, and is
    /// `None` when the track is too thinly named to ask about at all.
    Lyrics {
        video_id: String,
        browse_id: Option<String>,
        query: Option<lrclib::Query>,
    },
    Related {
        video_id: String,
        browse_id: String,
    },
    Comments {
        video_id: String,
    },
    Shutdown,
}

pub enum Response {
    ListeningHistory { request_id: PageRequestId, plays: Result<Vec<crate::source::listening::journal::Play>, String> },
    Library {
        request_id: u64,
        generation: u64,
        category: crate::source::catalog::library::browse::Category,
        page: Box<Result<crate::source::catalog::library::browse::Page, String>>,
    },
    Rating { request_id: u64, video_id: String, changed: bool, result: Result<bool, String> },
    Playlists { request_id: u64, choices: Result<Vec<crate::source::catalog::library::Playlist>, String> },
    PlaylistSaved { request_id: u64, result: Result<(), String> },
    PlaylistChanged { request_id: u64, result: Result<(), String> },
    Results {
        request_id: PageRequestId,
        tracks: Result<Vec<crate::source::catalog::search::Item>, String>,
    },
    /// The landing page.
    Home {
        generation: u64,
        shelves: Vec<Shelf>,
    },
    /// The one bounded Home request failed transiently.
    HomeFailed {
        generation: u64,
    },
    HomeMore { generation: u64, shelves: Vec<Shelf> },
    /// A YouTube Music web session was established successfully.
    ///
    /// The UI answers this by asking for the landing page again -- the page on
    /// screen was built without a cookie, and there is now a better one to be
    /// had.
    CookiesImported { generation: u64, browser: String },
    MusicSignInFailed { generation: u64, message: String },
    /// Authenticated album or playlist contents, with their own page metadata.
    Browsed {
        request_id: PageRequestId,
        endpoint: BrowseEndpoint,
        title: String,
        page: Box<Result<crate::source::catalog::collection::Page, String>>,
    },
    MoreTracks {
        request_id: PageRequestId,
        token: String,
        more: Result<crate::source::catalog::collection::More, String>,
    },
    Artist {
        request_id: PageRequestId,
        browse_id: String,
        page: Box<Result<ArtistPage, String>>,
    },
    ArtistSongs {
        request_id: PageRequestId,
        browse_id: String,
        page: Box<Result<crate::source::catalog::collection::Page, String>>,
    },
    /// A resolve finished, whichever way it went.
    ///
    /// `id` comes back so a response for a track the user has already moved on
    /// from is dropped rather than played under the title of the one they are
    /// now looking at. That is the single most visible way a serial worker can
    /// lie about what is playing, and the id is the whole of what prevents it.
    ///
    /// The failure travels in this track-scoped response for the same
    /// reason: only a failure that can be tied to a track can be told from one
    /// belonging to some library call that happened to finish at the same time.
    Resolved {
        id: String,
        title: String,
        stream: Result<StreamUrl, String>,
    },
    /// The stream of the song that plays next, found ahead of time.
    Prepared { id: String, stream: StreamUrl },
    /// The player page's queue. `video_id` comes back so a queue for a track
    /// the user has already skipped past is dropped rather than shown.
    ///
    /// Every panel below follows the same rule, and every one of them reports
    /// failure as an empty panel: these are decoration around music that is
    /// already playing, and replacing the status line with "lyrics failed"
    /// would be trading something the user is using for something they are not.
    Watch {
        video_id: String,
        watch: Box<Result<crate::source::youtube::watch::Watch, String>>,
    },
    /// More queue, for the queue that asked. See [`Request::MoreQueue`] on why
    /// this is matched by epoch rather than by video id.
    MoreQueue {
        epoch: u64,
        page: Result<crate::source::youtube::watch::QueuePage, String>,
    },
    Lyrics {
        video_id: String,
        lyrics: Result<crate::source::youtube::watch::Lyrics, String>,
    },
    Related {
        video_id: String,
        related: Result<Vec<Shelf>, String>,
    },
    Comments {
        video_id: String,
        comments: Box<Result<crate::source::youtube::watch::Comments, String>>,
    },
    /// `art` is `None` when the fetch or decode failed. The id comes back so a
    /// response that arrives after the user has moved on can be discarded.
    Cover {
        id: String,
        art: Option<Cover>,
        edge: u32,
        /// Native Music URL only if that image loaded successfully.
        artwork_url: Option<String>,
    },
    /// One card's artwork. `art` is `None` when there was no usable picture,
    /// which the cache records as firmly as a success -- see
    /// [`crate::terminal::graphics::art::ArtCache::store`].
    Art {
        key: String,
        art: Option<Cover>,
        edge: u32,
    },
}

/// Handle to the worker threads. Both answer into one response channel, so the
/// UI drains a single queue regardless of which thread did the work.
struct AccountWork {
    request: Request,
    session: Session,
}

pub struct SourceWorker {
    #[cfg(test)]
    test_requests: Option<Sender<Request>>,
    tx: Sender<Request>,
    cover_tx: Arc<Inbox>,
    metadata_tx: Arc<Inbox>,
    account_tx: SyncSender<AccountWork>,
    account_generation: Arc<AtomicU64>,
    history_tx: Sender<Request>,
    page_tx: Arc<Inbox>,
    art_tx: Arc<Inbox>,
    /// Kept so a sign-in thread can be handed somewhere to answer. Sign-in is
    /// spawned on demand rather than kept resident.
    res_tx: Sender<Response>,
    rx: Receiver<Response>,
    /// How many resolves have been asked for. The source thread counts the ones
    /// it has taken off the queue against this, which is what lets it tell a
    /// resolve the user is waiting on from one they have already skipped past --
    /// see [`run`]. Shared rather than passed in the request because the count
    /// has to be readable *while* a request sits in the queue.
    resolves: Arc<AtomicU64>,
    /// Whether age-restricted songs may be asked for with the account.
    age_restricted_songs: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl SourceWorker {
    /// Records every request without spawning providers or capturing credentials.
    #[cfg(test)]
    pub(crate) fn for_test() -> (Self, Receiver<Request>) {
        let (tx, requests) = channel();
        let (res_tx, rx) = channel();
        let (account_tx, _) = sync_channel(32);
        let (history_tx, _) = channel();
        let worker = Self {
            test_requests: Some(tx.clone()), tx,
            cover_tx: Inbox::new(Kind::Cover),
            metadata_tx: Inbox::new(Kind::Browse),
            account_tx, account_generation: Arc::new(AtomicU64::new(0)),
            history_tx, page_tx: Inbox::new(Kind::Panels),
            art_tx: Inbox::new(Kind::Artwork), res_tx, rx,
            resolves: Arc::new(AtomicU64::new(0)), age_restricted_songs: Arc::default(), handle: None,
        };
        (worker, requests)
    }

    pub fn spawn() -> Result<Self> {
        let (req_tx, req_rx) = channel::<Request>();
        let cover_req_tx = Inbox::new(Kind::Cover);
        let cover_req_rx = cover_req_tx.clone();
        let metadata_req_tx = Inbox::new(Kind::Browse);
        let metadata_req_rx = metadata_req_tx.clone();
        let (account_tx, account_rx) = sync_channel::<AccountWork>(32);
        let account_generation = Arc::new(AtomicU64::new(0));
        let (history_req_tx, history_req_rx) = channel::<Request>();
        let page_req_tx = Inbox::new(Kind::Panels);
        let page_req_rx = page_req_tx.clone();
        let art_req_tx = Inbox::new(Kind::Artwork);
        let art_req_rx = art_req_tx.clone();
        let (prepare_tx, prepare_rx) = channel::<String>();
        let (res_tx, res_rx) = channel::<Response>();
        let resolves = Arc::new(AtomicU64::new(0));
        let thread_resolves = Arc::clone(&resolves);
        let age_restricted_songs = Arc::<AtomicBool>::default();
        let allowed = age_restricted_songs.clone();
        let cover_res_tx = res_tx.clone();
        let metadata_res_tx = res_tx.clone();
        let account_res_tx = res_tx.clone();
        let page_res_tx = res_tx.clone();
        let art_res_tx = res_tx.clone();
        let spawn_res_tx = res_tx.clone();
        let prepared_tx = req_tx.clone();

        thread::Builder::new()
            .name("mtui-prepare".to_string())
            .spawn(move || run_preparation(prepare_rx, prepared_tx))
            .context("failed to spawn song preparation worker")?;

        let handle = thread::Builder::new()
            .name("mtui-source".to_string())
            .spawn(move || run(req_rx, res_tx, &thread_resolves, prepare_tx, &allowed))
            .context("failed to spawn source worker")?;

        // Both deliberately detached -- see `Drop`.
        thread::Builder::new()
            .name("mtui-cover".to_string())
            .spawn(move || run_covers(cover_req_rx, cover_res_tx))
            .context("failed to spawn cover worker")?;

        let metadata_generation = account_generation.clone();
        thread::Builder::new()
            .name("mtui-metadata".to_string())
            .spawn(move || run_metadata(metadata_req_rx, metadata_res_tx, metadata_generation))
            .context("failed to spawn metadata worker")?;

        thread::Builder::new()
            .name("mtui-account".to_string())
            .spawn(move || run_accounts(account_rx, account_res_tx))
            .context("failed to spawn account worker")?;

        thread::Builder::new()
            .name("mtui-history".to_string())
            .spawn(move || crate::source::listening::history::run(history_req_rx))
            .context("failed to spawn history worker")?;

        thread::Builder::new()
            .name("mtui-page".to_string())
            .spawn(move || run_pages(page_req_rx, page_res_tx))
            .context("failed to spawn player page worker")?;

        thread::Builder::new()
            .name("mtui-art".to_string())
            .spawn(move || run_art(&art_req_rx, &art_res_tx))
            .context("failed to spawn artwork worker")?;

        Ok(Self {
            #[cfg(test)]
            test_requests: None,
            tx: req_tx,
            cover_tx: cover_req_tx,
            metadata_tx: metadata_req_tx,
            account_tx,
            account_generation,
            history_tx: history_req_tx,
            page_tx: page_req_tx,
            art_tx: art_req_tx,
            res_tx: spawn_res_tx,
            rx: res_rx,
            resolves,
            age_restricted_songs,
            handle: Some(handle),
        })
    }

    pub fn age_restricted_songs(&self) -> bool {
        self.age_restricted_songs.load(Ordering::Relaxed)
    }

    pub fn set_age_restricted_songs(&self, allowed: bool) {
        self.age_restricted_songs.store(allowed, Ordering::Relaxed);
    }

    pub fn send(&self, req: Request) -> Result<()> {
        // Counted before the request is queued, so that a resolve already
        // sitting in the queue can see that a newer one exists behind it. That
        // order is the whole point, and it is why the count has to be given
        // back when the queueing then fails: a resolve counted but never queued
        // leaves `asked` permanently ahead of what the source thread can take,
        // and every later resolve reads as superseded and is dropped in
        // silence. Only reachable once that thread is already gone -- but "the
        // worker died and now nothing plays" is a far worse way to find out
        // than the error this returns.
        let counted = matches!(req, Request::Resolve { .. });
        if counted {
            self.resolves.fetch_add(1, Ordering::SeqCst);
        }
        let sent = self.route(req);
        if counted && sent.is_err() {
            self.resolves.fetch_sub(1, Ordering::SeqCst);
        }
        sent
    }

    /// Hands one request to the thread that runs it.
    ///
    /// Split out of [`Self::send`] so the resolve count above has a single
    /// place to be undone, rather than one per routing arm.
    fn route(&self, req: Request) -> Result<()> {
        #[cfg(test)]
        if let Some(tx) = &self.test_requests {
            return tx.send(req).context("scenario source is gone");
        }
        match req {
            Request::Cover { .. } => self.cover_tx.send(req).context("cover worker is gone"),
            Request::Art { .. } => self.art_tx.send(req).context("artwork worker is gone"),
            Request::PersonalHome { generation } => {
                spawn_personal_home(self.res_tx.clone(), generation, self.account_generation.clone());
                Ok(())
            }
            Request::MusicSignIn => {
                self.invalidate_account();
                spawn_music_sign_in(self.res_tx.clone(), self.account_generation.clone());
                Ok(())
            }
            Request::Watch { .. }
            | Request::MoreQueue { .. }
            | Request::MoreList { .. }
            | Request::SeedQueue { .. }
            | Request::Lyrics { .. }
            | Request::Related { .. }
            | Request::Comments { .. } => {
                self.page_tx.send(req).context("player page worker is gone")
            }
            Request::RetryReports
            | Request::ClearReports => self.history_tx.send(req).context("history worker is gone"),
            Request::Rating { .. }
            | Request::SetRating { .. }
            | Request::Playlists { .. }
            | Request::SaveToPlaylist { .. }
            | Request::ChangePlaylist { .. } => {
                let session = Session::capture(self.account_generation.clone())?;
                self.account_tx.try_send(AccountWork { request: req, session })
                    .map_err(|_| anyhow::anyhow!("account worker is busy or unavailable; try again shortly"))
            }
            Request::ListeningHistory { .. }
            | Request::Library { .. }
            | Request::OpenBrowse { .. }
            | Request::MoreTracks { .. }
            | Request::Search { .. }
            | Request::ArtistSongs { .. }
            | Request::OpenArtist { .. } => self
                .metadata_tx
                .send(req)
                .context("metadata worker is gone"),
            _ => self.tx.send(req).context("source worker is gone"),
        }
    }

    /// Invalidates account actions queued before a logout or session refresh.
    pub fn invalidate_account(&self) {
        self.account_generation.fetch_add(1, Ordering::SeqCst);
    }

    pub fn session_generation(&self) -> u64 { self.account_generation.load(Ordering::SeqCst) }

    pub fn visible_art(&self, keys: impl Iterator<Item=String>) { self.art_tx.visible_art(keys); }

    /// Non-blocking poll, called once per UI frame. `None` means nothing new.
    ///
    /// A disconnected channel reads the same as an empty one on purpose: every
    /// worker is detached except the source thread, so a dead one must leave
    /// the UI drawing and playing rather than wedging it. Spelled out rather
    /// than written as `.ok()` -- which is what the allow below is for -- so
    /// that treating the two the same is visibly a decision.
    #[allow(clippy::manual_ok_err)]
    pub fn poll(&self) -> Option<Response> {
        match self.rx.try_recv() {
            Ok(res) => Some(res),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
        }
    }
}

/// Names a request, for the asserts that catch a misrouted one.
///
/// Only ever reached from a `debug_assert!` that has already failed, so what it
/// is worth is naming *which* request went to the wrong thread -- "a request"
/// would leave whoever hit it re-reading [`SourceWorker::send`] to guess.
fn name(req: &Request) -> &'static str {
    match req {
        Request::PrepareNext { .. } => "PrepareNext",
        Request::Prepared { .. } => "Prepared",
        Request::Library { .. } => "Library",
        Request::Rating { .. } => "Rating",
        Request::SetRating { .. } => "SetRating",
        Request::Playlists { .. } => "Playlists",
        Request::SaveToPlaylist { .. } => "SaveToPlaylist",
        Request::ChangePlaylist { .. } => "ChangePlaylist",
        Request::Search { .. } => "Search",
        Request::Resolve { .. } => "Resolve",
        Request::Cover { .. } => "Cover",
        Request::Art { .. } => "Art",
        Request::PersonalHome { .. } => "PersonalHome",
        Request::MusicSignIn => "MusicSignIn",
        Request::RetryReports => "RetryReports",
        Request::ClearReports => "ClearReports",
        Request::OpenBrowse { .. } => "OpenBrowse",
        Request::MoreTracks { .. } => "MoreTracks",
        Request::MoreList { .. } => "MoreList",
        Request::ListeningHistory { .. } => "ListeningHistory",
        Request::OpenArtist { .. } => "OpenArtist",
        Request::ArtistSongs { .. } => "ArtistSongs",
        Request::Watch { .. } => "Watch",
        Request::MoreQueue { .. } => "MoreQueue",
        Request::SeedQueue { .. } => "SeedQueue",
        Request::Lyrics { .. } => "Lyrics",
        Request::Related { .. } => "Related",
        Request::Comments { .. } => "Comments",
        Request::Shutdown => "Shutdown",
    }
}

impl Drop for SourceWorker {
    fn drop(&mut self) {
        self.invalidate_account();
        self.resolves.fetch_add(1, Ordering::SeqCst);
        let _ = self.tx.send(Request::Shutdown);
        let _ = self.cover_tx.send(Request::Shutdown);
        let _ = self.metadata_tx.send(Request::Shutdown);
        let _ = self.history_tx.send(Request::Shutdown);
        let _ = self.page_tx.send(Request::Shutdown);
        let _ = self.art_tx.send(Request::Shutdown);
        // Only the source thread is joined. The cover thread may be most of a
        // ten-second timeout into a fetch, and making the user wait that out to
        // quit -- for a picture that is already off screen -- would be absurd.
        // The metadata and page threads are the same case. None of them owns a
        // subprocess, so letting the process exit under them is safe.
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// The source thread: searches and resolves, one at a time.
///
/// `asked` is how many resolves the UI has sent. Counting the ones taken off
/// the queue against it is what makes skipping through tracks responsive: a
/// resolve costs seconds, so a user who presses Enter four times would
/// otherwise wait out all four before hearing the fourth. Only the last of a
/// run is worth doing.
fn run(rx: Receiver<Request>, tx: Sender<Response>, asked: &AtomicU64, prepare: Sender<String>, account: &AtomicBool) {
    // Owned outright by this thread, so its bounded cache and pooled playback
    // client need no locks. Search keeps the older shared client below because
    // it also serves the home and queue parsers.
    // Search does not depend on the playback resolver. Keep servicing it when
    // resolver setup fails, and report that failure only to playback requests.
    let resolver = Resolver::new().map_err(|error| error.to_string());
    run_source_loop(rx, tx, asked, resolver, Some(&prepare), account);
}

/// Looks up the next song beside the source thread, so that a song chosen in
/// the meantime does not wait behind it.
fn run_preparation(rx: Receiver<String>, prepared: Sender<Request>) {
    let Ok(mut resolver) = Resolver::new() else { return };
    resolver.warm_up();
    let mut next = None;
    while let Some(id) = next.take().or_else(|| rx.recv().ok()) {
        let started = Instant::now();
        let newer = std::cell::RefCell::new(None);
        // A changed queue has another next song. Only the newest one matters.
        let replaced = || {
            if let Some(id) = rx.try_iter().last() {
                *newer.borrow_mut() = Some(id);
            }
            newer.borrow().as_ref().is_some_and(|newer| *newer != id)
        };
        let stream = resolver.resolve_cancellable(ResolveRequest::new(&id), &replaced);
        if replaced() {
            next = newer.into_inner();
            continue;
        }
        let elapsed = started.elapsed().as_millis();
        match stream {
            Ok(stream) => {
                crate::runtime::diagnostics::info("source", &format!("next song prepared in {elapsed} ms"));
                if prepared.send(Request::Prepared { id, stream }).is_err() {
                    break;
                }
            }
            // Not reported: the song is tried again when it plays.
            Err(_) => crate::runtime::diagnostics::warn(
                "source",
                &format!("next song could not be prepared after {elapsed} ms"),
            ),
        }
    }
}

fn run_source_loop(
    rx: Receiver<Request>,
    tx: Sender<Response>,
    asked: &AtomicU64,
    mut resolver: std::result::Result<Resolver, String>,
    prepare: Option<&Sender<String>>,
    account: &AtomicBool,
) {
    // Resolves taken off the queue. Behind `asked` exactly when the queue holds
    // one the user asked for more recently than the one in hand.
    let mut taken = 0u64;

    while let Ok(req) = rx.recv() {
        let response = match req {
            Request::Resolve {
                id,
                title,
                bypass_cache,
            } => {
                taken += 1;
                // A newer play is already queued behind this one, so nobody is
                // waiting on it any more. Spending time looking it up
                // would only push the track the user is actually waiting for
                // that much further out. Answered with silence rather than a
                // failure: the request that superseded it is the one that owes
                // the UI an answer.
                if taken < asked.load(Ordering::SeqCst) {
                    continue;
                }
                let started = Instant::now();
                let cancelled = || taken != asked.load(Ordering::SeqCst);
                let stream = match resolver.as_mut() {
                    Ok(active) => {
                        let request = ResolveRequest { video_id: &id, bypass_cache };
                        active.resolve_cancellable(request, &cancelled).or_else(|error| {
                            match may_use_account(&error, account) {
                                true => as_account(active, request, &cancelled),
                                false => Err(error.to_string()),
                            }
                        })
                    }
                    Err(error) => Err(error.clone()),
                };
                if cancelled() {
                    continue;
                }
                let elapsed = started.elapsed().as_millis();
                match &stream {
                    Ok(stream) => crate::runtime::diagnostics::info(
                        "source",
                        &format!(
                            "stream resolved in {elapsed} ms via {:?}, itag {:?}",
                            stream.source, stream.format.itag
                        ),
                    ),
                    Err(_) => crate::runtime::diagnostics::warn(
                        "source",
                        &format!("stream resolution failed after {elapsed} ms"),
                    ),
                }
                Response::Resolved { id, title, stream }
            }
            Request::PrepareNext { id } => {
                match (resolver.as_mut().ok().and_then(|active| active.cached(&id)), prepare) {
                    (Some(stream), _) => Response::Prepared { id, stream },
                    (None, Some(prepare)) => {
                        let _ = prepare.send(id);
                        continue;
                    }
                    (None, None) => continue,
                }
            }
            Request::Prepared { id, stream } => {
                if let Ok(active) = resolver.as_mut() {
                    active.insert(&id, stream.clone());
                }
                Response::Prepared { id, stream }
            }
            Request::Shutdown => break,
            // Routed to the cover, library, page or sign-in threads by `send`.
            // Reaching here would mean that routing and this match had drifted
            // apart -- ignored rather than answered, since replying to a
            // request this thread never ran would be worse than silence. The
            // assert makes that drift fail a test run instead of costing the
            // user a request that is answered by nobody.
            other => {
                debug_assert!(false, "{} was routed to the source thread", name(&other));
                continue;
            }
        };

        // A send error means the UI is already gone; stop rather than
        // continuing to run expensive subprocesses for nobody.
        if tx.send(response).is_err() {
            break;
        }
    }
}

/// Whether to ask again with the account: only for a song that YouTube gives to
/// nobody else, and only if the user chose that. A song prepared ahead of time
/// or downloaded never gets here.
fn may_use_account(error: &ResolveError, allowed: &AtomicBool) -> bool {
    error.is_age_limit() && allowed.load(Ordering::Relaxed)
}

fn as_account(
    resolver: &mut Resolver,
    request: ResolveRequest<'_>,
    cancelled: &dyn Fn() -> bool,
) -> std::result::Result<StreamUrl, String> {
    let mut cookies = Cookies::available().map_err(|error| format!("{error:#}"))?.ok_or(AGE_NEEDS_ACCOUNT)?;
    let script = crate::runtime::config::dir().map_err(|error| format!("{error:#}"))?.join("player-script.js");
    crate::runtime::diagnostics::info("source", "age-restricted song asked for with the account");
    let mut ask = |cookies: &Cookies| {
        let account = Account { cookies: cookies.header(), sapisid: cookies.sapisid(), script: &script };
        resolver.resolve_as(&account, request, cancelled)
    };
    let mut answer = ask(&cookies);
    // What another request has renewed meanwhile, a renewal, and a new session.
    for _ in 0..3 {
        if !answer.as_ref().is_err_and(ResolveError::is_signed_out) {
            break;
        }
        cookies = crate::session::rejected(&cookies).ok_or(AGE_NEEDS_ACCOUNT)?;
        answer = ask(&cookies);
    }
    if answer.as_ref().is_err_and(ResolveError::is_signed_out) {
        crate::session::authentication_failed(&cookies);
        return Err(AGE_NEEDS_ACCOUNT.to_string());
    }
    answer.map_err(|error| error.to_string())
}

fn spawn_personal_home(tx: Sender<Response>, generation: u64, session: Arc<AtomicU64>) {
    let expected = session.load(Ordering::SeqCst);
    let report = tx.clone();
    if thread::Builder::new()
        .name("mtui-personal-home".to_string())
        .spawn(move || {
            let response = (|| -> Result<()> {
                let http = Http::new()?;
                // One feed at a time. A signed-in request gets first choice;
                // the public page is fetched only when there is no session or
                // the personalized endpoint cannot produce a usable page.
                // This avoids keeping two JSON trees and two card collections
                // alive during startup just to race them.
                let cookies = Cookies::available().ok().flatten();
                let mut feed = Vec::new();
                let personal = home::stream_feed(&http, cookies.as_ref(), |shelves, first| {
                    feed.extend_from_slice(&shelves);
                    let response = if first { Response::Home { generation, shelves } }
                        else { Response::HomeMore { generation, shelves } };
                    let _ = tx.send(response);
                })?;
                // An expired session yields the public page, which is not what
                // this account should see at its next launch.
                if personal == cookies.is_some()
                    && let Err(error) = saved_home::save(
                        feed,
                        cookies.map(|cookies| cookies.account_key()),
                        || session.load(Ordering::SeqCst) == expected,
                    )
                {
                    crate::runtime::diagnostics::warn("home", &format!("{error:#}"));
                }
                Ok(())
            })();
            if response.is_err() { let _ = tx.send(Response::HomeFailed { generation }); }
        })
        .is_err()
    {
        let _ = report.send(Response::HomeFailed { generation });
    }
}

fn spawn_music_sign_in(tx: Sender<Response>, generation: Arc<AtomicU64>) {
    let expected = generation.load(Ordering::SeqCst);
    let report = tx.clone();
    if thread::Builder::new()
        .name("mtui-music-signin".to_string())
        .spawn(move || {
            let response = match crate::session::sign_in(&generation, expected) {
                Ok(browser) => Response::CookiesImported { generation: expected, browser },
                Err(err) => Response::MusicSignInFailed { generation: expected, message: format!("{err:#}") },
            };
            let _ = tx.send(response);
        })
        .is_err()
    {
        let _ = report.send(Response::MusicSignInFailed {
            generation: expected, message: "could not start the YouTube Music sign-in window".to_string(),
        });
    }
}

fn run_accounts(rx: Receiver<AccountWork>, tx: Sender<Response>) {
    let Ok(http) = Http::new() else {
        return;
    };

    while let Ok(work) = rx.recv() {
        let response = match work.request {
            Request::Rating { request_id, video_id } => Some(Response::Rating {
                request_id, result: crate::source::catalog::library::read_rating(&http, &work.session, &video_id).map_err(|e| e.to_string()), video_id, changed: false,
            }),
            Request::SetRating { request_id, video_id, liked } => Some(Response::Rating {
                request_id, result: crate::source::catalog::library::set_rating_for(&http, &work.session, &video_id, liked).map_err(|e| e.to_string()), video_id, changed: true,
            }),
            Request::Playlists { request_id, video_id } => Some(Response::Playlists {
                request_id, choices: crate::source::catalog::library::read_playlists(&http, &work.session, &video_id).map_err(|e| e.to_string()),
            }),
            Request::SaveToPlaylist { request_id, video_id, playlist_id } => Some(Response::PlaylistSaved {
                request_id, result: crate::source::catalog::library::save_for(&http, &work.session, &video_id, &playlist_id).map_err(|e| e.to_string()),
            }),
            Request::ChangePlaylist { request_id, change } => Some(Response::PlaylistChanged {
                request_id, result: crate::source::catalog::library::change_playlist(&http, &work.session, &change).map_err(|e| e.to_string()),
            }),
            other => {
                debug_assert!(false, "{} was routed to the account thread", name(&other));
                None
            }
        };
        if response.is_some_and(|response| tx.send(response).is_err()) { break; }
    }
}

fn run_metadata(rx: Arc<Inbox>, tx: Sender<Response>, account_generation: Arc<AtomicU64>) {
    let Ok(mut http) = Http::new() else { return; };
    while let Some(work) = rx.recv() {
        http.set_cancellation(work.cancel.clone());
        let response = match work.request {
            Request::ListeningHistory { request_id } => Some(Response::ListeningHistory {
                request_id, plays: crate::source::listening::journal::recent_plays()
                    .map_err(|_| "Could not read the local listening history.".into()),
            }),
            Request::Library { request_id, generation, category, endpoint, token, read_account } => {
                let page = (|| {
                    if generation != account_generation.load(Ordering::SeqCst) {
                        bail!("Your account changed. Refresh Library to continue.");
                    }
                    let session = Session::capture(account_generation.clone())?;
                    crate::source::catalog::library::browse::fetch(&http, &session, category, &endpoint, token.as_deref(), read_account)
                })().map_err(|error| format!("{error:#}"));
                Some(Response::Library { request_id, generation, category, page: Box::new(page) })
            }
            Request::Search { request_id, query, limit, filter } => Some(Response::Results {
                request_id, tracks: crate::source::catalog::search::fetch(&http, &query, filter, limit)
                    .map_err(|error| format!("{error:#}")),
            }),
            Request::OpenBrowse {
                request_id,
                endpoint,
                title,
                rows,
            } => Some(Response::Browsed {
                request_id,
                page: Box::new(crate::source::catalog::collection::fetch(&http, &endpoint, &title, rows)
                    .map_err(|error| format!("{error:#}"))),
                endpoint,
                title,
            }),
            Request::MoreTracks { request_id, token, title } => Some(Response::MoreTracks {
                request_id,
                more: crate::source::catalog::collection::more(&http, &token, &title).map_err(|error| format!("{error:#}")),
                token,
            }),
            Request::OpenArtist { request_id, artist } => Some(Response::Artist {
                request_id,
                browse_id: artist.endpoint.browse_id.clone(),
                page: Box::new(artist::fetch(&http, artist).map_err(|error| format!("{error:#}"))),
            }),
            Request::ArtistSongs { request_id, artist, endpoint } => Some(Response::ArtistSongs {
                request_id,
                browse_id: artist.endpoint.browse_id,
                page: Box::new(crate::source::catalog::collection::fetch(&http, &endpoint, &format!("{} · Top songs", artist.name), 1)
                    .map_err(|error| format!("{error:#}"))),
            }),
            Request::Shutdown => break,
            other => {
                debug_assert!(false, "{} was routed to the metadata thread", name(&other));
                None
            }
        };
        if work.cancel.is_some_and(|cancel| !cancel.active()) { continue; }
        if response.is_some_and(|response| tx.send(response).is_err()) {
            break;
        }
    }

}

/// Fetches the panels of the player page.
///
/// Every failure is carried in the response for its track. These panels arrive
/// beside music that is already playing, and
/// a lyrics fetch that came back empty is a fact about the track, not an error
/// worth taking the status line away from what is playing.
fn run_pages(rx: Arc<Inbox>, tx: Sender<Response>) {
    // Built once, so the connection pool and TLS session survive between
    // tracks -- the same argument `InnerTube` makes for its client.
    // Without it there is nothing this thread can do, so it stops rather than
    // answering every request with the same failure.
    let Ok(mut http) = Http::new() else {
        return;
    };
    let mut lyrics_cache = LyricsCache::default();

    while let Some(work) = rx.recv() {
        http.set_cancellation(work.cancel.clone());
        let response = match work.request {
            Request::Watch { video_id } => Response::Watch {
                watch: Box::new(watch::fetch(&http, &video_id).map_err(|e| format!("{e:#}"))),
                video_id,
            },
            Request::MoreQueue { epoch, token } => Response::MoreQueue {
                page: watch::continue_queue(&http, &token).map_err(|e| format!("{e:#}")),
                epoch,
            },
            Request::MoreList { epoch, token, title } => Response::MoreQueue {
                page: crate::source::catalog::collection::more(&http, &token, &title)
                    .map(|more| watch::QueuePage {
                        tracks: more.tracks.into_iter().map(|(track, _)| track).collect(),
                        continuation: more.next,
                        title: None,
                    })
                    .map_err(|e| format!("{e:#}")),
                epoch,
            },
            Request::SeedQueue { epoch, rotation } => Response::MoreQueue {
                // Read fresh rather than held: this thread runs one of these
                // every couple of hours at most, and the authoritative journal
                // belongs to the library thread, which is appending to it as
                // plays finish. A copy kept here would be the state of somebody
                // else's listening at the moment this thread started.
                //
                // Safe to read while that thread appends, by the journal's own
                // design: a record is one line written in one call, and a line
                // that will not parse is skipped rather than fatal.
                page: watch::seeded_page(&http, &Journal::load(), rotation)
                    .map_err(|e| format!("{e:#}")),
                epoch,
            },
            Request::Lyrics {
                video_id,
                browse_id,
                query,
            } => Response::Lyrics {
                lyrics: lyrics_cache.get_or_fetch(&video_id, || lyrics(&http, browse_id.as_deref(), query.as_ref()))
                    .map_err(|e| format!("{e:#}")),
                video_id,
            },
            Request::Related {
                video_id,
                browse_id,
            } => Response::Related {
                related: watch::related(&http, &browse_id).map_err(|e| format!("{e:#}")),
                video_id,
            },
            Request::Comments { video_id } => Response::Comments {
                comments: Box::new(watch::comments(&http, &video_id).map_err(|e| format!("{e:#}"))),
                video_id,
            },
            Request::Shutdown => break,
            // Routed elsewhere by `send`; reaching here would mean that routing
            // and this match had drifted apart.
            other => {
                debug_assert!(false, "{} was routed to the page thread", name(&other));
                continue;
            }
        };

        if work.cancel.is_some_and(|cancel| !cancel.active()) { continue; }
        if tx.send(response).is_err() {
            break;
        }
    }
}

/// Only successful timings are retained. Plain text and transient misses must
/// remain retryable; a small LRU keeps replay fast without unbounded growth.
#[derive(Default)]
struct LyricsCache(VecDeque<(String, watch::Lyrics)>);

impl LyricsCache {
    const CAPACITY: usize = 16;

    fn get_or_fetch(&mut self, id: &str, fetch: impl FnOnce() -> Result<watch::Lyrics>) -> Result<watch::Lyrics> {
        if let Some(index) = self.0.iter().position(|(key, _)| key == id) {
            let entry = self.0.remove(index).expect("the cached entry exists");
            let lyrics = entry.1.clone();
            self.0.push_back(entry);
            crate::runtime::diagnostics::info("lyrics", &format!("{id}: reused {} synced lines", lyrics.timed.len()));
            return Ok(lyrics);
        }
        let lyrics = fetch()?;
        crate::runtime::diagnostics::info("lyrics", &format!("{id}: fetched {} synced lines", lyrics.timed.len()));
        let bytes = lyrics.text.len() + lyrics.source.as_ref().map_or(0, String::len)
            + lyrics.timed.iter().map(|line| line.text.len()).sum::<usize>();
        if !lyrics.timed.is_empty() && bytes <= 32 * 1024 {
            if self.0.len() == Self::CAPACITY { self.0.pop_front(); }
            self.0.push_back((id.to_string(), lyrics.clone()));
        }
        Ok(lyrics)
    }
}

/// The best lyrics available for one track, from either of the two sources.
///
/// YouTube timings are preferred. When only LRCLIB has timings, keep its
/// corresponding words together with them so the text and timestamps agree.
///
/// Whichever way it goes, LRCLIB failing is never what the user is told about:
/// the error surfaced is YouTube's, because that is the source the tab is
/// nominally showing.
pub(super) fn lyrics(
    http: &Http,
    browse_id: Option<&str>,
    query: Option<&lrclib::Query>,
) -> Result<watch::Lyrics> {
    let found = browse_id.map(|browse_id| watch::lyrics(http, browse_id));

    match found {
        // Timed by YouTube itself. Nothing to add, and a second round trip
        // would buy a worse answer than the one in hand.
        Some(Ok(lyrics)) if !lyrics.timed.is_empty() => Ok(lyrics),

        // Words but no timings -- a cover, a live take, most of what is not in
        // YouTube's own catalogue.
        Some(Ok(lyrics)) => {
            if let Some(timed) = query.and_then(|query| lrclib::timed(http, query)) {
                return Ok(watch::Lyrics::from_timed(timed, Some("Source: LRCLIB")));
            }
            Ok(lyrics)
        }

        // No lyrics page, or YouTube would not answer for one.
        other => {
            if let Some(timed) = query.and_then(|query| lrclib::timed(http, query)) {
                return Ok(watch::Lyrics::from_timed(timed, Some("Source: LRCLIB")));
            }
            match other {
                Some(Err(e)) => Err(e),
                _ => bail!("no lyrics are published for this track"),
            }
        }
    }
}

fn run_covers(rx: Arc<Inbox>, tx: Sender<Response>) {
    while let Some(work) = rx.recv() {
        let (id, artwork_url, edge) = match work.request {
            Request::Cover { id, artwork_url, edge } => (id, artwork_url, edge),
            Request::Shutdown => break,
            // Routed elsewhere by `send`; reaching here would mean that routing
            // and this match had drifted apart. Skipped rather than taken as a
            // reason to stop -- this loop used to match `Cover` alone, so a
            // misrouted request ended it, and since nothing joins this thread
            // the whole session would silently go without covers.
            other => {
                debug_assert!(false, "{} was routed to the cover thread", name(&other));
                continue;
            }
        };

        // Deliberately not reported as `Failed`: the status line is showing
        // what is playing, and a missing picture is not worth replacing that
        // with an error the user can do nothing about. The UI renders no cover
        // pane and says nothing.
        let (art, artwork_url) = match cover::fetch_cancellable(&id, artwork_url.as_deref(), edge, work.cancel.as_ref()) {
            Ok((art, url)) => (Some(art), url),
            Err(_) => (None, None),
        };
        let response = Response::Cover { id, art, artwork_url, edge };
        if work.cancel.is_some_and(|cancel| !cancel.active()) { continue; }
        if tx.send(response).is_err() {
            break;
        }
    }
}

/// Card artwork for the landing page, one tile at a time.
///
/// Serial like every other worker here, and that is the right shape even though
/// a dozen arrive at once: these are small pictures off a CDN that keeps the
/// connection open, so they come back in a few hundred milliseconds all told,
/// and the cards fill in as they land rather than all at the end. Fanning them
/// out across threads would buy a fraction of a second and cost a connection
/// pool per thread.
///
/// A fetcher that will not start is not fatal. It means this session draws
/// cards without pictures, which is what the renderer does anyway until they
/// arrive -- so the thread answers every request with `None` rather than
/// exiting, which would silently strand the requests in the channel.
fn run_art(rx: &Arc<Inbox>, tx: &Sender<Response>) {
    let fetcher = cover::ArtFetcher::new();
    if let Err(e) = &fetcher {
        debug_assert!(false, "could not start the artwork fetcher: {e:#}");
    }

    while let Some(work) = rx.recv() {
        let mut batch = Vec::new();
        match work.request {
            Request::Art { key, url, edge } => batch.push((key, url, edge)),
            Request::Shutdown => break,
            other => {
                debug_assert!(false, "{} was routed to the art thread", name(&other));
                continue;
            }
        }

        // The renderer sends one bounded visible screen at a time. Drain that
        // burst so one slow image cannot sit in front of every card after it.
        let mut shutting_down = false;
        while batch.len() < 4 {
            match rx.try_recv().map(|work|work.request) {
                Some(Request::Art { key, url, edge }) => batch.push((key, url, edge)),
                Some(Request::Shutdown) => {
                    shutting_down = true;
                    break;
                }
                None => break,
                Some(other) => debug_assert!(false, "{} was routed to the art thread", name(&other)),
            }
        }

        match fetcher.as_ref() {
            Ok(fetcher) => fetcher.fetch_many(batch, |key, edge, art| {
                tx.send(Response::Art { key, art, edge }).is_ok()
            }),
            Err(_) => {
                for (key, _, edge) in batch {
                    if tx.send(Response::Art { key, art: None, edge }).is_err() {
                        return;
                    }
                }
            }
        }
        if shutting_down {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "read-only live LRCLIB lookup; requires internet"]
    fn live_drop_dead_by_starfall_returns_synced_words_and_replays_from_cache() {
        let http = Http::new().unwrap();
        let query = lrclib::Query::new("starfall - Topic", "drop dead", Some("lose myself"),
            Some(std::time::Duration::from_secs(111))).unwrap();
        let mut cache = LyricsCache::default();
        let lyrics = cache.get_or_fetch("drop-dead-starfall", || lyrics(&http, None, Some(&query))).unwrap();
        assert!(!lyrics.timed.is_empty(), "LRCLIB should have timings for this recording");
        assert_eq!(lyrics.source.as_deref(), Some("Source: LRCLIB"));
        assert_eq!(lyrics.text, lyrics.timed.iter().map(|line| line.text.as_str()).collect::<Vec<_>>().join("\n"));
        assert!(lyrics.timed.windows(2).all(|pair| pair[0].start <= pair[1].start));
        println!("LRCLIB returned {} synced lines; final cue at {:?}", lyrics.timed.len(), lyrics.timed.last().unwrap().start);
        cache.get_or_fetch("drop-dead-starfall", || panic!("replay must use the successful timings")).unwrap();
    }

    fn synced_fixture() -> watch::Lyrics {
        watch::Lyrics::from_timed(vec![watch::TimedLine {
            text: "timed words".into(), start: std::time::Duration::from_secs(1),
        }], Some("Source: LRCLIB"))
    }

    #[test]
    fn replay_reuses_synced_lyrics_but_plain_text_and_failures_can_recover() {
        let mut cache = LyricsCache::default();
        assert!(cache.get_or_fetch("song", || bail!("temporary network failure")).is_err());
        let plain = watch::Lyrics { text: "plain words".into(), source: None, timed: Vec::new() };
        assert!(cache.get_or_fetch("song", || Ok(plain)).unwrap().timed.is_empty());
        assert!(!cache.get_or_fetch("song", || Ok(synced_fixture())).unwrap().timed.is_empty());
        let replay = cache.get_or_fetch("song", || panic!("a replay must not need the provider")).unwrap();
        assert_eq!(replay.text, "timed words");
        assert_eq!(cache.0.len(), 1);
    }

    #[test]
    fn lyrics_cache_is_bounded_and_keeps_recently_replayed_songs() {
        let mut cache = LyricsCache::default();
        for index in 0..LyricsCache::CAPACITY {
            cache.get_or_fetch(&index.to_string(), || Ok(synced_fixture())).unwrap();
        }
        cache.get_or_fetch("0", || panic!("already cached")).unwrap();
        cache.get_or_fetch("new", || Ok(synced_fixture())).unwrap();
        assert_eq!(cache.0.len(), LyricsCache::CAPACITY);
        assert!(!cache.0.iter().any(|(id, _)| id == "1"));
        assert!(cache.0.iter().any(|(id, _)| id == "0"));
        let mut oversized = synced_fixture();
        oversized.text = "x".repeat(32 * 1024 + 1);
        cache.get_or_fetch("large", || Ok(oversized)).unwrap();
        assert!(!cache.0.iter().any(|(id, _)| id == "large"));
    }

    #[test]
    fn a_prepared_song_starts_from_the_cache() {
        let stream = StreamUrl {
            url: "https://example.com/b.m3u8".into(), expires_at: None, content_length: None,
            format: mtui_resolver::AudioFormat { itag: Some(234) },
            source: mtui_resolver::ResolveSource::Hls,
        };
        let (request_tx, request_rx) = channel();
        let (response_tx, response_rx) = channel();
        let (prepare_tx, prepare_rx) = channel();
        for request in [
            Request::PrepareNext { id: "a".into() },
            Request::Prepared { id: "b".into(), stream },
            Request::PrepareNext { id: "b".into() },
            Request::Resolve { id: "b".into(), title: "B".into(), bypass_cache: false },
            Request::Shutdown,
        ] {
            request_tx.send(request).unwrap();
        }
        run_source_loop(
            request_rx, response_tx, &AtomicU64::new(1), Resolver::new().map_err(|e| e.to_string()), Some(&prepare_tx), &AtomicBool::new(true),
        );
        // Told once when it is found, and again for a song found earlier.
        for _ in 0..2 {
            assert!(matches!(response_rx.recv().unwrap(), Response::Prepared { id, .. } if id == "b"));
        }
        assert!(matches!(response_rx.recv().unwrap(), Response::Resolved { id, stream: Ok(stream), .. }
            if id == "b" && stream.source == mtui_resolver::ResolveSource::Cache));
        assert!(response_rx.try_recv().is_err());
        // The song that is already prepared needs no more work.
        assert_eq!(prepare_rx.try_iter().collect::<Vec<_>>(), ["a"]);
    }

    // Point the configuration folder at an empty one to run this signed out.
    #[test]
    #[ignore = "hits YouTube"]
    fn live_prepared_songs_start_at_once_and_home_is_saved() {
        use std::time::Duration;
        let worker = SourceWorker::spawn().unwrap();
        let answer = |limit: u64, wanted: &dyn Fn(&Response) -> bool| {
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(limit) {
                match worker.poll() {
                    Some(response) if wanted(&response) => return Some((started.elapsed(), response)),
                    _ => thread::sleep(Duration::from_millis(1)),
                }
            }
            None
        };
        let resolve = |id: &str| {
            worker.send(Request::Resolve { id: id.into(), title: String::new(), bypass_cache: false }).unwrap();
            let (took, response) = answer(45, &|r| matches!(r, Response::Resolved { .. })).unwrap();
            let Response::Resolved { stream, .. } = response else { unreachable!() };
            (took, stream.unwrap().source)
        };
        println!("not prepared: {:?}", resolve("14OBXAjgj7U"));
        worker.send(Request::PrepareNext { id: "aqz-KE-bpKQ".into() }).unwrap();
        worker.send(Request::PersonalHome { generation: 1 }).unwrap();
        println!("home after {:?}", answer(20, &|r| matches!(r, Response::Home { .. })).unwrap().0);
        let _ = answer(5, &|_| false);
        let prepared = resolve("aqz-KE-bpKQ");
        println!("prepared: {prepared:?}");
        assert_eq!(prepared.1, mtui_resolver::ResolveSource::Cache);
        let started = Instant::now();
        let shelves = saved_home::load().expect("the feed should have been saved");
        println!("saved home: {} shelves read in {:?}", shelves.len(), started.elapsed());
    }

    #[test]
    fn the_account_is_only_used_for_age_restricted_songs_and_only_if_allowed() {
        let age = ResolveError::from_message("Sign in to confirm your age");
        assert!(may_use_account(&age, &AtomicBool::new(true)));
        assert!(!may_use_account(&age, &AtomicBool::new(false)));
        for other in ["Sign in to confirm you\u{2019}re not a bot", "Video unavailable", "Private video", "HTTP 403", "timed out",
            "This video is only available to Music Premium members"] {
            assert!(!may_use_account(&ResolveError::from_message(other), &AtomicBool::new(true)), "{other}");
        }
    }

    #[test]
    fn resolver_startup_failure_is_answered_per_playback_request() {
        let (request_tx, request_rx) = channel();
        let (response_tx, response_rx) = channel();
        request_tx
            .send(Request::Resolve {
                id: "video".to_string(),
                title: "Track".to_string(),
                bypass_cache: false,
            })
            .unwrap();
        request_tx.send(Request::Shutdown).unwrap();

        run_source_loop(
            request_rx,
            response_tx,
            &AtomicU64::new(1),
            Err("resolver unavailable".to_string()),
            None,
            &AtomicBool::new(true),
        );

        let response = response_rx.recv().unwrap();
        assert!(matches!(
            response,
            Response::Resolved {
                id,
                stream: Err(reason),
                ..
            } if id == "video" && reason == "resolver unavailable"
        ));
        assert!(response_rx.try_recv().is_err());
    }

}
