use std::path::Path;

use axum::{
    Json, Router,
    body::Body,
    extract::{Path as RoutePath, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use shared::{Album, ApiError, Artist, Health, ScanResult, SearchQuery, Track};
use sqlx::Row;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use crate::{AppState, streaming::range::parse_range};

type ApiResult<T> = Result<T, Error>;

struct Error(StatusCode, &'static str);
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (
            self.0,
            Json(ApiError {
                error: self.1.into(),
            }),
        )
            .into_response()
    }
}
impl From<sqlx::Error> for Error {
    fn from(value: sqlx::Error) -> Self {
        tracing::error!(error = %value, "database error");
        Self(StatusCode::INTERNAL_SERVER_ERROR, "database error")
    }
}

pub(crate) fn router(state: AppState) -> Router {
    let scan_route = Router::new()
        .route("/api/library/scan", post(scan))
        .layer(axum::middleware::from_fn(crate::remote::local_only));
    Router::new()
        .route("/health", get(health))
        .route("/api/tracks", get(tracks))
        .route("/api/albums", get(albums))
        .route("/api/artists", get(artists))
        .route("/api/search", get(search))
        .route("/api/covers/{id}", get(cover))
        .route("/api/stream/{id}", get(stream))
        .merge(scan_route)
        .with_state(state)
}

async fn health(State(s): State<AppState>) -> Json<Health> {
    let database = sqlx::query("SELECT 1").execute(&s.db).await.is_ok();
    let slskd = s
        .client
        .get(&s.slskd_url)
        .send()
        .await
        .is_ok_and(|r| r.status().is_success());
    Json(Health { database, slskd })
}

const TRACKS: &str = "SELECT t.id,t.album_id,t.artist_id,t.title,ar.name AS artist,al.title AS album,t.track_number,t.duration_secs,t.sample_rate,t.bit_depth,t.file_size FROM tracks t JOIN artists ar ON ar.id=t.artist_id JOIN albums al ON al.id=t.album_id";

async fn fetch_tracks(s: &AppState, term: Option<&str>) -> ApiResult<Vec<Track>> {
    let query = if term.is_some() {
        format!(
            "{TRACKS} WHERE instr(lower(t.title),lower(?)) > 0 OR instr(lower(ar.name),lower(?)) > 0 OR instr(lower(al.title),lower(?)) > 0 ORDER BY ar.name, al.title, t.track_number, t.id"
        )
    } else {
        format!("{TRACKS} ORDER BY ar.name, al.title, t.track_number, t.id")
    };
    let mut query = sqlx::query(&query);
    if let Some(term) = term {
        query = query.bind(term).bind(term).bind(term);
    }
    let rows = query.fetch_all(&s.db).await?;
    rows.into_iter()
        .map(|r| {
            Ok(Track {
                id: r.try_get("id")?,
                album_id: r.try_get("album_id")?,
                artist_id: r.try_get("artist_id")?,
                title: r.try_get("title")?,
                artist: r.try_get("artist")?,
                album: r.try_get("album")?,
                track_number: r.try_get("track_number")?,
                duration_secs: r.try_get("duration_secs")?,
                sample_rate: r.try_get("sample_rate")?,
                bit_depth: r.try_get("bit_depth")?,
                file_size: r.try_get("file_size")?,
            })
        })
        .collect()
}
async fn tracks(State(s): State<AppState>) -> ApiResult<Json<Vec<Track>>> {
    Ok(Json(fetch_tracks(&s, None).await?))
}
async fn search(
    State(s): State<AppState>,
    Query(q): Query<SearchQuery>,
) -> ApiResult<Json<Vec<Track>>> {
    Ok(Json(fetch_tracks(&s, Some(&q.q)).await?))
}
async fn albums(State(s): State<AppState>) -> ApiResult<Json<Vec<Album>>> {
    let rows = sqlx::query("SELECT al.id,al.artist_id,ar.name AS artist,al.title,al.year,al.cover_path IS NOT NULL AS has_cover FROM albums al JOIN artists ar ON ar.id=al.artist_id ORDER BY ar.name,al.title")
        .fetch_all(&s.db).await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| {
                Ok(Album {
                    id: r.try_get("id")?,
                    artist_id: r.try_get("artist_id")?,
                    artist: r.try_get("artist")?,
                    title: r.try_get("title")?,
                    year: r.try_get("year")?,
                    has_cover: r.try_get("has_cover")?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?,
    ))
}
async fn artists(State(s): State<AppState>) -> ApiResult<Json<Vec<Artist>>> {
    let rows = sqlx::query("SELECT id,name FROM artists ORDER BY name")
        .fetch_all(&s.db)
        .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| {
                Ok(Artist {
                    id: r.try_get("id")?,
                    name: r.try_get("name")?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?,
    ))
}
async fn scan(State(s): State<AppState>) -> ApiResult<Json<ScanResult>> {
    let _guard = s.scan_lock.lock().await;
    crate::library::scan::run(&s).await.map(Json).map_err(|e| {
        tracing::error!(error = %e, "library scan failed");
        Error(StatusCode::INTERNAL_SERVER_ERROR, "scan failed")
    })
}

async fn safe_file(root: &Path, stored: &str) -> ApiResult<tokio::fs::File> {
    let path = tokio::fs::canonicalize(stored)
        .await
        .map_err(|_| Error(StatusCode::NOT_FOUND, "file not found"))?;
    if !path.starts_with(root) {
        return Err(Error(StatusCode::NOT_FOUND, "file not found"));
    }
    tokio::fs::File::open(path)
        .await
        .map_err(|_| Error(StatusCode::NOT_FOUND, "file not found"))
}
async fn cover(State(s): State<AppState>, RoutePath(id): RoutePath<i64>) -> ApiResult<Response> {
    let path: Option<String> = sqlx::query_scalar("SELECT cover_path FROM albums WHERE id=?")
        .bind(id)
        .fetch_optional(&s.db)
        .await?
        .flatten();
    let file = safe_file(
        &s.covers,
        &path.ok_or(Error(StatusCode::NOT_FOUND, "cover not found"))?,
    )
    .await?;
    let mut data = Vec::new();
    file.take(crate::library::scan::MAX_COVER_BYTES + 1)
        .read_to_end(&mut data)
        .await
        .map_err(|_| Error(StatusCode::INTERNAL_SERVER_ERROR, "cover read failed"))?;
    if data.len() as u64 > crate::library::scan::MAX_COVER_BYTES {
        return Err(Error(StatusCode::INTERNAL_SERVER_ERROR, "cover too large"));
    }
    Ok((
        [
            (header::CONTENT_TYPE, "image/webp"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        data,
    )
        .into_response())
}
async fn stream(
    State(s): State<AppState>,
    RoutePath(id): RoutePath<i64>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let path: String = sqlx::query_scalar("SELECT file_path FROM tracks WHERE id=?")
        .bind(id)
        .fetch_optional(&s.db)
        .await?
        .ok_or(Error(StatusCode::NOT_FOUND, "track not found"))?;
    let mut file = safe_file(&s.music, &path).await?;
    let len = file
        .metadata()
        .await
        .map_err(|_| Error(StatusCode::INTERNAL_SERVER_ERROR, "file metadata failed"))?
        .len();
    let range = if let Some(value) = headers.get(header::RANGE) {
        match value.to_str().ok().and_then(|v| parse_range(v, len)) {
            Some(range) => Some(range),
            None => {
                return Ok((
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [
                        (header::CONTENT_RANGE, format!("bytes */{len}")),
                        (header::ACCEPT_RANGES, "bytes".to_owned()),
                    ],
                )
                    .into_response());
            }
        }
    } else {
        None
    };
    let (start, count, status) = match &range {
        Some(r) => (r.start, r.end - r.start + 1, StatusCode::PARTIAL_CONTENT),
        None => (0, len, StatusCode::OK),
    };
    file.seek(std::io::SeekFrom::Start(start))
        .await
        .map_err(|_| Error(StatusCode::INTERNAL_SERVER_ERROR, "seek failed"))?;
    let mut response = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "audio/flac")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, count);
    if let Some(r) = range {
        response = response.header(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{len}", r.start, r.end),
        );
    }
    response
        .body(Body::from_stream(ReaderStream::new(file.take(count))))
        .map_err(|_| Error(StatusCode::INTERNAL_SERVER_ERROR, "response failed"))
}
