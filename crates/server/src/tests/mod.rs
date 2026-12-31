mod security_adversarial;

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use tower::ServiceExt;

use crate::{AppState, api};

#[test]
fn no_auth_requires_ipv4_localhost() {
    assert!(crate::local_dev_allowed(
        "127.0.0.1:3000".parse().unwrap(),
        "true"
    ));
    assert!(!crate::local_dev_allowed(
        "0.0.0.0:3000".parse().unwrap(),
        "true"
    ));
    assert!(!crate::local_dev_allowed(
        "127.0.0.1:3000".parse().unwrap(),
        "false"
    ));
    assert!(!crate::local_dev_allowed(
        "127.0.0.2:3000".parse().unwrap(),
        "true"
    ));
}

pub(crate) async fn setup() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("music");
    let covers = dir.path().join("covers");
    std::fs::create_dir_all(&music).unwrap();
    std::fs::create_dir_all(&covers).unwrap();
    let opts = SqliteConnectOptions::new()
        .filename(dir.path().join("test.sqlite"))
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .foreign_keys(true);
    let db = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(opts)
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(&db).await.unwrap();
    let s = AppState {
        db,
        music: music.canonicalize().unwrap(),
        covers: covers.canonicalize().unwrap(),
        slskd_url: "http://127.0.0.1:1".into(),
        client: reqwest::Client::new(),
        scan_lock: Default::default(),
    };
    (dir, s)
}

async fn request(
    s: &AppState,
    method: &str,
    uri: &str,
    range: Option<&str>,
) -> axum::response::Response {
    let mut builder = Request::builder().method(method).uri(uri);
    if method == "POST" {
        builder = builder.header("x-libremusic", "desktop");
    }
    if let Some(r) = range {
        builder = builder.header(header::RANGE, r);
    }
    api::router(s.clone())
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap()
}
async fn json<T: serde::de::DeserializeOwned>(response: axum::response::Response) -> T {
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

#[tokio::test]
async fn scan_catalog_and_range_api() {
    let (_dir, s) = setup().await;
    let file = s.music.join("fixture.flac");
    std::fs::write(&file, include_bytes!("../../tests/fixtures/tone.flac")).unwrap();
    std::fs::write(s.music.join("fake.flac"), b"not a flac").unwrap();
    image::RgbImage::from_pixel(900, 400, image::Rgb([12, 34, 56]))
        .save(s.music.join("cover.png"))
        .unwrap();
    let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&s.db)
        .await
        .unwrap();
    let fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert_eq!(journal.to_lowercase(), "wal");
    assert_eq!(fk, 1);
    for _ in 0..2 {
        let response = request(&s, "POST", "/api/library/scan", None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let scan: shared::ScanResult = json(response).await;
        assert_eq!((scan.indexed, scan.skipped), (1, 1));
    }
    let tracks: Vec<shared::Track> = json(request(&s, "GET", "/api/tracks", None).await).await;
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].title, "Fixture Track");
    assert_eq!(tracks[0].artist, "Fixture Artist");
    let albums: Vec<shared::Album> = json(request(&s, "GET", "/api/albums", None).await).await;
    assert_eq!(albums.len(), 1);
    assert!(albums[0].has_cover);
    let artists: Vec<shared::Artist> = json(request(&s, "GET", "/api/artists", None).await).await;
    assert_eq!(artists.len(), 1);
    let search: Vec<shared::Track> =
        json(request(&s, "GET", "/api/search?q=fixture", None).await).await;
    assert_eq!(search.len(), 1);
    let search: Vec<shared::Track> =
        json(request(&s, "GET", "/api/search?q=missing", None).await).await;
    assert!(search.is_empty());
    let cover = request(&s, "GET", &format!("/api/covers/{}", albums[0].id), None).await;
    assert_eq!(cover.status(), StatusCode::OK);
    let image =
        image::load_from_memory(&cover.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(image.width() <= 800 && image.height() <= 800);
    let uri = format!("/api/stream/{}", tracks[0].id);
    let response = request(&s, "GET", &uri, Some("bytes=0-3")).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "4");
    assert_eq!(response.headers()[header::ACCEPT_RANGES], "bytes");
    assert_eq!(
        response.headers()[header::CONTENT_RANGE],
        format!("bytes 0-3/{}", tracks[0].file_size)
    );
    assert_eq!(
        &response.into_body().collect().await.unwrap().to_bytes()[..],
        b"fLaC"
    );
    let response = request(&s, "HEAD", &uri, Some("bytes=0-3")).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "4");
    assert!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .is_empty()
    );
    let response = request(&s, "GET", &uri, Some("bytes=999999-")).await;
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        response.headers()[header::CONTENT_RANGE],
        format!("bytes */{}", tracks[0].file_size)
    );
    let response = request(&s, "GET", &uri, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .len(),
        tracks[0].file_size as usize
    );
    assert_eq!(
        request(&s, "GET", "/api/stream/999", None).await.status(),
        StatusCode::NOT_FOUND
    );
    let health: shared::Health = json(request(&s, "GET", "/health", None).await).await;
    assert!(health.database);
    assert!(!health.slskd);
}

#[tokio::test]
async fn stream_rejects_paths_outside_library() {
    let (dir, s) = setup().await;
    let outside = dir.path().join("outside.flac");
    std::fs::write(&outside, b"secret").unwrap();
    sqlx::query("INSERT INTO artists(id,name) VALUES(1,'a')")
        .execute(&s.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO albums(id,artist_id,title) VALUES(1,1,'a')")
        .execute(&s.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO tracks(id,album_id,artist_id,title,duration_secs,sample_rate,bit_depth,file_path,file_size) VALUES(1,1,1,'x',1,44100,16,?,6)")
        .bind(outside.to_str().unwrap()).execute(&s.db).await.unwrap();
    assert_eq!(
        request(&s, "GET", "/api/stream/1", None).await.status(),
        StatusCode::NOT_FOUND
    );
}
