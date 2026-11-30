#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use tauri::command;

/// Stub command: called from the frontend when the user clicks Download.
/// Replace the body with the real pipeline (yt-dlp -> verify -> lyrics -> tag -> write).
#[command]
async fn download_album(artist: String, album: String) -> Result<String, String> {
    if artist.trim().is_empty() || album.trim().is_empty() {
        return Err("Please enter both artist and album.".into());
    }

    // TODO: wire up the real backend here:
    // 1. Search YouTube via yt-dlp sidecar
    // 2. Download audio to a temp dir
    // 3. Cross-reference tracklist with MusicBrainz
    // 4. Fetch + embed lyrics (lrclib / etc.)
    // 5. Tag with lofty/mutagen-equivalent
    // 6. Write to Music/<Artist>/<Album>/
    // Stream progress back to the frontend via an event.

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
        .invoke_handler(tauri::generate_handler![
            download_album,
            minimize_window,
            toggle_maximize_window,
            close_window
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
