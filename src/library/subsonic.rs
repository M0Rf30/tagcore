//! OpenSubsonic token authentication and `startScan`.

use std::fmt::Write as _;

use md5::{Digest, Md5};

use crate::Error;
use crate::http::{self, Transport};

/// The API version spoken (token authentication needs 1.13 or later).
pub const API_VERSION: &str = "1.16.1";

/// A fresh random salt: 16 lowercase hex digits.
///
/// # Errors
/// If the system has no random source.
pub fn salt() -> Result<String, String> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|error| format!("no random salt: {error}"))?;
    Ok(hex(&bytes))
}

/// The authentication token for `salt`: `md5(password + salt)` as lowercase hex. The password
/// itself never goes on the wire.
#[must_use]
pub fn token(password: &str, salt: &str) -> String {
    hex(&Md5::digest(format!("{password}{salt}")))
}

/// The query parameters that authenticate `username` with a fresh salt:
/// `u=<name>&t=<token>&s=<salt>&v=1.16.1&c=<client>&f=json` (`username` and `client` are
/// percent-encoded).
///
/// # Errors
/// If no salt can be generated.
pub fn auth_query(username: &str, password: &str, client: &str) -> Result<String, String> {
    let salt = salt()?;
    Ok(format!(
        "u={}&t={}&s={salt}&v={API_VERSION}&c={}&f=json",
        http::encode_query(username),
        token(password, &salt),
        http::encode_query(client),
    ))
}

/// Calls `GET <base_url>/rest/startScan` with token authentication through `transport` and checks
/// `subsonic-response.status == "ok"`. `client` is sent as `c`. Not retried.
///
/// # Errors
/// The transport's message, `HTTP status <n>`, `not a Subsonic answer: ...`, or the server's own
/// error message.
pub fn start_scan(
    transport: &dyn Transport,
    base_url: &str,
    username: &str,
    password: &str,
    client: &str,
) -> Result<(), String> {
    let url = format!(
        "{}/rest/startScan?{}",
        base_url.trim().trim_end_matches('/'),
        auth_query(username, password, client)?
    );
    let response = transport.get(&url, &[]).map_err(|error| match error {
        Error::Http(message) => message,
        other => other.to_string(),
    })?;
    if !(200..300).contains(&response.status) {
        return Err(format!("HTTP status {}", response.status));
    }
    let body: serde_json::Value = serde_json::from_slice(&response.body)
        .map_err(|error| format!("not a Subsonic answer: {error}"))?;
    let text = |path: &str| body.pointer(path).and_then(serde_json::Value::as_str);
    if text("/subsonic-response/status") == Some("ok") {
        return Ok(());
    }
    Err(text("/subsonic-response/error/message")
        .unwrap_or("the server did not answer ok")
        .to_owned())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;
    use crate::http::{Headers, Response};

    struct Fake {
        status: u16,
        body: &'static str,
        urls: Mutex<Vec<String>>,
    }

    impl Fake {
        fn new(status: u16, body: &'static str) -> Self {
            Self {
                status,
                body,
                urls: Mutex::new(Vec::new()),
            }
        }
    }

    impl Transport for Fake {
        fn get(&self, url: &str, _headers: Headers<'_>) -> crate::Result<Response> {
            self.urls.lock().unwrap().push(url.to_owned());
            Ok(Response {
                status: self.status,
                content_type: "application/json".to_owned(),
                body: self.body.as_bytes().to_vec(),
            })
        }
        fn post_form(&self, _url: &str, _form: &[(&str, &str)]) -> crate::Result<Response> {
            unreachable!()
        }
    }

    fn params(url: &str) -> HashMap<String, String> {
        url.split_once('?')
            .unwrap()
            .1
            .split('&')
            .map(|pair| {
                let (k, v) = pair.split_once('=').unwrap();
                (k.to_owned(), v.to_owned())
            })
            .collect()
    }

    #[test]
    fn the_token_is_the_documented_md5() {
        // The example in the Subsonic API documentation.
        assert_eq!(
            token("sesame", "c19b2d"),
            "26719a1196d2a940705a59634eb18eab"
        );
    }

    #[test]
    fn a_scan_is_sent_with_a_salted_token() {
        let fake = Fake::new(200, r#"{"subsonic-response":{"status":"ok"}}"#);
        start_scan(&fake, "http://host:4533/", "al ice", "sesame", "orf").unwrap();
        let urls = fake.urls.lock().unwrap();
        assert!(
            urls[0].starts_with("http://host:4533/rest/startScan?"),
            "{}",
            urls[0]
        );
        let p = params(&urls[0]);
        assert_eq!(p["u"], "al%20ice");
        assert_eq!(p["v"], API_VERSION);
        assert_eq!(p["c"], "orf");
        assert_eq!(p["f"], "json");
        assert_eq!(p["s"].len(), 16);
        assert!(p["s"].chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(p["t"], token("sesame", &p["s"]));
        assert!(!urls[0].contains("sesame"));
    }

    #[test]
    fn two_requests_use_different_salts() {
        assert_ne!(salt().unwrap(), salt().unwrap());
    }

    #[test]
    fn a_failure_carries_the_servers_message() {
        let fake = Fake::new(
            200,
            r#"{"subsonic-response":{"status":"failed","error":{"code":40,"message":"Wrong username or password"}}}"#,
        );
        assert_eq!(
            start_scan(&fake, "http://h", "u", "p", "orf").unwrap_err(),
            "Wrong username or password"
        );
        assert_eq!(
            start_scan(&Fake::new(503, "{}"), "http://h", "u", "p", "orf").unwrap_err(),
            "HTTP status 503"
        );
        assert!(
            start_scan(&Fake::new(200, "<html>"), "http://h", "u", "p", "orf")
                .unwrap_err()
                .starts_with("not a Subsonic answer")
        );
    }
}
