// Wait for the Tauri API to be injected by the webview before invoking commands.
async function tauriInvoke(cmd, args) {
  let attempts = 0;
  while (typeof window === "undefined" || !window.__TAURI__) {
    if (attempts++ > 200) {
      throw new Error("Tauri API (__TAURI__) not available — is this running inside Tauri?");
    }
    await new Promise((r) => setTimeout(r, 50));
  }
  return window.__TAURI__.invoke(cmd, args);
}

const form = document.getElementById("album-form");
const artistInput = document.getElementById("artist");
const albumInput = document.getElementById("album");
const submitBtn = document.getElementById("submit-btn");
const statusPanel = document.getElementById("status-panel");
const statusText = document.getElementById("status-text");
const progressBar = document.getElementById("progress-bar");
const logEl = document.getElementById("log");
const artistError = document.getElementById("artist-error");
const albumError = document.getElementById("album-error");
const artistSuggestions = document.getElementById("artist-suggestions");
const albumSuggestions = document.getElementById("album-suggestions");

let logCount = 0;
let artistDebounce = null;
let albumDebounce = null;
let currentArtistInput = "";
let currentAlbumInput = "";

function clearErrors() {
  artistError.textContent = "";
  albumError.textContent = "";
  artistInput.classList.remove("error-input");
  albumInput.classList.remove("error-input");
}

function setFieldError(inputId, errorEl, message) {
  const input = document.getElementById(inputId);
  errorEl.textContent = message;
  input.classList.add("error-input");
}

function log(message) {
  const line = document.createElement("div");
  line.textContent = `[${new Date().toLocaleTimeString()}] ${message}`;
  logEl.appendChild(line);
  logEl.scrollTop = logEl.scrollHeight;
  logCount += 1;
  if (logCount > 200) {
    logEl.removeChild(logEl.firstElementChild);
    logCount -= 1;
  }
}

function setStatus(text, pct) {
  statusText.textContent = text;
  if (typeof pct === "number") {
    progressBar.style.width = `${Math.min(100, Math.max(0, pct))}%`;
  }
}

function showPanel(show) {
  statusPanel.hidden = !show;
}

// ---------------------------------------------------------------------------
// Autocomplete
// ---------------------------------------------------------------------------

function renderSuggestions(container, items, onSelect) {
  container.innerHTML = "";
  if (items.length === 0) {
    container.hidden = true;
    return;
  }
  container.hidden = false;
  items.forEach((item) => {
    const li = document.createElement("li");
    const meta =
      item.date || item.country
        ? `${[item.date, item.country].filter(Boolean).join(" · ")}`
        : "";
    li.innerHTML = `<div>${escapeHtml(item.title)}</div>${meta ? `<div class="sugg-meta">${escapeHtml(meta)}</div>` : ""}`;
    li.addEventListener("click", () => {
      onSelect(item);
      container.hidden = true;
    });
    container.appendChild(li);
  });
}

function escapeHtml(text) {
  const div = document.createElement("div");
  div.textContent = text;
  return div.innerHTML;
}

async function fetchArtistSuggestions(query) {
  if (!query || query.trim().length < 1) {
    artistSuggestions.hidden = true;
    return;
  }
  try {
    const artists = await tauriInvoke("search_artists", {
      query: query.trim(),
      limit: 8,
    });
    renderSuggestions(artistSuggestions, artists, (artist) => {
      artistInput.value = artist.name;
      artistSuggestions.hidden = true;
    });
  } catch (e) {
    log("artist search failed: " + String(e));
  }
}

async function fetchAlbumSuggestions(artist, album) {
  if (!album || album.trim().length < 1) {
    albumSuggestions.hidden = true;
    return;
  }
  try {
    const releases = await tauriInvoke("search_albums", {
      artist: artist.trim(),
      album: album.trim(),
      limit: 8,
    });
    renderSuggestions(albumSuggestions, releases, (release) => {
      albumInput.value = release.title;
      if (release.artist && !artistInput.value) {
        artistInput.value = release.artist;
      }
      albumSuggestions.hidden = true;
    });
  } catch (e) {
    log("album search failed: " + String(e));
  }
}

artistInput.addEventListener("input", (e) => {
  const val = e.target.value;
  currentArtistInput = val;
  clearErrors();
  if (artistDebounce) clearTimeout(artistDebounce);
  artistDebounce = setTimeout(() => {
    if (val === currentArtistInput) {
      fetchArtistSuggestions(val);
    }
  }, 250);
});

albumInput.addEventListener("input", (e) => {
  const val = e.target.value;
  currentAlbumInput = val;
  clearErrors();
  if (albumDebounce) clearTimeout(albumDebounce);
  albumDebounce = setTimeout(() => {
    if (val === currentAlbumInput) {
      fetchAlbumSuggestions(artistInput.value, val);
    }
  }, 250);
});

// Close suggestions when clicking outside
document.addEventListener("click", (e) => {
  if (!artistInput.contains(e.target) && !artistSuggestions.contains(e.target)) {
    artistSuggestions.hidden = true;
  }
  if (!albumInput.contains(e.target) && !albumSuggestions.contains(e.target)) {
    albumSuggestions.hidden = true;
  }
});

// ---------------------------------------------------------------------------
// Download
// ---------------------------------------------------------------------------

async function onSubmit(event) {
  event.preventDefault();
  clearErrors();
  artistSuggestions.hidden = true;
  albumSuggestions.hidden = true;

  const artist = artistInput.value.trim();
  const album = albumInput.value.trim();

  if (!artist) {
    return setFieldError("artist", artistError, "Artist is required.");
  }
  if (!album) {
    return setFieldError("album", albumError, "Album is required.");
  }

  submitBtn.disabled = true;
  submitBtn.textContent = "Downloading…";
  showPanel(true);
  setStatus("Starting…", 0);
  log(`Lookup: ${artist} — ${album}`);

  try {
    const result = await tauriInvoke("download_album", {
      artist,
      album,
    });
    setStatus("Finished", 100);
    log(String(result));
  } catch (err) {
    setStatus("Error", 0);
    log(`ERROR: ${err}`);
  } finally {
    submitBtn.disabled = false;
    submitBtn.textContent = "Download";
  }
}

form.addEventListener("submit", onSubmit);

// Window controls (custom title bar)
async function winMin() {
  try {
    log("→ minimize_window");
    await tauriInvoke("minimize_window");
  } catch (e) {
    log("minimize failed: " + String(e));
  }
}
async function winMax() {
  try {
    log("→ toggle_maximize_window");
    await tauriInvoke("toggle_maximize_window");
  } catch (e) {
    log("maximize failed: " + String(e));
  }
}
async function winClose() {
  try {
    log("→ close_window");
    await tauriInvoke("close_window");
  } catch (e) {
    log("close failed: " + String(e));
  }
}

const btnMin = document.querySelector(".win-min");
const btnMax = document.querySelector(".win-max");
const btnClose = document.querySelector(".win-close");

if (btnMin) btnMin.addEventListener("click", winMin);
if (btnMax) btnMax.addEventListener("click", winMax);
if (btnClose) btnClose.addEventListener("click", winClose);

// Clear status on fresh input so the UI feels responsive.
artistInput.addEventListener("input", () => {
  if (statusPanel.hidden === false && statusText.textContent === "Idle") {
    showPanel(false);
  }
});
albumInput.addEventListener("input", () => {
  if (statusPanel.hidden === false && statusText.textContent === "Idle") {
    showPanel(false);
  }
});
