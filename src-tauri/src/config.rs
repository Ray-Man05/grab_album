//! Runtime settings.
//!
//! `config.toml` next to this crate is compiled into the binary and forms the
//! baseline. A user copy at `<config dir>/grab-album/config.toml` is merged
//! over it key by key, so an override only has to mention what it changes.

use std::time::Duration;

use serde::{Deserialize, Serialize};

const EMBEDDED: &str = include_str!("../config.toml");

#[derive(Debug, Clone, Deserialize)]
pub struct Settings {
    pub search: SearchSettings,
    pub network: NetworkSettings,
    /// Optional so older user configs without a `[download]` table keep working.
    #[serde(default)]
    pub download: DownloadSettings,
    /// Optional so older user configs without a `[lyrics]` table keep working.
    #[serde(default)]
    pub lyrics: LyricsSettings,
    /// Optional so older user configs without a `[tools]` table keep working.
    #[serde(default)]
    pub tools: ToolsSettings,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ToolsSettings {
    /// Keep the app-managed `yt-dlp` current at startup.
    pub auto_update: bool,
    /// Download ffmpeg when it is not found on the system.
    pub auto_install_ffmpeg: bool,
    /// Hours between automatic yt-dlp checks.
    pub update_interval_hours: u64,
}

impl Default for ToolsSettings {
    fn default() -> Self {
        Self {
            auto_update: true,
            auto_install_ffmpeg: true,
            update_interval_hours: 24,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct LyricsSettings {
    /// Fetch lyrics from LRCLIB and embed them while tagging.
    pub enabled: bool,
}

impl Default for LyricsSettings {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct SearchSettings {
    /// Releases requested per query, before collapsing versions.
    pub fetch_limit: usize,
    /// Suggestions handed to the dropdown.
    pub max_results: usize,
    /// Albums returned when the query is an artist name (their discography).
    pub discography_limit: usize,
    /// Minimum MusicBrainz relevance score (0-100).
    pub min_score: i32,
    /// Release types to accept, e.g. ["album"].
    pub primary_types: Vec<String>,
    /// Release statuses to accept, e.g. ["official"].
    pub statuses: Vec<String>,
    /// Country codes that win when one album has several pressings.
    pub preferred_countries: Vec<String>,
    pub debounce_ms: u64,
    pub min_chars: usize,
    pub cache_ttl_secs: u64,
    /// Attempts for an interactive search (downloads use `network.max_attempts`).
    pub attempts: usize,
    /// Ceiling for one interactive search, retries included.
    pub deadline_secs: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NetworkSettings {
    pub min_interval_ms: u64,
    pub timeout_secs: u64,
    pub max_attempts: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DownloadSettings {
    /// Audio codec/container name passed to yt-dlp, e.g. `opus` or `mp3`.
    pub format: String,
    /// Fetch and embed the album cover.
    #[serde(default = "default_true")]
    pub cover_art: bool,
    /// Netscape-format `cookies.txt` for age-restricted tracks.
    #[serde(default)]
    pub cookies_file: String,
    /// Browser to read YouTube cookies from, e.g. `firefox`.
    #[serde(default)]
    pub cookies_from_browser: String,
}

fn default_true() -> bool {
    true
}

impl Default for DownloadSettings {
    fn default() -> Self {
        Self {
            format: AudioFormat::Opus.yt_dlp_name().to_string(),
            cover_art: true,
            cookies_file: String::new(),
            cookies_from_browser: String::new(),
        }
    }
}

impl DownloadSettings {
    pub fn audio_format(&self) -> AudioFormat {
        AudioFormat::parse(&self.format)
    }

    /// yt-dlp arguments for a signed-in YouTube session, or an empty list when
    /// the user has not configured cookies.
    ///
    /// Age-restricted uploads need this. Nothing reads browser cookies unless
    /// the user sets one of the two keys.
    pub fn cookies_args(&self) -> Result<Vec<String>, String> {
        let file = self.cookies_file.trim();
        if !file.is_empty() {
            let path = std::path::PathBuf::from(file);
            if !path.is_file() {
                return Err(format!(
                    "download.cookies_file does not exist: {}",
                    path.display()
                ));
            }
            return Ok(vec![
                "--cookies".to_string(),
                path.to_string_lossy().into_owned(),
            ]);
        }

        let browser = self.cookies_from_browser.trim();
        if !browser.is_empty() {
            return Ok(vec![
                "--cookies-from-browser".to_string(),
                browser.to_string(),
            ]);
        }

        Ok(Vec::new())
    }
}

/// Output audio format.
///
/// Opus is the default because YouTube serves Opus natively: yt-dlp can copy
/// that stream into an `.opus` file without re-encoding, which is the highest
/// quality the source allows. Any other format re-encodes and loses quality.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFormat {
    Opus,
    Mp3,
    M4a,
    Aac,
    Alac,
    Flac,
    Vorbis,
    Wav,
}

impl AudioFormat {
    /// Parse a user-facing format name, falling back to Opus for unknown input.
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "mp3" => Self::Mp3,
            "m4a" => Self::M4a,
            "aac" => Self::Aac,
            "alac" => Self::Alac,
            "flac" => Self::Flac,
            "vorbis" | "ogg" => Self::Vorbis,
            "wav" => Self::Wav,
            _ => Self::Opus,
        }
    }

    /// Name accepted by yt-dlp's `--audio-format`.
    pub fn yt_dlp_name(self) -> &'static str {
        match self {
            Self::Opus => "opus",
            Self::Mp3 => "mp3",
            Self::M4a => "m4a",
            Self::Aac => "aac",
            Self::Alac => "alac",
            Self::Flac => "flac",
            Self::Vorbis => "vorbis",
            Self::Wav => "wav",
        }
    }

    /// Extension yt-dlp writes after extracting the audio.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Opus => "opus",
            Self::Mp3 => "mp3",
            Self::M4a | Self::Aac | Self::Alac => "m4a",
            Self::Flac => "flac",
            Self::Vorbis => "ogg",
            Self::Wav => "wav",
        }
    }

    /// Whether the source stream can be copied instead of transcoded.
    pub fn is_opus(self) -> bool {
        matches!(self, Self::Opus)
    }

    /// Whether the container wants `track=3/12` instead of separate total tags.
    pub fn uses_combined_numbers(self) -> bool {
        matches!(self, Self::Mp3 | Self::M4a | Self::Aac | Self::Alac)
    }

    /// Whether the container stores Vorbis comments, whose canonical field
    /// names are uppercase and have no underscore (`ALBUMARTIST`,
    /// `TRACKNUMBER`, `MUSICBRAINZ_ALBUMID`, …).
    pub fn uses_vorbis_comments(self) -> bool {
        matches!(self, Self::Opus | Self::Vorbis | Self::Flac)
    }

    /// Whether the container can carry an embedded front cover at all.
    ///
    /// Ogg (Opus/Vorbis) is included: the cover is stored as a base64 FLAC
    /// `PICTURE` block in `METADATA_BLOCK_PICTURE`, the same way Picard does it.
    pub fn supports_embedded_cover(self) -> bool {
        matches!(
            self,
            Self::Mp3 | Self::M4a | Self::Aac | Self::Alac | Self::Flac | Self::Opus | Self::Vorbis
        )
    }

    /// Whether ffmpeg itself can attach the front cover while tagging.
    ///
    /// ffmpeg has no `METADATA_BLOCK_PICTURE` writer, so Ogg covers are added
    /// afterwards by `download::embed_ogg_cover` instead.
    pub fn ffmpeg_embeds_cover(self) -> bool {
        matches!(
            self,
            Self::Mp3 | Self::M4a | Self::Aac | Self::Alac | Self::Flac
        )
    }
}

/// The subset of `[search]` the frontend needs.
#[derive(Debug, Clone, Serialize)]
pub struct UiSettings {
    pub debounce_ms: u64,
    pub min_chars: usize,
    pub max_results: usize,
}

impl Settings {
    /// Embedded defaults merged with the optional user override.
    pub fn load() -> Result<Self, String> {
        let mut value: toml::Value =
            toml::from_str(EMBEDDED).map_err(|e| format!("embedded config.toml: {e}"))?;

        if let Some(path) = user_config_path() {
            if path.is_file() {
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("could not read {}: {e}", path.display()))?;
                let over: toml::Value = toml::from_str(&text)
                    .map_err(|e| format!("{} is not valid TOML: {e}", path.display()))?;
                value = merge(value, over);
            }
        }

        let settings: Settings = value
            .try_into()
            .map_err(|e| format!("invalid configuration: {e}"))?;
        Ok(settings.sanitized())
    }

    /// Never let a broken file take the app down: fall back to the defaults.
    pub fn load_or_default() -> Self {
        Self::load().unwrap_or_else(|err| {
            eprintln!("using embedded settings: {err}");
            Self::embedded().expect("embedded config.toml must be valid")
        })
    }

    /// Compiled-in defaults, without the user override.
    pub fn embedded() -> Result<Self, String> {
        toml::from_str(EMBEDDED).map_err(|e| format!("embedded config.toml: {e}"))
    }

    fn sanitized(mut self) -> Self {
        let s = &mut self.search;
        s.fetch_limit = s.fetch_limit.clamp(1, 100);
        s.max_results = s.max_results.clamp(1, 25);
        s.discography_limit = s.discography_limit.clamp(1, 100);
        s.min_score = s.min_score.clamp(0, 100);
        s.debounce_ms = s.debounce_ms.clamp(0, 2_000);
        s.min_chars = s.min_chars.clamp(1, 10);
        s.cache_ttl_secs = s.cache_ttl_secs.clamp(0, 86_400);
        s.attempts = s.attempts.clamp(1, 10);
        s.deadline_secs = s.deadline_secs.clamp(1, 30);
        s.primary_types = clean_values(std::mem::take(&mut s.primary_types), Clean::Lower);
        s.statuses = clean_values(std::mem::take(&mut s.statuses), Clean::Lower);
        s.preferred_countries =
            clean_values(std::mem::take(&mut s.preferred_countries), Clean::Upper);

        let n = &mut self.network;
        // MusicBrainz's limit is one request per second; never go below it.
        n.min_interval_ms = n.min_interval_ms.max(1_000);
        n.timeout_secs = n.timeout_secs.clamp(1, 120);
        n.max_attempts = n.max_attempts.clamp(1, 10);

        self.download.format = self.download.audio_format().yt_dlp_name().to_string();
        self.download.cookies_file = self.download.cookies_file.trim().to_string();
        self.download.cookies_from_browser = self.download.cookies_from_browser.trim().to_string();

        self.tools.update_interval_hours = self.tools.update_interval_hours.clamp(1, 720);
        self
    }
}

impl SearchSettings {
    pub fn cache_ttl(&self) -> Duration {
        Duration::from_secs(self.cache_ttl_secs)
    }

    pub fn ui(&self) -> UiSettings {
        UiSettings {
            debounce_ms: self.debounce_ms,
            min_chars: self.min_chars,
            max_results: self.max_results,
        }
    }
}

impl NetworkSettings {
    pub fn min_interval(&self) -> Duration {
        Duration::from_millis(self.min_interval_ms)
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs)
    }
}

enum Clean {
    Lower,
    Upper,
}

/// Keep only safe tokens (letters, digits, `-`, `_`) so values can never inject
/// Lucene syntax, and normalise casing for the field they feed.
fn clean_values(values: Vec<String>, case: Clean) -> Vec<String> {
    values
        .into_iter()
        .filter_map(|value| {
            let trimmed = value.trim();
            let safe = !trimmed.is_empty()
                && trimmed
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            if !safe {
                return None;
            }
            Some(match case {
                Clean::Lower => trimmed.to_ascii_lowercase(),
                Clean::Upper => trimmed.to_ascii_uppercase(),
            })
        })
        .collect()
}

fn user_config_path() -> Option<std::path::PathBuf> {
    dirs::config_dir().map(|dir| dir.join("grab-album").join("config.toml"))
}

/// Recursively overlay `over` on `base`; tables merge, everything else replaces.
fn merge(base: toml::Value, over: toml::Value) -> toml::Value {
    match (base, over) {
        (toml::Value::Table(mut base), toml::Value::Table(over)) => {
            for (key, value) in over {
                let merged = match base.remove(&key) {
                    Some(existing) => merge(existing, value),
                    None => value,
                };
                base.insert(key, merged);
            }
            toml::Value::Table(base)
        }
        (_, over) => over,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_config_parses_with_expected_values() {
        let settings: Settings = toml::from_str(EMBEDDED).expect("embedded config parses");
        assert_eq!(settings.search.primary_types, ["album"]);
        assert_eq!(
            settings.search.preferred_countries,
            ["US", "GB", "XW", "XE"]
        );
        assert!(settings.search.max_results <= settings.search.fetch_limit);
        assert_eq!(settings.search.discography_limit, 100);
        assert!(settings.network.min_interval_ms >= 1_000);
        assert_eq!(settings.download.format, "opus");
        assert!(settings.lyrics.enabled);
        assert!(settings.tools.auto_update);
        assert!(settings.tools.auto_install_ffmpeg);
        assert_eq!(settings.tools.update_interval_hours, 24);
    }

    #[test]
    fn missing_tools_table_uses_auto_setup_defaults() {
        let mut base: toml::Value = toml::from_str(EMBEDDED).unwrap();
        base.as_table_mut().unwrap().remove("tools");
        let settings: Settings = base.try_into().unwrap();
        assert!(settings.tools.auto_update);
        assert!(settings.tools.auto_install_ffmpeg);
        assert_eq!(settings.tools.update_interval_hours, 24);
    }

    #[test]
    fn tool_update_interval_is_clamped() {
        let mut settings: Settings = toml::from_str(EMBEDDED).unwrap();
        settings.tools.update_interval_hours = 0;
        assert_eq!(settings.clone().sanitized().tools.update_interval_hours, 1);
        settings.tools.update_interval_hours = 100_000;
        assert_eq!(settings.sanitized().tools.update_interval_hours, 720);
    }

    #[test]
    fn missing_lyrics_table_defaults_to_enabled() {
        let mut base: toml::Value = toml::from_str(EMBEDDED).unwrap();
        base.as_table_mut().unwrap().remove("lyrics");
        let settings: Settings = base.try_into().unwrap();
        assert!(settings.lyrics.enabled);
    }

    #[test]
    fn empty_lyrics_table_defaults_to_enabled() {
        let mut base: toml::Value = toml::from_str(EMBEDDED).unwrap();
        base.as_table_mut()
            .unwrap()
            .insert("lyrics".into(), toml::Value::Table(toml::Table::new()));
        let settings: Settings = base.try_into().unwrap();
        assert!(settings.lyrics.enabled);
    }

    #[test]
    fn download_format_is_normalised_and_invalid_values_fall_back_to_opus() {
        let mut settings: Settings = toml::from_str(EMBEDDED).unwrap();

        settings.download.format = "MP3".into();
        assert_eq!(settings.clone().sanitized().download.format, "mp3");

        settings.download.format = "ogg".into();
        assert_eq!(settings.clone().sanitized().download.format, "vorbis");

        settings.download.format = "not-a-format".into();
        assert_eq!(settings.sanitized().download.format, "opus");
    }

    #[test]
    fn audio_format_maps_to_yt_dlp_name_and_extension() {
        assert_eq!(AudioFormat::parse("opus").extension(), "opus");
        assert_eq!(AudioFormat::parse("vorbis").extension(), "ogg");
        assert_eq!(AudioFormat::parse("aac").extension(), "m4a");
        assert_eq!(AudioFormat::parse("alac").extension(), "m4a");
        assert_eq!(AudioFormat::parse("flac").yt_dlp_name(), "flac");
        assert!(AudioFormat::parse("opus").is_opus());
        assert!(!AudioFormat::parse("mp3").is_opus());
        assert!(AudioFormat::parse("opus").supports_embedded_cover());
        assert!(AudioFormat::parse("vorbis").supports_embedded_cover());
        assert!(AudioFormat::parse("mp3").supports_embedded_cover());
        assert!(AudioFormat::parse("flac").supports_embedded_cover());
        assert!(!AudioFormat::parse("wav").supports_embedded_cover());

        // ffmpeg can only write covers for the non-Ogg containers.
        assert!(!AudioFormat::parse("opus").ffmpeg_embeds_cover());
        assert!(!AudioFormat::parse("vorbis").ffmpeg_embeds_cover());
        assert!(AudioFormat::parse("mp3").ffmpeg_embeds_cover());
        assert!(AudioFormat::parse("flac").ffmpeg_embeds_cover());
    }

    #[test]
    fn missing_download_table_defaults_to_opus() {
        let mut base: toml::Value = toml::from_str(EMBEDDED).unwrap();
        base.as_table_mut().unwrap().remove("download");
        let settings: Settings = base.try_into().unwrap();
        assert_eq!(settings.download.audio_format(), AudioFormat::Opus);
        assert!(settings.download.cover_art);
    }

    #[test]
    fn cookies_are_opt_in_and_prefer_the_file() {
        let mut settings: Settings = toml::from_str(EMBEDDED).unwrap();
        assert!(settings.download.cookies_args().unwrap().is_empty());

        settings.download.cookies_file = "   ".into();
        assert!(settings.download.cookies_args().unwrap().is_empty());

        settings.download.cookies_file = "C:\\does\\not\\exist\\cookies.txt".into();
        let err = settings.download.cookies_args().unwrap_err();
        assert!(err.contains("does not exist"), "{err}");

        let file = std::env::temp_dir().join(format!("da_cookies_{}.txt", std::process::id()));
        std::fs::write(&file, "# Netscape HTTP Cookie File\n").unwrap();
        settings.download.cookies_file = format!("  {}  ", file.display());
        let settings = settings.sanitized();
        let args = settings.download.cookies_args().unwrap();
        assert_eq!(args[0], "--cookies");
        assert_eq!(args[1], file.to_string_lossy().to_string());
        let _ = std::fs::remove_file(&file);

        let mut settings: Settings = toml::from_str(EMBEDDED).unwrap();
        settings.download.cookies_from_browser = " firefox ".into();
        let settings = settings.sanitized();
        assert_eq!(
            settings.download.cookies_args().unwrap(),
            vec!["--cookies-from-browser".to_string(), "firefox".to_string()]
        );
    }

    #[test]
    fn cover_art_is_optional_and_can_be_disabled() {
        // Older user configs have a `[download]` table without `cover_art`.
        let mut base: toml::Value = toml::from_str(EMBEDDED).unwrap();
        base["download"].as_table_mut().unwrap().remove("cover_art");
        let settings: Settings = base.try_into().unwrap();
        assert!(settings.download.cover_art);

        let mut base: toml::Value = toml::from_str(EMBEDDED).unwrap();
        base["download"]
            .as_table_mut()
            .unwrap()
            .insert("cover_art".into(), toml::Value::Boolean(false));
        let settings: Settings = base.try_into().unwrap();
        assert!(!settings.download.cover_art);
    }

    #[test]
    fn user_values_merge_key_by_key() {
        let base: toml::Value = toml::from_str(EMBEDDED).unwrap();
        let over: toml::Value = toml::from_str(
            r#"
            [search]
            max_results = 3
            "#,
        )
        .unwrap();

        let merged: Settings = merge(base, over).try_into().unwrap();

        assert_eq!(merged.search.max_results, 3);
        // Untouched keys keep their embedded values.
        assert_eq!(merged.search.fetch_limit, 40);
        assert_eq!(merged.network.min_interval_ms, 1_100);
    }

    #[test]
    fn merge_replaces_arrays_instead_of_appending() {
        let base: toml::Value = toml::from_str(EMBEDDED).unwrap();
        let over: toml::Value = toml::from_str(
            r#"
            [search]
            preferred_countries = ["DE"]
            "#,
        )
        .unwrap();

        let merged: Settings = merge(base, over).try_into().unwrap();
        assert_eq!(merged.search.preferred_countries, ["DE"]);
    }

    #[test]
    fn sanitize_clamps_and_normalises() {
        let mut settings: Settings = toml::from_str(EMBEDDED).unwrap();
        settings.search.fetch_limit = 900;
        settings.search.max_results = 500;
        settings.search.discography_limit = 9000;
        settings.search.min_chars = 0;
        settings.search.attempts = 0;
        settings.search.deadline_secs = 0;
        settings.search.primary_types = vec![" Album ".into(), "sing le".into()];
        settings.search.preferred_countries = vec!["us".into(), "gb".into()];
        settings.network.min_interval_ms = 5;

        let settings = settings.sanitized();

        assert_eq!(settings.search.fetch_limit, 100);
        assert_eq!(settings.search.max_results, 25);
        assert_eq!(settings.search.discography_limit, 100);
        assert_eq!(settings.search.min_chars, 1);
        assert_eq!(settings.search.attempts, 1);
        assert_eq!(settings.search.deadline_secs, 1);
        assert_eq!(settings.search.primary_types, ["album"]);
        assert_eq!(settings.search.preferred_countries, ["US", "GB"]);
        assert_eq!(settings.network.min_interval_ms, 1_000);
    }

    #[test]
    fn missing_section_is_an_error_for_load_but_not_for_overrides() {
        let broken: Result<Settings, _> = toml::from_str("[search]\nmax_results = 4\n");
        assert!(broken.is_err(), "a missing [network] table must be caught");
    }
}
