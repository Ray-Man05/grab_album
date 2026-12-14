# Grab Album — Issue Register

Living record of bugs and quality problems found while using the app. Each
entry is kept after it is fixed: it says what was wrong, what fixed it, and
when. New entries go at the bottom of the table and get the next `BUG-###` id.

- **Reported** — when the problem was first observed.
- **Fixed** — when the fix landed on `master` (blank while open).
- **Verified** — when the fix was confirmed against the affected album.

Statuses: `Open` → `Investigating` → `Fix in progress` → `Fixed` (awaiting
verification) → `Verified` · or `Won't fix` / `Can't reproduce`.

Timestamps are local dates (`YYYY-MM-DD`); add a time (`YYYY-MM-DD HH:MM`) when
it matters. Dates before 2026-12-13 are not recorded — the issues below were
reported verbally and written down the same day.

> **Shipped in v0.1.1 (2026-12-14).** The
> `fix/album-matching-and-redownload` branch is merged and published. It carried
> the fixes for BUG-001 to BUG-003 and BUG-005 to BUG-007, the tool-download
> retry/resume fix, and the keep/overwrite prompt for albums already on disk.
> Verification notes remain per entry where a real album was not re-tested.

## Summary

| ID | Album / area | Symptom | Severity | Status | Reported | Fixed |
|---|---|---|---|---|---|---|
| [BUG-001](#bug-001--the-sickness--disturbed) | *The Sickness* — Disturbed | Missing cover art; "Down with the Sickness" is the 3:37 edit instead of the 4:38 album version | High | Fixed in v0.1.1 | 2026-12-13 | 2026-12-14 |
| [BUG-002](#bug-002--indestructible--disturbed) | *Indestructible* — Disturbed | Low-resolution cover; tracks start with a spoken disclaimer; whole album sounds low quality | High | Fixed in v0.1.1 | 2026-12-13 | 2026-12-14 |
| [BUG-003](#bug-003--glow--countless-skies) | *Glow* — Countless Skies | No cover art | Medium | Fixed in v0.1.1 | 2026-12-13 | 2026-12-14 |
| [BUG-004](#bug-004--new-dawn--countless-skies) | *New Dawn* — Countless Skies | Lyrics for "Ethereal" are not accurate | Low | Won't fix (LRCLIB data) | 2026-12-13 | — |
| [BUG-005](#bug-005--all-downloads--slow-link-stall) | All downloads | A matched track hangs for minutes, then fails after the yt-dlp update also times out | High | Fixed in v0.1.1 | 2026-12-13 | 2026-12-14 |
| [BUG-006](#bug-006--all-downloads--403-on-video-data) | All downloads | A matched track fails with `HTTP Error 403: Forbidden` while every other track downloads | High | Fixed in v0.1.1 | 2026-12-13 | 2026-12-14 |
| [BUG-007](#bug-007--all-downloads--age-gated-tracks) | All downloads | Suspected that the 403 was an age gate; age-restricted tracks need a signed-in account | Medium | Fixed in v0.1.1 | 2026-12-13 | 2026-12-14 |

## Cross-cutting themes

Worth reading before fixing individual entries:

1. **Source selection was the common cause of BUG-001 and BUG-002.** Track audio
   used to come from `ytsearch1:{artist} - {title}` (`download.rs`), which takes
   the first YouTube result. The branch now compares ten flat search hits,
   scores duration against the MusicBrainz track length, prefers official
   artist/Topic channels and rejects previews, live versions and re-uploads.
   This closes both bugs in one place.
2. **Cover art used to be a single unretried request to one URL.**
   `fetch_cover()` (`download.rs`) asked
   `coverartarchive.org/release/{id}/front-500` and gave up on any non-2xx. It
   now asks for `front-1200` first, falls back to the full scan and then to the
   release group, retries transient archive.org errors, and validates that the
   response really is an image.
3. **Lyrics quality is bounded by LRCLIB data.** The client still filters by
   duration (±5 s) and cannot correct a bad transcription. It now ranks every
   qualifying search record by album match and exact duration instead of taking
   the first one. BUG-004 is closed as `Won't fix`: all three LRCLIB records for
   "Ethereal" carry byte-identical lyrics, so there is no better version to
   select.
4. **A re-download used to keep stale files silently.** The pipeline skipped any
   track file that already existed and reused `cover.jpg`, so trying an album
   again after a fix could leave the bad audio in place. It now stops before
   writing, reports how many tracks are already in the folder, and the UI offers
   **Keep** (download only missing tracks) or **Overwrite** (replace every track
   and refresh the artwork). Nothing is replaced without that choice.
5. **A single `403` used to kill a track permanently.** YouTube answers a stale
   or rate-limited stream URL with `HTTP 403: Forbidden` on the media host, not
   on the page itself. yt-dlp does not retry that error, and the app only made
   one download attempt per track, so a fresh URL was never requested. A failed
   track is now retried up to three times; each attempt extracts new stream URLs
   and the album still moves on if all attempts fail.
6. **Age restriction is a different failure, not a 403.** An age-gated video
   fails while yt-dlp reads the watch page (`Sign in to confirm your age`); no
   media URL is requested. Only cookies from a signed-in account can clear it.
   The app now detects that message, explains it, and does not waste the retry
   loop or a yt-dlp update on it.

## Details

---

### BUG-001 — *The Sickness* — Disturbed

| Field | Value |
|---|---|
| **ID** | BUG-001 |
| **Reported** | 2026-12-13 |
| **Severity** | High |
| **Status** | Fixed in v0.1.1 |
| **Area** | Artwork, track matching |
| **Album** | *The Sickness* — Disturbed (2000) |
| **Affected tracks** | "Down with the Sickness" (confirmed); check the rest of the album |

**Symptoms**

- No embedded cover art on the downloaded tracks (and no usable folder cover).
- "Down with the Sickness" is **3:37**, the short/radio edit, instead of the
  **4:38** album version.

**Expected**

- Every track carries the album cover, matching the other correctly ripped
  albums.
- Album tracks are the full album versions; singles/edits never take priority.

**Evidence to capture when reproducing**

- `ffprobe` duration of the downloaded file vs. the MusicBrainz track length.
- Whether `cover.jpg` exists in the album folder and whether the audio file has
  an embedded picture stream.
- The MusicBrainz release ID the app resolved, and whether
  `coverartarchive.org/release/<id>/front-500` returns 200.

**Suspected cause (not yet reproduced)**

- *Artwork:* the resolved release has no front image in the Cover Art Archive,
  and `fetch_cover()` has no release-group fallback.
- *Duration:* `ytsearch1:` returned a radio-edit/single upload first; there is
  no duration comparison against the album track.

**Fix** (branch `fix/album-matching-and-redownload`)

- *Track matching:* `download.rs` now asks yt-dlp for ten flat search hits
  (`--flat-playlist -J`), ranks them, and downloads the chosen video by ID.
  Ranking strongly prefers a duration within 2 s of the MusicBrainz length,
  then the artist's own channel or `- Topic` channel, then an unmodified title;
  "live", "cover", "lyrics", "reaction", "preview", "sampler" and similar are
  penalised. A hit more than 45 s off the album length (or far shorter than the
  album track) is rejected. If every hit is unusable the track fails with
  "no upload matches the album version (4:38)" instead of writing a radio edit.
- *Artwork:* `fetch_cover()` requests `front-1200` first, then the full scan,
  then the release-group image, retries once on a transient failure, and
  rejects responses that are not JPEG/PNG/WebP. `front-500` is no longer used.
- Reproduced against a real search: the app now picks the official audio
  (4:39) over the official music video (3:38). The Cover Art Archive check
  shows the US release and the release group max out at 500 px, while the XE
  pressing has 1200 px; missing art is fixed either way.

**Verification**

- [x] Album re-downloaded with **Overwrite** on 2026-12-13: `cover.jpg` present
      (500×500) and an attached picture stream in the `.opus` file.
- [x] "Down with the Sickness" is 4:38.7 (`ffprobe` 278.74 s), and every track
      matched an official audio upload.
- [x] Re-running the album with **Keep** downloaded nothing and logged
      "no new files; 12 track(s) already present".

---

### BUG-002 — *Indestructible* — Disturbed

| Field | Value |
|---|---|
| **ID** | BUG-002 |
| **Reported** | 2026-12-13 |
| **Severity** | High |
| **Status** | Fixed in v0.1.1 |
| **Area** | Artwork quality, track matching, audio quality |
| **Album** | *Indestructible* — Disturbed (2008) |
| **Affected tracks** | "Inside the Fire" (confirmed); likely the whole album |

**Symptoms**

- Cover art is visibly low resolution.
- Tracks begin with a **spoken disclaimer/intro** before the music ("Inside the
  Fire" confirmed) — something other than the song alone was downloaded.
- The album as a whole sounds **low quality** compared with good sources.

**Expected**

- The clean album track, no spoken intro or commentary.
- The best available audio, not a low-bitrate re-upload.
- A cover at least as good as the original album scan.

**Evidence to capture when reproducing**

- Cover dimensions (`ffprobe`/image metadata) and the source URL used.
- First 10 seconds of "Inside the Fire" (does it contain speech?).
- `ffprobe` bitrate/codec of the downloaded audio.
- The YouTube video ID/title/channel that yt-dlp selected.

**Suspected cause (not yet reproduced)**

- *Cover:* `fetch_cover()` requests `front-500`, a **500 px thumbnail** by
  design, even when the archive holds a much larger scan.
- *Intro / quality:* the first `ytsearch1:` hit is a re-upload rather than the
  official album upload; no channel preference, duration check or bitrate
  preference is applied.

**Fix** (branch `fix/album-matching-and-redownload`)

- *Cover:* same artwork chain as BUG-001 — `front-1200` instead of the 500 px
  thumbnail, full scan and release-group fallbacks, one retry, image validation.
  The live check returns a 1200×1200 release-group image for this album.
- *Spoken intro / quality:* the ranked search from BUG-001 rejects the
  re-upload-with-commentary case (title penalties for "preview", "commentary",
  "interview", "review", "live", "cover") and prefers the official artist or
  Topic upload, which also carries the best public audio. A hit whose length is
  more than 45 s from the MusicBrainz track is never downloaded.
- A live search for "Inside the Fire" ranks the official channel's 3:54 upload
  first and rejects the 5:00 music video and the lyric re-uploads.
- The audio codec settings were already optimal (`bestaudio`,
  `--audio-quality 0`, Opus copied untouched); the low quality came from the
  chosen upload, not from the transcode.

**Verification**

- [ ] Delete the album folder, then re-download (existing files are skipped).
- [ ] No speech before the music on any track.
- [ ] Cover is high resolution (≥ 1000 px on the long edge).
- [ ] Audio quality is representative of the best public upload.

---

### BUG-003 — *Glow* — Countless Skies

| Field | Value |
|---|---|
| **ID** | BUG-003 |
| **Reported** | 2026-12-13 |
| **Severity** | Medium |
| **Status** | Fixed in v0.1.1 |
| **Area** | Artwork |
| **Album** | *Glow* — Countless Skies |
| **Affected tracks** | All |

**Symptoms**

- No cover art at all, neither in the folder nor embedded.

**Expected**

- A cover whenever the Cover Art Archive has one for the release **or its
  release group**.

**Evidence to capture when reproducing**

- The resolved release ID and the HTTP status from
  `coverartarchive.org/release/<id>/front-500`.
- Whether `coverartarchive.org/release-group/<rg-id>/front-500` has an image.

**Suspected cause (not yet reproduced)**

- The release has no front image attached in the Cover Art Archive; the client
  never falls back to the release-group image.

**Fix** (branch `fix/album-matching-and-redownload`)

- `fetch_cover()` now receives the release-group MBID from `AlbumTags` and tries
  `coverartarchive.org/release-group/<rg>/front-1200` and `/front` after the
  release's own two URLs. Transient failures are retried once.
- The live check for *Glow* returns a 1200×1200 image at `front-1200` and a
  4000×4000 scan at `/front`.
- A failure is now reported on the progress event ("No album artwork: …")
  instead of disappearing silently.

**Verification**

- [ ] Delete the album folder, then re-download.
- [ ] Cover present and identical to the official album art.
- [ ] Works for a release that only has release-group art.

---

### BUG-004 — *New Dawn* — Countless Skies

| Field | Value |
|---|---|
| **ID** | BUG-004 |
| **Reported** | 2026-12-13 |
| **Severity** | Low |
| **Status** | Won't fix (LRCLIB data) |
| **Area** | Lyrics |
| **Album** | *New Dawn* — Countless Skies |
| **Affected tracks** | "Ethereal" (confirmed); spot-check the rest |

**Symptoms**

- Embedded lyrics for "Ethereal" are not 100 % accurate.

**Expected**

- The best lyrics LRCLIB has for this recording. If LRCLIB only has an
  imperfect transcription, that is acceptable — but the app should not pick a
  *worse* record when a better one exists.

**Evidence to capture when reproducing**

- The raw LRCLIB response for the exact and search endpoints.
- Which record the client selected and its duration/album fields.
- Whether the mismatch is transcription errors ("best available") or a
  wrong-version/wrong-song record ("selection bug").

**Suspected cause (not yet reproduced)**

- Either the LRCLIB record itself is imperfect (data, not code), or the client
  takes the **first** duration-matching search result (`lyrics.rs:152`,
  `find_map`) without preferring an exact album/duration match.

**Fix / outcome** (branch `fix/album-matching-and-redownload`)

- Code change kept: `lyrics.rs` now reads the record's `albumName` and ranks
  every duration-qualifying search hit instead of taking the first
  (`find_map` → scored `max_by_key`). An album-title match is worth 40 points
  and an exact duration match 30, so a live/compilation record no longer wins
  just because it appears earlier in the list.
- **The improvement does not change this track.** LRCLIB returns three records
  for "Ethereal" — albums *New Dawn*, *Countless Skies* and *Countless Skies
  (EP)*, all at 364–365 s — and their plain lyrics are byte-identical
  (SHA-256 prefix `4569326BEA2AAF14`). There is no better record to select, so
  the entry is closed as `Won't fix`; the imperfection is in the database.

**Verification**

- [x] The selected record is the best available one: the *New Dawn* record wins
      the new ranking, and all candidates carry the same text.
- [x] No better record exists, so the entry is closed as `Won't fix` with the
      raw LRCLIB evidence recorded above.

---

### BUG-005 — All downloads — slow link stall

| Field | Value |
|---|---|
| **ID** | BUG-005 |
| **Reported** | 2026-12-13 |
| **Severity** | High |
| **Status** | Fixed in v0.1.1 |
| **Area** | Download / network handling |
| **Album** | *The Sickness* — Disturbed (observed on a re-download) |
| **Affected tracks** | "Down With the Sickness" (observed); any track on a slow link |

**Symptoms**

- The matched track ("Down with the Sickness", official audio, 4:39) showed no
  progress for about four and a half minutes.
- `yt-dlp` then failed with a `googlevideo.com` read timeout after three
  internal retries.
- The app's recovery update failed too (`api.github.com` read timeout), and the
  track was marked failed even though a plain retry might have worked.

**Evidence**

- Log timeline: match at 19:52:39, failure at 19:57:14, update failure at
  19:57:42, giving up after 3 retries.
- At 20:15, the same video (`aEx8XyOvmnM`) downloaded in 11.6 s with a 60 s
  socket timeout and in 10.8 s with the old 20 s/3-retry settings. The link had
  recovered, so the failure was a **transient CDN stall**, not a permanently
  broken URL.
- On the same machine: GitHub API 0.9 s, YouTube 3.9 s, a googlevideo host 3.2 s
  over IPv4; the machine has no global IPv6 route. The link works but is slow
  and bursty.
- Settings in use: `--socket-timeout 20 --retries 3`, no hard deadline on the
  child process, no progress output during a download.

**Cause**

1. A transient googlevideo stall exceeded the 20 s read timeout and the three
   retries. On a bursty link that budget is tight, but the stall itself was
   environmental.
2. The app only retried a failed track **if the yt-dlp update succeeded**. A
   timed-out GitHub check therefore turned a transient CDN error into a failed
   track — the retry that would have succeeded was skipped. This is the code
   defect behind the report.
3. `.output()` waited forever; a hung yt-dlp could stall the whole album with no
   further log lines, which is what "won't budge" looks like.

**Fix** (branch `fix/album-matching-and-redownload`)

- yt-dlp now runs with `--socket-timeout 60`, `--retries 5` and
  `--fragment-retries 5` for tracks (search: same socket timeout, 5 retries).
- A shared bounded runner drains stdout/stderr on reader threads, emits a
  heartbeat every 15 s ("still working (Ns)…"), and kills the process tree after
  10 minutes for a track, 3 minutes for a search and 3 minutes for a tool
  update. The Windows PyInstaller child process is killed with `taskkill /T`.
- After a failed track, the app updates yt-dlp once per album and retries the
  download **even if the update fails**, logging the update error separately.
- The update command itself is bounded, and a timeout no longer triggers a
  24 MB managed-copy download over the same stalled link.

**Verification**

- [x] Unit tests: bounded runner captures output and kills a hung child.
- [x] The failing video re-downloaded in 11.6 s with the new settings (10.8 s
      with the old ones) once the link recovered, proving the URL and format
      flags are fine.
- [x] `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt
      --check` and `node --check` are clean.
- [x] Re-ran the album on 2026-12-13 over the same bursty link: all 12 tracks
      completed, heartbeat lines appeared on slower tracks, and track 4
      ("Down With the Sickness", 4:39) downloaded on the first attempt.

---

### BUG-006 — All downloads — 403 on video data

| Field | Value |
|---|---|
| **ID** | BUG-006 |
| **Reported** | 2026-12-13 |
| **Severity** | High |
| **Status** | Fixed in v0.1.1 |
| **Area** | Download / network handling |
| **Album** | *The Sickness* — Disturbed (observed on a re-download) |
| **Affected tracks** | "Down With the Sickness" (observed); any track whose stream URL is stale or denied |

**Symptoms**

- The matched track ("Down with the Sickness", official audio, 4:39) failed
  immediately after selection with:
  `ERROR: unable to download video data: HTTP Error 403: Forbidden`.
- The failure appeared on the first track of the run; the remaining tracks
  downloaded normally, so the video and album match were fine.

**Evidence**

- App log: `[09:16:59 PM] Failed Down With the Sickness: ERROR: unable to
  download video data: HTTP Error 403: Forbidden`.
- The exact video (`aEx8XyOvmnM`) downloaded in 12.6 s with the same yt-dlp
  arguments minutes later, and the rest of the album completed in about four
  minutes (tracks 5–12 written between 21:17:23 and 21:19:58).
- `yt-dlp --version` reported `2026.12.12`; no format-specific error was
  printed, only the media-host 403.

**Cause**

The stream URL extracted for the track was rejected by the media host, which is
what YouTube does for an expired, rate-limited or client-mismatched URL. yt-dlp
reports this as a non-retryable download error. The app made a single attempt per
track, so it never extracted a fresh URL and gave up on a track that worked on
the next request.

**Fix** (branch `fix/album-matching-and-redownload`)

- A track download is attempted up to `TRACK_ATTEMPTS` (3) times. Each attempt
  wipes the scratch directory and runs yt-dlp again, which re-extracts stream
  URLs.
- The first failure of an album still checks yt-dlp for an update once; later
  attempts wait 2 s before retrying, so a rate-limited host gets a short break.
- The attempt number is logged (`Retrying the track (2/3)…`) and the album
  continues to the next track when all attempts fail.

**Verification**

- [x] The exact video downloads successfully with the current yt-dlp and flags
      (12.6 s).
- [x] The album completed 11 of 12 tracks in the same run; only the 403 track
      failed before the fix.
- [x] `cargo test` (81 passed, 4 ignored), `cargo clippy --all-targets -- -D
      warnings` and `cargo fmt --check` are clean.
- [x] Built-app run: a forced first-attempt `403` (test wrapper around the real
      yt-dlp) logged `yt-dlp failed — checking for an update, then retrying the
      track…`, then `Retrying the track (2/3).`, and the track downloaded on the
      retry.
- [ ] A natural `403` has not occurred since the fix; watch the next real run.

---

### BUG-007 — All downloads — age-gated tracks

| Field | Value |
|---|---|
| **ID** | BUG-007 |
| **Reported** | 2026-12-13 |
| **Severity** | Medium |
| **Status** | Fixed in v0.1.1 |
| **Area** | YouTube authentication |
| **Album** | Not observed on a specific album; raised while diagnosing BUG-006 |
| **Affected tracks** | Any upload YouTube marks 18+ |

**Symptoms**

- The BUG-006 `HTTP 403` raised the question whether the chosen video was
  age-restricted, which would need a different fix.

**Diagnosis (2026-12-13)**

- The reported video (`aEx8XyOvmnM`, "Down with the Sickness [Official Audio]")
  is **not** age-restricted: yt-dlp reports `age_limit: 0`,
  `availability: public`, 43 formats, and a ranged request to its Opus stream
  returned `206 Partial Content`.
- Genuine age gates fail earlier and with a different message. `zykMWuCsKyw`
  and `HtVdAasjOgU` (an embeddable test trailer) both fail during extraction:
  `Sign in to confirm your age. This video may be inappropriate for some
  users.` The `web_embedded` client no longer bypasses them either.
- `R9pAIkG08kI` returns a third, separate error (`not available in your
  country`).
- Conclusion: the observed 403 was a stale/denied media URL (BUG-006), not an
  age gate. Retrying or updating yt-dlp cannot clear a real age gate.

**Fix** (branch `fix/album-matching-and-redownload`)

- yt-dlp stderr is checked for age-gate phrases (`confirm your age`, `content is
  age-restricted`, `video is age-restricted`, `account age-verification`).
  Those failures return a specific sign-in message and skip the update/retry
  loop.
- Optional `[download] cookies_file` (Netscape export) or
  `cookies_from_browser` (`firefox`, `chrome:Default`, ...) is passed to both
  the search and the track download. Both keys are empty by default, so nothing
  reads browser cookies unless the user opts in.
- A configured but missing `cookies_file` fails before downloading with the path
  in the message.

**Verification**

- [x] Unit test: the real age-gate messages are recognised, the media-host 403
      is not, and the cookie-configured message differs.
- [x] Unit test: cookie arguments are opt-in, the file takes precedence, a
      missing file is rejected, and whitespace is trimmed.
- [x] Live probes of three age-gated or blocked videos show the distinct
      extraction errors.
- [x] Built-app run with a forced age gate: the log showed
      `YouTube age-restricts this track…`, no update check and no
      `Retrying the track` line, and the next track started.
- [ ] Download one real age-gated track with a signed-in account's cookies; not
      tested (no account used for the probe).

---

## Template for new entries

```markdown
### BUG-00N — <Album> — <Artist>

| Field | Value |
|---|---|
| **ID** | BUG-00N |
| **Reported** | YYYY-MM-DD |
| **Severity** | Low / Medium / High / Critical |
| **Status** | Open |
| **Area** | Artwork / Track matching / Audio quality / Lyrics / Lookup / UI / Update |
| **Album** | *Title* — Artist (year) |
| **Affected tracks** | |

**Symptoms**

- What the user sees/hears.

**Expected**

- What should happen instead.

**Evidence to capture when reproducing**

- Commands, files, IDs, HTTP statuses.

**Suspected cause (not yet reproduced)**

- Hypothesis, clearly marked as unverified.

**Fix**

- Commit: `<sha>` — what changed and why.

**Verification**

- [ ] Check that proves the fix.
```
