use std::{
    sync::{Arc, atomic::AtomicU32, atomic::Ordering::Relaxed},
    time::Duration,
};

use crossbeam_channel::{Receiver, TryRecvError};
use rodio::Source;

use crate::{Progress, Session, decode::AudioInfo};

/// Runs on Rodio's output thread. A dry queue yields silence for an entire frame.
pub(crate) struct PcmSource {
    info: AudioInfo,
    receiver: Receiver<Vec<f32>>,
    volume: Arc<AtomicU32>,
    session: Arc<Session>,
    progress: Arc<Progress>,
    chunk: Vec<f32>,
    offset: usize,
    channel: u16,
    audible_frame: bool,
    frame_volume: f32,
}

impl PcmSource {
    pub(crate) fn new(
        info: AudioInfo,
        receiver: Receiver<Vec<f32>>,
        volume: Arc<AtomicU32>,
        session: Arc<Session>,
        progress: Arc<Progress>,
    ) -> Self {
        Self {
            info,
            receiver,
            volume,
            session,
            progress,
            chunk: Vec::new(),
            offset: 0,
            channel: 0,
            audible_frame: false,
            frame_volume: 1.0,
        }
    }
}

impl Iterator for PcmSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.channel == 0 {
            if self.session.cancelled.load(Relaxed)
                || self.progress.cancelled.load(Relaxed)
                || self.progress.error.get().is_some()
                || self.progress.finished.load(Relaxed)
            {
                return None;
            }
            if self.offset == self.chunk.len() {
                match self.receiver.try_recv() {
                    Ok(chunk) => {
                        self.chunk = chunk;
                        self.offset = 0;
                    }
                    Err(TryRecvError::Disconnected) if self.progress.decoded_eof.load(Relaxed) => {
                        self.progress.finished.store(true, Relaxed);
                        return None;
                    }
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => {}
                }
            }
            self.audible_frame =
                self.offset < self.chunk.len() && !self.session.paused.load(Relaxed);
            self.progress.playing.store(self.audible_frame, Relaxed);
            self.frame_volume = f32::from_bits(self.volume.load(Relaxed));
        }

        let sample = if self.audible_frame {
            let sample = self.chunk[self.offset] * self.frame_volume;
            self.offset += 1;
            sample
        } else {
            0.0
        };
        self.channel += 1;
        if self.channel == self.info.channels {
            self.channel = 0;
            if self.audible_frame {
                self.progress.frame.fetch_add(1, Relaxed);
            }
        }
        Some(sample)
    }
}

impl Source for PcmSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        self.info.channels
    }

    fn sample_rate(&self) -> u32 {
        self.info.rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::bounded;

    #[test]
    fn buffering_and_pausing_preserve_stereo_frames_and_position() {
        let (sender, receiver) = bounded(2);
        let session = Arc::new(Session::default());
        let progress = Arc::new(Progress::new(Duration::ZERO));
        let mut source = PcmSource::new(
            AudioInfo {
                rate: 44_100,
                channels: 2,
                frames: Some(12),
            },
            receiver,
            Arc::new(AtomicU32::new(0.5_f32.to_bits())),
            Arc::clone(&session),
            Arc::clone(&progress),
        );
        progress.frame.store(10, Relaxed);

        assert_eq!(source.next(), Some(0.0));
        sender.send(vec![0.8, -0.8, 0.6, -0.6]).unwrap();
        assert_eq!(source.next(), Some(0.0));
        assert_eq!(progress.frame.load(Relaxed), 10);

        assert_eq!(source.next(), Some(0.4));
        session.paused.store(true, Relaxed);
        assert_eq!(source.next(), Some(-0.4));
        assert_eq!(source.next(), Some(0.0));
        assert_eq!(source.next(), Some(0.0));
        assert_eq!(progress.frame.load(Relaxed), 11);

        progress.decoded_eof.store(true, Relaxed);
        drop(sender);
        session.paused.store(false, Relaxed);
        assert_eq!(source.next(), Some(0.3));
        assert_eq!(source.next(), Some(-0.3));
        assert_eq!(progress.frame.load(Relaxed), 12);
        assert_eq!(source.next(), None);
        assert!(progress.finished.load(Relaxed));
    }
}
