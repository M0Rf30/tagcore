# tagcore

Shared music-tagging core, extracted from [Picardy](https://github.com/M0Rf30/picardy) so that
other players and taggers can reuse it. Tag names follow MusicBrainz Picard's internal variable
names (`title`, `albumartist`, `musicbrainz_recordingid`, ...).

## Modules

| Module | What it does |
|---|---|
| `metadata`, `keys` | `Metadata` (case-insensitive multi-value tag map), `CoverImage`, `ImageType`, Picard key constants |
| `file` | `load` / `save` for every container Symphonia and `symphonia-tagging` support; `AudioProperties`, `SUPPORTED_EXTENSIONS`, `MAX_RATING`; re-exports the `WriteOptions` types |
| `image` | `identify`, `dimensions`, `mime_of`, `ImageFormat` |
| `fingerprint` | Chromaprint fingerprints (`chromaprint-next`) |
| `http` | `Transport`, retry/throttle/JSON helpers, `ServiceConfig` |
| `mb`, `genre`, `discogs`, `acoustid` | MusicBrainz, folksonomy genres, Discogs and AcoustID clients and mappers |
| `matching`, `cluster` | Release/recording matching and file clustering |
| `release`, `settings` | `Release` model; `MetadataSettings` / `GenresSettings` (serde, stable field names) |
| `replaygain` | ReplayGain 2.0 (EBU R128) measurement per track and album, gain/peak and Opus `R128_*` tag writing and parsing |
| `coverart` | Cover chain: image in the folder, Cover Art Archive, Discogs; minimum size and downscaling |
| `identify` | Matches a folder of files to a MusicBrainz release (AcoustID or search, track count and lengths) |
| `naming` | Picard naming scripts; `sanitize_segment` with per-app `SegmentOptions` |
| `place` | Moving files into a library: `ConflictPolicy`, batch collisions, resumable `Placed`, cross-filesystem copies |
| `verify`, `quality` | Download checks (durations, track count, track order) and the lossy-ceiling spectrum detector |
| `scrobble` | Last.fm / Libre.fm and ListenBrainz request builders and parsers; loved-tracks paging |
| `library` | MPD `update` and OpenSubsonic token auth / `startScan` |
| `fsutil` | Crash-safe `atomic_write`, `set_aside`, `prune_dir`, `sync_dir` |
| `py`, `pyre` | Python string / `re` semantics the MusicBrainz and genre code relies on |

## HTTP transport

tagcore links no HTTP client or TLS stack (it builds for `wasm32-unknown-unknown`). The host
implements `http::Transport` over its own client and installs it once:

```rust
struct MyTransport; // wraps reqwest, ureq, ...
impl tagcore::http::Transport for MyTransport {
    fn get(&self, url: &str, headers: &[(&str, &str)]) -> tagcore::Result<tagcore::http::Response> { todo!() }
    fn post_form(&self, url: &str, form: &[(&str, &str)]) -> tagcore::Result<tagcore::http::Response> { todo!() }
}
tagcore::http::set_transport(std::sync::Arc::new(MyTransport));
tagcore::http::configure(tagcore::http::ServiceConfig::default());
```

A transport sets its own `User-Agent`, follows redirects, applies its timeout/proxy and caps
bodies at `http::MAX_BODY`. A non-2xx status is returned as a `Response`, not an error; tagcore
retries once on 429/5xx and formats status errors. Until a transport is installed every request
fails with `Error::Http("no HTTP transport configured")`.

## License

GPL-3.0-or-later.
