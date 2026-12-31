mod api;
mod flac_sanitize;
mod quarantine;
mod range;
mod remote;
mod scan;
#[cfg(test)]
mod security_adversarial;
#[cfg(test)]
mod tests;
mod transcode;

use std::{env, net::SocketAddr, path::PathBuf, time::Duration};

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use tracing_subscriber::EnvFilter;

#[derive(Clone)]
struct AppState {
    db: sqlx::SqlitePool,
    music: PathBuf,
    covers: PathBuf,
    slskd_url: String,
    client: reqwest::Client,
    scan_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
}

fn local_dev_allowed(addr: SocketAddr, dev_no_auth: &str) -> bool {
    dev_no_auth == "true" && addr.ip() == std::net::Ipv4Addr::LOCALHOST
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let addr: SocketAddr = env::var("SERVER_ADDR")?.parse()?;
    if !local_dev_allowed(addr, &env::var("DEV_NO_AUTH").unwrap_or_default()) {
        return Err("Phase 1 requires DEV_NO_AUTH=true and SERVER_ADDR=127.0.0.1".into());
    }
    let music = PathBuf::from(env::var("MUSIC_DIR")?);
    let covers = PathBuf::from(env::var("COVERS_DIR")?);
    let database = PathBuf::from(env::var("DATABASE_PATH")?);
    tokio::fs::create_dir_all(&music).await?;
    tokio::fs::create_dir_all(&covers).await?;
    if let Some(parent) = database.parent().filter(|p| !p.as_os_str().is_empty()) {
        tokio::fs::create_dir_all(parent).await?;
    }
    let options = SqliteConnectOptions::new()
        .filename(database)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5));
    let db = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await?;
    sqlx::migrate!("./migrations").run(&db).await?;
    let state = AppState {
        db,
        music: tokio::fs::canonicalize(music).await?,
        covers: tokio::fs::canonicalize(covers).await?,
        slskd_url: env::var("SLSKD_URL")?,
        client: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()?,
        scan_lock: Default::default(),
    };
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(address = %listener.local_addr()?, "server listening");
    let downloads = remote::router(state.clone()).await?;
    axum::serve(listener, api::router(state).merge(downloads)).await?;
    Ok(())
}
