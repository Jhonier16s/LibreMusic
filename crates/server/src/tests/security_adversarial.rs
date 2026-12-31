use std::{
    fs,
    path::{Path, PathBuf},
};

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use tower::ServiceExt;

use crate::{
    api,
    library::{quarantine, scan},
    streaming::transcode,
};

const VALID_FLAC: &[u8] = include_bytes!("../../tests/fixtures/tone.flac");

/// Builds a synthetic FLAC derived from the valid fixture with controlled Vorbis tags,
/// optional `APPLICATION` block, optional `PICTURE` block, and optional trailing bytes.
fn build_crafted_flac(
    tags: &[(&str, &str)],
    app_block: Option<&[u8]>,
    picture_payload: Option<&[u8]>,
    trailing_bytes: &[u8],
) -> Vec<u8> {
    assert_eq!(&VALID_FLAC[..4], b"fLaC");
    let mut pos = 4usize;
    let mut streaminfo = Vec::new();
    loop {
        let hdr = &VALID_FLAC[pos..pos + 4];
        let is_last = (hdr[0] & 0x80) != 0;
        let btype = hdr[0] & 0x7F;
        let blen = u32::from_be_bytes([0, hdr[1], hdr[2], hdr[3]]) as usize;
        pos += 4;
        if btype == 0 {
            streaminfo = VALID_FLAC[pos..pos + blen].to_vec();
        }
        pos += blen;
        if is_last {
            break;
        }
    }
    let audio_frames = &VALID_FLAC[pos..];

    let mut vc = Vec::new();
    let vendor = b"adversarial-test";
    vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    vc.extend_from_slice(vendor);
    vc.extend_from_slice(&(tags.len() as u32).to_le_bytes());
    for (k, v) in tags {
        let s = format!("{k}={v}");
        vc.extend_from_slice(&(s.len() as u32).to_le_bytes());
        vc.extend_from_slice(s.as_bytes());
    }

    let mut blocks: Vec<(u8, Vec<u8>)> = vec![(0, streaminfo), (4, vc)];
    if let Some(app) = app_block {
        blocks.push((2, app.to_vec()));
    }
    if let Some(pic) = picture_payload {
        let mut blk = Vec::new();
        blk.extend_from_slice(&3u32.to_be_bytes());
        let mime = b"image/png";
        blk.extend_from_slice(&(mime.len() as u32).to_be_bytes());
        blk.extend_from_slice(mime);
        blk.extend_from_slice(&0u32.to_be_bytes());
        blk.extend_from_slice(&[0u8; 16]);
        blk.extend_from_slice(&(pic.len() as u32).to_be_bytes());
        blk.extend_from_slice(pic);
        blocks.push((6, blk));
    }

    let mut out = Vec::new();
    out.extend_from_slice(b"fLaC");
    let last_idx = blocks.len() - 1;
    for (idx, (btype, payload)) in blocks.into_iter().enumerate() {
        let flag = if idx == last_idx { 0x80 } else { 0x00 };
        let len = payload.len() as u32;
        out.extend_from_slice(&[
            flag | btype,
            ((len >> 16) & 0xFF) as u8,
            ((len >> 8) & 0xFF) as u8,
            (len & 0xFF) as u8,
        ]);
        out.extend_from_slice(&payload);
    }
    out.extend_from_slice(audio_frames);
    out.extend_from_slice(trailing_bytes);
    out
}

#[tokio::test]
async fn adversarial_rejects_disguised_executable_and_text_as_flac() {
    let (dir, state) = crate::tests::setup().await;
    let complete = dir.path().join("downloads").join("complete");
    fs::create_dir_all(&complete).unwrap();

    let mut padded_pe = b"MZ\x90\x00\x03\x00\x00\x00fake-pe-payload".to_vec();
    padded_pe.resize(256, 0);
    let mut padded_script = b"#!/bin/sh\necho not-audio\n".to_vec();
    padded_script.resize(256, b' ');
    let mut fake_magic = b"fLaCnot-real-streaminfo".to_vec();
    fake_magic.resize(256, 0);

    for (label, payload) in [
        ("pe_header", padded_pe.as_slice()),
        ("plain_text", padded_script.as_slice()),
        ("fake_magic", fake_magic.as_slice()),
    ] {
        let file = complete.join("track.flac");
        fs::write(&file, payload).unwrap();
        let res = quarantine::ingest(&state, &complete, "track.flac", payload.len() as u64).await;
        assert!(res.is_err(), "{label} must be rejected by quarantine");
        assert!(
            !file.exists(),
            "{label} must be removed from /downloads/complete"
        );
    }
    assert_eq!(fs::read_dir(&state.music).unwrap().count(), 0);
}

#[tokio::test]
async fn adversarial_rejects_symlink_and_hardlink_in_downloads() {
    let (dir, state) = crate::tests::setup().await;
    let complete = dir.path().join("downloads").join("complete");
    let secret_dir = dir.path().join("outside_secret");
    fs::create_dir_all(&complete).unwrap();
    fs::create_dir_all(&secret_dir).unwrap();
    let secret_file = secret_dir.join("track.flac");
    fs::write(&secret_file, VALID_FLAC).unwrap();

    // 1. Symlink / junction pointing outside /downloads
    let link = complete.join("escape_link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret_dir, &link).unwrap();
    #[cfg(windows)]
    {
        let out = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&link)
            .arg(&secret_dir)
            .output()
            .unwrap();
        assert!(out.status.success());
    }

    assert!(quarantine::ensure_absent(&complete, "other.flac").is_err());
    assert!(
        quarantine::ingest(&state, &complete, "track.flac", VALID_FLAC.len() as u64)
            .await
            .is_err()
    );
    assert!(
        secret_file.is_file(),
        "external file outside quarantine must remain untouched"
    );
    assert!(
        !link.exists(),
        "detected link in quarantine must be removed"
    );

    // 2. Hardlink inside /downloads pointing to an external file
    let hardlink = complete.join("hardlinked.flac");
    fs::hard_link(&secret_file, &hardlink).unwrap();
    assert!(
        quarantine::ingest(
            &state,
            &complete,
            "hardlinked.flac",
            VALID_FLAC.len() as u64
        )
        .await
        .is_err()
    );
    assert!(secret_file.is_file());
    assert_eq!(fs::read_dir(&state.music).unwrap().count(), 0);
}

#[tokio::test]
async fn adversarial_sanitizes_traversal_windows_reserved_and_strips_metadata() {
    let (dir, state) = crate::tests::setup().await;
    let complete = dir.path().join("downloads").join("complete");
    fs::create_dir_all(&complete).unwrap();

    let crafted = build_crafted_flac(
        &[
            ("ARTIST", "../../pwned"),
            ("ALBUM", "..\\..\\NUL"),
            ("TITLE", "CON"),
            ("TRACKNUMBER", "1"),
            ("COMMENT", "UNTRUSTED_CUSTOM_PAYLOAD"),
        ],
        Some(b"APP1EXFIL_BLOCK_PAYLOAD"),
        None,
        &[],
    );
    let src = complete.join("evil_tags.flac");
    fs::write(&src, &crafted).unwrap();

    let track_id = quarantine::ingest(&state, &complete, "evil_tags.flac", crafted.len() as u64)
        .await
        .expect("valid FLAC with hostile tags must be safely sanitized");

    let stored_path: String = sqlx::query_scalar("SELECT file_path FROM tracks WHERE id=?")
        .bind(track_id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    let canonical = PathBuf::from(&stored_path).canonicalize().unwrap();

    assert!(canonical.starts_with(&state.music));
    assert!(!dir.path().join("pwned").exists());
    let file_name = canonical.file_name().unwrap().to_str().unwrap();
    assert!(!file_name.eq_ignore_ascii_case("CON.flac"));

    // Verify APPLICATION block and non-whitelisted COMMENT were completely stripped from disk
    let published = fs::read(&canonical).unwrap();
    assert!(
        !published
            .windows(b"EXFIL_BLOCK_PAYLOAD".len())
            .any(|w| w == b"EXFIL_BLOCK_PAYLOAD"),
        "APPLICATION block payload must be stripped"
    );
    assert!(
        !published
            .windows(b"UNTRUSTED_CUSTOM_PAYLOAD".len())
            .any(|w| w == b"UNTRUSTED_CUSTOM_PAYLOAD"),
        "non-whitelisted Vorbis comment must be stripped"
    );
}

#[tokio::test]
async fn adversarial_rejects_polyglot_trailing_payload_appended_to_flac() {
    let (dir, state) = crate::tests::setup().await;
    let complete = dir.path().join("downloads").join("complete");
    fs::create_dir_all(&complete).unwrap();

    let polyglot = build_crafted_flac(
        &[("ARTIST", "Band"), ("ALBUM", "Alb"), ("TITLE", "Poly")],
        None,
        None,
        b"PK\x03\x04trailing-zip-polyglot-payload-not-flac-frames",
    );
    let src = complete.join("polyglot.flac");
    fs::write(&src, &polyglot).unwrap();

    let res = quarantine::ingest(&state, &complete, "polyglot.flac", polyglot.len() as u64).await;
    assert!(
        res.is_err(),
        "FLAC with trailing polyglot bytes must fail verification"
    );
    assert!(!src.exists());
    assert_eq!(fs::read_dir(&state.music).unwrap().count(), 0);
}

#[test]
fn adversarial_ffmpeg_blocks_leading_dash_argument_injection() {
    let malicious_path = "-y -f lavfi -i testsrc /tmp/pwned.ogg";
    let limiter = transcode::new_transcode_limiter();

    // spawn_opus_stream must reject leading '-' or non-absolute paths immediately
    assert!(
        transcode::spawn_opus_stream(
            Path::new("ffmpeg"),
            Path::new("/music"),
            Path::new(malicious_path),
            0.0,
            120.0,
            &limiter,
        )
        .is_err()
    );

    // Even at the command builder layer, `-i` must be prefixed with `file:` and never run via a shell
    let cmd = transcode::build_ffmpeg_command(Path::new("ffmpeg"), malicious_path, "0.000");
    let std_cmd = cmd.as_std();
    assert_ne!(std_cmd.get_program(), "sh");
    assert_ne!(std_cmd.get_program(), "cmd");
    assert_ne!(std_cmd.get_program(), "cmd.exe");

    let args: Vec<&str> = std_cmd.get_args().map(|a| a.to_str().unwrap()).collect();
    assert!(args.contains(&"-nostdin"));
    assert!(args.contains(&"-protocol_whitelist"));
    assert!(args.contains(&"file"));
    assert!(args.contains(&"-map"));
    assert!(args.contains(&"0:a:0"));
    assert!(args.contains(&"-map_metadata"));
    assert!(args.contains(&"-1"));

    let i_pos = args.iter().position(|&a| a == "-i").unwrap();
    let input_arg = args[i_pos + 1];
    assert!(
        input_arg.starts_with("file:") && !input_arg.starts_with('-'),
        "input after -i cannot be interpreted as a flag: {input_arg}"
    );
}

#[tokio::test]
async fn adversarial_blocks_malformed_and_oversized_picture_block() {
    let (dir, state) = crate::tests::setup().await;
    let complete = dir.path().join("downloads").join("complete");
    fs::create_dir_all(&complete).unwrap();

    // Synthetic 33-byte PNG header declaring 65535x65535 pixels (~16 GiB uncompressed)
    let huge_png = vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0xFF, 0xFF, 8, 6, 0, 0, 0, 0, 0, 0, 0,
    ];
    assert!(
        scan::stage_cover(&huge_png, &state.covers).is_err(),
        "65535x65535 PNG bomb must be rejected before pixel allocation"
    );

    let crafted = build_crafted_flac(
        &[("ARTIST", "Band"), ("ALBUM", "Alb"), ("TITLE", "Bomb")],
        None,
        Some(&huge_png),
        &[],
    );
    let src = complete.join("bomb.flac");
    fs::write(&src, &crafted).unwrap();
    assert!(
        quarantine::ingest(&state, &complete, "bomb.flac", crafted.len() as u64)
            .await
            .is_err()
    );
    assert!(!src.exists());
    assert_eq!(fs::read_dir(&state.covers).unwrap().count(), 0);
}

#[tokio::test]
async fn adversarial_xss_tag_is_stored_safely_and_api_hardened() {
    let (dir, state) = crate::tests::setup().await;
    let complete = dir.path().join("downloads").join("complete");
    fs::create_dir_all(&complete).unwrap();

    let xss_payload = "<img src=x onerror=alert(1)>";
    let crafted = build_crafted_flac(
        &[
            ("ARTIST", "Safe Artist"),
            ("ALBUM", "Safe Album"),
            ("TITLE", xss_payload),
        ],
        None,
        None,
        &[],
    );
    let src = complete.join("xss.flac");
    fs::write(&src, &crafted).unwrap();

    let id = quarantine::ingest(&state, &complete, "xss.flac", crafted.len() as u64)
        .await
        .unwrap();
    assert!(id > 0);

    let stored_path: String = sqlx::query_scalar("SELECT file_path FROM tracks WHERE id=?")
        .bind(id)
        .fetch_one(&state.db)
        .await
        .unwrap();
    let basename = Path::new(&stored_path)
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    assert!(!basename.contains('<') && !basename.contains('>'));

    let app = api::router(state.clone());

    // 1. Cross-origin or headerless POST /api/library/scan must be rejected (CSRF protection)
    let csrf_scan = app
        .clone()
        .oneshot(
            Request::post("/api/library/scan")
                .header("origin", "https://evil.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(csrf_scan.status(), StatusCode::FORBIDDEN);

    // 2. /api/tracks returns strict application/json (never HTML) with intact escaped string
    let response = app
        .oneshot(Request::get("/api/tracks").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "application/json");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let tracks: Vec<shared::Track> = serde_json::from_slice(&body).unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].title, xss_payload);
}
