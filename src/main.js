import { invoke } from "@tauri-apps/api/core";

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

let logCount = 0;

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

async function onSubmit(event) {
  event.preventDefault();
  clearErrors();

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
    const result = await invoke("download_album", { artist, album });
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
    await invoke("minimize_window");
  } catch (e) {
    log("minimize failed: " + String(e));
  }
}
async function winMax() {
  try {
    log("→ toggle_maximize_window");
    await invoke("toggle_maximize_window");
  } catch (e) {
    log("maximize failed: " + String(e));
  }
}
async function winClose() {
  try {
    log("→ close_window");
    await invoke("close_window");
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
