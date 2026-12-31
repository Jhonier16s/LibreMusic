//! Motor nativo de reproducción de LibreMusic.

mod cache;
mod decode;
mod output;

use std::{
    io,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
    },
    thread,
    time::Duration,
};

use crossbeam_channel::{Sender, unbounded};
use reqwest::Url;
use rodio::{OutputStream, OutputStreamBuilder};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("no se pudo abrir la salida de audio: {0}")]
    Output(#[from] rodio::StreamError),
    #[error("se requiere una URL HTTP completa")]
    InvalidUrl,
    #[error("no se pudo iniciar el hilo de decodificación: {0}")]
    Worker(#[from] io::Error),
    #[error("no hay una pista activa")]
    NoTrack,
    #[error("el hilo de decodificación terminó")]
    WorkerStopped,
    #[error("el volumen debe estar entre 0 y 1")]
    InvalidVolume,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlaybackState {
    Stopped,
    Buffering,
    Playing,
    Paused,
    Finished,
    Failed,
}

#[derive(Clone, Debug)]
pub struct PlaybackStatus {
    pub state: PlaybackState,
    pub position: Duration,
    pub duration: Option<Duration>,
    pub volume: f32,
    pub error: Option<String>,
}

/// Reproductor de una pista FLAC a la vez, en el dispositivo de audio predeterminado.
/// Las peticiones HTTP, el acceso a disco y la decodificación viven en un hilo
/// propio por pista. `status` expone el resultado de iniciar o buscar en una pista.
pub struct AudioEngine {
    stream: OutputStream,
    track: Option<Track>,
    volume: Arc<AtomicU32>,
}

impl AudioEngine {
    pub fn new() -> Result<Self, AudioError> {
        Ok(Self {
            stream: OutputStreamBuilder::open_default_stream()?,
            track: None,
            volume: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
        })
    }

    /// Inicia la pista sin esperar a la red. Una URL inválida no reemplaza la pista actual.
    pub fn play(&mut self, url: &str) -> Result<(), AudioError> {
        let url = Url::parse(url).map_err(|_| AudioError::InvalidUrl)?;
        if url.scheme() != "http" || !url.has_host() {
            return Err(AudioError::InvalidUrl);
        }

        let (requests, receiver) = unbounded();
        let progress = Arc::new(Progress::new(Duration::ZERO));
        let session = Arc::new(Session::default());
        let mixer = self.stream.mixer().clone();
        let volume = Arc::clone(&self.volume);
        let worker_session = Arc::clone(&session);
        thread::Builder::new()
            .name("libremusic-flac".into())
            .spawn(move || decode::run(url, mixer, volume, worker_session, receiver))?;
        self.stop();
        requests
            .send(Arc::clone(&progress))
            .map_err(|_| AudioError::WorkerStopped)?;
        self.track = Some(Track {
            requests,
            session,
            progress,
        });
        Ok(())
    }

    pub fn pause(&self) {
        if let Some(track) = &self.track {
            track.session.paused.store(true, Relaxed);
        }
    }

    pub fn resume(&self) {
        if let Some(track) = &self.track {
            track.session.paused.store(false, Relaxed);
        }
    }

    /// Cambia de posición conservando la pausa y los rangos ya descargados.
    pub fn seek(&mut self, position: Duration) -> Result<(), AudioError> {
        let track = self.track.as_mut().ok_or(AudioError::NoTrack)?;
        let next = Arc::new(Progress::new(position));
        track.progress.cancelled.store(true, Relaxed);
        track
            .requests
            .send(Arc::clone(&next))
            .map_err(|_| AudioError::WorkerStopped)?;
        track.progress = next;
        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some(track) = self.track.take() {
            track.session.cancelled.store(true, Relaxed);
        }
    }

    pub fn set_volume(&self, volume: f32) -> Result<(), AudioError> {
        if !(0.0..=1.0).contains(&volume) {
            return Err(AudioError::InvalidVolume);
        }
        self.volume.store(volume.to_bits(), Relaxed);
        Ok(())
    }

    /// La posición cuenta frames de audio entregados a la salida; el silencio
    /// durante pausa o espera por datos no la hace avanzar.
    pub fn status(&self) -> PlaybackStatus {
        let volume = self.volume.load(Relaxed);
        let Some(track) = &self.track else {
            return PlaybackStatus {
                state: PlaybackState::Stopped,
                position: Duration::ZERO,
                duration: None,
                volume: f32::from_bits(volume),
                error: None,
            };
        };
        let progress = &track.progress;
        let info = track.session.info.get();
        let duration = info.and_then(|info| info.duration());
        let position = match (info, progress.frame.load(Relaxed)) {
            (Some(info), frame) if frame != u64::MAX => info.time(frame),
            _ => progress.requested,
        };
        let error = track
            .session
            .startup_error
            .get()
            .or_else(|| progress.error.get())
            .cloned();
        let state = if error.is_some() {
            PlaybackState::Failed
        } else if progress.finished.load(Relaxed) {
            PlaybackState::Finished
        } else if track.session.paused.load(Relaxed) {
            PlaybackState::Paused
        } else if progress.playing.load(Relaxed) {
            PlaybackState::Playing
        } else {
            PlaybackState::Buffering
        };
        PlaybackStatus {
            state,
            position: duration.map_or(position, |end| position.min(end)),
            duration,
            volume: f32::from_bits(volume),
            error,
        }
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Track {
    requests: Sender<Arc<Progress>>,
    session: Arc<Session>,
    progress: Arc<Progress>,
}

#[derive(Default)]
struct Session {
    paused: AtomicBool,
    cancelled: Arc<AtomicBool>,
    info: OnceLock<decode::AudioInfo>,
    startup_error: OnceLock<String>,
}

struct Progress {
    requested: Duration,
    frame: AtomicU64,
    playing: AtomicBool,
    decoded_eof: AtomicBool,
    finished: AtomicBool,
    cancelled: AtomicBool,
    error: OnceLock<String>,
}

impl Progress {
    fn new(requested: Duration) -> Self {
        Self {
            requested,
            frame: AtomicU64::new(u64::MAX),
            playing: AtomicBool::new(false),
            decoded_eof: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            error: OnceLock::new(),
        }
    }
}
