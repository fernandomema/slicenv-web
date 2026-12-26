//! `JobMeta::input_url`: the browser names the model instead of uploading it; fetch it from the CRM
//! over the internal network and add it to the job as `input.3mf`.
use std::io::{Cursor, Read as _, Write as _};

use anyhow::{Context as _, Result, bail};

/// Only the CRM's token-protected download routes, as a plain path.
fn allowed(path: &str) -> bool {
    (path.starts_with("/api/open/") || path.starts_with("/api/dl/"))
        && !path.contains("..")
        && !path.to_ascii_lowercase().contains("%2e")
        && !path.contains(|c: char| c.is_whitespace() || c.is_control() || c == '\\')
}

/// `http://crm:3000/api/internal/…` -> `http://crm:3000`.
fn origin(url: &str) -> Option<&str> {
    let start = url.find("://")? + 3;
    Some(url[start..].find('/').map_or(url, |i| &url[..start + i]))
}

/// The job unchanged when it already carries the model.
pub fn attach_input(body: Vec<u8>, crm_url: Option<&str>, max: u64) -> Result<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(Cursor::new(body.as_slice())).context("body is not a zip")?;
    let mut meta = Vec::new();
    zip.by_name("job.json").context("zip: no job.json")?.take(1 << 20).read_to_end(&mut meta)?;
    let meta: serde_json::Value = serde_json::from_slice(&meta)?;
    let Some(path) = meta["input_url"].as_str() else {
        return Ok(body);
    };
    if !allowed(path) {
        bail!("input_url not allowed");
    }
    let base = crm_url.and_then(origin).context("no CRM configured to fetch the model from")?;
    let mut model = Vec::new();
    ureq::get(&format!("{base}{path}"))
        .timeout(std::time::Duration::from_secs(60))
        .call()
        // The path carries an access token: keep it out of logs and replies.
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => anyhow::anyhow!("the CRM answered {code} for the model"),
            _ => anyhow::anyhow!("cannot reach the CRM to fetch the model"),
        })?
        .into_reader()
        .take(max + 1)
        .read_to_end(&mut model)?;
    if model.len() as u64 > max {
        bail!("model too large");
    }
    let mut out = zip::ZipWriter::new_append(Cursor::new(body))?;
    out.start_file("input.3mf", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored))?;
    out.write_all(&model)?;
    Ok(out.finish()?.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_crm_download_paths() {
        assert!(allowed("/api/open/file/id/token/a.3mf"));
        for bad in ["/api/internal/bambu-token", "/api/open/../internal/x", "/api/open/%2e%2e/x", "http://evil/api/open/x", "/api/dl/a b"] {
            assert!(!allowed(bad), "{bad}");
        }
        assert_eq!(origin("http://crm:3000/api/internal/bambu-token"), Some("http://crm:3000"));
    }
}
