//! Audioscrobbler 2.0, shared by Last.fm and Libre.fm (and other GNU FM servers).

use md5::Digest;
use serde_json::Value;

use super::{Failure, Listen, NowPlaying, ReadError, ScrobbleTrack, number, text};
use crate::http::encode_query;

pub const LASTFM_ENDPOINT: &str = "https://ws.audioscrobbler.com/2.0/";
pub const LIBREFM_ENDPOINT: &str = "https://libre.fm/2.0/";
pub const LASTFM_AUTH_URL: &str = "https://www.last.fm/api/auth/";
pub const LIBREFM_AUTH_URL: &str = "https://libre.fm/api/auth/";

/// Libre.fm accepts any 32-character key, so a fixed placeholder is used.
pub const LIBREFM_API_KEY: &str = "a05b1c9d3e7f4a62b8d0c5e1f9a3b7d4";
/// Libre.fm signs with this value as the shared secret.
pub const LIBREFM_API_SECRET: &str = "a05b1c9d3e7f4a62b8d0c5e1f9a3b7d4";

/// Maximum listens per `track.scrobble` call.
pub const MAX_BATCH: usize = 50;

/// URL the user must visit to authorise `token` (`auth_url` is [`LASTFM_AUTH_URL`] or
/// [`LIBREFM_AUTH_URL`]).
pub fn auth_page_url(auth_url: &str, api_key: &str, token: &str) -> String {
    format!(
        "{auth_url}?api_key={}&token={}",
        encode_query(api_key),
        encode_query(token)
    )
}

/// The `api_sig` of `params`: every parameter except `format`, `callback` and `api_sig`, sorted
/// by name, concatenated as `name` + `value`, followed by the shared secret, MD5-hashed (UTF-8,
/// lowercase hex).
pub fn api_sig(params: &[(String, String)], secret: &str) -> String {
    let mut sorted: Vec<&(String, String)> = params
        .iter()
        .filter(|(k, _)| k != "format" && k != "callback" && k != "api_sig")
        .collect();
    sorted.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut buf = String::new();
    for (k, v) in sorted {
        buf.push_str(k);
        buf.push_str(v);
    }
    buf.push_str(secret);
    hex(&md5::Md5::digest(buf.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `application/x-www-form-urlencoded` encoding of `params`.
pub fn encode_form(params: &[(String, String)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{}={}", encode_query(k), encode_query(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// The final form body of a signed call: `params` + `method` + `api_key` (+ `sk`), signed, then
/// `format=json` appended (it is deliberately not part of the signature).
pub fn signed_form(
    method: &str,
    api_key: &str,
    api_secret: &str,
    session_key: Option<&str>,
    mut params: Vec<(String, String)>,
) -> Vec<(String, String)> {
    params.push(("method".into(), method.into()));
    params.push(("api_key".into(), api_key.into()));
    if let Some(sk) = session_key {
        params.push(("sk".into(), sk.into()));
    }
    let sig = api_sig(&params, api_secret);
    params.push(("api_sig".into(), sig));
    params.push(("format".into(), "json".into()));
    params
}

/// The URL of an unsigned (public) call: `endpoint?method=..&<params>&format=json`. Parameters
/// with an empty value are left out.
pub fn query_url(endpoint: &str, method: &str, params: &[(&str, &str)]) -> String {
    let mut url = format!("{}?method={}", endpoint.trim(), encode_query(method));
    for (key, value) in params.iter().filter(|(_, value)| !value.is_empty()) {
        url.push('&');
        url.push_str(&encode_query(key));
        url.push('=');
        url.push_str(&encode_query(value));
    }
    url.push_str("&format=json");
    url
}

/// URL of a paged `user.getRecentTracks` call (the key is left out when empty: Libre.fm needs
/// none).
pub fn recent_tracks_url(
    endpoint: &str,
    api_key: &str,
    user: &str,
    page: u32,
    limit: u32,
) -> String {
    query_url(
        endpoint,
        "user.getRecentTracks",
        &[
            ("user", user),
            ("api_key", api_key),
            ("limit", &limit.to_string()),
            ("page", &page.to_string()),
        ],
    )
}

/// Maps an Audioscrobbler error code to a retry policy.
pub fn classify_error_code(code: i64, message: &str) -> Failure {
    let msg = format!("{message} (code {code})");
    match code {
        // Auth failed, invalid session key, invalid API key, invalid method signature (a wrong
        // API secret), token problems, suspended API key, login required. Settling these would
        // drop the queued listens.
        4 | 9 | 10 | 13 | 14 | 15 | 17 | 26 => Failure::Auth(msg),
        // Operation failed, service offline / temporarily unavailable, rate limit.
        8 | 11 | 16 | 29 => Failure::Transient(msg),
        _ => Failure::Rejected(msg),
    }
}

/// The error a JSON answer carries: Last.fm sends `{"error": 6, "message": "..."}`, other
/// servers an object under `error`. Returns the code (when it is a number) and the message.
pub fn service_error(v: &Value) -> Option<(Option<i64>, String)> {
    let error = v.get("error")?;
    let code = error
        .as_i64()
        .or_else(|| error.get("code").and_then(Value::as_i64));
    let message = v
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error.get("#text").and_then(Value::as_str))
        .unwrap_or("the service reported an error");
    Some((code, message.to_owned()))
}

/// Interprets an HTTP response from an Audioscrobbler endpoint.
pub fn parse_response(status: u16, body: &str) -> Result<Value, Failure> {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        if let Some((code, message)) = service_error(&v) {
            return Err(match code {
                Some(code) => classify_error_code(code, &message),
                None => Failure::Rejected(message),
            });
        }
        if (200..300).contains(&status) {
            return Ok(v);
        }
    } else if (200..300).contains(&status) {
        // Some GNU FM deployments ignore `format=json` and answer in XML.
        if body.contains("status=\"ok\"") {
            return Ok(Value::Null);
        }
        if let Some(code) = xml_error_code(body) {
            return Err(classify_error_code(code, "request failed"));
        }
    }
    if matches!(status, 408 | 429) || status >= 500 {
        return Err(Failure::Transient(format!("HTTP {status}")));
    }
    if status == 401 || status == 403 {
        return Err(Failure::Auth(format!("HTTP {status}")));
    }
    Err(Failure::Transient(format!(
        "unexpected response (HTTP {status})"
    )))
}

fn xml_error_code(body: &str) -> Option<i64> {
    let idx = body.find("<error code=\"")? + "<error code=\"".len();
    let rest = &body[idx..];
    rest[..rest.find('"')?].parse().ok()
}

fn push_optional(p: &mut Vec<(String, String)>, suffix: &str, t: &ScrobbleTrack) {
    let k = |name: &str| format!("{name}{suffix}");
    if !t.album.is_empty() {
        p.push((k("album"), t.album.clone()));
    }
    if !t.album_artist.is_empty() && t.album_artist != t.artist {
        p.push((k("albumArtist"), t.album_artist.clone()));
    }
    if t.track_number > 0 {
        p.push((k("trackNumber"), t.track_number.to_string()));
    }
    if t.duration_secs > 0 {
        p.push((k("duration"), t.duration_secs.to_string()));
    }
    if !t.recording_mbid.is_empty() {
        p.push((k("mbid"), t.recording_mbid.clone()));
    }
}

/// Parameters of a `track.updateNowPlaying` call.
pub fn now_playing_params(t: &ScrobbleTrack) -> Vec<(String, String)> {
    let mut p = vec![
        ("artist".to_string(), t.artist.clone()),
        ("track".to_string(), t.title.clone()),
    ];
    push_optional(&mut p, "", t);
    p
}

/// Parameters of a batched `track.scrobble` call (`name[i]` style).
pub fn scrobble_params(tracks: &[ScrobbleTrack]) -> Vec<(String, String)> {
    let mut p = Vec::new();
    for (i, t) in tracks.iter().enumerate() {
        let suffix = format!("[{i}]");
        p.push((format!("artist{suffix}"), t.artist.clone()));
        p.push((format!("track{suffix}"), t.title.clone()));
        p.push((format!("timestamp{suffix}"), t.timestamp.to_string()));
        push_optional(&mut p, &suffix, t);
    }
    p
}

/// Parameters of `track.love` / `track.unlove`.
pub fn love_params(artist: &str, title: &str) -> Vec<(String, String)> {
    vec![
        ("artist".into(), artist.into()),
        ("track".into(), title.into()),
    ]
}

/// The request token of `auth.getToken`.
pub fn parse_token(v: &Value) -> Result<String, Failure> {
    v.get("token")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| Failure::Rejected("no token in response".into()))
}

/// `(user name, session key)` of `auth.getSession`.
pub fn parse_session(v: &Value) -> Result<(String, String), Failure> {
    let session = v.get("session");
    let name = session.and_then(|s| s.get("name")).and_then(Value::as_str);
    let key = session.and_then(|s| s.get("key")).and_then(Value::as_str);
    match (name, key) {
        (Some(n), Some(k)) => Ok((n.to_string(), k.to_string())),
        _ => Err(Failure::Rejected("no session in response".into())),
    }
}

/// The track entries of `container.track`: an array, or a bare object when there is one.
pub(crate) fn track_entries<'a>(v: &'a Value, pointer: &str) -> Vec<&'a Value> {
    match v.pointer(pointer) {
        Some(Value::Array(entries)) => entries.iter().collect(),
        Some(single @ Value::Object(_)) => vec![single],
        _ => Vec::new(),
    }
}

/// The artist / album text of a track entry (`{"#text": ..}`, or `{"name": ..}`).
fn name_of(value: Option<&Value>) -> String {
    value
        .and_then(|x| x.get("#text").or_else(|| x.get("name")))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// Listens, total page count and total listen count of a `user.getRecentTracks` response. The
/// "now playing" entry (no date) is skipped; a single-track page arrives as a bare object.
pub fn parse_recent_tracks(v: &Value) -> (Vec<Listen>, u32, Option<u64>) {
    let attr = v.pointer("/recenttracks/@attr");
    let num = |key: &str| attr.and_then(|a| a.get(key)).and_then(number);
    let total_pages = num("totalPages").unwrap_or(1) as u32;
    let listens = track_entries(v, "/recenttracks/track")
        .into_iter()
        .filter_map(|t| {
            let ts = t
                .get("date")
                .and_then(|d| d.get("uts"))
                .and_then(|u| u.as_i64().or_else(|| u.as_str()?.trim().parse().ok()))?;
            let title = t.get("name")?.as_str()?.to_string();
            let artist = name_of(t.get("artist"));
            (!artist.is_empty() && !title.is_empty()).then(|| Listen {
                artist,
                title,
                album: name_of(t.get("album")),
                timestamp: ts,
            })
        })
        .collect();
    (listens, total_pages, num("total"))
}

/// The track a `user.getRecentTracks` answer (`limit=1`) says is playing now: `Ok(None)` unless
/// the newest entry carries `@attr.nowplaying == "true"`.
pub fn parse_now_playing(body: &str) -> Result<Option<NowPlaying>, ReadError> {
    let json: Value =
        serde_json::from_str(body).map_err(|error| ReadError::Malformed(error.to_string()))?;
    if let Some((code, message)) = service_error(&json) {
        return Err(ReadError::Service(match code {
            Some(code) => format!("{message} (error code {code})"),
            None => message,
        }));
    }
    let tracks = json
        .get("recenttracks")
        .and_then(|recent| recent.get("track"))
        .ok_or_else(|| ReadError::Malformed("no recent tracks in the answer".to_owned()))?;
    // Usually a list with one track; now and then the track itself.
    let track = match tracks {
        Value::Array(list) => list.first(),
        other => Some(other),
    };
    let Some(track) = track else {
        return Ok(None);
    };
    let playing = track
        .get("@attr")
        .and_then(|attr| attr.get("nowplaying"))
        .and_then(Value::as_str)
        == Some("true");
    if !playing {
        return Ok(None);
    }
    Ok(Some(NowPlaying {
        artist: text(track, "/artist/#text"),
        title: text(track, "/name"),
        album: text(track, "/album/#text"),
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn t() -> ScrobbleTrack {
        ScrobbleTrack {
            artist: "Björk".into(),
            title: "Hunter".into(),
            album: "Homogenic".into(),
            album_artist: "Björk".into(),
            duration_secs: 255,
            track_number: 3,
            timestamp: 1_700_000_000,
            ..ScrobbleTrack::default()
        }
    }

    fn get<'a>(form: &'a [(String, String)], k: &str) -> Option<&'a str> {
        form.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }

    fn md5_hex(bytes: &[u8]) -> String {
        hex(&md5::Md5::digest(bytes))
    }

    fn p(k: &str, v: &str) -> (String, String) {
        (k.to_string(), v.to_string())
    }

    #[test]
    fn signature_is_md5_of_the_sorted_concatenation_without_format() {
        let params = [p("method", "auth.getToken"), p("api_key", "xxx")];
        let expected = md5_hex(b"api_keyxxxmethodauth.getTokensecret");
        assert_eq!(api_sig(&params, "secret"), expected);
        let noisy = [
            p("api_key", "xxx"),
            p("format", "json"),
            p("method", "auth.getToken"),
            p("callback", "cb"),
            p("api_sig", "stale"),
        ];
        assert_eq!(api_sig(&noisy, "secret"), expected);
        assert_eq!(api_sig(&[], ""), "d41d8cd98f00b204e9800998ecf8427e");
    }

    #[test]
    fn indexed_params_sort_bytewise_and_utf8_is_hashed_as_utf8() {
        let params = [
            p("track[1]", "b"),
            p("artist[0]", "a"),
            p("track[0]", "c"),
            p("artist[1]", "d"),
        ];
        let expected = md5_hex(b"artist[0]aartist[1]dtrack[0]ctrack[1]bS");
        assert_eq!(api_sig(&params, "S"), expected);
        assert_eq!(
            api_sig(&[p("artist", "Björk")], "S"),
            md5_hex("artistBjörkS".as_bytes())
        );
    }

    #[test]
    fn signed_form_signs_everything_but_format() {
        let form = signed_form(
            "track.love",
            "KEY",
            "SECRET",
            Some("SK"),
            love_params("A", "T"),
        );
        let expected = md5_hex(b"api_keyKEYartistAmethodtrack.loveskSKtrackTSECRET");
        assert_eq!(get(&form, "api_sig"), Some(expected.as_str()));
        assert_eq!(get(&form, "format"), Some("json"));
        assert_eq!(get(&form, "sk"), Some("SK"));
    }

    #[test]
    fn scrobble_batch_is_indexed() {
        let mut second = t();
        second.title = "Joga".into();
        second.album_artist = String::new();
        let p = scrobble_params(&[t(), second]);
        assert_eq!(get(&p, "artist[0]"), Some("Björk"));
        assert_eq!(get(&p, "track[1]"), Some("Joga"));
        assert_eq!(get(&p, "timestamp[1]"), Some("1700000000"));
        assert_eq!(get(&p, "trackNumber[0]"), Some("3"));
        assert_eq!(get(&p, "duration[0]"), Some("255"));
        // An album artist equal to the artist, or empty, is omitted.
        assert_eq!(get(&p, "albumArtist[0]"), None);
        assert_eq!(get(&p, "albumArtist[1]"), None);
        assert_eq!(get(&p, "mbid[0]"), None);
        let mut with_id = t();
        with_id.recording_mbid = "rec-id".into();
        assert_eq!(
            get(&scrobble_params(&[with_id.clone()]), "mbid[0]"),
            Some("rec-id")
        );
        assert_eq!(get(&now_playing_params(&with_id), "mbid"), Some("rec-id"));
    }

    #[test]
    fn now_playing_has_duration_but_no_timestamp() {
        let p = now_playing_params(&t());
        assert_eq!(get(&p, "duration"), Some("255"));
        assert_eq!(get(&p, "timestamp"), None);
        assert_eq!(get(&p, "album"), Some("Homogenic"));
    }

    #[test]
    fn error_codes_map_to_policies() {
        assert!(matches!(classify_error_code(9, "x"), Failure::Auth(_)));
        assert!(matches!(classify_error_code(26, "x"), Failure::Auth(_)));
        assert!(matches!(classify_error_code(13, "x"), Failure::Auth(_)));
        assert!(matches!(
            classify_error_code(29, "x"),
            Failure::Transient(_)
        ));
        assert!(matches!(
            classify_error_code(16, "x"),
            Failure::Transient(_)
        ));
        assert!(matches!(classify_error_code(6, "x"), Failure::Rejected(_)));
    }

    #[test]
    fn response_parsing() {
        assert!(parse_response(200, r#"{"scrobbles":{"@attr":{"accepted":1}}}"#).is_ok());
        assert!(matches!(
            parse_response(403, r#"{"error":9,"message":"Invalid session key"}"#),
            Err(Failure::Auth(_))
        ));
        assert!(matches!(
            parse_response(503, "<html>down</html>"),
            Err(Failure::Transient(_))
        ));
        assert!(matches!(parse_response(401, "nope"), Err(Failure::Auth(_))));
        assert!(parse_response(200, r#"<lfm status="ok"></lfm>"#).is_ok());
        assert!(matches!(
            parse_response(
                200,
                r#"<lfm status="failed"><error code="9">bad</error></lfm>"#
            ),
            Err(Failure::Auth(_))
        ));
    }

    #[test]
    fn form_encoding_escapes_reserved_characters() {
        let body = encode_form(&[
            ("artist[0]".into(), "Simon & Garfunkel".into()),
            ("track[0]".into(), "50% = ü".into()),
        ]);
        assert_eq!(
            body,
            "artist%5B0%5D=Simon%20%26%20Garfunkel&track%5B0%5D=50%25%20%3D%20%C3%BC"
        );
    }

    #[test]
    fn urls_are_encoded() {
        assert_eq!(
            auth_page_url(LASTFM_AUTH_URL, "k e", "tok"),
            "https://www.last.fm/api/auth/?api_key=k%20e&token=tok"
        );
        assert_eq!(
            recent_tracks_url(LIBREFM_ENDPOINT, "", "a b", 2, 200),
            "https://libre.fm/2.0/?method=user.getRecentTracks&user=a%20b&limit=200&page=2&format=json"
        );
        assert!(recent_tracks_url(LASTFM_ENDPOINT, "key", "u", 1, 1).contains("&api_key=key&"));
    }

    #[test]
    fn session_and_token_are_read() {
        assert_eq!(parse_token(&json!({"token": "t"})).unwrap(), "t");
        assert!(parse_token(&json!({})).is_err());
        assert_eq!(
            parse_session(&json!({"session": {"name": "n", "key": "k"}})).unwrap(),
            ("n".to_string(), "k".to_string())
        );
        assert!(parse_session(&json!({"session": {"name": "n"}})).is_err());
    }

    #[test]
    fn recent_tracks_skip_now_playing_and_read_string_numbers() {
        let v = json!({"recenttracks": {
        "@attr": {"page": "1", "totalPages": "7", "total": "1234"},
        "track": [
            {"name": "Live", "artist": {"#text": "A"}, "album": {"#text": "X"},
             "@attr": {"nowplaying": "true"}},
            {"name": "Done", "artist": {"#text": "B"}, "album": {"#text": ""},
             "date": {"uts": "1700000000", "#text": "14 Nov 2023"}},
        ]}});
        let (listens, pages, total) = parse_recent_tracks(&v);
        assert_eq!((pages, total), (7, Some(1234)));
        assert_eq!(listens.len(), 1);
        assert_eq!(listens[0].timestamp, 1_700_000_000);
        assert_eq!(listens[0].artist, "B");

        let single = json!({"recenttracks": {"track": {
            "name": "Solo", "artist": {"#text": "C"}, "date": {"uts": "5"}}}});
        let (listens, pages, total) = parse_recent_tracks(&single);
        assert_eq!((listens.len(), pages, total), (1, 1, None));
    }

    #[test]
    fn now_playing_is_the_flagged_newest_entry() {
        let playing = r##"{"recenttracks":{"track":[
            {"name":"Idioteque","artist":{"#text":"Radiohead"},"album":{"#text":"Kid A"},"@attr":{"nowplaying":"true"}},
            {"name":"Old","artist":{"#text":"X"},"album":{"#text":""}}]}}"##;
        assert_eq!(
            parse_now_playing(playing).unwrap(),
            Some(NowPlaying {
                artist: "Radiohead".into(),
                title: "Idioteque".into(),
                album: "Kid A".into()
            })
        );
        let idle = r##"{"recenttracks":{"track":[{"name":"Old","artist":{"#text":"X"}}]}}"##;
        assert_eq!(parse_now_playing(idle).unwrap(), None);
        assert_eq!(
            parse_now_playing(r#"{"recenttracks":{"track":[]}}"#).unwrap(),
            None
        );
        assert!(matches!(
            parse_now_playing(r#"{"error":6,"message":"User not found"}"#),
            Err(ReadError::Service(m)) if m == "User not found (error code 6)"
        ));
        assert!(matches!(
            parse_now_playing("{}"),
            Err(ReadError::Malformed(_))
        ));
        assert!(matches!(
            parse_now_playing("<"),
            Err(ReadError::Malformed(_))
        ));
    }
}
