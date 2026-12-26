//! `POST /api/crm/job-result`: the browser reports the grams the engine says a CRM job uses; this server
//! validates the shape and forwards it to the CRM with the internal secret (the browser never sees it).
use serde_json::{Value, json};
use std::time::Duration;

const MAX_FILAMENTS: usize = 32;
const MAX_GRAMS: f64 = 20_000.0;

/// Validated `{job, token, grams}`; the error text is safe to show.
pub fn validate(body: &[u8]) -> Result<Value, &'static str> {
    let v: Value = serde_json::from_slice(body).map_err(|_| "invalid JSON")?;
    let job = v["job"].as_str().filter(|j| is_uuid(j)).ok_or("invalid job")?;
    let token = v["token"].as_str().filter(|t| (8..=128).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_hexdigit())).ok_or("invalid token")?;
    let list = v["grams"].as_array().filter(|g| !g.is_empty() && g.len() <= MAX_FILAMENTS).ok_or("invalid grams")?;
    let grams: Option<Vec<f64>> = list.iter().map(|g| g.as_f64().filter(|g| g.is_finite() && (0.0..=MAX_GRAMS).contains(g))).collect();
    Ok(json!({"job": job, "token": token, "grams": grams.ok_or("invalid grams")?}))
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36 && s.bytes().enumerate().all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// CRM base URL of the job-result endpoint: the token URL with its last path segment replaced.
pub fn endpoint(token_url: &str) -> Option<String> {
    let (head, _) = token_url.rsplit_once('/')?;
    Some(format!("{head}/job-result"))
}

/// Forwards to the CRM. `Err((status, message))` is for the browser.
pub fn forward(url: &str, secret: &str, payload: &Value) -> Result<Value, (u16, String)> {
    match crate::dav::agent().post(url).set("Authorization", &format!("Bearer {secret}")).set("Content-Type", "application/json").timeout(Duration::from_secs(15)).send_string(&payload.to_string()) {
        Ok(r) => Ok(serde_json::from_str(&r.into_string().unwrap_or_default()).unwrap_or_default()),
        Err(ureq::Error::Status(code, _)) => Err((
            code,
            match code {
                403 => "the CRM did not accept the token of this job",
                404 | 409 => "the plate is no longer in the queue",
                422 => "the filaments do not match those of the plate in the CRM",
                400 => "the CRM rejected the data",
                _ => "the CRM failed",
            }
            .to_owned(),
        )),
        Err(_) => Err((502, "the CRM is not reachable".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const JOB: &str = "5c898081-ce09-4802-a42b-b50d87c64c61";

    fn body(job: &str, token: &str, grams: &str) -> Vec<u8> {
        format!(r#"{{"job":"{job}","token":"{token}","grams":{grams}}}"#).into_bytes()
    }

    #[test]
    fn accepts_a_well_formed_report() {
        let v = validate(&body(JOB, "533ec9198d4c6a29335934604ae5d78c", "[6.84,10.83]")).unwrap();
        assert_eq!(v["grams"], json!([6.84, 10.83]));
    }

    #[test]
    fn rejects_odd_input() {
        let t = "533ec9198d4c6a29335934604ae5d78c";
        for b in [
            body("../x", t, "[1]"),
            body(JOB, "zz/../", "[1]"),
            body(JOB, t, "[]"),
            body(JOB, t, "[-1]"),
            body(JOB, t, "[1e9]"),
            body(JOB, t, r#"["a"]"#),
            body(JOB, t, &format!("[{}]", vec!["1"; 33].join(","))),
            b"nope".to_vec(),
            br#"{"job":1}"#.to_vec(),
        ] {
            assert!(validate(&b).is_err(), "{}", String::from_utf8_lossy(&b));
        }
        // NaN is not valid JSON at all.
        assert!(validate(&body(JOB, t, "[NaN]")).is_err());
    }

    #[test]
    fn endpoint_replaces_the_last_segment() {
        assert_eq!(endpoint("http://crm:3000/api/internal/bambu-token").as_deref(), Some("http://crm:3000/api/internal/job-result"));
    }
}
