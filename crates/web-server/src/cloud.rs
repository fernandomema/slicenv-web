//! Bambu Cloud gateway. The browser never sees the Bambu token: it lives here, in a 0600 file.
//! Protocol notes (community docs, no official API): docs/WEB-PORT.md section "Printing".
//! Base URLs can be redirected to a mock with SLICENV_BAMBU_API / SLICENV_BAMBU_MQTT (host:port,
//! plain TCP) so the exact messages can be checked without touching the real cloud.
use std::{
    io::{Cursor, Read, Write},
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use md5::{Digest, Md5};
use rumqttc::{Client, Event, MqttOptions, Packet, QoS, Transport};
use serde_json::{Value, json};

const HEADERS: &[(&str, &str)] = &[
    ("user-agent", "bambu_network_agent/01.09.05.01"),
    ("x-bbl-client-name", "OrcaSlicer"),
    ("x-bbl-client-type", "slicer"),
    ("x-bbl-client-version", "01.09.05.51"),
    ("x-bbl-language", "en-US"),
];
// Task creation is rejected with an empty 400 for slicer headers on HTTP-created models.
const CONNECT_HEADERS: &[(&str, &str)] = &[
    ("user-agent", "bambu_network_agent/01.09.05.01"),
    ("x-bbl-client-name", "BambuConnect"),
    ("x-bbl-client-type", "connect"),
    ("x-bbl-client-version", "01.00.00.00"),
    ("x-bbl-language", "en-US"),
];

pub struct Cloud {
    api: String,
    mqtt: (String, u16, bool),
    file: PathBuf,
    session: Mutex<Option<(String, String)>>, // (token, uid)
}

impl Cloud {
    pub fn new(data_dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&data_dir)?;
        let api = std::env::var("SLICENV_BAMBU_API").unwrap_or_else(|_| "https://api.bambulab.com".into());
        let mqtt = match std::env::var("SLICENV_BAMBU_MQTT") {
            Ok(v) => {
                let (h, p) = v.rsplit_once(':').context("SLICENV_BAMBU_MQTT is host:port")?;
                (h.to_owned(), p.parse()?, false)
            }
            Err(_) => ("us.mqtt.bambulab.com".into(), 8883, true),
        };
        let file = data_dir.join("cloud.json");
        let session = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| {
            Some((v["token"].as_str()?.to_owned(), v["uid"].as_str()?.to_owned()))
        });
        Ok(Self { api, mqtt, file, session: Mutex::new(session) })
    }

    fn call(&self, method: &str, path: &str, token: Option<&str>, body: Option<&Value>, connect: bool) -> Result<Value> {
        let mut req = ureq::request(method, &format!("{}{path}", self.api)).timeout(Duration::from_secs(20));
        for (k, v) in if connect { CONNECT_HEADERS } else { HEADERS } {
            req = req.set(k, v);
        }
        // Same as the working CRM client: JSON content-type and accept on every call.
        req = req.set("accept", "application/json").set("content-type", "application/json");
        if let Some(t) = token {
            req = req.set("authorization", &format!("Bearer {t}"));
        }
        let resp = match body {
            Some(b) => req.send_string(&b.to_string()),
            None => req.call(),
        };
        let text = match resp {
            Ok(r) => r.into_string()?,
            Err(ureq::Error::Status(code, r)) => {
                let t = r.into_string().unwrap_or_default();
                if code == 403 && t.trim_start().starts_with('<') {
                    bail!("Bambu Cloud answered 403 with an HTML page (Cloudflare bot check). Not bypassed: paste a token taken from your own browser session (POST /api/cloud/token).");
                }
                bail!("Bambu Cloud {code}: {}", t.chars().take(200).collect::<String>());
            }
            Err(e) => bail!("Bambu Cloud unreachable: {e}"),
        };
        if text.trim().is_empty() {
            return Ok(json!({}));
        }
        serde_json::from_str(&text).with_context(|| format!("non-JSON answer: {}", text.chars().take(100).collect::<String>()))
    }

    fn save(&self, token: &str, uid: &str) -> Result<()> {
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&self.file)?;
        f.write_all(json!({"token": token, "uid": uid}).to_string().as_bytes())?;
        *self.session.lock().unwrap() = Some((token.to_owned(), uid.to_owned()));
        Ok(())
    }

    fn session(&self) -> Result<(String, String)> {
        self.session.lock().unwrap().clone().context("not logged in to Bambu Cloud")
    }

    pub fn status(&self) -> Value {
        json!({"logged_in": self.session.lock().unwrap().is_some()})
    }

    /// Step 1 of the e-mail code login: Bambu mails a code.
    pub fn send_code(&self, email: &str) -> Result<()> {
        let email = email.trim();
        if !email.contains('@') {
            bail!("Enter a valid e-mail address.");
        }
        self.call("POST", "/v1/user-service/user/sendemail/code", None, Some(&json!({"email": email, "type": "codeLogin"})), false)
            .map_err(|e| anyhow::anyhow!("Could not send the code: {e}"))?;
        Ok(())
    }

    pub fn login_code(&self, email: &str, code: &str) -> Result<()> {
        let (email, code) = (email.trim(), code.split_whitespace().collect::<String>());
        if email.is_empty() || code.is_empty() {
            bail!("E-mail and code are both required (e-mail empty: {}, code empty: {}).", email.is_empty(), code.is_empty());
        }
        let r = self
            .call("POST", "/v1/user-service/user/login", None, Some(&json!({"account": email, "code": code})), false)
            .map_err(|e| anyhow::anyhow!("Login with code failed: {e}. The code may be wrong or expired (each Send code invalidates the previous one); request a new one, or paste an access token instead."))?;
        self.adopt(r["accessToken"].as_str().context("Login with code: no access token in the reply (wrong or expired code); request a new code")?)
    }

    /// A token the user copied from their own browser session.
    pub fn adopt(&self, token: &str) -> Result<()> {
        let token = token.trim();
        let pref = self
            .call("GET", "/v1/design-user-service/my/preference", Some(token), None, false)
            .map_err(|e| anyhow::anyhow!("Token validation failed: {e}"))?;
        let uid = match &pref["uid"] {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => bail!("token rejected (no uid)"),
        };
        self.save(token, &uid)
    }

    pub fn logout(&self) {
        let _ = std::fs::remove_file(&self.file);
        *self.session.lock().unwrap() = None;
    }

    pub fn printers(&self) -> Result<Value> {
        let (token, _) = self.session()?;
        let r = self.call("GET", "/v1/iot-service/api/user/bind", Some(&token), None, false)?;
        // dev_access_code (LAN code) is deliberately not forwarded to the browser.
        let list: Vec<Value> = r["devices"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|d| json!({"id": d["dev_id"], "name": d["name"], "online": d["online"], "model": d["dev_product_name"]}))
            .collect();
        Ok(json!(list))
    }

    fn mqtt_client(&self, tag: &str) -> Result<(Client, rumqttc::Connection)> {
        let (token, uid) = self.session()?;
        let mut o = MqttOptions::new(format!("slicenv-web-{tag}-{:x}", rand_id()), &self.mqtt.0, self.mqtt.1);
        o.set_credentials(format!("u_{uid}"), token);
        o.set_keep_alive(Duration::from_secs(30));
        if self.mqtt.2 {
            o.set_transport(Transport::tls_with_default_config());
        }
        Ok(Client::new(o, 16))
    }

    /// Waits on the report topic until `pick` returns something, or times out.
    fn mqtt_exchange(&self, dev: &str, publish: &[Value], timeout: Duration, mut pick: impl FnMut(&Value) -> Option<Value>) -> Result<Option<Value>> {
        let (client, mut conn) = self.mqtt_client("x")?;
        client.subscribe(format!("device/{dev}/report"), QoS::AtMostOnce)?;
        let start = Instant::now();
        let mut sent = false;
        for ev in conn.iter() {
            if start.elapsed() > timeout {
                break;
            }
            match ev {
                Ok(Event::Incoming(Packet::SubAck(_))) if !sent => {
                    for m in publish {
                        client.publish(format!("device/{dev}/request"), QoS::AtMostOnce, false, m.to_string())?;
                    }
                    sent = true;
                }
                Ok(Event::Incoming(Packet::Publish(p))) => {
                    if let Ok(v) = serde_json::from_slice::<Value>(&p.payload)
                        && let Some(found) = pick(&v)
                    {
                        let _ = client.disconnect();
                        return Ok(Some(found));
                    }
                }
                Err(e) => bail!("MQTT: {e}"),
                _ => {}
            }
        }
        let _ = client.disconnect();
        Ok(None)
    }

    /// AMS slots and the external spool, from a `pushall` (read-only, never signed).
    pub fn ams(&self, dev: &str) -> Result<Value> {
        let pushall = json!({"pushing": {"sequence_id": "0", "command": "pushall"}});
        let found = self.mqtt_exchange(dev, &[pushall], Duration::from_secs(12), |v| {
            let p = v.get("print")?;
            p.get("ams").map(|ams| json!({"ams": ams, "vt_tray": p.get("vt_tray")}))
        })?;
        found.context("printer did not answer (offline?)")
    }

    pub fn print(&self, dev: &str, gcode_3mf: &[u8], opts: &PrintOptions) -> Result<Value> {
        let (token, _) = self.session()?;
        let name = format!("{}.gcode.3mf", opts.name);
        // 1-4: project + metadata-only 3MF
        let project = self.call("POST", "/v1/iot-service/api/user/project", Some(&token), Some(&json!({"name": format!("{}.3mf", opts.name)})), false)?;
        let (upload_url, ticket) = (s(&project["upload_url"])?, s(&project["upload_ticket"])?);
        put(&upload_url, &config_only(gcode_3mf)?)?;
        self.call(
            "PUT",
            "/v1/iot-service/api/user/notification",
            Some(&token),
            Some(&json!({"action": "upload", "upload": {"origin_file_name": "connect_config.3mf", "ticket": ticket}})),
            false,
        )?;
        for _ in 0..30 {
            let n = self.call("GET", &format!("/v1/iot-service/api/user/notification?action=upload&ticket={ticket}"), Some(&token), None, false)?;
            if n["message"].as_str() != Some("running") {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        // 5-7: the real file
        let md5 = hex(Md5::digest(gcode_3mf));
        let q = format!(
            "/v1/iot-service/api/user/upload?model_id={}&profile_id={}&project_id={}&filename={name}&md5={md5}&size={}",
            s(&project["model_id"])?, s(&project["profile_id"])?, s(&project["project_id"])?, gcode_3mf.len()
        );
        let up = self.call("GET", &q, Some(&token), None, false)?;
        let file_url = s(&up["urls"][0]["url"]).or_else(|_| s(&up["url"]))?;
        put(&file_url, gcode_3mf)?;
        let plate_idx = opts.plate;
        self.call(
            "PATCH",
            &format!("/v1/iot-service/api/user/project/{}", s(&project["project_id"])?),
            Some(&token),
            Some(&json!({"profile_id": s(&project["profile_id"])?, "profile_print_3mf": [{"comments": "no_ips", "md5": md5, "plate_idx": plate_idx, "url": file_url}]})),
            false,
        )?;
        // 8: task
        let task = self.call(
            "POST",
            "/v1/user-service/my/task",
            Some(&token),
            Some(&json!({
                "deviceId": dev, "modelId": s(&project["model_id"])?, "profileId": s(&project["profile_id"])?.parse::<i64>().unwrap_or(0),
                "plateIndex": plate_idx, "title": opts.name, "cover": "", "mode": "cloud_file"
            })),
            true,
        )?;
        let msg = project_file_message(opts, &s(&project["project_id"])?, &s(&project["profile_id"])?, &task, &to_dualstack(&file_url), &md5);
        // shortcut: no signature. Firmware from 2025 on may reject unsigned cloud `print` commands;
        // the printer's answer is returned as is.
        let reply = self.mqtt_exchange(dev, &[msg.clone()], Duration::from_secs(15), |v| {
            let p = v.get("print")?;
            (p.get("command")?.as_str()? == "project_file").then(|| p.clone())
        })?;
        Ok(json!({"sent": true, "printer_reply": reply, "task": task}))
    }
}

#[derive(serde::Deserialize)]
pub struct PrintOptions {
    pub name: String,
    pub plate: u32,
    #[serde(default)]
    pub ams_mapping: Vec<i32>,
    #[serde(default = "yes")]
    pub use_ams: bool,
    #[serde(default)]
    pub timelapse: bool,
    #[serde(default = "yes")]
    pub bed_leveling: bool,
    #[serde(default = "yes")]
    pub flow_cali: bool,
    #[serde(default)]
    pub vibration_cali: bool,
    #[serde(default)]
    pub layer_inspect: bool,
    #[serde(default = "auto")]
    pub bed_type: String,
}
fn yes() -> bool {
    true
}
fn auto() -> String {
    "auto".into()
}

/// The MQTT `print.project_file` command (fields per OpenBambuAPI mqtt.md and the Bambu Studio
/// traffic described in boo-cloud's research notes).
pub fn project_file_message(o: &PrintOptions, project_id: &str, profile_id: &str, task: &Value, url: &str, md5: &str) -> Value {
    let id = |k: &str| match &task[k] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => "0".into(),
    };
    json!({"print": {
        "sequence_id": "20000",
        "command": "project_file",
        "param": format!("Metadata/plate_{}.gcode", o.plate),
        "project_id": project_id,
        "profile_id": profile_id,
        "task_id": id("id"),
        "subtask_id": id("subtaskId"),
        "subtask_name": o.name,
        "url": url,
        "md5": md5,
        "timelapse": o.timelapse,
        "bed_type": o.bed_type,
        "bed_leveling": o.bed_leveling,
        "flow_cali": o.flow_cali,
        "vibration_cali": o.vibration_cali,
        "layer_inspect": o.layer_inspect,
        "use_ams": o.use_ams,
        "ams_mapping": o.ams_mapping,
    }})
}

/// `https://s3.<region>.amazonaws.com/<bucket>/<key>` -> `https://<bucket>.s3.dualstack.<region>.amazonaws.com/<key>`.
pub fn to_dualstack(url: &str) -> String {
    let Some(rest) = url.strip_prefix("https://s3.") else { return url.to_owned() };
    let Some((region, path)) = rest.split_once(".amazonaws.com/") else { return url.to_owned() };
    let Some((bucket, key)) = path.split_once('/') else { return url.to_owned() };
    format!("https://{bucket}.s3.dualstack.{region}.amazonaws.com/{key}")
}

fn s(v: &Value) -> Result<String> {
    match v {
        Value::String(x) if !x.is_empty() => Ok(x.clone()),
        Value::Number(n) => Ok(n.to_string()),
        _ => bail!("unexpected Bambu Cloud answer (missing field)"),
    }
}

fn hex(d: impl AsRef<[u8]>) -> String {
    d.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn rand_id() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos() as u64
}

/// PUT to a presigned URL, no Content-Type header (it is part of the signature).
fn put(url: &str, body: &[u8]) -> Result<()> {
    ureq::put(url).timeout(Duration::from_secs(300)).send_bytes(body).map(|_| ()).map_err(|e| anyhow::anyhow!("upload failed: {e}"))
}

/// shortcut: the "config 3MF" is the real package without its G-code; upgrade if Bambu rejects it.
fn config_only(gcode_3mf: &[u8]) -> Result<Vec<u8>> {
    let mut src = zip::ZipArchive::new(Cursor::new(gcode_3mf)).context("not a 3MF")?;
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for i in 0..src.len() {
        let mut f = src.by_index(i)?;
        let name = f.name()?.into_owned();
        if name.ends_with(".gcode") || name.ends_with(".gcode.md5") {
            continue;
        }
        let mut data = Vec::new();
        f.read_to_end(&mut data)?;
        out.start_file(name, zip::write::SimpleFileOptions::default())?;
        out.write_all(&data)?;
    }
    Ok(out.finish()?.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dualstack() {
        assert_eq!(
            to_dualstack("https://s3.us-west-2.amazonaws.com/bkt/a/b.3mf?X=1"),
            "https://bkt.s3.dualstack.us-west-2.amazonaws.com/a/b.3mf?X=1"
        );
        assert_eq!(to_dualstack("http://127.0.0.1:1/x"), "http://127.0.0.1:1/x");
    }

    #[test]
    fn message_shape() {
        let o: PrintOptions = serde_json::from_value(json!({"name": "cat", "plate": 2, "ams_mapping": [0, -1]})).unwrap();
        let m = project_file_message(&o, "p1", "7", &json!({"id": 99}), "https://u", "abc");
        let p = &m["print"];
        assert_eq!(p["command"], "project_file");
        assert_eq!(p["param"], "Metadata/plate_2.gcode");
        assert_eq!(p["ams_mapping"], json!([0, -1]));
        assert_eq!(p["task_id"], "99");
        assert!(p["use_ams"].as_bool().unwrap());
    }
}
