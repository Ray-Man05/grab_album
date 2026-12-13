//! Lyrics lookup through LRCLIB (<https://lrclib.net>).
//!
//! LRCLIB is a free, community-maintained lyrics database with no API key.
//! The exact-match endpoint is tried first; when it has no entry the search
//! endpoint is used and filtered by duration so a live or re-recorded version
//! does not lend its lyrics to the studio track.

use std::time::Duration;

use serde::Deserialize;

const API: &str = "https://lrclib.net/api";
const USER_AGENT: &str = "grab-album/0.1.0 ( https://github.com/Ray-Man05/grab_album )";

/// Accepted duration difference for a search hit, in seconds.
const DURATION_TOLERANCE: u64 = 5;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lyrics {
    /// Unsynchronised text, suitable for the `LYRICS` tag.
    pub plain: Option<String>,
    /// LRC text with `[mm:ss.xx]` timestamps.
    pub synced: Option<String>,
}

impl Lyrics {
    fn is_empty(&self) -> bool {
        self.plain.is_none() && self.synced.is_none()
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
struct Record {
    #[serde(default, rename = "plainLyrics")]
    plain: Option<String>,
    #[serde(default, rename = "syncedLyrics")]
    synced: Option<String>,
    #[serde(default)]
    instrumental: bool,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default, rename = "albumName")]
    album: Option<String>,
}

impl Record {
    fn into_lyrics(self) -> Option<Lyrics> {
        if self.instrumental {
            return None;
        }
        let lyrics = Lyrics {
            plain: non_empty(self.plain),
            synced: non_empty(self.synced),
        };
        if lyrics.is_empty() {
            None
        } else {
            Some(lyrics)
        }
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty())
}

/// A client with a sensible timeout and the descriptive user agent LRCLIB asks
/// for. Built once per download and reused for every track.
pub fn client() -> Option<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(USER_AGENT)
        .build()
        .ok()
}

/// Look lyrics up for one track. Network and "not found" both return `None`:
/// lyrics are an enhancement, never a reason to fail a download.
pub fn fetch(
    client: &reqwest::blocking::Client,
    artist: &str,
    title: &str,
    album: Option<&str>,
    duration_secs: Option<u64>,
) -> Option<Lyrics> {
    let artist = artist.trim();
    let title = title.trim();
    if artist.is_empty() || title.is_empty() {
        return None;
    }

    if let Some(lyrics) = exact(client, artist, title, album, duration_secs) {
        return Some(lyrics);
    }

    search(client, artist, title, album, duration_secs)
}

fn exact(
    client: &reqwest::blocking::Client,
    artist: &str,
    title: &str,
    album: Option<&str>,
    duration_secs: Option<u64>,
) -> Option<Lyrics> {
    let mut query = vec![("artist_name", artist), ("track_name", title)];
    if let Some(album) = album.filter(|value| !value.trim().is_empty()) {
        query.push(("album_name", album));
    }
    let duration_value = duration_secs.map(|duration| duration.to_string());
    if let Some(duration) = duration_value.as_deref() {
        query.push(("duration", duration));
    }

    let record = client
        .get(format!("{API}/get"))
        .query(&query)
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json::<Record>()
        .ok()?;

    record.into_lyrics()
}

fn normalize(value: &str) -> String {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|ch| ch.is_alphanumeric())
        .collect()
}

/// How good a search hit is for the album track. The previous code took the
/// first duration-matching record, which could be a live or compilation
/// version with the album one further down the list (BUG-004).
fn score(record: &Record, album_key: Option<&str>, duration_secs: Option<u64>) -> i32 {
    let mut score = 0;

    if let (Some(album), Some(found_album)) = (album_key, record.album.as_deref()) {
        let found_key = normalize(found_album);
        if !found_key.is_empty() {
            if found_key == album {
                score += 40;
            } else if found_key.contains(album) || album.contains(&found_key) {
                score += 10;
            } else {
                score -= 10;
            }
        }
    }

    if let (Some(expected), Some(found)) = (duration_secs, record.duration) {
        let delta = (found.round() as i64 - expected as i64).unsigned_abs();
        score += match delta {
            0 => 30,
            1 => 25,
            2 => 20,
            delta if delta <= DURATION_TOLERANCE => 10,
            _ => 0,
        };
    }

    // Prefer a complete record when two otherwise equal hits exist.
    if record.synced.is_some() {
        score += 3;
    }
    if record.plain.is_some() {
        score += 1;
    }
    score
}

fn search(
    client: &reqwest::blocking::Client,
    artist: &str,
    title: &str,
    album: Option<&str>,
    duration_secs: Option<u64>,
) -> Option<Lyrics> {
    let records = client
        .get(format!("{API}/search"))
        .query(&[("artist_name", artist), ("track_name", title)])
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json::<Vec<Record>>()
        .ok()?;

    let album_key = album
        .map(normalize)
        .filter(|value| !value.is_empty())
        .unwrap_or_default();

    let best = records
        .iter()
        .filter(|record| match (duration_secs, record.duration) {
            (Some(expected), Some(found)) => {
                (found.round() as i64 - expected as i64).unsigned_abs() <= DURATION_TOLERANCE
            }
            // Without a duration on either side there is nothing to compare;
            // keep the candidate and let the ranking decide.
            _ => true,
        })
        .filter(|record| !record.instrumental)
        .filter(|record| record.plain.is_some() || record.synced.is_some())
        .max_by_key(|record| {
            score(
                record,
                Some(album_key.as_str()).filter(|key| !key.is_empty()),
                duration_secs,
            )
        })?;

    best.clone().into_lyrics()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_and_synced_are_kept_separately() {
        let record = Record {
            plain: Some("Hello\nWorld".into()),
            synced: Some("[00:01.00] Hello".into()),
            ..Default::default()
        };
        let lyrics = record.into_lyrics().unwrap();
        assert_eq!(lyrics.plain.as_deref(), Some("Hello\nWorld"));
        assert_eq!(lyrics.synced.as_deref(), Some("[00:01.00] Hello"));
    }

    #[test]
    fn instrumental_tracks_have_no_lyrics() {
        let record = Record {
            plain: Some("ignored".into()),
            instrumental: true,
            ..Default::default()
        };
        assert!(record.into_lyrics().is_none());
    }

    #[test]
    fn blank_and_null_lyrics_are_dropped() {
        let record = Record {
            plain: Some("   ".into()),
            synced: None,
            ..Default::default()
        };
        assert!(record.into_lyrics().is_none());
    }

    #[test]
    fn empty_lyrics_object_reports_empty() {
        assert!(Lyrics::default().is_empty());
        assert!(!Lyrics {
            plain: Some("x".into()),
            synced: None,
        }
        .is_empty());
    }

    #[test]
    fn album_match_outranks_a_live_record_of_the_same_length() {
        let live = Record {
            plain: Some("live words".into()),
            duration: Some(241.0),
            album: Some("Live at Wembley".into()),
            ..Default::default()
        };
        let album = Record {
            plain: Some("album words".into()),
            duration: Some(243.0),
            album: Some("New Dawn".into()),
            ..Default::default()
        };

        let album_key = normalize("New Dawn");
        assert!(
            score(&album, Some(&album_key), Some(243)) > score(&live, Some(&album_key), Some(243))
        );
    }

    #[test]
    fn exact_duration_beats_a_near_miss() {
        let exact = Record {
            plain: Some("exact".into()),
            duration: Some(200.0),
            ..Default::default()
        };
        let near = Record {
            plain: Some("near".into()),
            duration: Some(204.0),
            ..Default::default()
        };

        assert!(score(&exact, None, Some(200)) > score(&near, None, Some(200)));
    }

    #[test]
    fn album_name_is_normalized_for_comparison() {
        assert_eq!(
            normalize("The Sickness (Deluxe Edition)"),
            "thesicknessdeluxeedition"
        );
        assert_eq!(normalize("New Dawn"), "newdawn");
    }
}
