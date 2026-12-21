use super::{directory, files};
use crate::source::{
    Track, cover,
    http::Http,
    listening::journal::Play,
    lrclib, worker,
    youtube::{
        YouTube, is_video_id,
        watch::{self, Lyrics},
    },
};
use anyhow::{Context, Result, bail, ensure};
use lofty::{
    config::WriteOptions,
    picture::{Picture, PictureType},
    prelude::*,
    tag::Tag,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    M4a,
    Mp3,
    Flac,
}
impl Format {
    pub(crate) fn ext(self) -> &'static str {
        match self {
            Self::M4a => "m4a",
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
        }
    }
}
#[derive(Clone)]
pub(crate) struct Entry {
    pub key: String,
    pub bytes: u64,
    pub path: PathBuf,
    pub managed: bool,
    pub track: Track,
}
#[derive(Default)]
pub(crate) struct Library {
    pub rows: Vec<Play>,
    pub saved: HashMap<String, Entry>,
    pub bytes: u64,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct Receipt {
    track: Track,
    audio: String,
}

fn digest(path: &Path) -> Result<String> {
    let mut h = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut h)?;
    Ok(format!("{:x}", h.finalize()))
}
fn read_small(path: &Path) -> Result<Vec<u8>> {
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_file() && meta.len() < 2_000_000, "Invalid metadata");
    Ok(fs::read(path)?)
}

// The library keeps deletion proofs in application state. Only the tagged
// audio is published to the user's Music folder.
fn proof(path: &Path) -> Result<PathBuf> {
    let hash = Sha256::digest(path.as_os_str().as_encoded_bytes());
    Ok(crate::runtime::config::dir()?
        .join("downloads")
        .join(format!("{hash:x}.json")))
}
fn receipt(path: &Path, id: &str) -> Option<Receipt> {
    let r: Receipt = serde_json::from_slice(&read_small(&proof(path).ok()?).ok()?).ok()?;
    (r.track.id == id).then_some(r)
}

pub(crate) fn scan() -> Result<Library> {
    scan_at(&directory()?)
}
fn scan_at(root: &Path) -> Result<Library> {
    let mut lib = Library::default();
    for (key, path) in files(root)? {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let parsed = name
            .strip_prefix("MTUI - ")
            .and_then(|s| s.rsplit_once(" ["))
            .and_then(|(t, s)| Some((t, s.strip_suffix(']')?)))
            .filter(|(_, id)| is_video_id(id));
        if let Some((title, id)) = parsed
            && !lib.saved.contains_key(id)
        {
            let meta = receipt(&path, id);
            let managed = meta.is_some();
            let mut track = meta.map(|r| r.track).unwrap_or_else(|| Track {
                id: id.into(),
                title: title.into(),
                uploader: String::new(),
                album: None,
                duration: None,
                artist_ref: None,
                additional_artists: Vec::new(),
            });
            // Copied downloads have their embedded fields but no local ownership record.
            if !managed
                && let Ok(file) = lofty::read_from_path(&path)
                && let Some(tag) = file.primary_tag().or_else(|| file.first_tag())
            {
                if let Some(t) = tag.title() {
                    track.title = t.into_owned();
                }
                if let Some(a) = tag.artist() {
                    track.uploader = a.into_owned();
                }
                track.album = tag.album().map(|a| a.into_owned());
                track.duration = Some(file.properties().duration());
            }
            let bytes = path.metadata()?.len();
            lib.bytes += bytes;
            lib.rows.push(Play::new(&track, Duration::ZERO));
            lib.saved.insert(
                id.into(),
                Entry {
                    key,
                    bytes,
                    path,
                    managed,
                    track,
                },
            );
        } else {
            let (artist, title) = name.split_once(" - ").unwrap_or(("", &name));
            lib.rows.push(Play {
                id: key,
                title: title.into(),
                artist: artist.into(),
                album: None,
                at: 0,
                listened: 0,
                duration: None,
            });
        }
    }
    for row in &mut lib.rows {
        row.at = 0;
    }
    lib.rows.sort_by_cached_key(|r| r.title.to_lowercase());
    Ok(lib)
}

pub(crate) fn remove(entry: &Entry) -> Result<String> {
    let path = &entry.path;
    let r = receipt(path, &entry.track.id).context("Unmanaged file")?;
    ensure!(
        entry.managed && path.symlink_metadata()?.is_file() && digest(path)? == r.audio,
        "File changed. Kept your copy"
    );
    fs::remove_file(path)?;
    let _ = fs::remove_file(proof(path)?);
    Ok("Download removed".into())
}

pub(crate) fn ffmpeg() -> PathBuf {
    if let Some(p) = std::env::var_os("MTUI_FFMPEG") {
        return p.into();
    }
    if let Ok(exe) = std::env::current_exe() {
        let p = exe.with_file_name(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX));
        if p.is_file() {
            return p;
        }
    }
    "ffmpeg".into()
}

fn convert(src: &Path, dest: &Path, format: Format) -> Result<()> {
    if format == Format::M4a {
        fs::rename(src, dest)?;
        return Ok(());
    }
    let mut cmd = crate::source::command(ffmpeg());
    cmd.args(["-nostdin", "-loglevel", "error", "-n", "-i"])
        .arg(src)
        .args(["-vn", "-map_metadata", "-1"]);
    if format == Format::Mp3 {
        cmd.args(["-c:a", "libmp3lame", "-b:a", "320k"]);
    } else {
        cmd.args(["-c:a", "flac"]);
    }
    ensure!(
        cmd.arg(dest)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("Install FFmpeg for this format")?
            .success(),
        "Conversion failed"
    );
    Ok(())
}

fn lrc(lyrics: &Lyrics) -> String {
    lyrics
        .timed
        .iter()
        .map(|line| {
            let t = line.start.as_millis();
            format!(
                "[{:02}:{:02}.{:03}]{}\n",
                t / 60000,
                t / 1000 % 60,
                t % 1000,
                line.text.replace(['\r', '\n'], " ")
            )
        })
        .collect()
}
fn embed(
    path: &Path,
    track: &Track,
    genre: Option<&str>,
    jpeg: Option<&[u8]>,
    lyrics: Option<&Lyrics>,
) -> Result<()> {
    let mut file = lofty::read_from_path(path)?;
    let ty = file.primary_tag_type();
    let mut tag = Tag::new(ty);
    tag.set_title(track.title.clone());
    tag.set_artist(track.uploader.clone());
    if let Some(album) = &track.album {
        tag.set_album(album.clone());
    }
    if let Some(genre) = genre {
        tag.set_genre(genre.to_owned());
    }
    tag.set_comment(format!("https://music.youtube.com/watch?v={}", track.id));
    if let Some(words) = lyrics {
        tag.insert_text(
            ItemKey::Lyrics,
            if words.timed.is_empty() {
                words.text.clone()
            } else {
                lrc(words)
            },
        );
    }
    if let Some(jpg) = jpeg {
        let mut pic = Picture::from_reader(&mut std::io::Cursor::new(jpg))?;
        pic.set_pic_type(PictureType::CoverFront);
        tag.push_picture(pic);
    }
    // Keep timestamped text for LRC readers, and the native millisecond
    // timeline for players that recognize ID3 synchronized lyrics.
    if ty == lofty::tag::TagType::Id3v2
        && let Some(words) = lyrics.filter(|s| !s.timed.is_empty())
    {
        use lofty::TextEncoding;
        use lofty::id3::v2::{
            BinaryFrame, Frame, FrameId, Id3v2Tag, SyncTextContentType, SynchronizedTextFrame,
            TimestampFormat,
        };
        let cues = words
            .timed
            .iter()
            .map(|line| {
                (
                    line.start.as_millis().min(u32::MAX as u128) as u32,
                    line.text.clone(),
                )
            })
            .collect();
        let synced = SynchronizedTextFrame::new(
            TextEncoding::UTF8,
            *b"und",
            TimestampFormat::MS,
            SyncTextContentType::Lyrics,
            None,
            cues,
        );
        let mut id3 = Id3v2Tag::from(tag);
        id3.insert(Frame::Binary(BinaryFrame::new(
            FrameId::new("SYLT")?,
            synced.as_bytes()?,
        )));
        id3.save_to_path(path, WriteOptions::default())?;
        return Ok(());
    }
    file.insert_tag(tag);
    file.save_to_path(path, WriteOptions::default())?;
    Ok(())
}

pub(crate) fn read_media(path: &Path, edge: u32) -> (Option<cover::Cover>, Option<Lyrics>) {
    let file = lofty::read_from_path(path).ok();
    let tag = file
        .as_ref()
        .and_then(|f| f.primary_tag().or_else(|| f.first_tag()));
    let art = tag
        .and_then(|t| t.pictures().first())
        .and_then(|pic| cover::decode(pic.data(), edge).ok());
    let timed = tag
        .and_then(|t| t.get_string(&ItemKey::Lyrics))
        .map(lrclib::parse_lrc)
        .unwrap_or_default();
    let words = if timed.is_empty() {
        tag.and_then(|t| t.get_string(&ItemKey::Lyrics))
            .map(|s| Lyrics {
                text: s.into(),
                source: None,
                timed: vec![],
            })
    } else {
        Some(Lyrics::from_timed(timed, None))
    };
    (art, words)
}

fn publish(
    root: &Path,
    stage: &Path,
    track: &Track,
    format: Format,
    genre: Option<&str>,
    jpeg: Option<&[u8]>,
    words: Option<&Lyrics>,
) -> Result<()> {
    let title: String = track
        .title
        .chars()
        .take(55)
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let final_path = root.join(format!("MTUI - {title} [{}].{}", track.id, format.ext()));
    let output = stage.join(format!("tagged.{}", format.ext()));
    let input = fs::read_dir(stage)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.file_stem().is_some_and(|stem| stem == "audio"))
        .context("Downloaded audio is missing")?;
    convert(&input, &output, format).context("Could not prepare the selected audio format")?;
    embed(&output, track, genre, jpeg, words).context("Could not write audio metadata")?;
    let receipt = Receipt {
        track: track.clone(),
        audio: digest(&output)?,
    };
    let index = proof(&final_path)?;
    fs::create_dir_all(index.parent().unwrap())?;
    // Atomic no-clobber publication on the same volume.
    tempfile::TempPath::try_from_path(output)?
        .persist_noclobber(&final_path)
        .context("Could not save the download in the music folder")?;
    if let Err(error) = crate::runtime::config::write_atomic(&index, &serde_json::to_vec(&receipt)?)
    {
        crate::runtime::diagnostics::error(
            "download",
            &format!(
                "Saved {} but could not register it for removal: {error:#}",
                track.id
            ),
        );
    }
    Ok(())
}

fn should_retry_download(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "timed out",
        "timeout",
        "connection reset",
        "connection aborted",
        "remote end closed",
        "temporary failure",
        "unable to download fragment",
        "incomplete read",
        "did not get any data blocks",
        "http error 408",
        "http error 429",
        "http error 500",
        "http error 502",
        "http error 503",
        "http error 504",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

fn fetch_audio(
    yt: &YouTube,
    root: &Path,
    id: &str,
    format: Format,
) -> Result<(tempfile::TempDir, Vec<u8>)> {
    let formats = if format == Format::M4a {
        "141/140/bestaudio[ext=m4a]"
    } else {
        "141/140/bestaudio[ext=m4a]/bestaudio"
    };
    let mut cmd = crate::source::command(yt.bin());
    cmd.args([
        "--ignore-config",
        "--no-playlist",
        "--no-overwrites",
        "--no-progress",
        "--no-js-runtimes",
        "--socket-timeout",
        "15",
        "--retries",
        "3",
        "--fragment-retries",
        "3",
        "--abort-on-unavailable-fragments",
        "--retry-sleep",
        "http:linear=1::2",
        "--retry-sleep",
        "fragment:linear=1::2",
        "--http-chunk-size",
        "512K",
        "-f",
        formats,
        "-o",
        "audio.%(ext)s",
        "--no-simulate",
        "--print",
        "%(title,track)j",
        "--print",
        "%(artist,uploader)j",
        "--print",
        "%(album)j",
        "--print",
        "%(genre)j",
    ]);
    if let Some(runtime) = yt.js_runtime() {
        cmd.args(["--js-runtimes", runtime]);
    }
    cmd.arg(format!("https://www.youtube.com/watch?v={id}"))
        .stdin(Stdio::null());
    for attempt in 1..=3 {
        let stage = tempfile::Builder::new()
            .prefix(".mtui-")
            .tempdir_in(root)
            .context("Could not create a temporary download folder")?;
        // Use the same arguments but a fresh folder after a failed process.
        let out = crate::source::command(cmd.get_program())
            .args(cmd.get_args())
            .arg("--paths")
            .arg(stage.path())
            .stdin(Stdio::null())
            .output()
            .context("Could not start yt-dlp")?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.success() {
            return Ok((stage, out.stdout));
        }
        let detail = stderr
            .lines()
            .rev()
            .find(|line| line.starts_with("ERROR:"))
            .or_else(|| stderr.lines().next_back())
            .map(crate::runtime::diagnostics::safe_message)
            .filter(|line| !line.is_empty())
            .unwrap_or_else(|| format!("yt-dlp exited with {}", out.status));
        if attempt == 3 || !should_retry_download(&stderr) {
            bail!("{detail}");
        }
        std::thread::sleep(Duration::from_secs(2 * attempt));
    }
    unreachable!("the final attempt always returns")
}

pub(crate) fn download(yt: &YouTube, mut track: Track, format: Format) -> Result<String> {
    let id = track.id.clone();
    if !is_video_id(&id) {
        bail!("Invalid song ID");
    }
    let root = directory()?;
    if scan_at(&root)?.saved.contains_key(&id) {
        return Ok("Already downloaded".into());
    }
    let (stage, stdout) = fetch_audio(yt, &root, &id, format)?;
    let output = String::from_utf8_lossy(&stdout);
    let mut fields = output.lines().map(|s| {
        serde_json::from_str::<String>(s)
            .ok()
            .filter(|v| v != "NA" && !v.is_empty())
    });
    let (title, artist, album) = (
        fields.next().flatten(),
        fields.next().flatten(),
        fields.next().flatten(),
    );
    let genre = fields.next().flatten();
    let genre = genre
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty() && *v != "NA");
    let http = Http::new().ok();
    let watch = http.as_ref().and_then(|h| watch::fetch(h, &id).ok());
    if let Some(t) = watch
        .as_ref()
        .and_then(|w| w.queue.iter().find(|t| t.id == id))
    {
        track.title.clone_from(&t.title);
        if !t.uploader.is_empty() {
            track.uploader.clone_from(&t.uploader);
        }
        track.duration = t.duration.or(track.duration);
        track.album = t.album.clone().or(track.album);
    }
    if track.title.is_empty() {
        track.title = title.unwrap_or_else(|| id.clone());
    }
    if track.uploader.is_empty() {
        track.uploader = artist.unwrap_or_default();
    }
    track.album = track.album.or(album);
    let query = lrclib::Query::new(
        &track.uploader,
        &track.title,
        track.album.as_deref(),
        track.duration,
    );
    let words = http.as_ref().and_then(|h| {
        worker::lyrics(
            h,
            watch.as_ref().and_then(|w| w.lyrics_id.as_deref()),
            query.as_ref(),
        )
        .ok()
    });
    let img = cover::download_jpeg(&id, watch.as_ref().and_then(|w| w.artwork_url.as_deref()));
    publish(
        &root,
        stage.path(),
        &track,
        format,
        genre,
        img.as_deref(),
        words.as_ref(),
    )?;
    Ok("Saved to Offline music".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::youtube::watch::TimedLine;

    #[test]
    fn only_temporary_download_failures_restart_the_transfer() {
        assert!(should_retry_download(
            "ERROR: HTTP Error 503: Service Unavailable"
        ));
        assert!(should_retry_download("ERROR: Connection reset by peer"));
        assert!(!should_retry_download("ERROR: Private video"));
        assert!(!should_retry_download("ERROR: No space left on device"));
    }

    #[test]
    fn lrc_precision_and_unicode_survive() {
        let lyrics = Lyrics::from_timed(
            vec![TimedLine {
                text: "Đêm".into(),
                start: Duration::from_millis(63125),
            }],
            None,
        );
        let parsed = lrclib::parse_lrc(&lrc(&lyrics));
        assert_eq!(parsed[0].text, "Đêm");
        assert_eq!(parsed[0].start, Duration::from_millis(63125));
    }

    #[test]
    #[ignore = "Needs a complete M4A, a JPEG and FFmpeg. Uses isolated temporary folders."]
    fn embedded_metadata_roundtrip() {
        let sample = std::env::var_os("MTUI_TAG_SAMPLE").unwrap();
        let image = fs::read(std::env::var_os("MTUI_TAG_IMAGE").unwrap()).unwrap();
        let track = Track {
            id: "aqz-KE-bpKQ".into(),
            title: "Thử nghiệm".into(),
            uploader: "Artist".into(),
            album: Some("Record".into()),
            duration: None,
            artist_ref: None,
            additional_artists: vec![],
        };
        let lyrics = Lyrics::from_timed(
            vec![
                TimedLine {
                    text: "Xin chào".into(),
                    start: Duration::from_millis(1350),
                },
                TimedLine {
                    text: "One two".into(),
                    start: Duration::from_millis(65250),
                },
            ],
            None,
        );
        for format in [Format::M4a, Format::Mp3, Format::Flac] {
            let root = tempfile::tempdir().unwrap();
            let stage = tempfile::tempdir_in(root.path()).unwrap();
            fs::copy(&sample, stage.path().join("audio.m4a")).unwrap();
            publish(
                root.path(),
                stage.path(),
                &track,
                format,
                Some("Indie Pop"),
                Some(&image),
                Some(&lyrics),
            )
            .unwrap();
            drop(stage);
            let lib = scan_at(root.path()).unwrap();
            let e = &lib.saved[&track.id];
            println!("{} {} bytes", format.ext(), e.bytes);
            assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
            if format == Format::Mp3 {
                let mut head = vec![0; 32768];
                use std::io::Read;
                fs::File::open(&e.path)
                    .unwrap()
                    .read_exact(&mut head)
                    .unwrap();
                assert!(head.windows(4).any(|w| w == b"SYLT"));
            }
            let f = lofty::read_from_path(&e.path).unwrap();
            let tag = f.primary_tag().unwrap();
            assert_eq!(tag.title().as_deref(), Some("Thử nghiệm"));
            assert_eq!(tag.artist().as_deref(), Some("Artist"));
            assert_eq!(tag.album().as_deref(), Some("Record"));
            assert_eq!(tag.genre().as_deref(), Some("Indie Pop"));
            let (art, l) = read_media(&e.path, 128);
            assert!(art.is_some(), "missing cover {format:?}");
            let words = l.unwrap();
            assert_eq!(words.timed[0].text, "Xin chào");
            assert_eq!(words.timed[1].start, lyrics.timed[1].start);
            let copy = root.path().join("keep.m4a");
            fs::write(&copy, b"personal").unwrap();
            remove(e).unwrap();
            assert!(!e.path.exists() && copy.exists());
        }
    }
}
