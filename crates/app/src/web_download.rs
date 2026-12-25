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

/// Browser: hand the sliced package to the page's cloud-print panel (`window.slicenvPrint`,
/// index.html), which talks to the gateway (`/api/cloud/*`). Returns false if there is no panel.
#[cfg(target_arch = "wasm32")]
pub fn open_cloud_print(path: &Path, plate: u32, name: &str) -> bool {
    use std::io::Read as _;
    let Some(bytes) = paths::vfs::get(path) else { return false };
    // Filaments of this plate from slice_info.config: [{id, type, color}]
    let mut filaments = Vec::new();
    if let Ok(mut zip) = zip::ZipArchive::new(std::io::Cursor::new(&bytes))
        && let Ok(mut f) = zip.by_name("Metadata/slice_info.config")
    {
        let mut xml = String::new();
        let _ = f.read_to_string(&mut xml);
        for tag in xml.split("<filament ").skip(1) {
            let tag = tag.split('>').next().unwrap_or("");
            let attr = |k: &str| tag.split(&format!("{k}=\"")).nth(1).and_then(|r| r.split('"').next()).unwrap_or("").to_owned();
            filaments.push(serde_json::json!({"id": attr("id"), "type": attr("type"), "color": attr("color")}));
        }
    }
    let Some(window) = web_sys::window() else { return false };
    let Ok(f) = js_sys::Reflect::get(&window, &"slicenvPrint".into()) else { return false };
    let Ok(f) = f.dyn_into::<js_sys::Function>() else { return false };
    let args = js_sys::Array::of4(
        &js_sys::Uint8Array::from(bytes.as_slice()),
        &plate.into(),
        &name.into(),
        &serde_json::to_string(&filaments).unwrap_or_default().into(),
    );
    f.apply(&wasm_bindgen::JsValue::NULL, &args).is_ok()
}

/// Shown instead of "Bambu Cloud is not supported on this OS" in the browser build.
pub const WEB_CLOUD_NOTE: &str = "У браузері друк на принтер — після нарізки: натисни «Надіслати на друк» і увійди в Bambu Cloud (код з пошти або токен). Лише Bambu Cloud, без LAN-режиму.";

/// Opens the gateway panel without a job (sign in / see printers).
#[cfg(target_arch = "wasm32")]
pub fn open_cloud_login() {
    if let Some(w) = web_sys::window()
        && let Ok(f) = js_sys::Reflect::get(&w, &"slicenvLogin".into())
        && let Ok(f) = f.dyn_into::<js_sys::Function>()
    {
        let _ = f.call0(&wasm_bindgen::JsValue::NULL);
    }
}
