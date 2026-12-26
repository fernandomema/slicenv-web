//! Bambu Cloud gateway on top of the official Bambu network plugin (crate `cloud`, same code the
//! desktop app uses). The plugin does its own HTTPS/MQTT and signing; the browser never sees tokens.
//!
//! The plugin agent is bound to one thread, so a single worker thread owns the `Client` and the
//! HTTP handlers talk to it through a channel. Sessions live in `<data-dir>/xdg/slicenv/cloud/session`
//! (the desktop app's own session is never touched).
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, atomic::AtomicBool, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use cloud::{
    Client, DeviceId, Event, Events, Options, PluginError, PrintRequest,
    account::{self, Login, Tokens},
    http::Curl,
    plugin::{self, InstalledPlugin, PluginOrigin, PluginState},
};
use serde_json::{Value, json};

use crate::legacy_cloud::PrintOptions;

const COUNTRY: &str = "US";

/// `SLICENV_DEBUG_CLOUD=1` logs the steps of the sign-in/connect flow with plugin codes. Never tokens, ids or e-mails.
fn debug_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SLICENV_DEBUG_CLOUD").is_ok_and(|v| !v.is_empty() && v != "0"))
}
macro_rules! dbg_cloud {
    ($($t:tt)*) => { if debug_on() { eprintln!("cloud-debug: {}", format!($($t)*)); } };
}

/// DNS and TCP to the broker from this process: tells network problems from plugin ones.
fn probe_broker() {
    use std::net::{TcpStream, ToSocketAddrs};
    let host = "us.mqtt.bambulab.com:8883";
    match host.to_socket_addrs() {
        Ok(addrs) => {
            for a in addrs {
                let ok = TcpStream::connect_timeout(&a, Duration::from_secs(5)).is_ok();
                dbg_cloud!("broker {} {host}: tcp {}", if a.is_ipv6() { "ipv6" } else { "ipv4" }, if ok { "ok" } else { "FAILED" });
            }
        }
        Err(e) => dbg_cloud!("broker dns for {host} failed: {e}"),
    }
}
const PRINTER_LIST_TTL: Duration = Duration::from_secs(45);

enum Cmd {
    SendCode(String),
    Login(String, String),
    Token(String),
    Studio,
    Crm,
    Logout,
    Printers,
    Ams(String),
    Print(String, Vec<u8>, PrintOptions),
    InstallPlugin,
}

struct Msg {
    cmd: Cmd,
    reply: mpsc::Sender<Result<Value>>,
}

pub struct Gateway {
    tx: Mutex<mpsc::Sender<Msg>>,
    info: Arc<Mutex<Value>>,
}

pub struct Config {
    pub scratch: PathBuf,
    /// Offer "use the Bambu Studio session of this machine" (explicit operator opt-in).
    pub allow_studio_session: bool,
    /// Allow `POST /api/cloud/plugin/install` (downloads the closed plugin from Bambu's servers).
    pub allow_plugin_download: bool,
    /// Plugins found before the data dir was redirected (e.g. the desktop app's managed copy).
    pub preexisting: Vec<InstalledPlugin>,
    /// CRM internal endpoint (server to server) with the shared secret from `CRM_INTERNAL_SECRET`.
    pub crm: Option<(String, String)>,
}

/// Closed plugin candidates only: the third-party open plugin (OBN) needs an explicit user choice.
pub fn discover() -> Vec<InstalledPlugin> {
    plugin::find_plugins().into_iter().filter(|p| p.origin != PluginOrigin::OpenBamboo).collect()
}

impl Gateway {
    pub fn new(config: Config) -> Self {
        let (tx, rx) = mpsc::channel::<Msg>();
        let info = Arc::new(Mutex::new(json!({"logged_in": false, "plugin": {"state": "starting"}})));
        let shared = info.clone();
        std::thread::spawn(move || {
            let mut w = Worker { crm_tried: None, config, live: None, printers: None, note: None, info: shared, plugin_error: None };
            w.publish();
            // Load the plugin right away (no login) so status can say whether it works.
            w.ensure_client(false).map_err(|e| w.plugin_error = Some(format!("{e:#}"))).ok();
            w.crm_auto();
            w.publish();
            for Msg { cmd, reply } in rx {
                let r = w.handle(cmd);
                w.publish();
                let _ = reply.send(r);
            }
        });
        Self { tx: Mutex::new(tx), info }
    }

    fn call(&self, cmd: Cmd) -> Result<Value> {
        let (reply, rx) = mpsc::channel();
        self.tx.lock().unwrap().send(Msg { cmd, reply }).map_err(|_| anyhow::anyhow!("cloud worker stopped"))?;
        rx.recv_timeout(Duration::from_secs(300)).map_err(|_| anyhow::anyhow!("cloud worker timed out"))?
    }

    pub fn status(&self) -> Value {
        self.info.lock().unwrap().clone()
    }
    pub fn send_code(&self, email: &str) -> Result<()> {
        self.call(Cmd::SendCode(email.trim().to_owned())).map(|_| ())
    }
    pub fn login_code(&self, email: &str, code: &str) -> Result<()> {
        self.call(Cmd::Login(email.trim().to_owned(), code.split_whitespace().collect())).map(|_| ())
    }
    pub fn adopt(&self, token: &str) -> Result<()> {
        self.call(Cmd::Token(token.trim().to_owned())).map(|_| ())
    }
    pub fn use_studio_session(&self) -> Result<()> {
        self.call(Cmd::Studio).map(|_| ())
    }
    pub fn use_crm_account(&self) -> Result<()> {
        self.call(Cmd::Crm).map(|_| ())
    }
    pub fn logout(&self) {
        let _ = self.call(Cmd::Logout);
    }
    pub fn printers(&self) -> Result<Value> {
        self.call(Cmd::Printers)
    }
    pub fn ams(&self, dev: &str) -> Result<Value> {
        self.call(Cmd::Ams(dev.to_owned()))
    }
    pub fn print(&self, dev: &str, gcode_3mf: &[u8], opts: PrintOptions) -> Result<Value> {
        self.call(Cmd::Print(dev.to_owned(), gcode_3mf.to_vec(), opts))
    }
    pub fn install_plugin(&self) -> Result<Value> {
        self.call(Cmd::InstallPlugin)
    }
}

struct Live {
    client: Client,
    events: Events,
}

struct Worker {
    config: Config,
    crm_tried: Option<Instant>,
    live: Option<Live>,
    printers: Option<(Instant, Value)>,
    note: Option<String>,
    plugin_error: Option<String>,
    info: Arc<Mutex<Value>>,
}

impl Worker {
    fn plugin(&self) -> Option<InstalledPlugin> {
        // Pre-redirect finds first (the desktop app's managed copy), then anything new (e.g. a fresh install).
        let mut all = self.config.preexisting.clone();
        all.extend(discover());
        match plugin::select(all) {
            PluginState::Ready(p) => Some(p),
            _ => None,
        }
    }

    fn logged_in(&self) -> bool {
        self.live.as_ref().is_some_and(|l| l.client.is_user_login().unwrap_or(false))
    }

    fn publish(&self) {
        let plugin = self.plugin();
        let state = if self.live.is_some() {
            "loaded"
        } else if let Some(e) = &self.plugin_error {
            let _ = e;
            "error"
        } else if plugin.is_none() {
            "missing"
        } else {
            "unloaded"
        };
        let studio = self.config.allow_studio_session && account::find_sessions().iter().any(|f| !f.is_own());
        *self.info.lock().unwrap() = json!({
            "backend": "plugin",
            "logged_in": self.logged_in(),
            "connected": self.live.as_ref().is_some_and(|l| l.client.is_server_connected().unwrap_or(false)),
            "plugin": {
                "state": state,
                "version": plugin.as_ref().and_then(|p| p.version.clone()),
                "error": self.plugin_error,
                "can_install": self.config.allow_plugin_download && plugin.is_none(),
            },
            "studio_session_available": studio,
            "crm_available": self.config.crm.is_some(),
            "note": self.note,
        });
    }

    /// Loads the plugin agent. With `tokens` it logs in with them; otherwise it restores the saved session.
    fn ensure_client(&mut self, connect: bool) -> Result<()> {
        if self.live.is_some() {
            return Ok(());
        }
        let plugin = self.plugin().context("Bambu network plugin not found")?;
        let own = account::find_sessions().into_iter().find(|f| f.is_own());
        let mut options = match &own {
            Some(session) => Options::for_session(&plugin, session),
            None => Options::for_login(&plugin, COUNTRY)?,
        };
        options.allow_control = true;
        let (client, events) = Client::load(options).context("loading the Bambu network plugin")?;
        client.start()?;
        let deadline = Instant::now() + Duration::from_secs(8);
        while own.is_some() && !client.is_user_login()? && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        self.live = Some(Live { client, events });
        self.plugin_error = None;
        if connect && self.logged_in() {
            self.connect()?;
        } else if own.is_some() && self.logged_in() {
            self.connect().ok();
        }
        Ok(())
    }

    /// `connect_server` with retries. The plugin answers -2 (CONNECT_FAILED) when its MQTT connection to the
    /// broker fails; the error says which step failed instead of a cryptic 502.
    fn connect(&mut self) -> Result<()> {
        let live = self.live.as_mut().context("plugin not loaded")?;
        let mut last = None;
        for attempt in 1..=3 {
            match live.client.connect_server() {
                Ok(()) => {
                    last = None;
                    break;
                }
                Err(e) => {
                    dbg_cloud!("connect_server attempt {attempt}: {e:#}");
                    last = Some(e);
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        }
        if let Some(e) = last {
            if debug_on() {
                probe_broker();
            }
            return Err(match cloud::PluginError::code_of(&e) {
                Some(code) => anyhow::anyhow!("the Bambu plugin signed in but could not connect to the Bambu server (connect_server, code {code}); printing needs that connection"),
                None => e,
            });
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        while !live.client.is_server_connected()? && Instant::now() < deadline {
            let _ = live.events.recv_timeout(Duration::from_millis(100));
        }
        dbg_cloud!("server connected: {}", live.client.is_server_connected().unwrap_or(false));
        Ok(())
    }

    /// Signs in with the CRM's Bambu account when there is no session of our own (at most once a minute).
    fn crm_auto(&mut self) {
        if self.config.crm.is_none() || self.logged_in() || self.crm_tried.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
            return;
        }
        self.crm_tried = Some(Instant::now());
        if let Err(e) = self.crm_login() {
            self.note = Some(format!("{e:#}"));
        }
    }

    /// Server-to-server: asks the CRM for its Bambu access token. The token only lives in memory here and in the
    /// plugin session; errors never include it (the request carries no token and the reply is parsed, not echoed).
    fn crm_login(&mut self) -> Result<()> {
        let (url, secret) = self.config.crm.clone().context("the CRM account is not configured (--crm-token-url)")?;
        let reply = crate::dav::agent().get(&url).set("Authorization", &format!("Bearer {secret}")).timeout(Duration::from_secs(10)).call().map_err(|e| match e {
            ureq::Error::Status(404, _) => anyhow::anyhow!("the CRM has no Bambu account (or the internal endpoint is off)"),
            ureq::Error::Status(410, _) => anyhow::anyhow!("the CRM's Bambu token has expired: sign in again in the CRM"),
            ureq::Error::Status(code, _) => anyhow::anyhow!("the CRM refused the request (HTTP {code})"),
            ureq::Error::Transport(_) => anyhow::anyhow!("the CRM is not reachable"),
        })?;
        let v: Value = serde_json::from_str(&reply.into_string().unwrap_or_default()).map_err(|_| anyhow::anyhow!("unexpected reply from the CRM"))?;
        let token = v["token"].as_str().filter(|t| !t.is_empty()).context("unexpected reply from the CRM")?.to_owned();
        let expires_in = v["expires_in"].as_f64().unwrap_or(7_776_000.0);
        dbg_cloud!("crm token received (expires_in {expires_in:.0}s)");
        // shortcut: the CRM keeps no refresh token, so when it expires the plugin session ends; the next
        // auto/click re-reads the CRM, which needs its own sign-in renewed.
        self.login_with(&Tokens { access_token: token, refresh_token: String::new(), expires_in, refresh_expires_in: expires_in })
    }

    fn login_with(&mut self, tokens: &Tokens) -> Result<()> {
        // A fresh login needs a client created from an empty own session directory.
        self.live = None;
        let plugin = self.plugin().context("Bambu network plugin not found")?;
        let mut options = Options::for_login(&plugin, COUNTRY)?;
        options.allow_control = true;
        let (client, events) = Client::load(options).context("loading the Bambu network plugin")?;
        client.start()?;
        client.login_with_tokens(tokens).context("the plugin did not accept the sign-in")?;
        dbg_cloud!("login_with_tokens ok");
        self.live = Some(Live { client, events });
        self.plugin_error = None;
        self.printers = None;
        // The session is valid even if the broker connection fails: keep it and report why (need_login retries).
        if let Err(e) = self.connect() {
            self.note = Some(format!("{e:#}"));
        }
        Ok(())
    }

    fn handle(&mut self, cmd: Cmd) -> Result<Value> {
        self.note = None;
        if let Some(live) = &mut self.live {
            while live.events.recv_timeout(Duration::ZERO).is_ok() {}
        }
        match cmd {
            Cmd::SendCode(email) => {
                anyhow::ensure!(email.contains('@'), "Enter a valid e-mail address.");
                Login::new(&Curl, COUNTRY).send_email_code(&email).map_err(|e| anyhow::anyhow!("Could not send the code: {e}"))?;
                Ok(json!({"code_sent": true}))
            }
            Cmd::Login(email, code) => {
                anyhow::ensure!(!email.is_empty() && !code.is_empty(), "E-mail and code are both required.");
                let tokens = Login::new(&Curl, COUNTRY).email_code(&email, &code).map_err(|e| anyhow::anyhow!("Login with code failed: {e}"))?;
                self.login_with(&tokens)?;
                Ok(json!({}))
            }
            Cmd::Token(token) => {
                anyhow::ensure!(!token.is_empty(), "token");
                // shortcut: only the access token is known, so no refresh token; sign in again after ~90 days.
                self.login_with(&Tokens { access_token: token, refresh_token: String::new(), expires_in: 7_776_000.0, refresh_expires_in: 7_776_000.0 })?;
                Ok(json!({}))
            }
            Cmd::Studio => {
                anyhow::ensure!(self.config.allow_studio_session, "Using the Bambu Studio session is not enabled (--allow-studio-session).");
                let found = account::find_sessions().into_iter().find(|f| !f.is_own()).context("no Bambu Studio session on this machine")?;
                account::adopt_session(&found)?;
                self.live = None;
                self.ensure_client(true)?;
                anyhow::ensure!(self.logged_in(), "the Bambu Studio session is not valid any more");
                Ok(json!({}))
            }
            Cmd::Crm => {
                self.crm_login()?;
                Ok(json!({}))
            }
            Cmd::Logout => {
                if let Some(live) = self.live.take() {
                    let _ = live.client.logout();
                }
                account::forget_own_session()?;
                self.printers = None;
                // Reload an empty client so status keeps reporting the plugin as loaded.
                self.ensure_client(false).ok();
                Ok(json!({}))
            }
            Cmd::Printers => {
                self.need_login()?;
                if let Some((t, v)) = &self.printers
                    && t.elapsed() < PRINTER_LIST_TTL
                {
                    return Ok(v.clone());
                }
                let list = self.live.as_ref().unwrap().client.printers()?;
                // The LAN access code is deliberately not part of the cloud list type.
                let v = json!(list.iter().map(|p| json!({"id": p.dev_id.as_str(), "name": p.name, "online": p.online, "model": p.model})).collect::<Vec<_>>());
                self.printers = Some((Instant::now(), v.clone()));
                Ok(v)
            }
            Cmd::Ams(dev) => self.ams(&dev),
            Cmd::Print(dev, bytes, opts) => self.print(&dev, &bytes, &opts),
            Cmd::InstallPlugin => self.install_plugin(),
        }
    }

    fn need_login(&mut self) -> Result<()> {
        self.ensure_client(true)?;
        self.crm_auto();
        anyhow::ensure!(self.logged_in(), "not logged in to Bambu Cloud");
        let live = self.live.as_ref().unwrap();
        if !live.client.is_server_connected()? {
            self.connect()?;
        }
        Ok(())
    }

    fn ams(&mut self, dev: &str) -> Result<Value> {
        self.need_login()?;
        let live = self.live.as_mut().unwrap();
        let id = DeviceId::new(dev);
        live.client.subscribe(&id)?;
        // Como el escritorio: el pushall puede fallar (-2) mientras el enlace MQTT aún se establece y una impresora pasiva solo
        // manda cambios, así que se repite cada pocos segundos hasta que llegue el estado completo con el AMS.
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut next_push = Instant::now();
        while Instant::now() < deadline {
            if Instant::now() >= next_push {
                live.client.request_status(&id).ok();
                next_push = Instant::now() + Duration::from_secs(3);
            }
            if let Ok(Event::Status { dev_id, patch, .. }) = live.events.recv_timeout(Duration::from_millis(250))
                && dev_id.as_str() == dev
                && let Some(print) = patch.as_value().get("print")
                && print.get("ams").is_some()
            {
                return Ok(json!({"ams": print["ams"], "vt_tray": print.get("vt_tray")}));
            }
        }
        bail!("printer did not answer (offline?)")
    }

    fn print(&mut self, dev: &str, gcode_3mf: &[u8], o: &PrintOptions) -> Result<Value> {
        self.need_login()?;
        let dir = self.config.scratch.join("cloud-print");
        std::fs::create_dir_all(&dir)?;
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let name: String = o.name.chars().filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' ')).collect();
        let name = if name.trim().is_empty() { "model".to_owned() } else { name };
        let file = dir.join(format!("{nonce}-{name}.gcode.3mf"));
        std::fs::write(&file, gcode_3mf)?;
        let result = self.dispatch(dev, &file, &name, o, gcode_3mf);
        let _ = std::fs::remove_file(&file);
        result
    }

    fn dispatch(&mut self, dev: &str, file: &std::path::Path, name: &str, o: &PrintOptions, bytes: &[u8]) -> Result<Value> {
        let mut req = PrintRequest::new(DeviceId::new(dev), file.to_path_buf(), file.to_path_buf(), name.to_owned());
        req.plate_index = o.plate as i32;
        req.preset_name = format!("{name}_plate_{}", o.plate);
        req.bed_type = if o.bed_type == "auto" { bed_type_of(bytes, o.plate) } else { o.bed_type.clone() };
        req.use_ams = o.use_ams;
        req.timelapse = o.timelapse;
        req.bed_leveling = o.bed_leveling;
        req.flow_cali = o.flow_cali;
        req.vibration_cali = o.vibration_cali;
        req.layer_inspect = o.layer_inspect;
        let (m1, m2) = ams_mapping(&o.ams_mapping);
        req.ams_mapping = m1;
        req.ams_mapping2 = m2;
        let live = self.live.as_ref().unwrap();
        live.client.start_print(&req).map_err(|e| {
            if PluginError::code_of(&e) == Some(PluginError::UNSIGNED_SOFTWARE) {
                anyhow::anyhow!("Bambu's plugin refused the print (-26): cloud printing is only accepted from Bambu-signed software. The file was not sent. Export the .gcode.3mf and print it from Bambu Studio / Bambu Handy, or see docs/WEB-PORT.md for the options.")
            } else {
                e
            }
        })?;
        Ok(json!({"sent": true, "printer_reply": null, "via": "plugin"}))
    }

    fn install_plugin(&mut self) -> Result<Value> {
        anyhow::ensure!(self.config.allow_plugin_download, "Downloading the plugin is not enabled (--allow-plugin-download).");
        anyhow::ensure!(self.plugin().is_none(), "a plugin is already installed");
        let remote = plugin::fetch_remote(&Curl, COUNTRY, cloud::LATEST_SERIES)?;
        let consent = plugin::Consent::accept()?;
        let cancel = AtomicBool::new(false);
        let installed = plugin::install(&Curl, &consent, &remote, &mut |_| {}, &cancel)?;
        self.plugin_error = None;
        self.ensure_client(false)?;
        Ok(json!({"installed": installed.version}))
    }
}

/// Bambu's global slot (ams_id * 4 + tray_id; 254 = external spool; -1 = unused) to the two JSON
/// strings the plugin wants, like the desktop print dialog builds them.
fn ams_mapping(slots: &[i32]) -> (String, String) {
    let plain: Vec<String> = slots.iter().map(|&v| if v == 254 { -1 } else { v }.to_string()).collect();
    let rich: Vec<String> = slots
        .iter()
        .map(|&v| if v < 0 || v == 254 { r#"{"ams_id":255,"slot_id":255}"#.to_owned() } else { format!(r#"{{"ams_id":{},"slot_id":{}}}"#, v / 4, v % 4) })
        .collect();
    (format!("[{}]", plain.join(",")), format!("[{}]", rich.join(",")))
}

fn bed_type_of(gcode_3mf: &[u8], plate: u32) -> String {
    use std::io::Read as _;
    (|| {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(gcode_3mf)).ok()?;
        let mut text = String::new();
        zip.by_name(&format!("Metadata/plate_{plate}.json")).ok()?.read_to_string(&mut text).ok()?;
        serde_json::from_str::<Value>(&text).ok()?["bed_type"].as_str().map(str::to_owned)
    })()
    .unwrap_or_else(|| "textured_plate".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_mapping_matches_the_desktop_format() {
        let (a, b) = ams_mapping(&[0, 5, 254, -1]);
        assert_eq!(a, "[0,5,-1,-1]");
        assert_eq!(
            b,
            r#"[{"ams_id":0,"slot_id":0},{"ams_id":1,"slot_id":1},{"ams_id":255,"slot_id":255},{"ams_id":255,"slot_id":255}]"#
        );
    }
}
