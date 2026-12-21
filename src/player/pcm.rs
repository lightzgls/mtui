//! Feed the output device from bounded PCM blocks. Network reads and AAC
//! decoding run on a producer thread, never in the device callback.
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use rodio::{ChannelCount, SampleRate, Source};

use super::chunked::StreamLink;

const FRAMES: usize = 1024;
// About half a second at 48 kHz, 192 KiB for stereo f32.
const BLOCKS: usize = 24;
// Start with ~65 ms at 48 kHz. After actual starvation collect ~250 ms
// before resuming, so a trickle does not cause repeated start/stop cycles.
const START: usize = 3;
const REFILL: usize = 12;

pub(super) struct Pcm {
    blocks: Receiver<Vec<f32>>,
    recycle: SyncSender<Vec<f32>>,
    ready: VecDeque<Vec<f32>>,
    threshold: usize,
    offset: usize,
    silence: usize,
    played: u64,
    channels: ChannelCount,
    rate: SampleRate,
    link: StreamLink,
}

impl Pcm {
    pub(super) fn prepare(
        mut source: impl Source + Send + 'static,
        link: &StreamLink,
    ) -> Result<Self> {
        let channels = source.channels();
        let rate = source.sample_rate();
        let size = FRAMES * usize::from(channels.get());
        let (tx, blocks) = sync_channel(BLOCKS);
        // Each block belongs to exactly one of the decoder, ready queue or
        // free list. No per-packet heap allocation on the output path.
        let (recycle, free) = sync_channel(BLOCKS);
        for _ in 0..BLOCKS {
            recycle.send(Vec::with_capacity(size))?;
        }
        let producer = link.clone();
        thread::Builder::new()
            .name("mtui-decode".into())
            .spawn(move || {
                while let Ok(mut block) = free.recv() {
                    if producer.cancelled() {
                        break;
                    }
                    block.clear();
                    block.extend(source.by_ref().take(size));
                    if block.is_empty() || tx.send(block).is_err() {
                        break;
                    }
                }
            })
            .context("could not start audio decoder")?;
        Ok(Self {
            blocks,
            recycle,
            ready: VecDeque::with_capacity(BLOCKS),
            threshold: START,
            offset: 0,
            silence: 0,
            played: 0,
            channels,
            rate,
            link: link.clone(),
        })
    }
}

impl Iterator for Pcm {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.silence > 0 {
            self.silence -= 1;
            return Some(0.0);
        }
        while self.ready.len() < self.threshold {
            match self.blocks.try_recv() {
                Ok(block) => self.ready.push_back(block),
                // Drain the last partial buffer even on a very short track.
                Err(TryRecvError::Disconnected) => break,
                Err(TryRecvError::Empty) => {
                    if self.threshold == 1 {
                        self.threshold = REFILL;
                    }
                    let frames = (self.rate.get() / 200).max(1) as usize;
                    self.silence = frames * usize::from(self.channels.get()) - 1;
                    return Some(0.0);
                }
            }
        }
        self.threshold = 1;
        let block = self.ready.front()?;
        let sample = block[self.offset];
        self.offset += 1;
        self.played += 1;
        if self.offset == block.len() {
            self.offset = 0;
            if let Some(used) = self.ready.pop_front() {
                let _ = self.recycle.try_send(used);
            }
            let frames = self.played / u64::from(self.channels.get());
            self.link.set_played(frames, self.rate.get());
        }
        Some(sample)
    }
}

impl Source for Pcm {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> ChannelCount {
        self.channels
    }
    fn sample_rate(&self) -> SampleRate {
        self.rate
    }
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (SyncSender<Vec<f32>>, Pcm) {
        let (tx, blocks) = sync_channel(BLOCKS);
        let source = Pcm {
            blocks,
            recycle: sync_channel(BLOCKS).0,
            ready: VecDeque::from([vec![0.25, 0.5]]),
            threshold: 1,
            offset: 0,
            silence: 0,
            played: 0,
            channels: ChannelCount::new(2).unwrap(),
            rate: SampleRate::new(1000).unwrap(),
            link: StreamLink::default(),
        };
        (tx, source)
    }

    #[test]
    fn a_short_stall_is_absorbed_and_a_trickle_does_not_restart_the_clock() {
        let (tx, mut source) = fixture();
        for _ in 0..BLOCKS {
            tx.send(vec![0.25, 0.5]).unwrap();
        }
        for _ in 0..=BLOCKS {
            assert_eq!(source.by_ref().take(2).collect::<Vec<_>>(), [0.25, 0.5]);
        }
        let position = source.link.played();
        for _ in 0..REFILL {
            assert!(source.by_ref().take(10).all(|sample| sample == 0.0));
            assert_eq!(source.link.played(), position);
            tx.send(vec![0.75, 1.0]).unwrap();
        }
        for _ in 0..REFILL {
            assert_eq!(source.by_ref().take(2).collect::<Vec<_>>(), [0.75, 1.0]);
        }
    }

    #[test]
    fn short_final_block_is_drained_without_waiting_for_a_full_queue() {
        let (tx, mut source) = fixture();
        source.threshold = START;
        drop(tx);
        assert_eq!(source.collect::<Vec<_>>(), [0.25, 0.5]);
    }

    #[test]
    fn starvation_is_silence_without_clock_drift_or_channel_swaps() {
        let (tx, mut source) = fixture();
        let link = source.link.clone();
        assert_eq!(source.by_ref().take(2).collect::<Vec<_>>(), [0.25, 0.5]);
        assert_eq!(source.next(), Some(0.0));
        tx.send(vec![0.75, 1.0]).unwrap();
        drop(tx);
        assert_eq!(source.by_ref().take(9).collect::<Vec<_>>(), [0.0; 9]);
        assert_eq!(link.played(), Duration::from_millis(1));
        assert_eq!(source.collect::<Vec<_>>(), [0.75, 1.0]);
        assert_eq!(link.played(), Duration::from_millis(2));
    }
}
