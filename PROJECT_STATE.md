# Grab Album — Project State

_Last updated: 2026-12-14 · v0.1.1 (published) · default branch `master`_

## What it is

A small desktop app that turns an album name (plus optional artist) into a
tagged, organized music folder:

1. Look the album up on MusicBrainz and take its official tracklist.
2. Download each track from YouTube with `yt-dlp`, choosing the search hit
   whose duration and channel best match the MusicBrainz track.
3. Write the audio in the configured format (Opus by default, copied from
   YouTube's native stream) with MusicBrainz metadata, cover art, and LRCLIB
   lyrics.
4. Save to `Music/<Album Artist>/<Album>/` as `3. Track Name.opus`.

The goal is zero setup for end users and a very simple UI with most of the
logic in the backend.

## Status at a glance

| Area | State |
|---|---|
| Repository | Public, MIT, `Ray-Man05/grab_album` |
| Release | [`v0.1.1`](https://github.com/Ray-Man05/grab_album/releases/tag/v0.1.1) published 2026-12-14 |
| CI | Green: fmt, clippy, 81 tests, `node --check` |
| Windows | Works; download, tool setup, signing and portable exe verified |
| Linux | Bundles build; **not smoke-tested** on a real desktop |
| macOS | DMG builds; **ffmpeg is not auto-installed**, so a fresh Mac cannot download until it is installed |
| Self-update | Installed v0.1.0 shows the v0.1.1 update; full download/install waits on a faster link |
| In-app settings | Theme, single-field and cover-art only; **format, lyrics and music folder are TOML-only** |
| Code signing | None; SmartScreen and Gatekeeper warn on first install |
| Issue tracker | [`ISSUES.md`](ISSUES.md): BUG-001–003, 005–007 fixed in v0.1.1, BUG-004 `Won't fix` (LRCLIB data) |

## Stack and layout

| Area | Choice |
|---|---|
| Shell | Tauri v2 (Rust backend, WebView2 on Windows, WebKitGTK on Linux) |
| Frontend | Plain HTML/CSS/JS, no bundler, embedded at build time |
| HTTP | `reqwest` (blocking client + async commands) |
| Config | TOML, compiled in with optional user override |
| Target | Windows first; Linux and macOS builds published but less tested |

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
  Files kept by the **Keep** choice are skipped, so re-running an album is cheap.
- `existing` — before writing, the pipeline counts tracks already in the target
  folder. If any exist and the UI has not chosen a policy, nothing is written:
  the app reports the count and the status panel offers **Keep** (download only
  missing tracks) or **Overwrite** (replace every track and re-fetch
  `cover.jpg`). An overwrite swaps files only after the new track is fully
  tagged, so a failed download never destroys the old copy.
- `artwork` — front cover from the Cover Art Archive, saved as `cover.jpg`.
  The app tries a 1200 px release image, the full scan, then the release-group
  image before giving up.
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

Every `yt-dlp` run — search, track download, update — goes through a bounded
runner (`tools::run_bounded`). It drains both pipes, emits a heartbeat every
15 s while the process is alive, and kills the process tree at 3 minutes
(search/update) or 10 minutes (track). yt-dlp itself uses a 60 s socket timeout
and five retries, which is what the slow-link report needed. A failed track is
retried up to three times with fresh stream URLs, and the first failure of an
album also checks for a yt-dlp update once, even when that update fails. A
YouTube age gate is recognised separately (it is not a media 403), returns an
actionable message, and is not retried.

Before the first download, `prepare_tools` installs anything missing. A dropped
tool download resumes from the bytes already on disk and retries with backoff;
the footer status becomes a clickable retry control when setup fails. A failed
`yt-dlp` track run triggers one update-and-retry for the album. Tool work
reports on the `tools-progress` event.

There is no cancel/pause control yet. A closed app is safe because each track
is written to a `.part` staging file and only renamed when complete.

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
  3 attempts, 1 req/s throttle, 600 s in-memory cache.
- Stale requests are abandoned on the next keystroke.
- On a broken IPv6 route the client falls back to an IPv4-pinned connection and
  stays there for the rest of the session.

MusicBrainz availability is the app's biggest external dependency. It
intermittently returns `503`; on 2026-12-11 the whole service was returning
`503`, and the live search probe could not complete. Interactive searches give
up after about 8 s, and a download retries four times, so an outage is reported
as "Couldn't reach MusicBrainz — try again." There is no persistent/offline
cache yet.

## Configuration

Defaults live in `src-tauri/config.toml` and are embedded via `include_str!`.
A user can copy it to:

- Windows: `%APPDATA%\grab-album\config.toml`
- Linux: `~/.config/grab-album/config.toml`
- macOS: `~/Library/Application Support/grab-album/config.toml`

Keys missing from the user file fall back to the embedded values. Values are
clamped to safe ranges. Settings cover fetch/show limits, the artist
`discography_limit`, score threshold, filters, preferred countries,
debounce/min chars, cache TTL, retry/deadline, network throttling, and the
output audio format.

**There is no in-app config editor yet.** The drawer persists the theme, search
mode and cover-art choice in `localStorage`; `[download] format`,
`[lyrics] enabled` and `[tools]` are only read from TOML. Changing the audio
format or disabling lyrics currently means editing the file by hand.

**The music folder is not configurable.** Files go to the OS audio directory
(`dirs::audio_dir()`, normally `~/Music`), falling back to `~/Music` or the
current directory. The resolved path is shown in the footer tooltip.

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

`[download] cookies_file` and `cookies_from_browser` (both empty by default)
attach a signed-in YouTube session for age-restricted tracks. `cookies_file`
points to a Netscape-format export and takes precedence; `cookies_from_browser`
names a browser yt-dlp can read directly (`firefox`, `chrome:Default`, ...).
Nothing is read unless one is set, and the arguments go to both the search and
the track run. A configured but missing cookie file fails before downloading with
a clear message.

`[tools]` controls setup and updates:

- `auto_update` (default `true`) checks the app-managed `yt-dlp` once per
  `update_interval_hours` (default `24`).
- `auto_install_ffmpeg` (default `true`) downloads a verified BtbN build
  (ffmpeg, ffprobe and, on Windows, the shared-build DLLs) into the app data
  directory when ffmpeg is not on `PATH`. This is Windows/Linux only.

All keys are optional, so older user configs still load.

## UI

- Minimalist flat palette with **six selectable themes** (Platinum, Indigo,
  Catppuccin, Midnight, Dracula, Alucard), persisted in `localStorage` with no
  flash on load. Catppuccin is a Mocha-inspired dark theme with sky highlights.
- Custom title bar (decorations off) with a gear button that opens a
  slide-in **settings drawer** from the right. The drawer is also opened with
  the **Tab** key (once, then Tab navigates inside) and closed with **Esc**,
  the close button, or clicking the scrim.
- The drawer currently contains: theme, single-search-field toggle, cover-art
  toggle, the app version, "Update yt-dlp", and "Check for updates". It does
  **not** contain a format picker, a lyrics toggle, or a music-folder picker.
- One centered column: split artist/album fields (or unified "Artist & album"),
  Download button below, then the status panel when a download is active.
  No page scroll at any tested size (default 900×640, wide 1280×720, minimum
  720×520).
- A release pill appears in the title bar when an update is available.
- Autocomplete dropdown with instant cached/prefix matches, inline spinner,
  "Searching MusicBrainz…" row; dropdown stays open while scrolled/navigated.
- Failure feedback: "Couldn't reach MusicBrainz — try again".
- Download state: button spinner + status panel, progress bar, live log,
  "Open folder" action when finished.
- The footer tooltip shows the resolved `yt-dlp`, `ffmpeg` and music paths.

## Build, run, test

```powershell
# run from the repo root; cargo is at %USERPROFILE%\.cargo\bin
cargo build --release --manifest-path src-tauri/Cargo.toml
.\target\release\grab_album.exe

cargo test --release --manifest-path src-tauri/Cargo.toml
```

`yt-dlp` and `ffmpeg` are located via `YT_DLP_PATH` / `FFMPEG_PATH`, then the
app-managed copy, then next to the executable, then `PATH`, then common install
directories. On startup the app installs anything missing:

- `yt-dlp` comes from the official GitHub release for the platform, verified
  against `SHA2-256SUMS`, and lives at
  `%APPDATA%\grab-album\tools\yt-dlp.exe` (or the platform equivalent).
- `ffmpeg` is only downloaded when it is not on `PATH`. On Windows the smaller
  BtbN **shared** build is used, so `ffmpeg.exe`, `ffprobe.exe` and the DLLs are
  installed together; Linux uses the static `.tar.xz` and extracts with `tar`.
  Both are verified against `checksums.sha256`. macOS has no automatic build;
  `brew install ffmpeg` puts it in `/opt/homebrew/bin` or `/usr/local/bin`,
  which the app already searches.

Installer builds use `cargo tauri build` and require the updater signing key:

```powershell
$env:TAURI_SIGNING_PRIVATE_KEY = Get-Content "$env:USERPROFILE\.tauri\grab_album.key" -Raw
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = "<your-key-password>"
cargo tauri build
```

See `RELEASING.md` for the key, GitHub secrets and tag workflow.

## Verification

### Verified

- Public repo and release are live; `latest.json` and `grab_album.exe` return
  HTTP 200 without authentication.
- Release assets: portable exe, MSI, NSIS, AppImage, deb, rpm, universal DMG,
  `.app.tar.gz`, `.sig` files and `latest.json`.
- `latest.json` and the installer `.sig` files carry key ID `3F83018CB5B88CA2`
  (the rotated key).
- The shipped `grab_album.exe` embeds the new public key and not the old one.
- The portable exe starts cleanly.
- CI passed on `master`; the release workflow passed on Windows, Linux and
  macOS.
- `cargo test`: 81 passed, 4 ignored (live/e2e probes).
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and
  `node --check src/frontend/main.js` are clean.
- Album lookup, language editions, tags, cover art, lyrics, multi-format
  output and skip-on-rerun were verified end to end on Windows before the
  release.
- **BUG-005 re-test**: the exact video that timed out at 19:57 downloaded in
  11.6 s at 20:15 with the new settings (10.8 s with the old ones), so the
  failure was a transient CDN stall. The code defect — skipping the retry when
  the yt-dlp update failed — is fixed, and every child process is now bounded
  with heartbeat logging.
- **BUG-006 re-test**: a track failed with `HTTP Error 403: Forbidden` on the
  media host while every other track downloaded. The same video downloaded in
  12.6 s with the same arguments minutes later. Failed tracks are now retried up
  to three times, and each attempt gets fresh stream URLs.
- **Age gate vs. 403 (BUG-007)**: the reported video has `age_limit: 0` and
  `availability: public`; two genuine age-gated videos fail during extraction
  with `Sign in to confirm your age`, not a media 403. The app now returns a
  specific sign-in message instead of retrying, and can pass optional
  `cookies_file`/`cookies_from_browser` to yt-dlp. A forced age-gate run in the
  built app logged the message and moved to the next track without an update or
  retry.
- **Album re-download (BUG-001/005/006)**: on 2026-12-13, *The Sickness* was
  re-downloaded with **Overwrite**: 12 of 12 tracks written, every one an
  official audio upload, "Down With the Sickness" at 4:38.7, `cover.jpg`
  (500×500) saved and embedded. Heartbeat lines appeared on slower tracks. A
  forced first-attempt `403` logged `Retrying the track (2/3).` and the track
  completed on that retry. A **Keep** re-run downloaded nothing and finished
  with "no new files; 12 track(s) already present" instead of claiming writes.
- Automatic managed-tool download and the signed local bundle were verified.
- **v0.1.1 release**: `latest.json` is published and returns HTTP 200 with
  version `0.1.1`; the draft carried Windows MSI/NSIS/portable builds, Linux
  deb/rpm/AppImage, the macOS universal DMG, every `.sig`, and the manifest.

### Not verified yet

- **Installed v0.1.0 → v0.1.1 self-update**: the installed copy at
  `C:\Program Files\Grab Album` fetched the published manifest and showed
  **UPDATE TO V0.1.1**, which proves the public endpoint and version check work
  from the old build. Signature verification happens when the MSI finishes
  downloading; at ~2.4 KB/s on this connection (292 KB in 120 s), the install
  and signature check were not completed here.
- **Clean Windows machine/VM** with no `yt-dlp` or `ffmpeg` on `PATH`.
- **Linux runtime**: AppImage/deb/rpm on a real distro, WebKitGTK presence,
  `tar`/`xz`, music folder, `xdg-open`, updater.
- **macOS runtime**: DMG install, Gatekeeper, `open`, music folder, updater,
  and the ffmpeg install path.
- **Portable exe update behavior**: the updater is wired, but a portable copy
  may be migrated to an installed copy when it updates. This has not been
  tested.
- **Wrong-track handling**: the app now compares ten flat search hits with the
  MusicBrainz track length and prefers official/Topic uploads, so a radio edit,
  live version, cover or lyric video should no longer win. This still needs
  real-album verification (BUG-001/002 in `ISSUES.md`).
- **Cover art quality**: release, full-scan and release-group sources are tried
  in that order, but only a real re-download confirms the 1200 px copy
  (BUG-001/002/003 in `ISSUES.md`).
- **MusicBrainz live probes** could not finish on 2026-12-11 because the
  service returned `503`; two of the three probes passed before the failure.
- **Tool download recovery on a real slow link**: resume/retry and the footer
  retry control are unit-tested, but not yet exercised on a genuinely
  interrupted connection.
- **Keep/overwrite prompt**: the existing-file count and the replace move are
  unit-tested, and the built app replaced 12 of 12 tracks on 2026-12-13. The
  **Keep** branch and the prompt on Linux/macOS are still untested.
- **Slow-link recovery (BUG-005)**: the bounded runner, heartbeat and
  retry-after-failed-update path are unit-tested; the 2026-12-13 album run
  showed heartbeat lines and completed, but not on a deliberately throttled
  link.
- **403 retry (BUG-006)**: a forced first-attempt `403` in the built app logged
  the retry and downloaded the track on attempt 2; a natural `403` has not been
  seen since the fix.
- **Age-gated track with cookies (BUG-007)**: the detection, message and cookie
  argument plumbing are unit-tested, but no real age-gated track has been
  downloaded with a signed-in account.

## Platform support

| Platform | Build | Tool bootstrap | Music folder | Open folder | Caveats |
|---|---|---|---|---|---|
| Windows | MSI, NSIS, portable exe | yt-dlp + ffmpeg auto | `%USERPROFILE%\Music` | `explorer` | Unsigned; WebView2 required (installer can add it); portable exe needs WebView2 |
| Linux | AppImage, deb, rpm | yt-dlp + ffmpeg auto | XDG music dir | `xdg-open` | WebKitGTK and `tar`/`xz` assumed; not smoke-tested |
| macOS | universal DMG, `.app.tar.gz` | yt-dlp auto; **ffmpeg manual** | `~/Music` | `open` | Unsigned (Gatekeeper); fresh install cannot download until ffmpeg is installed |

## Release state

- Remote: `Ray-Man05/grab_album` (public; keep it public so the unauthenticated
  updater URL works).
- Release: [`v0.1.1`](https://github.com/Ray-Man05/grab_album/releases/tag/v0.1.1),
  published 2026-12-14 with notes for the matching, re-download, retry and
  age-gate fixes.
- Updater manifest:
  `https://github.com/Ray-Man05/grab_album/releases/latest/download/latest.json`.
- Portable download:
  `https://github.com/Ray-Man05/grab_album/releases/latest/download/grab_album.exe`.
- Signing keypair: `%USERPROFILE%\.tauri\grab_album.key` (+ `.pub`), key ID
  `3F83018CB5B88CA2`, rotated on 2026-12-08. The public key is committed in
  `plugins.updater.pubkey`; the old `download-album` development key is retired.
- Repository secrets `TAURI_SIGNING_PRIVATE_KEY` and
  `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` are set.
- CI runs `cargo fmt --check`, clippy, tests and `node --check` on every push
  and pull request.
- The release workflow attaches the portable `grab_album.exe` on Windows next
  to the MSI/NSIS installers, Linux bundles and macOS universal DMG.
- The release is a draft until manually published; only published releases are
  visible to `latest.json`.
- A handful of assets have been downloaded; no issues have been reported.

## Roadmap

Ordered by what most affects whether the shipped app works for someone else.

### P0 — validate and fix what is already shipped

1. **Finish the self-update test.** The installed `0.1.0` copy sees `0.1.1` on a
   faster connection, verify the MSI install, relaunch and new version. The
   download stalled at ~2.4 KB/s from this machine, so only the check is proven.
   _Effort: 15 min._
2. **Fix the macOS first run.** Either add a trusted macOS ffmpeg source to
   `tools::download_ffmpeg`, or mark macOS as "bring your own ffmpeg" in the
   README and release notes and fix `Tools::require()` so it says
   `brew install ffmpeg` instead of pretending auto-install exists.
   _Effort: 30 min for messaging; 2–4 h for auto-install._
3. **Clean-machine Windows test.** Install the MSI/NSIS on a VM with no
   `yt-dlp`/`ffmpeg` on `PATH`; check WebView2, tool bootstrap, a full album,
   the music folder, and the log/error states.
   _Effort: 1 h._
4. **Keep the docs honest.** The README/RELEASING/PROJECT_STATE pass in this
   commit fixes the known inaccuracies; repeat it when behavior changes.

### P1 — quality of life

5. **In-app settings.** Format picker, lyrics toggle and music-folder picker,
   written to the user `config.toml` through a new `save_settings` command
   (atomic write, clamped values, no restart). This removes the main reason to
   hand-edit TOML.
   _Effort: 4–6 h._
6. **Track-match safeguards.** Search now ranks ten hits by MusicBrainz length
   and official channels; what remains is a post-download `ffprobe` check
   (catches an upload whose advertised duration lies) and a "wrong track?"
   override that lets the user paste a YouTube URL for one track.
   _Effort: 3–6 h._
7. **Cancel/pause an album download.** Add a cancellation token, kill the
   running `yt-dlp` child, and leave the `.part` staging file cleanup in place.
   _Effort: 3–5 h._
8. **Linux smoke test.** Run the AppImage and a deb install on a clean distro
   or container; verify WebKitGTK, `tar`/`xz`, the music directory and the
   updater.
   _Effort: 2–3 h._

### P2 — later, only if the app gets real use

9. **Persistent search/discography cache** so repeat lookups and outages are
   survivable; honour `Retry-After` and back off longer for downloads.
10. **Download queue and history** for several albums.
11. **Per-track retry/resume** and a manual match override for failures.
12. **Cover Art Archive fallback** to release-group art when a release has no
    cover. _Done on `fix/album-matching-and-redownload`._
13. **Optional `.lrc` sidecars** for players that do not read tag lyrics.
14. **Cache resolved YouTube video IDs** to speed up re-runs and reduce `403`s.
15. **Release automation**: a version-sync test (Cargo vs `tauri.conf.json`),
    a Linux/macOS compile job in CI, and a release checklist.
16. **OS code signing** if the app is distributed beyond friends; it costs
    money and is not planned.

## Known issues

- **MusicBrainz outages** (`503`) block lookups; there is no persistent cache.
  Verified globally on 2026-12-11.
- **macOS cannot download out of the box**: `ffmpeg` auto-install is not
  implemented for macOS.
- **The self-update install has not completed on this machine.** The v0.1.0
  build sees the v0.1.1 release, but the MSI download ran at ~2.4 KB/s here; the
  install and relaunch still need a faster connection.
- **No cancel/pause** for an in-flight album; a download runs to completion.
- **Installers are not OS-code-signed**, so SmartScreen/Gatekeeper warnings are
  expected.
- **Portable exe update behavior is untested**; it may install the app when it
  updates.
- Windows requires WebView2 (normally present; the installer can add it).
- Linux packaging assumes WebKitGTK and `tar`/`xz`; AppImage runtime has not
  been exercised.
- Updater artifacts require the signing key; a bare `cargo build` does not
  produce an installable/updatable bundle.
- `yt-dlp` is GPL-licensed; review obligations before redistributing it.
- **Age-restricted tracks need a signed-in YouTube account.** The app can pass
  `cookies_from_browser`/`cookies_file`, but downloading one with real
  credentials has not been tested. Anonymous downloads fail with a specific
  sign-in message; retrying or updating yt-dlp cannot clear it.
- ffmpeg's MP3 muxer writes lyrics as `TXXX:USLT`, so MP3 files get a real
  `USLT` frame from a small `lofty` pass after ffmpeg finishes.

## Repository hygiene

- The two pre-decision exploration documents now live in
  [`docs/archive/`](docs/archive/README.md) and are clearly marked as
  historical. They are no longer part of the main documentation.
- `Capture.PNG`, `ui.png`, `skills-lock.json`, `.agents/`, `lyrics-embedder/`
  and build output are local-only and git-ignored.
- All local feature branches are merged into `master`; the fixes shipped in
  v0.1.1, so they can be deleted.
