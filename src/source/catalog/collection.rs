//! Authenticated album and playlist pages, scoped to their own track shelves.

use crate::source::{BrowseEndpoint, Track, UNKNOWN_ARTIST, catalog::home, http::Http};
use crate::runtime::config::Cookies;
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

const BROWSE_URL: &str = "https://music.youtube.com/youtubei/v1/browse";
pub(crate) const PAGE_SIZE: usize = 200;

#[derive(Debug, Clone, Default)]
pub struct Details {
    pub title: String,
    pub subtitle: String,
    pub description: String,
    pub art: Option<String>,
    /// Buys the next page, while there is one.
    pub more: Option<String>,
    /// That page could not be loaded.
    pub truncated: bool,
    /// It lists the episodes of a podcast.
    pub podcast: bool,
    /// It lists the songs of an album, which share its cover and name.
    pub album: bool,
    /// Present only for playlists YouTube Music marks editable. Entries align
    /// with the displayed tracks, including repeated video IDs.
    pub editable_entries: Option<Vec<Option<String>>>,
}

impl Details {
    pub fn noun(&self) -> &'static str {
        if self.podcast { "episodes" } else { "songs" }
    }

    /// Whether `loaded` rows, and any still to come, need more than one page on screen.
    pub fn has_pages(&self, loaded: usize) -> bool {
        loaded + usize::from(self.more.is_some()) > PAGE_SIZE
    }

    /// Adds the next page to this list and its `tracks`.
    pub fn append(&mut self, tracks: &mut Vec<Track>, more: More) {
        for (track, entry) in more.tracks {
            tracks.push(track);
            if let Some(entries) = &mut self.editable_entries { entries.push(entry); }
        }
        self.more = more.next;
    }
}

/// One further page of a list.
pub struct More {
    /// Each with its place in a playlist that can be edited.
    pub tracks: Vec<(Track, Option<String>)>,
    pub next: Option<String>,
}

pub struct Page {
    pub details: Details,
    pub tracks: Vec<Track>,
}

#[cfg(test)]
pub(crate) fn saved_cards(http: &Http, cookies: &Cookies) -> Result<Vec<home::Card>> {
    let json = home::browse(http, Some(cookies), "FEmusic_liked_playlists")?;
    let mut rows = Vec::new();
    home::collect(&json, "musicTwoRowItemRenderer", &mut rows);
    Ok(rows.into_iter().filter_map(|row|
        home::parse_card(&serde_json::json!({"musicTwoRowItemRenderer": row})))
        .filter(|card| matches!(&card.target, home::Target::Open { endpoint } if endpoint.browse_id.starts_with("VL")))
        .collect())
}

/// Reads at least `rows` rows of a list, or all of a shorter one.
pub fn fetch(http: &Http, endpoint: &BrowseEndpoint, title: &str, rows: usize) -> Result<Page> {
    let cookies = Cookies::available().ok().flatten();
    let json = home::browse_endpoint(http, cookies.as_ref(), endpoint)?;
    let mut page = parse(&json, title)?;
    if page.details.editable_entries.is_none() || find(&json, "musicPlaylistShelfRenderer").is_some() {
        page.details.more = page_continuation(&json);
    }
    let recordings = recordings(&json);
    // One page at a time in memory.
    drop(json);
    if let Some(list) = recordings.and_then(|id| home::browse(http, cookies.as_ref(), &id).ok()) {
        page.use_recordings(&list);
    }
    extend(&mut page, rows, |token| {
        home::post(http, BROWSE_URL, cookies.as_ref(), serde_json::json!({"continuation":token}))
    });
    Ok(page)
}

/// The playlist holding the recordings of the album in `json`.
///
/// An album's own page links many songs to their music video, which can be
/// minutes longer or shorter than the recording whose length it shows.
fn recordings(json: &Value) -> Option<String> {
    fn album_list(json: &Value) -> Option<&str> {
        match json {
            Value::Object(object) => object.get("playlistId").and_then(Value::as_str)
                .filter(|id| id.starts_with("OLAK5uy_"))
                .or_else(|| object.values().find_map(album_list)),
            Value::Array(items) => items.iter().find_map(album_list),
            _ => None,
        }
    }
    let header = find(json, "musicResponsiveHeaderRenderer").or_else(|| find(json, "musicDetailHeaderRenderer"))?;
    // A playlist that merely recommends an album has its own shelf.
    if find(json, "musicPlaylistShelfRenderer").is_some() { return None; }
    album_list(header).map(|id| format!("VL{id}"))
}

impl Page {
    /// Lists the songs in `json` instead, unless some of the album is missing there.
    fn use_recordings(&mut self, json: &Value) {
        let mut listed = track_contents(json).map_or_else(Vec::new, |contents| tracks(contents, &self.details.title));
        let more = page_continuation(json);
        if listed.is_empty() || listed.len() < self.tracks.len() && more.is_none() { return; }
        for ((track, _), shown) in listed.iter_mut().zip(&self.tracks) {
            if track.uploader == UNKNOWN_ARTIST {
                track.uploader.clone_from(&shown.uploader);
                track.artist_ref.clone_from(&shown.artist_ref);
                track.additional_artists.clone_from(&shown.additional_artists);
            }
        }
        self.tracks = listed.into_iter().map(|(track, _)| track).collect();
        self.details.more = more;
    }
}

/// Reads the next page of the list called `title`.
pub fn more(http: &Http, token: &str, title: &str) -> Result<More> {
    let cookies = Cookies::available().ok().flatten();
    let json = home::post(http, BROWSE_URL, cookies.as_ref(), serde_json::json!({"continuation":token}))?;
    let more = parse_more(&json, title).context("Could not read the rest of the list")?;
    ensure!(more.next.as_deref() != Some(token), "Could not read the rest of the list");
    Ok(more)
}

fn parse_more(json: &Value, title: &str) -> Option<More> {
    let contents = track_contents(json).filter(|contents| contents.is_array())?;
    Some(More { tracks: tracks(contents, title), next: page_continuation(json) })
}

// Provider batches need not align with the 200-row pages in the UI.
fn extend(page: &mut Page, rows: usize, mut next: impl FnMut(&str) -> Result<Value>) {
    let mut seen = std::collections::HashSet::new();
    while page.tracks.len() < rows && let Some(token) = page.details.more.clone() {
        let json = if seen.insert(token.clone()) { next(&token).ok() } else { None };
        let Some(more) = json.and_then(|json| parse_more(&json, &page.details.title)) else {
            page.details.truncated = true;
            break;
        };
        page.details.append(&mut page.tracks, more);
    }
}

pub(crate) fn download_tracks(endpoint: &BrowseEndpoint) -> Result<Vec<Track>> {
    let page = fetch(&Http::new()?, endpoint, "Playlist", usize::MAX)?;
    if page.details.more.is_some() || page.tracks.is_empty() {
        bail!("Could not read the complete track list");
    }
    Ok(page.tracks)
}

fn find<'a>(json: &'a Value, key: &str) -> Option<&'a Value> {
    match json {
        Value::Object(object) => object
            .get(key)
            .or_else(|| object.values().find_map(|value| find(value, key))),
        Value::Array(items) => items.iter().find_map(|value| find(value, key)),
        _ => None,
    }
}

fn track_contents(json: &Value) -> Option<&Value> {
    for key in [
        "musicPlaylistShelfRenderer",
        "musicPlaylistShelfContinuation",
        "musicShelfContinuation",
    ] {
        if let Some(shelf) = find(json, key) {
            return shelf.get("contents");
        }
    }
    if let Some(action) = find(json, "appendContinuationItemsAction") {
        return action.get("continuationItems");
    }
    // Albums use a musicShelfRenderer beneath their detail header.
    find(json, "musicShelfRenderer").and_then(|shelf| shelf.get("contents"))
}

fn is_episode(item: &Value) -> bool {
    item.get("musicMultiRowListItemRenderer").is_some()
}

/// The rows of the collection called `title`, which only episodes do not name.
fn tracks(contents: &Value, title: &str) -> Vec<(Track, Option<String>)> {
    contents
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            if is_episode(item) {
                return Some((Track { uploader: title.to_owned(), ..home::parse_card(item)?.track()? }, None));
            }
            let row = item.get("musicResponsiveListItemRenderer")?;
            if row["musicItemRendererDisplayPolicy"].as_str() == Some("MUSIC_ITEM_RENDERER_DISPLAY_POLICY_GREY_OUT") {
                return None;
            }
            let track = home::parse_row(row)?;
            let from_menu = || row.pointer("/menu/menuRenderer/items")?.as_array()?.iter()
                .filter_map(|item| item.pointer("/menuServiceItemRenderer/serviceEndpoint/playlistEditEndpoint/actions")?.as_array())
                .flatten()
                .find(|action| action["action"] == "ACTION_REMOVE_VIDEO" && action["removedVideoId"] == track.id)
                .and_then(|action| action["setVideoId"].as_str());
            let entry = row.pointer("/playlistItemData/playlistSetVideoId").and_then(Value::as_str)
                .or_else(from_menu).filter(|id| !id.is_empty()).map(str::to_owned);
            Some((track, entry))
        })
        .collect()
}

fn continuation(contents: &Value) -> Option<String> {
    let renderer = contents
        .as_array()?
        .last()?
        .get("continuationItemRenderer")?;
    find(renderer, "continuationCommand")?
        .get("token")?
        .as_str()
        .map(str::to_owned)
}

pub(in crate::source) fn contains_video(json: &Value, video_id: &str) -> bool {
    track_contents(json).and_then(Value::as_array).is_some_and(|items| items.iter().any(|item| {
        let row = &item["musicResponsiveListItemRenderer"];
        row.pointer("/playlistItemData/videoId").and_then(Value::as_str)
            .or_else(|| row.pointer("/navigationEndpoint/watchEndpoint/videoId").and_then(Value::as_str)) == Some(video_id)
    }))
}

pub(in crate::source) fn page_continuation(json: &Value) -> Option<String> {
    if let Some(token) = track_contents(json).and_then(continuation) { return Some(token); }
    // Older responses put the token beside contents, rather than in a final
    // continuationItemRenderer. Scope it to the track shelf, not suggestions.
    ["musicPlaylistShelfRenderer", "musicPlaylistShelfContinuation", "musicShelfContinuation", "musicShelfRenderer"]
        .into_iter().filter_map(|key| find(json, key))
        .find_map(|shelf| shelf.get("continuations")?.as_array()?.iter().find_map(|item|
            item.pointer("/nextContinuationData/continuation")
                .or_else(|| item.pointer("/reloadContinuationData/continuation"))?
                .as_str().map(str::to_owned)))
}

fn text(value: &Value) -> String {
    value
        .get("runs")
        .and_then(home::runs_text)
        .or_else(|| {
            value
                .get("simpleText")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

fn parse(json: &Value, fallback: &str) -> Result<Page> {
    if json.get("error").is_some() {
        bail!("YouTube Music could not open this collection. Check your sign-in and try again.");
    }
    let header = find(json, "musicResponsiveHeaderRenderer")
        .or_else(|| find(json, "musicDetailHeaderRenderer"));
    let editable = find(json, "musicEditablePlaylistDetailHeaderRenderer").is_some();
    let contents = if editable {
        find(json, "musicPlaylistShelfRenderer").and_then(|shelf| shelf.get("contents"))
    } else {
        track_contents(json)
    };
    if contents.is_none() && !editable {
        bail!("This collection is unavailable. It may be private, removed, or require sign-in.");
    }
    let header = header.unwrap_or(&Value::Null);
    let title = Some(text(&header["title"])).filter(|title| !title.is_empty()).unwrap_or_else(|| fallback.to_owned());
    let podcast = contents.and_then(Value::as_array).is_some_and(|items| items.iter().any(is_episode));
    let album = recordings(json).is_some();
    let credit = &header["straplineTextOne"];
    let maker = if podcast || album { text(credit) } else { String::new() };
    // An album is as long as its songs, which the page counts itself.
    let size = if album { String::new() } else { text(&header["secondSubtitle"]) };
    let subtitle = [maker.clone(), text(&header["subtitle"]), size]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" • ");
    let description = find(&header["description"], "description")
        .map(text)
        .unwrap_or_else(|| text(&header["description"]));
    let tracks = contents.map_or_else(Vec::new, |contents| tracks(contents, &title));
    let (mut tracks, entries): (Vec<Track>, _) = tracks.into_iter().unzip();
    if album && !maker.is_empty() {
        // Songs name their artist only where it is not the album's.
        for track in tracks.iter_mut().filter(|track| track.uploader == UNKNOWN_ARTIST) {
            track.uploader.clone_from(&maker);
            track.artist_ref = home::artist_ref(&credit["runs"]);
            track.additional_artists = home::additional_artists(credit.get("runs"));
        }
    }
    Ok(Page {
        details: Details {
            title,
            subtitle,
            description: description.chars().take(600).collect(),
            art: home::art_url(header.get("thumbnail")),
            more: None,
            truncated: false,
            podcast,
            album,
            editable_entries: editable.then_some(entries),
        },
        tracks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn row(id: &str) -> Value {
        json!({"musicResponsiveListItemRenderer":{
        "playlistItemData":{"videoId":id},"flexColumns":[
            {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Track"}]}}},
            {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Artist"}]}}}
        ]}})
    }
    #[test]
    fn a_list_is_read_one_page_at_a_time() {
        let runs = |text: &str| json!({"runs": [{"text": text}]});
        let episode = |id: String| json!({"musicMultiRowListItemRenderer": {
            "title": runs(&id), "subtitle": runs("5d ago"), "onTap": {"watchEndpoint": {"videoId": id}},
            "playbackProgress": {"musicPlaybackProgressRenderer": {"durationText": runs("45 min")}}
        }});
        let next = |key: usize| json!([{"nextContinuationData": {"continuation": key.to_string()}}]);
        let first = json!({
            "musicResponsiveHeaderRenderer": {"title": runs("The Show"), "straplineTextOne": runs("Its maker")},
            "musicShelfRenderer": {"contents": [episode("first".into())], "continuations": next(0)}
        });
        for (rows, listed, more, reads) in [(1, 1, Some("0"), 0), (2, 101, Some("1"), 1), (150, 201, Some("2"), 2), (usize::MAX, 301, None, 3)] {
            let mut page = parse(&first, "Podcast").unwrap();
            page.details.more = page_continuation(&first);
            let mut read = 0;
            extend(&mut page, rows, |key| {
                read += 1;
                let at: usize = key.parse()?;
                let rows: Vec<_> = (0..100).map(|index| episode(format!("{at}-{index}"))).collect();
                let more = if at < 2 { next(at + 1) } else { json!([]) };
                Ok(json!({"continuationContents": {"musicShelfContinuation": {"contents": rows, "continuations": more}}}))
            });
            let details = &page.details;
            assert_eq!((page.tracks.len(), details.more.as_deref(), read, details.truncated), (listed, more, reads, false));
            assert_eq!((details.noun(), details.title.as_str(), details.subtitle.as_str()), ("episodes", "The Show", "Its maker"));
            assert!(page.tracks.iter().all(|track| track.uploader == "The Show" && track.duration.is_some()));
        }
        assert_eq!(parse(&json!({"musicShelfRenderer": {"contents": [row("song")]}}), "Album").unwrap().details.noun(), "songs");
    }

    #[test]
    fn an_album_lists_its_recordings_and_artist() {
        let artist = |name: &str| json!({"text": name, "navigationEndpoint": {"browseEndpoint": {"browseId": "UCband",
            "browseEndpointContextSupportedConfigs": {"browseEndpointContextMusicConfig": {"pageType": "MUSIC_PAGE_TYPE_ARTIST"}}}}});
        let song = |id: &str, credit: Value| {
            let mut item = row(id);
            *item.pointer_mut("/musicResponsiveListItemRenderer/flexColumns/1/musicResponsiveListItemFlexColumnRenderer/text").unwrap() = credit;
            item
        };
        let runs = |text: &str| json!({"runs": [{"text": text}]});
        let album = json!({
            "musicResponsiveHeaderRenderer": {
                "title": runs("Record"), "straplineTextOne": {"runs": [artist("Band")]},
                "subtitle": runs("Album • 2015"), "secondSubtitle": runs("2 songs • 7 minutes"),
                "buttons": [{"musicPlayButtonRenderer": {"playNavigationEndpoint": {"watchPlaylistEndpoint": {"playlistId": "OLAK5uy_record"}}}}]
            },
            "musicShelfRenderer": {"contents": [song("video", json!({})), song("guest", runs("Band & Guest"))]}
        });
        let listing = |page: &Page| page.tracks.iter().map(|track| (track.id.clone(), track.uploader.clone())).collect::<Vec<_>>();
        let own = [("video", "Band"), ("guest", "Band & Guest")].map(|(id, name)| (id.to_owned(), name.to_owned()));
        let list = |rows: Value| json!({"musicPlaylistShelfRenderer": {"contents": rows}});

        assert_eq!(recordings(&album).as_deref(), Some("VLOLAK5uy_record"));
        let mut page = parse(&album, "Album").unwrap();
        assert!(page.details.album);
        assert_eq!(page.details.subtitle, "Band • Album • 2015");
        assert_eq!(listing(&page), own);
        assert_eq!(page.tracks[0].artist_ref.as_ref().unwrap().endpoint.browse_id, "UCband");

        // A list without some of the songs, or without any, is no replacement.
        for rows in [json!([]), json!([song("audio", runs("Band"))])] {
            page.use_recordings(&list(rows));
            assert_eq!(listing(&page), own);
        }
        page.use_recordings(&list(json!([song("audio", json!({})), song("audio-guest", runs("Band & Guest"))])));
        assert_eq!(listing(&page), [("audio", "Band"), ("audio-guest", "Band & Guest")].map(|(id, name)| (id.to_owned(), name.to_owned())));
        assert!(page.tracks[0].artist_ref.is_some() && page.details.more.is_none());

        // Playlists keep their own songs, whatever else their page mentions.
        let mut playlist = album.clone();
        playlist["musicPlaylistShelfRenderer"] = json!({"contents": [row("song")]});
        assert_eq!(recordings(&playlist), None);
        assert!(!parse(&playlist, "Playlist").unwrap().details.album);
    }

    #[test]
    #[ignore = "read-only live YouTube Music album pages"]
    fn live_albums_list_their_recordings() {
        let http = Http::new().unwrap();
        let currents = BrowseEndpoint::new("MPREb_AjwAqo5hI0U");
        let shown = parse(&home::browse_endpoint(&http, None, &currents).unwrap(), "Album").unwrap();
        let started = std::time::Instant::now();
        let page = fetch(&http, &currents, "Album", 1).unwrap();
        println!("{} ({}) in {:?}, cover={}", page.details.title, page.details.subtitle, started.elapsed(), page.details.art.is_some());
        for (track, before) in page.tracks.iter().zip(&shown.tracks) {
            println!("{} {} | {} | {:?} | {} | was {}", track.id, track.title, track.uploader, track.album, track.duration_str(), before.id);
        }
        assert!(page.details.album && page.details.subtitle.starts_with("Tame Impala • Album"));
        assert_eq!(page.tracks.len(), 13);
        assert!(page.tracks.iter().all(|track| track.uploader == "Tame Impala" && track.artist_ref.is_some()));
        assert!(page.tracks.iter().zip(&shown.tracks).any(|(track, before)| track.id != before.id));
        assert_eq!(download_tracks(&currents).unwrap().iter().map(|track| &track.id).collect::<Vec<_>>(),
            page.tracks.iter().map(|track| &track.id).collect::<Vec<_>>());
    }

    #[test]
    #[ignore = "read-only live YouTube Music podcast and playlist pages"]
    fn live_long_lists_open_one_page_at_a_time() {
        use crate::source::catalog::search;
        let http = Http::new().unwrap();
        for (query, filter, podcast) in [
            ("lex fridman podcast", search::Filter::All, true), ("the joe rogan experience", search::Filter::All, true),
            ("top 500 songs of all time", search::Filter::Playlists, false),
        ] {
            let items = search::fetch(&http, query, filter, 60).unwrap();
            let mut lists = items.iter().filter(|item| item.label() == if podcast { "Podcast" } else { "Playlist" });
            let (mut page, opened) = lists.find_map(|item| {
                let home::Target::Open { endpoint } = &item.card.target else { return None; };
                let started = std::time::Instant::now();
                let page = fetch(&http, endpoint, &item.card.title, 1).unwrap();
                page.details.more.is_some().then(|| (page, started.elapsed()))
            }).expect("no long list found");
            let first = page.tracks.len();
            let started = std::time::Instant::now();
            for _ in 0..3 {
                let Some(token) = page.details.more.clone() else { break; };
                let next = more(&http, &token, &page.details.title).unwrap();
                assert!(!next.tracks.is_empty());
                page.details.append(&mut page.tracks, next);
            }
            let ids: std::collections::HashSet<_> = page.tracks.iter().map(|track| &track.id).collect();
            println!("{} ({}): {first} {} in {opened:?}, {} after more pages in {:?}, {} different", page.details.title,
                page.details.subtitle, page.details.noun(), page.tracks.len(), started.elapsed(), ids.len());
            assert_eq!(page.details.podcast, podcast);
            assert!(first <= 100 && page.tracks.len() > first && ids.len() * 10 > page.tracks.len() * 9);
        }
    }

    #[test]
    fn provider_pages_are_independent_of_display_pages() {
        let rows: Vec<_> = (0..230).map(|i| row(&i.to_string())).collect();
        let mut page = parse(&json!({"musicEditablePlaylistDetailHeaderRenderer": {},
            "musicPlaylistShelfRenderer":{"contents":rows}}), "Playlist").unwrap();
        page.details.more = Some("1".into());
        extend(&mut page, usize::MAX, |key| {
            let i: usize = key.parse()?;
            let mut batch = vec![row(key); 21];
            if i < 10 {
                batch.push(json!({"continuationItemRenderer":{"continuationCommand":{"token":(i+1).to_string()}}}));
            }
            Ok(json!({"appendContinuationItemsAction":{"continuationItems":batch}}))
        });
        assert_eq!(page.tracks.len(), 440);
        assert_eq!(page.tracks[229].id, "229");
        assert_eq!(page.tracks[439].id, "10");
        assert_eq!(page.details.editable_entries.as_ref().unwrap().len(), 440);
        assert!(!page.details.truncated);
        page.details.more = Some("loop".into());
        extend(&mut page, usize::MAX, |_| Ok(json!({"musicShelfContinuation":{
            "contents":[], "continuations":[{"nextContinuationData":{"continuation":"loop"}}]}})));
        assert!(page.details.truncated);
    }

    #[test]
    fn private_owned_page_keeps_header_and_ignores_suggestions() {
        let page = json!({"contents":{"musicEditablePlaylistDetailHeaderRenderer":{"header":{
            "musicResponsiveHeaderRenderer":{"title":{"runs":[{"text":"My playlist"}]},"subtitle":{"runs":[{"text":"Private • Me"}]}}
        }},"musicPlaylistShelfRenderer":{"contents":[row("real")]},
        "musicShelfRenderer":{"contents":[row("suggestion")]}}});
        let parsed = parse(&page, "Fallback").unwrap();
        assert_eq!(parsed.details.title, "My playlist");
        assert_eq!(parsed.tracks.len(), 1);
        assert_eq!(parsed.tracks[0].id, "real");
    }
    #[test]
    fn empty_collection_is_a_page_but_unavailable_collection_is_an_error() {
        assert!(
            parse(
                &json!({"musicPlaylistShelfRenderer":{"contents":[]}}),
                "Empty"
            )
            .unwrap()
            .tracks
            .is_empty()
        );
        assert!(parse(&json!({"contents":{}}), "Gone").is_err());
    }
    #[test]
    fn continuation_keeps_order_and_repeated_tracks() {
        let contents = json!([row("same"),row("same"),{"continuationItemRenderer":{"continuationEndpoint":{
            "commandExecutorCommand":{"commands":[{"continuationCommand":{"token":"next"}}]}
        }}}]);
        assert_eq!(tracks(&contents, "").len(), 2);
        assert_eq!(continuation(&contents).as_deref(), Some("next"));
        let json = json!({"onResponseReceivedActions":[{"appendContinuationItemsAction":{"continuationItems":contents}}]});
        assert_eq!(tracks(track_contents(&json).unwrap(), "").len(), 2);
    }

    #[test]
    fn editable_playlist_keeps_distinct_entry_ids_for_duplicate_songs() {
        let mut first = row("same");
        first["musicResponsiveListItemRenderer"]["playlistItemData"]["playlistSetVideoId"] = json!("first");
        let mut second = row("same");
        second["musicResponsiveListItemRenderer"]["menu"]["menuRenderer"]["items"] = json!([
            {"menuServiceItemRenderer":{"serviceEndpoint":{"playlistEditEndpoint":{"actions":[
                {"action":"ACTION_REMOVE_VIDEO","removedVideoId":"same","setVideoId":"second"}
            ]}}}}
        ]);
        let page = parse(&json!({
            "musicEditablePlaylistDetailHeaderRenderer": {},
            "musicPlaylistShelfRenderer": {"contents":[first, second]}
        }), "Playlist").unwrap();
        assert_eq!(page.tracks.len(), 2);
        assert_eq!(page.details.editable_entries, Some(vec![Some("first".into()), Some("second".into())]));
    }

    #[test]
    fn legacy_continuation_is_read_from_the_track_shelf() {
        let json = json!({"musicPlaylistShelfRenderer":{"contents":[row("first")],
            "continuations":[{"nextContinuationData":{"continuation":"tracks-next"}}]},
            "musicShelfRenderer":{"contents":[row("suggested")],
            "continuations":[{"nextContinuationData":{"continuation":"suggestions-next"}}]}});
        assert_eq!(page_continuation(&json).as_deref(), Some("tracks-next"));
    }

    #[test]
    #[ignore = "reads saved playlists from the live signed-in account; never writes history"]
    fn saved_playlists_against_the_live_api() {
        let cookies = Cookies::available()
            .expect("saved session should load")
            .expect("sign in before this check");
        let http = Http::new().unwrap();
        let json = home::browse(&http, Some(&cookies), "FEmusic_liked_playlists").unwrap();
        let mut renderers = Vec::new();
        home::collect(&json, "musicTwoRowItemRenderer", &mut renderers);
        let cards: Vec<_> = renderers
            .iter()
            .filter_map(|row| home::parse_card(&serde_json::json!({"musicTwoRowItemRenderer":row})))
            .collect();
        let endpoints: Vec<_> = cards
            .iter()
            .filter_map(|card| match &card.target {
                home::Target::Open { endpoint } if endpoint.browse_id.starts_with("VL") => {
                    Some(endpoint)
                }
                _ => None,
            })
            .collect();
        assert!(
            !endpoints.is_empty(),
            "signed-in library did not return saved playlists"
        );
        for endpoint in endpoints.into_iter().take(3) {
            let page =
                fetch(&http, endpoint, "Saved playlist", usize::MAX).expect("saved playlist should load");
            println!(
                "Saved playlist: {} tracks, cover={}, metadata={}, bounded={}",
                page.tracks.len(),
                page.details.art.is_some(),
                !page.details.subtitle.is_empty(),
                page.details.truncated
            );
            assert!(!page.details.title.is_empty());
        }
    }
}
