# MusicBrainz Catalog Size Analysis — Cost of a Bundled Artist/Album Index

**Question:** how much space would it take to ship an offline list of artist and album names, versus caching only the names a user has already downloaded?

**Date:** 2026-12-02. MusicBrainz counts are from that day. This is an analysis only — nothing has been implemented.

---

## Bottom line

- **Full catalog, names only:** ~160 MB of raw UTF-8 text, **~48–72 MB compressed** (48–56 MB with xz/zstd, up to ~72 MB with gzip). Decompressed it is ~160 MB resident, or ~35–45 MB if held as a front-coded/FST index.
- **A personal library (100–500 artists):** **tens to hundreds of KB**, even with one MusicBrainz ID per album.
- **IDs are the expensive part, not names.** 4.68M 16-byte UUIDs add ~75 MB and are essentially incompressible. Names alone are cheap; stable identity is what costs.
- **Recommendation:** do not bundle the catalog. Keep the current on-demand MusicBrainz lookup and cache per artist (a few hundred KB), or at most ship a top-100k popular-artist/album list (~2.6 MB raw).

---

## Source data (2026-12-02)

| entity | count | source |
|---|---:|---|
| artists | 3,057,783 | musicbrainz.org/statistics (API returned 3,058,662 for the same snapshot window) |
| release groups (= albums) | 4,680,091 | musicbrainz.org/statistics |
| releases (= editions of those albums) | 5,979,173 | `/ws/2/release?query=*` |
| recordings (= tracks) | 41,217,531 | `/ws/2/recording?query=*` |

For context on how much is being thrown away: the full database is a ~7 GB bzip2 dump and ~20–25 GB in PostgreSQL. The analysis below covers only names, not relationships, dates, labels, or artwork.

---

## Measured name lengths

Four independent samples, each with a different bias:

| sample | n | mean bytes | median | p90 | bias |
|---|---:|---:|---:|---:|---|
| MusicBrainz release-group titles | 386 | 24.1 | 19 | 49 | Long: first 100 albums each of Radiohead, Taylor Swift, Aphex Twin, The Beatles (remixes, subtitles) |
| Deezer album titles | 8,817 | 14.1 | 9 | 31 | Short: search results ranked by popularity ("Love", "Move") |
| Deezer artist names (unique) | 6,217 | 10.7 | 10 | 17 | Short: same popularity bias |
| Local `Music` folder (this machine) | 16 artists / 79 albums | 9.9 / 14.6 | 9.5 / 11 | — | Small, personal library of popular music |

Working values used throughout: **16 bytes per artist name, 22 bytes per album title** (+1 byte separator). That sits between the MusicBrainz sample (long) and the Deezer sample (short). All totals below scale linearly, so treat them as **±25%**.

---

## Full catalog bundle (names only)

| scope | rows | raw UTF-8 | gzip -9 | xz / zstd -19 |
|---|---:|---:|---:|---:|
| artist names only | 3.06M | 52 MB | 20–23 MB | 16–18 MB |
| + album titles (release groups) | 4.68M | **160 MB** | **61–72 MB** | **48–56 MB** |
| + every release edition title | 5.98M | 190 MB | 72–85 MB | 57–66 MB |
| + 16-byte MBIDs | — | +75 MB | +75 MB | +75 MB |

Assumptions: artist line = 17 B, album line = 23 B, gzip ratio 0.38–0.45, xz/zstd ratio 0.30–0.35 (see Method). Using release groups instead of releases is free and drops ~20% of rows by removing duplicate editions.

Operational notes if this were shipped:

- **Memory, not disk, is the real cost.** 160 MB of UTF-8 strings loaded into a Rust/JS heap; an FST or front-coded index gets that to roughly 35–45 MB.
- **Decompression is fast:** zstd on 60 MB is ~50–100 ms, gzip ~250–350 ms (approximate, hardware-dependent).
- **Install size:** the current release binary is 12.1 MB, so a full index makes the app 5–6× larger.

---

## What drives the size

1. **IDs.** 16 random bytes each, incompressible. Text UUIDs (36 B) are worse. Mapping a chosen result to a MusicBrainz entity is the only thing that truly requires an ID — and the app already resolves that online after selection.
2. **Editions vs albums.** 5.98M releases vs 4.68M release groups: 22% of rows are duplicate editions of the same album.
3. **Non-studio content.** Bootlegs, live albums, and compilations are a large share of MusicBrainz. Restricting to official albums is estimated to cut another 30–50% (estimate, not measured).
4. **Duplicate titles.** "Greatest Hits" and friends appear many times; deduplicating titles alone is estimated at 10–20% (estimate).
5. **Search mode.** Prefix autocomplete on a sorted list is nearly free (binary search). Typo/substring matching needs an n-gram index, typically 2–3× the raw text — that is what turns a 50 MB bundle into a 150 MB one.

---

## Personal-library subset (artists already downloaded from)

Row model: 17 B per artist (stored once) + 23 B per album, names only.

| library | album names | raw | gzip | xz | + 16 B MBID per album |
|---|---:|---:|---:|---:|---:|
| 100 artists × 10 albums | 1,000 | 24 KB | 9 KB | 7 KB | 40 KB |
| 500 artists × 20 albums | 10,000 | 233 KB | 89 KB | 70 KB | 389 KB |
| 500 artists × 50 albums (heavy) | 25,000 | 570 KB | 217 KB | 171 KB | ~1 MB |
| **this machine's `Music` folder** | 79 | **1.5 KB** | — | — | 2.7 KB |

The local figure is a real measurement: 22 top-level folders, 16 with album subfolders, 79 albums total, 1,488 bytes as an `Artist` + indented-album text file.

Library shape matters more than artist count: this folder averages 4.9 albums per artist (median 1, max 52). For comparison, the global MusicBrainz average is 1.5 release groups per artist (4.68M / 3.06M), so a typical user's artists are well above average, but still nowhere near the catalog total.

Even the heavy case fits in a single JSON file. A SQLite table with indexes for 25k rows would be ~1–2 MB — still trivial, and unnecessary unless queries get complex.

---

## Practical options

| option | download cost | offline autocomplete | verdict |
|---|---|---|---|
| No bundle (current) | 0 | no | simplest; live search already works |
| Cache artists/albums on use | 50–500 KB | yes, for known artists | best fit for this app |
| Top-100k popular artists/albums | ~2.6 MB raw, ~1 MB compressed | yes, for popular music | reasonable middle ground |
| Full catalog | 48–72 MB compressed, 160 MB in memory | yes, everything | large installer, mostly unused |

---

## Method and caveats

**Measured directly**

- Entity counts: MusicBrainz statistics page and `/ws/2` search counts.
- Name lengths: four samples in the table above; raw byte counts via UTF-8.
- Compression anchor: a 9,705-byte blob of 386 real MusicBrainz release-group titles compressed to 4,437 B (gzip, 45.7%), 4,377 B (bz2, 45.1%), 4,304 B (xz, 44.3%), 4,369 B (zstd -19, 45.0%), 4,547 B (zstd -3, 46.9%).
- Front coding on those titles: 7,563 B, i.e. 81% of raw (little shared prefix between distinct album titles).
- Local library: folder names on this machine, compressed with zlib/bz2/lzma/zstd.

**Extrapolated (the ±25% part)**

- Whole-catalog raw sizes = exact row counts × measured mean name lengths.
- Whole-catalog compressed sizes use 0.38–0.45 (gzip) and 0.30–0.35 (xz/zstd), slightly better than the 45% measured on a 10 KB sample because deflate/xz improve with corpus size and dictionary reuse. No multi-MB MusicBrainz text blob was available to compress directly: the MusicBrainz search API was returning 503s and DNS was intermittently failing during the analysis, and the Deezer API was unreachable from the shell.
- Bootleg/duplicate-title savings (30–50%, 10–20%) and the 35–45 MB FST figure are estimates, not measurements.
- The 386-title sample over-represents long remix/classical titles; the Deezer sample over-represents short hits. The chosen 22 B/title is a deliberate midpoint.

**Reproducing**

- Counts: `GET https://musicbrainz.org/ws/2/artist?query=*&limit=1` (same for `release`, `recording`, `release-group`), plus `https://musicbrainz.org/statistics`.
- Lengths/compression: Python `zlib`, `bz2`, `lzma`, and `zstd -19` over newline-joined UTF-8 name lists.
