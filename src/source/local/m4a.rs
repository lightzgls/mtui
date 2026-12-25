//! Puts a song's AAC frames in an M4A file.
//!
//! YouTube's playlists deliver bare AAC. Players want it in an MP4 container,
//! which adds nothing but an index and the tags, so nothing is converted. The
//! audio is copied piece by piece: a file is never held in memory.

use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};

use anyhow::{Context, Result, ensure};

const SAMPLE_RATES: [u32; 13] =
    [96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350];
const SAMPLES_PER_FRAME: u32 = 1024;
/// About a second, so that players can seek without reading a long run.
const FRAMES_PER_CHUNK: usize = 43;

/// What the frame headers say. It is the same in every frame of a song.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Kind {
    profile: u8,
    rate: u8,
    channels: u8,
}

/// Writes the frames in `aac` to `out`, which must be empty. `ilst` holds the
/// tags as an MP4 box.
pub(super) fn write(aac: &mut impl Read, out: &mut (impl Write + Seek), ilst: &[u8]) -> Result<()> {
    out.write_all(&boxed(b"ftyp", &[b"M4A \0\0\x02\0M4A mp42isom"]))?;
    let mdat = out.stream_position()?;
    out.write_all(b"\0\0\0\0mdat")?;

    let mut kind = None;
    let mut sizes = Vec::new();
    let mut frame = Vec::new();
    while let Some(found) = next_frame(aac, &mut frame)? {
        ensure!(*kind.get_or_insert(found) == found, "The song changes its audio format");
        out.write_all(&frame)?;
        sizes.push(frame.len() as u16);
    }
    let kind = kind.context("The song has no audio")?;
    let end = out.stream_position()?;
    let length = u32::try_from(end - mdat).context("The song is too long for an M4A file")?;
    out.write_all(&index(kind, &sizes, mdat as u32 + 8, ilst)?)?;
    out.seek(SeekFrom::Start(mdat))?;
    out.write_all(&length.to_be_bytes())?;
    out.seek(SeekFrom::End(0))?;
    Ok(())
}

/// How many samples per channel the frames in `aac` hold.
pub(super) fn samples(aac: &mut impl Read) -> Result<u64> {
    let (mut frames, mut frame) = (0, Vec::new());
    while next_frame(aac, &mut frame)?.is_some() {
        frames += 1;
    }
    Ok(frames * u64::from(SAMPLES_PER_FRAME))
}

/// Reads one frame without its header, or `None` at the end.
fn next_frame(aac: &mut impl Read, frame: &mut Vec<u8>) -> Result<Option<Kind>> {
    let mut header = [0; 7];
    match aac.read_exact(&mut header[..1]) {
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        read => read?,
    }
    aac.read_exact(&mut header[1..]).context("The song ends early")?;
    ensure!(header[0] == 0xff && header[1] & 0xf6 == 0xf0, "The song has damaged audio");
    let checksum = if header[1] & 1 == 0 { 2 } else { 0 };
    let length = usize::from(header[3] & 3) << 11 | usize::from(header[4]) << 3 | usize::from(header[5]) >> 5;
    ensure!(length > 7 + checksum && header[6] & 3 == 0, "The song has damaged audio");
    frame.resize(length - 7, 0);
    aac.read_exact(frame).context("The song ends early")?;
    frame.drain(..checksum);
    Ok(Some(Kind {
        profile: (header[2] >> 6) + 1,
        rate: header[2] >> 2 & 15,
        channels: (header[2] & 1) << 2 | header[3] >> 6,
    }))
}

fn index(kind: Kind, sizes: &[u16], audio: u32, ilst: &[u8]) -> Result<Vec<u8>> {
    let rate = *SAMPLE_RATES.get(usize::from(kind.rate)).context("The song has an unknown sample rate")?;
    let frames = u32::try_from(sizes.len())?;
    let length = frames.checked_mul(SAMPLES_PER_FRAME).context("The song is too long for an M4A file")?;
    let bytes: u64 = sizes.iter().map(|size| u64::from(*size)).sum();
    let bitrate = (bytes * 8 * u64::from(rate) / u64::from(length)) as u32;
    let matrix = numbers(&[0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000]);

    let mvhd = boxed(b"mvhd", &[&numbers(&[0, 0, 0, rate, length, 0x10000, 0x0100_0000, 0, 0]), &matrix, &[0; 24], &numbers(&[2])]);
    let tkhd = boxed(b"tkhd", &[&numbers(&[7, 0, 0, 1, 0, length, 0, 0, 0, 0x0100_0000]), &matrix, &[0; 8]]);
    let mdhd = boxed(b"mdhd", &[&numbers(&[0, 0, 0, rate, length, 0x55c4_0000])]);
    let hdlr = boxed(b"hdlr", &[&[0; 8], b"soun", &[0; 12], b"Audio\0"]);
    let dref = boxed(b"dref", &[&numbers(&[0, 1]), &boxed(b"url ", &[&numbers(&[1])])]);

    let config = u16::from(kind.profile) << 11 | u16::from(kind.rate) << 7 | u16::from(kind.channels) << 3;
    let decoder = [&[0x40, 0x15, 0, 0, 0][..], &numbers(&[bitrate, bitrate]), &[5, 2], &config.to_be_bytes()].concat();
    let stream = [&[0, 1, 0, 4, decoder.len() as u8][..], &decoder, &[6, 1, 2]].concat();
    let esds = boxed(b"esds", &[&[0; 4], &[3, stream.len() as u8], &stream]);
    let mp4a = boxed(b"mp4a", &[
        &[0, 0, 0, 0, 0, 0, 0, 1], &[0; 8], &[0, kind.channels, 0, 16, 0, 0, 0, 0],
        // Rates above 65535 do not fit here; the decoder reads the one in `esds`.
        &u16::try_from(rate).unwrap_or(0).to_be_bytes(), &[0, 0], &esds,
    ]);

    let mut offsets = Vec::new();
    let mut at = u64::from(audio);
    for chunk in sizes.chunks(FRAMES_PER_CHUNK) {
        offsets.push(u32::try_from(at)?);
        at += chunk.iter().map(|size| u64::from(*size)).sum::<u64>();
    }
    // Runs of equal chunks: the full ones, then a shorter last one.
    let full = frames / FRAMES_PER_CHUNK as u32;
    let rest = frames % FRAMES_PER_CHUNK as u32;
    let mut runs = Vec::new();
    if full > 0 { runs.push([1, FRAMES_PER_CHUNK as u32, 1]); }
    if rest > 0 { runs.push([full + 1, rest, 1]); }
    let sizes: Vec<u32> = sizes.iter().map(|size| u32::from(*size)).collect();
    let stbl = boxed(b"stbl", &[
        &boxed(b"stsd", &[&numbers(&[0, 1]), &mp4a]),
        &boxed(b"stts", &[&numbers(&[0, 1, frames, SAMPLES_PER_FRAME])]),
        &boxed(b"stsc", &[&numbers(&[0, runs.len() as u32]), &numbers(runs.as_flattened())]),
        &boxed(b"stsz", &[&numbers(&[0, 0, frames]), &numbers(&sizes)]),
        &boxed(b"stco", &[&numbers(&[0, offsets.len() as u32]), &numbers(&offsets)]),
    ]);
    let minf = boxed(b"minf", &[&boxed(b"smhd", &[&[0; 8]]), &boxed(b"dinf", &[&dref]), &stbl]);
    let trak = boxed(b"trak", &[&tkhd, &boxed(b"mdia", &[&mdhd, &hdlr, &minf])]);
    let meta = boxed(b"meta", &[&[0; 4], &boxed(b"hdlr", &[&[0; 8], b"mdirappl", &[0; 9]]), ilst]);
    Ok(boxed(b"moov", &[&mvhd, &trak, &boxed(b"udta", &[&meta])]))
}

fn boxed(name: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let length = 8 + parts.iter().map(|part| part.len()).sum::<usize>();
    let mut out = Vec::with_capacity(length);
    out.extend((length as u32).to_be_bytes());
    out.extend(name);
    parts.iter().for_each(|part| out.extend(*part));
    out
}

fn numbers(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|value| value.to_be_bytes()).collect()
}
