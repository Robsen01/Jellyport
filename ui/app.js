"use strict";

const $ = (id) => document.getElementById(id);
const desktop = window.__TAURI__;
const fields = ["server", "username", "destination", "server-path"];
const storageKey = "jellyport.settings";
const baseFormats = ["FLAC", "MP3", "M4A", "WAV", "OPUS", "+ more"];
let source;
let preview;
let account;
let busy = false;
let connecting = false;
let retry = false;
let scanning = false;

function savedSettings() {
  try {
    return JSON.parse(localStorage.getItem(storageKey)) || {};
  } catch {
    return {};
  }
}
const saved = savedSettings();
for (const id of fields) $(id).value = typeof saved[id] === "string" ? saved[id] : "";
function makeDeviceId() {
  const values = crypto.getRandomValues(new Uint8Array(16));
  values[6] = (values[6] & 15) | 64;
  values[8] = (values[8] & 63) | 128;
  const hex = Array.from(values, (value) => value.toString(16).padStart(2, "0")).join("");
  return [hex.slice(0, 8), hex.slice(8, 12), hex.slice(12, 16), hex.slice(16, 20), hex.slice(20)].join("-");
}
const deviceId = typeof saved.deviceId === "string" ? saved.deviceId : makeDeviceId();

function saveSettings() {
  const values = Object.fromEntries(fields.map((id) => [id, $(id).value.trim()]));
  localStorage.setItem(storageKey, JSON.stringify({ ...values, deviceId }));
}

function invoke(command, args) {
  if (!desktop) return Promise.reject("Open Jellyport as a desktop app to import music.");
  return desktop.core.invoke(command, args);
}

function showError(id, error = "") {
  const element = $(id);
  element.textContent = String(error);
  element.hidden = !error;
}

function status(title, detail, kind = "") {
  $("status-title").textContent = title;
  $("status-detail").textContent = detail;
  $("import-status").className = kind;
}

function isPlaylist() {
  return document.querySelector("input[name=mode]:checked").value === "playlist";
}

function syncControls() {
  const url = $("server").value.trim();
  $("http-option").hidden = !/^http:\/\//i.test(url);
  $("connection-chip").classList.toggle("online", !!account);
  $("connection-label").textContent = account ? "Connected" : "Disconnected";
  $("credentials").hidden = !!account;
  $("account").hidden = !account;
  $("account-name").textContent = account || "";
  const connect = $("connect-button");
  connect.firstChild.textContent = connecting ? "Connecting…" : account ? "Disconnect" : "Connect to Jellyfin";
  connect.disabled = busy || connecting;
  $("server").readOnly = !!account || connecting;
  $("password").readOnly = connecting;
  $("username").readOnly = connecting;
  for (const id of ["destination", "import-name", "browse-source", "browse-playlist", "browse-destination", "clear-source", "public-playlist"]) {
    $(id).disabled = busy || retry || (scanning && ["browse-source", "browse-playlist", "clear-source"].includes(id));
  }
  $("server-path").disabled = busy;
  for (const radio of document.querySelectorAll("input[name=mode]")) radio.disabled = busy || retry;
  $("name-label").textContent = isPlaylist() ? "Playlist name" : "Album folder name";
  $("import-name").placeholder = isPlaylist() ? "e.g. Late Night Rotation" : "e.g. Kind of Blue";
  $("public-option").hidden = !isPlaylist();
  $("start").disabled = busy || scanning || connecting || !account ||
    (!retry && (!preview || !$("import-name").value.trim() || !$("destination").value.trim()));
  $("start-label").textContent = busy ? (retry ? "Checking…" : "Importing…") : retry ? "Check again" : "Start import";
  $("dismiss").hidden = !retry || busy;
}

function currentReadiness() {
  if (busy || retry || scanning) return;
  if (!preview) status("Waiting for files", "Choose a source folder to get started.");
  else if (!account) status("Source ready", "Connect to Jellyfin to continue.");
  else if (!$("destination").value.trim()) status("Source ready", "Choose where to import the music.");
  else if (!$("import-name").value.trim()) status("Source ready", "Enter a name for this import.");
  else status("Ready to import", "Jellyport will copy the files and wait for Jellyfin to index them.");
}

function bytes(value) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return `${value.toFixed(unit > 0 && value < 10 ? 1 : 0)} ${units[unit]}`;
}

function setPreview(next) {
  preview = next;
  $("drop-zone").classList.toggle("loaded", !!next);
  $("clear-source").hidden = !next;
  $("drop-title").textContent = next?.name || "Drop a music folder";
  $("drop-detail").textContent = next
    ? `${next.tracks.length} ${next.tracks.length === 1 ? "track" : "tracks"} · ${bytes(next.bytes)}${next.skipped ? ` · ${next.skipped} skipped` : ""}`
    : "Albums, loose tracks, or an M3U/M3U8 playlist.";
  const formats = next ? Object.keys(next.formats) : baseFormats;
  $("formats").replaceChildren(...formats.map((format) => {
    const tag = document.createElement("span");
    tag.textContent = format;
    return tag;
  }));
  $("track-preview").hidden = !next;
  $("track-preview").open = false;
  $("track-summary").textContent = next?.playlist ? `Tracks · Order from ${next.playlist}` : "Track preview";
  $("track-list").replaceChildren(...(next?.tracks ?? []).slice(0, 100).map((track) => {
    const item = document.createElement("li");
    item.textContent = track.name;
    return item;
  }));
  if (next?.tracks.length > 100) {
    const item = document.createElement("li");
    item.textContent = `${next.tracks.length - 100} more tracks`;
    $("track-list").append(item);
  }
  $("import-name").value = next ? next.name.replace(/[<>:"/\\|?*]/g, "-").replace(/^\.+|\.+$/g, "").slice(0, 160).trim() : "";
}

async function selectSource(path) {
  if (busy || retry || scanning) return;
  scanning = true;
  showError("source-error");
  status("Reading source", "Looking for tracks and album artwork.");
  syncControls();
  try {
    const result = await invoke("inspect", { source: path });
    source = path;
    setPreview(result);
  } catch (error) {
    showError("source-error", error);
  } finally {
    scanning = false;
    currentReadiness();
    syncControls();
  }
}

async function pick(options, callback, errorId) {
  try {
    const path = await invoke("plugin:dialog|open", { options });
    if (typeof path === "string") await callback(path);
  } catch (error) {
    showError(errorId, error);
  }
}

$("browse-source").addEventListener("click", () => pick({ directory: true, title: "Choose music folder" }, selectSource, "source-error"));
$("browse-playlist").addEventListener("click", () => pick({ title: "Choose playlist", filters: [{ name: "Playlists", extensions: ["m3u", "m3u8"] }] }, selectSource, "source-error"));
$("browse-destination").addEventListener("click", () => pick({ directory: true, title: "Choose mounted music folder" }, (path) => {
  $("destination").value = path;
  saveSettings();
  currentReadiness();
  syncControls();
}, "connection-error"));

$("clear-source").addEventListener("click", () => {
  source = undefined;
  setPreview(undefined);
  showError("source-error");
  currentReadiness();
  syncControls();
});

for (const id of fields) {
  $(id).addEventListener("input", () => {
    saveSettings();
    currentReadiness();
    syncControls();
  });
}
$("import-name").addEventListener("input", () => {
  currentReadiness();
  syncControls();
});
for (const radio of document.querySelectorAll("input[name=mode]")) radio.addEventListener("change", syncControls);
$("connection-chip").addEventListener("click", () => (account ? $("connect-button") : $("server")).focus());

$("connection-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  if (connecting || busy) return;
  connecting = true;
  syncControls();
  showError("connection-error");
  try {
    if (account) {
      await invoke("disconnect");
      account = undefined;
    } else {
      const password = $("password").value;
      $("password").value = "";
      account = await invoke("connect", {
        server: $("server").value.trim(),
        username: $("username").value.trim(),
        password,
        allowHttp: $("allow-http").checked,
        deviceId,
      });
      saveSettings();
    }
  } catch (error) {
    showError("connection-error", error);
  } finally {
    connecting = false;
    currentReadiness();
    syncControls();
  }
});

function renderProgress(update) {
  const bar = $("progress");
  bar.hidden = false;
  bar.max = update.totalBytes || update.total || 1;
  bar.value = update.totalBytes ? update.bytes : update.done;
  if (update.phase === "copy") {
    status("Copying music", `${update.done} of ${update.total} tracks · ${bytes(update.bytes)} of ${bytes(update.totalBytes)}`);
  } else if (update.phase === "scan") {
    bar.removeAttribute("value");
    status("Requesting a Jellyfin scan", "The files have been copied to your music library folder.");
  } else if (update.phase === "index") {
    status("Checking Jellyfin indexing", `${update.done} of ${update.total} tracks found in Jellyfin.`);
  } else {
    status("Creating playlist", "Adding the indexed tracks to your Jellyfin playlist.");
  }
}

$("start").addEventListener("click", async () => {
  if (!desktop || busy) return;
  busy = true;
  syncControls();
  if (retry) status("Checking Jellyfin", "Looking for the files already copied.");
  else status("Preparing import", "Checking the source and destination.");
  const onProgress = new desktop.core.Channel();
  onProgress.onmessage = renderProgress;
  try {
    const request = {
      source,
      destination: $("destination").value.trim(),
      serverPath: $("server-path").value.trim(),
      name: $("import-name").value.trim(),
      playlist: isPlaylist(),
      public: $("public-playlist").checked,
    };
    const outcome = await (retry
      ? invoke("check_import", { serverPath: request.serverPath, onProgress })
      : invoke("start_import", { request, onProgress }));
    retry = outcome.canRetry;
    if (outcome.success || !retry) {
      source = undefined;
      setPreview(undefined);
    }
    status(outcome.success ? "Import complete" : retry ? "Files copied" : "Playlist needs attention", outcome.message, outcome.success ? "success" : "warning");
  } catch (error) {
    status("Import needs attention", String(error), "warning");
  } finally {
    busy = false;
    $("progress").hidden = true;
    syncControls();
  }
});

$("dismiss").addEventListener("click", async () => {
  try {
    await invoke("dismiss_import");
    retry = false;
    source = undefined;
    setPreview(undefined);
    status("Import dismissed", "The copied files are in your music folder.");
    syncControls();
  } catch (error) {
    status("Import needs attention", String(error), "warning");
  }
});

if (desktop) {
  desktop.event.listen("source-hover", ({ payload }) => {
    $("drop-zone").classList.toggle("dragging", payload && !busy && !retry);
  }).catch((error) => showError("source-error", error));
  desktop.event.listen("source-drop", ({ payload }) => {
    $("drop-zone").classList.remove("dragging");
    if (busy || retry || scanning) return;
    if (payload.length === 1) selectSource(payload[0]);
    else showError("source-error", "Drop one folder or playlist at a time.");
  }).catch((error) => showError("source-error", error));
}
syncControls();
