mod listen;
mod slskd;
#[cfg(test)]
mod tests;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use shared::{ApiError, Download, DownloadRequest, RemoteFile, SearchQuery};
use sqlx::Row;
use std::{
    convert::Infallible,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};
use uuid::Uuid;

use crate::AppState;
use slskd::{Gateway, Progress};

#[derive(Debug, Clone, Copy)]
struct Failure(&'static str);
type Result<T> = std::result::Result<T, Failure>;
const DISABLED: Failure =
    Failure("Red desactivada. Configura Soulseek en .env y reinicia slskd y LibreMusic.");
const DB_ERROR: Failure = Failure("No se pudo guardar la descarga.");
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: self.0.into(),
            }),
        )
            .into_response()
    }
}

#[derive(Clone)]
struct Candidate {
    item: RemoteFile,
    path: String,
}

impl Candidate {
    fn new(peer: &str, path: &str, size: u64) -> Option<Self> {
        let safe =
            |part: &str| part.len() <= 240 && crate::library::quarantine::portable_name(part);
        if !safe(peer)
            || path.len() > 2048
            || !path.split(['\\', '/']).all(safe)
            || !(crate::library::flac_sanitize::MIN_FLAC_BYTES
                ..=crate::library::flac_sanitize::MAX_FLAC_BYTES)
                .contains(&size)
        {
            return None;
        }
        let name = path.rsplit(['\\', '/']).next()?;
        if name.len() <= 5 || !name.to_ascii_lowercase().ends_with(".flac") {
            return None;
        }
        Some(Self {
            path: path.into(),
            item: RemoteFile {
                id: Uuid::new_v4().to_string(),
                peer: peer.into(),
                name: name.into(),
                size,
            },
        })
    }
}

struct Remote {
    app: AppState,
    gateway: Option<Gateway>,
    complete: Option<PathBuf>,
    results: Mutex<Option<(Instant, Vec<Candidate>)>>,
    sse_slots: Arc<Semaphore>,
    listening: Mutex<Option<listen::Session>>,
}
type Service = Arc<Remote>;

fn complete_dir(app: &AppState) -> Option<PathBuf> {
    let root = PathBuf::from(std::env::var_os("DOWNLOADS_DIR")?)
        .canonicalize()
        .ok()?;
    let path = root.join("complete");
    let marker = root.join(".libremusic-quarantine");
    if !marker.is_dir()
        || marker.canonicalize().ok()? != marker
        || path.canonicalize().ok()? != path
        || !path.is_dir()
        || [&app.music, &app.covers]
            .iter()
            .any(|p| p.starts_with(&root) || root.starts_with(p))
    {
        return None;
    }
    Some(path)
}

pub(crate) async fn router(app: AppState) -> std::result::Result<Router, sqlx::Error> {
    let gateway = if std::env::var("SLSKD_NO_CONNECT").as_deref() == Ok("false") {
        Gateway::new(
            &app.slskd_url,
            std::env::var("SLSKD_PASSWORD").unwrap_or_default(),
        )
    } else {
        None
    };
    let service = Arc::new(Remote {
        complete: complete_dir(&app),
        app,
        gateway,
        results: Mutex::new(None),
        sse_slots: Arc::new(Semaphore::new(8)),
        listening: Mutex::new(None),
    });
    if let Some(root) = service
        .complete
        .as_deref()
        .and_then(|p| p.parent())
        .map(PathBuf::from)
    {
        tokio::spawn(async move {
            match tokio::task::spawn_blocking(move || crate::library::quarantine::sweep(&root))
                .await
            {
                Ok(Ok(())) => {}
                other => tracing::warn!(?other, "could not sweep quarantine"),
            }
        });
    }
    sqlx::query("DELETE FROM downloads WHERE temporary=1 AND state IN ('ready','failed')")
        .execute(&service.app.db)
        .await?;
    if service.complete.is_none() || service.gateway.is_none() {
        return Ok(routes(service));
    }
    let unfinished = sqlx::query(
        "SELECT id,peer,remote_path,size,state,temporary FROM downloads WHERE state NOT IN ('ready','failed')",
    )
    .fetch_all(&service.app.db)
    .await?;
    for row in unfinished {
        if let Some(mut file) = Candidate::new(
            row.get("peer"),
            row.get("remote_path"),
            row.get::<i64, _>("size") as u64,
        ) {
            file.item.id = row.get("id");
            let step = if row.get::<&str, _>("state") == "verifying" {
                Step::Verify
            } else {
                Step::Resume
            };
            launch(service.clone(), file, step, row.get("temporary"));
        }
    }
    Ok(routes(service))
}

fn routes(service: Service) -> Router {
    Router::new()
        .route("/api/remote/search", post(search))
        .route("/api/remote/download", post(download))
        .route("/api/remote/events", get(events))
        .route(
            "/api/remote/listen/{id}",
            get(listen::stream).delete(listen::release),
        )
        .layer(axum::middleware::from_fn(local_only))
        .with_state(service)
}

pub(crate) async fn local_only(
    headers: HeaderMap,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    // Solo la capa nativa envía esta cabecera. No habilitar CORS en estas rutas.
    if headers.contains_key("origin")
        || !headers.get("x-libremusic").is_some_and(|v| v == "desktop")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

async fn search(
    State(s): State<Service>,
    Json(query): Json<SearchQuery>,
) -> Result<Json<Vec<RemoteFile>>> {
    let q = query.q.trim();
    if !(3..=120).contains(&q.chars().count()) || q.chars().any(char::is_control) {
        return Err(Failure("Busca entre 3 y 120 caracteres."));
    }
    let folded: String = q
        .to_lowercase()
        .nfd()
        .filter(|c| !is_combining_mark(*c))
        .collect();
    let terms = folded
        .split_whitespace()
        .filter(|word| *word != "de")
        .collect::<Vec<_>>()
        .join(" ");
    let q = if terms.chars().count() >= 3 {
        &terms
    } else {
        &folded
    };
    if !(3..=120).contains(&q.chars().count()) {
        return Err(Failure("Busca entre 3 y 120 caracteres."));
    }
    let mut cache = s
        .results
        .try_lock()
        .map_err(|_| Failure("Hay otra búsqueda en curso."))?;
    let files = s.gateway.as_ref().ok_or(DISABLED)?.search(q).await?;
    let items = files.iter().map(|f| f.item.clone()).collect();
    *cache = Some((Instant::now(), files));
    Ok(Json(items))
}

async fn download(
    State(s): State<Service>,
    Json(req): Json<DownloadRequest>,
) -> Result<StatusCode> {
    if !req.authorized {
        return Err(Failure(
            "Confirma que tienes permiso para descargar el archivo.",
        ));
    }
    if s.complete.is_none() {
        return Err(Failure(
            "Carpeta de cuarentena no disponible. Ejecuta scripts/setup.ps1.",
        ));
    }
    let cache = s.results.lock().await;
    let file = cache
        .as_ref()
        .filter(|(at, _)| at.elapsed() < Duration::from_secs(600))
        .and_then(|(_, items)| items.iter().find(|f| f.item.id == req.id))
        .cloned()
        .ok_or(Failure("El resultado ha caducado. Vuelve a buscar."))?;
    let item = &file.item;
    let insert = sqlx::query(
        "INSERT INTO downloads(id,peer,remote_path,name,size,temporary,state)
         SELECT ?,?,?,?,?,?,'pending' WHERE
         (SELECT count(*) FROM downloads WHERE state NOT IN ('failed','ready')) < 4",
    )
    .bind(&item.id)
    .bind(&item.peer)
    .bind(&file.path)
    .bind(&item.name)
    .bind(item.size as i64)
    .bind(req.temporary)
    .execute(&s.app.db)
    .await
    .map_err(|e| {
        if e.as_database_error()
            .is_some_and(|e| e.is_unique_violation())
        {
            Failure("Ya hay una transferencia o escucha activa. Consulta Descargas.")
        } else {
            DB_ERROR
        }
    })?;
    if insert.rows_affected() == 0 {
        return Err(Failure(
            "Hay cuatro descargas activas. Espera a que termine una.",
        ));
    }
    drop(cache);
    launch(s, file, Step::New, req.temporary);
    Ok(StatusCode::ACCEPTED)
}

#[derive(PartialEq)]
enum Step {
    New,
    Resume,
    Verify,
}

fn launch(s: Service, file: Candidate, step: Step, temporary: bool) {
    tokio::spawn(async move {
        let result = transfer(&s, &file, step, temporary).await;
        let (state, track, message) = match result {
            Ok(id) => ("ready", id, None),
            Err(error) => ("failed", None, Some(error.0)),
        };
        if let Err(error) =
            sqlx::query("UPDATE downloads SET state=?,track_id=?,message=? WHERE id=?")
                .bind(state)
                .bind(track)
                .bind(message)
                .bind(&file.item.id)
                .execute(&s.app.db)
                .await
        {
            tracing::error!(%error,"download status update failed");
        }
    });
}

async fn transfer(
    s: &Service,
    file: &Candidate,
    step: Step,
    temporary: bool,
) -> Result<Option<i64>> {
    let gateway = s.gateway.as_ref().ok_or(DISABLED)?;
    let complete = s
        .complete
        .as_ref()
        .ok_or(Failure("Cuarentena no disponible."))?;
    if step != Step::Verify {
        let token = loop {
            match gateway.login().await {
                Ok(token) => break token,
                Err(_) if step == Step::Resume => tokio::time::sleep(Duration::from_secs(30)).await,
                Err(error) => return Err(error),
            }
        };
        if step == Step::New {
            let dir = complete.clone();
            let name = file.item.name.clone();
            tokio::task::spawn_blocking(move || {
                crate::library::quarantine::ensure_absent(&dir, &name)
            })
            .await
            .map_err(|_| Failure("Error al consultar la cuarentena."))?
            .map_err(|_| {
                Failure("Ya existe un archivo con ese nombre o la cuarentena no es segura.")
            })?;
            gateway.enqueue(&token, file).await?;
        }
        monitor(s, gateway, &token, file).await?;
    }
    if temporary {
        listen::prepare(s, complete, &file.item).await?;
        return Ok(None);
    }
    crate::library::quarantine::ingest(&s.app, complete, &file.item.name, file.item.size)
        .await
        .map(Some)
        .map_err(|_| Failure("La cuarentena no pudo validar o importar el archivo."))
}

async fn monitor(s: &Remote, gateway: &Gateway, token: &str, file: &Candidate) -> Result<()> {
    let started = Instant::now();
    let mut last = None;
    let mut errors = 0;
    loop {
        if started.elapsed() > Duration::from_secs(3600) {
            return Err(Failure("Tiempo de espera agotado. Consulta slskd."));
        }
        let progress = gateway.progress(token, file).await;
        let (state, received) = match progress {
            Err(_) if errors < 5 => {
                errors += 1;
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
            Err(error) => return Err(error),
            Ok(Progress::Failed) => return Err(Failure("Transferencia incompleta o rechazada.")),
            Ok(Progress::Complete) => ("verifying", file.item.size),
            Ok(Progress::Pending(0)) => ("queued", 0),
            Ok(Progress::Pending(n)) => ("downloading", n),
        };
        errors = 0;
        if last != Some((state, received)) {
            sqlx::query("UPDATE downloads SET state=?,received=? WHERE id=?")
                .bind(state)
                .bind(received as i64)
                .bind(&file.item.id)
                .execute(&s.app.db)
                .await
                .map_err(|_| DB_ERROR)?;
            last = Some((state, received));
        }
        if state == "verifying" {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn snapshot(s: &Remote) -> std::result::Result<Vec<Download>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id,name,size,received,state,track_id,message,temporary FROM downloads
        ORDER BY (state IN ('ready','failed') AND NOT (temporary AND state='ready')), rowid DESC LIMIT 100",
    )
    .fetch_all(&s.app.db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| Download {
            temporary: row.get("temporary"),
            id: row.get("id"),
            name: row.get("name"),
            size: row.get::<i64, _>("size") as u64,
            received: row.get::<i64, _>("received") as u64,
            state: row.get("state"),
            track_id: row.get("track_id"),
            message: row.get("message"),
        })
        .collect())
}

async fn events(State(s): State<Service>) -> Response {
    let Ok(permit) = Arc::clone(&s.sse_slots).try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let stream = async_stream::stream! {
        let _permit = permit;
        let mut last=None;
        loop{
            let Ok(items)=snapshot(&s).await else {break};
            if last.as_ref()!=Some(&items){
                let Ok(event)=Event::default().json_data(&items) else {break};
                yield Ok::<_,Infallible>(event);
                last=Some(items);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}
