//! What MTUI asks YouTube itself: accounts, now-playing data and page requests.
//! Audio streams come from [`mtui_resolver`].

pub(crate) mod account;
pub(crate) mod innertube;
pub(crate) mod watch;

/// Hard ceiling on search results. Bounded by construction so a long session
/// cannot grow the heap.
pub const MAX_RESULTS: usize = 200;

/// Pulls an 11-character video id out of a YouTube URL, or accepts a bare id.
///
/// Lets the search box double as an address bar: a pasted link plays directly
/// instead of being searched for as literal text. `None` means "treat this as
/// search terms".
pub fn extract_video_id(input: &str) -> Option<String> {
    let input = input.trim();

    if is_video_id(input) {
        return Some(input.to_string());
    }
    if !input.starts_with("http://") && !input.starts_with("https://") {
        return None;
    }

    // watch?v=<id>, plus the youtu.be / shorts / embed path forms.
    let candidate = input
        .split(['?', '&'])
        .find_map(|kv| kv.strip_prefix("v="))
        .or_else(|| {
            input
                .rsplit('/')
                .find(|seg| !seg.is_empty())
                .map(|seg| seg.split('?').next().unwrap_or(seg))
        })?;

    is_video_id(candidate).then(|| candidate.to_string())
}

pub(super) fn is_video_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_id_from_url_forms() {
        let expected = Some("dQw4w9WgXcQ".to_string());
        assert_eq!(
            extract_video_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            expected
        );
        assert_eq!(extract_video_id("https://youtu.be/dQw4w9WgXcQ"), expected);
        assert_eq!(
            extract_video_id("https://www.youtube.com/shorts/dQw4w9WgXcQ"),
            expected
        );
        assert_eq!(
            extract_video_id("https://youtu.be/dQw4w9WgXcQ?t=42"),
            expected
        );
        // A bare id is accepted as-is.
        assert_eq!(extract_video_id("dQw4w9WgXcQ"), expected);
    }

    #[test]
    fn treats_non_urls_as_search_terms() {
        assert_eq!(extract_video_id("daft punk around the world"), None);
        assert_eq!(extract_video_id("short"), None);
        assert_eq!(extract_video_id("hello world"), None);
    }

    #[test]
    fn formats_durations() {
        use crate::source::Track;
        use std::time::Duration;

        let t = |secs: Option<u64>| Track {
            id: "x".into(),
            title: "t".into(),
            uploader: "u".into(),
            duration: secs.map(Duration::from_secs),
            album: None,
            artist_ref: None, additional_artists: Vec::new(),
        };
        assert_eq!(t(Some(65)).duration_str(), "1:05");
        assert_eq!(t(Some(3725)).duration_str(), "1:02:05");
        assert_eq!(t(None).duration_str(), "", "an unknown length does not make a song live");
    }
}
