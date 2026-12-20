//! Telling a music server that the library changed: MPD/rmpd `update` ([`mpd`]) and
//! OpenSubsonic `startScan` ([`subsonic`]). Retrying and fanning out over several servers is up to
//! the application.

pub mod mpd;
pub mod subsonic;
