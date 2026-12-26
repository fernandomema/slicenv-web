//! Remote slicing, for the browser build: a browser cannot start OrcaSlicer/Bambu Studio, so the
//! prepared job (3MF + flattened machine/process/filament JSON) is zipped and POSTed to a
//! slicing server (`slicenv-web-server`), which runs the real engine through [`crate::cli`]'s
//! normal pipeline and returns the `.gcode.3mf`.
//!
//! Contract (version 1)
//!   GET  /api/engine  -> `EngineInfo` JSON (kind, version, identity, flags)
//!   GET  /profiles.tar.gz -> engine vendor profiles (`BBL.json`, `BBL/...`)
//!   POST /api/slice   body: zip { job.json: [`JobMeta`], input.3mf, machine.json, process.json,
//!                     filament.json }
//!                     200: zip { result.json: [`ResultMeta`], out.gcode.3mf }
//!                     422: JSON { "error": "...", "log": "..." }
use std::{
    io::{Cursor, Read, Write},
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use paths::PathExt as _;

use crate::{SliceWarning, cli::Prepared};

pub const CONTRACT_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
pub struct JobMeta {
    pub version: u32,
    pub plate: u32,
    pub allow_newer_file: bool,
    pub output_name: String,
    pub printer_model_id: String,
    pub filament_colours: Vec<String>,
    /// Instead of `input.3mf`: where the server fetches the unchanged model from (CRM path). A phone
    /// cannot upload tens of MB before the proxy gives up (60 s by default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_url: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ResultMeta {
    pub print_time_s: f64,
    pub filament_grams: f64,
    pub layer_height: f64,
    pub elapsed_s: f64,
    pub warnings: Vec<SliceWarning>,
    pub compatibility_note: Option<String>,
}

fn zip_options() -> zip::write::SimpleFileOptions {
    zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)
}

/// Client side: zips the prepared job.
pub(crate) fn pack(prepared: &Prepared) -> Result<Vec<u8>> {
    let input = paths::fs::read(&prepared.request.input).with_context(|| prepared.request.input.display().to_string())?;
    let input_url = source_url(&prepared.request.input, &input);
    let meta = JobMeta {
        input_url: input_url.clone(),
        version: CONTRACT_VERSION,
        plate: prepared.request.plate,
        allow_newer_file: prepared.request.allow_newer_file,
        output_name: prepared.output_name.clone(),
        printer_model_id: prepared.package_meta.printer_model_id.clone(),
        filament_colours: prepared.package_meta.filament_colours.clone(),
    };
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let mut add = |name: &str, bytes: &[u8]| -> Result<()> {
        zip.start_file(name, zip_options())?;
        zip.write_all(bytes)?;
        Ok(())
    };
    add("job.json", &serde_json::to_vec(&meta)?)?;
    if input_url.is_none() {
        add("input.3mf", &input)?;
    }
    for name in ["machine.json", "process.json", "filament.json"] {
        add(name, &paths::fs::read(prepared.work.join(name))?)?;
    }
    Ok(zip.finish()?.into_inner())
}

fn source_marker(path: &Path) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".url");
    name.into()
}

fn fingerprint(bytes: &[u8]) -> String {
    use std::hash::{DefaultHasher, Hasher as _};
    let mut h = DefaultHasher::new();
    h.write(bytes);
    format!("{}:{:x}", bytes.len(), h.finish())
}

/// Remembers that `path`, holding `bytes`, was downloaded from `url`.
pub fn remember_source(path: &Path, url: &str, bytes: &[u8]) -> std::io::Result<()> {
    paths::fs::write(source_marker(path), format!("{} {url}", fingerprint(bytes)))
}

/// The URL `path` came from, only while it still holds the downloaded bytes (not saved over).
fn source_url(path: &Path, bytes: &[u8]) -> Option<String> {
    let marker = String::from_utf8(paths::fs::read(source_marker(path)).ok()?).ok()?;
    let (print, url) = marker.split_once(' ')?;
    (print == fingerprint(bytes)).then(|| url.to_owned())
}

#[cfg(test)]
mod source_tests {
    use super::*;

    #[test]
    fn url_only_while_the_file_is_unchanged() {
        let path = std::env::temp_dir().join(format!("slicenv-src-{}.3mf", std::process::id()));
        remember_source(&path, "/api/open/a b", b"model").unwrap();
        assert_eq!(source_url(&path, b"model").as_deref(), Some("/api/open/a b"));
        assert_eq!(source_url(&path, b"edited"), None);
        let _ = std::fs::remove_file(source_marker(&path));
    }
}

fn read_entry(zip: &mut zip::ZipArchive<Cursor<&[u8]>>, name: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    zip.by_name(name).with_context(|| format!("zip: no {name}"))?.read_to_end(&mut out)?;
    Ok(out)
}

/// Server side: runs a packed job with a local engine and returns the packed result.
/// `scratch` is a writable directory for this job.
pub fn serve_job(
    engine: &crate::Engine,
    body: &[u8],
    scratch: &Path,
    cancellation: &crate::SliceCancellation,
) -> Result<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(Cursor::new(body)).context("body is not a zip")?;
    let meta: JobMeta = serde_json::from_slice(&read_entry(&mut zip, "job.json")?)?;
    if meta.version != CONTRACT_VERSION {
        bail!("contract version {} (server speaks {CONTRACT_VERSION})", meta.version);
    }
    paths::fs::create_dir_all(scratch)?;
    let mut project_settings = Map::new();
    for name in ["machine.json", "process.json", "filament.json"] {
        let bytes = read_entry(&mut zip, name)?;
        if let Value::Object(map) = serde_json::from_slice(&bytes)? {
            project_settings.extend(map);
        }
        paths::fs::write(scratch.join(name), bytes)?;
    }
    let input = scratch.join("input.3mf");
    paths::fs::write(&input, read_entry(&mut zip, "input.3mf")?)?;
    let log_path = scratch.join("slicer.log");
    let prepared = Prepared {
        request: crate::SliceRequest {
            input,
            plate: meta.plate,
            allow_newer_file: meta.allow_newer_file,
            selection: crate::Selection {
                machine: String::new(),
                process: String::new(),
                filament: String::new(),
                bed_type: String::new(),
            },
            overrides: Default::default(),
        },
        work: scratch.to_path_buf(),
        output_name: meta.output_name.clone(),
        log_path,
        project_settings,
        package_meta: crate::safe_mode::PackageMeta {
            printer_model_id: meta.printer_model_id,
            filament_colours: meta.filament_colours,
        },
        started: web_time::Instant::now(),
    };
    let info = engine.probe_cancellable(cancellation)?;
    let output = crate::cli::execute(engine, &info, &prepared, cancellation)?;
    let result = ResultMeta {
        print_time_s: output.print_time.as_secs_f64(),
        filament_grams: output.filament_grams,
        layer_height: output.layer_height,
        elapsed_s: output.elapsed.as_secs_f64(),
        warnings: output.warnings,
        compatibility_note: output.compatibility_note.map(str::to_owned),
    };
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    out.start_file("result.json", zip_options())?;
    out.write_all(&serde_json::to_vec(&result)?)?;
    out.start_file("out.gcode.3mf", zip_options())?;
    out.write_all(&paths::fs::read(&output.gcode_3mf)?)?;
    // The preview reads `plate_N.gcode` next to the 3MF; the engine leaves it in the work dir.
    let gcode = output.gcode_3mf.with_file_name(format!("plate_{}.gcode", meta.plate));
    if gcode.vis_file() {
        out.start_file("plate.gcode", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated))?;
        out.write_all(&paths::fs::read(gcode)?)?;
    }
    Ok(out.finish()?.into_inner())
}

/// Browser client: the job is packed synchronously (`run_remote` returns it as an error value),
/// then sent with `fetch` by [`finish`], so the UI thread is never blocked while the server slices.
#[cfg(target_arch = "wasm32")]
#[derive(Debug)]
pub struct RemotePending {
    body: Vec<u8>,
    gcode_3mf: std::path::PathBuf,
    plate: u32,
}

#[cfg(target_arch = "wasm32")]
impl std::fmt::Display for RemotePending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "remote slice not finished (use slice_with_engine_async)")
    }
}
#[cfg(target_arch = "wasm32")]
impl std::error::Error for RemotePending {}

#[cfg(target_arch = "wasm32")]
pub(crate) fn run_remote(
    prepared: &Prepared,
    _info: &crate::EngineInfo,
    cancellation: &crate::SliceCancellation,
) -> Result<crate::SliceOutput> {
    cancellation.check()?;
    Err(RemotePending {
        body: pack(prepared)?,
        gcode_3mf: prepared.work.join(&prepared.output_name),
        plate: prepared.request.plate,
    }
    .into())
}

#[cfg(target_arch = "wasm32")]
pub async fn finish(pending: RemotePending, cancellation: &crate::SliceCancellation) -> Result<crate::SliceOutput> {
    let var = |k: &str| paths::var_os(k).map(|v| v.to_string_lossy().into_owned());
    let base = var("SLICENV_SLICE_SERVER").unwrap_or_default();
    let token = var("SLICENV_SLICE_TOKEN");
    let (tx, rx) = futures::channel::oneshot::channel();
    wasm_bindgen_futures::spawn_local(async move {
        let _ = tx.send(fetch_post(&format!("{base}/api/slice"), pending.body, token).await.map_err(|e| format!("{e:?}")));
    });
    let reply = rx.await.map_err(|_| anyhow::anyhow!("slice request dropped"))?.map_err(|e| anyhow::anyhow!(e))?;
    cancellation.check()?;
    let mut zip = zip::ZipArchive::new(Cursor::new(reply.as_slice())).context("server reply is not a zip")?;
    let result: ResultMeta = serde_json::from_slice(&read_entry(&mut zip, "result.json")?)?;
    if let Some(dir) = pending.gcode_3mf.parent() {
        paths::fs::create_dir_all(dir)?;
    }
    paths::fs::write(&pending.gcode_3mf, read_entry(&mut zip, "out.gcode.3mf")?)?;
    if let Ok(gcode) = read_entry(&mut zip, "plate.gcode") {
        paths::fs::write(pending.gcode_3mf.with_file_name(format!("plate_{}.gcode", pending.plate)), gcode)?;
    }
    Ok(crate::SliceOutput {
        gcode_3mf: pending.gcode_3mf,
        print_time: Duration::from_secs_f64(result.print_time_s),
        filament_grams: result.filament_grams,
        layer_height: result.layer_height,
        elapsed: Duration::from_secs_f64(result.elapsed_s),
        warnings: result.warnings,
        compatibility_note: match result.compatibility_note.as_deref() {
            Some(n) if n == crate::safe_mode::COMPATIBLE_NOTE => Some(crate::safe_mode::COMPATIBLE_NOTE),
            Some(n) if n == crate::safe_mode::NO_PROJECT_SETTINGS_NOTE => Some(crate::safe_mode::NO_PROJECT_SETTINGS_NOTE),
            _ => None,
        },
    })
}

#[cfg(target_arch = "wasm32")]
async fn fetch_post(url: &str, body: Vec<u8>, token: Option<String>) -> Result<Vec<u8>, wasm_bindgen::JsValue> {
    use wasm_bindgen::JsCast as _;
    let init = web_sys::RequestInit::new();
    init.set_method("POST");
    init.set_body(&js_sys::Uint8Array::from(body.as_slice()));
    if let Some(token) = token {
        let headers = web_sys::Headers::new()?;
        headers.set("Authorization", &format!("Bearer {token}"))?;
        init.set_headers(&headers);
    }
    let window = web_sys::window().ok_or("no window")?;
    let response: web_sys::Response =
        wasm_bindgen_futures::JsFuture::from(window.fetch_with_str_and_init(url, &init)).await?.dyn_into()?;
    let buffer = wasm_bindgen_futures::JsFuture::from(response.array_buffer()?).await?;
    let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
    if !response.ok() {
        return Err(format!("slicing server: HTTP {}: {}", response.status(), String::from_utf8_lossy(&bytes)).into());
    }
    Ok(bytes)
}
