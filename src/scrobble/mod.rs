//! Scrobbling services: Audioscrobbler 2.0 (Last.fm, Libre.fm) and ListenBrainz.
//!
//! Everything here is pure: request-parameter builders, URL builders and response parsers.
//! The HTTP exchange itself stays with the application (a blocking client with `Retry-After`
//! handling in aulos, async `reqwest` in orf), which feeds the parsers the status and body it
//! got. Queues, workers and caches are the application's too.

pub mod audioscrobbler;
pub mod listenbrainz;
pub mod loved;

use serde::{Deserialize, Serialize};

/// One finished (or now-playing) listen, in service-neutral form.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrobbleTrack {
    pub artist: String,
    pub title: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub album_artist: String,
    /// Track length in seconds (0 = unknown).
    #[serde(default)]
    pub duration_secs: u32,
    #[serde(default)]
    pub track_number: u32,
    /// Unix time (seconds) at which playback of the track started.
    #[serde(default)]
    pub timestamp: i64,
    /// MusicBrainz recording id (empty when unknown); lets the service match the listen exactly.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub recording_mbid: String,
    /// MusicBrainz release id (empty when unknown).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub release_mbid: String,
    /// MusicBrainz ids of the track's artists.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artist_mbids: Vec<String>,
}

/// The submitting application, sent to ListenBrainz as media player and submission client.
#[derive(Debug, Clone, Copy)]
pub struct Client<'a> {
    pub name: &'a str,
    pub version: &'a str,
}

/// Why a submission failed; drives the caller's retry policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// Network error or server trouble: keep the listens, retry later.
    Transient(String),
    /// Credentials missing, invalid or expired: keep the listens, ask to reconnect.
    Auth(String),
    /// The service refused the data itself: retrying cannot help.
    Rejected(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Transient(m) | Failure::Auth(m) | Failure::Rejected(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Failure {}

/// Why an answer could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    /// The body is not what the service documents.
    #[error("{0}")]
    Malformed(String),
    /// The service answered with an error of its own.
    #[error("{0}")]
    Service(String),
}

/// One listen a service reports (history import).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listen {
    pub artist: String,
    pub title: String,
    pub album: String,
    /// Unix seconds.
    pub timestamp: i64,
}

/// What a service reports as playing right now. Fields it lacks are empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NowPlaying {
    pub artist: String,
    pub title: String,
    pub album: String,
}

/// A JSON string field, trimmed; empty when absent.
pub(crate) fn text(value: &serde_json::Value, pointer: &str) -> String {
    value
        .pointer(pointer)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// A JSON number that a service may send as a string.
pub(crate) fn number(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse().ok())
}
