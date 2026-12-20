//! The loved tracks of a ListenBrainz or Audioscrobbler user, newest first, read page by page.
//!
//! [`LovedFeed`] is the paging state: the caller asks it for the next URL, fetches it however
//! it likes (sync or async) and hands the parsed body back.

use serde_json::Value;

use super::audioscrobbler::{query_url, service_error, track_entries};
use super::{number, text};
use crate::http::encode_query;

/// A user name longer than this is not one.
const MAX_USER: usize = 128;
/// Pages read beyond the ones `limit` tracks need, for pages that add no track (entries without
/// metadata, duplicates). A service that never ends its pages is not followed for ever.
const EXTRA_PAGES: u32 = 20;

/// A track a user loved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LovedTrack {
    pub artist: String,
    pub title: String,
}

impl LovedTrack {
    /// What a search for the track looks for: `artist title`, whitespace collapsed.
    #[must_use]
    pub fn text(&self) -> String {
        format!("{} {}", self.artist, self.title)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// One page of loved tracks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LovedPage {
    /// The entries with an artist and a title.
    pub tracks: Vec<LovedTrack>,
    /// How many entries the page had.
    pub raw: usize,
    /// The page count the service reports (Audioscrobbler only).
    pub total_pages: Option<u32>,
}

fn track(artist: String, title: String) -> Option<LovedTrack> {
    (!artist.is_empty() && !title.is_empty()).then_some(LovedTrack { artist, title })
}

/// `GET /1/feedback/user/{user}/get-feedback`: a `feedback` array whose entries carry the
/// recording's `track_metadata`. Entries that metadata could not be found for, and hated ones
/// (`score` -1), are skipped.
pub fn parse_listenbrainz(body: &Value) -> LovedPage {
    let entries = body
        .get("feedback")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    LovedPage {
        raw: entries.len(),
        total_pages: None,
        tracks: entries
            .iter()
            .filter(|entry| entry.get("score").and_then(Value::as_i64) != Some(-1))
            .filter_map(|entry| {
                track(
                    text(entry, "/track_metadata/artist_name"),
                    text(entry, "/track_metadata/track_name"),
                )
            })
            .collect(),
    }
}

/// `user.getLovedTracks`: `lovedtracks.track`, an array (an object when there is one track),
/// each with a `name` and an `artist` that is an object with a `name` (or `#text`). An error
/// answer is `Err` with the service's message.
pub fn parse_audioscrobbler(body: &Value) -> Result<LovedPage, String> {
    if let Some((_, message)) = service_error(body) {
        return Err(message);
    }
    let entries = track_entries(body, "/lovedtracks/track");
    Ok(LovedPage {
        raw: entries.len(),
        total_pages: body
            .pointer("/lovedtracks/@attr/totalPages")
            .and_then(number)
            .map(|n| n as u32),
        tracks: entries
            .into_iter()
            .filter_map(|entry| {
                let artist = Some(text(entry, "/artist/name"))
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| text(entry, "/artist/#text"));
                track(artist, text(entry, "/name"))
            })
            .collect(),
    })
}

/// Which service a feed reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LovedService<'a> {
    /// The ListenBrainz API at this base URL.
    ListenBrainz(&'a str),
    /// An Audioscrobbler API (Last.fm, Libre.fm) at this URL, with this API key.
    Audioscrobbler { url: &'a str, key: &'a str },
}

/// Why a feed cannot be started.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FeedError {
    #[error("'{0}' is not a user name")]
    BadUser(String),
    #[error("no API key is set")]
    NoKey,
}

/// The paging state of one read of a user's loved tracks.
#[derive(Debug)]
pub struct LovedFeed<'a> {
    service: LovedService<'a>,
    user: String,
    limit: usize,
    per_page: u32,
    max_pages: u32,
    /// Entries the service sent so far, which is where ListenBrainz's next page starts.
    consumed: usize,
    page: u32,
    done: bool,
    tracks: Vec<LovedTrack>,
}

impl<'a> LovedFeed<'a> {
    /// A read of the user's `limit` newest loved tracks, at most `max_per_page` per request
    /// (ListenBrainz allows more than 100, Last.fm up to 1000).
    pub fn new(
        service: LovedService<'a>,
        user: &str,
        limit: u32,
        max_per_page: u32,
    ) -> Result<Self, FeedError> {
        let user = user.trim();
        if user.is_empty() || user.len() > MAX_USER || user.contains(char::is_control) {
            return Err(FeedError::BadUser(user.to_owned()));
        }
        if let LovedService::Audioscrobbler { key, .. } = service
            && key.trim().is_empty()
        {
            return Err(FeedError::NoKey);
        }
        let per_page = limit.clamp(1, max_per_page.max(1));
        Ok(Self {
            service,
            user: user.to_owned(),
            limit: limit as usize,
            per_page,
            max_pages: limit.div_ceil(per_page) + EXTRA_PAGES,
            consumed: 0,
            page: 1,
            done: limit == 0,
            tracks: Vec::new(),
        })
    }

    /// The URL of the next page to fetch; `None` once the feed is complete.
    pub fn next_url(&self) -> Option<String> {
        if self.done {
            return None;
        }
        Some(match self.service {
            LovedService::ListenBrainz(base) => format!(
                "{}/1/feedback/user/{}/get-feedback?score=1&metadata=true&count={}&offset={}",
                base.trim().trim_end_matches('/'),
                encode_query(&self.user),
                self.per_page,
                self.consumed,
            ),
            LovedService::Audioscrobbler { url, key } => query_url(
                url,
                "user.getLovedTracks",
                &[
                    ("user", &self.user),
                    ("api_key", key.trim()),
                    ("limit", &self.per_page.to_string()),
                    ("page", &self.page.to_string()),
                ],
            ),
        })
    }

    /// Takes the body fetched from [`next_url`](Self::next_url). `Err` is the service's own
    /// message for an error answer.
    pub fn accept(&mut self, body: &Value) -> Result<(), String> {
        let found = match self.service {
            LovedService::ListenBrainz(_) => parse_listenbrainz(body),
            LovedService::Audioscrobbler { .. } => parse_audioscrobbler(body)?,
        };
        for track in found.tracks {
            if !self.tracks.contains(&track) {
                self.tracks.push(track);
            }
        }
        // A short page, or the one the service calls the last, ends the feed.
        let last = found.raw < self.per_page as usize
            || found.total_pages.is_some_and(|total| self.page >= total);
        self.consumed += found.raw;
        self.page += 1;
        self.done = last || self.tracks.len() >= self.limit || self.page > self.max_pages;
        Ok(())
    }

    /// The tracks read so far, cut to the limit.
    pub fn into_tracks(mut self) -> Vec<LovedTrack> {
        self.tracks.truncate(self.limit);
        self.tracks
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn feedback(tracks: &[(&str, &str)]) -> Value {
        json!({"feedback": tracks.iter().map(|(artist, title)| json!({
            "score": 1,
            "track_metadata": {"artist_name": artist, "track_name": title}
        })).collect::<Vec<_>>()})
    }

    #[test]
    fn listenbrainz_skips_hated_and_unknown_entries_and_dedupes() {
        let mut feed = LovedFeed::new(
            LovedService::ListenBrainz("http://lb/"),
            "some one",
            100,
            100,
        )
        .unwrap();
        assert_eq!(
            feed.next_url().unwrap(),
            "http://lb/1/feedback/user/some%20one/get-feedback?score=1&metadata=true&count=100&offset=0"
        );
        feed.accept(&json!({"feedback": [
            {"score": 1, "track_metadata": {"artist_name": "Boards of Canada", "track_name": "Roygbiv"}},
            {"score": 1, "recording_mbid": "no metadata was found"},
            {"score": -1, "track_metadata": {"artist_name": "Hated", "track_name": "Song"}},
            {"score": 1, "track_metadata": {"artist_name": "  Boards of Canada ", "track_name": "Roygbiv"}},
            {"score": 1, "track_metadata": {"artist_name": "Aphex Twin", "track_name": "Xtal"}}
        ]}))
        .unwrap();
        // A short page is the last one.
        assert_eq!(feed.next_url(), None);
        let tracks = feed.into_tracks();
        assert_eq!(
            tracks.iter().map(LovedTrack::text).collect::<Vec<_>>(),
            ["Boards of Canada Roygbiv", "Aphex Twin Xtal"]
        );
    }

    #[test]
    fn listenbrainz_pages_advance_by_entries_seen_until_the_limit() {
        let first: Vec<(String, String)> = (0..100)
            .map(|n| ("Artist".to_owned(), format!("Song {n}")))
            .collect();
        let refs: Vec<(&str, &str)> = first
            .iter()
            .map(|(a, t)| (a.as_str(), t.as_str()))
            .collect();
        let mut feed =
            LovedFeed::new(LovedService::ListenBrainz("http://lb"), "alice", 150, 100).unwrap();
        feed.accept(&feedback(&refs)).unwrap();
        assert!(feed.next_url().unwrap().ends_with("count=100&offset=100"));
        feed.accept(&feedback(&[("Artist", "Last one")])).unwrap();
        assert_eq!(feed.next_url(), None);
        assert_eq!(feed.into_tracks().len(), 101);
    }

    #[test]
    fn the_limit_cuts_a_long_page() {
        let mut feed =
            LovedFeed::new(LovedService::ListenBrainz("http://lb"), "alice", 2, 100).unwrap();
        feed.accept(&feedback(&[("A", "One"), ("A", "Two"), ("A", "Three")]))
            .unwrap();
        assert_eq!(feed.next_url(), None);
        let tracks = feed.into_tracks();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].title, "One");
    }

    #[test]
    fn a_service_that_never_ends_is_not_followed_for_ever() {
        let mut feed =
            LovedFeed::new(LovedService::ListenBrainz("http://lb"), "alice", 1, 1).unwrap();
        let mut requests = 0;
        // Every page is full but adds no new track.
        while feed.next_url().is_some() {
            feed.accept(&feedback(&[("", "")])).unwrap();
            requests += 1;
            assert!(requests < 100);
        }
        assert_eq!(requests, 21, "the limit's one page plus the extra pages");
    }

    #[test]
    fn audioscrobbler_reads_names_and_one_track_objects() {
        let service = LovedService::Audioscrobbler {
            url: "http://x/2.0/",
            key: " k e y ",
        };
        let mut feed = LovedFeed::new(service, "rj", 100, 100).unwrap();
        assert_eq!(
            feed.next_url().unwrap(),
            "http://x/2.0/?method=user.getLovedTracks&user=rj&api_key=k%20e%20y&limit=100&page=1&format=json"
        );
        feed.accept(&json!({"lovedtracks": {"track": [
            {"name": "Idioteque", "artist": {"name": "Radiohead", "mbid": "m"}},
            {"name": "Everything In Its Right Place", "artist": {"#text": "Radiohead"}},
            {"name": "", "artist": {"name": "Nobody"}}
        ]}}))
        .unwrap();
        assert_eq!(
            feed.into_tracks()
                .iter()
                .map(LovedTrack::text)
                .collect::<Vec<_>>(),
            [
                "Radiohead Idioteque",
                "Radiohead Everything In Its Right Place"
            ]
        );

        let one = json!({"lovedtracks": {"track": {"name": "Only", "artist": {"name": "One"}},
            "@attr": {"totalPages": "1"}}});
        assert_eq!(parse_audioscrobbler(&one).unwrap().tracks.len(), 1);
        assert_eq!(parse_audioscrobbler(&one).unwrap().total_pages, Some(1));
    }

    #[test]
    fn audioscrobbler_stops_at_the_reported_last_page_even_when_it_is_full() {
        let service = LovedService::Audioscrobbler {
            url: "http://x/2.0/",
            key: "k",
        };
        let mut feed = LovedFeed::new(service, "rj", 100, 2).unwrap();
        let page = |n: u32| {
            json!({"lovedtracks": {
                "track": [
                    {"name": format!("a{n}"), "artist": {"name": "X"}},
                    {"name": format!("b{n}"), "artist": {"name": "X"}}],
                "@attr": {"totalPages": "2"}}})
        };
        feed.accept(&page(1)).unwrap();
        assert!(feed.next_url().unwrap().ends_with("page=2&format=json"));
        feed.accept(&page(2)).unwrap();
        assert_eq!(feed.next_url(), None);
        assert_eq!(feed.into_tracks().len(), 4);
    }

    #[test]
    fn an_audioscrobbler_error_is_its_message() {
        let service = LovedService::Audioscrobbler {
            url: "http://x/",
            key: "k",
        };
        let mut feed = LovedFeed::new(service, "ghost", 10, 100).unwrap();
        assert_eq!(
            feed.accept(&json!({"error": 6, "message": "User not found"}))
                .unwrap_err(),
            "User not found"
        );
    }

    #[test]
    fn a_feed_needs_a_user_name_and_for_audioscrobbler_a_key() {
        let no_key = LovedService::Audioscrobbler {
            url: "http://x/",
            key: "  ",
        };
        assert_eq!(
            LovedFeed::new(no_key, "rj", 10, 100).unwrap_err(),
            FeedError::NoKey
        );
        assert!(matches!(
            LovedFeed::new(LovedService::ListenBrainz("http://x"), "  ", 10, 100),
            Err(FeedError::BadUser(_))
        ));
        assert!(matches!(
            LovedFeed::new(LovedService::ListenBrainz("http://x"), "a\nb", 10, 100),
            Err(FeedError::BadUser(_))
        ));
    }
}
