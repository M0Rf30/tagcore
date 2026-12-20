//! Cover art source chain for a release that is being tagged: an image shipped in the
//! release's folder, the Cover Art Archive, then Discogs. Every source is held to a minimum
//! pixel size, and [`shrink`] makes the smaller copy that is embedded in the files.

use std::io::Cursor;
use std::path::Path;

use crate::caa;
use crate::discogs;
use crate::http::{self, status_code};
use crate::image::{dimensions, mime_of};
use crate::matching::string_similarity;
use crate::release::{Artwork, ReleaseQuery};
use crate::settings::MetadataSettings;
use crate::{CoverImage, ImageType, Release, Result};

/// File stems (lowercase) of an image a release's folder may ship as its cover.
const FOLDER_STEMS: [&str; 4] = ["cover", "folder", "front", "album"];
/// Extensions (lowercase) of those images.
const FOLDER_EXTENSIONS: [&str; 3] = ["jpg", "jpeg", "png"];
/// The largest image read from a folder or from Discogs.
const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;
/// Discogs hits whose album title is less similar to the release's are not the release.
const DISCOGS_MIN_TITLE_SIMILARITY: f32 = 0.8;
/// Discogs hits looked at.
const DISCOGS_HITS: u32 = 5;
const JPEG_QUALITY: u8 = 90;

/// What [`fetch`] holds covers to.
#[derive(Debug, Clone, Copy, Default)]
pub struct CoverOptions<'a> {
    /// The shortest side an image must have, in pixels; 0 accepts any image.
    pub min_px: u32,
    /// A Discogs personal access token; without one Discogs is not asked.
    pub discogs_token: Option<&'a str>,
}

/// Whether `cover` is a raster image whose shorter side is at least `min_px`.
#[must_use]
pub fn is_big_enough(cover: &CoverImage, min_px: u32) -> bool {
    min_px == 0 || (cover.width.min(cover.height) >= min_px && cover.width > 0)
}

/// The largest image of `dir` named `cover`, `folder`, `front` or `album` (`.jpg`, `.jpeg`
/// or `.png`, in any case) that is at least `min_px` on its shorter side. `None` when there
/// is none.
#[must_use]
pub fn folder_image(dir: &Path, min_px: u32) -> Option<CoverImage> {
    let mut best: Option<(u64, CoverImage)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        let stem = path.file_stem()?.to_str()?.to_ascii_lowercase();
        let extension = path.extension().and_then(|e| e.to_str());
        let named = FOLDER_STEMS.contains(&stem.as_str())
            && extension.is_some_and(|e| {
                FOLDER_EXTENSIONS
                    .iter()
                    .any(|candidate| e.eq_ignore_ascii_case(candidate))
            });
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !named || !metadata.is_file() || metadata.len() > MAX_IMAGE_BYTES {
            continue;
        }
        let Ok(data) = std::fs::read(&path) else {
            continue;
        };
        if dimensions(&data).is_none() {
            continue;
        }
        let mime = mime_of("", &data);
        let mut cover = CoverImage::new(data, mime, ImageType::Front, "");
        cover.source = format!("LOCAL: {}", path.display());
        if !is_big_enough(&cover, min_px) {
            continue;
        }
        let area = u64::from(cover.width) * u64::from(cover.height);
        if best.as_ref().is_none_or(|(most, _)| area > *most) {
            best = Some((area, cover));
        }
    }
    best.map(|(_, cover)| cover)
}

/// The Cover Art Archive's front cover of `release_id`: its 500 px rendition, or the
/// original when that is too small.
fn archive_cover(release_id: &str, min_px: u32) -> Result<Option<CoverImage>> {
    let Some(thumbnail) = caa::fetch_front_cover(release_id)? else {
        return Ok(None);
    };
    if is_big_enough(&thumbnail, min_px) || thumbnail.source.ends_with("/front") {
        return Ok(Some(thumbnail));
    }
    let url = format!(
        "https://coverartarchive.org/release/{}/front",
        http::encode_query(release_id)
    );
    match http::get_bytes(&url, &[]) {
        Ok((data, content_type)) if (data.len() as u64) <= MAX_IMAGE_BYTES => {
            let mime = mime_of(&content_type, &data);
            if !mime.starts_with("image/") {
                return Ok(Some(thumbnail));
            }
            let mut original = CoverImage::new(data, mime, ImageType::Front, "");
            original.source = format!("CAA: {url}");
            Ok(Some(original))
        }
        Ok(_) => Ok(Some(thumbnail)),
        Err(error) if status_code(&error) == Some(404) => Ok(Some(thumbnail)),
        Err(error) => Err(error),
    }
}

/// The front image of the Discogs release that matches `release`'s artist and album.
fn discogs_cover(release: &Release, token: &str) -> Result<Option<CoverImage>> {
    let text = |key: &str| {
        release
            .metadata
            .get(key)
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let album = text("album");
    let query = ReleaseQuery {
        album: album.clone(),
        artist: text("albumartist"),
        tracks: u32::try_from(release.tracks.len()).ok(),
    };
    let hits = discogs::search_releases(&query, DISCOGS_HITS, Some(token))?;
    let Some(hit) = hits.iter().find(|hit| {
        string_similarity(hit.metadata.get("album").unwrap_or_default(), &album)
            >= DISCOGS_MIN_TITLE_SIMILARITY
    }) else {
        return Ok(None);
    };
    let found = discogs::lookup_release(&hit.id.id, Some(token), &MetadataSettings::default())?;
    let Artwork::Discogs(images) = &found.artwork else {
        return Ok(None);
    };
    let Some((uri, _)) = images
        .iter()
        .find(|(_, primary)| *primary)
        .or_else(|| images.first())
    else {
        return Ok(None);
    };
    let authorization = format!("Discogs token={token}");
    let (data, content_type) = http::get_bytes(uri, &[("Authorization", authorization.as_str())])?;
    if data.len() as u64 > MAX_IMAGE_BYTES {
        return Ok(None);
    }
    let mime = mime_of(&content_type, &data);
    if !mime.starts_with("image/") {
        return Ok(None);
    }
    let mut cover = CoverImage::new(data, mime, ImageType::Front, "");
    cover.source = format!("Discogs: {uri}");
    Ok(Some(cover))
}

/// The first of `sources` that gives an image of at least `min_px`; a source is only run
/// when the ones before it gave nothing usable. A source that fails counts as empty.
pub fn first_acceptable<'a>(
    min_px: u32,
    sources: impl IntoIterator<Item = Box<dyn FnOnce() -> Result<Option<CoverImage>> + 'a>>,
) -> Option<CoverImage> {
    sources.into_iter().find_map(|source| {
        source()
            .ok()
            .flatten()
            .filter(|cover| is_big_enough(cover, min_px))
    })
}

/// The cover of `release`: an image of `folder` (see [`folder_image`]), then the Cover Art
/// Archive, then Discogs when `options` carry a token, each at least `options.min_px`.
/// `None` when no source has one. A failing source is skipped. Blocking.
#[must_use]
pub fn fetch(
    release: &Release,
    folder: Option<&Path>,
    options: &CoverOptions<'_>,
) -> Option<CoverImage> {
    let min_px = options.min_px;
    let token = options
        .discogs_token
        .map(str::trim)
        .filter(|token| !token.is_empty());
    let mut sources: Vec<Box<dyn FnOnce() -> Result<Option<CoverImage>> + '_>> = Vec::new();
    if let Some(folder) = folder {
        sources.push(Box::new(move || Ok(folder_image(folder, min_px))));
    }
    sources.push(Box::new(move || archive_cover(&release.id.id, min_px)));
    if let Some(token) = token {
        sources.push(Box::new(move || discogs_cover(release, token)));
    }
    first_acceptable(min_px, sources)
}

/// `cover` scaled down to fit `max_px` on its longer side, in its own format (JPEG or PNG;
/// anything else becomes JPEG). A cover that fits, or that cannot be decoded, is returned
/// as it is; `max_px == 0` never scales.
#[must_use]
pub fn shrink(cover: &CoverImage, max_px: u32) -> CoverImage {
    if max_px == 0 || cover.width.max(cover.height) <= max_px {
        return cover.clone();
    }
    let Ok(decoded) = image::load_from_memory(&cover.data) else {
        return cover.clone();
    };
    let scaled = decoded.resize(max_px, max_px, image::imageops::FilterType::Lanczos3);
    let png = cover.mime.eq_ignore_ascii_case("image/png");
    let mut out = Cursor::new(Vec::new());
    let encoded = if png {
        scaled.write_to(&mut out, image::ImageFormat::Png)
    } else {
        scaled
            .to_rgb8()
            .write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
                &mut out,
                JPEG_QUALITY,
            ))
    };
    if encoded.is_err() {
        return cover.clone();
    }
    let mime = if png { "image/png" } else { "image/jpeg" };
    let mut small = CoverImage::new(
        out.into_inner(),
        mime,
        cover.kind,
        cover.description.clone(),
    );
    small.types.clone_from(&cover.types);
    small.is_front = cover.is_front;
    small.source.clone_from(&cover.source);
    small
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: u32, height: u32, format: image::ImageFormat) -> Vec<u8> {
        let image = image::DynamicImage::ImageRgb8(image::RgbImage::new(width, height));
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    /// A fresh folder under the system's temporary one, removed on drop.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "tagcore-coverart-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn cover(width: u32, height: u32) -> CoverImage {
        CoverImage::new(
            picture(width, height, image::ImageFormat::Jpeg),
            "image/jpeg",
            ImageType::Front,
            "",
        )
    }

    #[test]
    fn folder_image_is_the_largest_named_one_that_is_big_enough() {
        let dir = Scratch::new();
        let write = |name: &str, w, h| {
            let format = if name.ends_with("png") {
                image::ImageFormat::Png
            } else {
                image::ImageFormat::Jpeg
            };
            std::fs::write(dir.path().join(name), picture(w, h, format)).unwrap();
        };
        write("Folder.JPG", 300, 300);
        write("cover.png", 600, 600);
        write("back.jpg", 2000, 2000);
        write("front.jpeg", 550, 520);
        std::fs::write(dir.path().join("album.jpg"), b"not an image").unwrap();

        let any = folder_image(dir.path(), 0).unwrap();
        assert_eq!((any.width, any.height), (600, 600));
        assert!(any.source.starts_with("LOCAL: "));
        assert_eq!(any.mime, "image/png");
        assert!(folder_image(dir.path(), 601).is_none());
        // 550x520 is too small for 550 on its shorter side, but the 600 one is fine.
        assert_eq!(folder_image(dir.path(), 550).unwrap().width, 600);
        assert!(folder_image(&dir.path().join("missing"), 0).is_none());
    }

    #[test]
    fn size_check_uses_the_shorter_side() {
        assert!(is_big_enough(&cover(500, 700), 500));
        assert!(!is_big_enough(&cover(499, 900), 500));
        assert!(is_big_enough(&cover(10, 10), 0));
        let unknown = CoverImage::new(vec![1u8, 2], "image/jpeg", ImageType::Front, "");
        assert!(!is_big_enough(&unknown, 1));
    }

    #[test]
    fn sources_are_tried_in_order_and_only_as_needed() {
        use std::cell::Cell;
        let calls = Cell::new(0u32);
        let source = |width: u32,
                      label: &'static str|
         -> Box<dyn FnOnce() -> Result<Option<CoverImage>> + '_> {
            let calls = &calls;
            Box::new(move || {
                calls.set(calls.get() + 1);
                let mut image = cover(width, width);
                image.source = label.to_owned();
                Ok(Some(image))
            })
        };
        let failing: Box<dyn FnOnce() -> Result<Option<CoverImage>>> =
            Box::new(|| Err(crate::Error::Response("down".into())));
        let none: Box<dyn FnOnce() -> Result<Option<CoverImage>>> = Box::new(|| Ok(None));

        let picked = first_acceptable(
            500,
            [
                source(300, "folder"),
                failing,
                none,
                source(600, "caa"),
                source(900, "discogs"),
            ],
        )
        .unwrap();
        assert_eq!(picked.source, "caa");
        assert_eq!(calls.get(), 2);

        calls.set(0);
        let picked = first_acceptable(500, [source(800, "folder"), source(900, "caa")]).unwrap();
        assert_eq!((picked.source.as_str(), calls.get()), ("folder", 1));

        assert!(first_acceptable(500, [source(100, "a"), source(200, "b")]).is_none());
    }

    #[test]
    fn shrink_fits_the_longer_side_and_leaves_small_covers_alone() {
        let big = cover(1600, 1200);
        let small = shrink(&big, 1000);
        assert_eq!((small.width, small.height), (1000, 750));
        assert_eq!(small.mime, "image/jpeg");
        assert!(small.data.len() < big.data.len() || big.data.len() < 2000);

        let fits = shrink(&big, 1600);
        assert_eq!(fits.data, big.data);
        assert_eq!(shrink(&big, 0).data, big.data);

        let png = CoverImage::new(
            picture(1200, 1200, image::ImageFormat::Png),
            "image/png",
            ImageType::Front,
            "",
        );
        let scaled = shrink(&png, 600);
        assert_eq!((scaled.mime.as_str(), scaled.width), ("image/png", 600));
    }
}
