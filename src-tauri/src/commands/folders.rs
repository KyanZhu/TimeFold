use crate::config::FolderConfig;
use crate::db::repo::{self, Folder};
use crate::watcher::{ignore, supervisor};
use crate::AppState;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{AppHandle, State};

fn normalize_canonical(path: PathBuf) -> String {
    let s = path.to_string_lossy();
    #[cfg(target_os = "windows")]
    {
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{}", rest);
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return rest.to_string();
        }
    }
    s.into_owned()
}

#[tauri::command]
pub fn get_platform() -> &'static str {
    std::env::consts::OS
}

#[tauri::command]
pub fn list_folders(
    include_inactive: Option<bool>,
    state: State<AppState>,
) -> Result<Vec<Folder>, String> {
    let conn = state.db.lock().map_err(|_| "db lock poisoned")?;
    if include_inactive.unwrap_or(false) {
        repo::list_folders(&conn).map_err(Into::into)
    } else {
        repo::monitored_folders(&conn).map_err(Into::into)
    }
}

#[tauri::command]
pub async fn add_folder<R: tauri::Runtime>(
    path: String,
    config: Option<FolderConfig>,
    app: AppHandle<R>,
    state: State<'_, AppState>,
) -> Result<Folder, String> {
    let config = config.unwrap_or_default();
    let folder_path = PathBuf::from(&path);

    if !folder_path.exists() {
        return Err(format!("Path does not exist: {path}"));
    }
    if !folder_path.is_dir() {
        return Err(format!("Not a directory: {path}"));
    }

    ignore::check_watch(&folder_path)?;
    let canonical = folder_path.canonicalize().map_err(|e| e.to_string())?;
    let canonical_str = normalize_canonical(canonical);

    let folder_path = PathBuf::from(&canonical_str);

    // Every lifecycle change takes supervisor before DB, through registration.
    // A concurrent pause/configuration request cannot restart a stopped watch.
    let mut sup = state
        .supervisor
        .lock()
        .map_err(|_| "supervisor lock poisoned")?;
    let (folder, first_add) = {
        let conn = state.db.lock().map_err(|_| "db lock poisoned")?;
        state.cas.check_library()?;
        let existing = repo::get_folder_by_path(&conn, &canonical_str)?;
        let first_add = existing.is_none();
        let folder = match existing {
            Some(f) if f.active && f.deleted_at.is_none() => {
                return Err(format!(
                    "This folder is already being watched: {canonical_str}"
                ));
            }
            Some(f) => {
                repo::revive_folder(&conn, f.id, &config)?;
                monitored_folder(&conn, f.id)?
            }
            None => {
                let display_name = folder_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.clone());
                repo::insert_folder(&conn, &canonical_str, &display_name, &config)?
            }
        };
        supervisor::purge_protected_files(&conn, &state.cas, folder.id, Path::new(&folder.path));
        (folder, first_add)
    };

    let db = state.db_arc();
    let cas = state.cas.clone();
    let folder_id = folder.id;
    let stop = sup.start_folder_on_add(
        folder_id,
        folder_path.clone(),
        config.clone(),
        Arc::clone(&db),
        Arc::clone(&cas),
        app.clone(),
        first_add,
    );
    tokio::task::spawn_blocking(move || {
        if let Err(e) =
            supervisor::scan_on_add(folder_id, &folder_path, &config, &db, &cas, &app, first_add, &stop)
        {
            tracing::warn!("initial_scan failed for folder {folder_id}: {e}");
        }
    });
    Ok(folder)
}

pub(super) fn monitored_folder(conn: &rusqlite::Connection, id: i64) -> Result<Folder, String> {
    repo::get_folder(conn, id)?
        .filter(|f| f.active && f.deleted_at.is_none())
        .ok_or_else(|| format!("Folder {id} not found"))
}

#[tauri::command]
pub async fn update_folder_config<R: tauri::Runtime>(
    id: i64,
    config: FolderConfig,
    app: AppHandle<R>,
    state: State<'_, AppState>,
) -> Result<Folder, String> {
    let mut sup = state
        .supervisor
        .lock()
        .map_err(|_| "supervisor lock poisoned")?;
    let folder = {
        let conn = state.db.lock().map_err(|_| "db lock poisoned")?;
        let mut folder = monitored_folder(&conn, id)?;
        ignore::check_watch(Path::new(&folder.path))?;
        repo::update_folder_config(&conn, id, &config)?;
        // Invalidate queued manual work even when paused (no restart below).
        sup.stop_folder(id);
        folder.config = config.clone();
        folder
    };

    let folder_path = PathBuf::from(&folder.path);
    if !folder.paused && folder_path.exists() {
        let db = state.db_arc();
        let cas = state.cas.clone();
        sup.start_folder(id, folder_path, config, db, cas, app);
    }

    Ok(folder)
}

#[tauri::command]
pub fn rename_folder(
    id: i64,
    display_name: String,
    state: State<'_, AppState>,
) -> Result<Folder, String> {
    let conn = state.db.lock().map_err(|_| "db lock poisoned")?;
    repo::rename_folder(&conn, id, &display_name).map_err(|e| e.to_string())?;
    repo::get_folder(&conn, id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Folder {id} not found"))
}

#[tauri::command]
pub async fn remove_folder(id: i64, state: State<'_, AppState>) -> Result<(), String> {
    let mut sup = state
        .supervisor
        .lock()
        .map_err(|_| "supervisor lock poisoned")?;
    let conn = state.db.lock().map_err(|_| "db lock poisoned")?;
    state.cas.check_library()?;
    // Commit first. A failed write must leave the live watch untouched.
    repo::stop_watching(&conn, id)?;
    sup.stop_folder(id);
    Ok(())
}

#[tauri::command]
pub async fn toggle_folder_pause<R: tauri::Runtime>(
    id: i64,
    paused: bool,
    app: AppHandle<R>,
    state: State<'_, AppState>,
) -> Result<Folder, String> {
    let mut sup = state
        .supervisor
        .lock()
        .map_err(|_| "supervisor lock poisoned")?;
    let folder = {
        let conn = state.db.lock().map_err(|_| "db lock poisoned")?;
        let mut folder = monitored_folder(&conn, id)?;
        if !paused {
            ignore::check_watch(Path::new(&folder.path))?;
        }
        repo::toggle_folder_pause(&conn, id, paused)?;
        sup.stop_folder(id);
        folder.paused = paused;
        folder
    };
    if !paused {
        sup.start_folder(
            id,
            PathBuf::from(&folder.path),
            folder.config.clone(),
            state.db_arc(),
            state.cas.clone(),
            app,
        );
    }
    Ok(folder)
}
