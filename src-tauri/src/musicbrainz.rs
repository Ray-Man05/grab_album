use reqwest::Client;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::sleep;

const MUSICBRAINZ_BASE: &str = "https://musicbrainz.org/ws/2/";
const USER_AGENT: &str = "download-album/0.1.0 ( https://github.com/rayane/download-album )";

/// MusicBrainz allows one request per second; stay comfortably under it.
const MIN_REQUEST_INTERVAL: Duration = Duration::from_millis(1100);
const MAX_ATTEMPTS: usize = 4;

fn boxed_error(message: impl Into<String>) -> Box<dyn std::error::Error> {
    Box::new(std::io::Error::new(
        std::io::ErrorKind::Other,
        message.into(),
    ))
}

/// Render a reqwest error with its causes ("dns error: ...", "connection reset").
fn describe(err: &reqwest::Error) -> String {
    let mut message = err.to_string();
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

/// MusicBrainz client for album search and metadata lookup.
#[derive(Clone)]
pub struct MusicBrainz {
    client: Client,
    /// Fallback client pinned to IPv4.
    ///
    /// Dual-stack machines whose IPv6 route is broken resolve an AAAA record
    /// first and every request dies before reaching MusicBrainz. curl and the
    /// OS retry over IPv4, but reqwest does not, so after a network error we
    /// switch to this client instead of failing the user.
    ipv4_client: Client,
    /// Sticky: once a transport failure shows this machine's IPv6 route is
    /// unusable, stop paying the failed-connect penalty on every request.
    prefer_ipv4: Arc<AtomicBool>,
    last_request: Arc<Mutex<Option<Instant>>>,
}

impl MusicBrainz {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let client = Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent(USER_AGENT)
            .build()?;
        let ipv4_client = Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent(USER_AGENT)
            .local_address(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED))
            .build()?;
        Ok(Self {
            client,
            ipv4_client,
            prefer_ipv4: Arc::new(AtomicBool::new(false)),
            last_request: Arc::new(Mutex::new(None)),
        })
    }

    /// Serialise requests so we never exceed MusicBrainz's rate limit.
    async fn throttle(&self) {
        let wait = {
            let mut slot = match self.last_request.lock() {
                Ok(slot) => slot,
                Err(poisoned) => poisoned.into_inner(),
            };
            let now = Instant::now();
            let wait = slot
                .map(|previous| MIN_REQUEST_INTERVAL.saturating_sub(now.duration_since(previous)))
                .unwrap_or(Duration::ZERO);
            *slot = Some(now + wait);
            wait
        };
        if !wait.is_zero() {
            sleep(wait).await;
        }
    }

    /// GET a JSON document, retrying when MusicBrainz reports itself busy.
    async fn get_json<T: DeserializeOwned>(
        &self,
        url: &str,
    ) -> Result<T, Box<dyn std::error::Error>> {
        let mut last_error = String::from("MusicBrainz request failed");

        for attempt in 1..=MAX_ATTEMPTS {
            self.throttle().await;

            let client = if self.prefer_ipv4.load(Ordering::Relaxed) {
                &self.ipv4_client
            } else {
                &self.client
            };

            let response = match client.get(url).send().await {
                Ok(response) => response,
                Err(err) => {
                    last_error = format!("network error: {}", describe(&err));
                    self.prefer_ipv4.store(true, Ordering::Relaxed);
                    if attempt < MAX_ATTEMPTS {
                        sleep(Duration::from_millis(700 * attempt as u64)).await;
                        continue;
                    }
                    return Err(boxed_error(last_error));
                }
            };

            let status = response.status();
            if status.is_success() {
                let body = response.text().await?;
                // MusicBrainz occasionally answers 200 with {"error": "..."}.
                let value: serde_json::Value = serde_json::from_str(&body).map_err(|err| {
                    let snippet: String = body.chars().take(180).collect();
                    boxed_error(format!(
                        "unexpected MusicBrainz response ({err}): {snippet}"
                    ))
                })?;

                if let Some(message) = value.get("error").and_then(|e| e.as_str()) {
                    last_error = format!("MusicBrainz error: {message}");
                    if attempt < MAX_ATTEMPTS {
                        sleep(Duration::from_millis(800 * attempt as u64)).await;
                        continue;
                    }
                    return Err(boxed_error(last_error));
                }

                return serde_json::from_value(value)
                    .map_err(|err| boxed_error(format!("unexpected MusicBrainz payload: {err}")));
            }

            last_error = format!("MusicBrainz returned HTTP {status}");
            let retryable = status.as_u16() == 429
                || status.as_u16() == 502
                || status.as_u16() == 503
                || status.as_u16() == 504;
            if !retryable || attempt == MAX_ATTEMPTS {
                return Err(boxed_error(last_error));
            }
            sleep(Duration::from_millis(800 * attempt as u64)).await;
        }

        Err(boxed_error(last_error))
    }

    /// Search releases by artist + album name, returning autocomplete-style suggestions.
    pub async fn search_releases(
        &self,
        artist: &str,
        album: &str,
        limit: u32,
    ) -> Result<Vec<ReleaseSuggestion>, Box<dyn std::error::Error>> {
        let query = build_release_query(artist, album);
        let url = format!(
            "{}release?query={}&limit={}&fmt=json",
            MUSICBRAINZ_BASE,
            urlencoding::encode(&query),
            limit
        );

        let resp: ReleaseSearchResponse = self.get_json(&url).await?;

        let mut suggestions: Vec<ReleaseSuggestion> = resp
            .releases
            .into_iter()
            .map(|r| ReleaseSuggestion {
                score: r.score.unwrap_or(0),
                artist: join_credits(&r.artist_credit),
                id: r.id,
                title: r.title,
                date: r.date,
                country: r.country,
            })
            .collect();

        // MusicBrainz already sorts by score, but make the ordering explicit so
        // the first entry is always the most relevant one.
        suggestions.sort_by(|a, b| b.score.cmp(&a.score));
        Ok(suggestions)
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
            urlencoding::encode(query.trim()),
            limit
        );

        let resp: ArtistSearchResponse = self.get_json(&url).await?;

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

        // The release endpoint returns the release object directly (no wrapper).
        let release: ReleaseDetail = self.get_json(&url).await?;

        Ok(release)
    }
}

impl Default for MusicBrainz {
    fn default() -> Self {
        Self::new().expect("failed to create MusicBrainz client")
    }
}

/// Build a Lucene query for the release search endpoint.
///
/// Autocomplete feeds this a *partially typed* value, so the last word gets a
/// trailing wildcard (`Pyramid Son` → `Son*`). Lucene rejects wildcards inside
/// quoted phrases, so each word becomes its own term, AND-ed together, and the
/// whole field is wrapped in parentheses.
pub fn build_release_query(artist: &str, album: &str) -> String {
    [("artist", artist), ("release", album)]
        .into_iter()
        .filter_map(|(field, value)| field_query(field, value))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Turn `field = "Pyramid Son"` into `release:(Pyramid AND Son*)`.
///
/// Words of a single character are left unwildcarded: `A*` would match almost
/// the whole catalogue and MusicBrainz answers those with a 503.
fn field_query(field: &str, value: &str) -> Option<String> {
    let tokens: Vec<&str> = value.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }

    let last = tokens.len() - 1;
    let terms: Vec<String> = tokens
        .iter()
        .enumerate()
        .map(|(index, token)| {
            let escaped = escape_lucene(token);
            if index == last && token.chars().count() > 1 {
                format!("{escaped}*")
            } else {
                escaped
            }
        })
        .collect();

    Some(format!("{field}:({})", terms.join(" AND ")))
}

/// Escape every Lucene metacharacter so user input can never add operators,
/// wildcards, ranges or grouping of its own.
fn escape_lucene(input: &str) -> String {
    const SPECIAL: &str = r#"\+-!(){}[]^"~*?:/&|"#;
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if SPECIAL.contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Join MusicBrainz artist credits into a single display string.
fn join_credits(credits: &[ArtistCredit]) -> String {
    let mut out = String::new();
    for credit in credits {
        out.push_str(&credit.name);
        if let Some(join) = &credit.joinphrase {
            out.push_str(join);
        }
    }
    out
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
    #[serde(default)]
    score: Option<i32>,
    #[serde(default, rename = "artist-credit")]
    artist_credit: Vec<ArtistCredit>,
    date: Option<String>,
    country: Option<String>,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub(crate) struct ArtistCredit {
    name: String,
    #[serde(default)]
    joinphrase: Option<String>,
}

#[derive(Deserialize)]
struct ArtistSearchResponse {
    artists: Vec<ArtistSearchItem>,
}

#[derive(Deserialize)]
struct ArtistSearchItem {
    id: String,
    name: String,
    #[serde(default, rename = "sort-name")]
    sort_name: Option<String>,
}

// ---------------------------------------------------------------------------
// Release detail models
// ---------------------------------------------------------------------------

#[derive(Deserialize, Debug, Clone)]
pub struct ReleaseDetail {
    pub id: String,
    pub title: String,
    #[serde(default, rename = "artist-credit")]
    pub artist_credit: Vec<ArtistCredit>,
    pub date: Option<String>,
    pub country: Option<String>,
    #[serde(default)]
    pub media: Vec<Medium>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Medium {
    pub position: Option<u32>,
    #[allow(dead_code)]
    pub format: Option<String>,
    /// MusicBrainz returns the tracklist under `tracks` (not `track-list`).
    #[serde(default, rename = "tracks")]
    pub track_list: Vec<Track>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Track {
    pub position: u32,
    pub title: String,
    #[serde(default, rename = "artist-credit")]
    pub artist_credit: Vec<ArtistCredit>,
    pub recording: Option<Recording>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Recording {
    pub id: String,
    #[allow(dead_code)]
    #[serde(default)]
    pub title: String,
    pub length: Option<u32>,
}

impl ReleaseDetail {
    /// Album artist as a single display string.
    pub fn display_artist(&self) -> String {
        join_credits(&self.artist_credit)
    }

    /// Flat, ordered tracklist across all media (respects disc numbers).
    pub fn planned_tracks(&self) -> Vec<PlannedTrack> {
        let disc_count = self.media.len().max(1);
        let mut out = Vec::new();
        for (index, medium) in self.media.iter().enumerate() {
            let disc = medium.position.unwrap_or(index as u32 + 1);
            for track in &medium.track_list {
                let artist = if track.artist_credit.is_empty() {
                    self.display_artist()
                } else {
                    join_credits(&track.artist_credit)
                };
                out.push(PlannedTrack {
                    disc,
                    number: track.position,
                    title: track.title.clone(),
                    artist,
                    recording_id: track.recording.as_ref().map(|r| r.id.clone()),
                    length_ms: track.recording.as_ref().and_then(|r| r.length),
                    multi_disc: disc_count > 1,
                });
            }
        }
        out
    }
}

/// A single track ready to be downloaded and tagged.
#[derive(Debug, Clone)]
pub struct PlannedTrack {
    pub disc: u32,
    pub number: u32,
    pub title: String,
    pub artist: String,
    pub recording_id: Option<String>,
    pub length_ms: Option<u32>,
    pub multi_disc: bool,
}

impl PlannedTrack {
    /// `01 - Title` or `1-01 - Title` when the release has multiple discs.
    pub fn file_stem(&self) -> String {
        if self.multi_disc {
            format!("{}-{:02} - {}", self.disc, self.number, self.title)
        } else {
            format!("{:02} - {}", self.number, self.title)
        }
    }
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
    pub score: i32,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ArtistSuggestion {
    pub id: String,
    pub name: String,
    pub sort_name: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TrackMetadata {
    pub disc: u32,
    pub position: u32,
    pub title: String,
    pub artist: String,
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
        let artist = r.display_artist();
        let tracks = r
            .planned_tracks()
            .into_iter()
            .map(|t| TrackMetadata {
                disc: t.disc,
                position: t.number,
                title: t.title,
                artist: t.artist,
                recording_id: t.recording_id,
                length_ms: t.length_ms,
            })
            .collect();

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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_wildcards_only_the_last_word() {
        let q = build_release_query("Radiohead", "Pyramid Son");
        assert_eq!(q, r#"artist:(Radiohead*) AND release:(Pyramid AND Son*)"#);
    }

    #[test]
    fn query_keeps_single_char_words_unwildcarded() {
        assert_eq!(build_release_query("", "Kid A"), r#"release:(Kid AND A)"#);
    }

    #[test]
    fn query_escapes_metacharacters() {
        let q = build_release_query(r#"The "Band""#, "Album");
        assert_eq!(q, r#"artist:(The AND \"Band\"*) AND release:(Album*)"#);
    }

    #[test]
    fn query_escapes_backslashes() {
        let q = build_release_query(r"AC\DC", "Back in Black");
        assert_eq!(
            q,
            r#"artist:(AC\\DC*) AND release:(Back AND in AND Black*)"#
        );
    }

    #[test]
    fn query_omits_empty_parts() {
        assert_eq!(build_release_query("", "Kid A"), r#"release:(Kid AND A)"#);
        assert_eq!(
            build_release_query("Portishead", ""),
            r#"artist:(Portishead*)"#
        );
        assert_eq!(build_release_query("  ", "  "), "");
    }

    #[test]
    fn query_trims_whitespace() {
        assert_eq!(
            build_release_query("  Bjork  ", " Homogenic "),
            r#"artist:(Bjork*) AND release:(Homogenic*)"#
        );
    }

    #[test]
    fn joins_artist_credits_with_joinphrases() {
        let credits = vec![
            ArtistCredit {
                name: "Jay-Z".into(),
                joinphrase: Some(" & ".into()),
            },
            ArtistCredit {
                name: "Kanye West".into(),
                joinphrase: None,
            },
        ];
        assert_eq!(join_credits(&credits), "Jay-Z & Kanye West");
        assert_eq!(join_credits(&[]), "");
    }

    const RELEASE_JSON: &str = r#"{
      "id": "mbid-1234",
      "title": "Demo Album",
      "date": "2005-03-01",
      "country": "GB",
      "artist-credit": [{ "name": "Demo Artist", "joinphrase": "" }],
      "media": [
        {
          "position": 1,
          "format": "CD",
          "tracks": [
            { "position": 1, "title": "First", "artist-credit": [{ "name": "Demo Artist" }],
              "recording": { "id": "rec-1", "title": "First", "length": 213000 } },
            { "position": 2, "title": "Second", "artist-credit": [{ "name": "Featured Guest" }],
              "recording": { "id": "rec-2", "title": "Second" } }
          ]
        }
      ]
    }"#;

    fn parse_release(json: &str) -> ReleaseDetail {
        // The real API returns the release object directly, without a wrapper.
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn parses_release_tracklist() {
        let release = parse_release(RELEASE_JSON);
        assert_eq!(release.title, "Demo Album");
        assert_eq!(release.display_artist(), "Demo Artist");

        let tracks = release.planned_tracks();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].title, "First");
        assert_eq!(tracks[0].artist, "Demo Artist");
        assert_eq!(tracks[0].length_ms, Some(213000));
        // Track-level artist credits win over the release artist.
        assert_eq!(tracks[1].artist, "Featured Guest");
        assert_eq!(tracks[1].length_ms, None);
        assert!(!tracks[0].multi_disc);
    }

    #[test]
    fn file_stem_is_zero_padded() {
        let release = parse_release(RELEASE_JSON);
        let tracks = release.planned_tracks();
        assert_eq!(tracks[0].file_stem(), "01 - First");
        assert_eq!(tracks[1].file_stem(), "02 - Second");
    }

    #[test]
    fn multi_disc_release_gets_disc_prefix() {
        let json = r#"{
          "id": "mbid-2", "title": "Double", "date": "1999",
          "artist-credit": [{ "name": "Band" }],
          "media": [
            { "position": 1, "tracks": [{ "position": 1, "title": "One" }] },
            { "position": 2, "tracks": [{ "position": 1, "title": "Two" }] }
          ]
        }"#;
        let tracks = parse_release(json).planned_tracks();
        assert_eq!(tracks.len(), 2);
        assert!(tracks[0].multi_disc);
        assert_eq!(tracks[0].file_stem(), "1-01 - One");
        assert_eq!(tracks[1].file_stem(), "2-01 - Two");
    }

    #[test]
    fn missing_media_does_not_panic() {
        let json = r#"{ "id": "x", "title": "Empty", "artist-credit": [] }"#;
        let release = parse_release(json);
        assert!(release.planned_tracks().is_empty());
        assert_eq!(release.display_artist(), "");
    }

    #[test]
    fn release_metadata_flattens_tracks() {
        let meta = ReleaseMetadata::from(parse_release(RELEASE_JSON));
        assert_eq!(meta.artist, "Demo Artist");
        assert_eq!(meta.tracks.len(), 2);
        assert_eq!(meta.tracks[0].disc, 1);
        assert_eq!(meta.tracks[0].position, 1);
        assert_eq!(meta.tracks[1].title, "Second");
    }

    #[test]
    fn sorts_search_results_by_score() {
        let json = r#"{
          "releases": [
            { "id": "low", "title": "B", "score": 40, "artist-credit": [{ "name": "X" }] },
            { "id": "high", "title": "A", "score": 100, "artist-credit": [{ "name": "X" }] },
            { "id": "mid", "title": "C", "score": 70, "artist-credit": [{ "name": "X" }] }
          ]
        }"#;
        let resp: ReleaseSearchResponse = serde_json::from_str(json).unwrap();
        let mut items: Vec<ReleaseSuggestion> = resp
            .releases
            .into_iter()
            .map(|r| ReleaseSuggestion {
                score: r.score.unwrap_or(0),
                artist: join_credits(&r.artist_credit),
                id: r.id,
                title: r.title,
                date: r.date,
                country: r.country,
            })
            .collect();
        items.sort_by(|a, b| b.score.cmp(&a.score));
        assert_eq!(items[0].id, "high");
        assert_eq!(items[2].id, "low");
    }

    /// Live probe against the real MusicBrainz API. Run with:
    /// `cargo test live_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_probe() {
        let client = reqwest::blocking::Client::builder()
            .user_agent(USER_AGENT)
            .build()
            .unwrap();

        // MusicBrainz answers 503 (or 200 + {"error": ...}) when busy.
        let get = |url: &str| -> String {
            for attempt in 1..=6 {
                let resp = client.get(url).send().unwrap();
                let status = resp.status();
                let text = resp.text().unwrap();
                if status.is_success() && !text.trim_start().starts_with("{\"error\"") {
                    return text;
                }
                println!(
                    "attempt {attempt}: HTTP {status} {}",
                    &text[..text.len().min(120)]
                );
                std::thread::sleep(Duration::from_millis(1200 * attempt));
            }
            panic!("MusicBrainz stayed unavailable");
        };

        let query = build_release_query("Radiohead", "OK Computer");
        let url = format!(
            "{}release?query={}&limit=3&fmt=json",
            MUSICBRAINZ_BASE,
            urlencoding::encode(&query)
        );

        let text = get(&url);
        println!("len={}", text.len());

        match serde_json::from_str::<ReleaseSearchResponse>(&text) {
            Ok(parsed) => {
                println!("parsed {} releases", parsed.releases.len());
                for release in parsed.releases {
                    println!(
                        "  {:?} score={:?} artist={:?}",
                        release.title,
                        release.score,
                        join_credits(&release.artist_credit)
                    );
                }
            }
            Err(err) => panic!("serde error: {err}"),
        }
    }

    /// Live probe for the release detail endpoint (tracklist parsing).
    /// `cargo test live_release_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_release_probe() {
        let client = reqwest::blocking::Client::builder()
            .user_agent(USER_AGENT)
            .build()
            .unwrap();

        // MusicBrainz answers 503 when it is busy; retry a few times.
        let get = |url: &str| -> String {
            for attempt in 1..=6 {
                let resp = client.get(url).send().unwrap();
                let status = resp.status();
                let text = resp.text().unwrap();
                if status.is_success() {
                    return text;
                }
                println!("attempt {attempt}: HTTP {status}");
                std::thread::sleep(Duration::from_millis(1200 * attempt));
            }
            panic!("MusicBrainz stayed unavailable");
        };

        let query = build_release_query("Radiohead", "OK Computer");
        let search_url = format!(
            "{}release?query={}&limit=1&fmt=json",
            MUSICBRAINZ_BASE,
            urlencoding::encode(&query)
        );
        let search: ReleaseSearchResponse =
            serde_json::from_str(&get(&search_url)).expect("could not parse search JSON");
        let best = search
            .releases
            .into_iter()
            .next()
            .expect("no search results");
        std::thread::sleep(Duration::from_millis(1100));

        let url = format!(
            "{}release/{}?inc=recordings+artist-credits+labels+media&fmt=json",
            MUSICBRAINZ_BASE, best.id
        );
        let text = get(&url);
        let parsed: ReleaseDetail = match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(err) => panic!("serde error: {err}\nbody: {}", &text[..text.len().min(500)]),
        };

        let release = parsed;
        let tracks = release.planned_tracks();
        println!(
            "album={:?} artist={:?} tracks={} first={:?}",
            release.title,
            release.display_artist(),
            tracks.len(),
            tracks.first().map(|t| t.file_stem())
        );
        assert!(!tracks.is_empty(), "expected a non-empty tracklist");
        assert!(
            !release.display_artist().is_empty(),
            "expected an album artist"
        );
    }
}
