#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use audio_engine::AudioEngine;
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use shared::{ApiError, Download, DownloadRequest, RemoteFile, SearchQuery, Track};
use std::{net::SocketAddr, sync::mpsc, time::Duration};
use tauri::State;

struct App {
    base: String,
    client: reqwest::Client,
    commands: mpsc::Sender<Request>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase", tag = "op", content = "value")]
enum Command {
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
struct Snapshot {
    state: String,
    duration: Option<f64>,
    position: f64,
    error: Option<String>,
}

type Reply = Result<Snapshot, String>;
type Request = (Command, mpsc::Sender<Reply>);

fn listen_url(base: &str, id: &str) -> Result<String, String> {
    if id.len() != 36 || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return Err("Sesión temporal no válida".into());
    }
    Ok(format!("{base}/remote/listen/{id}"))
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
async fn player(app: State<'_, App>, cmd: Command) -> Reply {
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

async fn send(request: reqwest::RequestBuilder) -> Result<reqwest::Response, String> {
    request
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("No se pudo consultar el servidor local: {e}"))
}

#[tauri::command]
async fn library(app: State<'_, App>, scan: bool) -> Result<Vec<Track>, String> {
    if scan {
        send(
            app.client
                .post(format!("{}/library/scan", app.base))
                .header("x-libremusic", "desktop")
                .timeout(Duration::from_secs(600)),
        )
        .await?;
    }
    send(app.client.get(format!("{}/tracks", app.base)))
        .await?
        .json()
        .await
        .map_err(|e| e.to_string())
}

async fn remote_request(req: reqwest::RequestBuilder) -> Result<reqwest::Response, String> {
    let response = req
        .header("x-libremusic", "desktop")
        .send()
        .await
        .map_err(|_| "No se pudo contactar con el servidor local.")?;
    if response.status().is_success() {
        return Ok(response);
    }
    Err(response
        .json::<ApiError>()
        .await
        .map(|e| e.error)
        .unwrap_or_else(|_| "El servidor rechazó la operación.".into()))
}

#[tauri::command]
async fn remote_search(app: State<'_, App>, q: String) -> Result<Vec<RemoteFile>, String> {
    remote_request(
        app.client
            .post(format!("{}/remote/search", app.base))
            .timeout(Duration::from_secs(35))
            .json(&SearchQuery { q }),
    )
    .await?
    .json()
    .await
    .map_err(|_| "Resultados de búsqueda no válidos.".into())
}

#[tauri::command]
async fn remote_download(app: State<'_, App>, request: DownloadRequest) -> Result<(), String> {
    remote_request(
        app.client
            .post(format!("{}/remote/download", app.base))
            .json(&request),
    )
    .await?;
    Ok(())
}

#[tauri::command]
async fn release_listen(app: State<'_, App>, id: String) -> Result<(), String> {
    remote_request(app.client.delete(listen_url(&app.base, &id)?)).await?;
    Ok(())
}

#[tauri::command]
async fn remote_events(
    app: State<'_, App>,
    updates: tauri::ipc::Channel<Vec<Download>>,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(4))
        .read_timeout(Duration::from_secs(35))
        .build()
        .map_err(|e| e.to_string())?;
    let response = remote_request(client.get(format!("{}/remote/events", app.base))).await?;
    let mut stream = response.bytes_stream().eventsource();
    while let Some(event) = stream.next().await {
        let event = event.map_err(|e| e.to_string())?;
        let list = serde_json::from_str(&event.data).map_err(|e| e.to_string())?;
        if updates.send(list).is_err() {
            break;
        }
    }
    Ok(())
}

#[tauri::command]
async fn cover(app: State<'_, App>, id: i64) -> Result<tauri::ipc::Response, String> {
    if id <= 0 {
        return Err("Identificador de carátula no válido".into());
    }
    let bytes = send(app.client.get(format!("{}/covers/{id}", app.base)))
        .await?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    Ok(tauri::ipc::Response::new(bytes.to_vec()))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Do not export slskd/Soulseek credentials into the WebView process.
    let addr: SocketAddr = match std::env::var("SERVER_ADDR") {
        Ok(addr) => addr,
        Err(_) => {
            dotenvy::dotenv_iter()?
                .flatten()
                .find(|(key, _)| key == "SERVER_ADDR")
                .ok_or("Falta SERVER_ADDR en .env")?
                .1
        }
    }
    .parse()?;
    if addr.ip() != std::net::Ipv4Addr::LOCALHOST {
        return Err("Se requiere un servidor local".into());
    }
    let base = format!("http://{addr}/api");
    let url = base.clone();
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
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?;
    tauri::Builder::default()
        .manage(App {
            base,
            client,
            commands,
        })
        .invoke_handler(tauri::generate_handler![
            player,
            library,
            cover,
            remote_search,
            remote_download,
            release_listen,
            remote_events
        ])
        .run(tauri::generate_context!())?;
    Ok(())
}
