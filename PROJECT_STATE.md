# Download Album — Project State

_Last updated: 2026-12-04 · v0.1.0 · default branch `master`_

## What it is

A small desktop app that turns an album name (plus optional artist) into a
tagged, organized music folder:

1. Look the album up on MusicBrainz and take its official tracklist.
2. Download each track from YouTube with `yt-dlp` (`ytsearch1:`).
3. Write the audio in the configured format (Opus by default, copied from
   YouTube's native stream) with MusicBrainz metadata, cover art, and LRCLIB
   lyrics.
4. Save to `Music/<Album Artist>/<Album>/` as `3. Track Name.opus`.

The goal is zero setup for end users and a very simple UI with most of the
logic in the backend.

## Stack and layout

| Area | Choice |
|---|---|
| Shell | Tauri v2 (Rust backend, WebView2 on Windows) |
| Frontend | Plain HTML/CSS/JS, no bundler, embedded at build time |
| HTTP | `reqwest` (blocking client + async commands) |
| Config | TOML, compiled in with optional user override |
| Target | Windows now; Linux planned; macOS later |

```
src/frontend/        index.html, style.css, main.js
src-tauri/src/
  main.rs            Tauri commands, window controls, app setup
  musicbrainz.rs     search, release details, dedupe, cache, throttling
  download.rs        pipeline: lookup → plan → tracks → tags/cover/lyrics
  lyrics.rs          LRCLIB client for plain and timed lyrics
  config.rs          embedded defaults + user overrides + clamping
src-tauri/config.toml  tunable defaults
```

## Download pipeline

- `lookup` — MusicBrainz search; the first deduped result wins.
- `plan` — release details give the ordered tracklist.
- `track` / `skip` / `track-done` / `track-error` — per-track work.
  Existing files are skipped, so re-running an album is cheap.
- `artwork` - front cover from the Cover Art Archive, saved as `cover.jpg`.
  It is embedded in every container that can carry art (MP3, M4A/AAC/ALAC,
  FLAC, Opus and Vorbis). ffmpeg writes the cover for the first four; Ogg
  covers are added afterwards as a base64 FLAC `PICTURE` block in
  `METADATA_BLOCK_PICTURE`, matching MusicBrainz Picard. The folder image is
  kept as a fallback for players that ignore embedded art.
- Tags — release, artist, release-group, recording and release-track MBIDs,
  plus label, catalog number, barcode/ASIN, release country, media, script,
  language, sort names, release type/status, genre and ISRC. MP3 and MP4 use
  the standard MusicBrainz/Picard key names (`TXXX`/ID3 frames and
  `----:com.apple.iTunes:*` atoms) rather than ffmpeg's fallback keys.
- `lyrics` — LRCLIB lookup by artist, title, album and track duration (±5 s).
  Plain text is written to `LYRICS` (MP3 `USLT`), timed LRC to
  `SYNCHRONISEDLYRICS`. A lyrics miss never fails a track.
- File names are `[track number]. [track name]`, e.g. `3. Commotion.opus`.
  Multi-disc releases prefix the disc (`1-03. Commotion.opus`) so tracks from
  different discs cannot collide.
- `done` — summary with downloaded/skipped/failed counts.

Progress is emitted on the `download-progress` event; per-track failures are
collected instead of aborting the whole album. Heavy work runs on a blocking
thread so the UI stays responsive.

## MusicBrainz behavior

- Official albums only (`primarytype:album AND status:official`), filtered
  before the request.
- Pressings collapse to one entry per release group, preferring
  `US → GB → XW → XE`, then the earliest date, then the smallest tracklist.
- Unified mode sends the whole box as unfielded Lucene terms, so artist and
  album words can appear in any order; the same filters and dedupe apply.
- Interactive autocomplete: 180 ms debounce, 2-character minimum, 8 s deadline,
  3 attempts, 1 req/s throttle, 600 s response cache.
- Stale requests are abandoned on the next keystroke.
- On a broken IPv6 route the client falls back to an IPv4-pinned connection and
  stays there for the rest of the session.

## Configuration

Defaults live in `src-tauri/config.toml` and are embedded via `include_str!`.
A user can copy it to:

- Windows: `%APPDATA%\download-album\config.toml`
- Linux: `~/.config/download-album/config.toml`

Keys missing from the user file fall back to the embedded values. Values are
clamped to safe ranges. Settings cover fetch/show limits, score threshold,
filters, preferred countries, debounce/min chars, cache TTL, retry/deadline,
network throttling, and the output audio format.

`[download] format` selects the codec/container: `opus` (default), `mp3`,
`m4a`, `aac`, `alac`, `flac`, `vorbis`, or `wav`. Opus is the highest-quality
choice because YouTube serves Opus natively, so the stream is copied without
re-encoding. When a source has no Opus stream, the transcode targets libopus
at 512 kbps VBR instead of yt-dlp's 96 kbps default; other formats use their
codec's best quality. The setting is read at the start of each download, so an
edit applies to the next album without restarting the app.

`[lyrics] enabled` (default `true`) turns the LRCLIB lookup on or off. The key
is optional, so older user configs still load.

`[download] cover_art` (default `true`) controls whether the Cover Art Archive
cover is downloaded, saved as `cover.jpg` and embedded in each track. Set it to
`false` to download audio only. The key is optional, so older configs still
load.

## UI

- Dark Catppuccin-mocha palette, sky-blue accent (`#89b4fa`).
- Custom title bar (decorations off), artist field narrower than album field,
  single Download button, no page scroll.
- Optional unified mode: one field searches artist and album together. A toggle
  in the collapsible Settings section switches between layouts and the choice
  is stored in `localStorage`, so it survives relaunches. A second toggle in
  the same panel turns cover-art downloading on or off (stored the same way,
  defaulting to `[download] cover_art`).
- Autocomplete dropdown with instant cached/prefix matches, plus an inline
  spinner and "Searching MusicBrainz…" row while a lookup is in flight.
- The dropdown stays open while it is scrolled or navigated with the arrow
  keys; it only closes when the page moves or focus leaves the field.
- Failure feedback: "Couldn't reach MusicBrainz — try again".
- Download state: spinner in the button and status panel, progress bar, live
  log, and an "Open folder" action when finished.

## Build, run, test

```powershell
# run from the repo root; cargo is at %USERPROFILE%\.cargo\bin
cargo build --release --manifest-path src-tauri/Cargo.toml
.\target\release\download-album.exe

cargo test --release --manifest-path src-tauri/Cargo.toml
```

`yt-dlp` and `ffmpeg` are located via `YT_DLP_PATH` / `FFMPEG_PATH`, then
`PATH`, then a few common install directories. The footer shows whether they
were found. Installer builds use `cargo tauri build` (not yet exercised).

## Current status

Working and verified end to end:

- Album search, dedupe, caching, stale-request cancellation.
- Split and unified lookup modes, with the choice persisted across launches.
- Full download with correct tags, Opus output by default, `N. Title` file
  naming, and skip-on-rerun.
- Format override verified end to end: Opus keeps the native stream; MP3 gets
  ID3 tags plus an embedded cover; M4A/FLAC carry the same metadata and lyrics;
  Opus/Vorbis embed the cover through `METADATA_BLOCK_PICTURE`.
- Complete MusicBrainz metadata (IDs, label/catalog, country, media, type,
  status, script/language, sort names, genre, ISRC) in every container.
- LRCLIB lyrics: plain text and timed LRC, with no failure on a miss.
- Autocomplete and download progress feedback.
- 44 unit tests pass (2 ignored); release build succeeds.
- `feat/metadata-lyrics` is merged into `master` at `d7664ae`; the working tree
  is clean except for the separate, untracked `lyrics-embedder/` reference repo.

## Next steps

Ordered, nearest first:

1. **Bundle sidecars** — ship `yt-dlp` and `ffmpeg` with the app, resolve them
   from the Tauri resource dir first, then fall back to env vars and `PATH`.
2. **Windows installer** — `cargo tauri build`, signed MSI/NSIS, and a
   smoke-test on a clean Windows machine.
3. **In-app settings** — format picker and lyrics toggle in the Settings panel,
   written to the user config instead of hand-editing TOML.
4. **Linux packaging** — AppImage/deb, verify tool lookup and the music folder.
5. **macOS build** — universal binary, verify `open` and music paths.

## Next functionalities

Candidates, not yet scheduled:

- Per-track retry and resume for failed YouTube matches, plus a manual match
  override before retrying.
- Artist overrides for compilations and featured tracks (album artist vs track
  artist is already tagged correctly).
- A download queue for several albums, with a compact history view.
- Cover Art Archive fallback to release-group art when a release has no cover.
- Optional `.lrc` sidecar files for players that do not read tag lyrics.
- Cancel or pause an in-flight album download.
- Cache resolved YouTube video IDs to speed up re-runs and reduce `403`s.

## Known issues

- MusicBrainz intermittently returns `503`; retries and deadlines absorb it, but
  a cold lookup can take a few seconds.
- `yt-dlp` is GPL-licensed; review obligations before redistributing it.
- Windows requires the WebView2 runtime (normally present on modern systems).
- ffmpeg's MP3 muxer writes lyrics as `TXXX:USLT`, so MP3 files get a real
  `USLT` frame from a small `lofty` pass after ffmpeg finishes.
