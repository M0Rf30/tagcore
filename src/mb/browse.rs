//! Paged browse requests of the MusicBrainz web service, an artist's releases, and reading
//! an MBID from text a user pasted.

use std::cmp::Ordering;

use serde_json::Value;

use crate::Result;
use crate::http;

use super::{is_mbid, ws_base};

/// Entries per page of a browse request.
const BROWSE_LIMIT: usize = 100;

/// A release of an artist (see [`artist_releases`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistRelease {
    pub mbid: String,
    pub title: String,
    pub artist: String,
    /// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`; empty when unknown.
    pub date: String,
}

/// The host of a `scheme://host[:port]` origin.
fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?.split(':').next()?;
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Whether `host` is musicbrainz.org or one of its subdomains.
#[must_use]
pub fn is_musicbrainz_host(host: &str) -> bool {
    host == "musicbrainz.org" || host.ends_with(".musicbrainz.org")
}

/// Whether the `scheme://host[:port]` origin is MusicBrainz's own (which asks for at most
/// one request per second; a mirror or a test server does not).
#[must_use]
pub fn is_official(origin: &str) -> bool {
    host_of(origin).is_some_and(|host| is_musicbrainz_host(&host))
}

/// The MBID in `input`: a bare MBID, or a musicbrainz.org URL that holds one.
#[must_use]
pub fn parse_mbid(input: &str) -> Option<String> {
    let input = input.trim();
    if is_mbid(input) {
        return Some(input.to_ascii_lowercase());
    }
    let rest = input
        .strip_prefix("https://")
        .or_else(|| input.strip_prefix("http://"))?;
    let (_, path) = rest.split_once('/')?;
    if !is_musicbrainz_host(&host_of(rest)?) {
        return None;
    }
    path.split(['/', '?', '#'])
        .find(|segment| is_mbid(segment))
        .map(str::to_ascii_lowercase)
}

/// Every entry of a paged browse request: `query` is the request after `/ws/2/`, without
/// paging parameters; `key` the array of the answer and `count` its total.
pub fn browse(query: &str, key: &str, count: &str) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    loop {
        let url = format!(
            "{}/{query}&limit={BROWSE_LIMIT}&offset={}&fmt=json",
            ws_base(),
            items.len()
        );
        let json = http::mb_get_json(&url)?;
        let page = json
            .get(key)
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        items.extend(page.iter().cloned());
        let total = json
            .get(count)
            .and_then(Value::as_u64)
            .and_then(|total| usize::try_from(total).ok())
            .unwrap_or(0);
        if page.is_empty() || items.len() >= total {
            return Ok(items);
        }
    }
}

/// The string at JSON pointer `path`.
fn text<'a>(json: &'a Value, path: &str) -> Option<&'a str> {
    json.pointer(path).and_then(Value::as_str)
}

/// Oldest first; releases without a date last. Dates are `YYYY`, `YYYY-MM` or `YYYY-MM-DD`,
/// so text order is date order.
fn by_date(a: &ArtistRelease, b: &ArtistRelease) -> Ordering {
    a.date
        .is_empty()
        .cmp(&b.date.is_empty())
        .then_with(|| a.date.cmp(&b.date))
}

/// An artist credit as one string: each name followed by its join phrase.
fn credit_text(credit: &Value) -> String {
    credit
        .as_array()
        .into_iter()
        .flatten()
        .map(|part| {
            let name = text(part, "/name")
                .or_else(|| text(part, "/artist/name"))
                .unwrap_or_default();
            format!("{name}{}", text(part, "/joinphrase").unwrap_or_default())
        })
        .collect()
}

/// The earliest official release of a release group; releases without a date come last.
pub fn earliest_official(group: &str) -> Result<Option<ArtistRelease>> {
    let query = format!(
        "release?release-group={}&status=official&inc=artist-credits",
        http::encode_query(group)
    );
    let releases = browse(&query, "releases", "release-count")?;
    Ok(releases
        .iter()
        .filter_map(|release| {
            Some(ArtistRelease {
                mbid: text(release, "/id")?.to_owned(),
                title: text(release, "/title").unwrap_or_default().to_owned(),
                artist: release
                    .get("artist-credit")
                    .map(credit_text)
                    .unwrap_or_default(),
                date: text(release, "/date").unwrap_or_default().to_owned(),
            })
        })
        // The first of equal dates wins.
        .min_by(by_date))
}

/// One release per release group of the artist whose primary type is in `types`
/// (case-insensitive), with no secondary type (no live albums, compilations, …): the earliest
/// official release of each group. Oldest first.
pub fn artist_releases(artist_mbid: &str, types: &[String]) -> Result<Vec<ArtistRelease>> {
    let wanted: Vec<String> = types
        .iter()
        .map(|kind| kind.trim().to_lowercase())
        .filter(|kind| !kind.is_empty())
        .collect();
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let query = format!(
        "release-group?artist={}&type={}",
        http::encode_query(artist_mbid.trim()),
        http::encode_query(&wanted.join("|"))
    );
    let mut releases = Vec::new();
    for group in browse(&query, "release-groups", "release-group-count")? {
        let primary = text(&group, "/primary-type").unwrap_or_default();
        let plain = group
            .get("secondary-types")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty);
        let Some(id) = text(&group, "/id") else {
            continue;
        };
        if plain && wanted.contains(&primary.to_lowercase()) {
            releases.extend(earliest_official(id)?);
        }
    }
    releases.sort_by(by_date);
    Ok(releases)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "6a09041b-0f79-3278-88d9-0552dd28d37f";

    #[test]
    fn parse_mbid_takes_bare_ids_and_musicbrainz_urls() {
        assert_eq!(parse_mbid(ID).as_deref(), Some(ID));
        assert_eq!(
            parse_mbid(&format!("  {}\n", ID.to_uppercase())).as_deref(),
            Some(ID)
        );
        assert_eq!(
            parse_mbid(&format!("https://musicbrainz.org/release/{ID}")).as_deref(),
            Some(ID)
        );
        assert_eq!(
            parse_mbid(&format!("http://beta.musicbrainz.org/artist/{ID}/?x=1#top")).as_deref(),
            Some(ID)
        );
    }

    #[test]
    fn parse_mbid_refuses_junk_and_other_sites() {
        assert_eq!(parse_mbid(""), None);
        assert_eq!(parse_mbid("OK Computer"), None);
        assert_eq!(parse_mbid("6a09041b-0f79-3278-88d9-0552dd28d37"), None);
        assert_eq!(parse_mbid("6a09041b-0f79-3278-88d9-0552dd28d37g"), None);
        assert_eq!(parse_mbid("https://musicbrainz.org/release/nope"), None);
        assert_eq!(
            parse_mbid(&format!("https://example.com/release/{ID}")),
            None
        );
        assert_eq!(
            parse_mbid(&format!("https://evilmusicbrainz.org/release/{ID}")),
            None
        );
        assert_eq!(
            parse_mbid(&format!("https://musicbrainz.org.evil.com/release/{ID}")),
            None
        );
    }

    #[test]
    fn only_musicbrainz_org_is_official() {
        assert!(is_official("https://musicbrainz.org"));
        assert!(is_official("https://beta.musicbrainz.org:443"));
        assert!(!is_official("http://127.0.0.1:5000"));
        assert!(!is_official("http://mb.lan"));
    }
}
