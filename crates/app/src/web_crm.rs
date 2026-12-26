//! Browser build: a project opened from the CRM (`?open=/api/dl/<job>/<token>/<name>.3mf`) remembers
//! that origin; after a good slice the engine's grams per filament go to the CRM (through our server,
//! which holds the secret) so the spool stock is discounted with what is really printed.
use std::{path::{Path, PathBuf}, sync::Mutex};

static ORIGIN: Mutex<Option<(String, String, PathBuf)>> = Mutex::new(None);

/// `…/api/dl/<job>/<token>/<name>` -> `(job, token)`.
pub fn parse_dl_url(url: &str) -> Option<(String, String)> {
    let rest = url.split('?').next()?.split("/api/dl/").nth(1)?;
    let mut it = rest.split('/');
    let (job, token) = (it.next()?, it.next()?);
    it.next()?;
    (!job.is_empty() && !token.is_empty()).then(|| (job.to_owned(), token.to_owned()))
}

/// Called when the project is opened from the URL; `path` is where it was placed in the file system.
pub fn remember(url: &str, path: &Path) {
    *ORIGIN.lock().unwrap() = parse_dl_url(url).map(|(j, t)| (j, t, path.to_owned()));
}

/// The origin, only while the open project is still that file (saving elsewhere drops it).
pub fn origin_of(project: Option<&Path>) -> Option<(String, String)> {
    let guard = ORIGIN.lock().unwrap();
    let (job, token, path) = guard.as_ref()?;
    (project == Some(path.as_path())).then(|| (job.clone(), token.clone()))
}

#[cfg(target_arch = "wasm32")]
pub fn report(job: String, token: String, gcode_3mf: PathBuf, plate: u32) -> impl std::future::Future<Output = Result<Option<(f64, usize)>, String>> {
    use wasm_bindgen::JsCast as _;
    let (tx, rx) = futures::channel::oneshot::channel();
    wasm_bindgen_futures::spawn_local(async move {
        let run = async {
            let js = |e: wasm_bindgen::JsValue| format!("{e:?}");
            let grams = slicer::plate_filament_grams(&gcode_3mf, plate).map_err(|e| e.to_string())?;
            if grams.is_empty() {
                return Ok(None);
            }
            let body = serde_json::json!({"job": job, "token": token, "grams": grams}).to_string();
            let init = web_sys::RequestInit::new();
            init.set_method("POST");
            let headers = web_sys::Headers::new().map_err(js)?;
            if let Some(t) = paths::env("SLICENV_SLICE_TOKEN").and_then(|t| t.into_string().ok()) {
                headers.set("Authorization", &format!("Bearer {t}")).map_err(js)?;
            }
            headers.set("Content-Type", "application/json").map_err(js)?;
            init.set_headers(&headers);
            init.set_body(&js_sys::Uint8Array::from(body.as_bytes()));
            let window = web_sys::window().ok_or("no window")?;
            let url = format!("{}/api/crm/job-result", crate::web_download::web_base());
            let response: web_sys::Response = wasm_bindgen_futures::JsFuture::from(window.fetch_with_str_and_init(&url, &init))
                .await
                .map_err(|_| "Немає зв’язку із сервером".to_owned())?
                .dyn_into()
                .map_err(js)?;
            if response.ok() {
                return Ok(Some((grams.iter().sum::<f64>(), grams.len())));
            }
            let text = wasm_bindgen_futures::JsFuture::from(response.text().map_err(js)?).await.map_err(js)?;
            let json: serde_json::Value = serde_json::from_str(&text.as_string().unwrap_or_default()).unwrap_or_default();
            Err(json["error"].as_str().map_or_else(|| format!("HTTP {}", response.status()), str::to_owned))
        };
        let _ = tx.send(run.await);
    });
    async move { rx.await.unwrap_or_else(|_| Err("cancelled".into())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_job_and_token_from_the_download_url() {
        assert_eq!(parse_dl_url("/api/dl/5c89/533e/a%20b.3mf").unwrap(), ("5c89".into(), "533e".into()));
        assert_eq!(parse_dl_url("/slicer/api/dl/j/t/x.3mf?v=1").unwrap().1, "t");
        assert!(parse_dl_url("/p.3mf").is_none() && parse_dl_url("/api/dl/j/t").is_none());
    }

    #[test]
    fn origin_is_lost_when_the_project_path_changes() {
        remember("/api/dl/j/t/a.3mf", Path::new("/upload/a.3mf"));
        assert!(origin_of(Some(Path::new("/upload/a.3mf"))).is_some());
        assert!(origin_of(Some(Path::new("/download/a.3mf"))).is_none() && origin_of(None).is_none());
    }
}
