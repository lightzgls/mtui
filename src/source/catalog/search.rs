//! Typed YouTube Music search. Browse targets never become fake playable tracks.

use std::collections::HashSet;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::source::{Track, UNKNOWN_ARTIST};
use crate::source::catalog::home::{self, Card, Target};
use crate::source::http::Http;
use crate::source::youtube::innertube::{flex_runs, parse_duration};
use crate::runtime::config::Cookies;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    All,
    Songs,
    Artists,
    Albums,
    Playlists,
    Videos,
}

impl Filter {
    pub const ALL: [Self; 6] = [
        Self::All,
        Self::Songs,
        Self::Artists,
        Self::Albums,
        Self::Playlists,
        Self::Videos,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Songs => "Songs",
            Self::Artists => "Artists",
            Self::Albums => "Albums",
            Self::Playlists => "Playlists",
            Self::Videos => "Videos",
        }
    }

    fn params(self) -> Option<String> {
        // Music web search protobuf parameters, also documented by ytmusicapi.
        let field = match self {
            Self::All => return None,
            Self::Playlists => return Some("Eg-KAQwIABAAGAAgACgBMABqChAEEAMQCRAFEAo%3D".into()),
            Self::Songs => "II",
            Self::Artists => "Ig",
            Self::Albums => "IY",
            Self::Videos => "IQ",
        };
        Some(format!("EgWKAQ{field}AWoMEA4QChADEAQQCRAF"))
    }
}

#[derive(Debug, Clone)]
pub struct Item {
    pub card: Card,
    pub kind: Filter,
    pub track: Option<Track>,
    /// On air right now, so it plays without an end.
    pub live: bool,
}

impl Item {
    /// What it is, in YouTube Music's own word where it gives one: a filter
    /// also covers singles, audiobooks, charts and the like.
    pub fn label(&self) -> &str {
        match &self.card.target {
            // The playlist filter finds podcasts too, without saying so.
            Target::Open { endpoint } if endpoint.browse_id.starts_with("MPSP") => "Podcast",
            _ => self.card.kind().unwrap_or(self.kind.label().trim_end_matches('s')),
        }
    }
}

pub fn fetch(http: &Http, query: &str, filter: Filter, limit: usize) -> Result<Vec<Item>> {
    let cookies = Cookies::available().ok().flatten();
    let mut items = fetch_category(http, cookies.as_ref(), query, filter, limit)?;
    if filter == Filter::All {
        // Music sometimes serves only a top artist and songs in its generic
        // response. Fill the missing categories from its real filtered search.
        let categories: Vec<_> = Filter::ALL.into_iter().skip(1)
            .filter(|category| !items.iter().any(|item| item.kind == *category && !matches!(item.label(), "Podcast" | "Episode")))
            .collect();
        if items.len() < limit && !categories.is_empty() {
            let requests = categories.iter().map(|category|category_request(http, cookies.as_ref(), query, *category)).collect::<Result<Vec<_>>>()?;
            let results = http.send_many(requests, |index, status, raw| {
                if !(200..300).contains(&status) { bail!("optional search category refused: HTTP {status}"); }
                Ok(parse(&crate::source::http::json::page(raw)?, categories[index], 5))
            })?;
            let mut seen: HashSet<_> = items.iter().map(|item|item.card.art_key().to_string()).collect();
            for more in results.into_iter().flatten() {
                items.extend(more.into_iter().filter(|item|seen.insert(item.card.art_key().to_string()))
                    .take(limit.saturating_sub(items.len())));
            }
        }
    }
    Ok(items)
}

fn fetch_category(
    http: &Http,
    cookies: Option<&Cookies>,
    query: &str,
    filter: Filter,
    limit: usize,
) -> Result<Vec<Item>> {
    let request = category_request(http, cookies, query, filter)?;
    let (status, page) = http.read_page(request, &[])?;
    if !(200..300).contains(&status) {
        bail!("YouTube Music search refused the request: HTTP {status}");
    }
    Ok(parse(&page?, filter, limit))
}

fn category_request(http: &Http, cookies: Option<&Cookies>, query: &str, filter: Filter) -> Result<reqwest::RequestBuilder> {
    let mut body = json!({"query": query});
    if let Some(params) = filter.params() {
        body["params"] = params.into();
    }
    Ok(home::post_request_as(
        http,
        "https://music.youtube.com/youtubei/v1/search",
        cookies,
        crate::source::youtube::innertube::MUSIC_CLIENT_VERSION,
        body,
    )?
    .timeout(std::time::Duration::from_secs(5)))
}

fn classify(card: &Card, category: &str) -> Filter {
    match &card.target {
        Target::Artist { .. } => Filter::Artists,
        Target::Open { endpoint } => {
            if endpoint.browse_id.starts_with("MPRE") || category.contains("Album") {
                Filter::Albums
            } else {
                Filter::Playlists
            }
        }
        Target::Play { .. } => {
            if category.contains("Video") || card.kind() == Some("Video") {
                Filter::Videos
            } else {
                Filter::Songs
            }
        }
    }
}

fn is_live(badges: &Value) -> bool {
    badges.as_array().is_some_and(|badges| badges.iter().any(|badge| badge.get("liveBadgeRenderer").is_some()))
}

fn item(raw: &Value, category: &str) -> Option<Item> {
    let card = home::parse_card(raw)?;
    let kind = classify(&card, category);
    let mut track = card.track();
    if let Some(track) = track.as_mut() {
        let row = &raw["musicResponsiveListItemRenderer"];
        if let Some(runs) = flex_runs(row, 1).and_then(Value::as_array) {
            // Ignore type/year/view-count metadata; use canonical linked names.
            if let Some(artist) = &card.artist_ref {
                track.uploader = crate::source::artist_byline(&artist.name, Some(artist), &card.additional_artists);
            }
            track.album = runs.iter().find_map(|run| {
                let id = run
                    .pointer("/navigationEndpoint/browseEndpoint/browseId")?
                    .as_str()?;
                id.starts_with("MPRE")
                    .then(|| run["text"].as_str().unwrap_or_default().to_string())
            });
        }
        track.duration = card.duration.or_else(|| {
            card.subtitle
                .split('•')
                .map(str::trim)
                .find_map(parse_duration)
        });
    }
    let live = is_live(&raw["musicResponsiveListItemRenderer"]["badges"]);
    Some(Item { card, kind, track, live })
}

pub(in crate::source) fn parse(json: &Value, filter: Filter, limit: usize) -> Vec<Item> {
    // Walk only search sections, never menu suggestions or unrelated renderers.
    fn visit(value: &Value, items: &mut Vec<Item>) {
        if let Some(shelf) = value.get("musicShelfRenderer") {
            let title = shelf
                .pointer("/title/runs")
                .and_then(home::runs_text)
                .unwrap_or_default();
            if let Some(rows) = shelf["contents"].as_array() {
                items.extend(rows.iter().filter_map(|row| item(row, &title)));
            }
            return;
        }
        if let Some(rows) = value.pointer("/itemSectionRenderer/contents").and_then(Value::as_array) {
            // Most of a mixed search: each result stands in a section of its own.
            for row in rows {
                match item(row, "") {
                    Some(item) => items.push(item),
                    None => visit(row, items),
                }
            }
            return;
        }
        if let Some(top) = value.get("musicCardShelfRenderer") {
            // Normalize the top-result hero into the same card parser.
            let mut hero = top.clone();
            let endpoint = top
                .pointer("/title/runs/0/navigationEndpoint")
                .or_else(|| top.get("onTap"));
            if let Some(endpoint) = endpoint {
                hero["navigationEndpoint"] = endpoint.clone();
            }
            hero["thumbnailRenderer"] = top["thumbnail"].clone();
            let mut artist = None;
            if let Some(card) = home::parse_card(&json!({"musicTwoRowItemRenderer": hero})) {
                if let Target::Artist { artist: named } = &card.target {
                    artist = Some(named.clone());
                }
                let kind = classify(&card, "");
                let track = card.track();
                items.push(Item { card, kind, track, live: is_live(&top["subtitleBadges"]) });
            }
            if let Some(rows) = top["contents"].as_array() {
                items.extend(rows.iter().filter_map(|row| {
                    let mut item = item(row, "")?;
                    // An artist's own songs come without a name.
                    if let (Some(artist), Some(track)) = (&artist, item.track.as_mut())
                        && track.uploader == UNKNOWN_ARTIST
                    {
                        item.card.credit(artist);
                        track.uploader = artist.name.clone();
                        track.artist_ref = Some(artist.clone());
                    }
                    Some(item)
                }));
            }
            return;
        }
        match value {
            Value::Object(map) => {
                for child in map.values() {
                    visit(child, items);
                }
            }
            Value::Array(array) => {
                for child in array {
                    visit(child, items);
                }
            }
            _ => {}
        }
    }
    let mut items = Vec::new();
    visit(&json["contents"], &mut items);
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|item| filter == Filter::All || item.kind == filter)
        .filter(|item| seen.insert(item.card.art_key().to_owned()))
        .take(limit)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_results_keep_browse_routes_and_playable_ids_separate() {
        let row = |name: &str, endpoint: Value| {
            json!({"musicResponsiveListItemRenderer": {
                "navigationEndpoint": endpoint,
                "flexColumns": [{"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": name}]}}}]
            }})
        };
        let data = json!({"contents": [{"musicShelfRenderer": {"contents": [
            row("artist", json!({"browseEndpoint": {"browseId":"UCartist", "browseEndpointContextSupportedConfigs":{"browseEndpointContextMusicConfig":{"pageType":"MUSIC_PAGE_TYPE_ARTIST"}}}})),
            row("album", json!({"browseEndpoint": {"browseId":"MPREalbum", "params":"opaque"}})),
            row("playlist", json!({"browseEndpoint": {"browseId":"VLplaylist"}})),
            row("song", json!({"watchEndpoint": {"videoId":"song1234567"}}))
        ]}}]});
        let items = parse(&data, Filter::All, 60);
        assert_eq!(items.len(), 4);
        assert_eq!(items.iter().filter(|item| item.track.is_some()).count(), 1);
        assert_eq!(parse(&data, Filter::Albums, 20).len(), 1);
        assert!(
            matches!(&items[1].card.target, Target::Open { endpoint } if endpoint.params.as_deref() == Some("opaque"))
        );
    }

    #[test]
    fn song_metadata_uses_linked_artist_and_album_runs() {
        let column = |runs: Value| {
            json!({"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": runs}}})
        };
        let song = json!({"musicResponsiveListItemRenderer": {
            "playlistItemData": {"videoId": "JhulBGMA7G4"},
            "flexColumns": [
                column(json!([{"text": "Get Lucky"}])),
                column(json!([
                    {"text": "Daft Punk", "navigationEndpoint": {"browseEndpoint": {
                        "browseId": "UCdaft",
                        "browseEndpointContextSupportedConfigs": {
                            "browseEndpointContextMusicConfig": {"pageType": "MUSIC_PAGE_TYPE_ARTIST"}
                        }
                    }}},
                    {"text": " • Pharrell Williams • "},
                    {"text": "Random Access Memories", "navigationEndpoint": {
                        "browseEndpoint": {"browseId": "MPREalbum"}
                    }},
                    {"text": " • 6:10"}
                ]))
            ]
        }});
        let track = item(&song, "Songs").unwrap().track.unwrap();
        assert_eq!(track.uploader, "Daft Punk");
        assert_eq!(track.artist_ref.unwrap().endpoint.browse_id, "UCdaft");
        assert_eq!(track.album.as_deref(), Some("Random Access Memories"));
        assert_eq!(track.duration, Some(std::time::Duration::from_secs(370)));
    }

    #[test]
    fn a_mixed_search_reads_every_section_and_names_each_kind() {
        let column = |text: &str| json!({"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": [{"text": text}]}}});
        let browse = |id: &str| json!({"browseEndpoint": {"browseId": id}});
        let section = |details: &str, endpoint: Value| json!({"itemSectionRenderer": {"contents": [
            {"musicResponsiveListItemRenderer": {"navigationEndpoint": endpoint, "flexColumns": [column("Title"), column(details)]}}
        ]}});
        let data = json!({"contents": [
            section("Podcast • Lex Fridman", browse("MPSPone")),
            section("Lex Fridman", browse("MPSPtwo")),
            section("Episode • 5d ago • Lex Fridman Podcast", browse("MPEDGhu6Od2nCuA")),
            section("Song • Radiohead • 4:22", json!({"watchEndpoint": {"videoId": "song1234567"}})),
            section("Video • Radiohead • 2M views", json!({"watchEndpoint": {"videoId": "video123456"}})),
            section("Single • Radiohead • 2016", browse("MPREsingle")),
            section("Audiobook • 2021", browse("MPREbook")),
            section("Chart • YouTube Charts", browse("VLchart")),
            section("Profile • @someone", browse("UCprofile")),
            {"itemSectionRenderer": {"contents": [{"didYouMeanRenderer": {}}]}}
        ]});
        let items = parse(&data, Filter::All, 60);
        let labels: Vec<_> = items.iter().map(|item| (item.label(), item.track.is_some())).collect();
        assert_eq!(labels, [
            ("Podcast", false), ("Podcast", false), ("Episode", true), ("Song", true), ("Video", true),
            ("Single", false), ("Audiobook", false), ("Chart", false), ("Profile", false),
        ]);
        assert_eq!(items[3].track.as_ref().unwrap().uploader, "Radiohead");
        assert_eq!(parse(&data, Filter::Videos, 60).len(), 1);
    }

    /// YouTube Music sends these as "Song • 3:38": the length is not an artist,
    /// and the name is only in the result above them.
    #[test]
    fn songs_under_an_artist_result_are_credited_to_them() {
        let runs = |text: &str| json!({"runs": [{"text": text}]});
        let column = |text: &str| json!({"musicResponsiveListItemFlexColumnRenderer": {"text": runs(text)}});
        let card = |page: &str, id: &str, subtitle: &str| {
            let data = json!({"contents": [{"musicCardShelfRenderer": {
                "title": {"runs": [{"text": "Nujabes", "navigationEndpoint": {"browseEndpoint": {
                    "browseId": id,
                    "browseEndpointContextSupportedConfigs": {"browseEndpointContextMusicConfig": {"pageType": page}}
                }}}]},
                "subtitle": runs(subtitle),
                "contents": [{"musicResponsiveListItemRenderer": {
                    "playlistItemData": {"videoId": "song1234567"},
                    "flexColumns": [column("silver morning"), column("Song • 3:38"), column("2.2M plays")]
                }}]
            }}]});
            parse(&data, Filter::Songs, 20).remove(0)
        };
        let song = card("MUSIC_PAGE_TYPE_ARTIST", "UCnujabes", "Artist • 42.4M monthly audience");
        let track = song.track.unwrap();
        assert_eq!((track.uploader.as_str(), song.card.detail().contains("Nujabes")), ("Nujabes", true));
        assert_eq!(track.artist_ref.unwrap().endpoint.browse_id, "UCnujabes");
        assert_eq!(song.card.duration, Some(std::time::Duration::from_secs(218)));
        // Under an album there is nobody to name, and still no length as a name.
        let song = card("MUSIC_PAGE_TYPE_ALBUM", "MPREalbum", "Album • Nujabes • 2005");
        assert_eq!(song.track.unwrap().uploader, UNKNOWN_ARTIST);
        assert_eq!(song.card.type_name(), "Song");
    }

    #[test]
    fn only_results_with_a_live_badge_are_live() {
        let runs = |text: &str| json!({"runs": [{"text": text}]});
        let row = |id: &str, badges: Value| {
            json!({"musicResponsiveListItemRenderer": {
                "playlistItemData": {"videoId": id},
                "badges": badges,
                "flexColumns": [{"musicResponsiveListItemFlexColumnRenderer": {"text": runs(id)}}]
            }})
        };
        let live = json!([{"liveBadgeRenderer": {"label": runs("LIVE")}}]);
        let top = |badges: &Value| {
            json!({"musicCardShelfRenderer": {
                "title": {"runs": [{"text": "top", "navigationEndpoint": {"watchEndpoint": {"videoId": "top12345678"}}}]},
                "subtitle": runs("Video • Lofi Girl"),
                "subtitleBadges": badges
            }})
        };
        let rows = json!({"musicShelfRenderer": {"title": runs("Videos"), "contents": [
            row("live1234567", live.clone()),
            row("explicit123", json!([{"musicInlineBadgeRenderer": {}}])),
            row("plain123456", Value::Null)
        ]}});
        let marked = |top: Value| -> Vec<_> {
            parse(&json!({"contents": [top, rows.clone()]}), Filter::Videos, 20).iter().map(|item| item.live).collect()
        };
        assert_eq!(marked(top(&live)), [true, true, false, false]);
        assert_eq!(marked(top(&Value::Null)), [false, true, false, false]);
    }

    #[test]
    #[ignore = "read-only live YouTube Music search"]
    fn live_streams_are_marked_in_search() {
        // Without cookies, so that the search stays out of the account.
        let find = |query| fetch_category(&Http::new().unwrap(), None, query, Filter::Videos, 20).unwrap();
        let (streams, songs) = (find("lofi girl live stream"), find("radiohead karma police"));
        for item in &streams {
            println!("{} {} {}", if item.live { "LIVE" } else { "    " }, item.card.art_key(), item.card.title);
        }
        assert!(streams.iter().any(|item| item.live));
        assert!(!songs.is_empty() && songs.iter().all(|item| !item.live));
    }

    #[test]
    #[ignore = "read-only live YouTube Music search"]
    fn live_episodes_play_from_search() {
        let items = fetch_category(&Http::new().unwrap(), None, "lex fridman podcast", Filter::All, 60).unwrap();
        let episodes: Vec<_> = items.iter().filter(|item| item.card.kind() == Some("Episode")).collect();
        for item in &items {
            println!("{} | {} | {}", item.label(), item.card.title, item.card.detail());
        }
        assert!(!episodes.is_empty() && episodes.iter().all(|item| item.track.is_some()));
    }

    #[test]
    #[ignore = "read-only live YouTube Music search"]
    fn live_mixed_search_and_filters() {
        let http = Http::new().unwrap();
        let all = fetch(&http, "Radiohead", Filter::All, 60).unwrap();
        println!("All: {} results", all.len());
        for filter in [
            Filter::Songs,
            Filter::Artists,
            Filter::Albums,
            Filter::Playlists,
        ] {
            assert!(
                all.iter().any(|item| item.kind == filter),
                "missing {} in mixed search",
                filter.label()
            );
            let items = fetch(&http, "Radiohead", filter, 20).unwrap();
            assert!(!items.is_empty(), "empty {}", filter.label());
            assert!(items.iter().all(|item| item.kind == filter));
            println!("{}: {} results", filter.label(), items.len());
        }
    }
}
