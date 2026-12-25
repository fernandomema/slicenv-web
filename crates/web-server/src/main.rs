//! `slicenv-web-server --www crates/app/www --engine <bambu-studio|wrapper> --kind bambu --profiles <dir> [--port 18770]`
//!
//! Serves the browser build (static files) and the slicing API (see `slicer::remote`).
//! Localhost-only by default: it runs an engine on uploaded files, do not expose it.
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use slicer::{Engine, EngineKind, SliceCancellation};
use tiny_http::{Header, Method, Request, Response, Server};

struct Args {
    www: PathBuf,
    engine: PathBuf,
    kind: EngineKind,
    profiles: PathBuf,
    vendors: Vec<String>,
    port: u16,
    bind: String,
    scratch: PathBuf,
}

fn parse_args() -> Result<Args> {
    let mut a = Args {
        www: "crates/app/www".into(),
        engine: PathBuf::new(),
        kind: EngineKind::Bambu,
        profiles: PathBuf::new(),
        vendors: vec!["BBL".into()],
        port: 18770,
        bind: "127.0.0.1".into(),
        scratch: "/tmp/slicenv-web-work".into(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().with_context(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--www" => a.www = value()?.into(),
            "--engine" => a.engine = value()?.into(),
            "--kind" => {
                a.kind = match value()?.as_str() {
                    "bambu" => EngineKind::Bambu,
                    "orca" => EngineKind::Orca,
                    other => bail!("--kind bambu|orca, not {other}"),
                }
            }
            "--profiles" => a.profiles = value()?.into(),
            "--vendors" => a.vendors = value()?.split(',').map(str::to_owned).collect(),
            "--port" => a.port = value()?.parse()?,
            "--bind" => a.bind = value()?,
            "--scratch" => a.scratch = value()?.into(),
            other => bail!("unknown flag {other}"),
        }
    }
    if a.engine.as_os_str().is_empty() || a.profiles.as_os_str().is_empty() {
        bail!("--engine and --profiles are required");
    }
    Ok(a)
}

fn profiles_tar_gz(dir: &Path, vendors: &[String]) -> Result<Vec<u8>> {
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
    for v in vendors {
        tar.append_path_with_name(dir.join(format!("{v}.json")), format!("{v}.json"))?;
        tar.append_dir_all(v, dir.join(v))?;
    }
    Ok(tar.into_inner()?.finish()?)
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "json" => "application/json",
        "png" => "image/png",
        _ => "application/octet-stream",
    }
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).unwrap()
}

fn respond(req: Request, code: u16, ctype: &str, body: Vec<u8>) {
    let _ = req.respond(Response::from_data(body).with_status_code(code).with_header(header("Content-Type", ctype)));
}

fn static_file(www: &Path, url: &str) -> Option<(Vec<u8>, &'static str)> {
    let rel = url.split('?').next()?.trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    if rel.split('/').any(|c| c == ".." || c.is_empty()) {
        return None;
    }
    let path = www.join(rel);
    Some((std::fs::read(&path).ok()?, content_type(&path)))
}

fn main() -> Result<()> {
    let args = parse_args()?;
    std::fs::create_dir_all(&args.scratch)?;
    // Engine temp files (e.g. `--export-settings`) must live where a sandboxed (Flatpak) engine can see them.
    // SAFETY: single-threaded at this point.
    unsafe { std::env::set_var("TMPDIR", &args.scratch) };
    let engine = Engine { kind: args.kind, path: args.engine.clone() };
    let info = engine.probe().with_context(|| format!("probing {}", args.engine.display()))?;
    println!("engine: {} ({})", info.label, info.identity);
    let engine_json = serde_json::to_vec(&serde_json::json!({
        "kind": args.kind.name(), "info": info,
    }))?;
    let defaults = serde_json::to_vec(&engine.export_defaults().context("exporting engine defaults")?)?;
    let profiles = profiles_tar_gz(&args.profiles, &args.vendors)?;
    println!("profiles: {} bytes (tar.gz) for {:?}", profiles.len(), args.vendors);
    std::fs::create_dir_all(&args.scratch)?;
    let slicing = Mutex::new(());
    let server = Server::http(format!("{}:{}", args.bind, args.port)).map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("http://{}:{}/", args.bind, args.port);
    for mut req in server.incoming_requests() {
        let url = req.url().to_owned();
        if !url.starts_with("/assets/") && !url.starts_with("/pkg/") {
            eprintln!("{} {url}", req.method());
        }
        match (req.method().clone(), url.split('?').next().unwrap_or("")) {
            (Method::Get, "/api/engine") => respond(req, 200, "application/json", engine_json.clone()),
            (Method::Get, "/api/defaults") => respond(req, 200, "application/json", defaults.clone()),
            (Method::Get, "/profiles.tar.gz") => respond(req, 200, "application/gzip", profiles.clone()),
            (Method::Post, "/api/slice") => {
                let mut body = Vec::new();
                if req.as_reader().read_to_end(&mut body).is_err() {
                    respond(req, 400, "text/plain", b"bad body".to_vec());
                    continue;
                }
                let _one_at_a_time = slicing.lock().unwrap_or_else(|e| e.into_inner());
                let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
                let scratch = args.scratch.join(format!("job-{nonce}"));
                let result = slicer::remote::serve_job(&engine, &body, &scratch, &SliceCancellation::default());
                match result {
                    Ok(zip) => respond(req, 200, "application/zip", zip),
                    Err(e) => {
                        let log = std::fs::read_to_string(scratch.join("slicer.log")).unwrap_or_default();
                        let tail: String = log.lines().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
                        eprintln!("slice failed: {e:#}");
                        let json = serde_json::json!({"error": format!("{e:#}"), "log": tail});
                        respond(req, 422, "application/json", serde_json::to_vec(&json)?);
                    }
                }
                let _ = std::fs::remove_dir_all(&scratch);
            }
            (Method::Get, _) => match static_file(&args.www, &url) {
                Some((bytes, ctype)) => respond(req, 200, ctype, bytes),
                None => respond(req, 404, "text/plain", b"not found".to_vec()),
            },
            _ => respond(req, 405, "text/plain", b"method not allowed".to_vec()),
        }
    }
    Ok(())
}
