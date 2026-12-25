//! Writes audio as an MP3 file at 320 kbps.
//!
//! Each block of samples becomes 576 frequencies. How coarsely a band of them
//! is rounded follows its loudness, because loud sounds hide more noise, and
//! the whole is then made as fine as the fixed size of a frame allows. Every
//! frame stands on its own, so only a few blocks are in memory at a time.

use std::{
    f32::consts::{PI, SQRT_2},
    io::{Seek, SeekFrom, Write},
};

use anyhow::{Result, ensure};

use super::{
    bits::Bits,
    mp3_tables::{EXTRA_BITS, LONG, PAIRS, QUADS, SHORT, WINDOW},
};

const RATES: [u32; 3] = [44_100, 48_000, 32_000];
const BITRATE: u32 = 320_000;
/// Samples per channel in half a frame, and frequencies made from them.
const BLOCK: usize = 576;
const FRAME: u64 = 2 * BLOCK as u64;
const SLOTS: usize = 18;
/// How far the sound is behind after encoding, and after decoding as well.
const DELAY: u64 = 528;
const TOTAL_DELAY: u64 = DELAY + 529;
/// The most bits one channel of a block may take.
const MAX_BITS: u32 = 4095;
/// The largest value the format can store.
const MAX_VALUE: f32 = 8206.0;
/// Bits per scale factor, for the lower and the upper bands.
const FACTOR_BITS: [(u32, u32); 16] = [
    (0, 0), (0, 1), (0, 2), (0, 3), (3, 0), (1, 1), (1, 2), (1, 3),
    (2, 1), (2, 2), (2, 3), (3, 1), (3, 2), (3, 3), (4, 2), (4, 3),
];
/// How much of a band's loudness the noise in it follows, both in decibels.
const NOISE_FOLLOWS: f32 = 0.35;
/// Bands quieter than this, against full scale, get no finer steps.
const QUIET: f32 = 1e-6;

/// The shape of a block. A sudden sound is stored in three short windows, so
/// that its noise is not heard before it; `Start` and `Stop` lead in and out.
#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Long,
    Start,
    Short,
    Stop,
}

/// One block of all channels, split into 32 bands of 18 samples.
#[derive(Clone)]
struct Split {
    bands: Vec<[[f32; 32]; SLOTS]>,
    sudden: bool,
}

/// Encodes interleaved `samples` into `out`, which must be empty. Returns the
/// number of samples per channel.
pub(super) fn write(
    mut samples: impl Iterator<Item = f32>,
    channels: usize,
    rate: u32,
    out: &mut (impl Write + Seek),
) -> Result<u64> {
    let rate = RATES.iter().position(|known| *known == rate);
    let (Some(rate), 1..=2) = (rate, channels) else {
        anyhow::bail!("The song has an unusual audio format");
    };
    let mut encoder = Encoder::new(channels, rate);
    // Describes the song, so it can only be filled in at the end.
    let mut about = encoder.header(false);
    out.write_all(&vec![0; about.1])?;

    let (mut length, mut frames, mut bytes, mut check) = (0, 0u64, 0u64, 0);
    let mut before = encoder.silence();
    let mut now = encoder.split(&mut samples, &mut length);
    ensure!(length > 0, "The song has no audio");
    while frames * FRAME < length + TOTAL_DELAY {
        let second = encoder.split(&mut samples, &mut length);
        let after = encoder.split(&mut samples, &mut length);
        let frame = encoder.frame([&before, &now, &second, &after]);
        out.write_all(&frame)?;
        check = frame.iter().fold(check, |crc, byte| crc_step(crc, *byte));
        bytes += frame.len() as u64;
        frames += 1;
        (before, now) = (second, after);
    }

    let frame = &mut about.0;
    let size = about.1;
    frame.zeros(encoder.side() as u32 * 8);
    frame.bytes.extend(b"Info");
    frame.put(0b1111, 32);
    frame.put(frames, 32);
    frame.put(bytes + size as u64, 32);
    // Where to find each percent of the song.
    frame.bytes.extend((0..100).map(|percent| (percent * 256 / 100) as u8));
    frame.put(0, 32);
    // The format of this part was introduced by LAME, and players only read it
    // under that name. It tells them what to leave out at both ends.
    frame.bytes.extend(b"LAME MTUI");
    frame.put(1, 8);
    frame.bytes.extend([0; 10]);
    frame.put(255, 8);
    frame.put(DELAY, 12);
    frame.put(frames * FRAME - length - DELAY, 12);
    frame.put(0, 32);
    frame.put(bytes + size as u64, 32);
    frame.put(check.into(), 16);
    let check = frame.bytes.iter().fold(0, |crc, byte| crc_step(crc, *byte));
    frame.put(check.into(), 16);
    frame.bytes.resize(size, 0);
    out.seek(SeekFrom::Start(0))?;
    out.write_all(&frame.bytes)?;
    out.seek(SeekFrom::End(0))?;
    Ok(length)
}

fn crc_step(crc: u16, byte: u8) -> u16 {
    (0..8).fold(crc ^ u16::from(byte), |crc, _| if crc & 1 != 0 { crc >> 1 ^ 0xa001 } else { crc >> 1 })
}

struct Encoder {
    channels: usize,
    rate: usize,
    /// The last 512 samples of each channel, newest first.
    recent: Vec<[f32; 512]>,
    /// How loud the last three sixths of a block were in each channel.
    loudness: Vec<[f32; 3]>,
    before_short: bool,
    /// What rounding the size of frames down has left over so far.
    remainder: u32,
    window: [f32; 512],
    waves: [[f32; 32]; 32],
    long: [[f32; 36]; SLOTS],
    short: [[f32; 12]; 6],
}

impl Encoder {
    fn new(channels: usize, rate: usize) -> Self {
        let window = std::array::from_fn(|i| {
            let value = match i {
                0..=256 => WINDOW[i],
                _ if i % 64 == 0 => WINDOW[512 - i],
                _ => -WINDOW[512 - i],
            };
            value as f32 / 65536.0 / 32.0
        });
        let wave = |half: f32, i: usize, k: usize| {
            (PI / (4.0 * half) * (2 * i + 1 + half as usize) as f32 * (2 * k + 1) as f32).cos() * 2.0 / half
        };
        Self {
            channels,
            rate,
            recent: vec![[0.0; 512]; channels],
            loudness: vec![[0.0; 3]; channels],
            before_short: false,
            remainder: 0,
            window,
            waves: std::array::from_fn(|band| {
                std::array::from_fn(|k| (((2 * band + 1) * k) as f32 * PI / 64.0).cos())
            }),
            long: std::array::from_fn(|k| std::array::from_fn(|i| wave(18.0, i, k))),
            short: std::array::from_fn(|k| {
                std::array::from_fn(|i| wave(6.0, i, k) * (PI / 12.0 * (i as f32 + 0.5)).sin())
            }),
        }
    }

    fn silence(&self) -> Split {
        Split { bands: vec![[[0.0; 32]; SLOTS]; self.channels], sudden: false }
    }

    /// Reads the next block, or silence after the end.
    fn split(&mut self, samples: &mut impl Iterator<Item = f32>, length: &mut u64) -> Split {
        let mut split = self.silence();
        for slot in 0..SLOTS {
            self.recent.iter_mut().for_each(|recent| recent.copy_within(..480, 32));
            for at in (0..32).rev() {
                let mut heard = false;
                for recent in &mut self.recent {
                    let sample = samples.next();
                    heard |= sample.is_some();
                    recent[at] = sample.unwrap_or(0.0);
                }
                *length += u64::from(heard);
            }
            for (recent, bands) in self.recent.iter().zip(&mut split.bands) {
                let mut sums = [0.0; 64];
                for (i, (sample, weight)) in recent.iter().zip(&self.window).enumerate() {
                    sums[i % 64] += sample * weight;
                }
                // The waves repeat themselves, so half of the sums can be joined.
                let joined: [f32; 32] = std::array::from_fn(|k| match k {
                    0 => sums[16],
                    1..=16 => sums[16 + k] + sums[16 - k],
                    _ => sums[16 + k] - sums[80 - k],
                });
                for (band, wave) in self.waves.iter().enumerate() {
                    let value: f32 = wave.iter().zip(&joined).map(|(a, b)| a * b).sum();
                    // Every other band is upside down.
                    bands[slot][band] = if slot % 2 == 1 && band % 2 == 1 { -value } else { value };
                }
            }
        }
        for (bands, loudness) in split.bands.iter().zip(&mut self.loudness) {
            let now = [0, 1, 2].map(|part| {
                bands[part * 6..][..6].iter().flat_map(|slot| &slot[3..]).map(|value| value * value).sum::<f32>()
            });
            let all = [loudness[0], loudness[1], loudness[2], now[0], now[1], now[2]];
            split.sudden |= (2..6usize).any(|at| {
                let earlier = &all[at.saturating_sub(3)..at];
                all[at] > 1e-5 && all[at] > 10.0 * earlier.iter().sum::<f32>() / earlier.len() as f32
            });
            *loudness = now;
        }
        split
    }

    /// The 576 frequencies of one channel, in the order they are stored in.
    fn frequencies(&self, before: &[[f32; 32]; SLOTS], now: &[[f32; 32]; SLOTS], shape: Shape) -> [f32; BLOCK] {
        let mut lines = [0.0; BLOCK];
        for band in 0..32 {
            let mut time: [f32; 36] =
                std::array::from_fn(|i| if i < SLOTS { before[i][band] } else { now[i - SLOTS][band] });
            if shape == Shape::Short {
                for window in 0..3 {
                    for (k, wave) in self.short.iter().enumerate() {
                        let value = wave.iter().zip(&time[6 + 6 * window..]).map(|(a, b)| a * b).sum();
                        lines[self.short_place(band * 6 + k, window)] = value;
                    }
                }
                continue;
            }
            for (i, sample) in time.iter_mut().enumerate() {
                let long = (PI / 36.0 * (i as f32 + 0.5)).sin();
                let steep = |i: usize| (PI / 12.0 * (i as f32 + 0.5)).sin();
                *sample *= match (shape, i) {
                    (Shape::Start, 18..24) | (Shape::Stop, 12..18) => 1.0,
                    (Shape::Start, 24..30) => steep(i - 18),
                    (Shape::Stop, 6..12) => steep(i - 6),
                    (Shape::Start, 30..) | (Shape::Stop, ..6) => 0.0,
                    _ => long,
                };
            }
            for (k, wave) in self.long.iter().enumerate() {
                lines[band * SLOTS + k] = wave.iter().zip(&time).map(|(a, b)| a * b).sum();
            }
        }
        if shape != Shape::Short {
            // Neighbouring bands overlap. This removes what they share.
            const SHARED: [f32; 8] = [-0.6, -0.535, -0.33, -0.185, -0.095, -0.041, -0.0142, -0.0037];
            for edge in (SLOTS..BLOCK).step_by(SLOTS) {
                for (i, shared) in SHARED.iter().enumerate() {
                    let size = (1.0 + shared * shared).sqrt();
                    let (below, above) = (lines[edge - 1 - i], lines[edge + i]);
                    lines[edge - 1 - i] = (below + above * shared) / size;
                    lines[edge + i] = (above - below * shared) / size;
                }
            }
        }
        lines
    }

    /// Short blocks are stored band by band, each with its three windows.
    fn short_place(&self, line: usize, window: usize) -> usize {
        let bands = &SHORT[self.rate];
        let band = bands.partition_point(|start| *start <= line) - 1;
        let (start, end) = (bands[band], bands[band + 1]);
        start * 3 + window * (end - start) + line - start
    }

    /// Bytes of a frame that describe its audio.
    fn side(&self) -> usize {
        if self.channels == 2 { 32 } else { 17 }
    }

    /// Starts a frame. Returns its size in bytes too.
    fn header(&mut self, middle: bool) -> (Bits, usize) {
        let rate = RATES[self.rate];
        let size = 144 * BITRATE;
        self.remainder += size % rate;
        let longer = self.remainder >= rate;
        self.remainder -= if longer { rate } else { 0 };
        let mut out = Bits::default();
        out.put(0xfffb, 16);
        out.put(14, 4);
        out.put(self.rate as u64, 2);
        out.put(u64::from(longer) << 1, 2);
        out.put(if self.channels == 2 { 1 } else { 3 }, 2);
        out.put(u64::from(middle) << 1, 2);
        out.put(0b0100, 4);
        (out, (size / rate) as usize + usize::from(longer))
    }

    /// Encodes the two blocks in the middle.
    fn frame(&mut self, blocks: [&Split; 4]) -> Vec<u8> {
        let mut spectra = Vec::with_capacity(4);
        for at in 1..=2 {
            let next = blocks[at + 1].sudden;
            let short = blocks[at].sudden || self.before_short && next;
            let shape = match (short, next, self.before_short) {
                (true, ..) => Shape::Short,
                (_, true, _) => Shape::Start,
                (_, _, true) => Shape::Stop,
                _ => Shape::Long,
            };
            self.before_short = short;
            for channel in 0..self.channels {
                let (before, now) = (&blocks[at - 1].bands[channel], &blocks[at].bands[channel]);
                spectra.push((self.frequencies(before, now, shape), shape));
            }
        }
        // Left and right are often alike. Their middle and their difference
        // then need less space.
        let middle = self.channels == 2 && {
            let (mut apart, mut joined) = (0.0, 0.0);
            for pair in spectra.chunks(2) {
                for (left, right) in pair[0].0.iter().zip(&pair[1].0) {
                    let size = |value: f32| (value.abs() + 1e-4).ln();
                    apart += size(*left) + size(*right);
                    joined += size((left + right) / SQRT_2) + size((left - right) / SQRT_2);
                }
            }
            joined < apart
        };
        if middle {
            for pair in spectra.chunks_mut(2) {
                let [left, right] = pair else { unreachable!() };
                for (left, right) in left.0.iter_mut().zip(&mut right.0) {
                    (*left, *right) = ((*left + *right) / SQRT_2, (*left - *right) / SQRT_2);
                }
            }
        }
        let parts: Vec<_> = spectra.into_iter().map(|(lines, shape)| Part::new(lines, shape, self.rate)).collect();
        let (mut out, size) = self.header(middle);
        let room = (size - 4 - self.side()) as u32 * 8;
        let chosen = distribute(&parts, room);

        // Nothing is borrowed from earlier frames.
        out.zeros(9 + if self.channels == 2 { 3 } else { 5 } + 4 * self.channels as u32);
        for (part, stored) in parts.iter().zip(&chosen) {
            part.describe(stored, &mut out);
        }
        for (part, stored) in parts.iter().zip(&chosen) {
            part.write(stored, &mut out);
        }
        out.align();
        out.bytes.resize(size, 0);
        out.bytes
    }
}

/// Rounds all parts as finely as `room` bits allow.
fn distribute(parts: &[Part], room: u32) -> Vec<Stored> {
    let common = |least: &[i32]| {
        finest(|step| parts.iter().zip(least).map(|(part, least)| part.bits(step.max(*least))).sum::<u32>() <= room)
    };
    // The same step for all, except where a part would get too long.
    let mut least = vec![-210; parts.len()];
    let mut step = common(&least);
    if parts.iter().any(|part| part.bits(step - 1) > MAX_BITS) {
        least = parts.iter().map(|part| finest(|step| part.bits(step) <= MAX_BITS)).collect();
        step = common(&least);
    }
    let mut steps: Vec<i32> = least.iter().map(|least| step.max(*least)).collect();
    let mut left = room - parts.iter().zip(&steps).map(|(part, step)| part.bits(*step)).sum::<u32>();
    // What is left may be enough for some of them to be finer.
    for ((part, step), least) in parts.iter().zip(&mut steps).zip(&least) {
        let more = part.bits((*step - 1).max(*least)).saturating_sub(part.bits(*step));
        if *step > *least && more <= left {
            left -= more;
            *step -= 1;
        }
    }
    parts.iter().zip(steps).map(|(part, step)| part.store(step).expect("the size was checked")).collect()
}

/// The smallest step that `fits`. The largest always does.
fn finest(fits: impl Fn(i32) -> bool) -> i32 {
    let (mut low, mut high) = (-210i32, 255);
    while low < high {
        let middle = (low + high).div_euclid(2);
        if fits(middle) { high = middle } else { low = middle + 1 }
    }
    low
}

/// One channel of a block, ready to be rounded.
struct Part {
    shape: Shape,
    rate: usize,
    negative: Vec<bool>,
    /// Sizes to the power of 3/4, which is how the format spaces its steps.
    sizes: Vec<f32>,
    largest: f32,
    /// How many times finer each band is than the coarsest, in steps of 3 dB.
    factors: Vec<u8>,
    /// Index into [`FACTOR_BITS`].
    factor_kind: usize,
    /// The step of the coarsest band against the common one, in 1.5 dB.
    offset: i32,
}

/// A part after rounding.
struct Stored {
    gain: i32,
    values: [u16; BLOCK],
    layout: Layout,
}

/// Which code table is used where.
struct Layout {
    /// Values in the first part of the spectrum, which are stored in pairs.
    pairs: usize,
    /// Groups of four small values after it.
    fours: usize,
    small_table: usize,
    ends: [usize; 3],
    tables: [usize; 3],
    counts: [usize; 2],
    bits: u32,
}

impl Part {
    fn new(lines: [f32; BLOCK], shape: Shape, rate: usize) -> Self {
        let short = shape == Shape::Short;
        // Where the bands end. The last band, or three, cannot be made finer.
        let ends: Vec<usize> = if short {
            SHORT[rate].windows(2).flat_map(|band| (1..=3).map(|n| band[0] * 3 + (band[1] - band[0]) * n)).collect()
        } else {
            LONG[rate][1..].to_vec()
        };
        let (finer, low) = if short { (36, 18) } else { (21, 11) };
        let mut start = 0;
        let steps: Vec<Option<f32>> = ends
            .iter()
            .map(|end| {
                let band = &lines[std::mem::replace(&mut start, *end)..*end];
                let power = band.iter().map(|line| line * line).sum::<f32>() / band.len() as f32;
                (power > QUIET * QUIET).then(|| power.log2() / 2.0 * NOISE_FOLLOWS)
            })
            .collect();
        let coarsest = steps.iter().flatten().copied().reduce(f32::max).unwrap_or(0.0);
        let factors: Vec<u8> = steps[..finer]
            .iter()
            .enumerate()
            .map(|(band, step)| {
                let finer = step.map_or(0.0, |step| (2.0 * (coarsest - step)).round());
                finer.min(if band < low { 15.0 } else { 7.0 }) as u8
            })
            .collect();
        let width = |factors: &[u8]| 8 - factors.iter().max().unwrap_or(&0).leading_zeros();
        let (lower, upper) = (width(&factors[..low]), width(&factors[low..]));
        let factor_kind = (0..16)
            .filter(|kind| FACTOR_BITS[*kind].0 >= lower && FACTOR_BITS[*kind].1 >= upper)
            .min_by_key(|kind| FACTOR_BITS[*kind].0 * low as u32 + FACTOR_BITS[*kind].1 * (finer - low) as u32)
            .expect("the last kind fits all");

        let mut start = 0;
        let mut sizes = Vec::with_capacity(BLOCK);
        for (band, end) in ends.iter().enumerate() {
            let factor = factors.get(band).copied().unwrap_or(0);
            let finer = (f32::from(factor) * 0.375).exp2();
            sizes.extend(lines[std::mem::replace(&mut start, *end)..*end].iter().map(|line| line.abs().powf(0.75) * finer));
        }
        Self {
            shape,
            rate,
            negative: lines.iter().map(|line| *line < 0.0).collect(),
            largest: sizes.iter().copied().fold(0.0, f32::max),
            sizes,
            factors,
            factor_kind,
            offset: (4.0 * coarsest).round() as i32,
        }
    }

    /// Rounds everything to `step`, or `None` when that is out of range.
    fn store(&self, step: i32) -> Option<Stored> {
        let gain = (step + self.offset).min(45);
        let scale = (gain as f32 * -0.1875).exp2();
        if gain < -210 || self.largest * scale > MAX_VALUE {
            return None;
        }
        // Just below one half, as larger values are spaced more widely.
        let values = std::array::from_fn(|i| (self.sizes[i] * scale + 0.4054) as u16);
        let layout = self.layout(&values);
        Some(Stored { gain, values, layout })
    }

    fn bits(&self, step: i32) -> u32 {
        self.store(step).map_or(1 << 20, |stored| stored.layout.bits + self.factor_bits())
    }

    /// The number of lower and upper scale factors.
    fn split(&self) -> (usize, usize) {
        if self.shape == Shape::Short { (18, 18) } else { (11, 10) }
    }

    fn factor_bits(&self) -> u32 {
        let ((lower, upper), (low, high)) = (FACTOR_BITS[self.factor_kind], self.split());
        lower * low as u32 + upper * high as u32
    }

    fn layout(&self, values: &[u16; BLOCK]) -> Layout {
        let used = values.iter().rposition(|value| *value != 0).map_or(0, |last| (last + 2) & !1);
        let mut pairs = used;
        while pairs >= 4 && values[pairs - 4..pairs].iter().all(|value| *value <= 1) {
            pairs -= 4;
        }
        let small = &values[pairs..used];
        let costs = [0, 1].map(|table| small.chunks(4).map(|four| QUADS[table][four_index(four)] >> 16).sum::<u32>());
        let small_table = usize::from(costs[1] < costs[0]);
        let bands = &LONG[self.rate];
        let (counts, ends) = if self.shape == Shape::Long {
            // About a third of the bands for each table.
            let count = bands.partition_point(|start| *start < pairs);
            let first = count.div_ceil(3).max(1);
            let second = (count - first.min(count)).div_ceil(2).clamp(1, 8);
            ([first - 1, second - 1], [bands[first].min(pairs), bands[first + second].min(pairs), pairs])
        } else {
            ([0; 2], [pairs.min(36), pairs, pairs])
        };
        let mut bits = costs[small_table] + small.iter().map(|value| u32::from(*value)).sum::<u32>();
        let mut start = 0;
        let tables = ends.map(|end| {
            let (table, cost) = best_table(&values[std::mem::replace(&mut start, end)..end]);
            bits += cost;
            table
        });
        Layout { pairs, fours: small.len() / 4, small_table, ends, tables, counts, bits }
    }

    fn describe(&self, stored: &Stored, out: &mut Bits) {
        let layout = &stored.layout;
        out.put((layout.bits + self.factor_bits()).into(), 12);
        out.put(layout.pairs as u64 / 2, 9);
        out.put((stored.gain + 210) as u64, 8);
        out.put(self.factor_kind as u64, 4);
        out.put((self.shape != Shape::Long).into(), 1);
        if self.shape == Shape::Long {
            layout.tables.iter().for_each(|table| out.put(*table as u64, 5));
            out.put(layout.counts[0] as u64, 4);
            out.put(layout.counts[1] as u64, 3);
        } else {
            out.put(self.shape as u64, 2);
            out.put(0, 1);
            layout.tables[..2].iter().for_each(|table| out.put(*table as u64, 5));
            out.put(0, 9);
        }
        out.put(0, 2);
        out.put(layout.small_table as u64, 1);
    }

    fn write(&self, stored: &Stored, out: &mut Bits) {
        let (lower, upper) = FACTOR_BITS[self.factor_kind];
        for (band, factor) in self.factors.iter().enumerate() {
            out.put((*factor).into(), if band < self.split().0 { lower } else { upper });
        }
        let layout = &stored.layout;
        let sign = |out: &mut Bits, at: usize| {
            if stored.values[at] != 0 {
                out.put(self.negative[at].into(), 1);
            }
        };
        let mut start = 0;
        for (table, end) in layout.tables.iter().zip(layout.ends) {
            for at in (std::mem::replace(&mut start, end)..end).step_by(2) {
                let pair = [stored.values[at], stored.values[at + 1]];
                let Some(code) = pair_code(*table, pair) else { continue };
                out.put((code & 0xffff).into(), code >> 16);
                for (i, value) in pair.into_iter().enumerate() {
                    if *table >= 16 && value >= 15 {
                        out.put((value - 15).into(), EXTRA_BITS[table - 16]);
                    }
                    sign(out, at + i);
                }
            }
        }
        for at in (layout.pairs..layout.pairs + layout.fours * 4).step_by(4) {
            let code = QUADS[layout.small_table][four_index(&stored.values[at..at + 4])];
            out.put((code & 0xffff).into(), code >> 16);
            (at..at + 4).for_each(|at| sign(out, at));
        }
    }
}

fn four_index(four: &[u16]) -> usize {
    four.iter().fold(0, |index, value| index * 2 + usize::from(*value))
}

/// The code for a pair, or `None` in table 0, which is for silence.
fn pair_code(table: usize, [x, y]: [u16; 2]) -> Option<u32> {
    let codes = PAIRS[match table {
        0..16 => table,
        16..24 => 16,
        _ => 24,
    }];
    let width = codes.len().isqrt();
    (width > 0).then(|| codes[usize::from(x.min(15)) * width + usize::from(y.min(15))])
}

/// The table that stores `values` in the fewest bits, and how many.
fn best_table(values: &[u16]) -> (usize, u32) {
    let largest = values.iter().copied().max().unwrap_or(0);
    let wide = |from: usize| (from..from + 8).find(|table| 15 + (1u32 << EXTRA_BITS[table - 16]) > largest.into()).unwrap_or(from + 7);
    let (wide, wider) = (wide(16), wide(24));
    let choices: &[usize] = match largest {
        0 => return (0, 0),
        1 => &[1],
        2 => &[2, 3],
        3 => &[5, 6],
        4..=5 => &[7, 8, 9],
        6..=7 => &[10, 11, 12],
        8..=15 => &[13, 15],
        _ => &[wide, wider],
    };
    choices
        .iter()
        .map(|table| {
            let extra = if *table >= 16 { EXTRA_BITS[table - 16] } else { 0 };
            let bits = values
                .chunks(2)
                .map(|pair| {
                    let code = pair_code(*table, [pair[0], pair[1]]).map_or(0, |code| code >> 16);
                    code + pair.iter().map(|value| u32::from(*value > 0) + if *value >= 15 { extra } else { 0 }).sum::<u32>()
                })
                .sum();
            (*table, bits)
        })
        .min_by_key(|(_, bits)| *bits)
        .expect("there is always a choice")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use symphonia::core::{audio::SampleBuffer, formats::FormatOptions, io::MediaSourceStream};

    /// Decodes with another implementation, leaving out what the file says is
    /// only padding.
    fn decode(file: Vec<u8>) -> Vec<f32> {
        let source = MediaSourceStream::new(Box::new(Cursor::new(file)), Default::default());
        let options = FormatOptions { enable_gapless: true, ..Default::default() };
        let mut format = symphonia::default::get_probe()
            .format(&Default::default(), source, &options, &Default::default()).unwrap().format;
        let track = format.default_track().unwrap().codec_params.clone();
        let mut codec = symphonia::default::get_codecs().make(&track, &Default::default()).unwrap();
        let mut samples = Vec::new();
        while let Ok(packet) = format.next_packet() {
            let audio = codec.decode(&packet).unwrap();
            if audio.frames() == 0 { continue; }
            let mut buffer = SampleBuffer::<f32>::new(audio.capacity() as u64, *audio.spec());
            buffer.copy_interleaved_ref(audio);
            samples.extend_from_slice(buffer.samples());
        }
        samples
    }

    /// How far the noise is below the sound, in decibels.
    fn quality(samples: &[f32], channels: usize, rate: u32) -> f32 {
        let mut out = Cursor::new(Vec::new());
        let length = write(samples.iter().copied(), channels, rate, &mut out).unwrap();
        assert_eq!(length as usize, samples.len() / channels);
        let back = decode(out.into_inner());
        assert_eq!(back.len(), samples.len(), "the ends are cut exactly");
        let sound: f32 = samples.iter().map(|value| value * value).sum();
        let noise: f32 = samples.iter().zip(&back).map(|(a, b)| (a - b) * (a - b)).sum();
        10.0 * (sound / noise.max(1e-12)).log10()
    }

    fn tone(i: usize, pitch: f32, loud: f32) -> f32 {
        (i as f32 * pitch).sin() * loud
    }

    fn music(length: usize) -> Vec<f32> {
        (0..length)
            .flat_map(|i| {
                let shared = tone(i, 0.03, 0.3) + tone(i, 0.11, 0.1) + tone(i, 0.9, 0.02);
                [shared + tone(i, 0.31, 0.05), shared + tone(i, 0.07, 0.02)]
            })
            .collect()
    }

    #[test]
    fn the_sound_survives() {
        for rate in RATES {
            let result = quality(&music(30_000), 2, rate);
            assert!(result > 50.0, "{rate}: {result}");
        }
        let left: Vec<f32> = music(30_000).into_iter().step_by(2).collect();
        let mono = quality(&left, 1, 44_100);
        assert!(mono > 50.0, "mono: {mono}");
    }

    #[test]
    fn noise_is_not_heard_before_a_sudden_sound() {
        let mut seed = 1u32;
        let samples: Vec<f32> = (0..20_000)
            .flat_map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let hit = if i < 10_000 { 0.0 } else { (-((i - 10_000) as f32) / 2000.0).exp() };
                [(seed >> 16) as f32 / 65536.0 * hit - hit / 2.0; 2]
            })
            .collect();
        let mut out = Cursor::new(Vec::new());
        write(samples.iter().copied(), 2, 44_100, &mut out).unwrap();
        let back = decode(out.into_inner());
        let loudest = back[..(10_000 - 300) * 2].iter().fold(0.0f32, |most, value| most.max(value.abs()));
        assert!(loudest < 1e-3, "{loudest}");
    }

    #[test]
    fn extremes_and_short_songs_are_valid() {
        let mut seed = 1u32;
        let noise: Vec<f32> = (0..40_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 16) as f32 / 32768.0 - 1.0
            })
            .collect();
        let loud = quality(&noise, 2, 44_100);
        assert!(loud > 10.0, "{loud}");
        let square: Vec<f32> = (0..40_000).map(|i| if i / 100 % 2 == 0 { 1.0 } else { -1.0 }).collect();
        let hard = quality(&square, 2, 44_100);
        assert!(hard > 20.0, "{hard}");
        quality(&vec![0.0; 40_000], 2, 44_100);
        for length in [1, 2, 95, 96, 1151, 1152, 1153] {
            quality(&music(length), 2, 44_100);
        }
        assert!(write(std::iter::empty(), 2, 44_100, &mut Cursor::new(Vec::new())).is_err());
        assert!(write([0.0; 4].into_iter(), 2, 22_050, &mut Cursor::new(Vec::new())).is_err());
    }
}
