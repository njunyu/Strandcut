//! Outbound HTTP surface (settings plan batch 4).
//!
//! This crate owns the app's only outbound HTTP client
//! (ureq + rustls with the OS certificate store): model
//! downloads (`models.rs`) and the manual update check
//! below share one agent builder so TLS/proxy behaviour
//! cannot drift between them. Nothing here runs on its
//! own — both callers are explicit user actions (model
//! download click, Settings > Version > Check for
//! updates), per docs/privacy.md. The update check only
//! reads the latest GitHub release tag; it never
//! downloads or installs anything.

use std::time::Duration;

/// GitHub API endpoint for the newest published release.
/// `/releases/latest` excludes drafts and prereleases.
pub const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/njunyu/Strandcut/releases/latest";

/// Release pages the update check may hand to the browser
/// must live under this prefix; anything else in the API
/// response is rejected instead of opened.
const RELEASE_URL_PREFIX: &str = "https://github.com/njunyu/Strandcut/releases/";

/// The update check is a small JSON read; cap the body so
/// a broken/hostile endpoint cannot stream unbounded data
/// into memory.
const MAX_RELEASE_BODY_BYTES: u64 = 1_000_000;

/// One published release as reported by GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestRelease {
    /// Release tag, e.g. `v0.1.2`.
    pub tag: String,
    /// Human download page for the release.
    pub html_url: String,
}

/// Shared HTTPS agent: platform certificate verifier (OS
/// store, so locally installed corporate/egress-proxy CAs
/// keep working as with browsers) + proxy from the
/// environment. `timeout` bounds the whole call when set
/// (update check); model downloads pass `None` because
/// they are long, progress-reporting, and cancellable.
pub(crate) fn https_agent(timeout: Option<Duration>) -> ureq::Agent {
    let mut builder = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .proxy(ureq::Proxy::try_from_env());
    if let Some(timeout) = timeout {
        builder = builder.timeout_global(Some(timeout));
    }
    builder.build().new_agent()
}

/// Fetch the latest published Strandcut release from
/// GitHub. Manual trigger only (Settings > Version);
/// 10s global timeout. Every failure is a human-readable
/// reason the UI shows verbatim — offline, rate-limited,
/// no release yet, or a malformed response are never
/// collapsed into "up to date".
pub fn fetch_latest_release() -> Result<LatestRelease, String> {
    fetch_latest_release_from(LATEST_RELEASE_API)
}

fn fetch_latest_release_from(url: &str) -> Result<LatestRelease, String> {
    let agent = https_agent(Some(Duration::from_secs(10)));
    let mut response = agent
        .get(url)
        .header(
            "User-Agent",
            &format!("Strandcut/{}", env!("CARGO_PKG_VERSION")),
        )
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|error| match error {
            ureq::Error::StatusCode(403) => {
                "GitHub refused the request (HTTP 403, rate limit?)".to_string()
            }
            ureq::Error::StatusCode(404) => "no published release found (HTTP 404)".to_string(),
            ureq::Error::StatusCode(code) => {
                format!("GitHub answered HTTP {code}")
            }
            other => format!("update check failed (offline?): {other}"),
        })?;
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_RELEASE_BODY_BYTES)
        .read_to_string()
        .map_err(|error| format!("update check failed reading the response: {error}"))?;
    parse_latest_release(&body)
}

/// Parse a GitHub `releases/latest` JSON body. Only
/// `tag_name` + `html_url` are read; the URL must point
/// at this repo's release pages (it is later opened in
/// the user's browser on click).
fn parse_latest_release(body: &str) -> Result<LatestRelease, String> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|error| format!("unrecognized update response: {error}"))?;
    let field = |name: &str| -> Result<String, String> {
        value
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("update response is missing {name}"))
    };
    let tag = field("tag_name")?;
    if tag.trim().is_empty() {
        return Err("update response has an empty tag_name".to_string());
    }
    let html_url = field("html_url")?;
    if !html_url.starts_with(RELEASE_URL_PREFIX) {
        return Err(format!(
            "unexpected release URL in update response: {html_url}"
        ));
    }
    Ok(LatestRelease { tag, html_url })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// One-shot local HTTP server (same pattern as the
    /// model-download tests): serves `responses` in order
    /// and returns the base URL plus a receiver for the
    /// raw request heads, so header behaviour is asserted
    /// too.
    fn serve_http(responses: Vec<(u16, Vec<u8>)>) -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for (status, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut request = Vec::new();
                let mut byte = [0u8; 1];
                while !request.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut byte) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => request.push(byte[0]),
                    }
                }
                let _ = sender.send(String::from_utf8_lossy(&request).into_owned());
                let reason = match status {
                    200 => "OK",
                    403 => "Forbidden",
                    404 => "Not Found",
                    _ => "Error",
                };
                let head = format!(
                    "HTTP/1.1 {status} {reason}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}"), receiver)
    }

    fn release_json(tag: &str, html_url: &str) -> Vec<u8> {
        format!(r#"{{"tag_name":"{tag}","html_url":"{html_url}","draft":false}}"#).into_bytes()
    }

    #[test]
    fn fetch_latest_release_via_local_http() {
        let url = "https://github.com/njunyu/Strandcut/releases/tag/v0.1.2";
        let (base, requests) = serve_http(vec![(200, release_json("v0.1.2", url))]);
        let release = fetch_latest_release_from(&format!("{base}/releases/latest")).unwrap();
        assert_eq!(release.tag, "v0.1.2");
        assert_eq!(release.html_url, url);
        // GitHub requires a User-Agent; we send the app
        // name + version and ask for the JSON media type.
        let request = requests.recv().unwrap();
        assert!(
            request.contains(&format!(
                "user-agent: Strandcut/{}",
                env!("CARGO_PKG_VERSION")
            )) || request.contains(&format!(
                "User-Agent: Strandcut/{}",
                env!("CARGO_PKG_VERSION")
            )),
            "{request}"
        );
        assert!(request.contains("application/vnd.github+json"), "{request}");
    }

    #[test]
    fn fetch_latest_release_failure_modes_are_explicit() {
        // Rate limit / forbidden.
        let (base, _) = serve_http(vec![(403, b"rate limited".to_vec())]);
        let err = fetch_latest_release_from(&base).unwrap_err();
        assert!(err.contains("403"), "{err}");
        // No published release yet.
        let (base, _) = serve_http(vec![(404, b"not found".to_vec())]);
        let err = fetch_latest_release_from(&base).unwrap_err();
        assert!(err.contains("no published release"), "{err}");
        // Other HTTP status.
        let (base, _) = serve_http(vec![(500, b"boom".to_vec())]);
        let err = fetch_latest_release_from(&base).unwrap_err();
        assert!(err.contains("HTTP 500"), "{err}");
        // Malformed JSON body.
        let (base, _) = serve_http(vec![(200, b"not json".to_vec())]);
        let err = fetch_latest_release_from(&base).unwrap_err();
        assert!(err.contains("unrecognized update response"), "{err}");
        // Connection refused (bound-then-dropped port).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let err = fetch_latest_release_from(&format!("http://{addr}")).unwrap_err();
        assert!(err.contains("update check failed"), "{err}");
    }

    #[test]
    fn parse_latest_release_validates_fields() {
        let ok = parse_latest_release(
            r#"{"tag_name":"v0.2.0","html_url":"https://github.com/njunyu/Strandcut/releases/tag/v0.2.0","extra":1}"#,
        )
        .unwrap();
        assert_eq!(ok.tag, "v0.2.0");
        // Missing / wrong-typed fields.
        assert!(parse_latest_release("{}")
            .unwrap_err()
            .contains("missing tag_name"));
        assert!(parse_latest_release(r#"{"tag_name":"v0.2.0"}"#)
            .unwrap_err()
            .contains("missing html_url"));
        assert!(parse_latest_release(r#"{"tag_name":3,"html_url":"x"}"#).is_err());
        assert!(parse_latest_release(
            r#"{"tag_name":"  ","html_url":"https://github.com/njunyu/Strandcut/releases/tag/v0.2.0"}"#
        )
        .unwrap_err()
        .contains("empty tag_name"));
        // A release URL outside this repo is never opened.
        let err = parse_latest_release(
            r#"{"tag_name":"v0.2.0","html_url":"https://example.com/releases/tag/v0.2.0"}"#,
        )
        .unwrap_err();
        assert!(err.contains("unexpected release URL"), "{err}");
        assert!(parse_latest_release("[]").is_err());
    }
}
