//! Album download pipeline.
//!
//! MusicBrainz gives us a verified tracklist, then each track is fetched from
//! YouTube with `yt-dlp`, written in the configured format (Opus by default,
//! copied from YouTube's native stream), tagged with `ffmpeg` and saved to
//! `Music/<Album Artist>/<Album>/`.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::config::{AudioFormat, Settings};
use crate::lyrics::{self, Lyrics};
use crate::musicbrainz::{MusicBrainz, PlannedTrack};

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

/// External binaries required by the pipeline.
#[derive(Debug, Clone, Serialize)]
pub struct ToolStatus {
    pub yt_dlp: Option<String>,
    pub ffmpeg: Option<String>,
    pub music_dir: String,
    pub ready: bool,
}

#[derive(Debug, Clone)]
pub struct Tools {
    pub yt_dlp: PathBuf,
    pub ffmpeg: PathBuf,
}

fn exe_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{}.exe", name)
    } else {
        name.to_string()
    }
}

fn search_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join("yt-dlp"));
        dirs.push(home.join(".local").join("bin"));
    }
    #[cfg(windows)]
    {
        dirs.push(PathBuf::from(r"C:\yt-dlp"));
        dirs.push(PathBuf::from(r"C:\Program Files\yt-dlp"));
    }
    #[cfg(not(windows))]
    {
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/usr/bin"));
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
    }
    dirs
}

fn find_tool(env_var: &str, binary: &str) -> Option<PathBuf> {
    // 1. Explicit override.
    if let Ok(value) = std::env::var(env_var) {
        if !value.trim().is_empty() {
            let candidate = PathBuf::from(value.trim());
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let file = exe_name(binary);

    // 2. Next to the running executable (bundled sidecars).
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for candidate in [dir.join(&file), dir.join("bin").join(&file)] {
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    // 3. PATH.
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join(&file);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    // 4. Well-known install locations.
    for dir in search_dirs() {
        let candidate = dir.join(&file);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}

impl Tools {
    pub fn locate() -> ToolStatus {
        let yt_dlp = find_tool("YT_DLP_PATH", "yt-dlp");
        let ffmpeg = find_tool("FFMPEG_PATH", "ffmpeg");
        ToolStatus {
            ready: yt_dlp.is_some() && ffmpeg.is_some(),
            yt_dlp: yt_dlp.map(|p| p.display().to_string()),
            ffmpeg: ffmpeg.map(|p| p.display().to_string()),
            music_dir: music_root().display().to_string(),
        }
    }

    pub fn require() -> Result<Self, String> {
        let status = Self::locate();
        match (status.yt_dlp, status.ffmpeg) {
            (Some(yt_dlp), Some(ffmpeg)) => Ok(Self {
                yt_dlp: PathBuf::from(yt_dlp),
                ffmpeg: PathBuf::from(ffmpeg),
            }),
            (None, _) => Err(
                "yt-dlp was not found. Install it or set the YT_DLP_PATH environment variable."
                    .into(),
            ),
            (_, None) => Err(
                "ffmpeg was not found. Install it or set the FFMPEG_PATH environment variable."
                    .into(),
            ),
        }
    }
}

pub fn music_root() -> PathBuf {
    dirs::audio_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Music")))
        .unwrap_or_else(|| PathBuf::from("."))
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

#[cfg(windows)]
fn hidden_command(program: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[cfg(not(windows))]
fn hidden_command(program: &Path) -> Command {
    Command::new(program)
}

fn tail(text: &[u8], max: usize) -> String {
    let text = String::from_utf8_lossy(text);
    let trimmed = text.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let start = trimmed.chars().count().saturating_sub(max);
    trimmed.chars().skip(start).collect()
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
    album: String,
    cover_art: Option<bool>,
) -> Result<DownloadSummary, String> {
    emit(&app, "lookup", 0, 0, "Searching MusicBrainz…");

    let suggestions = mb
        .search_releases(&artist, &album)
        .await
        .map_err(|e| format!("MusicBrainz search failed: {e}"))?;

    let best = suggestions.into_iter().next().ok_or_else(|| {
        format!(
            "No release found on MusicBrainz for \"{}\" by \"{}\".",
            album, artist
        )
    })?;

    download_release(app, mb, best.id, cover_art).await
}

/// Download a release the caller has already chosen (an autocomplete pick, or
/// the best hit for a unified free-text query). Skips the second search.
pub async fn download_release(
    app: AppHandle,
    mb: MusicBrainz,
    mbid: String,
    cover_art: Option<bool>,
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

    emit(
        &app,
        "plan",
        tracks.len(),
        tracks.len(),
        format!("{} tracks found", tracks.len()),
    );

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
        )
    })
    .await
    .map_err(|e| format!("download worker crashed: {e}"))?;

    join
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
) -> Result<DownloadSummary, String> {
    let tools = Tools::require()?;
    let lyrics_client = if lyrics_enabled {
        lyrics::client()
    } else {
        None
    };

    let dest_dir = music_root()
        .join(sanitize_component(album_artist))
        .join(sanitize_component(album_title));
    std::fs::create_dir_all(&dest_dir)
        .map_err(|e| format!("Could not create {}: {e}", dest_dir.display()))?;

    // Album art (also embedded into every track).
    let cover_path = dest_dir.join("cover.jpg");
    let cover = if cover_art {
        fetch_cover(release_id, &cover_path)
    } else {
        None
    };
    if cover.is_some() {
        emit(app, "artwork", 0, tracks.len(), "Saved album artwork");
    }

    let total = tracks.len();
    let mut downloaded = 0usize;
    let mut failed: Vec<String> = Vec::new();

    for (index, track) in tracks.iter().enumerate() {
        emit(
            app,
            "track",
            index,
            total,
            format!("Downloading {}/{} — {}", index + 1, total, track.title),
        );

        let file_name = format!(
            "{}.{}",
            sanitize_component(&track.file_stem()),
            audio.extension()
        );
        let dest = dest_dir.join(&file_name);

        if dest.is_file() {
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
            &tools,
            track,
            album_artist,
            album_title,
            tags,
            &dest_dir,
            &dest,
            cover.as_deref(),
            track_lyrics.as_ref(),
            audio,
        ) {
            Ok(()) => {
                downloaded += 1;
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
        format!("Finished — {} file(s) written", downloaded),
    );

    Ok(DownloadSummary {
        album: album_title.to_string(),
        artist: album_artist.to_string(),
        destination: dest_dir.display().to_string(),
        downloaded,
        failed,
    })
}

fn fetch_cover(release_id: &str, target: &Path) -> Option<PathBuf> {
    if target.is_file() {
        return Some(target.to_path_buf());
    }

    let url = format!(
        "https://coverartarchive.org/release/{}/front-500",
        release_id
    );
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .user_agent("download-album/0.1.0 ( https://github.com/rayane/download-album )")
        .build()
        .ok()?;
    let resp = client.get(&url).send().ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = resp.bytes().ok()?;
    if bytes.len() < 1024 {
        return None;
    }
    std::fs::write(target, &bytes).ok()?;
    Some(target.to_path_buf())
}

#[allow(clippy::too_many_arguments)]
fn download_one(
    tools: &Tools,
    track: &PlannedTrack,
    album_artist: &str,
    album_title: &str,
    tags: &AlbumTags,
    work_dir: &Path,
    dest: &Path,
    cover: Option<&Path>,
    lyrics: Option<&Lyrics>,
    audio: AudioFormat,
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
    let mut yt_dlp = hidden_command(&tools.yt_dlp);
    yt_dlp
        .arg("--ignore-config")
        .arg("--no-playlist")
        .arg("--no-warnings")
        .arg("--no-progress")
        .arg("--no-mtime")
        .arg("--socket-timeout")
        .arg("20")
        .arg("--retries")
        .arg("3")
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
        yt_dlp
            .arg("--postprocessor-args")
            .arg("ExtractAudio:-b:a 512k -vbr on");
    }

    let output = yt_dlp
        .arg("--ffmpeg-location")
        .arg(&ffmpeg_dir)
        .arg("-o")
        .arg(scratch.join("track.%(ext)s"))
        .arg(format!("ytsearch1:{}", query))
        .output()
        .map_err(|e| format!("could not run yt-dlp: {e}"))?;

    let raw = scratch.join(format!("track.{}", audio.extension()));
    if !output.status.success() || !raw.is_file() {
        let msg = tail(&output.stderr, 240);
        let _ = std::fs::remove_dir_all(&scratch);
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
            std::fs::rename(&staging, dest).map_err(|e| {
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
        assert!(!music_root().display().to_string().is_empty());
    }

    #[test]
    fn missing_env_var_falls_through_to_none_for_bogus_tool() {
        assert!(find_tool(
            "DOWNLOAD_ALBUM_TEST_MISSING",
            "definitely-not-a-real-binary-xyz"
        )
        .is_none());
    }

    #[test]
    #[ignore]
    fn e2e_opus_cover_roundtrip() {
        use lofty::picture::{MimeType, PictureType};
        use lofty::prelude::TaggedFileExt;

        let ffmpeg = find_tool("FFMPEG", "ffmpeg")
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
}
