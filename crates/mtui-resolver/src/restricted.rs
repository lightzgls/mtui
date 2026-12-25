//! Age-restricted songs, which YouTube only gives to an account.
//!
//! One request is signed with the user's session. Its answer names a playlist
//! whose address YouTube's own player script has to unlock, see [`script`].
//! Everything after that request is fetched without the account.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, COOKIE, HeaderValue, ORIGIN, USER_AGENT};
use reqwest::redirect::Policy;

use crate::hls::{self, Reply};
use crate::script::Source;
use crate::{ResolveSource, ResolvedStream, sapisid, script, wait_for};

const YOUTUBE: &str = "https://www.youtube.com";
/// The desktop website in Safari. YouTube offers it whole songs as playlists.
const BROWSER: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/15.5 Safari/605.1.15";
const VERSION: &str = "2.20260708.00.00";

/// The script is three megabytes and changes a few times a week. Older ones
/// keep working for a while, so a saved one is used for some days.
const SCRIPT_AGE: Duration = Duration::from_secs(3 * 24 * 60 * 60);
/// After a refused link, one saved more recently than this is not to blame.
const SCRIPT_AGE_IN_DOUBT: Duration = Duration::from_secs(60 * 60);
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_SCRIPT: u64 = 6 << 20;

/// The error when YouTube takes the request for one without an account.
pub(crate) const SIGNED_OUT: &str = "the saved sign-in has expired";

/// The session that signs the request.
pub struct Account<'a> {
    /// Its `Cookie` header.
    pub cookies: &'a str,
    pub sapisid: &'a str,
    /// Where YouTube's player script is kept between songs.
    pub script: &'a Path,
}

pub(crate) fn resolve(
    runtime: &tokio::runtime::Runtime,
    client: &reqwest::Client,
    video_id: &str,
    account: &Account<'_>,
    in_doubt: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<ResolvedStream> {
    resolve_at(YOUTUBE, runtime, client, video_id, account, in_doubt, cancelled)
}

fn resolve_at(
    site: &str,
    runtime: &tokio::runtime::Runtime,
    client: &reqwest::Client,
    video_id: &str,
    account: &Account<'_>,
    in_doubt: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<ResolvedStream> {
    let path = account.script;
    let mut newest = !is_recent(path, if in_doubt { SCRIPT_AGE_IN_DOUBT } else { SCRIPT_AGE });
    let mut fetch = newest;
    let master = loop {
        if fetch {
            wait_for(runtime, download(site, client, path), cancelled).context("superseded")??;
        }
        let master = match open(path).ok().and_then(|mut script| script::timestamp(&mut script)) {
            Some(timestamp) => {
                let master = wait_for(runtime, ask(site, video_id, account, timestamp), cancelled).context("superseded")??;
                unlocked(&master, path)
            }
            None => Err(anyhow::anyhow!("YouTube changed its player script")),
        };
        match master {
            Ok(master) => break master,
            Err(error) if newest => return Err(error.context("this age-restricted song could not be unlocked")),
            Err(_) => (newest, fetch) = (true, true),
        }
    };
    let found = wait_for(runtime, hls::follow(client, &master, ResolveSource::Account), cancelled);
    found.context("superseded")?
}

/// The only request that carries the account. It never follows a redirect, so
/// the session cannot end up anywhere else.
async fn ask(site: &str, video_id: &str, account: &Account<'_>, timestamp: u32) -> Result<String> {
    let secret = |text: &str| -> Result<HeaderValue> {
        // The value itself must not appear in an error.
        let mut value = HeaderValue::from_str(text).ok().context("the saved session is damaged; sign in again")?;
        value.set_sensitive(true);
        Ok(value)
    };
    let body = serde_json::json!({
        "videoId": video_id,
        "context": { "client": {
            "clientName": "WEB",
            "clientVersion": VERSION,
            "userAgent": format!("{BROWSER},gzip(gfe)"),
            "hl": "en",
        } },
        "playbackContext": { "contentPlaybackContext": {
            "html5Preference": "HTML5_PREF_WANTS",
            "signatureTimestamp": timestamp,
        } },
        "contentCheckOk": true,
        "racyCheckOk": true,
    });
    let reply = reqwest::Client::builder()
        .redirect(Policy::none())
        .timeout(crate::REQUEST_TIMEOUT)
        .build()?
        .post(format!("{site}/youtubei/v1/player?prettyPrint=false"))
        .header(USER_AGENT, BROWSER)
        .header(CONTENT_TYPE, "application/json")
        .header(ORIGIN, YOUTUBE)
        .header("X-Origin", YOUTUBE)
        .header("X-Goog-AuthUser", "0")
        .header("X-Youtube-Client-Name", "1")
        .header("X-Youtube-Client-Version", VERSION)
        .header(AUTHORIZATION, secret(&sapisid::authorization(account.sapisid, YOUTUBE, sapisid::unix_now()))?)
        .header(COOKIE, secret(account.cookies)?)
        .body(body.to_string())
        .send()
        .await?;
    if !reply.status().is_success() {
        bail!("YouTube refused the request: HTTP {}", reply.status().as_u16());
    }
    let reply: Reply = serde_json::from_slice(&reply.bytes().await?).context("player API returned unexpected JSON")?;
    if let Some(reason) = reply.refusal() {
        bail!(if reply.is_guest() { SIGNED_OUT.to_string() } else { reason });
    }
    reply.streaming_data.hls_manifest_url.context("YouTube offered no complete audio for this song")
}

/// Puts the answer to the puzzle in an address in its place.
fn unlocked(master: &str, script: &Path) -> Result<String> {
    let Some(puzzle) = hls::path_value(master, "n") else { return Ok(master.to_string()) };
    let script = script.to_path_buf();
    let answer = script::unlock(move || open(&script), puzzle)?;
    Ok(master.replacen(&format!("/n/{puzzle}/"), &format!("/n/{answer}/"), 1))
}

fn open(script: &Path) -> std::io::Result<Source> {
    Source::new(Box::new(fs::File::open(script)?))
}

fn is_recent(script: &Path, age: Duration) -> bool {
    // One from the future says nothing about its age.
    fs::metadata(script).is_ok_and(|about| {
        about.len() <= MAX_SCRIPT && about.modified().is_ok_and(|at| at.elapsed().is_ok_and(|elapsed| elapsed < age))
    })
}

/// Saves the newest script at `path`. It goes straight to the disk.
async fn download(site: &str, client: &reqwest::Client, path: &Path) -> Result<()> {
    let page = client.get(format!("{site}/iframe_api")).send().await?.error_for_status()?.text().await?;
    let id = version(&page).context("YouTube changed where its player script is")?;
    let mut reply = client
        .get(format!("{site}/s/player/{id}/player_ias.vflset/en_US/base.js"))
        .timeout(SCRIPT_TIMEOUT)
        .send()
        .await?
        .error_for_status()?;
    let part = path.with_extension("new");
    let saved = async {
        let mut file = fs::File::create(&part)?;
        let mut length = 0;
        while let Some(piece) = reply.chunk().await? {
            length += piece.len() as u64;
            if length > MAX_SCRIPT {
                bail!("YouTube changed its player script");
            }
            file.write_all(&piece)?;
        }
        drop(file);
        fs::rename(&part, path)?;
        Ok(())
    }
    .await;
    if saved.is_err() {
        let _ = fs::remove_file(&part);
    }
    saved.context("YouTube's player script could not be saved")
}

/// The version named in `/s/player/<version>/`, where slashes may be escaped.
fn version(page: &str) -> Option<&str> {
    page.match_indices("player").find_map(|(at, word)| {
        let rest = page[at + word.len()..].trim_start_matches('\\').strip_prefix('/')?;
        let id = rest.get(..8)?;
        let ends = matches!(rest.as_bytes().get(8), Some(b'/' | b'\\'));
        (ends && id.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(id)
    })
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use super::*;

    const SCRIPT: &str = "var _yt_player={};(function(g){var window=this;var sts={signatureTimestamp:20802};\
        g.Zz=function(a){this.n=/n=([^&]*)/.exec(a)[1]};g.Zz.prototype.set=function(){};\
        g.Zz.prototype.get=function(){return this.n.split('').reverse().join('')};})(_yt_player);";

    type Asked = Arc<Mutex<Vec<(String, bool)>>>;

    /// A YouTube of our own. Remembers each path and whether it was given the
    /// account.
    fn site(refusal: Option<(&'static str, bool)>) -> (String, Asked) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::<Mutex<Vec<_>>>::default();
        let (own, seen) = (base.clone(), asked.clone());
        std::thread::spawn(move || for socket in listener.incoming() {
            let mut reader = BufReader::new(socket.unwrap());
            let (mut head, mut length) = (String::new(), 0);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" { break; }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") { length = value.trim().parse().unwrap(); }
                head += &line;
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let path = head.split(' ').nth(1).unwrap().to_string();
            let secret = ["secret", "SAPISIDHASH", "ookie:"].iter().any(|word| head.contains(word));
            seen.lock().unwrap().push((path.clone(), secret));
            let answer = match path.as_str() {
                "/iframe_api" => r#"var scriptUrl = 'https:\/\/www.youtube.com\/s\/player\/0a1b2c3d\/www-widgetapi.js';"#.to_string(),
                "/s/player/0a1b2c3d/player_ias.vflset/en_US/base.js" => SCRIPT.to_string(),
                "/youtubei/v1/player?prettyPrint=false" => match refusal {
                    Some((reason, signed_in)) => format!(
                        r#"{{"responseContext":{{"serviceTrackingParams":[{{"service":"GFEEDBACK","params":[{{"key":"e","value":"1"}},{{"key":"logged_in","value":"{}"}}]}}]}},
                            "playabilityStatus":{{"status":"LOGIN_REQUIRED","reason":"{reason}"}}}}"#,
                        u8::from(signed_in),
                    ),
                    None => {
                        assert!(String::from_utf8_lossy(&body).contains("20802"));
                        format!(r#"{{"playabilityStatus":{{"status":"OK"}},"streamingData":{{"hlsManifestUrl":"{own}/hls/n/abcdef/master"}}}}"#)
                    }
                },
                "/hls/n/fedcba/master" => format!("#EXTM3U\n\
                    #EXT-X-STREAM-INF:BANDWIDTH=300000,CODECS=\"avc1.4D4015,mp4a.40.5\"\n{own}/api/hls_playlist/id/x/itag/92/low\n\
                    #EXT-X-STREAM-INF:BANDWIDTH=900000,CODECS=\"avc1.4D401F,mp4a.40.2\"\n{own}/api/hls_playlist/id/x/itag/94/high\n\
                    #EXT-X-STREAM-INF:BANDWIDTH=700000,CODECS=\"avc1.4D401E,mp4a.40.2\"\n{own}/api/hls_playlist/id/x/itag/93/good\n"),
                "/api/hls_playlist/id/x/itag/93/good" => format!("#EXTM3U\n#EXTINF:5,\n{own}/segment\n#EXT-X-ENDLIST\n"),
                other => panic!("unexpected request for {other}"),
            };
            write!(reader.get_mut(), "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}", answer.len()).unwrap();
        });
        (base, asked)
    }

    fn play(base: &str, script: &Path) -> Result<ResolvedStream> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let account = Account { cookies: "SAPISID=secret", sapisid: "secret", script };
        resolve_at(base, &runtime, &reqwest::Client::new(), "x", &account, false, &|| false)
    }

    #[test]
    fn only_one_request_carries_the_account() {
        let folder = std::env::temp_dir().join(format!("mtui-restricted-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let script = folder.join("player.js");
        let (base, asked) = site(None);
        let stream = play(&base, &script).unwrap();
        assert_eq!(stream.url, format!("{base}/api/hls_playlist/id/x/itag/93/good"), "the smallest with full sound");
        assert_eq!((stream.format.itag, stream.source), (Some(93), ResolveSource::Account));
        let signed: Vec<_> = asked.lock().unwrap().iter().filter(|(_, secret)| *secret).map(|(path, _)| path.clone()).collect();
        assert_eq!(signed, ["/youtubei/v1/player?prettyPrint=false"]);
        assert_eq!(asked.lock().unwrap().len(), 5);

        play(&base, &script).unwrap();
        assert_eq!(asked.lock().unwrap().len(), 8, "the script is kept");
        fs::write(&script, "var old={signatureTimestamp:20802}").unwrap();
        play(&base, &script).unwrap();
        assert_eq!(fs::read_to_string(&script).unwrap(), SCRIPT, "a script that no longer works is replaced");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_refusal_is_passed_on_and_not_repeated() {
        let folder = std::env::temp_dir().join(format!("mtui-refused-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let script = folder.join("player.js");
        fs::write(&script, SCRIPT).unwrap();
        for (signed_in, expected) in [(true, "Sign in to confirm your age"), (false, SIGNED_OUT)] {
            let (base, asked) = site(Some(("Sign in to confirm your age", signed_in)));
            assert_eq!(play(&base, &script).unwrap_err().to_string(), expected);
            assert_eq!(asked.lock().unwrap().len(), 1);
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn the_version_is_found_with_and_without_escapes() {
        assert_eq!(version(r"a player b https:\/\/x\/s\/player\/e03ac44d\/www"), Some("e03ac44d"));
        assert_eq!(version("/s/player/e03ac44d/x"), Some("e03ac44d"));
        assert_eq!(version("/s/player/../../evil/"), None);
    }
}
