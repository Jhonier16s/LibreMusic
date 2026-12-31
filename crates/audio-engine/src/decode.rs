use std::{
    io,
    sync::{Arc, atomic::AtomicU32, atomic::Ordering::Relaxed},
    time::Duration,
};

use crossbeam_channel::{Receiver, bounded, select_biased};
use reqwest::Url;
use rodio::mixer::Mixer;
use symphonia::{
    core::{
        audio::SampleBuffer,
        codecs::{Decoder, DecoderOptions},
        errors::{Error, Result},
        formats::{FormatOptions, FormatReader, SeekMode, SeekTo},
        io::MediaSourceStream,
    },
    default::{codecs::FlacDecoder, formats::FlacReader},
};

use crate::{Progress, Session, cache::DiskCache, output::PcmSource};

#[derive(Clone, Copy)]
pub(crate) struct AudioInfo {
    pub(crate) channels: u16,
    pub(crate) rate: u32,
    pub(crate) frames: Option<u64>,
}

impl AudioInfo {
    pub(crate) fn time(self, frame: u64) -> Duration {
        let rate = u64::from(self.rate);
        Duration::new(frame / rate, (frame % rate * 1_000_000_000 / rate) as u32)
    }

    pub(crate) fn duration(self) -> Option<Duration> {
        self.frames.map(|frames| self.time(frames))
    }

    fn frame(self, position: Duration) -> u64 {
        if let Some(frames) = self.frames.filter(|&frames| position >= self.time(frames)) {
            return frames;
        }
        let frames = position.as_nanos() * u128::from(self.rate) / 1_000_000_000;
        frames.min(u128::from(u64::MAX - 1)) as u64
    }
}

pub(crate) fn run(
    url: Url,
    mixer: Mixer,
    volume: Arc<AtomicU32>,
    session: Arc<Session>,
    requests: Receiver<Arc<Progress>>,
) {
    let Ok(mut current) = requests.recv() else {
        return;
    };
    let mut flac = match Flac::open(url, &session) {
        Ok(flac) => flac,
        Err(error) => {
            let _ = session.startup_error.set(error.to_string());
            return;
        }
    };
    let _ = session.info.set(flac.info);
    let mut first = true;

    loop {
        if let Some(latest) = requests.try_iter().last() {
            current = latest;
        }
        if session.cancelled.load(Relaxed) {
            break;
        }
        match flac.feed(&mixer, &volume, &session, &requests, &current, first) {
            Ok(Some(next)) => {
                current = next;
                first = false;
                continue;
            }
            Ok(None) => {}
            Err(error) => {
                let _ = current.error.set(error.to_string());
            }
        }
        let Ok(next) = requests.recv() else {
            break;
        };
        current = next;
        first = false;
    }
}

struct Flac {
    reader: FlacReader,
    decoder: FlacDecoder,
    info: AudioInfo,
    track_id: u32,
}

impl Flac {
    fn open(url: Url, session: &Session) -> Result<Self> {
        let cache = DiskCache::open(url, Arc::clone(&session.cancelled))?;
        let media = MediaSourceStream::new(Box::new(cache), Default::default());
        let reader = FlacReader::try_new(media, &FormatOptions::default())?;
        let track = reader
            .default_track()
            .ok_or(Error::DecodeError("FLAC without an audio track"))?;
        let params = &track.codec_params;
        let rate = params
            .sample_rate
            .filter(|&rate| rate > 0)
            .ok_or(Error::DecodeError("FLAC without a valid sample rate"))?;
        let channels = params
            .channels
            .map(|channels| channels.count() as u16)
            .filter(|&channels| channels > 0)
            .ok_or(Error::DecodeError("FLAC without valid channels"))?;
        let info = AudioInfo {
            rate,
            channels,
            frames: params.n_frames.filter(|&frames| frames > 0),
        };
        Ok(Self {
            decoder: FlacDecoder::try_new(params, &DecoderOptions::default())?,
            track_id: track.id,
            reader,
            info,
        })
    }

    fn feed(
        &mut self,
        mixer: &Mixer,
        volume: &Arc<AtomicU32>,
        session: &Arc<Session>,
        requests: &Receiver<Arc<Progress>>,
        progress: &Arc<Progress>,
        first: bool,
    ) -> Result<Option<Arc<Progress>>> {
        let mut frame = self.info.frame(progress.requested);
        progress.frame.store(frame, Relaxed);
        if self.info.frames == Some(frame) {
            progress.finished.store(true, Relaxed);
            return Ok(None);
        }
        if !first || frame != 0 {
            self.reader.seek(
                SeekMode::Accurate,
                SeekTo::TimeStamp {
                    ts: frame,
                    track_id: self.track_id,
                },
            )?;
            self.decoder.reset();
        }
        if let Ok(next) = requests.try_recv() {
            return Ok(Some(next));
        }
        if session.cancelled.load(Relaxed) || progress.cancelled.load(Relaxed) {
            return Ok(None);
        }

        let (samples, receiver) = bounded(8);
        mixer.add(PcmSource::new(
            self.info,
            receiver,
            Arc::clone(volume),
            Arc::clone(session),
            Arc::clone(progress),
        ));
        while !session.cancelled.load(Relaxed) && !progress.cancelled.load(Relaxed) {
            if let Ok(next) = requests.try_recv() {
                return Ok(Some(next));
            }
            let packet = match self.reader.next_packet() {
                Ok(packet) => packet,
                Err(Error::IoError(error)) if error.kind() == io::ErrorKind::UnexpectedEof => {
                    if self.info.frames.is_some_and(|end| frame < end) {
                        return Err(Error::DecodeError(
                            "FLAC ended before its declared duration",
                        ));
                    }
                    break;
                }
                Err(error) => return Err(error),
            };
            if packet.ts() > frame {
                return Err(Error::DecodeError("missing FLAC frames"));
            }
            let audio = self.decoder.decode(&packet)?;
            let skip = frame.saturating_sub(packet.ts());
            if skip >= audio.frames() as u64 {
                continue;
            }
            let mut buffer = SampleBuffer::<f32>::new(audio.frames() as u64, *audio.spec());
            buffer.copy_interleaved_ref(audio);
            let offset = skip as usize * usize::from(self.info.channels);
            let chunk = buffer.samples()[offset..].to_vec();
            frame = packet.ts() + packet.dur();
            select_biased! {
                recv(requests) -> request => return Ok(request.ok()),
                send(samples, chunk) -> sent => {
                    if sent.is_err() {
                        return Ok(None);
                    }
                    if self.info.frames == Some(frame) {
                        break;
                    }
                }
            }
        }
        progress.decoded_eof.store(true, Relaxed);
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::tests::{Reply, serve};

    // FLAC mono 16-bit/44.1 kHz: 256 frames at +0.25, then 256 frames at -0.25.
    const STEPS: &[u8] = &[
        0x66, 0x4c, 0x61, 0x43, 0x80, 0x00, 0x00, 0x22, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x02, 0x15, 0x0a, 0xc4, 0x40, 0xf0, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xf8, 0x89,
        0x08, 0x00, 0x13, 0x01, 0x00, 0x09, 0x9d, 0xa0, 0xff, 0xf8, 0x89, 0x08, 0x01, 0x14, 0x01,
        0x00, 0x0f, 0xf1, 0xcc,
    ];

    #[test]
    fn decodes_http_flac_and_seeks_to_the_exact_frame_after_eof() {
        let (url, server) = serve(STEPS.to_vec(), &[Reply::Range]);
        let session = Arc::new(Session::default());
        let mut flac = Flac::open(url, &session).unwrap();
        let (mixer, mut output) = rodio::mixer::mixer(1, 44_100);
        let volume = Arc::new(AtomicU32::new(1.0_f32.to_bits()));
        let (_sender, commands) = crossbeam_channel::unbounded();
        let beginning = Arc::new(Progress::new(Duration::ZERO));
        flac.feed(&mixer, &volume, &session, &commands, &beginning, true)
            .unwrap();
        assert_eq!(
            output.by_ref().collect::<Vec<_>>(),
            [vec![0.25; 256], vec![-0.25; 256]].concat()
        );
        assert_eq!(beginning.frame.load(Relaxed), 512);
        assert!(beginning.finished.load(Relaxed));

        let target = Arc::new(Progress::new(flac.info.time(300) + Duration::from_nanos(1)));
        flac.feed(&mixer, &volume, &session, &commands, &target, false)
            .unwrap();
        assert_eq!(target.frame.load(Relaxed), 300);
        assert_eq!(output.by_ref().collect::<Vec<_>>(), vec![-0.25; 212]);
        assert_eq!(target.frame.load(Relaxed), 512);
        assert_eq!(server.join().unwrap().len(), 1);
    }
}
