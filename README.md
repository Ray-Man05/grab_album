# Grab Album

A small desktop app that turns an artist and album name into a tagged,
organized music folder.

1. Look the album up on MusicBrainz and take its official tracklist.
2. Download each track from YouTube with `yt-dlp`.
3. Write the audio in the configured format (Opus by default, copied from
   YouTube's native stream) with MusicBrainz metadata, cover art, and LRCLIB
   lyrics.
4. Save to `Music/<Album Artist>/<Album>/` as `3. Track Name.opus`.

## Features

- Album search through MusicBrainz release groups: full artist discographies,
  language editions as separate rows (e.g. Sabaton's Swedish and English
  *Carolus Rex*), and one pressing resolved per download.
- Unified "Artist & album" field or separate artist/album fields, with
  autocomplete.
- Accent-, hyphen-, and apostrophe-insensitive matching (`Motorhead` finds
  Motörhead, `Huun Huur Tu` finds Huun‐Huur‐Tu).
- Metadata tags, Cover Art Archive covers, and synced lyrics from LRCLIB.
- Six color themes: Platinum, Indigo, Catppuccin, Midnight, Dracula, Alucard.
- Self-updating: installed copies check GitHub Releases at startup and can
  update in place.
- `yt-dlp` is downloaded and kept current by the app on Windows, Linux and
  macOS. `ffmpeg` is downloaded automatically on Windows and Linux; macOS
  needs it installed once (`brew install ffmpeg`).

## Download

Grab the latest build from
[Releases](https://github.com/Ray-Man05/grab_album/releases/latest):

| Platform | Asset |
|---|---|
| Windows (portable) | `grab_album.exe` |
| Windows (installer) | `.msi` / `-setup.exe` |
| Linux | `.AppImage` / `.deb` / `.rpm` |
| macOS | `.dmg` (universal) |

The portable Windows executable needs the WebView2 runtime, which ships with
Windows 10/11. The installer can install it if it is missing.

The builds are not code-signed, so Windows SmartScreen may warn the first time
and macOS Gatekeeper requires opening the app from the Finder context menu.
This is expected until a code-signing certificate is added.

This is an early release (`v0.1.1`). See
[PROJECT_STATE.md](PROJECT_STATE.md) for what is verified, what is not, and the
current roadmap.

## Usage

1. Type an artist (`Insomnium`) or an artist and album (`Insomnium Anno 1696`).
2. Pick a suggestion. Language editions show their language, e.g.
   `Carolus Rex (Swedish)`.
3. Press **Download** and watch the status panel.

Files land in your system Music folder (usually `~/Music`); the resolved path is
shown in the footer tooltip. It is not configurable in the app yet.

If that album folder already contains tracks, the app asks before touching them:
**Keep** leaves the existing files and downloads only what is missing;
**Overwrite** replaces every track and refreshes `cover.jpg`.

`yt-dlp` and, on Windows and Linux, `ffmpeg` are installed into the app data
directory on first run if they are not already on `PATH`. On macOS, install
`ffmpeg` once with Homebrew first.

If that first download is interrupted, the app keeps the bytes it already has
and resumes from there instead of starting over. When setup fails, click the
tool status at the bottom left to retry it without restarting the app.

If one track fails (for example `HTTP Error 403` from the stream host), the app
checks for a `yt-dlp` update once and retries the track with fresh stream URLs.
A track that still fails is reported on its own; the rest of the album continues.

Some tracks are age-restricted by YouTube. They fail during lookup, before any
media is requested, and need a signed-in account. Set `cookies_from_browser`
(for example `"firefox"`) or `cookies_file` (a Netscape `cookies.txt` export)
under `[download]` to supply your own session; the app never reads browser
cookies unless one of those keys is set.

## Configuration

Defaults live in [`src-tauri/config.toml`](src-tauri/config.toml). To override
them, copy the file to:

- Windows: `%APPDATA%\grab-album\config.toml`
- Linux: `~/.config/grab-album/config.toml`
- macOS: `~/Library/Application Support/grab-album/config.toml`

Only the keys you want to change are needed. Settings cover result limits,
score thresholds, preferred countries, network retry/throttle, audio format,
lyrics, cover art, optional YouTube cookies, and tool updates.

## Build from source

Requires Rust and the Tauri v2 prerequisites for your platform.

```powershell
git clone https://github.com/Ray-Man05/grab_album.git
cd grab_album

# Development build
cargo build --release --manifest-path src-tauri/Cargo.toml
.\target\release\grab_album.exe

# Tests
cargo test --manifest-path src-tauri/Cargo.toml
```

To build installers locally (needs the updater signing key, see
[RELEASING.md](RELEASING.md)):

```powershell
cargo tauri build
```

## Releasing

See [RELEASING.md](RELEASING.md). Pushing a `v*` tag builds Windows, Linux, and
macOS artifacts and opens a draft GitHub release.

## License

[MIT](LICENSE). `yt-dlp` is downloaded at runtime and is not part of this
repository; review its GPL obligations if you redistribute it.
