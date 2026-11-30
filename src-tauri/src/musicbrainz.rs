use reqwest::Client;
use serde::Deserialize;
use std::time::Duration;

const MUSICBRAINZ_BASE: &str = "https://musicbrainz.org/ws/2";

/// MusicBrainz client for album search and metadata lookup.
#[derive(Clone)]
pub struct MusicBrainz {
    client: Client,
}

impl MusicBrainz {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let client = Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent("download-album/0.1.0 ( https://github.com/rayane/download-album )")
            .build()?;
        Ok(Self { client })
    }

    /// Search releases by artist + album name, returning autocomplete-style suggestions.
    pub async fn search_releases(
        &self,
        artist: &str,
        album: &str,
        limit: u32,
    ) -> Result<Vec<ReleaseSuggestion>, Box<dyn std::error::Error>> {
        let mut query_parts: Vec<String> = Vec::new();
        if !artist.is_empty() {
            query_parts.push(format!(r#"artist:"{}"#, artist));
        }
        if !album.is_empty() {
            query_parts.push(format!(r#"release:"{}"#, album));
        }
        let query = query_parts.join(" AND ");

        let url = format!(
            "{}release?query={}&limit={}&fmt=json",
            MUSICBRAINZ_BASE,
            urlencoding::encode(&query),
            limit
        );

        let resp: ReleaseSearchResponse = self.client.get(&url).send().await?.json().await?;

        Ok(resp
            .releases
            .into_iter()
            .filter_map(|r| {
                let artist_name = r
                    .artist_credit
                    .first()
                    .map(|ac| ac.name.clone())
                    .unwrap_or_default();
                Some(ReleaseSuggestion {
                    id: r.id,
                    title: r.title,
                    artist: artist_name,
                    date: r.date,
                    country: r.country,
                })
            })
            .collect())
    }

    /// Search for artists by name (used for artist autocomplete).
    pub async fn search_artists(
        &self,
        query: &str,
        limit: u32,
    ) -> Result<Vec<ArtistSuggestion>, Box<dyn std::error::Error>> {
        let url = format!(
            "{}artist?query={}&limit={}&fmt=json",
            MUSICBRAINZ_BASE,
            urlencoding::encode(query),
            limit
        );

        let resp: ArtistSearchResponse = self.client.get(&url).send().await?.json().await?;

        Ok(resp
            .artists
            .into_iter()
            .map(|a| ArtistSuggestion {
                id: a.id,
                name: a.name,
                sort_name: a.sort_name,
            })
            .collect())
    }

    /// Fetch full release details including tracklist by MBID.
    pub async fn get_release(
        &self,
        mbid: &str,
    ) -> Result<ReleaseDetail, Box<dyn std::error::Error>> {
        let url = format!(
            "{}release/{}?inc=recordings+artist-credits+labels+media&fmt=json",
            MUSICBRAINZ_BASE, mbid
        );

        let resp: ReleaseDetailResponse = self.client.get(&url).send().await?.json().await?;

        Ok(resp.release)
    }
}

impl Default for MusicBrainz {
    fn default() -> Self {
        Self::new().expect("failed to create MusicBrainz client")
    }
}

// ---------------------------------------------------------------------------
// Search response models
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct ReleaseSearchResponse {
    releases: Vec<ReleaseSearchItem>,
}

#[derive(Deserialize)]
struct ReleaseSearchItem {
    id: String,
    title: String,
    artist_credit: Vec<ArtistCredit>,
    date: Option<String>,
    country: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
pub(crate) struct ArtistCredit {
    name: String,
}

#[derive(Deserialize)]
struct ArtistSearchResponse {
    artists: Vec<ArtistSearchItem>,
}

#[derive(Deserialize)]
struct ArtistSearchItem {
    id: String,
    name: String,
    sort_name: Option<String>,
}

// ---------------------------------------------------------------------------
// Release detail models
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct ReleaseDetailResponse {
    release: ReleaseDetail,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ReleaseDetail {
    pub id: String,
    pub title: String,
    pub artist_credit: Vec<ArtistCredit>,
    pub date: Option<String>,
    pub country: Option<String>,
    pub media: Vec<Medium>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Medium {
    pub position: Option<u32>,
    pub format: Option<String>,
    pub track_list: Vec<Track>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Track {
    pub position: u32,
    pub title: String,
    pub recording: Option<Recording>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Recording {
    pub id: String,
    pub title: String,
    pub length: Option<u32>,
}

// ---------------------------------------------------------------------------
// API response types for the frontend
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize)]
pub struct ReleaseSuggestion {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub date: Option<String>,
    pub country: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ArtistSuggestion {
    pub id: String,
    pub name: String,
    pub sort_name: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TrackMetadata {
    pub position: u32,
    pub title: String,
    pub recording_id: Option<String>,
    pub length_ms: Option<u32>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ReleaseMetadata {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub date: Option<String>,
    pub country: Option<String>,
    pub tracks: Vec<TrackMetadata>,
}

impl From<ReleaseDetail> for ReleaseMetadata {
    fn from(r: ReleaseDetail) -> Self {
        let artist = r
            .artist_credit
            .first()
            .map(|ac| ac.name.clone())
            .unwrap_or_default();

        let mut tracks: Vec<TrackMetadata> = Vec::new();
        for medium in &r.media {
            for track in &medium.track_list {
                tracks.push(TrackMetadata {
                    position: track.position,
                    title: track.title.clone(),
                    recording_id: track.recording.as_ref().map(|r| r.id.clone()),
                    length_ms: track.recording.as_ref().and_then(|r| r.length),
                });
            }
        }

        ReleaseMetadata {
            id: r.id,
            title: r.title,
            artist,
            date: r.date,
            country: r.country,
            tracks,
        }
    }
}
