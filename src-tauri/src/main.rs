#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Mutex;

use tauri::command;
use tauri::State;

mod musicbrainz;
use musicbrainz::MusicBrainz;

/// Managed MusicBrainz client state.
struct MbState(Mutex<MusicBrainz>);

/// Autocomplete suggestions for albums as the user types.
#[command]
async fn search_albums(
    state: State<'_, MbState>,
    artist: String,
    album: String,
    limit: Option<u32>,
) -> Result<Vec<musicbrainz::ReleaseSuggestion>, String> {
    let mb = {
        let guard = state.0.lock().map_err(|e| e.to_string())?;
        guard.clone()
    };
    let limit = limit.unwrap_or(10);
    mb.search_releases(&artist, &album, limit)
        .await
        .map_err(|e| e.to_string())
}

/// Autocomplete suggestions for artists as the user types.
#[command]
async fn search_artists(
    state: State<'_, MbState>,
    query: String,
    limit: Option<u32>,
) -> Result<Vec<musicbrainz::ArtistSuggestion>, String> {
    let mb = {
        let guard = state.0.lock().map_err(|e| e.to_string())?;
        guard.clone()
    };
    let limit = limit.unwrap_or(10);
    mb.search_artists(&query, limit)
        .await
        .map_err(|e| e.to_string())
}

/// Fetch full release metadata (tracklist, etc.) by MusicBrainz MBID.
#[command]
async fn get_release_metadata(
    state: State<'_, MbState>,
    mbid: String,
) -> Result<musicbrainz::ReleaseMetadata, String> {
    let mb = {
        let guard = state.0.lock().map_err(|e| e.to_string())?;
        guard.clone()
    };
    let detail = mb.get_release(&mbid).await.map_err(|e| e.to_string())?;
    Ok(musicbrainz::ReleaseMetadata::from(detail))
}

/// Stub command: called from the frontend when the user clicks Download.
/// Replace the body with the real pipeline (yt-dlp -> verify -> lyrics -> tag -> write).
#[command]
async fn download_album(artist: String, album: String) -> Result<String, String> {
    if artist.trim().is_empty() || album.trim().is_empty() {
        return Err("Please enter both artist and album.".into());
    }

    let _ = artist;
    let _ = album;

    Ok(format!(
        "Stub: would download '{}' by '{}'. Backend not yet wired.",
        album, artist
    ))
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
        .manage(MbState(Mutex::new(MusicBrainz::default())))
        .invoke_handler(tauri::generate_handler![
            download_album,
            search_albums,
            search_artists,
            get_release_metadata,
            minimize_window,
            toggle_maximize_window,
            close_window
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
