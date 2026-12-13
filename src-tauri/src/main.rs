#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Mutex;

use tauri::command;
use tauri::{AppHandle, State};

mod config;
mod download;
mod lyrics;
mod musicbrainz;
mod tools;

use config::{Settings, UiSettings};

use download::DownloadSummary;
use musicbrainz::{ArtistSuggestion, MusicBrainz, ReleaseMetadata, ReleaseSuggestion};
use tools::ToolStatus;

/// Managed MusicBrainz client state.
struct MbState(Mutex<MusicBrainz>);

/// Clone the HTTP client out of the shared state so the mutex guard is never
/// held across an `.await` (`MutexGuard` is not `Send`).
fn client(state: &State<'_, MbState>) -> Result<MusicBrainz, String> {
    let guard = state.0.lock().map_err(|e| e.to_string())?;
    Ok(guard.clone())
}

/// Download-related defaults the frontend needs for its settings UI.
#[derive(serde::Serialize)]
struct DownloadConfig {
    cover_art: bool,
}

/// Default cover-art choice from the config file.
#[command]
fn download_config() -> DownloadConfig {
    let settings = Settings::load_or_default();
    DownloadConfig {
        cover_art: settings.download.cover_art,
    }
}

/// Autocomplete suggestions for albums as the user types.
#[command]
async fn search_albums(
    state: State<'_, MbState>,
    artist: String,
    artist_id: Option<String>,
    album: String,
) -> Result<Vec<ReleaseSuggestion>, String> {
    let mb = client(&state)?;
    mb.search_releases(&artist, artist_id.as_deref(), &album)
        .await
        .map_err(|e| format!("MusicBrainz search failed: {e}"))
}

/// Autocomplete for the single field: the query may contain both artist and
/// album, and results are ranked by MusicBrainz relevance.
#[command]
async fn search_albums_combined(
    state: State<'_, MbState>,
    query: String,
) -> Result<Vec<ReleaseSuggestion>, String> {
    let mb = client(&state)?;
    mb.search_releases_combined(&query)
        .await
        .map_err(|e| format!("MusicBrainz search failed: {e}"))
}

/// Autocomplete suggestions for artists as the user types.
#[command]
async fn search_artists(
    state: State<'_, MbState>,
    query: String,
) -> Result<Vec<ArtistSuggestion>, String> {
    let mb = client(&state)?;
    mb.search_artists(&query)
        .await
        .map_err(|e| format!("MusicBrainz search failed: {e}"))
}

/// Debounce/length limits the frontend should use, from `config.toml`.
#[command]
fn search_config(state: State<'_, MbState>) -> Result<UiSettings, String> {
    Ok(client(&state)?.ui_settings())
}

/// Fetch full release metadata (tracklist, etc.) by MusicBrainz MBID.
#[command]
async fn get_release_metadata(
    state: State<'_, MbState>,
    mbid: String,
) -> Result<ReleaseMetadata, String> {
    let mb = client(&state)?;
    let detail = mb
        .get_release(&mbid)
        .await
        .map_err(|e| format!("Could not load release: {e}"))?;
    Ok(ReleaseMetadata::from(detail))
}

/// Look the album up on MusicBrainz and download every track from YouTube.
#[command]
async fn download_album(
    app: AppHandle,
    state: State<'_, MbState>,
    artist: String,
    artist_id: Option<String>,
    album: String,
    cover_art: Option<bool>,
    overwrite: Option<bool>,
) -> Result<DownloadSummary, String> {
    let artist = artist.trim().to_string();
    let album = album.trim().to_string();
    if artist.is_empty() || album.is_empty() {
        return Err("Please enter both an artist and an album.".into());
    }
    let mb = client(&state)?;
    download::download(app, mb, artist, artist_id, album, cover_art, overwrite).await
}

/// Download an album the UI already picked from the unified dropdown.
#[command]
async fn download_album_group(
    app: AppHandle,
    state: State<'_, MbState>,
    mbid: String,
    release_id: Option<String>,
    cover_art: Option<bool>,
    overwrite: Option<bool>,
) -> Result<DownloadSummary, String> {
    let mbid = mbid.trim().to_string();
    if mbid.is_empty() {
        return Err("No album selected.".into());
    }
    let mb = client(&state)?;
    // Edition rows already point at the pressing to fetch; otherwise resolve
    // the pressing for the chosen album.
    match release_id
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
    {
        Some(release_id) => {
            download::download_release(app, mb, release_id, cover_art, overwrite).await
        }
        None => download::download_release_group(app, mb, mbid, cover_art, overwrite).await,
    }
}

/// Resolve a free-text artist/album query, then download the best match.
#[command]
async fn download_album_combined(
    app: AppHandle,
    state: State<'_, MbState>,
    query: String,
    cover_art: Option<bool>,
    overwrite: Option<bool>,
) -> Result<DownloadSummary, String> {
    let query = query.trim().to_string();
    if query.is_empty() {
        return Err("Enter an artist and album.".into());
    }
    let mb = client(&state)?;
    let best = mb.choose_combined_target(&query).await?;
    match best.release_id {
        Some(release_id) => {
            download::download_release(app, mb, release_id, cover_art, overwrite).await
        }
        None => download::download_release_group(app, mb, best.id, cover_art, overwrite).await,
    }
}

/// Report whether yt-dlp/ffmpeg were found, for the UI status line.
#[command]
fn check_environment() -> ToolStatus {
    tools::Tools::locate()
}

/// Install anything missing and keep the managed yt-dlp current. Called at
/// startup and again when the user clicks the tool status in the footer to
/// retry a failed download.
#[command]
async fn prepare_tools(app: AppHandle) -> Result<ToolStatus, String> {
    tauri::async_runtime::spawn_blocking(move || tools::prepare(&app))
        .await
        .map_err(|e| format!("tool setup crashed: {e}"))
}

/// Force a yt-dlp update (the Settings button, and the retry path after a
/// failed download).
#[command]
async fn update_yt_dlp(app: AppHandle) -> Result<ToolStatus, String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<ToolStatus, String> {
        tools::update_yt_dlp(&app)?;
        Ok(tools::Tools::locate())
    })
    .await
    .map_err(|e| format!("yt-dlp update crashed: {e}"))?
}

/// Details about a newer app release, if one is published.
#[derive(serde::Serialize)]
struct AppUpdateInfo {
    available: bool,
    current_version: String,
    version: Option<String>,
    notes: Option<String>,
}

/// Current app version, shown in the settings panel.
#[command]
fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

/// Ask the updater endpoint whether a newer signed release exists.
#[command]
async fn check_app_update(app: AppHandle) -> Result<AppUpdateInfo, String> {
    use tauri_plugin_updater::UpdaterExt;

    let current_version = app.package_info().version.to_string();
    let update = app
        .updater()
        .map_err(|e| format!("updater unavailable: {e}"))?
        .check()
        .await
        .map_err(|e| format!("could not check for updates: {e}"))?;

    Ok(match update {
        Some(update) => AppUpdateInfo {
            available: true,
            current_version,
            version: Some(update.version.clone()),
            notes: update.body.clone(),
        },
        None => AppUpdateInfo {
            available: false,
            current_version,
            version: None,
            notes: None,
        },
    })
}

/// Download and install the pending update, then relaunch the app.
#[command]
async fn install_app_update(app: AppHandle) -> Result<(), String> {
    use tauri_plugin_updater::UpdaterExt;

    let update = app
        .updater()
        .map_err(|e| format!("updater unavailable: {e}"))?
        .check()
        .await
        .map_err(|e| format!("could not check for updates: {e}"))?
        .ok_or_else(|| "No update is available.".to_string())?;

    update
        .download_and_install(|_chunk, _total| {}, || {})
        .await
        .map_err(|e| format!("could not install the update: {e}"))?;

    app.restart()
}

/// Reveal a downloaded album folder in the system file manager.
#[command]
fn open_folder(path: String) -> Result<(), String> {
    let path = PathBuf::from(path);
    if !path.exists() {
        return Err("That folder does not exist yet.".into());
    }

    #[cfg(windows)]
    {
        std::process::Command::new("explorer")
            .arg(&path)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&path)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&path)
            .spawn()
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}

/// Minimize the application window.
#[command]
fn minimize_window(window: tauri::Window) {
    let _ = window.minimize();
}

/// Toggle maximize / restore the application window.
#[command]
fn toggle_maximize_window(window: tauri::Window) {
    if window.is_maximized().unwrap_or(false) {
        let _ = window.unmaximize();
    } else {
        let _ = window.maximize();
    }
}

/// Close the application window.
#[command]
fn close_window(window: tauri::Window) {
    let _ = window.close();
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(MbState(Mutex::new(MusicBrainz::default())))
        .invoke_handler(tauri::generate_handler![
            check_environment,
            prepare_tools,
            update_yt_dlp,
            app_version,
            check_app_update,
            install_app_update,
            open_folder,
            download_album,
            download_album_group,
            download_album_combined,
            search_albums,
            search_albums_combined,
            search_artists,
            search_config,
            download_config,
            get_release_metadata,
            minimize_window,
            toggle_maximize_window,
            close_window
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
