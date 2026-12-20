//! Identifying a folder of audio files as a MusicBrainz release: AcoustID fingerprints (when
//! a key is given) or a release search on the files' tags nominate releases, and the one
//! whose tracks match the files' count, lengths and titles is the answer.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use crate::matching::string_similarity;
use crate::mb::{self, search};
use crate::settings::MetadataSettings;
use crate::{Metadata, Release, Result};

/// The lowest [`score`] that is a confident match.
pub const MIN_SCORE: f32 = 0.7;
/// The lowest AcoustID score that counts.
const MIN_ACOUSTID_SCORE: f32 = 0.5;
/// How many files are fingerprinted (the first ones, in folder order).
const MAX_FINGERPRINTS: usize = 6;
/// How many nominated releases are loaded and scored per route.
const MAX_CANDIDATES: usize = 4;
/// Hits asked of a release search.
const SEARCH_LIMIT: u32 = 10;

/// How [`identify`] looks.
#[derive(Debug, Clone, Copy)]
pub struct IdentifyOptions<'a> {
    /// An AcoustID application key; without one only the search route runs.
    pub acoustid_key: Option<&'a str>,
    /// How far a file's length may be from its track's.
    pub tolerance: Duration,
    /// How the matched release is loaded (genres, …).
    pub metadata: &'a MetadataSettings,
    /// Album text used for the search when the files' tags have none, e.g. the folder name.
    pub fallback_album: &'a str,
}

/// How a release was nominated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    AcoustId,
    Search,
}

/// A release the files were identified as.
#[derive(Debug, Clone)]
pub struct Identified {
    pub release: Release,
    pub score: f32,
    pub route: Route,
}

/// How well `files` (in track order, tags with `~length`) are the tracks of `release`:
/// `None` unless the counts are equal and at most one track in ten has a length beyond
/// `tolerance`; else the mean over tracks of the length closeness and the title
/// similarity (each only where both sides have the data; 0.5 for a track with neither).
#[must_use]
pub fn score(release: &Release, files: &[Metadata], tolerance: Duration) -> Option<f32> {
    if files.is_empty() || files.len() != release.tracks.len() {
        return None;
    }
    let allowed_misses = files.len() / 10;
    let mut misses = 0;
    let mut total = 0.0;
    for (file, track) in files.iter().zip(&release.tracks) {
        let mut parts = Vec::new();
        if let (Some(a), Some(b)) = (file.length(), track.length()) {
            let difference = a.abs_diff(b);
            if difference > tolerance {
                misses += 1;
                if misses > allowed_misses {
                    return None;
                }
                parts.push(0.0);
            } else {
                parts.push(1.0 - difference.as_secs_f32() / (tolerance.as_secs_f32() + 1.0));
            }
        }
        if let (Some(a), Some(b)) = (file.get("title"), track.metadata.get("title"))
            && !a.trim().is_empty()
        {
            parts.push(string_similarity(a, b));
        }
        total += if parts.is_empty() {
            0.5
        } else {
            parts.iter().sum::<f32>() / parts.len() as f32
        };
    }
    Some(total / files.len() as f32)
}

/// The most common non-empty value of `key` over `files`, or of `fallback` keys.
fn majority(files: &[Metadata], keys: &[&str]) -> Option<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for file in files {
        if let Some(value) = keys
            .iter()
            .find_map(|key| file.get(key).map(str::trim).filter(|v| !v.is_empty()))
        {
            *counts.entry(value.to_owned()).or_default() += 1;
        }
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        .map(|(value, _)| value)
}

/// The `(artist, album)` the files' tags agree on most; either may be empty.
#[must_use]
pub fn tagged_names(files: &[Metadata]) -> (String, String) {
    (
        majority(files, &["albumartist", "artist"]).unwrap_or_default(),
        majority(files, &["album"]).unwrap_or_default(),
    )
}

/// Release ids AcoustID names for the files, most files first.
fn acoustid_candidates(paths: &[&Path], key: &str) -> Vec<String> {
    let mut votes: HashMap<String, usize> = HashMap::new();
    for path in paths.iter().take(MAX_FINGERPRINTS) {
        let results = crate::fingerprint::compute(path)
            .and_then(|fingerprint| crate::acoustid::lookup(key, &fingerprint));
        let Ok(results) = results else { continue };
        let mut seen: Vec<&str> = Vec::new();
        for result in results.iter().filter(|r| r.score >= MIN_ACOUSTID_SCORE) {
            for recording in &result.recordings {
                for release in &recording.releases {
                    if !seen.contains(&release.id.as_str()) {
                        seen.push(&release.id);
                    }
                }
            }
        }
        for id in seen {
            *votes.entry(id.to_owned()).or_default() += 1;
        }
    }
    let mut ranked: Vec<(String, usize)> = votes.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.into_iter().map(|(id, _)| id).collect()
}

/// Release ids a search on the files' tags (or `fallback_album`) finds, best hit first;
/// those with another track count than the files are left out.
fn search_candidates(files: &[Metadata], fallback_album: &str) -> Result<Vec<String>> {
    let (artist, album) = tagged_names(files);
    let page = if album.is_empty() {
        search::search_releases_query(fallback_album, false, SEARCH_LIMIT, 0)?
    } else {
        let query = search::build_lucene_query(&[("release", &album), ("artist", &artist)]);
        search::search_releases_query(&query, true, SEARCH_LIMIT, 0)?
    };
    let count = u32::try_from(files.len()).ok();
    Ok(page
        .items
        .into_iter()
        .filter(|hit| hit.tracks.is_none() || hit.tracks == count)
        .map(|hit| hit.id.id)
        .collect())
}

/// Loads `ids` and keeps the best release that scores at least [`MIN_SCORE`].
fn best_of(
    ids: &[String],
    files: &[Metadata],
    options: &IdentifyOptions<'_>,
    route: Route,
) -> Option<Identified> {
    let mut best: Option<Identified> = None;
    for id in ids.iter().take(MAX_CANDIDATES) {
        let Ok(release) = mb::lookup_release(id, options.metadata, None) else {
            continue;
        };
        let Some(score) = score(&release, files, options.tolerance) else {
            continue;
        };
        if score >= MIN_SCORE && best.as_ref().is_none_or(|best| score > best.score) {
            best = Some(Identified {
                release,
                score,
                route,
            });
        }
    }
    best
}

/// The release `files` are, or `None` when no candidate is a confident match. `paths` and
/// `files` are the same files in track order. With a key AcoustID is asked first, then the
/// search on the tags; a failing lookup is skipped. Blocking.
///
/// # Errors
/// The search failed and nothing else matched.
pub fn identify(
    paths: &[&Path],
    files: &[Metadata],
    options: &IdentifyOptions<'_>,
) -> Result<Option<Identified>> {
    if files.is_empty() {
        return Ok(None);
    }
    if let Some(key) = options
        .acoustid_key
        .map(str::trim)
        .filter(|k| !k.is_empty())
    {
        let ids = acoustid_candidates(paths, key);
        if let Some(found) = best_of(&ids, files, options, Route::AcoustId) {
            return Ok(Some(found));
        }
    }
    let ids = search_candidates(files, options.fallback_album)?;
    Ok(best_of(&ids, files, options, Route::Search))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release::{ReleaseId, Source, Track};

    fn track(title: &str, secs: u64) -> Track {
        let mut metadata = Metadata::new();
        metadata.set("title", title);
        metadata.set_length(Duration::from_secs(secs));
        Track {
            id: title.to_owned(),
            metadata,
        }
    }

    fn release(tracks: Vec<Track>) -> Release {
        Release {
            id: ReleaseId {
                source: Source::MusicBrainz,
                id: "id".into(),
            },
            metadata: Metadata::new(),
            tracks,
            artwork: crate::release::Artwork::None,
        }
    }

    fn file(title: Option<&str>, secs: Option<u64>) -> Metadata {
        let mut metadata = Metadata::new();
        if let Some(title) = title {
            metadata.set("title", title);
        }
        if let Some(secs) = secs {
            metadata.set_length(Duration::from_secs(secs));
        }
        metadata
    }

    const TOL: Duration = Duration::from_secs(3);

    #[test]
    fn lengths_and_titles_make_a_confident_match() {
        let release = release(vec![
            track("One", 100),
            track("Two", 200),
            track("Three", 300),
        ]);
        let exact = [
            file(None, Some(100)),
            file(None, Some(201)),
            file(None, Some(299)),
        ];
        assert!(score(&release, &exact, TOL).unwrap() >= MIN_SCORE);
        let titled = [
            file(Some("One"), Some(100)),
            file(Some("Two"), Some(200)),
            file(Some("Three"), Some(300)),
        ];
        assert!(score(&release, &titled, TOL).unwrap() > 0.95);
    }

    #[test]
    fn another_count_or_length_is_no_match() {
        let release = release(vec![
            track("One", 100),
            track("Two", 200),
            track("Three", 300),
        ]);
        assert!(score(&release, &[file(None, Some(100))], TOL).is_none());
        let off = [
            file(None, Some(100)),
            file(None, Some(260)),
            file(None, Some(300)),
        ];
        assert!(score(&release, &off, TOL).is_none());
        assert!(score(&release, &[], TOL).is_none());
    }

    #[test]
    fn files_with_nothing_to_compare_are_not_confident() {
        let release = release(vec![track("One", 100), track("Two", 200)]);
        let blank = [file(None, None), file(None, None)];
        assert!(score(&release, &blank, TOL).unwrap() < MIN_SCORE);
        let wrong_titles = [file(Some("Zzz"), Some(100)), file(Some("Yyy"), Some(200))];
        assert!(score(&release, &wrong_titles, TOL).unwrap() < MIN_SCORE);
    }

    #[test]
    fn a_tenth_of_the_tracks_may_be_off() {
        let tracks: Vec<Track> = (0..10).map(|n| track(&format!("T{n}"), 100 + n)).collect();
        let release = release(tracks);
        let mut files: Vec<Metadata> = (0..10).map(|n| file(None, Some(100 + n))).collect();
        files[4] = file(None, Some(500));
        assert!(score(&release, &files, TOL).is_some());
        files[5] = file(None, Some(500));
        assert!(score(&release, &files, TOL).is_none());
    }

    #[test]
    fn tagged_names_are_the_majority() {
        let tag = |artist: &str, album: &str| {
            let mut metadata = Metadata::new();
            metadata.set("artist", artist);
            metadata.set("album", album);
            metadata
        };
        let files = [tag("A", "X"), tag("A", "X"), tag("B", "Y")];
        assert_eq!(tagged_names(&files), ("A".to_owned(), "X".to_owned()));
        assert_eq!(
            tagged_names(&[Metadata::new()]),
            (String::new(), String::new())
        );
    }
}
