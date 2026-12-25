use super::{directory, ensure_room, fetch, files, flac, m4a, mp3};
use crate::source::{
    Track, cover,
    http::Http,
    listening::journal::Play,
    lrclib, worker,
    youtube::{
        is_video_id,
        watch::{self, Lyrics},
    },
};
use anyhow::{Context, Result, bail, ensure};
use lofty::{
    TextEncoding,
    config::WriteOptions,
    id3::v2::{
        BinaryFrame, Frame, FrameId, Id3v2Tag, SyncTextContentType, SynchronizedTextFrame, TimestampFormat,
    },
    mp4::Ilst,
    ogg::VorbisComments,
    picture::{Picture, PictureType},
    prelude::*,
    tag::{Tag, TagType},
};
use rodio::Source;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    io::{BufReader, BufWriter, Cursor, Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};

/// The song as it arrives, in the folder it is prepared in.
const DOWNLOADED: &str = "audio.aac";

#[derive(Default)]
struct Cells {
    permille: AtomicU32,
    speed: AtomicU64,
    known: AtomicBool,
    cancelled: AtomicBool,
}

/// Live transfer state of the song being downloaded.
///
/// Written by the thread that downloads and read by the interface. Atomics keep
/// a frame from ever waiting on the download.
#[derive(Clone, Default)]
pub(crate) struct Progress(Arc<Cells>);

impl Progress {
    /// Asks the transfer to end. The song is not kept.
    pub(crate) fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
    }

    pub(crate) fn cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Relaxed)
    }

    /// Clears the reading between attempts. A stop request survives it.
    pub(crate) fn reset(&self) {
        self.0.known.store(false, Ordering::Relaxed);
        self.0.permille.store(0, Ordering::Relaxed);
        self.0.speed.store(0, Ordering::Relaxed);
    }

    /// Fraction downloaded in `0.0..=1.0`, or `None` until the size is known.
    pub(crate) fn fraction(&self) -> Option<f32> {
        self.0
            .known
            .load(Ordering::Relaxed)
            .then(|| self.0.permille.load(Ordering::Relaxed) as f32 / 1000.0)
    }

    /// Current transfer rate in bytes per second, when reported.
    pub(crate) fn speed(&self) -> Option<u64> {
        Some(self.0.speed.load(Ordering::Relaxed)).filter(|v| *v > 0)
    }

    pub(crate) fn set(&self, fraction: f32, speed: u64) {
        self.0
            .permille
            .store((fraction * 1000.0).round() as u32, Ordering::Relaxed);
        self.0.speed.store(speed, Ordering::Relaxed);
        self.0.known.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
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
/// When a song joined the folder, in unix seconds. A copied file keeps its old
/// modification time, so that is only the fallback.
fn added(path: &Path) -> u64 {
    path.metadata()
        .and_then(|meta| meta.created().or_else(|_| meta.modified()))
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_secs())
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
            lib.rows.push(Play { at: added(&path), ..Play::new(&track, Duration::ZERO) });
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
                at: added(&path),
                listened: 0,
                duration: None,
            });
        }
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

/// Decodes the song and writes it in another format.
fn convert(src: &Path, dest: &Path, format: Format) -> Result<()> {
    let expected = m4a::samples(&mut BufReader::new(fs::File::open(src)?))?;
    let audio = crate::player::decode_aac(fs::File::open(src)?)?;
    let (channels, rate) = (audio.channels().get().into(), audio.sample_rate().get());
    let mut out = BufWriter::new(fs::File::create_new(dest)?);
    let written = match format {
        Format::Mp3 => mp3::write(audio, channels, rate, &mut out)?,
        _ => flac::write(audio.map(|sample| (sample * 32768.0).round() as i16), channels, rate, &mut out)?,
    };
    out.flush()?;
    // The decoder ends at damage it cannot skip, without saying so.
    ensure!(written + 4096 >= expected, "Only a part of the song could be decoded");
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
/// Writes the audio in `src` to the new file `dest` with its tags.
///
/// The tag library would load the whole song into memory, and a long FLAC is
/// larger than everything else MTUI holds. So it only makes the tags; the audio
/// is copied piece by piece.
fn embed(
    src: &Path,
    dest: &Path,
    format: Format,
    track: &Track,
    jpeg: Option<&[u8]>,
    lyrics: Option<&Lyrics>,
) -> Result<()> {
    let mut audio = BufReader::new(fs::File::open(src)?);
    let mut out = BufWriter::new(fs::File::create_new(dest)?);
    let options = WriteOptions::default();
    let mut head = Vec::new();
    match format {
        Format::M4a => {
            Ilst::from(tag(TagType::Mp4Ilst, track, jpeg, lyrics)?).dump_to(&mut head, options)?;
            m4a::write(&mut audio, &mut out, &head)?;
        }
        Format::Mp3 => {
            let mut tag = Id3v2Tag::from(tag(TagType::Id3v2, track, jpeg, lyrics)?);
            if let Some(words) = lyrics.filter(|words| !words.timed.is_empty()) {
                tag.insert(synchronized(words)?);
            }
            tag.dump_to(&mut head, options)?;
            out.write_all(&head)?;
            std::io::copy(&mut audio, &mut out)?;
        }
        Format::Flac => {
            let mut head = Cursor::new(flac_head(&mut audio)?);
            VorbisComments::from(tag(TagType::VorbisComments, track, jpeg, lyrics)?).save_to(&mut head, options)?;
            out.write_all(head.get_ref())?;
            std::io::copy(&mut audio, &mut out)?;
        }
    }
    out.flush()?;
    Ok(())
}

/// Reads everything in front of the audio of a FLAC file.
fn flac_head(audio: &mut impl Read) -> Result<Vec<u8>> {
    let mut head = vec![0; 4];
    audio.read_exact(&mut head)?;
    ensure!(head == b"fLaC", "Unreadable FLAC file");
    loop {
        let mut block = [0; 4];
        audio.read_exact(&mut block)?;
        head.extend(block);
        let size = u64::from(u32::from_be_bytes([0, block[1], block[2], block[3]]));
        ensure!(audio.take(size).read_to_end(&mut head)? as u64 == size, "Unreadable FLAC file");
        if block[0] & 0x80 != 0 {
            return Ok(head);
        }
    }
}

fn tag(kind: TagType, track: &Track, jpeg: Option<&[u8]>, lyrics: Option<&Lyrics>) -> Result<Tag> {
    let mut tag = Tag::new(kind);
    tag.set_title(track.title.clone());
    tag.set_artist(track.uploader.clone());
    if let Some(album) = &track.album {
        tag.set_album(album.clone());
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
        let mut pic = Picture::from_reader(&mut Cursor::new(jpg))?;
        pic.set_pic_type(PictureType::CoverFront);
        tag.push_picture(pic);
    }
    Ok(tag)
}

/// The native millisecond timeline for players that recognize ID3 synchronized
/// lyrics, beside the timestamped text for LRC readers.
fn synchronized(words: &Lyrics) -> Result<Frame<'static>> {
    let cues = words
        .timed
        .iter()
        .map(|line| (line.start.as_millis().min(u32::MAX as u128) as u32, line.text.clone()))
        .collect();
    let synced = SynchronizedTextFrame::new(
        TextEncoding::UTF8,
        *b"und",
        TimestampFormat::MS,
        SyncTextContentType::Lyrics,
        None,
        cues,
    );
    Ok(Frame::Binary(BinaryFrame::new(FrameId::new("SYLT")?, synced.as_bytes()?)))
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
    let mut input = stage.join(DOWNLOADED);
    if format != Format::M4a {
        let converted = stage.join(format!("audio.{}", format.ext()));
        convert(&input, &converted, format).context("Could not prepare the selected audio format")?;
        input = converted;
    }
    embed(&input, &output, format, track, jpeg, words).context("Could not write the song")?;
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

/// YouTube turned a download away for a reason that may pass.
#[derive(Debug)]
pub(crate) struct Refused {
    /// YouTube is refusing this computer, not just this song.
    pub everything: bool,
    pub detail: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}
impl std::error::Error for Refused {}

pub(crate) fn download(
    mut track: Track,
    format: Format,
    progress: &Progress,
) -> Result<String> {
    let id = track.id.clone();
    if !is_video_id(&id) {
        bail!("Invalid song ID");
    }
    let root = directory()?;
    if scan_at(&root)?.saved.contains_key(&id) {
        return Ok("Already downloaded".into());
    }
    ensure_room(&root, &track, format)?;
    let stage = tempfile::Builder::new()
        .prefix(super::leftovers::STAGE_PREFIX)
        .tempdir_in(&root)
        .context("Could not create a temporary download folder")?;
    fetch::song(&id, &stage.path().join(DOWNLOADED), progress)?;
    let http = Http::signed_out().ok();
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
        track.title.clone_from(&id);
    }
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
    fn a_stop_request_survives_a_retry_reset() {
        let progress = Progress::default();
        progress.cancel();
        progress.reset();
        assert!(progress.cancelled());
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

    /// A second of silence for each `seconds`, as playlists deliver it.
    fn silence(seconds: usize) -> Vec<u8> {
        const FRAME: [u8; 16] = [
            0xff, 0xf1, 0x50, 0x80, 0x02, 0x1f, 0xfc, 0x21, 0x00, 0x49, 0x90, 0x02, 0x19, 0x00, 0x23, 0x80,
        ];
        FRAME.repeat(43 * seconds)
    }

    /// A JPEG header describing one color pixel.
    const JPEG: [u8; 23] = [
        0xff, 0xd8, 0xff, 0xc0, 0, 17, 8, 0, 1, 0, 1, 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1, 0xff, 0xd9,
    ];

    fn check(format: Format, seconds: usize, audio: &[u8], image: &[u8]) {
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
                TimedLine { text: "Xin chào".into(), start: Duration::from_millis(1350) },
                TimedLine { text: "One two".into(), start: Duration::from_millis(65250) },
            ],
            None,
        );
        let root = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir_in(root.path()).unwrap();
        fs::write(stage.path().join(DOWNLOADED), audio).unwrap();
        publish(root.path(), stage.path(), &track, format, Some(image), Some(&lyrics)).unwrap();
        drop(stage);
        let lib = scan_at(root.path()).unwrap();
        let entry = &lib.saved[&track.id];
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);

        let file = lofty::read_from_path(&entry.path).unwrap();
        let tag = file.primary_tag().unwrap();
        assert_eq!(tag.title().as_deref(), Some("Thử nghiệm"));
        assert_eq!(tag.artist().as_deref(), Some("Artist"));
        assert_eq!(tag.album().as_deref(), Some("Record"));
        assert_eq!(tag.pictures()[0].data(), image);
        let length = file.properties().duration().as_secs_f64();
        assert!((length - seconds as f64).abs() < 0.2, "{format:?} lasts {length} s");
        if format == Format::Mp3 {
            assert!(fs::read(&entry.path).unwrap().windows(4).any(|w| w == b"SYLT"));
        }
        let (_, words) = read_media(&entry.path, 128);
        let words = words.unwrap();
        assert_eq!(words.timed[0].text, "Xin chào");
        assert_eq!(words.timed[1].start, lyrics.timed[1].start);

        // Everything is there, and playback can start in the middle.
        let open = || crate::player::decode_saved(fs::File::open(&entry.path).unwrap()).unwrap();
        let samples = open().count() as f64 / 2.0 / 44_100.0;
        assert!((samples - seconds as f64).abs() < 0.2, "{format:?} plays {samples} s");
        let mut middle = open();
        middle.try_seek(Duration::from_secs(seconds as u64 / 2)).unwrap();
        assert!((middle.count() as f64 / 2.0 / 44_100.0 - seconds as f64 / 2.0).abs() < 0.5);

        let copy = root.path().join("keep.m4a");
        fs::write(&copy, b"personal").unwrap();
        remove(entry).unwrap();
        assert!(!entry.path.exists() && copy.exists());
    }

    #[test]
    fn a_song_is_saved_with_its_tags_and_plays_back() {
        for format in [Format::M4a, Format::Mp3, Format::Flac] {
            check(format, 20, &silence(20), &JPEG);
        }
    }

    #[test]
    fn damaged_audio_is_never_saved() {
        let mut damaged = silence(1);
        damaged[16 * 5] = 0;
        let cut = silence(1)[..16 * 4 + 9].to_vec();
        for audio in [damaged, cut, Vec::new()] {
            let mut out = Cursor::new(Vec::new());
            assert!(m4a::write(&mut audio.as_slice(), &mut out, &[]).is_err());
        }
    }
}
