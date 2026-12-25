//! Browser build: "Save as" has no file system dialog. Saves go to `/download/<name>` in the
//! in-memory file system and `offer` then hands the bytes to the browser as a download.
use std::path::{Path, PathBuf};
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::JsCast as _;

/// Where the user wants to save. Native: the system dialog. Browser: a fixed virtual path.
pub fn prompt_new_path(
    cx: &mut gpui::App,
    dir: &Path,
    name: &str,
) -> impl std::future::Future<Output = Option<PathBuf>> + use<> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let rx = cx.prompt_for_new_path(dir, Some(name));
        async move { rx.await.ok().and_then(|r| r.ok()).flatten() }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (cx, dir);
        let path = PathBuf::from("/download").join(name);
        async move { Some(path) }
    }
}

/// After a successful save: browser downloads the file. Native: nothing.
pub fn offer(path: &Path) {
    #[cfg(target_arch = "wasm32")]
    if path.starts_with("/download") {
        if let Err(e) = download(path) {
            web_sys::console::error_1(&format!("download failed: {e:?}").into());
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = path;
}

#[cfg(target_arch = "wasm32")]
fn download(path: &Path) -> Result<(), wasm_bindgen::JsValue> {
    use wasm_bindgen::JsCast as _;
    let bytes = paths::vfs::get(path).ok_or("file missing")?;
    let array = js_sys::Uint8Array::from(bytes.as_slice());
    let parts = js_sys::Array::of1(&array);
    let blob = web_sys::Blob::new_with_u8_array_sequence(&parts)?;
    let url = web_sys::Url::create_object_url_with_blob(&blob)?;
    let document = web_sys::window().and_then(|w| w.document()).ok_or("no document")?;
    let a: web_sys::HtmlAnchorElement = document.create_element("a")?.dyn_into()?;
    a.set_href(&url);
    a.set_download(&path.file_name().unwrap_or_default().to_string_lossy());
    a.click();
    web_sys::Url::revoke_object_url(&url)
}

/// Shown instead of "Bambu Cloud is not supported on this OS" in the browser build.
pub const WEB_CLOUD_NOTE: &str = "У браузері друк на принтер — після нарізки: натисни «Надіслати на друк» і увійди в Bambu Cloud (код з пошти або токен). Лише Bambu Cloud, без LAN-режиму.";

/// Path prefix the page is served under (`/slicer` for `https://host/slicer/`, empty at the root), so
/// every request of the app (`/api/...`, `/profiles.tar.gz`, `/assets/...`) follows a reverse proxy prefix.
#[cfg(target_arch = "wasm32")]
pub fn web_base() -> String {
    let path = web_sys::window().and_then(|w| w.location().pathname().ok()).unwrap_or_default();
    let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
    dir.trim_end_matches('/').to_owned()
}
