//! Validated YouTube audio stream resolution.
//!
//! The fast path uses YouTube's player API over one pooled connection. yt-dlp
//! is retained as a short-lived compatibility fallback for videos that need
//! signature, age-gate, or alternate-client handling. Every candidate is
//! probed near its end before it can be cached or returned.

use std::fmt;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;

pub mod sapisid;

fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

const PLAYER_TIMEOUT: Duration = Duration::from_secs(5);
const FALLBACK_BUDGET: Duration = Duration::from_secs(30);
const MUSIC_RESERVE: Duration = Duration::from_secs(8);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10);
const POT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(15);
const POT_ACTIVATION_DELAY: Duration = Duration::from_secs(5);
const PROCESS_POLL: Duration = Duration::from_millis(50);
const SOCKET_TIMEOUT: &str = "10";
const AUDIO_FORMAT: &str = "141/140/bestaudio[ext=m4a]";
const MUSIC_FORMAT: &str = "141/140/bestaudio[ext=m4a]/18";
const RESTRICTED: &str = "This video is restricted";
const RESOLVE_FLAGS: &[&str] = &["--print", "urls", "--no-warnings", "--ignore-config"];
const MUSIC_CLIENT_FLAGS: &[&str] = &[
    "--extractor-args",
    "youtube:player_client=web_music;player_skip=webpage,configs",
];
const EMBEDDED_CLIENT_FLAGS: &[&str] = &["--extractor-args", "youtube:player_client=web_embedded"];
const MWEB_CLIENT_FLAGS: &[&str] = &["--extractor-args", "youtube:player_client=mweb"];
const PLAYER_URL: &str = "https://music.youtube.com/youtubei/v1/player";
const MUSIC_ORIGIN: &str = "https://music.youtube.com";
/// Highest-quality formats the compiled AAC/MP4 decoder can consume.
const AUDIO_ITAGS: &[u32] = &[141, 140, 139];

/// Where capped googlevideo URLs observed in the wild stop serving bytes.
pub const CAP_BYTES: u64 = 1024 * 1024;

/// Input to [`Resolver::resolve`].
#[derive(Debug, Clone)]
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

/// A YouTube web session used only for authenticated player API calls.
///
/// Deliberately has no `Debug` implementation: both fields are account
/// credentials and must never appear in diagnostics. The session stays in
/// memory. yt-dlp receives it only when the listener allows that, see
/// [`Resolver::set_account_fallback`], and then through a pipe.
#[derive(Clone, PartialEq, Eq)]
pub struct PlaybackSession {
    cookie_header: String,
    sapisid: String,
}

impl PlaybackSession {
    pub fn new(cookie_header: impl Into<String>, sapisid: impl Into<String>) -> Self {
        Self {
            cookie_header: cookie_header.into(),
            sapisid: sapisid.into(),
        }
    }

    /// The session as yt-dlp options, for its standard input. Arguments are
    /// visible to other programs and a cookie file can outlive a crash.
    fn yt_dlp_options(&self) -> Option<String> {
        (!self.cookie_header.contains(['\r', '\n']))
            .then(|| format!("--add-headers 'Cookie:{}'\n", self.cookie_header.replace('\'', "'\"'\"'")))
    }
}

/// Which tier produced a stream URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ResolveSource {
    Cache,
    InnerTubeWebMusic,
    InnerTubeIos,
    InnerTubeAndroidVr,
    YtDlp,
    YtDlpNoJs,
    YtDlpMusic,
    YtDlpEmbedded,
    YtDlpMweb,
    /// The last try, with the listener's account.
    YtDlpAccount,
}

/// Audio format information known at resolution time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AudioFormat {
    pub itag: Option<u32>,
}

/// A complete, directly streamable URL.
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
    Capped,
    TimedOut,
    ExtractorOutdated,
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

    fn from_message(message: impl Into<String>) -> Self {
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
        } else if message.contains(RESTRICTED) || lower.contains("restricted mode") {
            ResolveErrorKind::RestrictedMode
        } else if lower.contains("429") || lower.contains("too many requests") {
            ResolveErrorKind::RateLimited
        } else if lower.contains("timed out") || lower.contains("timeout") {
            ResolveErrorKind::TimedOut
        } else if lower.contains("update yt-dlp") || lower.contains("extractor is broken") {
            ResolveErrorKind::ExtractorOutdated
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

    fn capped(video_id: &str) -> Self {
        Self {
            kind: ResolveErrorKind::Capped,
            message: format!("every stream URL resolved for {video_id} stopped after one mebibyte"),
        }
    }
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ResolveError {}

/// Stateful resolver with a pooled native client and bounded URL cache.
pub struct Resolver {
    bin: String,
    js_runtime: Option<String>,
    client: reqwest::Client,
    runtime: tokio::runtime::Runtime,
    cache: UrlCache,
    preferred_audio: Option<ResolveSource>,
    session: Option<PlaybackSession>,
    pot_plugin_dir: Option<String>,
    pot_server_home: Option<String>,
    account_fallback: Arc<AtomicBool>,
}

impl Resolver {
    pub fn new(bin: impl Into<String>) -> std::result::Result<Self, ResolveError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| ResolveError::from_message(format!("could not start resolver: {e}")))?;
        let client = reqwest::Client::builder()
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(30))
            .timeout(PLAYER_TIMEOUT)
            .build()
            .map_err(|e| ResolveError::from_message(format!("could not build resolver: {e}")))?;
        Ok(Self {
            bin: bin.into(),
            js_runtime: None,
            client,
            runtime,
            cache: UrlCache::new(),
            preferred_audio: None,
            session: None,
            pot_plugin_dir: None,
            pot_server_home: None,
            account_fallback: Arc::default(),
        })
    }

    /// Selects the JavaScript runtime used by yt-dlp fallbacks.
    pub fn set_js_runtime(&mut self, runtime: Option<String>) {
        self.js_runtime = runtime;
    }

    /// Configures yt-dlp's local proof-of-origin provider fallback.
    pub fn set_pot_provider(&mut self, plugin_dir: Option<String>, server_home: Option<String>) {
        self.pot_plugin_dir = plugin_dir;
        self.pot_server_home = server_home;
    }

    /// Whether yt-dlp may use the account once everything else has failed.
    /// Off unless set. YouTube may ban accounts for use with yt-dlp, so this is
    /// the listener's choice; it is shared so that a change applies at once.
    pub fn set_account_fallback(&mut self, allowed: Arc<AtomicBool>) {
        self.account_fallback = allowed;
    }

    /// Replaces the account used for Premium-capable player requests.
    /// Cached URLs are account-dependent, so a changed session invalidates all
    /// of them before another resolve can reuse the wrong quality or access.
    pub fn set_session(&mut self, session: Option<PlaybackSession>) {
        if self.session != session {
            self.session = session;
            self.cache.clear();
            self.preferred_audio = None;
        }
    }

    /// Resolves and verifies a complete stream, consulting the URL cache first.
    pub fn resolve(
        &mut self,
        request: ResolveRequest<'_>,
    ) -> std::result::Result<ResolvedStream, ResolveError> {
        self.resolve_cancellable(request, &|| false)
    }

    /// Drop pending HTTP requests and stop helper work when superseded.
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

        let stream = self.resolve_uncached(request.video_id, cancelled)?;
        self.cache
            .insert(request.video_id.to_string(), stream.clone());
        Ok(stream)
    }

    /// Resolves only through the pooled player API, without waiting for a
    /// whole-file probe or starting yt-dlp.
    ///
    /// A returned native URL may be capped. Callers using this latency path
    /// must arrange a complete replacement in the background before the
    /// downloader reaches that cap. Cached entries are already verified by
    /// [`Self::resolve`] and are safe to use without a replacement.
    pub fn resolve_fast(
        &mut self,
        request: ResolveRequest<'_>,
    ) -> std::result::Result<ResolvedStream, ResolveError> {
        self.resolve_fast_cancellable(request, &|| false)
    }

    /// Drop pending HTTP requests and stop helper work when superseded.
    pub fn resolve_fast_cancellable(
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

        resolve_native(
            &self.runtime,
            &self.client,
            self.session.as_ref(),
            request.video_id,
            false,
            cancelled,
        )
        .map_err(|error| ResolveError::from_message(format!("{error:#}")))
    }

    /// Warms only the cheap native fast path. Never starts yt-dlp.
    pub fn prefetch_fast(&mut self, video_id: &str) -> bool {
        if self.cache.get(video_id).is_some() {
            return true;
        }
        let Ok(stream) =
            resolve_player(&self.runtime, &self.client, self.session.as_ref(), video_id)
        else {
            return false;
        };
        if !serves_whole_file(&self.runtime, &self.client, &stream.url) {
            return false;
        }
        self.cache.insert(video_id.to_string(), stream);
        true
    }

    /// Keeps a complete stream another resolver verified with `session`.
    /// Ignored when this resolver has moved to a different session since.
    pub fn insert_verified(
        &mut self,
        video_id: &str,
        stream: ResolvedStream,
        session: Option<&PlaybackSession>,
    ) {
        if self.session.as_ref() == session {
            self.cache.insert(video_id.to_string(), stream);
        }
    }

    /// Whether a reusable URL is already cached, without doing network work.
    pub fn is_cached(&mut self, video_id: &str) -> bool {
        self.cache.get(video_id).is_some()
    }

    pub fn invalidate(&mut self, video_id: &str) {
        self.cache.invalidate(video_id);
    }

    fn resolve_uncached(
        &mut self,
        video_id: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> std::result::Result<ResolvedStream, ResolveError> {
        if let Ok(fast) = resolve_native(
            &self.runtime, &self.client, self.session.as_ref(), video_id, true, cancelled,
        )
        {
            return Ok(fast);
        }

        let mut first_error = None;
        let mut progressive_fallback = None;
        // Prefer verified audio-only results. Preserve the Music budget
        // and never promote a muxed or token-provider fallback.
        //
        // None of them gets the signed-in session. YouTube may ban accounts for
        // use with yt-dlp; see `resolve_with_account` for the opt-in last try.
        let mut attempts = Vec::new();
        // Some tracks have complete AAC without a JS runtime. Try this
        // small process first, retaining the normal cascade on any failure.
        attempts.push((
            "https://www.youtube.com/watch?v=",
            AUDIO_FORMAT,
            &["--no-js-runtimes"] as &[&str],
            ResolveSource::YtDlpNoJs,
            false,
        ));
        attempts.push((
            "https://www.youtube.com/watch?v=",
            AUDIO_FORMAT,
            EMBEDDED_CLIENT_FLAGS,
            ResolveSource::YtDlpEmbedded,
            false,
        ));
        // Give standard audio-only extraction a turn before spending the
        // budget on proof-of-origin work or a lower-quality muxed fallback.
        attempts.push((
            "https://www.youtube.com/watch?v=",
            AUDIO_FORMAT,
            &[] as &[&str],
            ResolveSource::YtDlp,
            false,
        ));
        if self.pot_plugin_dir.is_some() && self.pot_server_home.is_some() {
            attempts.push((
                "https://www.youtube.com/watch?v=",
                AUDIO_FORMAT,
                MWEB_CLIENT_FLAGS,
                ResolveSource::YtDlpMweb,
                true,
            ));
        }
        attempts.push((
            "https://music.youtube.com/watch?v=",
            MUSIC_FORMAT,
            MUSIC_CLIENT_FLAGS,
            ResolveSource::YtDlpMusic,
            false,
        ));
        let preferred = self.preferred_audio.unwrap_or(ResolveSource::YtDlpNoJs);
        if let Some(i) = attempts.iter().position(|(_, format, _, source, _)|
            *format == AUDIO_FORMAT && *source == preferred)
        {
            attempts[..=i].rotate_right(1);
        }
        let fallback_started = Instant::now();
        let mut attempts = std::collections::VecDeque::from(attempts);
        let mut retried_light = false;
        while let Some(attempt) = attempts.pop_front() {
            let (watch_url, format, flags, source, uses_pot) = attempt;
            if cancelled() { return Err(ResolveError::from_message("superseded")); }
            let remaining = FALLBACK_BUDGET.saturating_sub(fallback_started.elapsed());
            if remaining.is_zero() {
                break;
            }
            let attempt_budget = if format == AUDIO_FORMAT {
                remaining.saturating_sub(MUSIC_RESERVE)
            } else {
                remaining
            };
            if attempt_budget.is_zero() {
                continue;
            }
            let timeout = attempt_budget.min(match source {
                ResolveSource::YtDlpNoJs => Duration::from_secs(5),
                ResolveSource::YtDlpMweb => POT_ATTEMPT_TIMEOUT,
                _ => ATTEMPT_TIMEOUT,
            });
            let candidate = resolve_yt_dlp_as(
                (
                    &self.bin,
                    self.js_runtime.as_deref(),
                    timeout,
                    cancelled,
                    uses_pot.then(|| {
                        (
                            self.pot_plugin_dir.as_deref().unwrap_or_default(),
                            self.pot_server_home.as_deref().unwrap_or_default(),
                        )
                    }),
                ),
                None,
                video_id,
                watch_url,
                format,
                flags,
                source,
            );
            match candidate {
                Ok(stream) => {
                    if uses_pot {
                        let start = Instant::now();
                        while start.elapsed() < POT_ACTIVATION_DELAY && !cancelled() {
                            thread::sleep(PROCESS_POLL);
                        }
                    }
                    let light = source == ResolveSource::YtDlpNoJs;
                    if !probe(&self.runtime, &self.client, &stream.url, true, cancelled)
                        || (light && !probe(&self.runtime, &self.client, &stream.url, false, cancelled))
                    {
                        // A new extraction may return a different media host.
                        // Retry only a refused URL, never a missing format or
                        // a helper error. Leave time for the regular cascade.
                        if light && !retried_light && fallback_started.elapsed() < Duration::from_secs(5) {
                            retried_light = true;
                            attempts.push_front(attempt);
                        }
                        continue;
                    }
                    if stream.format.itag == Some(18) {
                        progressive_fallback.get_or_insert(stream);
                    } else {
                        if format == AUDIO_FORMAT && !uses_pot {
                            self.preferred_audio = Some(source);
                        }
                        return Ok(stream);
                    }
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        if let Some(stream) = progressive_fallback {
            return Ok(stream);
        }
        let timed_out = fallback_started.elapsed() >= FALLBACK_BUDGET;
        if let Some(Ok(stream)) = self.resolve_with_account(video_id, cancelled)
            && probe(&self.runtime, &self.client, &stream.url, true, cancelled)
        {
            return Ok(stream);
        }
        if cancelled() { return Err(ResolveError::from_message("superseded")); }
        if timed_out {
            return Err(ResolveError::from_message(
                "stream resolution timed out after 30 seconds",
            ));
        }
        if let Some(error) = first_error {
            let message = format!("{error:#}");
            if message.contains(RESTRICTED) {
                return Err(ResolveError::from_message(restricted_mode(video_id)));
            }
            return Err(ResolveError::from_message(message));
        }

        Err(ResolveError::capped(video_id))
    }

    /// The only place where yt-dlp gets the account: one try, after every other
    /// one failed, and only if the listener turned it on.
    fn resolve_with_account(
        &self,
        video_id: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<Result<ResolvedStream>> {
        if cancelled() || !self.account_fallback.load(Ordering::Relaxed) {
            return None;
        }
        let options = self.session.as_ref()?.yt_dlp_options()?;
        Some(resolve_yt_dlp_as(
            (&self.bin, self.js_runtime.as_deref(), ATTEMPT_TIMEOUT, cancelled, None),
            Some(&options),
            video_id,
            "https://www.youtube.com/watch?v=",
            MUSIC_FORMAT,
            &[],
            ResolveSource::YtDlpAccount,
        ))
    }
}

#[derive(Debug, Clone, Copy)]
struct PlayerClient {
    name: &'static str,
    version: &'static str,
    user_agent: &'static str,
    source: ResolveSource,
    device_model: Option<&'static str>,
    android_sdk: Option<u32>,
}

const CLIENTS: &[PlayerClient] = &[
    PlayerClient {
        name: "IOS",
        version: "20.10.4",
        user_agent: "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
        source: ResolveSource::InnerTubeIos,
        device_model: Some("iPhone16,2"),
        android_sdk: None,
    },
    PlayerClient {
        name: "ANDROID_VR",
        version: "1.62.27",
        user_agent: "com.google.android.apps.youtube.vr.oculus/1.62.27 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
        source: ResolveSource::InnerTubeAndroidVr,
        device_model: None,
        android_sdk: Some(32),
    },
];

const AUTHENTICATED_CLIENT: PlayerClient = PlayerClient {
    name: "WEB_REMIX",
    version: "1.20241127.01.00",
    user_agent: "Mozilla/5.0",
    source: ResolveSource::InnerTubeWebMusic,
    device_model: None,
    android_sdk: None,
};

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlayerResponse {
    #[serde(default)]
    playability_status: PlayabilityStatus,
    #[serde(default)]
    streaming_data: StreamingData,
}

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PlayabilityStatus {
    #[serde(default)]
    status: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct StreamingData {
    #[serde(default)]
    adaptive_formats: Vec<Format>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Format {
    itag: u32,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    mime_type: Option<String>,
}

/// Resolves through YouTube's player API using a caller-owned pooled client.
pub fn resolve_player(
    runtime: &tokio::runtime::Runtime,
    client: &reqwest::Client,
    session: Option<&PlaybackSession>,
    video_id: &str,
) -> Result<ResolvedStream> {
    resolve_native(runtime, client, session, video_id, false, &|| false)
}

fn resolve_native(
    runtime: &tokio::runtime::Runtime,
    client: &reqwest::Client,
    session: Option<&PlaybackSession>,
    video_id: &str,
    complete: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<ResolvedStream> {
    let candidates = session.map(|s| (&AUTHENTICATED_CLIENT, Some(s)))
        .into_iter().chain(CLIENTS.iter().map(|identity| (identity, None)));
    let mut last = None;
    for (identity, session) in candidates {
        if cancelled() { bail!("superseded"); }
        match resolve_player_as(runtime, client, identity, session, video_id, cancelled) {
            Ok(stream) if probe(runtime, client, &stream.url, complete, cancelled) => return Ok(stream),
            Ok(_) => last = Some(anyhow::anyhow!("native audio URL refused requested bytes")),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no player clients are configured")))
}

fn wait_for<T>(
    runtime: &tokio::runtime::Runtime,
    work: impl Future<Output = T>,
    cancelled: &dyn Fn() -> bool,
) -> Option<T> {
    runtime.block_on(async {
        let mut work = std::pin::pin!(work);
        while !cancelled() {
            if let Ok(value) = tokio::time::timeout(PROCESS_POLL, &mut work).await {
                return Some(value);
            }
        }
        None
    })
}

fn resolve_player_as(
    runtime: &tokio::runtime::Runtime,
    http: &reqwest::Client,
    identity: &PlayerClient,
    session: Option<&PlaybackSession>,
    video_id: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<ResolvedStream> {
    let mut client = serde_json::json!({
        "clientName": identity.name,
        "clientVersion": identity.version,
        "hl": "en",
    });
    if let Some(model) = identity.device_model {
        client["deviceModel"] = model.into();
    }
    if let Some(sdk) = identity.android_sdk {
        client["androidSdkVersion"] = sdk.into();
    }
    let body = serde_json::to_vec(&serde_json::json!({
        "videoId": video_id,
        "context": { "client": client },
    }))
    .context("could not encode the player API request")?;

    let raw = wait_for(runtime, async {
        let mut request = http
            .post(PLAYER_URL)
            .header(reqwest::header::USER_AGENT, identity.user_agent)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body);
        if let Some(session) = session {
            request = request
                .header(reqwest::header::COOKIE, &session.cookie_header)
                .header(reqwest::header::ORIGIN, MUSIC_ORIGIN)
                .header(
                    reqwest::header::AUTHORIZATION,
                    sapisid::authorization(&session.sapisid, MUSIC_ORIGIN, sapisid::unix_now()),
                );
        }
        request.send().await?.error_for_status()?.bytes().await
    }, cancelled).context("superseded")??;
    let response: PlayerResponse =
        serde_json::from_slice(&raw).context("player API returned unexpected JSON")?;
    if response.playability_status.status != "OK" {
        bail!(
            "{} refused {video_id}: {} ({})",
            identity.name,
            response.playability_status.status,
            response
                .playability_status
                .reason
                .as_deref()
                .unwrap_or("no reason given")
        );
    }

    let (url, itag) = pick_audio(&response.streaming_data.adaptive_formats)
        .with_context(|| format!("player API returned no usable audio for {video_id}"))?;
    Ok(stream(url.to_string(), Some(itag), identity.source))
}

fn pick_audio(formats: &[Format]) -> Option<(&str, u32)> {
    let usable = |f: &&Format| {
        f.url.is_some()
            && f.mime_type
                .as_deref()
                .is_some_and(|mime| mime.starts_with("audio/mp4"))
    };
    let preferred = AUDIO_ITAGS.iter().find_map(|itag| {
        formats.iter().find(|format| {
            format.itag == *itag
                && format.url.is_some()
                && format
                    .mime_type
                    .as_deref()
                    .is_some_and(|mime| mime.starts_with("audio/mp4"))
        })
    });
    preferred
        .or_else(|| formats.iter().find(usable))
        .and_then(|format| Some((format.url.as_deref()?, format.itag)))
}

type Helper<'a> = (&'a str, Option<&'a str>, Duration, &'a dyn Fn() -> bool, Option<(&'a str, &'a str)>);

/// `account` holds options with the session. Only `resolve_with_account` may
/// pass it.
fn resolve_yt_dlp_as(
    tool: Helper<'_>,
    account: Option<&str>,
    video_id: &str,
    watch_url: &str,
    format: &str,
    extra: &[&str],
    source: ResolveSource,
) -> Result<ResolvedStream> {
    let (bin, js_runtime, timeout, cancelled, pot_provider) = tool;
    let mut command = command(bin);
    if let Some(runtime) = js_runtime.filter(|_| source != ResolveSource::YtDlpNoJs) {
        command.args(["--no-js-runtimes", "--js-runtimes", runtime]);
    }
    let provider_arg = pot_provider
        .map(|(_, server_home)| format!("youtubepot-bgutilscript:server_home={server_home}"));
    if let Some((plugin_dir, _)) = pot_provider {
        command.args(["--plugin-dirs", plugin_dir]);
    }
    if let Some(provider_arg) = provider_arg.as_deref() {
        command.args(["--extractor-args", provider_arg]);
    }
    command
        .arg("--format")
        .arg(format)
        .args(RESOLVE_FLAGS)
        .arg("--socket-timeout")
        .arg(SOCKET_TIMEOUT)
        .args(extra);
    if account.is_some() {
        command.args(["--config-locations", "-"]);
    }
    let mut child = command
        .arg(format!("{watch_url}{video_id}"))
        .stdin(if account.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to run `{bin}` to resolve {video_id}"))?;
    if let (Some(options), Some(mut input)) = (account, child.stdin.take()) {
        // A helper that exits early closes the pipe; its error is read below.
        let _ = input.write_all(options.as_bytes());
    }
    let started = Instant::now();
    loop {
        if child
            .try_wait()
            .with_context(|| format!("could not wait for `{bin}` while resolving {video_id}"))?
            .is_some()
        {
            break;
        }
        if cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            bail!("superseded");
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "could not resolve {video_id}: yt-dlp timed out after {} seconds",
                timeout.as_secs().max(1)
            );
        }
        thread::sleep(PROCESS_POLL);
    }
    let out = child
        .wait_with_output()
        .with_context(|| format!("could not read `{bin}` output while resolving {video_id}"))?;
    if !out.status.success() {
        bail!(
            "could not resolve {video_id}: {}",
            first_error_line(&out.stderr)
        );
    }
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if url.is_empty() {
        bail!("yt-dlp returned no stream URL for {video_id}");
    }
    let itag = query_value(&url, "itag").and_then(|value| value.parse().ok());
    Ok(stream(url, itag, source))
}

fn stream(url: String, itag: Option<u32>, source: ResolveSource) -> ResolvedStream {
    ResolvedStream {
        expires_at: parse_expiry(&url),
        content_length: content_length(&url),
        format: AudioFormat { itag },
        source,
        url,
    }
}

/// Whether a signed URL proves it serves its complete file.
pub fn serves_whole_file(
    runtime: &tokio::runtime::Runtime,
    client: &reqwest::Client,
    url: &str,
) -> bool {
    probe(runtime, client, url, true, &|| false)
}

fn probe(
    runtime: &tokio::runtime::Runtime,
    client: &reqwest::Client,
    url: &str,
    complete: bool,
    cancelled: &dyn Fn() -> bool,
) -> bool {
    let length = content_length(url);
    let at = if complete { length.map_or(CAP_BYTES, |size| size.saturating_sub(1)) } else { 0 };
    wait_for(runtime, serves_byte(client, url, at, complete && length.is_none()), cancelled)
        .unwrap_or(false)
}

async fn serves_byte(client: &reqwest::Client, url: &str, at: u64, unknown_length: bool) -> bool {
    for _ in 0..2 {
        let sent = client
            .get(url)
            .header(reqwest::header::RANGE, format!("bytes={at}-{at}"))
            .send()
            .await;
        if let Ok(response) = sent {
            return served_probe(response.status(), unknown_length);
        }
    }
    false
}

fn served_probe(status: StatusCode, unknown_length: bool) -> bool {
    status.is_success() || (unknown_length && status == StatusCode::RANGE_NOT_SATISFIABLE)
}

/// File size recorded in a signed googlevideo URL.
pub fn content_length(url: &str) -> Option<u64> {
    query_value(url, "clen")?.parse().ok()
}

/// Expiration recorded in a signed googlevideo URL.
pub fn parse_expiry(url: &str) -> Option<SystemTime> {
    let secs: u64 = query_value(url, "expire")?.parse().ok()?;
    Some(UNIX_EPOCH + Duration::from_secs(secs))
}

fn query_value<'a>(url: &'a str, key: &str) -> Option<&'a str> {
    url.split(['?', '&'])
        .find_map(|field| field.strip_prefix(key)?.strip_prefix('='))
}

fn first_error_line(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .find(|line| line.contains("ERROR"))
        .or_else(|| text.lines().rev().find(|line| !line.trim().is_empty()))
        .unwrap_or("no error output")
        .trim();
    strip_preamble(line).to_string()
}

fn strip_preamble(line: &str) -> &str {
    let line = line.strip_prefix("ERROR: ").unwrap_or(line);
    let line = match line.strip_prefix('[') {
        Some(rest) => rest.split_once("] ").map_or(line, |(_, tail)| tail),
        None => line,
    };
    match line.split_once(": ") {
        Some((head, tail)) if is_video_id(head) => tail,
        _ => line,
    }
}

fn is_video_id(value: &str) -> bool {
    value.len() == 11
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn restricted_mode(video_id: &str) -> String {
    format!(
        "{video_id} is blocked by YouTube's Restricted Mode, and the retry \
         through YouTube Music could not reach it either.\n\n\
         Restricted Mode is applied by the network, not by this program. It \
         points www.youtube.com at restrictmoderate.youtube.com \
         (216.239.38.119) or restrict.youtube.com (216.239.38.120), and that \
         front end refuses whatever it treats as mature.\n\n\
         `nslookup www.youtube.com` tells you whether this is it: an answer in \
         216.239.38.x is Restricted Mode. Turning on DNS-over-HTTPS, or using \
         a network without the policy, lifts it for every track at once."
    )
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

    fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(tag: &str) -> ResolvedStream {
        stream(
            format!("https://example.com/{tag}.m4a"),
            Some(140),
            ResolveSource::YtDlp,
        )
    }

    fn format(itag: u32, url: Option<&str>, mime: &str) -> Format {
        Format {
            itag,
            url: url.map(str::to_string),
            mime_type: Some(mime.to_string()),
        }
    }

    #[test]
    fn ranks_decodable_audio_formats() {
        let formats = vec![
            format(251, Some("opus"), "audio/webm; codecs=\"opus\""),
            format(141, Some("fat"), "audio/mp4; codecs=\"mp4a.40.2\""),
            format(140, Some("aac"), "audio/mp4; codecs=\"mp4a.40.2\""),
        ];
        assert_eq!(pick_audio(&formats), Some(("fat", 141)));
    }

    #[test]
    fn rejects_ciphered_and_undecodable_formats() {
        let formats = vec![
            format(140, None, "audio/mp4"),
            format(251, Some("opus"), "audio/webm"),
        ];
        assert_eq!(pick_audio(&formats), None);
    }

    #[test]
    fn parses_signed_url_metadata() {
        let url = "https://x.googlevideo.com/videoplayback?expire=1785600392&clen=3474230&itag=140";
        assert_eq!(content_length(url), Some(3_474_230));
        assert_eq!(
            parse_expiry(url),
            Some(UNIX_EPOCH + Duration::from_secs(1_785_600_392))
        );
    }

    #[test]
    fn probe_requires_a_served_range() {
        assert!(served_probe(StatusCode::PARTIAL_CONTENT, false));
        assert!(served_probe(StatusCode::OK, false));
        assert!(!served_probe(StatusCode::UNAUTHORIZED, false));
        assert!(!served_probe(StatusCode::FORBIDDEN, false));
        assert!(!served_probe(StatusCode::TOO_MANY_REQUESTS, false));
        assert!(!served_probe(StatusCode::BAD_GATEWAY, false));
        assert!(served_probe(StatusCode::RANGE_NOT_SATISFIABLE, true));
        assert!(!served_probe(StatusCode::RANGE_NOT_SATISFIABLE, false));
    }

    #[test]
    fn opening_probe_rejects_a_403_then_accepts_a_fresh_url() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/audio", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for status in ["403 Forbidden", "206 Partial Content"] {
                let (mut socket, _) = listener.accept().unwrap();
                socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut request = [0; 2048];
                let read = socket.read(&mut request).unwrap();
                assert!(String::from_utf8_lossy(&request[..read]).to_ascii_lowercase().contains("range: bytes=0-0"));
                write!(socket, "HTTP/1.1 {status}\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx").unwrap();
            }
        });
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(3)).build().unwrap();
        assert!(!probe(&runtime, &client, &url, false, &|| false));
        assert!(probe(&runtime, &client, &url, false, &|| false));
        server.join().unwrap();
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
    fn cancelled_native_work_drops_an_unfinished_request() {
        let resolver = Resolver::new("unused").unwrap();
        let polled = std::cell::Cell::new(false);
        let work = async {
            polled.set(true);
            std::future::pending::<()>().await
        };
        assert!(wait_for(&resolver.runtime, work, &|| polled.get()).is_none());
    }

    #[test]
    fn changing_the_playback_session_clears_cached_urls() {
        let mut resolver = Resolver::new("yt-dlp").expect("resolver should build");
        resolver
            .cache
            .insert("track".into(), candidate("anonymous"));

        resolver.preferred_audio = Some(ResolveSource::YtDlp);
        resolver.set_session(Some(PlaybackSession::new("SAPISID=x", "x")));
        assert!(resolver.preferred_audio.is_none());
        assert!(resolver.cache.get("track").is_none());

        resolver
            .cache
            .insert("track".into(), candidate("signed-in"));
        resolver.preferred_audio = Some(ResolveSource::YtDlp);
        resolver.set_session(Some(PlaybackSession::new("SAPISID=x", "x")));
        assert_eq!(resolver.preferred_audio, Some(ResolveSource::YtDlp));
        assert!(
            resolver.cache.get("track").is_some(),
            "unchanged session cleared the cache"
        );
    }

    /// Stands in for yt-dlp: notes its arguments and input, answers with a URL.
    fn fake_helper(dir: &std::path::Path) -> String {
        #[cfg(windows)]
        let (name, script) = ("helper.cmd", "@echo off\r\nfindstr \"^\" > \"%~dp0input\"\r\n>\"%~dp0arguments\" echo %*\r\necho https://example.com/a?itag=140\r\n");
        #[cfg(not(windows))]
        let (name, script) = ("helper", "#!/bin/sh\ncd \"$(dirname \"$0\")\"\ncat > input\necho \"$@\" > arguments\necho 'https://example.com/a?itag=140'\n");
        let path = dir.join(name);
        std::fs::write(&path, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn yt_dlp_gets_the_account_only_when_allowed_and_never_in_its_arguments() {
        let dir = std::env::temp_dir().join(format!("mtui-account-fallback-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut resolver = Resolver::new(fake_helper(&dir)).unwrap();
        let session = PlaybackSession::new("SAPISID=secret; PREF=it's", "secret");

        resolver.set_session(Some(session.clone()));
        assert!(resolver.resolve_with_account("dQw4w9WgXcQ", &|| false).is_none(), "off by default");
        let allowed = Arc::new(AtomicBool::new(true));
        resolver.set_account_fallback(allowed.clone());
        assert!(resolver.resolve_with_account("dQw4w9WgXcQ", &|| true).is_none(), "superseded");
        resolver.set_session(None);
        assert!(resolver.resolve_with_account("dQw4w9WgXcQ", &|| false).is_none(), "signed out");
        assert!(!dir.join("arguments").exists(), "the helper must not have run yet");

        resolver.set_session(Some(session));
        let stream = resolver.resolve_with_account("dQw4w9WgXcQ", &|| false).unwrap().unwrap();
        assert_eq!(stream.source, ResolveSource::YtDlpAccount);
        let input = std::fs::read_to_string(dir.join("input")).unwrap();
        assert_eq!(input.trim_end(), r#"--add-headers 'Cookie:SAPISID=secret; PREF=it'"'"'s'"#);
        let arguments = std::fs::read_to_string(dir.join("arguments")).unwrap();
        assert!(arguments.contains("--config-locations") && !arguments.contains("secret"), "{arguments}");

        allowed.store(false, Ordering::Relaxed);
        assert!(resolver.resolve_with_account("dQw4w9WgXcQ", &|| false).is_none(), "turned off again");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(PlaybackSession::new("a=b\n--exec x", "b").yt_dlp_options().is_none());
    }

    #[test]
    fn cached_results_are_identified_as_cache_hits() {
        let mut cache = UrlCache::new();
        cache.insert("track".into(), candidate("track"));
        let mut hit = cache.get("track").expect("entry should be cached");
        hit.source = ResolveSource::Cache;
        assert_eq!(hit.source, ResolveSource::Cache);
        assert_eq!(hit.format.itag, Some(140));
    }

    #[test]
    fn fast_resolution_returns_verified_cache_entries_without_network() {
        let mut resolver = Resolver::new("yt-dlp").expect("resolver should build");
        resolver.cache.insert("track".into(), candidate("complete"));

        let hit = resolver
            .resolve_fast(ResolveRequest::new("track"))
            .expect("cache hit should resolve");
        assert_eq!(hit.source, ResolveSource::Cache);
        assert!(hit.url.ends_with("/complete.m4a"));
    }

    #[test]
    fn errors_are_structured() {
        assert_eq!(
            ResolveError::from_message("HTTP 429 Too Many Requests").kind(),
            ResolveErrorKind::RateLimited
        );
        assert_eq!(
            ResolveError::from_message("This is a private video").kind(),
            ResolveErrorKind::Private
        );
        assert_eq!(
            ResolveError::capped("abcdefghijk").kind(),
            ResolveErrorKind::Capped
        );
        assert!(
            ResolveError::capped("abcdefghijk")
                .message()
                .contains("abcdefghijk")
        );
    }

    #[test]
    fn strips_yt_dlp_error_preamble() {
        let stderr = b"WARNING: noise\nERROR: [youtube] dQw4w9WgXcQ: Video unavailable\n";
        assert_eq!(first_error_line(stderr), "Video unavailable");
    }

    #[test]
    fn yt_dlp_flags_exist_when_installed() {
        let Ok(out) = command("yt-dlp").arg("--help").output() else {
            return;
        };
        let help = String::from_utf8_lossy(&out.stdout);
        for flag in RESOLVE_FLAGS
            .iter()
            .chain(MUSIC_CLIENT_FLAGS)
            .chain(EMBEDDED_CLIENT_FLAGS)
            .chain(["--format", "--socket-timeout"].iter())
            .filter(|flag| flag.starts_with("--"))
        {
            assert!(help.contains(flag), "yt-dlp does not document {flag}");
        }
    }

    #[test]
    #[ignore = "hits YouTube and requires yt-dlp"]
    fn resolves_a_complete_live_stream() {
        let bin = std::env::var("MTUI_YT_DLP").unwrap_or_else(|_| "yt-dlp".into());
        let id = std::env::var("MTUI_VIDEO_ID").unwrap_or_else(|_| "nNN88hijp-o".into());
        let mut resolver = Resolver::new(bin).expect("resolver should build");
        resolver.set_pot_provider(
            std::env::var("MTUI_POT_PLUGIN_DIR").ok(),
            std::env::var("MTUI_POT_SERVER_HOME").ok(),
        );
        let stream = resolver
            .resolve(ResolveRequest::new(&id))
            .expect("track should resolve");
        println!(
            "resolved {id} through {:?}, itag {:?}",
            stream.source, stream.format.itag
        );
        assert_ne!(stream.source, ResolveSource::Cache);
        assert!(serves_whole_file(
            &resolver.runtime,
            &resolver.client,
            &stream.url
        ));
    }

    #[test]
    #[ignore = "hits YouTube to diagnose native client streams"]
    fn probes_native_regression_clients() {
        let ids = std::env::var("MTUI_TEST_VIDEO_IDS")
            .unwrap_or_else(|_| "14OBXAjgj7U,ZFUANtR97L0".into());
        let resolver = Resolver::new("yt-dlp").unwrap();
        for id in ids.split(',') {
            for identity in CLIENTS {
                match resolve_player_as(&resolver.runtime, &resolver.client, identity, None, id, &|| false) {
                    Ok(stream) => println!("{id} {}: itag {:?}, complete {}", identity.name,
                        stream.format.itag, serves_whole_file(&resolver.runtime, &resolver.client, &stream.url)),
                    Err(error) => println!("{id} {}: {error}", identity.name),
                }
            }
        }
    }

    #[test]
    #[ignore = "hits YouTube and requires the PO token provider"]
    fn resolves_a_complete_tokenized_mweb_stream() {
        let bin = std::env::var("MTUI_YT_DLP").unwrap_or_else(|_| "yt-dlp".into());
        let plugin = std::env::var("MTUI_POT_PLUGIN_DIR").expect("plugin directory is required");
        let server = std::env::var("MTUI_POT_SERVER_HOME").expect("server home is required");
        let id = std::env::var("MTUI_VIDEO_ID").unwrap_or_else(|_| "nNN88hijp-o".into());
        let resolver = Resolver::new(&bin).expect("resolver should build");
        let stream = resolve_yt_dlp_as(
            (&bin, None, POT_ATTEMPT_TIMEOUT, &|| false, Some((&plugin, &server))),
            None,
            &id,
            "https://www.youtube.com/watch?v=",
            AUDIO_FORMAT,
            MWEB_CLIENT_FLAGS,
            ResolveSource::YtDlpMweb,
        )
        .expect("mweb should resolve");
        thread::sleep(POT_ACTIVATION_DELAY);
        assert_eq!(stream.format.itag, Some(140));
        assert!(serves_whole_file(
            &resolver.runtime,
            &resolver.client,
            &stream.url
        ));
    }
}
