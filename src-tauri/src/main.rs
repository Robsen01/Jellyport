#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use jellyport::{
    files,
    jellyfin::{self, MusicRoot, Session},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tauri::{ipc::Channel, Emitter, State, WebviewEvent};
use uuid::Uuid;

#[derive(Default)]
struct JobState {
    session: Option<Session>,
    pending: Option<Pending>,
}
type Shared = Arc<Mutex<JobState>>;

struct Pending {
    session_identity: (reqwest::Url, String),
    local_root: PathBuf,
    root: MusicRoot,
    scan_requested: bool,
    name: String,
    destination: files::Copied,
    playlist: bool,
    public: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportRequest {
    source: PathBuf,
    destination: PathBuf,
    server_path: String,
    name: String,
    playlist: bool,
    public: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    phase: &'static str,
    done: usize,
    total: usize,
    bytes: u64,
    total_bytes: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Outcome {
    message: String,
    can_retry: bool,
    success: bool,
}

#[tauri::command]
async fn connect(
    state: State<'_, Shared>,
    server: String,
    username: String,
    password: String,
    allow_http: bool,
    device_id: String,
) -> Result<String, String> {
    let state = Arc::clone(state.inner());
    let device_id = Uuid::parse_str(&device_id)
        .map_err(|_| "Invalid device ID.")?
        .to_string();
    worker(move || {
        let mut state = state
            .try_lock()
            .map_err(|_| "An import or sign-in is in progress.")?;
        if state.session.is_some() {
            return Err("Disconnect before switching Jellyfin accounts.".into());
        }
        let session = jellyfin::connect(&server, &username, password, allow_http, &device_id)?;
        if let Some(pending) = &state.pending {
            let (base, user) = session.identity();
            if base != &pending.session_identity.0 || user != pending.session_identity.1 {
                session.logout();
                return Err(
                    "Sign back in to the Jellyfin server and account used to start this import."
                        .into(),
                );
            }
        }
        let name = session.user.name.clone();
        state.session = Some(session);
        Ok(name)
    })
    .await
}

#[tauri::command]
async fn disconnect(state: State<'_, Shared>) -> Result<(), String> {
    let state = Arc::clone(state.inner());
    worker(move || {
        let mut state = state.try_lock().map_err(|_| "An import is in progress.")?;
        if let Some(session) = state.session.take() {
            session.logout();
        }
        Ok(())
    })
    .await
}

#[tauri::command]
async fn inspect(source: PathBuf) -> Result<files::Preview, String> {
    worker(move || files::inspect(&source)).await
}

#[tauri::command]
async fn start_import(
    state: State<'_, Shared>,
    request: ImportRequest,
    on_progress: Channel<Progress>,
) -> Result<Outcome, String> {
    let state = Arc::clone(state.inner());
    worker(move || {
        let mut state = state
            .try_lock()
            .map_err(|_| "An import is already in progress.")?;
        let session = state.session.as_ref().ok_or("Connect to Jellyfin first.")?;
        let (base, user) = session.identity();
        let session_identity = (base.clone(), user.to_owned());
        if state.pending.is_some() {
            return Err("Finish or dismiss the previous import first.".into());
        }
        let root = MusicRoot::for_destination(&request.destination, &request.server_path)?;
        let name = request.name.trim();
        files::validate_name(name)?;
        let preview = files::inspect(&request.source)?;
        let report = |done, bytes| {
            let _ = on_progress.send(Progress {
                phase: "copy",
                done,
                total: preview.tracks.len(),
                bytes,
                total_bytes: preview.bytes,
            });
        };
        report(0, 0);
        let destination = files::copy(&preview, &request.destination, name, report)?;
        state.pending = Some(Pending {
            session_identity,
            local_root: request.destination,
            root,
            scan_requested: false,
            name: name.into(),
            destination,
            playlist: request.playlist,
            public: request.public,
        });
        finish(&mut state, &on_progress)
    })
    .await
}

#[tauri::command]
async fn check_import(
    state: State<'_, Shared>,
    server_path: String,
    on_progress: Channel<Progress>,
) -> Result<Outcome, String> {
    let state = Arc::clone(state.inner());
    worker(move || {
        let mut state = state
            .try_lock()
            .map_err(|_| "An import is already in progress.")?;
        let pending = state
            .pending
            .as_mut()
            .ok_or("There is no import waiting for Jellyfin.")?;
        let root = MusicRoot::for_destination(&pending.local_root, &server_path)?;
        if root != pending.root {
            pending.root = root;
            pending.scan_requested = false;
        }
        finish(&mut state, &on_progress)
    })
    .await
}

#[tauri::command]
fn dismiss_import(state: State<'_, Shared>) -> Result<(), String> {
    let mut state = state.try_lock().map_err(|_| "An import is in progress.")?;
    state.pending = None;
    Ok(())
}

fn finish(state: &mut JobState, channel: &Channel<Progress>) -> Result<Outcome, String> {
    let session = state.session.as_ref().ok_or("Connect to Jellyfin first.")?;
    let pending = state
        .pending
        .as_mut()
        .ok_or("There is no import waiting for Jellyfin.")?;
    let path = pending.root.join(&pending.name, Path::new(""));
    let tracks = if pending.playlist {
        &pending.destination.order
    } else {
        &pending.destination.tracks
    };
    let distinct_tracks: HashSet<_> = tracks.iter().collect();
    let track_paths: Vec<_> = distinct_tracks
        .into_iter()
        .map(|track| pending.root.join(&pending.name, track))
        .collect();
    let track_count = track_paths.len();
    let report = |phase, done, total| {
        let _ = channel.send(Progress {
            phase,
            done,
            total,
            bytes: 0,
            total_bytes: 0,
        });
    };
    let mut scan_issue = String::new();
    if !pending.scan_requested {
        report("scan", 0, 0);
        match session.request_scan(&path) {
            Ok(()) => pending.scan_requested = true,
            Err(error) => scan_issue = format!(" {error}"),
        }
    }
    report("index", 0, track_count);
    let ids = match session.wait_for_tracks(&track_paths, pending.root.windows, |done| {
        report("index", done, track_count)
    }) {
        Ok(ids) => ids,
        Err(error) => {
            return Ok(Outcome {
                success: false,
                can_retry: true,
                message: format!(
                    "Copied to {}. {error}{scan_issue} Jellyport checked {path}. Verify the Jellyfin path mapping and library access, then run Scan Media Library in Jellyfin and select Check again.",
                    pending.destination.folder.display()
                ),
            })
        }
    };
    let message = if pending.playlist {
        report("playlist", 0, 1);
        let playlist_ids: Vec<_> = pending
            .destination
            .order
            .iter()
            .map(|track| {
                let path = pending.root.join(&pending.name, track);
                ids[&jellyfin::path_key(&path, pending.root.windows)].as_str()
            })
            .collect();
        if let Err(error) = session.create_playlist(&pending.name, &playlist_ids, pending.public) {
            // A timed-out POST may have committed on the server. Avoid replaying it.
            state.pending = None;
            return Ok(Outcome {
                success: false, can_retry: false,
                message: format!("{track_count} tracks were indexed. {error} Check Jellyfin for the playlist before creating it again."),
            });
        }
        format!(
            "“{}” is ready in Jellyfin with {} playlist entries.",
            pending.name,
            playlist_ids.len()
        )
    } else {
        format!(
            "{track_count} tracks from “{}” are indexed in your music library.",
            pending.name
        )
    };
    state.pending = None;
    Ok(Outcome {
        message,
        success: true,
        can_retry: false,
    })
}

async fn worker<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|_| "The background task ended unexpectedly.")?
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Arc::new(Mutex::new(JobState::default())))
        .on_webview_event(|window, event| {
            if let WebviewEvent::DragDrop(drop) = event {
                use tauri::DragDropEvent;
                match drop {
                    DragDropEvent::Enter { .. } | DragDropEvent::Over { .. } => {
                        let _ = window.emit("source-hover", true);
                    }
                    DragDropEvent::Leave => {
                        let _ = window.emit("source-hover", false);
                    }
                    DragDropEvent::Drop { paths, .. } => {
                        let _ = window.emit("source-drop", paths);
                    }
                    _ => {}
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            connect,
            disconnect,
            inspect,
            start_import,
            check_import,
            dismiss_import
        ])
        .run(tauri::generate_context!())
        .expect("Jellyport could not start");
}
