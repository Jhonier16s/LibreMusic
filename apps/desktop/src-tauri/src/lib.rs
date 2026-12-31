mod commands;

use std::{net::SocketAddr, time::Duration};

struct App {
    base: String,
    client: reqwest::Client,
    commands: std::sync::mpsc::Sender<commands::player::Request>,
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    // Do not export slskd/Soulseek credentials into the WebView process.
    let addr: SocketAddr = match std::env::var("SERVER_ADDR") {
        Ok(addr) => addr,
        Err(_) => {
            dotenvy::dotenv_iter()?
                .flatten()
                .find(|(key, _)| key == "SERVER_ADDR")
                .ok_or("Falta SERVER_ADDR en .env")?
                .1
        }
    }
    .parse()?;
    if addr.ip() != std::net::Ipv4Addr::LOCALHOST {
        return Err("Se requiere un servidor local".into());
    }
    let base = format!("http://{addr}/api");
    let commands = commands::player::start(base.clone())?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?;
    tauri::Builder::default()
        .manage(App {
            base,
            client,
            commands,
        })
        .invoke_handler(tauri::generate_handler![
            commands::player::player,
            commands::library::library,
            commands::library::cover,
            commands::remote::remote_search,
            commands::remote::remote_download,
            commands::remote::release_listen,
            commands::remote::remote_events
        ])
        .run(tauri::generate_context!())?;
    Ok(())
}
