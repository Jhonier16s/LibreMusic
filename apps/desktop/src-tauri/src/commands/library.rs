use crate::App;
use shared::Track;
use std::time::Duration;
use tauri::State;

async fn send(request: reqwest::RequestBuilder) -> Result<reqwest::Response, String> {
    request
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("No se pudo consultar el servidor local: {e}"))
}

#[tauri::command]
pub(crate) async fn library(app: State<'_, App>, scan: bool) -> Result<Vec<Track>, String> {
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

#[tauri::command]
pub(crate) async fn cover(app: State<'_, App>, id: i64) -> Result<tauri::ipc::Response, String> {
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
