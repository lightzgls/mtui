//! Writes audio as a FLAC file.
//!
//! The samples pass through in blocks of a tenth of a second, so the length of
//! a song does not matter for memory. Each block is predicted from the samples
//! before it, and only the small differences are stored.

use std::io::{Seek, SeekFrom, Write};

use anyhow::{Context, Result, ensure};

use super::bits::Bits;

/// Samples per channel in every block but the last.
const BLOCK: usize = 4096;
const BITS: u32 = 16;
/// Differences of differences, up to four deep, are what FLAC calls the fixed
/// predictors.
const MAX_ORDER: usize = 4;
const MAX_PARTITION_ORDER: u32 = 5;
const HEAD: usize = 46;

/// Encodes interleaved `samples` into `out`, which must be empty. Returns the
/// number of samples per channel.
pub(super) fn write(
    mut samples: impl Iterator<Item = i16>,
    channels: usize,
    rate: u32,
    out: &mut (impl Write + Seek),
) -> Result<u64> {
    ensure!((1..=2).contains(&channels) && rate < 1 << 20, "The song has an unusual audio format");
    out.write_all(&[0; HEAD])?;
    let mut block = vec![Vec::with_capacity(BLOCK); channels];
    let (mut total, mut number) = (0u64, 0u32);
    let (mut smallest, mut largest) = (usize::MAX, 0);
    loop {
        block.iter_mut().for_each(Vec::clear);
        for index in 0..BLOCK * channels {
            let Some(sample) = samples.next() else { break };
            block[index % channels].push(i32::from(sample));
        }
        let length = block[channels - 1].len();
        block[0].truncate(length);
        if length == 0 {
            break;
        }
        let frame = frame(&block, number);
        out.write_all(&frame)?;
        (smallest, largest) = (smallest.min(frame.len()), largest.max(frame.len()));
        total += length as u64;
        number = number.checked_add(1).context("The song is too long for a FLAC file")?;
    }
    ensure!(total > 0 && total < 1 << 36, "The song has no audio");

    let mut head = Bits::default();
    head.bytes.extend(b"fLaC");
    // The description of the audio, 34 bytes long. The tags are added later.
    head.put(0, 8);
    head.put(34, 24);
    head.put(BLOCK as u64, 16);
    head.put(BLOCK as u64, 16);
    head.put(smallest as u64, 24);
    head.put(largest as u64, 24);
    head.put(rate.into(), 20);
    head.put(channels as u64 - 1, 3);
    head.put(u64::from(BITS) - 1, 5);
    head.put(total, 36);
    // No checksum of the whole song; every block has its own.
    head.bytes.extend([0; 16]);
    // Empty padding, marked as the last block of metadata. The tag library
    // cannot add tags when the block above is the last one.
    head.bytes.extend([0x81, 0, 0, 0]);
    debug_assert_eq!(head.bytes.len(), HEAD);
    out.seek(SeekFrom::Start(0))?;
    out.write_all(&head.bytes)?;
    out.seek(SeekFrom::End(0))?;
    Ok(total)
}

fn frame(block: &[Vec<i32>], number: u32) -> Vec<u8> {
    let length = block[0].len();
    // Left and right are often alike. Storing one of them, or their average,
    // together with their difference is then shorter.
    let (assignment, parts) = match block {
        [left, right] => {
            let side: Vec<i32> = left.iter().zip(right).map(|(l, r)| l - r).collect();
            let middle: Vec<i32> = left.iter().zip(right).map(|(l, r)| (l + r) >> 1).collect();
            let [l, r, s, m] = [(left.clone(), 0), (right.clone(), 0), (side, 1), (middle, 0)]
                .map(|(samples, wider)| Part::new(samples, BITS + wider));
            [(1, l.size + r.size), (8, l.size + s.size), (9, s.size + r.size), (10, m.size + s.size)]
                .into_iter()
                .min_by_key(|(_, size)| *size)
                .map(|(assignment, _)| match assignment {
                    1 => (1, vec![l, r]),
                    8 => (8, vec![l, s]),
                    9 => (9, vec![s, r]),
                    _ => (10, vec![m, s]),
                })
                .expect("there are four ways")
        }
        _ => (0, vec![Part::new(block[0].clone(), BITS)]),
    };

    let mut out = Bits::default();
    out.put(0xfff8, 16);
    // A length of 4096, or one that follows; the rate is in the file's head.
    out.put(if length == BLOCK { 12 } else { 7 }, 4);
    out.put(0, 4);
    out.put(assignment, 4);
    out.put(0b100, 3);
    out.put(0, 1);
    put_number(&mut out, number);
    if length != BLOCK {
        out.put(length as u64 - 1, 16);
    }
    let check = out.bytes.iter().fold(0, |crc, byte| crc_step(crc, *byte, 8, 0x07));
    out.put(check.into(), 8);
    parts.iter().for_each(|part| part.write(&mut out));
    out.align();
    let check = out.bytes.iter().fold(0, |crc, byte| crc_step(crc, *byte, 16, 0x8005));
    out.put(check.into(), 16);
    out.bytes
}

fn crc_step(crc: u16, byte: u8, width: u32, polynomial: u16) -> u16 {
    let top = 1u16 << (width - 1);
    let mask = ((1u32 << width) - 1) as u16;
    (0..8).fold(crc ^ u16::from(byte) << (width - 8), |crc, _| {
        if crc & top != 0 { crc << 1 ^ polynomial } else { crc << 1 }
    }) & mask
}

/// One channel of a block, prepared in the shortest form found.
struct Part {
    bits: u32,
    samples: Vec<i32>,
    order: usize,
    residual: Vec<i32>,
    partitions: Vec<u32>,
    /// Estimated length in bits.
    size: u64,
}

impl Part {
    fn new(samples: Vec<i32>, bits: u32) -> Self {
        let mut best: Option<(u64, usize, Vec<i32>)> = None;
        let mut residual = samples.clone();
        for order in 0..=MAX_ORDER.min(samples.len() - 1) {
            if order > 0 {
                // The first value has nothing before it and is stored in full.
                residual = residual.windows(2).map(|pair| pair[1] - pair[0]).collect();
            }
            let sum = residual.iter().map(|value| u64::from(value.unsigned_abs())).sum();
            if best.as_ref().is_none_or(|(least, ..)| sum < *least) {
                best = Some((sum, order, residual.clone()));
            }
        }
        let (_, order, residual) = best.expect("order 0 always fits");
        let (cost, partitions) = partition(&residual, samples.len(), order);
        Self { bits, size: cost + (order as u64 * u64::from(bits)), samples, order, residual, partitions }
    }

    fn write(&self, out: &mut Bits) {
        if self.samples.iter().all(|sample| *sample == self.samples[0]) {
            out.put(0, 8);
            out.put(self.samples[0] as u32 as u64, self.bits);
            return;
        }
        out.put((0b001000 | self.order as u64) << 1, 8);
        self.samples[..self.order].iter().for_each(|sample| out.put(*sample as u32 as u64, self.bits));
        // Four bits hold a parameter unless one of them is unusually large.
        let wide = self.partitions.iter().any(|parameter| *parameter > 14);
        out.put(wide.into(), 2);
        out.put(self.partitions.len().ilog2().into(), 4);
        let mut rest = self.residual.as_slice();
        for (index, parameter) in self.partitions.iter().enumerate() {
            out.put((*parameter).into(), if wide { 5 } else { 4 });
            let (part, after) = rest.split_at(partition_length(self.samples.len(), self.partitions.len(), self.order, index));
            rest = after;
            for value in part {
                let value = folded(*value);
                out.zeros(value >> parameter);
                out.put(1 << parameter | u64::from(value) & ((1 << parameter) - 1), parameter + 1);
            }
        }
    }
}

/// The first partition is shorter by the values stored in full.
fn partition_length(length: usize, partitions: usize, order: usize, index: usize) -> usize {
    length / partitions - if index == 0 { order } else { 0 }
}

/// Splits the differences so that quiet and loud passages each get a fitting
/// parameter. Returns the length in bits and the parameters.
fn partition(residual: &[i32], length: usize, order: usize) -> (u64, Vec<u32>) {
    (0..=MAX_PARTITION_ORDER)
        .map(|exponent| 1usize << exponent)
        .take_while(|count| length.is_multiple_of(*count) && length / count > order)
        .map(|count| {
            let mut rest = residual;
            let mut cost = 0;
            let parameters = (0..count)
                .map(|index| {
                    let (part, after) = rest.split_at(partition_length(length, count, order, index));
                    rest = after;
                    let sum: u64 = part.iter().map(|value| u64::from(folded(*value))).sum();
                    let parameter = (sum / part.len() as u64).checked_ilog2().unwrap_or(0);
                    cost += 5 + part.len() as u64 * u64::from(parameter + 1) + (sum >> parameter);
                    parameter
                })
                .collect();
            (cost, parameters)
        })
        .min_by_key(|(cost, _)| *cost)
        .expect("one partition always fits")
}

/// Small values of either sign as small positive ones.
fn folded(value: i32) -> u32 {
    (value << 1 ^ value >> 31) as u32
}

/// Writes a number in the variable length that UTF-8 also uses.
fn put_number(out: &mut Bits, value: u32) {
    if value < 0x80 {
        return out.put(value.into(), 8);
    }
    let more = (2..=6).find(|bytes| value >> (bytes * 5 + 1) == 0).unwrap_or(7) - 1;
    let lead = 0xff_u32 << (7 - more) & 0xff;
    out.put((lead | value >> (more * 6)).into(), 8);
    for index in (0..more).rev() {
        out.put((0x80 | value >> (index * 6) & 0x3f).into(), 8);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use symphonia::core::{audio::SampleBuffer, io::MediaSourceStream};

    /// Decodes with another implementation, which checks every block.
    fn decode(file: Vec<u8>) -> (Vec<i16>, u32, usize, Option<u64>) {
        let source = MediaSourceStream::new(Box::new(Cursor::new(file)), Default::default());
        let mut format = symphonia::default::get_probe()
            .format(&Default::default(), source, &Default::default(), &Default::default()).unwrap().format;
        let track = format.default_track().unwrap().codec_params.clone();
        let mut codec = symphonia::default::get_codecs().make(&track, &Default::default()).unwrap();
        let mut samples = Vec::new();
        while let Ok(packet) = format.next_packet() {
            let audio = codec.decode(&packet).unwrap();
            let mut buffer = SampleBuffer::<i16>::new(audio.capacity() as u64, *audio.spec());
            buffer.copy_interleaved_ref(audio);
            samples.extend_from_slice(buffer.samples());
        }
        (samples, track.sample_rate.unwrap(), track.channels.unwrap().count(), track.n_frames)
    }

    fn check(name: &str, samples: &[i16], channels: usize) -> f64 {
        let mut out = Cursor::new(Vec::new());
        let total = write(samples.iter().copied(), channels, 44_100, &mut out).unwrap();
        assert_eq!(total as usize, samples.len() / channels);
        let file = out.into_inner();
        let share = file.len() as f64 / (samples.len() * 2) as f64;
        let (back, rate, count, frames) = decode(file);
        assert_eq!((rate, count, frames), (44_100, channels, Some(total)), "{name}");
        assert!(back == samples, "{name} changed");
        share
    }

    /// The same numbers on every run.
    fn noise(seed: &mut u32) -> i16 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        *seed as i16
    }

    #[test]
    fn every_sample_survives() {
        let mut seed = 1;
        let tone = |i: usize, pitch: f64, loud: f64| ((i as f64 * pitch).sin() * loud) as i16;
        let music: Vec<i16> = (0..BLOCK * 6 + 777)
            .flat_map(|i| {
                let shared = tone(i, 0.03, 9000.0) + tone(i, 0.11, 3000.0);
                [shared + noise(&mut seed) / 512, shared + tone(i, 0.07, 500.0)]
            })
            .collect();
        assert!(check("music", &music, 2) < 0.6, "it should be much smaller than the samples");
        assert!(check("silence", &vec![0; BLOCK * 6], 2) < 0.01);
        let loud: Vec<i16> = (0..BLOCK * 4).map(|_| noise(&mut seed)).collect();
        check("noise", &loud, 2);
        check("mono", &loud, 1);
        let extremes: Vec<i16> = (0..BLOCK * 4).map(|i| if (i / 2 + i % 2) % 2 == 0 { i16::MIN } else { i16::MAX }).collect();
        check("extremes", &extremes, 2);
        for length in [1, 2, 3, 5, 16, 17, 4095] {
            check("short", &music[..length * 2], 2);
        }
    }

    #[test]
    fn block_numbers_grow_like_utf8() {
        for value in [0u32, 0x7f, 0x80, 0x7ff, 0x800, 0xffff, 0x10000, 0x10_ffff] {
            let mut bits = Bits::default();
            put_number(&mut bits, value);
            if let Some(expected) = char::from_u32(value) {
                assert_eq!(bits.bytes, expected.to_string().as_bytes(), "{value:#x}");
            }
        }
        let mut bits = Bits::default();
        put_number(&mut bits, 0x7fff_ffff);
        assert_eq!(bits.bytes, [0xfd, 0xbf, 0xbf, 0xbf, 0xbf, 0xbf]);
    }

    #[test]
    fn nothing_is_not_a_song() {
        assert!(write(std::iter::empty(), 2, 44_100, &mut Cursor::new(Vec::new())).is_err());
    }
}
