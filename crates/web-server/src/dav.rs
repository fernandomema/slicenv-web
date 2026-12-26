//! Library of the CRM over WebDAV: this server is the WebDAV client (the browser never sees the token).
//! `GET /api/library/{status,tree,file}` and `PUT /api/library/file`; paths are `/Biblioteca/...` or `/Pedidos/...`.
use anyhow::{Context, Result, bail};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

/// Top-level folders of the CRM's WebDAV that the app may see.
const ROOTS: [&str; 2] = ["Biblioteca", "Pedidos"];
const MODEL_EXT: [&str; 4] = [".3mf", ".stl", ".obj", ".gcode"];
const MAX_DIRS: usize = 2000;
const MAX_FILES: usize = 20_000;

/// Outgoing calls to the CRM: 5 s to connect, 30 s without progress, and each call sets its own total.
pub fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(5)).timeout_read(Duration::from_secs(30)).timeout_write(Duration::from_secs(30)).build()
}

pub struct Dav {
    token_url: String,
    secret: String,
    /// `(origin + token path without trailing slash, valid until)`.
    cache: Mutex<Option<(String, Instant)>>,
}

#[derive(Debug, PartialEq)]
pub struct Entry {
    pub href: String,
    pub dir: bool,
    pub size: u64,
}

/// A request path the app may use: absolute, under a known root, no `..`, no empty or odd segments.
pub fn valid_path(path: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = path.strip_prefix('/')?.trim_end_matches('/').split('/').collect();
    let ok = parts.first().is_some_and(|r| ROOTS.contains(r))
        && parts.iter().all(|s| !s.is_empty() && *s != "." && *s != ".." && !s.contains(['\\', '\0']) && !s.chars().any(char::is_control));
    ok.then_some(parts)
}

fn encode(part: &str) -> String {
    part.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn decode(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && let Ok(v) = u8::from_str_radix(&text[i + 1..i + 3], 16) {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// Text of the first `<prefix:local>...</prefix:local>` in `block`, whatever the namespace prefix.
fn inner<'a>(block: &'a str, local: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(open) = block[from..].find('<').map(|i| i + from) {
        let end = block[open..].find('>')? + open;
        let name = block[open + 1..end].trim_end_matches('/');
        let tag = name.split_whitespace().next().unwrap_or("");
        if !tag.starts_with('/') && tag.rsplit(':').next() == Some(local) {
            if block[open..=end].ends_with("/>") {
                return Some("");
            }
            let rest = &block[end + 1..];
            let close = rest.find("</")?;
            return Some(&rest[..close]);
        }
        from = end + 1;
    }
    None
}

fn has_tag(block: &str, local: &str) -> bool {
    inner(block, local).is_some()
}

/// Entries of a `207 Multi-Status` PROPFIND reply (hrefs percent-decoded, `&amp;` etc. resolved).
pub fn parse_multistatus(xml: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut rest = xml;
    // Split on response elements, with or without a prefix.
    while let Some(start) = find_response(rest) {
        let block = &rest[start..];
        let end = close_of(block);
        let body = &block[..end];
        if let Some(href) = inner(body, "href") {
            let collection = inner(body, "resourcetype").is_some_and(|t| has_tag(t, "collection"));
            let size = inner(body, "getcontentlength").and_then(|s| s.trim().parse().ok()).unwrap_or(0);
            out.push(Entry { href: decode(&unescape(href.trim())), dir: collection, size });
        }
        rest = &block[end..];
    }
    out
}

/// End (exclusive) of the first closing `</prefix:response>` tag in `block`.
fn close_of(block: &str) -> usize {
    let mut from = 0;
    while let Some(i) = block[from..].find("</").map(|i| i + from) {
        let Some(gt) = block[i..].find('>').map(|g| g + i) else { break };
        if block[i + 2..gt].trim().rsplit(':').next() == Some("response") {
            return gt + 1;
        }
        from = gt + 1;
    }
    block.len()
}

fn find_response(text: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = text[from..].find('<').map(|i| i + from) {
        let tag: &str = text[i + 1..].split(['>', ' ', '/']).next().unwrap_or("");
        if tag.rsplit(':').next() == Some("response") && !text[i + 1..].starts_with('/') {
            return Some(i);
        }
        from = i + 1;
    }
    None
}

impl Dav {
    pub fn new(token_url: String, secret: String) -> Self {
        Self { token_url, secret, cache: Mutex::new(None) }
    }

    /// `http://crm:3000/dav/<token>` (no trailing slash); renewed a minute before it expires.
    fn base(&self, force: bool) -> Result<String> {
        let mut cache = self.cache.lock().unwrap();
        if !force && let Some((base, until)) = cache.as_ref() && Instant::now() < *until {
            return Ok(base.clone());
        }
        let reply = agent().get(&self.token_url)
            .set("Authorization", &format!("Bearer {}", self.secret))
            .timeout(Duration::from_secs(10))
            .call()
            .map_err(|e| match e {
                ureq::Error::Status(404, _) => anyhow::anyhow!("the CRM WebDAV is not enabled"),
                ureq::Error::Status(code, _) => anyhow::anyhow!("the CRM refused the WebDAV token (HTTP {code})"),
                ureq::Error::Transport(_) => anyhow::anyhow!("the CRM is not reachable"),
            })?;
        let v: serde_json::Value = serde_json::from_str(&reply.into_string().unwrap_or_default()).map_err(|_| anyhow::anyhow!("unexpected reply from the CRM"))?;
        let path = v["path"].as_str().filter(|p| p.starts_with('/')).context("unexpected reply from the CRM")?;
        let ttl = v["expires_in"].as_u64().unwrap_or(3600).saturating_sub(60).max(30);
        // The origin of the token URL plus the path the CRM returned.
        let origin = {
            let (scheme, rest) = self.token_url.split_once("://").context("bad CRM URL")?;
            format!("{scheme}://{}", rest.split('/').next().unwrap_or(""))
        };
        let base = format!("{origin}{}", path.trim_end_matches('/'));
        *cache = Some((base.clone(), Instant::now() + Duration::from_secs(ttl)));
        Ok(base)
    }

    fn url(&self, base: &str, parts: &[&str]) -> String {
        format!("{base}/{}", parts.iter().map(|p| encode(p)).collect::<Vec<_>>().join("/"))
    }

    /// Runs `call(base)`; on 401/403/404 the token may have been rotated, so it asks for a fresh one once.
    fn with_base<T>(&self, call: impl Fn(&str) -> Result<T, ureq::Error>) -> Result<T> {
        for attempt in 0..2 {
            let base = self.base(attempt > 0)?;
            match call(&base) {
                Ok(v) => return Ok(v),
                Err(ureq::Error::Status(401 | 403, _)) if attempt == 0 => continue,
                Err(ureq::Error::Status(code, _)) => bail!("WebDAV answered HTTP {code}"),
                Err(_) => bail!("WebDAV is not reachable"),
            }
        }
        bail!("WebDAV refused the token")
    }

    fn propfind(&self, parts: &[&str]) -> Result<Vec<Entry>> {
        let text = self.with_base(|base| {
            let url = self.url(base, parts);
            agent().request("PROPFIND", &format!("{url}/")).set("Depth", "1").timeout(Duration::from_secs(20)).send_string("")?.into_string().map_err(ureq::Error::from)
        })?;
        Ok(parse_multistatus(&text))
    }

    /// Model files under `root` (`/Biblioteca` or `/Pedidos`), depth first, as `(path, size)`.
    pub fn tree(&self, root: &str) -> Result<Vec<(String, u64)>> {
        let start = valid_path(root).context("bad path")?;
        let mut files = Vec::new();
        let mut stack = vec![start.iter().map(|s| s.to_string()).collect::<Vec<_>>()];
        let mut dirs = 0;
        while let Some(dir) = stack.pop() {
            dirs += 1;
            if dirs > MAX_DIRS || files.len() > MAX_FILES {
                break;
            }
            let parts: Vec<&str> = dir.iter().map(String::as_str).collect();
            for e in self.propfind(&parts)? {
                // The reply lists the folder itself too; names are the last segment of the href.
                let name = e.href.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_owned();
                if name.is_empty() || name == *dir.last().unwrap() && e.dir {
                    continue;
                }
                let mut child = dir.clone();
                child.push(name.clone());
                if e.dir {
                    // `versiones` is the read-only history: not part of the library view.
                    if name != "versiones" && valid_path(&format!("/{}", child.join("/"))).is_some() {
                        stack.push(child);
                    }
                } else if MODEL_EXT.iter().any(|x| name.to_lowercase().ends_with(x)) {
                    files.push((format!("/{}", child.join("/")), e.size));
                }
            }
        }
        files.sort();
        Ok(files)
    }

    /// Streams a file: `(reader, length)`.
    pub fn get(&self, path: &str) -> Result<(Box<dyn std::io::Read + Send + Sync>, Option<usize>)> {
        let parts = valid_path(path).context("bad path")?;
        let reply = self.with_base(|base| agent().get(&self.url(base, &parts)).timeout(Duration::from_secs(120)).call())?;
        let len = reply.header("Content-Length").and_then(|v| v.parse().ok());
        Ok((reply.into_reader(), len))
    }

    pub fn put(&self, path: &str, body: &[u8]) -> Result<()> {
        let parts = valid_path(path).context("bad path")?;
        anyhow::ensure!(parts.len() >= 2 && !parts.contains(&"versiones"), "that folder is read-only");
        self.with_base(|base| agent().put(&self.url(base, &parts)).timeout(Duration::from_secs(120)).send_bytes(body))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_cannot_escape_the_library() {
        for bad in ["", "/", "/..", "/Biblioteca/../etc", "/Biblioteca//x", "/Otro/x", "Biblioteca/x", "/Biblioteca/a\\b", "/Biblioteca/./x", "/Pedidos/\u{7}x"] {
            assert!(valid_path(bad).is_none(), "{bad:?}");
        }
        assert_eq!(valid_path("/Biblioteca/modelo/a b.3mf/").unwrap(), ["Biblioteca", "modelo", "a b.3mf"]);
        assert!(valid_path("/Pedidos").is_some());
    }

    #[test]
    fn parses_propfind_with_any_prefix() {
        let xml = r#"<?xml version="1.0"?><D:multistatus xmlns:D="DAV:">
<D:response><D:href>/dav/tok/Biblioteca/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>
<D:response><D:href>/dav/tok/Biblioteca/Torre%20%26%20Co/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>
<D:response><D:href>/dav/tok/Biblioteca/a%20b.3mf</D:href><D:propstat><D:prop><D:getcontentlength>1234</D:getcontentlength><D:resourcetype/></D:prop></D:propstat></D:response>
</D:multistatus>"#;
        let e = parse_multistatus(xml);
        assert_eq!(e.len(), 3);
        assert!(e[0].dir && e[1].dir && e[1].href.ends_with("Torre & Co/"));
        assert_eq!(e[2], Entry { href: "/dav/tok/Biblioteca/a b.3mf".into(), dir: false, size: 1234 });
        let plain = "<multistatus><response><href>/x.stl</href><propstat><prop><getcontentlength>5</getcontentlength></prop></propstat></response></multistatus>";
        assert_eq!(parse_multistatus(plain), [Entry { href: "/x.stl".into(), dir: false, size: 5 }]);
    }

    #[test]
    fn percent_round_trip() {
        assert_eq!(decode(&encode("Torre & Co ñ#1.3mf")), "Torre & Co ñ#1.3mf");
    }
}
