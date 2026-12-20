//! Identifying a folder and fetching its cover over a mock transport (the transport is
//! process-global, so one test walks through every case in order).

use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use tagcore::coverart::{self, CoverOptions};
use tagcore::http::{self, Response, Transport};
use tagcore::identify::{self, IdentifyOptions, Route};
use tagcore::settings::MetadataSettings;
use tagcore::{Metadata, mb};

const SEARCH: &str = include_str!("fixtures/musicbrainz/release-search.json");
const RELEASE: &str = include_str!("fixtures/musicbrainz/ok-computer.json");
const MBID: &str = "6a09041b-0f79-3278-88d9-0552dd28d37f";
const LENGTHS_MS: [u64; 12] = [
    284_400, 383_493, 267_706, 264_800, 299_266, 261_626, 117_333, 230_640, 285_200, 228_533,
    259_626, 324_533,
];

fn picture(side: u32) -> Vec<u8> {
    let image = image::DynamicImage::ImageRgb8(image::RgbImage::new(side, side));
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
    out.into_inner()
}

struct Mock;

fn reply(status: u16, content_type: &str, body: Vec<u8>) -> tagcore::Result<Response> {
    Ok(Response {
        status,
        content_type: content_type.into(),
        body,
    })
}

impl Transport for Mock {
    fn get(&self, url: &str, _headers: &[(&str, &str)]) -> tagcore::Result<Response> {
        match url {
            u if u.contains("/release?query=") => reply(200, "application/json", SEARCH.into()),
            u if u.contains(&format!("/release/{MBID}?")) => {
                reply(200, "application/json", RELEASE.into())
            }
            u if u.contains("/front-500") => reply(200, "image/jpeg", picture(400)),
            u if u.ends_with("/front") => reply(200, "image/jpeg", picture(900)),
            _ => reply(404, "", Vec::new()),
        }
    }

    fn post_form(&self, _url: &str, _form: &[(&str, &str)]) -> tagcore::Result<Response> {
        unreachable!()
    }
}

fn files(lengths_ms: &[u64]) -> Vec<Metadata> {
    lengths_ms
        .iter()
        .map(|ms| {
            let mut tags = Metadata::new();
            tags.set("album", "OK Computer");
            tags.set("artist", "Radiohead");
            tags.set_length(Duration::from_millis(*ms));
            tags
        })
        .collect()
}

#[test]
fn search_identifies_a_folder_and_the_cover_chain_honours_size() {
    http::set_transport(Arc::new(Mock));
    http::configure(http::ServiceConfig {
        mb_request_delay: Duration::ZERO,
        ..http::ServiceConfig::default()
    });
    let settings = MetadataSettings::default();
    let options = IdentifyOptions {
        acoustid_key: None,
        tolerance: Duration::from_secs(3),
        metadata: &settings,
        fallback_album: "",
    };

    let found = identify::identify(&[], &files(&LENGTHS_MS), &options)
        .unwrap()
        .unwrap();
    assert_eq!(found.release.id.id, MBID);
    assert_eq!(found.route, Route::Search);
    assert!(found.score >= identify::MIN_SCORE);

    // Another track count is not that release (the hit says 12 tracks).
    assert!(
        identify::identify(&[], &files(&LENGTHS_MS[..11]), &options)
            .unwrap()
            .is_none()
    );
    // Right count, wrong lengths.
    assert!(
        identify::identify(&[], &files(&[60_000; 12]), &options)
            .unwrap()
            .is_none()
    );

    // The 500 px rendition of the archive is 400 px here: accepted without a minimum, the
    // original when 500 is wanted.
    let release = mb::lookup_release(MBID, &settings, None).unwrap();
    let thumbnail = coverart::fetch(
        &release,
        None,
        &CoverOptions {
            min_px: 0,
            discogs_token: None,
        },
    )
    .unwrap();
    assert_eq!(thumbnail.width, 400);
    let original = coverart::fetch(
        &release,
        None,
        &CoverOptions {
            min_px: 500,
            discogs_token: None,
        },
    )
    .unwrap();
    assert_eq!(original.width, 900);
    assert!(
        coverart::fetch(
            &release,
            None,
            &CoverOptions {
                min_px: 1000,
                discogs_token: None
            }
        )
        .is_none()
    );
}
