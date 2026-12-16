//! Requests to the server.

use gloo_net::http::{Request, RequestBuilder, Response};
use modremote_core::{ApiError, InstallResult, MAX_UPLOAD_BYTES};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// A request that failed: the server's error, or the network's (status 0).
#[derive(Clone, Debug)]
pub struct Failure {
    pub status: u16,
    pub message: String,
    pub conflicts: Vec<String>,
}

impl Failure {
    fn network(e: impl std::fmt::Display) -> Failure {
        Failure {
            status: 0,
            message: format!("Couldn't reach the server: {e}"),
            conflicts: Vec::new(),
        }
    }

    /// The server answered with success, but its body couldn't be read.
    fn bad_answer(status: u16, e: impl std::fmt::Display) -> Failure {
        Failure {
            status,
            message: format!(
                "The server's answer couldn't be read ({e}). Reload the page in case the server was updated."
            ),
            conflicts: Vec::new(),
        }
    }
}

async fn check(resp: Result<Response, gloo_net::Error>) -> Result<Response, Failure> {
    let resp = resp.map_err(Failure::network)?;
    if resp.ok() {
        return Ok(resp);
    }
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    Err(match serde_json::from_str::<ApiError>(&text) {
        Ok(e) => Failure {
            status,
            message: capitalize(&e.error),
            conflicts: e.conflicts,
        },
        Err(_) if status == 413 => too_big(),
        Err(_) => Failure {
            status,
            message: format!("The server answered {status} {}", resp.status_text()),
            conflicts: Vec::new(),
        },
    })
}

fn too_big() -> Failure {
    Failure {
        status: 413,
        message: format!(
            "The zip is too big. The server takes zips of up to {} MiB.",
            MAX_UPLOAD_BYTES >> 20
        ),
        conflicts: Vec::new(),
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub async fn get_json<T: DeserializeOwned>(url: &str) -> Result<T, Failure> {
    let resp = check(Request::get(url).send().await).await?;
    resp.json()
        .await
        .map_err(|e| Failure::bad_answer(resp.status(), e))
}

pub async fn post_json(url: &str, body: &impl Serialize) -> Result<(), Failure> {
    let req = Request::post(url).json(body).map_err(Failure::network)?;
    check(req.send().await).await.map(drop)
}

pub async fn post_empty(url: &str) -> Result<(), Failure> {
    check(Request::post(url).send().await).await.map(drop)
}

pub async fn delete(url: &str) -> Result<(), Failure> {
    check(Request::delete(url).send().await).await.map(drop)
}

/// Uploads a mod zip. If it has mods that are already installed, asks
/// whether to replace them and uploads it again if so.
pub async fn upload(file: web_sys::File) -> Result<Option<String>, Failure> {
    // Saves sending a zip the server would refuse anyway.
    if file.size() > MAX_UPLOAD_BYTES as f64 {
        return Err(too_big());
    }
    let send = |replace: bool| {
        let file = file.clone();
        async move {
            let form = web_sys::FormData::new().map_err(js_failure)?;
            form.append_with_blob_and_filename("file", &file, &file.name())
                .map_err(js_failure)?;
            let url = if replace {
                "/api/upload?replace=true"
            } else {
                "/api/upload"
            };
            let req: RequestBuilder = Request::post(url);
            let req = req.body(form).map_err(Failure::network)?;
            let resp = check(req.send().await).await?;
            resp.json::<InstallResult>()
                .await
                .map_err(|e| Failure::bad_answer(resp.status(), e))
        }
    };
    let result = match send(false).await {
        Ok(r) => r,
        Err(f) if f.status == 409 && !f.conflicts.is_empty() => {
            let question = format!(
                "Already installed: {}. Replace with the uploaded version? The old copy is kept in mods-backup.",
                f.conflicts.join(", ")
            );
            if !confirm(&question) {
                return Ok(Some("Nothing was installed.".into()));
            }
            send(true).await?
        }
        Err(f) => return Err(f),
    };
    let mut note = format!("Installed {}.", result.installed.join(", "));
    if !result.replaced.is_empty() {
        note.push_str(&format!(" Replaced {}.", result.replaced.join(", ")));
    }
    Ok(Some(note))
}

fn js_failure(e: wasm_bindgen::JsValue) -> Failure {
    Failure {
        status: 0,
        message: format!("The browser refused: {e:?}"),
        conflicts: Vec::new(),
    }
}

pub fn confirm(question: &str) -> bool {
    web_sys::window()
        .and_then(|w| w.confirm_with_message(question).ok())
        .unwrap_or(false)
}

/// Escapes a mod's folder name for a URL path segment.
pub fn encode(segment: &str) -> String {
    let mut out = String::new();
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_segments() {
        assert_eq!(encode("better_bags-2"), "better_bags-2");
        assert_eq!(encode("My Mod/1"), "My%20Mod%2F1");
        assert_eq!(encode("é"), "%C3%A9");
    }

    #[test]
    fn capitalizes() {
        assert_eq!(capitalize("log in first"), "Log in first");
        assert_eq!(capitalize(""), "");
    }
}
