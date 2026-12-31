use std::{
    fs::{self, File, Metadata},
    io::{self, Read},
    path::{Path, PathBuf},
};

use tempfile::NamedTempFile;
use walkdir::WalkDir;

use super::{flac_sanitize, scan};
use crate::AppState;

pub(crate) fn ensure_absent(complete: &Path, name: &str) -> Result<(), String> {
    fn check(complete: &Path, name: &str) -> Result<(), scan::ScanError> {
        if !portable_name(name) {
            return Err("invalid download basename".into());
        }
        let root = match canonical_directory(complete) {
            Ok(root) => root,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        for entry in WalkDir::new(root)
            .min_depth(1)
            .follow_links(false)
            .follow_root_links(false)
        {
            let entry = entry?;
            if is_link(&fs::symlink_metadata(entry.path())?) {
                return Err("linked entry in completed downloads".into());
            }
            if basename_matches(entry.file_name(), name) {
                return Err("completed download basename already exists".into());
            }
        }
        Ok(())
    }

    check(complete, name).map_err(|error| error.to_string())
}

pub(crate) fn sweep(root: &Path) -> Result<(), String> {
    fn clean(root: &Path) -> io::Result<()> {
        let root = canonical_directory(root)?;
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.is_file() || is_link(&metadata) {
                continue;
            }
            let hidden = entry
                .file_name()
                .to_str()
                .is_none_or(|name| name.starts_with('.'));
            let (flac, cover) = allowed_extensions(&path);
            if hidden || (!flac && !cover) {
                remove_checked(&root, &path)?;
            } else if flac {
                let mut magic = [0; 4];
                let valid = match open_checked(&root, &path)?.read_exact(&mut magic) {
                    Ok(()) => &magic == b"fLaC",
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => false,
                    Err(error) => return Err(error),
                };
                if !valid {
                    remove_checked(&root, &path)?;
                }
            }
        }
        Ok(())
    }

    clean(root).map_err(|error| error.to_string())
}

pub(crate) async fn ingest(
    s: &AppState,
    complete: &Path,
    file_name: &str,
    expected_size: u64,
) -> Result<i64, String> {
    let s = s.clone();
    let complete = complete.to_owned();
    let file_name = file_name.to_owned();
    // A caller disconnecting must not release the scan lock mid-publication.
    tokio::spawn(async move {
        let _guard = s.scan_lock.lock().await;
        let result = ingest_locked(&s, &complete, &file_name, expected_size).await;
        if let Err(error) = &result {
            tracing::warn!(file_name = %file_name.escape_debug(), error = %error, "quarantine rejected download");
        }
        result.map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Use the same full validation as an import, but never publish into the library.
pub(crate) async fn listen(
    s: &AppState,
    complete: PathBuf,
    name: String,
    size: u64,
) -> Result<File, scan::ScanError> {
    let _guard = s.scan_lock.lock().await;
    tokio::task::spawn_blocking(move || {
        if !portable_name(&name) {
            return Err("invalid download basename".into());
        }
        let scratch = tempfile::tempdir()?;
        let (track, source, root) =
            stage_download(&complete, &name, size, scratch.path(), scratch.path())?;
        remove_checked(&root, &source)?;
        Ok(track.audio.into_file())
    })
    .await?
}

async fn ingest_locked(
    s: &AppState,
    complete: &Path,
    name: &str,
    expected_size: u64,
) -> Result<i64, scan::ScanError> {
    if !portable_name(name) {
        return Err("invalid download basename".into());
    }
    let (complete, name, music, covers) = (
        complete.to_owned(),
        name.to_owned(),
        s.music.clone(),
        s.covers.clone(),
    );
    let (staged, source, root) = tokio::task::spawn_blocking(move || {
        stage_download(&complete, &name, expected_size, &music, &covers)
    })
    .await??;

    // Retain the original through publication and SQL commit. On an ordinary
    // rejection the quarantine policy still requires removing the source.
    let result = publish(s, staged).await;
    if let Err(error) = tokio::task::spawn_blocking(move || remove_checked(&root, &source)).await? {
        tracing::warn!(%error, "quarantine could not remove staged source");
    }
    result
}

async fn publish(s: &AppState, staged: StagedTrack) -> Result<i64, scan::ScanError> {
    let mut tx = s.db.begin().await?;
    let (album, track, existing_cover) = scan::index(
        &mut tx,
        &staged.metadata,
        staged
            .destination
            .to_str()
            .ok_or("non-Unicode destination")?,
        false,
    )
    .await
    .map_err(|error| match error {
        sqlx::Error::RowNotFound => scan::ScanError::from("track destination is already indexed"),
        error => error.into(),
    })?;

    let cover = match (staged.cover, existing_cover) {
        (Some(file), None) => {
            let path = scan::cover_destination(&s.covers, &staged.metadata, album);
            sqlx::query("UPDATE albums SET cover_path=? WHERE id=?")
                .bind(path.to_str().ok_or("non-Unicode cover destination")?)
                .bind(album)
                .execute(&mut *tx)
                .await?;
            Some((file, path))
        }
        _ => None,
    };
    let music = s.music.clone();
    let covers = s.covers.clone();
    let mut published = tokio::task::spawn_blocking(move || {
        let mut published = Publication {
            audio: None,
            cover: None,
            parents: checked_parents(&music, &staged.destination)?,
        };
        staged.audio.persist_noclobber(&staged.destination)?;
        published.audio = Some(staged.destination);
        if let Some((file, path)) = cover {
            published.parents.extend(checked_parents(&covers, &path)?);
            file.persist_noclobber(&path)?;
            published.cover = Some(path);
        }
        Ok::<_, scan::ScanError>(published)
    })
    .await??;
    tx.commit().await?;
    published.audio = None;
    published.cover = None;
    Ok(track)
}

struct Publication {
    audio: Option<PathBuf>,
    cover: Option<PathBuf>,
    parents: Vec<File>,
}

impl Drop for Publication {
    fn drop(&mut self) {
        for path in [self.audio.take(), self.cover.take()].into_iter().flatten() {
            if let Err(error) = fs::remove_file(&path) {
                tracing::error!(path = %path.display(), %error, "quarantine rollback could not remove file");
            }
        }
    }
}

struct StagedTrack {
    audio: NamedTempFile,
    cover: Option<NamedTempFile>,
    destination: PathBuf,
    metadata: scan::Metadata,
}

fn stage_download(
    complete: &Path,
    name: &str,
    expected_size: u64,
    music: &Path,
    covers: &Path,
) -> Result<(StagedTrack, PathBuf, PathBuf), scan::ScanError> {
    let complete = canonical_directory(complete)?;
    let music = canonical_directory(music)?;
    let covers = canonical_directory(covers)?;
    if [&music, &covers]
        .into_iter()
        .any(|root| root.starts_with(&complete) || complete.starts_with(root))
    {
        return Err("completed downloads overlap a library directory".into());
    }
    let source = locate_and_purge(&complete, name)?;
    match stage_track(&complete, &source, expected_size, &music, &covers) {
        Ok(track) => Ok((track, source, complete)),
        Err(reason) => {
            if let Err(error) = remove_checked(&complete, &source) {
                tracing::warn!(path = %source.display(), %error, "quarantine could not remove source");
            }
            Err(reason)
        }
    }
}

fn locate_and_purge(root: &Path, name: &str) -> Result<PathBuf, scan::ScanError> {
    let mut found = None;
    let mut ambiguous = false;
    let mut walk = WalkDir::new(root)
        .min_depth(1)
        .follow_links(false)
        .follow_root_links(false)
        .into_iter();
    while let Some(entry) = walk.next() {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if is_link(&metadata) {
            let _ = remove_link(entry.path(), &metadata);
            if entry.file_type().is_dir() || is_dir_link(&metadata) {
                walk.skip_current_dir();
            }
            return Err("symlink or junction detected in quarantine".into());
        }
        if !metadata.is_file() {
            continue;
        }
        let hidden = entry
            .file_name()
            .to_str()
            .is_none_or(|name| name.starts_with('.'));
        let (flac, cover) = allowed_extensions(entry.path());
        if hidden || (!flac && !cover) {
            remove_checked(root, entry.path())?;
        } else if flac && basename_matches(entry.file_name(), name) {
            ambiguous |= found.replace(entry.into_path()).is_some();
        }
    }
    if !allowed_extensions(Path::new(name)).0 {
        return Err("download is not a FLAC file".into());
    }
    if ambiguous {
        return Err("ambiguous or linked completed filename".into());
    }
    found.ok_or_else(|| "completed FLAC not found".into())
}

fn basename_matches(basename: &std::ffi::OsStr, name: &str) -> bool {
    basename.to_str().is_some_and(|basename| {
        basename.eq_ignore_ascii_case(name)
            || (!basename.is_ascii() || !name.is_ascii())
                && basename.to_uppercase() == name.to_uppercase()
    })
}

fn allowed_extensions(path: &Path) -> (bool, bool) {
    let ext = path.extension();
    (
        ext.is_some_and(|ext| ext.eq_ignore_ascii_case("flac")),
        ext.is_some_and(|ext| {
            ["jpg", "jpeg", "png"]
                .into_iter()
                .any(|allowed| ext.eq_ignore_ascii_case(allowed))
        }),
    )
}

fn stage_track(
    root: &Path,
    source: &Path,
    expected_size: u64,
    music: &Path,
    covers: &Path,
) -> Result<StagedTrack, scan::ScanError> {
    if !(flac_sanitize::MIN_FLAC_BYTES..=flac_sanitize::MAX_FLAC_BYTES).contains(&expected_size) {
        return Err("download size outside allowed FLAC bounds".into());
    }
    let mut original = open_checked(root, source)?;
    if original.metadata()?.len() != expected_size {
        return Err("unexpected download size".into());
    }
    // Stage the raw download into an isolated temp file so slskd cannot mutate it during
    // inspection, then repackage a clean FLAC stripping non-standard blocks and verifying all frames.
    let mut raw = NamedTempFile::new_in(music)?;
    if io::copy(&mut (&mut original).take(expected_size), raw.as_file_mut())? != expected_size
        || original.read(&mut [0])? != 0
    {
        return Err("download size changed during staging".into());
    }
    let mut audio = NamedTempFile::new_in(music)?;
    let clean = flac_sanitize::sanitize_and_verify_flac(raw.as_file_mut(), audio.as_file_mut())?;
    drop(raw);

    let fallback_stem =
        flac_sanitize::sanitize_tag_text(&source.file_stem().unwrap_or_default().to_string_lossy());
    let title = clean.title.unwrap_or_else(|| {
        if fallback_stem.is_empty() {
            "Unknown Track".to_owned()
        } else {
            fallback_stem
        }
    });
    let artist_name = clean.artist.unwrap_or_else(|| "Unknown Artist".to_owned());
    let album_name = clean.album.unwrap_or_else(|| "Unknown Album".to_owned());

    let mut artwork = clean.cover;
    let mut consumed_cover: Option<PathBuf> = None;
    if artwork.is_none() {
        let parent = source.parent().ok_or("download has no parent")?;
        for name in scan::COVER_NAMES {
            let candidate = parent.join(name);
            match open_checked(root, &candidate) {
                Ok(file) => {
                    let mut bytes = Vec::new();
                    file.take(scan::MAX_COVER_BYTES + 1)
                        .read_to_end(&mut bytes)?;
                    artwork = Some(bytes);
                    consumed_cover = Some(candidate);
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    let cover = artwork
        .as_deref()
        .map(|bytes| scan::stage_cover(bytes, covers))
        .transpose()?;
    if let Some(cover_src) = consumed_cover
        && let Err(error) = remove_checked(root, &cover_src)
    {
        tracing::warn!(path = %cover_src.display(), %error, "quarantine could not remove source cover");
    }

    let metadata = scan::Metadata {
        title,
        artist: artist_name,
        album: album_name,
        track: clean.track,
        year: clean.year,
        duration: clean.duration_secs,
        rate: clean.sample_rate,
        depth: clean.bit_depth,
        size: clean.file_size,
        cover: None,
    };
    let artist = create_directory(music, music, &safe_component(&metadata.artist))?;
    let album = create_directory(music, &artist, &safe_component(&metadata.album))?;
    let title = safe_component(&metadata.title);
    let file_name = format!("{:02} - {title}.flac", metadata.track.unwrap_or(0));
    if !portable_name(&file_name) {
        return Err("sanitized destination filename is not portable".into());
    }
    let destination = album.join(&file_name);
    if destination.parent() != Some(album.as_path()) {
        return Err("destination file escapes album directory".into());
    }
    Ok(StagedTrack {
        audio,
        cover,
        destination,
        metadata,
    })
}

pub(crate) fn portable_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('.') || name.ends_with(['.', ' ']) {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !name
        .chars()
        .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c) || flac_sanitize::is_bidi_or_format(c))
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].into_iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|n| {
                matches!(
                    n,
                    "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        })
}

fn safe_component(label: &str) -> String {
    let mut component = String::new();
    for c in label.trim().chars() {
        if flac_sanitize::is_bidi_or_format(c) {
            continue;
        }
        if component.len() + c.len_utf8() > 100 {
            break;
        }
        component.push(if c.is_control() || "<>:\"/\\|?*".contains(c) {
            '_'
        } else {
            c
        });
    }
    let component = component.trim_matches(['.', ' ']);
    if portable_name(component) {
        component.to_owned()
    } else {
        format!("_{component}")
    }
}

fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

fn is_dir_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        metadata.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0
    }
    #[cfg(not(windows))]
    {
        let _ = metadata;
        false
    }
}

fn remove_link(path: &Path, metadata: &Metadata) -> io::Result<()> {
    if is_dir_link(metadata) {
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

fn canonical_directory(path: &Path) -> io::Result<PathBuf> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || is_link(&metadata) {
        return Err(io::Error::other("directory is not a regular directory"));
    }
    path.canonicalize()
}

fn create_directory(root: &Path, parent: &Path, name: &str) -> io::Result<PathBuf> {
    let path = parent.join(name);
    let _parents = checked_parents(root, &path)?;
    match fs::create_dir(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let resolved = canonical_directory(&path)?;
    if resolved.parent() != Some(parent) {
        return Err(io::Error::other(
            "destination directory escapes the library",
        ));
    }
    Ok(resolved)
}

fn checked_parents(root: &Path, path: &Path) -> io::Result<Vec<File>> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing parent"))?;
    let relative = parent
        .strip_prefix(root)
        .map_err(|_| io::Error::other("path is outside its root"))?;
    let mut current = root.to_owned();
    let mut guards = Vec::new();
    check_directory(&current, &mut guards)?;
    for part in relative.components() {
        current.push(part);
        check_directory(&current, &mut guards)?;
    }
    Ok(guards)
}

fn check_directory(path: &Path, guards: &mut Vec<File>) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ_WRITE: u32 = 0x3;
        const OPEN_DIRECTORY_NO_FOLLOW: u32 = 0x0220_0000;
        // Pin each directory without FILE_SHARE_DELETE until the operation ends.
        let directory = File::options()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ_WRITE)
            .custom_flags(OPEN_DIRECTORY_NO_FOLLOW)
            .open(path)?;
        let metadata = directory.metadata()?;
        if !metadata.is_dir() || is_link(&metadata) {
            return Err(io::Error::other("linked directory"));
        }
        guards.push(directory);
    }
    #[cfg(not(windows))]
    let _ = guards;
    if canonical_directory(path)? != path {
        return Err(io::Error::other("non-canonical directory"));
    }
    Ok(())
}

fn checked_file_metadata(path: &Path) -> io::Result<Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || is_link(&metadata) || path.canonicalize()? != path {
        return Err(io::Error::other("linked or non-regular download"));
    }
    Ok(metadata)
}

fn open_checked(root: &Path, path: &Path) -> io::Result<File> {
    let _parents = checked_parents(root, path)?;
    let before = checked_file_metadata(path)?;
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || is_link(&metadata) {
        return Err(io::Error::other("linked or non-regular download"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 || (metadata.dev(), metadata.ino()) != (before.dev(), before.ino())
        {
            return Err(io::Error::other("linked or replaced download"));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let _ = before;
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
        if ok == 0 || info.nNumberOfLinks != 1 {
            return Err(io::Error::other("hardlinked download rejected"));
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = before;
    Ok(file)
}

fn remove_checked(root: &Path, path: &Path) -> io::Result<()> {
    let _parents = checked_parents(root, path)?;
    checked_file_metadata(path)?;
    fs::remove_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TONE: &[u8] = include_bytes!("../../tests/fixtures/tone.flac");

    async fn setup() -> (tempfile::TempDir, AppState, PathBuf) {
        let (dir, state) = crate::tests::setup().await;
        let complete = dir.path().join("downloads").join("complete");
        fs::create_dir_all(&complete).unwrap();
        (dir, state, complete)
    }

    async fn track_count(state: &AppState) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM tracks")
            .fetch_one(&state.db)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn ingests_nested_tone_and_sanitizes_folder_art() {
        let (_dir, state, complete) = setup().await;
        let album = complete.join("remote").join("album");
        fs::create_dir_all(&album).unwrap();
        let source = album.join("tone.flac");
        fs::write(&source, TONE).unwrap();
        let original_art = album.join("cover.png");
        image::RgbImage::from_pixel(960, 400, image::Rgb([10, 20, 30]))
            .save(&original_art)
            .unwrap();

        let id = ingest(&state, &complete, "tone.flac", TONE.len() as u64)
            .await
            .unwrap();
        let (path, cover): (String, String) = sqlx::query_as(
            "SELECT tracks.file_path, albums.cover_path FROM tracks \
             JOIN albums ON tracks.album_id=albums.id WHERE tracks.id=?",
        )
        .bind(id)
        .fetch_one(&state.db)
        .await
        .unwrap();
        let path = PathBuf::from(path);
        assert_eq!(
            path.parent(),
            Some(
                state
                    .music
                    .join("Fixture Artist")
                    .join("Fixture Album")
                    .as_path()
            )
        );
        assert!(
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with(" - Fixture Track.flac")
        );
        let published_bytes = fs::read(&path).unwrap();
        assert!(published_bytes.starts_with(b"fLaC"));
        assert!(!source.exists());
        assert!(!original_art.exists());
        let cover = PathBuf::from(cover);
        assert_eq!(cover.parent(), Some(state.covers.as_path()));
        let bytes = fs::read(cover).unwrap();
        assert_eq!(
            image::guess_format(&bytes).unwrap(),
            image::ImageFormat::WebP
        );
        let cover = image::load_from_memory(&bytes).unwrap();
        assert_eq!(cover.width(), 800);
        assert!(cover.height() <= 800);
    }

    #[tokio::test]
    async fn removes_executables_and_invalid_tracks_in_complete_only() {
        let (_dir, state, complete) = setup().await;
        let incomplete = complete.with_file_name("incomplete");
        fs::create_dir_all(&incomplete).unwrap();
        let unfinished = incomplete.join("installer.exe");
        fs::write(&unfinished, b"still downloading").unwrap();
        let executable = complete.join("installer.exe");
        fs::write(&executable, b"not music").unwrap();
        assert!(ingest(&state, &complete, "installer.exe", 9).await.is_err());
        assert!(!executable.exists());

        for (name, bytes, size) in [
            ("fake.flac", &b"not a FLAC"[..], 10),
            ("header.flac", &b"fLaC"[..], 4),
            ("wrong-size.flac", TONE, TONE.len() as u64 + 1),
        ] {
            let path = complete.join(name);
            fs::write(&path, bytes).unwrap();
            assert!(ingest(&state, &complete, name, size).await.is_err());
            assert!(!path.exists());
        }
        assert_eq!(fs::read(unfinished).unwrap(), b"still downloading");
        assert_eq!(track_count(&state).await, 0);
        assert_eq!(fs::read_dir(&state.music).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&state.covers).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn rejects_traversal_and_ambiguous_basenames() {
        let (_dir, state, complete) = setup().await;
        let outside = complete.with_file_name("tone.flac");
        fs::write(&outside, TONE).unwrap();
        for name in [
            "../tone.flac",
            "..\\tone.flac",
            "/tone.flac",
            "C:\\tone.flac",
            "tone.flac:other",
            "tone.flac.",
            "NUL.flac",
        ] {
            assert!(
                ingest(&state, &complete, name, TONE.len() as u64)
                    .await
                    .is_err()
            );
        }
        assert_eq!(fs::read(outside).unwrap(), TONE);

        let root_file = complete.join("tone.flac");
        let nested = complete.join("nested");
        fs::create_dir(&nested).unwrap();
        let second_file = nested.join("TONE.FLAC");
        fs::write(&root_file, TONE).unwrap();
        fs::write(&second_file, TONE).unwrap();
        let error = ingest(&state, &complete, "tone.flac", TONE.len() as u64)
            .await
            .unwrap_err();
        assert!(error.contains("ambiguous"));
        assert!(root_file.is_file() && second_file.is_file());
        assert_eq!(track_count(&state).await, 0);
    }

    #[tokio::test]
    async fn preflight_does_not_modify_any_entries() {
        let (_dir, _state, complete) = setup().await;
        let nested = complete.join("nested");
        fs::create_dir(&nested).unwrap();
        let existing = nested.join("previous.EXE");
        fs::write(&existing, b"previous").unwrap();
        ensure_absent(&complete, "new.flac").unwrap();
        assert!(ensure_absent(&complete, "previous.exe").is_err());
        assert!(ensure_absent(&complete, "../new.flac").is_err());
        assert_eq!(fs::read(existing).unwrap(), b"previous");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn sweep_removes_only_prohibited_direct_downloads() {
        let (_dir, _state, complete) = setup().await;
        let root = complete.parent().unwrap();
        let incomplete = root.join("incomplete");
        fs::create_dir(&incomplete).unwrap();
        for dir in [&complete, &incomplete, root] {
            fs::write(dir.join("fake.flac"), b"fake").unwrap();
            fs::write(dir.join("installer.exe"), b"exe").unwrap();
        }
        fs::write(root.join("short.flac"), b"fL").unwrap();
        fs::write(root.join("tone.FLAC"), TONE).unwrap();
        fs::write(root.join("cover.png"), b"image").unwrap();
        link_directory(&incomplete, &root.join("linked"));

        sweep(root).unwrap();
        for name in ["fake.flac", "short.flac", "installer.exe"] {
            assert!(!root.join(name).exists());
        }
        assert_eq!(fs::read(root.join("tone.FLAC")).unwrap(), TONE);
        assert!(root.join("cover.png").is_file());
        assert!(root.join("linked").is_dir());
        for dir in [&complete, &incomplete] {
            assert!(dir.join("fake.flac").is_file());
            assert!(dir.join("installer.exe").is_file());
        }
    }

    #[cfg(any(unix, windows))]
    #[tokio::test]
    async fn ignores_linked_download_directories_and_rejects_linked_music_destinations() {
        let (dir, state, complete) = setup().await;
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("tone.flac"), TONE).unwrap();
        fs::write(outside.join("keep.exe"), b"outside").unwrap();
        link_directory(&outside, &complete.join("linked"));
        assert!(ensure_absent(&complete, "other.flac").is_err());
        assert!(
            ingest(&state, &complete, "tone.flac", TONE.len() as u64)
                .await
                .is_err()
        );
        assert_eq!(fs::read(outside.join("keep.exe")).unwrap(), b"outside");
        assert!(outside.join("tone.flac").is_file());

        let local = complete.join("tone.flac");
        fs::write(&local, TONE).unwrap();
        link_directory(&outside, &state.music.join("Fixture Artist"));
        assert!(
            ingest(&state, &complete, "tone.flac", TONE.len() as u64)
                .await
                .is_err()
        );
        assert!(!local.exists());
        assert!(!outside.join("Fixture Album").exists());
        assert_eq!(track_count(&state).await, 0);
    }

    #[cfg(unix)]
    fn link_directory(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[cfg(windows)]
    fn link_directory(target: &Path, link: &Path) {
        // Directory junctions do not require the symlink privilege on Windows.
        let output = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    #[tokio::test]
    async fn rescan_does_not_replace_an_existing_cover() {
        let (_dir, state, _complete) = setup().await;
        let path = state.music.join("tone.flac");
        fs::write(&path, TONE).unwrap();
        image::RgbImage::from_pixel(20, 20, image::Rgb([5, 10, 15]))
            .save(state.music.join("cover.png"))
            .unwrap();
        let metadata = scan::inspect_flac(&mut File::open(&path).unwrap(), &path, false).unwrap();
        let target = scan::cover_destination(&state.covers, &metadata, 1);
        fs::write(&target, b"pre-existing cover").unwrap();

        let result = scan::run(&state).await.unwrap();
        assert_eq!(result.indexed, 1);
        assert_eq!(fs::read(&target).unwrap(), b"pre-existing cover");
        let cover: Option<String> = sqlx::query_scalar("SELECT cover_path FROM albums")
            .fetch_one(&state.db)
            .await
            .unwrap();
        assert!(cover.is_none());
    }

    #[tokio::test]
    async fn cover_collision_rolls_back_the_published_track() {
        let (_dir, state, complete) = setup().await;
        let source = complete.join("tone.flac");
        fs::write(&source, TONE).unwrap();
        image::RgbImage::from_pixel(20, 20, image::Rgb([5, 10, 15]))
            .save(complete.join("cover.png"))
            .unwrap();
        let metadata =
            scan::inspect_flac(&mut File::open(&source).unwrap(), &source, false).unwrap();
        let target = scan::cover_destination(&state.covers, &metadata, 1);
        fs::write(&target, b"pre-existing cover").unwrap();

        assert!(
            ingest(&state, &complete, "tone.flac", TONE.len() as u64)
                .await
                .is_err()
        );
        assert!(!source.exists());
        assert_eq!(track_count(&state).await, 0);
        assert_eq!(fs::read(&target).unwrap(), b"pre-existing cover");
        let music_files = WalkDir::new(&state.music)
            .into_iter()
            .map(Result::unwrap)
            .filter(|entry| entry.file_type().is_file())
            .count();
        assert_eq!(music_files, 0);
    }

    #[tokio::test]
    async fn rejects_disk_and_catalog_collisions_without_overwriting_music() {
        let (_dir, state, complete) = setup().await;
        let source = complete.join("tone.flac");
        fs::write(&source, TONE).unwrap();
        let id = ingest(&state, &complete, "tone.flac", TONE.len() as u64)
            .await
            .unwrap();
        let destination: String = sqlx::query_scalar("SELECT file_path FROM tracks WHERE id=?")
            .bind(id)
            .fetch_one(&state.db)
            .await
            .unwrap();

        fs::write(&source, TONE).unwrap();
        fs::write(&destination, b"existing music").unwrap();
        let error = ingest(&state, &complete, "tone.flac", TONE.len() as u64)
            .await
            .unwrap_err();
        assert!(error.contains("already indexed"));
        assert!(!source.exists());
        assert_eq!(fs::read(&destination).unwrap(), b"existing music");

        sqlx::query("DELETE FROM tracks WHERE id=?")
            .bind(id)
            .execute(&state.db)
            .await
            .unwrap();
        fs::write(&source, TONE).unwrap();
        assert!(
            ingest(&state, &complete, "tone.flac", TONE.len() as u64)
                .await
                .is_err()
        );
        assert!(!source.exists());
        assert_eq!(fs::read(&destination).unwrap(), b"existing music");
        assert_eq!(track_count(&state).await, 0);
    }
}
