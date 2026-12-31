//! Safe FFmpeg Opus transcoding scaffold prepared for Phase 3 (`?format=opus&start=N`).
#![cfg_attr(not(test), allow(dead_code))]

use std::{path::Path, process::Stdio, sync::Arc};

use tokio::{
    process::{Child, Command},
    sync::{OwnedSemaphorePermit, Semaphore},
};

pub(crate) const MAX_CONCURRENT_TRANSCODES: usize = 4;

pub(crate) fn new_transcode_limiter() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(MAX_CONCURRENT_TRANSCODES))
}

pub(crate) fn spawn_opus_stream(
    ffmpeg_bin: &Path,
    music_root: &Path,
    canonical_flac: &Path,
    start_secs: f64,
    duration_secs: f64,
    limiter: &Arc<Semaphore>,
) -> Result<(Child, OwnedSemaphorePermit), &'static str> {
    if !canonical_flac.is_absolute() || !canonical_flac.starts_with(music_root) {
        return Err("track path outside music directory");
    }
    let path_str = canonical_flac.to_str().ok_or("non-utf8 path")?;
    if path_str.starts_with('-') || path_str.contains('\0') {
        return Err("unsafe input path for ffmpeg");
    }
    if !start_secs.is_finite() || start_secs < 0.0 || start_secs > duration_secs.max(0.0) {
        return Err("invalid start offset");
    }
    let start_arg = format!("{start_secs:.3}");
    let permit = Arc::clone(limiter)
        .try_acquire_owned()
        .map_err(|_| "transcode capacity reached")?;

    let mut cmd = build_ffmpeg_command(ffmpeg_bin, path_str, &start_arg);
    let child = cmd.spawn().map_err(|_| "failed to start ffmpeg")?;
    Ok((child, permit))
}

/// Builds a shell-free FFmpeg command hardened against argument injection, hidden streams,
/// metadata carry-over, dangerous protocols, and orphan child processes.
pub(crate) fn build_ffmpeg_command(
    ffmpeg_bin: &Path,
    canonical_path: &str,
    start_secs: &str,
) -> Command {
    let safe_input = if canonical_path.starts_with("file:") {
        canonical_path.to_owned()
    } else {
        format!("file:{canonical_path}")
    };

    let mut cmd = Command::new(ffmpeg_bin);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-nostdin")
        .arg("-protocol_whitelist")
        .arg("file")
        .arg("-ss")
        .arg(start_secs)
        .arg("-f")
        .arg("flac")
        .arg("-i")
        .arg(safe_input)
        .arg("-vn")
        .arg("-sn")
        .arg("-dn")
        .arg("-map")
        .arg("0:a:0")
        .arg("-map_metadata")
        .arg("-1")
        .arg("-map_chapters")
        .arg("-1")
        .arg("-c:a")
        .arg("libopus")
        .arg("-b:a")
        .arg("192k")
        .arg("-vbr")
        .arg("on")
        .arg("-f")
        .arg("ogg")
        .arg("pipe:1");
    cmd
}
