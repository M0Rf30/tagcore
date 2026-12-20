//! ReplayGain 2.0: EBU R128 loudness of tracks and albums, and the gain tags that carry it.
//!
//! Measure each track with a [`Meter`] fed the decoded PCM (or [`measure`], which decodes a
//! file), aggregate an album with [`album`], and put the result in a file's tags with
//! [`apply`]. Gains are relative to [`REFERENCE_LUFS`] (-18 LUFS, the 89 dB of ReplayGain 1);
//! Opus files get `R128_TRACK_GAIN` / `R128_ALBUM_GAIN` instead, in Q7.8 dB relative to
//! [`OPUS_REFERENCE_LUFS`], as RFC 7845 says.

use std::path::Path;

use ebur128::{EbuR128, Mode};
use playcore::{DecoderOptions, SymphoniaDecoder};

use crate::file::sniff;
use crate::keys::{
    REPLAYGAIN_ALBUM_GAIN, REPLAYGAIN_ALBUM_PEAK, REPLAYGAIN_TRACK_GAIN, REPLAYGAIN_TRACK_PEAK,
};
use crate::metadata::Metadata;
use crate::{Error, Result};

/// The loudness ReplayGain 2.0 gains aim for.
pub const REFERENCE_LUFS: f64 = -18.0;
/// The loudness an Opus `R128_*_GAIN` tag aims for.
pub const OPUS_REFERENCE_LUFS: f64 = -23.0;
/// The keys of Opus gains (lowercase, as tagcore names tags).
pub const R128_TRACK_GAIN: &str = "r128_track_gain";
pub const R128_ALBUM_GAIN: &str = "r128_album_gain";

/// The PCM rate a DSD file is decimated to for measuring.
const DSD_PCM_RATE: u32 = 44_100;
const READ_BUFFER: usize = 16 * 1024;

fn mode() -> Mode {
    Mode::I | Mode::TRUE_PEAK | Mode::HISTOGRAM
}

fn failure(error: impl std::fmt::Display) -> Error {
    Error::Decode(format!("loudness: {error}"))
}

/// A track's measured loudness, kept so an album can be aggregated from several.
pub struct TrackLoudness {
    meter: EbuR128,
    /// Integrated loudness in LUFS; `None` for silence.
    pub loudness: Option<f64>,
    /// The highest true peak of any channel, linear (1.0 is full scale).
    pub peak: f64,
}

impl std::fmt::Debug for TrackLoudness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackLoudness")
            .field("loudness", &self.loudness)
            .field("peak", &self.peak)
            .finish()
    }
}

/// An album's loudness: all its tracks measured as one programme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlbumLoudness {
    pub loudness: Option<f64>,
    pub peak: f64,
}

/// Measures interleaved `f32` PCM as it is decoded.
pub struct Meter {
    meter: EbuR128,
    channels: usize,
}

impl Meter {
    pub fn new(sample_rate: u32, channels: u32) -> Result<Self> {
        let meter = EbuR128::new(channels, sample_rate, mode()).map_err(failure)?;
        Ok(Self {
            meter,
            channels: channels as usize,
        })
    }

    /// Adds interleaved samples (a trailing partial frame is dropped).
    pub fn push(&mut self, samples: &[f32]) -> Result<()> {
        let whole = samples.len() - samples.len() % self.channels.max(1);
        if let Some(frames) = samples.get(..whole) {
            self.meter.add_frames_f32(frames).map_err(failure)?;
        }
        Ok(())
    }

    pub fn finish(self) -> Result<TrackLoudness> {
        let loudness = finite(self.meter.loudness_global().map_err(failure)?);
        let mut peak = 0f64;
        for channel in 0..self.channels as u32 {
            peak = peak.max(self.meter.true_peak(channel).map_err(failure)?);
        }
        Ok(TrackLoudness {
            meter: self.meter,
            loudness,
            peak,
        })
    }
}

fn finite(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

/// Decodes `path` to the end and measures it.
pub fn measure(path: &Path) -> Result<TrackLoudness> {
    let mut decoder = SymphoniaDecoder::open(path, DecoderOptions::default()).map_err(failure)?;
    if decoder.is_dsd() {
        decoder
            .enable_pcm_conversion(DSD_PCM_RATE)
            .map_err(failure)?;
    }
    let mut meter = Meter::new(decoder.sample_rate(), u32::from(decoder.channels()))?;
    let mut buffer = vec![0f32; READ_BUFFER];
    loop {
        let read = decoder.read(&mut buffer).map_err(failure)?;
        if read == 0 {
            break;
        }
        if let Some(samples) = buffer.get(..read) {
            meter.push(samples)?;
        }
    }
    meter.finish()
}

/// The loudness of `tracks` taken together, and the highest peak among them. Tracks must have
/// the same channel count for the loudness to be known.
pub fn album(tracks: &[&TrackLoudness]) -> Result<AlbumLoudness> {
    let loudness = EbuR128::loudness_global_multiple(tracks.iter().map(|track| &track.meter))
        .map_err(failure)?;
    Ok(AlbumLoudness {
        loudness: finite(loudness),
        peak: tracks.iter().map(|track| track.peak).fold(0.0, f64::max),
    })
}

/// The ReplayGain gain, in dB, that brings `loudness` to [`REFERENCE_LUFS`].
pub fn gain_db(loudness: f64) -> f64 {
    REFERENCE_LUFS - loudness
}

/// Reads a ReplayGain gain tag: `"-6.53 dB"`, `"-6.5dB"`, `"+1.0 db"`, or a bare number. `None`
/// for anything else, and for non-finite values (`nan`/`inf` parse, but would poison a volume).
pub fn parse_gain(s: &str) -> Option<f64> {
    s.trim()
        .trim_end_matches(['B', 'b'])
        .trim_end_matches(['D', 'd'])
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|g| g.is_finite())
}

/// Reads a ReplayGain peak tag (`"0.988547"`): a finite, non-negative linear amplitude.
pub fn parse_peak(s: &str) -> Option<f64> {
    s.trim()
        .parse::<f64>()
        .ok()
        .filter(|p| p.is_finite() && *p >= 0.0)
}

/// Reads an Opus `R128_*_GAIN` value (a Q7.8 fixed-point integer, 256 per dB) as dB relative to
/// [`OPUS_REFERENCE_LUFS`].
pub fn parse_r128(s: &str) -> Option<f64> {
    let q = s.trim().parse::<i16>().ok()?;
    Some(f64::from(q) / 256.0)
}

/// An Opus gain (relative to [`OPUS_REFERENCE_LUFS`]) as the ReplayGain gain ([`REFERENCE_LUFS`])
/// that plays the track equally loud.
pub fn r128_to_replaygain(gain: f64) -> f64 {
    gain + (REFERENCE_LUFS - OPUS_REFERENCE_LUFS)
}

/// `"-6.53 dB"`.
pub fn format_gain(gain: f64) -> String {
    format!("{gain:.2} dB")
}

/// `"0.988547"`.
pub fn format_peak(peak: f64) -> String {
    format!("{peak:.6}")
}

/// An Opus `R128_*_GAIN` value: Q7.8 dB that brings `loudness` to [`OPUS_REFERENCE_LUFS`].
pub fn format_r128(loudness: f64) -> String {
    let q = ((OPUS_REFERENCE_LUFS - loudness) * 256.0).round();
    format!(
        "{}",
        q.clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
    )
}

/// Whether `path` is an Ogg Opus file, which takes `R128_*` tags.
pub fn is_opus(path: &Path) -> bool {
    sniff(path).is_ok_and(|container| container == symphonia_tagging::Container::OggOpus)
}

/// Sets the gain tags of `track` (and `album`, when given) in `metadata`; `opus` picks the
/// `R128_*` tags instead of the `REPLAYGAIN_*` ones. A key `existing` (the tags the file has
/// now, of which `metadata` may be a replacement) already holds keeps that value unless
/// `overwrite`; a track of silence gets no gain. Returns whether any tag was written from the
/// measurement.
pub fn apply(
    metadata: &mut Metadata,
    existing: &Metadata,
    opus: bool,
    track: &TrackLoudness,
    album: Option<&AlbumLoudness>,
    overwrite: bool,
) -> bool {
    let mut put = |key: &str, value: Option<String>| -> bool {
        if !overwrite && let Some(old) = existing.get(key) {
            metadata.set(key, old);
            return false;
        }
        match value {
            Some(value) => {
                metadata.set(key, value);
                true
            }
            None => false,
        }
    };
    let mut wrote = false;
    if opus {
        wrote |= put(R128_TRACK_GAIN, track.loudness.map(format_r128));
        if let Some(album) = album {
            wrote |= put(R128_ALBUM_GAIN, album.loudness.map(format_r128));
        }
    } else {
        let gain = |loudness: Option<f64>| loudness.map(|l| format_gain(gain_db(l)));
        wrote |= put(REPLAYGAIN_TRACK_GAIN, gain(track.loudness));
        wrote |= put(
            REPLAYGAIN_TRACK_PEAK,
            track.loudness.map(|_| format_peak(track.peak)),
        );
        if let Some(album) = album {
            wrote |= put(REPLAYGAIN_ALBUM_GAIN, gain(album.loudness));
            wrote |= put(
                REPLAYGAIN_ALBUM_PEAK,
                album.loudness.map(|_| format_peak(album.peak)),
            );
        }
    }
    wrote
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `seconds` of a 997 Hz sine at `amplitude`, the same on `channels` channels.
    fn sine(rate: u32, channels: usize, amplitude: f32, seconds: u32) -> Vec<f32> {
        (0..rate * seconds)
            .flat_map(|n| {
                let t = n as f32 / rate as f32;
                let v = amplitude * (2.0 * std::f32::consts::PI * 997.0 * t).sin();
                std::iter::repeat_n(v, channels)
            })
            .collect()
    }

    fn track(amplitude: f32) -> TrackLoudness {
        let mut meter = Meter::new(48_000, 2).unwrap();
        meter.push(&sine(48_000, 2, amplitude, 10)).unwrap();
        meter.finish().unwrap()
    }

    #[test]
    fn a_stereo_sine_measures_its_level_in_lufs() {
        // -20 dBFS on both channels reads -20 LUFS (EBU Tech 3341 calibration).
        let t = track(0.1);
        assert!((t.loudness.unwrap() + 20.0).abs() < 0.1, "{t:?}");
        assert!((t.peak - 0.1).abs() < 0.005);
        assert!((gain_db(t.loudness.unwrap()) - 2.0).abs() < 0.1);
    }

    #[test]
    fn silence_has_no_loudness() {
        let mut meter = Meter::new(44_100, 2).unwrap();
        meter.push(&vec![0.0; 44_100 * 4 * 2]).unwrap();
        assert_eq!(meter.finish().unwrap().loudness, None);
    }

    #[test]
    fn an_album_is_measured_as_one_programme() {
        let (quiet, loud) = (track(0.05), track(0.2));
        let album = album(&[&quiet, &loud]).unwrap();
        // The energy mean of -26 and -14 LUFS is -17 (10·log10((10^-2.6 + 10^-1.4) / 2)),
        // and the gate leaves out neither; far from the mean of the two loudnesses (-20).
        assert!((album.loudness.unwrap() + 17.0).abs() < 0.5, "{album:?}");
        assert!((album.peak - 0.2).abs() < 0.01);
    }

    #[test]
    fn formats() {
        assert_eq!(format_gain(-6.534), "-6.53 dB");
        assert_eq!(format_peak(0.9885474), "0.988547");
        // -23 LUFS is zero gain; 1 dB louder than the target is -256.
        assert_eq!(format_r128(-23.0), "0");
        assert_eq!(format_r128(-22.0), "-256");
        assert_eq!(format_r128(-33.0), "2560");
    }

    #[test]
    fn apply_writes_the_tags_and_keeps_existing_ones_without_overwrite() {
        let t = track(0.1);
        let two = format_gain(gain_db(t.loudness.unwrap()));
        let mut md = Metadata::new();
        assert!(apply(&mut md, &Metadata::new(), false, &t, None, false));
        assert_eq!(md.get(REPLAYGAIN_TRACK_GAIN), Some(two.as_str()));
        assert!(md.get(REPLAYGAIN_TRACK_PEAK).unwrap().starts_with("0.1"));
        assert_eq!(md.get(REPLAYGAIN_ALBUM_GAIN), None);

        let mut existing = Metadata::new();
        existing.set(REPLAYGAIN_TRACK_GAIN, "-9.00 dB");
        let mut kept = Metadata::new();
        apply(&mut kept, &existing, false, &t, None, false);
        assert_eq!(kept.get(REPLAYGAIN_TRACK_GAIN), Some("-9.00 dB"));
        assert!(kept.get(REPLAYGAIN_TRACK_PEAK).is_some());
        let mut replaced = Metadata::new();
        apply(&mut replaced, &existing, false, &t, None, true);
        assert_eq!(replaced.get(REPLAYGAIN_TRACK_GAIN), Some(two.as_str()));
    }

    #[test]
    fn opus_gets_r128_tags_only() {
        let t = track(0.1);
        let mut md = Metadata::new();
        let a = AlbumLoudness {
            loudness: Some(-20.0),
            peak: 0.5,
        };
        apply(&mut md, &Metadata::new(), true, &t, Some(&a), false);
        let q: i32 = md.get(R128_TRACK_GAIN).unwrap().parse().unwrap();
        assert!((q + 768).abs() < 5, "{q}");
        assert_eq!(md.get(R128_ALBUM_GAIN), Some("-768"));
        assert_eq!(md.get(REPLAYGAIN_TRACK_GAIN), None);
    }

    #[test]
    fn gain_tags_are_read_in_their_written_forms() {
        assert_eq!(parse_gain("-6.5 dB"), Some(-6.5));
        assert_eq!(parse_gain(" 3.25"), Some(3.25));
        assert_eq!(parse_gain("-6.5dB"), Some(-6.5));
        assert_eq!(parse_gain("+1.0 db"), Some(1.0));
        assert_eq!(parse_gain(&format_gain(-6.534)), Some(-6.53));
        for bad in ["", "dB", "abc", "nan", "NaN dB", "inf dB", "-inf", "1e999"] {
            assert_eq!(parse_gain(bad), None, "{bad}");
        }
    }

    #[test]
    fn peaks_are_finite_and_not_negative() {
        assert_eq!(parse_peak(&format_peak(0.988_547)), Some(0.988_547));
        assert_eq!(parse_peak(" 1 "), Some(1.0));
        for bad in ["", "-0.5", "nan", "inf", "loud"] {
            assert_eq!(parse_peak(bad), None, "{bad}");
        }
    }

    #[test]
    fn r128_is_q7_8_and_moves_to_the_replaygain_reference() {
        assert_eq!(parse_r128("-768"), Some(-3.0));
        assert_eq!(parse_r128(" 128 "), Some(0.5));
        assert_eq!(parse_r128("40000"), None);
        assert_eq!(parse_r128("-3.0 dB"), None);
        let loudness = -20.0;
        let q = parse_r128(&format_r128(loudness)).unwrap();
        assert!((r128_to_replaygain(q) - gain_db(loudness)).abs() < 0.01);
    }
}
