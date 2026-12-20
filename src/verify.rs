//! Pure checks on a downloaded folder: durations, track counts, majorities, track order.
//!
//! No decoding or I/O beyond what the callers hand in; the orchestration stays in the apps.

use std::path::Path;
use std::time::Duration;

use crate::Metadata;
use crate::metadata::split_position;

/// Whether `actual` is within `tolerance` of `wanted`.
#[must_use]
pub fn duration_within(actual: Duration, wanted: Duration, tolerance: Duration) -> bool {
    actual.abs_diff(wanted) <= tolerance
}

/// `m:ss`.
#[must_use]
pub fn clock(duration: Duration) -> String {
    let secs = duration.as_secs();
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Whether `found` files fit a release of `wanted` tracks; `wanted` of 0 is an open want that
/// takes any count above zero.
#[must_use]
pub fn track_count_matches(found: usize, wanted: usize) -> bool {
    if wanted == 0 {
        found > 0
    } else {
        found == wanted
    }
}

/// More than half of `looked_up` items matched.
#[must_use]
pub fn is_majority(matched: usize, looked_up: usize) -> bool {
    matched * 2 > looked_up
}

/// The disc a folder name says it holds: `cd`, `disc` or `disk` in any case, optionally a
/// space, `-`, `_`, `.` or `#`, a number of one or two digits, then nothing or a title that
/// starts with something other than a letter or digit (`CD1`, `Disc 2`, `disk-03 (Bonus)`).
#[must_use]
pub fn disc_number(folder: &str) -> Option<u32> {
    let lowered = folder.trim().to_ascii_lowercase();
    let rest = ["cd", "disc", "disk"]
        .iter()
        .find_map(|word| lowered.strip_prefix(word))?
        .trim_start_matches([' ', '-', '_', '.', '#']);
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let after = rest.strip_prefix(digits.as_str())?;
    if digits.is_empty() || digits.len() > 2 || after.starts_with(|c: char| c.is_alphanumeric()) {
        return None;
    }
    digits.parse().ok().filter(|disc| *disc > 0)
}

/// The disc the folder holding `path` is named for.
#[must_use]
pub fn folder_disc(path: &Path) -> Option<u32> {
    path.parent()
        .and_then(Path::file_name)
        .and_then(|name| disc_number(&name.to_string_lossy()))
}

/// Disc and track number from a file's tags; a file without a disc tag is on the disc its
/// folder is named for, else on disc 1. `None` without a track number.
#[must_use]
pub fn position(path: &Path, tags: &Metadata) -> Option<(u32, u32)> {
    let number = |key: &str| tags.get(key).and_then(|value| split_position(value).0);
    let disc = number("discnumber").or_else(|| folder_disc(path));
    Some((disc.unwrap_or(1), number("tracknumber")?))
}

/// Sorts by disc and track number when every item has one, else by the disc its folder is
/// named for (`CD1`, `CD2`), then by path. `key` gives an item's path and tags.
pub fn sort_in_track_order<T>(items: &mut [T], key: impl Fn(&T) -> (&Path, &Metadata)) {
    let all_numbered = items.iter().all(|item| {
        let (path, tags) = key(item);
        position(path, tags).is_some()
    });
    if all_numbered {
        items.sort_by(|a, b| {
            let ((pa, ta), (pb, tb)) = (key(a), key(b));
            position(pa, ta)
                .cmp(&position(pb, tb))
                .then_with(|| pa.cmp(pb))
        });
    } else {
        items.sort_by(|a, b| {
            let (pa, pb) = (key(a).0, key(b).0);
            folder_disc(pa)
                .cmp(&folder_disc(pb))
                .then_with(|| pa.cmp(pb))
        });
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn tagged(path: &str, disc: Option<&str>, track: Option<&str>) -> (PathBuf, Metadata) {
        let mut tags = Metadata::new();
        if let Some(disc) = disc {
            tags.set("discnumber", disc);
        }
        if let Some(track) = track {
            tags.set("tracknumber", track);
        }
        (PathBuf::from(path), tags)
    }

    fn order(mut items: Vec<(PathBuf, Metadata)>) -> Vec<String> {
        sort_in_track_order(&mut items, |(p, t)| (p.as_path(), t));
        items
            .into_iter()
            .map(|(p, _)| p.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn durations_are_compared_with_a_tolerance_both_ways() {
        let s = Duration::from_secs;
        assert!(duration_within(s(100), s(103), s(3)));
        assert!(duration_within(s(103), s(100), s(3)));
        assert!(!duration_within(s(100), s(104), s(3)));
    }

    #[test]
    fn times_read_as_minutes_and_seconds() {
        assert_eq!(clock(Duration::from_secs(72)), "1:12");
        assert_eq!(clock(Duration::from_secs(3605)), "60:05");
    }

    #[test]
    fn an_open_want_takes_any_count_above_zero() {
        assert!(track_count_matches(1, 0));
        assert!(track_count_matches(9, 0));
        assert!(!track_count_matches(0, 0));
        assert!(track_count_matches(3, 3));
        assert!(!track_count_matches(2, 3));
    }

    #[test]
    fn a_majority_is_more_than_half() {
        assert!(is_majority(1, 1));
        assert!(is_majority(2, 3));
        assert!(!is_majority(1, 2));
        assert!(!is_majority(0, 1));
    }

    #[test]
    fn disc_folder_names() {
        for (name, disc) in [
            ("CD1", 1),
            ("cd 2", 2),
            ("CD-03", 3),
            ("Disc 1", 1),
            ("DISC_2", 2),
            ("Disk2", 2),
            ("disk 10", 10),
            ("Disc 1 - Title", 1),
            ("CD2 (Bonus)", 2),
            ("  CD 1  ", 1),
        ] {
            assert_eq!(disc_number(name), Some(disc), "{name}");
        }
        for name in [
            "CD",
            "Disc",
            "Discography",
            "Discovery 1",
            "CD1a",
            "CD123",
            "CD0",
            "Album CD1",
            "1",
            "",
            "Disc One",
        ] {
            assert_eq!(disc_number(name), None, "{name}");
        }
    }

    #[test]
    fn tagged_files_go_by_disc_then_track() {
        let items = vec![
            tagged("/a", Some("2"), Some("1")),
            tagged("/b", Some("1"), Some("2")),
            tagged("/c", None, Some("1")),
        ];
        assert_eq!(order(items), ["/c", "/b", "/a"]);
    }

    #[test]
    fn a_missing_disc_tag_falls_back_to_the_folder() {
        let items = vec![
            tagged("/x/CD2/01", None, Some("1")),
            tagged("/x/CD1/02", None, Some("2")),
            tagged("/x/CD1/01", None, Some("1")),
        ];
        assert_eq!(order(items), ["/x/CD1/01", "/x/CD1/02", "/x/CD2/01"]);
    }

    #[test]
    fn without_track_numbers_files_go_by_folder_disc_then_path() {
        let items = vec![
            tagged("/x/c", None, None),
            tagged("/x/b", None, Some("1")),
            tagged("/x/a", None, None),
        ];
        assert_eq!(order(items), ["/x/a", "/x/b", "/x/c"]);
        let discs = vec![
            tagged("/x/Disc 10/01", None, None),
            tagged("/x/CD2/01", None, None),
            tagged("/x/CD1/01", None, None),
        ];
        assert_eq!(order(discs), ["/x/CD1/01", "/x/CD2/01", "/x/Disc 10/01"]);
    }
}
