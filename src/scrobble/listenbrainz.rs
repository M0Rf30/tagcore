//! ListenBrainz (`/1/submit-listens`, user-token auth).

use serde_json::{Value, json};

use super::{Client, Failure, Listen, NowPlaying, ReadError, ScrobbleTrack, number, text};
use crate::http::encode_query;

pub const DEFAULT_BASE_URL: &str = "https://api.listenbrainz.org";

/// ListenBrainz accepts up to 1000 listens per request; stay well below.
pub const MAX_BATCH: usize = 100;

/// The ListenBrainz server to talk to: the configured one (a self-hosted instance) without a
/// trailing slash, or listenbrainz.org when none is set.
pub fn base_url_or_default(configured: &str) -> String {
    match configured.trim().trim_end_matches('/') {
        "" => DEFAULT_BASE_URL.to_string(),
        url => url.to_string(),
    }
}

/// The `Authorization` header value of a user token.
pub fn authorization(token: &str) -> String {
    format!("Token {token}")
}

/// `POST` endpoint of [`playing_now_payload`] and [`listens_payload`].
pub fn submit_url(base_url: &str) -> String {
    format!("{base_url}/1/submit-listens")
}

/// `GET` endpoint of [`parse_validate_response`].
pub fn validate_token_url(base_url: &str) -> String {
    format!("{base_url}/1/validate-token")
}

/// `GET /1/user/{user}/{suffix}` (`listens?count=..`, `listen-count`, `playing-now`).
pub fn user_url(base_url: &str, user: &str, suffix: &str) -> String {
    format!("{base_url}/1/user/{}/{suffix}", encode_query(user))
}

/// One page of a user's listens, newest first: `count` of them older than `max_ts` (exclusive)
/// when given.
pub fn listens_url(base_url: &str, user: &str, count: u32, max_ts: Option<i64>) -> String {
    let mut suffix = format!("listens?count={count}");
    if let Some(ts) = max_ts {
        suffix.push_str(&format!("&max_ts={ts}"));
    }
    user_url(base_url, user, &suffix)
}

/// `track_metadata` object for one listen.
pub fn track_metadata(t: &ScrobbleTrack, client: Client<'_>) -> Value {
    let mut info = json!({
        "media_player": client.name,
        "submission_client": client.name,
        "submission_client_version": client.version,
    });
    if t.duration_secs > 0 {
        info["duration_ms"] = json!(u64::from(t.duration_secs) * 1000);
    }
    if t.track_number > 0 {
        info["tracknumber"] = json!(t.track_number);
    }
    // MusicBrainz ids let ListenBrainz match the listen exactly.
    if !t.recording_mbid.is_empty() {
        info["recording_mbid"] = json!(t.recording_mbid);
    }
    if !t.release_mbid.is_empty() {
        info["release_mbid"] = json!(t.release_mbid);
    }
    if !t.artist_mbids.is_empty() {
        info["artist_mbids"] = json!(t.artist_mbids);
    }
    let mut meta = json!({
        "artist_name": t.artist,
        "track_name": t.title,
        "additional_info": info,
    });
    if !t.album.is_empty() {
        meta["release_name"] = json!(t.album);
    }
    meta
}

/// Request body for a `playing_now` submission (no `listened_at`).
pub fn playing_now_payload(t: &ScrobbleTrack, client: Client<'_>) -> Value {
    json!({
        "listen_type": "playing_now",
        "payload": [{ "track_metadata": track_metadata(t, client) }],
    })
}

/// Request body for finished listens: `single` for one, `import` for a batch.
pub fn listens_payload(tracks: &[ScrobbleTrack], client: Client<'_>) -> Value {
    let listen_type = if tracks.len() == 1 {
        "single"
    } else {
        "import"
    };
    let payload: Vec<Value> = tracks
        .iter()
        .map(|t| {
            json!({
                "listened_at": t.timestamp,
                "track_metadata": track_metadata(t, client),
            })
        })
        .collect();
    json!({ "listen_type": listen_type, "payload": payload })
}

/// Maps a submission's HTTP response to a retry policy.
pub fn classify_response(status: u16, body: &str) -> Result<(), Failure> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| format!("HTTP {status}"));
    match status {
        401 | 403 => Err(Failure::Auth(detail)),
        // 408: the request timed out on the way, the same listens may pass next time. (413 stays
        // a refusal: the batch is retried listen by listen, which fits.)
        408 | 429 | 500..=599 => Err(Failure::Transient(detail)),
        400..=499 => Err(Failure::Rejected(detail)),
        _ => Err(Failure::Transient(detail)),
    }
}

/// The user name behind a `validate-token` answer.
pub fn parse_validate_response(status: u16, body: &str) -> Result<String, Failure> {
    let v: Value = serde_json::from_str(body)
        .map_err(|_| Failure::Transient(format!("unexpected response (HTTP {status})")))?;
    if v.get("valid").and_then(Value::as_bool) == Some(true) {
        return v
            .get("user_name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| Failure::Rejected("no user name in response".into()));
    }
    if status == 429 || status >= 500 {
        return Err(Failure::Transient(format!("HTTP {status}")));
    }
    Err(Failure::Auth("invalid token".into()))
}

/// Listens of a `GET /1/user/{user}/listens` response, plus the oldest `listened_at` seen and
/// the user's overall oldest listen (when given). Listens without artist or title are dropped.
pub fn parse_listens(v: &Value) -> (Vec<Listen>, Option<i64>, Option<i64>) {
    let payload = v.get("payload");
    let mut oldest: Option<i64> = None;
    let mut listens = Vec::new();
    if let Some(items) = payload
        .and_then(|p| p.get("listens"))
        .and_then(Value::as_array)
    {
        for item in items {
            let Some(ts) = item.get("listened_at").and_then(Value::as_i64) else {
                continue;
            };
            oldest = Some(oldest.map_or(ts, |o| o.min(ts)));
            let (artist, title) = (
                text(item, "/track_metadata/artist_name"),
                text(item, "/track_metadata/track_name"),
            );
            if artist.is_empty() || title.is_empty() {
                continue;
            }
            listens.push(Listen {
                artist,
                title,
                album: text(item, "/track_metadata/release_name"),
                timestamp: ts,
            });
        }
    }
    let user_oldest = payload
        .and_then(|p| p.get("oldest_listen_ts"))
        .and_then(Value::as_i64);
    (listens, oldest, user_oldest)
}

/// The count of a `listen-count` answer.
pub fn parse_listen_count(v: &Value) -> Option<u64> {
    number(v.pointer("/payload/count")?)
}

/// The track a `playing-now` answer reports: `Ok(None)` when nothing is playing.
pub fn parse_now_playing(body: &str) -> Result<Option<NowPlaying>, ReadError> {
    let json: Value =
        serde_json::from_str(body).map_err(|error| ReadError::Malformed(error.to_string()))?;
    let payload = json
        .get("payload")
        .ok_or_else(|| ReadError::Malformed("no payload in the answer".to_owned()))?;
    if payload.get("playing_now").and_then(Value::as_bool) != Some(true) {
        return Ok(None);
    }
    let Some(listen) = payload
        .get("listens")
        .and_then(Value::as_array)
        .and_then(|listens| listens.first())
    else {
        return Ok(None);
    };
    if listen.get("track_metadata").is_none() {
        return Ok(None);
    }
    Ok(Some(NowPlaying {
        artist: text(listen, "/track_metadata/artist_name"),
        title: text(listen, "/track_metadata/track_name"),
        album: text(listen, "/track_metadata/release_name"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIENT: Client<'static> = Client {
        name: "Aulos",
        version: "1.2.3",
    };

    fn t(title: &str, ts: i64) -> ScrobbleTrack {
        ScrobbleTrack {
            artist: "Artist".into(),
            title: title.into(),
            album: "Album".into(),
            duration_secs: 200,
            track_number: 2,
            timestamp: ts,
            ..ScrobbleTrack::default()
        }
    }

    #[test]
    fn single_listen_payload() {
        let p = listens_payload(&[t("Song", 1_700_000_000)], CLIENT);
        assert_eq!(p["listen_type"], "single");
        let l = &p["payload"][0];
        assert_eq!(l["listened_at"], 1_700_000_000);
        assert_eq!(l["track_metadata"]["artist_name"], "Artist");
        assert_eq!(l["track_metadata"]["track_name"], "Song");
        assert_eq!(l["track_metadata"]["release_name"], "Album");
        let info = &l["track_metadata"]["additional_info"];
        assert_eq!(info["duration_ms"], 200_000);
        assert_eq!(info["media_player"], "Aulos");
        assert_eq!(info["submission_client_version"], "1.2.3");
    }

    #[test]
    fn batch_uses_import_and_playing_now_has_no_timestamp() {
        let p = listens_payload(&[t("A", 1), t("B", 2)], CLIENT);
        assert_eq!(p["listen_type"], "import");
        assert_eq!(p["payload"].as_array().unwrap().len(), 2);
        let p = playing_now_payload(&t("Song", 5), CLIENT);
        assert_eq!(p["listen_type"], "playing_now");
        assert!(p["payload"][0].get("listened_at").is_none());
    }

    #[test]
    fn optional_fields_ride_along_only_when_known() {
        let mut tr = t("Song", 1);
        tr.album.clear();
        let meta = track_metadata(&tr, CLIENT);
        assert!(meta.get("release_name").is_none());
        assert!(meta["additional_info"].get("recording_mbid").is_none());
        tr.recording_mbid = "rec".into();
        tr.release_mbid = "rel".into();
        tr.artist_mbids = vec!["a1".into(), "a2".into()];
        let info = &track_metadata(&tr, CLIENT)["additional_info"];
        assert_eq!(info["recording_mbid"], "rec");
        assert_eq!(info["release_mbid"], "rel");
        assert_eq!(info["artist_mbids"][1], "a2");
    }

    #[test]
    fn the_configured_server_replaces_the_default() {
        assert_eq!(base_url_or_default(""), DEFAULT_BASE_URL);
        assert_eq!(base_url_or_default("  "), DEFAULT_BASE_URL);
        assert_eq!(
            base_url_or_default(" https://lb.example.org/ "),
            "https://lb.example.org"
        );
    }

    #[test]
    fn urls() {
        assert_eq!(
            listens_url("https://lb", "a b", 100, Some(7)),
            "https://lb/1/user/a%20b/listens?count=100&max_ts=7"
        );
        assert_eq!(submit_url("https://lb"), "https://lb/1/submit-listens");
        assert_eq!(authorization("tok"), "Token tok");
    }

    #[test]
    fn response_classification() {
        assert!(classify_response(200, "{}").is_ok());
        assert!(matches!(
            classify_response(408, ""),
            Err(Failure::Transient(_))
        ));
        assert!(matches!(
            classify_response(401, r#"{"error":"Invalid authorization token."}"#),
            Err(Failure::Auth(_))
        ));
        assert!(matches!(
            classify_response(429, ""),
            Err(Failure::Transient(_))
        ));
        assert!(matches!(
            classify_response(503, ""),
            Err(Failure::Transient(_))
        ));
        assert!(matches!(
            classify_response(400, r#"{"error":"bad payload"}"#),
            Err(Failure::Rejected(m)) if m == "bad payload"
        ));
    }

    #[test]
    fn token_validation_parsing() {
        assert_eq!(
            parse_validate_response(
                200,
                r#"{"code":200,"message":"Token valid.","valid":true,"user_name":"alice"}"#
            ),
            Ok("alice".to_string())
        );
        assert!(matches!(
            parse_validate_response(200, r#"{"code":200,"valid":false}"#),
            Err(Failure::Auth(_))
        ));
        assert!(matches!(
            parse_validate_response(500, "oops"),
            Err(Failure::Transient(_))
        ));
    }

    #[test]
    fn listens_are_parsed_with_their_bounds() {
        let v = json!({"payload": {
        "count": 3, "oldest_listen_ts": 100,
        "listens": [
            {"listened_at": 300, "track_metadata": {
                "artist_name": "A", "track_name": "T", "release_name": "R"}},
            {"listened_at": 200, "track_metadata": {"artist_name": "B", "track_name": "U"}},
            {"listened_at": 150, "track_metadata": {"artist_name": "", "track_name": "V"}},
        ]}});
        let (listens, oldest, user_oldest) = parse_listens(&v);
        assert_eq!(listens.len(), 2, "listen without artist is dropped");
        assert_eq!(listens[0].album, "R");
        assert_eq!(listens[1].album, "");
        assert_eq!(oldest, Some(150));
        assert_eq!(user_oldest, Some(100));
        assert_eq!(parse_listens(&json!({})).1, None);
        assert_eq!(
            parse_listen_count(&json!({"payload": {"count": 12}})),
            Some(12)
        );
    }

    #[test]
    fn playing_now_is_read() {
        let body = r#"{"payload":{"playing_now":true,"listens":[{"track_metadata":
            {"artist_name":"Radiohead","track_name":"Idioteque","release_name":"Kid A"}}]}}"#;
        assert_eq!(
            parse_now_playing(body).unwrap(),
            Some(NowPlaying {
                artist: "Radiohead".into(),
                title: "Idioteque".into(),
                album: "Kid A".into()
            })
        );
        assert_eq!(
            parse_now_playing(r#"{"payload":{"playing_now":false,"listens":[]}}"#).unwrap(),
            None
        );
        assert!(matches!(
            parse_now_playing("{}"),
            Err(ReadError::Malformed(_))
        ));
    }
}
