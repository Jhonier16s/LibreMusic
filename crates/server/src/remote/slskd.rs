use std::time::Duration;

use reqwest::{Client, RequestBuilder, Url};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Candidate, Failure, Result};

const OFFLINE: Failure = Failure("No se pudo conectar con slskd. Comprueba Docker Desktop.");
const INVALID: Failure = Failure("Respuesta inesperada de slskd.");
const LIMIT: usize = 8 * 1024 * 1024;

pub(super) struct Gateway {
    client: Client,
    base: Url,
    password: String,
}

async fn request(req: RequestBuilder) -> Result<Value> {
    let mut response = req.send().await.map_err(|_| OFFLINE)?;
    if !response.status().is_success() {
        return Err(match response.status().as_u16() {
            401 | 403 => Failure("slskd rechazó la solicitud. Revisa la configuración local."),
            _ => Failure("slskd no pudo completar la operación."),
        });
    }
    let mut data = Vec::new();
    while let Some(bytes) = response.chunk().await.map_err(|_| OFFLINE)? {
        if data.len() + bytes.len() > LIMIT {
            return Err(INVALID);
        }
        data.extend_from_slice(&bytes);
    }
    if data.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&data).map_err(|_| INVALID)
}

impl Gateway {
    pub(super) fn new(base: &str, password: String) -> Option<Self> {
        let mut base = Url::parse(base).ok()?;
        if base.scheme() != "http"
            || !matches!(base.host_str(), Some("127.0.0.1" | "localhost"))
            || !base.username().is_empty()
            || base.password().is_some()
            || password.is_empty()
        {
            return None;
        }
        base.set_query(None);
        base.set_fragment(None);
        base.set_path("/api/v0/");
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(9))
            .build()
            .ok()?;
        Some(Self {
            client,
            base,
            password,
        })
    }

    fn url(&self, path: &str) -> Result<Url> {
        self.base.join(path).map_err(|_| INVALID)
    }

    pub(super) async fn login(&self) -> Result<String> {
        let login = request(
            self.client
                .post(self.url("session")?)
                .json(&json!({"username":"slskd","password":self.password})),
        )
        .await?;
        let token = login["token"].as_str().ok_or(INVALID)?;
        let state = request(self.client.get(self.url("server")?).bearer_auth(token)).await?;
        if state["isLoggedIn"] != true {
            return Err(Failure(
                "slskd no ha iniciado sesión en Soulseek. Revisa tus credenciales locales.",
            ));
        }
        Ok(token.to_owned())
    }

    pub(super) async fn search(&self, text: &str) -> Result<Vec<Candidate>> {
        let token = self.login().await?;
        let id = Uuid::new_v4().to_string();
        let url = self.url(&format!("searches/{id}"))?;
        request(self.client.post(self.url("searches")?).bearer_auth(&token)
            .json(&json!({"id":id,"searchText":text,"searchTimeout":5_000,"fileLimit":500,"responseLimit":60}))).await?;
        let result = async {
            // slskd publishes /responses only after finalizing the search.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            loop {
                tokio::time::sleep(Duration::from_millis(850)).await;
                let state = request(self.client.get(url.clone()).bearer_auth(&token)).await?;
                if state["isComplete"] == true
                    || state["state"]
                        .as_str()
                        .is_some_and(|s| s.contains("Completed"))
                {
                    break;
                }
                if tokio::time::Instant::now() >= deadline {
                    return Err(Failure("slskd no terminó la búsqueda a tiempo."));
                }
            }
            let responses = request(
                self.client
                    .get(self.url(&format!("searches/{id}/responses"))?)
                    .bearer_auth(&token),
            )
            .await?;
            let mut files = Vec::new();
            for peer in responses.as_array().ok_or(INVALID)? {
                let (Some(username), Some(items)) =
                    (peer["username"].as_str(), peer["files"].as_array())
                else {
                    continue;
                };
                for file in items {
                    if file["isLocked"] == true {
                        continue;
                    }
                    if let (Some(path), Some(size)) =
                        (file["filename"].as_str(), file["size"].as_u64())
                        && let Some(candidate) = Candidate::new(username, path, size)
                    {
                        files.push((file["bitDepth"] != 16, candidate));
                    }
                }
            }
            files.sort_by_key(|(other, _)| *other);
            Ok(files.into_iter().take(100).map(|(_, file)| file).collect())
        }
        .await;
        let _ = self.client.delete(url).bearer_auth(&token).send().await;
        result
    }

    fn transfers(&self, user: &str) -> Result<Url> {
        let mut url = self.url("transfers/downloads")?;
        url.path_segments_mut().map_err(|_| INVALID)?.push(user);
        Ok(url)
    }

    pub(super) async fn enqueue(&self, token: &str, file: &Candidate) -> Result<()> {
        let response = self
            .client
            .post(self.transfers(&file.item.peer)?)
            .bearer_auth(token)
            .json(&json!([{"filename":file.path,"size":file.item.size}]))
            .send()
            .await
            .map_err(|_| OFFLINE)?;
        if !response.status().is_success() {
            return Err(Failure("slskd rechazó la descarga."));
        }
        Ok(())
    }

    pub(super) async fn progress(&self, token: &str, file: &Candidate) -> Result<Progress> {
        let data = request(
            self.client
                .get(self.transfers(&file.item.peer)?)
                .bearer_auth(token),
        )
        .await?;
        progress(&data, file).ok_or(Failure("No aparece la transferencia en slskd."))
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Progress {
    Pending(u64),
    Complete,
    Failed,
}

// slskd agrupa por usuario y directorio; no confundir nombres base repetidos.
fn progress(value: &Value, file: &Candidate) -> Option<Progress> {
    if let Some(items) = value.as_array() {
        return items.iter().rev().find_map(|v| progress(v, file));
    }
    if value["username"]
        .as_str()
        .is_some_and(|v| v != file.item.peer)
    {
        return None;
    }
    for field in ["directories", "files", "transfers"] {
        if let Some(children) = value.get(field)
            && let Some(status) = progress(children, file)
        {
            return Some(status);
        }
    }
    if value["filename"].as_str()? != file.path || value["size"].as_u64()? != file.item.size {
        return None;
    }
    let state = value["state"].as_str()?;
    let received = value["bytesTransferred"].as_u64().unwrap_or(0);
    if state.split(',').any(|s| s.trim() == "Succeeded") {
        return Some(if received == file.item.size {
            Progress::Complete
        } else {
            Progress::Failed
        });
    }
    if [
        "Completed",
        "Rejected",
        "Cancelled",
        "TimedOut",
        "Errored",
        "Aborted",
        "Failed",
    ]
    .iter()
    .any(|s| state.contains(s))
    {
        return Some(Progress::Failed);
    }
    Some(Progress::Pending(received.min(file.item.size)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grouped_transfers_require_exact_identity_and_success() {
        let file = Candidate::new("art", "A\\tone.flac", 1024).unwrap();
        let response = |name: &str, state: &str, n: u64| {
            json!({"username":"art","directories":[{"files":[
                {"filename":name,"state":state,"size":1024,"bytesTransferred":n}
            ]}]})
        };
        assert_eq!(
            progress(
                &response("B\\tone.flac", "Completed, Succeeded", 1024),
                &file
            ),
            None
        );
        assert_eq!(
            progress(&response(&file.path, "InProgress", 512), &file),
            Some(Progress::Pending(512))
        );
        assert_eq!(
            progress(&response(&file.path, "Completed, Errored", 1024), &file),
            Some(Progress::Failed)
        );
        assert_eq!(
            progress(&response(&file.path, "Completed, Succeeded", 1024), &file),
            Some(Progress::Complete)
        );
    }
}
