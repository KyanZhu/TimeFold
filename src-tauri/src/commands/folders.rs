use crate::config::FolderConfig;
use crate::db::repo::{self, Folder};
use crate::events::{emit_scan_progress, FolderScanProgress};
use crate::watcher::{ignore, scan, supervisor};
use crate::AppState;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tauri::{AppHandle, Manager, State};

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

#[tauri::command(async)]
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
    add(
        path,
        config,
        app,
        &state,
        &super::requests::Request::default(),
    )
}

#[tauri::command]
pub(crate) async fn confirm_folder<R: tauri::Runtime>(
    path: String,
    config: FolderConfig,
    token: String,
    app: AppHandle<R>,
    requests: State<'_, super::requests::Requests>,
) -> Result<Folder, String> {
    let req = requests.get(&token, true)?;
    tokio::task::spawn_blocking(move || {
        add(
            path,
            Some(config),
            app.clone(),
            &app.state::<AppState>(),
            &req,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

fn add<R: tauri::Runtime>(
    path: String,
    config: Option<FolderConfig>,
    app: AppHandle<R>,
    state: &AppState,
    request: &super::requests::Request,
) -> Result<Folder, String> {
    let mut outcome = request.result.lock().map_err(|_| "request lock poisoned")?;
    request.check()?;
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

    request.check()?;
    crate::storage::paths::check_components(&folder_path)?;
    ignore::check_watch(&folder_path)?;
    ignore::IgnoreMatcher::checked(&folder_path, &config.ignore_globs)?;

    // Every lifecycle change takes supervisor before DB, through registration.
    // A concurrent pause/configuration request cannot restart a stopped watch.
    // A queued add must not monopolize supervisor while waiting for another
    // project's DB operation, nor wait for either lock after cancellation.
    let (mut sup, conn) = loop {
        request.check()?;
        if let Ok(sup) = state.supervisor.try_lock() {
            sup.accepting()?;
            if let Ok(conn) = state.db.try_lock() {
                break (sup, conn);
            }
        }
        if state.supervisor.is_poisoned() || state.db.is_poisoned() {
            return Err("Folder lock poisoned".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let (folder, first_add) = {
        request.check()?;
        state.cas.check_library()?;
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let existing = repo::get_folder_by_path(&tx, &canonical_str)?;
        let first_add = existing.is_none();
        let folder = match existing {
            Some(f) if f.active && f.deleted_at.is_none() => {
                return Err(format!(
                    "This folder is already being watched: {canonical_str}"
                ));
            }
            Some(f) => {
                repo::revive_folder(&tx, f.id, &config)?;
                monitored_folder(&tx, f.id)?
            }
            None => {
                let display_name = folder_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.clone());
                repo::insert_folder(&tx, &canonical_str, &display_name, &config)?
            }
        };
        scan::queue(&tx, &folder)?;
        request.check()?;
        tx.commit().map_err(|e| e.to_string())?;
        supervisor::purge_protected_files(&conn, &state.cas, folder.id, Path::new(&folder.path));
        (folder, first_add)
    };

    drop(conn);
    let db = state.db_arc();
    let cas = state.cas.clone();
    let folder_id = folder.id;
    let stop = sup.start_folder_on_add(
        folder_id,
        folder_path.clone(),
        config.clone(),
        db.clone(),
        cas.clone(),
        app.clone(),
        first_add,
    );
    *outcome = Some((folder_id, stop.clone()));
    // Explicit add still seeds manual folders once. Manual watches never
    // enqueue automatic work on restart, resume or config changes.
    if matches!(config.trigger, crate::config::BackupTrigger::Manual) {
        let job = sup.track(folder_id);
        tokio::task::spawn_blocking(move || {
            let _ = job.set(std::thread::current().id());
            if let Err(e) = supervisor::scan_on_add(
                folder_id,
                &folder_path,
                &config,
                &db,
                &cas,
                &app,
                first_add,
                &stop,
            ) {
                tracing::warn!("Initial scan failed for folder {folder_id}: {e}");
            }
        });
    }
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
    sup.accepting()?;
    let folder = {
        let conn = state.db.lock().map_err(|_| "db lock poisoned")?;
        let mut folder = monitored_folder(&conn, id)?;
        ignore::check_watch(Path::new(&folder.path))?;
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        repo::update_folder_config(&tx, id, &config)?;
        folder.config = config.clone();
        scan::queue(&tx, &folder)?;
        tx.commit().map_err(|e| e.to_string())?;
        // Invalidate queued manual work even when paused (no restart below).
        sup.stop_folder(id);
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

#[tauri::command(async)]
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
    sup.accepting()?;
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
    _state: State<'_, AppState>,
) -> Result<Folder, String> {
    let caller = std::thread::current().id();
    let lease = super::requests::pause_lease(&app)?;
    tokio::task::spawn_blocking(move || {
        let _lease = lease;
        change_pause(id, paused, &app, None, caller)
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(super) fn change_pause<R: tauri::Runtime>(
    id: i64,
    paused: bool,
    app: &AppHandle<R>,
    expected: Option<&Arc<AtomicBool>>,
    caller: std::thread::ThreadId,
) -> Result<Folder, String> {
    let state = app.state::<AppState>();
    let mut sup = state
        .supervisor
        .lock()
        .map_err(|_| "supervisor lock poisoned")?;
    sup.accepting()?;
    if let Some(expected) = expected {
        if !sup
            .registration(id)
            .is_some_and(|token| Arc::ptr_eq(token, expected))
        {
            let conn = state.db.lock().map_err(|_| "db lock poisoned")?;
            let folder = monitored_folder(&conn, id)?;
            if !folder.paused {
                return Err("Folder changed during operation".into());
            }
            let drain = sup.drain(id);
            drop(conn);
            drop(sup);
            drain.wait(caller);
            return Ok(folder);
        }
    }
    // Stop the target before contending for SQLite. A failed pause must
    // restore its registration, never leave an active row silently stopped.
    let signalled = paused
        && sup.running(id)
        && sup
            .registration(id)
            .is_some_and(|flag| !flag.swap(true, Ordering::AcqRel));
    let drain = sup.drain(id);
    let mut conn = state.db.lock().map_err(|_| "db lock poisoned")?;
    let mut folder = monitored_folder(&conn, id)?;
    let mut event = None;
    if folder.paused != paused {
        if !paused {
            crate::storage::paths::check_components(Path::new(&folder.path))?;
            ignore::check_watch(Path::new(&folder.path))?;
            let json: String = conn
                .query_row("SELECT config_json FROM folders WHERE id=?", [id], |r| {
                    r.get(0)
                })
                .map_err(|e| e.to_string())?;
            folder.config = serde_json::from_str(&json).map_err(|e| e.to_string())?;
            ignore::IgnoreMatcher::checked(Path::new(&folder.path), &folder.config.ignore_globs)?;
        }
        let save = (|| -> Result<FolderScanProgress, String> {
            state.cas.check_library()?;
            let tx = conn.transaction().map_err(|e| e.to_string())?;
            repo::toggle_folder_pause(&tx, id, paused)?;
            folder.paused = paused;
            let progress = scan::queue(&tx, &folder)?;
            tx.commit().map_err(|e| e.to_string())?;
            Ok(progress)
        })();
        drop(conn);
        if save.is_ok() || signalled {
            if paused && save.is_ok() {
                sup.pause_folder(id);
            } else {
                sup.stop_folder(id);
                sup.start_folder(
                    id,
                    PathBuf::from(&folder.path),
                    folder.config.clone(),
                    state.db_arc(),
                    state.cas.clone(),
                    app.clone(),
                );
            }
        }
        event = Some(save?);
    } else {
        drop(conn);
    }
    drop(sup);
    if paused {
        drain.wait(caller);
        // A resume or re-add may have won while the native watch drained.
        // Never announce a stale paused result for the new registration.
        let conn = state.db.lock().map_err(|_| "db lock poisoned")?;
        if !monitored_folder(&conn, id)?.paused {
            return Err("Folder changed during operation".into());
        }
    }
    if let Some(progress) = event {
        emit_scan_progress(app, progress);
    }
    Ok(folder)
}

#[tauri::command]
pub async fn get_folder_scan_progress(
    id: i64,
    state: State<'_, AppState>,
) -> Result<Option<FolderScanProgress>, String> {
    let db = state.db_arc();
    tokio::task::spawn_blocking(move || {
        let conn = db.lock().map_err(|_| "db lock poisoned")?;
        let folder = monitored_folder(&conn, id)?;
        scan::progress(&conn, &folder).map_err(Into::into)
    })
    .await
    .map_err(|e| e.to_string())?
}
