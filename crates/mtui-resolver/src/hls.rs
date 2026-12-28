//! Complete songs from YouTube's HLS audio, without any helper program.
//!
//! The direct links YouTube hands out usually stop after the first mebibyte.
//! Its HLS playlists do not: they list the whole song as short AAC segments,
//! need no JavaScript, and are given out without an account. A live stream is a
//! playlist too, which lists the latest segments and has to be read again.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use reqwest::StatusCode;

use crate::{AudioFormat, ResolveSource, ResolvedStream, transport, wait_for};

const PLAYER_URL: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";
const ORIGIN: &str = "https://www.youtube.com";
pub const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
const ATTEMPTS: u32 = 3;
const BACKOFF: Duration = Duration::from_millis(250);
/// The anonymous visitor YouTube assigned to this run. Without one it soon asks
/// for a sign-in.
static VISITOR: Mutex<Option<String>> = Mutex::new(None);

fn visitor() -> Option<String> {
    VISITOR.lock().ok()?.clone()
}

fn set_visitor(visitor: Option<String>) {
    if let Ok(mut known) = VISITOR.lock() {
        *known = visitor;
    }
}

/// Playlists kept for the song playing, the next one and recent ones.
const KEPT_PLAYLISTS: usize = 8;

static PLAYLISTS: Mutex<VecDeque<(String, Arc<Playlist>)>> = Mutex::new(VecDeque::new());

/// The segments of one song, in order.
///
/// A segment's address is over a kilobyte long and nearly identical to the
/// next one, so only the part that differs is stored. A ten-hour mix takes well
/// under a megabyte.
#[derive(Debug, PartialEq, Eq)]
pub struct Playlist {
    prefix: String,
    /// Where each segment starts, and the end of its address.
    segments: Vec<(Duration, Box<str>)>,
    total: Duration,
    /// The number of the first segment. A live stream counts on for months.
    first: u64,
    live: bool,
}

/// How far behind the latest moment a live stream starts. That much is ready at
/// once, so brief network trouble is not heard.
const BEHIND: Duration = Duration::from_secs(30);

impl Playlist {
    /// Reads a complete song, or the last moments of a live stream.
    pub fn parse(text: &str) -> Result<Self> {
        let list = Self::read(text)?;
        Ok(if list.live { list.latest() } else { list })
    }

    /// Everything listed. For a live stream that is often its last hour.
    fn read(text: &str) -> Result<Self> {
        if !text.starts_with("#EXTM3U") {
            bail!("YouTube returned an unreadable playlist");
        }
        if !is_open(text) {
            bail!(UNPLAYABLE);
        }
        let addresses = || text.lines().map(str::trim).filter(|line| line.starts_with("https://") || line.starts_with("http://"));
        let first = addresses().next().context("YouTube returned an empty playlist")?;
        let shared = addresses().fold(first.len(), |shared, address| {
            first.bytes().zip(address.bytes()).take(shared).take_while(|(a, b)| a == b).count()
        });
        let shared = (0..=shared).rev().find(|at| first.is_char_boundary(*at)).unwrap_or(0);

        let mut segments = Vec::new();
        let mut total = Duration::ZERO;
        let mut length = None;
        let mut first_number = 0;
        for line in text.lines().map(str::trim) {
            if let Some(number) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
                first_number = number.parse().context("YouTube returned an unreadable playlist")?;
            } else if let Some(value) = line.strip_prefix("#EXTINF:") {
                length = value.split(',').next().and_then(|seconds| seconds.parse::<f64>().ok())
                    .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
            } else if !line.is_empty() && !line.starts_with('#') {
                let rest = line.get(shared..).filter(|_| line.starts_with("http"))
                    .context("YouTube returned an unreadable playlist")?;
                segments.push((total, rest.into()));
                total += length.take().context("YouTube returned a playlist without times")?;
            }
        }
        Ok(Self {
            prefix: first[..shared].to_string(),
            segments,
            total,
            first: first_number,
            live: !text.contains("#EXT-X-ENDLIST"),
        })
    }

    fn latest(self) -> Self {
        let from = self.total.saturating_sub(BEHIND);
        let skip = self.segments.partition_point(|(start, _)| *start < from);
        self.without(skip)
    }

    /// What follows from segment number `next` on. After a long pause that may
    /// be gone, and a stream that was restarted counts anew. Both go on at the
    /// latest moment.
    fn since(self, next: u64) -> Self {
        match next.checked_sub(self.first).and_then(|skip| usize::try_from(skip).ok()) {
            Some(skip) if skip <= self.segments.len() => self.without(skip),
            _ => self.latest(),
        }
    }

    fn without(mut self, skip: usize) -> Self {
        let gone = self.segments.get(skip).map_or(self.total, |(start, _)| *start);
        self.segments.drain(..skip);
        self.segments.shrink_to_fit();
        for (start, _) in &mut self.segments {
            *start -= gone;
        }
        self.total -= gone;
        self.first += skip as u64;
        self
    }

    /// Whether more is still being added.
    pub fn is_live(&self) -> bool {
        self.live
    }

    /// The number of the first segment, see [`Self::numbered`].
    pub fn first(&self) -> u64 {
        self.first
    }

    /// The address of a live stream's segment by its number.
    pub fn numbered(&self, number: u64) -> Option<String> {
        self.url(usize::try_from(number.checked_sub(self.first)?).ok()?)
    }

    pub fn total(&self) -> Duration {
        self.total
    }

    /// How many segments are listed. Never zero for a song.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.segments.len()
    }

    pub fn url(&self, segment: usize) -> Option<String> {
        self.segments.get(segment).map(|(_, rest)| format!("{}{rest}", self.prefix))
    }

    /// The segment playing at `time`, and when it starts.
    pub fn at(&self, time: Duration) -> (usize, Duration) {
        let segment = self.segments.partition_point(|(start, _)| *start <= time).saturating_sub(1);
        (segment, self.segments.get(segment).map_or(Duration::ZERO, |(start, _)| *start))
    }

    /// Whether segment numbers mean the same audio in both. The addresses
    /// differ, because each playlist is signed anew.
    pub fn matches(&self, other: &Self) -> bool {
        self.live == other.live
            && self.total == other.total
            && self.segments.len() == other.segments.len()
            && self.segments.iter().zip(&other.segments).all(|(a, b)| a.0 == b.0)
    }
}

const UNPLAYABLE: &str = "YouTube returned audio in a form MTUI cannot play";

/// Whether the segments of a playlist are plain AAC, neither copy-protected nor
/// in another container.
fn is_open(playlist: &str) -> bool {
    !playlist.contains("#EXT-X-KEY") && !playlist.contains("#EXT-X-MAP")
}

/// No audio segment comes close. Guards memory against a wrong answer.
const MAX_SEGMENT_BYTES: u64 = 4 * 1024 * 1024;
const SEGMENT_TRIES: u32 = 4;
const SEGMENT_BACKOFF: Duration = Duration::from_millis(200);

/// One segment of a playlist as bare AAC frames. Fails with the status YouTube
/// answered, or `None` when it could not be reached.
pub async fn segment(client: &reqwest::Client, url: &str) -> std::result::Result<Bytes, Option<StatusCode>> {
    let mut status = None;
    for attempt in 0..SEGMENT_TRIES {
        if attempt > 0 {
            tokio::time::sleep(SEGMENT_BACKOFF * 2u32.pow(attempt - 1)).await;
        }
        status = None;
        let Ok(reply) = client.get(url).send().await else { continue };
        if reply.status().is_success() {
            if reply.content_length().is_some_and(|length| length > MAX_SEGMENT_BYTES) {
                break;
            }
            // Checked against the announced length, so never cut short.
            if let Ok(segment) = reply.bytes().await && !segment.is_empty() {
                let segment = without_tag(segment);
                if !transport::is_transport(&segment) {
                    return Ok(segment);
                }
                return transport::audio(&segment).map(Bytes::from).ok_or(None);
            }
        } else {
            status = Some(reply.status());
            if !reply.status().is_server_error() && reply.status() != StatusCode::REQUEST_TIMEOUT {
                break;
            }
        }
    }
    Err(status)
}

/// Every segment starts with an ID3 tag holding its time. Left in, it would sit
/// between two AAC frames.
fn without_tag(segment: Bytes) -> Bytes {
    let Some(header) = segment.get(..10).filter(|header| header.starts_with(b"ID3")) else {
        return segment;
    };
    let size = header[6..].iter().fold(0, |size, byte| size << 7 | usize::from(byte & 0x7f));
    segment.slice((10 + size).min(segment.len())..)
}

/// The playlist at `url`: the one read while resolving it, or a new request.
pub async fn playlist(client: &reqwest::Client, url: &str) -> Result<Arc<Playlist>> {
    if let Some(known) = kept(url) {
        return Ok(known);
    }
    let list = Arc::new(Playlist::parse(&text(client.get(url)).await?)?);
    keep(url, &list);
    Ok(list)
}

/// What a live stream has added since the segment before number `next`.
pub async fn news(client: &reqwest::Client, url: &str, next: u64) -> Result<Playlist> {
    Ok(Playlist::read(&text(client.get(url)).await?)?.since(next))
}

fn kept(url: &str) -> Option<Arc<Playlist>> {
    let kept = PLAYLISTS.lock().ok()?;
    kept.iter().find(|(key, _)| key == url).map(|(_, list)| list.clone())
}

fn keep(url: &str, list: &Arc<Playlist>) {
    // A live one is out of date within seconds.
    if !list.live && let Ok(mut kept) = PLAYLISTS.lock() {
        kept.retain(|(key, _)| key != url);
        if kept.len() == KEPT_PLAYLISTS {
            kept.pop_front();
        }
        kept.push_back((url.to_string(), list.clone()));
    }
}

/// Whether `url` names a playlist of segments rather than one audio file.
pub fn is_playlist(url: &str) -> bool {
    url.starts_with("http") && url.contains("/hls_playlist/")
}

/// The song and quality a playlist belongs to, whoever signed it.
pub fn playlist_identity(url: &str) -> Option<(&str, &str)> {
    is_playlist(url).then_some(())?;
    Some((path_value(url, "id")?, path_value(url, "itag")?))
}

pub(crate) fn path_value<'a>(url: &'a str, key: &str) -> Option<&'a str> {
    let mut parts = url.split('/');
    parts.find(|part| *part == key)?;
    parts.next().filter(|value| !value.is_empty())
}

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Reply {
    response_context: ResponseContext,
    playability_status: Playability,
    pub(crate) streaming_data: Streaming,
}

impl Reply {
    /// Why YouTube does not give out the song, if it does not.
    pub(crate) fn refusal(&self) -> Option<String> {
        let Playability { status, reason } = &self.playability_status;
        (status != "OK").then(|| reason.clone().filter(|reason| !reason.is_empty()).unwrap_or_else(|| status.clone()))
    }

    /// Whether YouTube says that it took the request for one without an account.
    pub(crate) fn is_guest(&self) -> bool {
        let services = &self.response_context.service_tracking_params;
        services.iter().flat_map(|service| &service.params).any(|param| param.key == "logged_in" && param.value == "0")
    }
}

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ResponseContext {
    visitor_data: Option<String>,
    service_tracking_params: Vec<Service>,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct Service {
    params: Vec<Param>,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct Param {
    key: String,
    value: String,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct Playability {
    status: String,
    reason: Option<String>,
}

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Streaming {
    pub(crate) hls_manifest_url: Option<String>,
}

enum Failure {
    /// YouTube's answer about this song. Asking again changes nothing.
    Refused(anyhow::Error),
    /// The network, or YouTube taking a new visitor for a bot.
    Again(anyhow::Error),
}

/// Gets a visitor ahead of the first song, which then starts sooner.
pub(crate) fn introduce(runtime: &tokio::runtime::Runtime, client: &reqwest::Client) {
    if visitor().is_none()
        && let Ok(reply) = runtime.block_on(async { ask(client, None, "").await })
        && visitor().is_none()
    {
        set_visitor(reply.response_context.visitor_data);
    }
}

/// Finds the complete audio of `video_id`.
pub(crate) fn resolve(
    runtime: &tokio::runtime::Runtime,
    client: &reqwest::Client,
    video_id: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<ResolvedStream> {
    let mut last = None;
    let mut introduced = visitor().is_some();
    for attempt in 0..ATTEMPTS {
        // The first answer of a run may only tell us who we are. Ask again at
        // once then; wait after a real failure.
        if attempt > 0 && introduced == visitor().is_some() {
            wait_for(runtime, async { tokio::time::sleep(BACKOFF * attempt).await }, cancelled);
        }
        introduced = visitor().is_some();
        match wait_for(runtime, find(client, video_id), cancelled) {
            None => bail!("superseded"),
            Some(Ok(stream)) => return Ok(stream),
            Some(Err(Failure::Refused(error))) => return Err(error),
            Some(Err(Failure::Again(error))) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("YouTube did not answer")))
}

async fn find(
    client: &reqwest::Client,
    video_id: &str,
) -> std::result::Result<ResolvedStream, Failure> {
    let known = visitor();
    let reply = ask(client, known.as_deref(), video_id).await.map_err(Failure::Again)?;
    let refusal = reply.refusal();
    let suspected = refusal.as_deref().is_some_and(|reason| reason.contains("not a bot"));
    if suspected || known.is_none() {
        // Introduce ourselves as the visitor YouTube just created.
        set_visitor(reply.response_context.visitor_data);
    }
    if let Some(reason) = refusal {
        let error = anyhow::anyhow!("{reason}");
        return Err(if suspected { Failure::Again(error) } else { Failure::Refused(error) });
    }
    let Some(master) = reply.streaming_data.hls_manifest_url else {
        return Err(Failure::Again(anyhow::anyhow!("YouTube offered no complete audio for this song")));
    };
    follow(client, &master, ResolveSource::Hls).await.map_err(Failure::Again)
}

/// Reads the best audio that the list of playlists at `master` names. Some songs
/// come with copy-protected versions as well, which only their own playlists
/// tell apart, so those are passed over here.
pub(crate) async fn follow(client: &reqwest::Client, master: &str, source: ResolveSource) -> Result<ResolvedStream> {
    let list = text(client.get(master)).await?;
    let mut versions = audio_versions(&list);
    if versions.is_empty() {
        versions.extend(pick_mixed(&list));
    }
    if versions.is_empty() {
        bail!("YouTube offered no complete audio for this song");
    }
    for (url, itag) in versions {
        let playlist = text(client.get(url)).await?;
        if !is_open(&playlist) {
            continue;
        }
        keep(url, &Arc::new(Playlist::parse(&playlist)?));
        return Ok(ResolvedStream {
            url: url.to_string(),
            expires_at: expiry(url),
            content_length: None,
            format: AudioFormat { itag: Some(itag) },
            source,
        });
    }
    bail!(UNPLAYABLE)
}

fn ask(
    client: &reqwest::Client,
    visitor: Option<&str>,
    video_id: &str,
) -> impl Future<Output = Result<Reply>> {
    let mut identity = serde_json::json!({
        "clientName": "VISIONOS",
        "clientVersion": "1.02",
        "deviceMake": "Apple",
        "deviceModel": "RealityDevice17,1",
        "userAgent": USER_AGENT,
        "osName": "visionOS",
        "osVersion": "26.5.23O471",
        "hl": "en",
        "timeZone": "UTC",
        "utcOffsetMinutes": 0,
    });
    if let Some(visitor) = visitor {
        identity["visitorData"] = visitor.into();
    }
    let body = serde_json::json!({
        "videoId": video_id,
        "context": { "client": identity },
        "contentCheckOk": true,
        "racyCheckOk": true,
    })
    .to_string();
    let mut request = client
        .post(PLAYER_URL)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::ORIGIN, ORIGIN)
        .body(body);
    if let Some(visitor) = visitor {
        request = request.header("X-Goog-Visitor-Id", visitor);
    }
    async move {
        let raw = request.send().await?.error_for_status()?.bytes().await?;
        serde_json::from_slice(&raw).context("player API returned unexpected JSON")
    }
}

async fn text(request: reqwest::RequestBuilder) -> Result<String> {
    let reply = request.header(reqwest::header::USER_AGENT, USER_AGENT).send().await?;
    let raw = reply.error_for_status()?.bytes().await?;
    String::from_utf8(raw.into()).context("YouTube returned an unreadable playlist")
}

/// The versions MTUI plays, best first. 234 is 128 kbit/s AAC-LC, which nearly
/// every song has, and 235 the same at twice the size. 233 is HE-AAC, which
/// cannot be decoded in full quality.
const PREFERRED: [u32; 3] = [234, 235, 233];

/// The audio in a master playlist, best first. Unknown versions come last: 293
/// and 294 are 233 and 234 with copy protection. A dubbed video lists several
/// languages; the default one is the original.
fn audio_versions(master: &str) -> Vec<(&str, u32)> {
    let mut versions: Vec<_> = master
        .lines()
        .filter(|line| line.starts_with("#EXT-X-MEDIA:") && line.contains("TYPE=AUDIO"))
        .filter_map(|line| {
            let itag = quoted(line, "GROUP-ID")?.parse::<u32>().ok()?;
            Some((quoted(line, "URI")?, itag, line.contains("DEFAULT=YES")))
        })
        .collect();
    versions.sort_by_key(|&(_, itag, original)| {
        let rank = PREFERRED.iter().position(|known| *known == itag).unwrap_or(PREFERRED.len());
        (rank, itag, !original)
    });
    versions.dedup_by_key(|(_, itag, _)| *itag);
    versions.into_iter().map(|(url, itag, _)| (url, itag)).collect()
}

/// The smallest video with full-quality sound, for songs that come with the
/// picture included. The sound is the same in all but the two smallest.
fn pick_mixed(master: &str) -> Option<(&str, u32)> {
    let mut lines = master.lines().map(str::trim);
    let mut best = None;
    while let Some(line) = lines.next() {
        let Some(about) = line.strip_prefix("#EXT-X-STREAM-INF:") else { continue };
        let url = lines.find(|line| !line.starts_with('#'))?;
        let itag = path_value(url, "itag").and_then(|itag| itag.parse().ok());
        let size = about.split(',').find_map(|part| part.strip_prefix("BANDWIDTH=")?.parse::<u64>().ok());
        let codecs = quoted(about, "CODECS").unwrap_or_default();
        let (Some(itag), Some(size), true) = (itag, size, codecs.contains("mp4a.40")) else { continue };
        let rank = (!codecs.contains("mp4a.40.2"), size);
        if best.as_ref().is_none_or(|(known, _)| rank < *known) {
            best = Some((rank, (url, itag)));
        }
    }
    best.map(|(_, found)| found)
}

fn quoted<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let start = line.find(&format!("{key}=\""))? + key.len() + 2;
    line[start..].split('"').next()
}

fn expiry(url: &str) -> Option<SystemTime> {
    let secs = path_value(url, "expire")?.parse().ok()?;
    Some(UNIX_EPOCH + Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_are_removed_and_bare_audio_is_kept() {
        let mut tagged = b"ID3\x04\x00\x00\x00\x00\x00\x3f".to_vec();
        tagged.resize(73, 0xff);
        tagged.extend(b"audio");
        assert_eq!(without_tag(tagged.into()), "audio");
        assert_eq!(without_tag(Bytes::from_static(b"audio")), "audio");
        assert!(without_tag(Bytes::from_static(b"ID3\x04\x00\x00\x7f\x7f\x7f\x7f")).is_empty());
    }

    const PLAYLIST: &str = "https://manifest.googlevideo.com/api/manifest/hls_playlist/expire/1785600392/ei/x/id/64c1f2/itag/234/source/youtube/playlist/index.m3u8";

    #[test]
    fn the_original_language_wins_at_the_best_quality() {
        let master = "#EXTM3U\n\
            #EXT-X-MEDIA:URI=\"https://a/233\",TYPE=AUDIO,GROUP-ID=\"233\",NAME=\"Default\",DEFAULT=YES,AUTOSELECT=YES\n\
            #EXT-X-MEDIA:URI=\"https://a/dub\",TYPE=AUDIO,GROUP-ID=\"234\",LANGUAGE=\"es\",DEFAULT=NO\n\
            #EXT-X-MEDIA:URI=\"https://a/234\",TYPE=AUDIO,GROUP-ID=\"234\",LANGUAGE=\"en\",DEFAULT=YES\n\
            #EXT-X-MEDIA:URI=\"https://a/dub2\",TYPE=AUDIO,GROUP-ID=\"234\",LANGUAGE=\"fr\",DEFAULT=NO\n\
            #EXT-X-MEDIA:URI=\"https://a/subs\",TYPE=SUBTITLES,GROUP-ID=\"999\"\n";
        assert_eq!(audio_versions(master), [("https://a/234", 234), ("https://a/233", 233)]);
        assert_eq!(audio_versions("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nhttps://a/video"), []);
        assert_eq!(pick_mixed("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nhttps://a/itag/5/silent"), None);
    }

    /// Follows a song that YouTube offers in `versions`, some of them with copy
    /// protection. Returns what was chosen and which versions were looked at.
    fn choose(versions: &[(u32, bool)]) -> (Result<ResolvedStream>, Vec<String>) {
        use std::io::{BufRead, BufReader, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mut pages = vec![("/master".to_string(), "#EXTM3U\n".to_string())];
        for (itag, protected) in versions {
            let path = format!("/hls_playlist/id/x/itag/{itag}/list");
            pages[0].1 += &format!("#EXT-X-MEDIA:URI=\"{base}{path}\",TYPE=AUDIO,GROUP-ID=\"{itag}\",NAME=\"Default\",DEFAULT=YES\n");
            let key = if *protected { "#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\"" } else { "#EXT-X-VERSION:3" };
            pages.push((path, media("x").replace("#EXT-X-TARGETDURATION:6", key)));
        }
        let asked = Arc::<Mutex<Vec<String>>>::default();
        let seen = asked.clone();
        std::thread::spawn(move || for socket in listener.incoming() {
            let mut reader = BufReader::new(socket.unwrap());
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") && reader.read_until(b'\n', &mut head).unwrap() > 0 {}
            let path = String::from_utf8(head).unwrap().split(' ').nth(1).unwrap().to_string();
            let page = &pages.iter().find(|(known, _)| *known == path).unwrap().1;
            seen.lock().unwrap().extend(path_value(&path, "itag").map(String::from));
            write!(reader.get_mut(), "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len()).unwrap();
        });
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let chosen = runtime.block_on(follow(&client, &format!("{base}/master"), ResolveSource::Hls));
        let asked = asked.lock().unwrap().clone();
        (chosen, asked)
    }

    #[test]
    fn copy_protected_versions_are_passed_over() {
        // As YouTube lists "The Less I Know The Better" (PvM79DJ2PmM).
        let (chosen, asked) = choose(&[(233, false), (234, false), (235, false), (293, true), (294, true)]);
        assert_eq!(chosen.unwrap().format.itag, Some(234));
        assert_eq!(asked, ["234"], "the usual version needs no second look");

        let (chosen, asked) = choose(&[(233, false), (234, true), (294, true)]);
        assert_eq!(chosen.unwrap().format.itag, Some(233));
        assert_eq!(asked, ["234", "233"]);

        let (chosen, asked) = choose(&[(293, true), (294, true)]);
        assert_eq!(chosen.unwrap_err().to_string(), UNPLAYABLE);
        assert_eq!(asked, ["293", "294"]);

        let (chosen, _) = choose(&[]);
        assert!(chosen.unwrap_err().to_string().contains("no complete audio"));
    }

    #[test]
    fn playlists_name_their_song_and_lifetime() {
        assert!(is_playlist(PLAYLIST));
        assert_eq!(playlist_identity(PLAYLIST), Some(("64c1f2", "234")));
        assert_eq!(expiry(PLAYLIST), Some(UNIX_EPOCH + Duration::from_secs(1_785_600_392)));
        assert!(!is_playlist("https://x.googlevideo.com/videoplayback?itag=140"));
        assert!(!is_playlist("local:/hls_playlist/id/x/itag/234"));
    }

    #[test]
    fn only_a_few_playlists_are_kept() {
        let list = Arc::new(Playlist::parse(&media("signed")).unwrap());
        for i in 0..KEPT_PLAYLISTS + 2 {
            keep(&format!("kept-test-{i}"), &list);
        }
        assert!(kept("kept-test-0").is_none());
        assert_eq!(kept(&format!("kept-test-{}", KEPT_PLAYLISTS + 1)), Some(list));
        assert!(PLAYLISTS.lock().unwrap().len() <= KEPT_PLAYLISTS);
    }

    fn media(signature: &str) -> String {
        format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:6\n\
             #EXTINF:3.5,\nhttps://a/{signature}/begin/0/sq/0\n\
             #EXTINF:5.25,\r\nhttps://a/{signature}/begin/3500/sq/1\r\n\
             #EXTINF:1,\nhttps://a/{signature}/begin/8750/sq/2\n#EXT-X-ENDLIST\n"
        )
    }

    #[test]
    fn a_playlist_finds_the_segment_for_any_time() {
        let list = Playlist::parse(&media("one")).unwrap();
        assert_eq!(list.total(), Duration::from_millis(9750));
        assert_eq!(list.url(1).as_deref(), Some("https://a/one/begin/3500/sq/1"));
        assert_eq!(list.url(3), None);
        assert_eq!(list.prefix, "https://a/one/begin/", "the shared part is stored once");
        let start = |ms| list.at(Duration::from_millis(ms));
        assert_eq!(start(0), (0, Duration::ZERO));
        assert_eq!(start(3499), (0, Duration::ZERO));
        assert_eq!(start(3500), (1, Duration::from_millis(3500)));
        assert_eq!(start(8749), (1, Duration::from_millis(3500)));
        assert_eq!(start(60_000), (2, Duration::from_millis(8750)));
    }

    #[test]
    fn only_the_same_song_signed_again_matches() {
        let list = Playlist::parse(&media("one")).unwrap();
        assert!(list.matches(&Playlist::parse(&media("two")).unwrap()));
        let other = media("two").replace("5.25", "5.5");
        assert!(!list.matches(&Playlist::parse(&other).unwrap()));
    }

    /// Twelve segments of five seconds, numbered from `first`.
    fn broadcast(first: u64) -> String {
        let mut text = format!("#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXT-X-MEDIA-SEQUENCE:{first}\n");
        for number in first..first + 12 {
            text += &format!("#EXT-X-PROGRAM-DATE-TIME:2026-12-25T16:47:30.031+00:00\n#EXTINF:5.0,\nhttps://a/live/sq/{number}/file/seg.ts\n");
        }
        text
    }

    #[test]
    fn a_live_stream_starts_shortly_before_its_latest_moment() {
        let live = Playlist::parse(&broadcast(2_218_236)).unwrap();
        assert!(live.is_live());
        assert_eq!((live.first(), live.len(), live.total()), (2_218_242, 6, Duration::from_secs(30)));
        assert_eq!(live.url(0).as_deref(), Some("https://a/live/sq/2218242/file/seg.ts"));
        assert_eq!(live.numbered(2_218_242), live.url(0));
        assert_eq!((live.numbered(2_218_241), live.numbered(2_218_248)), (None, None));
        assert_eq!(live.at(Duration::ZERO), (0, Duration::ZERO));

        keep("live-test", &Arc::new(live));
        assert!(kept("live-test").is_none(), "it would be out of date");
    }

    #[test]
    fn a_live_stream_goes_on_where_it_was_unless_that_is_gone() {
        let since = |next| Playlist::read(&broadcast(100)).unwrap().since(next);
        assert_eq!((since(110).first(), since(110).len(), since(110).total()), (110, 2, Duration::from_secs(10)));
        assert_eq!((since(112).first(), since(112).len()), (112, 0), "nothing new yet");
        assert_eq!((since(101).first(), since(101).len()), (101, 11), "a pause is caught up on");
        for gone in [0, 99, 113, u64::MAX] {
            assert_eq!((since(gone).first(), since(gone).len()), (106, 6));
        }
        let over = Playlist::read(&(broadcast(100) + "#EXT-X-ENDLIST\n")).unwrap().since(111);
        assert_eq!((over.is_live(), over.first(), over.len()), (false, 111, 1));
    }

    #[test]
    fn unusable_playlists_are_refused() {
        for (text, why) in [
            ("<html>".to_string(), "unreadable"),
            (media("x").replace("#EXT-X-TARGETDURATION:6", "#EXT-X-MEDIA-SEQUENCE:x"), "unreadable"),
            (media("x").replace("#EXT-X-TARGETDURATION:6", "#EXT-X-KEY:METHOD=AES-128"), "form"),
            (media("x").replace("#EXTINF:1,", "#EXTINF:nan,"), "without times"),
            ("#EXTM3U\n#EXT-X-ENDLIST".to_string(), "empty"),
        ] {
            let error = Playlist::parse(&text).unwrap_err().to_string();
            assert!(error.contains(why), "{error}");
        }
    }

    #[test]
    #[ignore = "hits YouTube"]
    fn resolves_complete_songs_without_helpers() {
        let ids = std::env::var("MTUI_TEST_VIDEO_IDS")
            .unwrap_or_else(|_| "kJQP7kiw5Fk,VhEoCOWUtcU,ZNGqBDRJgvo,dQw4w9WgXcQ".into());
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let client = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().unwrap();
        for id in ids.split(',') {
            let started = std::time::Instant::now();
            let stream = resolve(&runtime, &client, id, &|| false).unwrap();
            println!("{id}: {} ms, itag {:?}, visitor known: {}", started.elapsed().as_millis(), stream.format.itag, visitor().is_some());
            assert!(stream.is_valid() && kept(&stream.url).is_some());
        }
    }
}
