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
    let meta = JobMeta {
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
    add("input.3mf", &paths::fs::read(&prepared.request.input).with_context(|| prepared.request.input.display().to_string())?)?;
    for name in ["machine.json", "process.json", "filament.json"] {
        add(name, &paths::fs::read(prepared.work.join(name))?)?;
    }
    Ok(zip.finish()?.into_inner())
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

/// Browser client: POSTs the job synchronously (sync XHR; blocks the UI thread until the slice
/// finishes). shortcut: a Web Worker + async fetch would keep the UI alive and allow progress.
#[cfg(target_arch = "wasm32")]
pub(crate) fn run_remote(
    prepared: &Prepared,
    _info: &crate::EngineInfo,
    cancellation: &crate::SliceCancellation,
) -> Result<crate::SliceOutput> {
    cancellation.check()?;
    let body = pack(prepared)?;
    let base = paths::var_os("SLICENV_SLICE_SERVER").map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
    let reply = xhr_post(&format!("{base}/api/slice"), body)?;
    let mut zip = zip::ZipArchive::new(Cursor::new(reply.as_slice())).context("server reply is not a zip")?;
    let result: ResultMeta = serde_json::from_slice(&read_entry(&mut zip, "result.json")?)?;
    let gcode_3mf = prepared.work.join(&prepared.output_name);
    paths::fs::write(&gcode_3mf, read_entry(&mut zip, "out.gcode.3mf")?)?;
    if let Ok(gcode) = read_entry(&mut zip, "plate.gcode") {
        paths::fs::write(gcode_3mf.with_file_name(format!("plate_{}.gcode", prepared.request.plate)), gcode)?;
    }
    Ok(crate::SliceOutput {
        gcode_3mf,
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
fn xhr_post(url: &str, mut body: Vec<u8>) -> Result<Vec<u8>> {
    let js = |e: wasm_bindgen::JsValue| anyhow::anyhow!("{e:?}");
    let xhr = web_sys::XmlHttpRequest::new().map_err(js)?;
    xhr.open_with_async("POST", url, false).map_err(js)?;
    // Sync XHR on the main thread cannot use responseType=arraybuffer: read bytes as latin-1 text.
    xhr.override_mime_type("text/plain; charset=x-user-defined").map_err(js)?;
    xhr.send_with_opt_u8_array(Some(&mut body)).map_err(js)?;
    let text = xhr.response_text().map_err(js)?.unwrap_or_default();
    let bytes: Vec<u8> = text.chars().map(|c| c as u32 as u8).collect();
    let status = xhr.status().map_err(js)?;
    if status != 200 {
        bail!("slicing server: HTTP {status}: {}", String::from_utf8_lossy(&bytes));
    }
    Ok(bytes)
}
