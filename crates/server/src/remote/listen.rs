use super::{Failure, RemoteFile, Service};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::{path::Path as FsPath, sync::Arc, time::Duration};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt},
    time::Instant,
};

const IDLE: Duration = Duration::from_secs(30 * 60);

pub(super) struct Session {
    id: String,
    audio: File,
    last_read: Instant,
}

pub(super) async fn prepare(
    s: &Service,
    complete: &FsPath,
    item: &RemoteFile,
) -> super::Result<()> {
    let audio = crate::library::quarantine::listen(
        &s.app,
        complete.to_owned(),
        item.name.clone(),
        item.size,
    )
    .await
    .map_err(|error| {
        tracing::warn!(%error, "temporary FLAC rejected");
        Failure("La cuarentena no pudo validar el FLAC temporal.")
    })?;
    let id = item.id.clone();
    *s.listening.lock().await = Some(Session {
        id: id.clone(),
        audio: File::from_std(audio),
        last_read: Instant::now(),
    });
    // A disconnected desktop cannot keep an abandoned file alive forever.
    let weak = Arc::downgrade(s);
    tokio::spawn(async move {
        let mut delay = IDLE;
        loop {
            tokio::time::sleep(delay).await;
            let Some(s) = weak.upgrade() else { break };
            let mut slot = s.listening.lock().await;
            let Some(session) = slot.as_ref().filter(|v| v.id == id) else {
                break;
            };
            delay = IDLE.saturating_sub(session.last_read.elapsed());
            if delay.is_zero() {
                slot.take();
                forget(&s, &id).await;
                break;
            }
        }
    });
    Ok(())
}

async fn forget(s: &Service, id: &str) {
    if let Err(error) = sqlx::query("DELETE FROM downloads WHERE id=? AND temporary=1")
        .bind(id)
        .execute(&s.app.db)
        .await
    {
        tracing::error!(%error, "failed to clear listening session");
    }
}

pub(super) async fn release(State(s): State<Service>, Path(id): Path<String>) -> StatusCode {
    let mut slot = s.listening.lock().await;
    if slot.as_ref().is_some_and(|v| v.id == id) {
        slot.take();
        forget(&s, &id).await;
    }
    StatusCode::NO_CONTENT
}

// Private block protocol for audio-engine. The shared file cursor is locked only
// during a bounded disk read, never while the HTTP client consumes the response.
pub(super) async fn stream(
    State(s): State<Service>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let mut slot = s.listening.lock().await;
    let session = slot
        .as_mut()
        .filter(|v| v.id == id)
        .ok_or(StatusCode::NOT_FOUND)?;
    let file = &mut session.audio;
    let io_error = |_| StatusCode::INTERNAL_SERVER_ERROR;
    let len = file.metadata().await.map_err(io_error)?.len();
    let Some(range) = headers
        .get(header::RANGE)
        .and_then(|h| h.to_str().ok())
        .and_then(|v| crate::streaming::range::parse_range(v, len))
        .filter(|r| r.end - r.start < 1024 * 1024)
    else {
        return Ok((
            StatusCode::RANGE_NOT_SATISFIABLE,
            [(header::CONTENT_RANGE, format!("bytes */{len}"))],
        )
            .into_response());
    };
    let mut block = vec![0; (range.end - range.start + 1) as usize];
    file.seek(std::io::SeekFrom::Start(range.start))
        .await
        .map_err(io_error)?;
    file.read_exact(&mut block).await.map_err(io_error)?;
    if range.start == 0 {
        tracing::debug!("temporary FLAC first block served");
    }
    session.last_read = Instant::now();
    Ok((
        StatusCode::PARTIAL_CONTENT,
        [
            (header::CONTENT_TYPE, "audio/flac".to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::ACCEPT_RANGES, "bytes".to_owned()),
            (
                header::CONTENT_RANGE,
                format!("bytes {}-{}/{len}", range.start, range.end),
            ),
        ],
        block,
    )
        .into_response())
}
