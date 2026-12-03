use reqwest::Client;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::sleep;

use crate::config::{NetworkSettings, SearchSettings, Settings, UiSettings};

const MUSICBRAINZ_BASE: &str = "https://musicbrainz.org/ws/2/";
const USER_AGENT: &str = "download-album/0.1.0 ( https://github.com/rayane/download-album )";

/// Recent search responses kept in memory so retyping a query is free.
const CACHE_CAPACITY: usize = 64;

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
    /// Sequence numbers for the two autocomplete fields: when a newer query
    /// arrives, older in-flight ones notice and stop instead of queueing a
    /// request per keystroke behind the rate limiter.
    release_seq: Arc<AtomicU64>,
    artist_seq: Arc<AtomicU64>,
    search: SearchSettings,
    network: NetworkSettings,
    cache: Arc<Mutex<HashMap<String, CacheEntry>>>,
}

#[derive(Clone)]
struct CacheEntry {
    stored: Instant,
    items: Vec<ReleaseSuggestion>,
}

/// Tells an in-flight interactive request whether the user has typed again.
/// Stale requests return immediately instead of waiting for a rate-limit slot.
#[derive(Clone, Copy)]
struct StaleCheck<'a> {
    seq: &'a AtomicU64,
    mine: u64,
}

impl StaleCheck<'_> {
    fn stale(self) -> bool {
        self.seq.load(Ordering::Relaxed) != self.mine
    }
}

impl MusicBrainz {
    pub fn new(settings: Settings) -> Result<Self, Box<dyn std::error::Error>> {
        let timeout = settings.network.timeout();
        let client = Client::builder()
            .timeout(timeout)
            .user_agent(USER_AGENT)
            .build()?;
        let ipv4_client = Client::builder()
            .timeout(timeout)
            .user_agent(USER_AGENT)
            .local_address(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED))
            .build()?;
        Ok(Self {
            client,
            ipv4_client,
            prefer_ipv4: Arc::new(AtomicBool::new(false)),
            last_request: Arc::new(Mutex::new(None)),
            release_seq: Arc::new(AtomicU64::new(0)),
            artist_seq: Arc::new(AtomicU64::new(0)),
            search: settings.search,
            network: settings.network,
            cache: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Wait for a free rate-limit slot, giving up when the query is stale.
    /// Returns `false` when the caller should stop.
    async fn throttle(&self, check: Option<StaleCheck<'_>>) -> bool {
        loop {
            if check.is_some_and(StaleCheck::stale) {
                return false;
            }
            let wait = {
                let mut slot = match self.last_request.lock() {
                    Ok(slot) => slot,
                    Err(poisoned) => poisoned.into_inner(),
                };
                let now = Instant::now();
                match *slot {
                    Some(previous) => {
                        let interval = self.network.min_interval();
                        let elapsed = now.duration_since(previous);
                        if elapsed >= interval {
                            *slot = Some(now);
                            return true;
                        }
                        interval - elapsed
                    }
                    None => {
                        *slot = Some(now);
                        return true;
                    }
                }
            };
            if !wait.is_zero() {
                sleep(wait).await;
            }
        }
    }

    /// GET a JSON document, retrying when MusicBrainz reports itself busy.
    async fn get_json<T: DeserializeOwned>(
        &self,
        url: &str,
    ) -> Result<T, Box<dyn std::error::Error>> {
        match self
            .get_json_attempts(url, self.network.max_attempts, None)
            .await?
        {
            Some(value) => Ok(value),
            None => Err(boxed_error("MusicBrainz request cancelled")),
        }
    }

    /// `get_json` with an explicit attempt budget (interactive searches use a
    /// smaller one so the UI is not blocked by a busy server). `None` means the
    /// request was abandoned because a newer query replaced it.
    async fn get_json_attempts<T: DeserializeOwned>(
        &self,
        url: &str,
        attempts: usize,
        check: Option<StaleCheck<'_>>,
    ) -> Result<Option<T>, Box<dyn std::error::Error>> {
        let mut last_error = String::from("MusicBrainz request failed");

        for attempt in 1..=attempts {
            if check.is_some_and(StaleCheck::stale) {
                return Ok(None);
            }
            if !self.throttle(check).await {
                return Ok(None);
            }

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
                    if attempt < attempts {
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
                    if attempt < attempts {
                        sleep(Duration::from_millis(800 * attempt as u64)).await;
                        continue;
                    }
                    return Err(boxed_error(last_error));
                }

                return serde_json::from_value(value)
                    .map(Some)
                    .map_err(|err| boxed_error(format!("unexpected MusicBrainz payload: {err}")));
            }

            last_error = format!("MusicBrainz returned HTTP {status}");
            let retryable = status.as_u16() == 429
                || status.as_u16() == 502
                || status.as_u16() == 503
                || status.as_u16() == 504;
            if !retryable || attempt == attempts {
                return Err(boxed_error(last_error));
            }
            sleep(Duration::from_millis(800 * attempt as u64)).await;
        }

        Err(boxed_error(last_error))
    }

    /// Search releases by artist + album name, returning autocomplete-style
    /// suggestions collapsed to one entry per album.
    pub async fn search_releases(
        &self,
        artist: &str,
        album: &str,
    ) -> Result<Vec<ReleaseSuggestion>, Box<dyn std::error::Error>> {
        let key = cache_key(artist, album);
        if let Some(items) = self.cache_get(&key) {
            return Ok(items);
        }

        let query = build_release_query(artist, album, &self.search);
        let url = format!(
            "{}release?query={}&limit={}&fmt=json",
            MUSICBRAINZ_BASE,
            urlencoding::encode(&query),
            self.search.fetch_limit
        );

        let mine = self.release_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let check = StaleCheck {
            seq: &self.release_seq,
            mine,
        };
        let Some(resp): Option<ReleaseSearchResponse> = self.search_json(&url, check).await? else {
            // A newer keystroke replaced this query; its own request owns the
            // result, so there is nothing to show here.
            return Ok(Vec::new());
        };
        let items = collapse_versions(resp.releases, &self.search);
        self.cache_put(key, &items);
        Ok(items)
    }

    /// Search releases with a single free-text query that may contain both the
    /// artist and the album name (used by the unified lookup field).
    pub async fn search_releases_combined(
        &self,
        query: &str,
    ) -> Result<Vec<ReleaseSuggestion>, Box<dyn std::error::Error>> {
        let query = query.trim();
        if query.is_empty() || !query.chars().any(|c| c.is_alphanumeric()) {
            return Ok(Vec::new());
        }

        let key = combined_cache_key(query);
        if let Some(items) = self.cache_get(&key) {
            return Ok(items);
        }

        let lucene = build_combined_query(query, &self.search);
        let url = format!(
            "{}release?query={}&limit={}&fmt=json",
            MUSICBRAINZ_BASE,
            urlencoding::encode(&lucene),
            self.search.fetch_limit
        );

        let mine = self.release_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let check = StaleCheck {
            seq: &self.release_seq,
            mine,
        };
        let Some(resp): Option<ReleaseSearchResponse> = self.search_json(&url, check).await? else {
            return Ok(Vec::new());
        };
        let items = collapse_versions(resp.releases, &self.search);
        self.cache_put(key, &items);
        Ok(items)
    }

    /// Search for artists by name (used for artist autocomplete).
    pub async fn search_artists(
        &self,
        query: &str,
    ) -> Result<Vec<ArtistSuggestion>, Box<dyn std::error::Error>> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }

        // Same prefix wildcard as albums: `Radiohe` has to match `Radiohead*`
        // while the user is still typing.
        let lucene = field_query("artist", query).unwrap_or_default();
        let url = format!(
            "{}artist?query={}&limit={}&fmt=json",
            MUSICBRAINZ_BASE,
            urlencoding::encode(&lucene),
            self.search.max_results
        );

        let mine = self.artist_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let check = StaleCheck {
            seq: &self.artist_seq,
            mine,
        };
        let Some(resp): Option<ArtistSearchResponse> = self.search_json(&url, check).await? else {
            return Ok(Vec::new());
        };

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

    /// Interactive lookup: smaller attempt budget plus a hard deadline, so a
    /// dead network can never leave the dropdown waiting indefinitely.
    async fn search_json<T: DeserializeOwned>(
        &self,
        url: &str,
        check: StaleCheck<'_>,
    ) -> Result<Option<T>, Box<dyn std::error::Error>> {
        let deadline = Duration::from_secs(self.search.deadline_secs);
        match tokio::time::timeout(
            deadline,
            self.get_json_attempts(url, self.search.attempts, Some(check)),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(boxed_error(format!(
                "MusicBrainz did not answer within {}s",
                self.search.deadline_secs
            ))),
        }
    }

    /// Settings the frontend mirrors (debounce, minimum query length).
    pub fn ui_settings(&self) -> UiSettings {
        self.search.ui()
    }

    fn cache_get(&self, key: &str) -> Option<Vec<ReleaseSuggestion>> {
        let ttl = self.search.cache_ttl();
        if ttl.is_zero() {
            return None;
        }
        let mut cache = self.cache.lock().ok()?;
        match cache.get(key) {
            Some(entry) if entry.stored.elapsed() < ttl => Some(entry.items.clone()),
            Some(_) => {
                cache.remove(key);
                None
            }
            None => None,
        }
    }

    fn cache_put(&self, key: String, items: &[ReleaseSuggestion]) {
        if self.search.cache_ttl().is_zero() {
            return;
        }
        let Ok(mut cache) = self.cache.lock() else {
            return;
        };
        if cache.len() >= CACHE_CAPACITY {
            let oldest = cache
                .iter()
                .min_by_key(|(_, entry)| entry.stored)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                cache.remove(&oldest);
            }
        }
        cache.insert(
            key,
            CacheEntry {
                stored: Instant::now(),
                items: items.to_vec(),
            },
        );
    }

    /// Fetch full release details including tracklist by MBID.
    pub async fn get_release(
        &self,
        mbid: &str,
    ) -> Result<ReleaseDetail, Box<dyn std::error::Error>> {
        let url = format!(
            "{}release/{}?inc=recordings+artist-credits+labels+media+release-groups+isrcs+genres&fmt=json",
            MUSICBRAINZ_BASE, mbid
        );

        // The release endpoint returns the release object directly (no wrapper).
        let release: ReleaseDetail = self.get_json(&url).await?;

        Ok(release)
    }
}

impl Default for MusicBrainz {
    fn default() -> Self {
        Self::new(Settings::load_or_default()).expect("failed to create MusicBrainz client")
    }
}

/// Build a Lucene query for the release search endpoint.
///
/// Autocomplete feeds this a *partially typed* value, so the last word gets a
/// trailing wildcard (`Pyramid Son` → `Son*`). Lucene rejects wildcards inside
/// quoted phrases, so each word becomes its own term, AND-ed together, and the
/// whole field is wrapped in parentheses.
///
/// The configured type/status filters are appended so MusicBrainz only returns
/// releases the user can actually download: by default official albums only.
pub fn build_release_query(artist: &str, album: &str, search: &SearchSettings) -> String {
    let mut parts: Vec<String> = [("artist", artist), ("release", album)]
        .into_iter()
        .filter_map(|(field, value)| field_query(field, value))
        .collect();

    if let Some(filter) = list_term("primarytype", &search.primary_types) {
        parts.push(filter);
    }
    if let Some(filter) = list_term("status", &search.statuses) {
        parts.push(filter);
    }

    parts.join(" AND ")
}

/// Build a query for one free-text box where the user may type the artist, the
/// album, or both in any order. Plain (unfielded) Lucene terms search across
/// the release index, so no guessing at a split is needed.
pub fn build_combined_query(query: &str, search: &SearchSettings) -> String {
    let mut parts: Vec<String> = free_query(query).into_iter().collect();

    if let Some(filter) = list_term("primarytype", &search.primary_types) {
        parts.push(filter);
    }
    if let Some(filter) = list_term("status", &search.statuses) {
        parts.push(filter);
    }

    parts.join(" AND ")
}

/// `["album"]` → `primarytype:(album)`; `["album", "ep"]` → `primarytype:(album OR ep)`.
fn list_term(field: &str, values: &[String]) -> Option<String> {
    if values.is_empty() {
        return None;
    }
    let terms: Vec<String> = values.iter().map(|value| escape_lucene(value)).collect();
    Some(format!("{field}:({})", terms.join(" OR ")))
}

/// Collapse every pressing of the same album into a single suggestion.
///
/// MusicBrainz treats each country/format/pressing as its own release, which is
/// why the dropdown used to show the same album a dozen times. The release
/// group identifies the album, so we keep the best version per group.
fn collapse_versions(
    items: Vec<ReleaseSearchItem>,
    search: &SearchSettings,
) -> Vec<ReleaseSuggestion> {
    let mut best: HashMap<String, ReleaseSearchItem> = HashMap::new();

    for item in items {
        if item.score.unwrap_or(0) < search.min_score {
            continue;
        }
        let key = item
            .release_group
            .as_ref()
            .map(|group| group.id.clone())
            .unwrap_or_else(|| format!("release:{}", item.id));

        let replace = match best.get(&key) {
            Some(current) => version_rank(&item, search) < version_rank(current, search),
            None => true,
        };
        if replace {
            best.insert(key, item);
        }
    }

    let mut ranked: Vec<(usize, String, ReleaseSuggestion)> = best
        .into_values()
        .map(|item| {
            let rank = country_rank(&item, search);
            let date = item.date.clone().unwrap_or_default();
            (
                rank,
                date,
                ReleaseSuggestion {
                    score: item.score.unwrap_or(0),
                    artist: join_credits(&item.artist_credit),
                    id: item.id,
                    title: item.title,
                    date: item.date,
                    country: item.country,
                    track_count: item.track_count,
                },
            )
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.2.score
            .cmp(&a.2.score)
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.title.cmp(&b.2.title))
    });

    ranked
        .into_iter()
        .take(search.max_results)
        .map(|(_, _, suggestion)| suggestion)
        .collect()
}

/// Ordering key for choosing between pressings of one album: preferred country
/// first, then the earliest release, then the smallest tracklist (the standard
/// edition rather than a deluxe reissue).
fn version_rank(item: &ReleaseSearchItem, search: &SearchSettings) -> (usize, String, u32) {
    (
        country_rank(item, search),
        item.date.clone().unwrap_or_else(|| "9999".to_string()),
        item.track_count.unwrap_or(u32::MAX),
    )
}

fn country_rank(item: &ReleaseSearchItem, search: &SearchSettings) -> usize {
    item.country
        .as_deref()
        .and_then(|country| {
            search
                .preferred_countries
                .iter()
                .position(|preferred| preferred.eq_ignore_ascii_case(country))
        })
        .unwrap_or(usize::MAX)
}

/// Cache key: whitespace- and case-insensitive so retyping the same query hits.
fn cache_key(artist: &str, album: &str) -> String {
    format!("{}|{}", normalize(artist), normalize(album))
}

/// Free-text queries get their own namespace so they can never collide with an
/// artist/album pair.
fn combined_cache_key(query: &str) -> String {
    format!("q|{}", normalize(query))
}

fn normalize(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Turn `field = "Pyramid Son"` into `release:(Pyramid AND Son*)`.
///
/// Words of a single character are left unwildcarded: `A*` would match almost
/// the whole catalogue and MusicBrainz answers those with a 503.
fn field_query(field: &str, value: &str) -> Option<String> {
    terms_query(value).map(|terms| format!("{field}:{terms}"))
}

/// `(Pyramid AND Son*)` — the same term rules as `field_query`, without a field
/// prefix, for queries that may span the artist and release names.
fn free_query(value: &str) -> Option<String> {
    terms_query(value)
}

fn terms_query(value: &str) -> Option<String> {
    // Punctuation-only tokens (a lone dash, an em dash) would be escaped into
    // literal terms MusicBrainz can never match; drop them instead.
    let tokens: Vec<&str> = value
        .split_whitespace()
        .filter(|token| token.chars().any(|ch| ch.is_alphanumeric()))
        .collect();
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

    Some(format!("({})", terms.join(" AND ")))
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
    #[serde(default, rename = "release-group")]
    release_group: Option<ReleaseGroupRef>,
    #[serde(default, rename = "track-count")]
    track_count: Option<u32>,
}

/// The part of `release-group` that identifies the album behind a release.
#[derive(Deserialize)]
struct ReleaseGroupRef {
    id: String,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub(crate) struct ArtistCredit {
    name: String,
    #[serde(default)]
    joinphrase: Option<String>,
    #[serde(default)]
    artist: Option<ArtistRef>,
}

#[derive(Deserialize, Debug, Clone)]
pub(crate) struct ArtistRef {
    pub id: String,
    #[serde(default, rename = "sort-name")]
    pub sort_name: Option<String>,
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
    pub status: Option<String>,
    #[serde(default)]
    pub barcode: Option<String>,
    #[serde(default)]
    pub asin: Option<String>,
    #[serde(default, rename = "release-group")]
    pub release_group: Option<ReleaseGroup>,
    #[serde(default, rename = "label-info")]
    pub label_info: Vec<LabelInfo>,
    #[serde(default, rename = "text-representation")]
    pub text_representation: Option<TextRepresentation>,
    #[serde(default)]
    pub media: Vec<Medium>,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct ReleaseGroup {
    #[serde(default)]
    pub id: String,
    #[serde(default, rename = "primary-type")]
    pub primary_type: Option<String>,
    #[serde(default, rename = "secondary-types")]
    pub secondary_types: Vec<String>,
    #[serde(default, rename = "first-release-date")]
    pub first_release_date: Option<String>,
    #[serde(default)]
    pub genres: Vec<Genre>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Genre {
    pub name: String,
    #[serde(default)]
    pub count: u32,
}

#[derive(Deserialize, Debug, Clone)]
pub struct LabelInfo {
    #[serde(default, rename = "catalog-number")]
    pub catalog_number: Option<String>,
    #[serde(default)]
    pub label: Option<Label>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Label {
    pub name: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct TextRepresentation {
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub script: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Medium {
    pub position: Option<u32>,
    pub format: Option<String>,
    /// MusicBrainz returns the tracklist under `tracks` (not `track-list`).
    #[serde(default, rename = "tracks")]
    pub track_list: Vec<Track>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Track {
    #[serde(default)]
    pub id: Option<String>,
    pub position: u32,
    pub title: String,
    #[serde(default)]
    pub length: Option<u32>,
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
    #[serde(default)]
    pub isrcs: Vec<String>,
}

impl ReleaseDetail {
    /// Album artist as a single display string.
    pub fn display_artist(&self) -> String {
        join_credits(&self.artist_credit)
    }

    /// Flat, ordered tracklist across all media (respects disc numbers).
    pub fn planned_tracks(&self) -> Vec<PlannedTrack> {
        let disc_count = self.media.len().max(1);
        let album_artist_id = self
            .artist_credit
            .first()
            .and_then(|credit| credit.artist.as_ref())
            .map(|artist| artist.id.clone());
        let mut out = Vec::new();
        for (index, medium) in self.media.iter().enumerate() {
            let disc = medium.position.unwrap_or(index as u32 + 1);
            for track in &medium.track_list {
                let artist = if track.artist_credit.is_empty() {
                    self.display_artist()
                } else {
                    join_credits(&track.artist_credit)
                };
                let artist_id = track
                    .artist_credit
                    .first()
                    .and_then(|credit| credit.artist.as_ref())
                    .map(|artist| artist.id.clone())
                    .or_else(|| album_artist_id.clone());
                let artist_sort = track
                    .artist_credit
                    .first()
                    .and_then(|credit| credit.artist.as_ref())
                    .and_then(|artist| artist.sort_name.clone())
                    .or_else(|| self.album_artist_sort());
                out.push(PlannedTrack {
                    disc,
                    number: track.position,
                    title: track.title.clone(),
                    artist,
                    artist_id,
                    artist_sort,
                    recording_id: track.recording.as_ref().map(|r| r.id.clone()),
                    track_id: track.id.clone(),
                    isrc: track
                        .recording
                        .as_ref()
                        .and_then(|r| r.isrcs.first().cloned()),
                    length_ms: track
                        .length
                        .or_else(|| track.recording.as_ref().and_then(|r| r.length)),
                    media_format: medium.format.clone(),
                    multi_disc: disc_count > 1,
                });
            }
        }
        out
    }

    /// MBID of the release's main artist, for `MUSICBRAINZ_ALBUMARTISTID`.
    pub fn album_artist_id(&self) -> Option<String> {
        self.artist_credit
            .first()
            .and_then(|credit| credit.artist.as_ref())
            .map(|artist| artist.id.clone())
    }

    pub fn album_artist_sort(&self) -> Option<String> {
        self.artist_credit
            .first()
            .and_then(|credit| credit.artist.as_ref())
            .and_then(|artist| artist.sort_name.clone())
    }

    /// `album`, or `album; compilation` when secondary types exist.
    pub fn release_type(&self) -> Option<String> {
        let group = self.release_group.as_ref()?;
        let mut parts = Vec::new();
        if let Some(primary) = &group.primary_type {
            parts.push(primary.to_ascii_lowercase());
        }
        for secondary in &group.secondary_types {
            parts.push(secondary.to_ascii_lowercase());
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("; "))
        }
    }

    /// Most-voted MusicBrainz genre for the release group, if any.
    pub fn genre(&self) -> Option<String> {
        self.release_group
            .as_ref()?
            .genres
            .iter()
            .max_by_key(|genre| genre.count)
            .map(|genre| genre.name.clone())
    }

    pub fn original_date(&self) -> Option<String> {
        self.release_group
            .as_ref()
            .and_then(|group| group.first_release_date.clone())
    }

    pub fn script(&self) -> Option<String> {
        self.text_representation
            .as_ref()
            .and_then(|text| text.script.clone())
    }

    pub fn language(&self) -> Option<String> {
        self.text_representation
            .as_ref()
            .and_then(|text| text.language.clone())
    }

    /// First label name and catalogue number, joined across labels.
    pub fn label_and_catalog(&self) -> (Option<String>, Option<String>) {
        let labels = self
            .label_info
            .iter()
            .filter_map(|info| info.label.as_ref().map(|label| label.name.clone()))
            .collect::<Vec<_>>();
        let catalogs = self
            .label_info
            .iter()
            .filter_map(|info| info.catalog_number.clone())
            .collect::<Vec<_>>();
        (join_unique(labels), join_unique(catalogs))
    }
}

fn join_unique(values: Vec<String>) -> Option<String> {
    let mut seen = Vec::new();
    for value in values {
        let trimmed = value.trim();
        if !trimmed.is_empty() && !seen.iter().any(|existing| existing == trimmed) {
            seen.push(trimmed.to_string());
        }
    }
    if seen.is_empty() {
        None
    } else {
        Some(seen.join("; "))
    }
}

/// A single track ready to be downloaded and tagged.
#[derive(Debug, Clone)]
pub struct PlannedTrack {
    pub disc: u32,
    pub number: u32,
    pub title: String,
    pub artist: String,
    pub artist_id: Option<String>,
    pub artist_sort: Option<String>,
    pub recording_id: Option<String>,
    pub track_id: Option<String>,
    pub isrc: Option<String>,
    pub length_ms: Option<u32>,
    pub media_format: Option<String>,
    pub multi_disc: bool,
}

impl PlannedTrack {
    /// `3. Commotion`, or `1-03. Commotion` when the release has multiple
    /// discs (the disc prefix stops same-numbered tracks from colliding).
    pub fn file_stem(&self) -> String {
        if self.multi_disc {
            format!("{}-{:02}. {}", self.disc, self.number, self.title)
        } else {
            format!("{}. {}", self.number, self.title)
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_count: Option<u32>,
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

    fn search_settings() -> SearchSettings {
        crate::config::Settings::embedded()
            .expect("embedded config parses")
            .search
    }

    fn q(artist: &str, album: &str) -> String {
        build_release_query(artist, album, &search_settings())
    }

    #[test]
    fn query_wildcards_only_the_last_word() {
        assert_eq!(
            q("Radiohead", "Pyramid Son"),
            r#"artist:(Radiohead*) AND release:(Pyramid AND Son*) AND primarytype:(album) AND status:(official)"#
        );
    }

    #[test]
    fn query_keeps_single_char_words_unwildcarded() {
        assert_eq!(
            q("", "Kid A"),
            r#"release:(Kid AND A) AND primarytype:(album) AND status:(official)"#
        );
    }

    #[test]
    fn combined_query_searches_all_words_across_fields() {
        let settings = search_settings();
        assert_eq!(
            build_combined_query("OK Computer Radiohead", &settings),
            r#"(OK AND Computer AND Radiohead*) AND primarytype:(album) AND status:(official)"#
        );
        assert_eq!(
            build_combined_query("  ", &settings),
            r#"primarytype:(album) AND status:(official)"#
        );
    }

    #[test]
    fn combined_query_drops_punctuation_only_tokens() {
        let settings = search_settings();
        assert_eq!(
            build_combined_query("Radiohead — OK Computer", &settings),
            r#"(Radiohead AND OK AND Computer*) AND primarytype:(album) AND status:(official)"#
        );
    }

    #[test]
    fn combined_query_escapes_metacharacters() {
        let settings = search_settings();
        assert_eq!(
            build_combined_query(r#"The "Band" OK"#, &settings),
            r#"(The AND \"Band\" AND OK*) AND primarytype:(album) AND status:(official)"#
        );
    }

    #[test]
    fn query_escapes_metacharacters() {
        assert_eq!(
            q(r#"The "Band""#, "Album"),
            r#"artist:(The AND \"Band\"*) AND release:(Album*) AND primarytype:(album) AND status:(official)"#
        );
    }

    #[test]
    fn query_escapes_backslashes() {
        assert_eq!(
            q(r"AC\DC", "Back in Black"),
            r#"artist:(AC\\DC*) AND release:(Back AND in AND Black*) AND primarytype:(album) AND status:(official)"#
        );
    }

    #[test]
    fn query_drops_empty_parts_but_keeps_filters() {
        assert_eq!(
            q("Portishead", ""),
            r#"artist:(Portishead*) AND primarytype:(album) AND status:(official)"#
        );
        assert_eq!(
            q("  ", "  "),
            r#"primarytype:(album) AND status:(official)"#
        );
    }

    #[test]
    fn query_trims_whitespace() {
        assert_eq!(
            q("  Bjork  ", " Homogenic "),
            r#"artist:(Bjork*) AND release:(Homogenic*) AND primarytype:(album) AND status:(official)"#
        );
    }

    #[test]
    fn query_joins_multiple_types_and_statuses() {
        let mut settings = search_settings();
        settings.primary_types = vec!["album".into(), "ep".into()];
        settings.statuses = vec!["official".into(), "promotion".into()];
        let query = build_release_query("X", "Y", &settings);
        assert!(query.contains("primarytype:(album OR ep)"), "{query}");
        assert!(query.contains("status:(official OR promotion)"), "{query}");
    }

    #[test]
    fn joins_artist_credits_with_joinphrases() {
        let credits = vec![
            ArtistCredit {
                name: "Jay-Z".into(),
                joinphrase: Some(" & ".into()),
                artist: None,
            },
            ArtistCredit {
                name: "Kanye West".into(),
                joinphrase: None,
                artist: None,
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
    fn file_stem_is_track_number_then_title() {
        let release = parse_release(RELEASE_JSON);
        let tracks = release.planned_tracks();
        assert_eq!(tracks[0].file_stem(), "1. First");
        assert_eq!(tracks[1].file_stem(), "2. Second");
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
        assert_eq!(tracks[0].file_stem(), "1-01. One");
        assert_eq!(tracks[1].file_stem(), "2-01. Two");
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
    fn artist_query_uses_prefix_wildcard() {
        assert_eq!(
            field_query("artist", "Radio he").unwrap(),
            "artist:(Radio AND he*)"
        );
    }

    #[test]
    fn collapse_versions_keeps_one_release_per_album() {
        let json = r#"{
          "releases": [
            { "id": "jp-1997", "title": "OK Computer", "score": 100, "country": "JP",
              "date": "1997-05-21", "track-count": 12,
              "artist-credit": [{ "name": "Radiohead" }], "release-group": { "id": "rg-ok" } },
            { "id": "us-1997", "title": "OK Computer", "score": 100, "country": "US",
              "date": "1997-07-01", "track-count": 12,
              "artist-credit": [{ "name": "Radiohead" }], "release-group": { "id": "rg-ok" } },
            { "id": "gb-deluxe", "title": "OK Computer", "score": 100, "country": "GB",
              "date": "2017-06-23", "track-count": 23,
              "artist-credit": [{ "name": "Radiohead" }], "release-group": { "id": "rg-ok" } },
            { "id": "kid-a", "title": "Kid A", "score": 90, "country": "US",
              "date": "2000-10-02", "track-count": 10,
              "artist-credit": [{ "name": "Radiohead" }], "release-group": { "id": "rg-kid" } },
            { "id": "weak", "title": "OK Computah", "score": 30, "country": "US",
              "artist-credit": [{ "name": "Someone" }], "release-group": { "id": "rg-weak" } }
          ]
        }"#;
        let resp: ReleaseSearchResponse = serde_json::from_str(json).unwrap();
        let items = collapse_versions(resp.releases, &search_settings());

        assert_eq!(items.len(), 2, "one entry per release group");
        // US is the first preferred country, so it beats the earlier JP pressing.
        assert_eq!(items[0].id, "us-1997");
        assert_eq!(items[0].country.as_deref(), Some("US"));
        assert_eq!(items[0].track_count, Some(12));
        assert_eq!(items[1].id, "kid-a");
        // Results below min_score are dropped entirely.
        assert!(items.iter().all(|item| item.id != "weak"));
    }

    #[test]
    fn collapse_versions_falls_back_to_earliest_when_no_country_matches() {
        let json = r#"{
          "releases": [
            { "id": "later", "title": "X", "score": 100, "country": "DE",
              "date": "2010-01-01", "artist-credit": [{ "name": "A" }],
              "release-group": { "id": "rg" } },
            { "id": "earlier", "title": "X", "score": 100, "country": "FR",
              "date": "1999-01-01", "artist-credit": [{ "name": "A" }],
              "release-group": { "id": "rg" } }
          ]
        }"#;
        let resp: ReleaseSearchResponse = serde_json::from_str(json).unwrap();
        let items = collapse_versions(resp.releases, &search_settings());
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "earlier");
    }

    #[test]
    fn collapse_versions_keeps_unrelated_releases_without_release_groups() {
        let json = r#"{
          "releases": [
            { "id": "a", "title": "A", "score": 100, "artist-credit": [{ "name": "X" }] },
            { "id": "b", "title": "B", "score": 100, "artist-credit": [{ "name": "Y" }] }
          ]
        }"#;
        let resp: ReleaseSearchResponse = serde_json::from_str(json).unwrap();
        let items = collapse_versions(resp.releases, &search_settings());
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn collapse_versions_respects_max_results() {
        let mut releases = String::from(r#"{ "releases": ["#);
        for index in 0..12 {
            if index > 0 {
                releases.push(',');
            }
            releases.push_str(&format!(
                r#"{{ "id": "id-{index}", "title": "Album {index}", "score": 100,
                     "release-group": {{ "id": "rg-{index}" }} }}"#
            ));
        }
        releases.push_str("] }");

        let resp: ReleaseSearchResponse = serde_json::from_str(&releases).unwrap();
        let settings = search_settings();
        let items = collapse_versions(resp.releases, &settings);
        assert_eq!(items.len(), settings.max_results);
    }

    #[test]
    fn combined_cache_key_is_namespaced() {
        assert_eq!(
            combined_cache_key("  OK   Computer "),
            combined_cache_key("ok computer")
        );
        assert_ne!(
            combined_cache_key("OK Computer"),
            cache_key("OK Computer", "")
        );
    }

    #[test]
    fn cache_key_ignores_case_and_spacing() {
        assert_eq!(
            cache_key("  RadioHead ", "OK   Computer"),
            cache_key("radiohead", "ok computer")
        );
        assert_ne!(
            cache_key("Radiohead", "OK Computer"),
            cache_key("Radiohead", "Kid A")
        );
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

        let query = build_release_query("Radiohead", "OK Computer", &search_settings());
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

        let query = build_release_query("Radiohead", "OK Computer", &search_settings());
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
            "{}release/{}?inc=recordings+artist-credits+labels+media+release-groups+isrcs+genres&fmt=json",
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
