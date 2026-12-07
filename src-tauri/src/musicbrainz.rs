use reqwest::Client;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::sleep;

use crate::config::{NetworkSettings, SearchSettings, Settings, UiSettings};

const MUSICBRAINZ_BASE: &str = "https://musicbrainz.org/ws/2/";
const USER_AGENT: &str = "download-album/0.1.0 ( https://github.com/rayane/download-album )";

/// Recent search responses kept in memory so retyping a query is free.
const CACHE_CAPACITY: usize = 64;

/// Relevance a MusicBrainz artist hit needs before an album lookup treats the
/// typed text as that artist's name. Below it the text is searched as free text.
const ARTIST_MATCH_SCORE: i32 = 90;

/// Secondary release-group types a discography never lists. They are excluded
/// in the query, not only after the response: MusicBrainz scores compilations
/// and live records above the studio albums, so they would otherwise fill the
/// whole result window (Motörhead's first 100 hits were almost all
/// compilations and *Ace of Spades* never appeared).
const NON_ALBUM_SECONDARY_TYPES: &[&str] = &[
    "compilation",
    "live",
    "remix",
    "soundtrack",
    "demo",
    "interview",
    "spokenword",
    "audiobook",
    "mixtape",
    "dj-mix",
];

/// How many multi-language albums one query may inspect in full. Each lookup is
/// one extra request; the cap keeps a discography search responsive.
const MAX_VARIANT_LOOKUPS: usize = 3;

/// An album is split into language editions only when at least this many
/// languages are advertised. A single "Japanese edition" or "German pressing"
/// is a country edition of the same album, not a second version, and splitting
/// on it would duplicate most albums.
const MIN_VARIANT_TAGS: usize = 2;

/// Language words that mark a separate edition of an album. Only words inside a
/// trailing parenthetical/bracket (or in a release's disambiguation comment)
/// count, so an album called "English Settlement" is not split.
const VARIANT_TAGS: &[&str] = &[
    "english",
    "swedish",
    "spanish",
    "french",
    "german",
    "italian",
    "japanese",
    "portuguese",
    "dutch",
    "russian",
    "polish",
    "finnish",
    "norwegian",
    "danish",
    "korean",
    "mandarin",
    "cantonese",
    "latin",
];

fn boxed_error(message: impl Into<String>) -> Box<dyn std::error::Error> {
    Box::new(std::io::Error::other(message.into()))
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
    /// The cached query named only an artist, so it has no single download
    /// target even though the dropdown shows the discography.
    artist_only: bool,
}

/// What a free-text lookup turned into.
enum QueryPlan {
    /// The text is an artist's name: list the discography.
    Discography {
        artist_id: String,
        artist_name: String,
    },
    /// The text is an artist plus album words: search that artist's albums.
    ArtistAlbum { artist_id: String, album: String },
    /// No artist matched; search the whole text.
    FreeText,
}

/// Result of a unified lookup, including whether it was artist-only.
#[derive(Default)]
struct CombinedSearch {
    items: Vec<ReleaseSuggestion>,
    artist_only: bool,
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

    /// Search albums by artist + album name, returning one suggestion per
    /// album (MusicBrainz release group) instead of one per pressing.
    ///
    /// `artist_id` comes from the artist autocomplete: when present the search
    /// is scoped to that exact artist, so tribute acts and same-named artists
    /// cannot leak in.
    pub async fn search_releases(
        &self,
        artist: &str,
        artist_id: Option<&str>,
        album: &str,
    ) -> Result<Vec<ReleaseSuggestion>, Box<dyn std::error::Error>> {
        let scope = match artist_id.filter(|id| mbid_is_safe(id)) {
            Some(id) => format!("arid:{id}"),
            None => field_query("artist", artist).unwrap_or_default(),
        };
        let key = album_cache_key(&scope, album);
        if let Some((items, _)) = self.cache_get(&key) {
            return Ok(items);
        }

        let query = build_album_query(&scope, album, &self.search);
        let mine = self.release_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let check = StaleCheck {
            seq: &self.release_seq,
            mine,
        };

        let Some(groups) = self
            .search_release_groups(&query, self.search.fetch_limit, check)
            .await?
        else {
            // A newer keystroke replaced this query; its own request owns the
            // result, so there is nothing to show here.
            return Ok(Vec::new());
        };
        let Some(entries) = self.expand_groups(groups, check).await? else {
            return Ok(Vec::new());
        };
        let items = rank_groups(
            entries,
            &self.search,
            Some(album).filter(|album| !album.trim().is_empty()),
        );
        self.cache_put(key, &items, false);
        Ok(items)
    }

    /// Search with a single free-text query that may contain the artist, the
    /// album, or both (used by the unified lookup field).
    ///
    /// When the text is (or starts with) an artist name the artist's whole
    /// discography is returned, which is why searching "Insomnium" lists every
    /// Insomnium album rather than whichever pressings happened to rank first.
    pub async fn search_releases_combined(
        &self,
        query: &str,
    ) -> Result<Vec<ReleaseSuggestion>, Box<dyn std::error::Error>> {
        Ok(self.combined_search(query).await?.items)
    }

    /// Best album to download for a typed unified query.
    ///
    /// An artist-only query has no single answer, so it returns a message
    /// asking the user to pick an album instead of downloading an arbitrary one.
    pub async fn choose_combined_target(&self, query: &str) -> Result<ReleaseSuggestion, String> {
        let found = self
            .combined_search(query)
            .await
            .map_err(|e| e.to_string())?;
        if found.artist_only {
            let artist = found
                .items
                .first()
                .map(|item| item.artist.clone())
                .unwrap_or_else(|| query.trim().to_string());
            return Err(format!(
                "\"{artist}\" is an artist, not an album. Pick one of their albums from the list."
            ));
        }
        found
            .items
            .into_iter()
            .next()
            .ok_or_else(|| format!("No album found on MusicBrainz for \"{}\".", query.trim()))
    }

    async fn combined_search(
        &self,
        query: &str,
    ) -> Result<CombinedSearch, Box<dyn std::error::Error>> {
        let query = query.trim();
        if query.is_empty() || !query.chars().any(|c| c.is_alphanumeric()) {
            return Ok(CombinedSearch::default());
        }

        let key = combined_cache_key(query);
        if let Some((items, artist_only)) = self.cache_get(&key) {
            return Ok(CombinedSearch { items, artist_only });
        }

        let mine = self.release_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let check = StaleCheck {
            seq: &self.release_seq,
            mine,
        };

        let Some(plan) = self.plan_query(query, check).await? else {
            return Ok(CombinedSearch::default());
        };

        let (items, artist_only) = match plan {
            QueryPlan::Discography {
                artist_id,
                artist_name,
            } => {
                let lucene = build_discography_query(&artist_id, &self.search);
                let Some(entries) = self
                    .search_entries(&lucene, self.search.discography_limit, check)
                    .await?
                else {
                    return Ok(CombinedSearch::default());
                };
                let items = discography(entries, &self.search, &artist_name);
                if items.is_empty() {
                    // The typed text may be an album title that also happens to
                    // be an artist's name: MusicBrainz has an artist called
                    // Carolus Rex, but that is also Sabaton's album.
                    let lucene = build_free_text_query(query, &self.search);
                    let Some(entries) = self
                        .search_entries(&lucene, self.search.fetch_limit, check)
                        .await?
                    else {
                        return Ok(CombinedSearch::default());
                    };
                    (rank_free_text(entries, &self.search, query), false)
                } else {
                    (items, true)
                }
            }
            QueryPlan::ArtistAlbum { artist_id, album } => {
                let lucene = build_artist_album_query(&artist_id, &album, &self.search);
                let Some(entries) = self
                    .search_entries(&lucene, self.search.fetch_limit, check)
                    .await?
                else {
                    return Ok(CombinedSearch::default());
                };
                let mut items = rank_groups(entries, &self.search, Some(&album));
                if items.is_empty() {
                    // Concepts the release-group index does not split the way
                    // the user typed (subtitles, guest credits, punctuation).
                    let lucene = build_free_text_query(query, &self.search);
                    let Some(entries) = self
                        .search_entries(&lucene, self.search.fetch_limit, check)
                        .await?
                    else {
                        return Ok(CombinedSearch::default());
                    };
                    items = rank_free_text(entries, &self.search, query);
                }
                (items, false)
            }
            QueryPlan::FreeText => {
                let lucene = build_free_text_query(query, &self.search);
                let Some(entries) = self
                    .search_entries(&lucene, self.search.fetch_limit, check)
                    .await?
                else {
                    return Ok(CombinedSearch::default());
                };
                (rank_free_text(entries, &self.search, query), false)
            }
        };

        self.cache_put(key, &items, artist_only);
        Ok(CombinedSearch { items, artist_only })
    }

    /// Decide whether the typed text names an artist. MusicBrainz's artist
    /// search is deliberately fuzzy, so a hit only counts when every word of
    /// the artist name appears in the query; the remaining words are the album.
    async fn plan_query(
        &self,
        query: &str,
        check: StaleCheck<'_>,
    ) -> Result<Option<QueryPlan>, Box<dyn std::error::Error>> {
        let Some(artists) = self.artist_matches(query, 5, check).await? else {
            return Ok(None);
        };

        Ok(Some(plan_from_artists(artists, &words(query))))
    }

    /// Query the artist index without a field prefix: `Insomnium Anno 1696`
    /// should still resolve to Insomnium, which a name-only field query would
    /// miss.
    async fn artist_matches(
        &self,
        query: &str,
        limit: usize,
        check: StaleCheck<'_>,
    ) -> Result<Option<Vec<ArtistSearchItem>>, Box<dyn std::error::Error>> {
        let lucene = free_query(query).unwrap_or_default();
        if lucene.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let url = format!(
            "{}artist?query={}&limit={}&fmt=json",
            MUSICBRAINZ_BASE,
            urlencoding::encode(&lucene),
            limit
        );
        let resp: Option<ArtistSearchResponse> = self.search_json(&url, check).await?;
        Ok(resp.map(|resp| resp.artists))
    }

    async fn search_release_groups(
        &self,
        lucene: &str,
        limit: usize,
        check: StaleCheck<'_>,
    ) -> Result<Option<Vec<ReleaseGroupItem>>, Box<dyn std::error::Error>> {
        let url = format!(
            "{}release-group?query={}&inc=releases&limit={}&fmt=json",
            MUSICBRAINZ_BASE,
            urlencoding::encode(lucene),
            limit.clamp(1, 100)
        );
        let resp: Option<ReleaseGroupSearchResponse> = self.search_json(&url, check).await?;
        Ok(resp.map(|resp| resp.release_groups))
    }

    /// Search release groups and expand language editions in one step.
    async fn search_entries(
        &self,
        lucene: &str,
        limit: usize,
        check: StaleCheck<'_>,
    ) -> Result<Option<Vec<AlbumEntry>>, Box<dyn std::error::Error>> {
        let Some(groups) = self.search_release_groups(lucene, limit, check).await? else {
            return Ok(None);
        };
        self.expand_groups(groups, check).await
    }

    /// Split groups that exist in several languages into one row per edition.
    ///
    /// Most albums need no extra request: the edition title or disambiguation
    /// carried by `inc=releases` is enough to notice variants. Only groups that
    /// advertise at least [`MIN_VARIANT_TAGS`] languages are fetched in full, so
    /// a language edition can point at the pressing the user actually wants
    /// (the original, not a reissue). At most [`MAX_VARIANT_LOOKUPS`] groups are
    /// inspected per query to keep the dropdown responsive.
    async fn expand_groups(
        &self,
        groups: Vec<ReleaseGroupItem>,
        check: StaleCheck<'_>,
    ) -> Result<Option<Vec<AlbumEntry>>, Box<dyn std::error::Error>> {
        let mut entries = Vec::new();
        let mut inspected = 0;
        for group in groups {
            let tags = group_variant_tags(&group);
            if tags.len() >= MIN_VARIANT_TAGS && inspected < MAX_VARIANT_LOOKUPS {
                inspected += 1;
                match self.variant_entries(&group, &tags, check).await? {
                    Some(editions) if !editions.is_empty() => {
                        entries.extend(editions);
                        continue;
                    }
                    Some(_) => {}
                    None => return Ok(None),
                }
            }
            entries.push(AlbumEntry::from_group(group));
        }
        Ok(Some(entries))
    }

    /// Build one row per language edition of one release group.
    async fn variant_entries(
        &self,
        group: &ReleaseGroupItem,
        tags: &[String],
        check: StaleCheck<'_>,
    ) -> Result<Option<Vec<AlbumEntry>>, Box<dyn std::error::Error>> {
        if !mbid_is_safe(&group.id) {
            return Ok(Some(Vec::new()));
        }
        let url = format!(
            "{}release?release-group={}&limit=100&fmt=json",
            MUSICBRAINZ_BASE, group.id
        );
        let Some(resp): Option<ReleaseSearchResponse> = self.search_json(&url, check).await? else {
            return Ok(None);
        };

        Ok(Some(edition_entries(
            group,
            tags,
            &resp.releases,
            &self.search,
        )))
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

    fn cache_get(&self, key: &str) -> Option<(Vec<ReleaseSuggestion>, bool)> {
        let ttl = self.search.cache_ttl();
        if ttl.is_zero() {
            return None;
        }
        let mut cache = self.cache.lock().ok()?;
        match cache.get(key) {
            Some(entry) if entry.stored.elapsed() < ttl => {
                Some((entry.items.clone(), entry.artist_only))
            }
            Some(_) => {
                cache.remove(key);
                None
            }
            None => None,
        }
    }

    fn cache_put(&self, key: String, items: &[ReleaseSuggestion], artist_only: bool) {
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
                artist_only,
            },
        );
    }

    /// Pick the pressing of an album (release group) to download.
    ///
    /// A release group can contain dozens of pressings; the configured country
    /// preference, the earliest date and the smallest tracklist decide which
    /// edition is the "main" one.
    pub async fn resolve_release(
        &self,
        release_group: &str,
    ) -> Result<String, Box<dyn std::error::Error>> {
        if !mbid_is_safe(release_group) {
            return Err(boxed_error(format!(
                "not a MusicBrainz release-group id: {release_group}"
            )));
        }
        let url = format!(
            "{}release?release-group={}&limit=100&fmt=json",
            MUSICBRAINZ_BASE, release_group
        );
        let resp: ReleaseSearchResponse = self.get_json(&url).await?;
        pick_pressing(resp.releases, &self.search)
            .map(|release| release.id)
            .ok_or_else(|| boxed_error("no downloadable release found for that album"))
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

/// Build the album query used by the split artist + album fields.
///
/// `scope` is either `arid:<artist id>` (the artist came from autocomplete) or
/// already-built `artist:(...)` terms. Using the release-group index instead of
/// the release index is what keeps one album from filling the whole result
/// list with its pressings.
pub fn build_album_query(scope: &str, album: &str, search: &SearchSettings) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !scope.trim().is_empty() {
        parts.push(scope.trim().to_string());
    }
    if let Some(terms) = field_query("releasegroup", album) {
        parts.push(terms);
    }
    parts.extend(filter_terms(search));
    parts.join(" AND ")
}

/// Albums by one artist whose title matches the typed album words.
pub fn build_artist_album_query(artist_id: &str, album: &str, search: &SearchSettings) -> String {
    let mut parts = vec![format!("arid:{}", artist_id.trim())];
    if let Some(terms) = field_query("releasegroup", album) {
        parts.push(terms);
    }
    parts.extend(filter_terms(search));
    parts.join(" AND ")
}

/// Every album by one artist, used when the query is just a band name.
pub fn build_discography_query(artist_id: &str, search: &SearchSettings) -> String {
    let mut parts = vec![format!("arid:{}", artist_id.trim())];
    parts.extend(filter_terms(search));
    parts.push(format!(
        "NOT secondarytype:({})",
        NON_ALBUM_SECONDARY_TYPES.join(" OR ")
    ));
    parts.join(" AND ")
}

/// Free-text query over the release-group index for typed text that is not an
/// artist name, or that names an artist plus an album MusicBrainz does not
/// index under that artist.
pub fn build_free_text_query(query: &str, search: &SearchSettings) -> String {
    let mut parts: Vec<String> = free_query(query).into_iter().collect();
    parts.extend(filter_terms(search));
    parts.join(" AND ")
}

/// The configured type/status filters, as Lucene terms.
fn filter_terms(search: &SearchSettings) -> Vec<String> {
    let mut parts = Vec::new();
    if let Some(filter) = list_term("primarytype", &search.primary_types) {
        parts.push(filter);
    }
    if let Some(filter) = list_term("status", &search.statuses) {
        parts.push(filter);
    }
    parts
}

/// `["album"]` → `primarytype:(album)`; `["album", "ep"]` → `primarytype:(album OR ep)`.
fn list_term(field: &str, values: &[String]) -> Option<String> {
    if values.is_empty() {
        return None;
    }
    let terms: Vec<String> = values.iter().map(|value| escape_lucene(value)).collect();
    Some(format!("{field}:({})", terms.join(" OR ")))
}

/// One dropdown row: an album, or one language edition of an album.
struct AlbumEntry {
    score: i32,
    artist: String,
    /// Release-group MBID: the album's identity. Edition rows keep the same
    /// group id and add the pressing they represent.
    group_id: String,
    title: String,
    date: Option<String>,
    primary_type: Option<String>,
    secondary_types: Vec<String>,
    variant: Option<String>,
    release_id: Option<String>,
}

impl AlbumEntry {
    fn from_group_parts(group: &ReleaseGroupItem) -> Self {
        Self {
            score: group.score.unwrap_or(100),
            artist: join_credits(&group.artist_credit),
            group_id: group.id.clone(),
            title: group.title.clone(),
            date: group.first_release_date.clone(),
            primary_type: group.primary_type.clone(),
            secondary_types: group.secondary_types.clone(),
            variant: None,
            release_id: None,
        }
    }

    fn from_group(group: ReleaseGroupItem) -> Self {
        Self::from_group_parts(&group)
    }

    /// Two rows are the same album only when title *and* edition match, so
    /// "Carolus Rex (Swedish)" and "(English)" both survive while the duplicate
    /// *Paranoid* groups still collapse.
    fn dedupe_key(&self, with_artist: bool) -> String {
        let variant = self.variant.as_deref().unwrap_or("");
        if with_artist {
            format!("{}|{}|{}", fold(&self.artist), fold(&self.title), variant)
        } else {
            format!("{}|{}", fold(&self.title), variant)
        }
    }

    fn suggestion(self) -> ReleaseSuggestion {
        ReleaseSuggestion {
            score: self.score,
            artist: self.artist,
            id: self.group_id,
            title: self.title,
            date: self.date,
            primary_type: self.primary_type,
            secondary_types: self.secondary_types,
            variant: self.variant,
            release_id: self.release_id,
        }
    }
}

/// Pick one pressing per language edition. Kept pure so the live probes can
/// exercise the same decision the app makes.
fn edition_entries(
    group: &ReleaseGroupItem,
    tags: &[String],
    releases: &[ReleaseSearchItem],
    search: &SearchSettings,
) -> Vec<AlbumEntry> {
    let mut editions = Vec::new();
    for tag in tags {
        let matching: Vec<ReleaseSearchItem> = releases
            .iter()
            .filter(|release| release_variant(release).as_deref() == Some(tag.as_str()))
            .cloned()
            .collect();
        if let Some(best) = pick_edition(matching, search) {
            let mut entry = AlbumEntry::from_group_parts(group);
            entry.variant = Some(tag.clone());
            entry.release_id = Some(best.id);
            if best.date.is_some() {
                entry.date = best.date;
            }
            editions.push(entry);
        }
    }

    editions
}

/// Build the dropdown list for an artist-only query.
///
/// Compilations, live records and remixes are skipped: a band page for "the
/// albums" should not be 60 greatest-hits collections. The rest is sorted
/// chronologically and deduplicated by title + edition, because MusicBrainz
/// sometimes keeps two release groups for the same record.
fn discography(
    entries: Vec<AlbumEntry>,
    search: &SearchSettings,
    artist_name: &str,
) -> Vec<ReleaseSuggestion> {
    let mut entries: Vec<AlbumEntry> = entries
        .into_iter()
        .filter(|entry| entry.secondary_types.is_empty())
        .filter(|entry| !entry.title.trim().is_empty())
        .collect();
    entries.sort_by(|a, b| {
        date_key(&a.date)
            .cmp(&date_key(&b.date))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            .then_with(|| a.variant.cmp(&b.variant))
    });

    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for entry in entries {
        if !seen.insert(entry.dedupe_key(false)) {
            continue;
        }
        let mut item = entry.suggestion();
        if item.artist.trim().is_empty() {
            item.artist = artist_name.to_string();
        }
        items.push(item);
        if items.len() >= search.discography_limit {
            break;
        }
    }
    items
}

/// Rank albums returned by a title search.
///
/// `exact_title` is the album part of an artist-scoped query: an exact title
/// match (ignoring case and punctuation) always beats a fuzzy one. Repeats of
/// the same artist + title + edition are collapsed, keeping the earliest.
fn rank_groups(
    entries: Vec<AlbumEntry>,
    search: &SearchSettings,
    exact_title: Option<&str>,
) -> Vec<ReleaseSuggestion> {
    rank_entries(entries, search, exact_title, None)
}

/// Rank a whole-text search.
///
/// MusicBrainz can score a tribute album above the real record, so an entry
/// whose artist is named in the typed text wins first: "AC/DC Back in Black"
/// lists AC/DC's *Back in Black* above *Backed in Black: AC/DC Tribute*.
fn rank_free_text(
    entries: Vec<AlbumEntry>,
    search: &SearchSettings,
    query: &str,
) -> Vec<ReleaseSuggestion> {
    rank_entries(entries, search, None, Some(&words(query)))
}

/// True when every word of `artist` occurs in the typed query.
fn artist_named_in(artist: &str, query_words: &[String]) -> bool {
    let artist_words = strip_article(&words(artist));
    !artist_words.is_empty()
        && artist_words.iter().all(|word| {
            query_words
                .iter()
                .any(|candidate| fold(candidate) == fold(word))
        })
}

fn rank_entries(
    entries: Vec<AlbumEntry>,
    search: &SearchSettings,
    exact_title: Option<&str>,
    artist_hint: Option<&[String]>,
) -> Vec<ReleaseSuggestion> {
    struct Ranked {
        artist_hit: bool,
        exact: bool,
        score: i32,
        date: String,
        title: String,
        variant: Option<String>,
        entry: AlbumEntry,
    }

    let wanted = exact_title.map(fold);
    let mut ranked: Vec<Ranked> = entries
        .into_iter()
        .filter(|entry| exact_title.is_some() || entry.score >= search.min_score)
        .map(|entry| Ranked {
            artist_hit: artist_hint
                .is_some_and(|query_words| artist_named_in(&entry.artist, query_words)),
            exact: wanted
                .as_ref()
                .is_some_and(|wanted| fold(&entry.title) == *wanted),
            score: entry.score,
            date: date_key(&entry.date),
            title: fold(&entry.title),
            variant: entry.variant.clone(),
            entry,
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.artist_hit
            .cmp(&a.artist_hit)
            .then_with(|| b.exact.cmp(&a.exact))
            .then_with(|| b.score.cmp(&a.score))
            .then_with(|| a.date.cmp(&b.date))
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.variant.cmp(&b.variant))
    });

    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for ranked in ranked {
        if !seen.insert(ranked.entry.dedupe_key(true)) {
            continue;
        }
        items.push(ranked.entry.suggestion());
        if items.len() >= search.max_results {
            break;
        }
    }
    items
}

/// Edition language of one pressing: a "X version" disambiguation comment wins,
/// then a trailing parenthetical that is the language itself.
fn release_variant(release: &ReleaseSearchItem) -> Option<String> {
    release
        .disambiguation
        .as_deref()
        .and_then(language_version)
        .or_else(|| variant_word_in_title(&release.title))
}

/// Languages advertised by a group's embedded pressings.
fn group_variant_tags(group: &ReleaseGroupItem) -> Vec<String> {
    let mut tags: Vec<String> = variant_word_in_title(&group.title).into_iter().collect();
    tags.extend(group.releases.iter().filter_map(|release| {
        release
            .disambiguation
            .as_deref()
            .and_then(language_version)
            .or_else(|| variant_word_in_title(&release.title))
    }));
    tags.sort();
    tags.dedup();
    tags
}

/// A language named before "version" ("English version, bonus version").
///
/// Country editions are deliberately not language variants: "Japanese edition"
/// or "German pressing" is another pressing of the same-language album, and
/// splitting those would duplicate most albums in a discography.
fn language_version(text: &str) -> Option<String> {
    let tokens = words(text);
    tokens.windows(2).find_map(|pair| {
        if pair[1].eq_ignore_ascii_case("version") {
            language_tag(&pair[0])
        } else {
            None
        }
    })
}

/// The display form of a language word, if it is one.
fn language_tag(word: &str) -> Option<String> {
    let lowered = word.to_lowercase();
    VARIANT_TAGS
        .contains(&lowered.as_str())
        .then(|| capitalize(&lowered))
}

/// Find a language word inside a trailing parenthetical or bracket
/// ("Carolus Rex (English)"). An album titled "English Settlement" is not a
/// variant because the language word is not in brackets, and "(Japanese
/// Edition)" is a country edition, not a translated album.
fn variant_word_in_title(title: &str) -> Option<String> {
    let mut trimmed = title.trim_end();
    for _ in 0..2 {
        let close = trimmed.chars().last()?;
        let open = match close {
            ')' => '(',
            ']' => '[',
            _ => return None,
        };
        let start = trimmed.rfind(open)?;
        let inside = &trimmed[start + 1..trimmed.len() - 1];
        let tokens = words(inside);
        if tokens.len() == 1 {
            if let Some(tag) = language_tag(&tokens[0]) {
                return Some(tag);
            }
        }
        trimmed = trimmed[..start].trim_end();
    }
    None
}

fn capitalize(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Pick the pressing of one album to download.
fn pick_pressing(
    items: Vec<ReleaseSearchItem>,
    search: &SearchSettings,
) -> Option<ReleaseSearchItem> {
    let (wanted, other): (Vec<_>, Vec<_>) = items
        .into_iter()
        .partition(|item| status_matches(item, search));
    let mut candidates = if wanted.is_empty() { other } else { wanted };
    candidates.sort_by_key(|item| version_rank(item, search));
    candidates.into_iter().next()
}

/// Pick the pressing that best represents one language edition.
///
/// The earliest release wins here (the original edition), with the usual
/// country preference only as a tie-break: a 2012 Swedish version should not be
/// replaced by a 2022 anniversary reissue.
fn pick_edition(
    items: Vec<ReleaseSearchItem>,
    search: &SearchSettings,
) -> Option<ReleaseSearchItem> {
    let (wanted, other): (Vec<_>, Vec<_>) = items
        .into_iter()
        .partition(|item| status_matches(item, search));
    let mut candidates = if wanted.is_empty() { other } else { wanted };
    candidates.sort_by_key(|item| {
        (
            date_key(&item.date),
            country_rank(item, search),
            item.track_count.unwrap_or(u32::MAX),
        )
    });
    candidates.into_iter().next()
}

fn status_matches(item: &ReleaseSearchItem, search: &SearchSettings) -> bool {
    match item.status.as_deref() {
        Some(status) if !search.statuses.is_empty() => search
            .statuses
            .iter()
            .any(|wanted| wanted.eq_ignore_ascii_case(status)),
        _ => true,
    }
}

/// Ordering key for choosing between pressings of one album: preferred country
/// first, then the earliest release, then the smallest tracklist (the standard
/// edition rather than a deluxe reissue).
fn version_rank(item: &ReleaseSearchItem, search: &SearchSettings) -> (usize, String, u32) {
    (
        country_rank(item, search),
        date_key(&item.date),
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

/// Cache key for an album search: the artist scope plus the album text.
fn album_cache_key(scope: &str, album: &str) -> String {
    format!("album|{}|{}", normalize(scope), normalize(album))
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

/// MusicBrainz IDs are UUIDs; anything else must never be interpolated into a
/// Lucene query.
fn mbid_is_safe(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
}

fn date_key(date: &Option<String>) -> String {
    date.as_deref()
        .filter(|date| !date.trim().is_empty())
        .unwrap_or("9999")
        .to_string()
}

/// Lowercase, punctuation-free form used to compare titles and artist names.
///
/// Accents are folded to their base letter so an unaccented query still names
/// the artist: "Motorhead" matches "Motörhead" and "Sigur Ros" matches "Sigur
/// Rós".
fn fold(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut pending_space = false;
    for ch in value.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            push_unaccented(&mut out, ch);
            pending_space = false;
        } else {
            pending_space = true;
        }
    }
    out
}

/// Append a lowercase character, replacing accented Latin letters with the
/// base spelling MusicBrainz users type on a plain keyboard.
fn push_unaccented(out: &mut String, ch: char) {
    match ch {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => out.push('a'),
        'æ' => out.push_str("ae"),
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => out.push('c'),
        'ď' | 'đ' | 'ð' => out.push('d'),
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => out.push('e'),
        'ğ' | 'ĝ' | 'ġ' | 'ģ' => out.push('g'),
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => out.push('i'),
        'ĳ' => out.push_str("ij"),
        'ĺ' | 'ļ' | 'ľ' | 'ł' => out.push('l'),
        'ñ' | 'ń' | 'ņ' | 'ň' => out.push('n'),
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => out.push('o'),
        'œ' => out.push_str("oe"),
        'ŕ' | 'ŗ' | 'ř' => out.push('r'),
        'ß' => out.push_str("ss"),
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => out.push('s'),
        'ţ' | 'ť' | 'ŧ' | 'ț' => out.push('t'),
        'þ' => out.push_str("th"),
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => out.push('u'),
        'ý' | 'ÿ' | 'ŷ' => out.push('y'),
        'ź' | 'ż' | 'ž' => out.push('z'),
        other => out.push(other),
    }
}

/// A query without its artist's words: the album part of "Insomnium Anno 1696".
///
/// `None` means the artist name is not fully contained in the query, so the hit
/// is a coincidence (a tribute act, a member's side project) rather than the
/// artist the user typed.
fn subtract_words(typed: &[String], artist: &str) -> Option<Vec<String>> {
    let artist_words = strip_article(&words(artist));
    if artist_words.is_empty() {
        return None;
    }
    let mut remaining = typed.to_vec();
    for word in artist_words {
        let position = remaining
            .iter()
            .position(|candidate| fold(candidate) == fold(&word))?;
        remaining.remove(position);
    }
    Some(strip_article(&remaining))
}

/// True when the typed words begin with the artist's name.
///
/// MusicBrainz scores fuzzy artist matches generously: for "AC/DC Back in
/// Black" the artist results are led by a band literally called "Back in
/// Black". Treating that as the artist would look for an AC/DC album by the
/// wrong band, so an artist only scopes a query when its name comes first.
fn starts_with_artist(typed: &[String], artist: &str) -> bool {
    let raw = words(artist);
    let stripped = strip_article(&raw);
    let is_prefix = |name: &[String]| {
        !name.is_empty()
            && name.len() <= typed.len()
            && name
                .iter()
                .zip(typed)
                .all(|(word, candidate)| fold(word) == fold(candidate))
    };
    is_prefix(&raw) || is_prefix(&stripped)
}

/// Decide what the artist candidates mean for the typed text.
///
/// An artist-only query is order-insensitive (every word already matched), but
/// an artist plus album query must actually start with the artist, so a band
/// called "Back in Black" cannot hijack "AC/DC Back in Black".
fn plan_from_artists(artists: Vec<ArtistSearchItem>, typed: &[String]) -> QueryPlan {
    for artist in artists {
        if artist.score.unwrap_or(0) < ARTIST_MATCH_SCORE {
            continue;
        }
        let Some(rest) = subtract_words(typed, &artist.name) else {
            continue;
        };
        if rest.is_empty() {
            return QueryPlan::Discography {
                artist_id: artist.id,
                artist_name: artist.name,
            };
        }
        if starts_with_artist(typed, &artist.name) {
            return QueryPlan::ArtistAlbum {
                artist_id: artist.id,
                album: rest.join(" "),
            };
        }
    }
    QueryPlan::FreeText
}

/// Drop a leading "the"/"a"/"an" so "Beatles" still matches "The Beatles".
fn strip_article(words: &[String]) -> Vec<String> {
    match words.first().map(|word| word.to_ascii_lowercase()) {
        Some(article) if matches!(article.as_str(), "the" | "a" | "an") => words[1..].to_vec(),
        _ => words.to_vec(),
    }
}

/// Split what the user typed into words MusicBrainz can match.
///
/// Punctuation separates words instead of being escaped into a literal: the
/// band is stored as `Huun‐Huur‐Tu` (Unicode hyphen), so keeping the hyphen
/// would produce a query that can never match. Apostrophes stay inside a word
/// because MusicBrainz keeps them ("The Orphan's Lament").
fn words(value: &str) -> Vec<String> {
    value
        .split(|ch: char| !ch.is_alphanumeric() && !is_apostrophe(ch))
        .map(|word| {
            word.trim_matches(is_apostrophe)
                .replace(['\u{2019}', '\u{02BC}'], "'")
        })
        .filter(|word| word.chars().any(|ch| ch.is_alphanumeric()))
        .collect()
}

fn is_apostrophe(ch: char) -> bool {
    matches!(ch, '\'' | '\u{2019}' | '\u{02BC}')
}

/// Turn `field = "Pyramid Son"` into `releasegroup:(Pyramid AND Son*)`.
///
/// Words of a single character are left unwildcarded: `A*` would match almost
/// the whole catalogue and MusicBrainz answers those with a 503.
fn field_query(field: &str, value: &str) -> Option<String> {
    terms_query(value).map(|terms| format!("{field}:{terms}"))
}

/// `(Pyramid AND Son*)` — the same term rules as `field_query`, without a field
/// prefix, for queries that may span the artist and album names.
fn free_query(value: &str) -> Option<String> {
    terms_query(value)
}

fn terms_query(value: &str) -> Option<String> {
    let tokens = words(value);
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
    #[serde(default)]
    releases: Vec<ReleaseSearchItem>,
}

#[derive(Deserialize, Clone)]
struct ReleaseSearchItem {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    disambiguation: Option<String>,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    country: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default, rename = "track-count")]
    track_count: Option<u32>,
}

#[derive(Deserialize)]
struct ReleaseGroupSearchResponse {
    #[serde(default, rename = "release-groups")]
    release_groups: Vec<ReleaseGroupItem>,
}

/// One album in a search result: the release group, not a pressing.
#[derive(Deserialize)]
struct ReleaseGroupItem {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    score: Option<i32>,
    #[serde(default, rename = "artist-credit")]
    artist_credit: Vec<ArtistCredit>,
    #[serde(default, rename = "first-release-date")]
    first_release_date: Option<String>,
    #[serde(default, rename = "primary-type")]
    primary_type: Option<String>,
    #[serde(default, rename = "secondary-types")]
    secondary_types: Vec<String>,
    /// Pressings included with `inc=releases`; their titles reveal language
    /// editions ("Carolus Rex (English)") that need their own row.
    #[serde(default)]
    releases: Vec<ReleaseStub>,
}

/// The parts of an embedded release that identify an edition.
#[derive(Deserialize, Clone, Default)]
struct ReleaseStub {
    #[serde(default)]
    title: String,
    #[serde(default)]
    disambiguation: Option<String>,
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
    #[serde(default)]
    artists: Vec<ArtistSearchItem>,
}

#[derive(Deserialize)]
struct ArtistSearchItem {
    id: String,
    name: String,
    #[serde(default, rename = "sort-name")]
    sort_name: Option<String>,
    #[serde(default)]
    score: Option<i32>,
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
    /// Release-group MBID: the album's identity. The pressing to download is
    /// resolved when the user actually picks it.
    pub id: String,
    pub title: String,
    pub artist: String,
    pub date: Option<String>,
    pub score: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_type: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub secondary_types: Vec<String>,
    /// Language/edition tag when the album exists in several versions, e.g.
    /// "English" and "Swedish" for Sabaton's *Carolus Rex*.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    /// Pressing to download when this row is one edition; absent means the
    /// pressing is resolved when the user downloads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_id: Option<String>,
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

    fn settings() -> SearchSettings {
        crate::config::Settings::embedded()
            .expect("embedded config parses")
            .search
    }

    fn album_q(artist: &str, album: &str) -> String {
        let scope = field_query("artist", artist).unwrap_or_default();
        build_album_query(&scope, album, &settings())
    }

    #[test]
    fn album_query_uses_release_groups_and_wildcards_only_the_last_word() {
        assert_eq!(
            album_q("Radiohead", "Pyramid Son"),
            r#"artist:(Radiohead*) AND releasegroup:(Pyramid AND Son*) AND primarytype:(album) AND status:(official)"#
        );
    }

    #[test]
    fn album_query_keeps_single_char_words_unwildcarded() {
        assert_eq!(
            album_q("", "Kid A"),
            r#"releasegroup:(Kid AND A) AND primarytype:(album) AND status:(official)"#
        );
    }

    #[test]
    fn album_query_is_scoped_to_an_artist_id() {
        let id = "5182c1d9-c7d2-4dad-afa0-ccfeada921a8";
        assert_eq!(
            build_album_query(&format!("arid:{id}"), "", &settings()),
            format!("arid:{id} AND primarytype:(album) AND status:(official)")
        );
    }

    #[test]
    fn artist_album_and_discography_queries_use_arid() {
        let id = "c1f8e226-75ea-4fe6-83ce-59c122bcbca4";
        assert_eq!(
            build_artist_album_query(id, "Anno 1696", &settings()),
            format!(
                "arid:{id} AND releasegroup:(Anno AND 1696*) AND primarytype:(album) AND status:(official)"
            )
        );
        assert_eq!(
            build_discography_query(id, &settings()),
            format!(
                "arid:{id} AND primarytype:(album) AND status:(official) AND NOT secondarytype:({})",
                NON_ALBUM_SECONDARY_TYPES.join(" OR ")
            )
        );
    }

    #[test]
    fn hyphenated_and_slashed_names_become_separate_words() {
        assert_eq!(
            build_free_text_query("Huun-Huur-Tu", &settings()),
            r#"(Huun AND Huur AND Tu*) AND primarytype:(album) AND status:(official)"#
        );
        // MusicBrainz stores the band with a Unicode hyphen (U+2010).
        assert_eq!(
            build_free_text_query("Huun‐Huur‐Tu", &settings()),
            r#"(Huun AND Huur AND Tu*) AND primarytype:(album) AND status:(official)"#
        );
        assert_eq!(
            build_free_text_query("AC/DC Back in Black", &settings()),
            r#"(AC AND DC AND Back AND in AND Black*) AND primarytype:(album) AND status:(official)"#
        );
    }

    #[test]
    fn apostrophes_stay_inside_words() {
        assert_eq!(
            build_free_text_query("The Orphan's Lament", &settings()),
            r#"(The AND Orphan's AND Lament*) AND primarytype:(album) AND status:(official)"#
        );
        // A curly apostrophe is the same word for MusicBrainz.
        assert_eq!(
            free_query("The Orphan’s Lament").unwrap(),
            "(The AND Orphan's AND Lament*)"
        );
    }

    #[test]
    fn free_text_query_drops_punctuation_only_tokens() {
        assert_eq!(
            build_free_text_query("Radiohead — OK Computer", &settings()),
            r#"(Radiohead AND OK AND Computer*) AND primarytype:(album) AND status:(official)"#
        );
        assert_eq!(free_query("  —  "), None);
    }

    #[test]
    fn queries_drop_quotes_and_backslashes_instead_of_escaping_them() {
        assert_eq!(
            free_query(r#"The "Band" OK"#).unwrap(),
            "(The AND Band AND OK*)"
        );
        assert_eq!(free_query(r"AC\DC").unwrap(), "(AC AND DC*)");
        // Lucene metacharacters can no longer reach MusicBrainz at all.
        assert_eq!(
            free_query("x) OR artist:(y").unwrap(),
            "(x AND OR AND artist AND y)"
        );
    }

    #[test]
    fn query_joins_multiple_types_and_statuses() {
        let mut settings = settings();
        settings.primary_types = vec!["album".into(), "ep".into()];
        settings.statuses = vec!["official".into(), "promotion".into()];
        let query = build_free_text_query("X", &settings);
        assert!(query.contains("primarytype:(album OR ep)"), "{query}");
        assert!(query.contains("status:(official OR promotion)"), "{query}");
    }

    #[test]
    fn artist_name_is_split_from_the_album_words() {
        assert_eq!(
            subtract_words(&words("Insomnium Anno 1696"), "Insomnium").unwrap(),
            words("Anno 1696")
        );
        assert_eq!(
            subtract_words(&words("Black Sabbath Paranoid"), "Black Sabbath").unwrap(),
            words("Paranoid")
        );
        // A leading article is optional on either side.
        assert_eq!(
            subtract_words(&words("Beatles Abbey Road"), "The Beatles").unwrap(),
            words("Abbey Road")
        );
        assert_eq!(
            subtract_words(&words("The Beatles Abbey Road"), "The Beatles").unwrap(),
            words("Abbey Road")
        );
    }

    #[test]
    fn artist_name_must_be_contained_in_the_query() {
        assert!(subtract_words(&words("Paranoid"), "Black Sabbath").is_none());
        assert!(subtract_words(&words("chthonic"), "ChthoniC")
            .unwrap()
            .is_empty());
        // A tribute act's longer name is not a match for the band.
        assert!(subtract_words(&words("Black Sabbath Riot"), "Black Sabbath Riot").is_some());
        assert!(subtract_words(&words("Black Sabbath"), "Black Sabbath Riot").is_none());
    }

    #[test]
    fn an_artist_only_scopes_a_query_when_its_name_comes_first() {
        assert!(starts_with_artist(
            &words("Insomnium Anno 1696"),
            "Insomnium"
        ));
        assert!(starts_with_artist(&words("AC/DC Back in Black"), "AC/DC"));
        // "Back in Black" is a band, but here it is the album title.
        assert!(!starts_with_artist(
            &words("AC/DC Back in Black"),
            "Back in Black"
        ));
        // A leading article is optional on either side.
        assert!(starts_with_artist(
            &words("Beatles Abbey Road"),
            "The Beatles"
        ));
        assert!(starts_with_artist(
            &words("The Beatles Abbey Road"),
            "The Beatles"
        ));
    }

    #[test]
    fn an_album_title_that_is_also_a_band_name_does_not_hijack_the_artist() {
        let artists: ArtistSearchResponse = serde_json::from_str(
            r#"{"artists": [
                {"id": "back-in-black", "name": "Back in Black", "score": 100}
            ]}"#,
        )
        .unwrap();
        assert!(matches!(
            plan_from_artists(artists.artists, &words("AC/DC Back in Black")),
            QueryPlan::FreeText
        ));

        let artists: ArtistSearchResponse = serde_json::from_str(
            r#"{"artists": [
                {"id": "insomnium", "name": "Insomnium", "score": 100}
            ]}"#,
        )
        .unwrap();
        match plan_from_artists(artists.artists, &words("Insomnium Anno 1696")) {
            QueryPlan::ArtistAlbum { artist_id, album } => {
                assert_eq!(artist_id, "insomnium");
                assert_eq!(album, "Anno 1696");
            }
            _ => panic!("expected an artist + album plan"),
        }
    }

    #[test]
    fn accents_do_not_hide_an_artist_name() {
        assert_eq!(fold("Motörhead"), "motorhead");
        assert_eq!(fold("Sigur Rós"), "sigur ros");
        assert_eq!(
            subtract_words(&words("Motorhead Ace of Spades"), "Motörhead").unwrap(),
            words("Ace of Spades")
        );

        let artists: ArtistSearchResponse = serde_json::from_str(
            r#"{"artists": [
                {"id": "motorhead", "name": "Motörhead", "score": 100}
            ]}"#,
        )
        .unwrap();
        match plan_from_artists(artists.artists, &words("Motorhead Ace of Spades")) {
            QueryPlan::ArtistAlbum { artist_id, album } => {
                assert_eq!(artist_id, "motorhead");
                assert_eq!(album, "Ace of Spades");
            }
            _ => panic!("expected an artist + album plan"),
        }
    }

    #[test]
    fn free_text_ranking_prefers_the_artist_named_in_the_query() {
        let resp: ReleaseGroupSearchResponse = serde_json::from_str(
            r#"{
              "release-groups": [
                { "id": "tribute", "title": "Backed in Black: AC/DC Tribute", "score": 100,
                  "primary-type": "Album", "artist-credit": [{ "name": "Various Artists" }] },
                { "id": "real", "title": "Back in Black", "score": 97,
                  "primary-type": "Album", "artist-credit": [{ "name": "AC/DC" }] },
                { "id": "orchestral", "title": "Orchestral Music Tribute to AC/DC", "score": 89,
                  "primary-type": "Album",
                  "artist-credit": [{ "name": "The Back In Black Orchestral Ensemble" }] }
              ]
            }"#,
        )
        .unwrap();
        let entries = resp
            .release_groups
            .into_iter()
            .map(AlbumEntry::from_group)
            .collect();
        let items = rank_free_text(entries, &settings(), "AC/DC Back in Black");
        assert_eq!(items[0].id, "real", "the real record outranks the tribute");
    }

    const GROUPS_JSON: &str = r#"{
      "release-groups": [
        { "id": "rg-live", "title": "Live at X", "score": 100, "first-release-date": "2018",
          "primary-type": "Album", "secondary-types": ["Live"],
          "artist-credit": [{ "name": "Insomnium" }] },
        { "id": "rg-anno", "title": "Anno 1696", "score": 100, "first-release-date": "2023-02-24",
          "primary-type": "Album", "artist-credit": [{ "name": "Insomnium" }] },
        { "id": "rg-halls-old", "title": "In the Halls of Awaiting", "score": 100,
          "first-release-date": "2002-03", "primary-type": "Album",
          "artist-credit": [{ "name": "Insomnium" }] },
        { "id": "rg-halls-new", "title": "In the Halls of Awaiting", "score": 100,
          "first-release-date": "2002-06", "primary-type": "Album",
          "artist-credit": [{ "name": "Insomnium" }] },
        { "id": "rg-grass", "title": "Where the Grass Grows", "score": 100,
          "first-release-date": "1999", "primary-type": "Album",
          "artist-credit": [{ "name": "Insomnium" }] },
        { "id": "rg-comp", "title": "Greatest Hits", "score": 100, "first-release-date": "1990",
          "primary-type": "Album", "secondary-types": ["Compilation"],
          "artist-credit": [{ "name": "Insomnium" }] },
        { "id": "rg-undated", "title": "Mystery", "score": 100, "primary-type": "Album",
          "artist-credit": [{ "name": "Insomnium" }] }
      ]
    }"#;

    #[test]
    fn discography_drops_secondary_types_sorts_and_dedupes() {
        let resp: ReleaseGroupSearchResponse = serde_json::from_str(GROUPS_JSON).unwrap();
        let entries = resp
            .release_groups
            .into_iter()
            .map(AlbumEntry::from_group)
            .collect();
        let items = discography(entries, &settings(), "Insomnium");

        let titles: Vec<&str> = items.iter().map(|item| item.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Where the Grass Grows",
                "In the Halls of Awaiting",
                "Anno 1696",
                "Mystery"
            ],
            "chronological, one entry per album, no live/compilation"
        );
        // The earliest of two release groups with the same title wins.
        assert_eq!(items[1].id, "rg-halls-old");
        // Unknown dates sort last.
        assert_eq!(items.last().unwrap().id, "rg-undated");
    }

    const RANK_JSON: &str = r#"{
      "release-groups": [
        { "id": "rg-split", "title": "Paranoid / Technical Ecstasy", "score": 100,
          "first-release-date": "1998", "artist-credit": [{ "name": "Black Sabbath" }] },
        { "id": "rg-live", "title": "Paranoid in New Jersey", "score": 100,
          "first-release-date": "2001", "artist-credit": [{ "name": "Black Sabbath" }] },
        { "id": "rg-paranoid", "title": "Paranoid", "score": 80,
          "first-release-date": "1970-09-18", "artist-credit": [{ "name": "Black Sabbath" }] },
        { "id": "rg-weak", "title": "Paranoid", "score": 30,
          "first-release-date": "1990", "artist-credit": [{ "name": "Someone Else" }] }
      ]
    }"#;

    #[test]
    fn rank_groups_puts_the_exact_album_title_first() {
        let resp: ReleaseGroupSearchResponse = serde_json::from_str(RANK_JSON).unwrap();
        let entries = resp
            .release_groups
            .into_iter()
            .map(AlbumEntry::from_group)
            .collect();
        let items = rank_groups(entries, &settings(), Some("Paranoid"));
        assert_eq!(items[0].id, "rg-paranoid");
        assert_eq!(items.len(), 4, "exact title bypasses the score floor");
    }

    #[test]
    fn rank_groups_drops_low_confidence_free_text_hits() {
        let resp: ReleaseGroupSearchResponse = serde_json::from_str(RANK_JSON).unwrap();
        let entries = resp
            .release_groups
            .into_iter()
            .map(AlbumEntry::from_group)
            .collect();
        let items = rank_groups(entries, &settings(), None);
        assert!(items.iter().all(|item| item.score >= settings().min_score));
    }

    #[test]
    fn language_editions_need_an_explicit_marker() {
        assert_eq!(
            variant_word_in_title("Carolus Rex (English)"),
            Some("English".into())
        );
        assert_eq!(
            variant_word_in_title("Carolus Rex [Swedish]"),
            Some("Swedish".into())
        );
        // A trailing packaging note does not hide the language next to it.
        assert_eq!(
            variant_word_in_title("Carolus Rex (English) [Remastered]"),
            Some("English".into())
        );
        // A language word in the album title itself is not an edition marker.
        assert_eq!(variant_word_in_title("English Settlement"), None);
        // Country editions are the same-language album, not a translation.
        assert_eq!(variant_word_in_title("Album (Japanese Edition)"), None);
        assert_eq!(
            language_version("English version, bonus version"),
            Some("English".into())
        );
        assert_eq!(language_version("Japanese edition"), None);
        assert_eq!(language_version("Remastered"), None);
    }

    #[test]
    fn carolus_rex_gets_one_row_per_language() {
        let group: ReleaseGroupItem = serde_json::from_str(
            r#"{
              "id": "rg-carolus", "title": "Carolus Rex",
              "first-release-date": "2012-05-22",
              "artist-credit": [{ "name": "Sabaton" }],
              "releases": [
                { "id": "a", "title": "Carolus Rex" },
                { "id": "b", "title": "Carolus Rex (English)" },
                { "id": "c", "title": "Carolus Rex (Swedish)" }
              ]
            }"#,
        )
        .unwrap();
        let tags = group_variant_tags(&group);
        assert_eq!(tags, ["English", "Swedish"]);

        let pressings: ReleaseSearchResponse = serde_json::from_str(
            r#"{
              "releases": [
                { "id": "swedish", "title": "Carolus Rex", "disambiguation": "Swedish version",
                  "country": "XW", "date": "2012-05-25", "status": "Official" },
                { "id": "english", "title": "Carolus Rex", "disambiguation": "English version",
                  "country": "CA", "date": "2012-05-25", "status": "Official" },
                { "id": "swedish-2022", "title": "Carolus Rex (Swedish)",
                  "disambiguation": "10th Anniversary Edition",
                  "country": "XW", "date": "2022-05-24", "status": "Official" },
                { "id": "english-2022", "title": "Carolus Rex (English)",
                  "disambiguation": "10th Anniversary Edition",
                  "country": "XW", "date": "2022-05-24", "status": "Official" }
              ]
            }"#,
        )
        .unwrap();

        let editions = edition_entries(&group, &tags, &pressings.releases, &settings());
        assert_eq!(editions.len(), 2, "one row per language, no base duplicate");
        let variants: Vec<&str> = editions
            .iter()
            .filter_map(|e| e.variant.as_deref())
            .collect();
        assert_eq!(variants, ["English", "Swedish"]);
        // The original 2012 edition wins over the 2022 reissue.
        assert_eq!(editions[0].release_id.as_deref(), Some("english"));
        assert_eq!(editions[1].release_id.as_deref(), Some("swedish"));

        let items = discography(editions, &settings(), "Sabaton");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].variant.as_deref(), Some("English"));
        assert_eq!(items[1].variant.as_deref(), Some("Swedish"));
        assert!(items.iter().all(|item| item.release_id.is_some()));
    }

    #[test]
    fn a_single_language_or_country_edition_does_not_split_the_album() {
        let group: ReleaseGroupItem = serde_json::from_str(
            r#"{
              "id": "rg", "title": "Album", "first-release-date": "2001",
              "artist-credit": [{ "name": "Band" }],
              "releases": [
                { "id": "a", "title": "Album" },
                { "id": "b", "title": "Album (English)" },
                { "id": "c", "title": "Album", "disambiguation": "Japanese edition" }
              ]
            }"#,
        )
        .unwrap();
        let tags = group_variant_tags(&group);
        assert_eq!(tags, ["English"]);
        assert!(
            tags.len() < MIN_VARIANT_TAGS,
            "one tagged pressing is still the same album row"
        );
    }

    const PRESSINGS_JSON: &str = r#"{
      "releases": [
        { "id": "jp-1997", "title": "OK Computer", "country": "JP", "date": "1997-05-21",
          "track-count": 12, "status": "Official" },
        { "id": "us-1997", "title": "OK Computer", "country": "US", "date": "1997-07-01",
          "track-count": 12, "status": "Official" },
        { "id": "gb-deluxe", "title": "OK Computer", "country": "GB", "date": "2017-06-23",
          "track-count": 23, "status": "Official" },
        { "id": "us-promo", "title": "OK Computer", "country": "US", "date": "1997-01-01",
          "track-count": 12, "status": "Promotion" }
      ]
    }"#;

    #[test]
    fn pick_pressing_prefers_country_and_ignores_promos() {
        let resp: ReleaseSearchResponse = serde_json::from_str(PRESSINGS_JSON).unwrap();
        let chosen = pick_pressing(resp.releases, &settings()).unwrap();
        assert_eq!(chosen.id, "us-1997");
    }

    #[test]
    fn pick_pressing_falls_back_to_earliest_when_no_country_matches() {
        let json = r#"{
          "releases": [
            { "id": "later", "country": "DE", "date": "2010-01-01", "status": "Official" },
            { "id": "earlier", "country": "FR", "date": "1999-01-01", "status": "Official" }
          ]
        }"#;
        let resp: ReleaseSearchResponse = serde_json::from_str(json).unwrap();
        let chosen = pick_pressing(resp.releases, &settings()).unwrap();
        assert_eq!(chosen.id, "earlier");
    }

    #[test]
    fn pick_pressing_falls_back_when_nothing_is_official() {
        let json = r#"{
          "releases": [
            { "id": "bootleg", "country": "US", "date": "1990", "status": "Bootleg" }
          ]
        }"#;
        let resp: ReleaseSearchResponse = serde_json::from_str(json).unwrap();
        assert_eq!(
            pick_pressing(resp.releases, &settings()).unwrap().id,
            "bootleg"
        );
    }

    #[test]
    fn musicbrainz_ids_are_validated_before_interpolation() {
        assert!(mbid_is_safe("5182c1d9-c7d2-4dad-afa0-ccfeada921a8"));
        assert!(!mbid_is_safe(""));
        assert!(!mbid_is_safe("x) OR artist:(y"));
    }

    #[test]
    fn cache_keys_are_namespaced_and_ignore_case_and_spacing() {
        assert_eq!(
            album_cache_key("arid:X", "  OK   Computer "),
            album_cache_key("arid:X", "ok computer")
        );
        assert_ne!(
            album_cache_key("arid:X", "OK Computer"),
            combined_cache_key("OK Computer")
        );
        assert_eq!(
            combined_cache_key("  OK   Computer "),
            combined_cache_key("ok computer")
        );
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

    fn live_client() -> reqwest::blocking::Client {
        reqwest::blocking::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap()
    }

    /// Blocking GET with MusicBrainz's 503/retry behavior.
    fn live_get(client: &reqwest::blocking::Client, path: &str) -> String {
        let url = format!("{MUSICBRAINZ_BASE}{path}");
        for attempt in 1..=6 {
            let resp = client.get(&url).send().unwrap();
            let status = resp.status();
            let text = resp.text().unwrap();
            if status.is_success() && !text.trim_start().starts_with("{\"error\"") {
                return text;
            }
            println!(
                "attempt {attempt}: HTTP {status} {}",
                &text[..text.len().min(120)]
            );
            std::thread::sleep(Duration::from_millis(1500 * attempt as u64));
        }
        panic!("MusicBrainz stayed unavailable for {path}");
    }

    /// Fetch release groups with their pressings embedded.
    fn live_groups(
        client: &reqwest::blocking::Client,
        lucene: &str,
        limit: usize,
    ) -> Vec<ReleaseGroupItem> {
        std::thread::sleep(Duration::from_millis(1100));
        let resp: ReleaseGroupSearchResponse = serde_json::from_str(&live_get(
            client,
            &format!(
                "release-group?query={}&inc=releases&limit={}&fmt=json",
                urlencoding::encode(lucene),
                limit
            ),
        ))
        .unwrap();
        resp.release_groups
    }

    /// Expand language editions the same way `MusicBrainz::expand_groups` does.
    fn live_entries(
        client: &reqwest::blocking::Client,
        groups: Vec<ReleaseGroupItem>,
        settings: &SearchSettings,
    ) -> Vec<AlbumEntry> {
        let mut entries = Vec::new();
        let mut inspected = 0;
        for group in groups {
            let tags = group_variant_tags(&group);
            if tags.len() >= MIN_VARIANT_TAGS && inspected < MAX_VARIANT_LOOKUPS {
                inspected += 1;
                std::thread::sleep(Duration::from_millis(1100));
                let pressings: ReleaseSearchResponse = serde_json::from_str(&live_get(
                    client,
                    &format!("release?release-group={}&limit=100&fmt=json", group.id),
                ))
                .unwrap();
                let editions = edition_entries(&group, &tags, &pressings.releases, settings);
                if !editions.is_empty() {
                    entries.extend(editions);
                    continue;
                }
            }
            entries.push(AlbumEntry::from_group(group));
        }
        entries
    }

    /// The same plan the app uses: resolve the artist, then browse or search
    /// their release groups, expanding language editions.
    fn live_search(client: &reqwest::blocking::Client, query: &str) -> Vec<ReleaseSuggestion> {
        let settings = settings();
        let lucene = free_query(query).unwrap_or_default();
        std::thread::sleep(Duration::from_millis(1100));
        let artists: ArtistSearchResponse = serde_json::from_str(&live_get(
            client,
            &format!(
                "artist?query={}&limit=5&fmt=json",
                urlencoding::encode(&lucene)
            ),
        ))
        .unwrap();

        match plan_from_artists(artists.artists, &words(query)) {
            QueryPlan::Discography {
                artist_id,
                artist_name,
            } => {
                let lucene = build_discography_query(&artist_id, &settings);
                let groups = live_groups(client, &lucene, settings.discography_limit);
                let entries = live_entries(client, groups, &settings);
                let items = discography(entries, &settings, &artist_name);
                if items.is_empty() {
                    // The text may be an album title that is also an artist name.
                    let lucene = build_free_text_query(query, &settings);
                    let groups = live_groups(client, &lucene, settings.fetch_limit);
                    let entries = live_entries(client, groups, &settings);
                    rank_free_text(entries, &settings, query)
                } else {
                    items
                }
            }
            QueryPlan::ArtistAlbum { artist_id, album } => {
                let lucene = build_artist_album_query(&artist_id, &album, &settings);
                let groups = live_groups(client, &lucene, settings.fetch_limit);
                let entries = live_entries(client, groups, &settings);
                let items = rank_groups(entries, &settings, Some(&album));
                if items.is_empty() {
                    let lucene = build_free_text_query(query, &settings);
                    let groups = live_groups(client, &lucene, settings.fetch_limit);
                    let entries = live_entries(client, groups, &settings);
                    rank_free_text(entries, &settings, query)
                } else {
                    items
                }
            }
            QueryPlan::FreeText => {
                let lucene = build_free_text_query(query, &settings);
                let groups = live_groups(client, &lucene, settings.fetch_limit);
                let entries = live_entries(client, groups, &settings);
                rank_free_text(entries, &settings, query)
            }
        }
    }

    /// Live probe against the real MusicBrainz API. Run with:
    /// `cargo test live_search_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_search_probe() {
        let client = live_client();
        let cases = [
            ("Insomnium", "Anno 1696"),
            ("Insomnium Anno 1696", "Anno 1696"),
            ("Black Sabbath", "Paranoid"),
            ("Sabaton", "Carolus Rex"),
            ("carolus rex", "Carolus Rex"),
            ("Huun Huur Tu", "The Orphan's Lament"),
            ("chthonic", "Seediq Bale"),
            ("AC/DC Back in Black", "Back in Black"),
            ("The Beatles Abbey Road", "Abbey Road"),
            (
                "Guns N' Roses Appetite for Destruction",
                "Appetite for Destruction",
            ),
            ("Sigur Rós", "Ágætis byrjun"),
            ("Motörhead", "Ace of Spades"),
            ("Motorhead", "Ace of Spades"),
            ("Rammstein", "Mutter"),
            ("Björk Homogenic", "Homogenic"),
            ("Björk", "Homogenic"),
            ("Queen", "A Night at the Opera"),
            ("Queen A Night at the Opera", "A Night at the Opera"),
            ("The Beatles", "Abbey Road"),
        ];

        for (query, expected) in cases {
            let items = live_search(&client, query);
            println!("\n{query} -> {} album(s)", items.len());
            for item in items.iter().take(25) {
                println!(
                    "  {} — {} ({}){}",
                    item.artist,
                    item.title,
                    item.date.clone().unwrap_or_else(|| "????".into()),
                    item.variant
                        .as_ref()
                        .map(|variant| format!(" [{variant}]"))
                        .unwrap_or_default()
                );
            }
            assert!(
                items.iter().any(|item| item.title == expected),
                "{query}: expected \"{expected}\" in the results"
            );
            if query == "Insomnium" || query == "Black Sabbath" || query == "Sabaton" {
                assert!(
                    items.len() > settings().max_results,
                    "{query}: a discography must exceed the text-search cap"
                );
            }
            if query == "AC/DC Back in Black" {
                let first = &items[0];
                assert_eq!(first.title, "Back in Black", "the real record comes first");
                assert_eq!(first.artist, "AC/DC", "the tribute band does not win");
            }
            if query == "Sabaton" || query == "carolus rex" {
                let variants: Vec<&str> = items
                    .iter()
                    .filter(|item| item.title == "Carolus Rex")
                    .filter_map(|item| item.variant.as_deref())
                    .collect();
                assert!(
                    variants.contains(&"English") && variants.contains(&"Swedish"),
                    "{query}: expected English and Swedish editions, got {variants:?}"
                );
            }
            std::thread::sleep(Duration::from_millis(1200));
        }
    }

    /// Live probe for language editions: Sabaton's *Carolus Rex* exists in
    /// Swedish and English but MusicBrainz keeps both in one release group.
    /// `cargo test live_variant_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_variant_probe() {
        let client = live_client();
        let settings = settings();
        std::thread::sleep(Duration::from_millis(1100));
        let artists: ArtistSearchResponse = serde_json::from_str(&live_get(
            &client,
            &format!(
                "artist?query={}&limit=1&fmt=json",
                urlencoding::encode("Sabaton")
            ),
        ))
        .unwrap();
        let artist = artists.artists.into_iter().next().expect("Sabaton");

        let groups = live_groups(
            &client,
            &build_discography_query(&artist.id, &settings),
            settings.discography_limit,
        );
        let group = groups
            .into_iter()
            .find(|group| group.title == "Carolus Rex")
            .expect("Carolus Rex in Sabaton's discography");

        let tags = group_variant_tags(&group);
        println!("Carolus Rex embedded releases: {:?}", tags);
        assert!(tags.contains(&"English".to_string()));
        assert!(tags.contains(&"Swedish".to_string()));

        std::thread::sleep(Duration::from_millis(1100));
        let pressings: ReleaseSearchResponse = serde_json::from_str(&live_get(
            &client,
            &format!("release?release-group={}&limit=100&fmt=json", group.id),
        ))
        .unwrap();
        let editions = edition_entries(&group, &tags, &pressings.releases, &settings);
        for edition in &editions {
            println!(
                "  variant={:?} release={:?} date={:?}",
                edition.variant, edition.release_id, edition.date
            );
        }
        assert_eq!(editions.len(), 2, "one row per language");
        assert!(editions.iter().all(|edition| edition.release_id.is_some()));
    }

    /// Live probe for picking a pressing and reading its tracklist.
    /// `cargo test live_release_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_release_probe() {
        let client = live_client();
        let items = live_search(&client, "Radiohead OK Computer");
        let group = items
            .into_iter()
            .find(|item| item.title == "OK Computer")
            .expect("OK Computer should be in the results");

        std::thread::sleep(Duration::from_millis(1100));
        let pressings: ReleaseSearchResponse = serde_json::from_str(&live_get(
            &client,
            &format!("release?release-group={}&limit=100&fmt=json", group.id),
        ))
        .expect("could not parse pressings");
        let pressing = pick_pressing(pressings.releases, &settings()).expect("a pressing");

        std::thread::sleep(Duration::from_millis(1100));
        let text = live_get(
            &client,
            &format!(
                "release/{}?inc=recordings+artist-credits+labels+media+release-groups+isrcs+genres&fmt=json",
                pressing.id
            ),
        );
        let release: ReleaseDetail = match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(err) => panic!("serde error: {err}\nbody: {}", &text[..text.len().min(500)]),
        };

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
