# Album Downloader — Tech Stack Exploration Findings

**Goal:** Small GUI app. User enters album name (+ optional artist). App downloads audio from YouTube, verifies the correct album/tracklist against a reference database, embeds lyrics, tags metadata (optionally via MusicBrainz Picard), and writes to `Music/Artist/Album/`.

**Language preferences:** Python / Rust (primary), Go / Java / Kotlin (secondary).

---

## Bottom-line recommendation

**Use Python.** For this specific job the best-of-breed building blocks are Python-native or Python-first:

- `yt-dlp` — the de-facto YouTube/audio downloader (Rust crates are just wrappers that shell out to the `yt-dlp` binary anyway).
- `musicbrainzngs` + MusicBrainz API — free, no API key, full release/tracklist data.
- `mutagen` — audio tagging; it is the library Picard itself uses.
- `lrxy` — fetch + embed synced lyrics (LRCLib, Apple Music, MusixMatch).
- `PySide6` — mature, LGPL, free for closed-source, native Qt widgets.

**Rust is a viable alternative** if you specifically want a single native binary and/or want to learn Rust, but you will pay an "ecosystem tax": GUI is less mature, and you'll still shell out to `yt-dlp` for downloading; MusicBrainz/lyrics/tagging crates are usable but smaller and less battle-tested than the Python equivalents.

Go/Java/Kotlin are not recommended here — they offer no advantage and add friction (no native `yt-dlp` equivalent, thinner MusicBrainz/lyrics/tagging libraries, heavier GUI stories).

---

## Decision matrix by concern

| Concern | Python (recommended) | Rust (alternative) | Notes |
|---|---|---|---|
| **Language / runtime** | Python 3.10+, CPython | Rust 1.85+, stable toolchain | Python ships on most systems; Rust gives a self-contained binary. |
| **GUI** | PySide6 (Qt for Python), LGPL | Slint, Dioxus, Tauri, Iced, egui | PySide6 is the most mature "real desktop app" option. Rust GUI is usable but still maturing (accessibility/IME gaps in several crates per 2025 surveys). |
| **YouTube download** | `yt-dlp` (lib or CLI) | `yt-dlp` / `ytd_rs` crates (wrap the `yt-dlp` binary) | `yt-dlp` is the undisputed choice; 1,800+ sites, actively updated against YouTube breaking changes. |
| **Audio conversion / extraction** | `ffmpeg` (system dep, called by yt-dlp) | `ffmpeg` (system dep) | Required to extract audio (mp3/flac/m4a) and embed thumbnails. |
| **Album/tracklist lookup** | `musicbrainzngs` (MusicBrainz WS/2) | `musicbrainz-rs` crates | MusicBrainz: free, no key, rate limit ~1 req/s. Discogs as secondary (needs OAuth token). |
| **Lyrics fetch + embed** | `lrxy` (LRCLib, Apple Music, MusixMatch) | `lyricsync`, `lyrics_fetcher`, `lyrics-sidecar` | LRCLib is free and key-less; good default. |
| **Metadata tagging** | `mutagen` (ID3, FLAC, MP4, Vorbis…) | `lofty` (MP3, FLAC, MP4, OGG…) | Mutagen is the standard; Picard uses it internally. |
| **"Run Picard"** | Launch Picard GUI manually for review; cannot be fully automated headless (per MetaBrainz docs) | Same — Picard is a separate Python app | Better approach: tag programmatically with mutagen, then optionally open the folder in Picard for a human sanity check. |
| **File organization** | `pathlib` / `os` | `std::fs` / `walkdir` | Trivial in both. |
| **Packaging / distribution** | PyInstaller, Nuitka, or `uv`/`pipx` | `cargo build --release`, `cargo-tauri`, `cargo-bundle` | Rust wins on binary size/single-file; Python fine if target machine has Python. |
| **License (closed-source friendly)** | PySide6 LGPL ✅, `yt-dlp` GPL (runtime use OK, careful if redistributing) | Most GUI crates MIT/Apache ✅; `yt-dlp` crate GPL-3.0 | Review licenses before shipping. |

---

## Detailed notes

### 1. Language
- **Python:** fastest path. `yt-dlp`, `musicbrainzngs`, `mutagen`, `lrxy`, and Picard itself are all Python. You mostly glue existing tools together.
- **Rust:** choose if you want a single `.exe`, strong typing, or are building this to learn Rust. Expect to write more glue code and shell out to `yt-dlp`/`ffmpeg` binaries regardless.
- **Go/Java/Kotlin:** skip. No clear advantage; you'd be rebuilding what Python crates already provide.

### 2. GUI
**Python**
- `PySide6` (Qt for Python, LGPL) — recommended for a professional desktop app. Native widgets, Qt Designer for visual layout, good docs, large community. `PyQt6` is equivalent technically but GPL/commercial ($$$), so prefer PySide6 unless you already know PyQt.
- `Tkinter` — zero install, good for a quick throwaway prototype, dated look.
- `CustomTkinter` — modern wrapper over Tkinter, minimal learning curve.
- `Flet` — Flutter-backed, modern UI, single codebase desktop/web/mobile; smaller community, newer.

**Rust**
- `Slint` — declarative DSL, Qt-like, good docs/IDE plugin, GPLv3/commercial dual license (free for open-source/desktop).
- `Dioxus` — React-like (`rsx!` macro), WebView/WGPU rendering, broadest platform reach.
- `Tauri` — Rust backend + system WebView frontend (HTML/JS/CSS). Lightest binary, but you manage two stacks.
- `Iced` — Elm-style retained mode, pure Rust, good for form-driven tools.
- `egui` — immediate mode, pure Rust, easiest to start, best for tools/prototypes, less suited to polished business UIs.

### 3. YouTube download
Use `yt-dlp`. It is actively maintained, supports 1,800+ sites, and handles YouTube's frequent player/breaking changes far better than any pure-Rust downloader (e.g. `rustube` is noted as outdated/non-functional).
- Python: `pip install yt-dlp`, call via `yt_dlp.YoutubeDL` or subprocess.
- Rust: `yt-dlp` / `ytd_rs` crates are async wrappers around the `yt-dlp` binary (they auto-download `yt-dlp` + `ffmpeg`).
- Requires `ffmpeg` on PATH for audio-only extraction and thumbnail embedding.

### 4. Tracklist cross-reference (verify correct album)
- **Primary:** MusicBrainz API (`/ws/2/`). Search release by artist + album title → get release MBID → fetch release with `recordings` include for the full tracklist, durations, dates, labels, barcodes, cover-art archive IDs. Free, no API key, ~1 request/sec rate limit.
- **Secondary:** Discogs API (`api.discogs.com`) — good for releases missing from MusicBrainz; requires an OAuth application/token and has stricter rate limits.
- Matching strategy: search MusicBrainz by `artist + release`, present top candidates to the user in the GUI for confirmation (MetaBrainz explicitly advises human review of matches; automation is good but not infallible).

### 5. Lyrics
- **Default/free:** LRCLib (community-sourced, synced LRC, no API key).
- **With keys:** Musixmatch, Apple Music (word-by-word).
- Python: `lrxy` — fetch + embed directly into audio tags (LRC/TTML/SRT), batch, skip-if-exists. Built on `mutagen`.
- Rust: `lyricsync`, `lyrics_fetcher`, `lyrics-sidecar`.

### 6. Metadata tagging
- Python: `mutagen` — read/write ID3 (MP3), Vorbis comments (FLAC/OGG), MP4 atoms. Handles embedded cover art (tricky but doable; baseline-JPG caveat per Picard docs).
- Rust: `lofty` — equivalent, smaller ecosystem.
- Picard: cross-platform MusicBrainz tagger (GPLv2+, Python). Can be launched with files pre-loaded, but **cannot be fully automated headless** (no CLI save). Best workflow: your app tags files with `mutagen`, then optionally opens the album folder in Picard for the user to verify/save.

### 7. Output layout
`Music/<Artist>/<Album>/<track> - <title>.ext` — sanitize filesystem-illegal characters. Standard `pathlib`/`std::fs` work; Picard's naming scripts are a good reference pattern if you later want scripting.

---

## Suggested stack (primary)

| Layer | Choice |
|---|---|
| Language | Python 3.11+ |
| GUI | PySide6 |
| Download | `yt-dlp` + `ffmpeg` |
| Metadata lookup | `musicbrainzngs` (MusicBrainz), Discogs as fallback |
| Lyrics | `lrxy` (LRCLib default) |
| Tagging | `mutagen` |
| Picard | Launch manually for review (not automated) |
| Packaging | PyInstaller / Nuitka (or ship source + requirements) |

## Suggested stack (Rust variant)

| Layer | Choice |
|---|---|
| Language | Rust |
| GUI | Slint or Dioxus |
| Download | `yt-dlp` crate (wraps `yt-dlp` binary) + `ffmpeg` |
| Metadata lookup | `musicbrainz-rs` / raw HTTP to MusicBrainz + Discogs |
| Lyrics | `lyricsync` / `lyrics_fetcher` |
| Tagging | `lofty` |
| Packaging | `cargo build --release` |

## Open questions to resolve before building
1. **Python vs Rust?** (affects GUI choice and packaging)
2. **Do you want fully automated tagging, or a "review in Picard" step?** (Fully automated risks wrong matches; Picard review is safer but manual.)
3. **Output format?** MP3 (widest compatibility) vs FLAC (lossless, larger).
4. **Platform target?** Windows/macOS/Linux — affects GUI and packaging decisions.

---

## Sources consulted
- yt-dlp / `yt-dlp` / `ytd_rs` crates (crates.io, docs.rs, GitHub)
- `musicbrainzngs` (PyPI), MusicBrainz API docs (musicbrainz.org)
- MetaBrainz Picard docs & community discourse (Picard cannot be automated headless)
- `mutagen` (readthedocs), `lrxy` (PyPI/GitHub)
- Rust GUI: 2025 survey (boringcactus), Qiita/Rust community comparisons, Slint/Dioxus/Iced/Tauri docs
- Discogs API (api.discogs.com) via MusicBrainz userscripts reference
