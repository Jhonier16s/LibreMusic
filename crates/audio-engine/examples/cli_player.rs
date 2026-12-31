use std::{
    env,
    error::Error,
    io::{self, BufRead},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::Duration,
};

use audio_engine::{AudioEngine, PlaybackState};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let url = match (args.next(), args.next()) {
        (Some(url), None) => url,
        _ => return Err("Uso: cli_player <URL HTTP completa>".into()),
    };
    let mut player = AudioEngine::new()?;
    player.play(&url)?;
    println!("Comandos: play, pause, resume, stop, seek <segundos>, volume <0..1>, status, quit");

    let (input, commands) = mpsc::channel();
    thread::Builder::new()
        .name("cli-input".into())
        .spawn(move || {
            for line in io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if input.send(line).is_err() {
                    break;
                }
            }
        })?;

    loop {
        let status = player.status();
        if let Some(error) = status.error {
            return Err(error.into());
        }
        if status.state == PlaybackState::Finished {
            println!(
                "Reproducción terminada ({:.2} s).",
                status.position.as_secs_f64()
            );
            return Ok(());
        }

        match commands.recv_timeout(Duration::from_millis(100)) {
            Ok(line) if line.trim() == "quit" => return Ok(()),
            Ok(line) => {
                if let Err(error) = command(&mut player, &url, &line) {
                    eprintln!("{error}");
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) if status.state == PlaybackState::Stopped => {
                return Ok(());
            }
            Err(RecvTimeoutError::Disconnected) => {
                // Permite reproducir hasta el final con stdin redirigido o cerrado.
                player.resume();
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

fn command(player: &mut AudioEngine, url: &str, line: &str) -> Result<(), Box<dyn Error>> {
    let mut args = line.split_whitespace();
    match (args.next(), args.next(), args.next()) {
        (Some("play"), None, None) => player.play(url)?,
        (Some("pause"), None, None) => player.pause(),
        (Some("resume"), None, None) => player.resume(),
        (Some("stop"), None, None) => player.stop(),
        (Some("seek"), Some(seconds), None) => {
            player.seek(Duration::try_from_secs_f64(seconds.parse()?)?)?;
        }
        (Some("volume"), Some(volume), None) => player.set_volume(volume.parse()?)?,
        (Some("status"), None, None) => {
            let status = player.status();
            let duration = status.duration.map_or_else(
                || "?".into(),
                |duration| format!("{:.2}", duration.as_secs_f64()),
            );
            println!(
                "{:?} | {:.2} / {duration} s | volumen {:.0}%",
                status.state,
                status.position.as_secs_f64(),
                status.volume * 100.0,
            );
        }
        (None, _, _) => {}
        _ => return Err("Comando inválido".into()),
    }
    Ok(())
}
