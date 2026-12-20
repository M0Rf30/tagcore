//! An artist's releases over a mock transport.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tagcore::http::{self, Response, Transport};
use tagcore::mb::browse::{ArtistRelease, artist_releases};

const GROUPS_1: &str = include_str!("fixtures/musicbrainz/release-groups-1.json");
const GROUPS_2: &str = include_str!("fixtures/musicbrainz/release-groups-2.json");
const RELEASES_G1: &str = include_str!("fixtures/musicbrainz/releases-g1.json");
const RELEASES_G3: &str = include_str!("fixtures/musicbrainz/releases-g3.json");
const RELEASES_G5: &str = include_str!("fixtures/musicbrainz/releases-g5.json");

struct Mock(Arc<Mutex<Vec<String>>>);

impl Transport for Mock {
    fn get(&self, url: &str, _headers: &[(&str, &str)]) -> tagcore::Result<Response> {
        let target = url
            .split_once("/ws/2/")
            .map_or(url, |(_, rest)| rest)
            .to_owned();
        self.0.lock().unwrap().push(target.clone());
        let body = if target
            .starts_with("release-group?artist=A&type=album%7Cep&limit=100&offset=0")
        {
            GROUPS_1
        } else if target.starts_with("release-group?artist=A&type=album%7Cep&limit=100&offset=3") {
            GROUPS_2
        } else if target.contains("release-group=00000000-0000-4000-8000-000000000101") {
            RELEASES_G1
        } else if target.contains("release-group=00000000-0000-4000-8000-000000000103") {
            RELEASES_G3
        } else if target.contains("release-group=00000000-0000-4000-8000-000000000105") {
            RELEASES_G5
        } else {
            return Ok(Response {
                status: 404,
                content_type: String::new(),
                body: Vec::new(),
            });
        };
        Ok(Response {
            status: 200,
            content_type: "application/json".into(),
            body: body.as_bytes().to_vec(),
        })
    }

    fn post_form(&self, _url: &str, _form: &[(&str, &str)]) -> tagcore::Result<Response> {
        unreachable!()
    }
}

#[test]
fn an_artists_releases_are_the_earliest_official_one_of_each_plain_group() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    http::set_transport(Arc::new(Mock(asked.clone())));
    http::configure(http::ServiceConfig {
        mb_request_delay: Duration::ZERO,
        ..http::ServiceConfig::default()
    });

    // No wanted type: nothing is asked.
    assert!(artist_releases("A", &[]).unwrap().is_empty());
    assert!(asked.lock().unwrap().is_empty());

    let types = vec!["Album".to_owned(), "ep".to_owned()];
    let releases = artist_releases("A", &types).unwrap();
    // Group 1 (album) and 3 (EP) qualify; 2 is a live album, 4 a single, 5 has no official
    // release. The earliest dated release of group 1 is the JP one.
    assert_eq!(
        releases,
        [
            ArtistRelease {
                mbid: "00000000-0000-4000-8000-000000000205".to_owned(),
                title: "Group 3".to_owned(),
                artist: "Foo & Bar".to_owned(),
                date: "1999".to_owned(),
            },
            ArtistRelease {
                mbid: "00000000-0000-4000-8000-000000000203".to_owned(),
                title: "Group 1 (JP)".to_owned(),
                artist: "Foo & Bar".to_owned(),
                date: "2001-03".to_owned(),
            },
        ]
    );
    let targets = asked.lock().unwrap().clone();
    // Both group pages were read, and only official releases of qualifying groups.
    assert!(targets.iter().any(|t| t.contains("offset=3")));
    let browsed: Vec<_> = targets
        .iter()
        .filter(|t| t.starts_with("release?"))
        .collect();
    assert_eq!(browsed.len(), 3);
    assert!(browsed.iter().all(|t| t.contains("status=official")));
    assert!(!targets.iter().any(|t| t.contains("0000000000102")));
    assert!(!targets.iter().any(|t| t.contains("0000000000104")));
}
