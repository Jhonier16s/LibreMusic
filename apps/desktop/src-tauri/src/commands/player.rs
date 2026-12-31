use super::listen_url;
use crate::App;
use audio_engine::AudioEngine;
use serde::{Deserialize, Serialize};
use std::{sync::mpsc, time::Duration};
use tauri::State;

#[derive(Deserialize)]
#[serde(rename_all = "lowercase", tag = "op", content = "value")]
pub(crate) enum Command {
    Play(i64),
    Listen(String),
    Pause,
    Resume,
    Stop,
    Seek(f64),
    Volume(f32),
    Status,
}

#[derive(Serialize)]
pub(crate) struct Snapshot {
    state: String,
    duration: Option<f64>,
    position: f64,
    error: Option<String>,
}

type Reply = Result<Snapshot, String>;
pub(crate) type Request = (Command, mpsc::Sender<Reply>);

pub(crate) fn start(url: String) -> std::io::Result<mpsc::Sender<Request>> {
    let (commands, rx) = mpsc::channel::<Request>();
    std::thread::Builder::new()
        .name("libremusic-output".into())
        .spawn(move || {
            let mut engine = AudioEngine::new().map_err(|e| e.to_string());
            for (cmd, reply) in rx {
                let result = match &mut engine {
                    Ok(audio) => control(audio, &url, cmd),
                    Err(error) => Err(error.clone()),
                };
                let _ = reply.send(result);
            }
        })?;
    Ok(commands)
}

fn control(engine: &mut AudioEngine, base: &str, cmd: Command) -> Reply {
    match cmd {
        Command::Listen(id) => engine.play(&listen_url(base, &id)?),
        Command::Play(id) => {
            if id <= 0 {
                return Err("Identificador de pista no válido".into());
            }
            engine.play(&format!("{base}/stream/{id}"))
        }
        Command::Seek(t) => engine.seek(Duration::try_from_secs_f64(t).map_err(|e| e.to_string())?),
        Command::Volume(v) => engine.set_volume(v),
        other => {
            match other {
                Command::Pause => engine.pause(),
                Command::Resume => engine.resume(),
                Command::Stop => engine.stop(),
                _ => {}
            }
            Ok(())
        }
    }
    .map_err(|e| e.to_string())?;
    let s = engine.status();
    Ok(Snapshot {
        state: format!("{:?}", s.state),
        duration: s.duration.map(|d| d.as_secs_f64()),
        position: s.position.as_secs_f64(),
        error: s.error,
    })
}

#[tauri::command]
pub(crate) async fn player(app: State<'_, App>, cmd: Command) -> Reply {
    let sender = app.commands.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (tx, rx) = mpsc::channel();
        sender.send((cmd, tx)).map_err(|_| "Motor desconectado")?;
        rx.recv_timeout(Duration::from_secs(3))
            .map_err(|_| "Sin respuesta del motor")?
    })
    .await
    .map_err(|e| e.to_string())?
}
