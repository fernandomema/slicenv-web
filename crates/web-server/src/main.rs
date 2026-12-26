//! `slicenv-web-server --www crates/app/www --engine <bambu-studio|wrapper> --kind bambu --profiles <dir> [--port 18770]`
//!
//! Serves the browser build (static files) and the slicing API (see `slicer::remote`).
//! Localhost-only by default: it runs an engine on uploaded files, do not expose it.
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}},
    time::{SystemTime, UNIX_EPOCH},
};

mod bambu;
mod crmjob;
mod dav;
mod source;
mod state;
mod thumbs;
mod legacy_cloud;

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
    token: Option<String>,
    base_path: String,
    trust_forward_auth: bool,
    proxy_secret: Option<String>,
    max_upload: u64,
    timeout: std::time::Duration,
    data_dir: PathBuf,
    legacy_gateway: bool,
    allow_studio_session: bool,
    allow_plugin_download: bool,
    crm_token_url: Option<String>,
    crm_dav_token_url: Option<String>,
}

/// `1`/`true` activan un ajuste por variable de entorno.
fn env_flag(name: &str) -> bool {
    matches!(std::env::var(name).as_deref(), Ok("1" | "true"))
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
        // Env var rather than a flag value only, so the token stays out of `ps`.
        // Ajustes de despliegue por entorno (el orquestador no tiene por qué poder pasar argumentos); los flags los pisan.
        base_path: std::env::var("SLICENV_BASE_PATH").map(|v| format!("/{}", v.trim_matches('/')).trim_end_matches('/').to_owned()).unwrap_or_default(),
        trust_forward_auth: env_flag("SLICENV_TRUST_FORWARD_AUTH"),
        proxy_secret: std::env::var("SLICENV_PROXY_SECRET").ok().filter(|t| !t.is_empty()),
        token: std::env::var("SLICENV_WEB_TOKEN").ok().filter(|t| !t.is_empty()),
        max_upload: 200 << 20,
        timeout: std::time::Duration::from_secs(900),
        legacy_gateway: false,
        allow_studio_session: false,
        allow_plugin_download: env_flag("SLICENV_ALLOW_PLUGIN_DOWNLOAD"),
        crm_token_url: std::env::var("SLICENV_CRM_TOKEN_URL").ok().filter(|t| !t.is_empty()),
        crm_dav_token_url: std::env::var("SLICENV_CRM_DAV_TOKEN_URL").ok().filter(|t| !t.is_empty()),
        data_dir: std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(".local/share/slicenv-web"),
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
            "--data-dir" => a.data_dir = value()?.into(),
            "--max-upload-mb" => a.max_upload = value()?.parse::<u64>()? << 20,
            "--base-path" => a.base_path = format!("/{}", value()?.trim_matches('/')).trim_end_matches('/').to_owned(),
            "--trust-forward-auth" => a.trust_forward_auth = true,
            "--proxy-secret" => a.proxy_secret = Some(value()?),
            "--legacy-http-gateway" => a.legacy_gateway = true,
            "--crm-token-url" => a.crm_token_url = Some(value()?),
            "--crm-dav-token-url" => a.crm_dav_token_url = Some(value()?),
            "--allow-studio-session" => a.allow_studio_session = true,
            "--allow-plugin-download" => a.allow_plugin_download = true,
            "--timeout-s" => a.timeout = std::time::Duration::from_secs(value()?.parse()?),
            other => bail!("unknown flag {other}"),
        }
    }
    if a.trust_forward_auth && a.bind != "127.0.0.1" && a.proxy_secret.is_none() {
        bail!("--trust-forward-auth on a non-loopback bind needs --proxy-secret / SLICENV_PROXY_SECRET (the proxy adds it as X-Proxy-Secret)");
    }
    if a.bind != "127.0.0.1" && a.token.is_none() && !a.trust_forward_auth {
        bail!("binding to {} needs SLICENV_WEB_TOKEN (the API runs an engine on uploads)", a.bind);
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

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() + 0 && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(url: &str, key: &str) -> Option<String> {
    url.split_once('?')?.1.split('&').find_map(|kv| kv.strip_prefix(&format!("{key}=")).map(percent_decode))
}

/// Official-plugin gateway (default) or the old unsigned HTTP+MQTT one (`--legacy-http-gateway`).
enum Backend {
    Plugin(bambu::Gateway),
    Legacy(legacy_cloud::Cloud),
}

impl Backend {
    fn status(&self) -> serde_json::Value {
        match self {
            Self::Plugin(g) => g.status(),
            Self::Legacy(c) => c.status(),
        }
    }
    fn send_code(&self, e: &str) -> Result<()> {
        match self {
            Self::Plugin(g) => g.send_code(e),
            Self::Legacy(c) => c.send_code(e),
        }
    }
    fn login_code(&self, e: &str, code: &str) -> Result<()> {
        match self {
            Self::Plugin(g) => g.login_code(e, code),
            Self::Legacy(c) => c.login_code(e, code),
        }
    }
    fn adopt(&self, t: &str) -> Result<()> {
        match self {
            Self::Plugin(g) => g.adopt(t),
            Self::Legacy(c) => c.adopt(t),
        }
    }
    fn logout(&self) {
        match self {
            Self::Plugin(g) => g.logout(),
            Self::Legacy(c) => c.logout(),
        }
    }
    fn printers(&self) -> Result<serde_json::Value> {
        match self {
            Self::Plugin(g) => g.printers(),
            Self::Legacy(c) => c.printers(),
        }
    }
    fn ams(&self, dev: &str) -> Result<serde_json::Value> {
        match self {
            Self::Plugin(g) => g.ams(dev),
            Self::Legacy(c) => c.ams(dev),
        }
    }
    fn print(&self, dev: &str, body: &[u8], o: legacy_cloud::PrintOptions) -> Result<serde_json::Value> {
        match self {
            Self::Plugin(g) => g.print(dev, body, o),
            Self::Legacy(c) => c.print(dev, body, &o),
        }
    }
}

fn handle_cloud(cloud: &Backend, mut req: Request, url: &str, max_upload: u64) {
    let url = url.to_owned();
    let path = url.split('?').next().unwrap_or("").to_owned();
    let mut body = Vec::new();
    if req.method() == &Method::Post && req.as_reader().take(max_upload + 1).read_to_end(&mut body).is_err() || body.len() as u64 > max_upload {
        return respond(req, 413, "text/plain", b"too large".to_vec());
    }
    let json_body = || serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default();
    let result: Result<serde_json::Value> = (|| match (req.method(), path.as_str()) {
        (Method::Get, "/api/cloud/status") => Ok(cloud.status()),
        (Method::Post, "/api/cloud/login") => {
            let b = json_body();
            let email = b["email"].as_str().context("email")?;
            match b["code"].as_str() {
                Some(code) => cloud.login_code(email, code).map(|_| cloud.status()),
                None => cloud.send_code(email).map(|_| serde_json::json!({"code_sent": true})),
            }
        }
        (Method::Post, "/api/cloud/token") => cloud.adopt(json_body()["token"].as_str().context("token")?).map(|_| cloud.status()),
        (Method::Post, "/api/cloud/logout") => {
            cloud.logout();
            Ok(cloud.status())
        }
        (Method::Get, "/api/cloud/printers") => cloud.printers(),
        (Method::Get, "/api/cloud/ams") => cloud.ams(&query_param(&url, "dev").context("dev")?),
        (Method::Post, "/api/cloud/print") => {
            let dev = query_param(&url, "dev").context("dev")?;
            let opts: legacy_cloud::PrintOptions = serde_json::from_str(&query_param(&url, "opts").context("opts")?)?;
            cloud.print(&dev, &body, opts)
        }
        (Method::Post, "/api/cloud/studio") => match cloud {
            Backend::Plugin(g) => g.use_studio_session().map(|_| cloud.status()),
            Backend::Legacy(_) => bail!("not available with --legacy-http-gateway"),
        },
        (Method::Post, "/api/cloud/crm") => match cloud {
            Backend::Plugin(g) => g.use_crm_account().map(|_| cloud.status()),
            Backend::Legacy(_) => bail!("not available with --legacy-http-gateway"),
        },
        (Method::Post, "/api/cloud/plugin/install") => match cloud {
            Backend::Plugin(g) => g.install_plugin(),
            Backend::Legacy(_) => bail!("not available with --legacy-http-gateway"),
        },
        _ => bail!("unknown cloud endpoint"),
    })();
    match result {
        Ok(v) => respond(req, 200, "application/json", v.to_string().into_bytes()),
        Err(e) => {
            // The message never contains the token (it is only ever sent as a header).
            eprintln!("cloud {path}: {e:#}");
            respond(req, 502, "application/json", serde_json::json!({"error": format!("{e:#}")}).to_string().into_bytes())
        }
    }
}

/// CRM library over WebDAV (see `dav.rs`): status, tree of model files, download and upload.
fn handle_library(dav: Option<&dav::Dav>, mut req: Request, url: &str, max_upload: u64) {
    let route = url.split('?').next().unwrap_or("");
    let Some(dav) = dav else {
        return match route {
            "/api/library/status" => respond(req, 200, "application/json", br#"{"enabled":false}"#.to_vec()),
            _ => respond(req, 404, "application/json", br#"{"error":"the CRM library is not configured"}"#.to_vec()),
        };
    };
    let fail = |req: Request, code: u16, e: String| {
        eprintln!("library {route}: {e}");
        respond(req, code, "application/json", serde_json::json!({"error": e}).to_string().into_bytes());
    };
    match (req.method().clone(), route) {
        (Method::Get, "/api/library/status") => respond(req, 200, "application/json", br#"{"enabled":true}"#.to_vec()),
        (Method::Get, "/api/library/tree") => {
            let mut files = Vec::new();
            for root in ["/Biblioteca", "/Pedidos"] {
                match dav.tree(root) {
                    Ok(list) => files.extend(list),
                    Err(e) => return fail(req, 502, format!("{e:#}")),
                }
            }
            let list: Vec<_> = files.into_iter().map(|(path, size)| serde_json::json!({"path": path, "size": size})).collect();
            respond(req, 200, "application/json", serde_json::json!({"files": list}).to_string().into_bytes());
        }
        (Method::Get, "/api/library/file") => {
            let Some(path) = query_param(url, "path") else { return fail(req, 400, "path".into()) };
            match dav.get(&path) {
                Ok((reader, len)) => {
                    let r = Response::new(tiny_http::StatusCode(200), vec![header("Content-Type", "application/octet-stream"), header("Cache-Control", "no-store")], reader, len, None);
                    let _ = req.respond(secure(r));
                }
                Err(e) => fail(req, 502, format!("{e:#}")),
            }
        }
        (Method::Put, "/api/library/file") => {
            let Some(path) = query_param(url, "path") else { return fail(req, 400, "path".into()) };
            let mut body = Vec::new();
            if req.as_reader().take(max_upload + 1).read_to_end(&mut body).is_err() || body.len() as u64 > max_upload {
                return respond(req, 413, "text/plain", b"too large".to_vec());
            }
            match dav.put(&path, &body) {
                Ok(()) => respond(req, 204, "text/plain", Vec::new()),
                Err(e) => fail(req, 502, format!("{e:#}")),
            }
        }
        _ => respond(req, 405, "text/plain", b"method not allowed".to_vec()),
    }
}

/// `POST /api/crm/job-result` (see `crmjob.rs`).
fn handle_job_result(req: Request, crm: Option<&(String, String)>) {
    let mut req = req;
    let Some((url, secret)) = crm else {
        return respond(req, 404, "application/json", br#"{"error":"the CRM is not configured"}"#.to_vec());
    };
    let mut body = Vec::new();
    if req.as_reader().take(16 << 10).read_to_end(&mut body).is_err() {
        return respond(req, 400, "application/json", br#"{"error":"bad body"}"#.to_vec());
    }
    let reply = crmjob::validate(&body).map_err(|e| (400, e.to_owned())).and_then(|p| crmjob::forward(url, secret, &p));
    match reply {
        Ok(v) => respond(req, 200, "application/json", v.to_string().into_bytes()),
        Err((code, e)) => respond(req, code, "application/json", serde_json::json!({"error": e}).to_string().into_bytes()),
    }
}

/// Settings sync user: `X-CRM-User` only when the proxy proved itself with `X-Proxy-Secret`; otherwise `local`.
fn state_user(req: &Request, args: &Args) -> Option<String> {
    let value = |name: &'static str| req.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.as_str().to_owned());
    let proxied = args.trust_forward_auth && args.proxy_secret.as_deref().is_some_and(|s| value("X-Proxy-Secret").is_some_and(|v| ct_eq(&v, s)));
    match value("X-CRM-User").filter(|_| proxied) {
        Some(user) => state::sanitize(&user),
        None => Some("local".into()),
    }
}

fn handle_state(mut req: Request, args: &Args) {
    let Some(user) = state_user(&req, args) else {
        return respond(req, 400, "text/plain", b"bad user".to_vec());
    };
    if req.method() == &Method::Get {
        return match state::read(&args.data_dir, &user) {
            Some((version, bytes)) => {
                let r = Response::from_data(bytes).with_header(header("Content-Type", "application/octet-stream")).with_header(header("X-State-Version", &version.to_string())).with_header(header("Cache-Control", "no-store"));
                let _ = req.respond(secure(r));
            }
            None => respond(req, 404, "text/plain", b"no state".to_vec()),
        };
    }
    let version = req.headers().iter().find(|h| h.field.equiv("X-State-Version")).and_then(|h| h.value.as_str().parse::<u64>().ok());
    let Some(version) = version else {
        return respond(req, 400, "text/plain", b"X-State-Version required".to_vec());
    };
    let mut body = Vec::new();
    if req.as_reader().take(state::MAX_BYTES + 1).read_to_end(&mut body).is_err() || body.len() as u64 > state::MAX_BYTES {
        return respond(req, 413, "text/plain", b"state too large".to_vec());
    }
    match state::write(&args.data_dir, &user, version, &body) {
        Ok(()) => respond(req, 204, "text/plain", Vec::new()),
        Err(0) => respond(req, 500, "text/plain", b"cannot save".to_vec()),
        Err(current) => {
            let r = Response::from_data(b"newer state on server".to_vec()).with_status_code(409).with_header(header("X-State-Version", &current.to_string()));
            let _ = req.respond(secure(r));
        }
    }
}

/// Constant-time comparison so a secret cannot be guessed byte by byte from response times.
fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Own Bearer token (local use) or, with `--trust-forward-auth`, the shared header the reverse proxy adds
/// after its forwardAuth succeeded (`X-Proxy-Secret`; no secret configured means loopback only).
fn authorized(req: &Request, args: &Args) -> bool {
    let value = |name: &'static str| req.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.as_str().to_owned());
    if args.trust_forward_auth {
        return match &args.proxy_secret {
            Some(secret) => value("X-Proxy-Secret").is_some_and(|v| ct_eq(&v, secret)),
            None => true,
        };
    }
    match &args.token {
        Some(token) => value("Authorization").is_some_and(|v| ct_eq(&v, &format!("Bearer {token}"))),
        None => true,
    }
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).unwrap()
}

/// Minimal safe headers (the app is same-origin only: no CORS is ever sent).
fn secure<R: std::io::Read>(r: Response<R>) -> Response<R> {
    r.with_header(header("X-Content-Type-Options", "nosniff")).with_header(header("Referrer-Policy", "no-referrer")).with_header(header("X-Frame-Options", "SAMEORIGIN"))
}

const CSP: &str = "default-src 'self'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; worker-src 'self' blob:; frame-ancestors 'self'; base-uri 'self'; form-action 'self'";

fn respond(req: Request, code: u16, ctype: &str, body: Vec<u8>) {
    let _ = req.respond(secure(Response::from_data(body).with_status_code(code).with_header(header("Content-Type", ctype))));
}

/// Identifies the served build: size and modification time of the script and the wasm.
fn build_stamp(www: &Path) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for name in ["pkg/slicenv.js", "pkg/slicenv_bg.wasm"] {
        if let Ok(m) = std::fs::metadata(www.join(name)) {
            (m.len(), m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos())).hash(&mut h);
        }
    }
    format!("{:016x}", h.finish())
}

/// File bytes, content type and a validator (size + mtime) for the ETag.
fn static_file(www: &Path, url: &str) -> Option<(Vec<u8>, &'static str, String)> {
    let rel = url.split('?').next()?.trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    if rel.split('/').any(|c| c == ".." || c.is_empty()) {
        return None;
    }
    let path = www.join(rel);
    let stamp = std::fs::metadata(&path).ok().map(|m| format!("{:x}-{:x}", m.len(), m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos())))?;
    Some((std::fs::read(&path).ok()?, content_type(&path), stamp))
}

/// Everything a request handler needs; shared by the worker threads.
struct Ctx {
    args: Args,
    engine: Engine,
    engine_json: Vec<u8>,
    defaults: Vec<u8>,
    profiles: Vec<u8>,
    slicing: Mutex<()>,
    cloud: Backend,
    dav: Option<dav::Dav>,
    job_result: Option<(String, String)>,
}

fn serve(mut req: Request, ctx: &Ctx) {
    let Ctx { args, engine, engine_json, defaults, profiles, slicing, cloud, dav, job_result } = ctx;
    let mut url = req.url().to_owned();
    // Behind a path-prefix proxy (with or without stripping): drop the prefix; root access still works.
    if !args.base_path.is_empty()
        && let Some(rest) = url.strip_prefix(&args.base_path)
        && (rest.is_empty() || rest.starts_with('/') || rest.starts_with('?'))
    {
        url = if rest.starts_with('/') { rest.to_owned() } else { format!("/{rest}") };
    }
    if url.split('?').next() == Some("/healthz") {
        respond(req, 200, "text/plain", b"ok".to_vec());
        return;
    }
    if args.trust_forward_auth && !authorized(&req, &args) {
        respond(req, 403, "text/plain", b"forbidden".to_vec());
        return;
    }
    if !url.starts_with("/assets/") && !url.starts_with("/pkg/") {
        eprintln!("{} {url}", req.method());
    }
    match (req.method().clone(), url.split('?').next().unwrap_or("")) {
        (Method::Get, "/api/engine") => respond(req, 200, "application/json", engine_json.clone()),
        (Method::Get, "/api/defaults") => respond(req, 200, "application/json", defaults.clone()),
        (Method::Get, "/profiles.tar.gz") => respond(req, 200, "application/gzip", profiles.clone()),
        (Method::Post, "/api/slice") => {
            if !authorized(&req, &args) {
                respond(req, 401, "text/plain", b"missing or wrong bearer token".to_vec());
                return;
            }
            let mut body = Vec::new();
            let read = req.as_reader().take(args.max_upload + 1).read_to_end(&mut body);
            if read.is_err() || body.len() as u64 > args.max_upload {
                respond(req, 413, "text/plain", b"upload too large".to_vec());
                return;
            }
            let Ok(_one_at_a_time) = slicing.try_lock() else {
                respond(req, 429, "text/plain", b"another slice is running".to_vec());
                return;
            };
            let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
            let scratch = args.scratch.join(format!("job-{nonce}"));
            let cancel = SliceCancellation::default();
            let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
            let watchdog = {
                let (cancel, timeout) = (cancel.clone(), args.timeout);
                std::thread::spawn(move || {
                    if done_rx.recv_timeout(timeout).is_err() {
                        cancel.cancel();
                    }
                })
            };
            let body = match source::attach_input(body, args.crm_token_url.as_deref(), args.max_upload) {
                Ok(body) => body,
                Err(e) => {
                    drop(done_tx);
                    let _ = watchdog.join();
                    eprintln!("slice failed: {e:#}");
                    let json = serde_json::json!({"error": format!("{e:#}")});
                    respond(req, 502, "application/json", serde_json::to_vec(&json).unwrap_or_default());
                    return;
                }
            };
            let result = slicer::remote::serve_job(&engine, &body, &scratch, &cancel);
            drop(done_tx);
            let _ = watchdog.join();
            match result {
                Ok(zip) => respond(req, 200, "application/zip", thumbs::post_process(zip, &body)),
                Err(e) => {
                    let log = std::fs::read_to_string(scratch.join("slicer.log")).unwrap_or_default();
                    let tail: String = log.lines().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
                    eprintln!("slice failed: {e:#}");
                    let json = serde_json::json!({"error": format!("{e:#}"), "log": tail});
                    respond(req, 422, "application/json", serde_json::to_vec(&json).unwrap_or_default());
                }
            }
            // SLICENV_KEEP_JOBS=1 keeps the job directory (input 3mf, engine log) for debugging.
            if std::env::var_os("SLICENV_KEEP_JOBS").is_none() {
                let _ = std::fs::remove_dir_all(&scratch);
            }
        }
        (_, p) if p.starts_with("/api/library/") => {
            if !authorized(&req, &args) {
                respond(req, 401, "text/plain", b"missing or wrong bearer token".to_vec());
                return;
            }
            handle_library(dav.as_ref(), req, &url, args.max_upload);
        }
        (Method::Post, "/api/crm/job-result") => {
            if !authorized(&req, &args) {
                respond(req, 401, "text/plain", b"missing or wrong bearer token".to_vec());
                return;
            }
            handle_job_result(req, job_result.as_ref());
        }
        (Method::Get | Method::Put, "/api/state") => {
            if !authorized(&req, &args) {
                respond(req, 401, "text/plain", b"missing or wrong bearer token".to_vec());
                return;
            }
            handle_state(req, &args);
        }
        (_, p) if p.starts_with("/api/cloud/") => {
            if !authorized(&req, &args) {
                respond(req, 401, "text/plain", b"missing or wrong bearer token".to_vec());
                return;
            }
            handle_cloud(&cloud, req, &url, args.max_upload);
        }
        (Method::Get, _) => match static_file(&args.www, &url) {
            Some((mut bytes, ctype, stamp)) => {
                let html = ctype.starts_with("text/html");
                let mut r = Response::from_data(Vec::new());
                if html {
                    // The page names the build in a meta tag (see index.html), so every deployment gets new
                    // script/wasm URLs; the HTML itself is never cached.
                    let page = String::from_utf8_lossy(&bytes).replacen("<meta charset=\"utf-8\">", &format!("<meta charset=\"utf-8\"><meta name=\"slicenv-build\" content=\"{}\">", build_stamp(&args.www)), 1);
                    bytes = page.into_bytes();
                    r = Response::from_data(bytes).with_header(header("Cache-Control", "no-store")).with_header(header("Content-Security-Policy", CSP));
                } else {
                    // Revalidated on every use; an unchanged file answers 304 with no body.
                    let etag = format!("\"{stamp}\"");
                    if req.headers().iter().any(|h| h.field.equiv("If-None-Match") && h.value.as_str() == etag) {
                        let _ = req.respond(secure(Response::from_data(Vec::new()).with_status_code(304).with_header(header("ETag", &etag))));
                        return;
                    }
                    r = Response::from_data(bytes).with_header(header("Cache-Control", "no-cache")).with_header(header("ETag", &etag));
                }
                let _ = req.respond(secure(r.with_header(header("Content-Type", ctype))));
            }
            None => respond(req, 404, "text/plain", b"not found".to_vec()),
        },
        _ => respond(req, 405, "text/plain", b"method not allowed".to_vec()),
    }

}

const MAX_WORKERS: usize = 64;

fn health_path(url: &str, base_path: &str) -> bool {
    let url = url.strip_prefix(base_path).filter(|r| !base_path.is_empty() && (r.is_empty() || r.starts_with('/') || r.starts_with('?'))).unwrap_or(url);
    url.split('?').next() == Some("/healthz")
}

/// Accepted sockets inherit these from the listener (Linux). A client that stops reading loses its
/// connection after `secs` (send timeout) and dead peers are dropped by keep-alive, so neither holds a
/// worker thread forever. No receive timeout: it would also apply to `accept` and stop the server.
fn set_socket_timeouts(listener: &std::net::TcpListener, secs: i64) {
    use std::os::fd::AsRawFd as _;
    let fd = listener.as_raw_fd();
    let tv = libc::timeval { tv_sec: secs, tv_usec: 0 };
    let on: libc::c_int = 1;
    let set = |level, opt, ptr: *const libc::c_void, len: usize| {
        // SAFETY: valid fd and `ptr` points to a value of `len` bytes that lives through the call.
        unsafe { libc::setsockopt(fd, level, opt, ptr, len as u32) };
    };
    set(libc::SOL_SOCKET, libc::SO_SNDTIMEO, (&raw const tv).cast(), std::mem::size_of::<libc::timeval>());
    // Data (or a zero-window probe) unanswered for `secs` closes the connection, which also wakes a blocked write.
    let user_timeout_ms: libc::c_int = (secs * 1000) as libc::c_int;
    set(libc::IPPROTO_TCP, libc::TCP_USER_TIMEOUT, (&raw const user_timeout_ms).cast(), 4);
    set(libc::SOL_SOCKET, libc::SO_KEEPALIVE, (&raw const on).cast(), 4);
    for (opt, v) in [(libc::TCP_KEEPIDLE, 30), (libc::TCP_KEEPINTVL, 10), (libc::TCP_KEEPCNT, 3)] {
        set(libc::IPPROTO_TCP, opt, (&raw const v).cast(), 4);
    }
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
    let cloud = if args.legacy_gateway {
        Backend::Legacy(legacy_cloud::Cloud::new(args.data_dir.clone())?)
    } else {
        // The plugin keeps its session under XDG_DATA_HOME: point it at our own data dir so the
        // desktop app's session is never shared. Plugins are discovered first (read only).
        let preexisting = bambu::discover();
        let xdg = args.data_dir.join("xdg");
        std::fs::create_dir_all(&xdg)?;
        // SAFETY: still single-threaded here.
        unsafe {
            std::env::set_var("XDG_DATA_HOME", &xdg);
            cloud::configure_tls_env();
        }
        Backend::Plugin(bambu::Gateway::new(bambu::Config {
            scratch: args.scratch.clone(),
            allow_studio_session: args.allow_studio_session,
            allow_plugin_download: args.allow_plugin_download,
            preexisting,
            // The secret comes from the environment only (it would show up in `ps` as a flag).
            crm: args.crm_token_url.clone().zip(std::env::var("CRM_INTERNAL_SECRET").ok().filter(|s| !s.is_empty())),
        }))
    };
    // The CRM's WebDAV library: needs the same internal secret as the Bambu token (never sent to the browser).
    let dav_url = args.crm_dav_token_url.clone().or_else(|| args.crm_token_url.as_ref().map(|u| u.replacen("bambu-token", "dav-token", 1)));
    let dav = dav_url.zip(std::env::var("CRM_INTERNAL_SECRET").ok().filter(|s| !s.is_empty())).map(|(url, secret)| dav::Dav::new(url, secret));
    let job_result = args.crm_token_url.as_deref().and_then(crmjob::endpoint).zip(std::env::var("CRM_INTERNAL_SECRET").ok().filter(|s| !s.is_empty()));
    let listener = std::net::TcpListener::bind(format!("{}:{}", args.bind, args.port))?;
    set_socket_timeouts(&listener, 30);
    let server = Server::from_listener(listener, None).map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("http://{}:{}/", args.bind, args.port);
    let ctx = Arc::new(Ctx { args, engine, engine_json, defaults, profiles, slicing, cloud, dav, job_result });
    let busy = Arc::new(AtomicUsize::new(0));
    for req in server.incoming_requests() {
        // /healthz never waits for anything else: answered right here, before a worker is needed.
        if health_path(req.url(), &ctx.args.base_path) {
            respond(req, 200, "text/plain", b"ok".to_vec());
            continue;
        }
        // One thread per request, at most MAX_WORKERS at once: a slow client or a hung upstream
        // holds its own thread, never the accept loop.
        if busy.fetch_add(1, Ordering::SeqCst) >= MAX_WORKERS {
            busy.fetch_sub(1, Ordering::SeqCst);
            respond(req, 503, "text/plain", b"server busy".to_vec());
            continue;
        }
        let (ctx, busy) = (ctx.clone(), busy.clone());
        std::thread::spawn(move || {
            serve(req, &ctx);
            busy.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::health_path;

    #[test]
    fn healthz_is_recognised_with_and_without_the_prefix() {
        assert!(health_path("/healthz", "") && health_path("/healthz?x=1", ""));
        assert!(health_path("/slicer/healthz", "/slicer") && health_path("/healthz", "/slicer"));
        assert!(!health_path("/slicer/api/healthz", "/slicer") && !health_path("/", ""));
    }
}
