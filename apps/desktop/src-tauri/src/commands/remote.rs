use super::listen_url;
use crate::App;
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use shared::{ApiError, Download, DownloadRequest, RemoteFile, SearchQuery};
use std::time::Duration;
use tauri::State;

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
pub(crate) async fn remote_search(
    app: State<'_, App>,
    q: String,
) -> Result<Vec<RemoteFile>, String> {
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
pub(crate) async fn remote_download(
    app: State<'_, App>,
    request: DownloadRequest,
) -> Result<(), String> {
    remote_request(
        app.client
            .post(format!("{}/remote/download", app.base))
            .json(&request),
    )
    .await?;
    Ok(())
}

#[tauri::command]
pub(crate) async fn release_listen(app: State<'_, App>, id: String) -> Result<(), String> {
    remote_request(app.client.delete(listen_url(&app.base, &id)?)).await?;
    Ok(())
}

#[tauri::command]
pub(crate) async fn remote_events(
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
