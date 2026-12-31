use super::*;
use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const FLAC: &[u8] = include_bytes!("../../tests/fixtures/tone.flac");

#[test]
fn remote_paths_are_not_local_paths() {
    for bad in [
        "../track.flac",
        "a\\..\\track.flac",
        "c:\\track.flac",
        "song.flac.exe",
        "a.exe",
        "x:track.flac",
    ] {
        assert!(Candidate::new("peer", bad, 1024).is_none());
    }
    assert!(Candidate::new("..", "track.flac", 1024).is_none());
    assert!(Candidate::new("peer", ".hidden.flac", 1024).is_none());
    assert!(Candidate::new("peer", "track.flac", 12).is_none());
    assert!(Candidate::new("peer", "track.flac", u64::MAX).is_none());
    assert!(Gateway::new("https://example.org", "secret".into()).is_none());
}

async fn post_json(app: &Router, path: &str, data: Value) -> Response {
    app.clone()
        .oneshot(
            Request::post(format!("/api/remote/{path}"))
                .header("content-type", "application/json")
                .header("x-libremusic", "desktop")
                .body(Body::from(data.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn search_to_sse_to_library_with_local_gateway() {
    let (dir, app) = crate::tests::setup().await;
    let complete = dir.path().join("complete");
    std::fs::create_dir(&complete).unwrap();
    let target = complete.join("track.flac");
    let mock=Router::new()
        .route("/api/v0/session",post(||async{Json(json!({"token":"local-test"}))}))
        .route("/api/v0/server",get(||async{Json(json!({"isLoggedIn":true}))}))
        .route("/api/v0/searches",post(|Json(body):Json<Value>|async move{
            assert_eq!(body["searchText"],"test tone");
            assert_eq!(body["searchTimeout"],5000);
            Json(json!({"id":body["id"]}))
        }))
        .route("/api/v0/searches/{id}",get(||async{Json(json!({"isComplete":true}))}).delete(||async{StatusCode::NO_CONTENT}))
        .route("/api/v0/searches/{id}/responses",get(||async{Json(json!([{"username":"peer","files":[
            {"filename":"album\\other.flac","size":FLAC.len(),"bitDepth":24},
            {"filename":"album\\locked.flac","size":FLAC.len(),"bitDepth":16,"isLocked":true},
            {"filename":"album\\track.flac","size":FLAC.len(),"bitDepth":16},
            {"filename":"album\\a.exe","size":22},
            {"filename":"..\\track.flac","size":22}
        ]}]))}))
        .route("/api/v0/transfers/downloads/peer",post(move |headers:HeaderMap,Json(body):Json<Value>|async move {
            assert_eq!(headers["authorization"],"Bearer local-test");
            assert_eq!(body,json!([{"filename":"album\\track.flac","size":FLAC.len()}]));
            std::fs::write(target,FLAC).unwrap();
            StatusCode::CREATED
        }).get(||async{Json(json!({"username":"peer","directories":[{"files":[
            {"filename":"album\\track.flac","size":FLAC.len(),"bytesTransferred":FLAC.len(),"state":"Completed, Succeeded"}
        ]}]}))}));
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(socket, mock).await.unwrap() });
    let router = routes(Arc::new(Remote {
        app: app.clone(),
        gateway: Gateway::new(&base, "test".into()),
        complete: Some(complete),
        results: Mutex::new(None),
        sse_slots: Arc::new(Semaphore::new(8)),
        listening: Mutex::new(None),
    }));
    let forbidden = router
        .clone()
        .oneshot(
            Request::get("/api/remote/events")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
    let response = post_json(&router, "search", json!({"q":"test tone"})).await;
    let results: Vec<RemoteFile> =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let id = &results[0].id;
    let listen = format!("/api/remote/listen/{id}");
    let block = || {
        Request::get(&listen)
            .header("x-libremusic", "desktop")
            .header("range", "bytes=0-3")
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        router.clone().oneshot(block()).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let response = post_json(
        &router,
        "download",
        json!({"id":id,"authorized":true,"temporary":true}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let state: String =
                sqlx::query_scalar("SELECT state FROM downloads WHERE id=? AND temporary=1")
                    .bind(id)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            assert_ne!(state, "failed");
            if state == "ready" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let response = router.clone().oneshot(block()).await.unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        &response.into_body().collect().await.unwrap().to_bytes()[..],
        b"fLaC"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM tracks")
            .fetch_one(&app.db)
            .await
            .unwrap(),
        0
    );
    assert_eq!(std::fs::read_dir(&app.music).unwrap().count(), 0);
    assert_eq!(std::fs::read_dir(&app.covers).unwrap().count(), 0);
    let release = Request::delete(&listen)
        .header("x-libremusic", "desktop")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.clone().oneshot(release).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        router.clone().oneshot(block()).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM downloads")
            .fetch_one(&app.db)
            .await
            .unwrap(),
        0
    );
    let response = post_json(&router, "search", json!({"q":"Tést DE  TONE"})).await;
    let files: Vec<RemoteFile> =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].name, "track.flac");
    for body in [
        json!({"id":"unknown","authorized":true}),
        json!({"id":files[0].id,"authorized":false}),
    ] {
        assert_eq!(
            post_json(&router, "download", body).await.status(),
            StatusCode::BAD_REQUEST
        );
    }
    let req = json!({"id":files[0].id,"authorized":true});
    assert_eq!(
        post_json(&router, "download", req.clone()).await.status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post_json(&router, "download", req).await.status(),
        StatusCode::BAD_REQUEST
    );
    let mut events = router
        .oneshot(
            Request::get("/api/remote/events")
                .header("x-libremusic", "desktop")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .into_body();
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let chunk = events.frame().await.unwrap().unwrap().into_data().unwrap();
            let data = std::str::from_utf8(&chunk)
                .unwrap()
                .trim()
                .strip_prefix("data:")
                .unwrap();
            let jobs: Vec<Download> = serde_json::from_str(data).unwrap();
            assert_ne!(jobs[0].state, "failed", "{:?}", jobs[0]);
            if let Some(track_id) = jobs[0].track_id {
                let path: String = sqlx::query_scalar("SELECT file_path FROM tracks WHERE id=?")
                    .bind(track_id)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
                let published = std::fs::read(path).unwrap();
                assert!(published.starts_with(b"fLaC"));
                break;
            }
        }
    })
    .await
    .unwrap();
    task.abort();
}
