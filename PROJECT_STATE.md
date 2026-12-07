# Download Album — Project State

_Last updated: 2026-12-07 · v0.1.0 · default branch `master`_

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
  tools.rs           yt-dlp/ffmpeg discovery, download, verification, updates
  config.rs          embedded defaults + user overrides + clamping
src-tauri/config.toml  tunable defaults
```

## Download pipeline

- `lookup` — MusicBrainz search over release groups; clicking a suggestion (or
  the first ranked hit) resolves the album's pressing and then its tracklist.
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

Before the first download, `prepare_tools` installs anything missing. A failed
`yt-dlp` track run triggers one update-and-retry for the album. Tool work
reports on the `tools-progress` event.

## MusicBrainz behavior

- Official albums only (`primarytype:album AND status:official`), filtered
  before the request.
- Searches use the **release-group** index, so an album appears once no matter
  how many pressings exist. The pressing is chosen only when the user downloads:
  preferring `US → GB → XW → XE`, then the earliest date, then the smallest
  tracklist.
- Typed text is first checked against the artist index (unfielded, so
  `Insomnium Anno 1696` still resolves). A hit counts only when the relevance is
  at least 90 and every word of the artist name appears in the query. When words
  remain, the artist's name must come first, so a band literally called
  "Back in Black" cannot hijack `AC/DC Back in Black`.
- Accents are folded when comparing names, so `Motorhead` finds `Motörhead` and
  `Sigur Ros` finds `Sigur Rós`.
- An artist-only query lists that artist's discography by `arid`, skipping
  compilations, live records and remixes, sorted by first release date and
  deduplicated by title and edition (the earliest edition wins). Those secondary
  types are excluded in the query itself: MusicBrainz scores them above studio
  albums, and they would otherwise fill the 100-result window (Motörhead's first
  page was almost all compilations, with *Ace of Spades* missing). Leftover
  words after the artist name become the album filter
  (`arid:<id> AND releasegroup:(...)`).
- Language editions get their own row. When the pressings embedded in a group
  advertise a language ("Carolus Rex (English)", "(Swedish)", or a
  `disambiguation` such as "English version"), the group is expanded into one
  row per language; the earliest pressing of that language is selected at
  lookup time and carried as `release_id`, so downloading an edition skips
  group resolution. Sabaton's *Carolus Rex* therefore lists Swedish and English
  separately.
- Free-text queries split words on hyphens and dashes instead of escaping them,
  because MusicBrainz stores `Huun‐Huur‐Tu` with a Unicode hyphen; apostrophes
  stay inside words (`Orphan's`). Whole-text results put first any album whose
  artist is named in the query, so `AC/DC Back in Black` ranks the real record
  above the tribute albums.
- When the text resolves to an artist but their discography is empty (an album
  title that is also an artist's name, such as `carolus rex`), the lookup falls
  back to the free-text index instead of showing nothing.
- Unified mode never auto-downloads the first hit for an artist-only query; it
  asks the user to pick an album from the list instead.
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
clamped to safe ranges. Settings cover fetch/show limits, the artist
`discography_limit`, score threshold, filters, preferred countries,
debounce/min chars, cache TTL, retry/deadline, network throttling, and the
output audio format.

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

`[tools]` controls setup and updates:

- `auto_update` (default `true`) checks the app-managed `yt-dlp` once per
  `update_interval_hours` (default `24`).
- `auto_install_ffmpeg` (default `true`) downloads a verified BtbN build
  (ffmpeg, ffprobe and, on Windows, the shared-build DLLs) into the app data
  directory when ffmpeg is not on `PATH`.

All keys are optional, so older user configs still load.

## UI

- Minimalist flat palette with **six selectable themes** (Platinum, Indigo,
  Catppuccin, Midnight, Dracula, Alucard), persisted in `localStorage` with no
  flash on load. Catppuccin is a Mocha-inspired dark theme with sky highlights.
- Custom title bar (decorations off) with a gear button that opens a
  slide-in **settings drawer** from the right. The drawer is also opened with
  the **Tab** key (once, then Tab navigates inside) and closed with **Esc**,
  the close button, or clicking the scrim.
- One centered column: split artist/album fields (or unified "Artist & album"),
  Download button below, then the status panel when a download is active.
  No page scroll at any tested size (default 900×640, wide 1280×720, minimum
  720×520).
- Themes live in the drawer alongside unified/cover-art toggles, app version,
  "Update yt-dlp", and "Check for updates". A release pill appears in the
  title bar when an update is available.
- Autocomplete dropdown with instant cached/prefix matches, inline spinner,
  "Searching MusicBrainz…" row; dropdown stays open while scrolled/navigated.
- Failure feedback: "Couldn't reach MusicBrainz — try again".
- Download state: button spinner + status panel, progress bar, live log,
  "Open folder" action when finished.

## Build, run, test

```powershell
# run from the repo root; cargo is at %USERPROFILE%\.cargo\bin
cargo build --release --manifest-path src-tauri/Cargo.toml
.\target\release\download-album.exe

cargo test --release --manifest-path src-tauri/Cargo.toml
```

`yt-dlp` and `ffmpeg` are located via `YT_DLP_PATH` / `FFMPEG_PATH`, then the
app-managed copy, then next to the executable, then `PATH`, then common install
directories. On startup the app installs anything missing:

- `yt-dlp` comes from the official GitHub release for the platform, verified
  against `SHA2-256SUMS`, and lives at
  `%APPDATA%\download-album\tools\yt-dlp.exe` (or the platform equivalent).
- `ffmpeg` is only downloaded when it is not on `PATH`. On Windows the smaller
  BtbN **shared** build is used, so `ffmpeg.exe`, `ffprobe.exe` and the DLLs are
  installed together; Linux uses the static `.tar.xz` and extracts with `tar`.
  Both are verified against `checksums.sha256`. macOS has no automatic build
  yet.

Installer builds use `cargo tauri build` and require the updater signing key:

```powershell
$env:TAURI_SIGNING_PRIVATE_KEY = Get-Content "$env:USERPROFILE\.tauri\download-album.key" -Raw
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = "<your-key-password>"
cargo tauri build
```

See `RELEASING.md` for the key, GitHub secrets and tag workflow.

## Current status

Working and verified end to end:

- Album search through the release-group index: one entry per album, full
  artist discographies (up to `discography_limit`), hyphen/apostrophe/accent
  name variants, language editions as separate rows, and a pressing resolved
  only at download time (or taken from the picked edition).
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
- Automatic tool setup: managed yt-dlp download/update, conditional ffmpeg
  download with SHA-256 verification, and one update-and-retry after a failed
  track.
- Signed app self-updates via `tauri-plugin-updater`; the title bar shows an
  available release and installs it in place.
- **Six color themes** (Platinum, Indigo, Catppuccin, Midnight, Dracula,
  Alucard), auto-discovered from CSS `[data-theme]` blocks, selectable in the
  drawer, persisted across launches.
- **Settings drawer** opened by gear button or Tab, closed by Esc/scrim/close
  button; focus management and `inert` main content while open.
- **Centered single-column layout**: lookup → Download → status, verified at
  default (900×640), wide (1280×720), and minimum (720×520) sizes with no
  page scroll.
- Unit tests cover config defaults/clamping, checksum parsing, read-only update
  detection, archive extraction and sanitizing.
- Checks: `cargo test` → 63 passed, 4 ignored; `cargo clippy --all-targets -- -D
  warnings`, `cargo fmt --check` and `node --check src/frontend/main.js` clean.
- Ignored live probes exercise `Black Sabbath`, `Insomnium` / `Anno 1696`,
  `Sabaton` and `carolus rex` (both *Carolus Rex* editions), `Huun Huur Tu`,
  `chthonic`, `AC/DC`, `The Beatles`, `Guns N' Roses`, `Sigur Rós`, `Motörhead` /
  `Motorhead`, `Rammstein`, `Björk`, and `Queen` against the real API.
- Release build and a startup smoke test completed.
- Signed `cargo tauri build` produced the MSI and NSIS installers plus both
  updater `.sig` files.
- Windows smoke tests: startup tool check, managed yt-dlp download (23.6 MB),
  managed ffmpeg shared-build download (ffmpeg, ffprobe and 7 DLLs, then
  `ffmpeg -version`), Settings open with no page scroll, update pill hidden
  until a release exists, and a graceful error against the placeholder updater
  endpoint.
- **Window dragging works** — `core:window:allow-start-dragging` granted so the
  custom titlebar can move the window.
- The metadata, lyrics, cover-art and self-update work is merged at `f5e64f9`;
  the UI polish (themes, settings drawer, centered layout, drag fix) follows.
  The release-group lookup and language-edition work follows on `master`.
  Locally, `.gitignore` ignores the installed agent skills under
  `.agents/skills/` (uncommitted) and `lyrics-embedder/` is untracked; neither is
  part of the app.

## Before publishing

Nothing else blocks a first release, but these steps are required. Items 1–5
are one-time setup; items 6–11 repeat for every release.

1. **Add a git remote.** This checkout has no remote configured, so tags and
   commits cannot be pushed yet.
2. **Point the updater at the real repository.** Replace
   `rayane/download-album` in `src-tauri/tauri.conf.json` →
   `plugins.updater.endpoints` with the actual `owner/repo`. Keep the
   `/releases/latest/download/latest.json` path.
3. **Replace the development signing key.** The committed public key belongs to
   a dev keypair. Generate a production pair with
   `cargo tauri signer generate -w $env:USERPROFILE\.tauri\download-album.key`
   and put the new public key in `plugins.updater.pubkey`.
4. **Add the GitHub Actions secrets** `TAURI_SIGNING_PRIVATE_KEY` (the full
   private key file contents) and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
5. **Decide on OS code signing.** The workflow signs updater artifacts but not
   the installers themselves, so Windows SmartScreen and macOS Gatekeeper will
   warn on first install unless a code-signing certificate is added.
6. **Bump the version** in both `src-tauri/tauri.conf.json` and
   `src-tauri/Cargo.toml`, then commit.
7. **Run the release checks:**
   `cargo test --release --manifest-path src-tauri/Cargo.toml`,
   `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`,
   `cargo fmt --manifest-path src-tauri/Cargo.toml -- --check`, and
   `node --check src/frontend/main.js`.
8. **Build and smoke-test locally** with the signing variables set
   (`cargo tauri build`), then install the MSI/NSIS on a clean Windows machine —
   including a first run with no `yt-dlp` or `ffmpeg` on `PATH`.
9. **Tag and push:** `git tag vX.Y.Z` then `git push origin master --tags`.
   The release workflow builds Windows, Linux and macOS artifacts and creates a
   **draft** release.
10. **Publish the draft release** after checking the assets. `latest.json` is
    read from the latest *published* release, so a draft is invisible to the
    updater.
11. **Verify the update path:** install the previous version, confirm the title
    bar pill appears, install the update, and check that the app relaunches at
    the new version.

## Next steps

Ordered, nearest first:

1. **Complete the publishing checklist above** and publish the first signed
   release.
2. **In-app settings** — format picker and lyrics toggle in the Settings drawer,
   written to the user config instead of hand-editing TOML.
3. **Linux packaging** — AppImage/deb, verify tool lookup, ffmpeg extraction and
   the music folder.
4. **macOS build** — universal binary, verify `open` and music paths, and add an
   automatic ffmpeg source or a clear Homebrew prompt.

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
- The updater endpoint in `tauri.conf.json` still points at a placeholder
  `rayane/download-album` repository, and the committed public key is a
  development key. Both must be replaced before publishing (see
  **Before publishing**).
- This checkout has no git remote configured, so a release cannot be pushed
  until one is added.
- Updater artifacts require the signing key; a bare `cargo build` does not
  produce an installable/updatable bundle.
- Installers are not OS-code-signed, so SmartScreen/Gatekeeper warnings are
  expected until a code-signing certificate is added.
- Automatic ffmpeg setup is Windows/Linux only. macOS users need Homebrew or
  `FFMPEG_PATH` for now.
- ffmpeg's MP3 muxer writes lyrics as `TXXX:USLT`, so MP3 files get a real
  `USLT` frame from a small `lofty` pass after ffmpeg finishes.
