//! Album download pipeline.
//!
//! MusicBrainz gives us a verified tracklist, then each track is fetched from
//! YouTube with `yt-dlp`, written in the configured format (Opus by default,
//! copied from YouTube's native stream), tagged with `ffmpeg` and saved to
//! `Music/<Album Artist>/<Album>/`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::config::{AudioFormat, Settings};
use crate::lyrics::{self, Lyrics};
use crate::musicbrainz::{MusicBrainz, PlannedTrack};
use crate::tools::{self, hidden_command, tail, Tools};

/// Progress event sent to the frontend during a download.
#[derive(Debug, Clone, Serialize)]
pub struct Progress {
    pub stage: String,
    pub current: usize,
    pub total: usize,
    pub message: String,
}

/// Result of a completed (or partially completed) download.
#[derive(Debug, Clone, Serialize)]
pub struct DownloadSummary {
    pub album: String,
    pub artist: String,
    pub destination: String,
    pub downloaded: usize,
    pub failed: Vec<String>,
    /// Tracks already present when the run started. When this is non-zero and
    /// the caller did not choose an overwrite policy, nothing was downloaded and
    /// the UI asks whether to keep or replace the files.
    pub existing: usize,
}

/// Release-level values written into every track's tags.
#[derive(Debug, Clone, Default)]
pub struct AlbumTags {
    pub release_id: String,
    pub release_group_id: Option<String>,
    pub album_artist_id: Option<String>,
    pub album_artist_sort: Option<String>,
    pub release_type: Option<String>,
    pub release_status: Option<String>,
    pub genre: Option<String>,
    pub original_date: Option<String>,
    pub label: Option<String>,
    pub catalog_number: Option<String>,
    pub barcode: Option<String>,
    pub asin: Option<String>,
    pub script: Option<String>,
    pub language: Option<String>,
    pub country: Option<String>,
    pub date: Option<String>,
    pub track_total: u32,
    pub disc_total: u32,
}

/// Make a string safe to use as a file or directory name on every platform.
pub fn sanitize_component(input: &str) -> String {
    let mut cleaned = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => cleaned.push('_'),
            c if c.is_control() => cleaned.push(' '),
            c => cleaned.push(c),
        }
    }

    // Collapse runs of whitespace, trim spaces and trailing dots (Windows
    // strips trailing dots, which changes the path behind our back).
    let mut out = String::new();
    let mut last_space = false;
    for ch in cleaned.chars() {
        if ch == ' ' || ch == '\t' {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    let mut out = out.trim().trim_end_matches('.').trim().to_string();

    if out.is_empty() {
        out = "Unknown".to_string();
    }

    // Windows reserved device names.
    let upper = out.to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].iter().any(|r| upper == *r)
        || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.as_bytes()[3].is_ascii_digit());
    if reserved {
        out.push('_');
    }

    // Keep filenames comfortably below filesystem limits.
    const MAX_CHARS: usize = 120;
    if out.chars().count() > MAX_CHARS {
        out = out.chars().take(MAX_CHARS).collect::<String>();
        out = out.trim_end().to_string();
    }

    out
}

/// Canonical Vorbis-comment names for the ffmpeg metadata keys we use. The
/// MP3/MP4/WAV muxers want the lowercase ffmpeg keys instead.
const VORBIS_KEYS: &[(&str, &str)] = &[
    ("title", "TITLE"),
    ("artist", "ARTIST"),
    ("album", "ALBUM"),
    ("album_artist", "ALBUMARTIST"),
    ("albumartistsort", "ALBUMARTISTSORT"),
    ("artistsort", "ARTISTSORT"),
    ("track", "TRACKNUMBER"),
    ("tracktotal", "TRACKTOTAL"),
    ("disc", "DISCNUMBER"),
    ("disctotal", "DISCTOTAL"),
    ("date", "DATE"),
    ("originaldate", "ORIGINALDATE"),
    ("originalyear", "ORIGINALYEAR"),
    ("genre", "GENRE"),
    ("label", "LABEL"),
    ("catalognumber", "CATALOGNUMBER"),
    ("barcode", "BARCODE"),
    ("asin", "ASIN"),
    ("script", "SCRIPT"),
    ("language", "LANGUAGE"),
    ("releasecountry", "RELEASECOUNTRY"),
    ("releasetype", "RELEASETYPE"),
    ("releasestatus", "RELEASESTATUS"),
    ("media", "MEDIA"),
    ("musicbrainz_albumid", "MUSICBRAINZ_ALBUMID"),
    ("musicbrainz_releasegroupid", "MUSICBRAINZ_RELEASEGROUPID"),
    ("musicbrainz_albumartistid", "MUSICBRAINZ_ALBUMARTISTID"),
    ("musicbrainz_artistid", "MUSICBRAINZ_ARTISTID"),
    ("musicbrainz_trackid", "MUSICBRAINZ_TRACKID"),
    ("musicbrainz_releasetrackid", "MUSICBRAINZ_RELEASETRACKID"),
    ("isrc", "ISRC"),
    ("lyrics", "LYRICS"),
    ("synchronisedlyrics", "SYNCHRONISEDLYRICS"),
];

fn tag_key(audio: AudioFormat, key: &str) -> &str {
    if audio.uses_vorbis_comments() {
        VORBIS_KEYS
            .iter()
            .find(|(ffmpeg_key, _)| *ffmpeg_key == key)
            .map(|(_, vorbis_key)| *vorbis_key)
            .unwrap_or(key)
    } else {
        key
    }
}

/// Append one `-metadata key=value` pair, skipping absent or blank values so
/// empty tags are never written.
fn add_tag(cmd: &mut Command, audio: AudioFormat, key: &str, value: Option<&str>) {
    if let Some(value) = value {
        let value = value.trim();
        if !value.is_empty() {
            cmd.arg("-metadata")
                .arg(format!("{}={}", tag_key(audio, key), value));
        }
    }
}

fn emit(app: &AppHandle, stage: &str, current: usize, total: usize, message: impl Into<String>) {
    let _ = app.emit(
        "download-progress",
        Progress {
            stage: stage.to_string(),
            current,
            total,
            message: message.into(),
        },
    );
}

/// Run the whole pipeline. Lookup is async; the heavy work runs on a blocking
/// thread so the UI keeps responding.
pub async fn download(
    app: AppHandle,
    mb: MusicBrainz,
    artist: String,
    artist_id: Option<String>,
    album: String,
    cover_art: Option<bool>,
    overwrite: Option<bool>,
) -> Result<DownloadSummary, String> {
    emit(&app, "lookup", 0, 0, "Searching MusicBrainz…");

    let suggestions = mb
        .search_releases(&artist, artist_id.as_deref(), &album)
        .await
        .map_err(|e| format!("MusicBrainz search failed: {e}"))?;

    let best = suggestions.into_iter().next().ok_or_else(|| {
        format!(
            "No release found on MusicBrainz for \"{}\" by \"{}\".",
            album, artist
        )
    })?;

    match best.release_id {
        Some(release_id) => download_release(app, mb, release_id, cover_art, overwrite).await,
        None => download_release_group(app, mb, best.id, cover_art, overwrite).await,
    }
}

/// Download the best pressing of an album (release group) the caller picked.
pub async fn download_release_group(
    app: AppHandle,
    mb: MusicBrainz,
    release_group: String,
    cover_art: Option<bool>,
    overwrite: Option<bool>,
) -> Result<DownloadSummary, String> {
    emit(&app, "lookup", 0, 0, "Choosing the best edition…");
    let mbid = mb
        .resolve_release(&release_group)
        .await
        .map_err(|e| format!("Could not resolve that album: {e}"))?;
    download_release(app, mb, mbid, cover_art, overwrite).await
}

/// Download one specific MusicBrainz release (a pressing chosen by
/// `resolve_release`), writing the folder and every track.
pub async fn download_release(
    app: AppHandle,
    mb: MusicBrainz,
    mbid: String,
    cover_art: Option<bool>,
    overwrite: Option<bool>,
) -> Result<DownloadSummary, String> {
    let detail = mb
        .get_release(&mbid)
        .await
        .map_err(|e| format!("Could not load release details: {e}"))?;

    emit(
        &app,
        "lookup",
        0,
        0,
        format!("Matched: {} — {}", detail.display_artist(), detail.title),
    );

    let tracks = detail.planned_tracks();
    if tracks.is_empty() {
        return Err("That MusicBrainz release has no tracks to download.".into());
    }

    let album_artist = detail.display_artist();
    let album_title = detail.title.clone();
    let release_id = detail.id.clone();
    let (label, catalog_number) = detail.label_and_catalog();
    let tags = AlbumTags {
        release_id: release_id.clone(),
        release_group_id: detail
            .release_group
            .as_ref()
            .map(|group| group.id.clone())
            .filter(|id| !id.is_empty()),
        album_artist_id: detail.album_artist_id(),
        album_artist_sort: detail.album_artist_sort(),
        release_type: detail.release_type(),
        release_status: detail.status.clone(),
        genre: detail.genre(),
        original_date: detail.original_date(),
        label,
        catalog_number,
        barcode: detail
            .barcode
            .clone()
            .filter(|value| !value.trim().is_empty()),
        asin: detail.asin.clone().filter(|value| !value.trim().is_empty()),
        script: detail.script(),
        language: detail.language(),
        country: detail.country.clone(),
        date: detail.date.clone(),
        track_total: tracks.len() as u32,
        disc_total: detail.media.len() as u32,
    };

    // Read settings at download time so editing the user config takes effect
    // on the next album without a restart.
    let settings = Settings::load_or_default();
    let audio = settings.download.audio_format();
    let lyrics_enabled = settings.lyrics.enabled;
    let cover_art = cover_art.unwrap_or(settings.download.cover_art);
    let cookies = settings.download.cookies_args()?;
    let cookies_configured = !cookies.is_empty();

    emit(
        &app,
        "plan",
        tracks.len(),
        tracks.len(),
        format!("{} tracks found", tracks.len()),
    );

    // A re-download must not silently replace files. Without a decision from
    // the UI, report what is already there and stop; the frontend then offers
    // "keep" (skip existing tracks) or "overwrite" (replace them).
    let dest_dir = album_dir(&album_artist, &album_title);
    let existing = existing_tracks(&tracks, &dest_dir, audio);
    if existing > 0 && overwrite.is_none() {
        emit(
            &app,
            "existing",
            existing,
            tracks.len(),
            format!(
                "{} of {} track(s) already in {}",
                existing,
                tracks.len(),
                dest_dir.display()
            ),
        );
        return Ok(DownloadSummary {
            album: album_title,
            artist: album_artist,
            destination: dest_dir.display().to_string(),
            downloaded: 0,
            failed: Vec::new(),
            existing,
        });
    }
    let overwrite = overwrite.unwrap_or(false);

    let app_handle = app.clone();
    let join = tauri::async_runtime::spawn_blocking(move || {
        run_blocking(
            &app_handle,
            &release_id,
            &album_artist,
            &album_title,
            &tags,
            &tracks,
            audio,
            lyrics_enabled,
            cover_art,
            overwrite,
            existing,
            &cookies,
            cookies_configured,
        )
    })
    .await
    .map_err(|e| format!("download worker crashed: {e}"))?;

    join
}

/// Folder that holds one album (`Music/Artist/Album`).
fn album_dir(album_artist: &str, album_title: &str) -> PathBuf {
    tools::music_root()
        .join(sanitize_component(album_artist))
        .join(sanitize_component(album_title))
}

/// On-disk name for a track, shared by the existing-file check and the writer.
fn track_file_name(track: &PlannedTrack, audio: AudioFormat) -> String {
    format!(
        "{}.{}",
        sanitize_component(&track.file_stem()),
        audio.extension()
    )
}

/// How many of `tracks` already have a finished file in `dir`.
fn existing_tracks(tracks: &[PlannedTrack], dir: &Path, audio: AudioFormat) -> usize {
    tracks
        .iter()
        .filter(|track| dir.join(track_file_name(track, audio)).is_file())
        .count()
}

#[allow(clippy::too_many_arguments)]
fn run_blocking(
    app: &AppHandle,
    release_id: &str,
    album_artist: &str,
    album_title: &str,
    tags: &AlbumTags,
    tracks: &[PlannedTrack],
    audio: AudioFormat,
    lyrics_enabled: bool,
    cover_art: bool,
    overwrite: bool,
    existing: usize,
    cookies: &[String],
    cookies_configured: bool,
) -> Result<DownloadSummary, String> {
    let mut tools = Tools::require()?;
    let mut yt_dlp_refreshed = false;
    let lyrics_client = if lyrics_enabled {
        lyrics::client()
    } else {
        None
    };

    let dest_dir = album_dir(album_artist, album_title);
    std::fs::create_dir_all(&dest_dir)
        .map_err(|e| format!("Could not create {}: {e}", dest_dir.display()))?;

    // Album art (also embedded into every track).
    let cover_path = dest_dir.join("cover.jpg");
    let cover = if cover_art {
        match fetch_cover(
            release_id,
            tags.release_group_id.as_deref(),
            &cover_path,
            overwrite,
        ) {
            Ok(path) => Some(path),
            Err(err) => {
                emit(
                    app,
                    "artwork",
                    0,
                    tracks.len(),
                    format!("No album artwork: {err}"),
                );
                None
            }
        }
    } else {
        None
    };
    if cover.is_some() {
        emit(app, "artwork", 0, tracks.len(), "Saved album artwork");
    }

    let total = tracks.len();
    let mut downloaded = 0usize;
    let mut written = 0usize;
    let mut failed: Vec<String> = Vec::new();

    for (index, track) in tracks.iter().enumerate() {
        emit(
            app,
            "track",
            index,
            total,
            format!("Downloading {}/{} — {}", index + 1, total, track.title),
        );

        let file_name = track_file_name(track, audio);
        let dest = dest_dir.join(&file_name);

        if dest.is_file() && !overwrite {
            // Already there: keep it, but still count it.
            downloaded += 1;
            emit(
                app,
                "skip",
                index + 1,
                total,
                format!("Already downloaded: {}", file_name),
            );
            continue;
        }

        let track_lyrics = match &lyrics_client {
            Some(client) => {
                emit(
                    app,
                    "lyrics",
                    index,
                    total,
                    format!("Finding lyrics — {}", track.title),
                );
                lyrics::fetch(
                    client,
                    &track.artist,
                    &track.title,
                    Some(album_title),
                    track.length_ms.map(|ms| (u64::from(ms) + 500) / 1000),
                )
            }
            None => None,
        };

        match download_one(
            app,
            &mut tools,
            &mut yt_dlp_refreshed,
            track,
            album_artist,
            album_title,
            tags,
            &dest_dir,
            &dest,
            cover.as_deref(),
            track_lyrics.as_ref(),
            audio,
            cookies,
            cookies_configured,
        ) {
            Ok(()) => {
                downloaded += 1;
                written += 1;
                emit(
                    app,
                    "track-done",
                    index + 1,
                    total,
                    format!(
                        "Saved {}{}",
                        file_name,
                        if track_lyrics.is_some() {
                            " (with lyrics)"
                        } else {
                            ""
                        }
                    ),
                );
            }
            Err(err) => {
                emit(
                    app,
                    "track-error",
                    index + 1,
                    total,
                    format!("Failed {}: {}", track.title, err),
                );
                failed.push(format!("{}: {}", track.title, err));
            }
        }
    }

    if downloaded == 0 {
        return Err(format!(
            "Nothing could be downloaded. First error: {}",
            failed
                .first()
                .cloned()
                .unwrap_or_else(|| "unknown".to_string())
        ));
    }

    emit(
        app,
        "done",
        downloaded,
        total,
        finish_message(written, downloaded),
    );

    Ok(DownloadSummary {
        album: album_title.to_string(),
        artist: album_artist.to_string(),
        destination: dest_dir.display().to_string(),
        downloaded,
        failed,
        existing,
    })
}

/// Final log line. `present` counts tracks in the folder, while `written` only
/// counts the ones fetched this run, so keeping an existing album does not
/// claim to have written files.
fn finish_message(written: usize, present: usize) -> String {
    if written == 0 {
        format!("Finished — no new files; {present} track(s) already present")
    } else if written < present {
        format!(
            "Finished — {written} file(s) written, {} kept",
            present - written
        )
    } else {
        format!("Finished — {written} file(s) written")
    }
}

/// Cover Art Archive URLs to try, best quality first. `front-1200` is a
/// 1200 px thumbnail; `front` redirects to the original scan. The release
/// group is the fallback for a pressing with no image of its own (BUG-003).
fn cover_urls(release_id: &str, release_group_id: Option<&str>) -> Vec<String> {
    let mut urls = vec![
        format!("https://coverartarchive.org/release/{release_id}/front-1200"),
        format!("https://coverartarchive.org/release/{release_id}/front"),
    ];
    if let Some(group) = release_group_id.filter(|id| !id.trim().is_empty()) {
        urls.push(format!(
            "https://coverartarchive.org/release-group/{group}/front-1200"
        ));
        urls.push(format!(
            "https://coverartarchive.org/release-group/{group}/front"
        ));
    }
    urls
}

enum CoverFetch {
    Found(Vec<u8>),
    NotFound,
    Failed(String),
}

fn is_cover_image(bytes: &[u8]) -> bool {
    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF];
    bytes.starts_with(PNG)
        || bytes.starts_with(JPEG)
        || (bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
}

fn fetch_cover_url(client: &reqwest::blocking::Client, url: &str) -> CoverFetch {
    let response = match client.get(url).send() {
        Ok(response) => response,
        Err(err) => return CoverFetch::Failed(format!("{url}: {err}")),
    };

    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return CoverFetch::NotFound;
    }
    if !status.is_success() {
        return CoverFetch::Failed(format!("{url}: HTTP {status}"));
    }

    match response.bytes() {
        Ok(bytes) if bytes.len() >= 1024 && is_cover_image(&bytes) => {
            CoverFetch::Found(bytes.to_vec())
        }
        Ok(bytes) => CoverFetch::Failed(format!(
            "{url}: response was not a usable image ({} bytes)",
            bytes.len()
        )),
        Err(err) => CoverFetch::Failed(format!("{url}: could not read the image: {err}")),
    }
}

/// Fetch the best available cover into `target`. A transient archive.org
/// failure is retried once before moving to the next (smaller or release-group)
/// source, so a single hiccup no longer leaves an album without artwork.
///
/// `refresh` re-downloads even when `target` exists, so an overwrite can pick
/// up better art; if that download fails the previous image is kept.
fn fetch_cover(
    release_id: &str,
    release_group_id: Option<&str>,
    target: &Path,
    refresh: bool,
) -> Result<PathBuf, String> {
    if target.is_file() && !refresh {
        return Ok(target.to_path_buf());
    }

    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .connect_timeout(std::time::Duration::from_secs(10))
        .user_agent("grab-album/0.1.0 ( https://github.com/Ray-Man05/grab_album )")
        .build()
        .map_err(|e| format!("could not create the artwork client: {e}"))?;

    let mut last_error = String::from("the Cover Art Archive has no image for this album");

    for url in cover_urls(release_id, release_group_id) {
        for attempt in 0..2 {
            match fetch_cover_url(&client, &url) {
                CoverFetch::Found(bytes) => {
                    std::fs::write(target, &bytes)
                        .map_err(|e| format!("could not save {}: {e}", target.display()))?;
                    return Ok(target.to_path_buf());
                }
                CoverFetch::NotFound => break,
                CoverFetch::Failed(message) => {
                    last_error = message;
                    if attempt == 0 {
                        std::thread::sleep(std::time::Duration::from_secs(1));
                    }
                }
            }
        }
    }

    if target.is_file() {
        // Keep the previous image rather than leaving the album without art.
        return Ok(target.to_path_buf());
    }

    Err(last_error)
}

/// How many YouTube hits to compare for each track. One result (`ytsearch1`)
/// is how a radio edit or a re-upload with an intro used to win (BUG-001,
/// BUG-002); a handful is enough to find the official album upload.
const SEARCH_RESULTS: usize = 10;

/// yt-dlp used to give up after 20 s and two retries. On a link that pauses
/// for half a minute per read (which is what the reported stall looked like),
/// that is not enough to finish a 3 MB track, so every track failed.
const SOCKET_TIMEOUT_SECS: &str = "60";
const YT_DLP_RETRIES: &str = "5";
const YT_DLP_FRAGMENT_RETRIES: &str = "5";

/// Hard ceilings. No search or track may block the album forever, and a slow
/// but working download still has room to finish (a 3–4 MB track needs well
/// under a minute on any usable link).
const SEARCH_TIMEOUT: Duration = Duration::from_secs(180);
const TRACK_TIMEOUT: Duration = Duration::from_secs(600);

/// Attempts per track. YouTube answers a stale or rate-limited stream URL with
/// `HTTP 403` ("unable to download video data") and does not retry it itself;
/// each attempt extracts fresh stream URLs, which is what clears a 403. The
/// first failed track of an album also checks for a yt-dlp update first.
const TRACK_ATTEMPTS: u32 = 3;

/// Tracks the album length by this many seconds are treated as a different
/// recording (single edit, preview, extended mix).
const DURATION_HARD_LIMIT: f64 = 45.0;

/// Title words that usually mean "not the album track", with their penalty.
const POOR_TITLE_SIGNALS: &[(&str, i32)] = &[
    ("reaction", 120),
    ("commentary", 120),
    ("interview", 100),
    ("preview", 100),
    ("sampler", 100),
    ("teaser", 100),
    ("karaoke", 100),
    ("nightcore", 80),
    ("sped up", 80),
    ("instrumental", 80),
    ("review", 80),
    ("cover", 60),
    ("lyrics", 50),
    ("lyric video", 50),
    ("live", 50),
    ("remix", 50),
    ("slowed", 60),
    ("8d", 60),
    ("edit", 40),
];

#[derive(Debug, Deserialize)]
struct SearchPage {
    #[serde(default)]
    entries: Option<Vec<SearchEntry>>,
}

#[derive(Debug, Deserialize)]
struct SearchEntry {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    uploader: Option<String>,
    #[serde(default)]
    view_count: Option<u64>,
}

/// One YouTube search hit. The fields the ranking uses are all available from
/// `--flat-playlist`, so no per-result extractor run is needed.
#[derive(Debug, Clone)]
struct Candidate {
    id: String,
    title: String,
    duration: Option<f64>,
    channel: String,
    uploader: String,
    view_count: u64,
}

impl Candidate {
    fn source_url(&self) -> String {
        format!("https://www.youtube.com/watch?v={}", self.id)
    }
}

/// Lowercase and drop punctuation so "Disturbed" and "Disturbed - Topic"
/// compare sanely.
fn normalize(value: &str) -> String {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|ch| ch.is_alphanumeric())
        .collect()
}

/// Whole-word match, so "Alive" is not demoted for containing "live".
fn contains_word(haystack: &str, word: &str) -> bool {
    haystack.match_indices(word).any(|(index, _)| {
        let before = haystack[..index].chars().next_back();
        let after = haystack[index + word.len()..].chars().next();
        before.is_none_or(|ch| !ch.is_alphanumeric())
            && after.is_none_or(|ch| !ch.is_alphanumeric())
    })
}

fn format_duration(seconds: f64) -> String {
    let total = seconds.round().max(0.0) as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

/// Ask yt-dlp for a flat list of search hits (metadata only, no download).
fn search_candidates(
    app: &AppHandle,
    yt_dlp: &Path,
    ffmpeg_dir: &Path,
    query: &str,
    cookies: &[String],
) -> Result<Vec<Candidate>, String> {
    let mut cmd = hidden_command(yt_dlp);
    cmd.arg("--ignore-config")
        .arg("--flat-playlist")
        .arg("--no-playlist")
        .arg("--no-warnings")
        .arg("--socket-timeout")
        .arg(SOCKET_TIMEOUT_SECS)
        .arg("--retries")
        .arg(YT_DLP_RETRIES)
        .arg("--ffmpeg-location")
        .arg(ffmpeg_dir)
        .arg("-J")
        .arg(format!("ytsearch{SEARCH_RESULTS}:{query}"));
    add_cookies(&mut cmd, cookies);

    let output = tools::run_bounded(&mut cmd, SEARCH_TIMEOUT, |elapsed| {
        emit(
            app,
            "search",
            0,
            0,
            format!(
                "YouTube is answering slowly; still searching ({}s)…",
                elapsed.as_secs()
            ),
        );
    })
    .map_err(|err| format!("could not run yt-dlp search: {err}"))?;
    if !output.status.success() {
        let message = tail(&output.stderr, 200);
        return Err(if message.is_empty() {
            "yt-dlp search failed".to_string()
        } else {
            message
        });
    }

    let page: SearchPage = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("could not read yt-dlp search results: {e}"))?;

    Ok(page
        .entries
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| {
            let id = entry.id?;
            if id.is_empty() {
                return None;
            }
            Some(Candidate {
                id,
                title: entry.title.unwrap_or_default(),
                duration: entry.duration,
                channel: entry.channel.unwrap_or_default(),
                uploader: entry.uploader.unwrap_or_default(),
                view_count: entry.view_count.unwrap_or(0),
            })
        })
        .collect())
}

/// Rank search hits and return the one most likely to be the album track:
/// matching duration first, then official artist/Topic uploads, then titles
/// without "live", "cover", "lyrics", "reaction" and similar.
fn pick_candidate<'a>(
    candidates: &'a [Candidate],
    artist: &str,
    title: &str,
    expected_secs: Option<f64>,
) -> Option<&'a Candidate> {
    let artist_key = normalize(artist);
    let title_key = normalize(title);
    let mut best: Option<(&Candidate, i32, f64, u64)> = None;

    for candidate in candidates {
        let mut score = 0i32;
        let mut delta = f64::MAX;

        if let (Some(expected), Some(found)) = (expected_secs, candidate.duration) {
            delta = (found - expected).abs();
            score += match delta {
                d if d <= 2.0 => 60,
                d if d <= 5.0 => 45,
                d if d <= 12.0 => 25,
                d if d <= 30.0 => 10,
                d if d <= DURATION_HARD_LIMIT => 0,
                _ => -200,
            };
            // A much shorter upload is usually a single edit even when it is
            // still inside the hard limit.
            if expected >= 90.0 && found < expected * 0.75 {
                score -= 80;
            }
        }

        let channel_key = normalize(&candidate.channel);
        let uploader_key = normalize(&candidate.uploader);
        if !artist_key.is_empty() {
            if channel_key == artist_key || uploader_key == artist_key {
                score += 40;
            } else if channel_key.contains(&artist_key) {
                // The artist's auto-generated "- Topic" channel.
                score += if channel_key.ends_with("topic") {
                    35
                } else {
                    15
                };
            }
        }

        let title_lower = candidate.title.to_ascii_lowercase();
        if !title_key.is_empty() && normalize(&candidate.title).contains(&title_key) {
            score += 15;
        }
        if !artist_key.is_empty() && normalize(&candidate.title).contains(&artist_key) {
            score += 10;
        }
        if title_lower.contains("official audio") || title_lower.contains("album version") {
            score += 20;
        } else if title_lower.contains("official music video") {
            score += 8;
        } else if title_lower.contains("official") {
            score += 10;
        } else if title_lower.contains("audio") {
            score += 6;
        }
        if title_lower.contains("remaster") || title_lower.contains("hd") {
            score += 3;
        }
        for (word, penalty) in POOR_TITLE_SIGNALS {
            if contains_word(&title_lower, word) {
                score -= penalty;
            }
        }

        let better = match best {
            None => true,
            Some((_, best_score, best_delta, best_views)) => {
                score > best_score
                    || (score == best_score
                        && (delta < best_delta
                            || (delta == best_delta && candidate.view_count > best_views)))
            }
        };
        if better {
            best = Some((candidate, score, delta, candidate.view_count));
        }
    }

    // Everything on the page was a preview, a live version or a different
    // recording. Better to fail the track with an explanation than to write a
    // 30-second preview into the album folder.
    match best {
        Some((candidate, best_score, _, _)) if best_score >= -100 => Some(candidate),
        _ => None,
    }
}

/// Attach a signed-in YouTube session when the user configured one. yt-dlp
/// takes cookie options before the URL.
fn add_cookies(cmd: &mut std::process::Command, cookies: &[String]) {
    if !cookies.is_empty() {
        cmd.args(cookies);
    }
}

/// Fetch one track's audio into `scratch`, returning yt-dlp's output so the
/// caller can decide whether a failed run is worth retrying after an update.
fn run_yt_dlp(
    app: &AppHandle,
    yt_dlp: &Path,
    ffmpeg_dir: &Path,
    target: &str,
    scratch: &Path,
    audio: AudioFormat,
    cookies: &[String],
) -> Result<std::process::Output, String> {
    let mut cmd = hidden_command(yt_dlp);
    cmd.arg("--ignore-config")
        .arg("--no-playlist")
        .arg("--no-warnings")
        .arg("--no-progress")
        .arg("--no-mtime")
        .arg("--socket-timeout")
        .arg(SOCKET_TIMEOUT_SECS)
        .arg("--retries")
        .arg(YT_DLP_RETRIES)
        .arg("--fragment-retries")
        .arg(YT_DLP_FRAGMENT_RETRIES)
        // YouTube's Opus stream is copied into the output untouched, so
        // preferring it avoids a lossy transcode. Other targets need whatever
        // the best available source is.
        .arg("-f")
        .arg(if audio.is_opus() {
            "bestaudio[acodec=opus]/bestaudio"
        } else {
            "bestaudio/best"
        })
        .arg("-x")
        .arg("--audio-format")
        .arg(audio.yt_dlp_name())
        .arg("--audio-quality")
        .arg("0");

    if audio.is_opus() {
        // yt-dlp leaves libopus at its 96 kbps default when a transcode is
        // needed; ask for the codec's maximum instead. When the source is
        // already Opus, yt-dlp copies it and these options are ignored.
        cmd.arg("--postprocessor-args")
            .arg("ExtractAudio:-b:a 512k -vbr on");
    }

    cmd.arg("--ffmpeg-location")
        .arg(ffmpeg_dir)
        .arg("-o")
        .arg(scratch.join("track.%(ext)s"))
        .arg(target);
    add_cookies(&mut cmd, cookies);

    tools::run_bounded(&mut cmd, TRACK_TIMEOUT, |elapsed| {
        emit(
            app,
            "download",
            0,
            0,
            format!(
                "Audio is downloading slowly; still working ({}s)…",
                elapsed.as_secs()
            ),
        );
    })
    .map_err(|err| format!("could not run yt-dlp: {err}"))
}

/// Move the finished track into place. `std::fs::rename` refuses to replace an
/// existing file on Windows, so an overwrite clears the old copy first (the new
/// file is already fully written and tagged at this point).
fn replace_file(staging: &Path, dest: &Path) -> std::io::Result<()> {
    match std::fs::rename(staging, dest) {
        Ok(()) => Ok(()),
        Err(_) if dest.is_file() => {
            std::fs::remove_file(dest)?;
            std::fs::rename(staging, dest)
        }
        Err(err) => Err(err),
    }
}

/// YouTube's age gate is reported while extracting metadata, before any media
/// is fetched. Retrying cannot clear it, so it gets its own actionable message
/// (and uses cookies when the user configured them).
fn age_gate_message(stderr: &[u8], cookies_configured: bool) -> Option<String> {
    let text = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    let gated = text.contains("confirm your age")
        || text.contains("content is age-restricted")
        || text.contains("video is age-restricted")
        || text.contains("account age-verification");
    if !gated {
        return None;
    }

    Some(if cookies_configured {
        "YouTube still requires age verification for this track with the configured cookies. \
         Use an account that has passed YouTube's age check, or pick another upload."
            .to_string()
    } else {
        "YouTube age-restricts this track and needs a signed-in account. Set \
         `cookies_from_browser` or `cookies_file` under [download] in config.toml \
         (see README) and try again."
            .to_string()
    })
}

#[allow(clippy::too_many_arguments)]
fn download_one(
    app: &AppHandle,
    tools: &mut Tools,
    yt_dlp_refreshed: &mut bool,
    track: &PlannedTrack,
    album_artist: &str,
    album_title: &str,
    tags: &AlbumTags,
    work_dir: &Path,
    dest: &Path,
    cover: Option<&Path>,
    lyrics: Option<&Lyrics>,
    audio: AudioFormat,
    cookies: &[String],
    cookies_configured: bool,
) -> Result<(), String> {
    // Per-track scratch space so stale files can never be reused.
    let scratch = work_dir.join(".tmp");
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).map_err(|e| format!("could not create temp dir: {e}"))?;

    let ffmpeg_dir = tools
        .ffmpeg
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));

    let query = format!("{} - {}", track.artist, track.title);
    let expected = track.length_ms.map(|ms| f64::from(ms) / 1000.0);

    // Compare several search hits instead of trusting the first one, which is
    // how a radio edit or a re-upload with commentary used to be downloaded.
    let target = match search_candidates(app, &tools.yt_dlp, &ffmpeg_dir, &query, cookies) {
        Ok(candidates) if candidates.is_empty() => {
            emit(
                app,
                "match",
                0,
                0,
                "No search results; trying a plain search.",
            );
            format!("ytsearch1:{query}")
        }
        Ok(candidates) => {
            match pick_candidate(&candidates, &track.artist, &track.title, expected) {
                Some(chosen) => {
                    let duration = chosen
                        .duration
                        .map(|secs| format!(", {}", format_duration(secs)))
                        .unwrap_or_default();
                    let channel = if chosen.channel.trim().is_empty() {
                        chosen.uploader.trim()
                    } else {
                        chosen.channel.trim()
                    };
                    let channel = if channel.is_empty() {
                        String::new()
                    } else {
                        format!(" — {channel}")
                    };
                    emit(
                        app,
                        "match",
                        0,
                        0,
                        format!("Using “{}”{channel}{duration}", chosen.title),
                    );
                    chosen.source_url()
                }
                None => {
                    let expected = expected
                        .map(|secs| format!(" ({})", format_duration(secs)))
                        .unwrap_or_default();
                    return Err(format!(
                        "No upload of “{}” matches the album version{expected}; \
                         every search hit was a preview, live version or re-upload.",
                        track.title
                    ));
                }
            }
        }
        Err(err) => {
            let reason = err.lines().next().unwrap_or("search failed");
            emit(
                app,
                "match",
                0,
                0,
                format!("Search failed ({reason}); trying a plain search."),
            );
            format!("ytsearch1:{query}")
        }
    };

    let mut output = run_yt_dlp(
        app,
        &tools.yt_dlp,
        &ffmpeg_dir,
        &target,
        &scratch,
        audio,
        cookies,
    )?;
    let mut raw = scratch.join(format!("track.{}", audio.extension()));

    // Retry a failed download a couple of times. YouTube's 403 ("unable to
    // download video data") is fatal to yt-dlp but usually means the stream URL
    // it extracted is stale or was denied; a new extraction gets a new URL.
    // The first failure of an album also checks for a yt-dlp update once, and
    // the retry happens even when that update fails (the reported stall).
    let mut attempt = 1;
    while (!output.status.success() || !raw.is_file()) && attempt < TRACK_ATTEMPTS {
        if let Some(message) = age_gate_message(&output.stderr, cookies_configured) {
            let _ = std::fs::remove_dir_all(&scratch);
            return Err(message);
        }
        attempt += 1;
        if !*yt_dlp_refreshed {
            *yt_dlp_refreshed = true;
            emit(
                app,
                "tools",
                0,
                0,
                "yt-dlp failed — checking for an update, then retrying the track…",
            );
            match tools::update_yt_dlp(app) {
                Ok(()) => {
                    if let Ok(fresh) = Tools::require() {
                        *tools = fresh;
                    }
                }
                Err(err) => emit(
                    app,
                    "tools",
                    0,
                    0,
                    format!("Update skipped ({err}); retrying the track anyway…"),
                ),
            }
        } else {
            // Give a rate-limited CDN a moment before asking for new URLs.
            std::thread::sleep(Duration::from_secs(2));
        }
        emit(
            app,
            "tools",
            0,
            0,
            format!("Retrying the track ({attempt}/{TRACK_ATTEMPTS})…"),
        );
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch).map_err(|e| format!("could not create temp dir: {e}"))?;
        output = run_yt_dlp(
            app,
            &tools.yt_dlp,
            &ffmpeg_dir,
            &target,
            &scratch,
            audio,
            cookies,
        )?;
        raw = scratch.join(format!("track.{}", audio.extension()));
    }

    if !output.status.success() || !raw.is_file() {
        let msg = tail(&output.stderr, 240);
        let _ = std::fs::remove_dir_all(&scratch);
        if let Some(message) = age_gate_message(&output.stderr, cookies_configured) {
            return Err(message);
        }
        return Err(if msg.is_empty() {
            "yt-dlp did not produce a file".to_string()
        } else {
            msg
        });
    }

    // Tag + attach artwork. Written to a temp file first so an interrupted run
    // never leaves a half-written track behind.
    let staging = dest.with_extension(format!("part.{}", audio.extension()));
    let mut cmd = hidden_command(&tools.ffmpeg);
    cmd.arg("-y")
        .arg("-loglevel")
        .arg("error")
        .arg("-i")
        .arg(&raw);

    // ffmpeg attaches the cover for most containers; Ogg needs a different
    // mechanism after tagging (see `embed_ogg_cover`). The folder's cover.jpg
    // is still written as a fallback for players that ignore embedded art.
    let embedded_cover = cover.filter(|_| audio.ffmpeg_embeds_cover());
    if let Some(cover) = embedded_cover {
        cmd.arg("-i").arg(cover);
    }

    cmd.arg("-map").arg("0:a");
    if embedded_cover.is_some() {
        cmd.arg("-map")
            .arg("1:v")
            .arg("-c:v")
            .arg("copy")
            .arg("-disposition:v")
            .arg("attached_pic");
    }

    cmd.arg("-c:a").arg("copy");

    // ID3 is MP3-only; Opus/Vorbis use Vorbis comments and MP4 uses its own
    // atoms, so ffmpeg must not be handed an ID3 option for those.
    if audio == AudioFormat::Mp3 {
        cmd.arg("-id3v2_version").arg("3");
    }

    // Basic fields ffmpeg writes reliably in every container. If the extra
    // lofty pass below ever fails, the file still carries usable core tags.
    add_tag(&mut cmd, audio, "title", Some(&track.title));
    add_tag(&mut cmd, audio, "artist", Some(&track.artist));
    add_tag(&mut cmd, audio, "album", Some(album_title));
    add_tag(&mut cmd, audio, "album_artist", Some(album_artist));

    // MP3/MP4 want `track=3/12`; Vorbis/FLAC use a separate total field.
    if audio.uses_combined_numbers() {
        add_tag(
            &mut cmd,
            audio,
            "track",
            Some(&format!("{}/{}", track.number, tags.track_total)),
        );
        add_tag(
            &mut cmd,
            audio,
            "disc",
            Some(&format!("{}/{}", track.disc, tags.disc_total)),
        );
    } else {
        add_tag(&mut cmd, audio, "track", Some(&track.number.to_string()));
        add_tag(
            &mut cmd,
            audio,
            "tracktotal",
            Some(&tags.track_total.to_string()),
        );
        add_tag(&mut cmd, audio, "disc", Some(&track.disc.to_string()));
        add_tag(
            &mut cmd,
            audio,
            "disctotal",
            Some(&tags.disc_total.to_string()),
        );
    }

    add_tag(&mut cmd, audio, "date", tags.date.as_deref());
    add_tag(&mut cmd, audio, "genre", tags.genre.as_deref());

    if audio.uses_vorbis_comments() {
        // Vorbis comments are the one container where ffmpeg writes every
        // canonical key correctly, including timed lyrics.
        add_tag(
            &mut cmd,
            audio,
            "albumartistsort",
            tags.album_artist_sort.as_deref(),
        );
        add_tag(&mut cmd, audio, "artistsort", track.artist_sort.as_deref());
        add_tag(
            &mut cmd,
            audio,
            "originaldate",
            tags.original_date.as_deref(),
        );
        add_tag(
            &mut cmd,
            audio,
            "originalyear",
            tags.original_date
                .as_deref()
                .and_then(|date| date.get(0..4)),
        );
        add_tag(&mut cmd, audio, "label", tags.label.as_deref());
        add_tag(
            &mut cmd,
            audio,
            "catalognumber",
            tags.catalog_number.as_deref(),
        );
        add_tag(&mut cmd, audio, "barcode", tags.barcode.as_deref());
        add_tag(&mut cmd, audio, "asin", tags.asin.as_deref());
        add_tag(&mut cmd, audio, "script", tags.script.as_deref());
        add_tag(&mut cmd, audio, "releasecountry", tags.country.as_deref());
        add_tag(&mut cmd, audio, "releasetype", tags.release_type.as_deref());
        add_tag(
            &mut cmd,
            audio,
            "releasestatus",
            tags.release_status.as_deref(),
        );
        add_tag(&mut cmd, audio, "language", tags.language.as_deref());
        add_tag(&mut cmd, audio, "media", track.media_format.as_deref());

        // MusicBrainz identifiers, so players and taggers can match the files
        // back to the exact release, recording and track.
        add_tag(
            &mut cmd,
            audio,
            "musicbrainz_albumid",
            Some(&tags.release_id),
        );
        add_tag(
            &mut cmd,
            audio,
            "musicbrainz_releasegroupid",
            tags.release_group_id.as_deref(),
        );
        add_tag(
            &mut cmd,
            audio,
            "musicbrainz_albumartistid",
            tags.album_artist_id.as_deref(),
        );
        add_tag(
            &mut cmd,
            audio,
            "musicbrainz_artistid",
            track.artist_id.as_deref(),
        );
        add_tag(
            &mut cmd,
            audio,
            "musicbrainz_trackid",
            track.recording_id.as_deref(),
        );
        add_tag(
            &mut cmd,
            audio,
            "musicbrainz_releasetrackid",
            track.track_id.as_deref(),
        );
        add_tag(&mut cmd, audio, "isrc", track.isrc.as_deref());

        // Lyrics: unsynchronised text in LYRICS (players show it directly),
        // timed LRC in SYNCHRONISEDLYRICS. When only timed text exists it also
        // goes into LYRICS so plain-text readers still have something to show.
        if let Some(lyrics) = lyrics {
            add_tag(
                &mut cmd,
                audio,
                "lyrics",
                lyrics.plain.as_deref().or(lyrics.synced.as_deref()),
            );
            add_tag(
                &mut cmd,
                audio,
                "synchronisedlyrics",
                lyrics.synced.as_deref(),
            );
        }
    } else if audio == AudioFormat::Mp3 {
        // Lofty has no mapping for these two, so let ffmpeg write them as the
        // standard `TXXX` descriptions Picard and beets understand.
        add_tag(&mut cmd, audio, "ASIN", tags.asin.as_deref());
        add_tag(
            &mut cmd,
            audio,
            "MusicBrainz Album Status",
            tags.release_status.as_deref(),
        );
    }

    if embedded_cover.is_some() {
        cmd.arg("-metadata:s:v")
            .arg("title=Album cover")
            .arg("-metadata:s:v")
            .arg("comment=Cover (front)");
    }

    let tag_output = cmd.arg(&staging).output();

    let _ = std::fs::remove_dir_all(&scratch);

    match tag_output {
        Ok(out) if out.status.success() && staging.is_file() => {
            replace_file(&staging, dest).map_err(|e| {
                let _ = std::fs::remove_file(&staging);
                format!("could not move file into place: {e}")
            })?;
            if !audio.uses_vorbis_comments() {
                // MP3/MP4 need lofty for standard MusicBrainz keys and, on
                // MP3, a real USLT frame. The audio is already safe on disk,
                // so a metadata failure must not discard the track.
                let _ = write_file_tags(dest, audio, track, tags, lyrics);
            } else if audio.supports_embedded_cover() && !audio.ffmpeg_embeds_cover() {
                // Opus/Vorbis: ffmpeg cannot write `METADATA_BLOCK_PICTURE`, so
                // lofty adds the base64 FLAC picture block Picard uses.
                if let Some(cover) = cover {
                    let _ = embed_ogg_cover(dest, cover);
                }
            }
            Ok(())
        }
        Ok(out) => {
            let _ = std::fs::remove_file(&staging);
            let msg = tail(&out.stderr, 240);
            Err(if msg.is_empty() {
                "ffmpeg failed to tag the file".to_string()
            } else {
                msg
            })
        }
        Err(e) => {
            let _ = std::fs::remove_file(&staging);
            Err(format!("could not run ffmpeg: {e}"))
        }
    }
}

/// Embed a front cover in an Ogg Opus/Vorbis file.
///
/// ffmpeg has no `METADATA_BLOCK_PICTURE` writer. The Vorbis-comment spec stores
/// album art exactly like FLAC does: a `METADATA_BLOCK_PICTURE` tag holding the
/// base64 of a FLAC `PICTURE` block (type, MIME type, description, dimensions
/// and the image bytes). `lofty` builds that block, so this matches what
/// MusicBrainz Picard and `mutagen` write.
fn embed_ogg_cover(path: &Path, cover: &Path) -> Result<(), String> {
    use lofty::config::WriteOptions;
    use lofty::picture::{Picture, PictureType};
    use lofty::prelude::{TagExt, TaggedFileExt};

    let data = std::fs::read(cover).map_err(|e| format!("could not read cover: {e}"))?;
    if data.is_empty() {
        return Err("cover image is empty".to_string());
    }

    let mime = cover_mime(&data);
    let picture = Picture::unchecked(data)
        .pic_type(PictureType::CoverFront)
        .mime_type(mime)
        .description("Cover (front)")
        .build();

    let mut file = lofty::read_from_path(path).map_err(|e| e.to_string())?;
    let tag = file
        .primary_tag_mut()
        .ok_or_else(|| "file has no tag to update".to_string())?;

    // Re-downloading into an existing folder must not stack duplicate art.
    tag.remove_picture_type(PictureType::CoverFront);
    tag.push_picture(picture);

    tag.save_to_path(path, WriteOptions::new())
        .map_err(|e| e.to_string())
}

/// Detect the cover's MIME type from its magic bytes.
///
/// Cover Art Archive mostly serves JPEG, but some releases use PNG. The FLAC
/// picture block needs a correct MIME string for players to show the art.
fn cover_mime(data: &[u8]) -> lofty::picture::MimeType {
    use lofty::picture::MimeType;

    if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        MimeType::Png
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        MimeType::Jpeg
    } else {
        // Unknown image, but the bytes still travel in the picture block.
        MimeType::from_str("application/octet-stream")
    }
}

/// Add the MusicBrainz fields ffmpeg drops (MP4) or writes under non-standard
/// names (MP3), plus a real `USLT` frame for MP3 lyrics.
///
/// ffmpeg already wrote the basic tags and the embedded cover, so this only
/// adds the extra keys and preserves everything that is already there.
fn write_file_tags(
    path: &Path,
    audio: AudioFormat,
    track: &PlannedTrack,
    tags: &AlbumTags,
    lyrics: Option<&Lyrics>,
) -> Result<(), String> {
    use lofty::config::WriteOptions;
    use lofty::prelude::{ItemKey, TagExt, TaggedFileExt};
    use lofty::tag::Tag;

    fn put(tag: &mut Tag, key: ItemKey, value: Option<&str>) {
        if let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) {
            tag.insert_text(key, value.to_string());
        }
    }

    let mut file = lofty::read_from_path(path).map_err(|e| e.to_string())?;
    let tag = file
        .primary_tag_mut()
        .ok_or_else(|| "file has no tag to update".to_string())?;

    put(
        tag,
        ItemKey::AlbumArtistSortOrder,
        tags.album_artist_sort.as_deref(),
    );
    put(
        tag,
        ItemKey::TrackArtistSortOrder,
        track.artist_sort.as_deref(),
    );
    put(
        tag,
        ItemKey::OriginalReleaseDate,
        tags.original_date.as_deref(),
    );
    put(tag, ItemKey::Label, tags.label.as_deref());
    put(tag, ItemKey::CatalogNumber, tags.catalog_number.as_deref());
    put(tag, ItemKey::Barcode, tags.barcode.as_deref());
    put(tag, ItemKey::Script, tags.script.as_deref());
    put(tag, ItemKey::Language, tags.language.as_deref());
    put(tag, ItemKey::ReleaseCountry, tags.country.as_deref());
    put(
        tag,
        ItemKey::MusicBrainzReleaseType,
        tags.release_type.as_deref(),
    );
    put(
        tag,
        ItemKey::OriginalMediaType,
        track.media_format.as_deref(),
    );

    put(tag, ItemKey::MusicBrainzReleaseId, Some(&tags.release_id));
    put(
        tag,
        ItemKey::MusicBrainzReleaseGroupId,
        tags.release_group_id.as_deref(),
    );
    put(
        tag,
        ItemKey::MusicBrainzReleaseArtistId,
        tags.album_artist_id.as_deref(),
    );
    put(
        tag,
        ItemKey::MusicBrainzArtistId,
        track.artist_id.as_deref(),
    );
    put(
        tag,
        ItemKey::MusicBrainzRecordingId,
        track.recording_id.as_deref(),
    );
    put(tag, ItemKey::MusicBrainzTrackId, track.track_id.as_deref());
    put(tag, ItemKey::Isrc, track.isrc.as_deref());

    if let Some(lyrics) = lyrics {
        put(
            tag,
            ItemKey::UnsyncLyrics,
            lyrics.plain.as_deref().or(lyrics.synced.as_deref()),
        );
    }

    let options = if audio == AudioFormat::Mp3 {
        WriteOptions::new().use_id3v23(true)
    } else {
        WriteOptions::new()
    };

    // `lofty` has no ItemKey for these two Picard fields, but MP4 stores them
    // as freeform `----:com.apple.iTunes:*` atoms. Rebuild the tag as an
    // `Ilst`, add them, and save that, so the file keeps the standard layout
    // instead of ffmpeg's non-standard numeric-atom fallback.
    if matches!(
        audio,
        AudioFormat::M4a | AudioFormat::Aac | AudioFormat::Alac
    ) {
        use lofty::mp4::{Atom, AtomData, AtomIdent, Ilst};
        let mut ilst: Ilst = tag.clone().into();
        let mut put_freeform = |name: &str, value: Option<&str>| {
            if let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) {
                ilst.insert(Atom::new(
                    AtomIdent::Freeform {
                        mean: std::borrow::Cow::Borrowed("com.apple.iTunes"),
                        name: std::borrow::Cow::Owned(name.to_string()),
                    },
                    AtomData::UTF8(value.to_string()),
                ));
            }
        };
        put_freeform("MusicBrainz Album Status", tags.release_status.as_deref());
        put_freeform("ASIN", tags.asin.as_deref());
        return ilst.save_to_path(path, options).map_err(|e| e.to_string());
    }

    tag.save_to_path(path, options).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_cover_mime_from_magic_bytes() {
        use lofty::picture::MimeType;

        assert_eq!(
            cover_mime(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
            MimeType::Png
        );
        assert_eq!(cover_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), MimeType::Jpeg);
        assert_eq!(
            cover_mime(b"not an image"),
            MimeType::Unknown("application/octet-stream".into())
        );
    }

    #[test]
    fn sanitizes_windows_forbidden_characters() {
        assert_eq!(sanitize_component("AC/DC: Live?"), "AC_DC_ Live_");
        assert_eq!(sanitize_component(r#"a<b>c|d"e\f*g"#), "a_b_c_d_e_f_g");
    }

    #[test]
    fn sanitize_trims_and_collapses() {
        assert_eq!(sanitize_component("  Album   Name  "), "Album Name");
        assert_eq!(sanitize_component("Album Name..."), "Album Name");
        assert_eq!(sanitize_component(""), "Unknown");
        assert_eq!(sanitize_component("   "), "Unknown");
    }

    #[test]
    fn sanitize_handles_reserved_device_names() {
        assert_eq!(sanitize_component("CON"), "CON_");
        assert_eq!(sanitize_component("com1"), "com1_");
        assert_eq!(sanitize_component("COM10"), "COM10");
        assert_eq!(sanitize_component("Console"), "Console");
    }

    #[test]
    fn sanitize_caps_length() {
        let long = "x".repeat(400);
        let out = sanitize_component(&long);
        assert_eq!(out.chars().count(), 120);
    }

    #[test]
    fn sanitize_strips_control_characters() {
        assert_eq!(sanitize_component("A\u{1}B\tC"), "A B C");
    }

    #[test]
    fn music_root_is_absolute_or_fallback() {
        // Should never be empty; on Windows it resolves to %USERPROFILE%\Music.
        assert!(!tools::music_root().display().to_string().is_empty());
    }

    fn planned_track(number: u32, title: &str) -> PlannedTrack {
        PlannedTrack {
            disc: 1,
            number,
            title: title.to_string(),
            artist: "Artist".to_string(),
            artist_id: None,
            artist_sort: None,
            recording_id: None,
            track_id: None,
            isrc: None,
            length_ms: None,
            media_format: None,
            multi_disc: false,
        }
    }

    #[test]
    fn existing_tracks_counts_only_the_chosen_format() {
        let dir = std::env::temp_dir().join(format!("da_existing_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let tracks = vec![planned_track(1, "First"), planned_track(2, "Second")];
        assert_eq!(existing_tracks(&tracks, &dir, AudioFormat::Opus), 0);

        std::fs::write(dir.join("1. First.opus"), b"x").unwrap();
        assert_eq!(existing_tracks(&tracks, &dir, AudioFormat::Opus), 1);

        // A file in another format is not the track this run would write.
        std::fs::write(dir.join("2. Second.mp3"), b"x").unwrap();
        assert_eq!(existing_tracks(&tracks, &dir, AudioFormat::Opus), 1);
        assert_eq!(existing_tracks(&tracks, &dir, AudioFormat::Mp3), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replace_file_swaps_an_existing_track() {
        let dir = std::env::temp_dir().join(format!("da_replace_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let dest = dir.join("1. First.opus");
        let staging = dir.join("1. First.part.opus");
        std::fs::write(&dest, b"old").unwrap();
        std::fs::write(&staging, b"new").unwrap();

        replace_file(&staging, &dest).unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        assert!(!staging.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn age_gate_is_detected_but_a_media_403_is_not() {
        let gate = b"ERROR: [youtube] abc: Sign in to confirm your age. This video may be inappropriate for some users. Use --cookies-from-browser or --cookies for the authentication.";
        let message = age_gate_message(gate, false).expect("age gate is recognised");
        assert!(message.contains("cookies_from_browser"), "{message}");
        assert!(!message.contains("Retrying"));

        let with_cookies = age_gate_message(gate, true).expect("age gate is recognised");
        assert!(
            with_cookies.contains("still requires age verification"),
            "{with_cookies}"
        );

        assert!(age_gate_message(
            b"ERROR: [youtube] abc: This video is age-restricted; some formats may be missing without authentication.",
            false
        )
        .is_some());

        // The media-host 403 is a stale/denied stream URL, not an age gate.
        assert!(age_gate_message(
            b"ERROR: unable to download video data: HTTP Error 403: Forbidden",
            false
        )
        .is_none());
    }

    #[test]
    fn finish_message_distinguishes_kept_from_written_tracks() {
        assert_eq!(finish_message(12, 12), "Finished — 12 file(s) written");
        assert_eq!(
            finish_message(0, 12),
            "Finished — no new files; 12 track(s) already present"
        );
        assert_eq!(
            finish_message(5, 12),
            "Finished — 5 file(s) written, 7 kept"
        );
    }

    #[test]
    #[ignore]
    fn e2e_opus_cover_roundtrip() {
        use lofty::picture::{MimeType, PictureType};
        use lofty::prelude::TaggedFileExt;

        let ffmpeg = tools::find_ffmpeg()
            .or_else(|| Some(PathBuf::from(r"C:\yt-dlp\ffmpeg.exe")).filter(|p| p.is_file()));
        let Some(ffmpeg) = ffmpeg else {
            return;
        };

        let dir = std::env::temp_dir().join("da_opus_cover_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let opus = dir.join("t.opus");
        let cover = dir.join("cover.png");

        let status = Command::new(&ffmpeg)
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-c:a",
                "libopus",
                opus.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(status.success());

        let status = Command::new(&ffmpeg)
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=64x64",
                "-frames:v",
                "1",
                "-update",
                "1",
                cover.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(status.success());

        embed_ogg_cover(&opus, &cover).unwrap();

        let file = lofty::read_from_path(&opus).unwrap();
        let tag = file.primary_tag().unwrap();
        let pictures = tag.pictures();
        assert_eq!(pictures.len(), 1);
        assert_eq!(pictures[0].pic_type(), PictureType::CoverFront);
        assert_eq!(pictures[0].mime_type(), Some(&MimeType::Png));
        assert_eq!(pictures[0].data(), std::fs::read(&cover).unwrap());
    }

    fn candidate(id: &str, title: &str, duration: f64, channel: &str, views: u64) -> Candidate {
        Candidate {
            id: id.into(),
            title: title.into(),
            duration: Some(duration),
            channel: channel.into(),
            uploader: channel.into(),
            view_count: views,
        }
    }

    #[test]
    fn cover_urls_prefer_high_resolution_release_art_then_release_group() {
        let urls = cover_urls("release-id", Some("group-id"));
        assert_eq!(
            urls,
            vec![
                "https://coverartarchive.org/release/release-id/front-1200",
                "https://coverartarchive.org/release/release-id/front",
                "https://coverartarchive.org/release-group/group-id/front-1200",
                "https://coverartarchive.org/release-group/group-id/front",
            ]
        );
        assert_eq!(cover_urls("release-id", None).len(), 2);
        assert_eq!(cover_urls("release-id", Some("  ")).len(), 2);
    }

    #[test]
    fn rejects_radio_edits_in_favour_of_the_album_track() {
        // The Sickness: the official music video is the 3:37 edit, the
        // official audio is the 4:39 album version.
        let hits = vec![
            candidate(
                "09LTT0xwdfw",
                "Disturbed - Down With The Sickness (Official Music Video) [HD UPGRADE]",
                218.0,
                "Disturbed",
                100_000_000,
            ),
            candidate(
                "aEx8XyOvmnM",
                "Disturbed - Down with the Sickness [Official Audio]",
                279.0,
                "Disturbed",
                5_000_000,
            ),
            candidate(
                "Y03H9uEzybc",
                "Disturbed - Down with the Sickness (Lyrics)",
                280.0,
                "MOSHPIT",
                1_000_000,
            ),
        ];

        let picked = pick_candidate(&hits, "Disturbed", "Down with the Sickness", Some(278.0));
        assert_eq!(picked.map(|c| c.id.as_str()), Some("aEx8XyOvmnM"));
    }

    #[test]
    fn official_upload_beats_music_video_and_lyric_reuploads() {
        // Observed live for "Inside the Fire": the 5:00 music video and the
        // lyric re-uploads sit above the 3:54 official upload in raw search
        // order. The ranking must still choose the official one.
        let hits = vec![
            candidate(
                "video",
                "Disturbed - Inside The Fire [Official Music Video]",
                300.0,
                "Disturbed",
                60_000_000,
            ),
            candidate(
                "lyrics1",
                "Disturbed - Inside The Fire HQ + Lyrics",
                233.0,
                "Pazi740",
                1_000_000,
            ),
            candidate(
                "official",
                "Disturbed - Inside The Fire (Amended Video)",
                234.0,
                "Disturbed",
                2_000_000,
            ),
            candidate(
                "lyrics2",
                "Inside the Fire - Disturbed Lyrics",
                233.0,
                "lyricsnow77",
                500_000,
            ),
            candidate(
                "lyrics3",
                "Disturbed - Inside the Fire | Lyrics",
                232.0,
                "riot wav",
                400_000,
            ),
        ];

        let picked = pick_candidate(&hits, "Disturbed", "Inside the Fire", Some(232.0));
        assert_eq!(picked.map(|c| c.id.as_str()), Some("official"));
    }

    #[test]
    fn prefers_official_channels_and_skips_live_or_cover_uploads() {
        let hits = vec![
            candidate(
                "live",
                "Disturbed - Indestructible (Live at Download)",
                232.0,
                "Festival Channel",
                9_000_000,
            ),
            candidate(
                "cover",
                "Indestructible - Disturbed (acoustic cover)",
                231.0,
                "Some Cover Artist",
                4_000_000,
            ),
            candidate(
                "topic",
                "Disturbed - Indestructible",
                231.0,
                "Disturbed - Topic",
                800_000,
            ),
        ];

        let picked = pick_candidate(&hits, "Disturbed", "Indestructible", Some(232.0));
        assert_eq!(picked.map(|c| c.id.as_str()), Some("topic"));
    }

    #[test]
    fn rejects_short_previews_when_the_album_length_is_known() {
        let hits = vec![candidate(
            "preview",
            "Disturbed - Inside the Fire (Album Preview)",
            30.0,
            "Disturbed",
            50_000,
        )];

        let picked = pick_candidate(&hits, "Disturbed", "Inside the Fire", Some(232.0));
        assert!(picked.is_none());
    }

    #[test]
    fn whole_word_signals_do_not_demote_song_titles() {
        // "live" must not match inside "alive" or "delivery".
        assert!(!contains_word("alive", "live"));
        assert!(!contains_word("delivery", "live"));
        assert!(contains_word("song (live)", "live"));
        assert!(contains_word("live at wembley", "live"));
    }
}
