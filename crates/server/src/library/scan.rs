use std::{
    collections::hash_map::DefaultHasher,
    fs::File,
    hash::{Hash, Hasher},
    io::{Read, Seek},
    path::{Path, PathBuf},
};

use lofty::{
    config::{ParseOptions, ParsingMode},
    file::{AudioFile, FileType, TaggedFileExt},
    prelude::Accessor,
    probe::Probe,
};
use shared::ScanResult;
use sqlx::SqliteConnection;
use walkdir::WalkDir;

use super::flac_sanitize;
use crate::AppState;

pub(crate) type ScanError = Box<dyn std::error::Error + Send + Sync>;

pub(crate) const MAX_COVER_BYTES: u64 = flac_sanitize::MAX_COVER_BYTES as u64;
const MAX_COVER_DIM: u32 = 4096;
pub(crate) const COVER_NAMES: [&str; 5] = [
    "cover.jpg",
    "cover.jpeg",
    "cover.png",
    "folder.jpg",
    "folder.png",
];

pub(crate) struct Metadata {
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) track: Option<i64>,
    pub(crate) year: Option<i64>,
    pub(crate) duration: f64,
    pub(crate) rate: i64,
    pub(crate) depth: i64,
    pub(crate) size: i64,
    pub(crate) cover: Option<Vec<u8>>,
}

pub(crate) fn inspect_flac(
    file: &mut File,
    source: &Path,
    strict: bool,
) -> Result<Metadata, ScanError> {
    let raw_size = file.metadata()?.len();
    if raw_size > flac_sanitize::MAX_FLAC_BYTES {
        return Err("FLAC exceeds maximum allowed size".into());
    }
    file.rewind()?;
    let mut magic = [0; 4];
    file.read_exact(&mut magic)?;
    if &magic != b"fLaC" {
        return Err("invalid FLAC signature".into());
    }
    file.rewind()?;
    let mut options = ParseOptions::new();
    if strict {
        options = options.parsing_mode(ParsingMode::Strict);
    }
    let size = i64::try_from(raw_size)?;
    let tagged = Probe::new(file)
        .set_file_type(FileType::Flac)
        .options(options)
        .read()?;
    let props = tagged.properties();
    let rate = props.sample_rate().ok_or("missing sample rate")?;
    let depth = props.bit_depth().ok_or("missing bit depth")?;
    let duration = props.duration().as_secs_f64();
    if strict && (rate == 0 || depth == 0 || duration == 0.0) {
        return Err("invalid FLAC properties".into());
    }
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
    let fallback = |s: Option<std::borrow::Cow<'_, str>>, default: &str| {
        s.map(|v| flac_sanitize::sanitize_tag_text(&v))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| flac_sanitize::sanitize_tag_text(default))
    };
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    let title = fallback(
        tag.and_then(|t| t.title()),
        if stem.trim().is_empty() {
            "Unknown Track"
        } else {
            &stem
        },
    );
    let artist = fallback(tag.and_then(|t| t.artist()), "Unknown Artist");
    let album = fallback(tag.and_then(|t| t.album()), "Unknown Album");
    let picture = tag.and_then(|t| t.pictures().first());
    if strict && picture.is_some_and(|p| p.data().len() as u64 > MAX_COVER_BYTES) {
        return Err("embedded cover too large".into());
    }
    Ok(Metadata {
        title,
        artist,
        album,
        track: tag.and_then(|t| t.track()).map(i64::from),
        year: tag.and_then(|t| t.year()).map(i64::from),
        duration,
        rate: i64::from(rate),
        depth: i64::from(depth),
        size,
        cover: picture
            .filter(|p| p.data().len() as u64 <= MAX_COVER_BYTES)
            .map(|p| p.data().to_vec()),
    })
}

fn inspect(path: &Path, root: &Path) -> Result<(PathBuf, Metadata), ScanError> {
    let link_meta = std::fs::symlink_metadata(path)?;
    if !link_meta.is_file() || link_meta.file_type().is_symlink() {
        return Err("non-regular or linked file".into());
    }
    let path = path.canonicalize()?;
    if !path.starts_with(root) {
        return Err("path outside music directory".into());
    }
    let mut metadata = inspect_flac(&mut File::open(&path)?, &path, false)?;
    if metadata.cover.is_none()
        && let Some(parent) = path.parent()
    {
        metadata.cover = COVER_NAMES.into_iter().find_map(|name| {
            let candidate = parent.join(name);
            let meta = std::fs::symlink_metadata(&candidate).ok()?;
            if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_COVER_BYTES {
                return None;
            }
            let canonical = candidate.canonicalize().ok()?;
            if !canonical.starts_with(root) {
                return None;
            }
            let file = File::open(canonical).ok()?;
            let mut bytes = Vec::new();
            file.take(MAX_COVER_BYTES + 1)
                .read_to_end(&mut bytes)
                .ok()?;
            (bytes.len() as u64 <= MAX_COVER_BYTES).then_some(bytes)
        });
    }
    Ok((path, metadata))
}

pub(crate) async fn index(
    conn: &mut SqliteConnection,
    m: &Metadata,
    path: &str,
    update_existing: bool,
) -> Result<(i64, i64, Option<String>), sqlx::Error> {
    sqlx::query("INSERT INTO artists(name) VALUES(?) ON CONFLICT(name) DO NOTHING")
        .bind(&m.artist)
        .execute(&mut *conn)
        .await?;
    let artist: i64 = sqlx::query_scalar("SELECT id FROM artists WHERE name=?")
        .bind(&m.artist)
        .fetch_one(&mut *conn)
        .await?;
    sqlx::query("INSERT INTO albums(artist_id,title,year) VALUES(?,?,?) ON CONFLICT(artist_id,title) DO UPDATE SET year=COALESCE(excluded.year,albums.year)")
        .bind(artist).bind(&m.album).bind(m.year).execute(&mut *conn).await?;
    let (album, cover_path) =
        sqlx::query_as("SELECT id, cover_path FROM albums WHERE artist_id=? AND title=?")
            .bind(artist)
            .bind(&m.album)
            .fetch_one(&mut *conn)
            .await?;
    let track = sqlx::query_scalar("INSERT INTO tracks(album_id,artist_id,title,track_number,duration_secs,sample_rate,bit_depth,file_path,file_size) VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT(file_path) DO UPDATE SET album_id=excluded.album_id,artist_id=excluded.artist_id,title=excluded.title,track_number=excluded.track_number,duration_secs=excluded.duration_secs,sample_rate=excluded.sample_rate,bit_depth=excluded.bit_depth,file_size=excluded.file_size WHERE ? RETURNING id")
        .bind(album).bind(artist).bind(&m.title).bind(m.track).bind(m.duration).bind(m.rate).bind(m.depth).bind(path).bind(m.size).bind(update_existing).fetch_one(&mut *conn).await?;
    Ok((album, track, cover_path))
}

pub(crate) fn stage_cover(bytes: &[u8], root: &Path) -> Result<tempfile::NamedTempFile, ScanError> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_COVER_BYTES {
        return Err("cover size out of bounds".into());
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_COVER_DIM);
    limits.max_image_height = Some(MAX_COVER_DIM);
    limits.max_alloc = Some(32 * 1024 * 1024);

    let mut probe = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    if !matches!(
        probe.format(),
        Some(image::ImageFormat::Jpeg | image::ImageFormat::Png)
    ) {
        return Err("unsupported cover image format".into());
    }
    probe.limits(limits.clone());
    let (w, h) = probe.into_dimensions()?;
    if w == 0 || h == 0 || w > MAX_COVER_DIM || h > MAX_COVER_DIM {
        return Err("cover dimensions out of bounds".into());
    }

    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    reader.limits(limits);
    let img = reader.decode()?.thumbnail(800, 800);
    let mut output = tempfile::NamedTempFile::new_in(root)?;
    img.write_to(&mut output, image::ImageFormat::WebP)?;
    Ok(output)
}

pub(crate) fn cover_destination(root: &Path, m: &Metadata, album: i64) -> PathBuf {
    let mut hash = DefaultHasher::new();
    (&m.artist, &m.album).hash(&mut hash);
    root.join(format!("{:016x}-{album}.webp", hash.finish()))
}

pub(crate) async fn run(
    s: &AppState,
) -> Result<ScanResult, Box<dyn std::error::Error + Send + Sync>> {
    let root = s.music.clone();
    let paths: Vec<PathBuf> = tokio::task::spawn_blocking(move || {
        WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_map(|entry| match entry {
                Ok(e)
                    if e.file_type().is_file()
                        && e.path()
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("flac")) =>
                {
                    Some(e.into_path())
                }
                Ok(_) => None,
                Err(e) => {
                    tracing::warn!(error = %e, "scan directory error");
                    None
                }
            })
            .collect()
    })
    .await?;
    let mut result = ScanResult {
        indexed: 0,
        skipped: 0,
    };
    for path in paths {
        let root = s.music.clone();
        let inspected = tokio::task::spawn_blocking(move || inspect(&path, &root)).await?;
        let (path, m) = match inspected {
            Ok(value) => value,
            Err(e) => {
                tracing::warn!(error = %e, "invalid FLAC skipped");
                result.skipped += 1;
                continue;
            }
        };
        let mut tx = s.db.begin().await?;
        let (album, _, existing_cover) =
            index(&mut tx, &m, path.to_str().ok_or("non-Unicode path")?, true).await?;
        tx.commit().await?;
        let cover_path = cover_destination(&s.covers, &m, album);
        let has_cover = if let Some(path) = existing_cover.as_deref().map(Path::new) {
            path.parent() == Some(s.covers.as_path())
                && tokio::fs::symlink_metadata(path)
                    .await
                    .is_ok_and(|m| m.is_file())
        } else {
            false
        };
        if let Some(bytes) = m.cover.filter(|_| !has_cover) {
            let p = cover_path.clone();
            match tokio::task::spawn_blocking(move || -> Result<(), ScanError> {
                stage_cover(&bytes, p.parent().ok_or("invalid cover path")?)?
                    .persist_noclobber(p)?;
                Ok(())
            })
            .await?
            {
                Ok(()) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "cover rejected");
                    result.indexed += 1;
                    continue;
                }
            }
            if let Ok(canonical) = tokio::fs::canonicalize(&cover_path).await
                && canonical.starts_with(&s.covers)
                && let Some(path) = canonical.to_str()
            {
                sqlx::query("UPDATE albums SET cover_path=? WHERE id=?")
                    .bind(path)
                    .bind(album)
                    .execute(&s.db)
                    .await?;
            }
        }
        result.indexed += 1;
    }
    Ok(result)
}
