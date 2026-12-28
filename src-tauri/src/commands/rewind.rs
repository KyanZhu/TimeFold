use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use rusqlite::Connection;
use crate::store::cas::CasStore;
use tauri::{AppHandle, Emitter, State};
use serde::{Deserialize, Serialize};
use crate::config::FolderConfig;
use crate::db::repo;
use crate::diff::{self, DiffResult};
use crate::error::AppError;
use crate::snapshot::{binary, hasher};
use crate::util::fs as util_fs;
use crate::watcher::supervisor;
use crate::AppState;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RewindResult {
    pub pre_rewind_snapshot_id: Option<i64>,
    pub restored_snapshot_id: i64,
}

#[tauri::command(async)]
pub fn preview_diff(
    snapshot_id: i64,
    against_current: bool,
    state: State<AppState>,
) -> Result<DiffResult, String> {
    let conn = state.db.lock().map_err(|_| "db lock poisoned")?;

    let snapshot = repo::get_snapshot(&conn, snapshot_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Snapshot {snapshot_id} not found"))?;

    let file = repo::get_file_by_id(&conn, snapshot.file_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "File record not found".to_string())?;

    let snapshot_data = state.cas.get_verified(&snapshot.content_hash)?;

    // History opens automatically. A paused or archived path can belong to
    // someone else on this machine, so compare only saved versions there.
    let folder = repo::get_folder(&conn, file.folder_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "Folder not found".to_string())?;
    let compare_data: Vec<u8> = if against_current && folder.active && !folder.paused {
        let abs = PathBuf::from(&folder.path).join(&file.rel_path);

        // A saved path can now be part of a library. Never read its live
        // contents into a preview, but keep the historical bytes accessible.
        if util_fs::check_restore_path(&abs).is_ok() {
            std::fs::read(&abs).unwrap_or_default()
        } else {
            vec![]
        }
    } else {
        let snapshots = repo::list_snapshots(&conn, snapshot.file_id)
            .map_err(|e| e.to_string())?;
        let pos = snapshots.iter().position(|s| s.id == snapshot_id);
        match pos.and_then(|i| snapshots.get(i + 1)) {
            Some(prev) => state.cas.get_verified(&prev.content_hash)?,
            None => vec![],
        }
    };


    Ok(diff::compute(&compare_data, &snapshot_data))
}


pub(super) fn protect_current(
    file: &repo::FileEntry,
    path: &Path,
    config: &FolderConfig,
    db: &Arc<Mutex<Connection>>,
    cas: &Arc<CasStore>,
    app: &AppHandle<impl tauri::Runtime>,
    dry_run: bool,
) -> Result<Option<i64>, AppError> {
    if !path.try_exists()? {
        return Ok(None);
    }

    let created = if dry_run {
        None
    } else {
        supervisor::snapshot_file(
            file.folder_id, path, &file.rel_path, config, db, cas, app, false, "pre-rewind",
        )?
    };

    // Recheck the on-disk bytes after snapshotting. A skip may mean either
    // deduplication or a size limit, and retention can remove a new snapshot.
    let hash = hasher::hash_file(path)?;
    if let Some(snapshot) = created {
        if snapshot.file_id != file.id || snapshot.content_hash != hash {
            return Err(AppError::Other("file changed while creating backup".into()));
        }
        let conn = db.lock().map_err(|_| AppError::Other("db lock poisoned".into()))?;
        if !repo::get_snapshot(&conn, snapshot.id)?
            .is_some_and(|s| s.file_id == file.id && s.content_hash == hash)
        {
            return Err(AppError::Other("backup snapshot was not retained".into()));
        }
        return Ok(Some(snapshot.id));
    }

    let size_skip = supervisor::size_skip_reason(config, binary::is_binary_file(path)?, path.metadata()?.len());
    if dry_run && size_skip.is_none() && file.current_hash.as_deref() != Some(hash.as_str()) {
        // A new backup is needed. Check any object the CAS would reuse.
        if cas.exists(&hash) {
            cas.get_verified(&hash)?;
        }
        return Ok(None);
    }
    let backup_id = {
        let conn = db.lock().map_err(|_| AppError::Other("db lock poisoned".into()))?;
        repo::snapshot_id_for_hash(&conn, file.id, &hash)?
    };
    let Some(id) = backup_id else {
        let reason = size_skip.unwrap_or_else(|| "no matching snapshot".into());
        return Err(AppError::Other(format!("no backup for the current file: {reason}")));
    };
    cas.get_verified(&hash)
        .map_err(|e| AppError::Other(format!("cannot verify backup snapshot {id}: {e}")))?;
    Ok(None)
}

pub fn write_snapshot_to_disk(
    db: &Arc<Mutex<Connection>>,
    cas: &CasStore,
    file_id: i64,
    abs_path: &Path,
    snapshot_hash: &str,
) -> Result<(), String> {
    let content = cas.get_verified(snapshot_hash)?;
    write_verified(db, file_id, abs_path, snapshot_hash, &content)
}

fn write_verified(
    db: &Arc<Mutex<Connection>>,
    file_id: i64,
    abs_path: &Path,
    snapshot_hash: &str,
    content: &[u8],
) -> Result<(), String> {
    util_fs::atomic_write(abs_path, content, snapshot_hash)?;

    let conn = db.lock().map_err(|_| "db lock poisoned")?;
    repo::mark_file_restored(&conn, file_id, snapshot_hash, util_fs::mtime_millis(abs_path))
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn rewind_to<R: tauri::Runtime>(
    snapshot_id: i64,
    auto_save_current: bool,
    app: AppHandle<R>,
    state: State<'_, AppState>,
) -> Result<RewindResult, String> {
    let (abs_path, file, snapshot_hash, config, recovery) = {
        let mut supervisor = state.supervisor.lock().map_err(|_| "supervisor lock poisoned")?;
        let conn = state.db.lock().map_err(|_| "db lock poisoned")?;

        let snapshot = repo::get_snapshot(&conn, snapshot_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("Snapshot {snapshot_id} not found"))?;

        let file = repo::get_file_by_id(&conn, snapshot.file_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "File not found".to_string())?;

        let folder = repo::get_folder(&conn, file.folder_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Folder not found".to_string())?;

        let abs = PathBuf::from(&folder.path).join(&file.rel_path);
        (abs, file, snapshot.content_hash, folder.config, supervisor.begin_recovery(folder.id)?)
    };

    let db = state.db_arc();
    let cas = state.cas.clone();

    tokio::task::spawn_blocking(move || -> Result<RewindResult, String> {

        let _recovery = recovery;
        util_fs::check_restore_path(&abs_path)?;
        let content = cas.get_verified(&snapshot_hash)?;
        let pre_rewind_snapshot_id = if auto_save_current {
            protect_current(&file, &abs_path, &config, &db, &cas, &app, false)
                .map_err(|e| format!("pre-rewind failed — skipped to protect data: {e}"))?
        } else {
            None
        };


        write_verified(&db, file.id, &abs_path, &snapshot_hash, &content)?;
        let _ = app.emit("file:restored", serde_json::json!({
            "folderId": file.folder_id,
            "fileId": file.id,
            "relPath": file.rel_path,
        }));

        Ok(RewindResult {
            pre_rewind_snapshot_id,
            restored_snapshot_id: snapshot_id,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}
