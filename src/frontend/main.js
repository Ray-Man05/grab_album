/* Grab Album - frontend logic
 * Talks to the Rust backend over Tauri's IPC bridge.
 */
(() => {
  "use strict";

  // -------------------------------------------------------------------------
  // DOM
  // -------------------------------------------------------------------------
  const form = document.getElementById("album-form");
  const artistInput = document.getElementById("artist");
  const albumInput = document.getElementById("album");
  const queryInput = document.getElementById("query");
  const artistSpinner = document.getElementById("artist-spinner");
  const albumSpinner = document.getElementById("album-spinner");
  const querySpinner = document.getElementById("query-spinner");
  const splitFields = document.getElementById("split-fields");
  const queryField = document.getElementById("query-field");
  const unifiedToggle = document.getElementById("unified-toggle");
  const coverArtToggle = document.getElementById("cover-art-toggle");
  const themeSelect = document.getElementById("theme-select");
  const submitBtn = document.getElementById("submit-btn");
  const submitLabel = submitBtn.querySelector(".btn-label");
  const artistError = document.getElementById("artist-error");
  const albumError = document.getElementById("album-error");
  const queryError = document.getElementById("query-error");
  const statusPanel = document.getElementById("status-panel");
  const statusText = document.getElementById("status-text");
  const statusCount = document.getElementById("status-count");
  const statusSpinner = document.getElementById("status-spinner");
  const progressBar = document.getElementById("progress-bar");
  const logEl = document.getElementById("log");
  const statusChoice = document.getElementById("status-choice");
  const keepFilesBtn = document.getElementById("keep-files");
  const overwriteFilesBtn = document.getElementById("overwrite-files");
  const openFolderBtn = document.getElementById("open-folder");
  const envDot = document.getElementById("env-dot");
  const envText = document.getElementById("env-text");
  const envEl = document.getElementById("env");
  const titlebarUpdate = document.getElementById("titlebar-update");
  const titlebarUpdateText = document.getElementById("titlebar-update-text");
  const updateYtdlpBtn = document.getElementById("update-ytdlp");
  const checkUpdateBtn = document.getElementById("check-update");
  const toolsVersion = document.getElementById("tools-version");
  const updateNote = document.getElementById("update-note");
  const settingsToggle = document.getElementById("settings-toggle");
  const settingsDrawer = document.getElementById("settings-drawer");
  const settingsClose = document.getElementById("settings-close");
  const settingsScrim = document.getElementById("settings-scrim");
  const mainEl = document.querySelector(".main");
  let settingsOpen = false;

  // -------------------------------------------------------------------------
  // Tauri bridge
  // -------------------------------------------------------------------------
  // Tauri v2 injects `window.__TAURI__` when `app.withGlobalTauri` is enabled.
  // The invoke entry point lives at `__TAURI__.core.invoke`; older builds expose
  // it at the top level, and `__TAURI_INTERNALS__.invoke` always exists. Resolve
  // whichever is present instead of betting on one shape.
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

  let bridgePromise = null;

  async function resolveBridge() {
    const deadline = Date.now() + 10000;
    while (Date.now() < deadline) {
      const global = window.__TAURI__;
      if (global && global.core && typeof global.core.invoke === "function") {
        return {
          invoke: global.core.invoke.bind(global.core),
          listen: global.event && typeof global.event.listen === "function"
            ? global.event.listen.bind(global.event)
            : null,
        };
      }
      if (global && typeof global.invoke === "function") {
        return {
          invoke: global.invoke.bind(global),
          listen: global.event && typeof global.event.listen === "function"
            ? global.event.listen.bind(global.event)
            : null,
        };
      }
      const internals = window.__TAURI_INTERNALS__;
      if (internals && typeof internals.invoke === "function") {
        return {
          invoke: (cmd, args) => internals.invoke(cmd, args),
          listen: null,
        };
      }
      await sleep(40);
    }
    throw new Error(
      "Tauri IPC bridge unavailable — the app must run inside the Tauri window."
    );
  }

  function bridge() {
    if (!bridgePromise) bridgePromise = resolveBridge();
    return bridgePromise;
  }

  async function invoke(cmd, args) {
    const api = await bridge();
    return api.invoke(cmd, args);
  }

  // -------------------------------------------------------------------------
  // Logging / status
  // -------------------------------------------------------------------------
  const MAX_LOG_LINES = 150;

  function log(message) {
    const line = document.createElement("div");
    const time = new Date().toLocaleTimeString([], {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    });
    line.textContent = `[${time}] ${message}`;
    logEl.appendChild(line);
    while (logEl.childElementCount > MAX_LOG_LINES) {
      logEl.removeChild(logEl.firstElementChild);
    }
    logEl.scrollTop = logEl.scrollHeight;
  }

  function setStatus(text, { count = "", progress = null, error = false } = {}) {
    statusText.textContent = text;
    statusText.classList.toggle("error", error);
    statusCount.textContent = count;
    progressBar.classList.toggle("error", error);
    if (progress !== null) {
      const pct = Math.max(0, Math.min(100, progress));
      progressBar.style.width = `${pct}%`;
    }
  }

  function showStatus(show) {
    statusPanel.hidden = !show;
  }

  // -------------------------------------------------------------------------
  // Validation
  // -------------------------------------------------------------------------
  function clearErrors() {
    artistError.textContent = "";
    albumError.textContent = "";
    queryError.textContent = "";
    artistInput.classList.remove("error-input");
    albumInput.classList.remove("error-input");
    queryInput.classList.remove("error-input");
  }

  function fieldError(input, errorEl, message) {
    errorEl.textContent = message;
    input.classList.add("error-input");
    input.focus();
    return false;
  }

  // -------------------------------------------------------------------------
  // Autocomplete
  // -------------------------------------------------------------------------
  // Pacing comes from config.toml through `search_config`; these are just the
  // fallbacks until the bridge answers.
  let suggestDebounce = 120;
  let suggestMinChars = 2;

  /**
   * Place a fixed-position dropdown right under its input, flipping above it
   * when there is more room up top. Using `position: fixed` keeps the list from
   * being clipped by the scrolling `<main>` and avoids adding a scrollbar.
   */
  function positionSuggestions(list, input) {
    const rect = input.getBoundingClientRect();
    const gap = 6;
    // The list should never cover the footer, so treat the footer's top edge as
    // the bottom of the usable area.
    const footer = document.querySelector(".footer");
    const bottomLimit = footer
      ? footer.getBoundingClientRect().top
      : window.innerHeight;
    const spaceBelow = bottomLimit - rect.bottom - gap;
    const spaceAbove = rect.top - gap;
    const flip = spaceBelow < 140 && spaceAbove > spaceBelow;
    const available = Math.max(120, flip ? spaceAbove : spaceBelow);

    list.style.width = `${rect.width}px`;
    list.style.left = `${rect.left}px`;
    list.style.maxHeight = `${Math.min(300, available - 8)}px`;
    if (flip) {
      list.style.top = "auto";
      list.style.bottom = `${window.innerHeight - rect.top + gap}px`;
    } else {
      list.style.bottom = "auto";
      list.style.top = `${rect.bottom + gap}px`;
    }
  }

  /**
   * Render a dropdown.
   * @param {HTMLElement} list  the <ul>
   * @param {HTMLElement} input the associated <input>
   * @param {Array<{label: string, meta?: string, value: any}>} items
   * @param {(value: any) => void} onPick
   */
  function renderSuggestions(list, input, items, onPick) {
    list.textContent = "";
    list._items = items;
    list._onPick = onPick;
    list._highlight = -1;

    if (!items.length) {
      list.hidden = true;
      return;
    }

    items.forEach((item, index) => {
      const li = document.createElement("li");
      li.setAttribute("role", "option");
      li.dataset.index = String(index);
      const title = document.createElement("div");
      title.textContent = item.label;
      li.appendChild(title);
      if (item.meta) {
        const meta = document.createElement("div");
        meta.className = "sugg-meta";
        meta.textContent = item.meta;
        li.appendChild(meta);
      }
      // mousedown (not click) so the input's blur doesn't hide the list first.
      li.addEventListener("mousedown", (event) => {
        event.preventDefault();
        pickSuggestion(list, index);
      });
      list.appendChild(li);
    });

    list.hidden = false;
    positionSuggestions(list, input);
  }

  function pickSuggestion(list, index) {
    const items = list._items || [];
    const item = items[index];
    if (!item) return;
    list.hidden = true;
    list._onPick(item.value);
  }

  /** Show a spinner inside a field while its lookup is pending. */
  function setInputBusy(input, spinner, isBusy) {
    spinner.hidden = !isBusy;
    input.setAttribute("aria-busy", isBusy ? "true" : "false");
  }

  /**
   * Replace the dropdown with a non-interactive "Searching…" row. Used when
   * there is nothing cached to show, so the wait never looks like a freeze.
   */
  function renderLoading(list, input, label) {
    list.textContent = "";
    list._items = [];
    list._onPick = null;
    list._highlight = -1;

    const li = document.createElement("li");
    li.className = "loading";
    li.setAttribute("role", "status");

    const spinner = document.createElement("span");
    spinner.className = "spinner";
    spinner.setAttribute("aria-hidden", "true");

    const text = document.createElement("span");
    text.textContent = label;

    li.append(spinner, text);
    list.appendChild(li);
    list.hidden = false;
    positionSuggestions(list, input);
  }

  /** A non-interactive row explaining why the dropdown is empty. */
  function renderNotice(list, input, label) {
    list.textContent = "";
    list._items = [];
    list._onPick = null;
    list._highlight = -1;

    const li = document.createElement("li");
    li.className = "empty";
    li.setAttribute("role", "status");
    li.textContent = label;

    list.appendChild(li);
    list.hidden = false;
    positionSuggestions(list, input);
  }

  /**
   * Scroll the dropdown just enough to reveal `node`, without using
   * `scrollIntoView`: that can scroll ancestor containers (and even the page),
   * which the global scroll handler would treat as "the page moved".
   */
  function revealItem(list, node) {
    const listRect = list.getBoundingClientRect();
    const nodeRect = node.getBoundingClientRect();
    if (nodeRect.top < listRect.top) {
      list.scrollTop -= listRect.top - nodeRect.top;
    } else if (nodeRect.bottom > listRect.bottom) {
      list.scrollTop += nodeRect.bottom - listRect.bottom;
    }
  }

  function moveHighlight(list, delta) {
    const items = list._items || [];
    if (!items.length || list.hidden) return;
    const nodes = Array.from(list.children);
    let next = list._highlight + delta;
    if (next < 0) next = nodes.length - 1;
    if (next >= nodes.length) next = 0;
    nodes.forEach((node) => node.classList.remove("highlighted"));
    nodes[next].classList.add("highlighted");
    revealItem(list, nodes[next]);
    list._highlight = next;
  }

  function bindSuggestKeys(input, list) {
    input.addEventListener("keydown", (event) => {
      if (list.hidden) return;
      if (event.key === "ArrowDown") {
        event.preventDefault();
        moveHighlight(list, 1);
      } else if (event.key === "ArrowUp") {
        event.preventDefault();
        moveHighlight(list, -1);
      } else if (event.key === "Enter" && list._highlight >= 0) {
        event.preventDefault();
        pickSuggestion(list, list._highlight);
      } else if (event.key === "Escape") {
        list.hidden = true;
      }
    });
  }

  // -------------------------------------------------------------------------
  // Suggestion cache
  // -------------------------------------------------------------------------
  // Every answer the backend gives is remembered so that retyping a query,
  // backspacing into one, or refocusing the field can be answered locally
  // before a request goes out.
  const CACHE_LIMIT = 40;
  const albumCache = new Map(); // "<artist>\u0000<artist id>\u0000<album>" -> { artist, album, items }
  const artistCache = new Map(); // "<artist>" -> suggestions
  const queryCache = new Map(); // "<free text>" -> suggestions
  let selectedRelease = null;
  let selectedLabel = "";
  let selectedAlbum = null;
  let selectedAlbumLabel = "";
  let selectedArtistId = "";
  let selectedArtistName = "";

  function normalize(value) {
    return String(value ?? "")
      .trim()
      .replace(/\s+/g, " ")
      .toLowerCase();
  }

  function cacheKey(artist, album, artistId = "") {
    return `${normalize(artist)}\u0000${artistId}\u0000${normalize(album)}`;
  }

  function trimCache(map) {
    while (map.size > CACHE_LIMIT) {
      map.delete(map.keys().next().value);
    }
  }

  function rememberAlbum(artist, album, artistId, items) {
    const key = cacheKey(artist, album, artistId);
    albumCache.delete(key);
    albumCache.set(key, { artist, album, artistId, items });
    trimCache(albumCache);
  }

  function rememberArtists(query, items) {
    const key = normalize(query);
    artistCache.delete(key);
    artistCache.set(key, items);
    trimCache(artistCache);
  }

  function rememberQuery(query, items) {
    const key = normalize(query);
    queryCache.delete(key);
    queryCache.set(key, items);
    trimCache(queryCache);
  }

  function wordsOf(value) {
    return normalize(value)
      .split(/[^\p{L}\p{N}]+/u)
      .filter(Boolean);
  }

  /**
   * Suggestions that can be derived from what is already cached for this
   * artist: an exact query, or a longer/shorter one the user is editing. The
   * cached titles are re-filtered against the current text so the list always
   * matches what is typed.
   */
  function locallyKnownAlbums(artistHint, album) {
    const artistKey = normalize(artistHint);
    const query = normalize(album);
    if (query.length < suggestMinChars) return null;
    const tokens = query.split(" ").filter(Boolean);
    if (!tokens.length) return null;

    let best = null;
    for (const entry of albumCache.values()) {
      if (normalize(entry.artist) !== artistKey) continue;
      const known = normalize(entry.album);
      // Only reuse entries that are the query or share a prefix with it.
      if (known !== query && !known.startsWith(query) && !query.startsWith(known)) {
        continue;
      }
      if (!best || known.length > normalize(best.album).length) {
        best = entry;
      }
    }
    if (!best) return null;

    return best.items.filter((release) =>
      tokens.every((token) =>
        wordsOf(release.title).some((word) => word.startsWith(token))
      )
    );
  }

  /**
   * Best local answer for an artist query: names from any cached response that
   * still match the current prefix.
   */
  function locallyKnownArtists(query) {
    const normalized = normalize(query);
    if (normalized.length < suggestMinChars) return null;
    const tokens = normalized.split(" ").filter(Boolean);
    if (!tokens.length) return null;

    const seen = new Set();
    const items = [];
    for (const cached of artistCache.values()) {
      for (const artist of cached) {
        if (seen.has(artist.id)) continue;
        if (
          tokens.every((token) =>
            wordsOf(artist.name).some((word) => word.startsWith(token))
          )
        ) {
          seen.add(artist.id);
          items.push(artist);
        }
      }
    }
    return items.length ? items : null;
  }

  /**
   * Best local answer for the unified field: reuse any cached album whose
   * artist or title matches every typed word.
   */
  function locallyKnownQuery(query) {
    const normalized = normalize(query);
    if (normalized.length < suggestMinChars) return null;
    const tokens = normalized.split(" ").filter(Boolean);
    if (!tokens.length) return null;

    const seen = new Set();
    const items = [];
    for (const cached of queryCache.values()) {
      for (const release of cached) {
        // Language editions share the release-group id, so the variant is part
        // of a row's identity.
        const key = `${release.id}|${release.variant || ""}`;
        if (seen.has(key)) continue;
        const words = wordsOf(`${release.artist} ${release.title}`);
        if (tokens.every((token) => words.some((word) => word.startsWith(token)))) {
          seen.add(key);
          items.push(release);
        }
      }
    }
    return items.length ? items : null;
  }

  function albumMeta(release) {
    const year = release.date ? release.date.slice(0, 4) : "";
    // Language editions share a title, so the variant tag is the only thing
    // that tells Sabaton's Swedish and English *Carolus Rex* apart.
    const variant = release.variant || "";
    const kind =
      Array.isArray(release.secondary_types) && release.secondary_types.length
        ? release.secondary_types.join(", ")
        : "";
    return [release.artist, year, variant, kind].filter(Boolean).join(" · ");
  }

  function renderAlbumSuggestions(releases) {
    renderSuggestions(
      albumList,
      albumInput,
      releases.map((release) => ({
        label: release.title,
        meta: albumMeta(release),
        value: release,
      })),
      (release) => {
        const title = displayTitle(release);
        albumInput.value = title;
        if (!artistInput.value.trim() && release.artist) {
          artistInput.value = release.artist;
        }
        selectedAlbum = release;
        selectedAlbumLabel = title;
        clearErrors();
      }
    );
  }

  /** Title plus the edition, so a picked language version stays visible. */
  function displayTitle(release) {
    return release.variant ? `${release.title} (${release.variant})` : release.title;
  }

  function formatRelease(release) {
    return `${release.artist} — ${displayTitle(release)}`;
  }

  function renderQuerySuggestions(releases) {
    renderSuggestions(
      queryList,
      queryInput,
      releases.map((release) => ({
        label: release.title,
        meta: albumMeta(release),
        value: release,
      })),
      (release) => {
        queryInput.value = formatRelease(release);
        selectedRelease = release;
        selectedLabel = queryInput.value;
        clearErrors();
      }
    );
  }

  function renderArtistSuggestions(artists) {
    renderSuggestions(
      artistList,
      artistInput,
      artists.map((artist) => ({
        label: artist.name,
        meta: artist.sort_name && artist.sort_name !== artist.name ? artist.sort_name : "",
        value: artist,
      })),
      (artist) => {
        artistInput.value = artist.name;
        selectedArtistId = artist.id;
        selectedArtistName = artist.name;
        selectedAlbum = null;
        selectedAlbumLabel = "";
        clearErrors();
        albumInput.focus();
      }
    );
  }

  let artistTimer = null;
  let albumTimer = null;
  let queryTimer = null;
  let artistReq = 0;
  let albumReq = 0;
  let queryReq = 0;

  async function loadArtistSuggestions(query, token) {
    const trimmed = query.trim();
    if (normalize(trimmed).length < suggestMinChars) {
      artistList.hidden = true;
      setInputBusy(artistInput, artistSpinner, false);
      return;
    }

    const cached = artistCache.get(normalize(trimmed));
    if (cached) {
      setInputBusy(artistInput, artistSpinner, false);
      renderArtistSuggestions(cached);
      return;
    }

    // Keep local matches on screen while the fresh request runs; otherwise show
    // the loading row so the gap is visible.
    const local = locallyKnownArtists(trimmed);
    if (local) {
      renderArtistSuggestions(local);
    } else {
      renderLoading(artistList, artistInput, "Searching MusicBrainz…");
    }
    setInputBusy(artistInput, artistSpinner, true);

    try {
      const artists = await invoke("search_artists", { query: trimmed });
      if (token !== artistReq) return;
      rememberArtists(trimmed, artists);
      renderArtistSuggestions(artists);
    } catch (err) {
      if (token === artistReq) {
        log(`artist search failed: ${err}`);
        if (!artistList._items.length) {
          renderNotice(
            artistList,
            artistInput,
            "Couldn't reach MusicBrainz — try again"
          );
        }
      }
    } finally {
      if (token === artistReq) setInputBusy(artistInput, artistSpinner, false);
    }
  }

  async function loadAlbumSuggestions(artistHint, query, token) {
    const artist = (artistHint || "").trim();
    const trimmed = query.trim();
    if (normalize(trimmed).length < suggestMinChars) {
      albumList.hidden = true;
      setInputBusy(albumInput, albumSpinner, false);
      return;
    }

    // Exact hit: answer from memory, no request at all.
    const exact = albumCache.get(cacheKey(artist, trimmed, selectedArtistId));
    if (exact) {
      setInputBusy(albumInput, albumSpinner, false);
      renderAlbumSuggestions(exact.items);
      return;
    }

    // Partial hit: show something immediately while the fresh query runs.
    const local = locallyKnownAlbums(artist, trimmed);
    if (local && local.length) {
      renderAlbumSuggestions(local);
    } else {
      renderLoading(albumList, albumInput, "Searching MusicBrainz…");
    }
    setInputBusy(albumInput, albumSpinner, true);

    try {
      const releases = await invoke("search_albums", {
        artist,
        album: trimmed,
        artistId: selectedArtistId,
      });
      if (token !== albumReq) return;
      rememberAlbum(artist, trimmed, selectedArtistId, releases);
      renderAlbumSuggestions(releases);
    } catch (err) {
      if (token === albumReq) {
        log(`album search failed: ${err}`);
        if (!albumList._items.length) {
          renderNotice(
            albumList,
            albumInput,
            "Couldn't reach MusicBrainz — try again"
          );
        }
      }
    } finally {
      if (token === albumReq) setInputBusy(albumInput, albumSpinner, false);
    }
  }

  async function loadQuerySuggestions(query, token) {
    const trimmed = query.trim();
    if (normalize(trimmed).length < suggestMinChars) {
      queryList.hidden = true;
      setInputBusy(queryInput, querySpinner, false);
      return;
    }

    const cached = queryCache.get(normalize(trimmed));
    if (cached) {
      setInputBusy(queryInput, querySpinner, false);
      renderQuerySuggestions(cached);
      return;
    }

    const local = locallyKnownQuery(trimmed);
    if (local && local.length) {
      renderQuerySuggestions(local);
    } else {
      renderLoading(queryList, queryInput, "Searching MusicBrainz…");
    }
    setInputBusy(queryInput, querySpinner, true);

    try {
      const releases = await invoke("search_albums_combined", { query: trimmed });
      if (token !== queryReq) return;
      rememberQuery(trimmed, releases);
      renderQuerySuggestions(releases);
    } catch (err) {
      if (token === queryReq) {
        log(`combined search failed: ${err}`);
        if (!queryList._items.length) {
          renderNotice(
            queryList,
            queryInput,
            "Couldn't reach MusicBrainz — try again"
          );
        }
      }
    } finally {
      if (token === queryReq) setInputBusy(queryInput, querySpinner, false);
    }
  }

  async function loadSearchConfig() {
    try {
      const config = await invoke("search_config");
      if (config) {
        const debounce = Number(config.debounce_ms);
        if (Number.isFinite(debounce)) suggestDebounce = Math.max(0, debounce);
        const minChars = Number(config.min_chars);
        if (Number.isFinite(minChars)) suggestMinChars = Math.max(1, minChars);
      }
    } catch (err) {
      log(`search settings unavailable, using defaults: ${err}`);
    }
  }

  const artistList = document.getElementById("artist-suggestions");
  const albumList = document.getElementById("album-suggestions");
  const queryList = document.getElementById("query-suggestions");

  artistInput.addEventListener("input", () => {
    clearErrors();
    clearTimeout(artistTimer);
    const token = ++artistReq;
    const query = artistInput.value;
    const normalized = normalize(query);
    if (normalize(selectedArtistName) !== normalized) {
      selectedArtistId = "";
      selectedArtistName = "";
    }
    if (
      selectedAlbum &&
      normalize(artistInput.value) !== normalize(selectedAlbum.artist)
    ) {
      selectedAlbum = null;
      selectedAlbumLabel = "";
    }
    const cached = artistCache.get(normalized);
    if (cached) {
      renderArtistSuggestions(cached);
      setInputBusy(artistInput, artistSpinner, false);
    } else {
      const known = locallyKnownArtists(query);
      if (known && known.length) {
        renderArtistSuggestions(known);
      } else {
        artistList.hidden = true;
      }
      setInputBusy(
        artistInput,
        artistSpinner,
        normalized.length >= suggestMinChars
      );
    }
    artistTimer = setTimeout(
      () => loadArtistSuggestions(query, token),
      suggestDebounce
    );
  });

  albumInput.addEventListener("input", () => {
    clearErrors();
    clearTimeout(albumTimer);
    const token = ++albumReq;
    const artist = artistInput.value;
    const album = albumInput.value;
    if (selectedAlbum && normalize(album) !== normalize(selectedAlbumLabel)) {
      selectedAlbum = null;
      selectedAlbumLabel = "";
    }
    const cached = albumCache.get(cacheKey(artist, album, selectedArtistId));
    if (cached) {
      renderAlbumSuggestions(cached.items);
      setInputBusy(albumInput, albumSpinner, false);
    } else {
      // Paint from cache on the keystroke itself, not after the debounce fires.
      const known = locallyKnownAlbums(artist, album);
      if (known && known.length) {
        renderAlbumSuggestions(known);
      } else {
        albumList.hidden = true;
      }
      setInputBusy(
        albumInput,
        albumSpinner,
        normalize(album).length >= suggestMinChars
      );
    }
    albumTimer = setTimeout(
      () => loadAlbumSuggestions(artist, album, token),
      suggestDebounce
    );
  });

  queryInput.addEventListener("input", () => {
    clearErrors();
    clearTimeout(queryTimer);
    const token = ++queryReq;
    const query = queryInput.value;
    // Editing the text invalidates the release that was picked from the list.
    if (selectedRelease && normalize(query) !== normalize(selectedLabel)) {
      selectedRelease = null;
      selectedLabel = "";
    }
    const normalized = normalize(query);
    const cached = queryCache.get(normalized);
    if (cached) {
      renderQuerySuggestions(cached);
      setInputBusy(queryInput, querySpinner, false);
    } else {
      const known = locallyKnownQuery(query);
      if (known && known.length) {
        renderQuerySuggestions(known);
      } else {
        queryList.hidden = true;
      }
      setInputBusy(queryInput, querySpinner, normalized.length >= suggestMinChars);
    }
    queryTimer = setTimeout(
      () => loadQuerySuggestions(query, token),
      suggestDebounce
    );
  });

  artistInput.addEventListener("focus", () => {
    albumList.hidden = true;
    queryList.hidden = true;
    if (artistList._items && artistList._items.length) {
      artistList.hidden = false;
      positionSuggestions(artistList, artistInput);
    }
  });
  albumInput.addEventListener("focus", () => {
    artistList.hidden = true;
    queryList.hidden = true;
    if (albumList._items && albumList._items.length) {
      albumList.hidden = false;
      positionSuggestions(albumList, albumInput);
    }
  });
  queryInput.addEventListener("focus", () => {
    artistList.hidden = true;
    albumList.hidden = true;
    if (queryList._items && queryList._items.length) {
      queryList.hidden = false;
      positionSuggestions(queryList, queryInput);
    }
  });

  // A fixed-position dropdown would drift if the page moves underneath it.
  // Scrolls originating inside a dropdown (wheel or keyboard highlight) move
  // the list, not the page, so they must not dismiss it.
  const hideSuggestions = (event) => {
    if (event && event.target instanceof Element && event.target.closest(".suggestions")) {
      return;
    }
    artistList.hidden = true;
    albumList.hidden = true;
    queryList.hidden = true;
  };
  window.addEventListener("resize", hideSuggestions);
  window.addEventListener("scroll", hideSuggestions, true);

  bindSuggestKeys(artistInput, artistList);
  bindSuggestKeys(albumInput, albumList);
  bindSuggestKeys(queryInput, queryList);

  document.addEventListener("pointerdown", (event) => {
    if (!artistList.contains(event.target) && event.target !== artistInput) {
      artistList.hidden = true;
    }
    if (!albumList.contains(event.target) && event.target !== albumInput) {
      albumList.hidden = true;
    }
    if (!queryList.contains(event.target) && event.target !== queryInput) {
      queryList.hidden = true;
    }
  });

  // -------------------------------------------------------------------------
  // Lookup mode (persisted across launches)
  // -------------------------------------------------------------------------
  const MODE_KEY = "grab-album.lookup-mode";
  let unifiedMode = false;

  function readMode() {
    try {
      return localStorage.getItem(MODE_KEY) === "unified";
    } catch {
      return false;
    }
  }

  function applyMode(unified, { persist = true, focus = true } = {}) {
    unifiedMode = unified;
    splitFields.hidden = unified;
    queryField.hidden = !unified;
    unifiedToggle.checked = unified;
    selectedRelease = null;
    selectedLabel = "";
    selectedAlbum = null;
    selectedAlbumLabel = "";
    hideSuggestions();
    clearErrors();

    if (persist) {
      try {
        localStorage.setItem(MODE_KEY, unified ? "unified" : "split");
      } catch {
        // Private/locked storage: the toggle still works for this session.
      }
    }
    if (focus && !settingsOpen) (unified ? queryInput : albumInput).focus();
  }

  unifiedToggle.addEventListener("change", () => {
    applyMode(unifiedToggle.checked);
  });

  // -------------------------------------------------------------------------
  // Cover art (persisted across launches; backend config is the default)
  // -------------------------------------------------------------------------
  const COVER_KEY = "grab-album.cover-art";
  let coverArt = true;

  function storedCoverArt() {
    try {
      const value = localStorage.getItem(COVER_KEY);
      return value === null ? null : value === "true";
    } catch {
      return null;
    }
  }

  function setCoverArt(enabled, { persist = true } = {}) {
    coverArt = enabled;
    coverArtToggle.checked = enabled;
    if (persist) {
      try {
        localStorage.setItem(COVER_KEY, enabled ? "true" : "false");
      } catch {
        // Private/locked storage: the toggle still works for this session.
      }
    }
  }

  coverArtToggle.addEventListener("change", () => {
    setCoverArt(coverArtToggle.checked);
  });

  async function loadCoverArtConfig() {
    const stored = storedCoverArt();
    if (stored !== null) {
      setCoverArt(stored, { persist: false });
      return;
    }
    try {
      const config = await invoke("download_config");
      setCoverArt(Boolean(config.cover_art), { persist: false });
    } catch (err) {
      log(`download settings unavailable, using defaults: ${err}`);
    }
  }

  // -------------------------------------------------------------------------
  // Theme (persisted across launches; discovered from style.css)
  // -------------------------------------------------------------------------
  const THEME_KEY = "grab-album.theme";
  const DEFAULT_THEME = "platinum";

  // Every `[data-theme="..."]` block in the stylesheet becomes an option, so
  // adding a theme is just adding a block of colors to style.css.
  function availableThemes() {
    const ids = [];
    for (const sheet of document.styleSheets) {
      let rules;
      try {
        rules = sheet.cssRules;
      } catch {
        continue;
      }
      for (const rule of rules) {
        const selector = rule.selectorText;
        if (!selector) continue;
        const match = selector.match(/\[data-theme="([^"]+)"\]/);
        if (match && !ids.includes(match[1])) ids.push(match[1]);
      }
    }
    return ids;
  }

  function themeLabel(id) {
    return id
      .replace(/[-_]+/g, " ")
      .replace(/\b\w/g, (character) => character.toUpperCase());
  }

  function applyTheme(id, { persist = true } = {}) {
    document.documentElement.dataset.theme = id;
    themeSelect.value = id;
    if (persist) {
      try {
        localStorage.setItem(THEME_KEY, id);
      } catch {
        // Private/locked storage: the theme still applies for this session.
      }
    }
  }

  function initThemes() {
    const ids = availableThemes();
    if (!ids.length) ids.push(DEFAULT_THEME);

    let stored = null;
    try {
      stored = localStorage.getItem(THEME_KEY);
    } catch {
      stored = null;
    }
    const initial = ids.includes(stored)
      ? stored
      : ids.includes(DEFAULT_THEME)
        ? DEFAULT_THEME
        : ids[0];

    themeSelect.replaceChildren(
      ...ids.map((id) => {
        const option = document.createElement("option");
        option.value = id;
        option.textContent = themeLabel(id);
        return option;
      })
    );

    applyTheme(initial, { persist: false });
    themeSelect.addEventListener("change", () => applyTheme(themeSelect.value));
  }

  // -------------------------------------------------------------------------
  // Tools and app updates
  // -------------------------------------------------------------------------
  let toolsReady = false;
  let toolsMissing = [];
  let toolsFailed = false;
  let toolsPreparing = false;
  let pendingUpdate = null;

  function setUpdateNote(text, tone = "") {
    updateNote.hidden = !text;
    updateNote.textContent = text || "";
    updateNote.title = "";
    updateNote.className = `tools-note${tone ? ` ${tone}` : ""}`;
  }

  async function loadAppVersion() {
    try {
      const version = await invoke("app_version");
      toolsVersion.textContent = `v${version}`;
    } catch {
      toolsVersion.textContent = "";
    }
  }

  async function checkForUpdates({ manual = false } = {}) {
    if (manual) {
      checkUpdateBtn.disabled = true;
      setUpdateNote("Checking for updates…");
    }
    try {
      const info = await invoke("check_app_update");
      pendingUpdate = info.available ? info : null;
      if (info.available) {
        titlebarUpdate.hidden = false;
        titlebarUpdateText.textContent = `Update to v${info.version}`;
        setUpdateNote(`v${info.version} is available.`, "ok");
        updateNote.title = info.notes || "";
        if (manual) log(`App update available: v${info.version}`);
      } else {
        titlebarUpdate.hidden = true;
        setUpdateNote(`You're on the latest version (v${info.current_version}).`, "ok");
        if (manual) log("The app is up to date.");
      }
    } catch (err) {
      // Silent at boot: dev builds and offline machines are not errors worth
      // interrupting the user for. The manual button explains what happened.
      if (manual) {
        setUpdateNote(String(err), "warn");
        log(`Update check failed: ${err}`);
      }
    } finally {
      checkUpdateBtn.disabled = false;
    }
  }

  async function installUpdate() {
    if (!pendingUpdate) {
      checkForUpdates({ manual: true });
      return;
    }
    titlebarUpdate.disabled = true;
    checkUpdateBtn.disabled = true;
    showStatus(true);
    setStatus(`Installing v${pendingUpdate.version}…`, { progress: 4 });
    log(`Installing app update v${pendingUpdate.version}…`);
    try {
      await invoke("install_app_update");
      // The app relaunches, so this normally never resolves.
    } catch (err) {
      titlebarUpdate.disabled = false;
      checkUpdateBtn.disabled = false;
      setStatus(`Update failed: ${err}`, { progress: 0, error: true });
      log(`ERROR: ${err}`);
    }
  }

  async function updateYtDlp() {
    const label = updateYtdlpBtn.textContent;
    updateYtdlpBtn.disabled = true;
    updateYtdlpBtn.textContent = "Updating…";
    setUpdateNote("Updating yt-dlp…");
    log("Updating yt-dlp…");
    try {
      const status = await invoke("update_yt_dlp");
      applyEnvStatus(status);
      setUpdateNote("yt-dlp is up to date.", "ok");
    } catch (err) {
      setUpdateNote(String(err), "warn");
      log(`yt-dlp update failed: ${err}`);
    } finally {
      updateYtdlpBtn.disabled = false;
      updateYtdlpBtn.textContent = label;
    }
  }

  checkUpdateBtn.addEventListener("click", () => checkForUpdates({ manual: true }));
  updateYtdlpBtn.addEventListener("click", updateYtDlp);
  titlebarUpdate.addEventListener("click", installUpdate);

  // -------------------------------------------------------------------------
  // Settings drawer (Tab opens; Esc, scrim or the close button dismiss)
  // -------------------------------------------------------------------------
  let settingsReturnFocus = null;

  function setSettingsOpen(open) {
    if (open === settingsOpen) return;
    settingsOpen = open;
    settingsDrawer.classList.toggle("open", open);
    settingsScrim.classList.toggle("open", open);
    settingsDrawer.setAttribute("aria-hidden", String(!open));
    settingsToggle.setAttribute("aria-expanded", String(open));

    if (open) {
      settingsReturnFocus = document.activeElement;
      settingsDrawer.removeAttribute("inert");
      mainEl.setAttribute("inert", "");
      settingsClose.focus();
    } else {
      settingsDrawer.setAttribute("inert", "");
      mainEl.removeAttribute("inert");
      const target = settingsReturnFocus;
      settingsReturnFocus = null;
      if (target && typeof target.focus === "function") target.focus();
    }
  }

  settingsToggle.addEventListener("click", () => setSettingsOpen(!settingsOpen));
  settingsClose.addEventListener("click", () => setSettingsOpen(false));
  settingsScrim.addEventListener("click", () => setSettingsOpen(false));

  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && settingsOpen) {
      event.preventDefault();
      setSettingsOpen(false);
      return;
    }
    // Plain Tab opens the drawer. Once open, Tab keeps its normal focus
    // traversal so the controls inside remain keyboard accessible.
    if (
      event.key === "Tab" &&
      !settingsOpen &&
      !event.shiftKey &&
      !event.ctrlKey &&
      !event.metaKey &&
      !event.altKey
    ) {
      event.preventDefault();
      setSettingsOpen(true);
    }
  });

  // -------------------------------------------------------------------------
  // Progress events
  // -------------------------------------------------------------------------
  const STAGE_PROGRESS = {
    lookup: 6,
    plan: 10,
    artwork: 12,
  };

  function handleProgress(payload) {
    const { stage, current, total, message } = payload || {};
    const base = STAGE_PROGRESS[stage] || 0;
    let pct = base;
    let count = "";

    if (stage === "track" || stage === "track-done" || stage === "skip" || stage === "track-error") {
      pct = total > 0 ? 12 + (current / total) * 86 : 12;
      count = total > 0 ? `${Math.min(current, total)}/${total}` : "";
    } else if (stage === "done") {
      pct = 100;
      count = total > 0 ? `${total}/${total}` : "";
    }

    const isError = stage === "track-error";
    setStatus(message || "Working…", { count, progress: pct, error: isError && current === total });
    if (message) log(message);
  }

  // -------------------------------------------------------------------------
  // Download
  // -------------------------------------------------------------------------
  let busy = false;
  let lastDestination = "";
  let pendingDownload = null; // { command, args } awaiting a keep/overwrite choice

  function setBusy(isBusy) {
    busy = isBusy;
    submitBtn.disabled = isBusy;
    submitBtn.classList.toggle("busy", isBusy);
    submitLabel.textContent = isBusy ? "Downloading…" : "Download";
    statusSpinner.hidden = !isBusy;
    unifiedToggle.disabled = isBusy;
    coverArtToggle.disabled = isBusy;
    updateYtdlpBtn.disabled = isBusy;
    checkUpdateBtn.disabled = isBusy;
    keepFilesBtn.disabled = isBusy;
    overwriteFilesBtn.disabled = isBusy;
  }

  function showChoice(show) {
    statusChoice.hidden = !show;
    if (show) keepFilesBtn.focus();
  }

  // Run one download request. `overwrite` stays null until the user picks:
  // false keeps existing tracks (only missing ones download), true replaces them.
  async function runDownload(request, overwrite = null) {
    setBusy(true);
    showStatus(true);
    pendingDownload = null;
    showChoice(false);
    openFolderBtn.hidden = true;

    try {
      const args = { ...request.args };
      if (overwrite !== null) args.overwrite = overwrite;
      const summary = await invoke(request.command, args);

      const existing = summary.existing || 0;
      if (overwrite === null && existing > 0) {
        // Nothing was downloaded; the backend stopped so the user can decide.
        pendingDownload = request;
        lastDestination = summary.destination || lastDestination;
        setStatus("Album already in your library", {
          count: `${existing} track${existing === 1 ? "" : "s"}`,
        });
        showChoice(true);
        log("Choose Keep to leave the existing files, or Overwrite to replace them.");
        return;
      }

      lastDestination = summary.destination || "";
      const failed = Array.isArray(summary.failed) ? summary.failed : [];
      if (failed.length) {
        setStatus(
          `Finished with ${failed.length} failed track${failed.length === 1 ? "" : "s"}`,
          { count: `${summary.downloaded} saved`, progress: 100, error: false }
        );
        failed.forEach((entry) => log(`FAILED: ${entry}`));
      } else {
        setStatus("Finished", { count: `${summary.downloaded} tracks`, progress: 100 });
      }
      log(`Saved to ${summary.destination}`);
      openFolderBtn.hidden = !lastDestination;
    } catch (err) {
      setStatus(String(err), { progress: 0, error: true });
      log(`ERROR: ${err}`);
    } finally {
      setBusy(false);
    }
  }

  async function onSubmit(event) {
    event.preventDefault();
    if (busy) return;
    if (!toolsReady) {
      const names = toolsMissing.join(" and ") || "the required tools";
      showStatus(true);
      setStatus(
        toolsPreparing
          ? `Setting up ${names} — this can take a few minutes.`
          : `${names} missing. Click the tool status at the bottom left to retry.`,
        { progress: 0, error: !toolsPreparing }
      );
      log(
        toolsPreparing
          ? `Still setting up ${names}.`
          : `Click the tool status at the bottom left to retry ${names}.`
      );
      if (!toolsPreparing) setEnvRetry(true);
      return;
    }
    clearErrors();
    artistList.hidden = true;
    albumList.hidden = true;
    queryList.hidden = true;

    const artist = artistInput.value.trim();
    const album = albumInput.value.trim();
    const query = queryInput.value.trim();

    if (unifiedMode) {
      if (!query) {
        fieldError(queryInput, queryError, "Enter an artist and album.");
        return;
      }
    } else if (!album) {
      fieldError(albumInput, albumError, "Enter an album name.");
      return;
    }

    setBusy(true);
    showStatus(true);
    openFolderBtn.hidden = true;
    logEl.textContent = "";
    setStatus("Starting…", { progress: 2 });
    log(
      unifiedMode
        ? `Looking up "${query}"`
        : `Looking up "${album}"${artist ? ` by ${artist}` : ""}`
    );

    let request;
    if (unifiedMode) {
      if (selectedRelease && normalize(query) === normalize(selectedLabel)) {
        request = {
          command: "download_album_group",
          args: {
            mbid: selectedRelease.id,
            releaseId: selectedRelease.release_id || null,
            coverArt,
          },
        };
      } else {
        request = { command: "download_album_combined", args: { query, coverArt } };
      }
    } else {
      const picked =
        selectedAlbum && normalize(album) === normalize(selectedAlbumLabel)
          ? selectedAlbum
          : null;
      request = picked
        ? {
            command: "download_album_group",
            args: {
              mbid: picked.id,
              releaseId: picked.release_id || null,
              coverArt,
            },
          }
        : {
            command: "download_album",
            args: {
              artist,
              album,
              artistId: selectedArtistId || null,
              coverArt,
            },
          };
    }

    await runDownload(request);
  }

  form.addEventListener("submit", onSubmit);

  keepFilesBtn.addEventListener("click", () => {
    if (!pendingDownload || busy) return;
    log("Keeping existing files.");
    void runDownload(pendingDownload, false);
  });

  overwriteFilesBtn.addEventListener("click", () => {
    if (!pendingDownload || busy) return;
    log("Replacing existing files.");
    void runDownload(pendingDownload, true);
  });

  openFolderBtn.addEventListener("click", async () => {
    if (!lastDestination) return;
    try {
      await invoke("open_folder", { path: lastDestination });
    } catch (err) {
      log(`Could not open folder: ${err}`);
    }
  });

  // -------------------------------------------------------------------------
  // Window controls
  // -------------------------------------------------------------------------
  const ACTIONS = {
    minimize: "minimize_window",
    maximize: "toggle_maximize_window",
    close: "close_window",
  };

  document.querySelectorAll(".win-btn").forEach((button) => {
    button.addEventListener("click", async () => {
      const command = ACTIONS[button.dataset.action];
      if (!command) return;
      try {
        await invoke(command);
      } catch (err) {
        log(`${button.dataset.action} failed: ${err}`);
      }
    });
  });

  // -------------------------------------------------------------------------
  // Boot: verify the bridge + external tools
  // -------------------------------------------------------------------------
  function setEnvRetry(enabled) {
    envEl.classList.toggle("retry", enabled);
    if (enabled) {
      envEl.setAttribute("role", "button");
      envEl.setAttribute("tabindex", "0");
      envEl.setAttribute(
        "aria-label",
        `Retry ${toolsMissing.length ? toolsMissing.join(" and ") : "tool"} download`
      );
      envEl.title = "Click to retry the tool download";
    } else {
      envEl.removeAttribute("role");
      envEl.removeAttribute("tabindex");
      envEl.removeAttribute("aria-label");
      envEl.title = "";
    }
  }

  function renderEnv() {
    if (toolsReady) {
      envDot.className = "dot ok";
      envText.textContent = "Tools ready";
      setEnvRetry(false);
      return;
    }

    envDot.className = "dot warn";
    const names = toolsMissing.join(" & ") || "Tools";
    if (toolsPreparing) {
      envText.textContent = `Preparing ${names}…`;
      setEnvRetry(false);
    } else {
      envText.textContent = toolsFailed
        ? `${names} download failed — click to retry`
        : `${names} missing — click to retry`;
      setEnvRetry(true);
    }
  }

  function applyEnvStatus(status) {
    const missing = [];
    if (!status.yt_dlp) missing.push("yt-dlp");
    if (!status.ffmpeg) missing.push("ffmpeg");
    toolsReady = missing.length === 0;
    toolsMissing = missing;

    const ytDlp = status.yt_dlp
      ? `${status.yt_dlp}${status.yt_dlp_managed ? " (managed)" : ""}`
      : "not found";
    const ffmpeg = status.ffmpeg
      ? `${status.ffmpeg}${status.ffmpeg_managed ? " (managed)" : ""}`
      : "not found";
    envText.title = `yt-dlp: ${ytDlp}\nffmpeg: ${ffmpeg}\nMusic: ${status.music_dir}`;

    if (toolsReady) {
      toolsFailed = false;
    }
    renderEnv();
    return missing;
  }

  async function checkEnvironment() {
    try {
      const status = await invoke("check_environment");
      const missing = applyEnvStatus(status);
      if (missing.length) {
        log(`Warning: ${missing.join(" and ")} not found — setting them up.`);
      }
    } catch (err) {
      envDot.className = "dot warn";
      envText.textContent = "Backend unavailable";
      setEnvRetry(false);
      log(`Backend check failed: ${err}`);
    }
  }

  async function prepareTools() {
    if (toolsPreparing) return;
    toolsPreparing = true;
    toolsFailed = false;
    renderEnv();
    log(toolsReady ? "Preparing tools." : "Retrying tool download.");
    try {
      const status = await invoke("prepare_tools");
      const missing = applyEnvStatus(status);
      if (missing.length) {
        toolsFailed = true;
        log(
          `Warning: ${missing.join(" and ")} still missing. Click the tool status to retry.`
        );
      }
    } catch (err) {
      toolsFailed = true;
      envDot.className = "dot warn";
      envText.textContent = "Tool setup failed — click to retry";
      log(`Tool setup failed: ${err}`);
    } finally {
      toolsPreparing = false;
      renderEnv();
    }
  }

  function activateEnv(event) {
    if (event.type === "keydown") {
      if (event.key !== "Enter" && event.key !== " ") return;
      event.preventDefault();
    }
    if (!envEl.classList.contains("retry") || toolsPreparing) return;
    void prepareTools();
  }

  envEl.addEventListener("click", activateEnv);
  envEl.addEventListener("keydown", activateEnv);

  async function boot() {
    try {
      const api = await bridge();
      if (api.listen) {
        await api.listen("download-progress", (event) => handleProgress(event.payload));
        await api.listen("tools-progress", (event) => {
          const payload = event.payload || {};
          if (!payload.message) return;
          log(payload.message);

          if (payload.stage === "done") return;

          if (payload.stage === "yt-dlp-error" || payload.stage === "ffmpeg-error") {
            toolsFailed = true;
            envDot.className = "dot warn";
            envText.textContent =
              payload.stage === "ffmpeg-error"
                ? "ffmpeg download failed — click to retry"
                : "yt-dlp download failed — click to retry";
            envText.title = payload.message;
            setEnvRetry(!toolsPreparing);
            return;
          }

          envDot.className = "dot";
          envText.textContent = payload.message;
          envText.title =
            payload.percent === null || payload.percent === undefined
              ? payload.message
              : `${payload.message} (${Math.round(payload.percent)}%)`;
        });
      } else {
        log("Progress events unavailable; only the final result will be shown.");
      }
      await loadSearchConfig();
      await loadCoverArtConfig();
      await loadAppVersion();
      applyMode(readMode(), { persist: false });
      await checkEnvironment();
      // Tool setup can download ffmpeg on a first run, so it never blocks the
      // UI. The footer reports progress; the Download button waits for it.
      void prepareTools();
      window.setTimeout(() => checkForUpdates(), 2500);
    } catch (err) {
      envDot.className = "dot warn";
      envText.textContent = "Backend unavailable";
      showStatus(true);
      setStatus("Backend unavailable", { error: true });
      log(String(err));
    }
  }

  initThemes();
  boot();
})();
