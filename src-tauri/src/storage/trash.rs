//! Trash is the existing inactive state. No expiry or startup migration.
//! Lifecycle lock order is storage -> supervisor -> DB. No unlink before commit.
use super::*;
use crate::{
    config::BackupTrigger,
    db::repo::{self, Folder},
    snapshot::folder,
    watcher::supervisor,
    AppState,
};
use rusqlite::{params, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tauri::{AppHandle, State};

type Response<T> = std::result::Result<T, String>;
const STALE: &str = "The folder or its history changed. Open a new preview.";
const CONFLICT: &str = "The original folder is unavailable or conflicts with another watch.";

fn active(s: &Storage, state: &AppState, db: &Connection) -> Result<()> {
    let lib = &s.record.active;
    if s.record.phase != Phase::Ready
        || !state.cas.belongs_to(lib)
        || state.data_dir != lib.path
        || repo::get_setting(db, KEY)?.as_ref() != Some(&lib.id)
        || !db.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, bool>(0))?
    {
        return fail(CHANGED);
    }
    lib.check()?;
    let saved = Storage::read_log(&s.default, s.origins.is_some())?
        .ok_or_else(|| AppError::Other(CHANGED.into()))?;
    if saved.seq != s.seq || saved.record != s.record {
        return fail(CHANGED);
    }
    s.receipts_match(false)
}

fn archived(db: &Connection, id: i64) -> Result<Folder> {
    repo::get_folder(db, id)?
        .filter(|f| !f.active && !f.paused && f.deleted_at.is_none())
        .ok_or_else(|| AppError::Other(STALE.into()))
}

fn check_path(db: &Connection, root: &Path) -> Result<()> {
    if paths::directory(root).as_deref().ok() != Some(root)
        || fs::read_dir(root).is_err()
        || ignore::check_watch(root).is_err()
        || paths::check_watches(db, root, paths::LibraryUse::Reopen).is_err()
    {
        return fail(CONFLICT);
    }
    Ok(())
}

#[tauri::command]
pub async fn restore_monitoring<R: tauri::Runtime>(
    id: i64,
    app: AppHandle<R>,
    storage: State<'_, Mutex<Storage>>,
    state: State<'_, AppState>,
) -> Response<Folder> {
    let s = storage.lock().map_err(|_| CHANGED)?;
    let mut sup = state.supervisor.lock().map_err(|_| CHANGED)?;
    let mut db = state.db.lock().map_err(|_| CHANGED)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(AppError::from)?;
    active(&s, &state, &tx)?;
    let mut f = archived(&tx, id)?;
    let root = PathBuf::from(&f.path);
    check_path(&tx, &root)?;
    let identity = paths::identity(&root)?;
    // The list mapper tolerates malformed configuration. Never register
    // using its fallback, which could silently discard the user's filters.
    let json: String = tx
        .query_row("SELECT config_json FROM folders WHERE id=?", [id], |r| {
            r.get(0)
        })
        .map_err(AppError::from)?;
    f.config = serde_json::from_str(&json).map_err(AppError::from)?;
    ignore::IgnoreMatcher::checked(&root, &f.config.ignore_globs)?;
    let manual = matches!(f.config.trigger, BackupTrigger::Manual);
    let (send, ready) = std::sync::mpsc::channel();
    let stop = sup.register(
        id,
        root.clone(),
        f.config.clone(),
        state.db_arc(),
        state.cas.clone(),
        app.clone(),
        false,
        (!manual).then_some(send),
    );
    let commit = || -> Result<()> {
        if !manual && ready.recv_timeout(Duration::from_secs(10)).is_err() {
            return fail(CONFLICT);
        }
        check_path(&tx, &root)?;
        if paths::identity(&root)? != identity || tx.execute(
            "UPDATE folders SET active=1 WHERE id=? AND active=0 AND paused=0 AND deleted_at IS NULL", [id])? != 1 {
            return fail(STALE);
        }
        active(&s, &state, &tx)?;
        tx.commit()?;
        Ok(())
    };
    if let Err(e) = commit() {
        sup.stop_folder(id);
        return Err(e.into());
    }
    f.active = true;
    if !manual {
        let db = state.db_arc();
        let cas = state.cas.clone();
        let config = f.config.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(e) =
                supervisor::scan_on_add(id, &root, &config, &db, &cas, &app, false, &stop)
            {
                tracing::warn!("Rescan failed for folder {id}: {e}");
            }
        });
    }
    Ok(f)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub id: i64,
    pub token: String,
    pub display_name: String,
    pub path: String,
    pub library: PathBuf,
    pub files: u64,
    pub versions: u64,
    pub points: u64,
    pub activities: u64,
    pub notes: u64,
}

fn preview(db: &Connection, s: &Storage, id: i64, token: String) -> Result<(Preview, Vec<u8>)> {
    let f = archived(db, id)?;
    let lib = &s.record.active;
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(&(
        lib,
        s.seq,
        paths::identity(&lib.path)?,
        paths::identity(&lib.path.join("db.sqlite"))?,
        paths::identity(&lib.path.join("cas"))?,
    ))?);
    // Compare the actual rows, including note edits with unchanged counts.
    let mut rows = |sql: &str| {
        hash.update([0xfd]);
        transfer::hash_rows(&mut hash, &mut db.prepare(sql)?, [id])
    };
    rows("SELECT * FROM folders WHERE id=?")?;
    let files = rows("SELECT * FROM files WHERE folder_id=? ORDER BY id")?;
    let versions = rows("SELECT s.* FROM snapshots s JOIN files f ON f.id=s.file_id WHERE f.folder_id=? ORDER BY s.id")?;
    let points = rows("SELECT * FROM folder_points WHERE folder_id=? ORDER BY id")?;
    let activities = rows("SELECT * FROM activity_log WHERE folder_id=? ORDER BY id")?;
    rows("SELECT * FROM path_overrides WHERE folder_id=? ORDER BY prefix")?;
    rows("SELECT e.* FROM rename_events e JOIN files f ON f.id=e.file_id WHERE f.folder_id=? ORDER BY e.id")?;
    rows("SELECT o.* FROM point_objects o JOIN folder_points p ON p.id=o.point_id WHERE p.folder_id=? ORDER BY o.point_id,o.content_hash")?;
    let point_notes = rows("SELECT n.* FROM folder_point_notes n JOIN folder_points p ON p.id=n.point_id WHERE p.folder_id=? ORDER BY p.id")?;
    let notes = point_notes + db.query_row(
        "SELECT (SELECT COUNT(note) FROM files WHERE folder_id=?1)
         + (SELECT COUNT(s.note) FROM snapshots s JOIN files f ON f.id=s.file_id WHERE f.folder_id=?1)",
        [id], |r| r.get::<_,u64>(0))?;
    Ok((
        Preview {
            id,
            token,
            display_name: f.display_name,
            path: f.path,
            library: lib.path.clone(),
            files,
            versions,
            points,
            activities,
            notes,
        },
        hash.finalize().to_vec(),
    ))
}

#[tauri::command]
pub async fn preview_trash(
    id: i64,
    storage: State<'_, Mutex<Storage>>,
    state: State<'_, AppState>,
) -> Response<Preview> {
    let s = storage.lock().map_err(|_| CHANGED)?;
    let mut sup = state.supervisor.lock().map_err(|_| CHANGED)?;
    let db = state.db.lock().map_err(|_| CHANGED)?;
    let tx = db.unchecked_transaction().map_err(AppError::from)?;
    active(&s, &state, &tx)?;
    if sup.recovering(id) {
        return Err(STALE.into());
    }
    let (plan, hash) = preview(&tx, &s, id, new_id())?;
    sup.trash_previews.insert(id, (plan.token.clone(), hash));
    Ok(plan)
}

// Keep the released schema intact: library selection compares it byte for byte.
// The queue is part of the same SQLite commit as the cascades. It contains
// only hashes from this deletion, never paths or a global orphan inventory.
const QUEUE: &str = "trash.pending.";
fn valid_hash(h: &str) -> bool {
    h.len() == 64
        && h.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
fn pins(db: &Connection, h: &str) -> Result<i64> {
    Ok(db.query_row(
        "SELECT (SELECT COUNT(*) FROM snapshots WHERE content_hash=?1)
        + (SELECT COUNT(*) FROM point_objects WHERE content_hash=?1)",
        [h],
        |r| r.get(0),
    )?)
}

fn erase(
    db: &mut Connection,
    s: &Storage,
    state: &AppState,
    plan: &Preview,
    hash: Vec<u8>,
) -> Result<Option<String>> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    active(s, state, &tx)?;
    let id = plan.id;
    let (actual, current) = preview(&tx, s, id, plan.token.clone())?;
    if actual != *plan || hash != current {
        return fail(STALE);
    }
    folder::verify_manifest_pins(&tx, Some(id))?;
    let candidates = tx.prepare(
        "SELECT s.content_hash FROM snapshots s JOIN files f ON f.id=s.file_id WHERE f.folder_id=?1
         UNION SELECT o.content_hash FROM point_objects o JOIN folder_points p ON p.id=o.point_id WHERE p.folder_id=?1")?
        .query_map([id], |r| r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    // SQLite can reuse the largest deleted rowid. Retire handles also used
    // by open views, queued IPC, and late watcher events across restarts.
    for table in ["folders", "files", "snapshots"] {
        tx.execute(&format!("INSERT INTO app_settings(key,value) VALUES (?,(SELECT COALESCE(MAX(id),0) FROM {table}))
            ON CONFLICT(key) DO UPDATE SET value=MAX(CAST(value AS INTEGER),CAST(excluded.value AS INTEGER))"),
            [format!("trash.floor.{table}")])?;
    }
    tx.execute("DELETE FROM activity_log WHERE folder_id=?", [id])?;
    if tx.execute(
        "DELETE FROM folders WHERE id=? AND active=0 AND paused=0 AND deleted_at IS NULL",
        [id],
    )? != 1
        || tx.prepare("PRAGMA foreign_key_check")?.exists([])?
    {
        return fail(STALE);
    }
    let mut exclusive = Vec::new();
    for h in candidates {
        if !valid_hash(&h) {
            return fail(STALE);
        }
        let count = pins(&tx, &h)?;
        if count == 0 {
            repo::delete_cas_ref(&tx, &h)?;
            exclusive.push(h);
        } else if tx.execute(
            "UPDATE cas_refs SET ref_count=? WHERE content_hash=?",
            params![count, h],
        )? != 1
        {
            return fail(STALE);
        }
    }
    folder::verify_manifest_pins(&tx, None)?;
    let key = if exclusive.is_empty() {
        None
    } else {
        let key = format!("{QUEUE}{}", new_id());
        repo::set_setting(&tx, &key, &serde_json::to_string(&exclusive)?)?;
        Some(key)
    };
    active(s, state, &tx)?;
    tx.commit()?;
    Ok(key)
}

fn cleanup(db: &mut Connection, s: &Storage, state: &AppState, key: &str) -> Result<bool> {
    // Writers and watchers publish under this same DB lock. Re-check actual
    // ownership on retry, including when a new folder has reused the bytes.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    active(s, state, &tx)?;
    let json = repo::get_setting(&tx, key)?.ok_or_else(|| AppError::Other(STALE.into()))?;
    let hashes: Vec<String> = serde_json::from_str(&json)?;
    folder::verify_manifest_pins(&tx, None)?;
    let mut pending = Vec::new();
    for h in hashes {
        if !valid_hash(&h) {
            return fail(STALE);
        }
        if pins(&tx, &h)? != 0
            || tx
                .prepare("SELECT 1 FROM cas_refs WHERE content_hash=? AND ref_count>0")?
                .exists([&h])?
        {
            continue;
        }
        if let Err(e) = state.cas.remove(&h) {
            tracing::warn!("Trash cleanup pending: {e}");
            pending.push(h);
        }
    }
    if pending.is_empty() {
        tx.execute("DELETE FROM app_settings WHERE key=?", [key])?;
    } else {
        repo::set_setting(&tx, key, &serde_json::to_string(&pending)?)?;
    }
    tx.commit()?;
    Ok(!pending.is_empty())
}

#[tauri::command]
pub async fn delete_trash(
    plan: Preview,
    storage: State<'_, Mutex<Storage>>,
    state: State<'_, AppState>,
) -> Response<bool> {
    let s = storage.lock().map_err(|_| CHANGED)?;
    let mut sup = state.supervisor.lock().map_err(|_| CHANGED)?;
    let mut db = state.db.lock().map_err(|_| CHANGED)?;
    let (token, hash) = sup.trash_previews.remove(&plan.id).ok_or(STALE)?;
    if token != plan.token || sup.recovering(plan.id) {
        return Err(STALE.into());
    }
    let key = erase(&mut db, &s, &state, &plan, hash)?;
    sup.stop_folder(plan.id);
    // After commit the item is gone even if storage disconnects immediately.
    Ok(key.is_some_and(|k| cleanup(&mut db, &s, &state, &k).unwrap_or(true)))
}

fn jobs(db: &Connection) -> Result<Vec<String>> {
    let mut stmt = db.prepare("SELECT key FROM app_settings WHERE key GLOB 'trash.pending.*'")?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[tauri::command]
pub async fn pending_trash(state: State<'_, AppState>) -> Response<bool> {
    let db = state.db.lock().map_err(|_| CHANGED)?;
    Ok(!jobs(&db)?.is_empty())
}

#[tauri::command]
pub async fn retry_trash(
    storage: State<'_, Mutex<Storage>>,
    state: State<'_, AppState>,
) -> Response<bool> {
    let s = storage.lock().map_err(|_| CHANGED)?;
    let mut db = state.db.lock().map_err(|_| CHANGED)?;
    let mut pending = false;
    for key in jobs(&db)? {
        pending |= cleanup(&mut db, &s, &state, &key)?;
    }
    Ok(pending)
}
