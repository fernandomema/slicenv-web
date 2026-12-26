//! Browser build: the library panel shows the CRM's WebDAV library (through `/api/library/*` of the
//! Slicenv server, which holds the WebDAV token). Files live in the in-memory file system under
//! `/crm/<Biblioteca|Pedidos>/...`; a file is downloaded when it is opened and uploaded on save.
use std::path::{Path, PathBuf};

pub const ROOT: &str = "/crm";

/// `/crm/Biblioteca/x.3mf` -> `/Biblioteca/x.3mf` (the server's path), `None` for anything else.
pub fn remote_path(local: &Path) -> Option<String> {
    let rel = local.strip_prefix(ROOT).ok()?;
    Some(format!("/{}", rel.to_str()?))
}

/// File name -> library path of what was opened from the CRM, so "Save" (which writes `/download/<name>`)
/// creates a new version of that model instead of a new one.
static OPENED: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

fn remember_opened(remote: &str) {
    let Some(name) = remote.rsplit('/').next() else { return };
    let mut opened = OPENED.lock().unwrap();
    opened.retain(|(n, _)| n != name);
    opened.push((name.to_owned(), remote.to_owned()));
}

/// Where a saved file goes in the CRM: back to where it came from, or `Biblioteca/_nuevo/` for new files.
pub fn save_destination(target: &Path) -> Option<String> {
    if let Some(p) = remote_path(target) {
        return p.starts_with("/Biblioteca/").then_some(p);
    }
    let name = target.file_name()?.to_str()?;
    if !target.starts_with("/download") {
        return None;
    }
    let opened = OPENED.lock().unwrap().iter().find(|(n, p)| n == name && p.starts_with("/Biblioteca/")).map(|(_, p)| p.clone());
    Some(opened.unwrap_or_else(|| format!("/Biblioteca/_nuevo/{name}")))
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use super::*;
    use crate::library::Entry;
    use wasm_bindgen::JsCast as _;

    async fn fetch(method: &str, query: &str, body: Option<Vec<u8>>) -> Result<Vec<u8>, String> {
        let js = |e: wasm_bindgen::JsValue| format!("{e:?}");
        let init = web_sys::RequestInit::new();
        init.set_method(method);
        let headers = web_sys::Headers::new().map_err(js)?;
        if let Some(token) = paths::env("SLICENV_SLICE_TOKEN").and_then(|t| t.into_string().ok()) {
            headers.set("Authorization", &format!("Bearer {token}")).map_err(js)?;
        }
        if let Some(b) = &body {
            init.set_body(&js_sys::Uint8Array::from(b.as_slice()));
        }
        init.set_headers(&headers);
        let window = web_sys::window().ok_or("no window")?;
        let url = format!("{}/api/library/{query}", crate::web_download::web_base());
        let response: web_sys::Response = wasm_bindgen_futures::JsFuture::from(window.fetch_with_str_and_init(&url, &init))
            .await
            .map_err(|_| "Немає зв’язку із сервером".to_owned())?
            .dyn_into()
            .map_err(js)?;
        let buffer = wasm_bindgen_futures::JsFuture::from(response.array_buffer().map_err(js)?).await.map_err(js)?;
        let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
        if response.ok() {
            return Ok(bytes);
        }
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        Err(json["error"].as_str().map_or_else(|| format!("HTTP {}", response.status()), str::to_owned))
    }

    /// Runs the (non-Send) browser future from a Send one.
    fn run<T: Send + 'static>(f: impl std::future::Future<Output = T> + 'static) -> impl std::future::Future<Output = T> {
        let (tx, rx) = futures::channel::oneshot::channel();
        wasm_bindgen_futures::spawn_local(async move {
            let _ = tx.send(f.await);
        });
        async move { rx.await.expect("task dropped") }
    }

    pub fn enabled() -> impl std::future::Future<Output = bool> {
        run(async { fetch("GET", "status", None).await.ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).is_some_and(|v| v["enabled"] == true) })
    }

    /// Library entries (no thumbnails) for every model file of the CRM.
    pub fn tree() -> impl std::future::Future<Output = Result<Vec<Entry>, String>> {
        run(async {
            let v: serde_json::Value = serde_json::from_slice(&fetch("GET", "tree", None).await?).map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            for f in v["files"].as_array().into_iter().flatten() {
                let (Some(path), size) = (f["path"].as_str(), f["size"].as_u64().unwrap_or(0)) else { continue };
                let local = PathBuf::from(format!("{ROOT}{path}"));
                out.push(Entry::remote(local, size));
            }
            Ok(out)
        })
    }

    /// Downloads `local` (a `/crm/...` path) into the in-memory file system.
    pub fn download(local: PathBuf) -> impl std::future::Future<Output = Result<(), String>> {
        run(async move {
            let remote = remote_path(&local).ok_or("bad path")?;
            let bytes = fetch("GET", &format!("file?path={}", js_sys::encode_uri_component(&remote)), None).await?;
            paths::vfs::put(&local, bytes);
            remember_opened(&remote);
            Ok(())
        })
    }

    /// Uploads the saved file to the CRM library. `Ok(Some(path))` when it went up, `Ok(None)` when not applicable.
    pub fn upload(target: PathBuf) -> impl std::future::Future<Output = Result<Option<String>, String>> {
        run(async move {
            let Some(dest) = save_destination(&target) else { return Ok(None) };
            if !enabled().await {
                return Ok(None);
            }
            let bytes = paths::vfs::get(&target).ok_or("file missing")?;
            fetch("PUT", &format!("file?path={}", js_sys::encode_uri_component(&dest)), Some(bytes)).await?;
            Ok(Some(dest))
        })
    }
}

#[cfg(target_arch = "wasm32")]
pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_local_paths_to_library_paths() {
        assert_eq!(remote_path(Path::new("/crm/Biblioteca/T/a b.3mf")).as_deref(), Some("/Biblioteca/T/a b.3mf"));
        assert_eq!(remote_path(Path::new("/download/a.3mf")), None);
        assert_eq!(save_destination(Path::new("/crm/Biblioteca/T/a.3mf")).as_deref(), Some("/Biblioteca/T/a.3mf"));
        assert_eq!(save_destination(Path::new("/download/n.3mf")).as_deref(), Some("/Biblioteca/_nuevo/n.3mf"));
        // Orders are read from, never written to by Save.
        assert_eq!(save_destination(Path::new("/crm/Pedidos/1/a.3mf")), None);
    }
}
