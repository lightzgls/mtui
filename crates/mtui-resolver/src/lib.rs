//! YouTube audio stream resolution, entirely inside this process.
//!
//! YouTube's player API names an HLS playlist with the complete song; see
//! [`hls`]. No helper program or account is involved. Only when the caller hands
//! over an account is it used for age-restricted songs, see [`restricted`].

use std::fmt;
use std::time::{Duration, SystemTime};

pub mod hls;
mod restricted;
mod script;
mod transport;
pub mod sapisid;

pub use restricted::Account;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// Input to [`Resolver::resolve`].
#[derive(Debug, Clone, Copy)]
pub struct ResolveRequest<'a> {
    pub video_id: &'a str,
    pub bypass_cache: bool,
}

impl<'a> ResolveRequest<'a> {
    pub fn new(video_id: &'a str) -> Self {
        Self {
            video_id,
            bypass_cache: false,
        }
    }
}

/// Where a stream URL came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ResolveSource {
    Cache,
    Hls,
    /// Like [`Self::Hls`], with one request signed by the user's account.
    Account,
}

/// Audio format information known at resolution time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AudioFormat {
    pub itag: Option<u32>,
}

/// A complete, streamable URL.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ResolvedStream {
    pub url: String,
    pub expires_at: Option<SystemTime>,
    pub content_length: Option<u64>,
    pub format: AudioFormat,
    pub source: ResolveSource,
}

/// Compatibility name used by MTUI's player and worker messages.
pub type StreamUrl = ResolvedStream;

impl ResolvedStream {
    /// Whether enough signed lifetime remains to safely reuse this URL.
    pub fn is_valid(&self) -> bool {
        const SAFETY_MARGIN: Duration = Duration::from_secs(300);
        match self.expires_at {
            Some(exp) => exp
                .duration_since(SystemTime::now())
                .is_ok_and(|left| left > SAFETY_MARGIN),
            None => true,
        }
    }
}

/// Stable failure categories callers can act on without parsing text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveErrorKind {
    Unavailable,
    Private,
    AuthenticationRequired,
    GeoRestricted,
    RestrictedMode,
    RateLimited,
    TimedOut,
    Network,
    Other,
}

/// A classified resolver failure with the provider's useful diagnostic.
#[derive(Debug, Clone)]
pub struct ResolveError {
    kind: ResolveErrorKind,
    message: String,
}

impl ResolveError {
    pub fn kind(&self) -> ResolveErrorKind {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    /// Whether only an account can get this song.
    pub fn is_age_limit(&self) -> bool {
        self.message.contains("confirm your age")
    }

    /// Whether YouTube no longer accepts the account that was used.
    pub fn is_signed_out(&self) -> bool {
        self.message == restricted::SIGNED_OUT
    }

    pub fn from_message(message: impl Into<String>) -> Self {
        let message = message.into();
        let lower = message.to_ascii_lowercase();
        let kind = if lower.contains("private video") {
            ResolveErrorKind::Private
        } else if lower.contains("sign in") || lower.contains("login_required") {
            ResolveErrorKind::AuthenticationRequired
        } else if lower.contains("not available in your country")
            || lower.contains("geo-restricted")
        {
            ResolveErrorKind::GeoRestricted
        } else if lower.contains("restricted mode") {
            ResolveErrorKind::RestrictedMode
        } else if lower.contains("429") || lower.contains("too many requests") {
            ResolveErrorKind::RateLimited
        } else if lower.contains("timed out") || lower.contains("timeout") {
            ResolveErrorKind::TimedOut
        } else if lower.contains("network") || lower.contains("connection") || lower.contains("dns")
        {
            ResolveErrorKind::Network
        } else if lower.contains("unavailable") || lower.contains("removed") {
            ResolveErrorKind::Unavailable
        } else {
            ResolveErrorKind::Other
        };
        Self { kind, message }
    }
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ResolveError {}

/// Stateful resolver with a pooled client and bounded URL cache.
pub struct Resolver {
    client: reqwest::Client,
    runtime: tokio::runtime::Runtime,
    cache: UrlCache,
}

impl Resolver {
    pub fn new() -> std::result::Result<Self, ResolveError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| ResolveError::from_message(format!("could not start resolver: {e}")))?;
        let client = reqwest::Client::builder()
            .pool_max_idle_per_host(2)
            .pool_idle_timeout(Duration::from_secs(30))
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| ResolveError::from_message(format!("could not build resolver: {e}")))?;
        Ok(Self { client, runtime, cache: UrlCache::new() })
    }

    /// Does the part of a lookup that is the same for every song.
    pub fn warm_up(&self) {
        hls::introduce(&self.runtime, &self.client);
    }

    /// Resolves a complete stream, consulting the URL cache first.
    pub fn resolve(
        &mut self,
        request: ResolveRequest<'_>,
    ) -> std::result::Result<ResolvedStream, ResolveError> {
        self.resolve_cancellable(request, &|| false)
    }

    /// Drops pending requests as soon as the song is no longer wanted.
    pub fn resolve_cancellable(
        &mut self,
        request: ResolveRequest<'_>,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<ResolvedStream, ResolveError> {
        if cancelled() {
            return Err(ResolveError::from_message("superseded"));
        }
        if request.bypass_cache {
            self.invalidate(request.video_id);
        } else if let Some(mut hit) = self.cache.get(request.video_id) {
            hit.source = ResolveSource::Cache;
            return Ok(hit);
        }
        let stream = hls::resolve(&self.runtime, &self.client, request.video_id, cancelled)
            .map_err(|error| ResolveError::from_message(format!("{error:#}")))?;
        self.insert(request.video_id, stream.clone());
        Ok(stream)
    }

    /// Finds an age-restricted song with the user's account. For when
    /// [`Self::resolve_cancellable`] has failed with
    /// [`ResolveError::is_age_limit`] and the user allowed it.
    pub fn resolve_as(
        &mut self,
        account: &Account<'_>,
        request: ResolveRequest<'_>,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<ResolvedStream, ResolveError> {
        let stream = restricted::resolve(&self.runtime, &self.client, request.video_id, account, request.bypass_cache, cancelled)
            .map_err(|error| ResolveError::from_message(format!("{error:#}")))?;
        self.insert(request.video_id, stream.clone());
        Ok(stream)
    }

    /// Keeps a stream that another resolver found.
    pub fn insert(&mut self, video_id: &str, stream: ResolvedStream) {
        self.cache.insert(video_id.to_string(), stream);
    }

    /// A reusable stream that is already known, without doing network work.
    pub fn cached(&mut self, video_id: &str) -> Option<ResolvedStream> {
        self.cache.get(video_id)
    }

    pub fn invalidate(&mut self, video_id: &str) {
        self.cache.invalidate(video_id);
    }
}

fn wait_for<T>(
    runtime: &tokio::runtime::Runtime,
    work: impl Future<Output = T>,
    cancelled: &dyn Fn() -> bool,
) -> Option<T> {
    runtime.block_on(async {
        let mut work = std::pin::pin!(work);
        while !cancelled() {
            if let Ok(value) = tokio::time::timeout(CANCEL_POLL, &mut work).await {
                return Some(value);
            }
        }
        None
    })
}

struct UrlCache {
    entries: Vec<(String, ResolvedStream)>,
}

impl UrlCache {
    const CAPACITY: usize = 32;

    fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    fn get(&mut self, id: &str) -> Option<ResolvedStream> {
        let pos = self.entries.iter().position(|(key, _)| key == id)?;
        if !self.entries[pos].1.is_valid() {
            self.entries.remove(pos);
            return None;
        }
        let entry = self.entries.remove(pos);
        let stream = entry.1.clone();
        self.entries.push(entry);
        Some(stream)
    }

    fn invalidate(&mut self, id: &str) {
        if let Some(pos) = self.entries.iter().position(|(key, _)| key == id) {
            self.entries.remove(pos);
        }
    }

    fn insert(&mut self, id: String, stream: ResolvedStream) {
        if let Some(pos) = self.entries.iter().position(|(key, _)| *key == id) {
            self.entries.remove(pos);
        } else if self.entries.len() >= Self::CAPACITY {
            self.entries.remove(0);
        }
        self.entries.push((id, stream));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(tag: &str) -> ResolvedStream {
        ResolvedStream {
            url: format!("https://example.com/{tag}.m3u8"),
            expires_at: None,
            content_length: None,
            format: AudioFormat { itag: Some(234) },
            source: ResolveSource::Hls,
        }
    }

    #[test]
    fn cache_is_bounded_lru_and_invalidatable() {
        let mut cache = UrlCache::new();
        for i in 0..UrlCache::CAPACITY {
            cache.insert(i.to_string(), candidate(&i.to_string()));
        }
        assert!(cache.get("0").is_some());
        cache.insert("new".into(), candidate("new"));
        assert!(cache.get("0").is_some());
        assert!(cache.get("1").is_none());
        cache.invalidate("0");
        assert!(cache.get("0").is_none());
    }

    #[test]
    fn cancelled_work_drops_an_unfinished_request() {
        let resolver = Resolver::new().unwrap();
        let polled = std::cell::Cell::new(false);
        let work = async {
            polled.set(true);
            std::future::pending::<()>().await
        };
        assert!(wait_for(&resolver.runtime, work, &|| polled.get()).is_none());
    }

    #[test]
    fn cached_songs_need_no_network_and_say_so() {
        let mut resolver = Resolver::new().unwrap();
        resolver.insert("track", candidate("complete"));
        assert!(resolver.cached("track").is_some());
        let hit = resolver.resolve(ResolveRequest::new("track")).unwrap();
        assert_eq!(hit.source, ResolveSource::Cache);
        assert!(hit.url.ends_with("/complete.m3u8"));

        let mut expired = candidate("expired");
        expired.expires_at = Some(SystemTime::now() + Duration::from_secs(60));
        resolver.insert("track", expired);
        assert!(resolver.cached("track").is_none(), "too little time is left to play it");
    }

    #[test]
    fn errors_are_structured() {
        for (message, kind) in [
            ("HTTP 429 Too Many Requests", ResolveErrorKind::RateLimited),
            ("This is a private video", ResolveErrorKind::Private),
            ("Sign in to confirm your age", ResolveErrorKind::AuthenticationRequired),
            ("Video unavailable", ResolveErrorKind::Unavailable),
        ] {
            assert_eq!(ResolveError::from_message(message).kind(), kind, "{message}");
        }
    }
}
